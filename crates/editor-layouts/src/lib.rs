//! STANBEYOND Spark — editor-layouts (Round 5, item 44)
//!
//! Editor layouts + live value tweaking: detachable panels, saved
//! layouts, and tweak-while-playing sessions.
//!
//! This crate is model-only (no GPUI / wgpu code): the shell worker
//! owns the actual panel windows and the Play loop; this crate owns
//! the data and the rules.
//!
//! Rules (binding, Stanley 2026-11-27):
//! - Panels dock to a position chosen from a dropdown enum
//!   ([`DockPosition`]); any panel can be detached (floating) and
//!   re-attached. Layouts are named and saved (serde JSON).
//! - A live-tweak session targets one object + one property. It is
//!   active ONLY while Play is running: values apply live while
//!   playing and revert on stop UNLESS the user explicitly ticked
//!   the "keep" checkbox ([`TweakSession::keep_on_stop`]).
//! - Tweaking a locked property is refused with a clean error —
//!   never silently applied.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Dock position for a panel — a dropdown enum in the editor UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DockPosition {
    Left,
    Right,
    Top,
    Bottom,
    Center,
    Floating,
}

impl DockPosition {
    /// All values, in dropdown order.
    pub fn all() -> &'static [DockPosition] {
        &[
            DockPosition::Left,
            DockPosition::Right,
            DockPosition::Top,
            DockPosition::Bottom,
            DockPosition::Center,
            DockPosition::Floating,
        ]
    }

    pub fn label(&self) -> &'static str {
        match self {
            DockPosition::Left => "Left",
            DockPosition::Right => "Right",
            DockPosition::Top => "Top",
            DockPosition::Bottom => "Bottom",
            DockPosition::Center => "Center",
            DockPosition::Floating => "Floating",
        }
    }
}

/// One editor panel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "PanelRaw")]
pub struct Panel {
    pub id: String,
    pub title: String,
    pub dock: DockPosition,
    /// Detached (floating window) vs docked. Detaching sets
    /// `dock` to `Floating` and remembers the previous dock in
    /// `docked_at` so re-attach restores it.
    pub detached: bool,
    #[serde(default)]
    pub docked_at: Option<DockPosition>,
    /// Size in dp (editor UI units).
    pub width_dp: f32,
    pub height_dp: f32,
    pub visible: bool,
}

#[derive(Deserialize)]
struct PanelRaw {
    id: String,
    title: String,
    dock: DockPosition,
    #[serde(default)]
    detached: bool,
    #[serde(default)]
    docked_at: Option<DockPosition>,
    width_dp: f32,
    height_dp: f32,
    visible: bool,
}

impl From<PanelRaw> for Panel {
    fn from(raw: PanelRaw) -> Self {
        let detached = raw.detached || raw.dock == DockPosition::Floating;
        let (dock, docked_at) = if detached {
            let restore_to = raw
                .docked_at
                .filter(|dock| *dock != DockPosition::Floating)
                .or_else(|| (raw.dock != DockPosition::Floating).then_some(raw.dock));
            (DockPosition::Floating, restore_to)
        } else {
            (raw.dock, None)
        };
        Self {
            id: raw.id,
            title: raw.title,
            dock,
            detached,
            docked_at,
            width_dp: raw.width_dp,
            height_dp: raw.height_dp,
            visible: raw.visible,
        }
    }
}

impl Panel {
    pub fn new(id: &str, title: &str, dock: DockPosition, width_dp: f32, height_dp: f32) -> Self {
        let detached = dock == DockPosition::Floating;
        Self {
            id: id.to_string(),
            title: title.to_string(),
            dock,
            detached,
            docked_at: None,
            width_dp: width_dp.max(0.0),
            height_dp: height_dp.max(0.0),
            visible: true,
        }
    }

    /// Detach into a floating window. Returns false if already detached.
    pub fn detach(&mut self) -> bool {
        if self.detached {
            return false;
        }
        self.docked_at = Some(self.dock);
        self.dock = DockPosition::Floating;
        self.detached = true;
        true
    }

    /// Re-attach to the previous dock position (or `dock` if none
    /// was recorded). Returns false if not detached.
    pub fn attach(&mut self) -> bool {
        if !self.detached {
            return false;
        }
        self.dock = self.docked_at.unwrap_or(DockPosition::Left);
        self.docked_at = None;
        self.detached = false;
        true
    }

