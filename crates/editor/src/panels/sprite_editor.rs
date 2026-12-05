//! Sprite editor panel (Round 3, item 19).
//!
//! Built-in sprite editor — pixel art + animation frames inside
//! the engine (see the `sprite-editor` crate). This panel is the
//! editor UI over a [`sprite_editor::SpriteEditor`] (canvas +
//! palette + tool + undo/redo) and a
//! [`sprite_editor::SpriteAnimation`] (ordered frames + playhead):
//!
//! - pixel-art frame list (the animation's frames, with duration
//!   + onion-skin),
//! - animation frames UI (add / duplicate / remove / select,
//!   looping, play preview),
//! - tool dropdown (Pen / Eraser / Fill), palette colour list,
//!   undo / redo.
//!
//! The editor edits the CURRENT frame's canvas: selecting a frame
//! loads its pixels into the editor, painting writes them back.
//! Pixel clicks themselves come from the viewport (the shell's
//! click handler calls [`SpriteEditorPanelState::apply_at`]); this
//! panel owns the tool / colour / frame state around them. PNG
//! export lives in `sprite_editor::export` — the shell saves the
//! bytes; see [`SpriteEditorPanelState::export_current_frame_png`].
//!
//! ## Shell insertion (coordinator)
//!
//! ```rust,ignore
//! // crates/editor/src/state.rs — field on EditorState:
//! pub sprite_panel: crate::panels::sprite_editor::SpriteEditorPanelState,
//! // EditorState::new — init (16×16 default canvas):
//! sprite_panel: crate::panels::sprite_editor::SpriteEditorPanelState::default(),
//! // crates/editor/src/shell.rs — render_right, below the scripts
//! // panel:
//! .child(crate::panels::sprite_editor::render_sprite_panel(cx, &self.editor.sprite_panel))
//! // Viewport click on the sprite canvas (shell's click handler):
//! //   self.editor.sprite_panel.apply_at(pixel_x, pixel_y);
//! ```

use crate::panels::{Panel, PanelAction, PanelRow};
#[cfg(feature = "gpui")]
use crate::panels::render_panel;
use sprite_editor::{Frame, PixelCanvas, SpriteAnimation, SpriteEditor, Tool};
use std::cell::RefCell;
use std::rc::Rc;

#[cfg(feature = "gpui")]
use gpui::{Context, Div, Stateful};
#[cfg(feature = "gpui")]
use crate::shell::EditorView;

const FRAME_DURATIONS_MS: [u32; 5] = [50, 100, 120, 200, 500];

#[derive(Debug)]
struct Inner {
    editor: SpriteEditor,
    animation: SpriteAnimation,
    /// Play-preview checkbox: `tick_preview` advances only when on.
    playing: bool,
    status: String,
}

impl Inner {
    fn new(width: u32, height: u32) -> Self {
        let first = Frame::new(PixelCanvas::transparent(width, height), 120);
        Self {
            editor: SpriteEditor::new(width, height),
            animation: SpriteAnimation::new("walk", first),
            playing: false,
            status: "Frame 1 of 1.".into(),
        }
    }

    /// Load the current frame's pixels into the editor.
    fn sync_editor_from_frame(&mut self) {
        if let Some(frame) = self.animation.current_frame() {
            self.editor.canvas = frame.canvas.clone();
        }
    }

    /// Write the editor's pixels back into the current frame.
    fn sync_frame_from_editor(&mut self) {
        if let Some(frame) = self.animation.current_frame_mut() {
            frame.canvas = self.editor.canvas.clone();
        }
    }
}

/// The Sprite editor panel's state. The shell owns one of these
/// inside [`crate::state::EditorState`] (`sprite_panel`).
#[derive(Debug, Clone)]
pub struct SpriteEditorPanelState {
    inner: Rc<RefCell<Inner>>,
}

impl Default for SpriteEditorPanelState {
    fn default() -> Self {
        Self {
            inner: Rc::new(RefCell::new(Inner::new(16, 16))),
        }
    }
}

