//! Timeline panel (Round 3, item 23).
//!
//! Cutscene/timeline editor — camera moves, dialogue, fades, music
//! cues as dropdown rows on a timeline (see the `timeline` crate).
//! This panel is the editor UI over a [`timeline::Timeline`] +
//! [`timeline::Player`]:
//!
//! - timeline rows: one row per track (Camera / Dialogue / Fade /
//!   Music / Object) and one row per clip with its parameters,
//! - add track (kind dropdown) / add clip (default parameters for
//!   the track's kind) / remove clip,
//! - play / pause / seek, current time + active clips.
//!
//! NOTE (binding): NO video-clip binding here — the video worker
//! owns timeline↔video binding in the `video` crate. There is no
//! video track kind and no video clip params in this panel; a
//! `VideoClip` on a `GameObject` (engine-core item 35) is a
//! different thing and is not touched here.
//!
//! ## Shell insertion (coordinator)
//!
//! ```rust,ignore
//! // crates/editor/src/state.rs — field on EditorState:
//! pub timeline_panel: crate::panels::timeline::TimelinePanelState,
//! // EditorState::new — init:
//! timeline_panel: crate::panels::timeline::TimelinePanelState::default(),
//! // crates/editor/src/shell.rs — render_right, below the scripts
//! // panel:
//! .child(crate::panels::timeline::render_timeline_panel(cx, &self.editor.timeline_panel))
//! // Play loop / editor tick (shell or app, once per frame while
//! // the timeline is playing):
//! //   let events = self.editor.timeline_panel.tick(dt_secs);
//! ```

use crate::panels::{Panel, PanelAction, PanelRow};
#[cfg(feature = "gpui")]
use crate::panels::render_panel;
use std::cell::RefCell;
use std::rc::Rc;
use timeline::{Clip, ClipParams, PlaybackEvent, Player, Timeline, Track, TrackKind};

#[cfg(feature = "gpui")]
use gpui::{Context, Div, Stateful};
#[cfg(feature = "gpui")]
use crate::shell::EditorView;

fn track_kind_label(kind: TrackKind) -> &'static str {
    match kind {
        TrackKind::Camera => "Camera",
        TrackKind::Dialogue => "Dialogue",
        TrackKind::Fade => "Fade",
        TrackKind::Music => "Music",
        TrackKind::Object => "Object",
    }
}

fn cycle_track_kind(kind: TrackKind) -> TrackKind {
    match kind {
        TrackKind::Camera => TrackKind::Dialogue,
        TrackKind::Dialogue => TrackKind::Fade,
        TrackKind::Fade => TrackKind::Music,
        TrackKind::Music => TrackKind::Object,
        TrackKind::Object => TrackKind::Camera,
    }
}

/// Default clip parameters for a track kind (the panel's "add
/// clip" fills these in; the user edits the values from the
/// inspector — start/duration editing is shell follow-up).
pub fn default_params(kind: TrackKind) -> ClipParams {
    match kind {
        TrackKind::Camera => ClipParams::Camera {
            x: 0.0,
            y: 0.0,
            zoom: 1.0,
        },
        TrackKind::Dialogue => ClipParams::Dialogue {
            speaker: String::new(),
            line: String::new(),
        },
        TrackKind::Fade => ClipParams::Fade {
            from_alpha: 0.0,
            to_alpha: 1.0,
        },
        TrackKind::Music => ClipParams::Music {
            cue: String::new(),
            volume: 0.8,
        },
        TrackKind::Object => ClipParams::Object {
            object_id: String::new(),
            action: String::new(),
        },
    }
}

/// One-line label for clip parameters, for the clip row.
pub fn params_label(params: &ClipParams) -> String {
    match params {
        ClipParams::Camera { x, y, zoom } => format!("camera → ({x}, {y}) zoom {zoom}"),
        ClipParams::Dialogue { speaker, line } => format!("{speaker}: “{line}”"),
        ClipParams::Fade {
            from_alpha,
            to_alpha,
        } => format!("fade {from_alpha} → {to_alpha}"),
        ClipParams::Music { cue, volume } => format!("music '{cue}' at {volume}"),
        ClipParams::Object { object_id, action } => format!("{object_id} does '{action}'"),
    }
}

fn cycle_params(params: &ClipParams) -> ClipParams {
    default_params(match params {
        ClipParams::Camera { .. } => TrackKind::Dialogue,
        ClipParams::Dialogue { .. } => TrackKind::Fade,
        ClipParams::Fade { .. } => TrackKind::Music,
        ClipParams::Music { .. } => TrackKind::Object,
        ClipParams::Object { .. } => TrackKind::Camera,
    })
}

