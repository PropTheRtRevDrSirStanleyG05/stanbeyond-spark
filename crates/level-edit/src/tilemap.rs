//! Tilemap model (2D) + paint/fill/erase operations as pure functions.
//!
//! Editor seam: the tilemap panel binds a layer list to
//! [`Tilemap::layers`], a tileset dropdown to [`Tilemap::tilesets`], and
//! the paint/fill/erase tools to the methods on [`Tilemap`]. Per-cell
//! collision flags live on each [`TileLayer`] and are set from known
//! tileset IDs when painting (or overridden explicitly). Unknown IDs keep
//! the existing collision flag; known non-solid IDs clear it.
//! All data is serde JSON for the project file.

use serde::{Deserialize, Serialize};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum LevelError {
    #[error("coordinates ({0}, {1}) are outside the {2}x{3} map")]
    OutOfBounds(usize, usize, usize, usize),
    #[error("layer index {0} does not exist (map has {1} layers)")]
    NoSuchLayer(usize, usize),
    #[error("tileset '{0}' does not exist")]
    NoSuchTileset(String),
    #[error("tile id {0} exceeds the supported maximum {1}")]
    TileIdTooLarge(u32, u32),
    #[error("tilemap dimensions {0}x{1} overflow the supported cell count")]
    InvalidDimensions(usize, usize),
    #[error("unable to allocate tilemap backing storage")]
    AllocationFailed,
    #[error("layer {0} backing arrays do not match map dimensions")]
    MalformedLayer(usize),
}

/// One tileset referenced by a tilemap: an image, known tile IDs and solid IDs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tileset {
    /// Id used by the editor dropdown and stored in the project JSON.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Asset path of the tileset image (e.g. `assets/tiles/grass.png`).
    pub image_path: String,
    /// Tile ids provided by this tileset, including non-solid tiles.
    /// Solid ids are implicitly known for compatibility with older data.
    #[serde(default)]
    pub tile_ids: Vec<u32>,
    /// Tile ids in this tileset that block movement (solid).
    pub solid_tiles: Vec<u32>,
}

impl Tileset {
    /// True when this tileset contains `tile_id` (solid or non-solid).
    pub fn knows_tile(&self, tile_id: u32) -> bool {
        self.tile_ids.contains(&tile_id) || self.is_solid(tile_id)
    }

    /// True when `tile_id` is listed as solid in this tileset.
    pub fn is_solid(&self, tile_id: u32) -> bool {
        self.solid_tiles.contains(&tile_id)
    }
}

/// One layer of a tilemap: a grid of tile ids + a parallel grid of
/// per-cell collision flags.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TileLayer {
    pub name: String,
    pub visible: bool,
    /// Row-major tile ids; `-1` = empty cell. Length = width * height.
    pub tiles: Vec<i32>,
    /// Row-major collision flags, same layout as `tiles`.
    pub collision: Vec<bool>,
}

fn checked_cell_count(width: usize, height: usize) -> Result<usize, LevelError> {
    width
        .checked_mul(height)
        .ok_or(LevelError::InvalidDimensions(width, height))
}

fn filled_vec<T: Clone>(len: usize, value: T) -> Result<Vec<T>, LevelError> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(len)
        .map_err(|_| LevelError::AllocationFailed)?;
    values.resize(len, value);
    Ok(values)
}

impl TileLayer {
    fn new(name: &str, width: usize, height: usize) -> Result<Self, LevelError> {
        let n = checked_cell_count(width, height)?;
        Ok(Self {
            name: name.to_string(),
            visible: true,
            tiles: filled_vec(n, -1)?,
            collision: filled_vec(n, false)?,
        })
    }

    fn idx(&self, x: usize, y: usize, width: usize) -> usize {
        y * width + x
    }
}

/// A 2D tilemap: grid size, tilesets, and layers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tilemap {
    pub width: usize,
    pub height: usize,
    /// Pixel size of one tile (square tiles).
    pub tile_size_px: u32,
    pub tilesets: Vec<Tileset>,
    pub layers: Vec<TileLayer>,
}

