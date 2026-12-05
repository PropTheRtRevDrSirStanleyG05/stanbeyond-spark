//! Browser-native video decoding (V10).
//!
//! `ffmpeg_cli` is compiled out on wasm and no wasm `VideoDecoder`
//! existed. This module is the browser-native backend: an offscreen
//! [`HtmlVideoElement`] decodes (the browser's own codecs — no FFmpeg,
//! no WASM codec build), and each presented frame is read back through
//! a 2D canvas (`drawImage` + `getImageData`) into an RGBA
//! [`VideoFrame`](super::VideoFrame).
//!
//! # Why polling, not `VideoDecoder`
//!
//! Browser decoding is asynchronous: `currentTime` seeks and frame
//! presentation complete on the browser's schedule, and web-sys 0.3.107
//! exposes no `requestVideoFrameCallback`. A synchronous
//! [`VideoDecoder`](super::VideoDecoder) cannot honestly return "the
//! next frame" on demand, so the web backend is a [`FrameSampler`]
//! instead: [`WebVideoSession`] polls `sample()` once per tick, keeps
//! the latest sampled frame at or before the playhead, and treats
//! "no new frame yet" as distinct from end-of-stream (the element's
//! `ended()` flag). Hosts must use `WebVideoSession`, not
//! `VideoPlaybackSession`, for web video.
//!
//! # Status — honest
//!
//! * `cargo check --target wasm32-unknown-unknown` (compiles the
//!   web-sys glue).
//! * Host unit tests cover the session's PTS promotion / polling /
//!   seek logic through a scripted [`FrameSampler`] mock.
//! * **Browser-load proof is NOT done here** — there is no browser in
//!   this environment. Nobody has loaded the wasm build, opened a
//!   video element, or seen a frame come back from a canvas yet. The
//!   first real check must be a browser run with a real MP4/WebM.
//!
//! # Host integration sketch
//!
//! ```ignore
//! let mut session = WebVideoSession::new(
//!     VideoPlayer::new(asset),
//!     HtmlVideoDecoder::new(),
//! );
//! session.open()?;              // sets element src, preloads
//! session.play();               // element.play()
//! // once per animation frame:
//! session.step(dt)?;            // polls one sample, promotes by PTS
//! let frame = session.latest_frame(); // -> renderer texture upload
//! ```

use super::{VideoError, VideoFrame, VideoPlayer};
use std::collections::VecDeque;

/// One presented frame, sampled from a browser video element.
pub trait FrameSampler {
    fn open(&mut self, path: &str) -> Result<(), VideoError>;
    /// The currently presented frame, if a *new* one is available since
    /// the last call. `Ok(None)` means "no new frame yet" — NOT end of
    /// stream; poll again next tick. End of stream is reported by
    /// [`FrameSampler::is_ended`].
    fn sample(&mut self) -> Result<Option<VideoFrame>, VideoError>;
    fn seek_to(&mut self, timestamp_secs: f32) -> Result<(), VideoError>;
    fn play(&mut self);
    fn pause(&mut self);
    fn duration_secs(&self) -> f32;
    fn is_open(&self) -> bool;
    /// True when the element has played to the end.
    fn is_ended(&self) -> bool;
    fn close(&mut self);
}

/// Polling playback session over a [`FrameSampler`]. Mirrors the
/// synchronous [`VideoPlaybackSession`](super::VideoPlaybackSession)
/// transport API (play / pause / stop / seek / step / latest_frame)
/// with one difference: frames arrive when the browser presents them,
/// so `step` promotes whatever has been sampled so far and never
/// blocks waiting for decode.
pub struct WebVideoSession<S: FrameSampler> {
    player: VideoPlayer,
    sampler: S,
    latest_frame: Option<VideoFrame>,
    pending: VecDeque<VideoFrame>,
    open: bool,
}

impl<S: FrameSampler> WebVideoSession<S> {
    pub fn new(player: VideoPlayer, sampler: S) -> Self {
        Self {
            player,
            sampler,
            latest_frame: None,
            pending: VecDeque::new(),
            open: false,
        }
    }