impl SpriteEditorPanelState {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            inner: Rc::new(RefCell::new(Inner::new(width, height))),
        }
    }

    /// Current animation (frames + playhead).
    pub fn animation(&self) -> SpriteAnimation {
        self.inner.borrow().animation.clone()
    }

    /// Current frame index.
    pub fn current_frame(&self) -> usize {
        self.inner.borrow().animation.current
    }

    /// Status line (last action / error).
    pub fn status_line(&self) -> String {
        self.inner.borrow().status.clone()
    }

    /// Select a frame (loads its pixels into the editor).
    pub fn select_frame(&self, index: usize) {
        let mut inner = self.inner.borrow_mut();
        if index < inner.animation.frame_count() {
            inner.animation.current = index;
            inner.animation.elapsed_ms = 0;
            inner.sync_editor_from_frame();
            inner.status = format!(
                "Frame {} of {}.",
                index + 1,
                inner.animation.frame_count()
            );
        }
    }

    /// Add a blank frame after the current one and select it.
    pub fn add_frame(&self) {
        let mut inner = self.inner.borrow_mut();
        let (w, h) = (inner.editor.canvas.width, inner.editor.canvas.height);
        let frame = Frame::new(PixelCanvas::transparent(w, h), 120);
        inner.animation.add_frame(frame);
        let index = inner.animation.frame_count() - 1;
        inner.animation.current = index;
        inner.animation.elapsed_ms = 0;
        inner.sync_editor_from_frame();
        inner.status = format!("Added frame {} of {}.", index + 1, inner.animation.frame_count());
    }

    /// Duplicate the current frame.
    pub fn duplicate_frame(&self) {
        let mut inner = self.inner.borrow_mut();
        let current = inner.animation.current;
        if inner.animation.duplicate_frame(current) {
            inner.animation.current = current + 1;
            inner.sync_editor_from_frame();
            inner.status = format!(
                "Duplicated frame {} (now {} frames).",
                current + 1,
                inner.animation.frame_count()
            );
        }
    }

    /// Remove the current frame (refused when it is the only one).
    pub fn remove_frame(&self) {
        let mut inner = self.inner.borrow_mut();
        let current = inner.animation.current;
        if inner.animation.remove_frame(current) {
            if inner.animation.current >= inner.animation.frame_count() {
                inner.animation.current = inner.animation.frame_count().saturating_sub(1);
            }
            inner.sync_editor_from_frame();
            inner.status = format!("Removed a frame ({} left).", inner.animation.frame_count());
        } else {
            inner.status = "Cannot remove the last frame.".into();
        }
    }

    /// Paint with the current tool + colour at a canvas pixel
    /// (called by the shell's viewport click handler). Returns the
    /// number of pixels changed.
    pub fn apply_at(&self, x: i32, y: i32) -> usize {
        let mut inner = self.inner.borrow_mut();
        let changed = inner.editor.apply_at(x, y);
        if changed > 0 {
            inner.sync_frame_from_editor();
        }
        changed
    }

    /// Select a palette colour by index.
    pub fn select_colour(&self, index: usize) -> bool {
        self.inner.borrow_mut().editor.select_colour(index)
    }

    /// Cycle the current tool (Pen → Eraser → Fill).
    pub fn cycle_tool(&self) {
        let mut inner = self.inner.borrow_mut();
        let tools = Tool::all();
        let pos = tools.iter().position(|t| *t == inner.editor.tool).unwrap_or(0);
        inner.editor.tool = tools[(pos + 1) % tools.len()];
    }

    /// Cycle the current frame's duration through the presets.
    pub fn cycle_frame_duration(&self) {
        let mut inner = self.inner.borrow_mut();
        if let Some(frame) = inner.animation.current_frame_mut() {
            let pos = FRAME_DURATIONS_MS
                .iter()
                .position(|d| *d == frame.duration_ms)
                .unwrap_or(1);
            frame.duration_ms = FRAME_DURATIONS_MS[(pos + 1) % FRAME_DURATIONS_MS.len()];
        }
    }

    /// Advance the play preview by `dt_ms` (only when playing).
    pub fn tick_preview(&self, dt_ms: u32) {
        let mut inner = self.inner.borrow_mut();
        if inner.playing {
            inner.animation.advance(dt_ms);
            inner.sync_editor_from_frame();
        }
    }

    /// PNG bytes for the current frame (the shell writes them to a
    /// file; see `sprite_editor::export`).
    pub fn export_current_frame_png(&self) -> Option<Vec<u8>> {
        let inner = self.inner.borrow();
        sprite_editor::export_frame_png(&inner.animation, inner.animation.current)
    }
}

impl Panel for SpriteEditorPanelState {
    fn title(&self) -> String {
        "Sprite editor — pixel art + animation".into()
    }

