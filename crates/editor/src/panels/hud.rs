//! HUD panel (Round 3, item 22).
//!
//! UI/HUD editor with live preview — menus, buttons, health bars,
//! dialogue boxes, dropdown-styled (see the `hud` crate). This
//! panel is the editor UI over a [`hud::Layout`] (widget tree +
//! viewport):
//!
//! - HUD element list (kind, anchor, visibility per widget),
//! - kind + anchor dropdowns and a visible checkbox for the
//!   selected widget,
//! - add / remove widget,
//! - live-preview toggle: when on, the panel shows the
//!   [`hud::render_preview`] draw rects (positions resolved from
//!   anchors, `{variable}` placeholders substituted, bound health
//!   bars filled from the values the panel is fed) as text rows.
//!   The GPUI shell / Android UI draws those rects for real; the
//!   rows are the headless proof the preview is live.
//!
//! Bound values for the preview come from the game
//! ([`HudPanelState::set_value`]); unbound bars render full and
//! a bound bar with a MISSING value renders empty (the crate's
//! honest rule — missing data must never look like full health).
//!
//! ## Shell insertion (coordinator)
//!
//! ```rust,ignore
//! // crates/editor/src/state.rs — field on EditorState:
//! pub hud_panel: crate::panels::hud::HudPanelState,
//! // EditorState::new — init:
//! hud_panel: crate::panels::hud::HudPanelState::default(),
//! // crates/editor/src/shell.rs — render_right, below the scripts
//! // panel:
//! .child(crate::panels::hud::render_hud_panel(cx, &self.editor.hud_panel))
//! // Play loop / preview feed (shell or app, when values change):
//! //   self.editor.hud_panel.set_value("player.health", 0.62);
//! ```

use crate::panels::{Panel, PanelAction, PanelRow};
#[cfg(feature = "gpui")]
use crate::panels::render_panel;
use hud::{Anchor, DrawRect, HudWidget, Layout, WidgetKind};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

#[cfg(feature = "gpui")]
use gpui::{Context, Div, Stateful};
#[cfg(feature = "gpui")]
use crate::shell::EditorView;

#[derive(Debug)]
struct Inner {
    layout: Layout,
    selected: Option<String>,
    live_preview: bool,
    values: HashMap<String, f32>,
    next_widget: u32,
    next_kind: usize,
    status: String,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            layout: Layout::new("Main HUD", [1280.0, 720.0]),
            selected: None,
            live_preview: false,
            values: HashMap::new(),
            next_widget: 1,
            next_kind: 0,
            status: "No widgets yet — add one below.".into(),
        }
    }
}

/// The HUD panel's state. The shell owns one of these inside
/// [`crate::state::EditorState`] (`hud_panel`).
#[derive(Debug, Clone, Default)]
pub struct HudPanelState {
    inner: Rc<RefCell<Inner>>,
}

impl HudPanelState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the layout (e.g. on project load).
    pub fn set_layout(&self, layout: Layout) {
        let mut inner = self.inner.borrow_mut();
        inner.layout = layout;
        inner.selected = None;
        inner.status = format!("HUD layout '{}' loaded.", inner.layout.name);
    }

    /// The layout (for project save).
    pub fn layout(&self) -> Layout {
        self.inner.borrow().layout.clone()
    }

    /// Status line (last action / error).
    pub fn status_line(&self) -> String {
        self.inner.borrow().status.clone()
    }

    /// Feed a bound value for the live preview
    /// (`{variable}` substitution + health-bar fill).
    pub fn set_value(&self, key: &str, value: f32) {
        self.inner.borrow_mut().values.insert(key.to_string(), value);
    }

    /// Live-preview draw rects for the current layout + values.
    pub fn preview_rects(&self) -> Vec<DrawRect> {
        let inner = self.inner.borrow();
        hud::render_preview(&inner.layout, &inner.values)
    }

    /// Add a widget of the given kind (default size, top-left
    /// anchor) and select it.
    pub fn add_widget(&self, kind: WidgetKind) -> String {
        let mut inner = self.inner.borrow_mut();
        let id = format!("widget-{}", inner.next_widget);
        inner.next_widget += 1;
        let mut widget = HudWidget::new(&id, kind, default_size(kind));
        widget.text = kind.label().to_string();
        inner.layout.add(widget);
        inner.selected = Some(id.clone());
        inner.status = format!("Added a {} widget.", kind.label());
        id
    }

    /// Remove the selected widget.
    pub fn remove_selected(&self) -> bool {
        let mut inner = self.inner.borrow_mut();
        let Some(id) = inner.selected.clone() else {
            inner.status = "Select a widget first.".into();
            return false;
        };
        if inner.layout.remove(&id) {
            inner.selected = None;
            inner.status = format!("Removed widget '{id}'.");
            true
        } else {
            inner.status = format!("Widget '{id}' is gone already.");
            false
        }
    }

    fn selected_mut(&self) -> Option<std::cell::RefMut<'_, HudWidget>> {
        let id = self.inner.borrow().selected.clone()?;
        std::cell::RefMut::filter_map(self.inner.borrow_mut(), |inner| {
            inner.layout.widgets.iter_mut().find(|w| w.id == id)
        })
        .ok()
    }
}

