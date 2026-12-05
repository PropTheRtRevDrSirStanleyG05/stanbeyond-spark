//! Editor layouts panel (Round 5, item 44).
//!
//! Editor layouts + live value tweaking — detachable panels, saved
//! layouts, tweak values while playing (see the `editor-layouts`
//! crate). This panel is the editor UI over a
//! [`editor_layouts::LayoutRegistry`] + an optional
//! [`editor_layouts::TweakSession`]:
//!
//! - layout list (saved layouts, active one marked),
//! - save / load / delete layout,
//! - detachable-panel toggles: per panel of the active layout, a
//!   dock dropdown (Left / Right / Top / Bottom / Center /
//!   Floating) + detached + visible checkboxes,
//! - live tweak: begin a tweak session on a demo value, change it
//!   while "playing", stop (keep or revert).
//!
//! ## Current layout comes from the shell's tab
//!
//! "Save current layout" saves the panel set for the tab the
//! editor is on. The panel holds `current_tab` (default 2D
//! viewport); the shell updates it when the tab switches
//! ([`EditorLayoutsPanelState::set_current_tab`]) and the button
//! saves `default_panels_for(tab)` under a generated name. The
//! shell applies an activated layout to its own dock (the actual
//! panel arrangement is shell work — this panel owns the saved
//! data + the toggles).
//!
//! ## Shell insertion (coordinator)
//!
//! ```rust,ignore
//! // crates/editor/src/state.rs — field on EditorState:
//! pub layouts_panel: crate::panels::editor_layouts::EditorLayoutsPanelState,
//! // EditorState::new — init:
//! layouts_panel: crate::panels::editor_layouts::EditorLayoutsPanelState::default(),
//! // crates/editor/src/shell.rs — render_right, below the scripts
//! // panel:
//! .child(crate::panels::editor_layouts::render_layouts_panel(cx, &self.editor.layouts_panel))
//! // Tab switches (shell, next to switch_tab):
//! //   self.editor.layouts_panel.set_current_tab(editor_layouts::EditorTab::Viewport2d);
//! // Applying an activated layout (shell, when the panel reports
//! // one — poll active_layout() after a load press):
//! //   if let Some(layout) = self.editor.layouts_panel.active_layout() { /* arrange docks */ }
//! ```

use crate::panels::{Panel, PanelAction, PanelRow};
#[cfg(feature = "gpui")]
use crate::panels::render_panel;
use editor_layouts::{DockPosition, EditorTab, Layout, LayoutRegistry, TweakSession};
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

#[cfg(feature = "gpui")]
use gpui::{Context, Div, Stateful};
#[cfg(feature = "gpui")]
use crate::shell::EditorView;

const TWEAK_VALUES: [i64; 5] = [0, 1, 2, 5, 10];

#[derive(Debug)]
struct Inner {
    registry: LayoutRegistry,
    selected_layout: Option<String>,
    selected_panel: Option<String>,
    current_tab: EditorTab,
    tweak: Option<TweakSession>,
    tweak_value_index: usize,
    next_layout: u32,
    status: String,
}

impl Default for Inner {
    fn default() -> Self {
        let mut registry = LayoutRegistry::new();
        // Seed one layout per tab so the list is never empty.
        for (tab, name) in [
            (EditorTab::Viewport2d, "Default 2D"),
            (EditorTab::Viewport3d, "Default 3D"),
            (EditorTab::Modeling3d, "Default Modeling"),
        ] {
            registry.save(Layout::new(name, editor_layouts::default_panels_for(tab)));
        }
        registry.activate("Default 2D");
        Self {
            registry,
            selected_layout: Some("Default 2D".into()),
            selected_panel: None,
            current_tab: EditorTab::Viewport2d,
            tweak: None,
            tweak_value_index: 0,
            next_layout: 1,
            status: "Active layout: Default 2D.".into(),
        }
    }
}

