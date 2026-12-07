//! Cutscene / timeline editor — model + headless playback engine.
//!
//! The editor presents a timeline as dropdown-friendly rows: each track has
//! a kind (Camera / Dialogue / Fade / Music / Object) chosen from a dropdown,
//! and each clip on a track carries its parameters as enums, so the whole
//! timeline can be built from dropdowns and checkboxes with no node graph
//! and no free-form scripting.
//!
//! This crate is the model + playback engine only. It knows nothing about
//! GPUI, wgpu, or the renderer: playback emits plain-data [`PlaybackEvent`]s
//! (camera target, dialogue line, fade alpha, music cue, object action) and
//! the shell/editor worker turns those into real camera moves, UI text,
//! fades, and audio. Everything is testable headlessly.
//!
//! # Overlap rule (deterministic)
//!
//! Clips on *different* tracks are independent and all play. Clips on the
//! *same* track that overlap resolve to exactly one winner: the clip with
//! the latest `start`; ties break by later position in `Timeline::clips`.
//! The rule is a pure function of the timeline, so scrubbing to the same
//! time always yields the same state.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum TimelineError {
    #[error("duplicate clip id '{0}'")]
    DuplicateClip(String),
    #[error("duplicate track id '{0}'")]
    DuplicateTrack(String),
    #[error("clip '{0}' references unknown track '{1}'")]
    UnknownTrack(String, String),
    #[error("clip '{0}' kind {1:?} does not match track '{2}' kind {3:?}")]
    KindMismatch(String, TrackKind, String, TrackKind),
    #[error("clip '{0}' has negative start ({1}) or non-positive duration ({2})")]
    BadRange(String, f32, f32),
    #[error("clip '{0}' has invalid numeric parameters")]
    BadParams(String),
    #[error("serde error: {0}")]
    Serde(#[from] serde_json::Error),
}

/// What a track (and its clips) does. One dropdown value in the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TrackKind {
    Camera,
    Dialogue,
    Fade,
    Music,
    Object,
}

/// Per-clip parameters. Every field is a plain value or an enum so the
/// editor can render it as dropdowns / number fields — no script text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ClipParams {
    /// Move the camera to (x, y) at this zoom over the clip's duration.
    Camera { x: f32, y: f32, zoom: f32 },
    /// Show a line of dialogue from a speaker.
    Dialogue { speaker: String, line: String },
    /// Fade the screen from `from_alpha` to `to_alpha` (0.0 = clear, 1.0 = black).
    Fade { from_alpha: f32, to_alpha: f32 },
    /// Start a music cue at this volume (0.0–1.0).
    Music { cue: String, volume: f32 },
    /// Trigger a named action on an object (e.g. "wave", "open_door").
    Object { object_id: String, action: String },
}

impl ClipParams {
    /// The [`TrackKind`] this params variant belongs on.
    pub fn track_kind(&self) -> TrackKind {
        match self {
            ClipParams::Camera { .. } => TrackKind::Camera,
            ClipParams::Dialogue { .. } => TrackKind::Dialogue,
            ClipParams::Fade { .. } => TrackKind::Fade,
            ClipParams::Music { .. } => TrackKind::Music,
            ClipParams::Object { .. } => TrackKind::Object,
        }
    }
}

/// One clip on a track: a time range plus its parameters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Clip {
    pub id: String,
    pub track_id: String,
    /// Start time in seconds from the timeline start (>= 0).
    pub start: f32,
    /// Duration in seconds (> 0).
    pub duration: f32,
    pub params: ClipParams,
}

impl Clip {
    pub fn new(
        id: impl Into<String>,
        track_id: impl Into<String>,
        start: f32,
        duration: f32,
        params: ClipParams,
    ) -> Self {
        Self {
            id: id.into(),
            track_id: track_id.into(),
            start,
            duration,
            params,
        }
    }

    /// End time (`start + duration`).
    pub fn end(&self) -> f32 {
        self.start + self.duration
    }

    /// True when `t` falls inside `[start, end)`.
    pub fn is_active_at(&self, t: f32) -> bool {
        t >= self.start && t < self.end()
    }

    /// Progress through the clip at time `t`, clamped to 0.0–1.0.
    pub fn progress_at(&self, t: f32) -> f32 {
        if self.duration <= 0.0 {
            return 0.0;
        }
        ((t - self.start) / self.duration).clamp(0.0, 1.0)
    }
}

/// One timeline track: a named row of one kind.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: String,
    pub name: String,
    pub kind: TrackKind,
}

impl Track {
    pub fn new(id: impl Into<String>, name: impl Into<String>, kind: TrackKind) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            kind,
        }
    }
}

/// A whole cutscene timeline: tracks + clips.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Timeline {
    pub name: String,
    pub tracks: Vec<Track>,
    pub clips: Vec<Clip>,
}