    /// Open the player's asset through the sampler.
    pub fn open(&mut self) -> Result<(), VideoError> {
        self.player.stop();
        self.latest_frame = None;
        self.pending.clear();
        self.open = false;
        let path = self.player.asset.path.clone();
        self.sampler.open(&path)?;
        self.open = true;
        Ok(())
    }

    pub fn play(&mut self) {
        self.player.play();
        if self.open {
            self.sampler.play();
        }
    }

    pub fn pause(&mut self) {
        self.player.pause();
        if self.open {
            self.sampler.pause();
        }
    }

    pub fn stop(&mut self) -> Result<(), VideoError> {
        self.player.stop();
        self.latest_frame = None;
        self.pending.clear();
        if self.open {
            self.sampler.pause();
            self.sampler.seek_to(0.0)?;
        }
        Ok(())
    }

    /// Seek to the clamped playhead; the displayed frame is the latest
    /// sampled frame at or before it (re-sampled after the seek).
    pub fn seek(&mut self, timestamp_secs: f32) -> Result<(), VideoError> {
        self.player.seek(timestamp_secs);
        self.latest_frame = None;
        self.pending.clear();
        if self.open {
            self.sampler.seek_to(self.player.position_secs)?;
        }
        Ok(())
    }

    /// Advance playback by host time and promote sampled frames due at
    /// the playhead. Never blocks. Loop wrap seeks the sampler to 0.
    pub fn step(&mut self, dt: f32) -> Result<(), VideoError> {
        if self.open {
            let duration = self.sampler.duration_secs();
            if self.player.duration_secs == 0.0 && duration > 0.0 {
                self.player.duration_secs = duration;
                self.player.asset.duration_secs = duration;
            }
        }
        let previous_position = self.player.position_secs;
        self.player.step(dt);
        if self.player.position_secs < previous_position && self.open {
            self.sampler.seek_to(0.0)?;
            self.pending.clear();
            self.latest_frame = None;
        }
        if self.open {
            if let Some(frame) = self.sampler.sample()? {
                if !frame.is_well_formed() || !frame.timestamp_secs.is_finite() {
                    return Err(VideoError::Decoder(
                        "browser sampler returned a malformed frame".to_string(),
                    ));
                }
                self.pending.push_back(frame);
            }
        }
        let playhead = self.player.position_secs;
        while self
            .pending
            .front()
            .is_some_and(|frame| frame.timestamp_secs <= playhead)
        {
            self.latest_frame = self.pending.pop_front();
        }
        Ok(())
    }

    pub fn latest_frame(&self) -> Option<&VideoFrame> {
        self.latest_frame.as_ref()
    }

    pub fn player(&self) -> &VideoPlayer {
        &self.player
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// True when the element ended and no sampled frame is still due.
    pub fn is_ended(&self) -> bool {
        self.open
            && self.sampler.is_ended()
            && self.pending.is_empty()
            && self.player.state == super::PlaybackState::Finished
    }

    pub fn close(&mut self) {
        self.sampler.close();
        self.open = false;
        self.player.stop();
        self.latest_frame = None;
        self.pending.clear();
    }
}

/// Browser-native [`FrameSampler`]: offscreen `HTMLVideoElement` +
/// canvas readback. Wasm only.
#[cfg(target_family = "wasm")]
pub struct HtmlVideoDecoder {
    video: Option<web_sys::HtmlVideoElement>,
    canvas: Option<web_sys::HtmlCanvasElement>,
    context: Option<web_sys::CanvasRenderingContext2d>,
    path: Option<String>,
    last_sampled_pts: f32,
    width: u32,
    height: u32,
}

#[cfg(target_family = "wasm")]
impl HtmlVideoDecoder {
    pub fn new() -> Self {
        Self {
            video: None,
            canvas: None,
            context: None,
            path: None,
            last_sampled_pts: f32::NEG_INFINITY,
            width: 0,
            height: 0,
        }
    }

    fn element(&self) -> Result<&web_sys::HtmlVideoElement, VideoError> {
        self.video.as_ref().ok_or_else(|| {
            VideoError::Decoder("HTML video decoder is not open".to_string())
        })
    }

