# foliage — instanced foliage / grass / vegetation with wind (open-world item 50)

Dense forests that cost almost nothing, because the GPU draws them
instanced: one draw call per vegetation type instead of one per
plant. Pure functions over plain data; no GPU work in this crate.

## What is here

- **`VegetationType` + `scatter`** — per-type instance lists.
  `scatter(veg, config, height_at)` generates positions from a
  seeded PRNG (splitmix64, reimplemented here — no RNG dependency)
  over terrain data supplied by the caller as a height function
  `&dyn Fn(f32, f32) -> f32`. Candidates are rejected outside the
  type's height band or above its `max_slope` (slope from a 1 m
  central difference of the same height function). Same seed +
  same terrain + same config -> same instance list, bit for bit.
  Each `Instance` carries position (y = terrain height), scale,
  Y-rotation, and a stable `sway_phase`.
- **`Wind` + `sway_offset`** — wind direction / strength / gust
  strength / gust frequency as params. `sway_offset(wind,
  instance, time_secs)` is a pure function of position + time:
  a steady lean plus a travelling gust wave, so gusts roll across
  the forest instead of hitting every tree at once. Bounded:
  `|offset| <= wind.max_sway()` always (proven by test, swept
  over many times and instances). Calm wind returns exactly zero.
- **`estimate_draw_calls` / `estimate_draw_calls_per_type`** —
  instance count -> `DrawCostEstimate`: draw calls without
  instancing (one per instance) vs with (one per type, split when
  a type exceeds `instances_per_draw`), plus the reduction factor.
  The headline number, proven by test: 10,000 trees in 4 types at
  1024 instances/draw = 10,000 calls without instancing, 12 with
  (reduction > 800x).

## Seam — renderer / terrain / editor workers (your jobs next)

- **Renderer:** build one instance buffer per `VegetationType`
  from `scatter` output (position / scale / rotation / phase as
  per-instance attributes) and issue one instanced draw per type.
  Per frame, evaluate `sway_offset` on the CPU for near instances
  or — cheaper — pass `Wind` as uniforms + `sway_phase` as an
  attribute and evaluate the same formula in the vertex shader
  (the formula is documented in `sway_offset`; keep the CPU and
  GPU versions in sync, or the editor preview and the game will
  disagree). The `load_cost` / budget pattern is not needed here:
  instance buffers are built once per region load, not per frame.
- **Terrain / world-streaming worker:** you own the heightfield.
  Pass your height sampler as `height_at` when scattering a
  region, and re-scatter (same seed) when the terrain under a
  region is edited — determinism makes the forest stable across
  edits everywhere except the edited ground. Slope rejection
  means a sculpted cliff correctly loses its trees.
- **Editor worker:** a vegetation panel (dropdown to pick the
  type, number fields for target count / scale range / height
  band / max slope, seed field, wind direction + strength +
  gust sliders) editing serialized `VegetationType` / `Wind`
  (serde JSON — round-trip tested). The profiler worker can
  display `DrawCostEstimate` next to the measured draw calls.
- Relationship to `lod` (item 29) and `hlod` (item 49): foliage
  instances are not individual LOD models — the cheap path is
  instancing itself. If the renderer wants distance falloff, the
  natural split is per-type LOD bands (near = full mesh, far =
  billboard grass cards), each still one instanced draw; that
  banding is renderer-side, this crate only supplies the lists.

## Honest limits

- Sway is a horizontal offset only (no per-vertex bending, no
  branch-level motion): good for grass / bushes / distant trees,
  not a substitute for skeletal tree animation up close.
- Scatter is uniform-random in the rectangle: no clustering,
  no exclusion around paths / buildings, no density maps.
  Those are a density-mask input to `scatter` (a follow-up, not
  a silent assumption) — until then, place forests in rectangles
  that avoid the things trees should not grow through.
- The draw-cost estimate counts draw calls, not GPU time:
  12 calls of 10,000 instances still vertex-shade 10,000
  instances. The "costs almost nothing" claim is about call
  count; the profiler measures the time side.

## Tests (10, all passing)

Same seed -> same scatter; different seed -> different scatter
(same shape); scatter follows terrain height + slope (height-band
and cliff rejections give empty lists); bad configs rejected;
wind sway bounded + deterministic + leans with the wind + calm
is zero; gust wave decorrelates distant neighbours; wind param
validation; instancing estimator (10,000 -> 12 calls, 500 -> 1,
empty -> 0, per-type empty types draw nothing); serde round-trips;
RNG stream stability.