impl Timeline {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            tracks: Vec::new(),
            clips: Vec::new(),
        }
    }

    /// Total length: the latest clip end, or 0.0 when there are no clips.
    pub fn duration(&self) -> f32 {
        self.clips.iter().map(|c| c.end()).fold(0.0f32, f32::max)
    }

    /// Validate ids, track references, kinds, and ranges.
    pub fn validate(&self) -> Result<(), TimelineError> {
        let mut track_ids = HashSet::new();
        let mut kinds: std::collections::HashMap<&str, TrackKind> =
            std::collections::HashMap::new();
        for t in &self.tracks {
            if !track_ids.insert(t.id.as_str()) {
                return Err(TimelineError::DuplicateTrack(t.id.clone()));
            }
            kinds.insert(t.id.as_str(), t.kind);
        }
        let mut clip_ids = HashSet::new();
        for c in &self.clips {
            if !clip_ids.insert(c.id.as_str()) {
                return Err(TimelineError::DuplicateClip(c.id.clone()));
            }
            if !c.start.is_finite()
                || !c.duration.is_finite()
                || c.start < 0.0
                || c.duration <= 0.0
                || !c.end().is_finite()
            {
                return Err(TimelineError::BadRange(c.id.clone(), c.start, c.duration));
            }
            let kind = kinds
                .get(c.track_id.as_str())
                .copied()
                .ok_or_else(|| TimelineError::UnknownTrack(c.id.clone(), c.track_id.clone()))?;
            if c.params.track_kind() != kind {
                return Err(TimelineError::KindMismatch(
                    c.id.clone(),
                    c.params.track_kind(),
                    c.track_id.clone(),
                    kind,
                ));
            }
            let valid_params = match &c.params {
                ClipParams::Camera { x, y, zoom } => {
                    x.is_finite() && y.is_finite() && zoom.is_finite()
                }
                ClipParams::Fade {
                    from_alpha,
                    to_alpha,
                } => {
                    from_alpha.is_finite()
                        && to_alpha.is_finite()
                        && (0.0..=1.0).contains(from_alpha)
                        && (0.0..=1.0).contains(to_alpha)
                }
                ClipParams::Music { volume, .. } => {
                    volume.is_finite() && (0.0..=1.0).contains(volume)
                }
                ClipParams::Dialogue { .. } | ClipParams::Object { .. } => true,
            };
            if !valid_params {
                return Err(TimelineError::BadParams(c.id.clone()));
            }
        }
        Ok(())
    }

    /// All clips active at time `t`, in timeline order.
    pub fn active_clips(&self, t: f32) -> Vec<&Clip> {
        self.clips.iter().filter(|c| c.is_active_at(t)).collect()
    }

    /// The winning clip on one track at time `t` under the overlap rule:
    /// latest `start` wins, ties break by later position in `clips`.
    /// Returns `None` when no clip on that track is active.
    pub fn winning_clip(&self, track_id: &str, t: f32) -> Option<&Clip> {
        self.clips
            .iter()
            .enumerate()
            .filter(|(_, c)| c.track_id == track_id && c.is_active_at(t))
            .max_by(|(ia, a), (ib, b)| {
                a.start
                    .partial_cmp(&b.start)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then(ia.cmp(ib))
            })
            .map(|(_, c)| c)
    }

    /// The resolved playback state at time `t`: one winning output per
    /// active track, in `self.tracks` order. Tracks of the same kind remain
    /// separate so independent outputs are not discarded.
    pub fn state_at(&self, t: f32) -> TimelineState {
        let mut state = TimelineState::default();
        for track in &self.tracks {
            let Some(clip) = self.winning_clip(&track.id, t) else {
                continue;
            };
            let output = match &clip.params {
                ClipParams::Camera { x, y, zoom } => TrackOutputState::Camera {
                    target: CameraTarget {
                        x: *x,
                        y: *y,
                        zoom: *zoom,
                    },
                },
                ClipParams::Dialogue { speaker, line } => TrackOutputState::Dialogue {
                    line: DialogueLine {
                        speaker: speaker.clone(),
                        line: line.clone(),
                    },
                },
                ClipParams::Fade {
                    from_alpha,
                    to_alpha,
                } => {
                    let p = clip.progress_at(t);
                    TrackOutputState::Fade {
                        alpha: from_alpha + (to_alpha - from_alpha) * p,
                    }
                }
                ClipParams::Music { cue, volume } => TrackOutputState::Music {
                    cue: MusicCue {
                        cue: cue.clone(),
                        volume: *volume,
                    },
                },
                ClipParams::Object { object_id, action } => TrackOutputState::Object {
                    action: ObjectAction {
                        object_id: object_id.clone(),
                        action: action.clone(),
                    },
                },
            };
            state.outputs.push(TrackOutput {
                track_id: track.id.clone(),
                state: output,
            });
        }
        state
    }

    pub fn to_json(&self) -> Result<String, TimelineError> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    pub fn from_json(json: &str) -> Result<Self, TimelineError> {
        let t: Timeline = serde_json::from_str(json)?;
        t.validate()?;
        Ok(t)
    }
}

/// Resolved outputs at one instant — one winning output per active track.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TimelineState {
    /// Track outputs in the same order as `Timeline::tracks`.
    pub outputs: Vec<TrackOutput>,
}

/// One track's current winning output, retaining its source track id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrackOutput {
    pub track_id: String,
    pub state: TrackOutputState,
}

