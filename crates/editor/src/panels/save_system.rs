//! Save-system panel (Round 2, item 15).
//!
//! Built-in save system: save slots, autosave, settings storage
//! as one dropdown (see the `save-system` crate). This panel is
//! the editor UI over a [`save_system::SaveManager`]:
//!
//! - save slots list (slot 0 = Autosave, slots 1–9 = player
//!   slots, each marked saved / empty),
//! - autosave toggle + interval + on-scene-change checkbox,
//! - settings rows (quality + language dropdowns, volume
//!   dropdowns, fullscreen checkbox) with Save / Load settings.
//!
//! ## Settings storage (what the dropdown is)
//!
//! The crate stores settings in exactly one place:
//! `saves/settings.json` next to the slots, via
//! `SaveManager::save_settings` / `load_settings` (validated +
//! clamped first; a missing file loads defaults). There is no
//! second storage backend to pick between — the panel shows the
//! path as a text row and the dropdowns are the settings fields
//! themselves (quality, language, volumes). If a second backend
//! ever lands, this panel gains the picker then; it does not
//! invent one now.
//!
//! ## Slot save / load needs the live scene
//!
//! A `GameSave` is built from the live scene (scene id, variables,
//! flags, playtime). The panel does not own the scene, so its
//! Save / Load / Delete buttons record a pending
//! [`SlotRequest`] and the shell executes it with one drain line
//! (see below); `drain_pending` builds the save from the scene it
//! is handed. Settings save/load are self-contained and run
//! immediately from the button.
//!
//! ## Shell insertion (coordinator)
//!
//! ```rust,ignore
//! // crates/editor/src/state.rs — field on EditorState:
//! pub save_panel: crate::panels::save_system::SavePanelState,
//! // EditorState::new — init (the app points it at the real
//! // saves folder with set_saves_dir when a project opens):
//! save_panel: crate::panels::save_system::SavePanelState::default(),
//! // crates/editor/src/shell.rs — render_right, below the scripts
//! // panel:
//! .child(crate::panels::save_system::render_save_panel(cx, &self.editor.save_panel))
//! // crates/editor/src/shell.rs — render_right prologue, so slot
//! // button presses run against the live scene:
//! self.editor.save_panel.drain_pending(&self.editor.scene);
//! ```

use crate::panels::{Panel, PanelAction, PanelRow};
#[cfg(feature = "gpui")]
use crate::panels::render_panel;
use engine_core::Scene;
use save_system::{GameSave, QualityMode, SaveManager, Settings, AUTOSAVE_SLOT, MAX_SLOTS};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

#[cfg(feature = "gpui")]
use gpui::{Context, Div, Stateful};
#[cfg(feature = "gpui")]
use crate::shell::EditorView;

/// A slot action the shell must execute against the live scene.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotRequest {
    /// Write the live scene into this slot.
    Save(u32),
    /// Load this slot (the result lands in `last_loaded()` for
    /// the shell to apply to the scene).
    Load(u32),
    /// Delete this slot's file.
    Delete(u32),
}

const INTERVAL_OPTIONS: [u64; 4] = [60, 300, 600, 900];
const VOLUME_OPTIONS: [f32; 5] = [0.0, 0.25, 0.5, 0.75, 1.0];
/// Language dropdown for the settings language field (subset of
/// the localization catalog — the full catalog lives in the
/// Localization panel).
const LANGUAGE_OPTIONS: [&str; 7] = ["en", "fr", "de", "es", "pt-br", "ja", "zh-cn"];

fn cycle_u64(current: u64, options: &[u64]) -> u64 {
    let pos = options.iter().position(|o| *o == current).unwrap_or(0);
    options[(pos + 1) % options.len()]
}

fn cycle_f32(current: f32, options: &[f32]) -> f32 {
    let pos = options
        .iter()
        .position(|o| (*o - current).abs() < f32::EPSILON)
        .unwrap_or(0);
    options[(pos + 1) % options.len()]
}

fn cycle_str<'a>(current: &str, options: &[&'a str]) -> &'a str {
    let pos = options.iter().position(|o| *o == current).unwrap_or(0);
    options[(pos + 1) % options.len()]
}

fn quality_label(mode: QualityMode) -> &'static str {
    match mode {
        QualityMode::Auto => "Auto",
        QualityMode::Raster => "Raster",
        QualityMode::RayTraced => "Ray-traced",
        QualityMode::FullPathTracing => "Full path tracing",
    }
}

