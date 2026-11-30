# level-edit — Tilemap + Terrain Editors (item 6)

Pure data models + deterministic pure-function operations for the 2D
tilemap editor and the 3D heightmap terrain editor. No renderer, no
physics dependency. All models are serde JSON for the project file.

## What is real

- **Tilemap** (`tilemap.rs`): `Tilemap { width, height, tile_size_px,
  tilesets, layers }`; `Tileset::tile_ids` lists known IDs, including
  non-solid ones, and `solid_tiles` lists the solid subset. Tile IDs are
  global: when IDs repeat across tilesets, any solid declaration wins.
  Older JSON
  without `tile_ids` remains readable (solid IDs are still known).
  `TileLayer` holds a row-major tile grid (`-1` = empty) plus a parallel
  per-cell collision grid. Known non-solid IDs clear collision; unknown
  IDs preserve the cell's current flag. Operations: `paint`,
  `paint_with_collision` (manual override), `erase`, `set_collision`,
  `fill_rect` (clipped),
  `flood_fill` (4-connected, iterative, returns cells filled),
  `clear_layer`. Out-of-bounds / bad-layer are `LevelError`, not panics.
- **Heightmap** (`terrain.rs`): `Heightmap { width, height,
  cell_size_m, heights }` + `Brush { op, center_x, center_z, radius,
  strength, falloff, target_height }`. Ops: `Raise`, `Lower`, `Smooth`
  (3×3 neighbourhood average, read from a pre-stroke snapshot),
  `Flatten` (blend toward `target_height`). Deterministic: same brush
  on identical maps gives identical heights (pinned by test); no RNG.
  If dimensions overflow or backing storage cannot be reserved, `new`
  retains the requested dimensions and returns an empty `heights` vector.
- **Export**: `Heightmap::to_heightfield_descriptor(origin)` and the
  inverse `Heightmap::from_heightfield_descriptor` round-trip exactly
  (pinned by test), including through serde JSON.

## Physics seam — READ THIS

The physics crate (v0.1) builds `ColliderKind::Heightfield` as a
**cuboid approximation**, because no height samples existed anywhere
(`MeshInfo` / `GameObject` carry none). This crate is the missing
input: `HeightfieldDescriptor { rows, cols, heights (row-major),
scale: [x_extent, y_scale, z_extent], origin }` is field-for-field
what a real `SharedShape::heightfield(nrows, ncols, heights, scale)`
needs. Consuming it is a **physics-crate follow-up** (not edited here
— the physics crate is owned by another worker): the physics worker
should add a `from_heightfield_descriptor` constructor that builds
the real Rapier heightfield and wires it into the auto-collider path
for terrain objects. Until then, terrain colliders remain the cuboid
approximation — do not claim otherwise in the editor UI.

## Editor-UI seam (what the panels bind to)

| Panel control | Type in this crate |
|---|---|
| Tilemap size / tile size fields | `Tilemap::{width, height, tile_size_px}` |
| Tileset dropdown | `Tilemap::tilesets: Vec<Tileset>` (`Tileset::{id, name, image_path, tile_ids, solid_tiles}`) |
| Layer list / visibility checkbox | `Tilemap::layers: Vec<TileLayer>` (`TileLayer::{name, visible}`) |
| Paint tool | `Tilemap::paint(x, y, layer, tile_id)` — collision auto-set from tileset |
| Collision-override checkbox | `Tilemap::paint_with_collision(...)` / `set_collision(x, y, layer, solid)` |
| Erase tool | `Tilemap::erase(x, y, layer)` |
| Fill tool | `Tilemap::fill_rect(...)` / `flood_fill(x, y, layer, tile_id) -> Result<usize>` |
| Terrain brush op dropdown | `BrushOp::{Raise, Lower, Smooth, Flatten}` |
| Brush radius / strength sliders | `Brush::{radius, strength}`; falloff dropdown `BrushFalloff::{Constant, Linear, Smooth}` |
| Flatten target field | `Brush::target_height` |
| Apply stroke | `Heightmap::apply_brush(&brush)` |
| Terrain → physics export | `Heightmap::to_heightfield_descriptor(origin) -> HeightfieldDescriptor` |

## Tests

`cargo test -p level-edit` — 21 tests (tilemap 14, terrain 7), all
headless and deterministic.
