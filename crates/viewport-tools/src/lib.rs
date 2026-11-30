//! Viewport productivity — command palette (Ctrl+K), grid snap,
//! align / distribute, and layers with lock / hide.
//!
//! All four tools are pure, headless models over plain data:
//!
//! - [`CommandRegistry::search`] ranks commands by substring match —
//!   exact title matches first — with no UI framework involved; the
//!   editor binds it to Ctrl+K and renders the ranked list.
//! - [`GridSnap`] snaps a position to a configurable grid, toggleable.
//! - [`align_left`] / [`align_center_x`] / [`align_right`] /
//!   [`align_top`] / [`align_center_y`] / [`align_bottom`] and
//!   [`distribute_horizontal`] / [`distribute_vertical`] are pure
//!   functions over [`Rect`]s: same input, same output, exact rects.
//! - [`LayerSet`] tracks layers (name, locked, hidden) and object→layer
//!   assignment; locked layers refuse edits, hidden layers are excluded
//!   from listings.
//!
//! The editor owns the keybinding, the palette popup, the snap toggle
//! checkbox, and the layers panel UI. This crate owns the rules.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ViewportToolsError {
    #[error("duplicate command id '{0}'")]
    DuplicateCommand(String),
    #[error("duplicate layer id '{0}'")]
    DuplicateLayer(String),
    #[error("unknown layer '{0}'")]
    UnknownLayer(String),
    #[error("unknown object '{0}' (not assigned to any layer)")]
    UnknownObject(String),
    #[error("layer '{0}' is locked; edit refused")]
    LayerLocked(String),
    #[error("grid cell must be positive, got {0}")]
    BadGridCell(f32),
    #[error("rectangle components and edges must be finite")]
    BadRect,
    #[error("serde error: {0}")]
    Serde(#[from] serde_json::Error),
}

// ---------------------------------------------------------------------------
// Command palette
// ---------------------------------------------------------------------------

/// What running a command does. The editor maps each variant to its real
/// handler; this enum is the stable contract between palette and editor.
/// `Custom` covers editor-added commands by id without a crate change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandAction {
    NewObject,
    DeleteObject,
    DuplicateObject,
    SaveProject,
    OpenProject,
    Play,
    Stop,
    ToggleGridSnap,
    SnapAllToGrid,
    AlignLeft,
    AlignCenter,
    AlignRight,
    DistributeHorizontally,
    DistributeVertically,
    NewLayer,
    ToggleLayerLock,
    ToggleLayerHidden,
    Undo,
    Redo,
    OpenSettings,
    Custom(String),
}

/// One palette entry: what the user types, what it does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Command {
    /// Stable id, e.g. `"align-left"`.
    pub id: String,
    /// Display title, e.g. `"Align Left"`.
    pub title: String,
    /// Extra search words, e.g. `["left", "edge"]`.
    #[serde(default)]
    pub keywords: Vec<String>,
    pub action: CommandAction,
    /// Group shown in the palette, e.g. `"Edit"`, `"View"`.
    #[serde(default)]
    pub category: String,
}

impl Command {
    pub fn new(
        id: impl Into<String>,
        title: impl Into<String>,
        keywords: Vec<String>,
        action: CommandAction,
    ) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            keywords,
            action,
            category: String::new(),
        }
    }

    pub fn with_category(mut self, category: impl Into<String>) -> Self {
        self.category = category.into();
        self
    }
}

/// The searchable registry behind the Ctrl+K palette.
#[derive(Debug, Clone, Default, Serialize)]
pub struct CommandRegistry {
    pub commands: Vec<Command>,
}

impl<'de> Deserialize<'de> for CommandRegistry {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct RawCommandRegistry {
            commands: Vec<Command>,
        }

        let raw = RawCommandRegistry::deserialize(deserializer)?;
        let mut registry = Self::new();
        for command in raw.commands {
            if registry
                .commands
                .iter()
                .any(|existing| existing.id == command.id)
            {
                return Err(serde::de::Error::custom(format!(
                    "duplicate command id '{}'",
                    command.id
                )));
            }
            registry.commands.push(command);
        }
        Ok(registry)
    }
}