    /// Re-attach to an explicit dock position.
    /// `Floating` is not a valid attached destination; use `detach` instead.
    pub fn attach_to(&mut self, dock: DockPosition) -> bool {
        if !self.detached || dock == DockPosition::Floating {
            return false;
        }
        self.dock = dock;
        self.docked_at = None;
        self.detached = false;
        true
    }
}

/// A named saved layout: the full panel set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    pub name: String,
    pub panels: Vec<Panel>,
}

impl Layout {
    pub fn new(name: &str, panels: Vec<Panel>) -> Self {
        Self {
            name: name.to_string(),
            panels,
        }
    }

    pub fn panel(&self, id: &str) -> Option<&Panel> {
        self.panels.iter().find(|p| p.id == id)
    }

    pub fn panel_mut(&mut self, id: &str) -> Option<&mut Panel> {
        self.panels.iter_mut().find(|p| p.id == id)
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    pub fn from_json(s: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(s)
    }
}

/// The three separate editor tabs (binding scope): each tab keeps
/// its own layout, so a 2D-viewport arrangement never leaks into
/// the 3D Modeling tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditorTab {
    Viewport2d,
    Viewport3d,
    Modeling3d,
}

/// Default panel set for a tab (ids/titles/docks the shell worker
/// renders; the model does not care what the panels contain).
pub fn default_panels_for(tab: EditorTab) -> Vec<Panel> {
    match tab {
        EditorTab::Viewport2d => vec![
            Panel::new("scene", "Scene", DockPosition::Center, 800.0, 600.0),
            Panel::new("inspector", "Inspector", DockPosition::Right, 300.0, 600.0),
            Panel::new("assets", "Assets", DockPosition::Bottom, 800.0, 200.0),
            Panel::new("chat", "Chat", DockPosition::Left, 300.0, 600.0),
        ],
        EditorTab::Viewport3d => vec![
            Panel::new("scene", "Scene", DockPosition::Center, 800.0, 600.0),
            Panel::new("inspector", "Inspector", DockPosition::Right, 300.0, 600.0),
            Panel::new("assets", "Assets", DockPosition::Bottom, 800.0, 200.0),
            Panel::new("chat", "Chat", DockPosition::Left, 300.0, 600.0),
        ],
        EditorTab::Modeling3d => vec![
            Panel::new("scene", "Scene", DockPosition::Center, 800.0, 600.0),
            Panel::new(
                "glb-search",
                "GLB Library",
                DockPosition::Left,
                320.0,
                600.0,
            ),
            Panel::new("rag", "RAG Code-Gen", DockPosition::Right, 320.0, 600.0),
            Panel::new("chat", "Chat", DockPosition::Bottom, 800.0, 200.0),
        ],
    }
}

/// Registry of named saved layouts, one per tab + a global set.
/// The shell worker persists this as JSON (project file or editor
/// settings — its choice; this crate only owns the shape).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LayoutRegistry {
    /// name -> layout.
    pub layouts: HashMap<String, Layout>,
    pub active_name: Option<String>,
}

impl LayoutRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Save (or overwrite) a layout under its name.
    pub fn save(&mut self, layout: Layout) {
        self.active_name = Some(layout.name.clone());
        self.layouts.insert(layout.name.clone(), layout);
    }

    pub fn load(&self, name: &str) -> Option<&Layout> {
        self.layouts.get(name)
    }

    pub fn activate(&mut self, name: &str) -> bool {
        if self.layouts.contains_key(name) {
            self.active_name = Some(name.to_string());
            true
        } else {
            false
        }
    }

    pub fn active(&self) -> Option<&Layout> {
        self.active_name.as_ref().and_then(|n| self.layouts.get(n))
    }

    pub fn delete(&mut self, name: &str) -> bool {
        let removed = self.layouts.remove(name).is_some();
        if self.active_name.as_deref() == Some(name) {
            self.active_name = None;
        }
        removed
    }

    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.layouts.keys().cloned().collect();
        names.sort();
        names
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    pub fn from_json(s: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(s)
    }
}

// ---------------------------------------------------------------------------
// Live value tweaking
// ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum TweakError {
    #[error("property '{property}' on '{target}' is locked and cannot be tweaked")]
    Locked { target: String, property: String },
    #[error("tweak session for '{target}.{property}' is not playing; tweaks apply only while Play is running")]
    NotPlaying { target: String, property: String },
    #[error("tweak session for '{target}.{property}' has already stopped")]
    Stopped { target: String, property: String },
}

