//! Sound and video files, with play/pause, a position bar and the time.
//! Sound plays through rodio; video through AVFoundation on macOS where it
//! can, otherwise through the system's ffmpeg when installed.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState, SliderValue};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Sizable as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::ffmpeg::{self, Probe, Session, Sound};
use crate::media::MediaKind;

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
}

/// A video decoded by ffmpeg, its frames timed by the wall clock.
struct FfmpegVideo {
    path: PathBuf,
    probe: Probe,
    session: Option<Session>,
    speaker: Option<Speaker>,
    /// Where playback (re)started, and when; `None` while paused.
    started: Option<(f64, Instant)>,
    /// The position while paused.
    paused_at: f64,
    frames_shown: u64,
    frame: Option<Arc<RenderImage>>,
    /// A paused session is open only to show the frame at `paused_at`.
    still: bool,
}

impl FfmpegVideo {
    fn position(&self) -> f64 {
        match self.started {
            Some((from, at)) => from + at.elapsed().as_secs_f64(),
            None => self.paused_at,
        }
    }

    fn play(&mut self, from: f64) -> Result<(), String> {
        self.stop();
        let mut session = Session::start(&self.path, from, &self.probe)?;
        if let Some(samples) = session.samples.take() {
            let speaker = Speaker::open()?;
            speaker.player.append(Sound::new(samples));
            self.speaker = Some(speaker);
        }
        self.session = Some(session);
        self.started = Some((from, Instant::now()));
        self.frames_shown = 0;
        Ok(())
    }

    /// Decodes just the frame at `at`, to show while paused.
    fn show_still(&mut self, at: f64) -> Result<(), String> {
        self.stop();
        self.paused_at = at;
        let mut probe = self.probe.clone();
        probe.has_audio = false;
        self.session = Some(Session::start(&self.path, at, &probe)?);
        self.still = true;
        Ok(())
    }

    fn stop(&mut self) {
        self.paused_at = self.position();
        self.started = None;
        self.session = None;
        self.speaker = None;
        self.still = false;
    }

    /// Takes the frames due by now; the latest one is shown.
    fn advance(&mut self) -> Option<Vec<u8>> {
        let (from, _) = self.started?;
        let session = self.session.as_ref()?;
        let due = ((self.position() - from) * self.probe.fps) as u64 + 1;
        let mut latest = None;
        while self.frames_shown < due {
            match session.frames.try_recv() {
                Ok(frame) => {
                    latest = Some(frame);
                    self.frames_shown += 1;
                }
                Err(_) => break,
            }
        }
        latest
    }

    fn ended(&self) -> bool {
        self.started.is_some()
            && self
                .probe
                .duration
                .is_some_and(|duration| self.position() >= duration)
    }
}

enum Backend {
    Audio(AudioFile),
    #[cfg(target_os = "macos")]
    Av(crate::avplayer::AvVideo),
    Ffmpeg(Box<FfmpegVideo>),
}

pub struct PlayerView {
    pub(super) path: PathBuf,
    kind: MediaKind,
    backend: Option<Backend>,
    /// Why nothing plays.
    problem: Option<SharedString>,
    #[cfg(target_os = "macos")]
    surface: Option<objc2_core_foundation::CFRetained<objc2_core_video::CVPixelBuffer>>,
    position: Entity<SliderState>,
    dragging: bool,
    ticker: Option<Task<()>>,
}