    fn rows(&self) -> Vec<PanelRow> {
        let inner = self.inner.borrow();
        let mut rows = vec![
            PanelRow::Text(inner.status.clone()),
            PanelRow::Text(format!(
                "Canvas {}×{} · {} palette colours",
                inner.editor.canvas.width,
                inner.editor.canvas.height,
                inner.editor.palette.colours.len()
            )),
            PanelRow::Dropdown {
                id: "tool".into(),
                label: "Tool".into(),
                current: inner.editor.tool.label().into(),
            },
        ];
        for (index, colour) in inner.editor.palette.colours.iter().enumerate() {
            rows.push(PanelRow::Select {
                id: format!("colour:{index}"),
                label: format!("Colour {}", colour.label()),
                selected: inner.editor.selected_colour == index,
            });
        }
        rows.push(PanelRow::Button {
            id: "undo".into(),
            label: "Undo".into(),
        });
        rows.push(PanelRow::Button {
            id: "redo".into(),
            label: "Redo".into(),
        });
        rows.push(PanelRow::Header("Animation frames".into()));
        for (index, frame) in inner.animation.frames.iter().enumerate() {
            rows.push(PanelRow::Select {
                id: format!("frame:{index}"),
                label: format!(
                    "Frame {} · {}ms · onion {}",
                    index + 1,
                    frame.duration_ms,
                    if frame.onion_skin { "[x]" } else { "[ ]" }
                ),
                selected: inner.animation.current == index,
            });
        }
        rows.push(PanelRow::Dropdown {
            id: "frame-duration".into(),
            label: "Current frame duration".into(),
            current: format!(
                "{}ms",
                inner
                    .animation
                    .current_frame()
                    .map(|f| f.duration_ms)
                    .unwrap_or(120)
            ),
        });
        rows.push(PanelRow::Checkbox {
            id: "looping".into(),
            label: "Looping".into(),
            checked: inner.animation.looping,
        });
        rows.push(PanelRow::Checkbox {
            id: "onion-skin".into(),
            label: "Onion skin (current frame)".into(),
            checked: inner
                .animation
                .current_frame()
                .map(|f| f.onion_skin)
                .unwrap_or(false),
        });
        rows.push(PanelRow::Checkbox {
            id: "playing".into(),
            label: "Play preview".into(),
            checked: inner.playing,
        });
        rows.push(PanelRow::Text(format!(
            "Preview: frame {}/{} · {}ms into frame",
            inner.animation.current + 1,
            inner.animation.frame_count(),
            inner.animation.elapsed_ms
        )));
        rows.push(PanelRow::Button {
            id: "add-frame".into(),
            label: "Add frame".into(),
        });
        rows.push(PanelRow::Button {
            id: "duplicate-frame".into(),
            label: "Duplicate current frame".into(),
        });
        rows.push(PanelRow::Button {
            id: "remove-frame".into(),
            label: "Remove current frame".into(),
        });
        rows
    }

    fn apply(&self, action: PanelAction) {
        match action {
            PanelAction::Select(id) => {
                if let Some(index) = id
                    .strip_prefix("colour:")
                    .and_then(|s| s.parse::<usize>().ok())
                {
                    self.select_colour(index);
                } else if let Some(index) = id
                    .strip_prefix("frame:")
                    .and_then(|s| s.parse::<usize>().ok())
                {
                    self.select_frame(index);
                }
            }
            PanelAction::Cycle(id) => match id.as_str() {
                "tool" => self.cycle_tool(),
                "frame-duration" => self.cycle_frame_duration(),
                _ => {}
            },
            PanelAction::Toggle(id) => {
                let mut inner = self.inner.borrow_mut();
                match id.as_str() {
                    "looping" => inner.animation.looping = !inner.animation.looping,
                    "onion-skin" => {
                        if let Some(frame) = inner.animation.current_frame_mut() {
                            frame.onion_skin = !frame.onion_skin;
                        }
                    }
                    "playing" => inner.playing = !inner.playing,
                    _ => {}
                }
            }
            PanelAction::Press(id) => match id.as_str() {
                "undo" => {
                    let mut inner = self.inner.borrow_mut();
                    if inner.editor.undo() {
                        inner.sync_frame_from_editor();
                        inner.status = "Undid one edit.".into();
                    } else {
                        inner.status = "Nothing to undo.".into();
                    }
                }
                "redo" => {
                    let mut inner = self.inner.borrow_mut();
                    if inner.editor.redo() {
                        inner.sync_frame_from_editor();
                        inner.status = "Redid one edit.".into();
                    } else {
                        inner.status = "Nothing to redo.".into();
                    }
                }
                "add-frame" => self.add_frame(),
                "duplicate-frame" => self.duplicate_frame(),
                "remove-frame" => self.remove_frame(),
                _ => {}
            },
            PanelAction::SetText { .. } => {}
        }
    }
}

