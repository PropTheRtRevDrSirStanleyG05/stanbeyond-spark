//! Timeline binding (V7): map cutscene-timeline rows to video assets and
//! drive a playback session from timeline time.
//!
//! This lives in the video crate on purpose: `crates/timeline` is not
//! edited, and its `ClipParams` has no video variant. The binding is an
//! external map — clip id (preferred) or track id → [`VideoAsset`] —
//! owned by the editor's cutscene UI, which is where an author decides
//! that a given row *is* a video row (e.g. an Object clip whose action is
//! `play_video`, or any row the author binds in the timeline panel).
//!
//! [`TimelineVideoDriver`] owns one [`VideoPlaybackSession`](super::VideoPlaybackSession)
//! per active video and mirrors the timeline clock onto it:
//!
//! * timeline time enters a bound clip → the driver opens that clip's
//!   asset, plays, and seeks to the clip-local time (`t - clip.start`);
//! * timeline time leaves every bound clip → the driver pauses (the
//!   session keeps its frame; it does not close, so scrubbing back in
//!   is a seek, not a re-open);
//! * scrubbing while inside one clip → seek to the new local time;
//! * a different bound clip becomes active → the old session is closed
//!   and the new asset opens.
//!
//! # Insertion spec for the integrator (timeline Player loop / editor)
//!
//! ```ignore
//! use video::{TimelineVideoDriver, VideoTimelineBinding};
//!
//! // Once, when the cutscene editor opens a timeline:
//! let mut binding = VideoTimelineBinding::new();
//! binding.bind_clip("clip-intro", VideoAsset::new("intro", "videos/intro.mp4")?);
//! let mut driver = TimelineVideoDriver::new(binding, || video::FfmpegCliDecoder::new());
//!
//! // Every frame, after `timeline::Player::advance` (or on scrub):
//! driver.sync_to_time(&timeline, player.time())?;
//! // …then pass `driver.latest_frame()` to the renderer exactly as the
//! // preview panel passes `VideoPreviewController::latest_frame()`.
//! ```
//!
//! The driver is generic over the decoder so tests and the editor can
//! inject `MockDecoder`, `FfmpegCliDecoder`, or a platform backend. The
//! driver does NOT own the timeline's `Player`: the host advances the
//! timeline clock and hands the driver the resulting time.

use super::{VideoAsset, VideoDecoder, VideoError, VideoFrame, VideoPlaybackSession, VideoPlayer};
use std::collections::HashMap;
use timeline::{Clip, Timeline};

/// Maps timeline rows to video assets. Clip ids win over track ids, so
/// one track can mix video and non-video rows.
#[derive(Debug, Default)]
pub struct VideoTimelineBinding {
    clips: HashMap<String, VideoAsset>,
    tracks: HashMap<String, VideoAsset>,
}

impl VideoTimelineBinding {
    pub fn new() -> Self {
        Self::default()
    }

    /// Bind one clip (by its `Clip.id`) to a video asset.
    pub fn bind_clip(&mut self, clip_id: impl Into<String>, asset: VideoAsset) {
        self.clips.insert(clip_id.into(), asset);
    }

    /// Bind a whole track (by its `Track.id`): every clip on it that has
    /// no clip-level binding plays this asset.
    pub fn bind_track(&mut self, track_id: impl Into<String>, asset: VideoAsset) {
        self.tracks.insert(track_id.into(), asset);
    }

    pub fn unbind_clip(&mut self, clip_id: &str) -> Option<VideoAsset> {
        self.clips.remove(clip_id)
    }

    pub fn unbind_track(&mut self, track_id: &str) -> Option<VideoAsset> {
        self.tracks.remove(track_id)
    }

    pub fn is_bound(&self, clip: &Clip) -> bool {
        self.clips.contains_key(&clip.id) || self.tracks.contains_key(&clip.track_id)
    }

    /// The asset for a clip: clip-level binding first, then its track.
    pub fn asset_for_clip(&self, clip: &Clip) -> Option<&VideoAsset> {
        self.clips
            .get(&clip.id)
            .or_else(|| self.tracks.get(&clip.track_id))
    }

    /// The bound clip active at timeline time `t`, if any, with its asset
    /// and the clip-local time (`t - clip.start`). When clips on the same
    /// track overlap, the timeline's own winner rule applies: the clip
    /// with the latest `start` wins (ties break by later position in
    /// `Timeline::clips`) — the same rule `Timeline::winning_clip` uses.
    pub fn active_video_at<'a>(
        &'a self,
        timeline: &'a Timeline,
        t: f32,
    ) -> Option<(&'a Clip, &'a VideoAsset, f32)> {
        let mut best: Option<(&Clip, &VideoAsset)> = None;
        for clip in &timeline.clips {
            if !clip.is_active_at(t) {
                continue;
            }
            let Some(asset) = self.asset_for_clip(clip) else {
                continue;
            };
            let wins = match best {
                None => true,
                Some((current, _)) => {
                    clip.start > current.start
                        || (clip.start == current.start
                            && timeline
                                .clips
                                .iter()
                                .position(|c| c.id == clip.id)
                                .unwrap_or(0)
                                > timeline
                                    .clips
                                    .iter()
                                    .position(|c| c.id == current.id)
                                    .unwrap_or(0))
                }
            };
            if wins {
                best = Some((clip, asset));
            }
        }
        best.map(|(clip, asset)| (clip, asset, t - clip.start))
    }
}

