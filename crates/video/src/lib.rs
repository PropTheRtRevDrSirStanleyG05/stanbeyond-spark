//! In-game video playback: cutscenes as video files.
//!
//! # v0.1 scope — read this first
//!
//! This crate is the **playback model + decoder seam only**. It does
//! NOT bundle a video decoder, and video playback does NOT work
//! end-to-end in v0.1. What v0.1 delivers:
//!
//! - [`VideoAsset`] — a video file reference (path, format, loop,
//!   volume) as serde data in the project JSON.
//! - [`VideoPlayer`] — a playback state machine
//!   (stopped / playing / paused / finished) with position advancing
//!   on `dt`, loop wrap, seek, and volume. Headless-testable, no GPU.
//! - [`VideoDecoder`] — the trait a real decoder must implement
//!   (`open`, `next_frame` -> RGBA bytes + timestamp, `seek`,
//!   `close`), plus [`MockDecoder`], a test/mock decoder that yields
//!   scripted frames in order so the player + timeline editor can be
//!   built and tested today.
//!
//! What is NOT here: any real decoding of MP4/WebM/AV1. A real
//! backend is a follow-up — see "Real-backend plan" below — and
//! must be wired through [`VideoDecoder`] by the renderer /
//! packaging worker. Do not claim video playback works end-to-end
//! until a real decoder is integrated AND tested with a real file.
//!
//! ## Real-backend plan (documented, not built)
//!
//! Candidates, most permissive licence first:
//! 1. A pure-Rust permissively-licensed decoder (MIT/Apache) for a
//!    single container/codec the engine standardises on (e.g. WebM
//!    + VP9 via a Rust port, or AV1 via `rav1d` — Apache-2.0 —
//!    behind a C FFI the packaging layer builds per platform).
//! 2. Platform decoders via the packaging layer: Android
//!    MediaCodec, Windows Media Foundation, Linux GStreamer/FFmpeg
//!    (note: FFmpeg is LGPL/GPL depending on build flags — only an
//!    LGPL build with dynamic linking is acceptable under the
//!    most-permissive rule; a GPL FFmpeg build is NOT allowed in a
//!    shipped build).
//! 3. Transcode-on-import: the editor converts the user's video to
//!    the engine's one supported format at import time, so the
//!    runtime decoder only ever sees that format.
//!
//! Whichever lands, it implements [`VideoDecoder`] and the player,
//! timeline editor, and cutscene system need no changes.
//!
//! ## Editor seam
//!
//! - Cutscene/timeline editor (item 23, `crates/timeline`): a video
//!   clip row binds to [`VideoAsset`], its play/pause/loop/volume
//!   controls to [`VideoPlayer`], and its preview to
//!   [`VideoDecoder::next_frame`] RGBA frames.
//! - Renderer (not this crate): draws the latest
//!   [`VideoFrame::rgba`] bytes as a fullscreen quad / texture and
//!   advances the player each frame with the real `dt`.

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum VideoError {
    #[error("video file not found: '{0}'")]
    FileNotFound(String),
    #[error("no video decoder is available in v0.1 — a real decoder backend has not been integrated yet (see crates/video/README.md)")]
    DecoderUnavailable,
    #[error("unsupported video format '{0}' (expected mp4, webm, mkv, or mov)")]
    UnsupportedFormat(String),
    #[error("decoder error: {0}")]
    Decoder(String),
    #[error("serde error: {0}")]
    Serde(#[from] serde_json::Error),
}

/// Video container/codec family, from the file extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoFormat {
    Mp4,
    Webm,
    Mkv,
    Mov,
}

impl VideoFormat {
    pub fn from_file_name(file_name: &str) -> Result<Self, VideoError> {
        let lower = file_name.to_ascii_lowercase();
        if lower.ends_with(".mp4") {
            Ok(VideoFormat::Mp4)
        } else if lower.ends_with(".webm") {
            Ok(VideoFormat::Webm)
        } else if lower.ends_with(".mkv") {
            Ok(VideoFormat::Mkv)
        } else if lower.ends_with(".mov") {
            Ok(VideoFormat::Mov)
        } else {
            Err(VideoError::UnsupportedFormat(file_name.to_string()))
        }
    }
}

