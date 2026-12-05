//! Editor-facing transport for decoded video previews.
//!
//! This module deliberately stays independent of GPUI and wgpu. An editor
//! host owns a controller, calls `advance` from its playback loop, and
//! can pass `latest_frame` to the renderer.
//!
//! Two controllers are offered:
//!
//! * [`VideoPreviewController`] — synchronous decode on the calling
//!   thread. Simple, and fine for short clips, but a slow decoder (or
//!   a seek that restarts one) blocks the caller. Hosts should move
//!   calls that can decode frames off the UI thread for long clips.
//! * [`AsyncVideoPreviewController`] — decoding runs on a background
//!   worker thread ([`video::AsyncPlaybackSession`]); the host thread
//!   only drains ready frames. Prefer this for the editor panel: it is
//!   the same transport API, and the shell's 33 ms loop calls
//!   `advance` exactly as before.
//!
//! # Audio (feature `native-audio`)
//!
//! Audio is wired through [`video::VideoAudioSync`] over a
//! [`video::KiraAudioSink`]. The editor crate does not enable it by
//! itself: the shell/app adds one line to `crates/editor/Cargo.toml`:
//!
//! ```toml
//! [features]
//! native-audio = ["video/native-audio"]
//! ```
//!
//! and constructs the preview with
//! [`VideoPreviewController::native_with_audio`] instead of `native`.
//! The controller then extracts the audio track once (at attach time),
//! and `advance`/`play`/`pause`/`stop`/`seek` keep it synced to the
//! video playhead. A missing audio device or a silent clip degrades to
//! video-only; attaching audio never fails the preview.
use video::{
    PlaybackState, VideoAsset, VideoDecoder, VideoError, VideoFrame, VideoPlaybackSession,
};
#[cfg(feature = "native-audio")]
use video::{KiraAudioSink, VideoAudioSource, VideoAudioSync};

/// Editor transport around a decoder-backed playback session.
///
/// `open` primes the first frame; play/pause/stop/seek and time advancement
/// are then forwarded to the shared video session, which selects frames by
/// presentation timestamp. The decoder is closed when this controller drops.
pub struct VideoPreviewController<D: VideoDecoder> {
    session: VideoPlaybackSession<D>,
    /// Audio sync, when the `native-audio` feature is enabled and a track
    /// was attached. `None` means video-only (no track, no device, or
    /// the feature is off).
    #[cfg(feature = "native-audio")]
    audio: Option<VideoAudioSync<KiraAudioSink>>,
}

impl<D: VideoDecoder> VideoPreviewController<D> {
    /// Create a preview controller with a caller-selected decoder backend.
    /// Use [`Self::native`] on supported native targets, or inject a mock /
    /// platform decoder where appropriate.
    pub fn new(asset: VideoAsset, decoder: D) -> Self {
        Self {
            session: VideoPlaybackSession::new(video::VideoPlayer::new(asset), decoder),
            #[cfg(feature = "native-audio")]
            audio: None,
        }
    }

    /// Open the asset through the selected decoder and prime its first frame.
    pub fn open(&mut self) -> Result<(), VideoError> {
        self.session.open()
    }

    fn ensure_open(&self) -> Result<(), VideoError> {
        if self.session.is_open() {
            Ok(())
        } else {
            Err(VideoError::Decoder(
                "open the video preview before using playback controls".to_string(),
            ))
        }
    }

    /// Start or resume playback. Replaying a finished clip restarts it.
    pub fn play(&mut self) -> Result<(), VideoError> {
        self.ensure_open()?;
        self.session.play()?;
        self.sync_audio();
        Ok(())
    }

    /// Toggle between playing and paused; a stopped or finished preview plays.
    pub fn toggle_play(&mut self) -> Result<(), VideoError> {
        self.ensure_open()?;
        if self.session.player.state == PlaybackState::Playing {
            self.session.pause();
        } else {
            self.session.play()?;
        }
        self.sync_audio();
        Ok(())
    }

