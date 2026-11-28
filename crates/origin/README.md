# origin — open-world item 47

Double-precision world positions + floating-origin rebasing, so
worlds far bigger than float32 precision allows do not jitter.

## The problem (proven by test, not asserted)

A `f32` has ~7 decimal digits; at 100,000 units its spacing is
~0.0078, so a 0.001 detail vanishes entirely
(`100_000.001_f64 as f32 == 100_000.0`). Test
`naive_f32_cast_loses_precision_far_from_origin` proves this, and
`rebased_render_position_keeps_precision_at_100k` proves the same
value round-trips to < 1e-4 once rebased.

## API

| Item | What it is |
|---|---|
| `WorldPos { x, y, z: f64 }` | Simulation truth. Never rounded for rendering. |
| `RenderPos { x, y, z: f32 }` | Renderer input, always relative to the origin. |
| `world_to_render(world, origin)` | Pure function. Subtracts in `f64` *before* the `f32` cast — that ordering is the whole fix. |
| `render_to_world(render, origin)` | Pure inverse. |
| `rebase_origin(origin, new)` | Pure: returns `(new_origin, offset)`; world positions never change. |
| `rebase_render_positions(&mut [RenderPos], offset)` | Shifts cached render positions after a rebase. |
| `OriginManager` | Holds the origin + threshold (default 5,000 units). `update(player) -> Option<offset>`: rebases to the player only past the threshold. `rebase_count` tracks how many rebases happened. |

## Tests (7, `cargo test -p origin`)

- `naive_f32_cast_loses_precision_far_from_origin` — proves the problem exists.
- `rebased_render_position_keeps_precision_at_100k` — proves the rebase fixes it (error < 1e-4; naive cast of the same value loses > 0.001).
- `rebase_threshold_gates_rebasing` — no rebase inside the threshold, rebase beyond it, offset exact.
- `repeated_rebases_keep_positions_consistent` — 12 rebases walking to 120,000 units; far objects round-trip to < 0.01 (f32 spacing at their distance — expected), the object 0.05 from the player round-trips to < 1e-4.
- `rebase_render_positions_shifts_cached_renders`, `negative_far_positions_rebase_correctly`, `world_pos_arithmetic_is_exact_in_f64`.

## UI seam

- `rebase_threshold` is a dropdown (1,000 / 5,000 / 10,000 units).
- Debug overlay may show origin + `rebase_count`.

## Seam / limits

- The renderer must consume `world_to_render` (or `OriginManager::to_render`);
  casting a raw `f64` world coordinate straight to `f32` reintroduces
  the jitter this crate exists to remove. That is a wiring rule for
  the renderer worker, not code in this crate.
- Rebasing helps objects *near the origin/player*; objects 90,000
  units from the origin still round-trip only to f32 spacing at that
  distance. That is inherent to `f32` render positions and is why the
  origin follows the player.