/// The resolved value produced by one active track.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TrackOutputState {
    Camera { target: CameraTarget },
    Dialogue { line: DialogueLine },
    Fade { alpha: f32 },
    Music { cue: MusicCue },
    Object { action: ObjectAction },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CameraTarget {
    pub x: f32,
    pub y: f32,
    pub zoom: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DialogueLine {
    pub speaker: String,
    pub line: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MusicCue {
    pub cue: String,
    pub volume: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObjectAction {
    pub object_id: String,
    pub action: String,
}

/// Events emitted by [`Player::advance`]. The shell/editor consumes these
/// and drives the real camera, dialogue UI, fade overlay, audio, and
/// object actions. All values are plain data — no callbacks, no rendering.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PlaybackEvent {
    ClipStarted {
        clip_id: String,
    },
    ClipEnded {
        clip_id: String,
    },
    /// Current camera target for this track this frame.
    CameraTarget {
        track_id: String,
        x: f32,
        y: f32,
        zoom: f32,
    },
    /// A dialogue clip became active this step on this track.
    DialogueLine {
        track_id: String,
        speaker: String,
        line: String,
    },
    /// Current fade alpha for this track this frame.
    FadeAlpha {
        track_id: String,
        alpha: f32,
    },
    /// A music clip became active on this track (once per activation).
    MusicCue {
        track_id: String,
        cue: String,
        volume: f32,
    },
    /// An object clip became active on this track.
    ObjectAction {
        track_id: String,
        object_id: String,
        action: String,
    },
    /// Playback reached the end of the timeline.
    Finished,
}

/// Headless playback cursor over a [`Timeline`].
///
/// `advance(dt)` moves time forward by `dt` and returns the events for
/// that step: start/end edges, one-shot events (dialogue / music / object
/// actions fire once when their clip becomes active), and per-frame
/// camera/fade state for every active track.
#[derive(Debug, Clone, Default)]
pub struct Player {
    /// Current time in seconds.
    pub time: f32,
    pub playing: bool,
    active: HashSet<String>,
    finished_emitted: bool,
}

impl Player {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn play(&mut self) {
        self.playing = true;
    }

    pub fn pause(&mut self) {
        self.playing = false;
    }

    /// Jump to time `t`. Clears active/one-shot memory so clips that are
    /// active at the new time fire their start events on the next advance.
    pub fn seek(&mut self, t: f32) {
        if !t.is_finite() {
            return;
        }
        self.time = t.max(0.0);
        self.active.clear();
        self.finished_emitted = false;
    }

    /// Advance by `dt` seconds and return this step's events.
    /// When paused (or `dt <= 0.0`) returns no events and does not move.
    pub fn advance(&mut self, timeline: &Timeline, dt: f32) -> Vec<PlaybackEvent> {
        if !self.playing || !dt.is_finite() || dt <= 0.0 {
            return Vec::new();
        }
        let prev_time = self.time;
        let next_time = prev_time + dt;
        if !next_time.is_finite() {
            return Vec::new();
        }
        self.time = next_time;
        let now_active: HashSet<String> = timeline
            .active_clips(self.time)
            .iter()
            .map(|c| c.id.clone())
            .collect();
        let mut events = Vec::new();

        // Starts crossed during this advance (including clips wholly skipped)
        // are checked at their start time. After a seek/reset, only the
        // endpoint winner on each track is reactivated.
        let mut started: Vec<&Clip> = timeline
            .clips
            .iter()
            .filter(|c| {
                let reactivated_at_endpoint =
                    !self.active.contains(&c.id) && c.is_active_at(self.time);
                let crossed_start =
                    c.start >= prev_time && c.start <= self.time && !self.active.contains(&c.id);
                (reactivated_at_endpoint
                    && timeline
                        .winning_clip(&c.track_id, self.time)
                        .is_some_and(|winner| winner.id == c.id))
                    || (crossed_start
                        && timeline
                            .winning_clip(&c.track_id, c.start)
                            .is_some_and(|winner| winner.id == c.id))
            })
            .collect();
        started.sort_by(|a, b| {
            a.start
                .partial_cmp(&b.start)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        for clip in &started {
            events.push(PlaybackEvent::ClipStarted {
                clip_id: clip.id.clone(),
            });
            match &clip.params {
                ClipParams::Dialogue { speaker, line } => {
                    events.push(PlaybackEvent::DialogueLine {
                        track_id: clip.track_id.clone(),
                        speaker: speaker.clone(),
                        line: line.clone(),
                    })
                }
                ClipParams::Music { cue, volume } => events.push(PlaybackEvent::MusicCue {
                    track_id: clip.track_id.clone(),
                    cue: cue.clone(),
                    volume: *volume,
                }),
                ClipParams::Object { object_id, action } => {
                    events.push(PlaybackEvent::ObjectAction {
                        track_id: clip.track_id.clone(),
                        object_id: object_id.clone(),
                        action: action.clone(),
                    })
                }
                ClipParams::Camera { .. } | ClipParams::Fade { .. } => {}
            }
        }

        // Emit end edges for previously active clips and any clip wholly
        // crossed in this step; endpoint-active clips remain in `active`.
        let mut ended: Vec<&Clip> = timeline
            .clips
            .iter()
            .filter(|c| {
                (self.active.contains(&c.id) && !now_active.contains(&c.id))
                    || (c.start >= prev_time
                        && !self.active.contains(&c.id)
                        && c.start <= self.time
                        && c.end() <= self.time
                        && timeline
                            .winning_clip(&c.track_id, c.start)
                            .is_some_and(|winner| winner.id == c.id))
            })
            .collect();
        ended.sort_by(|a, b| {
            a.end()
                .partial_cmp(&b.end())
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        for clip in ended {
            events.push(PlaybackEvent::ClipEnded {
                clip_id: clip.id.clone(),
            });
        }
        self.active = now_active;

        // Per-frame state from the resolved state at the new time.
        let state = timeline.state_at(self.time);
        for output in state.outputs {
            match output.state {
                TrackOutputState::Camera { target } => {
                    events.push(PlaybackEvent::CameraTarget {
                        track_id: output.track_id,
                        x: target.x,
                        y: target.y,
                        zoom: target.zoom,
                    });
                }
                TrackOutputState::Fade { alpha } => {
                    events.push(PlaybackEvent::FadeAlpha {
                        track_id: output.track_id,
                        alpha,
                    });
                }
                TrackOutputState::Dialogue { .. }
                | TrackOutputState::Music { .. }
                | TrackOutputState::Object { .. } => {}
            }
        }

        // Finished fires once when playback passes the timeline end.
        let end = timeline.duration();
        if end > 0.0 && self.time >= end && !self.finished_emitted {
            self.finished_emitted = true;
            events.push(PlaybackEvent::Finished);
        }
        events
    }

    /// Active clips at the player's current time (scrub preview).
    pub fn active_clips<'a>(&self, timeline: &'a Timeline) -> Vec<&'a Clip> {
        timeline.active_clips(self.time)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_finite_advance_does_not_change_cursor_and_finite_advance_recovers() {
        let timeline = Timeline::new("empty");
        let mut player = Player::new();
        player.play();

        for dt in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(player.advance(&timeline, dt).is_empty());
            assert_eq!(player.time, 0.0);
        }

        assert!(player.advance(&timeline, 0.5).is_empty());
        assert_eq!(player.time, 0.5);
    }

    #[test]
    fn seek_and_finite_advance_cannot_overflow_the_cursor() {
        let timeline = Timeline::new("empty");
        let mut player = Player::new();
        player.play();
        player.seek(f32::MAX);
        assert_eq!(player.time, f32::MAX);

        assert!(player.advance(&timeline, f32::MAX).is_empty());
        assert_eq!(
            player.time,
            f32::MAX,
            "overflow must leave the cursor unchanged"
        );

        player.seek(f32::INFINITY);
        assert_eq!(player.time, f32::MAX, "a non-finite seek is ignored");
        player.seek(f32::NAN);
        assert_eq!(player.time, f32::MAX, "a NaN seek is ignored");

        player.seek(0.0);
        assert!(player.advance(&timeline, 0.5).is_empty());
        assert_eq!(player.time, 0.5);
    }

    fn three_track_timeline() -> Timeline {
        let mut t = Timeline::new("intro");
        t.tracks
            .push(Track::new("cam", "Camera", TrackKind::Camera));
        t.tracks
            .push(Track::new("dlg", "Dialogue", TrackKind::Dialogue));
        t.tracks.push(Track::new("mus", "Music", TrackKind::Music));
        t.clips.push(Clip::new(
            "cam1",
            "cam",
            0.0,
            2.0,
            ClipParams::Camera {
                x: 10.0,
                y: 5.0,
                zoom: 1.0,
            },
        ));
        t.clips.push(Clip::new(
            "dlg1",
            "dlg",
            2.0,
            2.0,
            ClipParams::Dialogue {
                speaker: "Mara".into(),
                line: "Hello, traveller.".into(),
            },
        ));
        t.clips.push(Clip::new(
            "mus1",
            "mus",
            4.0,
            2.0,
            ClipParams::Music {
                cue: "theme".into(),
                volume: 0.8,
            },
        ));
        t
    }

    fn camera_for_track(state: &TimelineState, track_id: &str) -> Option<CameraTarget> {
        state
            .outputs
            .iter()
            .find(|output| output.track_id == track_id)
            .and_then(|output| match &output.state {
                TrackOutputState::Camera { target } => Some(target.clone()),
                _ => None,
            })
    }

    fn fade_for_track(state: &TimelineState, track_id: &str) -> Option<f32> {
        state
            .outputs
            .iter()
            .find(|output| output.track_id == track_id)
            .and_then(|output| match output.state {
                TrackOutputState::Fade { alpha } => Some(alpha),
                _ => None,
            })
    }

    #[test]
    fn same_kind_tracks_are_preserved_in_state_and_playback_events() {
        let mut timeline = Timeline::new("multiple outputs");
        for (id, kind) in [
            ("cam-a", TrackKind::Camera),
            ("cam-b", TrackKind::Camera),
            ("fade-a", TrackKind::Fade),
            ("fade-b", TrackKind::Fade),
            ("dialogue-a", TrackKind::Dialogue),
            ("dialogue-b", TrackKind::Dialogue),
            ("music-a", TrackKind::Music),
            ("music-b", TrackKind::Music),
            ("object-a", TrackKind::Object),
            ("object-b", TrackKind::Object),
        ] {
            timeline.tracks.push(Track::new(id, id, kind));
        }
        for (id, track_id, params) in [
            (
                "camera-a",
                "cam-a",
                ClipParams::Camera {
                    x: 1.0,
                    y: 2.0,
                    zoom: 1.0,
                },
            ),
            (
                "camera-b",
                "cam-b",
                ClipParams::Camera {
                    x: 3.0,
                    y: 4.0,
                    zoom: 2.0,
                },
            ),
            (
                "fade-a-clip",
                "fade-a",
                ClipParams::Fade {
                    from_alpha: 0.0,
                    to_alpha: 1.0,
                },
            ),
            (
                "fade-b-clip",
                "fade-b",
                ClipParams::Fade {
                    from_alpha: 1.0,
                    to_alpha: 0.0,
                },
            ),
            (
                "dialogue-a-clip",
                "dialogue-a",
                ClipParams::Dialogue {
                    speaker: "A".into(),
                    line: "first".into(),
                },
            ),
            (
                "dialogue-b-clip",
                "dialogue-b",
                ClipParams::Dialogue {
                    speaker: "B".into(),
                    line: "second".into(),
                },
            ),
            (
                "music-a-clip",
                "music-a",
                ClipParams::Music {
                    cue: "theme-a".into(),
                    volume: 0.5,
                },
            ),
            (
                "music-b-clip",
                "music-b",
                ClipParams::Music {
                    cue: "theme-b".into(),
                    volume: 0.75,
                },
            ),
            (
                "object-a-clip",
                "object-a",
                ClipParams::Object {
                    object_id: "door-a".into(),
                    action: "open".into(),
                },
            ),
            (
                "object-b-clip",
                "object-b",
                ClipParams::Object {
                    object_id: "door-b".into(),
                    action: "close".into(),
                },
            ),
        ] {
            timeline
                .clips
                .push(Clip::new(id, track_id, 0.0, 2.0, params));
        }
        assert!(timeline.validate().is_ok());

        let state = timeline.state_at(1.0);
        assert_eq!(
            state
                .outputs
                .iter()
                .map(|output| output.track_id.as_str())
                .collect::<Vec<_>>(),
            vec![
                "cam-a",
                "cam-b",
                "fade-a",
                "fade-b",
                "dialogue-a",
                "dialogue-b",
                "music-a",
                "music-b",
                "object-a",
                "object-b"
            ]
        );
        assert_eq!(
            camera_for_track(&state, "cam-a"),
            Some(CameraTarget {
                x: 1.0,
                y: 2.0,
                zoom: 1.0,
            })
        );
        assert_eq!(
            camera_for_track(&state, "cam-b"),
            Some(CameraTarget {
                x: 3.0,
                y: 4.0,
                zoom: 2.0,
            })
        );
        assert!((fade_for_track(&state, "fade-a").unwrap() - 0.5).abs() < 1e-6);
        assert!((fade_for_track(&state, "fade-b").unwrap() - 0.5).abs() < 1e-6);

        let mut player = Player::new();
        player.play();
        let events = player.advance(&timeline, 1.0);
        let camera_tracks = events
            .iter()
            .filter_map(|event| match event {
                PlaybackEvent::CameraTarget { track_id, .. } => Some(track_id.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(camera_tracks, vec!["cam-a", "cam-b"]);
        let fade_tracks = events
            .iter()
            .filter_map(|event| match event {
                PlaybackEvent::FadeAlpha { track_id, .. } => Some(track_id.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(fade_tracks, vec!["fade-a", "fade-b"]);
        let dialogue_tracks = events
            .iter()
            .filter_map(|event| match event {
                PlaybackEvent::DialogueLine { track_id, .. } => Some(track_id.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(dialogue_tracks, vec!["dialogue-a", "dialogue-b"]);
        let music_tracks = events
            .iter()
            .filter_map(|event| match event {
                PlaybackEvent::MusicCue { track_id, .. } => Some(track_id.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(music_tracks, vec!["music-a", "music-b"]);
        let object_tracks = events
            .iter()
            .filter_map(|event| match event {
                PlaybackEvent::ObjectAction { track_id, .. } => Some(track_id.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(object_tracks, vec!["object-a", "object-b"]);
        assert_eq!(
            serde_json::from_str::<TimelineState>(&serde_json::to_string(&state).unwrap()).unwrap(),
            state
        );
        assert_eq!(
            serde_json::from_str::<Vec<PlaybackEvent>>(&serde_json::to_string(&events).unwrap())
                .unwrap(),
            events
        );
    }

    #[test]
    fn three_track_timeline_plays_in_order() {
        let tl = three_track_timeline();
        assert!(tl.validate().is_ok());
        let mut p = Player::new();
        p.play();
        // Step 1s at a time and collect every event.
        let mut all: Vec<PlaybackEvent> = Vec::new();
        for _ in 0..7 {
            all.extend(p.advance(&tl, 1.0));
        }
        // Camera target appears while cam1 is active (t=1), dialogue fires
        // when dlg1 starts (t=2), music fires when mus1 starts (t=4).
        assert!(all
            .iter()
            .any(|e| matches!(e, PlaybackEvent::CameraTarget { x, .. } if *x == 10.0)));
        assert!(all.iter().any(|e| matches!(e, PlaybackEvent::DialogueLine { speaker, line, .. } if speaker == "Mara" && line == "Hello, traveller.")));
        assert!(all
            .iter()
            .any(|e| matches!(e, PlaybackEvent::MusicCue { cue, .. } if cue == "theme")));
        assert!(all.iter().any(|e| matches!(e, PlaybackEvent::Finished)));
        // Order: the dialogue line must come before the music cue.
        let dlg_pos = all
            .iter()
            .position(|e| matches!(e, PlaybackEvent::DialogueLine { .. }))
            .unwrap();
        let mus_pos = all
            .iter()
            .position(|e| matches!(e, PlaybackEvent::MusicCue { .. }))
            .unwrap();
        assert!(dlg_pos < mus_pos);
        // Start/end edges in order: cam1, dlg1, mus1.
        let starts: Vec<&str> = all
            .iter()
            .filter_map(|e| match e {
                PlaybackEvent::ClipStarted { clip_id } => Some(clip_id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(starts, vec!["cam1", "dlg1", "mus1"]);
    }

    #[test]
    fn first_large_advance_emits_start_and_end_for_time_zero_clip() {
        let mut timeline = Timeline::new("first-step skip");
        timeline
            .tracks
            .push(Track::new("dialogue", "Dialogue", TrackKind::Dialogue));
        timeline.clips.push(Clip::new(
            "opening-line",
            "dialogue",
            0.0,
            0.5,
            ClipParams::Dialogue {
                speaker: "Mara".into(),
                line: "Start here".into(),
            },
        ));

        let mut player = Player::new();
        player.play();
        let events = player.advance(&timeline, 1.0);

        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, PlaybackEvent::ClipStarted { clip_id } if clip_id == "opening-line"))
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, PlaybackEvent::DialogueLine { line, .. } if line == "Start here"))
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, PlaybackEvent::ClipEnded { clip_id } if clip_id == "opening-line"))
                .count(),
            1
        );

        let later_events = player.advance(&timeline, 0.25);
        assert!(!later_events
            .iter()
            .any(|event| matches!(event, PlaybackEvent::ClipStarted { clip_id } if clip_id == "opening-line")));
    }

    #[test]
    fn overlapping_clips_resolve_deterministically() {
        let mut tl = Timeline::new("overlap");
        tl.tracks
            .push(Track::new("cam", "Camera", TrackKind::Camera));
        tl.clips.push(Clip::new(
            "a",
            "cam",
            0.0,
            4.0,
            ClipParams::Camera {
                x: 0.0,
                y: 0.0,
                zoom: 1.0,
            },
        ));
        tl.clips.push(Clip::new(
            "b",
            "cam",
            2.0,
            4.0,
            ClipParams::Camera {
                x: 99.0,
                y: 99.0,
                zoom: 2.0,
            },
        ));
        // Overlap region 2.0–4.0: later-starting clip b wins.
        let s = tl.state_at(3.0);
        assert_eq!(
            camera_for_track(&s, "cam"),
            Some(CameraTarget {
                x: 99.0,
                y: 99.0,
                zoom: 2.0
            })
        );
        // Before b starts, a wins.
        assert_eq!(
            camera_for_track(&tl.state_at(1.0), "cam"),
            Some(CameraTarget {
                x: 0.0,
                y: 0.0,
                zoom: 1.0
            })
        );
        // After a ends, b still wins.
        assert_eq!(
            camera_for_track(&tl.state_at(5.0), "cam"),
            Some(CameraTarget {
                x: 99.0,
                y: 99.0,
                zoom: 2.0
            })
        );
        // Deterministic: same answer every call.
        assert_eq!(tl.state_at(3.0), tl.state_at(3.0));
        assert_eq!(tl.winning_clip("cam", 3.0).unwrap().id, "b");
    }

    #[test]
    fn overlapping_same_start_later_clip_wins() {
        let mut tl = Timeline::new("tie");
        tl.tracks
            .push(Track::new("cam", "Camera", TrackKind::Camera));
        tl.clips.push(Clip::new(
            "first",
            "cam",
            0.0,
            2.0,
            ClipParams::Camera {
                x: 1.0,
                y: 1.0,
                zoom: 1.0,
            },
        ));
        tl.clips.push(Clip::new(
            "second",
            "cam",
            0.0,
            2.0,
            ClipParams::Camera {
                x: 2.0,
                y: 2.0,
                zoom: 1.0,
            },
        ));
        assert_eq!(tl.winning_clip("cam", 1.0).unwrap().id, "second");
    }

    #[test]
    fn same_start_playback_emits_events_only_for_later_clip() {
        let mut tl = Timeline::new("same-start playback");
        tl.tracks
            .push(Track::new("d", "Dialogue", TrackKind::Dialogue));
        for (id, line) in [("first", "suppressed"), ("second", "winner")] {
            tl.clips.push(Clip::new(
                id,
                "d",
                1.0,
                2.0,
                ClipParams::Dialogue {
                    speaker: "A".into(),
                    line: line.into(),
                },
            ));
        }
        let mut player = Player::new();
        player.play();
        let events = player.advance(&tl, 1.0);
        let starts: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                PlaybackEvent::ClipStarted { clip_id } => Some(clip_id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(starts, vec!["second"]);
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event,
                    PlaybackEvent::DialogueLine { line, .. } if line == "winner"
                ))
                .count(),
            1
        );
        assert!(!events.iter().any(|event| matches!(event,
            PlaybackEvent::DialogueLine { line, .. } if line == "suppressed"
        )));
    }

    #[test]
    fn overlapping_start_playback_emits_each_clip_when_it_wins() {
        let mut tl = Timeline::new("overlapping starts");
        tl.tracks
            .push(Track::new("d", "Dialogue", TrackKind::Dialogue));
        for (id, start, line) in [("early", 0.0, "early"), ("late", 1.0, "late")] {
            tl.clips.push(Clip::new(
                id,
                "d",
                start,
                3.0,
                ClipParams::Dialogue {
                    speaker: "A".into(),
                    line: line.into(),
                },
            ));
        }
        let mut player = Player::new();
        player.play();
        let mut events = player.advance(&tl, 0.5);
        events.extend(player.advance(&tl, 1.0));
        let starts: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                PlaybackEvent::ClipStarted { clip_id } => Some(clip_id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(starts, vec!["early", "late"]);
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, PlaybackEvent::DialogueLine { .. }))
                .count(),
            2
        );
    }

    #[test]
    fn scrubbing_yields_right_active_clips() {
        let tl = three_track_timeline();
        let mut p = Player::new();
        p.seek(3.0);
        let ids: Vec<&str> = p.active_clips(&tl).iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, vec!["dlg1"]);
        p.seek(0.5);
        let ids: Vec<&str> = p.active_clips(&tl).iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, vec!["cam1"]);
        p.seek(5.0);
        let ids: Vec<&str> = p.active_clips(&tl).iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, vec!["mus1"]);
        p.seek(6.5);
        assert!(p.active_clips(&tl).is_empty());
        // Scrubbing also resets one-shot memory: after seeking back into
        // the music clip, the next advance re-fires its cue once.
        p.seek(4.5);
        p.play();
        let evs = p.advance(&tl, 0.5);
        assert!(evs
            .iter()
            .any(|e| matches!(e, PlaybackEvent::MusicCue { cue, .. } if cue == "theme")));
    }

    #[test]
    fn large_advance_emits_events_for_skipped_clips_once_and_keeps_endpoint_active() {
        let mut tl = Timeline::new("skip");
        tl.tracks
            .push(Track::new("d", "Dialogue", TrackKind::Dialogue));
        tl.clips.push(Clip::new(
            "gone",
            "d",
            1.0,
            1.0,
            ClipParams::Dialogue {
                speaker: "A".into(),
                line: "B".into(),
            },
        ));
        tl.clips.push(Clip::new(
            "here",
            "d",
            4.0,
            2.0,
            ClipParams::Dialogue {
                speaker: "C".into(),
                line: "D".into(),
            },
        ));
        let mut p = Player::new();
        p.play();
        let ev = p.advance(&tl, 4.5);
        for id in ["gone"] {
            assert_eq!(
                ev.iter()
                    .filter(
                        |e| matches!(e, PlaybackEvent::ClipStarted { clip_id } if clip_id == id)
                    )
                    .count(),
                1
            );
            assert_eq!(
                ev.iter()
                    .filter(|e| matches!(e, PlaybackEvent::ClipEnded { clip_id } if clip_id == id))
                    .count(),
                1
            );
        }
        assert_eq!(
            ev.iter()
                .filter(|e| matches!(e, PlaybackEvent::DialogueLine { .. }))
                .count(),
            2
        );
        assert_eq!(
            p.active_clips(&tl)
                .iter()
                .map(|c| c.id.as_str())
                .collect::<Vec<_>>(),
            vec!["here"]
        );
        assert_eq!(
            p.advance(&tl, 0.1)
                .iter()
                .filter(|e| matches!(e, PlaybackEvent::DialogueLine { .. }))
                .count(),
            0
        );
    }

    #[test]
    fn large_advance_does_not_end_suppressed_overlapping_clip() {
        let mut timeline = Timeline::new("suppressed overlap");
        timeline
            .tracks
            .push(Track::new("d", "Dialogue", TrackKind::Dialogue));
        for (id, line) in [("suppressed", "hidden"), ("winner", "shown")] {
            timeline.clips.push(Clip::new(
                id,
                "d",
                1.0,
                1.0,
                ClipParams::Dialogue {
                    speaker: "A".into(),
                    line: line.into(),
                },
            ));
        }
        let mut player = Player::new();
        player.seek(0.5);
        player.play();

        let events = player.advance(&timeline, 2.0);

        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, PlaybackEvent::ClipStarted { clip_id } if clip_id == "winner"))
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, PlaybackEvent::ClipEnded { clip_id } if clip_id == "winner"))
                .count(),
            1
        );
        assert!(!events.iter().any(|event| matches!(
            event,
            PlaybackEvent::ClipStarted { clip_id } | PlaybackEvent::ClipEnded { clip_id }
                if clip_id == "suppressed"
        )));
        assert!(!events.iter().any(|event| matches!(
            event,
            PlaybackEvent::DialogueLine { line, .. } if line == "hidden"
        )));
    }

    #[test]
    fn seeking_into_overlap_emits_only_current_winner_per_track() {
        let mut timeline = Timeline::new("seek into overlap");
        timeline
            .tracks
            .push(Track::new("d", "Dialogue", TrackKind::Dialogue));
        timeline
            .tracks
            .push(Track::new("other", "Other Dialogue", TrackKind::Dialogue));
        timeline.clips.push(Clip::new(
            "early",
            "d",
            0.0,
            10.0,
            ClipParams::Dialogue {
                speaker: "A".into(),
                line: "suppressed".into(),
            },
        ));
        timeline.clips.push(Clip::new(
            "late",
            "d",
            2.0,
            3.0,
            ClipParams::Dialogue {
                speaker: "B".into(),
                line: "winner".into(),
            },
        ));
        timeline.clips.push(Clip::new(
            "other-active",
            "other",
            3.0,
            2.0,
            ClipParams::Dialogue {
                speaker: "C".into(),
                line: "other track".into(),
            },
        ));

        let mut player = Player::new();
        player.seek(4.0);
        player.play();
        let events = player.advance(&timeline, 0.1);
        let started: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                PlaybackEvent::ClipStarted { clip_id } => Some(clip_id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(started, vec!["late", "other-active"]);

        let lines: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                PlaybackEvent::DialogueLine { line, .. } => Some(line.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(lines, vec!["winner", "other track"]);
    }

    #[test]
    fn fade_interpolates_alpha() {
        let mut tl = Timeline::new("fade");
        tl.tracks.push(Track::new("f", "Fade", TrackKind::Fade));
        tl.clips.push(Clip::new(
            "fade1",
            "f",
            0.0,
            2.0,
            ClipParams::Fade {
                from_alpha: 0.0,
                to_alpha: 1.0,
            },
        ));
        assert!((fade_for_track(&tl.state_at(0.0), "f").unwrap() - 0.0).abs() < 1e-6);
        assert!((fade_for_track(&tl.state_at(1.0), "f").unwrap() - 0.5).abs() < 1e-6);
        assert!((fade_for_track(&tl.state_at(1.5), "f").unwrap() - 0.75).abs() < 1e-6);
        assert!(fade_for_track(&tl.state_at(2.5), "f").is_none());
    }

    #[test]
    fn music_cue_emitted_once_per_activation() {
        let tl = three_track_timeline();
        let mut p = Player::new();
        p.seek(3.9);
        p.play();
        let mut cues = 0;
        for _ in 0..10 {
            let evs = p.advance(&tl, 0.25);
            cues += evs
                .iter()
                .filter(|e| matches!(e, PlaybackEvent::MusicCue { .. }))
                .count();
        }
        assert_eq!(
            cues, 1,
            "music cue must fire exactly once while its clip stays active"
        );
    }

    #[test]
    fn paused_player_advances_nothing() {
        let tl = three_track_timeline();
        let mut p = Player::new(); // never played
        assert!(p.advance(&tl, 1.0).is_empty());
        assert_eq!(p.time, 0.0);
    }

    #[test]
    fn serde_round_trip() {
        let tl = three_track_timeline();
        let json = tl.to_json().unwrap();
        let back = Timeline::from_json(&json).unwrap();
        assert_eq!(tl, back);
    }

    #[test]
    fn validate_rejects_bad_timelines() {
        // Unknown track.
        let mut tl = Timeline::new("bad");
        tl.clips.push(Clip::new(
            "c",
            "nope",
            0.0,
            1.0,
            ClipParams::Music {
                cue: "x".into(),
                volume: 1.0,
            },
        ));
        assert!(matches!(
            tl.validate(),
            Err(TimelineError::UnknownTrack(..))
        ));
        // Duplicate clip id.
        let mut tl = Timeline::new("bad");
        tl.tracks.push(Track::new("m", "Music", TrackKind::Music));
        tl.clips.push(Clip::new(
            "c",
            "m",
            0.0,
            1.0,
            ClipParams::Music {
                cue: "x".into(),
                volume: 1.0,
            },
        ));
        tl.clips.push(Clip::new(
            "c",
            "m",
            2.0,
            1.0,
            ClipParams::Music {
                cue: "y".into(),
                volume: 1.0,
            },
        ));
        assert!(matches!(
            tl.validate(),
            Err(TimelineError::DuplicateClip(..))
        ));
        // Kind mismatch: camera params on a music track.
        let mut tl = Timeline::new("bad");
        tl.tracks.push(Track::new("m", "Music", TrackKind::Music));
        tl.clips.push(Clip::new(
            "c",
            "m",
            0.0,
            1.0,
            ClipParams::Camera {
                x: 0.0,
                y: 0.0,
                zoom: 1.0,
            },
        ));
        assert!(matches!(
            tl.validate(),
            Err(TimelineError::KindMismatch(..))
        ));
        // Non-positive duration.
        let mut tl = Timeline::new("bad");
        tl.tracks.push(Track::new("m", "Music", TrackKind::Music));
        tl.clips.push(Clip::new(
            "c",
            "m",
            0.0,
            0.0,
            ClipParams::Music {
                cue: "x".into(),
                volume: 1.0,
            },
        ));
        assert!(matches!(tl.validate(), Err(TimelineError::BadRange(..))));
    }

    #[test]
    fn validate_rejects_non_finite_and_overflowing_clip_ranges() {
        let mut tl = Timeline::new("bad range");
        tl.tracks.push(Track::new("m", "Music", TrackKind::Music));
        for (start, duration) in [
            (f32::NAN, 1.0),
            (f32::INFINITY, 1.0),
            (0.0, f32::INFINITY),
            (f32::MAX, f32::MAX),
        ] {
            tl.clips.clear();
            tl.clips.push(Clip::new(
                "c",
                "m",
                start,
                duration,
                ClipParams::Music {
                    cue: "x".into(),
                    volume: 1.0,
                },
            ));
            assert!(matches!(tl.validate(), Err(TimelineError::BadRange(..))));
        }
    }

    #[test]
    fn validate_rejects_non_finite_fade_values_and_out_of_range_audio_values() {
        let mut timeline = Timeline::new("invalid parameters");
        timeline
            .tracks
            .push(Track::new("f", "Fade", TrackKind::Fade));
        timeline.clips.push(Clip::new(
            "fade",
            "f",
            0.0,
            1.0,
            ClipParams::Fade {
                from_alpha: f32::NAN,
                to_alpha: 1.0,
            },
        ));
        assert!(matches!(
            timeline.validate(),
            Err(TimelineError::BadParams(..))
        ));

        timeline.tracks.clear();
        timeline
            .tracks
            .push(Track::new("m", "Music", TrackKind::Music));
        timeline.clips.clear();
        timeline.clips.push(Clip::new(
            "music",
            "m",
            0.0,
            1.0,
            ClipParams::Music {
                cue: "x".into(),
                volume: 1.1,
            },
        ));
        assert!(matches!(
            timeline.validate(),
            Err(TimelineError::BadParams(..))
        ));
    }
}