impl CommandRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// The built-in command set shipped with the editor.
    pub fn with_defaults() -> Self {
        let mut r = Self::new();
        let defs = vec![
            Command::new(
                "new-object",
                "New Object",
                vec!["create".into(), "add".into()],
                CommandAction::NewObject,
            )
            .with_category("Edit"),
            Command::new(
                "delete-object",
                "Delete Object",
                vec!["remove".into()],
                CommandAction::DeleteObject,
            )
            .with_category("Edit"),
            Command::new(
                "duplicate-object",
                "Duplicate Object",
                vec!["copy".into(), "clone".into()],
                CommandAction::DuplicateObject,
            )
            .with_category("Edit"),
            Command::new(
                "save-project",
                "Save Project",
                vec!["save".into()],
                CommandAction::SaveProject,
            )
            .with_category("File"),
            Command::new(
                "open-project",
                "Open Project",
                vec!["load".into()],
                CommandAction::OpenProject,
            )
            .with_category("File"),
            Command::new(
                "play",
                "Play",
                vec!["run".into(), "start".into()],
                CommandAction::Play,
            )
            .with_category("Run"),
            Command::new("stop", "Stop", vec!["halt".into()], CommandAction::Stop)
                .with_category("Run"),
            Command::new(
                "toggle-grid-snap",
                "Toggle Grid Snap",
                vec!["grid".into(), "snap".into()],
                CommandAction::ToggleGridSnap,
            )
            .with_category("View"),
            Command::new(
                "snap-all",
                "Snap All to Grid",
                vec!["grid".into(), "snap".into()],
                CommandAction::SnapAllToGrid,
            )
            .with_category("View"),
            Command::new(
                "align-left",
                "Align Left",
                vec!["left".into(), "edge".into()],
                CommandAction::AlignLeft,
            )
            .with_category("Arrange"),
            Command::new(
                "align-center",
                "Align Center",
                vec!["center".into(), "middle".into()],
                CommandAction::AlignCenter,
            )
            .with_category("Arrange"),
            Command::new(
                "align-right",
                "Align Right",
                vec!["right".into(), "edge".into()],
                CommandAction::AlignRight,
            )
            .with_category("Arrange"),
            Command::new(
                "distribute-h",
                "Distribute Horizontally",
                vec!["space".into(), "even".into()],
                CommandAction::DistributeHorizontally,
            )
            .with_category("Arrange"),
            Command::new(
                "distribute-v",
                "Distribute Vertically",
                vec!["space".into(), "even".into()],
                CommandAction::DistributeVertically,
            )
            .with_category("Arrange"),
            Command::new(
                "new-layer",
                "New Layer",
                vec!["layer".into()],
                CommandAction::NewLayer,
            )
            .with_category("Layers"),
            Command::new("undo", "Undo", vec!["revert".into()], CommandAction::Undo)
                .with_category("Edit"),
            Command::new("redo", "Redo", vec!["repeat".into()], CommandAction::Redo)
                .with_category("Edit"),
        ];
        for c in defs {
            // Defaults are unique by construction; unwrap is safe here.
            r.register(c)
                .expect("default commands must have unique ids");
        }
        r
    }

    pub fn register(&mut self, cmd: Command) -> Result<(), ViewportToolsError> {
        if self.commands.iter().any(|c| c.id == cmd.id) {
            return Err(ViewportToolsError::DuplicateCommand(cmd.id));
        }
        self.commands.push(cmd);
        Ok(())
    }

    /// Search by substring (case-insensitive). Empty / blank queries match
    /// nothing — the palette shows its default list instead, which the
    /// editor owns. Ranking, highest first:
    ///
    /// 1. exact title match (100)
    /// 2. title starts with the query (80)
    /// 3. exact keyword match (70)
    /// 4. title contains the query (60)
    /// 5. keyword contains the query (40)
    ///
    /// Ties break by title, so results are deterministic.
    pub fn search(&self, query: &str) -> Vec<&Command> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        let mut scored: Vec<(i32, &Command)> = self
            .commands
            .iter()
            .filter_map(|c| {
                let title = c.title.to_lowercase();
                let score = if title == q {
                    100
                } else if title.starts_with(&q) {
                    80
                } else if c.keywords.iter().any(|k| k.to_lowercase() == q) {
                    70
                } else if title.contains(&q) {
                    60
                } else if c.keywords.iter().any(|k| k.to_lowercase().contains(&q)) {
                    40
                } else {
                    return None;
                };
                Some((score, c))
            })
            .collect();
        scored.sort_by(|(sa, ca), (sb, cb)| sb.cmp(sa).then(ca.title.cmp(&cb.title)));
        scored.into_iter().map(|(_, c)| c).collect()
    }

    pub fn get(&self, id: &str) -> Option<&Command> {
        self.commands.iter().find(|c| c.id == id)
    }
}