impl Tilemap {
    fn check_tile_id(tile_id: u32) -> Result<(), LevelError> {
        if tile_id > i32::MAX as u32 {
            Err(LevelError::TileIdTooLarge(tile_id, i32::MAX as u32))
        } else {
            Ok(())
        }
    }

    /// Create a tilemap with a single empty "Ground" layer.
    pub fn new(width: usize, height: usize, tile_size_px: u32) -> Result<Self, LevelError> {
        let ground = TileLayer::new("Ground", width, height)?;
        let mut layers = Vec::new();
        layers
            .try_reserve_exact(1)
            .map_err(|_| LevelError::AllocationFailed)?;
        layers.push(ground);
        Ok(Self {
            width,
            height,
            tile_size_px,
            tilesets: Vec::new(),
            layers,
        })
    }

    pub fn add_layer(&mut self, name: &str) -> Result<(), LevelError> {
        let layer = TileLayer::new(name, self.width, self.height)?;
        self.layers
            .try_reserve(1)
            .map_err(|_| LevelError::AllocationFailed)?;
        self.layers.push(layer);
        Ok(())
    }

    pub fn add_tileset(&mut self, tileset: Tileset) {
        self.tilesets.push(tileset);
    }

    /// Resolve collision from all tilesets. `None` means no tileset knows
    /// the id, in which case painting preserves the cell's current flag.
    fn collision_for_tile(&self, tile_id: u32) -> Option<bool> {
        let known = self.tilesets.iter().any(|ts| ts.knows_tile(tile_id));
        known.then(|| self.is_solid(tile_id))
    }

    fn check(&self, x: usize, y: usize, layer: usize) -> Result<(), LevelError> {
        if x >= self.width || y >= self.height {
            return Err(LevelError::OutOfBounds(x, y, self.width, self.height));
        }
        if layer >= self.layers.len() {
            return Err(LevelError::NoSuchLayer(layer, self.layers.len()));
        }
        let expected = checked_cell_count(self.width, self.height)?;
        let data = &self.layers[layer];
        if expected != data.tiles.len() || expected != data.collision.len() {
            return Err(LevelError::MalformedLayer(layer));
        }
        Ok(())
    }

    /// True when any tileset lists `tile_id` as solid. Tile IDs are treated
    /// globally; duplicate IDs across tilesets therefore use union semantics.
    pub fn is_solid(&self, tile_id: u32) -> bool {
        self.tilesets.iter().any(|ts| ts.is_solid(tile_id))
    }

    /// Paint one cell. Collision is taken from the tilesets when they
    /// know the tile id, otherwise left as-is (false for a fresh cell).
    pub fn paint(
        &mut self,
        x: usize,
        y: usize,
        layer: usize,
        tile_id: u32,
    ) -> Result<(), LevelError> {
        self.check(x, y, layer)?;
        Self::check_tile_id(tile_id)?;
        let i = self.layers[layer].idx(x, y, self.width);
        let collision = self.collision_for_tile(tile_id);
        self.layers[layer].tiles[i] = tile_id as i32;
        if let Some(solid) = collision {
            self.layers[layer].collision[i] = solid;
        }
        Ok(())
    }

    /// Paint one cell with an explicit collision flag (manual override).
    pub fn paint_with_collision(
        &mut self,
        x: usize,
        y: usize,
        layer: usize,
        tile_id: u32,
        solid: bool,
    ) -> Result<(), LevelError> {
        self.check(x, y, layer)?;
        Self::check_tile_id(tile_id)?;
        let i = self.layers[layer].idx(x, y, self.width);
        self.layers[layer].tiles[i] = tile_id as i32;
        self.layers[layer].collision[i] = solid;
        Ok(())
    }

    /// Erase one cell (tile -> empty, collision -> false).
    pub fn erase(&mut self, x: usize, y: usize, layer: usize) -> Result<(), LevelError> {
        self.check(x, y, layer)?;
        let i = self.layers[layer].idx(x, y, self.width);
        self.layers[layer].tiles[i] = -1;
        self.layers[layer].collision[i] = false;
        Ok(())
    }

