# lod — Auto-LOD + Occlusion Culling (launch item 29)

LOD selection, frustum culling, and occluder culling as pure
functions over plain data. No GPU work in this crate.

## What it does

- `LodModel` — per-model LOD levels (`min_distance` + `mesh_ref` +
  `triangle_count`). `select(distance)` returns the last level whose
  threshold is ≤ the distance; levels are auto-sorted and level 0
  (at 0 m) is auto-filled. `LodPreset` (Standard 15/40 m, Aggressive
  8/20/50 m, Gentle 60 m, Off) gives the editor dropdown values.
- `frustum_from_camera(position, forward, up, fov_y, aspect, near,
  far)` — six inward-facing planes. `sphere_in_frustum` /
  `aabb_in_frustum` return visible/hidden per object (a sphere or
  box straddling a plane counts as visible — never wrongly culled).
- `is_occluded(camera, object_center, object_radius, occluder)` —
  angular-disc test: the object is culled only when its whole
  angular disc (as seen from the camera) lies inside the occluder
  sphere's angular disc and the occluder is nearer. A partially
  visible object is always kept.
- `is_visible(...)` — the combined per-object decision: in frustum
  AND not fully occluded by any occluder.

## Renderer seam (renderer worker)

Per frame, per object: compute the camera distance → `select` the
LOD level and draw that `mesh_ref`; compute the object's bounding
sphere/box → `is_visible` with the frame's frustum and the scene's
occluder list, and skip drawing when false. Occluders come from the
renderer/scene: large static objects (buildings, hills) registered
as `Occluder { center, radius }` bounding spheres — this crate only
tests against them, it does not pick them. The profiler can use
`triangles_at(distance)` for per-object draw-cost estimates.

## Editor seam (UI worker)

- Per-model LOD: a dropdown for `LodPreset` plus an editable level
  table (distance threshold + mesh ref). The preset fills the table;
  the user can then tweak rows.
- Occluders: a checkbox on large static objects ("Occluder") — the
  scene stores the flag; the renderer builds the `Occluder` list
  from flagged objects' bounding spheres.

## Tests

`cargo test -p lod` — 8 tests: LOD switches at exactly 15/40 m,
level sorting + auto level-0, preset thresholds, frustum keeps
in-front / hides behind / off-side / above / beyond far / before
near / keeps a straddling sphere, AABB test agrees with the sphere
test (including a straddling box), occluder hides a fully-behind
object and keeps a partially-visible one (edge case at 30.06° vs
30° angular radius) plus front/side objects, combined `is_visible`,
serde round-trips.

## Known gaps

- Occlusion is bounding-sphere based: a long thin wall is
  approximated by one sphere, which can over- or under-cover it.
  Exact occlusion (depth-buffer / Hi-Z) is the renderer's job.
- LOD is distance-only: no screen-size (projected-area) metric and
  no hysteresis, so an object hovering on a threshold can flicker
  between levels — the renderer should add a small hysteresis band
  when it wires this in.
- No automatic LOD mesh generation: the simplified `mesh_ref`s must
  exist (authored or imported); this crate only selects between them.