// ---------------------------------------------------------------------------
// Grid snap
// ---------------------------------------------------------------------------

/// Grid snapping: snap positions to multiples of `cell` when `enabled`.
/// The editor binds `enabled` to a checkbox and `cell` to a dropdown
/// (e.g. 8 / 16 / 32 / 64).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "GridSnapRaw")]
pub struct GridSnap {
    pub cell: f32,
    pub enabled: bool,
}

#[derive(Deserialize)]
struct GridSnapRaw {
    cell: f32,
    enabled: bool,
}

impl TryFrom<GridSnapRaw> for GridSnap {
    type Error = ViewportToolsError;

    fn try_from(raw: GridSnapRaw) -> Result<Self, Self::Error> {
        if raw.cell <= 0.0 || !raw.cell.is_finite() {
            return Err(ViewportToolsError::BadGridCell(raw.cell));
        }
        Ok(Self {
            cell: raw.cell,
            enabled: raw.enabled,
        })
    }
}

impl Default for GridSnap {
    fn default() -> Self {
        Self {
            cell: 16.0,
            enabled: true,
        }
    }
}

impl GridSnap {
    pub fn new(cell: f32) -> Result<Self, ViewportToolsError> {
        if cell <= 0.0 || !cell.is_finite() {
            return Err(ViewportToolsError::BadGridCell(cell));
        }
        Ok(Self {
            cell,
            enabled: true,
        })
    }

    /// Snap one coordinate. Disabled (or non-finite input) passes through.
    pub fn snap(&self, value: f32) -> f32 {
        if !self.enabled || !value.is_finite() || self.cell <= 0.0 || !self.cell.is_finite() {
            return value;
        }
        let snapped = (value / self.cell).round() * self.cell;
        if snapped.is_finite() {
            snapped
        } else {
            value
        }
    }

    /// Snap a 2D position.
    pub fn snap_point(&self, x: f32, y: f32) -> (f32, f32) {
        (self.snap(x), self.snap(y))
    }

    /// Snap a rect's top-left corner (size untouched).
    pub fn snap_rect(&self, r: Rect) -> Rect {
        let (x, y) = self.snap_point(r.x, r.y);
        Rect::try_new(x, y, r.w, r.h).unwrap_or(r)
    }
}

// ---------------------------------------------------------------------------
// Align / distribute (pure functions over rects)
// ---------------------------------------------------------------------------

/// A rectangle in the viewport / world: position + size.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "RectRaw")]
pub struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

#[derive(Deserialize)]
struct RectRaw {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl TryFrom<RectRaw> for Rect {
    type Error = ViewportToolsError;

    fn try_from(raw: RectRaw) -> Result<Self, Self::Error> {
        Self::try_new(raw.x, raw.y, raw.w, raw.h)
    }
}

impl Rect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self::try_new(x, y, w, h).expect("rectangle values and edges must be finite")
    }

    pub fn try_new(x: f32, y: f32, w: f32, h: f32) -> Result<Self, ViewportToolsError> {
        if ![x, y, w, h].into_iter().all(f32::is_finite)
            || !(x + w).is_finite()
            || !(y + h).is_finite()
        {
            return Err(ViewportToolsError::BadRect);
        }
        Ok(Self { x, y, w, h })
    }

    pub fn is_finite(&self) -> bool {
        [self.x, self.y, self.w, self.h]
            .into_iter()
            .all(f32::is_finite)
            && (self.x + self.w).is_finite()
            && (self.y + self.h).is_finite()
    }

    pub fn x(&self) -> f32 {
        self.x
    }

    pub fn y(&self) -> f32 {
        self.y
    }

    pub fn width(&self) -> f32 {
        self.w
    }

    pub fn height(&self) -> f32 {
        self.h
    }

    pub fn center_x(&self) -> f32 {
        self.x + self.w / 2.0
    }

    pub fn center_y(&self) -> f32 {
        self.y + self.h / 2.0
    }
}

fn with_position(rect: Rect, x: f32, y: f32) -> Rect {
    Rect::try_new(x, y, rect.w, rect.h).unwrap_or(rect)
}

fn midpoint(a: f32, b: f32) -> f32 {
    a / 2.0 + b / 2.0
}

/// Set every rect's left edge to the leftmost left edge. Empty input
/// returns an empty vec; a single rect is unchanged.
pub fn align_left(rects: &[Rect]) -> Vec<Rect> {
    align_to(rects, |r| r.x, |r, v| r.x = v)
}