    /// Set only the collision flag of one cell (tile id untouched).
    pub fn set_collision(
        &mut self,
        x: usize,
        y: usize,
        layer: usize,
        solid: bool,
    ) -> Result<(), LevelError> {
        self.check(x, y, layer)?;
        let i = self.layers[layer].idx(x, y, self.width);
        self.layers[layer].collision[i] = solid;
        Ok(())
    }

    /// Fill a rectangle (inclusive bounds, clipped to the map) with a tile.
    pub fn fill_rect(
        &mut self,
        x0: usize,
        y0: usize,
        x1: usize,
        y1: usize,
        layer: usize,
        tile_id: u32,
    ) -> Result<(), LevelError> {
        if layer >= self.layers.len() {
            return Err(LevelError::NoSuchLayer(layer, self.layers.len()));
        }
        let expected = checked_cell_count(self.width, self.height)?;
        let data = &self.layers[layer];
        if expected != data.tiles.len() || expected != data.collision.len() {
            return Err(LevelError::MalformedLayer(layer));
        }
        if self.width == 0 || self.height == 0 {
            return Ok(());
        }
        Self::check_tile_id(tile_id)?;
        let (xa, xb) = (x0.min(x1), x1.max(x0));
        let (ya, yb) = (y0.min(y1), y1.max(y0));
        let collision = self.collision_for_tile(tile_id);
        for y in ya..=yb.min(self.height - 1) {
            for x in xa..=xb.min(self.width - 1) {
                let i = self.layers[layer].idx(x, y, self.width);
                self.layers[layer].tiles[i] = tile_id as i32;
                if let Some(solid) = collision {
                    self.layers[layer].collision[i] = solid;
                }
            }
        }
        Ok(())
    }

    /// Flood-fill from (x, y): replaces the contiguous region of cells
    /// holding the same tile id as the start cell with `tile_id`.
    /// 4-connected, iterative (no recursion depth risk).
    pub fn flood_fill(
        &mut self,
        x: usize,
        y: usize,
        layer: usize,
        tile_id: u32,
    ) -> Result<usize, LevelError> {
        self.check(x, y, layer)?;
        Self::check_tile_id(tile_id)?;
        let start = self.layers[layer].idx(x, y, self.width);
        let target = self.layers[layer].tiles[start];
        if target == tile_id as i32 {
            return Ok(0);
        }
        let collision = self.collision_for_tile(tile_id);
        let cell_count = checked_cell_count(self.width, self.height)?;
        let mut seen = filled_vec(cell_count, false)?;
        let mut stack = Vec::new();
        stack
            .try_reserve(1)
            .map_err(|_| LevelError::AllocationFailed)?;
        stack.push(start);
        seen[start] = true;
        let mut fill_indices = Vec::new();
        let tiles = &self.layers[layer].tiles;

        while let Some(i) = stack.pop() {
            if tiles[i] != target {
                continue;
            }
            fill_indices
                .try_reserve(1)
                .map_err(|_| LevelError::AllocationFailed)?;
            fill_indices.push(i);
            let cx = i % self.width;
            let cy = i / self.width;

            if cx > 0 {
                enqueue_matching_tile(i - 1, target, tiles, &mut seen, &mut stack)?;
            }
            if cy > 0 {
                enqueue_matching_tile(i - self.width, target, tiles, &mut seen, &mut stack)?;
            }
            if cx + 1 < self.width {
                enqueue_matching_tile(i + 1, target, tiles, &mut seen, &mut stack)?;
            }
            if cy + 1 < self.height {
                enqueue_matching_tile(i + self.width, target, tiles, &mut seen, &mut stack)?;
            }
        }
        let filled = fill_indices.len();
        let layer = &mut self.layers[layer];
        for i in fill_indices {
            layer.tiles[i] = tile_id as i32;
            if let Some(solid) = collision {
                layer.collision[i] = solid;
            }
        }
        Ok(filled)
    }

