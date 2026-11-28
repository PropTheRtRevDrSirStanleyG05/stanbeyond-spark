# build-presets — per-platform build presets

Three presets, auto-applied per export target, with an explicit
override path. All serde.

| Preset | Targets | Quality | Lighting tier | Frame gen | Shadows | Textures | FPS |
|---|---|---|---|---|---|---|---|
| Mobile Low | apk | Low | Raster | Off | 512px | 256 MB | 30 |
| Desktop Ultra | exe, deb, appimage | Ultra | Full path tracing* | Auto | 4096px | 4096 MB | 60 |
| Web Balanced | html | Balanced | RT shadows+refl. | Off | 1024px | 512 MB | 30 |

\* Desktop Ultra requests full path tracing; the engine picks the
highest tier the hardware actually supports and falls back to
raster gracefully (see engine-core `LightingTier`).

## API

- `preset_for_target(ExportTarget) -> BuildPreset` — auto-apply.
  exe/deb/appimage → Desktop Ultra, apk → Mobile Low,
  html → Web Balanced. The returned preset's `target` is the
  requested target (a `.deb` gets Desktop Ultra settings with
  `target: deb`).
- `preset_for_target_name(&str)` — same, from a name string;
  unknown names return `PresetError::UnknownTarget` (no macOS
  target exists).
- `apply(target, Option<BuildPreset>)` — an explicit user override
  **always wins** over auto-apply.
- `BuildPreset::all()` / `options()` — dropdown list for the editor.
- `ExportTarget::parse` accepts `exe`, `deb`, `appimage`,
  `apk`, `html` (case-insensitive) plus `windows`, `linux`,
  `android`, `web`, `wasm`, `app-image` aliases.

## Packaging seam (for the packaging worker)

The packaging scripts (`packaging/`, owned by the packaging
worker) **must read the preset before building**: serialise the
resolved `BuildPreset` to `preset.json` next to the export config
and apply `texture_budget_mb` (asset downscale budget),
`shadow_resolution_px`, `target_fps`, `lighting_tier`, and
`frame_gen_mode` to the exported game's config. This crate never
runs a build itself. The lighting-tier / frame-gen enums here are
local copies of the engine-core concepts — keep the variant names
in sync with engine-core (`QualityMode` / `LightingTier` /
`FrameGenMode`); the packaging layer maps them back when it writes
the game config.

## Editor seam

Export panel: target dropdown → `ExportTarget`, preset preview →
`preset_for_target`, override checkboxes → a `BuildPreset` passed
as the override to `apply`.

## Tests (5, all in `src/lib.rs`)

Each export target maps to the right preset (with documented
values pinned); override wins over auto-apply; preset serde
round-trips (target serialises lowercase); unknown target = clean
error (aliases/case accepted); options list all three presets.
