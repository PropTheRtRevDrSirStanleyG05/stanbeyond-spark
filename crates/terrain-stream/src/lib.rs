//! STANBEYOND Spark — terrain-stream crate (open-world item 48).
//!
//! Tiled procedural terrain, streamed like everything else.
//!
//! * A [`TerrainTile`] is a heightmap grid plus per-vertex splat weights
//!   and per-vertex biomes. One tile covers exactly one
//!   [`world_streaming::ChunkId`] (`TILE_WORLD_SIZE` == the streaming
//!   chunk size, 64 world units), so tiles load/unload through the
//!   [`world_streaming::StreamingScheduler`] like any other chunk.
//! * Heights come from a seeded value-noise function
//!   ([`height_at`]) evaluated at *world* coordinates, so neighbouring
//!   tiles sample the same function at the shared edge and agree exactly
//!   — no seams, by construction, not by stitching.
//! * Biomes are assigned per vertex by the documented rules in
//!   [`biome_for`] (height + moisture). The biome set is a dropdown
//!   enum in the editor; the terrain editor (item 6) sculpts on top of
//!   these generated tiles.
//!
//! Streaming integration (read-only use of the world-streaming crate):
//! [`TerrainChunkLoader`] implements `world_streaming::ChunkLoader` and
//! serves one tile's heights as little-endian `f32` bytes per chunk.
//! No tile-shaped loader was needed — the trait's `Vec<u8>` payload
//! carries the heights, and [`decode_tile_bytes`] rebuilds them. The
//! world-streaming crate was NOT modified. See README.md for the seam.
//!
//! All generation is pure functions of (seed, world position): same
//! seed → same heights, on any machine, in any order.

use serde::{Deserialize, Serialize};
use world_streaming::{ChunkId, ChunkLoader, StreamError};

/// World units per tile side. Must equal the streaming chunk size so
/// one tile == one chunk.
pub const TILE_WORLD_SIZE: f64 = 64.0;
/// Cells per tile side; a tile holds (RESOLUTION + 1)^2 vertices so the
/// far edge belongs to both this tile and its neighbour.
pub const RESOLUTION: usize = 32;
/// Vertices per tile side.
pub const VERTICES_PER_SIDE: usize = RESOLUTION + 1;
/// Height range in world units (height 0.0..1.0 maps to 0..HEIGHT_SCALE).
pub const HEIGHT_SCALE: f32 = 48.0;

/// Biome of one terrain vertex. Dropdown enum in the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Biome {
    Ocean,
    Beach,
    Plains,
    Forest,
    Hills,
    Mountains,
    Snow,
}

impl Biome {
    /// All biomes, in dropdown order.
    pub fn all() -> [Biome; 7] {
        [
            Biome::Ocean,
            Biome::Beach,
            Biome::Plains,
            Biome::Forest,
            Biome::Hills,
            Biome::Mountains,
            Biome::Snow,
        ]
    }
}

/// Splat-map layers, in fixed order: index 0 grass, 1 rock, 2 sand,
/// 3 snow. Per-vertex weights sum to 1.0.
pub const SPLAT_LAYERS: [&str; 4] = ["grass", "rock", "sand", "snow"];

/// Identity of one terrain tile. Identical in shape to a chunk id on
/// purpose: tile (x, z) IS chunk (x, z).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TileId {
    pub x: i32,
    pub z: i32,
}

impl TileId {
    pub fn new(x: i32, z: i32) -> Self {
        Self { x, z }
    }

    pub fn chunk_id(&self) -> ChunkId {
        ChunkId::new(self.x, self.z)
    }

    pub fn from_chunk(chunk: ChunkId) -> Self {
        Self::new(chunk.x, chunk.z)
    }

    /// World-space origin (min corner) of this tile.
    pub fn world_origin(&self) -> (f64, f64) {
        (
            self.x as f64 * TILE_WORLD_SIZE,
            self.z as f64 * TILE_WORLD_SIZE,
        )
    }
}

/// One generated terrain tile.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TerrainTile {
    pub id: TileId,
    pub seed: u64,
    /// Heights in world units, row-major (z rows, x columns),
    /// (RESOLUTION + 1)^2 entries.
    pub heights: Vec<f32>,
    /// Per-vertex biome, same layout as `heights`.
    pub biomes: Vec<Biome>,
    /// Per-vertex splat weights [grass, rock, sand, snow], same layout.
    pub splat: Vec<[f32; 4]>,
}