fn clock(seconds: f64) -> String {
    let seconds = seconds.max(0.) as u64;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

impl PlayerView {
    pub fn new(
        path: PathBuf,
        kind: MediaKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let position = cx.new(|_| SliderState::new().min(0.).max(1.).step(0.1));
        cx.subscribe_in(
            &position,
            window,
            |this, _, event: &SliderEvent, window, cx| match event {
                SliderEvent::Change(_) => this.dragging = true,
                SliderEvent::Release(value) => {
                    this.dragging = false;
                    this.seek(value.start() as f64, window, cx);
                }
            },
        )
        .detach();
        let mut this = Self {
            path,
            kind,
            backend: None,
            problem: None,
            #[cfg(target_os = "macos")]
            surface: None,
            position,
            dragging: false,
            ticker: None,
        };
        this.open(window, cx);
        this
    }

    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.path.clone();
        let backend = match self.kind {
            MediaKind::Audio => AudioFile::open(path).map(Backend::Audio),
            _ => {
                #[cfg(target_os = "macos")]
                let native = matches!(
                    path.extension()
                        .and_then(|e| e.to_str())
                        .map(str::to_ascii_lowercase)
                        .as_deref(),
                    Some("mp4" | "m4v" | "mov")
                )
                .then(|| crate::avplayer::AvVideo::open(&path))
                .flatten();
                #[cfg(not(target_os = "macos"))]
                let native: Option<Backend> = None;
                match native {
                    #[cfg(target_os = "macos")]
                    Some(video) => Ok(Backend::Av(video)),
                    #[cfg(not(target_os = "macos"))]
                    Some(backend) => Ok(backend),
                    None => Self::open_ffmpeg(path),
                }
            }
        };
        match backend {
            Ok(backend) => self.backend = Some(backend),
            Err(problem) => self.problem = Some(problem.into()),
        }
        // Wait for the first frame and the length, which come in late.
        self.tick(window, cx);
    }

    fn open_ffmpeg(path: PathBuf) -> Result<Backend, String> {
        if ffmpeg::ffmpeg().is_none() {
            return Err(
                "Playing this video needs ffmpeg, which is not installed. It can still open in another app."
                    .into(),
            );
        }
        let probe = ffmpeg::probe(&path)?;
        let mut video = FfmpegVideo {
            path,
            probe,
            session: None,
            speaker: None,
            started: None,
            paused_at: 0.,
            frames_shown: 0,
            frame: None,
            still: false,
        };
        // The first frame, so there is a picture before playing.
        video.show_still(0.)?;
        Ok(Backend::Ffmpeg(Box::new(video)))
    }

    fn is_playing(&self) -> bool {
        match &self.backend {
            Some(Backend::Audio(audio)) => {
                !audio.speaker.player.is_paused() && !audio.speaker.player.empty()
            }
            #[cfg(target_os = "macos")]
            Some(Backend::Av(video)) => video.is_playing(),
            Some(Backend::Ffmpeg(video)) => video.started.is_some(),
            None => false,
        }
    }

    fn position(&self) -> f64 {
        match &self.backend {
            Some(Backend::Audio(audio)) => audio.speaker.player.get_pos().as_secs_f64(),
            #[cfg(target_os = "macos")]
            Some(Backend::Av(video)) => video.position().unwrap_or(0.),
            Some(Backend::Ffmpeg(video)) => video.position(),
            None => 0.,
        }
    }

    fn duration(&self) -> Option<f64> {
        match &self.backend {
            Some(Backend::Audio(audio)) => audio.duration,
            #[cfg(target_os = "macos")]
            Some(Backend::Av(video)) => video.duration(),
            Some(Backend::Ffmpeg(video)) => video.probe.duration,
            None => None,
        }
    }

    pub fn toggle_play(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let playing = self.is_playing();
        let mut problem = None;
        match &mut self.backend {
            Some(Backend::Audio(audio)) => {
                let player = &audio.speaker.player;
                if playing {
                    player.pause();
                } else {
                    // Played to the end: queue it again.
                    if player.empty()
                        && let Err(err) = AudioFile::queue(&audio.path, player)
                    {
                        problem = Some(err);
                    }
                    player.play();
                }
            }
            #[cfg(target_os = "macos")]
            Some(Backend::Av(video)) => {
                if playing {
                    video.pause()
                } else {
                    video.play()
                }
            }
            Some(Backend::Ffmpeg(video)) => {
                if playing {
                    video.stop();
                } else {
                    let from = if video
                        .probe
                        .duration
                        .is_some_and(|d| video.paused_at >= d - 0.1)
                    {
                        0.
                    } else {
                        video.paused_at
                    };
                    if let Err(err) = video.play(from) {
                        problem = Some(err);
                    }
                }
            }
            None => {}
        }
        if let Some(problem) = problem {
            self.problem = Some(problem.into());
        }
        self.tick(window, cx);
        cx.notify();
    }

    fn seek(&mut self, to: f64, window: &mut Window, cx: &mut Context<Self>) {
        let playing = self.is_playing();
        match &mut self.backend {
            Some(Backend::Audio(audio)) => {
                audio
                    .speaker
                    .player
                    .try_seek(Duration::from_secs_f64(to))
                    .ok();
            }
            #[cfg(target_os = "macos")]
            Some(Backend::Av(video)) => video.seek(to),
            Some(Backend::Ffmpeg(video)) => {
                let restarted = if playing {
                    video.play(to)
                } else {
                    video.show_still(to)
                };
                if let Err(err) = restarted {
                    self.problem = Some(err.into());
                }
            }
            None => {}
        }
        self.tick(window, cx);
        cx.notify();
    }

    fn show_ffmpeg_frame(&mut self, frame: Vec<u8>, cx: &mut Context<Self>) {
        let Some(Backend::Ffmpeg(video)) = &mut self.backend else {
            return;
        };
        let (width, height) = video.probe.frame_size();
        let Some(buffer) = image::ImageBuffer::from_raw(width, height, frame) else {
            return;
        };
        let image = Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));
        if let Some(old) = video.frame.replace(image) {
            cx.drop_image(old, None);
        }
    }

    /// Keeps the picture and the position bar moving while playing (and
    /// until a video's first frame and length are known).
    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ticker.is_some() {
            return;
        }
        let interval = match self.kind {
            MediaKind::Audio => Duration::from_millis(200),
            _ => Duration::from_millis(15),
        };
        let started = Instant::now();
        self.ticker = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(interval).await;
                let keep = this
                    .update_in(cx, |this, window, cx| {
                        this.on_tick(started.elapsed(), window, cx)
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
            this.update(cx, |this, _| this.ticker = None).ok();
        }));
    }

    /// One tick; false once there is nothing left to follow.
    fn on_tick(
        &mut self,
        since_start: Duration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut waiting = false;
        match &mut self.backend {
            #[cfg(target_os = "macos")]
            Some(Backend::Av(video)) => {
                if video.failed() {
                    // AVFoundation cannot decode it; ffmpeg may.
                    match Self::open_ffmpeg(self.path.clone()) {
                        Ok(backend) => self.backend = Some(backend),
                        Err(problem) => {
                            self.backend = None;
                            self.problem = Some(problem.into());
                        }
                    }
                    cx.notify();
                    return true;
                }
                if let Some(frame) = video.new_frame() {
                    self.surface = Some(frame);
                }
                waiting = self.surface.is_none() || video.duration().is_none();
            }
            Some(Backend::Ffmpeg(video)) => {
                if video.ended() {
                    video.stop();
                }
                let frame = if video.still {
                    let frame = video
                        .session
                        .as_ref()
                        .and_then(|s| s.frames.try_recv().ok());
                    if frame.is_some() {
                        // Got it; the session has done its job.
                        video.still = false;
                        video.session = None;
                    }
                    waiting = video.still;
                    frame
                } else {
                    video.advance()
                };
                if let Some(frame) = frame {
                    self.show_ffmpeg_frame(frame, cx);
                }
            }
            _ => {}
        }
        let playing = self.is_playing();
        if !self.dragging {
            let duration = self.duration().unwrap_or(0.).max(0.1) as f32;
            let position = (self.position() as f32).min(duration);
            self.position.update(cx, |slider, cx| {
                if slider.max_value() != duration {
                    *slider = SliderState::new().min(0.).max(duration).step(0.1);
                }
                slider.set_value(SliderValue::Single(position), window, cx);
            });
        }
        cx.notify();
        // Give up waiting for a first frame after a while.
        playing || (waiting && since_start < Duration::from_secs(5))
    }

    fn render_picture(&self, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let centered = |child: AnyElement| {
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .items_center()
                .justify_center()
                .p_4()
                .child(child)
                .into_any_element()
        };
        // Pictures fill the space without their own size pushing the
        // controls away.
        let filled = |child: AnyElement| {
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .relative()
                .child(div().absolute().inset_0().p_2().child(child))
                .into_any_element()
        };
        if let Some(problem) = &self.problem {
            return centered(
                div()
                    .max_w(px(420.))
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(problem.clone())
                    .into_any_element(),
            );
        }
        match &self.backend {
            #[cfg(target_os = "macos")]
            Some(Backend::Av(_)) => match &self.surface {
                Some(buffer) => filled(
                    surface(buffer.clone())
                        .size_full()
                        .object_fit(ObjectFit::Contain)
                        .into_any_element(),
                ),
                None => centered(div().into_any_element()),
            },
            Some(Backend::Ffmpeg(video)) => match video.frame.clone() {
                // Painted into exactly the space there is.
                Some(frame) => filled(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            let fitted = ObjectFit::Contain.get_bounds(bounds, frame.size(0));
                            window
                                .paint_image(
                                    bounds,
                                    fitted,
                                    Corners::default(),
                                    frame.clone(),
                                    0,
                                    false,
                                )
                                .ok();
                        },
                    )
                    .size_full()
                    .into_any_element(),
                ),
                None => centered(div().into_any_element()),
            },
            _ => centered(
                v_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_3xl()
                            .text_color(theme.muted_foreground)
                            .child("♪"),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child(crate::app::display_name(&self.path)),
                    )
                    .into_any_element(),
            ),
        }
    }
}

impl Render for PlayerView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let playing = self.is_playing();
        let duration = self.duration();
        let video = self.kind == MediaKind::Video;
        v_flex()
            .size_full()
            .when(video, |this| this.bg(black()))
            .child(self.render_picture(cx))
            .child(
                h_flex()
                    .flex_none()
                    .h_12()
                    .px_3()
                    .gap_3()
                    .bg(theme.background)
                    .border_t_1()
                    .border_color(theme.border)
                    .child(
                        Button::new("play-pause")
                            .small()
                            .primary()
                            .icon(if playing {
                                IconName::Pause
                            } else {
                                IconName::Play
                            })
                            .tooltip(if playing { "Pause" } else { "Play" })
                            .disabled(self.backend.is_none())
                            .on_click(
                                cx.listener(|this, _, window, cx| this.toggle_play(window, cx)),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(clock(self.position())),
                    )
                    .child(div().flex_1().child(Slider::new(&self.position)))
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(duration.map(clock).unwrap_or_else(|| "–:––".into())),
                    ),
            )
    }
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