/// Centre every rect on the centre of the group's bounding box.
pub fn align_center_x(rects: &[Rect]) -> Vec<Rect> {
    if rects.is_empty() {
        return Vec::new();
    }
    let min_x = rects.iter().map(|r| r.x).fold(f32::INFINITY, f32::min);
    let max_x = rects
        .iter()
        .map(|r| r.x + r.w)
        .fold(f32::NEG_INFINITY, f32::max);
    let target = midpoint(min_x, max_x);
    rects
        .iter()
        .map(|r| with_position(*r, target - r.w / 2.0, r.y))
        .collect()
}

/// Set every rect's right edge to the rightmost right edge.
pub fn align_right(rects: &[Rect]) -> Vec<Rect> {
    if rects.is_empty() {
        return Vec::new();
    }
    let max_right = rects
        .iter()
        .map(|r| r.x + r.w)
        .fold(f32::NEG_INFINITY, f32::max);
    rects
        .iter()
        .map(|r| with_position(*r, max_right - r.w, r.y))
        .collect()
}

/// Set every rect's top edge to the topmost top edge.
pub fn align_top(rects: &[Rect]) -> Vec<Rect> {
    align_to(rects, |r| r.y, |r, v| r.y = v)
}

/// Centre every rect on the vertical centre of the group's bounding box.
pub fn align_center_y(rects: &[Rect]) -> Vec<Rect> {
    if rects.is_empty() {
        return Vec::new();
    }
    let min_y = rects.iter().map(|r| r.y).fold(f32::INFINITY, f32::min);
    let max_y = rects
        .iter()
        .map(|r| r.y + r.h)
        .fold(f32::NEG_INFINITY, f32::max);
    let target = midpoint(min_y, max_y);
    rects
        .iter()
        .map(|r| with_position(*r, r.x, target - r.h / 2.0))
        .collect()
}

/// Set every rect's bottom edge to the bottommost bottom edge.
pub fn align_bottom(rects: &[Rect]) -> Vec<Rect> {
    if rects.is_empty() {
        return Vec::new();
    }
    let max_bottom = rects
        .iter()
        .map(|r| r.y + r.h)
        .fold(f32::NEG_INFINITY, f32::max);
    rects
        .iter()
        .map(|r| with_position(*r, r.x, max_bottom - r.h))
        .collect()
}

fn align_to(rects: &[Rect], get: fn(&Rect) -> f32, set: fn(&mut Rect, f32)) -> Vec<Rect> {
    if rects.is_empty() {
        return Vec::new();
    }
    let target = rects.iter().map(get).fold(f32::INFINITY, f32::min);
    rects
        .iter()
        .map(|r| {
            let mut out = *r;
            set(&mut out, target);
            Rect::try_new(out.x, out.y, out.w, out.h).unwrap_or(*r)
        })
        .collect()
}

/// Space rects evenly along x, keeping the leftmost and rightmost rects
/// fixed. Rects are ordered by their left edge first; 0–2 rects are
/// returned unchanged (nothing to distribute). The gap between
/// consecutive left edges is `(last_left - first_left) / (n - 1)`.
pub fn distribute_horizontal(rects: &[Rect]) -> Vec<Rect> {
    distribute(rects, true)
}

/// Space rects evenly along y, keeping the topmost and bottommost fixed.
pub fn distribute_vertical(rects: &[Rect]) -> Vec<Rect> {
    distribute(rects, false)
}

fn distribute(rects: &[Rect], horizontal: bool) -> Vec<Rect> {
    if rects.len() < 3 {
        return rects.to_vec();
    }
    let mut sorted: Vec<Rect> = rects.to_vec();
    if horizontal {
        sorted.sort_by(|a, b| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal));
        let first = sorted.first().unwrap().x;
        let last = sorted.last().unwrap().x;
        sorted
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let t = i as f32 / (sorted.len() - 1) as f32;
                with_position(*r, interpolate(first, last, t), r.y)
            })
            .collect()
    } else {
        sorted.sort_by(|a, b| a.y.partial_cmp(&b.y).unwrap_or(std::cmp::Ordering::Equal));
        let first = sorted.first().unwrap().y;
        let last = sorted.last().unwrap().y;
        sorted
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let t = i as f32 / (sorted.len() - 1) as f32;
                with_position(*r, r.x, interpolate(first, last, t))
            })
            .collect()
    }
}

