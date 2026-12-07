//! In-game video playback: cutscenes as video files.
//!
//! # v0.1 scope — read this first
//!
//! This crate provides the playback model, a decoder-synchronized
//! [`VideoPlaybackSession`], and a decoder seam. It does not bundle FFmpeg.
//! On native non-WASM targets, [`FfmpegCliDecoder`] uses system-installed
//! `ffmpeg` and `ffprobe` to decode real frames. The native renderer can
//! composite a supplied frame, and the desktop GPUI editor has a native
//! preview panel driven by the editor's transport controller. Android has
//! a MediaCodec backend ([`MediaCodecDecoder`]); Web has a browser-native
//! sampler ([`web::HtmlVideoDecoder`] + [`web::WebVideoSession`]).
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
//! - [`FfmpegCliDecoder`] — an optional native backend using installed
//!   FFmpeg executables; it is not bundled with the engine.
//! - [`worker::AsyncPlaybackSession`] — the same transport over a
//!   background decode thread: `step` never blocks on decode, seeks
//!   use ffmpeg input seeking (`-ss` + `-copyts`) instead of a full
//!   rescan.
//! - [`audio`] — audio-track extraction ([`audio::VideoAudioSource`],
//!   implemented by the FFmpeg backend) and [`audio::VideoAudioSync`],
//!   which drives an [`audio::AudioSink`] from the session clock.
//!   The Kira-backed sink ([`audio::KiraAudioSink`], feature
//!   `native-audio`) routes through the existing `sfx` crate's
//!   `KiraAudioOutput`.
//! - [`timeline::VideoTimelineBinding`] /
//!   [`timeline::TimelineVideoDriver`] — bind timeline rows to video
//!   assets and drive a session from timeline time (the timeline crate
//!   itself is untouched).
//!
//! The native backend decodes formats supported by the installed FFmpeg
//! build. [`VideoPlaybackSession`] advances the player and selects frames
//! by presentation timestamp. Native callers can pass its latest frame to
//! the renderer. Synchronous session decoding happens on the calling
//! thread — hosts that cannot tolerate that should use
//! [`worker::AsyncPlaybackSession`].
//!
//! ## Platform status (Phase 2b)
//!
//! * Native: FFmpeg CLI decode + fast seeks + audio extraction +
//!   background decode worker. Verified with generated MP4s.
//! * Android: MediaCodec backend exists ([`MediaCodecDecoder`] over
//!   `AMediaExtractor` + `AMediaCodec`, YUV420→RGBA in-crate).
//!   Compile-checked for `aarch64-linux-android`; **never run on a
//!   phone** — do not claim Android playback works until it does.
//! * Web: browser-native `HTMLVideoElement` + canvas readback
//!   ([`web::HtmlVideoDecoder`]) behind the polling
//!   [`web::WebVideoSession`]. `cargo check` for wasm32 passes and the
//!   session logic is unit-tested; **browser-load proof is not done**
//!   (no browser here).
//!
//! ## Editor seam
//!
//! - Cutscene/timeline editor (item 23, `crates/timeline`): the native
//!   GPUI preview panel already drives a `VideoPreviewController` and
//!   displays its PTS-selected frames; timeline rows bind to
//!   [`VideoAsset`] through [`timeline::VideoTimelineBinding`] (see
//!   that module's insertion spec).
//! - Native renderer: `Renderer::render_presented_with_video` and
//!   `render_to_image_with_video` draw the supplied latest frame as a
//!   fullscreen texture over the scene. The host still owns session
//!   timing and the choice to display a frame; audio is owned by
//!   [`audio::VideoAudioSync`].

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub mod audio;
pub mod timeline;
pub mod worker;
#[cfg(any(target_os = "android", test))]
mod android;
#[cfg(any(target_os = "android", test))]
pub use android::{
    CodecPipeline, DecodedSample, MediaCodecDecoder, VideoStreamInfo, yuv420_to_rgba,
};
#[cfg(target_os = "android")]
pub use android::{AndroidDecoder, NdkPipeline};
#[cfg(test)]
pub use android::ScriptedPipeline;
pub mod web;