fn next_quality(mode: QualityMode) -> QualityMode {
    match mode {
        QualityMode::Auto => QualityMode::Raster,
        QualityMode::Raster => QualityMode::RayTraced,
        QualityMode::RayTraced => QualityMode::FullPathTracing,
        QualityMode::FullPathTracing => QualityMode::Auto,
    }
}

fn volume_label(volume: f32) -> String {
    format!("{}%", (volume * 100.0).round() as u32)
}

/// Manual `Debug`: `SaveManager` does not derive it.
impl std::fmt::Debug for Inner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inner")
            .field("selected_slot", &self.selected_slot)
            .field("pending", &self.pending)
            .field("status", &self.status)
            .finish()
    }
}

struct Inner {
    manager: SaveManager,
    settings: Settings,
    selected_slot: u32,
    /// Set by a slot button; the shell drains it with the scene.
    pending: Option<SlotRequest>,
    /// Last loaded save, for the shell to apply to the scene.
    last_loaded: Option<GameSave>,
    status: String,
}

impl Inner {
    fn new(saves_dir: PathBuf) -> Self {
        let manager = SaveManager::new(&saves_dir);
        let settings = manager.load_settings().unwrap_or_default();
        Self {
            manager,
            settings,
            selected_slot: 1,
            pending: None,
            last_loaded: None,
            status: format!("Settings storage: {}/settings.json", saves_dir.display()),
        }
    }
}

/// The Save-system panel's state. The shell owns one of these
/// inside [`crate::state::EditorState`] (`save_panel`).
#[derive(Debug, Clone)]
pub struct SavePanelState {
    inner: Rc<RefCell<Inner>>,
}

impl Default for SavePanelState {
    fn default() -> Self {
        Self::new("saves")
    }
}

impl SavePanelState {
    pub fn new(saves_dir: impl Into<PathBuf>) -> Self {
        Self {
            inner: Rc::new(RefCell::new(Inner::new(saves_dir.into()))),
        }
    }

    /// Point the panel at a project's saves folder (re-loads
    /// settings from there; slot list re-reads on every render).
    pub fn set_saves_dir(&self, dir: impl Into<PathBuf>) {
        let mut inner = self.inner.borrow_mut();
        let fresh = Inner::new(dir.into());
        *inner = fresh;
    }

    /// The slot list with saved/empty marks, from the manager.
    pub fn slot_options(&self) -> Vec<(u32, String)> {
        self.inner.borrow().manager.slot_options()
    }

    /// Selected slot (1–9, or 0 = autosave).
    pub fn selected_slot(&self) -> u32 {
        self.inner.borrow().selected_slot
    }

    /// Current settings (as loaded / edited in the panel).
    pub fn settings(&self) -> Settings {
        self.inner.borrow().settings.clone()
    }

    /// Status line (last action / error).
    pub fn status_line(&self) -> String {
        self.inner.borrow().status.clone()
    }

    /// The save the shell asked to load most recently, if any.
    /// The shell applies it to the scene (integration).
    pub fn last_loaded(&self) -> Option<GameSave> {
        self.inner.borrow().last_loaded.clone()
    }

    /// Take a pending slot request, if a slot button was pressed.
    /// The shell drains this with the live scene (see
    /// [`SavePanelState::drain_pending`]).
    pub fn take_pending(&self) -> Option<SlotRequest> {
        self.inner.borrow_mut().pending.take()
    }

    /// Execute a pending slot request against the live scene.
    /// Save builds a [`GameSave`] from the scene (scene id =
    /// scene name; variables / flags / playtime are filled by the
    /// game runtime — the editor's save is the scene snapshot).
    /// Load stores the save in `last_loaded()` for the shell to
    /// apply; delete removes the slot file. All outcomes land in
    /// the status line.
    pub fn drain_pending(&self, scene: &Scene) {
        let Some(request) = self.take_pending() else {
            return;
        };
        let mut inner = self.inner.borrow_mut();
        match request {
            SlotRequest::Save(slot) => {
                let save = GameSave::new(slot, scene.name.clone());
                match inner.manager.save(slot, &save) {
                    Ok(path) => {
                        inner.status = format!("Saved to slot {slot} ({}).", path.display())
                    }
                    Err(e) => inner.status = format!("Save to slot {slot} failed: {e}"),
                }
            }
            SlotRequest::Load(slot) => match inner.manager.load(slot) {
                Ok(save) => {
                    inner.status = format!("Loaded slot {slot} (scene '{}').", save.scene_id);
                    inner.last_loaded = Some(save);
                }
                Err(e) => inner.status = format!("Load slot {slot} failed: {e}"),
            },
            SlotRequest::Delete(slot) => match inner.manager.delete(slot) {
                Ok(()) => {
                    inner.status = format!("Deleted slot {slot}.");
                    if inner.last_loaded.as_ref().map(|s| s.slot) == Some(slot) {
                        inner.last_loaded = None;
                    }
                }
                Err(e) => inner.status = format!("Delete slot {slot} failed: {e}"),
            },
        }
    }