impl TerrainTile {
    pub fn vertex_index(ix: usize, iz: usize) -> usize {
        iz * VERTICES_PER_SIDE + ix
    }

    pub fn height_at_vertex(&self, ix: usize, iz: usize) -> f32 {
        self.heights[Self::vertex_index(ix, iz)]
    }

    pub fn biome_at_vertex(&self, ix: usize, iz: usize) -> Biome {
        self.biomes[Self::vertex_index(ix, iz)]
    }

    /// The most common biome in this tile (used for the region/editor
    /// list and for LOD decisions).
    pub fn dominant_biome(&self) -> Biome {
        let mut counts = [0usize; 7];
        for b in &self.biomes {
            counts[*b as usize] += 1;
        }
        let (idx, _) = counts
            .iter()
            .enumerate()
            .max_by_key(|(_, c)| **c)
            .unwrap_or((0, &0));
        Biome::all()[idx]
    }
}

// ---- Seeded value noise (pure functions) ----

/// Deterministic 64-bit hash of a lattice point + seed (splitmix64
/// style). Same inputs → same output, on every platform.
fn hash_lattice(ix: i64, iz: i64, seed: u64) -> u64 {
    let mut h = seed
        .wrapping_add((ix as u64).wrapping_mul(0x9E3779B97F4A7C15))
        .wrapping_add((iz as u64).wrapping_mul(0xBF58476D1CE4E5B9));
    h ^= h >> 30;
    h = h.wrapping_mul(0xBF58476D1CE4E5B9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94D049BB133111EB);
    h ^= h >> 31;
    h
}

/// Pseudo-random value in [0, 1) at one lattice point.
fn lattice_value(ix: i64, iz: i64, seed: u64) -> f64 {
    // Top 53 bits -> a double in [0, 1).
    (hash_lattice(ix, iz, seed) >> 11) as f64 / (1u64 << 53) as f64
}

fn smoothstep(t: f64) -> f64 {
    t * t * (3.0 - 2.0 * t)
}

/// Value noise at world coordinates, one octave. `cell` is the lattice
/// spacing in world units. Pure function.
pub fn value_noise(wx: f64, wz: f64, cell: f64, seed: u64) -> f64 {
    // A lattice interpolation needs a finite positive cell size and two
    // representable neighboring integer lattice coordinates. Return the
    // neutral lower-bound sample for inputs outside that domain rather
    // than allowing float-to-int saturation followed by integer overflow.
    if !wx.is_finite() || !wz.is_finite() || !cell.is_finite() || cell <= 0.0 {
        return 0.0;
    }
    let gx = wx / cell;
    let gz = wz / cell;
    let x_floor = gx.floor();
    let z_floor = gz.floor();
    if !x_floor.is_finite()
        || !z_floor.is_finite()
        || x_floor < i64::MIN as f64
        || z_floor < i64::MIN as f64
        || x_floor >= i64::MAX as f64
        || z_floor >= i64::MAX as f64
    {
        return 0.0;
    }
    let x0 = x_floor as i64;
    let z0 = z_floor as i64;
    let fx = smoothstep(gx - x_floor);
    let fz = smoothstep(gz - z_floor);
    let v00 = lattice_value(x0, z0, seed);
    let v10 = lattice_value(x0 + 1, z0, seed);
    let v01 = lattice_value(x0, z0 + 1, seed);
    let v11 = lattice_value(x0 + 1, z0 + 1, seed);
    let a = v00 + (v10 - v00) * fx;
    let b = v01 + (v11 - v01) * fx;
    a + (b - a) * fz
}

/// Normalised terrain height in [0, 1] at a world position: two octaves
/// of value noise (broad hills + detail). Pure function, deterministic
/// per seed.
pub fn height_normalized(wx: f64, wz: f64, seed: u64) -> f64 {
    let broad = value_noise(wx, wz, 96.0, seed);
    let detail = value_noise(wx, wz, 24.0, seed ^ 0xA5A5A5A5A5A5A5A5);
    (0.65 * broad + 0.35 * detail).clamp(0.0, 1.0)
}

/// Height in world units at a world position.
pub fn height_at(wx: f64, wz: f64, seed: u64) -> f32 {
    (height_normalized(wx, wz, seed) * HEIGHT_SCALE as f64) as f32
}

/// Normalised moisture in [0, 1] at a world position (drives the
/// Plains/Forest split). Different seed stream from height.
pub fn moisture_at(wx: f64, wz: f64, seed: u64) -> f64 {
    value_noise(wx, wz, 128.0, seed ^ 0x5DEECE66D5DEECE6)
}

