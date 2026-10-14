//! macOS only: video through AVFoundation, which plays what QuickTime
//! plays (mp4, mov) with hardware decoding and its own sound. Frames come
//! out as pixel buffers that GPUI draws directly.

use std::path::Path;

use objc2::AnyThread as _;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_av_foundation::{AVPlayer, AVPlayerItem, AVPlayerItemStatus, AVPlayerItemVideoOutput};
use objc2_core_foundation::{CFRetained, CFString};
use objc2_core_media::{CMTime, CMTimeFlags};
use objc2_core_video::{
    CVPixelBuffer, kCVPixelBufferMetalCompatibilityKey, kCVPixelBufferPixelFormatTypeKey,
    kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
};
use objc2_foundation::{NSDictionary, NSNumber, NSString, NSURL};

pub struct AvVideo {
    player: Retained<AVPlayer>,
    item: Retained<AVPlayerItem>,
    output: Retained<AVPlayerItemVideoOutput>,
}

/// CoreFoundation strings are Foundation strings, so the CoreVideo keys can
/// key an `NSDictionary`.
fn ns(key: &CFString) -> &NSString {
    // SAFETY: CFString and NSString are toll-free bridged.
    unsafe { &*(key as *const CFString).cast::<NSString>() }
}

fn seconds(time: CMTime) -> Option<f64> {
    let flags = time.flags;
    (flags.contains(CMTimeFlags::Valid) && !flags.contains(CMTimeFlags::Indefinite))
        .then(|| unsafe { time.seconds() })
        .filter(|seconds| seconds.is_finite())
}

impl AvVideo {
    /// `None` off the main thread.
    pub fn open(path: &Path) -> Option<Self> {
        let mtm = MainThreadMarker::new()?;
        let path = NSString::from_str(&path.to_string_lossy());
        // SAFETY: plain AVFoundation calls on the main thread with owned
        // arguments; the output asks for the pixel format GPUI draws.
        unsafe {
            let url = NSURL::fileURLWithPath(&path);
            let item = AVPlayerItem::playerItemWithURL(&url, mtm);
            let format = NSNumber::new_u32(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange);
            let metal = NSNumber::new_bool(true);
            let attributes = NSDictionary::<NSString, AnyObject>::from_slices(
                &[
                    ns(kCVPixelBufferPixelFormatTypeKey),
                    ns(kCVPixelBufferMetalCompatibilityKey),
                ],
                &[&format, &metal],
            );
            let output = AVPlayerItemVideoOutput::initWithPixelBufferAttributes(
                AVPlayerItemVideoOutput::alloc(),
                Some(&attributes),
            );
            item.addOutput(&output);
            let player = AVPlayer::playerWithPlayerItem(Some(&item), mtm);
            Some(Self {
                player,
                item,
                output,
            })
        }
    }

    pub fn play(&self) {
        // Played to the end: start over.
        if let (Some(position), Some(duration)) = (self.position(), self.duration())
            && position >= duration - 0.05
        {
            self.seek(0.);
        }
        unsafe { self.player.play() }
    }

    pub fn pause(&self) {
        unsafe { self.player.pause() }
    }

    pub fn is_playing(&self) -> bool {
        unsafe { self.player.rate() > 0. }
    }

    pub fn failed(&self) -> bool {
        unsafe { self.item.status() == AVPlayerItemStatus::Failed }
    }

    pub fn position(&self) -> Option<f64> {
        seconds(unsafe { self.item.currentTime() })
    }

    pub fn duration(&self) -> Option<f64> {
        seconds(unsafe { self.item.duration() })
    }

    pub fn seek(&self, to: f64) {
        unsafe { self.player.seekToTime(CMTime::with_seconds(to, 600)) }
    }

    /// The frame for now, when it changed since the last call.
    pub fn new_frame(&self) -> Option<CFRetained<CVPixelBuffer>> {
        unsafe {
            let now = self.item.currentTime();
            if !self.output.hasNewPixelBufferForItemTime(now) {
                return None;
            }
            let buffer = self
                .output
                .copyPixelBufferForItemTime_itemTimeForDisplay(now, std::ptr::null_mut())?;
            // Same +1 reference, in the wrapper GPUI takes.
            let raw = std::ptr::NonNull::new(Retained::into_raw(buffer))?;
            Some(CFRetained::from_raw(raw))
        }
    }
}

impl Drop for AvVideo {
    fn drop(&mut self) {
        self.pause();
    }
}