/// A live-tweak session: one object + one property.
///
/// Lifecycle (driven by the shell worker's Play loop):
/// 1. `TweakSession::new(...)` — refused if the property is locked.
/// 2. `begin_play()` — Play started; tweaks now apply live.
/// 3. `set_live(value)` — while playing only; the shell worker
///    writes the value into the live scene object.
/// 4. `stop_play()` — Play stopped. Returns the value the object
///    must be restored to: the ORIGINAL value, unless
///    `keep_on_stop` (the "keep" checkbox) was ticked, in which
///    case the live value is kept and returned as the new value.
#[derive(Debug, Clone, Serialize)]
pub struct TweakSession {
    pub target: String,
    pub property: String,
    pub original_value: serde_json::Value,
    pub live_value: serde_json::Value,
    /// The "keep tweaked value after stopping Play" checkbox.
    pub keep_on_stop: bool,
    /// Locked properties for this target, as known at session start.
    #[serde(default)]
    pub locked_properties: HashSet<String>,
    #[serde(default)]
    playing: bool,
    #[serde(default)]
    stopped: bool,
}

#[derive(Deserialize)]
struct TweakSessionRaw {
    target: String,
    property: String,
    original_value: serde_json::Value,
    live_value: serde_json::Value,
    keep_on_stop: bool,
    #[serde(default)]
    locked_properties: HashSet<String>,
    #[serde(default)]
    playing: bool,
    #[serde(default)]
    stopped: bool,
}

impl<'de> Deserialize<'de> for TweakSession {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = TweakSessionRaw::deserialize(deserializer)?;
        if raw.locked_properties.contains(&raw.property) {
            return Err(<D::Error as serde::de::Error>::custom(format!(
                "property '{}' is locked for target '{}'",
                raw.property, raw.target
            )));
        }
        Ok(Self {
            target: raw.target,
            property: raw.property,
            original_value: raw.original_value,
            live_value: raw.live_value,
            keep_on_stop: raw.keep_on_stop,
            locked_properties: raw.locked_properties,
            playing: raw.playing && !raw.stopped,
            stopped: raw.stopped,
        })
    }
}

impl TweakSession {
    /// Create a session. `locked_properties` is the set of property
    /// names the editor marks locked for this target (e.g. an
    /// asset path, a prefab source id). Refused if `property` is
    /// in that set.
    pub fn new(
        target: &str,
        property: &str,
        original_value: serde_json::Value,
        locked_properties: HashSet<String>,
    ) -> Result<Self, TweakError> {
        if locked_properties.contains(property) {
            return Err(TweakError::Locked {
                target: target.to_string(),
                property: property.to_string(),
            });
        }
        Ok(Self {
            target: target.to_string(),
            property: property.to_string(),
            original_value: original_value.clone(),
            live_value: original_value,
            keep_on_stop: false,
            locked_properties,
            playing: false,
            stopped: false,
        })
    }

    pub fn is_playing(&self) -> bool {
        self.playing
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped
    }

    pub fn begin_play(&mut self) {
        if self.stopped {
            return;
        }
        self.playing = true;
    }

    /// Apply a live value. Only while playing; after stop the
    /// session is dead (start a new session to tweak again).
    pub fn set_live(&mut self, value: serde_json::Value) -> Result<(), TweakError> {
        if self.stopped {
            return Err(TweakError::Stopped {
                target: self.target.clone(),
                property: self.property.clone(),
            });
        }
        if !self.playing {
            return Err(TweakError::NotPlaying {
                target: self.target.clone(),
                property: self.property.clone(),
            });
        }
        self.live_value = value;
        Ok(())
    }

    /// The value the object currently shows: live while playing,
    /// original (or kept) after stop.
    pub fn current_value(&self) -> &serde_json::Value {
        if self.playing {
            &self.live_value
        } else if self.stopped && self.keep_on_stop {
            &self.live_value
        } else {
            &self.original_value
        }
    }