/// A video file referenced by a cutscene / timeline clip.
/// A reference only — the crate never reads video bytes itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VideoAsset {
    pub id: String,
    /// Project-relative path to the video file, as supplied by the user.
    pub path: String,
    pub format: VideoFormat,
    /// Duration in seconds, if known at import time (0 = unknown).
    #[serde(default)]
    pub duration_secs: f32,
    #[serde(default)]
    pub loop_video: bool,
    /// Volume 0.0–1.0 (clamped on construction / set).
    #[serde(default = "default_volume")]
    pub volume: f32,
}

fn default_volume() -> f32 {
    1.0
}

impl VideoAsset {
    pub fn new(id: impl Into<String>, path: impl Into<String>) -> Result<Self, VideoError> {
        let path = path.into();
        let format = VideoFormat::from_file_name(&path)?;
        Ok(Self { id: id.into(), path, format, duration_secs: 0.0, loop_video: false, volume: 1.0 })
    }
    pub fn with_duration(mut self, secs: f32) -> Self {
        self.duration_secs = secs.max(0.0);
        self
    }
    pub fn with_loop(mut self, loop_video: bool) -> Self {
        self.loop_video = loop_video;
        self
    }
    pub fn with_volume(mut self, volume: f32) -> Self {
        self.volume = volume.clamp(0.0, 1.0);
        self
    }
}

/// Playback state. The editor's transport buttons map 1:1 to these.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackState {
    Stopped,
    Playing,
    Paused,
    Finished,
}

/// One decoded video frame: RGBA bytes + presentation timestamp.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoFrame {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// Presentation timestamp in seconds.
    pub timestamp_secs: f32,
}

impl VideoFrame {
    pub fn expected_len(&self) -> usize {
        (self.width as usize) * (self.height as usize) * 4
    }
    pub fn is_well_formed(&self) -> bool {
        self.rgba.len() == self.expected_len()
    }
}

/// The decoding seam: every real decoder backend implements this.
/// `next_frame` returns the next frame in presentation order, or
/// `None` at end of stream. The player never calls a decoder in
/// v0.1 — the timeline editor uses [`MockDecoder`] instead.
pub trait VideoDecoder {
    fn open(&mut self, path: &str) -> Result<(), VideoError>;
    fn next_frame(&mut self) -> Result<Option<VideoFrame>, VideoError>;
    fn seek(&mut self, timestamp_secs: f32) -> Result<(), VideoError>;
    fn close(&mut self);
    fn duration_secs(&self) -> f32;
    fn is_open(&self) -> bool;
}

/// A scripted mock decoder: yields pre-built frames in order, so
/// the player, timeline editor, and renderer seam can be tested
/// without a real decoder. `open` fails with [`VideoError::FileNotFound`]
/// for paths that do not exist on disk — pass `allow_missing: true`
/// in tests to script frames for a path that has no file.
#[derive(Debug, Default)]
pub struct MockDecoder {
    frames: Vec<VideoFrame>,
    index: usize,
    open_path: Option<String>,
    duration: f32,
    allow_missing: bool,
}

impl MockDecoder {
    /// Build a mock decoder yielding `frames` in order.
    pub fn with_frames(frames: Vec<VideoFrame>) -> Self {
        let duration = frames.last().map(|f| f.timestamp_secs).unwrap_or(0.0);
        Self { frames, index: 0, open_path: None, duration, allow_missing: true }
    }
    /// Build a mock decoder that generates `count` synthetic frames
    /// (2x2 RGBA, timestamp `i / fps`) without any file on disk.
    pub fn synthetic(count: usize, fps: f32) -> Self {
        let frames: Vec<VideoFrame> = (0..count)
            .map(|i| VideoFrame {
                rgba: vec![i as u8; 2 * 2 * 4],
                width: 2,
                height: 2,
                timestamp_secs: i as f32 / fps.max(1.0),
            })
            .collect();
        Self::with_frames(frames)
    }
    pub fn frames_yielded(&self) -> usize {
        self.index
    }
}

impl VideoDecoder for MockDecoder {
    fn open(&mut self, path: &str) -> Result<(), VideoError> {
        if !self.allow_missing && !std::path::Path::new(path).exists() {
            return Err(VideoError::FileNotFound(path.to_string()));
        }
        self.open_path = Some(path.to_string());
        self.index = 0;
        Ok(())
    }
    fn next_frame(&mut self) -> Result<Option<VideoFrame>, VideoError> {
        if self.open_path.is_none() {
            return Err(VideoError::Decoder("mock decoder is not open".to_string()));
        }
        let frame = self.frames.get(self.index).cloned();
        if frame.is_some() {
            self.index += 1;
        }
        Ok(frame)
    }
    fn seek(&mut self, timestamp_secs: f32) -> Result<(), VideoError> {
        if self.open_path.is_none() {
            return Err(VideoError::Decoder("mock decoder is not open".to_string()));
        }
        // First frame at or after the target timestamp.
        self.index = self
            .frames
            .iter()
            .position(|f| f.timestamp_secs >= timestamp_secs)
            .unwrap_or(self.frames.len());
        Ok(())
    }
    fn close(&mut self) {
        self.open_path = None;
        self.index = 0;
    }
    fn duration_secs(&self) -> f32 {
        self.duration
    }
    fn is_open(&self) -> bool {
        self.open_path.is_some()
    }
}