/// Biome assignment rules (documented, tested):
///
/// | height h | moisture m | biome |
/// |----------|------------|-------|
/// | h < 0.20 | — | Ocean |
/// | h < 0.26 | — | Beach |
/// | h < 0.50 | m >= 0.50 | Forest |
/// | h < 0.50 | m < 0.50 | Plains |
/// | h < 0.70 | — | Hills |
/// | h < 0.88 | — | Mountains |
/// | else | — | Snow |
pub fn biome_for(height: f64, moisture: f64) -> Biome {
    if height < 0.20 {
        Biome::Ocean
    } else if height < 0.26 {
        Biome::Beach
    } else if height < 0.50 {
        if moisture >= 0.50 {
            Biome::Forest
        } else {
            Biome::Plains
        }
    } else if height < 0.70 {
        Biome::Hills
    } else if height < 0.88 {
        Biome::Mountains
    } else {
        Biome::Snow
    }
}

/// Splat weights [grass, rock, sand, snow] for one vertex, derived from
/// its biome and height. Weights always sum to 1.0.
pub fn splat_for(biome: Biome, height: f64) -> [f32; 4] {
    let w = match biome {
        Biome::Ocean => [0.0, 0.0, 1.0, 0.0],
        Biome::Beach => [0.1, 0.0, 0.9, 0.0],
        Biome::Plains => [0.9, 0.1, 0.0, 0.0],
        Biome::Forest => [1.0, 0.0, 0.0, 0.0],
        Biome::Hills => [0.5, 0.5, 0.0, 0.0],
        Biome::Mountains => [0.1, 0.9, 0.0, 0.0],
        Biome::Snow => [0.0, 0.3, 0.0, 0.7],
    };
    // Steep/high ground gets extra rock regardless of biome.
    let rock_boost = if height > 0.75 { 0.2 } else { 0.0 };
    let mut out = w;
    out[1] = (out[1] + rock_boost as f32).min(1.0);
    let sum: f32 = out.iter().sum();
    out.map(|v| v / sum)
}

/// Generate one tile. Pure function of (id, seed): same seed → same
/// heights, in any order, on any machine. Edge vertices are sampled at
/// world coordinates shared with the neighbouring tile, so edges match
/// exactly (see the `neighbouring_tiles_share_edge_heights` test).
pub fn generate_tile(id: TileId, seed: u64) -> TerrainTile {
    let (ox, oz) = id.world_origin();
    let step = TILE_WORLD_SIZE / RESOLUTION as f64;
    let mut heights = Vec::with_capacity(VERTICES_PER_SIDE * VERTICES_PER_SIDE);
    let mut biomes = Vec::with_capacity(VERTICES_PER_SIDE * VERTICES_PER_SIDE);
    let mut splat = Vec::with_capacity(VERTICES_PER_SIDE * VERTICES_PER_SIDE);
    for iz in 0..VERTICES_PER_SIDE {
        for ix in 0..VERTICES_PER_SIDE {
            let wx = ox + ix as f64 * step;
            let wz = oz + iz as f64 * step;
            let h_norm = height_normalized(wx, wz, seed);
            let m = moisture_at(wx, wz, seed);
            let biome = biome_for(h_norm, m);
            heights.push((h_norm * HEIGHT_SCALE as f64) as f32);
            biomes.push(biome);
            splat.push(splat_for(biome, h_norm));
        }
    }
    TerrainTile {
        id,
        seed,
        heights,
        biomes,
        splat,
    }
}

/// Serialise a tile's heights as little-endian `f32` bytes — the exact
/// payload [`TerrainChunkLoader`] serves per chunk.
pub fn encode_tile_bytes(tile: &TerrainTile) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(tile.heights.len() * 4);
    for h in &tile.heights {
        bytes.extend_from_slice(&h.to_le_bytes());
    }
    bytes
}