    /// Pause without changing the playhead.
    pub fn pause(&mut self) {
        self.session.pause();
        self.sync_audio();
    }

    /// Stop and reset to the beginning.
    pub fn stop(&mut self) -> Result<(), VideoError> {
        self.session.stop()?;
        self.sync_audio();
        Ok(())
    }

    /// Move the playhead; the displayed frame is selected by its PTS.
    pub fn seek(&mut self, timestamp_secs: f32) -> Result<(), VideoError> {
        self.ensure_open()?;
        self.session.seek(timestamp_secs)?;
        self.sync_audio();
        Ok(())
    }

    /// Advance by host elapsed time and promote frames due at the playhead.
    pub fn advance(&mut self, dt_secs: f32) -> Result<(), VideoError> {
        self.ensure_open()?;
        self.session.step(dt_secs)?;
        self.sync_audio();
        Ok(())
    }

    /// Keep attached audio in step with the video player. No-op when
    /// audio is not attached (or the feature is off). Audio errors are
    /// swallowed here: a failed sink must not break video preview.
    fn sync_audio(&mut self) {
        #[cfg(feature = "native-audio")]
        if let Some(audio) = &mut self.audio {
            let _ = audio.sync(&self.session.player);
        }
    }

    /// Current player state, including duration updated by the opened decoder.
    pub fn player(&self) -> &video::VideoPlayer {
        &self.session.player
    }

    /// Latest decoded frame at or before the playhead, if one is available.
    pub fn latest_frame(&self) -> Option<&VideoFrame> {
        self.session.latest_frame()
    }

    /// Whether the underlying decoder is currently open.
    pub fn is_open(&self) -> bool {
        self.session.is_open()
    }

    /// Close the decoder and reset playback state.
    pub fn close(&mut self) {
        self.session.close();
    }
}

/// Construct an editor preview with the system FFmpeg CLI decoder.
///
/// This is available only on non-WASM targets. `ffmpeg` and `ffprobe` must be
/// installed separately and available on `PATH`; they are not bundled.
#[cfg(not(target_family = "wasm"))]
impl VideoPreviewController<video::FfmpegCliDecoder> {
    pub fn native(asset: VideoAsset) -> Self {
        Self::new(asset, video::FfmpegCliDecoder::new())
    }

    /// Construct a preview with video audio attached, when the
    /// `native-audio` feature is enabled (see the module docs for the
    /// one-line enable). Returns `Ok` with video-only playback when the
    /// clip has no audio track or no audio device is available; only a
    /// genuine decoder failure is an error.
    #[cfg(feature = "native-audio")]
    pub fn native_with_audio(asset: VideoAsset) -> Result<Self, VideoError> {
        let mut controller = Self::native(asset);
        controller.attach_audio()?;
        Ok(controller)
    }

    /// Extract the clip's audio track (if any) and route it to the
    /// kira sink, synced to the video playhead by `advance` and the
    /// transport methods. Returns `true` when a track was attached.
    /// A fresh decoder is used for extraction so the preview session
    /// is untouched; call once, not per frame.
    #[cfg(feature = "native-audio")]
    pub fn attach_audio(&mut self) -> Result<bool, VideoError> {
        let path = self.session.player.asset.path.clone();
        let mut extractor = video::FfmpegCliDecoder::new();
        extractor.open(&path)?;
        let track = extractor.extract_audio_track()?;
        extractor.close();
        let Some(track) = track else {
            return Ok(false);
        };
        let Ok(sink) = KiraAudioSink::new() else {
            return Ok(false);
        };
        let mut sync = VideoAudioSync::new(sink);
        sync.attach_track(track);
        self.audio = Some(sync);
        Ok(true)
    }
}

/// Async twin of [`VideoPreviewController`]: decoding runs on a
/// background worker thread, so `advance` never blocks on the decoder.
/// Same transport API; the shell's 33 ms loop calls it identically.
/// The worker thread is joined when this controller drops.
pub struct AsyncVideoPreviewController {
    session: video::AsyncPlaybackSession,
}

