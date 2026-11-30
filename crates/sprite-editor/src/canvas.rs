//! Pixel canvas: the grid of pixels, the tools, and the undo stack.

use crate::{Palette, MAX_SPRITE_SIZE};
use serde::{Deserialize, Serialize};

/// One pixel: 8-bit RGBA. `a == 0` is fully transparent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }
    pub const TRANSPARENT: Rgba = Rgba::new(0, 0, 0, 0);
    pub const BLACK: Rgba = Rgba::rgb(0, 0, 0);
    pub const WHITE: Rgba = Rgba::rgb(255, 255, 255);

    /// Dropdown label, e.g. `#ff0000` (opaque) or `#ff000080`.
    pub fn label(&self) -> String {
        if self.a == 255 {
            format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
        } else {
            format!("#{:02x}{:02x}{:02x}{:02x}", self.r, self.g, self.b, self.a)
        }
    }
}

/// Editor tool. A dropdown in the sprite-editor panel; never free text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tool {
    /// Set one pixel to the selected colour.
    Pen,
    /// Set one pixel to transparent.
    Eraser,
    /// Flood-fill the connected region of the clicked colour.
    Fill,
}

impl Tool {
    /// All tools, in dropdown order.
    pub fn all() -> &'static [Tool] {
        &[Tool::Pen, Tool::Eraser, Tool::Fill]
    }
    pub fn label(&self) -> &'static str {
        match self {
            Tool::Pen => "Pen",
            Tool::Eraser => "Eraser",
            Tool::Fill => "Fill",
        }
    }
}

/// A grid of pixels. Row-major, `(0, 0)` is the top-left pixel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PixelCanvas {
    pub width: u32,
    pub height: u32,
    /// Row-major pixels, length `width * height`.
    pub pixels: Vec<Rgba>,
}

impl PixelCanvas {
    /// Whether dimensions and backing storage satisfy the canvas invariant.
    /// Deserialized canvases do not pass through the constructor checks.
    pub(crate) fn has_valid_storage(&self) -> bool {
        let expected_pixels = (self.width as usize).checked_mul(self.height as usize);
        self.width > 0
            && self.height > 0
            && self.width <= MAX_SPRITE_SIZE
            && self.height <= MAX_SPRITE_SIZE
            && expected_pixels == Some(self.pixels.len())
    }

    /// New canvas filled with `fill`. Dimensions 1..=MAX_SPRITE_SIZE.
    pub fn new(width: u32, height: u32, fill: Rgba) -> Self {
        assert!((1..=MAX_SPRITE_SIZE).contains(&width), "width out of range");
        assert!(
            (1..=MAX_SPRITE_SIZE).contains(&height),
            "height out of range"
        );
        Self {
            width,
            height,
            pixels: vec![fill; (width * height) as usize],
        }
    }

    pub fn transparent(width: u32, height: u32) -> Self {
        Self::new(width, height, Rgba::TRANSPARENT)
    }

    pub fn in_bounds(&self, x: i32, y: i32) -> bool {
        x >= 0
            && y >= 0
            && self.width > 0
            && self.height > 0
            && self.width <= MAX_SPRITE_SIZE
            && self.height <= MAX_SPRITE_SIZE
            && (x as u32) < self.width
            && (y as u32) < self.height
    }

    fn index(&self, x: i32, y: i32) -> Option<usize> {
        if self.in_bounds(x, y) {
            let index = (y as usize)
                .checked_mul(self.width as usize)?
                .checked_add(x as usize)?;
            (index < self.pixels.len()).then_some(index)
        } else {
            None
        }
    }

    pub fn get(&self, x: i32, y: i32) -> Option<Rgba> {
        self.index(x, y).map(|i| self.pixels[i])
    }

    /// Set one pixel. Returns false (and changes nothing) out of bounds.
    pub fn set(&mut self, x: i32, y: i32, colour: Rgba) -> bool {
        match self.index(x, y) {
            Some(i) => {
                self.pixels[i] = colour;
                true
            }
            None => false,
        }
    }