#[derive(Debug)]
struct Inner {
    timeline: Timeline,
    player: Player,
    selected_track: Option<String>,
    selected_clip: Option<String>,
    new_track_kind: TrackKind,
    last_events: Vec<PlaybackEvent>,
    status: String,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            timeline: Timeline::new("Cutscene 1"),
            player: Player::new(),
            selected_track: None,
            selected_clip: None,
            new_track_kind: TrackKind::Camera,
            last_events: Vec::new(),
            status: "No tracks yet — add one below.".into(),
        }
    }
}

/// The Timeline panel's state. The shell owns one of these inside
/// [`crate::state::EditorState`] (`timeline_panel`).
#[derive(Debug, Clone, Default)]
pub struct TimelinePanelState {
    inner: Rc<RefCell<Inner>>,
}

impl TimelinePanelState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the timeline (e.g. on project load).
    pub fn set_timeline(&self, timeline: Timeline) {
        let mut inner = self.inner.borrow_mut();
        inner.timeline = timeline;
        inner.player = Player::new();
        inner.selected_track = None;
        inner.selected_clip = None;
        inner.status = format!("Timeline '{}' loaded.", inner.timeline.name);
    }

    /// The timeline (for project save).
    pub fn timeline(&self) -> Timeline {
        self.inner.borrow().timeline.clone()
    }

    /// Current player time in seconds.
    pub fn time(&self) -> f32 {
        self.inner.borrow().player.time
    }

    /// Is the player playing?
    pub fn playing(&self) -> bool {
        self.inner.borrow().player.playing
    }

    /// Status line (last action / error).
    pub fn status_line(&self) -> String {
        self.inner.borrow().status.clone()
    }

    /// Add a track of the given kind.
    pub fn add_track(&self, kind: TrackKind) -> String {
        let mut inner = self.inner.borrow_mut();
        let id = format!("track-{}", inner.timeline.tracks.len() + 1);
        let name = format!("{} {}", track_kind_label(kind), inner.timeline.tracks.len() + 1);
        inner.timeline.tracks.push(Track::new(&id, &name, kind));
        inner.selected_track = Some(id.clone());
        inner.status = format!("Added {name} track.");
        id
    }

    /// Add a clip with default parameters to the selected track,
    /// placed after the track's last clip. Validates; on failure
    /// the clip is not added and the error is the status.
    pub fn add_clip_to_selected(&self) -> Result<String, String> {
        let mut inner = self.inner.borrow_mut();
        let Some(track_id) = inner.selected_track.clone() else {
            return Err("Select a track first.".into());
        };
        let Some(track) = inner.timeline.tracks.iter().find(|t| t.id == track_id) else {
            return Err(format!("Track '{track_id}' is gone."));
        };
        let kind = track.kind;
        let start = inner
            .timeline
            .clips
            .iter()
            .filter(|c| c.track_id == track_id)
            .map(|c| c.end())
            .fold(0.0f32, f32::max);
        let id = format!("clip-{}", inner.timeline.clips.len() + 1);
        let clip = Clip::new(&id, &track_id, start, 2.0, default_params(kind));
        inner.timeline.clips.push(clip);
        if let Err(e) = inner.timeline.validate() {
            inner.timeline.clips.retain(|c| c.id != id);
            inner.status = format!("Could not add clip: {e}");
            return Err(e.to_string());
        }
        inner.selected_clip = Some(id.clone());
        inner.status = format!("Added a {} clip at {start}s.", track_kind_label(kind));
        Ok(id)
    }

    /// Remove the selected clip.
    pub fn remove_selected_clip(&self) -> bool {
        let mut inner = self.inner.borrow_mut();
        let Some(id) = inner.selected_clip.clone() else {
            inner.status = "Select a clip first.".into();
            return false;
        };
        let before = inner.timeline.clips.len();
        inner.timeline.clips.retain(|c| c.id != id);
        if inner.timeline.clips.len() < before {
            inner.selected_clip = None;
            inner.status = format!("Removed clip '{id}'.");
            true
        } else {
            inner.status = format!("Clip '{id}' is gone already.");
            false
        }
    }

    /// Advance the player by `dt` seconds; returns this step's
    /// playback events (the shell feeds them to the game).
    pub fn tick(&self, dt: f32) -> Vec<PlaybackEvent> {
        // Split borrows: the player needs `&mut` while the timeline
        // is borrowed `&` for the same call.
        let mut inner = self.inner.borrow_mut();
        let Inner { player, timeline, .. } = &mut *inner;
        let events = player.advance(timeline, dt);
        if !events.is_empty() {
            inner.last_events = events.clone();
            inner.status = format!("{} playback event(s) at {:.1}s.", events.len(), inner.player.time);
        }
        events
    }

    /// Play / pause / seek-to-start (panel buttons).
    pub fn play(&self) {
        self.inner.borrow_mut().player.play();
    }
    pub fn pause(&self) {
        self.inner.borrow_mut().player.pause();
    }
    pub fn seek_to_start(&self) {
        self.inner.borrow_mut().player.seek(0.0);
    }
}

