//! Videos the system player cannot open (WebM, MKV, AVI, Ogg), turned into
//! an MP4 by the system's `ffmpeg` when there is one: rewrapped as they are
//! when their streams fit an MP4, otherwise encoded again. The MP4 is
//! cached, so a video converts once. Nothing here is bundled; without
//! ffmpeg these files open in another app instead.

use std::io::{BufRead as _, BufReader, Read as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use crate::app::{background_command, find_program};

pub fn ffmpeg() -> Option<PathBuf> {
    find_program("ffmpeg")
}

/// What `ffprobe` says about a video.
#[derive(Debug, Clone, PartialEq)]
pub struct Probe {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub duration: Option<f64>,
    pub has_audio: bool,
    /// The first video stream's codec, e.g. `h264`, `vp9`.
    pub video_codec: String,
    /// The first sound stream's codec, e.g. `aac`, `opus`.
    pub audio_codec: Option<String>,
}

impl Probe {
    /// The streams can move into an MP4 as they are, and the system's
    /// player plays them there.
    pub fn fits_mp4(&self) -> bool {
        let video = matches!(self.video_codec.as_str(), "h264" | "hevc" | "mpeg4");
        let audio = self
            .audio_codec
            .as_deref()
            .is_none_or(|codec| matches!(codec, "aac" | "mp3" | "alac"));
        video && audio
    }
}

pub fn probe(file: &Path) -> Result<Probe, String> {
    let ffprobe =
        find_program("ffprobe").ok_or("ffprobe is not installed (it comes with ffmpeg).")?;
    let out = background_command(ffprobe)
        .args(["-v", "error"])
        .args(LOCAL_ONLY)
        .arg("-show_entries")
        .arg("stream=codec_type,codec_name,width,height,avg_frame_rate:format=duration")
        .args(["-of", "default=noprint_wrappers=1"])
        .arg(file)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("could not run ffprobe: {err}"))?;
    if !out.status.success() {
        let message = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if message.is_empty() {
            format!("ffprobe could not read this file ({}).", out.status)
        } else {
            message
        });
    }
    parse_probe(&String::from_utf8_lossy(&out.stdout))
}

/// ffmpeg reads only local files for a video: a file that is really a
/// playlist (it goes by what a file holds, not its name) cannot make it
/// reach out to the network.
const LOCAL_ONLY: [&str; 2] = ["-protocol_whitelist", "file"];

fn parse_probe(text: &str) -> Result<Probe, String> {
    let mut probe = Probe {
        width: 0,
        height: 0,
        fps: 30.,
        duration: None,
        has_audio: false,
        video_codec: String::new(),
        audio_codec: None,
    };
    // `codec_name` comes before `codec_type` in ffprobe's output.
    let mut codec = String::new();
    let mut in_video = false;
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key {
            "codec_name" => codec = value.to_string(),
            "codec_type" => {
                in_video = value == "video" && probe.width == 0;
                if in_video {
                    probe.video_codec = std::mem::take(&mut codec);
                } else if value == "audio" && !probe.has_audio {
                    probe.has_audio = true;
                    probe.audio_codec = Some(std::mem::take(&mut codec)).filter(|c| !c.is_empty());
                }
            }
            "width" if in_video => probe.width = value.parse().unwrap_or(0),
            "height" if in_video => probe.height = value.parse().unwrap_or(0),
            "avg_frame_rate" if in_video => {
                if let Some((num, den)) = value.split_once('/')
                    && let (Ok(num), Ok(den)) = (num.parse::<f64>(), den.parse::<f64>())
                    && num > 0.
                    && den > 0.
                {
                    probe.fps = (num / den).clamp(1., 120.);
                }
            }
            "duration" => probe.duration = value.parse().ok().filter(|d: &f64| *d > 0.),
            _ => {}
        }
    }
    if probe.width == 0 || probe.height == 0 {
        return Err("This file has no video ffmpeg can read.".into());
    }
    Ok(probe)
}

/// Where the MP4 of `file` is kept: named after the file and when it last
/// changed, so an edited video converts again.
pub fn cached_mp4(file: &Path) -> Option<PathBuf> {
    use std::hash::{Hash as _, Hasher as _};
    let meta = std::fs::metadata(file).ok()?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    file.hash(&mut hasher);
    meta.len().hash(&mut hasher);
    meta.modified().ok()?.hash(&mut hasher);
    let dir = dirs::cache_dir()?.join("RevDelta").join("video");
    Some(dir.join(format!("{:016x}.mp4", hasher.finish())))
}

