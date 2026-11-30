# renderer — STANBEYOND Spark (v0.1)

Headless wgpu renderer: renders an `engine_core::Scene` to offscreen
RGBA pixels. No window, no surface — `Renderer::new()` works in a
headless VM and in CI.

## API

```rust
use renderer::{RenderCamera, Renderer};
use engine_core::{example_scene, GameObject, Vec3};

let renderer = Renderer::new()?;                       // headless wgpu init
let mut scene = example_scene();
let mut camera_object = GameObject::camera_object("main-camera", "Main Camera");
camera_object.position = Vec3::new(0.0, 3.5, 9.0);
scene.objects.push(camera_object);
scene.active_camera_id = Some("main-camera".to_string());
let pixels: Vec<u8> = renderer.render_to_image(&scene, 640, 360)?;
// pixels: row-major RGBA8, top row first, 4 bytes per pixel.
let camera = RenderCamera {
    position: [0.0, 3.5, 9.0], target: [0.0, 0.5, 0.0], up: [0.0, 1.0, 0.0],
    vertical_fov_degrees: 55.0, near_plane: 0.1, far_plane: 100.0,
};
let custom_view = renderer.render_to_image_with_camera(&scene, 640, 360, &camera)?;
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
- **Deformed FEM surfaces**: `render_to_image_with_deformed_surface` and
  `render_presented_with_deformed_surface` upload a validated
  `softbody::DeformedSurfaceMesh` each frame and draw it with the supplied
  `GameObject` transform/material. A scene object with the same ID is replaced
  by the deforming triangle mesh; the surface participates in depth testing,
  lighting, and directional shadow rendering. A focused GPU-backed test checks
  both visible output and changed pixels after a valid node deformation.
- **glTF material maps, tangent-space normal maps, and alpha modes:** imported
  `.glb`/`.gltf` primitives carry independently selected UV sets, decoded
  texture images and samplers, PBR factors, and OPAQUE/MASK/BLEND settings.
  Base-colour RGB is sampled as sRGB while alpha remains linear; the packed
  metallic-roughness and normal maps are sampled as linear data. Metallic-roughness
  G modulates roughness and B modulates metallic; the normal map is transformed
  through a tangent frame reconstructed from triangle geometry and its selected
  UV set, with glTF `normalTexture.scale` applied to tangent-space X/Y. Source
  glTF normals are transformed with the inverse-transpose node transform and
  preferred over generated normals. Each map's selected `TEXCOORD_n` is used
  independently (UV0 by default); samplers preserve wrap and nearest/linear
  texel filtering. MASK fragments are discarded in both the colour and shadow
  passes. BLEND geometry is depth-tested, sorted back-to-front, alpha-blended,
  and does not write depth; it is not used as a shadow caster. External image
  sidecars participate in the model cache fingerprint.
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
- **Depth-tested** rendering (24-bit depth buffer). The default
  perspective camera is eye `(0, 3.5, 9)` with a 55° vertical FOV;
  every standard surface and image API uses `Scene.active_camera_id` when
  it names exactly one `Camera` object, otherwise it preserves this legacy
  view. `render_to_image_with_camera` remains an explicit perspective-only
  override. Camera transforms use world position and Euler radians in
  `Rz * Ry * Rx` order, local -Z forward and local +Y up; scale is ignored.
  Scene cameras can use perspective projection (55° vertical FOV by default)
  or orthographic projection (10-world-unit vertical span by default); both use
  near 0.1 and far 100. Missing, duplicate, or non-camera IDs and invalid projection or
  transform values return an error; there is no implicit first-camera fallback.
- **Pixel readback**: texture → staging buffer → mapped RGBA8
  bytes, with 256-byte row alignment handled.
- **UI overlays**: `render_to_image_with_overlay` draws solid-colour
  screen-space rects; the additive `render_to_image_with_overlay_and_vector_paths`
  API draws Lyon-tessellated `UiPath` fills and `UiStrokePath` outlines
  through the same no-depth overlay pass. Strokes support open or closed
  contours, bounded pixel width, cap and join styles, and curve tolerance.
  Rectangles draw first, then fills, then strokes. Equivalent surface-present
  APIs are available. Geometry is bounded and has no antialiasing or SVG parser.

### Lighting tiers — per-tier, per-platform status

`Scene.lighting_quality` (Auto default) resolves against two distinct
facts: adapter hardware support and renderer paths actually implemented.
`Renderer::hardware_lighting_tier` reports the former;
`Renderer::effective_lighting_tier` reports what is actually rendered.
The adapter's RT support comes from its wgpu feature
`EXPERIMENTAL_RAY_TRACING_PIPELINES`.

| Tier | What it is | Desktop Vulkan/DX12 | Android / HTML |
|---|---|---|---|
| 1 RasterPbr | Raster PBR + shadow maps | **Real in v0.1** | **Real in v0.1** (raster fallback) |
| 2 RayTracedShadowsReflections | RT shadows + reflections | Scaffolded — dispatch + hardware detection only; effective tier remains raster | Raster fallback |
| 3 RayTracedGlobalIllumination | RT global illumination | Scaffolded — same as tier 2 | Raster fallback |
| 4 FullPathTracing | Full path tracing | Scaffolded — same as tier 2 | Raster fallback |

**Hardware finding (this VM, 2026-11-27):** lavapipe exposes
`Features::EXPERIMENTAL_RAY_TRACING_PIPELINES`, so `rt_supported()`
may be TRUE here. That only describes the adapter: no RT pipeline is
implemented, so `effective_lighting_tier()` stays at `RasterPbr` for
Auto and forced RT modes. `hardware_lighting_tier()` may report a
higher theoretical ceiling for diagnostics. Forced modes always render
the raster fallback until their actual paths exist.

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

- **Remaining imported-material limits:** occlusion and emissive texture maps,
  glTF emissive factors, and OBJ/FBX material properties are not consumed.
  Base-colour, metallic-roughness, and tangent-space normal maps are supported;
  each uses its own selected UV set (UV0 when none is specified). Tangents are
  reconstructed rather than imported from glTF `TANGENT`; degenerate UV triangles
  fall back to a stable tangent basis. Images currently use one mip level, so
  mipmap minification modes are reduced to their nearest/linear texel filter.
  Primitives without an assigned glTF material retain the deterministic
  name-colour tint. Sprites remain coloured quads.
- **Imported triangle geometry**: `Model3d` assets in `.glb`, `.gltf`, `.obj`,
  or `.fbx` are imported on first render and their GPU buffers are cached.
  Imported source normals are preferred; glTF normals are transformed with the
  inverse-transpose node transform, while missing normals are generated from
  triangle indices. Missing assets or models with no triangle primitives keep
  the cube placeholder. Importer-provided positions are model-space geometry;
  glTF node transforms from the selected scene are baked during import. Skinning
  and animation are not applied.
- **No ray tracing**: tiers 2–4 are scaffolded (dispatch +
  detection); only tier 1 renders.
- **No frame generation**: FSR/DLSS detection + resolution only;
  no SDK integration, no generated frames.
- **Simplified PBR**: Lambert + Blinn-Phong, not Cook-Torrance.
- **Scene camera limits**: the desktop and Android inspectors can switch
  perspective/orthographic modes and edit the current FOV or orthographic height
  through validated step controls. Parent-transform resolution and stereo
  presentation remain unimplemented. The separate `camera::Camera` crate remains
  a 2D follow/shake/zoom model. The VR layer updates scene camera transforms,
  but OpenXR still has no stereo submitter. The editor Play viewport intentionally
  uses its own explicit orbit/dolly view.
  `Light` and `Camera` objects are not
  drawn as geometry.
- **8-light cap**: extra scene lights are ignored.
- **Point/spot shadows**: only directional lights cast shadows.

## Tests

`CARGO_BUILD_JOBS=1 cargo test -p renderer` — **79 tests,
headless, no display, 0 failed** (2026-11-29).

- Lib (38): headless device init, backend order is Vulkan-then-DX12-then-GL,
  Vulkan adapter selected on this VM, blank frame = background
  colour (sRGB-aware), scene with objects draws non-background
  pixels, hidden objects not drawn, sprite + box both drawn,
  invalid sizes rejected, imported Goblin geometry differs from the
  cube fallback, glTF base-colour factors change rendered pixels and
  metallic/roughness factors update per-instance surface values; base-colour
  textures verify UV sampling, clamp/nearest sampler behavior, sRGB conversion,
  and external-image cache invalidation; metallic-roughness maps verify linear
  sampling, packed G/B channel response, and independent UV-set selection; normal
  map tests verify PBR pixel changes and normal-strength response; MASK tests
  verify transparent fragments and shadow texels are discarded; BLEND
  tests verify compositing and sorted, scene-order-independent rendering. Also
  deterministic distinct colours,
  overlay rects on top of scene, shadow on vs off differs, hardware/effective
  lighting tiers are distinct, frame-gen off renders normally, actual
  draw-call counts, camera-aware rendering (changed target changes pixels,
  explicit default is byte-identical to the legacy entry point, invalid camera
  rejected), selected scene-camera transform/projection and invalid-reference
  behavior, and surface creation/presentation/resize paths.
- Lighting (`src/lighting.rs`, 13): all 15 (light, material)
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
- Math (`src/math.rs`, 8): identity/translation, perspective
  near/far planes, look-at, orthographic screen corners → NDC,
  camera-style orthographic (near→0, far→1), and normal-matrix
  behavior under uniform and non-uniform scaling.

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