    /// Save the panel's edited settings to `saves/settings.json`.
    pub fn save_settings(&self) -> Result<PathBuf, String> {
        let settings = self.inner.borrow().settings.clone();
        let path = self
            .inner
            .borrow()
            .manager
            .save_settings(&settings)
            .map_err(|e| e.to_string())?;
        self.inner.borrow_mut().status = format!("Settings saved ({}).", path.display());
        Ok(path)
    }

    /// Reload settings from disk (missing file = defaults).
    pub fn load_settings(&self) {
        let mut inner = self.inner.borrow_mut();
        match inner.manager.load_settings() {
            Ok(settings) => {
                inner.settings = settings;
                inner.status = "Settings reloaded.".into();
            }
            Err(e) => inner.status = format!("Could not load settings: {e}"),
        }
    }

    /// Run the autosave policy against a save built from the
    /// scene. Returns the autosave path when it fired. The shell
    /// calls this on its tick / scene-change hook with the live
    /// scene; `now` is unix seconds.
    pub fn maybe_autosave(&self, scene: &Scene, now: u64, scene_changed: bool) -> Option<PathBuf> {
        let save = GameSave::new(AUTOSAVE_SLOT, scene.name.clone());
        let mut inner = self.inner.borrow_mut();
        match inner.manager.maybe_autosave(&save, now, scene_changed) {
            Ok(Some(path)) => {
                inner.status = format!("Autosaved ({}).", path.display());
                Some(path)
            }
            Ok(None) => None,
            Err(e) => {
                inner.status = format!("Autosave failed: {e}");
                None
            }
        }
    }
}

impl Panel for SavePanelState {
    fn title(&self) -> String {
        "Save system — slots, autosave, settings".into()
    }

    fn rows(&self) -> Vec<PanelRow> {
        let inner = self.inner.borrow();
        let mut rows = vec![PanelRow::Text(inner.status.clone())];
        rows.push(PanelRow::Header("Save slots".into()));
        for (slot, label) in inner.manager.slot_options() {
            rows.push(PanelRow::Select {
                id: format!("slot:{slot}"),
                label,
                selected: inner.selected_slot == slot,
            });
        }
        rows.push(PanelRow::Button {
            id: "save-slot".into(),
            label: format!("Save game to slot {}", inner.selected_slot),
        });
        rows.push(PanelRow::Button {
            id: "load-slot".into(),
            label: format!("Load slot {}", inner.selected_slot),
        });
        rows.push(PanelRow::Button {
            id: "delete-slot".into(),
            label: format!("Delete slot {}", inner.selected_slot),
        });
        rows.push(PanelRow::Header("Autosave".into()));
        rows.push(PanelRow::Checkbox {
            id: "autosave-enabled".into(),
            label: "Autosave enabled".into(),
            checked: inner.manager.autosave.enabled,
        });
        rows.push(PanelRow::Dropdown {
            id: "autosave-interval".into(),
            label: "Autosave every".into(),
            current: format!("{}s", inner.manager.autosave.interval_secs),
        });
        rows.push(PanelRow::Checkbox {
            id: "autosave-scene-change".into(),
            label: "Autosave on scene change".into(),
            checked: inner.manager.autosave.on_scene_change,
        });
        rows.push(PanelRow::Header("Settings (saves/settings.json)".into()));
        rows.push(PanelRow::Dropdown {
            id: "settings-quality".into(),
            label: "Quality".into(),
            current: quality_label(inner.settings.quality_mode).into(),
        });
        rows.push(PanelRow::Dropdown {
            id: "settings-language".into(),
            label: "Language".into(),
            current: inner.settings.language.clone(),
        });
        rows.push(PanelRow::Dropdown {
            id: "settings-master-volume".into(),
            label: "Master volume".into(),
            current: volume_label(inner.settings.master_volume),
        });
        rows.push(PanelRow::Dropdown {
            id: "settings-music-volume".into(),
            label: "Music volume".into(),
            current: volume_label(inner.settings.music_volume),
        });
        rows.push(PanelRow::Dropdown {
            id: "settings-sfx-volume".into(),
            label: "SFX volume".into(),
            current: volume_label(inner.settings.sfx_volume),
        });
        rows.push(PanelRow::Checkbox {
            id: "settings-fullscreen".into(),
            label: "Fullscreen".into(),
            checked: inner.settings.fullscreen,
        });
        rows.push(PanelRow::Button {
            id: "save-settings".into(),
            label: "Save settings".into(),
        });
        rows.push(PanelRow::Button {
            id: "load-settings".into(),
            label: "Reload settings from disk".into(),
        });
        rows
    }

