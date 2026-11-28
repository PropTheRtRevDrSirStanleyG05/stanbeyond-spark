# postfx — Post-Processing Stack (launch item 28)

Post-processing as data: effect chains, volumes, and a headless
evaluation function. No GPU work in this crate.

## What it does

- `Effect` — one effect as a dropdown row with slider params:
  `Bloom { threshold, strength }`, `DepthOfField { focus_distance,
  aperture }`, `MotionBlur { strength }`, `Vignette { intensity }`,
  `ColorGrade { preset }` (None / Warm / Cool / Noir / Vivid /
  Sepia). `validate()` checks ranges; evaluation clamps instead of
  erroring, so a hand-edited project file can never produce a NaN.
- `EffectChain` — an ordered `Vec<Effect>`; order is render order.
  `move_effect` / `remove` for the editor, `preset()` for the
  preset dropdown (`none` / `cinematic` / `dreamy` / `action`).
- `PostVolume` — a box `Region` + its own chain + blend `weight`
  (0..1). Applies only when the camera is inside the region.
- `evaluate_frame(chain, volumes, camera_position, stats)` — the
  headless evaluation: returns the ordered `AppliedEffect` list that
  would apply this frame plus an `estimated_brightness` multiplier
  (grade × vignette × bloom). Rules: global chain at weight 1.0 in
  chain order; volume effects blend in at the volume weight;
  same-kind duplicates merge (later params win, weights combine as
  `1 − (1−w1)(1−w2)`); motion blur is dropped when the camera is
  nearly still (< 0.5 m/s); bloom is dropped when the frame is dimmer
  than its threshold; DOF focus distance follows the frame's actual
  focus target.

## Renderer seam (renderer worker — the actual GPU passes)

This crate deliberately contains **no GPU passes**. The renderer
worker owns: bloom (bright-pass + blur + composite), DOF (blur by
depth vs `focus_distance`), motion blur (velocity-based smear),
vignette (screen-space darkening), colour grade (LUT per
`ColorGradePreset` — the preset's `factors()` table here is the
shared brightness/tint reference; the LUT must match it). Per frame
the renderer calls `evaluate_frame` with the live `FrameStats`
(avg luminance, camera speed, focus distance) and executes the
returned list in order, scaling each pass by its `weight`.

## Editor seam (UI worker)

- Effect picker: `Effect::dropdown_options()`; per-effect sliders
  from the variant's documented ranges; chain order via
  drag-and-drop → `move_effect`.
- Chain presets: `EffectChain::preset_names()`.
- Volumes: place a `PostVolume` like any other box region; its
  `weight` is a slider. The editor preview can call
  `evaluate_frame` with a test camera position to show the effective
  list without a GPU.

## Tests

`cargo test -p postfx` — 8 tests: chain ordering preserved,
`move_effect`, volume blend weights (0.5 alone, absent outside the
volume, two overlapping volumes merge to 0.75), motion-blur /
bloom gating, DOF focus follows frame stats, preset + effect serde
round-trips, validation rejects out-of-range params while
evaluation clamps, brightness estimate (Noir + full vignette =
0.6375).

## Known gap

The brightness estimate is an approximation for the profiler /
preview, not a pixel measurement; the real look is whatever the
renderer passes produce. No per-effect GPU parameters beyond the
modelled ones (e.g. bloom blur radius, DOF bokeh shape) exist yet —
add them as `Effect` fields when the renderer needs them.