/// How a conversion goes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Step {
    /// The streams are being copied into an MP4.
    Rewrapping,
    /// Encoding again: how far along, from 0 to 1 (`None` when the length
    /// is unknown).
    Encoding(Option<f32>),
}

/// Writes `file` as the MP4 `out`: rewrapped when its streams fit, else
/// encoded again, telling `progress` how it goes. `cancel` stops ffmpeg.
pub fn to_mp4(
    file: &Path,
    out: &Path,
    cancel: &Arc<AtomicBool>,
    progress: impl Fn(Step),
) -> Result<(), String> {
    let ffmpeg = ffmpeg().ok_or("ffmpeg is not installed.")?;
    let probe = probe(file)?;
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir).map_err(|err| err.to_string())?;
    }
    // Written aside and moved in place, so a stopped run leaves no half
    // file; a name of its own, as another tab may convert the same video.
    static RUNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let run_id = RUNS.fetch_add(1, Ordering::Relaxed);
    let partial = out.with_extension(format!("{}-{run_id}.partial.mp4", std::process::id()));
    let run = |args: &[&str], step: &dyn Fn(Option<f32>)| -> Result<(), String> {
        let mut command = background_command(&ffmpeg);
        command
            .args(["-nostdin", "-v", "error", "-y"])
            .args(LOCAL_ONLY)
            .arg("-i")
            .arg(file)
            .args(args)
            .args(["-movflags", "+faststart", "-progress", "pipe:1", "-nostats"])
            .arg(&partial);
        let result = run_watched(&mut command, cancel, |line| {
            if let Some(micros) = line.strip_prefix("out_time_us=")
                && let (Ok(micros), Some(duration)) = (micros.parse::<f64>(), probe.duration)
            {
                step(Some((micros / 1e6 / duration).clamp(0., 1.) as f32));
            }
        });
        if result.is_err() {
            std::fs::remove_file(&partial).ok();
        }
        result
    };
    let rewrapped = probe.fits_mp4() && {
        progress(Step::Rewrapping);
        run(&["-map", "0:v:0", "-map", "0:a:0?", "-c", "copy"], &|_| {}).is_ok()
    };
    if !rewrapped {
        if cancel.load(Ordering::Relaxed) {
            return Err(STOPPED.into());
        }
        progress(Step::Encoding(probe.duration.map(|_| 0.)));
        // The Mac's own encoder is fast; others get the usual software one.
        let encoders: &[&[&str]] = if cfg!(target_os = "macos") {
            &[
                &["-c:v", "h264_videotoolbox", "-b:v", "8M"],
                &["-c:v", "libx264", "-preset", "veryfast", "-crf", "20"],
            ]
        } else {
            &[&["-c:v", "libx264", "-preset", "veryfast", "-crf", "20"]]
        };
        let mut result = Err("ffmpeg has no H.264 encoder.".to_string());
        for encoder in encoders {
            let mut args = vec!["-map", "0:v:0", "-map", "0:a:0?", "-pix_fmt", "yuv420p"];
            args.extend_from_slice(encoder);
            args.extend_from_slice(&["-c:a", "aac", "-b:a", "192k"]);
            result = run(&args, &|done| progress(Step::Encoding(done)));
            if result.is_ok() || cancel.load(Ordering::Relaxed) {
                break;
            }
        }
        result?;
    }
    std::fs::rename(&partial, out).map_err(|err| err.to_string())
}

const STOPPED: &str = "Stopped.";