    /// Read the currently presented frame into RGBA, if a new one is
    /// available since the last sample.
    fn read_presented_frame(&mut self) -> Result<Option<VideoFrame>, VideoError> {
        // Clone the JS handle so the borrow of `self.video` ends here;
        // the canvas is resized below, which mutates `self`.
        let video = self.element()?.clone();
        // HAVE_CURRENT_DATA (2): a frame is available to draw.
        if video.ready_state() < 2 {
            return Ok(None);
        }
        if video.ended() {
            return Ok(None);
        }
        let pts = video.current_time() as f32;
        if !pts.is_finite() || pts <= self.last_sampled_pts {
            return Ok(None);
        }
        let width = video.video_width();
        let height = video.video_height();
        if width == 0 || height == 0 {
            return Ok(None);
        }
        let canvas = self.canvas.as_ref().ok_or_else(|| {
            VideoError::Decoder("HTML video decoder has no canvas".to_string())
        })?;
        let context = self.context.as_ref().ok_or_else(|| {
            VideoError::Decoder("HTML video decoder has no 2D context".to_string())
        })?;
        if self.width != width || self.height != height {
            canvas.set_width(width);
            canvas.set_height(height);
            self.width = width;
            self.height = height;
        }
        context
            .draw_image_with_html_video_element_and_dw_and_dh(
                &video,
                0.0,
                0.0,
                width as f64,
                height as f64,
            )
            .map_err(|_| {
                VideoError::Decoder("canvas drawImage of the video frame failed".to_string())
            })?;
        let image_data = context
            .get_image_data(0.0, 0.0, width as f64, height as f64)
            .map_err(|_| {
                VideoError::Decoder("canvas readback of the video frame failed".to_string())
            })?;
        let rgba: Vec<u8> = image_data.data().0;
        if rgba.len() != (width as usize) * (height as usize) * 4 {
            return Err(VideoError::Decoder(
                "canvas readback returned an unexpected byte count".to_string(),
            ));
        }
        self.last_sampled_pts = pts;
        Ok(Some(VideoFrame {
            rgba,
            width,
            height,
            timestamp_secs: pts,
        }))
    }
}

#[cfg(target_family = "wasm")]
impl Default for HtmlVideoDecoder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(target_family = "wasm")]
impl FrameSampler for HtmlVideoDecoder {
    fn open(&mut self, path: &str) -> Result<(), VideoError> {
        use wasm_bindgen::JsCast;
        self.close();
        if path.is_empty() {
            return Err(VideoError::FileNotFound(path.to_string()));
        }
        // `HtmlVideoElement::new` / `HtmlCanvasElement::new` do not
        // exist in web-sys: elements are created through the document.
        let window = web_sys::window()
            .ok_or_else(|| VideoError::Decoder("no browser window".to_string()))?;
        let document = window
            .document()
            .ok_or_else(|| VideoError::Decoder("no browser document".to_string()))?;
        let video = document
            .create_element("video")
            .map_err(|_| {
                VideoError::Decoder("could not create an HTMLVideoElement".to_string())
            })?
            .dyn_into::<web_sys::HtmlVideoElement>()
            .map_err(|_| {
                VideoError::Decoder("created element is not an HTMLVideoElement".to_string())
            })?;
        let canvas = document
            .create_element("canvas")
            .map_err(|_| {
                VideoError::Decoder("could not create a canvas for video readback".to_string())
            })?
            .dyn_into::<web_sys::HtmlCanvasElement>()
            .map_err(|_| {
                VideoError::Decoder("created element is not an HTMLCanvasElement".to_string())
            })?;
        let context = canvas
            .get_context("2d")
            .map_err(|_| {
                VideoError::Decoder("could not get a 2D canvas context".to_string())
            })?
            .ok_or_else(|| {
                VideoError::Decoder("2D canvas context is unavailable".to_string())
            })?
            .dyn_into::<web_sys::CanvasRenderingContext2d>()
            .map_err(|_| {
                VideoError::Decoder("canvas context is not a 2D context".to_string())
            })?;
        // Muted so programmatic play() is not blocked by autoplay policy;
        // the video track's own audio is out of scope for this sampler
        // (web audio is routed through the page's audio, not this crate).
        video.set_muted(true);
        video.set_preload("auto");
        video.set_src(path);
        video.load();
        self.video = Some(video);
        self.canvas = Some(canvas);
        self.context = Some(context);
        self.path = Some(path.to_string());
        self.last_sampled_pts = f32::NEG_INFINITY;
        self.width = 0;
        self.height = 0;
        Ok(())
    }

