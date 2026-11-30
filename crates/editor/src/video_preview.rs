//! Editor-facing transport for decoded video previews.
//!
//! This module deliberately stays independent of GPUI and wgpu. An editor
//! host owns this controller, calls [`VideoPreviewController::advance`] from
//! its playback loop, and can pass [`VideoPreviewController::latest_frame`]
//! to the renderer. Decoding remains synchronous in this slice, so hosts
//! should move calls that can decode frames off the UI thread for long clips.
use video::{
    PlaybackState, VideoAsset, VideoDecoder, VideoError, VideoFrame, VideoPlaybackSession,
};

/// Editor transport around a decoder-backed playback session.
///
/// `open` primes the first frame; play/pause/stop/seek and time advancement
/// are then forwarded to the shared video session, which selects frames by
/// presentation timestamp. The decoder is closed when this controller drops.
pub struct VideoPreviewController<D: VideoDecoder> {
    session: VideoPlaybackSession<D>,
}

impl<D: VideoDecoder> VideoPreviewController<D> {
    /// Create a preview controller with a caller-selected decoder backend.
    /// Use [`Self::native`] on supported native targets, or inject a mock /
    /// platform decoder where appropriate.
    pub fn new(asset: VideoAsset, decoder: D) -> Self {
        Self {
            session: VideoPlaybackSession::new(video::VideoPlayer::new(asset), decoder),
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
        self.session.play()
    }

    /// Toggle between playing and paused; a stopped or finished preview plays.
    pub fn toggle_play(&mut self) -> Result<(), VideoError> {
        self.ensure_open()?;
        if self.session.player.state == PlaybackState::Playing {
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

    /// Advance by host elapsed time and promote frames due at the playhead.
    pub fn advance(&mut self, dt_secs: f32) -> Result<(), VideoError> {
        self.ensure_open()?;
        self.session.step(dt_secs)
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use video::MockDecoder;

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