/// The Editor-layouts panel's state. The shell owns one of these
/// inside [`crate::state::EditorState`] (`layouts_panel`).
#[derive(Debug, Clone, Default)]
pub struct EditorLayoutsPanelState {
    inner: Rc<RefCell<Inner>>,
}

impl EditorLayoutsPanelState {
    pub fn new() -> Self {
        Self::default()
    }

    /// The registry (for project save / load).
    pub fn registry(&self) -> LayoutRegistry {
        self.inner.borrow().registry.clone()
    }

    /// Replace the registry (e.g. on project load).
    pub fn set_registry(&self, registry: LayoutRegistry) {
        let mut inner = self.inner.borrow_mut();
        inner.registry = registry;
        inner.selected_layout = inner.registry.active_name.clone();
        inner.selected_panel = None;
        inner.status = format!("{} layout(s) loaded.", inner.registry.layouts.len());
    }

    /// The active layout, if any (the shell arranges its docks
    /// from this).
    pub fn active_layout(&self) -> Option<Layout> {
        self.inner.borrow().registry.active().cloned()
    }

    /// Status line (last action / error).
    pub fn status_line(&self) -> String {
        self.inner.borrow().status.clone()
    }

    /// Tell the panel which tab the editor is on, so "Save current
    /// layout" saves that tab's panel set.
    pub fn set_current_tab(&self, tab: EditorTab) {
        self.inner.borrow_mut().current_tab = tab;
    }

    /// Save the current tab's panel set under a generated name
    /// and activate it.
    pub fn save_current_layout(&self) -> String {
        let mut inner = self.inner.borrow_mut();
        inner.next_layout += 1;
        let tab_label = match inner.current_tab {
            EditorTab::Viewport2d => "2D",
            EditorTab::Viewport3d => "3D",
            EditorTab::Modeling3d => "Modeling",
        };
        let name = format!("{} layout {}", tab_label, inner.next_layout);
        let panels = editor_layouts::default_panels_for(inner.current_tab);
        let layout = Layout::new(&name, panels);
        inner.registry.save(layout);
        inner.selected_layout = Some(name.clone());
        inner.status = format!("Saved layout '{name}' (active).");
        name
    }

    /// Activate the selected layout.
    pub fn activate_selected(&self) -> bool {
        let mut inner = self.inner.borrow_mut();
        let Some(name) = inner.selected_layout.clone() else {
            inner.status = "Select a layout first.".into();
            return false;
        };
        if inner.registry.activate(&name) {
            inner.status = format!("Active layout: {name}.");
            true
        } else {
            inner.status = format!("Layout '{name}' is gone.");
            false
        }
    }

    /// Delete the selected layout.
    pub fn delete_selected(&self) -> bool {
        let mut inner = self.inner.borrow_mut();
        let Some(name) = inner.selected_layout.clone() else {
            inner.status = "Select a layout first.".into();
            return false;
        };
        if inner.registry.delete(&name) {
            inner.selected_layout = inner.registry.active_name.clone();
            inner.status = format!("Deleted layout '{name}'.");
            true
        } else {
            inner.status = format!("Layout '{name}' is gone already.");
            false
        }
    }

    /// Begin a live-tweak session on a demo value (the hero's
    /// `position.x`, starting at 0). The shell's real tweak target
    /// comes from the inspector; this proves the session shape.
    pub fn begin_tweak(&self) {
        let mut inner = self.inner.borrow_mut();
        match TweakSession::new("hero", "position.x", serde_json::json!(0), HashSet::new()) {
            Ok(session) => {
                inner.tweak = Some(session);
                inner.tweak_value_index = 0;
                inner.status = "Tweak session open: hero.position.x = 0 (not playing yet).".into();
            }
            Err(e) => inner.status = format!("Could not begin tweak: {e}"),
        }
    }

    /// Stop the tweak session; returns the value to keep when
    /// `keep_on_stop` is on, else the original value.
    pub fn stop_tweak(&self) -> Option<serde_json::Value> {
        let mut inner = self.inner.borrow_mut();
        let Some(mut session) = inner.tweak.take() else {
            inner.status = "No tweak session open.".into();
            return None;
        };
        let value = session.stop_play();
        inner.status = if session.keep_on_stop {
            format!("Tweak stopped — kept live value {value}.")
        } else {
            format!("Tweak stopped — reverted to {value}.")
        };
        Some(value)
    }
}