impl AsyncVideoPreviewController {
    /// Spawn the decode worker for `asset` with a caller-selected
    /// decoder backend. Use [`Self::native`] on supported native
    /// targets, or inject a mock / platform decoder where appropriate.
    pub fn new(asset: VideoAsset, decoder: impl VideoDecoder + Send + 'static) -> Self {
        Self {
            session: video::AsyncPlaybackSession::spawn(video::VideoPlayer::new(asset), decoder),
        }
    }

    /// Open the asset through the worker decoder and prime its first frame.
    pub fn open(&mut self) -> Result<(), VideoError> {
        self.session.open()
    }

    fn ensure_open(&self) -> Result<(), VideoError> {
        if self.session.is_open() {
            Ok(())
        } else {
            Err(VideoError::Decoder(
                "open the video preview before using playback controls".to_string(),
            ))
        }
    }

    /// Start or resume playback. Replaying a finished clip restarts it.
    pub fn play(&mut self) -> Result<(), VideoError> {
        self.ensure_open()?;
        self.session.play()
    }

    /// Toggle between playing and paused; a stopped or finished preview plays.
    pub fn toggle_play(&mut self) -> Result<(), VideoError> {
        self.ensure_open()?;
        if self.session.player().state == PlaybackState::Playing {
            self.session.pause();
            Ok(())
        } else {
            self.session.play()
        }
    }

    /// Pause without changing the playhead.
    pub fn pause(&mut self) {
        self.session.pause();
    }

    /// Stop and reset to the beginning.
    pub fn stop(&mut self) -> Result<(), VideoError> {
        self.session.stop()
    }

    /// Move the playhead; the displayed frame is selected by its PTS.
    pub fn seek(&mut self, timestamp_secs: f32) -> Result<(), VideoError> {
        self.ensure_open()?;
        self.session.seek(timestamp_secs)
    }

    /// Advance by host elapsed time, drain frames the worker has
    /// delivered, and promote frames due at the playhead. Never blocks
    /// on the decoder.
    pub fn advance(&mut self, dt_secs: f32) -> Result<(), VideoError> {
        self.ensure_open()?;
        self.session.step(dt_secs)
    }

    /// Current player state, including duration updated by the opened decoder.
    pub fn player(&self) -> &video::VideoPlayer {
        self.session.player()
    }

    /// Latest decoded frame at or before the playhead, if one is available.
    pub fn latest_frame(&self) -> Option<&VideoFrame> {
        self.session.latest_frame()
    }

    /// Whether the underlying decoder is currently open.
    pub fn is_open(&self) -> bool {
        self.session.is_open()
    }

    /// Close the decoder and reset playback state.
    pub fn close(&mut self) {
        self.session.close();
    }
}

