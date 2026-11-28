# renderer — STANBEYOND Spark (v0.1)

Headless wgpu renderer: renders an `engine_core::Scene` to offscreen
RGBA pixels. No window, no surface — `Renderer::new()` works in a
headless VM and in CI.

## API

```rust
use renderer::Renderer;
use engine_core::example_scene;

let renderer = Renderer::new()?;                       // headless wgpu init
let pixels: Vec<u8> = renderer.render_to_image(&example_scene(), 640, 360)?;
// pixels: row-major RGBA8, top row first, 4 bytes per pixel.
let info = renderer.adapter_info();                    // name / backend / type
```

## What is real in v0.1

- **Headless wgpu init** (`wgpu 30`): `Renderer::new()` tries
  adapter strategies in the order from `preferred_backend_order()`
  (see below): Vulkan, Vulkan fallback, DirectX 12, DX12 fallback,
  any-backend fallback, GLES. On this VM
  `mesa-vulkan-drivers` (lavapipe) is installed, so the Vulkan
  path wins: the adapter reports as
  `llvmpipe (LLVM 20.1.2, 256 bits) (Vulkan, Cpu)`. Without the
  Vulkan ICD the DX12 path wins on Windows, else the GLES path
  (Mesa llvmpipe via surfaceless EGL). On a machine with a real GPU
  the Vulkan / DX12 backend is used instead.

### Backend preference — Vulkan first (2026-11-27)

Stanley's binding choice: **Vulkan is the preferred wgpu renderer
backend wherever it is available, including on Windows; DirectX 12
is only a fallback**, and hardware with neither falls back
gracefully to GLES. The order lives in one place,
`preferred_backend_order()` in `src/lib.rs` (a `pub fn` returning
the `&'static [(&str, Backends, bool)]` list), and `Renderer::new`
reads that same list — app wiring can reuse/log it instead of
duplicating it. Tests pin the exact sequence (Vulkan entries before
any DX12 entry, DX12 before GL) and assert the Vulkan adapter is
selected on this VM.
- **2D sprites** (`Sprite2d`, `Text`): coloured quads in the XY
  plane at the object's position/rotation/scale.
- **3D objects** (`Model3d`, `Box3d`): coloured cubes with per-face
  shading + normals, at the object's position/rotation/scale.
- **Automatic lighting** (see `src/lighting.rs`): every visible
  `Light` object is uploaded to the shader (up to 8) and evaluated
  per fragment against the object's material. Dispatch is
  **light type × material kind** through the same
  `engine_core::DispatchRegistry` as physics — all 15 pairs
  (5 light types × 3 material kinds) resolve to a shading path,
  and all 60 triples (5 × 3 × 4 tiers) resolve through
  `lighting_dispatch_key_for_tier`.
  - Directional / point / spot: Lambert diffuse + Blinn-Phong
    specular modulated by metallic/roughness (simplified PBR —
    NOT full Cook-Torrance).
  - Point/spot: distance falloff inside `range`; spot also
    respects its cone `angle_deg`.
  - Ambient: directionless wash. Hemisphere: sky/ground mix by
    surface normal.
  - Unlit ignores lights; Emissive glows from `emissive_strength`.
  - Light direction comes from the light object's rotation
    (local -Y axis; zero rotation = straight down).
  - A scene with no lights gets one default directional light so
    the frame is not black.
- **Shadow maps (tier 1, REAL).** The first visible directional
  light with shadows on casts a real 1024×1024 depth-only shadow
  map (`Depth32Float`, orthographic light camera ±12, near 0.1,
  far 40); the main pass samples it with `textureSampleCompare`
  (bias 0.005). Tested: a frame with shadows on differs from
  shadows off by >200 bytes and is darker behind the occluder.
  Point/spot lights do NOT cast shadows in v0.1.
- **Depth-tested** rendering (24-bit depth buffer), fixed
  perspective camera (eye `(0, 3.5, 9)`, 55° FOV). Scene cameras
  are a later phase.
- **Pixel readback**: texture → staging buffer → mapped RGBA8
  bytes, with 256-byte row alignment handled.
- **UI overlay rects**: `render_to_image_with_overlay(scene, w, h,
  &[UiRect])` draws solid-colour screen-space rects on top of the
  frame (no depth test, drawn in order). The Android wgpu UI uses
  this for panel backgrounds, tab bars and control swatches — the
  scene is wgpu-rendered, the chrome is wgpu-drawn rects on the
  same texture.

### Lighting tiers — per-tier, per-platform status

`Scene.lighting_quality` (Auto default) resolves via
`engine_core::tier_for_quality(mode, rt_supported)`; the adapter's
RT support comes from its wgpu features
(`EXPERIMENTAL_RAY_TRACING_PIPELINES` / `EXPERIMENTAL_RAY_QUERY`).

| Tier | What it is | Desktop Vulkan/DX12 | Android / HTML |
|---|---|---|---|
| 1 RasterPbr | Raster PBR + shadow maps | **Real in v0.1** | **Real in v0.1** (raster fallback) |
| 2 RayTracedShadowsReflections | RT shadows + reflections | Scaffolded — dispatch + detection only; raster fallback draws the frame | Raster fallback |
| 3 RayTracedGlobalIllumination | RT global illumination | Scaffolded — same as tier 2 | Raster fallback |
| 4 FullPathTracing | Full path tracing | Scaffolded — same as tier 2 | Raster fallback |

**Hardware finding (this VM, 2026-11-27):** lavapipe DOES expose
`Features::EXPERIMENTAL_RAY_TRACING_PIPELINES`, so `rt_supported()`
is TRUE here and Auto resolves to tier 2 — but the renderer still
draws the tier-1 raster path in v0.1 (no RT pipeline exists yet).
The tier is a dispatch/routing decision; the raster fallback draws
the frame. No tier is claimed to ray-trace until it is actually
run on RT-capable hardware. Forced modes fall back gracefully to
raster when the hardware cannot do RT — never an error.

