# hlod — HLOD + impostors (open-world item 49)

Whole towns/cities collapse into cheap distant versions, swapped
seamlessly as the camera approaches. Pure data + pure functions;
no GPU work in this crate.

## What is here

- **`HlodModel`** — the HLOD ladder for one region (a town, a city
  district, a landmark cluster): levels `Full -> SimplifiedMesh ->
  Impostor`, each with a `min_distance` threshold stored as data,
  plus a per-region `hysteresis` margin. `HlodModel::new` validates
  (first level at 0, strictly increasing thresholds, Full /
  SimplifiedMesh need a mesh ref, Impostor needs a texture ref);
  `HlodModel::three_level` builds the classic three-rung ladder.
  `level_at(distance)` is the plain threshold lookup.
- **`generate_impostor`** — given bounding volumes (one sphere per
  building / district) + a camera direction, produce an
  `ImpostorDescriptor`: billboard width/height (projected extents,
  radius-padded), centre (radius-weighted centroid), orientation
  (facing the camera), view direction, texture ref, optional atlas
  cell. Headless and deterministic: same inputs -> identical
  descriptor. No pixels are produced here.
- **`select_level` / `HlodSwapper`** — camera distance -> active
  level, with hysteresis: switching to a cheaper level needs
  `threshold + hysteresis`, switching back needs
  `threshold - hysteresis`, so a camera hovering at a boundary
  never flip-flops. `select_level` is a pure function;
  `HlodSwapper` keeps the per-region current level across frames.

## Seam — renderer worker (your job next)

- Per frame, per HLOD region: call `swapper.update_for_camera(camera_pos)`
  (or `select_level` if you keep the state yourself) and draw the
  active level: `Full` / `SimplifiedMesh` = bind `level.mesh_ref`;
  `Impostor` = draw a camera-facing quad sized
  `descriptor.billboard_width x billboard_height` at
  `descriptor.center`, textured with `descriptor.texture_ref`.
- Impostor textures are **not** rendered by this crate. Either bake
  them offline (render each region from N fixed directions into an
  atlas; store the ref + `atlas_cell` in the level) or render them
  on demand and cache by `(region_id, view_direction)` — the
  descriptor is view-locked, so re-generate when the view direction
  moves past your angular threshold (suggested: 15°).
- The editor worker owns the UI seam: an HLOD panel (dropdowns for
  level kinds, number fields for `min_distance` / `hysteresis`,
  mesh/texture pickers per level) that edits a serialized
  `HlodModel` (serde JSON — round-trip tested). Region ids must
  match the world-streaming region ids.
- Relationship to `lod` (item 29): `lod` selects detail per *model*
  and does frustum/occlusion culling; `hlod` collapses a whole
  *region* of models into one simplified mesh / one billboard. A
  region at Full detail still goes through `lod` per model; at
  Simplified/Impostor it bypasses it (one draw instead of N).

## Honest limits

- Impostor generation is geometric only (bounding spheres): it
  sizes and orients the billboard, it does not render the texture,
  pick the atlas layout, or decide the view-direction quantization.
- Hysteresis is a single margin per region, applied at every
  boundary; per-boundary margins are not modelled.
- Cross-fade / dithered transition: `transition()` / `HlodSwapper::transition()`
  return a `LevelTransition { from, to, blend }` — `blend` ramps 0 -> 1
  across the hysteresis band around a boundary ([T - h, T + h]) and is
  0 outside it, 1 where the discrete switch lands. The renderer draws
  `from` with weight `1 - blend` and `to` with weight `blend` (alpha
  fade, or dithered by `blend` for opaque geometry). The discrete
  switch itself is unchanged: it still lands at the hysteresis edge.

## Tests (11, all passing)

`level_switches_at_the_right_distances`, hysteresis at both
boundaries (approach then retreat slightly -> level stays),
`select_level` purity, impostor determinism + view-direction
sensitivity + single-volume exact size, bad-input rejection,
ladder validation, serde round-trips, camera-position tracking,
triangle counts falling with distance.
