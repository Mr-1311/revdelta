//! Video through the system's `ffmpeg`, when there is one: frames come out
//! of a pipe as raw pixels and the sound as raw samples. Nothing here is
//! bundled; without ffmpeg these files open in another app instead.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;

use crate::app::find_program;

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
}

impl Probe {
    /// The size frames are decoded at: the video's own, at most 1280 wide,
    /// in even numbers as encoders like.
    pub fn frame_size(&self) -> (u32, u32) {
        let scale = (1280. / f64::from(self.width)).min(1.);
        let even = |n: f64| ((n / 2.).round() as u32 * 2).max(2);
        (
            even(f64::from(self.width) * scale),
            even(f64::from(self.height) * scale),
        )
    }
}

pub fn probe(file: &Path) -> Result<Probe, String> {
    let ffprobe = find_program("ffprobe").ok_or("ffprobe was not found next to ffmpeg.")?;
    let out = Command::new(ffprobe)
        .args(["-v", "error", "-show_entries"])
        .arg("stream=codec_type,width,height,avg_frame_rate:format=duration")
        .args(["-of", "default=noprint_wrappers=1"])
        .arg(file)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("could not run ffprobe: {err}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    parse_probe(&String::from_utf8_lossy(&out.stdout))
}

fn parse_probe(text: &str) -> Result<Probe, String> {
    let mut probe = Probe {
        width: 0,
        height: 0,
        fps: 30.,
        duration: None,
        has_audio: false,
    };
    let mut in_video = false;
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key {
            "codec_type" => {
                in_video = value == "video" && probe.width == 0;
                probe.has_audio |= value == "audio";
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

/// Samples per second and channels of the decoded sound.
pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: u16 = 2;

/// Decoding from one point in the file. Dropping it stops ffmpeg.
pub struct Session {
    children: Vec<Child>,
    /// Frames in order, `frame_size` BGRA pixels each.
    pub frames: mpsc::Receiver<Vec<u8>>,
    /// Interleaved stereo samples, when the file has sound.
    pub samples: Option<mpsc::Receiver<Vec<f32>>>,
}

impl Session {
    pub fn start(file: &Path, at: f64, probe: &Probe) -> Result<Self, String> {
        let ffmpeg = ffmpeg().ok_or("ffmpeg is not installed.")?;
        let (width, height) = probe.frame_size();
        let spawn = |output: &[&str]| -> Result<Child, String> {
            Command::new(&ffmpeg)
                .args(["-nostdin", "-v", "error", "-ss", &format!("{at:.3}"), "-i"])
                .arg(file)
                .args(output)
                .arg("-")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|err| format!("could not run ffmpeg: {err}"))
        };
        let scale = format!("scale={width}:{height}:flags=bilinear");
        let mut video = spawn(&["-an", "-vf", &scale, "-pix_fmt", "bgra", "-f", "rawvideo"])?;
        let mut children = Vec::new();

        // A few frames ahead at most: ffmpeg waits on the pipe meanwhile.
        let (send_frame, frames) = mpsc::sync_channel(4);
        let frame_len = (width * height * 4) as usize;
        let mut stdout = video.stdout.take().expect("piped");
        std::thread::spawn(move || {
            loop {
                let mut frame = vec![0; frame_len];
                if stdout.read_exact(&mut frame).is_err() || send_frame.send(frame).is_err() {
                    break;
                }
            }
        });
        children.push(video);

        let samples = if probe.has_audio {
            let mut audio = spawn(&[
                "-vn",
                "-ac",
                &CHANNELS.to_string(),
                "-ar",
                &SAMPLE_RATE.to_string(),
                "-f",
                "f32le",
            ])?;
            let (send, samples) = mpsc::sync_channel(32);
            let mut stdout = audio.stdout.take().expect("piped");
            std::thread::spawn(move || {
                let mut buf = vec![0u8; 8192];
                // Reads can end inside a sample; the rest waits for the next.
                let mut pending = Vec::new();
                loop {
                    let n = match stdout.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    pending.extend_from_slice(&buf[..n]);
                    let whole = pending.len() - pending.len() % 4;
                    let chunk: Vec<f32> = pending[..whole]
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|bytes| f32::from_le_bytes(*bytes))
                        .collect();
                    pending.drain(..whole);
                    if send.send(chunk).is_err() {
                        break;
                    }
                }
            });
            children.push(audio);
            Some(samples)
        } else {
            None
        };
        Ok(Self {
            children,
            frames,
            samples,
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        for child in &mut self.children {
            child.kill().ok();
            child.wait().ok();
        }
    }
}

/// The session's sound as a rodio source. A short gap in decoding plays as
/// silence instead of stopping the sound.
pub struct Sound {
    samples: mpsc::Receiver<Vec<f32>>,
    chunk: std::vec::IntoIter<f32>,
    done: bool,
}

impl Sound {
    pub fn new(samples: mpsc::Receiver<Vec<f32>>) -> Self {
        Self {
            samples,
            chunk: Vec::new().into_iter(),
            done: false,
        }
    }
}

impl Iterator for Sound {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        loop {
            if let Some(sample) = self.chunk.next() {
                return Some(sample);
            }
            if self.done {
                return None;
            }
            match self.samples.try_recv() {
                Ok(chunk) => self.chunk = chunk.into_iter(),
                Err(mpsc::TryRecvError::Empty) => return Some(0.),
                Err(mpsc::TryRecvError::Disconnected) => self.done = true,
            }
        }
    }
}

impl rodio::Source for Sound {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> rodio::ChannelCount {
        rodio::ChannelCount::new(CHANNELS).expect("not zero")
    }

    fn sample_rate(&self) -> rodio::SampleRate {
        rodio::SampleRate::new(SAMPLE_RATE).expect("not zero")
    }

    fn total_duration(&self) -> Option<std::time::Duration> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_ffprobe_output() {
        let text = "codec_type=video\nwidth=1920\nheight=1080\navg_frame_rate=30000/1001\n\
                    codec_type=audio\nwidth=N/A\nheight=N/A\navg_frame_rate=0/0\nduration=12.5\n";
        let probe = parse_probe(text).unwrap();
        assert_eq!((probe.width, probe.height), (1920, 1080));
        assert!((probe.fps - 29.97).abs() < 0.01);
        assert_eq!(probe.duration, Some(12.5));
        assert!(probe.has_audio);
        assert_eq!(probe.frame_size(), (1280, 720));
        assert!(parse_probe("codec_type=audio\n").is_err());
    }
}