    /// Read one cell: `(tile_id, collision)` (`tile_id == -1` = empty).
    pub fn cell(&self, x: usize, y: usize, layer: usize) -> Result<(i32, bool), LevelError> {
        self.check(x, y, layer)?;
        let i = self.layers[layer].idx(x, y, self.width);
        Ok((self.layers[layer].tiles[i], self.layers[layer].collision[i]))
    }

    /// Clear a whole layer (all cells empty, no collision).
    pub fn clear_layer(&mut self, layer: usize) -> Result<(), LevelError> {
        if layer >= self.layers.len() {
            return Err(LevelError::NoSuchLayer(layer, self.layers.len()));
        }
        let expected = checked_cell_count(self.width, self.height)?;
        let data = &mut self.layers[layer];
        if data.tiles.len() != expected || data.collision.len() != expected {
            return Err(LevelError::MalformedLayer(layer));
        }
        data.tiles.fill(-1);
        data.collision.fill(false);
        Ok(())
    }
}

fn enqueue_matching_tile(
    index: usize,
    target: i32,
    tiles: &[i32],
    seen: &mut [bool],
    stack: &mut Vec<usize>,
) -> Result<(), LevelError> {
    if !seen[index] && tiles[index] == target {
        stack
            .try_reserve(1)
            .map_err(|_| LevelError::AllocationFailed)?;
        seen[index] = true;
        stack.push(index);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map() -> Tilemap {
        let mut m = Tilemap::new(8, 6, 32).unwrap();
        m.add_tileset(Tileset {
            id: "ground".to_string(),
            name: "Ground".to_string(),
            image_path: "assets/tiles/ground.png".to_string(),
            tile_ids: vec![1, 2, 4, 5, 9],
            solid_tiles: vec![1, 2],
        });
        m
    }

    #[test]
    fn paint_updates_grid_and_collision_from_tileset() {
        let mut m = map();
        m.paint(2, 3, 0, 1).unwrap();
        assert_eq!(
            m.cell(2, 3, 0).unwrap(),
            (1, true),
            "tile 1 is solid in the tileset"
        );
        m.paint(3, 3, 0, 5).unwrap();
        assert_eq!(
            m.cell(3, 3, 0).unwrap(),
            (5, false),
            "tile 5 is not solid anywhere"
        );
        assert_eq!(
            m.cell(0, 0, 0).unwrap(),
            (-1, false),
            "untouched cell stays empty"
        );
    }

    #[test]
    fn paint_with_collision_overrides_tileset() {
        let mut m = map();
        m.paint_with_collision(1, 1, 0, 1, false).unwrap();
        assert_eq!(
            m.cell(1, 1, 0).unwrap(),
            (1, false),
            "manual override wins over the tileset"
        );
        m.set_collision(1, 1, 0, true).unwrap();
        assert_eq!(m.cell(1, 1, 0).unwrap(), (1, true));
    }

    #[test]
    fn known_non_solid_tiles_clear_collision_override_for_all_paint_modes() {
        let mut m = map();
        m.paint_with_collision(0, 0, 0, 1, true).unwrap();
        m.paint(0, 0, 0, 4).unwrap();
        assert_eq!(m.cell(0, 0, 0).unwrap(), (4, false));

        m.paint_with_collision(1, 0, 0, 1, true).unwrap();
        m.fill_rect(1, 0, 1, 0, 0, 5).unwrap();
        assert_eq!(m.cell(1, 0, 0).unwrap(), (5, false));

        m.paint_with_collision(2, 0, 0, 1, true).unwrap();
        assert_eq!(m.flood_fill(2, 0, 0, 9).unwrap(), 1);
        assert_eq!(m.cell(2, 0, 0).unwrap(), (9, false));
    }

    #[test]
    fn unknown_tiles_preserve_collision_override_for_all_paint_modes() {
        let mut m = map();
        m.paint_with_collision(0, 0, 0, 1, true).unwrap();
        m.paint(0, 0, 0, 44).unwrap();
        assert_eq!(m.cell(0, 0, 0).unwrap(), (44, true));

        m.paint_with_collision(1, 0, 0, 1, true).unwrap();
        m.fill_rect(1, 0, 1, 0, 0, 44).unwrap();
        assert_eq!(m.cell(1, 0, 0).unwrap(), (44, true));

        m.paint_with_collision(2, 0, 0, 1, true).unwrap();
        assert_eq!(m.flood_fill(2, 0, 0, 44).unwrap(), 1);
        assert_eq!(m.cell(2, 0, 0).unwrap(), (44, true));
    }

    #[test]
    fn erase_clears_tile_and_collision() {
        let mut m = map();
        m.paint(0, 0, 0, 1).unwrap();
        m.erase(0, 0, 0).unwrap();
        assert_eq!(m.cell(0, 0, 0).unwrap(), (-1, false));
    }

    #[test]
    fn fill_rect_paints_and_clips_to_map() {
        let mut m = map();
        m.fill_rect(6, 4, 20, 20, 0, 2).unwrap();
        assert_eq!(
            m.cell(7, 5, 0).unwrap(),
            (2, true),
            "clipped corner still painted"
        );
        assert_eq!(
            m.cell(5, 4, 0).unwrap(),
            (-1, false),
            "outside the rect stays empty"
        );
        assert_eq!(m.cell(6, 4, 0).unwrap(), (2, true));
    }

    #[test]
    fn flood_fill_replaces_connected_region_only() {
        let mut m = map();
        // A 3x2 block of tile 1, plus an isolated tile 1 elsewhere.
        m.fill_rect(1, 1, 3, 2, 0, 1).unwrap();
        m.paint(6, 4, 0, 1).unwrap();
        let filled = m.flood_fill(2, 1, 0, 9).unwrap();
        assert_eq!(filled, 6, "only the 3x2 block is connected");
        assert_eq!(m.cell(2, 1, 0).unwrap(), (9, false));
        assert_eq!(
            m.cell(6, 4, 0).unwrap(),
            (1, true),
            "isolated tile untouched"
        );
    }

    #[test]
    fn flood_fill_noop_when_same_tile() {
        let mut m = map();
        m.paint(0, 0, 0, 1).unwrap();
        assert_eq!(m.flood_fill(0, 0, 0, 1).unwrap(), 0);
    }

    #[test]
    fn out_of_bounds_and_bad_layer_are_errors() {
        let mut m = map();
        assert_eq!(
            m.paint(8, 0, 0, 1),
            Err(LevelError::OutOfBounds(8, 0, 8, 6))
        );
        assert_eq!(m.paint(0, 0, 5, 1), Err(LevelError::NoSuchLayer(5, 1)));
        assert_eq!(m.erase(0, 6, 0), Err(LevelError::OutOfBounds(0, 6, 8, 6)));
    }

    #[test]
    fn tilemap_serde_round_trip() {
        let mut m = map();
        m.add_layer("Decor").unwrap();
        m.paint(1, 1, 0, 1).unwrap();
        m.paint(2, 2, 1, 5).unwrap();
        let json = serde_json::to_string(&m).unwrap();
        let back: Tilemap = serde_json::from_str(&json).unwrap();
        assert_eq!(m, back);
        assert_eq!(back.layers.len(), 2);
        assert_eq!(back.cell(1, 1, 0).unwrap(), (1, true));
    }

    #[test]
    fn legacy_tileset_json_defaults_tile_ids_and_solid_ids_remain_known() {
        let m = map();
        let mut value = serde_json::to_value(&m).unwrap();
        value["tilesets"][0]
            .as_object_mut()
            .unwrap()
            .remove("tile_ids");
        let mut legacy: Tilemap = serde_json::from_value(value).unwrap();
        assert!(legacy.tilesets[0].knows_tile(1));
        assert!(!legacy.tilesets[0].knows_tile(5));
        legacy.paint_with_collision(0, 0, 0, 1, false).unwrap();
        legacy.paint(0, 0, 0, 1).unwrap();
        assert_eq!(legacy.cell(0, 0, 0).unwrap(), (1, true));
        legacy.paint(0, 0, 0, 44).unwrap();
        assert_eq!(legacy.cell(0, 0, 0).unwrap(), (44, true));
    }

    #[test]
    fn duplicate_tile_ids_use_global_solid_union_semantics() {
        let mut m = map();
        m.add_tileset(Tileset {
            id: "decor".to_string(),
            name: "Decor".to_string(),
            image_path: "assets/tiles/decor.png".to_string(),
            tile_ids: vec![4],
            solid_tiles: vec![4],
        });
        m.paint_with_collision(0, 0, 0, 1, false).unwrap();
        m.paint(0, 0, 0, 4).unwrap();
        assert_eq!(m.cell(0, 0, 0).unwrap(), (4, true));
    }

    #[test]
    fn rejects_oversized_tile_ids_without_mutation_and_preserves_unknown_collision() {
        let mut m = map();
        m.paint_with_collision(0, 0, 0, 1, true).unwrap();
        m.paint(0, 0, 0, 44).unwrap();
        assert_eq!(m.cell(0, 0, 0).unwrap(), (44, true));
        let too_large = i32::MAX as u32 + 1;
        assert!(m.paint(0, 0, 0, too_large).is_err());
        assert!(m.paint_with_collision(0, 0, 0, too_large, false).is_err());
        assert!(m.fill_rect(0, 0, 1, 1, 0, too_large).is_err());
        assert!(m.flood_fill(0, 0, 0, too_large).is_err());
        assert_eq!(m.cell(0, 0, 0).unwrap(), (44, true));
    }

    #[test]
    fn empty_fill_rect_validates_layer_then_is_noop() {
        let mut m = Tilemap::new(0, 0, 16).unwrap();
        assert_eq!(
            m.fill_rect(0, 0, 1, 1, 2, 0),
            Err(LevelError::NoSuchLayer(2, 1))
        );
        assert_eq!(m.fill_rect(0, 0, 1, 1, 0, 0), Ok(()));
    }

    #[test]
    fn malformed_deserialized_layer_arrays_return_errors_instead_of_panicking() {
        let json = r#"{"width":2,"height":2,"tile_size_px":16,"tilesets":[],"layers":[{"name":"Ground","visible":true,"tiles":[-1],"collision":[] }]}"#;
        let mut malformed: Tilemap = serde_json::from_str(json).unwrap();
        assert_eq!(malformed.cell(0, 0, 0), Err(LevelError::MalformedLayer(0)));
        assert_eq!(
            malformed.paint(0, 0, 0, 1),
            Err(LevelError::MalformedLayer(0))
        );
        assert_eq!(malformed.erase(0, 0, 0), Err(LevelError::MalformedLayer(0)));
        assert_eq!(
            malformed.flood_fill(0, 0, 0, 1),
            Err(LevelError::MalformedLayer(0))
        );
    }

    #[test]
    fn oversized_dimensions_return_errors_without_panicking() {
        assert_eq!(
            Tilemap::new(usize::MAX, 2, 16),
            Err(LevelError::InvalidDimensions(usize::MAX, 2))
        );
        assert_eq!(
            Tilemap::new(usize::MAX, 1, 16),
            Err(LevelError::AllocationFailed)
        );

        let mut malformed = Tilemap {
            width: usize::MAX,
            height: 2,
            tile_size_px: 16,
            tilesets: Vec::new(),
            layers: vec![TileLayer {
                name: "Ground".to_string(),
                visible: true,
                tiles: Vec::new(),
                collision: Vec::new(),
            }],
        };
        assert_eq!(
            malformed.add_layer("Overflow"),
            Err(LevelError::InvalidDimensions(usize::MAX, 2))
        );
        assert_eq!(
            malformed.clear_layer(0),
            Err(LevelError::InvalidDimensions(usize::MAX, 2))
        );
        assert_eq!(
            malformed.paint(0, 0, 0, 1),
            Err(LevelError::InvalidDimensions(usize::MAX, 2))
        );
    }
}