impl Panel for TimelinePanelState {
    fn title(&self) -> String {
        "Timeline — cutscenes".into()
    }

    fn rows(&self) -> Vec<PanelRow> {
        let inner = self.inner.borrow();
        let mut rows = vec![
            PanelRow::Text(inner.status.clone()),
            PanelRow::Text(format!(
                "Timeline '{}' · duration {:.1}s · time {:.1}s {}",
                inner.timeline.name,
                inner.timeline.duration(),
                inner.player.time,
                if inner.player.playing { "(playing)" } else { "(paused)" }
            )),
        ];
        if inner.timeline.tracks.is_empty() {
            rows.push(PanelRow::Text("No tracks yet — add one below.".into()));
        }
        for track in &inner.timeline.tracks {
            rows.push(PanelRow::Select {
                id: format!("track:{}", track.id),
                label: format!("[{}] {}", track_kind_label(track.kind), track.name),
                selected: inner.selected_track.as_deref() == Some(track.id.as_str()),
            });
            if inner.selected_track.as_deref() == Some(track.id.as_str()) {
                for clip in inner.timeline.clips.iter().filter(|c| c.track_id == track.id) {
                    rows.push(PanelRow::Select {
                        id: format!("clip:{}", clip.id),
                        label: format!(
                            "  {:.1}s–{:.1}s · {}",
                            clip.start,
                            clip.end(),
                            params_label(&clip.params)
                        ),
                        selected: inner.selected_clip.as_deref() == Some(clip.id.as_str()),
                    });
                }
                if let Some(clip) = inner
                    .selected_clip
                    .as_ref()
                    .and_then(|id| inner.timeline.clips.iter().find(|c| &c.id == id))
                {
                    rows.push(PanelRow::Dropdown {
                        id: "clip-kind".into(),
                        label: "Selected clip kind".into(),
                        current: track_kind_label(clip.params.track_kind()).into(),
                    });
                }
            }
        }
        // Active clips right now, at the playhead.
        let active = inner.timeline.active_clips(inner.player.time);
        if !active.is_empty() {
            let labels: Vec<String> = active.iter().map(|c| params_label(&c.params)).collect();
            rows.push(PanelRow::Text(format!("Active now: {}.", labels.join(" · "))));
        }
        rows.push(PanelRow::Dropdown {
            id: "new-track-kind".into(),
            label: "New track kind".into(),
            current: track_kind_label(inner.new_track_kind).into(),
        });
        rows.push(PanelRow::Button {
            id: "add-track".into(),
            label: "Add track".into(),
        });
        rows.push(PanelRow::Button {
            id: "add-clip".into(),
            label: "Add clip to selected track".into(),
        });
        rows.push(PanelRow::Button {
            id: "remove-clip".into(),
            label: "Remove selected clip".into(),
        });
        rows.push(PanelRow::Button {
            id: "play".into(),
            label: if inner.player.playing { "Pause" } else { "Play" }.into(),
        });
        rows.push(PanelRow::Button {
            id: "seek-start".into(),
            label: "Seek to start".into(),
        });
        rows
    }