/// Runs `command`, handing `on_line` each line it prints, until it ends or
/// `cancel` is set, which kills it. What it says on stderr is read on the
/// side, so it never waits on a full pipe, and is the error when it fails.
fn run_watched(
    command: &mut Command,
    cancel: &AtomicBool,
    mut on_line: impl FnMut(&str),
) -> Result<(), String> {
    // Enough of a failure's message to show.
    const KEEP: usize = 16 * 1024;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("could not run ffmpeg: {err}"))?;
    let stdout = child.stdout.take().expect("piped");
    let mut stderr = child.stderr.take().expect("piped");
    let (send, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if send.send(line).is_err() {
                break;
            }
        }
    });
    let errors = std::thread::spawn(move || {
        let mut text = Vec::new();
        let mut chunk = [0; 4096];
        while let Ok(read @ 1..) = stderr.read(&mut chunk) {
            if text.len() < KEEP {
                text.extend_from_slice(&chunk[..read]);
            }
        }
        String::from_utf8_lossy(&text).trim().to_string()
    });
    let mut printing = true;
    let status = loop {
        if cancel.load(Ordering::Relaxed) {
            child.kill().ok();
            child.wait().ok();
            return Err(STOPPED.into());
        }
        if printing {
            match lines.recv_timeout(Duration::from_millis(100)) {
                Ok(line) => on_line(&line),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => printing = false,
            }
            continue;
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(err) => return Err(format!("ffmpeg stopped: {err}")),
        }
    };
    if status.success() {
        return Ok(());
    }
    let errors = errors.join().unwrap_or_default();
    Err(if errors.is_empty() {
        format!("ffmpeg failed ({status}).")
    } else {
        errors
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A shell running `windows` or `unix`, whichever this is.
    #[cfg(windows)]
    fn shell(windows: &str, _unix: &str) -> Command {
        let mut command = Command::new("cmd");
        std::os::windows::process::CommandExt::raw_arg(
            &mut command,
            format!("/D /C \"{windows}\""),
        );
        command
    }

    /// A shell running `windows` or `unix`, whichever this is.
    #[cfg(not(windows))]
    fn shell(_windows: &str, unix: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", unix]);
        command
    }

    #[test]
    fn a_chatty_failure_is_read_to_the_end() {
        // Far more on stderr than a pipe holds, before it exits.
        let line = "x".repeat(100);
        let mut command = shell(
            &format!(
                "echo out_time_us=1& (for /L %i in (1,1,3000) do @echo {line} 1>&2)& exit /b 3"
            ),
            &format!(
                "echo out_time_us=1; i=0; while [ $i -lt 3000 ]; do echo {line} >&2; i=$((i+1)); done; exit 3"
            ),
        );
        let mut lines = Vec::new();
        let err = run_watched(&mut command, &AtomicBool::new(false), |l| {
            lines.push(l.trim().to_string());
        })
        .unwrap_err();
        assert_eq!(lines, ["out_time_us=1"]);
        assert!(err.len() >= 16 * 1024, "kept only {} bytes", err.len());
        assert!(err.starts_with(&line), "{}", &err[..err.len().min(200)]);
    }

    #[test]
    fn stopping_works_while_it_prints_nothing() {
        let mut command = shell("ping -n 30 127.0.0.1 >NUL", "sleep 30");
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            stop.store(true, Ordering::Relaxed);
        });
        let started = std::time::Instant::now();
        let result = run_watched(&mut command, &cancel, |_| {});
        assert_eq!(result, Err(STOPPED.to_string()));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn reads_ffprobe_output() {
        let text = "codec_name=vp9\ncodec_type=video\nwidth=1920\nheight=1080\navg_frame_rate=30000/1001\n\
                    codec_name=opus\ncodec_type=audio\nwidth=N/A\nheight=N/A\navg_frame_rate=0/0\nduration=12.5\n";
        let probe = parse_probe(text).unwrap();
        assert_eq!((probe.width, probe.height), (1920, 1080));
        assert!((probe.fps - 29.97).abs() < 0.01);
        assert_eq!(probe.duration, Some(12.5));
        assert!(probe.has_audio);
        assert_eq!(probe.video_codec, "vp9");
        assert_eq!(probe.audio_codec.as_deref(), Some("opus"));
        assert!(!probe.fits_mp4());
        assert!(parse_probe("codec_type=audio\n").is_err());
    }

    #[test]
    fn h264_with_aac_is_rewrapped() {
        let text = "codec_name=h264\ncodec_type=video\nwidth=640\nheight=360\n\
                    codec_name=aac\ncodec_type=audio\n";
        assert!(parse_probe(text).unwrap().fits_mp4());
        let silent = "codec_name=hevc\ncodec_type=video\nwidth=640\nheight=360\n";
        assert!(parse_probe(silent).unwrap().fits_mp4());
    }
}
