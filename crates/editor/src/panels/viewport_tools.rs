//! Viewport tools panel (Round 3, item 26).
//!
//! Viewport productivity — command palette (Ctrl+K), grid snap,
//! align/distribute, layers with lock/hide (see the
//! `viewport-tools` crate). This panel is the editor UI over a
//! [`viewport_tools::CommandRegistry`] (with the built-in
//! commands), a [`viewport_tools::GridSnap`] and a
//! [`viewport_tools::LayerSet`]:
//!
//! - command palette entry: a text input filtering the built-in
//!   commands (live, top 8) + a Run button,
//! - grid snap toggle + cell-size dropdown,
//! - align / distribute buttons operating on the panel's current
//!   selection rects,
//! - layers list with lock / hide checkboxes per layer.
//!
//! ## What the panel can and cannot run
//!
//! Commands that only touch this panel's own state (toggle grid
//! snap, snap the selection, align/distribute the selection, new
//! layer, lock/hide a layer, undo/redo of the panel's own edits)
//! run immediately. Commands that need the editor (new object,
//! delete object, save/open project, Play/Stop, settings) record
//! a pending [`viewport_tools::CommandAction`] — the shell drains
//! it with [`ViewportToolsPanelState::take_pending_command`] and
//! performs the real editor action (one drain line, see below).
//! Align/distribute likewise work on the selection rects the
//! shell feeds in ([`ViewportToolsPanelState::set_selection`]);
//! the aligned rects come back out via
//! [`ViewportToolsPanelState::take_aligned_rects`] for the shell
//! to apply to the objects.
//!
//! ## Shell insertion (coordinator)
//!
//! ```rust,ignore
//! // crates/editor/src/state.rs — field on EditorState:
//! pub viewport_tools_panel: crate::panels::viewport_tools::ViewportToolsPanelState,
//! // EditorState::new — init:
//! viewport_tools_panel: crate::panels::viewport_tools::ViewportToolsPanelState::default(),
//! // crates/editor/src/shell.rs — render_right, below the scripts
//! // panel:
//! .child(crate::panels::viewport_tools::render_viewport_tools_panel(cx, &self.editor.viewport_tools_panel))
//! // crates/editor/src/shell.rs — render_right prologue, so
//! // palette commands + align/distribute reach the editor:
//! self.editor.viewport_tools_panel.set_selection(&selection_rects_from_selected_objects);
//! if let Some(action) = self.editor.viewport_tools_panel.take_pending_command() {
//!     self.run_palette_command(action); // coordinator: map CommandAction → editor action
//! }
//! if let Some(rects) = self.editor.viewport_tools_panel.take_aligned_rects() {
//!     self.apply_aligned_rects(rects); // coordinator: write positions back to objects
//! }
//! ```

use crate::panels::{Panel, PanelAction, PanelRow};
#[cfg(feature = "gpui")]
use crate::panels::render_panel;
use std::cell::RefCell;
use std::rc::Rc;
use viewport_tools::{
    align_center_x, align_left, align_right, distribute_horizontal, distribute_vertical,
    Command, CommandAction, CommandRegistry, GridSnap, Layer, LayerSet, Rect,
};

#[cfg(feature = "gpui")]
use gpui::{Context, Div, FocusHandle, Stateful};
#[cfg(feature = "gpui")]
use crate::shell::EditorView;

const CELL_OPTIONS: [f32; 4] = [8.0, 16.0, 32.0, 64.0];

/// Commands the panel runs itself (no editor needed). Everything
/// else becomes a pending command for the shell.
fn is_panel_local(action: &CommandAction) -> bool {
    matches!(
        action,
        CommandAction::ToggleGridSnap
            | CommandAction::SnapAllToGrid
            | CommandAction::AlignLeft
            | CommandAction::AlignCenter
            | CommandAction::AlignRight
            | CommandAction::DistributeHorizontally
            | CommandAction::DistributeVertically
            | CommandAction::NewLayer
            | CommandAction::ToggleLayerLock
            | CommandAction::ToggleLayerHidden
    )
}