fn cycle_dock(dock: DockPosition) -> DockPosition {
    let all = DockPosition::all();
    let pos = all.iter().position(|d| *d == dock).unwrap_or(0);
    all[(pos + 1) % all.len()]
}

impl Panel for EditorLayoutsPanelState {
    fn title(&self) -> String {
        "Editor layouts — panels + live tweak".into()
    }

    fn rows(&self) -> Vec<PanelRow> {
        let inner = self.inner.borrow();
        let mut rows = vec![PanelRow::Text(inner.status.clone())];
        rows.push(PanelRow::Header("Saved layouts".into()));
        for name in inner.registry.names() {
            let active = inner.registry.active_name.as_deref() == Some(name.as_str());
            rows.push(PanelRow::Select {
                id: format!("layout:{name}"),
                label: format!("{}{}", name, if active { " ● active" } else { "" }),
                selected: inner.selected_layout.as_deref() == Some(name.as_str()),
            });
        }
        rows.push(PanelRow::Button {
            id: "save-layout".into(),
            label: "Save current layout".into(),
        });
        rows.push(PanelRow::Button {
            id: "activate-layout".into(),
            label: "Load selected layout".into(),
        });
        rows.push(PanelRow::Button {
            id: "delete-layout".into(),
            label: "Delete selected layout".into(),
        });
        if let Some(active) = inner.registry.active() {
            rows.push(PanelRow::Header(format!("Panels in '{}'", active.name)));
            for panel in &active.panels {
                rows.push(PanelRow::Select {
                    id: format!("panel:{}", panel.id),
                    label: format!(
                        "{} · {} · {}{}",
                        panel.title,
                        panel.dock.label(),
                        if panel.detached { "detached" } else { "docked" },
                        if panel.visible { "" } else { " · hidden" }
                    ),
                    selected: inner.selected_panel.as_deref() == Some(panel.id.as_str()),
                });
            }
            if let Some(selected) = inner
                .selected_panel
                .as_ref()
                .and_then(|id| active.panel(id))
            {
                rows.push(PanelRow::Dropdown {
                    id: "dock".into(),
                    label: format!("{} dock", selected.title),
                    current: selected.dock.label().into(),
                });
                rows.push(PanelRow::Checkbox {
                    id: "detached".into(),
                    label: "Detached (floating window)".into(),
                    checked: selected.detached,
                });
                rows.push(PanelRow::Checkbox {
                    id: "visible".into(),
                    label: "Visible".into(),
                    checked: selected.visible,
                });
            }
        }
        rows.push(PanelRow::Header("Live value tweak".into()));
        match &inner.tweak {
            None => {
                rows.push(PanelRow::Text("No tweak session open.".into()));
                rows.push(PanelRow::Button {
                    id: "begin-tweak".into(),
                    label: "Begin tweak (hero.position.x)".into(),
                });
            }
            Some(session) => {
                rows.push(PanelRow::Text(format!(
                    "Tweaking {}.{} — live {} (original {}) · {}",
                    session.target,
                    session.property,
                    session.live_value,
                    session.original_value,
                    if session.is_playing() {
                        "playing"
                    } else {
                        "stopped"
                    }
                )));
                rows.push(PanelRow::Dropdown {
                    id: "tweak-value".into(),
                    label: "Live value".into(),
                    current: session.live_value.to_string(),
                });
                rows.push(PanelRow::Checkbox {
                    id: "tweak-keep".into(),
                    label: "Keep tweaked value after stopping Play".into(),
                    checked: session.keep_on_stop,
                });
                rows.push(PanelRow::Button {
                    id: "begin-play-tweak".into(),
                    label: "Begin Play (tweak live)".into(),
                });
                rows.push(PanelRow::Button {
                    id: "stop-tweak".into(),
                    label: "Stop tweak".into(),
                });
            }
        }
        rows
    }