fn interpolate(first: f32, last: f32, t: f32) -> f32 {
    first * (1.0 - t) + last * t
}

// ---------------------------------------------------------------------------
// Layers
// ---------------------------------------------------------------------------

/// One layer in the layers panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Layer {
    pub id: String,
    pub name: String,
    /// Locked layers reject edits (see [`LayerSet::check_editable`]).
    #[serde(default)]
    pub locked: bool,
    /// Hidden layers are excluded from listings (see [`LayerSet::visible_objects`]).
    #[serde(default)]
    pub hidden: bool,
}

impl Layer {
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            locked: false,
            hidden: false,
        }
    }
}

/// Layers + object→layer assignment for one scene.
#[derive(Debug, Clone, Default, Serialize)]
pub struct LayerSet {
    pub layers: Vec<Layer>,
    /// object id → layer id.
    #[serde(default)]
    pub object_layer: HashMap<String, String>,
}

impl<'de> Deserialize<'de> for LayerSet {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct RawLayerSet {
            layers: Vec<Layer>,
            #[serde(default)]
            object_layer: HashMap<String, String>,
        }

        let raw = RawLayerSet::deserialize(deserializer)?;
        let mut ids = std::collections::HashSet::with_capacity(raw.layers.len());
        for layer in &raw.layers {
            if !ids.insert(layer.id.as_str()) {
                return Err(serde::de::Error::custom(format!(
                    "duplicate layer id '{}'",
                    layer.id
                )));
            }
        }
        Ok(Self {
            layers: raw.layers,
            object_layer: raw.object_layer,
        })
    }
}

impl LayerSet {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_layer(&mut self, layer: Layer) -> Result<(), ViewportToolsError> {
        if self.layers.iter().any(|l| l.id == layer.id) {
            return Err(ViewportToolsError::DuplicateLayer(layer.id));
        }
        self.layers.push(layer);
        Ok(())
    }

    pub fn get_layer(&self, id: &str) -> Option<&Layer> {
        self.layers.iter().find(|l| l.id == id)
    }

    /// Assign an object to a layer. Fails on an unknown layer id.
    pub fn assign(
        &mut self,
        object_id: impl Into<String>,
        layer_id: &str,
    ) -> Result<(), ViewportToolsError> {
        if self.get_layer(layer_id).is_none() {
            return Err(ViewportToolsError::UnknownLayer(layer_id.to_string()));
        }
        self.object_layer
            .insert(object_id.into(), layer_id.to_string());
        Ok(())
    }

    /// The layer an object sits on, if assigned.
    pub fn layer_of(&self, object_id: &str) -> Option<&Layer> {
        self.object_layer
            .get(object_id)
            .and_then(|id| self.get_layer(id))
    }

    /// Refuse an edit when the object's layer is locked (or the object
    /// is unassigned — unassigned objects are not editable through a
    /// layer-guarded path). The editor calls this before applying any
    /// move / rename / delete on a selection.
    pub fn check_editable(&self, object_id: &str) -> Result<(), ViewportToolsError> {
        let layer = self
            .layer_of(object_id)
            .ok_or_else(|| ViewportToolsError::UnknownObject(object_id.to_string()))?;
        if layer.locked {
            return Err(ViewportToolsError::LayerLocked(layer.id.clone()));
        }
        Ok(())
    }