fn default_size(kind: WidgetKind) -> [f32; 2] {
    match kind {
        WidgetKind::Button => [160.0, 48.0],
        WidgetKind::Label => [200.0, 32.0],
        WidgetKind::HealthBar => [240.0, 24.0],
        WidgetKind::DialogueBox => [480.0, 120.0],
        WidgetKind::Menu => [240.0, 180.0],
    }
}

fn cycle_kind(current: WidgetKind) -> WidgetKind {
    let kinds = WidgetKind::all();
    let pos = kinds.iter().position(|k| *k == current).unwrap_or(0);
    kinds[(pos + 1) % kinds.len()]
}

fn cycle_anchor(current: Anchor) -> Anchor {
    let anchors = Anchor::all();
    let pos = anchors.iter().position(|a| *a == current).unwrap_or(0);
    anchors[(pos + 1) % anchors.len()]
}

impl Panel for HudPanelState {
    fn title(&self) -> String {
        "HUD — menus, buttons, bars, dialogue".into()
    }

    fn rows(&self) -> Vec<PanelRow> {
        let inner = self.inner.borrow();
        let mut rows = vec![
            PanelRow::Text(inner.status.clone()),
            PanelRow::Text(format!(
                "Layout '{}' · viewport {}×{}",
                inner.layout.name, inner.layout.viewport[0], inner.layout.viewport[1]
            )),
        ];
        if inner.layout.widgets.is_empty() {
            rows.push(PanelRow::Text("No widgets yet — add one below.".into()));
        }
        for widget in inner.layout.draw_order() {
            rows.push(PanelRow::Select {
                id: format!("widget:{}", widget.id),
                label: format!(
                    "[{}] {} · {} · {}",
                    widget.kind.label(),
                    if widget.text.is_empty() {
                        widget.id.clone()
                    } else {
                        widget.text.clone()
                    },
                    widget.anchor.label(),
                    if widget.visible { "visible" } else { "hidden" }
                ),
                selected: inner.selected.as_deref() == Some(widget.id.as_str()),
            });
        }
        if let Some(selected) = inner
            .selected
            .as_ref()
            .and_then(|id| inner.layout.get(id))
        {
            rows.push(PanelRow::Dropdown {
                id: "kind".into(),
                label: "Kind".into(),
                current: selected.kind.label().into(),
            });
            rows.push(PanelRow::Dropdown {
                id: "anchor".into(),
                label: "Anchor".into(),
                current: selected.anchor.label().into(),
            });
            rows.push(PanelRow::Checkbox {
                id: "visible".into(),
                label: "Visible".into(),
                checked: selected.visible,
            });
        }
        rows.push(PanelRow::Checkbox {
            id: "live-preview".into(),
            label: "Live preview".into(),
            checked: inner.live_preview,
        });
        if inner.live_preview {
            let rects = hud::render_preview(&inner.layout, &inner.values);
            if rects.is_empty() {
                rows.push(PanelRow::Text("Preview: nothing visible.".into()));
            }
            for rect in rects {
                rows.push(PanelRow::Text(format!(
                    "  preview: {} [{}] at ({:.0},{:.0}) {:.0}×{:.0} \"{}\"",
                    rect.widget_id, rect.kind, rect.x, rect.y, rect.width, rect.height, rect.text
                )));
            }
        }
        rows.push(PanelRow::Button {
            id: "add-widget".into(),
            label: "Add widget".into(),
        });
        rows.push(PanelRow::Button {
            id: "remove-widget".into(),
            label: "Remove selected widget".into(),
        });
        rows
    }