    fn apply(&self, action: PanelAction) {
        match action {
            PanelAction::Select(id) => {
                if let Some(slot) = id.strip_prefix("slot:").and_then(|s| s.parse().ok()) {
                    if slot <= MAX_SLOTS {
                        self.inner.borrow_mut().selected_slot = slot;
                    }
                }
            }
            PanelAction::Toggle(id) => {
                let mut inner = self.inner.borrow_mut();
                match id.as_str() {
                    "autosave-enabled" => inner.manager.autosave.enabled = !inner.manager.autosave.enabled,
                    "autosave-scene-change" => {
                        inner.manager.autosave.on_scene_change = !inner.manager.autosave.on_scene_change
                    }
                    "settings-fullscreen" => inner.settings.fullscreen = !inner.settings.fullscreen,
                    _ => {}
                }
            }
            PanelAction::Cycle(id) => {
                let mut inner = self.inner.borrow_mut();
                match id.as_str() {
                    "autosave-interval" => {
                        inner.manager.autosave.interval_secs =
                            cycle_u64(inner.manager.autosave.interval_secs, &INTERVAL_OPTIONS);
                    }
                    "settings-quality" => {
                        inner.settings.quality_mode = next_quality(inner.settings.quality_mode);
                    }
                    "settings-language" => {
                        inner.settings.language =
                            cycle_str(&inner.settings.language, &LANGUAGE_OPTIONS).to_string();
                    }
                    "settings-master-volume" => {
                        inner.settings.master_volume =
                            cycle_f32(inner.settings.master_volume, &VOLUME_OPTIONS);
                    }
                    "settings-music-volume" => {
                        inner.settings.music_volume =
                            cycle_f32(inner.settings.music_volume, &VOLUME_OPTIONS);
                    }
                    "settings-sfx-volume" => {
                        inner.settings.sfx_volume =
                            cycle_f32(inner.settings.sfx_volume, &VOLUME_OPTIONS);
                    }
                    _ => {}
                }
            }
            PanelAction::Press(id) => {
                let slot = self.inner.borrow().selected_slot;
                match id.as_str() {
                    "save-slot" => {
                        self.inner.borrow_mut().pending = Some(SlotRequest::Save(slot));
                        self.inner.borrow_mut().status =
                            format!("Save to slot {slot} requested — the shell writes the live scene.");
                    }
                    "load-slot" => {
                        self.inner.borrow_mut().pending = Some(SlotRequest::Load(slot));
                        self.inner.borrow_mut().status =
                            format!("Load slot {slot} requested.");
                    }
                    "delete-slot" => {
                        self.inner.borrow_mut().pending = Some(SlotRequest::Delete(slot));
                        self.inner.borrow_mut().status =
                            format!("Delete slot {slot} requested.");
                    }
                    "save-settings" => {
                        if let Err(e) = self.save_settings() {
                            self.inner.borrow_mut().status = format!("Save settings failed: {e}");
                        }
                    }
                    "load-settings" => self.load_settings(),
                    _ => {}
                }
            }
            PanelAction::SetText { .. } => {}
        }
    }
}