    /// Flood-fill the 4-connected region of the clicked pixel's colour
    /// with `colour`. Returns the number of pixels changed (0 when the
    /// click is out of bounds, or the region already has that colour).
    pub fn fill(&mut self, x: i32, y: i32, colour: Rgba) -> usize {
        let Some(target) = self.get(x, y) else {
            return 0;
        };
        if target == colour {
            return 0;
        }
        let mut changed = 0usize;
        let mut stack = vec![(x, y)];
        while let Some((cx, cy)) = stack.pop() {
            if self.get(cx, cy) != Some(target) {
                continue;
            }
            self.set(cx, cy, colour);
            changed += 1;
            for (nx, ny) in [(cx + 1, cy), (cx - 1, cy), (cx, cy + 1), (cx, cy - 1)] {
                if self.get(nx, ny) == Some(target) {
                    stack.push((nx, ny));
                }
            }
        }
        changed
    }

    /// Apply a tool at a pixel. Returns pixels changed (0/1 for pen and
    /// erase, N for fill, 0 out of bounds).
    pub fn apply_tool(&mut self, tool: Tool, x: i32, y: i32, colour: Rgba) -> usize {
        match tool {
            Tool::Pen => usize::from(self.get(x, y).is_some_and(|pixel| {
                if pixel == colour {
                    false
                } else {
                    self.set(x, y, colour)
                }
            })),
            Tool::Eraser => usize::from(self.get(x, y).is_some_and(|pixel| {
                if pixel == Rgba::TRANSPARENT {
                    false
                } else {
                    self.set(x, y, Rgba::TRANSPARENT)
                }
            })),
            Tool::Fill => self.fill(x, y, colour),
        }
    }

    /// Raw RGBA bytes, row-major, top row first — the engine's sprite
    /// texture upload format.
    pub fn to_rgba_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.pixels.len() * 4);
        for p in &self.pixels {
            out.extend_from_slice(&[p.r, p.g, p.b, p.a]);
        }
        out
    }

    pub fn count_colour(&self, colour: Rgba) -> usize {
        self.pixels.iter().filter(|p| **p == colour).count()
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    pub fn from_json(s: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(s)
    }
}

/// Undo/redo history: snapshots of the whole canvas. A snapshot is
/// pushed before each mutating edit; undo restores the previous one.
#[derive(Debug, Clone, Default)]
pub struct History {
    undo_stack: Vec<PixelCanvas>,
    redo_stack: Vec<PixelCanvas>,
}

impl History {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record the pre-edit state. Call before mutating the canvas.
    pub fn commit(&mut self, before: &PixelCanvas) {
        self.undo_stack.push(before.clone());
        self.redo_stack.clear();
    }

    /// Undo one step. Returns false when there is nothing to undo.
    pub fn undo(&mut self, current: &mut PixelCanvas) -> bool {
        match self.undo_stack.pop() {
            Some(prev) => {
                self.redo_stack.push(current.clone());
                *current = prev;
                true
            }
            None => false,
        }
    }

    /// Redo one undone step. Returns false when there is nothing to redo.
    pub fn redo(&mut self, current: &mut PixelCanvas) -> bool {
        match self.redo_stack.pop() {
            Some(next) => {
                self.undo_stack.push(current.clone());
                *current = next;
                true
            }
            None => false,
        }
    }

    pub fn undo_depth(&self) -> usize {
        self.undo_stack.len()
    }

    pub fn redo_depth(&self) -> usize {
        self.redo_stack.len()
    }
}

/// The editor session: one canvas + palette + selected tool/colour +
/// history. The panel binds its dropdowns (tool, palette colour) and
/// its Undo/Redo buttons to this struct.
#[derive(Debug)]
pub struct SpriteEditor {
    pub canvas: PixelCanvas,
    pub palette: Palette,
    /// Index into `palette.colours` of the active colour.
    pub selected_colour: usize,
    pub tool: Tool,
    pub history: History,
}