/// A live video playback: asset + state machine + position.
/// Headless: no decoder, no GPU — the renderer feeds frames from a
/// [`VideoDecoder`] and calls [`VideoPlayer::step`] each frame.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoPlayer {
    pub asset: VideoAsset,
    pub state: PlaybackState,
    /// Current playback position in seconds.
    pub position_secs: f32,
    /// Duration in seconds (from the asset, or the decoder once open).
    pub duration_secs: f32,
}

impl VideoPlayer {
    pub fn new(asset: VideoAsset) -> Self {
        let duration = asset.duration_secs;
        Self { asset, state: PlaybackState::Stopped, position_secs: 0.0, duration_secs: duration }
    }
    pub fn play(&mut self) {
        match self.state {
            PlaybackState::Finished => {
                // Restart from the beginning.
                self.position_secs = 0.0;
                self.state = PlaybackState::Playing;
            }
            _ => self.state = PlaybackState::Playing,
        }
    }
    pub fn pause(&mut self) {
        if self.state == PlaybackState::Playing {
            self.state = PlaybackState::Paused;
        }
    }
    pub fn stop(&mut self) {
        self.state = PlaybackState::Stopped;
        self.position_secs = 0.0;
    }
    pub fn seek(&mut self, timestamp_secs: f32) {
        self.position_secs = timestamp_secs.clamp(0.0, self.duration_secs.max(0.0));
        if self.duration_secs > 0.0 && self.position_secs >= self.duration_secs {
            self.state = PlaybackState::Finished;
        } else if self.state == PlaybackState::Finished {
            self.state = PlaybackState::Paused;
        }
    }
    pub fn set_volume(&mut self, volume: f32) {
        self.asset.volume = volume.clamp(0.0, 1.0);
    }
    /// Advance playback by `dt` seconds. Only advances while
    /// playing. At the end: loops back to 0 (keeping the overflow)
    /// when `loop_video` is set, otherwise stops at the duration
    /// and enters `Finished`.
    pub fn step(&mut self, dt: f32) {
        if self.state != PlaybackState::Playing || dt <= 0.0 {
            return;
        }
        self.position_secs += dt;
        if self.duration_secs > 0.0 && self.position_secs >= self.duration_secs {
            if self.asset.loop_video {
                self.position_secs %= self.duration_secs;
            } else {
                self.position_secs = self.duration_secs;
                self.state = PlaybackState::Finished;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset() -> VideoAsset {
        VideoAsset::new("intro", "cutscenes/intro.mp4").unwrap().with_duration(10.0)
    }

    #[test]
    fn state_machine_transitions_are_correct() {
        let mut p = VideoPlayer::new(asset());
        assert_eq!(p.state, PlaybackState::Stopped);
        assert_eq!(p.position_secs, 0.0);
        // Pausing a stopped player is a no-op, not an error.
        p.pause();
        assert_eq!(p.state, PlaybackState::Stopped);
        p.play();
        assert_eq!(p.state, PlaybackState::Playing);
        p.pause();
        assert_eq!(p.state, PlaybackState::Paused);
        p.play();
        assert_eq!(p.state, PlaybackState::Playing);
        p.stop();
        assert_eq!(p.state, PlaybackState::Stopped);
        assert_eq!(p.position_secs, 0.0);
        // Finished -> play restarts from 0.
        p.play();
        p.step(10.0);
        assert_eq!(p.state, PlaybackState::Finished);
        p.play();
        assert_eq!(p.state, PlaybackState::Playing);
        assert_eq!(p.position_secs, 0.0);
    }

    #[test]
    fn position_advances_with_dt_and_pauses_hold_it() {
        let mut p = VideoPlayer::new(asset());
        p.play();
        p.step(2.5);
        assert!((p.position_secs - 2.5).abs() < 1e-6);
        p.step(2.5);
        assert!((p.position_secs - 5.0).abs() < 1e-6);
        p.pause();
        p.step(5.0);
        assert!((p.position_secs - 5.0).abs() < 1e-6, "paused player must not advance");
        p.play();
        p.step(1.0);
        assert!((p.position_secs - 6.0).abs() < 1e-6);
    }

    #[test]
    fn non_looping_player_finishes_at_duration() {
        let mut p = VideoPlayer::new(asset());
        p.play();
        p.step(9.9);
        assert_eq!(p.state, PlaybackState::Playing);
        p.step(0.2);
        assert_eq!(p.state, PlaybackState::Finished);
        assert!((p.position_secs - 10.0).abs() < 1e-6);
        // Finished player does not advance further.
        p.step(5.0);
        assert!((p.position_secs - 10.0).abs() < 1e-6);
    }

    #[test]
    fn loop_wraps_with_overflow_kept() {
        let a = asset().with_loop(true);
        let mut p = VideoPlayer::new(a);
        p.play();
        p.step(10.5);
        assert_eq!(p.state, PlaybackState::Playing);
        assert!((p.position_secs - 0.5).abs() < 1e-6, "loop wrap keeps overflow, got {}", p.position_secs);
        p.step(19.5);
        assert!((p.position_secs - 0.0).abs() < 1e-6, "two loops land on 0, got {}", p.position_secs);
    }

    #[test]
    fn seek_clamps_and_marks_finished_at_end() {
        let mut p = VideoPlayer::new(asset());
        p.play();
        p.seek(4.0);
        assert!((p.position_secs - 4.0).abs() < 1e-6);
        p.seek(999.0);
        assert!((p.position_secs - 10.0).abs() < 1e-6);
        assert_eq!(p.state, PlaybackState::Finished);
        p.seek(2.0);
        assert_eq!(p.state, PlaybackState::Paused, "seeking back from Finished un-finishes");
        p.seek(-5.0);
        assert!((p.position_secs - 0.0).abs() < 1e-6);
    }

    #[test]
    fn mock_decoder_yields_frames_in_order_and_seeks() {
        let mut d = MockDecoder::synthetic(5, 10.0); // timestamps 0.0..0.4
        assert!(!d.is_open());
        assert!(d.next_frame().is_err(), "not open yet");
        d.open("cutscenes/intro.mp4").unwrap();
        assert!(d.is_open());
        let mut stamps = Vec::new();
        while let Some(f) = d.next_frame().unwrap() {
            assert!(f.is_well_formed());
            stamps.push(f.timestamp_secs);
        }
        assert_eq!(stamps, vec![0.0, 0.1, 0.2, 0.3, 0.4]);
        assert_eq!(d.frames_yielded(), 5);
        assert!(d.next_frame().unwrap().is_none(), "end of stream");
        d.seek(0.25).unwrap();
        let f = d.next_frame().unwrap().unwrap();
        assert!((f.timestamp_secs - 0.3).abs() < 1e-6, "seek lands on first frame >= target");
        d.close();
        assert!(!d.is_open());
    }

    #[test]
    fn missing_file_returns_clean_error() {
        // Strict mock: allow_missing=false rejects a path with no file.
        let mut d = MockDecoder { allow_missing: false, ..MockDecoder::default() };
        assert!(matches!(
            d.open("cutscenes/does-not-exist.mp4"),
            Err(VideoError::FileNotFound(_))
        ));
        // And the asset constructor rejects an unsupported extension.
        assert!(matches!(
            VideoAsset::new("x", "clip.avi"),
            Err(VideoError::UnsupportedFormat(_))
        ));
        assert_eq!(VideoFormat::from_file_name("CLIP.WEBM").unwrap(), VideoFormat::Webm);
    }

    #[test]
    fn volume_clamps_and_asset_serde_round_trips() {
        let a = VideoAsset::new("intro", "cutscenes/intro.mp4").unwrap().with_volume(2.5).with_loop(true);
        assert!((a.volume - 1.0).abs() < 1e-6, "volume clamps to 1.0");
        let mut p = VideoPlayer::new(a);
        p.set_volume(-1.0);
        assert!((p.asset.volume - 0.0).abs() < 1e-6, "volume clamps to 0.0");
        let json = serde_json::to_string(&p.asset).unwrap();
        let back: VideoAsset = serde_json::from_str(&json).unwrap();
        assert_eq!(p.asset, back);
        let json = serde_json::to_string(&PlaybackState::Playing).unwrap();
        assert_eq!(json, "\"playing\"");
    }
}