/// Drives one video session from timeline time. The decoder factory is
/// called each time a new clip becomes active, so every clip gets a
/// fresh decoder.
pub struct TimelineVideoDriver<D: VideoDecoder> {
    binding: VideoTimelineBinding,
    decoder_factory: Box<dyn Fn() -> D>,
    session: Option<VideoPlaybackSession<D>>,
    current_clip_id: Option<String>,
    last_time: Option<f32>,
}

impl<D: VideoDecoder> TimelineVideoDriver<D> {
    pub fn new(
        binding: VideoTimelineBinding,
        decoder_factory: impl Fn() -> D + 'static,
    ) -> Self {
        Self {
            binding,
            decoder_factory: Box::new(decoder_factory),
            session: None,
            current_clip_id: None,
            last_time: None,
        }
    }

    pub fn binding(&self) -> &VideoTimelineBinding {
        &self.binding
    }

    pub fn binding_mut(&mut self) -> &mut VideoTimelineBinding {
        &mut self.binding
    }

    /// The clip id whose video is currently loaded, if any.
    pub fn current_clip_id(&self) -> Option<&str> {
        self.current_clip_id.as_deref()
    }

    pub fn latest_frame(&self) -> Option<&VideoFrame> {
        self.session.as_ref().and_then(|s| s.latest_frame())
    }

    pub fn player(&self) -> Option<&VideoPlayer> {
        self.session.as_ref().map(|s| &s.player)
    }

    /// Mirror timeline time `t` onto the video session. Call after the
    /// timeline clock moves (play advance or scrub). `t` is absolute
    /// timeline time in seconds.
    pub fn sync_to_time(&mut self, timeline: &Timeline, t: f32) -> Result<(), VideoError> {
        let active = self.binding.active_video_at(timeline, t);
        match active {
            None => {
                // Outside every bound clip: pause, keep the session so a
                // scrub back in is a seek rather than a re-open.
                if let Some(session) = self.session.as_mut() {
                    session.pause();
                }
                self.last_time = Some(t);
                Ok(())
            }
            Some((clip, asset, local_time)) => {
                let same_clip =
                    self.current_clip_id.as_deref() == Some(clip.id.as_str()) && self.session.is_some();
                if !same_clip {
                    let mut session = VideoPlaybackSession::new(
                        VideoPlayer::new(asset.clone()),
                        (self.decoder_factory)(),
                    );
                    session.open()?;
                    session.play()?;
                    session.seek(local_time)?;
                    self.session = Some(session);
                    self.current_clip_id = Some(clip.id.clone());
                } else if let Some(session) = self.session.as_mut() {
                    // Same clip: a jump (scrub or loop) seeks; continuous
                    // play advances by the timeline delta.
                    let jumped = match self.last_time {
                        Some(previous) => (t - previous).abs() > 0.05,
                        None => true,
                    };
                    if jumped {
                        session.seek(local_time)?;
                        // Seeking to the clip start after finishing
                        // restarts playback.
                        if session.player.state == crate::PlaybackState::Finished {
                            session.play()?;
                            session.seek(local_time)?;
                        } else {
                            session.play()?;
                        }
                    } else {
                        let dt = (t - self.last_time.unwrap_or(t)).max(0.0);
                        session.step(dt)?;
                    }
                }
                self.last_time = Some(t);
                Ok(())
            }
        }
    }