    fn apply(&self, action: PanelAction) {
        match action {
            PanelAction::Select(id) => {
                if let Some(name) = id.strip_prefix("layout:") {
                    self.inner.borrow_mut().selected_layout = Some(name.to_string());
                } else if let Some(panel_id) = id.strip_prefix("panel:") {
                    self.inner.borrow_mut().selected_panel = Some(panel_id.to_string());
                }
            }
            PanelAction::Cycle(id) => match id.as_str() {
                "dock" => {
                    let mut inner = self.inner.borrow_mut();
                    if let (Some(active_name), Some(panel_id)) =
                        (inner.registry.active_name.clone(), inner.selected_panel.clone())
                    {
                        if let Some(layout) = inner.registry.layouts.get_mut(&active_name) {
                            if let Some(panel) = layout.panel_mut(&panel_id) {
                                // Direct assignment, NOT attach_to:
                                // attach_to is a no-op unless the
                                // panel is already detached. Picking
                                // a dock re-docks a floating panel.
                                panel.dock = cycle_dock(panel.dock);
                                panel.detached = false;
                                panel.docked_at = None;
                            }
                        }
                    }
                }
                "tweak-value" => {
                    // Pick the next value first, then borrow the
                    // session — both live in the same `Inner`.
                    let (next_index, value) = {
                        let inner = self.inner.borrow();
                        let next = (inner.tweak_value_index + 1) % TWEAK_VALUES.len();
                        (next, TWEAK_VALUES[next])
                    };
                    let mut inner = self.inner.borrow_mut();
                    inner.tweak_value_index = next_index;
                    if let Some(session) = inner.tweak.as_mut() {
                        if let Err(e) = session.set_live(serde_json::json!(value)) {
                            inner.status = format!("Could not set live value: {e}");
                        }
                    }
                }
                _ => {}
            },
            PanelAction::Toggle(id) => {
                let mut inner = self.inner.borrow_mut();
                match id.as_str() {
                    "detached" => {
                        if let (Some(active_name), Some(panel_id)) =
                            (inner.registry.active_name.clone(), inner.selected_panel.clone())
                        {
                            if let Some(layout) = inner.registry.layouts.get_mut(&active_name) {
                                if let Some(panel) = layout.panel_mut(&panel_id) {
                                    if panel.detached {
                                        panel.attach();
                                    } else {
                                        panel.detach();
                                    }
                                }
                            }
                        }
                    }
                    "visible" => {
                        if let (Some(active_name), Some(panel_id)) =
                            (inner.registry.active_name.clone(), inner.selected_panel.clone())
                        {
                            if let Some(layout) = inner.registry.layouts.get_mut(&active_name) {
                                if let Some(panel) = layout.panel_mut(&panel_id) {
                                    panel.visible = !panel.visible;
                                }
                            }
                        }
                    }
                    "tweak-keep" => {
                        if let Some(session) = inner.tweak.as_mut() {
                            session.keep_on_stop = !session.keep_on_stop;
                        }
                    }
                    _ => {}
                }
            }
            PanelAction::Press(id) => match id.as_str() {
                "save-layout" => {
                    self.save_current_layout();
                }
                "activate-layout" => {
                    self.activate_selected();
                }
                "delete-layout" => {
                    self.delete_selected();
                }
                "begin-tweak" => self.begin_tweak(),
                "begin-play-tweak" => {
                    let mut inner = self.inner.borrow_mut();
                    if let Some(session) = inner.tweak.as_mut() {
                        session.begin_play();
                        inner.status = "Playing — tweak the live value.".into();
                    }
                }
                "stop-tweak" => {
                    self.stop_tweak();
                }
                _ => {}
            },
            PanelAction::SetText { .. } => {}
        }
    }
}