/// Async preview with the system FFmpeg CLI decoder (non-WASM only).
#[cfg(not(target_family = "wasm"))]
impl AsyncVideoPreviewController {
    pub fn native(asset: VideoAsset) -> Self {
        Self::new(asset, video::FfmpegCliDecoder::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
    use video::MockDecoder;

    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let count = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "stanbeyond-preview-{}-{nonce}-{count}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// 2 s, 10 fps, 64×64 clip whose frames change over time (testsrc),
    /// so the preview must show different bytes at different playheads.
    #[cfg(not(target_family = "wasm"))]
    fn make_changing_clip(dir: &Path) -> PathBuf {
        let clip = dir.join("changing.mp4");
        let output = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=s=64x64:r=10:d=2",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-y",
            ])
            .arg(&clip)
            .output()
            .expect("ffmpeg is available");
        assert!(
            output.status.success(),
            "could not create test video: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        clip
    }

    #[cfg(not(target_family = "wasm"))]
    fn live_asset(clip: &Path) -> VideoAsset {
        VideoAsset::new("preview", clip.to_str().unwrap())
            .unwrap()
            .with_loop(false)
    }

    /// Poll `advance` until the latest frame reaches `timestamp_secs`,
    /// or fail after `timeout`. The async worker decodes in real time.
    /// `dt` is the playhead advance per poll: use a positive value while
    /// playing (the playhead must reach the frame), or 0.0 after a seek
    /// while paused (the playhead is already at the frame).
    #[cfg(not(target_family = "wasm"))]
    fn wait_for_frame(
        preview: &mut AsyncVideoPreviewController,
        timestamp_secs: f32,
        dt: f32,
        timeout: Duration,
    ) {
        let deadline = Instant::now() + timeout;
        loop {
            preview.advance(dt).unwrap();
            if preview
                .latest_frame()
                .is_some_and(|frame| frame.timestamp_secs >= timestamp_secs - 0.01)
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for frame at {timestamp_secs}s (latest {:?}, position {})",
                preview.latest_frame().map(|frame| frame.timestamp_secs),
                preview.player().position_secs
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn live_preview_plays_real_mp4_frames() {
        if !video::FfmpegCliDecoder::is_available() {
            eprintln!("skipping live preview test: ffmpeg and ffprobe are not both available");
            return;
        }
        let temp = TempDir::new();
        let clip = make_changing_clip(&temp.0);
        let mut preview = VideoPreviewController::native(live_asset(&clip));
        preview.open().unwrap();
        assert!((preview.player().duration_secs - 2.0).abs() < 0.1);
        let first = preview.latest_frame().unwrap().clone();
        assert_eq!((first.width, first.height), (64, 64));
        assert!(first.is_well_formed());
        assert!(first.timestamp_secs.abs() < 0.11);

        preview.play().unwrap();
        preview.advance(0.5).unwrap();
        let mid = preview.latest_frame().unwrap().clone();
        assert!(
            mid.timestamp_secs >= 0.4,
            "playhead did not advance to a later frame: {}",
            mid.timestamp_secs
        );
        assert_ne!(
            mid.rgba, first.rgba,
            "frames must actually change over time (testsrc)"
        );

        preview.pause();
        let paused_position = preview.player().position_secs;
        preview.advance(0.5).unwrap();
        assert_eq!(preview.player().position_secs, paused_position);
        assert_eq!(
            preview.latest_frame().unwrap().timestamp_secs,
            mid.timestamp_secs
        );

        preview.seek(1.5).unwrap();
        let sought = preview.latest_frame().unwrap().clone();
        assert!(
            sought.timestamp_secs >= 1.4,
            "seek to 1.5s should show a frame at/after 1.4s, got {}",
            sought.timestamp_secs
        );

        preview.stop().unwrap();
        assert_eq!(preview.player().position_secs, 0.0);
        assert_eq!(preview.latest_frame().unwrap().timestamp_secs, 0.0);
        preview.close();
        assert!(!preview.is_open());
    }

    #[test]
    fn async_live_preview_plays_real_mp4_frames_without_blocking() {
        if !video::FfmpegCliDecoder::is_available() {
            eprintln!("skipping live preview test: ffmpeg and ffprobe are not both available");
            return;
        }
        let temp = TempDir::new();
        let clip = make_changing_clip(&temp.0);
        let mut preview = AsyncVideoPreviewController::native(live_asset(&clip));
        preview.open().unwrap();
        // open() drains what the worker has delivered so far; the first
        // frame may still be in flight — poll (playhead frozen) until
        // it arrives.
        let deadline = Instant::now() + Duration::from_secs(10);
        while preview.latest_frame().is_none() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for the first frame after open"
            );
            preview.advance(0.0).unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
        let first = preview.latest_frame().unwrap().clone();
        assert!(first.timestamp_secs.abs() < 0.11);

        preview.play().unwrap();
        // The player clock advances while playing, independent of decode.
        preview.advance(0.3).unwrap();
        assert!(preview.player().position_secs >= 0.29);
        // Each advance must return promptly even while the worker decodes.
        let start = Instant::now();
        wait_for_frame(&mut preview, 0.5, 0.05, Duration::from_secs(10));
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "advance loop took too long"
        );
        let mid = preview.latest_frame().unwrap().clone();
        assert_ne!(mid.rgba, first.rgba, "frames must change over time");

        preview.pause();
        let paused_position = preview.player().position_secs;
        preview.advance(0.5).unwrap();
        assert_eq!(preview.player().position_secs, paused_position);

        preview.seek(1.5).unwrap();
        preview.pause();
        // Playhead frozen at 1.5s: poll with dt 0 until the worker
        // delivers the frame due there.
        wait_for_frame(&mut preview, 1.5, 0.0, Duration::from_secs(10));
        assert!(
            preview.latest_frame().unwrap().timestamp_secs >= 1.4,
            "seek to 1.5s should show a frame at/after 1.4s"
        );

        preview.stop().unwrap();
        assert_eq!(preview.player().position_secs, 0.0);
        preview.close();
        assert!(!preview.is_open());
    }

    fn asset(loop_video: bool) -> VideoAsset {
        VideoAsset::new("preview", "cutscenes/preview.mp4")
            .unwrap()
            .with_loop(loop_video)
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
    fn transport_controls_require_an_open_asset() {
        let mut preview =
            VideoPreviewController::new(asset(false), MockDecoder::with_frames(frames()));
        assert!(preview.play().is_err());
        assert!(preview.toggle_play().is_err());
        assert!(preview.seek(0.5).is_err());
        assert!(preview.advance(0.5).is_err());
        assert_eq!(preview.player().state, PlaybackState::Stopped);
        assert_eq!(preview.player().position_secs, 0.0);
    }

    #[test]
    fn editor_transport_opens_advances_pauses_seeks_and_stops_on_pts() {
        let mut preview =
            VideoPreviewController::new(asset(false), MockDecoder::with_frames(frames()));
        preview.open().unwrap();
        assert!(preview.is_open());
        assert_eq!(preview.player().duration_secs, 0.9);
        assert_eq!(preview.latest_frame().unwrap().timestamp_secs, 0.0);

        preview.toggle_play().unwrap();
        preview.advance(0.5).unwrap();
        assert_eq!(preview.player().state, PlaybackState::Playing);
        assert_eq!(preview.latest_frame().unwrap().timestamp_secs, 0.4);

        preview.toggle_play().unwrap();
        preview.advance(0.2).unwrap();
        assert_eq!(preview.player().state, PlaybackState::Paused);
        assert_eq!(preview.player().position_secs, 0.5);

        preview.seek(0.8).unwrap();
        assert_eq!(preview.latest_frame().unwrap().timestamp_secs, 0.4);
        preview.seek(5.0).unwrap();
        assert_eq!(preview.player().state, PlaybackState::Finished);
        assert_eq!(preview.latest_frame().unwrap().timestamp_secs, 0.9);

        preview.stop().unwrap();
        assert_eq!(preview.player().state, PlaybackState::Stopped);
        assert_eq!(preview.player().position_secs, 0.0);
        assert_eq!(preview.latest_frame().unwrap().timestamp_secs, 0.0);
        preview.close();
        assert!(!preview.is_open());
    }

    #[test]
    fn editor_transport_reselects_frame_after_loop_wrap() {
        let mut preview =
            VideoPreviewController::new(asset(true), MockDecoder::with_frames(frames()));
        preview.open().unwrap();
        preview.play().unwrap();
        preview.advance(1.1).unwrap();
        assert!((preview.player().position_secs - 0.2).abs() < 1e-5);
        assert_eq!(preview.player().state, PlaybackState::Playing);
        assert_eq!(preview.latest_frame().unwrap().timestamp_secs, 0.0);
    }
}