/// Rebuild heights from [`encode_tile_bytes`] output. Errors if the
/// length is not a whole number of `f32`s or not one tile's worth.
pub fn decode_tile_bytes(bytes: &[u8]) -> Result<Vec<f32>, String> {
    if bytes.len() % 4 != 0 {
        return Err(format!(
            "tile payload {} bytes is not a multiple of 4",
            bytes.len()
        ));
    }
    if bytes.len() / 4 != VERTICES_PER_SIDE * VERTICES_PER_SIDE {
        return Err(format!(
            "tile payload has {} heights, expected {}",
            bytes.len() / 4,
            VERTICES_PER_SIDE * VERTICES_PER_SIDE
        ));
    }
    let mut heights = Vec::with_capacity(bytes.len() / 4);
    for chunk in bytes.chunks_exact(4) {
        heights.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    Ok(heights)
}

/// A [`ChunkLoader`] that generates terrain tiles on demand: chunk
/// (x, z) serves tile (x, z). Stateless apart from the seed, so any
/// scheduler frame can load any tile.
#[derive(Debug, Clone)]
pub struct TerrainChunkLoader {
    pub seed: u64,
}

impl TerrainChunkLoader {
    pub fn new(seed: u64) -> Self {
        Self { seed }
    }
}

impl ChunkLoader for TerrainChunkLoader {
    fn load(&mut self, id: &ChunkId) -> Result<Vec<u8>, StreamError> {
        // Terrain covers the whole (infinite) plane: every chunk has a
        // tile, so this loader never returns NotFound.
        let tile = generate_tile(TileId::from_chunk(*id), self.seed);
        Ok(encode_tile_bytes(&tile))
    }

    fn name(&self) -> &str {
        "terrain"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use world_streaming::{FrameStats, StreamingScheduler};

    #[test]
    fn same_seed_same_heights() {
        let a = generate_tile(TileId::new(3, -2), 12345);
        let b = generate_tile(TileId::new(3, -2), 12345);
        assert_eq!(a.heights, b.heights);
        assert_eq!(a.biomes, b.biomes);
        assert_eq!(a.splat, b.splat);
        // A different seed gives different terrain (not everywhere
        // identical — the noise streams differ).
        let c = generate_tile(TileId::new(3, -2), 999);
        assert_ne!(a.heights, c.heights);
        // Heights are in range and the grid is the right size.
        assert_eq!(a.heights.len(), VERTICES_PER_SIDE * VERTICES_PER_SIDE);
        assert!(a.heights.iter().all(|h| (0.0..=HEIGHT_SCALE).contains(h)));
    }

    #[test]
    fn neighbouring_tiles_share_edge_heights() {
        let seed = 777;
        let west = generate_tile(TileId::new(0, 0), seed);
        let east = generate_tile(TileId::new(1, 0), seed);
        let north = generate_tile(TileId::new(0, 1), seed);
        // East edge of west == west edge of east, vertex for vertex.
        for iz in 0..VERTICES_PER_SIDE {
            let w = west.height_at_vertex(RESOLUTION, iz);
            let e = east.height_at_vertex(0, iz);
            assert_eq!(w, e, "east/west seam mismatch at row {iz}: {w} vs {e}");
        }
        // North edge of (0,0) == south edge of (0,1).
        for ix in 0..VERTICES_PER_SIDE {
            let s = west.height_at_vertex(ix, RESOLUTION);
            let n = north.height_at_vertex(ix, 0);
            assert_eq!(s, n, "north/south seam mismatch at col {ix}: {s} vs {n}");
        }
        // Corners agree across all four tiles meeting at a point.
        let ne = generate_tile(TileId::new(1, 1), seed);
        let corner = west.height_at_vertex(RESOLUTION, RESOLUTION);
        assert_eq!(corner, east.height_at_vertex(0, RESOLUTION));
        assert_eq!(corner, north.height_at_vertex(RESOLUTION, 0));
        assert_eq!(corner, ne.height_at_vertex(0, 0));
    }

    #[test]
    fn biome_assignment_follows_documented_rules() {
        assert_eq!(biome_for(0.10, 0.9), Biome::Ocean);
        assert_eq!(biome_for(0.19, 0.0), Biome::Ocean);
        assert_eq!(biome_for(0.22, 0.9), Biome::Beach);
        assert_eq!(biome_for(0.30, 0.8), Biome::Forest);
        assert_eq!(biome_for(0.30, 0.2), Biome::Plains);
        assert_eq!(biome_for(0.49, 0.5), Biome::Forest);
        assert_eq!(biome_for(0.60, 0.0), Biome::Hills);
        assert_eq!(biome_for(0.80, 0.0), Biome::Mountains);
        assert_eq!(biome_for(0.90, 0.0), Biome::Snow);
        assert_eq!(biome_for(1.00, 0.0), Biome::Snow);
        // Every biome in the dropdown is reachable from the rules.
        assert_eq!(Biome::all().len(), 7);
    }

    #[test]
    fn splat_weights_sum_to_one() {
        for biome in Biome::all() {
            for height in [0.0, 0.3, 0.6, 0.9] {
                let w = splat_for(biome, height);
                let sum: f32 = w.iter().sum();
                assert!((sum - 1.0).abs() < 1e-6, "{biome:?}@{height}: sum {sum}");
                assert!(w.iter().all(|v| (0.0..=1.0).contains(v)));
            }
        }
    }

    #[test]
    fn height_function_is_continuous_and_bounded() {
        // Neighbouring sample points 1 unit apart differ by a small
        // amount (no noise spikes); the function stays in [0, 1].
        let seed = 42;
        for (wx, wz) in [(0.0, 0.0), (500.0, -300.0), (-1000.0, 1000.0)] {
            let h0 = height_normalized(wx, wz, seed);
            let h1 = height_normalized(wx + 1.0, wz, seed);
            assert!((0.0..=1.0).contains(&h0));
            assert!((h0 - h1).abs() < 0.2, "spike at ({wx},{wz}): {h0} vs {h1}");
        }
        assert!((0.0..=1.0).contains(&moisture_at(10.0, 10.0, seed)));
    }

    #[test]
    fn value_noise_handles_coordinates_outside_lattice_range_without_panicking() {
        assert_eq!(value_noise(f64::MAX, 0.0, 1.0, 0), 0.0);
        assert_eq!(value_noise(0.0, f64::MAX, 1.0, 0), 0.0);
        assert_eq!(value_noise(0.0, 0.0, 0.0, 0), 0.0);
        assert_eq!(value_noise(f64::NAN, 0.0, 1.0, 0), 0.0);
        assert!(height_normalized(f64::MAX, 0.0, 0).is_finite());
    }

    #[test]
    fn tile_bytes_encode_decode_round_trip() {
        let tile = generate_tile(TileId::new(-3, 5), 2024);
        let bytes = encode_tile_bytes(&tile);
        assert_eq!(bytes.len(), VERTICES_PER_SIDE * VERTICES_PER_SIDE * 4);
        let back = decode_tile_bytes(&bytes).unwrap();
        assert_eq!(back, tile.heights);
        assert!(decode_tile_bytes(&bytes[..bytes.len() - 4]).is_err());
        assert!(decode_tile_bytes(&[0u8; 6]).is_err());
    }

    #[test]
    fn dominant_biome_matches_majority() {
        let tile = generate_tile(TileId::new(0, 0), 1);
        let dom = tile.dominant_biome();
        let count_dom = tile.biomes.iter().filter(|b| **b == dom).count();
        for biome in Biome::all() {
            let count = tile.biomes.iter().filter(|b| **b == biome).count();
            assert!(
                count_dom >= count,
                "{dom:?} ({count_dom}) is not the majority over {biome:?} ({count})"
            );
        }
    }

    /// Tiles load/unload through the world-streaming scheduler, exactly
    /// like any other chunk: walk east and the tiles ahead appear with
    /// correct (seamless, decodable) heights while tiles behind drop.
    #[test]
    fn tile_load_unload_through_streaming_scheduler() {
        let seed = 31337;
        let mut sched = StreamingScheduler::new(TILE_WORLD_SIZE, 1, 2, Duration::from_millis(100));
        let mut loader = TerrainChunkLoader::new(seed);
        // Radius 1 => 3x3 = 9 tiles around the player.
        let stats: FrameStats = sched.update((0.0, 0.0), &mut loader);
        assert_eq!(stats.loaded, 9);
        assert_eq!(sched.loaded_count(), 9);
        // A loaded tile's payload decodes to the generated heights.
        let payload = sched.payload(&ChunkId::new(0, 0)).unwrap().to_vec();
        let heights = decode_tile_bytes(&payload).unwrap();
        assert_eq!(heights, generate_tile(TileId::new(0, 0), seed).heights);
        // Walk 5 tiles east: the origin tile must unload, the tile
        // ahead of the player must load with correct heights.
        sched.update((320.0, 0.0), &mut loader);
        assert!(
            !sched.is_loaded(&ChunkId::new(0, 0)),
            "tile behind must unload"
        );
        assert!(sched.is_loaded(&ChunkId::new(6, 0)), "tile ahead must load");
        let ahead = sched.payload(&ChunkId::new(6, 0)).unwrap().to_vec();
        assert_eq!(
            decode_tile_bytes(&ahead).unwrap(),
            generate_tile(TileId::new(6, 0), seed).heights
        );
        assert!(!sched.loading_screen_requested);
    }
}
