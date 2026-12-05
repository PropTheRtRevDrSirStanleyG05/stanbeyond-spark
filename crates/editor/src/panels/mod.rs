//! Editor panels (Phase 2b core wiring, part 1).
//!
//! The audit's biggest finding was that ~29 round/core crates are
//! tested models with ZERO consumers in the shipped app — no editor
//! panel, no Play-loop entry, no renderer seam. This module is the
//! editor-panel half: one self-contained module per system under
//! `panels/<system>.rs`, each rendering real UI over the real crate
//! state. Dropdowns / checkboxes / buttons only — no node graph,
//! ever (binding scope, see the goal file).
//!
//! ## Pattern (mirrors the existing panels + shell)
//!
//! Each panel follows the `vr_panel.rs` / `collab_panel.rs`
//! pattern: framework-free state + validated mutations, tested
//! without GPUI. The difference here is that each panel ALSO
//! describes its UI as data — [`PanelRow`]s — and implements the
//! [`Panel`] trait (`title()` / `rows()` / `apply()`), so the SAME
//! row model drives both the desktop GPUI shell and the Android
//! wgpu UI.
//!
//! - [`PanelRow`] is the row model: the exact rows `shell.rs`
//!   renders with `div()` / `checkbox()` / `dropdown_row()` /
//!   `btn()` — header, muted text, checkbox (`[x]` / `[ ]`),
//!   dropdown (`Label: current ▸`, click cycles), button, list
//!   select (`●` / `○`), text input.
//! - [`PanelAction`] is what a click / keystroke dispatches:
//!   `Toggle(id)`, `Cycle(id)`, `Press(id)`, `Select(id)`,
//!   `SetText { id, value }`. A panel's `apply()` handles only
//!   its own ids; unknown ids are ignored.
//! - `#[cfg(feature = "gpui")]` [`render_panel`] turns a panel's
//!   rows into a GPUI `Div` with the same styling as `shell.rs`
//!   (same colours, same row heights). The shell inserts one call
//!   per panel — see each panel module's docs for the exact lines.
//!
//! ## Shared ownership
//!
//! Panel state structs wrap an `Rc<RefCell<Inner>>` on purpose:
//! GPUI click listeners are `'static` closures, so a render
//! function cannot hand them `&mut PanelState`. The `Rc` clone
//! captured by a listener mutates the same inner state the shell
//! owns, and the listener calls `cx.notify()` after every action
//! (exactly like `shell.rs`'s own helpers). All panel methods
//! therefore take `&self`; tests use the same methods.
//!
//! ## What lives where
//!
//! - The panel OWNS its UI state (selection, toggles, status line,
//!   cached lists) and calls the feature crate for everything real
//!   (restore points, save slots, strings, trees, …).
//! - The panel NEVER owns the live scene, the project file, or a
//!   socket: where an action needs the live scene (saving a game,
//!   saving an object as a prefab, aligning the real selection),
//!   the panel records a pending request (`take_*` / `drain_*`)
//!   and the shell — which owns the scene — executes it with one
//!   drain line in `render_right` (see each panel's docs).
//! - The GPUI shell owns placement: panels render as one `Div`
//!   each; fourteen panels do not fit in the right column at once,
//!   so the coordinator puts them behind a panel picker /
//!   scroll container. Each panel's insertion spec names the call
//!   and the field; the picker itself is coordinator work.

pub mod build_presets;
pub mod dialogue_quests;
pub mod docs;
pub mod editor_layouts;
pub mod enemy_ai;
pub mod hud;
pub mod localization;
pub mod platform_services;
pub mod prefabs;
pub mod save_system;
pub mod sprite_editor;
pub mod timeline;
pub mod versioning;
pub mod viewport_tools;