pub use audio::{AudioSink, AudioTrack, VideoAudioSource, VideoAudioSync};
#[cfg(all(feature = "native-audio", not(target_family = "wasm")))]
pub use audio::KiraAudioSink;
pub use timeline::{TimelineVideoDriver, VideoTimelineBinding};
pub use worker::AsyncPlaybackSession;

#[cfg(not(target_family = "wasm"))]
mod ffmpeg_cli;
#[cfg(not(target_family = "wasm"))]
pub use ffmpeg_cli::{FfmpegCliDecoder, AUDIO_SAMPLE_RATE};

#[derive(Debug, Error)]
pub enum VideoError {
    #[error("video file not found: '{0}'")]
    FileNotFound(String),
    #[error("native FFmpeg decoder is unavailable; install ffmpeg and ffprobe or provide another VideoDecoder backend")]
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
/// The model stores a reference; a decoder backend opens the source bytes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VideoAsset {
    pub id: String,
    /// Project-relative path to the video file, as supplied by the user.
    pub path: String,
    pub format: VideoFormat,
    /// Duration in seconds, if known at import time (0 = unknown).
    #[serde(default, deserialize_with = "deserialize_nonnegative_finite_seconds")]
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

fn deserialize_nonnegative_finite_seconds<'de, D>(deserializer: D) -> Result<f32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let seconds = f32::deserialize(deserializer)?;
    if seconds.is_finite() && seconds >= 0.0 {
        Ok(seconds)
    } else {
        Err(serde::de::Error::custom(
            "duration must be finite and non-negative",
        ))
    }
}

