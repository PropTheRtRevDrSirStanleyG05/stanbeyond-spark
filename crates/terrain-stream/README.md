# terrain-stream — open-world item 48

Tiled procedural terrain, streamed like everything else.

## Model

- `TerrainTile { id, seed, heights, biomes, splat }` — a
  (32+1)² = 1,089-vertex heightmap grid, per-vertex biome, per-vertex
  splat weights `[grass, rock, sand, snow]` (sum to 1.0).
- `TileId { x, z }` **is** `ChunkId { x, z }`: one tile covers exactly
  one 64-unit streaming chunk (`TILE_WORLD_SIZE` == chunk size).
- `Biome` is a dropdown enum: Ocean / Beach / Plains / Forest /
  Hills / Mountains / Snow.

## Generation (pure functions of seed + world position)

- `height_at(wx, wz, seed)` — two octaves of seeded value noise
  (96-unit broad hills + 24-unit detail), mapped to 0–48 world units.
- `moisture_at(wx, wz, seed)` — separate noise stream.
- `biome_for(height, moisture)` — documented rules, tested:

  | height | moisture | biome |
  |--------|----------|-------|
  | < 0.20 | — | Ocean |
  | < 0.26 | — | Beach |
  | < 0.50 | ≥ 0.50 | Forest |
  | < 0.50 | < 0.50 | Plains |
  | < 0.70 | — | Hills |
  | < 0.88 | — | Mountains |
  | else | — | Snow |

- Edge vertices are sampled at world coordinates shared with the
  neighbouring tile, so edges match **exactly** — no seams by
  construction, not by stitching (proven by test, including the
  four-tile corner).

## Streaming integration (seam)

Read-only use of the world-streaming crate's public API — the
world-streaming crate was **not** modified, and no trait change was
needed:

- `TerrainChunkLoader` implements `world_streaming::ChunkLoader`:
  chunk (x, z) serves tile (x, z); payload is the tile's heights as
  little-endian `f32` bytes (`encode_tile_bytes` /
  `decode_tile_bytes`). Terrain covers the whole plane, so this loader
  never returns `NotFound`.
- Tiles load/unload through `StreamingScheduler::update` like any
  other chunk (proven by test).
- If a future tile-shaped loader is ever wanted (e.g. heights +
  splat + biome in one payload), the trait shape already supports it:
  the payload is opaque bytes — only the encoder/decoder here would
  change.

## Tests (8, `cargo test -p terrain-stream`)

- `same_seed_same_heights` (deterministic; different seed differs).
- `neighbouring_tiles_share_edge_heights` — east/west, north/south,
  and the four-tile corner all match exactly.
- `biome_assignment_follows_documented_rules`.
- `splat_weights_sum_to_one`.
- `height_function_is_continuous_and_bounded`.
- `tile_bytes_encode_decode_round_trip`.
- `dominant_biome_matches_majority`.
- `tile_load_unload_through_streaming_scheduler` — radius-1 walk:
  9 tiles load, payloads decode to the generated heights, walking
  5 tiles east unloads the origin tile and loads the tile ahead.

## UI seam

- Biome is a dropdown enum; seed is a number field; tile size is
  fixed (64) so tiles stay aligned with chunks.
- The terrain editor (item 6) sculpts on top of generated tiles; it
  consumes `generate_tile` / `TerrainTile`, it does not regenerate
  noise itself.
