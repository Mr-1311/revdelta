//! Sound and video files, with play/pause, a position bar and the time.
//! Sound plays through rodio. Video plays in the system's player (NSH's
//! `video`: AVFoundation, Media Foundation, GStreamer); files it cannot
//! open (WebM, MKV, AVI, Ogg) are first turned into an MP4 by ffmpeg.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use nsh_core::prelude::*;

use super::icons::Icon;
use super::kit::{Size, Tone, btn, c, icon, tok};
use crate::ffmpeg::{self, Step};
use crate::media::MediaKind;

pub fn media(
    path: PathBuf,
    kind: MediaKind,
    remote: Option<crate::machine::Machine>,
) -> AnyElement {
    match kind {
        MediaKind::Pdf => super::pdf_view::pdf(path, remote),
        MediaKind::Audio => audio(path).into_element(),
        _ => video_file(path),
    }
}

/// "3:10", "1:02:05".
pub fn clock(seconds: f64) -> String {
    let seconds = seconds.max(0.) as u64;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// The sound output and what plays on it. Dropping it stops the sound.
struct Speaker {
    _sink: rodio::MixerDeviceSink,
    player: rodio::Player,
}

impl Speaker {
    fn open() -> Result<Self, String> {
        let mut sink = rodio::DeviceSinkBuilder::open_default_sink()
            .map_err(|err| format!("No sound output: {err}"))?;
        sink.log_on_drop(false);
        let player = rodio::Player::connect_new(sink.mixer());
        Ok(Self {
            _sink: sink,
            player,
        })
    }
}

/// A sound file decoded by rodio.
struct AudioFile {
    path: PathBuf,
    speaker: Speaker,
    duration: Option<f64>,
}

impl AudioFile {
    fn open(path: PathBuf) -> Result<Self, String> {
        let speaker = Speaker::open()?;
        speaker.player.pause();
        let duration = Self::queue(&path, &speaker.player)?;
        Ok(Self {
            path,
            speaker,
            duration,
        })
    }

    /// Puts the whole file on the player, returning its length.
    fn queue(path: &std::path::Path, player: &rodio::Player) -> Result<Option<f64>, String> {
        let file = std::fs::File::open(path).map_err(|err| err.to_string())?;
        let decoder = rodio::Decoder::try_from(file)
            .map_err(|err| format!("Could not play this file: {err}"))?;
        let duration = rodio::Source::total_duration(&decoder).map(|d| d.as_secs_f64());
        player.append(decoder);
        Ok(duration)
    }

    fn playing(&self) -> bool {
        !self.speaker.player.is_paused() && !self.speaker.player.empty()
    }
}

/// The bar of a player: play/pause, the time, the position and the length.
fn controls(
    playing: impl Fn() -> bool + Copy + 'static,
    position: impl Fn() -> f64 + Copy + 'static,
    duration: impl Fn() -> Option<f64> + Copy + 'static,
    enabled: impl Fn() -> bool + Copy + 'static,
    toggle: impl Fn() + Copy + 'static,
    seek: impl Fn(f64) + Copy + 'static,
) -> View {
    view()
        .flex_row()
        .flex_none()
        .items_center()
        .h(px(48.0))
        .px_3()
        .gap_3()
        .bg(c("background"))
        .border_t_1()
        .border_color(c("border"))
        .child(dynamic(move || {
            let on = playing();
            btn(
                Tone::Primary,
                Size::Small,
                Some(if on { Icon::Pause } else { Icon::Play }),
                None,
                toggle,
            )
            .disabled(move || !enabled())
            .label(if on { "Pause" } else { "Play" })
            .test_id("play-pause")
        }))
        .child(
            text(move || clock(position()))
                .text_xs()
                .tabular_nums()
                .text_color(c("muted-foreground")),
        )
        .child(slider(
            move || {
                let length = duration().unwrap_or(0.0);
                if length > 0.0 {
                    (position() / length).clamp(0.0, 1.0) as f32
                } else {
                    0.0
                }
            },
            move |at| {
                if let Some(length) = duration() {
                    seek(at as f64 * length);
                }
            },
        ))
        .child(
            text(move || duration().map(clock).unwrap_or_else(|| "–:––".into()))
                .text_xs()
                .tabular_nums()
                .text_color(c("muted-foreground")),
        )
}

/// A position bar: drawn at `value` (0 to 1); a press or a drag on it calls
/// `seek` with where the pointer is.
fn slider(value: impl Fn() -> f32 + Copy + 'static, seek: impl Fn(f32) + Copy + 'static) -> View {
    let width = signal(1.0_f32);
    // While dragging, the bar follows the pointer, not the player.
    let dragged = signal(None::<f32>);
    let shown = move || dragged.get().unwrap_or_else(value);
    let at = move |x: f32| (x / width.get_untracked().max(1.0)).clamp(0.0, 1.0);
    view()
        .flex_1()
        .h(px(20.0))
        .justify_center()
        .cursor(Cursor::Pointer)
        .test_id("position")
        .label("Position")
        .on_layout(move |frame: &Bounds<Points>| width.set(frame.size.width.0))
        .claim_touches(TouchClaim::on_start())
        .on_responder_grant(move |e: &ResponderEvent| dragged.set(Some(at(e.location.x.0))))
        .on_responder_move(move |e: &ResponderEvent| dragged.set(Some(at(e.location.x.0))))
        .on_responder_release(move |e: &ResponderEvent| {
            dragged.set(None);
            seek(at(e.location.x.0));
        })
        .on_responder_terminate(move |_: &ResponderEvent| dragged.set(None))
        .child(
            view().h(px(4.0)).rounded_full().bg(c("muted")).child(
                view()
                    .h_full()
                    .rounded_full()
                    .bg(c("primary"))
                    .w(move || relative(shown())),
            ),
        )
        .child(
            view()
                .absolute()
                .top(px(4.0))
                .size(px(12.0))
                .rounded_full()
                .bg(c("background"))
                .border_2()
                .border_color(c("primary"))
                .shadow_sm()
                .left(move || px(shown() * width.get() - 6.0)),
        )
}

fn centered(content: impl IntoElement) -> View {
    view()
        .flex_1()
        .min_h(px(0.0))
        .items_center()
        .justify_center()
        .p_4()
        .child(content)
}

fn problem(message: impl Into<SharedString>) -> View {
    centered(
        text(message.into())
            .max_w(px(420.0))
            .text_sm()
            .text_center()
            .text_color(c("muted-foreground")),
    )
}

fn audio(path: PathBuf) -> View {
    let name = crate::app::display_name(&path);
    let file = stored(None::<AudioFile>);
    let error = signal(None::<SharedString>);
    match AudioFile::open(path) {
        Ok(opened) => file.with(|slot| *slot = Some(opened)),
        Err(message) => error.set(Some(message.into())),
    }
    // The player's state, polled while the view lives.
    let tick = signal(0_u64);
    set_interval(Duration::from_millis(200), move || tick.update(|n| *n += 1));
    let playing = move || {
        tick.get();
        file.with(|file| file.as_ref().is_some_and(AudioFile::playing))
    };
    let position = move || {
        tick.get();
        file.with(|file| {
            file.as_ref()
                .map_or(0.0, |file| file.speaker.player.get_pos().as_secs_f64())
        })
    };
    let duration = move || file.with(|file| file.as_ref().and_then(|file| file.duration));
    let enabled = move || file.with(|file| file.is_some());
    let toggle = move || {
        let failed = file.with(|file| {
            let file = file.as_mut()?;
            let player = &file.speaker.player;
            if file.playing() {
                player.pause();
            } else {
                // Played to the end: queue it again.
                if player.empty()
                    && let Err(err) = AudioFile::queue(&file.path, player)
                {
                    return Some(err);
                }
                player.play();
            }
            None
        });
        if let Some(failed) = failed {
            error.set(Some(failed.into()));
        }
        tick.update(|n| *n += 1);
    };
    let seek = move |to: f64| {
        file.with(|file| {
            if let Some(file) = file {
                file.speaker
                    .player
                    .try_seek(Duration::from_secs_f64(to))
                    .ok();
            }
        });
        tick.update(|n| *n += 1);
    };
    view()
        .flex_1()
        .child(dynamic(move || match error.get() {
            Some(message) => problem(message).into_element(),
            None => centered(
                view()
                    .items_center()
                    .gap_3()
                    .child(
                        view()
                            .size(px(72.0))
                            .rounded_full()
                            .items_center()
                            .justify_center()
                            .bg(move || tok("primary").opacity(0.12))
                            .child(icon(Icon::FileMusic, 32.0, c("primary"))),
                    )
                    .child(
                        text(name.clone())
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c("foreground")),
                    ),
            )
            .into_element(),
        }))
        .child(controls(playing, position, duration, enabled, toggle, seek))
}