/// One UI row, in the exact style `shell.rs` renders: header,
/// muted text, checkbox, dropdown (click cycles), button, list
/// select, text input.
#[derive(Debug, Clone, PartialEq)]
pub enum PanelRow {
    /// Section header text (blue, like `shell.rs` `header()`).
    Header(String),
    /// Muted informational line (grey).
    Text(String),
    /// `"[x] Label"` / `"[ ] Label"` — click toggles.
    Checkbox {
        id: String,
        label: String,
        checked: bool,
    },
    /// `"Label: current ▸"` — click cycles to the next value.
    Dropdown {
        id: String,
        label: String,
        current: String,
    },
    /// Clickable button.
    Button { id: String, label: String },
    /// Clickable list row — `●` when selected, `○` otherwise.
    Select {
        id: String,
        label: String,
        selected: bool,
    },
    /// Click-to-focus text input (docs search, command palette).
    Input {
        id: String,
        label: String,
        value: String,
        placeholder: String,
    },
}

/// What a click / keystroke dispatches to a panel. Ids are
/// panel-scoped: a panel's `apply()` only handles its own ids.
#[derive(Debug, Clone, PartialEq)]
pub enum PanelAction {
    /// A checkbox row was clicked.
    Toggle(String),
    /// A dropdown row was clicked (cycle to the next value).
    Cycle(String),
    /// A button was pressed.
    Press(String),
    /// A list row was selected.
    Select(String),
    /// A text input's content changed.
    SetText { id: String, value: String },
}

/// The interface every panel implements. `Clone` is cheap (the
/// state is `Rc`-shared) and is what lets GPUI listeners capture
/// the panel.
pub trait Panel: Clone {
    /// Panel title, shown as the top header row.
    fn title(&self) -> String;
    /// The panel's current rows, in display order.
    fn rows(&self) -> Vec<PanelRow>;
    /// Apply one dispatched action. Unknown ids are ignored.
    fn apply(&self, action: PanelAction);

    /// Focus handle for a text-input row, if the panel has one.
    /// Default: no inputs — an [`PanelRow::Input`] then renders as
    /// a plain text row showing the value. Panels with a search /
    /// palette box override this and keep the handle in their
    /// state (created once, so focus survives re-renders).
    #[cfg(feature = "gpui")]
    fn input_focus(
        &self,
        _id: &str,
        _cx: &mut gpui::Context<crate::shell::EditorView>,
    ) -> Option<gpui::FocusHandle> {
        None
    }
}

// ---------------------------------------------------------------------------
// GPUI rendering (feature `gpui` only — same helpers, same styling as
// shell.rs: checkbox / dropdown_row / btn / header, same colours).
// ---------------------------------------------------------------------------

#[cfg(feature = "gpui")]
use gpui::prelude::*;
#[cfg(feature = "gpui")]
use gpui::{div, rgb, Context, Div, FocusHandle, KeyDownEvent, SharedString, Stateful};
#[cfg(feature = "gpui")]
use crate::shell::EditorView;

/// Render any [`Panel`] as a GPUI column: title header + its rows.
/// `id_prefix` must be unique per panel (it prefixes every element
/// id). Clicking a row dispatches to the panel and notifies the
/// view, exactly like `shell.rs`'s own helpers.
#[cfg(feature = "gpui")]
pub fn render_panel<P: Panel + 'static>(
    cx: &mut Context<EditorView>,
    id_prefix: &str,
    panel: &P,
) -> Stateful<Div> {
    let mut col = div()
        .flex()
        .flex_col()
        .id(SharedString::from(format!("panel-{id_prefix}")))
        .gap_1()
        .overflow_y_scroll()
        .child(p_header(&panel.title()));
    for row in panel.rows() {
        match row {
            PanelRow::Header(text) => col = col.child(p_header(&text)),
            PanelRow::Text(text) => col = col.child(p_text(&text)),
            PanelRow::Checkbox { id, label, checked } => {
                let p = panel.clone();
                let action = PanelAction::Toggle(id.clone());
                col = col.child(p_checkbox(
                    cx,
                    format!("{id_prefix}-{id}"),
                    label,
                    checked,
                    move |_, _, _| p.apply(action.clone()),
                ));
            }
            PanelRow::Dropdown { id, label, current } => {
                let p = panel.clone();
                let action = PanelAction::Cycle(id.clone());
                col = col.child(p_dropdown(
                    cx,
                    format!("{id_prefix}-{id}"),
                    label,
                    current,
                    move |_, _, _| p.apply(action.clone()),
                ));
            }
            PanelRow::Button { id, label } => {
                let p = panel.clone();
                let action = PanelAction::Press(id.clone());
                col = col.child(p_button(
                    cx,
                    format!("{id_prefix}-{id}"),
                    label,
                    move |_, _, _| p.apply(action.clone()),
                ));
            }
            PanelRow::Select { id, label, selected } => {
                let p = panel.clone();
                let action = PanelAction::Select(id.clone());
                col = col.child(p_select(
                    cx,
                    format!("{id_prefix}-{id}"),
                    label,
                    selected,
                    move |_, _, _| p.apply(action.clone()),
                ));
            }
            PanelRow::Input {
                id,
                label,
                value,
                placeholder,
            } => {
                let element_id = format!("{id_prefix}-{id}");
                match panel.input_focus(&id, cx) {
                    Some(focus) => {
                        let p = panel.clone();
                        let id2 = id.clone();
                        let current = value.clone();
                        col = col.child(p_input(
                            cx,
                            element_id,
                            label,
                            value,
                            placeholder,
                            focus,
                            move |next| {
                                if next != current {
                                    p.apply(PanelAction::SetText {
                                        id: id2.clone(),
                                        value: next,
                                    });
                                }
                            },
                        ));
                    }
                    None => {
                        col = col.child(p_text(&format!(
                            "{label}: {value} (type in the shell's input row)"
                        )));
                    }
                }
            }
        }
    }
    col
}

