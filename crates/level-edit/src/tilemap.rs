//! Tilemap model (2D) + paint/fill/erase operations as pure functions.
//!
//! Editor seam: the tilemap panel binds a layer list to
//! [`Tilemap::layers`], a tileset dropdown to [`Tilemap::tilesets`], and
//! the paint/fill/erase tools to the methods on [`Tilemap`]. Per-cell
//! collision flags live on each [`TileLayer`] and are set from the
//! tileset's solid-tile list when painting (or overridden explicitly).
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
}

/// One tileset referenced by a tilemap: an image + which tile ids are solid.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tileset {
    /// Id used by the editor dropdown and stored in the project JSON.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Asset path of the tileset image (e.g. `assets/tiles/grass.png`).
    pub image_path: String,
    /// Tile ids in this tileset that block movement (solid).
    pub solid_tiles: Vec<u32>,
}

impl Tileset {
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

impl TileLayer {
    fn new(name: &str, width: usize, height: usize) -> Self {
        let n = width * height;
        Self { name: name.to_string(), visible: true, tiles: vec![-1; n], collision: vec![false; n] }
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
    /// Create a tilemap with a single empty "Ground" layer.
    pub fn new(width: usize, height: usize, tile_size_px: u32) -> Self {
        Self {
            width,
            height,
            tile_size_px,
            tilesets: Vec::new(),
            layers: vec![TileLayer::new("Ground", width, height)],
        }
    }

    pub fn add_layer(&mut self, name: &str) {
        self.layers.push(TileLayer::new(name, self.width, self.height));
    }

    pub fn add_tileset(&mut self, tileset: Tileset) {
        self.tilesets.push(tileset);
    }

    fn check(&self, x: usize, y: usize, layer: usize) -> Result<(), LevelError> {
        if x >= self.width || y >= self.height {
            return Err(LevelError::OutOfBounds(x, y, self.width, self.height));
        }
        if layer >= self.layers.len() {
            return Err(LevelError::NoSuchLayer(layer, self.layers.len()));
        }
        Ok(())
    }

    /// True when any tileset lists `tile_id` as solid.
    pub fn is_solid(&self, tile_id: u32) -> bool {
        self.tilesets.iter().any(|ts| ts.is_solid(tile_id))
    }

    /// Paint one cell. Collision is taken from the tilesets when they
    /// know the tile id, otherwise left as-is (false for a fresh cell).
    pub fn paint(&mut self, x: usize, y: usize, layer: usize, tile_id: u32) -> Result<(), LevelError> {
        self.check(x, y, layer)?;
        let solid = self.tilesets.iter().any(|ts| ts.is_solid(tile_id));
        let i = self.layers[layer].idx(x, y, self.width);
        self.layers[layer].tiles[i] = tile_id as i32;
        self.layers[layer].collision[i] = solid;
        Ok(())
    }

    /// Paint one cell with an explicit collision flag (manual override).
    pub fn paint_with_collision(&mut self, x: usize, y: usize, layer: usize, tile_id: u32, solid: bool) -> Result<(), LevelError> {
        self.check(x, y, layer)?;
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
    pub fn set_collision(&mut self, x: usize, y: usize, layer: usize, solid: bool) -> Result<(), LevelError> {
        self.check(x, y, layer)?;
        let i = self.layers[layer].idx(x, y, self.width);
        self.layers[layer].collision[i] = solid;
        Ok(())
    }

    /// Fill a rectangle (inclusive bounds, clipped to the map) with a tile.
    pub fn fill_rect(&mut self, x0: usize, y0: usize, x1: usize, y1: usize, layer: usize, tile_id: u32) -> Result<(), LevelError> {
        if layer >= self.layers.len() {
            return Err(LevelError::NoSuchLayer(layer, self.layers.len()));
        }
        let (xa, xb) = (x0.min(x1), x1.max(x0));
        let (ya, yb) = (y0.min(y1), y1.max(y0));
        let solid = self.tilesets.iter().any(|ts| ts.is_solid(tile_id));
        for y in ya..=yb.min(self.height - 1) {
            for x in xa..=xb.min(self.width - 1) {
                let i = self.layers[layer].idx(x, y, self.width);
                self.layers[layer].tiles[i] = tile_id as i32;
                self.layers[layer].collision[i] = solid;
            }
        }
        Ok(())
    }

    /// Flood-fill from (x, y): replaces the contiguous region of cells
    /// holding the same tile id as the start cell with `tile_id`.
    /// 4-connected, iterative (no recursion depth risk).
    pub fn flood_fill(&mut self, x: usize, y: usize, layer: usize, tile_id: u32) -> Result<usize, LevelError> {
        self.check(x, y, layer)?;
        let start = self.layers[layer].idx(x, y, self.width);
        let target = self.layers[layer].tiles[start];
        if target == tile_id as i32 {
            return Ok(0);
        }
        let solid = self.tilesets.iter().any(|ts| ts.is_solid(tile_id));
        let mut filled = 0usize;
        let mut stack = vec![(x, y)];
        let mut seen = vec![false; self.width * self.height];
        while let Some((cx, cy)) = stack.pop() {
            if cx >= self.width || cy >= self.height {
                continue;
            }
            let i = cy * self.width + cx;
            if seen[i] || self.layers[layer].tiles[i] != target {
                continue;
            }
            seen[i] = true;
            self.layers[layer].tiles[i] = tile_id as i32;
            self.layers[layer].collision[i] = solid;
            filled += 1;
            if cx > 0 {
                stack.push((cx - 1, cy));
            }
            if cy > 0 {
                stack.push((cx, cy - 1));
            }
            stack.push((cx + 1, cy));
            stack.push((cx, cy + 1));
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
        let n = self.width * self.height;
        self.layers[layer].tiles = vec![-1; n];
        self.layers[layer].collision = vec![false; n];
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map() -> Tilemap {
        let mut m = Tilemap::new(8, 6, 32);
        m.add_tileset(Tileset {
            id: "ground".to_string(),
            name: "Ground".to_string(),
            image_path: "assets/tiles/ground.png".to_string(),
            solid_tiles: vec![1, 2],
        });
        m
    }

    #[test]
    fn paint_updates_grid_and_collision_from_tileset() {
        let mut m = map();
        m.paint(2, 3, 0, 1).unwrap();
        assert_eq!(m.cell(2, 3, 0).unwrap(), (1, true), "tile 1 is solid in the tileset");
        m.paint(3, 3, 0, 5).unwrap();
        assert_eq!(m.cell(3, 3, 0).unwrap(), (5, false), "tile 5 is not solid anywhere");
        assert_eq!(m.cell(0, 0, 0).unwrap(), (-1, false), "untouched cell stays empty");
    }

    #[test]
    fn paint_with_collision_overrides_tileset() {
        let mut m = map();
        m.paint_with_collision(1, 1, 0, 1, false).unwrap();
        assert_eq!(m.cell(1, 1, 0).unwrap(), (1, false), "manual override wins over the tileset");
        m.set_collision(1, 1, 0, true).unwrap();
        assert_eq!(m.cell(1, 1, 0).unwrap(), (1, true));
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
        assert_eq!(m.cell(7, 5, 0).unwrap(), (2, true), "clipped corner still painted");
        assert_eq!(m.cell(5, 4, 0).unwrap(), (-1, false), "outside the rect stays empty");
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
        assert_eq!(m.cell(6, 4, 0).unwrap(), (1, true), "isolated tile untouched");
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
        assert_eq!(m.paint(8, 0, 0, 1), Err(LevelError::OutOfBounds(8, 0, 8, 6)));
        assert_eq!(m.paint(0, 0, 5, 1), Err(LevelError::NoSuchLayer(5, 1)));
        assert_eq!(m.erase(0, 6, 0), Err(LevelError::OutOfBounds(0, 6, 8, 6)));
    }

    #[test]
    fn tilemap_serde_round_trip() {
        let mut m = map();
        m.add_layer("Decor");
        m.paint(1, 1, 0, 1).unwrap();
        m.paint(2, 2, 1, 5).unwrap();
        let json = serde_json::to_string(&m).unwrap();
        let back: Tilemap = serde_json::from_str(&json).unwrap();
        assert_eq!(m, back);
        assert_eq!(back.layers.len(), 2);
        assert_eq!(back.cell(1, 1, 0).unwrap(), (1, true));
    }
}