/// What the player of a video is waiting for.
#[derive(Debug, Clone, PartialEq)]
enum Source {
    /// Ready to play from this file.
    Ready(String),
    /// ffmpeg is making an MP4 of it.
    Converting(Step),
    Failed(String),
}

/// The system's player opens these without help.
fn plays_natively(path: &std::path::Path) -> bool {
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if cfg!(target_os = "linux") {
        // GStreamer plays nearly anything that is installed.
        return true;
    }
    matches!(extension.as_str(), "mp4" | "m4v" | "mov")
}

fn video_file(path: PathBuf) -> AnyElement {
    let source = signal(if plays_natively(&path) {
        Source::Ready(path.display().to_string())
    } else {
        Source::Converting(Step::Rewrapping)
    });
    if !plays_natively(&path) {
        convert(path, source);
    }
    view()
        .flex_1()
        .bg(rgb(0x000000))
        .child(dynamic(move || match source.get() {
            Source::Ready(file) => player(file).into_element(),
            Source::Converting(step) => converting(step).into_element(),
            Source::Failed(message) => view()
                .flex_1()
                .bg(c("background"))
                .child(problem(message))
                .into_element(),
        }))
        .into_element()
}

/// Makes (or finds) the MP4 of `path`, telling `source` how it goes.
fn convert(path: PathBuf, source: Signal<Source>) {
    if ffmpeg::ffmpeg().is_none() {
        source.set(Source::Failed(
            "Playing this video needs ffmpeg, which is not installed. It can still open in \
             another app."
                .into(),
        ));
        return;
    }
    let Some(out) = ffmpeg::cached_mp4(&path) else {
        source.set(Source::Failed(
            "There is no cache folder to convert this video into.".into(),
        ));
        return;
    };
    if out.is_file() {
        source.set(Source::Ready(out.display().to_string()));
        return;
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = cancel.clone();
    // Leaving the video stops ffmpeg.
    cleanup(move || stop.store(true, Ordering::Relaxed));
    let (steps, progress) = async_channel::unbounded::<Step>();
    let result = blocking(move || {
        let result = ffmpeg::to_mp4(&path, &out, &cancel, |step| {
            steps.send_blocking(step).ok();
        });
        result.map(|()| out.display().to_string())
    });
    spawn(async move {
        while let Ok(step) = progress.recv().await {
            source.set(Source::Converting(step));
        }
    });
    spawn(async move {
        match result.await {
            Ok(Ok(file)) => source.set(Source::Ready(file)),
            Ok(Err(message)) => source.set(Source::Failed(format!(
                "ffmpeg could not convert this video: {message}"
            ))),
            Err(_) => source.set(Source::Failed(
                "The conversion stopped unexpectedly.".into(),
            )),
        }
    });
}

fn converting(step: Step) -> View {
    let (message, done) = match step {
        Step::Rewrapping => ("Preparing the video…".to_string(), None),
        Step::Encoding(Some(done)) => (
            format!("Converting the video for playback… {:.0}%", done * 100.0),
            Some(done),
        ),
        Step::Encoding(None) => ("Converting the video for playback…".to_string(), None),
    };
    centered(
        view()
            .w(px(320.0))
            .gap_3()
            .items_center()
            .child(text(message).text_sm().text_color(rgb(0xd4d4d8)))
            .child(done.map(|done| {
                view()
                    .w_full()
                    .h(px(4.0))
                    .rounded_full()
                    .bg(rgba(0xffffff33))
                    .child(
                        view()
                            .h_full()
                            .rounded_full()
                            .bg(c("primary"))
                            .w(relative(done)),
                    )
            })),
    )
}

/// The system's player on `file`, with the app's controls under it.
fn player(file: String) -> View {
    let paused = signal(true);
    let position = signal(0.0_f64);
    let duration = signal(None::<f64>);
    let failed = signal(None::<SharedString>);
    let video_ref = element_ref();
    let toggle = move || {
        // Played to the end: start over.
        if paused.get_untracked()
            && let Some(length) = duration.get_untracked()
            && position.get_untracked() >= length - 0.1
        {
            video_ref.seek(0.0);
            position.set(0.0);
        }
        paused.update(|p| *p = !*p);
    };
    let seek = move |to: f64| {
        video_ref.seek(to);
        position.set(to);
    };
    view()
        .flex_1()
        .child(view().flex_1().min_h(px(0.0)).child(dynamic(move || {
            match failed.get() {
                Some(message) => problem(message).into_element(),
                None => video(file.clone())
                    .element_ref(&video_ref)
                    .paused(move || paused.get())
                    .object_fit(ResizeMode::Contain)
                    .absolute()
                    .inset(px(8.0))
                    .test_id("video")
                    .on_load(move |info: &VideoInfo| {
                        if info.duration > 0.0 {
                            duration.set(Some(info.duration as f64));
                        }
                    })
                    .on_progress(move |progress: &VideoProgress| {
                        position.set(progress.current_time as f64);
                        if progress.duration > 0.0 {
                            duration.set(Some(progress.duration as f64));
                        }
                    })
                    .on_end(move || paused.set(true))
                    .on_error(move |message: &str| failed.set(Some(message.to_string().into())))
                    .into_element(),
            }
        })))
        .child(controls(
            move || !paused.get(),
            move || position.get(),
            move || duration.get(),
            move || failed.with(Option::is_none),
            toggle,
            seek,
        ))
}

#[cfg(test)]
mod tests {
    use super::clock;

    #[test]
    fn times_read_like_players_show_them() {
        assert_eq!(clock(5.4), "0:05");
        assert_eq!(clock(190.), "3:10");
        assert_eq!(clock(3725.), "1:02:05");
    }
}