/// Section header text (same style as `shell.rs` `header()`).
#[cfg(feature = "gpui")]
pub fn p_header(text: &str) -> Div {
    div()
        .flex()
        .px_2()
        .py_1()
        .text_color(rgb(0x9fb4d8))
        .child(text.to_string())
}

/// Muted informational line.
#[cfg(feature = "gpui")]
pub fn p_text(text: &str) -> Div {
    div()
        .px_2()
        .py_1()
        .text_color(rgb(0x8a8f9d))
        .child(text.to_string())
}

/// A clickable checkbox row: `"[x] Label"` / `"[ ] Label"`.
/// `action` runs on click; the view is notified after it (same as
/// `shell.rs` `checkbox()`).
#[cfg(feature = "gpui")]
pub fn p_checkbox(
    cx: &mut Context<EditorView>,
    id: impl Into<SharedString>,
    label: String,
    checked: bool,
    action: impl Fn(&mut EditorView, &mut gpui::Window, &mut Context<EditorView>) + 'static,
) -> Stateful<Div> {
    let mark = if checked { "[x]" } else { "[ ]" };
    div()
        .id(id.into())
        .flex()
        .gap_2()
        .px_2()
        .py_1()
        .rounded_md()
        .hover(|this| this.bg(rgb(0x232733)))
        .on_click(cx.listener(move |this, _ev, window, cx| {
            action(this, window, cx);
            cx.notify();
        }))
        .child(format!("{mark} {label}"))
}

/// A clickable dropdown row: `"Label: current ▸"` — each click
/// advances to the next catalog value (same as `shell.rs`
/// `dropdown_row()`).
#[cfg(feature = "gpui")]
pub fn p_dropdown(
    cx: &mut Context<EditorView>,
    id: impl Into<SharedString>,
    label: String,
    current_label: String,
    action: impl Fn(&mut EditorView, &mut gpui::Window, &mut Context<EditorView>) + 'static,
) -> Stateful<Div> {
    div()
        .id(id.into())
        .flex()
        .justify_between()
        .px_2()
        .py_1()
        .rounded_md()
        .bg(rgb(0x232733))
        .hover(|this| this.bg(rgb(0x2e3342)))
        .on_click(cx.listener(move |this, _ev, window, cx| {
            action(this, window, cx);
            cx.notify();
        }))
        .child(label)
        .child(format!("{current_label} ▸"))
}