/// Render the Sprite editor panel (GPUI desktop shell). See the
/// module docs for the shell insertion lines.
#[cfg(feature = "gpui")]
pub fn render_sprite_panel(cx: &mut Context<EditorView>, panel: &SpriteEditorPanelState) -> Stateful<Div> {
    render_panel(cx, "sprite-editor", panel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sprite_editor::Rgba;

    #[test]
    fn frame_list_add_duplicate_remove() {
        let panel = SpriteEditorPanelState::new(8, 8);
        assert_eq!(panel.animation().frame_count(), 1);
        panel.apply(PanelAction::Press("add-frame".into()));
        panel.apply(PanelAction::Press("add-frame".into()));
        assert_eq!(panel.animation().frame_count(), 3);
        panel.apply(PanelAction::Press("duplicate-frame".into()));
        assert_eq!(panel.animation().frame_count(), 4);
        panel.apply(PanelAction::Press("remove-frame".into()));
        assert_eq!(panel.animation().frame_count(), 3);
        assert!(panel.rows().iter().any(|r| matches!(r, PanelRow::Select { label, .. } if label.contains("Frame 3"))));
    }

    #[test]
    fn painting_writes_into_the_current_frame() {
        let panel = SpriteEditorPanelState::new(8, 8);
        panel.select_colour(1);
        assert_eq!(panel.apply_at(2, 3), 1, "one pixel painted");
        let frame = panel.animation().frames[0].clone();
        assert_ne!(frame.canvas.get(2, 3), Some(Rgba::TRANSPARENT));
        // Paint on frame 2, switch back: frame 1 keeps its pixel.
        panel.apply(PanelAction::Press("add-frame".into()));
        assert_eq!(panel.apply_at(0, 0), 1);
        panel.apply(PanelAction::Select("frame:0".into()));
        assert_ne!(
            panel.animation().frames[0].canvas.get(2, 3),
            Some(Rgba::TRANSPARENT)
        );
        assert_eq!(
            panel.animation().frames[0].canvas.get(0, 0),
            Some(Rgba::TRANSPARENT),
            "frame 1 never had (0,0) painted"
        );
    }

    #[test]
    fn undo_redo_round_trip() {
        let panel = SpriteEditorPanelState::new(8, 8);
        panel.select_colour(1);
        panel.apply_at(1, 1);
        panel.apply(PanelAction::Press("undo".into()));
        assert_eq!(
            panel.animation().frames[0].canvas.get(1, 1),
            Some(Rgba::TRANSPARENT)
        );
        panel.apply(PanelAction::Press("redo".into()));
        assert_ne!(
            panel.animation().frames[0].canvas.get(1, 1),
            Some(Rgba::TRANSPARENT)
        );
    }

    #[test]
    fn tool_and_duration_dropdowns_cycle() {
        let panel = SpriteEditorPanelState::new(8, 8);
        panel.apply(PanelAction::Cycle("tool".into()));
        assert!(panel.rows().iter().any(|r| matches!(r, PanelRow::Dropdown { current, .. } if current == "Eraser")));
        panel.apply(PanelAction::Cycle("frame-duration".into()));
        assert!(panel.rows().iter().any(|r| matches!(r, PanelRow::Dropdown { id, current, .. } if id == "frame-duration" && current == "200ms")));
    }

    #[test]
    fn play_preview_advances_frames() {
        let panel = SpriteEditorPanelState::new(8, 8);
        panel.apply(PanelAction::Press("add-frame".into()));
        panel.apply(PanelAction::Toggle("playing".into()));
        panel.tick_preview(200);
        // add-frame selects the new frame (frame 1); 200ms from
        // there wraps the 240ms loop back to frame 0, 80ms in.
        assert_eq!(panel.animation().current, 0);
        assert_eq!(panel.animation().elapsed_ms, 80);
        // Paused preview does not advance.
        panel.apply(PanelAction::Toggle("playing".into()));
        panel.tick_preview(1000);
        assert_eq!(panel.animation().current, 0);
    }

    #[test]
    fn export_current_frame_is_a_valid_png() {
        let panel = SpriteEditorPanelState::new(8, 8);
        let png = panel.export_current_frame_png().expect("frame exports");
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n", "PNG magic");
        let back = sprite_editor::decode_png(&png).expect("round-trips");
        assert_eq!((back.width, back.height), (8, 8));
    }
}