impl VideoAsset {
    pub fn new(id: impl Into<String>, path: impl Into<String>) -> Result<Self, VideoError> {
        let path = path.into();
        let format = VideoFormat::from_file_name(&path)?;
        Ok(Self {
            id: id.into(),
            path,
            format,
            duration_secs: 0.0,
            loop_video: false,
            volume: 1.0,
        })
    }
    pub fn with_duration(mut self, secs: f32) -> Self {
        self.duration_secs = if secs.is_finite() { secs.max(0.0) } else { 0.0 };
        self
    }
    pub fn with_loop(mut self, loop_video: bool) -> Self {
        self.loop_video = loop_video;
        self
    }
    pub fn with_volume(mut self, volume: f32) -> Self {
        self.volume = if volume.is_finite() {
            volume.clamp(0.0, 1.0)
        } else {
            0.0
        };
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
    fn checked_expected_len(&self) -> Option<usize> {
        (self.width as usize)
            .checked_mul(self.height as usize)?
            .checked_mul(4)
    }

    pub fn expected_len(&self) -> usize {
        self.checked_expected_len().unwrap_or(usize::MAX)
    }
    pub fn is_well_formed(&self) -> bool {
        self.checked_expected_len()
            .is_some_and(|expected_len| self.rgba.len() == expected_len)
    }
}

/// The decoding seam: every real decoder backend implements this.
/// `next_frame` returns the next frame in presentation order, or
/// `None` at end of stream. The player remains decoder-independent;
/// editor/host code supplies the decoder it wants to use.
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
        Self {
            frames,
            index: 0,
            open_path: None,
            duration,
            allow_missing: true,
        }
    }
    /// Build a mock decoder that generates `count` synthetic frames
    /// (2x2 RGBA, timestamp `i / fps`) without any file on disk.
    pub fn synthetic(count: usize, fps: f32) -> Self {
        let frames: Vec<VideoFrame> = (0..count)
            .map(|i| VideoFrame {
                rgba: vec![i as u8; 2 * 2 * 4],
                width: 2,
                height: 2,
                timestamp_secs: i as f32
                    / if fps.is_finite() && fps > 0.0 {
                        fps
                    } else {
                        1.0
                    },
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
/// Decoder- and GPU-independent; host code feeds decoded frames to the
/// renderer and calls [`VideoPlayer::step`] each frame.
#[derive(Debug, Clone, Serialize)]
pub struct VideoPlayer {
    pub asset: VideoAsset,
    pub state: PlaybackState,
    /// Current playback position in seconds.
    pub position_secs: f32,
    /// Duration in seconds (from the asset, or the decoder once open).
    #[serde(deserialize_with = "deserialize_nonnegative_finite_seconds")]
    pub duration_secs: f32,
}

impl<'de> Deserialize<'de> for VideoPlayer {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct VideoPlayerData {
            asset: VideoAsset,
            state: PlaybackState,
            position_secs: f32,
            #[serde(deserialize_with = "deserialize_nonnegative_finite_seconds")]
            duration_secs: f32,
        }

        let data = VideoPlayerData::deserialize(deserializer)?;
        if !data.position_secs.is_finite()
            || data.position_secs < 0.0
            || (data.duration_secs > 0.0 && data.position_secs > data.duration_secs)
        {
            return Err(serde::de::Error::custom(
                "video playhead must be finite, non-negative, and within the known duration",
            ));
        }
        Ok(Self {
            asset: data.asset,
            state: data.state,
            position_secs: data.position_secs,
            duration_secs: data.duration_secs,
        })
    }
}

impl VideoPlayer {
    pub fn new(asset: VideoAsset) -> Self {
        let duration = asset.duration_secs;
        Self {
            asset,
            state: PlaybackState::Stopped,
            position_secs: 0.0,
            duration_secs: duration,
        }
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
        if !timestamp_secs.is_finite() {
            return;
        }
        self.position_secs = timestamp_secs.clamp(0.0, self.duration_secs.max(0.0));
        if self.duration_secs > 0.0 && self.position_secs >= self.duration_secs {
            self.state = PlaybackState::Finished;
        } else if self.state == PlaybackState::Finished {
            self.state = PlaybackState::Paused;
        }
    }
    pub fn set_volume(&mut self, volume: f32) {
        self.asset.volume = if volume.is_finite() {
            volume.clamp(0.0, 1.0)
        } else {
            0.0
        };
    }
    /// Advance playback by `dt` seconds. Only advances while
    /// playing. At the end: loops back to 0 (keeping the overflow)
    /// when `loop_video` is set, otherwise stops at the duration
    /// and enters `Finished`.
    pub fn step(&mut self, dt: f32) {
        if self.state != PlaybackState::Playing || !dt.is_finite() || dt <= 0.0 {
            return;
        }
        let prospective_position = self.position_secs + dt;
        if !prospective_position.is_finite() {
            return;
        }
        self.position_secs = prospective_position;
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

/// Synchronous coordinator for a [`VideoPlayer`] and its decoder.
///
/// It advances the player with the host's `dt`, keeps the latest frame at or
/// before the playhead, and restarts decoding when playback loops or seeks
/// backwards. Callers can pass [`VideoPlaybackSession::latest_frame`] to the
/// native renderer. Decoder calls happen on the calling thread; hosts should
/// use a worker for long or high-resolution videos.
pub struct VideoPlaybackSession<D: VideoDecoder> {
    pub player: VideoPlayer,
    decoder: D,
    latest_frame: Option<VideoFrame>,
    pending_frame: Option<VideoFrame>,
}

impl<D: VideoDecoder> VideoPlaybackSession<D> {
    pub fn new(player: VideoPlayer, decoder: D) -> Self {
        Self {
            player,
            decoder,
            latest_frame: None,
            pending_frame: None,
        }
    }

    /// Open the player's asset, take duration from the decoder, and prime the
    /// first frame. The player is reset to the stopped state at time zero.
    pub fn open(&mut self) -> Result<(), VideoError> {
        self.decoder.close();
        self.latest_frame = None;
        self.pending_frame = None;
        self.decoder.open(&self.player.asset.path)?;
        let duration = self.decoder.duration_secs();
        if !duration.is_finite() || duration < 0.0 {
            self.decoder.close();
            return Err(VideoError::Decoder(
                "decoder reported an invalid duration".to_string(),
            ));
        }
        self.player.duration_secs = duration;
        self.player.asset.duration_secs = duration;
        self.player.stop();
        self.pending_frame = self.read_next_frame()?;
        self.advance_due_frames()
    }

    pub fn play(&mut self) -> Result<(), VideoError> {
        let restart = self.player.state == PlaybackState::Finished;
        self.player.play();
        if restart && self.decoder.is_open() {
            self.reset_decoder_to_playhead()?;
        }
        Ok(())
    }

    pub fn pause(&mut self) {
        self.player.pause();
    }

    pub fn stop(&mut self) -> Result<(), VideoError> {
        self.player.stop();
        if self.decoder.is_open() {
            self.reset_decoder_to_playhead()?;
        } else {
            self.latest_frame = None;
            self.pending_frame = None;
        }
        Ok(())
    }

    /// Seek to the player's clamped playhead. The displayed frame is the
    /// latest decoded frame whose presentation timestamp is not after it.
    pub fn seek(&mut self, timestamp_secs: f32) -> Result<(), VideoError> {
        self.player.seek(timestamp_secs);
        if self.decoder.is_open() {
            self.reset_decoder_to_playhead()?;
        }
        Ok(())
    }

    /// Advance playback by host time and promote every frame due at the new
    /// playhead. Loop wrap restarts decode from the beginning.
    pub fn step(&mut self, dt: f32) -> Result<(), VideoError> {
        let previous_position = self.player.position_secs;
        self.player.step(dt);
        if self.player.position_secs < previous_position {
            self.reset_decoder_to_playhead()?;
        } else {
            self.advance_due_frames()?;
        }
        Ok(())
    }

    pub fn latest_frame(&self) -> Option<&VideoFrame> {
        self.latest_frame.as_ref()
    }

    pub fn is_open(&self) -> bool {
        self.decoder.is_open()
    }

    pub fn close(&mut self) {
        self.decoder.close();
        self.player.stop();
        self.latest_frame = None;
        self.pending_frame = None;
    }

    fn reset_decoder_to_playhead(&mut self) -> Result<(), VideoError> {
        self.decoder.seek(0.0)?;
        self.latest_frame = None;
        self.pending_frame = self.read_next_frame()?;
        self.advance_due_frames()
    }

    fn advance_due_frames(&mut self) -> Result<(), VideoError> {
        let playhead = self.player.position_secs;
        while self
            .pending_frame
            .as_ref()
            .is_some_and(|frame| frame.timestamp_secs <= playhead)
        {
            self.latest_frame = self.pending_frame.take();
            self.pending_frame = self.read_next_frame()?;
        }
        Ok(())
    }

    fn read_next_frame(&mut self) -> Result<Option<VideoFrame>, VideoError> {
        let frame = self.decoder.next_frame()?;
        if let Some(frame) = &frame {
            if frame.width == 0
                || frame.height == 0
                || !frame.is_well_formed()
                || !frame.timestamp_secs.is_finite()
            {
                return Err(VideoError::Decoder(
                    "decoder returned a malformed frame".to_string(),
                ));
            }
        }
        Ok(frame)
    }
}

impl<D: VideoDecoder> Drop for VideoPlaybackSession<D> {
    fn drop(&mut self) {
        self.decoder.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset() -> VideoAsset {
        VideoAsset::new("intro", "cutscenes/intro.mp4")
            .unwrap()
            .with_duration(10.0)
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
        assert!(
            (p.position_secs - 5.0).abs() < 1e-6,
            "paused player must not advance"
        );
        p.play();
        p.step(1.0);
        assert!((p.position_secs - 6.0).abs() < 1e-6);
    }

    #[test]
    fn non_finite_dt_does_not_corrupt_playback_position() {
        let mut p = VideoPlayer::new(asset());
        p.play();
        p.step(f32::NAN);
        assert_eq!(p.position_secs, 0.0);
        assert_eq!(p.state, PlaybackState::Playing);
        p.step(f32::INFINITY);
        assert_eq!(p.position_secs, 0.0);
        assert_eq!(p.state, PlaybackState::Playing);
        p.step(0.5);
        assert!((p.position_secs - 0.5).abs() < 1e-6);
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
        assert!(
            (p.position_secs - 0.5).abs() < 1e-6,
            "loop wrap keeps overflow, got {}",
            p.position_secs
        );
        p.step(19.5);
        assert!(
            (p.position_secs - 0.0).abs() < 1e-6,
            "two loops land on 0, got {}",
            p.position_secs
        );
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
        assert_eq!(
            p.state,
            PlaybackState::Paused,
            "seeking back from Finished un-finishes"
        );
        p.seek(-5.0);
        assert!((p.position_secs - 0.0).abs() < 1e-6);
    }

    #[test]
    fn non_finite_seek_target_does_not_corrupt_player_state() {
        let mut player = VideoPlayer::new(asset());
        player.play();
        player.seek(3.0);
        for target in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            player.seek(target);
            assert_eq!(player.position_secs, 3.0);
            assert_eq!(player.state, PlaybackState::Playing);
        }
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
        assert!(
            (f.timestamp_secs - 0.3).abs() < 1e-6,
            "seek lands on first frame >= target"
        );
        d.close();
        assert!(!d.is_open());
    }

    #[test]
    fn playback_session_selects_frames_by_pts_and_tracks_transport() {
        let frame = |value: u8, timestamp_secs: f32| VideoFrame {
            rgba: vec![value, 0, 0, 255],
            width: 1,
            height: 1,
            timestamp_secs,
        };
        let asset = VideoAsset::new("intro", "cutscenes/intro.mp4").unwrap();
        let mut session = VideoPlaybackSession::new(
            VideoPlayer::new(asset),
            MockDecoder::with_frames(vec![frame(10, 0.0), frame(20, 0.5), frame(30, 1.0)]),
        );

        session.open().unwrap();
        assert_eq!(session.player.duration_secs, 1.0);
        assert_eq!(session.latest_frame().unwrap().rgba[0], 10);
        session.play().unwrap();
        session.step(0.49).unwrap();
        assert_eq!(session.latest_frame().unwrap().rgba[0], 10);
        session.step(0.02).unwrap();
        assert_eq!(session.latest_frame().unwrap().rgba[0], 20);

        session.pause();
        session.step(0.3).unwrap();
        assert_eq!(session.latest_frame().unwrap().rgba[0], 20);
        session.seek(0.75).unwrap();
        assert_eq!(session.latest_frame().unwrap().rgba[0], 20);
        session.seek(1.0).unwrap();
        assert_eq!(session.player.state, PlaybackState::Finished);
        assert_eq!(session.latest_frame().unwrap().rgba[0], 30);
        session.stop().unwrap();
        assert_eq!(session.player.state, PlaybackState::Stopped);
        assert_eq!(session.latest_frame().unwrap().rgba[0], 10);
    }

    #[test]
    fn playback_session_loop_wrap_resets_frame_selection_to_playhead() {
        let frame = |value: u8, timestamp_secs: f32| VideoFrame {
            rgba: vec![value, 0, 0, 255],
            width: 1,
            height: 1,
            timestamp_secs,
        };
        let asset = VideoAsset::new("loop", "cutscenes/loop.mp4")
            .unwrap()
            .with_loop(true);
        let mut session = VideoPlaybackSession::new(
            VideoPlayer::new(asset),
            MockDecoder::with_frames(vec![frame(10, 0.0), frame(20, 0.5), frame(30, 1.0)]),
        );
        session.open().unwrap();
        session.play().unwrap();
        session.step(0.75).unwrap();
        assert_eq!(session.latest_frame().unwrap().rgba[0], 20);
        session.step(0.5).unwrap();
        assert!((session.player.position_secs - 0.25).abs() < 1e-6);
        assert_eq!(session.latest_frame().unwrap().rgba[0], 10);
    }

    #[test]
    fn frame_with_unrepresentable_rgba_size_is_not_well_formed() {
        let frame = VideoFrame {
            rgba: Vec::new(),
            width: u32::MAX,
            height: u32::MAX,
            timestamp_secs: 0.0,
        };
        assert_eq!(frame.checked_expected_len(), None);
        assert!(!frame.is_well_formed());
    }

    #[test]
    fn overflowing_finite_step_preserves_position_and_state() {
        let mut player = VideoPlayer::new(asset());
        player.play();
        player.position_secs = f32::MAX;
        let old_position = player.position_secs;
        let old_state = player.state;

        player.step(f32::MAX);

        assert_eq!(player.position_secs, old_position);
        assert_eq!(player.state, old_state);
    }

    #[test]
    fn synthetic_decoder_preserves_sub_one_fps_timestamps() {
        let decoder = MockDecoder::synthetic(3, 0.5);
        assert_eq!(
            decoder
                .frames
                .iter()
                .map(|f| f.timestamp_secs)
                .collect::<Vec<_>>(),
            vec![0.0, 2.0, 4.0]
        );
        let fallback = MockDecoder::synthetic(2, 0.0);
        assert_eq!(fallback.frames[1].timestamp_secs, 1.0);
    }

    #[test]
    fn missing_file_returns_clean_error() {
        // Strict mock: allow_missing=false rejects a path with no file.
        let mut d = MockDecoder {
            allow_missing: false,
            ..MockDecoder::default()
        };
        assert!(matches!(
            d.open("cutscenes/does-not-exist.mp4"),
            Err(VideoError::FileNotFound(_))
        ));
        // And the asset constructor rejects an unsupported extension.
        assert!(matches!(
            VideoAsset::new("x", "clip.avi"),
            Err(VideoError::UnsupportedFormat(_))
        ));
        assert_eq!(
            VideoFormat::from_file_name("CLIP.WEBM").unwrap(),
            VideoFormat::Webm
        );
    }

    #[test]
    fn volume_clamps_and_asset_serde_round_trips() {
        let a = VideoAsset::new("intro", "cutscenes/intro.mp4")
            .unwrap()
            .with_volume(2.5)
            .with_loop(true);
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

    #[test]
    fn deserialization_rejects_negative_asset_and_player_durations() {
        let player = VideoPlayer::new(asset());

        let mut bad_player = serde_json::to_value(&player).unwrap();
        bad_player["duration_secs"] = serde_json::Value::from(-1.0);
        assert!(serde_json::from_value::<VideoPlayer>(bad_player).is_err());

        let mut bad_nested_asset = serde_json::to_value(&player).unwrap();
        bad_nested_asset["asset"]["duration_secs"] = serde_json::Value::from(-1.0);
        assert!(serde_json::from_value::<VideoPlayer>(bad_nested_asset).is_err());

        let mut bad_asset = serde_json::to_value(asset()).unwrap();
        bad_asset["duration_secs"] = serde_json::Value::from(-1.0);
        assert!(serde_json::from_value::<VideoAsset>(bad_asset).is_err());
    }

    #[test]
    fn deserialization_rejects_playheads_outside_known_duration() {
        let player = VideoPlayer::new(asset());
        for position in [-0.1, 10.1] {
            let mut value = serde_json::to_value(&player).unwrap();
            value["position_secs"] = serde_json::Value::from(position);
            assert!(
                serde_json::from_value::<VideoPlayer>(value).is_err(),
                "playhead {position} must be rejected for a 10-second video"
            );
        }

        let mut unknown_duration = VideoPlayer::new(
            VideoAsset::new("unknown", "cutscenes/unknown.mp4").unwrap(),
        );
        unknown_duration.position_secs = 25.0;
        let json = serde_json::to_string(&unknown_duration).unwrap();
        let restored: VideoPlayer = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.position_secs, 25.0);
    }

    #[test]
    fn asset_with_volume_sanitizes_nan_and_remains_serializable() {
        let asset = VideoAsset::new("intro", "cutscenes/intro.mp4")
            .unwrap()
            .with_volume(f32::NAN);
        assert_eq!(asset.volume, 0.0);
        assert!(asset.volume.is_finite());
        assert!((0.0..=1.0).contains(&asset.volume));
        assert!(serde_json::to_string(&asset).is_ok());
    }

    #[test]
    fn player_set_volume_sanitizes_nan_and_remains_serializable() {
        let mut player = VideoPlayer::new(asset());
        player.set_volume(f32::NAN);
        assert_eq!(player.asset.volume, 0.0);
        assert!(player.asset.volume.is_finite());
        assert!((0.0..=1.0).contains(&player.asset.volume));
        assert!(serde_json::to_string(&player.asset).is_ok());
    }
}