/// A clickable button (same style as `shell.rs` `btn()`).
#[cfg(feature = "gpui")]
pub fn p_button(
    cx: &mut Context<EditorView>,
    id: impl Into<SharedString>,
    label: String,
    action: impl Fn(&mut EditorView, &mut gpui::Window, &mut Context<EditorView>) + 'static,
) -> Stateful<Div> {
    div()
        .id(id.into())
        .flex()
        .px_3()
        .py_1()
        .rounded_md()
        .bg(rgb(0x2a2f3d))
        .text_color(rgb(0xe8e8e8))
        .child(label)
        .hover(|this| this.bg(rgb(0x3a4052)))
        .active(|this| this.bg(rgb(0x4a5165)))
        .on_click(cx.listener(move |this, _ev, window, cx| {
            action(this, window, cx);
            cx.notify();
        }))
}

/// A clickable list row: `"● Label"` when selected, `"○ Label"`
/// otherwise.
#[cfg(feature = "gpui")]
pub fn p_select(
    cx: &mut Context<EditorView>,
    id: impl Into<SharedString>,
    label: String,
    selected: bool,
    action: impl Fn(&mut EditorView, &mut gpui::Window, &mut Context<EditorView>) + 'static,
) -> Stateful<Div> {
    let mark = if selected { "●" } else { "○" };
    div()
        .id(id.into())
        .flex()
        .gap_2()
        .px_2()
        .py_1()
        .rounded_md()
        .hover(|this| this.bg(rgb(0x232733)))
        .on_click(cx.listener(move |this, _ev, window, cx| {
            action(this, window, cx);
            cx.notify();
        }))
        .child(format!("{mark} {label}"))
}

/// A click-to-focus text input row (same pattern as the chat input
/// in `shell.rs`: `track_focus` + click focuses + `on_key_down`
/// feeds [`panel_text_key`]). `on_change` receives the full new
/// value after every keystroke that changes it.
#[cfg(feature = "gpui")]
#[allow(clippy::too_many_arguments)]
pub fn p_input(
    cx: &mut Context<EditorView>,
    id: impl Into<SharedString>,
    label: String,
    value: String,
    placeholder: String,
    focus: FocusHandle,
    // `Fn` (not `FnMut`): gpui's `listener` closures are `Fn`, so
    // the callback must be callable without a `&mut` capture — the
    // caller's closure only clones the `Rc` panel state and calls
    // `apply()`, which is `&self` by design.
    on_change: impl Fn(String) + 'static,
) -> Stateful<Div> {
    let shown = if value.is_empty() {
        format!("{label}: {placeholder}")
    } else {
        format!("{label}: {value}")
    };
    let focus_for_click = focus.clone();
    let current = value.clone();
    div()
        .id(id.into())
        .flex()
        .px_2()
        .py_1()
        .rounded_md()
        .bg(rgb(0x1e212b))
        .track_focus(&focus)
        .on_click(cx.listener(move |_this, _ev, window, _cx| {
            window.focus(&focus_for_click);
        }))
        .on_key_down(cx.listener(move |_this, ev, _window, cx| {
            let mut next = current.clone();
            panel_text_key(&mut next, ev);
            on_change(next);
            cx.notify();
        }))
        .child(shown)
}

/// Feed one keystroke into a text-input buffer. Mirrors
/// `shell.rs` `text_key()`: Enter returns true (the caller may
/// treat it as submit), Backspace pops, any other key appends its
/// character. Returns true only on Enter.
#[cfg(feature = "gpui")]
pub fn panel_text_key(target: &mut String, ev: &KeyDownEvent) -> bool {
    match ev.keystroke.key.as_str() {
        "enter" => true,
        "backspace" => {
            target.pop();
            false
        }
        _ => {
            if let Some(c) = &ev.keystroke.key_char {
                target.push_str(c);
            } else if ev.keystroke.key.chars().count() == 1 {
                target.push_str(&ev.keystroke.key);
            }
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_rows_are_plain_data() {
        let row = PanelRow::Checkbox {
            id: "autosave".into(),
            label: "Autosave".into(),
            checked: true,
        };
        assert_eq!(
            row,
            PanelRow::Checkbox {
                id: "autosave".into(),
                label: "Autosave".into(),
                checked: true,
            }
        );
        let action = PanelAction::SetText {
            id: "query".into(),
            value: "how do i save".into(),
        };
        assert!(matches!(action, PanelAction::SetText { .. }));
    }
}