    fn sample(&mut self) -> Result<Option<VideoFrame>, VideoError> {
        if self.video.is_none() {
            return Err(VideoError::Decoder(
                "HTML video decoder is not open".to_string(),
            ));
        }
        self.read_presented_frame()
    }

    fn seek_to(&mut self, timestamp_secs: f32) -> Result<(), VideoError> {
        let video = self.element()?;
        if !timestamp_secs.is_finite() {
            return Err(VideoError::Decoder(
                "seek timestamp must be finite".to_string(),
            ));
        }
        video.set_current_time(timestamp_secs.max(0.0) as f64);
        // Force the next sample to be taken even if the new time equals
        // the last sampled pts (a seek re-presents the same timestamp).
        self.last_sampled_pts = f32::NEG_INFINITY;
        Ok(())
    }

    fn play(&mut self) {
        if let Some(video) = self.video.as_ref() {
            // The promise rejects when autoplay policy blocks playback;
            // a rejected play leaves the element paused and the session
            // keeps polling — it surfaces as "no new frames", never a
            // panic. Muted playback (set in open) is allowed.
            let _ = video.play();
        }
    }

    fn pause(&mut self) {
        if let Some(video) = self.video.as_ref() {
            let _ = video.pause();
        }
    }

    fn duration_secs(&self) -> f32 {
        self.video
            .as_ref()
            .map(|video| video.duration() as f32)
            .filter(|duration| duration.is_finite() && *duration > 0.0)
            .unwrap_or(0.0)
    }

    fn is_open(&self) -> bool {
        self.video.is_some()
    }

    fn is_ended(&self) -> bool {
        self.video.as_ref().is_some_and(|video| video.ended())
    }

