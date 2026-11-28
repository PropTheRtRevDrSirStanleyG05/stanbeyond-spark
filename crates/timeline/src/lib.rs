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
    pub fn new(id: impl Into<String>, track_id: impl Into<String>, start: f32, duration: f32, params: ClipParams) -> Self {
        Self { id: id.into(), track_id: track_id.into(), start, duration, params }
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
        Self { id: id.into(), name: name.into(), kind }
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
        Self { name: name.into(), tracks: Vec::new(), clips: Vec::new() }
    }

    /// Total length: the latest clip end, or 0.0 when there are no clips.
    pub fn duration(&self) -> f32 {
        self.clips.iter().map(|c| c.end()).fold(0.0f32, f32::max)
    }

    /// Validate ids, track references, kinds, and ranges.
    pub fn validate(&self) -> Result<(), TimelineError> {
        let mut track_ids = HashSet::new();
        let mut kinds: std::collections::HashMap<&str, TrackKind> = std::collections::HashMap::new();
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
            if c.start < 0.0 || c.duration <= 0.0 {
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

    /// The resolved playback state at time `t`: one value per track kind,
    /// after overlap resolution. `None` fields mean "no clip of that kind
    /// is active at `t`" — the consumer keeps its previous value.
    pub fn state_at(&self, t: f32) -> TimelineState {
        let mut state = TimelineState::default();
        for track in &self.tracks {
            let Some(clip) = self.winning_clip(&track.id, t) else {
                continue;
            };
            match &clip.params {
                ClipParams::Camera { x, y, zoom } => {
                    state.camera = Some(CameraTarget { x: *x, y: *y, zoom: *zoom });
                }
                ClipParams::Dialogue { speaker, line } => {
                    state.dialogue = Some(DialogueLine { speaker: speaker.clone(), line: line.clone() });
                }
                ClipParams::Fade { from_alpha, to_alpha } => {
                    let p = clip.progress_at(t);
                    state.fade_alpha = Some(from_alpha + (to_alpha - from_alpha) * p);
                }
                ClipParams::Music { cue, volume } => {
                    state.music = Some(MusicCue { cue: cue.clone(), volume: *volume });
                }
                ClipParams::Object { object_id, action } => {
                    state.object_action = Some(ObjectAction {
                        object_id: object_id.clone(),
                        action: action.clone(),
                    });
                }
            }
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

/// Resolved playback state at one instant — plain data for the consumer.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TimelineState {
    pub camera: Option<CameraTarget>,
    pub dialogue: Option<DialogueLine>,
    pub fade_alpha: Option<f32>,
    pub music: Option<MusicCue>,
    pub object_action: Option<ObjectAction>,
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
    ClipStarted { clip_id: String },
    ClipEnded { clip_id: String },
    /// Current camera target this frame (from the winning camera clip).
    CameraTarget { x: f32, y: f32, zoom: f32 },
    /// A dialogue clip became active this step.
    DialogueLine { speaker: String, line: String },
    /// Current fade alpha this frame (from the winning fade clip).
    FadeAlpha(f32),
    /// A music clip became active this step (emitted once per activation).
    MusicCue { cue: String, volume: f32 },
    /// An object clip became active this step.
    ObjectAction { object_id: String, action: String },
    /// Playback reached the end of the timeline.
    Finished,
}

/// Headless playback cursor over a [`Timeline`].
///
/// `advance(dt)` moves time forward by `dt` and returns the events for
/// that step: start/end edges, one-shot events (dialogue / music / object
/// actions fire once when their clip becomes active), and per-frame state
/// (camera target + fade alpha, emitted every step while active so a
/// consumer polling each frame always has current values).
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
        self.time = t.max(0.0);
        self.active.clear();
        self.finished_emitted = false;
    }

    /// Advance by `dt` seconds and return this step's events.
    /// When paused (or `dt <= 0.0`) returns no events and does not move.
    pub fn advance(&mut self, timeline: &Timeline, dt: f32) -> Vec<PlaybackEvent> {
        if !self.playing || dt <= 0.0 {
            return Vec::new();
        }
        let prev_time = self.time;
        self.time += dt;
        let now_active: HashSet<String> = timeline
            .active_clips(self.time)
            .iter()
            .map(|c| c.id.clone())
            .collect();
        let mut events = Vec::new();

        // Start edges: clips active now that were not active before.
        // Order by clip start, then timeline order, for determinism.
        let mut started: Vec<&Clip> = timeline
            .active_clips(self.time)
            .into_iter()
            .filter(|c| !self.active.contains(&c.id))
            .collect();
        started.sort_by(|a, b| {
            a.start
                .partial_cmp(&b.start)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        for clip in started {
            events.push(PlaybackEvent::ClipStarted { clip_id: clip.id.clone() });
            match &clip.params {
                ClipParams::Dialogue { speaker, line } => {
                    events.push(PlaybackEvent::DialogueLine { speaker: speaker.clone(), line: line.clone() });
                }
                ClipParams::Music { cue, volume } => {
                    events.push(PlaybackEvent::MusicCue { cue: cue.clone(), volume: *volume });
                }
                ClipParams::Object { object_id, action } => {
                    events.push(PlaybackEvent::ObjectAction {
                        object_id: object_id.clone(),
                        action: action.clone(),
                    });
                }
                ClipParams::Camera { .. } | ClipParams::Fade { .. } => {}
            }
        }

        // End edges: clips that were active and no longer are.
        let mut ended: Vec<&Clip> = timeline
            .clips
            .iter()
            .filter(|c| self.active.contains(&c.id) && !now_active.contains(&c.id))
            .collect();
        ended.sort_by(|a, b| a.end().partial_cmp(&b.end()).unwrap_or(std::cmp::Ordering::Equal));
        for clip in ended {
            events.push(PlaybackEvent::ClipEnded { clip_id: clip.id.clone() });
        }
        self.active = now_active;

        // Per-frame state from the resolved state at the new time.
        let state = timeline.state_at(self.time);
        if let Some(cam) = state.camera {
            events.push(PlaybackEvent::CameraTarget { x: cam.x, y: cam.y, zoom: cam.zoom });
        }
        if let Some(alpha) = state.fade_alpha {
            events.push(PlaybackEvent::FadeAlpha(alpha));
        }

        // Finished fires once when playback passes the timeline end.
        let end = timeline.duration();
        if end > 0.0 && self.time >= end && !self.finished_emitted {
            self.finished_emitted = true;
            events.push(PlaybackEvent::Finished);
        }
        let _ = prev_time;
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

    fn three_track_timeline() -> Timeline {
        let mut t = Timeline::new("intro");
        t.tracks.push(Track::new("cam", "Camera", TrackKind::Camera));
        t.tracks.push(Track::new("dlg", "Dialogue", TrackKind::Dialogue));
        t.tracks.push(Track::new("mus", "Music", TrackKind::Music));
        t.clips.push(Clip::new(
            "cam1",
            "cam",
            0.0,
            2.0,
            ClipParams::Camera { x: 10.0, y: 5.0, zoom: 1.0 },
        ));
        t.clips.push(Clip::new(
            "dlg1",
            "dlg",
            2.0,
            2.0,
            ClipParams::Dialogue { speaker: "Mara".into(), line: "Hello, traveller.".into() },
        ));
        t.clips.push(Clip::new(
            "mus1",
            "mus",
            4.0,
            2.0,
            ClipParams::Music { cue: "theme".into(), volume: 0.8 },
        ));
        t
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
        assert!(all.iter().any(|e| matches!(e, PlaybackEvent::CameraTarget { x, .. } if *x == 10.0)));
        assert!(all.iter().any(|e| matches!(e, PlaybackEvent::DialogueLine { speaker, line } if speaker == "Mara" && line == "Hello, traveller.")));
        assert!(all.iter().any(|e| matches!(e, PlaybackEvent::MusicCue { cue, .. } if cue == "theme")));
        assert!(all.iter().any(|e| matches!(e, PlaybackEvent::Finished)));
        // Order: the dialogue line must come before the music cue.
        let dlg_pos = all.iter().position(|e| matches!(e, PlaybackEvent::DialogueLine { .. })).unwrap();
        let mus_pos = all.iter().position(|e| matches!(e, PlaybackEvent::MusicCue { .. })).unwrap();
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
    fn overlapping_clips_resolve_deterministically() {
        let mut tl = Timeline::new("overlap");
        tl.tracks.push(Track::new("cam", "Camera", TrackKind::Camera));
        tl.clips.push(Clip::new("a", "cam", 0.0, 4.0, ClipParams::Camera { x: 0.0, y: 0.0, zoom: 1.0 }));
        tl.clips.push(Clip::new("b", "cam", 2.0, 4.0, ClipParams::Camera { x: 99.0, y: 99.0, zoom: 2.0 }));
        // Overlap region 2.0–4.0: later-starting clip b wins.
        let s = tl.state_at(3.0);
        assert_eq!(s.camera, Some(CameraTarget { x: 99.0, y: 99.0, zoom: 2.0 }));
        // Before b starts, a wins.
        assert_eq!(tl.state_at(1.0).camera, Some(CameraTarget { x: 0.0, y: 0.0, zoom: 1.0 }));
        // After a ends, b still wins.
        assert_eq!(tl.state_at(5.0).camera, Some(CameraTarget { x: 99.0, y: 99.0, zoom: 2.0 }));
        // Deterministic: same answer every call.
        assert_eq!(tl.state_at(3.0), tl.state_at(3.0));
        assert_eq!(tl.winning_clip("cam", 3.0).unwrap().id, "b");
    }

    #[test]
    fn overlapping_same_start_later_clip_wins() {
        let mut tl = Timeline::new("tie");
        tl.tracks.push(Track::new("cam", "Camera", TrackKind::Camera));
        tl.clips.push(Clip::new("first", "cam", 0.0, 2.0, ClipParams::Camera { x: 1.0, y: 1.0, zoom: 1.0 }));
        tl.clips.push(Clip::new("second", "cam", 0.0, 2.0, ClipParams::Camera { x: 2.0, y: 2.0, zoom: 1.0 }));
        assert_eq!(tl.winning_clip("cam", 1.0).unwrap().id, "second");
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
        assert!(evs.iter().any(|e| matches!(e, PlaybackEvent::MusicCue { cue, .. } if cue == "theme")));
    }

    #[test]
    fn fade_interpolates_alpha() {
        let mut tl = Timeline::new("fade");
        tl.tracks.push(Track::new("f", "Fade", TrackKind::Fade));
        tl.clips.push(Clip::new("fade1", "f", 0.0, 2.0, ClipParams::Fade { from_alpha: 0.0, to_alpha: 1.0 }));
        assert!((tl.state_at(0.0).fade_alpha.unwrap() - 0.0).abs() < 1e-6);
        assert!((tl.state_at(1.0).fade_alpha.unwrap() - 0.5).abs() < 1e-6);
        assert!((tl.state_at(1.5).fade_alpha.unwrap() - 0.75).abs() < 1e-6);
        assert!(tl.state_at(2.5).fade_alpha.is_none());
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
            cues += evs.iter().filter(|e| matches!(e, PlaybackEvent::MusicCue { .. })).count();
        }
        assert_eq!(cues, 1, "music cue must fire exactly once while its clip stays active");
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
        tl.clips.push(Clip::new("c", "nope", 0.0, 1.0, ClipParams::Music { cue: "x".into(), volume: 1.0 }));
        assert!(matches!(tl.validate(), Err(TimelineError::UnknownTrack(..))));
        // Duplicate clip id.
        let mut tl = Timeline::new("bad");
        tl.tracks.push(Track::new("m", "Music", TrackKind::Music));
        tl.clips.push(Clip::new("c", "m", 0.0, 1.0, ClipParams::Music { cue: "x".into(), volume: 1.0 }));
        tl.clips.push(Clip::new("c", "m", 2.0, 1.0, ClipParams::Music { cue: "y".into(), volume: 1.0 }));
        assert!(matches!(tl.validate(), Err(TimelineError::DuplicateClip(..))));
        // Kind mismatch: camera params on a music track.
        let mut tl = Timeline::new("bad");
        tl.tracks.push(Track::new("m", "Music", TrackKind::Music));
        tl.clips.push(Clip::new("c", "m", 0.0, 1.0, ClipParams::Camera { x: 0.0, y: 0.0, zoom: 1.0 }));
        assert!(matches!(tl.validate(), Err(TimelineError::KindMismatch(..))));
        // Non-positive duration.
        let mut tl = Timeline::new("bad");
        tl.tracks.push(Track::new("m", "Music", TrackKind::Music));
        tl.clips.push(Clip::new("c", "m", 0.0, 0.0, ClipParams::Music { cue: "x".into(), volume: 1.0 }));
        assert!(matches!(tl.validate(), Err(TimelineError::BadRange(..))));
    }
}