/// Render the Editor-layouts panel (GPUI desktop shell). See the
/// module docs for the shell insertion lines.
#[cfg(feature = "gpui")]
pub fn render_layouts_panel(
    cx: &mut Context<EditorView>,
    panel: &EditorLayoutsPanelState,
) -> Stateful<Div> {
    render_panel(cx, "editor-layouts", panel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeded_layouts_list_and_activate() {
        let panel = EditorLayoutsPanelState::new();
        assert_eq!(panel.registry().names().len(), 3);
        assert_eq!(panel.active_layout().unwrap().name, "Default 2D");
        panel.apply(PanelAction::Select("layout:Default 3D".into()));
        panel.apply(PanelAction::Press("activate-layout".into()));
        assert_eq!(panel.active_layout().unwrap().name, "Default 3D");
        assert!(panel.status_line().contains("Active layout: Default 3D"));
    }

    #[test]
    fn save_current_layout_adds_and_activates() {
        let panel = EditorLayoutsPanelState::new();
        panel.set_current_tab(EditorTab::Modeling3d);
        panel.apply(PanelAction::Press("save-layout".into()));
        let names = panel.registry().names();
        assert_eq!(names.len(), 4);
        assert!(names.iter().any(|n| n.starts_with("Modeling layout")));
        assert!(panel.active_layout().unwrap().name.starts_with("Modeling layout"));
        // The saved layout has the Modeling tab's panels.
        assert!(panel
            .active_layout()
            .unwrap()
            .panels
            .iter()
            .any(|p| p.id == "glb-search"));
    }

    #[test]
    fn dock_dropdown_and_detach_toggle() {
        let panel = EditorLayoutsPanelState::new();
        panel.apply(PanelAction::Select("panel:inspector".into()));
        panel.apply(PanelAction::Cycle("dock".into()));
        let layout = panel.active_layout().unwrap();
        assert_eq!(layout.panel("inspector").unwrap().dock, DockPosition::Top);
        panel.apply(PanelAction::Toggle("detached".into()));
        let layout = panel.active_layout().unwrap();
        assert!(layout.panel("inspector").unwrap().detached);
        panel.apply(PanelAction::Toggle("detached".into()));
        let layout = panel.active_layout().unwrap();
        assert!(!layout.panel("inspector").unwrap().detached);
    }

    #[test]
    fn delete_layout_clears_active() {
        let panel = EditorLayoutsPanelState::new();
        panel.apply(PanelAction::Select("layout:Default 2D".into()));
        panel.apply(PanelAction::Press("delete-layout".into()));
        assert!(!panel.registry().names().contains(&"Default 2D".to_string()));
        assert!(panel.active_layout().is_none(), "deleting the active layout clears it");
    }

    #[test]
    fn live_tweak_set_and_stop() {
        let panel = EditorLayoutsPanelState::new();
        panel.apply(PanelAction::Press("begin-tweak".into()));
        panel.apply(PanelAction::Press("begin-play-tweak".into()));
        panel.apply(PanelAction::Cycle("tweak-value".into()));
        {
            let inner = panel.inner.borrow();
            let session = inner.tweak.as_ref().unwrap();
            assert_eq!(session.live_value, serde_json::json!(1));
            assert!(session.is_playing());
        }
        // Default: keep_on_stop is off, so stopping reverts.
        let kept = panel.stop_tweak().unwrap();
        assert_eq!(kept, serde_json::json!(0));
        assert!(panel.status_line().contains("reverted"));
    }

    #[test]
    fn live_tweak_keep_on_stop_keeps_the_value() {
        let panel = EditorLayoutsPanelState::new();
        panel.apply(PanelAction::Press("begin-tweak".into()));
        panel.apply(PanelAction::Press("begin-play-tweak".into()));
        panel.apply(PanelAction::Toggle("tweak-keep".into()));
        panel.apply(PanelAction::Cycle("tweak-value".into()));
        panel.apply(PanelAction::Cycle("tweak-value".into()));
        let kept = panel.stop_tweak().unwrap();
        assert_eq!(kept, serde_json::json!(2));
        assert!(panel.status_line().contains("kept live value"));
    }
}