#[derive(Debug)]
struct Inner {
    registry: CommandRegistry,
    query: String,
    selected_command: Option<String>,
    grid: GridSnap,
    layers: LayerSet,
    selected_layer: Option<String>,
    /// Rects of the current selection, fed by the shell.
    selection: Vec<Rect>,
    /// Aligned/distributed rects waiting for the shell to apply.
    aligned: Option<Vec<Rect>>,
    pending_command: Option<CommandAction>,
    next_layer: u32,
    status: String,
    #[cfg(feature = "gpui")]
    palette_focus: Option<FocusHandle>,
}

impl Default for Inner {
    fn default() -> Self {
        let mut layers = LayerSet::new();
        let _ = layers.add_layer(Layer::new("default", "Default"));
        Self {
            registry: CommandRegistry::with_defaults(),
            query: String::new(),
            selected_command: None,
            grid: GridSnap::default(),
            layers,
            selected_layer: Some("default".into()),
            selection: Vec::new(),
            aligned: None,
            pending_command: None,
            next_layer: 1,
            status: "Type to filter commands, or pick a layer below.".into(),
            #[cfg(feature = "gpui")]
            palette_focus: None,
        }
    }
}

/// The Viewport-tools panel's state. The shell owns one of these
/// inside [`crate::state::EditorState`] (`viewport_tools_panel`).
#[derive(Debug, Clone, Default)]
pub struct ViewportToolsPanelState {
    inner: Rc<RefCell<Inner>>,
}

impl ViewportToolsPanelState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed the current selection rects (from the selected scene
    /// objects) for align / distribute / snap.
    pub fn set_selection(&self, rects: &[Rect]) {
        self.inner.borrow_mut().selection = rects.to_vec();
    }

    /// Aligned / distributed / snapped rects waiting for the shell
    /// to apply (same order as the fed selection).
    pub fn take_aligned_rects(&self) -> Option<Vec<Rect>> {
        self.inner.borrow_mut().aligned.take()
    }

    /// Take a pending palette command for the shell to run.
    pub fn take_pending_command(&self) -> Option<CommandAction> {
        self.inner.borrow_mut().pending_command.take()
    }

    /// Status line (last action / error).
    pub fn status_line(&self) -> String {
        self.inner.borrow().status.clone()
    }

    /// Commands matching the current palette query (top 8).
    pub fn matches(&self) -> Vec<Command> {
        let inner = self.inner.borrow();
        inner
            .registry
            .search(&inner.query)
            .into_iter()
            .take(8)
            .cloned()
            .collect()
    }

    /// Run a command by id: panel-local commands run now, the
    /// rest become a pending command for the shell.
    pub fn run_command(&self, id: &str) {
        let command = self.inner.borrow().registry.get(id).cloned();
        let Some(command) = command else {
            self.inner.borrow_mut().status = format!("Unknown command '{id}'.");
            return;
        };
        let action = command.action.clone();
        if is_panel_local(&action) {
            self.run_local(&action, &command.title);
        } else {
            let mut inner = self.inner.borrow_mut();
            inner.pending_command = Some(action);
            inner.status = format!(
                "'{}' needs the editor — queued for the shell.",
                command.title
            );
        }
    }

    fn run_local(&self, action: &CommandAction, title: &str) {
        let mut inner = self.inner.borrow_mut();
        match action {
            CommandAction::ToggleGridSnap => {
                inner.grid.enabled = !inner.grid.enabled;
                inner.status = format!(
                    "Grid snap {}.",
                    if inner.grid.enabled { "on" } else { "off" }
                );
            }
            CommandAction::SnapAllToGrid => {
                let snapped: Vec<Rect> =
                    inner.selection.iter().map(|r| inner.grid.snap_rect(*r)).collect();
                let count = snapped.len();
                inner.aligned = Some(snapped);
                inner.status = format!("Snapped {count} rect(s) to the grid.");
            }
            CommandAction::AlignLeft => {
                let out = align_left(&inner.selection);
                inner.aligned = Some(out);
                inner.status = format!("Aligned {} rect(s) left.", inner.selection.len());
            }
            CommandAction::AlignCenter => {
                let out = align_center_x(&inner.selection);
                inner.aligned = Some(out);
                inner.status = format!("Centred {} rect(s).", inner.selection.len());
            }
            CommandAction::AlignRight => {
                let out = align_right(&inner.selection);
                inner.aligned = Some(out);
                inner.status = format!("Aligned {} rect(s) right.", inner.selection.len());
            }
            CommandAction::DistributeHorizontally => {
                let out = distribute_horizontal(&inner.selection);
                inner.aligned = Some(out);
                inner.status = format!("Distributed {} rect(s) horizontally.", inner.selection.len());
            }
            CommandAction::DistributeVertically => {
                let out = distribute_vertical(&inner.selection);
                inner.aligned = Some(out);
                inner.status = format!("Distributed {} rect(s) vertically.", inner.selection.len());
            }
            CommandAction::NewLayer => {
                inner.next_layer += 1;
                let id = format!("layer-{}", inner.next_layer);
                let name = format!("Layer {}", inner.next_layer);
                match inner.layers.add_layer(Layer::new(&id, &name)) {
                    Ok(()) => {
                        inner.selected_layer = Some(id);
                        inner.status = format!("Added {name}.");
                    }
                    Err(e) => inner.status = format!("Could not add layer: {e}"),
                }
            }
            CommandAction::ToggleLayerLock => {
                if let Some(layer) = inner
                    .selected_layer
                    .clone()
                    .and_then(|id| inner.layers.layers.iter_mut().find(|l| l.id == id))
                {
                    layer.locked = !layer.locked;
                    inner.status = format!(
                        "Layer '{}' {}.",
                        layer.name,
                        if layer.locked { "locked" } else { "unlocked" }
                    );
                }
            }
            CommandAction::ToggleLayerHidden => {
                if let Some(layer) = inner
                    .selected_layer
                    .clone()
                    .and_then(|id| inner.layers.layers.iter_mut().find(|l| l.id == id))
                {
                    layer.hidden = !layer.hidden;
                    inner.status = format!(
                        "Layer '{}' {}.",
                        layer.name,
                        if layer.hidden { "hidden" } else { "shown" }
                    );
                }
            }
            _ => {
                inner.status = format!("'{title}' is not a panel-local command.");
            }
        }
    }

    fn align_selection(&self, op: &str) {
        let action = match op {
            "align-left" => CommandAction::AlignLeft,
            "align-center" => CommandAction::AlignCenter,
            "align-right" => CommandAction::AlignRight,
            "distribute-h" => CommandAction::DistributeHorizontally,
            "distribute-v" => CommandAction::DistributeVertically,
            _ => return,
        };
        let title = op.to_string();
        self.run_local(&action, &title);
    }
}

