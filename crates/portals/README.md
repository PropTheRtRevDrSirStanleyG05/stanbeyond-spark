# portals — Seamless Interiors via Portals (Open-world item 54)

Walk through a door into a building with no loading screen. Model +
pure traversal functions only — no UI, no renderer, no loading screen
ever requested by this crate.

## Model (all `serde`, JSON)

- `Cell { id, name }` — a scene region. The exterior is one cell;
  each building interior is its own cell; cells stream independently.
- `Portal { id, from_cell, to_cell, position, yaw_deg, half_width,
  height, link_id }` — one side of a doorway. The portal plane passes
  through `position` with normal `(sin yaw, 0, cos yaw)`; the opening
  is `half_width` to each side and `height` tall. `crossed(prev, new)`
  is true when the movement segment crosses the plane inside the
  opening.
- `PortalPair { a, b }` — a doorway: two linked portals, validated so
  each one's `link_id` names the other (unlinked pairs are a clean
  `PortalError`).
- `Player { cell, position, yaw_deg, loading_screen_requested }` —
  `loading_screen_requested` is **never set by this crate**; traversal
  is streaming, never a load.
- `Crossing { portal_id, from_cell, to_cell }` — what happened, if anything.

## Traversal (pure function)

```rust
let (player, crossing) = traverse(&player, &prev_pos, &new_pos, &pairs);
```

If the player crossed exactly one portal plane (from the cell that
portal leaves), the active cell switches and the transform is rebased
onto the linked portal: the player's offset from the crossed portal,
rotated by the yaw difference between the two sides, is added to the
linked portal's position, and the yaw is shifted by the same
difference. At most one crossing per call (a huge step crossing two
planes resolves the first match; the caller re-checks next step).
Walking back through the same doorway returns to the exterior cell
with the inverse rebase.

## Streaming integration (trait + scheduler implementation)

The interior cell's chunks load through the world-streaming scheduler
ahead of the crossing. The contract is the `ChunkPrefetcher` trait:

```rust
pub trait ChunkPrefetcher {
    fn prefetch_cell(&mut self, cell_id: &str);
}
```

`plan_prefetch(portal) -> PrefetchPlan { cell_id, portal_id, reason }`
is pure data; `prefetch_nearby(player, pairs, prefetch_dist_m,
prefetcher)` warms the destination cell of every portal within range
of the player. Prefetching must never block on a load and must never
request a loading screen — the scheduler dedupes repeat calls.

The crate ships a real implementation,
`StreamingChunkPrefetcher`, which drives the world-streaming
`StreamingScheduler`'s public API (`request_chunks_for` under the
`"portals"` owner). The game registers which chunks each cell covers
(`register_cell` / `register_cell_around`); `prefetch_cell` then
requests those chunks **plus their neighbours** (a Chebyshev ring of
`neighbour_radius` chunks, 1 by default) around each cell chunk, so
walking through the door lands in loaded ground on both sides.
Requests stay wanted until released
(`release_chunks_for("portals", …)`). A cell id with no registration
prefetches nothing — a bare id cannot be mapped to chunks.

**Seam for the world-streaming worker:** nothing further is needed
on the portal side — call `prefetch_nearby` once per frame / on
player movement with a `StreamingChunkPrefetcher`. Games with their
own streamer can implement `ChunkPrefetcher` instead.

## Editor-UI seam (for the shell/editor worker)

| UI element | Crate API |
|---|---|
| Doorway placement | `PortalPair` — two portals, one per side; place each in its cell |
| Cell picker (interior/exterior) | `Cell { id, name }`; portal `from_cell` / `to_cell` are cell ids |
| Doorway size | `half_width` / `height` on each `Portal` |
| Per-frame update | call `traverse` with prev/new player positions; on `Some(Crossing)` switch the active cell + call `prefetch_nearby` for nearby doors |
| Loading-screen indicator | must stay off — assert `!player.loading_screen_requested` after traversal |

## What is NOT here (honest gaps)

- No streaming scheduler — `ChunkPrefetcher` is a trait only until
  the world-streaming crate lands (see above).
- No collision / door-opening animation — a portal is a plane test;
  the physics crate owns whether the player can reach the doorway,
  and the editor owns door visuals/state (open/closed/locked is not
  modelled here — a locked door simply has no portal pair, or the
  runtime skips `traverse` for it).
- No nested interiors (a room inside a room) beyond what pairs of
  cells already express — each doorway is one pair; chains work by
  successive crossings.

## Tests

`cargo test -p portals` — 8 tests: crossing the portal plane switches
cells exactly once (a repeat call with the same step does not re-cross);
the player transform maps to the right interior position (offset
rotated 180° by the yaw difference, yaw shifted the same); walking
back returns to the exterior with the inverse rebase; no loading
screen is requested during traversal (flag stays false on crossing,
return, and non-crossing steps); no crossing when walking past the
doorway outside its half-width or parallel to the plane; prefetch
warms the interior cell within range and nothing out of range (via a
recording `ChunkPrefetcher`); unlinked / bad portals are clean errors;
serde round-trip for `PortalPair` + `Player`.