impl SpriteEditor {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            canvas: PixelCanvas::transparent(width, height),
            palette: Palette::default_16(),
            selected_colour: 0,
            tool: Tool::Pen,
            history: History::new(),
        }
    }

    pub fn selected_rgba(&self) -> Rgba {
        self.palette
            .colours
            .get(self.selected_colour)
            .copied()
            .unwrap_or(Rgba::TRANSPARENT)
    }

    /// Select a palette colour by index. Returns false for an empty
    /// palette or an out-of-range index (selection unchanged).
    pub fn select_colour(&mut self, index: usize) -> bool {
        if index < self.palette.colours.len() {
            self.selected_colour = index;
            true
        } else {
            false
        }
    }

    /// Apply the current tool at a pixel with the selected colour.
    /// Records an undo step first (only when the edit changes pixels).
    pub fn apply_at(&mut self, x: i32, y: i32) -> usize {
        if self.palette.colours.is_empty() {
            return 0;
        }
        let before = self.canvas.clone();
        let changed = self
            .canvas
            .apply_tool(self.tool, x, y, self.selected_rgba());
        if changed > 0 {
            self.history.commit(&before);
        }
        changed
    }

    /// Apply an explicit tool/colour at a pixel (panel shortcuts).
    pub fn apply_tool_at(&mut self, tool: Tool, x: i32, y: i32, colour: Rgba) -> usize {
        let before = self.canvas.clone();
        let changed = self.canvas.apply_tool(tool, x, y, colour);
        if changed > 0 {
            self.history.commit(&before);
        }
        changed
    }

    pub fn undo(&mut self) -> bool {
        self.history.undo(&mut self.canvas)
    }

    pub fn redo(&mut self) -> bool {
        self.history.redo(&mut self.canvas)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn red() -> Rgba {
        Rgba::rgb(255, 0, 0)
    }

    #[test]
    fn pen_paints_exactly_one_pixel() {
        let mut c = PixelCanvas::transparent(4, 4);
        assert_eq!(c.apply_tool(Tool::Pen, 1, 2, red()), 1);
        assert_eq!(c.get(1, 2), Some(red()));
        assert_eq!(c.get(1, 1), Some(Rgba::TRANSPARENT));
        assert_eq!(c.count_colour(red()), 1);
    }

    #[test]
    fn pen_out_of_bounds_changes_nothing() {
        let mut c = PixelCanvas::transparent(4, 4);
        assert_eq!(c.apply_tool(Tool::Pen, 4, 0, red()), 0);
        assert_eq!(c.apply_tool(Tool::Pen, -1, 0, red()), 0);
        assert_eq!(c.count_colour(red()), 0);
    }

    #[test]
    fn malformed_canvas_storage_accesses_are_safe_noops() {
        let mut short_storage = PixelCanvas {
            width: 2,
            height: 2,
            pixels: vec![red()],
        };
        assert_eq!(short_storage.get(1, 0), None);
        assert!(!short_storage.set(1, 0, Rgba::WHITE));
        assert_eq!(short_storage.fill(1, 0, Rgba::WHITE), 0);
        assert_eq!(short_storage.pixels, vec![red()]);

        let huge_dimensions = PixelCanvas {
            width: u32::MAX,
            height: u32::MAX,
            pixels: vec![],
        };
        assert_eq!(huge_dimensions.get(i32::MAX, i32::MAX), None);
    }

    #[test]
    fn eraser_restores_transparency() {
        let mut c = PixelCanvas::new(4, 4, red());
        assert_eq!(c.apply_tool(Tool::Eraser, 2, 2, red()), 1);
        assert_eq!(c.get(2, 2), Some(Rgba::TRANSPARENT));
        assert_eq!(c.get(2, 1), Some(red()));
    }

    #[test]
    fn no_op_pen_and_eraser_do_not_add_history() {
        let mut ed = SpriteEditor::new(2, 1);
        ed.canvas.set(0, 0, red());

        assert_eq!(ed.apply_tool_at(Tool::Pen, 0, 0, red()), 0);
        assert_eq!(ed.history.undo_depth(), 0);
        assert_eq!(ed.apply_tool_at(Tool::Eraser, 1, 0, Rgba::BLACK), 0);
        assert_eq!(ed.history.undo_depth(), 0);
        assert!(!ed.undo());
    }

    #[test]
    fn fill_fills_region_and_stops_at_barrier() {
        let mut c = PixelCanvas::transparent(5, 5);
        // Vertical red barrier down the middle (x = 2).
        for y in 0..5 {
            c.set(2, y, red());
        }
        let blue = Rgba::rgb(0, 0, 255);
        assert_eq!(c.fill(0, 0, blue), 10, "left 2x5 region only");
        assert_eq!(c.count_colour(blue), 10);
        assert_eq!(c.count_colour(red()), 5, "barrier untouched");
        assert_eq!(c.get(3, 0), Some(Rgba::TRANSPARENT), "right side untouched");
    }

    #[test]
    fn fill_same_colour_is_a_no_op() {
        let mut c = PixelCanvas::new(3, 3, red());
        assert_eq!(c.fill(1, 1, red()), 0);
        assert_eq!(c.count_colour(red()), 9);
    }

    #[test]
    fn history_undo_restores_and_redo_reapplies() {
        let mut ed = SpriteEditor::new(4, 4);
        ed.select_colour(1); // palette[1] is red in the default palette
        let colour = ed.selected_rgba();
        ed.apply_at(1, 1);
        assert_eq!(ed.canvas.get(1, 1), Some(colour));
        assert!(ed.undo());
        assert_eq!(ed.canvas.get(1, 1), Some(Rgba::TRANSPARENT));
        assert!(ed.redo());
        assert_eq!(ed.canvas.get(1, 1), Some(colour));
    }

    #[test]
    fn history_undo_on_empty_stack_returns_false() {
        let mut ed = SpriteEditor::new(4, 4);
        assert!(!ed.undo());
        assert!(!ed.redo());
    }

    #[test]
    fn empty_palette_selection_and_paint_are_safe() {
        let mut editor = SpriteEditor::new(2, 2);
        editor.palette.colours.clear();
        assert!(!editor.select_colour(0));
        assert_eq!(editor.selected_rgba(), Rgba::TRANSPARENT);
        assert_eq!(editor.apply_at(0, 0), 0);
        assert_eq!(editor.canvas.get(0, 0), Some(Rgba::TRANSPARENT));
    }

    #[test]
    fn history_new_edit_clears_redo() {
        let mut ed = SpriteEditor::new(4, 4);
        ed.apply_at(0, 0);
        ed.apply_at(1, 1);
        assert!(ed.undo());
        assert_eq!(ed.history.redo_depth(), 1);
        ed.apply_at(2, 2); // new edit after undo
        assert_eq!(ed.history.redo_depth(), 0);
        assert!(!ed.redo());
    }

    #[test]
    fn canvas_json_round_trips() {
        let mut c = PixelCanvas::transparent(3, 3);
        c.set(0, 0, red());
        let json = c.to_json().unwrap();
        let back = PixelCanvas::from_json(&json).unwrap();
        assert_eq!(back, c);
    }

    #[test]
    fn rgba_bytes_are_row_major_rgba() {
        let mut c = PixelCanvas::transparent(2, 1);
        c.set(1, 0, Rgba::new(1, 2, 3, 4));
        assert_eq!(c.to_rgba_bytes(), vec![0, 0, 0, 0, 1, 2, 3, 4]);
    }

    #[test]
    fn tool_dropdown_lists_pen_erase_fill() {
        let labels: Vec<&str> = Tool::all().iter().map(|t| t.label()).collect();
        assert_eq!(labels, vec!["Pen", "Eraser", "Fill"]);
    }
}