    fn apply(&self, action: PanelAction) {
        match action {
            PanelAction::Select(id) => {
                if let Some(widget_id) = id.strip_prefix("widget:") {
                    self.inner.borrow_mut().selected = Some(widget_id.to_string());
                }
            }
            PanelAction::Cycle(id) => match id.as_str() {
                "kind" => {
                    if let Some(mut widget) = self.selected_mut() {
                        widget.kind = cycle_kind(widget.kind);
                    }
                }
                "anchor" => {
                    if let Some(mut widget) = self.selected_mut() {
                        widget.anchor = cycle_anchor(widget.anchor);
                    }
                }
                _ => {}
            },
            PanelAction::Toggle(id) => match id.as_str() {
                "visible" => {
                    if let Some(mut widget) = self.selected_mut() {
                        widget.visible = !widget.visible;
                    }
                }
                "live-preview" => {
                    let mut inner = self.inner.borrow_mut();
                    inner.live_preview = !inner.live_preview;
                }
                _ => {}
            },
            PanelAction::Press(id) => match id.as_str() {
                "add-widget" => {
                    let kinds = WidgetKind::all();
                    let mut inner = self.inner.borrow_mut();
                    let kind = kinds[inner.next_kind % kinds.len()];
                    inner.next_kind += 1;
                    drop(inner);
                    self.add_widget(kind);
                }
                "remove-widget" => {
                    self.remove_selected();
                }
                _ => {}
            },
            PanelAction::SetText { .. } => {}
        }
    }
}

/// Render the HUD panel (GPUI desktop shell). See the module docs
/// for the shell insertion lines.
#[cfg(feature = "gpui")]
pub fn render_hud_panel(cx: &mut Context<EditorView>, panel: &HudPanelState) -> Stateful<Div> {
    render_panel(cx, "hud", panel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widget_list_add_and_select() {
        let panel = HudPanelState::new();
        let id = panel.add_widget(WidgetKind::Button);
        panel.add_widget(WidgetKind::HealthBar);
        assert_eq!(panel.layout().widgets.len(), 2);
        panel.apply(PanelAction::Select(format!("widget:{id}")));
        let rows = panel.rows();
        assert!(rows.iter().any(|r| matches!(r, PanelRow::Select { label, selected: true, .. } if label.contains("[Button]"))));
        assert!(rows.iter().any(|r| matches!(r, PanelRow::Select { label, .. } if label.contains("[Health bar]"))));
    }

    #[test]
    fn kind_anchor_and_visible_dropdowns_edit_the_selection() {
        let panel = HudPanelState::new();
        panel.add_widget(WidgetKind::Button);
        panel.apply(PanelAction::Cycle("kind".into()));
        assert_eq!(panel.layout().widgets[0].kind, WidgetKind::Label);
        panel.apply(PanelAction::Cycle("anchor".into()));
        assert_eq!(panel.layout().widgets[0].anchor, Anchor::TopCenter);
        panel.apply(PanelAction::Toggle("visible".into()));
        assert!(!panel.layout().widgets[0].visible);
    }

    #[test]
    fn live_preview_shows_resolved_rects() {
        let panel = HudPanelState::new();
        panel.add_widget(WidgetKind::Button);
        panel.apply(PanelAction::Toggle("live-preview".into()));
        let rows = panel.rows();
        assert!(rows.iter().any(|r| matches!(r, PanelRow::Text(t) if t.contains("preview: widget-1 [button]"))));
    }

    #[test]
    fn bound_health_bar_follows_the_value() {
        let panel = HudPanelState::new();
        let mut bar = HudWidget::new("hp", WidgetKind::HealthBar, [240.0, 24.0]);
        bar.binding = Some(hud::HudBinding::variable("player.health"));
        let mut layout = Layout::new("Main HUD", [1280.0, 720.0]);
        layout.add(bar);
        panel.set_layout(layout);
        // The binding's scale is 0–100 (HudBinding::variable
        // defaults min 0, max 100), so 50.0 is half health.
        panel.set_value("player.health", 50.0);
        panel.apply(PanelAction::Toggle("live-preview".into()));
        let rects = panel.preview_rects();
        // Background rect + fill rect at half width.
        assert_eq!(rects.len(), 2);
        let fill = rects.iter().find(|r| r.width < 240.0).expect("fill rect");
        assert!((fill.width - 120.0).abs() < 0.01, "half health = half width, got {}", fill.width);
    }

    #[test]
    fn missing_bound_value_renders_an_empty_bar() {
        let panel = HudPanelState::new();
        let mut bar = HudWidget::new("hp", WidgetKind::HealthBar, [240.0, 24.0]);
        bar.binding = Some(hud::HudBinding::variable("player.health"));
        let mut layout = Layout::new("Main HUD", [1280.0, 720.0]);
        layout.add(bar);
        panel.set_layout(layout);
        let rects = panel.preview_rects();
        assert!(
            rects.iter().all(|r| r.width == 240.0 || r.width == 0.0),
            "a missing value must never look like full health: {rects:?}"
        );
    }

    #[test]
    fn remove_selected_widget() {
        let panel = HudPanelState::new();
        panel.add_widget(WidgetKind::Menu);
        assert!(panel.remove_selected());
        assert!(panel.layout().widgets.is_empty());
        assert!(!panel.remove_selected(), "nothing selected now");
        assert!(panel.status_line().contains("Select a widget first"));
    }
}
