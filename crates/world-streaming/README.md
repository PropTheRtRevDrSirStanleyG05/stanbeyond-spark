# world-streaming — open-world item 46

World split into 64-unit square chunks, streamed in the background
inside a per-frame time budget. Binding principle: **ONE loading
screen at boot, never again** — this scheduler never requests one
(`loading_screen_requested` is always `false`).

## API

| Item | What it is |
|---|---|
| `ChunkId { x, z }` | Chunk identity; `from_world(wx, wz, size)` uses floor division (negative coords land in the correct chunk). |
| `ChunkState` | `Unloaded / Loading / Loaded / Unloading`. |
| `ChunkLoader` trait | `load(&mut self, id) -> Result<Vec<u8>, StreamError>`. The async-loading interface: loading is deferred across frames under the budget (frame-sliced, synchronous per chunk — no threads, so it is testable headlessly; a future threaded loader keeps the same trait and holds chunks in `Loading`). |
| `InMemoryChunkLoader` | Pre-registered bytes, for tests / procedural worlds. |
| `FilesystemChunkLoader` | One file per chunk: `chunk_{x}_{z}.bin` under a root dir; `write_chunk` stages data. |
| `StreamingScheduler` | `update(player_world, loader) -> FrameStats`. Unloads far chunks, loads near chunks nearest-first, stops starting new loads once the budget is spent. `request_chunks` / `release_chunks` pin chunks (used by regions). |
| `FrameStats` | `loaded / unloaded / deferred / failed / elapsed / budget / budget_exceeded_by_single_load` (a single load can overrun the budget — it cannot be interrupted mid-call; the scheduler stops *starting* new work instead). |

Defaults: chunk 64 units, load radius 2, unload radius 3 (must be ≥
load radius, enforced by panic, or chunks thrash on a boundary),
budget 2 ms.

## Tests (10, `cargo test -p world-streaming`)

- `streaming_walk_across_chunk_boundary` (**required test**): walks
  0→640 units in 16-unit steps, one update per step; step 0 is the
  cold-start boot load (25 chunks), after that at most one new column
  (≤ 6 chunks) loads per frame, no frame defers with the fast
  loader, no frame takes > 250 ms, the player chunk is always loaded,
  chunks ahead load, chunks behind unload, `loading_screen_requested`
  stays false throughout, final loaded set is centred on chunk (10, 0).
  (Strict wall-clock 16 ms cannot be asserted on this shared 1.5-CPU
  VM — other tenants deschedule the thread for ~60 ms; the strict
  budget proof is the SlowLoader call-count test below.)
- `budget_enforcement_slow_loader_defers_work`: 10 ms loads vs a
  5 ms budget → exactly 1 load starts, the rest defer, a later
  generous-budget frame drains them (25/25 loaded).
- `priority_ordering_near_chunks_load_before_far`: with a budget
  admitting one load, the player's own chunk loads, the far corner
  waits.
- `chunk_id_from_world_uses_floor_division`, `chunk_id_bounds_and_distances`,
  `desired_chunks_are_nearest_first` (25 chunks, non-decreasing
  distance), `failed_loads_stay_unloaded_and_retry`,
  `filesystem_loader_round_trip`, `unload_radius_must_be_at_least_load_radius`,
  `requested_chunks_survive_walking_away`.

## UI seam (editor panels, wired by another worker)

- Radii + budget are dropdowns (radius 1–4 chunks; budget 1/2/4/8 ms).
- Debug overlay reads `loaded_chunks()` / `state(id)` / `total_loaded`.
- There is deliberately no loading-screen UI in this crate.

## Seam / limits

- Loading is frame-sliced, not threaded. A threaded loader is a
  follow-up; it needs no trait change, only a loader that returns
  "not ready yet" while a background load is in flight.
- Payloads are opaque bytes; the scheduler does not know what a chunk
  contains (terrain, objects, …) — that is the loader's job.
