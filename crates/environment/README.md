# environment — Water, Sky and Weather (launch item 30)

Procedural sky, ocean, and weather as pure math over plain numbers.
No GPU, no assets, no randomness: the same inputs always give the
same outputs, so the editor preview and the game agree.

## What it does

- **Sky** — `SkyParams { time_of_day_hours, cloud_coverage,
  turbidity }` → `sky_colors()` returns zenith / horizon / sun
  colours + a `daylight` factor. Sun elevation is a sine peaking at
  noon (60°) and troughing at midnight (−60°); colours interpolate
  night → dawn/dusk → day keyframes by elevation, then clouds grey
  the sky toward overcast and haze lifts the horizon.
  `sun_direction()` is a unit vector; `is_daytime()` follows the sun.
- **Ocean** — `OceanParams { wave_height, wave_length, wave_speed,
  plane_size }` → `ocean_height_at(x, z, t)` sums three directional
  sine waves (amplitudes 1.0 / 0.5 / 0.25 of `wave_height`). The
  result is deterministic and bounded: `|h| ≤ wave_height × 1.75`
  (`max_height()`).
- **Weather** — `WeatherKind` dropdown (Clear / Rain / Snow / Fog /
  Storm) + `intensity` slider 0..1. `particle_count(weather,
  area_m2)` scales linearly (rain 4000 / snow 2500 / storm 6000 per
  10,000 m² at full intensity; fog/clear spawn none).
  `fog_density(weather)` is an exponential-fog factor (fog up to
  0.10, storm up to 0.06, rain a little, clear 0).
- `EnvironmentPreset` — named sky+ocean+weather bundles
  ("Sunny Day", "Stormy Night") for the editor's preset dropdown.

## Renderer seam (renderer worker)

Per frame the renderer: calls `sky_colors` with the scene's
`SkyParams` and draws the sky gradient (zenith → horizon) + sun
disc in `sun_color`, positioned by `sun_direction()`; displaces the
ocean mesh by sampling `ocean_height_at` at vertex (x, z) and time
`t` (plane size from `OceanParams::plane_size`); spawns
`particle_count` rain/snow particles over the visible area and sets
exponential fog density from `fog_density`. The sun direction also
feeds the automatic lighting (directional light) — same value, one
source of truth.

## Editor seam (UI worker)

- Sliders: time-of-day (0–24 h), cloud coverage, turbidity, wave
  height/length/speed, weather intensity. Dropdowns: weather kind,
  environment preset.
- A live sky preview can call `sky_colors` directly (no GPU needed
  for the colour swatches); the ocean preview can sample
  `ocean_height_at` on a small grid.

## Tests

`cargo test -p environment` — 6 tests: sky colours change with
time of day (noon bright/blue, midnight dark, sunset horizon
red-dominated, sunrise mirrors sunset, elevations at 6/12/0 h,
`is_daytime`), clouds grey the sky, ocean height deterministic +
bounded over a 50×50 space/time sweep + actually moves + calm sea
is flat, particle counts scale with intensity and area (rain 2000 @
0.5 / 4000 @ 1.0 per 10,000 m², snow < rain < storm, fog/clear 0),
fog density follows kind and intensity, preset + sky serde
round-trips, sun direction is a unit vector.

## Known gaps

- The sky is a gradient model, not a physical scattering
  simulation: no sun disc size, no stars/moon, no cloud shapes
  (cloud coverage only greys the colours — cloud rendering is the
  renderer's job).
- The ocean is a height function only: no normals, foam, or
  buoyancy — the renderer computes normals from neighbouring
  samples; a buoyancy query for physics would sample this same
  function (seam for the physics worker).
- Weather has no wind parameter yet (rain/snow fall straight down
  in this model); add a wind vector to `Weather` when the particle
  system needs slant.