    /// Advance the driver by `dt` seconds of timeline time. Convenience
    /// wrapper for hosts that step the timeline clock themselves: it
    /// advances the session directly when a clip is active. Prefer
    /// [`TimelineVideoDriver::sync_to_time`] when the timeline clock can
    /// jump (scrubbing), since this method cannot see jumps.
    pub fn advance(&mut self, timeline: &Timeline, dt: f32) -> Result<(), VideoError> {
        let t = self.last_time.unwrap_or(0.0) + dt;
        self.sync_to_time(timeline, t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MockDecoder;
    use timeline::{Clip, ClipParams, Timeline, Track, TrackKind};

    fn asset() -> VideoAsset {
        VideoAsset::new("intro", "cutscenes/intro.mp4")
            .unwrap()
            .with_duration(10.0)
    }

    fn timeline_with_video_clip() -> Timeline {
        let mut timeline = Timeline::new("cutscene");
        timeline.tracks.push(Track::new("track-1", "Video", TrackKind::Object));
        timeline.clips.push(Clip::new(
            "clip-intro",
            "track-1",
            2.0,
            4.0,
            ClipParams::Object {
                object_id: "screen".to_string(),
                action: "play_video".to_string(),
            },
        ));
        timeline
    }

    fn driver() -> TimelineVideoDriver<MockDecoder> {
        let mut binding = VideoTimelineBinding::new();
        binding.bind_clip("clip-intro", asset());
        TimelineVideoDriver::new(binding, || {
            MockDecoder::synthetic(100, 10.0) // 10 s at 10 fps, pts 0.0..9.9
        })
    }

    #[test]
    fn binding_prefers_clip_over_track_and_reports_active_video() {
        let timeline = timeline_with_video_clip();
        let mut binding = VideoTimelineBinding::new();
        binding.bind_track("track-1", asset());
        let clip = &timeline.clips[0];
        assert!(binding.is_bound(clip));
        assert!(binding.asset_for_clip(clip).is_some());
        // Outside the clip: nothing active.
        assert!(binding.active_video_at(&timeline, 1.0).is_none());
        // Inside: local time is timeline time minus clip start.
        let (active, _, local) = binding.active_video_at(&timeline, 3.5).unwrap();
        assert_eq!(active.id, "clip-intro");
        assert!((local - 1.5).abs() < 1e-6);
        // Clip binding wins over track binding.
        let other = VideoAsset::new("other", "cutscenes/other.mp4").unwrap();
        binding.bind_clip("clip-intro", other);
        assert_eq!(
            binding.asset_for_clip(clip).unwrap().id,
            "other"
        );
    }

    #[test]
    fn driver_opens_on_clip_entry_and_seeks_to_clip_local_time() {
        let timeline = timeline_with_video_clip();
        let mut driver = driver();
        // Before the clip: no session, no frame.
        driver.sync_to_time(&timeline, 1.0).unwrap();
        assert!(driver.current_clip_id().is_none());
        assert!(driver.latest_frame().is_none());
        // Enter the clip at t=2.0: session opens at local time 0.
        driver.sync_to_time(&timeline, 2.0).unwrap();
        assert_eq!(driver.current_clip_id(), Some("clip-intro"));
        assert!(driver.latest_frame().is_some());
        assert_eq!(driver.latest_frame().unwrap().timestamp_secs, 0.0);
        // Continuous play to t=3.0: local time 1.0, frame pts 1.0.
        driver.sync_to_time(&timeline, 3.0).unwrap();
        assert_eq!(driver.latest_frame().unwrap().timestamp_secs, 1.0);
        // Leave the clip: paused, session kept.
        driver.sync_to_time(&timeline, 7.0).unwrap();
        assert_eq!(
            driver.player().unwrap().state,
            crate::PlaybackState::Paused
        );
        assert_eq!(driver.current_clip_id(), Some("clip-intro"));
        // Scrub back into the clip at local time 0.5: seek, same session.
        driver.sync_to_time(&timeline, 2.5).unwrap();
        assert_eq!(driver.player().unwrap().state, crate::PlaybackState::Playing);
        assert!((driver.player().unwrap().position_secs - 0.5).abs() < 1e-6);
        assert_eq!(driver.latest_frame().unwrap().timestamp_secs, 0.5);
    }

    #[test]
    fn driver_switches_sessions_when_a_different_clip_becomes_active() {
        let mut timeline = timeline_with_video_clip();
        timeline.clips.push(Clip::new(
            "clip-second",
            "track-1",
            6.0,
            2.0,
            ClipParams::Object {
                object_id: "screen".to_string(),
                action: "play_video".to_string(),
            },
        ));
        let mut driver = driver();
        driver
            .binding_mut()
            .bind_clip("clip-second", VideoAsset::new("second", "cutscenes/second.mp4").unwrap());
        driver.sync_to_time(&timeline, 3.0).unwrap();
        assert_eq!(driver.current_clip_id(), Some("clip-intro"));
        driver.sync_to_time(&timeline, 6.5).unwrap();
        assert_eq!(driver.current_clip_id(), Some("clip-second"));
        assert_eq!(driver.player().unwrap().asset.id, "second");
        assert!((driver.player().unwrap().position_secs - 0.5).abs() < 1e-6);
    }

    #[test]
    fn driver_advance_steps_the_active_session_by_timeline_delta() {
        let timeline = timeline_with_video_clip();
        let mut driver = driver();
        driver.sync_to_time(&timeline, 2.0).unwrap();
        driver.advance(&timeline, 1.0).unwrap();
        assert!((driver.player().unwrap().position_secs - 1.0).abs() < 1e-6);
        assert_eq!(driver.latest_frame().unwrap().timestamp_secs, 1.0);
    }
}