    fn apply(&self, action: PanelAction) {
        match action {
            PanelAction::Select(id) => {
                if let Some(track_id) = id.strip_prefix("track:") {
                    let mut inner = self.inner.borrow_mut();
                    inner.selected_track = Some(track_id.to_string());
                    inner.selected_clip = None;
                } else if let Some(clip_id) = id.strip_prefix("clip:") {
                    self.inner.borrow_mut().selected_clip = Some(clip_id.to_string());
                }
            }
            PanelAction::Cycle(id) => match id.as_str() {
                "new-track-kind" => {
                    let mut inner = self.inner.borrow_mut();
                    inner.new_track_kind = cycle_track_kind(inner.new_track_kind);
                }
                "clip-kind" => {
                    let mut inner = self.inner.borrow_mut();
                    if let Some(clip_id) = inner.selected_clip.clone() {
                        if let Some(clip) =
                            inner.timeline.clips.iter_mut().find(|c| c.id == clip_id)
                        {
                            clip.params = cycle_params(&clip.params);
                            inner.status = format!(
                                "Clip is now a {} clip.",
                                track_kind_label(clip.params.track_kind())
                            );
                        }
                    }
                }
                _ => {}
            },
            PanelAction::Press(id) => match id.as_str() {
                "add-track" => {
                    let kind = self.inner.borrow().new_track_kind;
                    self.add_track(kind);
                }
                "add-clip" => {
                    if let Err(e) = self.add_clip_to_selected() {
                        self.inner.borrow_mut().status = e;
                    }
                }
                "remove-clip" => {
                    self.remove_selected_clip();
                }
                "play" => {
                    let playing = self.inner.borrow().player.playing;
                    if playing {
                        self.pause();
                    } else {
                        self.play();
                    }
                }
                "seek-start" => self.seek_to_start(),
                _ => {}
            },
            // No checkbox rows on this panel — toggles are ignored.
            PanelAction::Toggle(_) => {}
            PanelAction::SetText { .. } => {}
        }
    }
}

/// Render the Timeline panel (GPUI desktop shell). See the module
/// docs for the shell insertion lines.
#[cfg(feature = "gpui")]
pub fn render_timeline_panel(cx: &mut Context<EditorView>, panel: &TimelinePanelState) -> Stateful<Div> {
    render_panel(cx, "timeline", panel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_and_clips_list_as_rows() {
        let panel = TimelinePanelState::new();
        panel.add_track(TrackKind::Camera);
        panel.add_track(TrackKind::Dialogue);
        panel.apply(PanelAction::Select("track:track-1".into()));
        panel.apply(PanelAction::Press("add-clip".into()));
        panel.apply(PanelAction::Press("add-clip".into()));
        let rows = panel.rows();
        assert!(rows.iter().any(|r| matches!(r, PanelRow::Select { label, .. } if label.contains("[Camera]"))));
        assert!(rows.iter().any(|r| matches!(r, PanelRow::Select { label, .. } if label.contains("0.0s–2.0s · camera"))));
        assert!(rows.iter().any(|r| matches!(r, PanelRow::Select { label, .. } if label.contains("2.0s–4.0s · camera"))));
        assert_eq!(panel.timeline().duration(), 4.0);
    }

    #[test]
    fn add_clip_without_a_track_is_a_clean_status() {
        let panel = TimelinePanelState::new();
        let err = panel.add_clip_to_selected().unwrap_err();
        assert!(err.contains("Select a track first"));
    }

    #[test]
    fn clip_kind_dropdown_cycles_params() {
        let panel = TimelinePanelState::new();
        panel.add_track(TrackKind::Fade);
        panel.apply(PanelAction::Press("add-clip".into()));
        panel.apply(PanelAction::Cycle("clip-kind".into()));
        assert!(matches!(
            panel.timeline().clips[0].params,
            ClipParams::Music { .. }
        ));
    }

    #[test]
    fn play_advances_and_reports_active_clips() {
        let panel = TimelinePanelState::new();
        panel.add_track(TrackKind::Music);
        panel.apply(PanelAction::Press("add-clip".into()));
        panel.apply(PanelAction::Press("play".into()));
        let events = panel.tick(0.5);
        assert!((panel.time() - 0.5).abs() < 1e-6);
        assert!(!events.is_empty(), "music clip start fires an event");
        assert!(panel.rows().iter().any(|r| matches!(r, PanelRow::Text(t) if t.contains("Active now: music"))));
    }

    #[test]
    fn seek_to_start_rewinds() {
        let panel = TimelinePanelState::new();
        panel.add_track(TrackKind::Camera);
        panel.apply(PanelAction::Press("add-clip".into()));
        panel.apply(PanelAction::Press("play".into()));
        panel.tick(1.0);
        panel.apply(PanelAction::Press("seek-start".into()));
        assert_eq!(panel.time(), 0.0);
    }

    #[test]
    fn no_video_clip_kind_exists() {
        // Binding: video binding is the video worker's job, not this
        // panel's. The crate has no Video track kind to offer.
        let kinds = [
            TrackKind::Camera,
            TrackKind::Dialogue,
            TrackKind::Fade,
            TrackKind::Music,
            TrackKind::Object,
        ];
        assert_eq!(kinds.len(), 5);
        for kind in kinds {
            let params = default_params(kind);
            assert_eq!(params.track_kind(), kind);
        }
    }
}