impl Panel for ViewportToolsPanelState {
    fn title(&self) -> String {
        "Viewport tools — palette, snap, layers".into()
    }

    fn rows(&self) -> Vec<PanelRow> {
        let inner = self.inner.borrow();
        let mut rows = vec![
            PanelRow::Text(inner.status.clone()),
            PanelRow::Input {
                id: "palette-query".into(),
                label: "Command palette (Ctrl+K)".into(),
                value: inner.query.clone(),
                placeholder: "type to filter…".into(),
            },
        ];
        let matches: Vec<Command> = inner
            .registry
            .search(&inner.query)
            .into_iter()
            .take(8)
            .cloned()
            .collect();
        if matches.is_empty() {
            rows.push(PanelRow::Text("No commands match.".into()));
        }
        for command in matches {
            rows.push(PanelRow::Select {
                id: format!("command:{}", command.id),
                label: format!("{} — {}", command.title, command.category),
                selected: inner.selected_command.as_deref() == Some(command.id.as_str()),
            });
        }
        rows.push(PanelRow::Button {
            id: "run-command".into(),
            label: "Run selected command".into(),
        });
        rows.push(PanelRow::Header("Grid snap".into()));
        rows.push(PanelRow::Checkbox {
            id: "grid-snap".into(),
            label: "Grid snap".into(),
            checked: inner.grid.enabled,
        });
        rows.push(PanelRow::Dropdown {
            id: "grid-cell".into(),
            label: "Grid cell".into(),
            current: format!("{}px", inner.grid.cell),
        });
        rows.push(PanelRow::Button {
            id: "snap-all".into(),
            label: "Snap selection to grid".into(),
        });
        rows.push(PanelRow::Header("Align / distribute".into()));
        rows.push(PanelRow::Text(format!(
            "Selection: {} rect(s).",
            inner.selection.len()
        )));
        for (id, label) in [
            ("align-left", "Align left"),
            ("align-center", "Align centre"),
            ("align-right", "Align right"),
            ("distribute-h", "Distribute horizontally"),
            ("distribute-v", "Distribute vertically"),
        ] {
            rows.push(PanelRow::Button {
                id: id.into(),
                label: label.into(),
            });
        }
        rows.push(PanelRow::Header("Layers".into()));
        for layer in &inner.layers.layers {
            let count = inner
                .layers
                .object_layer
                .values()
                .filter(|l| *l == &layer.id)
                .count();
            rows.push(PanelRow::Select {
                id: format!("layer:{}", layer.id),
                label: format!(
                    "{} · {} object(s){}{}",
                    layer.name,
                    count,
                    if layer.locked { " · locked" } else { "" },
                    if layer.hidden { " · hidden" } else { "" }
                ),
                selected: inner.selected_layer.as_deref() == Some(layer.id.as_str()),
            });
        }
        rows.push(PanelRow::Checkbox {
            id: "layer-lock".into(),
            label: "Lock selected layer".into(),
            checked: inner
                .selected_layer
                .as_ref()
                .and_then(|id| inner.layers.get_layer(id))
                .map(|l| l.locked)
                .unwrap_or(false),
        });
        rows.push(PanelRow::Checkbox {
            id: "layer-hide".into(),
            label: "Hide selected layer".into(),
            checked: inner
                .selected_layer
                .as_ref()
                .and_then(|id| inner.layers.get_layer(id))
                .map(|l| l.hidden)
                .unwrap_or(false),
        });
        rows.push(PanelRow::Button {
            id: "add-layer".into(),
            label: "Add layer".into(),
        });
        rows
    }