    /// Objects in `all` that live on visible (non-hidden) layers.
    /// Unassigned objects are listed (they belong to no hidden layer).
    pub fn visible_objects<'a>(&self, all: &'a [String]) -> Vec<&'a String> {
        all.iter()
            .filter(|id| match self.object_layer.get(*id) {
                None => true,
                Some(layer_id) => self.get_layer(layer_id).is_some_and(|layer| !layer.hidden),
            })
            .collect()
    }

    /// All objects assigned to one layer, in `all`'s order.
    pub fn objects_in_layer<'a>(&self, layer_id: &str, all: &'a [String]) -> Vec<&'a String> {
        all.iter()
            .filter(|id| self.object_layer.get(*id).map(|l| l.as_str()) == Some(layer_id))
            .collect()
    }

    pub fn to_json(&self) -> Result<String, ViewportToolsError> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    pub fn from_json(json: &str) -> Result<Self, ViewportToolsError> {
        Ok(serde_json::from_str(json)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_search_ranks_exact_matches_first() {
        let reg = CommandRegistry::with_defaults();
        // Exact title match beats prefix/contains matches.
        let hits = reg.search("play");
        assert_eq!(
            hits[0].id,
            "play",
            "exact title 'Play' must rank first: {:?}",
            hits.iter().map(|c| &c.id).collect::<Vec<_>>()
        );
        // Prefix match: "align" finds the three align commands first,
        // before anything that merely contains the word.
        let hits = reg.search("align");
        let ids: Vec<&str> = hits.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["align-center", "align-left", "align-right"],
            "prefix ties break by title: {ids:?}"
        );
        // Substring in a keyword: "clone" is a keyword of Duplicate.
        let hits = reg.search("clone");
        assert_eq!(hits[0].id, "duplicate-object");
        // Case-insensitive.
        assert_eq!(reg.search("PLAY")[0].id, "play");
        // No match, and blank query matches nothing.
        assert!(reg.search("zzz-no-such-command").is_empty());
        assert!(reg.search("   ").is_empty());
        assert!(reg.search("").is_empty());
    }

    #[test]
    fn palette_search_keyword_exact_beats_title_contains() {
        // "snap" is an exact keyword of Toggle Grid Snap / Snap All, and
        // also appears inside their titles ("Snap" in "Snap All to Grid").
        // Either way both snap commands must outrank anything else — and
        // there must be nothing else.
        let reg = CommandRegistry::with_defaults();
        let hits = reg.search("snap");
        let ids: Vec<&str> = hits.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, vec!["snap-all", "toggle-grid-snap"]);
    }

    #[test]
    fn palette_duplicate_id_rejected() {
        let mut reg = CommandRegistry::with_defaults();
        let dup = Command::new("play", "Play Again", vec![], CommandAction::Play);
        assert!(matches!(
            reg.register(dup),
            Err(ViewportToolsError::DuplicateCommand(_))
        ));
    }

    #[test]
    fn palette_deserialize_rejects_duplicate_command_ids() {
        let json = r#"{"commands":[{"id":"same","title":"First","keywords":[],"action":"play","category":""},{"id":"same","title":"Second","keywords":[],"action":"stop","category":""}]}"#;
        assert!(serde_json::from_str::<CommandRegistry>(json).is_err());
    }

    #[test]
    fn palette_registry_valid_json_round_trip() {
        let mut registry = CommandRegistry::new();
        registry
            .register(Command::new(
                "play",
                "Play",
                vec!["run".into()],
                CommandAction::Play,
            ))
            .unwrap();
        let json = serde_json::to_string(&registry).unwrap();
        let decoded: CommandRegistry = serde_json::from_str(&json).unwrap();
        assert_eq!(registry.commands, decoded.commands);
    }

    #[test]
    fn snap_rounds_correctly() {
        let grid = GridSnap::new(16.0).unwrap();
        assert_eq!(grid.snap(0.0), 0.0);
        assert_eq!(grid.snap(7.9), 0.0);
        assert_eq!(
            grid.snap(8.0),
            16.0,
            "half a cell rounds up (round-half-away)"
        );
        assert_eq!(grid.snap(8.1), 16.0);
        assert_eq!(grid.snap(24.0), 32.0);
        assert_eq!(grid.snap(-7.9), 0.0);
        assert_eq!(grid.snap(-8.1), -16.0);
        assert_eq!(grid.snap_point(20.0, 37.0), (16.0, 32.0));
        // Disabled grid passes values through untouched.
        let off = GridSnap {
            cell: 16.0,
            enabled: false,
        };
        assert_eq!(off.snap(20.0), 20.0);
        assert_eq!(off.snap_point(20.0, 37.0), (20.0, 37.0));
        // snap_rect moves the corner, keeps the size.
        assert_eq!(
            grid.snap_rect(Rect::new(20.0, 37.0, 10.0, 10.0)),
            Rect::new(16.0, 32.0, 10.0, 10.0)
        );
        // Bad cells rejected.
        assert!(matches!(
            GridSnap::new(0.0),
            Err(ViewportToolsError::BadGridCell(_))
        ));
        assert!(matches!(
            GridSnap::new(-4.0),
            Err(ViewportToolsError::BadGridCell(_))
        ));
        assert!(matches!(
            GridSnap::new(f32::NAN),
            Err(ViewportToolsError::BadGridCell(_))
        ));
        assert!(matches!(
            GridSnap::new(f32::INFINITY),
            Err(ViewportToolsError::BadGridCell(_))
        ));
        assert_eq!(
            GridSnap {
                cell: f32::NAN,
                enabled: true
            }
            .snap(12.0),
            12.0
        );
        assert_eq!(
            GridSnap {
                cell: f32::INFINITY,
                enabled: true
            }
            .snap(12.0),
            12.0
        );
        for cell in [0.0, -1.0] {
            let json = serde_json::json!({ "cell": cell, "enabled": true });
            assert!(serde_json::from_value::<GridSnap>(json).is_err());
        }
    }

    #[test]
    fn public_rectangles_reject_non_finite_values_and_keep_transform_results_finite() {
        assert!(matches!(
            Rect::try_new(f32::NAN, 0.0, 1.0, 1.0),
            Err(ViewportToolsError::BadRect)
        ));
        assert!(matches!(
            Rect::try_new(0.0, 0.0, f32::INFINITY, 1.0),
            Err(ViewportToolsError::BadRect)
        ));
        assert!(matches!(
            Rect::try_new(f32::MAX, 0.0, f32::MAX, 1.0),
            Err(ViewportToolsError::BadRect)
        ));
        assert!(serde_json::from_str::<Rect>(r#"{"x":0.0,"y":0.0,"w":1e39,"h":1.0}"#).is_err());

        let grid = GridSnap::new(f32::MIN_POSITIVE).unwrap();
        let rect = Rect::new(f32::MAX / 2.0, 0.0, f32::MAX / 2.0, 1.0);
        assert!(grid.snap_rect(rect).is_finite());
        let extremes = [
            Rect::new(-f32::MAX, 0.0, 0.0, 1.0),
            Rect::new(0.0, 0.0, 0.0, 1.0),
            Rect::new(f32::MAX, 0.0, 0.0, 1.0),
        ];
        assert!(align_center_x(&extremes).iter().all(Rect::is_finite));
        assert!(distribute_horizontal(&extremes).iter().all(Rect::is_finite));
    }

    #[test]
    fn align_produces_exact_expected_rects() {
        let rects = vec![
            Rect::new(10.0, 5.0, 20.0, 10.0),
            Rect::new(30.0, 15.0, 40.0, 10.0),
            Rect::new(50.0, 25.0, 10.0, 10.0),
        ];
        assert_eq!(
            align_left(&rects),
            vec![
                Rect::new(10.0, 5.0, 20.0, 10.0),
                Rect::new(10.0, 15.0, 40.0, 10.0),
                Rect::new(10.0, 25.0, 10.0, 10.0),
            ]
        );
        // Rightmost right edge is 70 (rect 2). x = 70 - w.
        assert_eq!(
            align_right(&rects),
            vec![
                Rect::new(50.0, 5.0, 20.0, 10.0),
                Rect::new(30.0, 15.0, 40.0, 10.0),
                Rect::new(60.0, 25.0, 10.0, 10.0),
            ]
        );
        // Bounding box x: 10..70, centre 40. Centres land on 40.
        assert_eq!(
            align_center_x(&rects),
            vec![
                Rect::new(30.0, 5.0, 20.0, 10.0),
                Rect::new(20.0, 15.0, 40.0, 10.0),
                Rect::new(35.0, 25.0, 10.0, 10.0),
            ]
        );
        assert_eq!(
            align_top(&rects),
            vec![
                Rect::new(10.0, 5.0, 20.0, 10.0),
                Rect::new(30.0, 5.0, 40.0, 10.0),
                Rect::new(50.0, 5.0, 10.0, 10.0),
            ]
        );
        assert_eq!(
            align_bottom(&rects),
            vec![
                Rect::new(10.0, 25.0, 20.0, 10.0),
                Rect::new(30.0, 25.0, 40.0, 10.0),
                Rect::new(50.0, 25.0, 10.0, 10.0),
            ]
        );
        // Centre y: bounding box 5..35, centre 20.
        assert_eq!(
            align_center_y(&rects),
            vec![
                Rect::new(10.0, 15.0, 20.0, 10.0),
                Rect::new(30.0, 15.0, 40.0, 10.0),
                Rect::new(50.0, 15.0, 10.0, 10.0),
            ]
        );
        // Empty / single inputs are safe.
        assert!(align_left(&[]).is_empty());
        assert_eq!(align_left(&[rects[0]]), vec![rects[0]]);
    }

    #[test]
    fn distribute_produces_exact_expected_rects() {
        let rects = vec![
            Rect::new(0.0, 0.0, 10.0, 10.0),
            Rect::new(30.0, 0.0, 10.0, 10.0),
            Rect::new(100.0, 0.0, 10.0, 10.0),
        ];
        // Left edges 0, 30, 100 -> step (100-0)/2 = 50: 0, 50, 100.
        assert_eq!(
            distribute_horizontal(&rects),
            vec![
                Rect::new(0.0, 0.0, 10.0, 10.0),
                Rect::new(50.0, 0.0, 10.0, 10.0),
                Rect::new(100.0, 0.0, 10.0, 10.0),
            ]
        );
        // Input order does not matter: unsorted input is sorted first.
        let shuffled = vec![rects[2], rects[1], rects[0]];
        assert_eq!(
            distribute_horizontal(&shuffled),
            distribute_horizontal(&rects)
        );
        // Vertical: y edges 0, 20, 90 -> step 45: 0, 45, 90.
        let vrects = vec![
            Rect::new(0.0, 0.0, 10.0, 10.0),
            Rect::new(0.0, 20.0, 10.0, 10.0),
            Rect::new(0.0, 90.0, 10.0, 10.0),
        ];
        assert_eq!(
            distribute_vertical(&vrects),
            vec![
                Rect::new(0.0, 0.0, 10.0, 10.0),
                Rect::new(0.0, 45.0, 10.0, 10.0),
                Rect::new(0.0, 90.0, 10.0, 10.0),
            ]
        );
        // Fewer than 3 rects: unchanged.
        assert_eq!(distribute_horizontal(&rects[..2]), rects[..2].to_vec());
        assert!(distribute_vertical(&[]).is_empty());
    }

    #[test]
    fn locked_layer_edit_is_refused() {
        let mut layers = LayerSet::new();
        layers.add_layer(Layer::new("bg", "Background")).unwrap();
        let mut locked = Layer::new("fg", "Foreground");
        locked.locked = true;
        layers.add_layer(locked).unwrap();
        layers.assign("tree", "bg").unwrap();
        layers.assign("hero", "fg").unwrap();
        assert!(layers.check_editable("tree").is_ok());
        assert!(
            matches!(layers.check_editable("hero"), Err(ViewportToolsError::LayerLocked(id)) if id == "fg")
        );
        assert!(matches!(
            layers.check_editable("ghost"),
            Err(ViewportToolsError::UnknownObject(_))
        ));
        assert!(matches!(
            layers.assign("x", "nope"),
            Err(ViewportToolsError::UnknownLayer(_))
        ));
        assert!(matches!(
            layers.add_layer(Layer::new("bg", "Again")),
            Err(ViewportToolsError::DuplicateLayer(_))
        ));
    }

    #[test]
    fn hidden_layer_objects_excluded_from_listings() {
        let mut layers = LayerSet::new();
        layers.add_layer(Layer::new("bg", "Background")).unwrap();
        let mut hidden = Layer::new("secret", "Secret Room");
        hidden.hidden = true;
        layers.add_layer(hidden).unwrap();
        layers.assign("tree", "bg").unwrap();
        layers.assign("chest", "secret").unwrap();
        let all = vec!["tree".to_string(), "chest".to_string(), "loose".to_string()];
        let visible = layers.visible_objects(&all);
        assert_eq!(visible, vec![&"tree".to_string(), &"loose".to_string()]);
        assert_eq!(
            layers.objects_in_layer("secret", &all),
            vec![&"chest".to_string()]
        );
        assert_eq!(
            layers.objects_in_layer("bg", &all),
            vec![&"tree".to_string()]
        );
    }

    #[test]
    fn objects_assigned_to_missing_layers_are_not_treated_as_unassigned() {
        let layers: LayerSet =
            serde_json::from_str(r#"{"layers":[],"object_layer":{"orphan":"missing-layer"}}"#)
                .unwrap();
        let all = vec!["orphan".to_string(), "unassigned".to_string()];
        assert_eq!(
            layers.visible_objects(&all),
            vec![&"unassigned".to_string()]
        );
    }

    #[test]
    fn serde_round_trip() {
        let reg = CommandRegistry::with_defaults();
        let json = serde_json::to_string(&reg).unwrap();
        let back: CommandRegistry = serde_json::from_str(&json).unwrap();
        assert_eq!(reg.commands, back.commands);
        let mut layers = LayerSet::new();
        layers.add_layer(Layer::new("bg", "Background")).unwrap();
        layers.assign("tree", "bg").unwrap();
        let back = LayerSet::from_json(&layers.to_json().unwrap()).unwrap();
        assert_eq!(layers.layers, back.layers);
        assert_eq!(layers.object_layer, back.object_layer);
    }
}