    fn close(&mut self) {
        if let Some(video) = self.video.take() {
            let _ = video.pause();
            let _ = video.remove_attribute("src");
            video.load();
        }
        self.canvas = None;
        self.context = None;
        self.path = None;
        self.last_sampled_pts = f32::NEG_INFINITY;
        self.width = 0;
        self.height = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{VideoAsset, VideoPlayer};

    /// Scripted sampler: returns one frame per `sample` call until the
    /// script is exhausted, then `None` (no new frame yet). A `ready`
    /// countdown models the browser not having presented a frame yet.
    /// Mirrors the real sampler: a paused element presents nothing new,
    /// and a frame is never returned twice (pts dedupe).
    struct MockSampler {
        frames: Vec<VideoFrame>,
        index: usize,
        not_ready_calls: usize,
        duration_secs: f32,
        ended: bool,
        opened: bool,
        played: bool,
        last_pts: f32,
    }

    impl MockSampler {
        fn new(frames: Vec<VideoFrame>, not_ready_calls: usize) -> Self {
            let duration = frames.last().map(|f| f.timestamp_secs).unwrap_or(0.0);
            Self {
                frames,
                index: 0,
                not_ready_calls,
                duration_secs: duration,
                ended: false,
                opened: false,
                played: false,
                last_pts: f32::NEG_INFINITY,
            }
        }
    }

    impl FrameSampler for MockSampler {
        fn open(&mut self, path: &str) -> Result<(), VideoError> {
            if path.is_empty() {
                return Err(VideoError::FileNotFound(path.to_string()));
            }
            self.opened = true;
            self.index = 0;
            Ok(())
        }
        fn sample(&mut self) -> Result<Option<VideoFrame>, VideoError> {
            if !self.opened {
                return Err(VideoError::Decoder("sampler is not open".to_string()));
            }
            if !self.played {
                return Ok(None);
            }
            if self.not_ready_calls > 0 {
                self.not_ready_calls -= 1;
                return Ok(None);
            }
            let frame = self.frames.get(self.index).cloned();
            match frame {
                Some(frame) if frame.timestamp_secs > self.last_pts => {
                    self.last_pts = frame.timestamp_secs;
                    self.index += 1;
                    Ok(Some(frame))
                }
                Some(_) => Ok(None),
                None => {
                    self.ended = true;
                    Ok(None)
                }
            }
        }
        fn seek_to(&mut self, timestamp_secs: f32) -> Result<(), VideoError> {
            self.index = self
                .frames
                .iter()
                .position(|f| f.timestamp_secs >= timestamp_secs)
                .unwrap_or(self.frames.len());
            self.ended = false;
            self.last_pts = f32::NEG_INFINITY;
            Ok(())
        }
        fn play(&mut self) {
            self.played = true;
        }
        fn pause(&mut self) {
            self.played = false;
        }
        fn duration_secs(&self) -> f32 {
            self.duration_secs
        }
        fn is_open(&self) -> bool {
            self.opened
        }
        fn is_ended(&self) -> bool {
            self.ended
        }
        fn close(&mut self) {
            self.opened = false;
        }
    }

    fn frames() -> Vec<VideoFrame> {
        [0.0, 0.4, 0.9]
            .into_iter()
            .enumerate()
            .map(|(index, timestamp_secs)| VideoFrame {
                rgba: vec![index as u8; 4],
                width: 1,
                height: 1,
                timestamp_secs,
            })
            .collect()
    }

    #[test]
    fn web_session_promotes_sampled_frames_by_pts_and_tolerates_not_ready() {
        let asset = VideoAsset::new("intro", "cutscenes/intro.mp4").unwrap();
        let mut session = WebVideoSession::new(
            VideoPlayer::new(asset),
            MockSampler::new(frames(), 2),
        );
        session.open().unwrap();
        session.play();
        // Two ticks with no frame presented yet: no frame, no error.
        session.step(0.1).unwrap();
        assert!(session.latest_frame().is_none());
        session.step(0.1).unwrap();
        assert!(session.latest_frame().is_none());
        // Third tick samples frame 0.0; playhead is 0.2, so it promotes.
        session.step(0.1).unwrap();
        assert_eq!(session.latest_frame().unwrap().timestamp_secs, 0.0);
        // Next sample (0.4) is ahead of the 0.3 playhead: held pending.
        session.step(0.05).unwrap();
        assert_eq!(session.latest_frame().unwrap().timestamp_secs, 0.0);
        // Playhead reaches 0.4: pending promotes.
        session.step(0.1).unwrap();
        assert_eq!(session.latest_frame().unwrap().timestamp_secs, 0.4);
        // Duration was picked up from the sampler.
        assert!((session.player().duration_secs - 0.9).abs() < 1e-6);
        session.close();
        assert!(!session.is_open());
    }

    #[test]
    fn web_session_seek_resamples_from_the_new_playhead() {
        let asset = VideoAsset::new("intro", "cutscenes/intro.mp4").unwrap();
        let mut session = WebVideoSession::new(
            VideoPlayer::new(asset),
            MockSampler::new(frames(), 0),
        );
        session.open().unwrap();
        session.play();
        // One sample per step: first step presents frame 0.0 …
        session.step(0.5).unwrap();
        assert_eq!(session.latest_frame().unwrap().timestamp_secs, 0.0);
        // … second step presents 0.4, which the 0.5 playhead promotes.
        session.step(0.0).unwrap();
        assert_eq!(session.latest_frame().unwrap().timestamp_secs, 0.4);
        session.seek(0.0).unwrap();
        session.step(0.0).unwrap();
        assert_eq!(session.latest_frame().unwrap().timestamp_secs, 0.0);
        session.seek(0.9).unwrap();
        session.step(0.0).unwrap();
        assert_eq!(session.latest_frame().unwrap().timestamp_secs, 0.9);
        session.close();
    }

    #[test]
    fn web_session_pause_holds_the_playhead_and_the_frame() {
        let asset = VideoAsset::new("intro", "cutscenes/intro.mp4").unwrap();
        let mut session = WebVideoSession::new(
            VideoPlayer::new(asset),
            MockSampler::new(frames(), 0),
        );
        session.open().unwrap();
        session.play();
        session.step(0.5).unwrap();
        session.step(0.0).unwrap();
        assert_eq!(session.latest_frame().unwrap().timestamp_secs, 0.4);
        session.pause();
        // Paused: the sampler presents nothing new and the playhead holds.
        session.step(1.0).unwrap();
        assert_eq!(session.player().position_secs, 0.5);
        assert_eq!(session.latest_frame().unwrap().timestamp_secs, 0.4);
        session.close();
    }
}