    /// Stop Play. Returns the value the shell worker must write
    /// back into the object: original (revert) unless `keep_on_stop`
    /// is set, in which case the live value (kept).
    pub fn stop_play(&mut self) -> serde_json::Value {
        self.playing = false;
        self.stopped = true;
        if self.keep_on_stop {
            self.live_value.clone()
        } else {
            self.original_value.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_layout() -> Layout {
        Layout::new(
            "Default",
            vec![
                Panel::new("scene", "Scene", DockPosition::Center, 800.0, 600.0),
                Panel::new("inspector", "Inspector", DockPosition::Right, 300.0, 600.0),
            ],
        )
    }

    #[test]
    fn layout_serde_round_trips() {
        let layout = sample_layout();
        let back = Layout::from_json(&layout.to_json().unwrap()).unwrap();
        assert_eq!(back, layout);
        assert_eq!(back.panels.len(), 2);
        assert_eq!(back.panel("inspector").unwrap().dock, DockPosition::Right);
    }

    #[test]
    fn registry_serde_round_trips() {
        let mut reg = LayoutRegistry::new();
        reg.save(sample_layout());
        reg.save(Layout::new(
            "Wide",
            default_panels_for(EditorTab::Viewport3d),
        ));
        let back = LayoutRegistry::from_json(&reg.to_json().unwrap()).unwrap();
        assert_eq!(
            back.names(),
            vec!["Default".to_string(), "Wide".to_string()]
        );
        assert_eq!(back.active().unwrap().name, "Wide");
    }

    #[test]
    fn panel_detach_and_attach_restores_dock() {
        let mut layout = sample_layout();
        let p = layout.panel_mut("inspector").unwrap();
        assert!(p.detach());
        assert!(p.detached);
        assert_eq!(p.dock, DockPosition::Floating);
        assert!(!p.detach(), "detaching twice is a no-op");
        let p = layout.panel_mut("inspector").unwrap();
        assert!(p.attach());
        assert!(!p.detached);
        assert_eq!(
            p.dock,
            DockPosition::Right,
            "re-attach restores the previous dock"
        );
        assert!(
            !layout.panel_mut("inspector").unwrap().attach(),
            "attaching a docked panel is a no-op"
        );
    }

    #[test]
    fn panel_new_floating_starts_detached_and_can_attach() {
        let mut p = Panel::new("chat", "Chat", DockPosition::Floating, 300.0, 400.0);
        assert!(p.detached);
        assert_eq!(p.dock, DockPosition::Floating);
        assert_eq!(p.docked_at, None);
        assert!(p.attach());
        assert!(!p.detached);
        assert_eq!(p.dock, DockPosition::Left);
        assert_eq!(p.docked_at, None);
    }

    #[test]
    fn panel_attach_to_explicit_dock() {
        let mut p = Panel::new("chat", "Chat", DockPosition::Left, 300.0, 400.0);
        p.detach();
        assert!(p.attach_to(DockPosition::Bottom));
        assert_eq!(p.dock, DockPosition::Bottom);
        assert!(!p.detached);
    }

    #[test]
    fn panel_cannot_attach_to_floating_dock() {
        let mut p = Panel::new("chat", "Chat", DockPosition::Right, 300.0, 400.0);
        assert!(p.detach());
        assert!(!p.attach_to(DockPosition::Floating));
        assert!(p.detached);
        assert_eq!(p.dock, DockPosition::Floating);
        assert_eq!(p.docked_at, Some(DockPosition::Right));
        assert!(p.attach());
        assert_eq!(p.dock, DockPosition::Right);
    }

    #[test]
    fn registry_activate_delete_and_names() {
        let mut reg = LayoutRegistry::new();
        reg.save(sample_layout());
        assert!(reg.activate("Default"));
        assert!(!reg.activate("Nope"));
        assert_eq!(reg.active().unwrap().name, "Default");
        assert!(reg.delete("Default"));
        assert!(reg.active().is_none());
        assert!(!reg.delete("Default"));
    }

    #[test]
    fn default_panels_differ_per_tab() {
        let m = default_panels_for(EditorTab::Modeling3d);
        assert!(m.iter().any(|p| p.id == "glb-search"));
        assert!(m.iter().any(|p| p.id == "rag"));
        let v2 = default_panels_for(EditorTab::Viewport2d);
        assert!(!v2.iter().any(|p| p.id == "glb-search"));
        assert_eq!(DockPosition::all().len(), 6);
    }

    #[test]
    fn live_tweak_applies_while_playing_and_reverts_on_stop() {
        let mut s = TweakSession::new("player", "speed", json!(5.0), HashSet::new()).unwrap();
        // Before Play, tweaks are refused.
        assert!(matches!(
            s.set_live(json!(9.0)),
            Err(TweakError::NotPlaying { .. })
        ));
        s.begin_play();
        s.set_live(json!(9.0)).unwrap();
        assert_eq!(s.current_value(), &json!(9.0));
        // Stop without keep -> revert to original.
        let restored = s.stop_play();
        assert_eq!(restored, json!(5.0));
        assert_eq!(s.current_value(), &json!(5.0));
        // After stop the session is dead.
        assert!(matches!(
            s.set_live(json!(7.0)),
            Err(TweakError::Stopped { .. })
        ));
        s.begin_play();
        assert!(s.is_stopped());
        assert!(!s.is_playing());
        assert!(matches!(
            s.set_live(json!(8.0)),
            Err(TweakError::Stopped { .. })
        ));
        assert_eq!(s.current_value(), &json!(5.0));
    }

    #[test]
    fn live_tweak_kept_when_keep_checkbox_is_on() {
        let mut s = TweakSession::new("enemy", "health", json!(100), HashSet::new()).unwrap();
        s.keep_on_stop = true; // the "keep" checkbox
        s.begin_play();
        s.set_live(json!(150)).unwrap();
        let restored = s.stop_play();
        assert_eq!(restored, json!(150), "kept value survives stop");
        assert_eq!(s.current_value(), &json!(150));
    }

    #[test]
    fn tweak_of_locked_property_is_refused() {
        let locked: HashSet<String> = ["asset_path".to_string()].into_iter().collect();
        let err = TweakSession::new("goblin", "asset_path", json!("goblin.glb"), locked)
            .expect_err("locked property must be refused");
        assert_eq!(
            err,
            TweakError::Locked {
                target: "goblin".to_string(),
                property: "asset_path".to_string(),
            }
        );
        assert!(err.to_string().contains("locked"));
        // An unlocked property on the same target is fine.
        let locked2: HashSet<String> = ["asset_path".to_string()].into_iter().collect();
        assert!(TweakSession::new("goblin", "speed", json!(3.0), locked2).is_ok());
    }

    #[test]
    fn tweak_session_json_round_trips() {
        let mut s = TweakSession::new("player", "speed", json!(5.0), HashSet::new()).unwrap();
        s.begin_play();
        s.set_live(json!(9.0)).unwrap();
        let json_str = serde_json::to_string(&s).unwrap();
        let back: TweakSession = serde_json::from_str(&json_str).unwrap();
        assert_eq!(back.target, "player");
        assert_eq!(back.live_value, json!(9.0));
        assert_eq!(back.original_value, json!(5.0));
    }
}

#[cfg(test)]
mod audit_regressions {
    use super::*;

    #[test]
    fn legacy_floating_panel_is_canonicalized_as_detached() {
        let json = r#"{
            "name":"Legacy",
            "panels":[{
                "id":"chat","title":"Chat","dock":"floating",
                "detached":false,"docked_at":null,
                "width_dp":300.0,"height_dp":400.0,"visible":true
            }]
        }"#;
        let mut layout = Layout::from_json(json).unwrap();
        let panel = layout.panel_mut("chat").unwrap();
        assert!(panel.detached);
        assert_eq!(panel.dock, DockPosition::Floating);
        assert!(panel.attach());
        assert_eq!(panel.dock, DockPosition::Left);
        assert!(!panel.detached);
    }

    #[test]
    fn deserialized_stopped_tweak_session_is_not_playing() {
        let json = r#"{
            "target":"player","property":"speed",
            "original_value":5,"live_value":9,"keep_on_stop":false,
            "locked_properties":[],"playing":true,"stopped":true
        }"#;
        let session: TweakSession = serde_json::from_str(json).unwrap();
        assert!(session.is_stopped());
        assert!(!session.is_playing());
        assert_eq!(session.current_value(), &serde_json::json!(5));
    }

    #[test]
    fn deserialized_tweak_session_rejects_a_locked_property() {
        let json = r#"{
            "target":"goblin","property":"asset_path",
            "original_value":"goblin.glb","live_value":"goblin.glb",
            "keep_on_stop":false,"locked_properties":["asset_path"],
            "playing":false,"stopped":false
        }"#;

        assert!(
            serde_json::from_str::<TweakSession>(json).is_err(),
            "deserialization must enforce the same lock invariant as TweakSession::new"
        );
    }
}