    fn apply(&self, action: PanelAction) {
        match action {
            PanelAction::Select(id) => {
                if let Some(command_id) = id.strip_prefix("command:") {
                    self.inner.borrow_mut().selected_command = Some(command_id.to_string());
                } else if let Some(layer_id) = id.strip_prefix("layer:") {
                    self.inner.borrow_mut().selected_layer = Some(layer_id.to_string());
                }
            }
            PanelAction::SetText { id, value } => {
                if id == "palette-query" {
                    let mut inner = self.inner.borrow_mut();
                    inner.query = value;
                    inner.selected_command = None;
                }
            }
            PanelAction::Toggle(id) => match id.as_str() {
                "grid-snap" => self.run_local(&CommandAction::ToggleGridSnap, "Toggle grid snap"),
                "layer-lock" => {
                    self.run_local(&CommandAction::ToggleLayerLock, "Toggle layer lock")
                }
                "layer-hide" => {
                    self.run_local(&CommandAction::ToggleLayerHidden, "Toggle layer hidden")
                }
                _ => {}
            },
            PanelAction::Cycle(id) => {
                if id == "grid-cell" {
                    let mut inner = self.inner.borrow_mut();
                    let pos = CELL_OPTIONS
                        .iter()
                        .position(|c| (*c - inner.grid.cell).abs() < f32::EPSILON)
                        .unwrap_or(1);
                    inner.grid.cell = CELL_OPTIONS[(pos + 1) % CELL_OPTIONS.len()];
                }
            }
            PanelAction::Press(id) => match id.as_str() {
                "run-command" => {
                    let selected = self.inner.borrow().selected_command.clone();
                    match selected {
                        Some(command_id) => self.run_command(&command_id),
                        None => {
                            self.inner.borrow_mut().status =
                                "Select a command first.".into();
                        }
                    }
                }
                "snap-all" => self.run_local(&CommandAction::SnapAllToGrid, "Snap all to grid"),
                "align-left" | "align-center" | "align-right" | "distribute-h"
                | "distribute-v" => self.align_selection(&id),
                "add-layer" => self.run_local(&CommandAction::NewLayer, "New layer"),
                _ => {}
            },
        }
    }

    #[cfg(feature = "gpui")]
    fn input_focus(
        &self,
        id: &str,
        cx: &mut Context<EditorView>,
    ) -> Option<FocusHandle> {
        if id != "palette-query" {
            return None;
        }
        let mut inner = self.inner.borrow_mut();
        if inner.palette_focus.is_none() {
            inner.palette_focus = Some(cx.focus_handle());
        }
        inner.palette_focus.clone()
    }
}