### Frame generation — per-vendor, per-platform status

`Scene.frame_gen` (Auto default) resolves via
`engine_core::frame_gen_for_mode(mode, caps)`; capabilities are
detected renderer-side (`src/frame_gen.rs`: `vendor_from_id` maps
PCI ids 0x1002 AMD / 0x10DE NVIDIA / 0x8086 Intel, with a name
fallback; `detect_capabilities` reads the adapter).

| Vendor | Path | v0.1 status |
|---|---|---|
| AMD | FSR Frame Generation (FSR 3, GPUOpen open source, cross-vendor) | Detection + resolution real; **no frames generated** — SDK not integrated |
| NVIDIA | DLSS Frame Generation (DLSS 3, NVIDIA SDK, RTX only) | Detection + documented status only; **no frames generated** — SDK not integrated, not tested on NVIDIA hardware |
| Intel / other | FSR where supported, else off | Same as above (off in v0.1) |
| Android / HTML | — | Off / FSR where supported (off in v0.1) |

Auto prefers DLSS on NVIDIA RTX, else FSR where supported, else
off (`None` = render normally, never an error). Forced DLSS/FSR
without support returns `None` — never faked. Licences: **FSR is
GPUOpen open source (MIT)**; **DLSS is under NVIDIA's proprietary
SDK terms** (the DLSS SDK is required for DLSS and is not bundled
in v0.1).

### Uniform layout note (a bug that was caught, not reintroduced)

WGSL `vec3` is **12 bytes, not 16**. The Rust `LightUniform`
(80 bytes) must pack `range` at offset 60, `angle_cos` at 64 and
`shadows` at 68 — an earlier version had a spurious pad after
`direction` that shifted those three fields 4 bytes late, so the
shader read `shadows == 0` while the CPU buffer held 1 and the
shadow map silently did nothing. The fix removed the pad, and
the test `light_uniform_field_offsets_match_wgsl` pins every
field offset (kind 0, intensity 4, colour 16, position 32,
direction 48, range 60, angle_cos 64, shadows 68).

## What is placeholder in v0.1 (honest list)

- **No textures**: sprites are coloured quads. The colour is a
  deterministic hash of the object name × the material's
  `base_colour`. Real PNG texture loading from the `asset` path
  is a later phase.
- **No glTF meshes**: 3D models are cubes with the correct
  transform, not their mesh. Full glTF mesh rendering is a later
  phase.
- **No ray tracing**: tiers 2–4 are scaffolded (dispatch +
  detection); only tier 1 renders.
- **No frame generation**: FSR/DLSS detection + resolution only;
  no SDK integration, no generated frames.
- **Simplified PBR**: Lambert + Blinn-Phong, not Cook-Torrance.
- **Fixed camera**: scene `Camera` objects are not used yet;
  `Light` objects are not drawn (not visible geometry).
- **8-light cap**: extra scene lights are ignored.
- **Point/spot shadows**: only directional lights cast shadows.

## Tests

`CARGO_BUILD_JOBS=1 cargo test -p renderer` — **38 tests,
headless, no display, 0 failed** (2026-11-27).

- Lib (13): headless device init, backend order is Vulkan-then-DX12-then-GL,
  Vulkan adapter selected on this VM, blank frame = background
  colour (sRGB-aware), scene with objects draws non-background
  pixels, hidden objects not drawn, sprite + box both drawn,
  invalid sizes rejected, deterministic distinct colours, overlay
  rects on top of scene, shadow on vs off differs, tier resolves
  against adapter support, frame-gen off renders normally.
- Lighting (`src/lighting.rs`, 16): all 15 (light, material)
  pairs resolve, all 60 (light, material, tier) triples resolve,
  tier fallback (forced RT without support → raster), shadow
  caster selection (directional only), light-space matrix,
  `LightUniform` field offsets pinned to the WGSL layout,
  `collect_lights` cap + default light, directional + point
  light scene renders non-blank, red point light changes
  >100 bytes and tints pixels red, emissive object glows with
  no scene lights, shadow map darkens the ground behind an
  occluder.
- Frame gen (`src/frame_gen.rs`, 4): vendor from PCI id + name
  fallback, capabilities default to unsupported in v0.1, Auto
  prefers DLSS on NVIDIA / FSR otherwise / off when unsupported,
  forced DLSS without support returns None.
- Math (`src/math.rs`, 5): identity/translation, perspective
  near/far planes, look-at, orthographic screen corners → NDC,
  camera-style orthographic (near→0, far→1).

## Android

The renderer is platform-portable by construction: wgpu supports
Android (Vulkan backend) and this crate has no window or OS
dependencies — `render_to_image` renders offscreen. Verify with:

```sh
cargo check -p renderer --target aarch64-linux-android
```

On Android the adapter comes from the Vulkan backend (no GLES
fallback needed); presenting to a surface is the app shell's job,
not this crate's. Lighting tier on Android/HTML is raster
(tiers 2–4 fall back); frame gen is off / FSR where supported
(off in v0.1). See the workspace Android note in the editor
README for the full v0.1 Android split.

## Files

- `src/lib.rs` — `Renderer`, pipelines, readback, tests.
- `src/lighting.rs` — lighting dispatch registry, light uniforms,
  `collect_lights`, shadow caster + light-space matrix, tests.
- `src/frame_gen.rs` — GPU vendor detection, frame-gen
  capability detection + resolution.
- `src/shader.wgsl` — vertex/fragment shader with lighting +
  shadow-map sampling.
- `src/math.rs` — dependency-free column-major Mat4.