/// Render the Save-system panel (GPUI desktop shell). See the
/// module docs for the shell insertion lines.
#[cfg(feature = "gpui")]
pub fn render_save_panel(cx: &mut Context<EditorView>, panel: &SavePanelState) -> Stateful<Div> {
    render_panel(cx, "save-system", panel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_panel() -> (PathBuf, SavePanelState) {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("save-panel-{n}-{}", std::process::id()));
        let panel = SavePanelState::new(dir.join("saves"));
        (dir, panel)
    }

    fn scene(name: &str) -> Scene {
        Scene {
            name: name.to_string(),
            objects: vec![],
            events: vec![],
            active_camera_id: None,
            background: [0.0, 0.0, 0.0],
            lighting_quality: engine_core::QualityMode::Auto,
            frame_gen: engine_core::FrameGenMode::Auto,
            respawn_point: None,
        }
    }

    #[test]
    fn slot_list_marks_saved_and_empty() {
        let (_dir, panel) = temp_panel();
        let scene = scene("village");
        panel.apply(PanelAction::Select("slot:3".into()));
        panel.apply(PanelAction::Press("save-slot".into()));
        panel.drain_pending(&scene);
        let options = panel.slot_options();
        let slot3 = options.iter().find(|(s, _)| *s == 3).unwrap();
        assert!(slot3.1.contains("(saved)"), "slot 3 shows saved: {}", slot3.1);
        let slot1 = options.iter().find(|(s, _)| *s == 1).unwrap();
        assert!(!slot1.1.contains("(saved)"), "slot 1 shows empty: {}", slot1.1);
        assert!(panel.status_line().contains("Saved to slot 3"));
    }

    #[test]
    fn save_then_load_round_trip_through_drain() {
        let (_dir, panel) = temp_panel();
        let scene = scene("village");
        panel.apply(PanelAction::Select("slot:2".into()));
        panel.apply(PanelAction::Press("save-slot".into()));
        panel.drain_pending(&scene);
        panel.apply(PanelAction::Press("load-slot".into()));
        panel.drain_pending(&scene);
        let loaded = panel.last_loaded().expect("load stores the save");
        assert_eq!(loaded.slot, 2);
        assert_eq!(loaded.scene_id, "village");
    }

    #[test]
    fn delete_slot_empties_it() {
        let (_dir, panel) = temp_panel();
        let scene = scene("village");
        panel.apply(PanelAction::Select("slot:1".into()));
        panel.apply(PanelAction::Press("save-slot".into()));
        panel.drain_pending(&scene);
        panel.apply(PanelAction::Press("delete-slot".into()));
        panel.drain_pending(&scene);
        assert!(!panel.slot_options().into_iter().any(|(s, l)| s == 1 && l.contains("(saved)")));
        assert!(panel.status_line().contains("Deleted slot 1"));
    }

    #[test]
    fn autosave_toggle_and_interval_cycle() {
        let (_dir, panel) = temp_panel();
        assert!(panel.settings().quality_mode == QualityMode::Auto);
        panel.apply(PanelAction::Toggle("autosave-enabled".into()));
        assert!(!panel.inner.borrow().manager.autosave.enabled);
        panel.apply(PanelAction::Toggle("autosave-enabled".into()));
        assert!(panel.inner.borrow().manager.autosave.enabled);
        panel.apply(PanelAction::Cycle("autosave-interval".into()));
        assert_eq!(panel.inner.borrow().manager.autosave.interval_secs, 600);
    }

    #[test]
    fn settings_dropdowns_edit_and_persist() {
        let (dir, panel) = temp_panel();
        panel.apply(PanelAction::Cycle("settings-quality".into()));
        assert_eq!(panel.settings().quality_mode, QualityMode::Raster);
        panel.apply(PanelAction::Cycle("settings-language".into()));
        assert_eq!(panel.settings().language, "fr");
        panel.apply(PanelAction::Toggle("settings-fullscreen".into()));
        assert!(panel.settings().fullscreen);
        panel.apply(PanelAction::Press("save-settings".into()));
        assert!(dir.join("saves").join("settings.json").exists());
        // A fresh panel over the same folder loads them back.
        let panel2 = SavePanelState::new(dir.join("saves"));
        assert_eq!(panel2.settings().quality_mode, QualityMode::Raster);
        assert_eq!(panel2.settings().language, "fr");
        assert!(panel2.settings().fullscreen);
    }

    #[test]
    fn autosave_fires_on_scene_change_and_interval() {
        let (_dir, panel) = temp_panel();
        let scene = scene("village");
        assert!(panel.maybe_autosave(&scene, 0, true).is_some(), "scene change fires");
        assert!(panel.maybe_autosave(&scene, 10, false).is_none(), "10s later: not due");
        assert!(panel.maybe_autosave(&scene, 1000, false).is_some(), "interval passed: fires");
    }

    #[test]
    fn selecting_an_out_of_range_slot_is_ignored() {
        let (_dir, panel) = temp_panel();
        panel.apply(PanelAction::Select("slot:99".into()));
        assert_eq!(panel.selected_slot(), 1, "selection unchanged");
    }
}