/// Render the Viewport-tools panel (GPUI desktop shell). See the
/// module docs for the shell insertion lines.
#[cfg(feature = "gpui")]
pub fn render_viewport_tools_panel(
    cx: &mut Context<EditorView>,
    panel: &ViewportToolsPanelState,
) -> Stateful<Div> {
    render_panel(cx, "viewport-tools", panel)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f32, y: f32) -> Rect {
        Rect::try_new(x, y, 10.0, 10.0).unwrap()
    }

    #[test]
    fn palette_filters_live() {
        let panel = ViewportToolsPanelState::new();
        panel.apply(PanelAction::SetText {
            id: "palette-query".into(),
            value: "align".into(),
        });
        let matches = panel.matches();
        assert!(!matches.is_empty(), "align commands match 'align'");
        assert!(matches.iter().all(|c| c.title.to_ascii_lowercase().contains("align")
            || c.keywords.iter().any(|k| k.contains("align"))));
        assert!(panel.rows().iter().any(|r| matches!(r, PanelRow::Select { label, .. } if label.contains("Align"))));
    }

    #[test]
    fn grid_snap_toggle_and_cell_cycle() {
        let panel = ViewportToolsPanelState::new();
        assert!(panel.inner.borrow().grid.enabled);
        panel.apply(PanelAction::Toggle("grid-snap".into()));
        assert!(!panel.inner.borrow().grid.enabled);
        panel.apply(PanelAction::Cycle("grid-cell".into()));
        assert_eq!(panel.inner.borrow().grid.cell, 32.0);
    }

    #[test]
    fn align_left_moves_selection_and_queues_rects_for_the_shell() {
        let panel = ViewportToolsPanelState::new();
        panel.set_selection(&[rect(30.0, 0.0), rect(55.0, 0.0), rect(80.0, 0.0)]);
        panel.apply(PanelAction::Press("align-left".into()));
        let aligned = panel.take_aligned_rects().expect("rects queued");
        assert!(aligned.iter().all(|r| r.x() == 30.0), "all left edges at 30: {aligned:?}");
        assert!(panel.take_aligned_rects().is_none(), "drains exactly once");
    }

    #[test]
    fn snap_all_snaps_to_the_grid() {
        let panel = ViewportToolsPanelState::new();
        panel.set_selection(&[rect(13.0, 27.0)]);
        panel.apply(PanelAction::Press("snap-all".into()));
        let aligned = panel.take_aligned_rects().expect("rects queued");
        assert_eq!((aligned[0].x(), aligned[0].y()), (16.0, 32.0));
    }

    #[test]
    fn editor_commands_queue_for_the_shell() {
        let panel = ViewportToolsPanelState::new();
        panel.apply(PanelAction::SetText {
            id: "palette-query".into(),
            value: "save".into(),
        });
        let save = panel.matches().into_iter().find(|c| c.id == "save-project").expect("save command exists");
        panel.apply(PanelAction::Select(format!("command:{}", save.id)));
        panel.apply(PanelAction::Press("run-command".into()));
        assert_eq!(
            panel.take_pending_command(),
            Some(CommandAction::SaveProject),
            "save is an editor command, not a panel-local one"
        );
    }

    #[test]
    fn layers_lock_and_hide() {
        let panel = ViewportToolsPanelState::new();
        panel.apply(PanelAction::Press("add-layer".into()));
        assert_eq!(panel.inner.borrow().layers.layers.len(), 2);
        panel.apply(PanelAction::Toggle("layer-lock".into()));
        assert!(panel.inner.borrow().layers.layers[1].locked);
        panel.apply(PanelAction::Toggle("layer-hide".into()));
        assert!(panel.inner.borrow().layers.layers[1].hidden);
        let rows = panel.rows();
        assert!(rows.iter().any(|r| matches!(r, PanelRow::Select { label, .. } if label.contains("locked") && label.contains("hidden"))));
    }

    #[test]
    fn distribute_horizontal_spaces_evenly() {
        let panel = ViewportToolsPanelState::new();
        panel.set_selection(&[rect(0.0, 0.0), rect(50.0, 0.0), rect(100.0, 0.0)]);
        panel.apply(PanelAction::Press("distribute-h".into()));
        let aligned = panel.take_aligned_rects().expect("rects queued");
        assert_eq!(aligned[0].x(), 0.0);
        assert_eq!(aligned[2].x(), 100.0);
        assert!((aligned[1].x() - 50.0).abs() < 0.01);
    }
}
