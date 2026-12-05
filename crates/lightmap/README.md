# lightmap — Baked Lightmaps for Static Scenes

Round 5, item 38. Pre-computed irradiance for static geometry so weak
hardware renders lit scenes without ray tracing (lighting tier 1,
raster PBR). Headless, deterministic, no GPU.

## What the baker actually does (honest approximation)

This is **not a full path tracer**:

- Each static mesh is an axis-aligned box. Its lightmap covers **all
  six faces** of that box (one texture per face, in `Face` order Top,
  Bottom, Front, Back, Right, Left); a texel is a point on its face,
  with that face's outward normal.
- **Direct light:** Lambert diffuse
  `albedo * color * intensity * max(0, dot(N, L)) / (1 + d²)` for
  point/spot lights (directional lights: no falloff); spot lights add a
  cone falloff. Averaged over `samples` deterministic jittered
  directions (golden-angle spiral, seeded LCG — no RNG).
- **Shadow rays are traced.** For each texel and light, a CPU
  ray-vs-AABB test against the scene's own box list (slab method,
  skipping the texel's own mesh) decides whether the light reaches
  the texel — an occluded texel gets no direct light from that light.
  Directional lights test the ray to infinity; point/spot lights only
  up to the light distance.
- **Indirect light ("bounces", 0–3):** each round adds
  `albedo * mean_direct_irradiance_of_the_scene * 0.5^round` — a
  scene-wide average, not traced between surfaces. Energy-plausible
  (the series converges) but it cannot produce colour bleeding or
  contact darkening.
- A flat `ambient` term keeps unlit texels from going pure black.

## API

- `StaticScene { meshes, lights }` — `StaticMesh { name, center, size,
  albedo }`; `Light::{Point, Directional, Spot}`.
- `BakeParams { resolution, samples, bounces, ambient }` — the
  dropdown/slider values the editor shows (resolution 1–256, samples
  1–64, bounces 0–3). `validate()` rejects out-of-range values.
- `bake(&scene, &params) -> Result<LightmapAtlas, LightmapError>` —
  pure function of its inputs; the same input always bakes to
  identical bytes.
- `LightmapAtlas { textures, params }` — one `LightmapTexture` per
  mesh *face* (six per mesh): `mesh_name`, `face`, `width`, `height`, raw RGBA8 `texels`
  (`width * height * 4` bytes, sRGB), `uv_rect` (always the full
  texture in this version). `texel_linear(x, y)` decodes a texel back
  to linear RGB for tooling/tests. Serde round-trips via
  `to_json / from_json`.

## Renderer seam (renderer worker)

The renderer worker's job is to **sample the lightmap**: for each
static mesh, bind its `LightmapTexture` (upload `texels` as an RGBA8
texture), map the mesh's top-face UVs through `uv_rect`, and multiply
the sampled irradiance into the raster PBR lighting term (replacing
or augmenting the real-time direct-light term for static meshes).
Dynamic objects keep real-time lighting. Re-bake when the scene's
static lights/meshes change; `LightmapAtlas.params` records what the
atlas was baked with. A future version should add a per-mesh UV
channel for faces other than the top, and a visibility/shadow term.

## Tests (6)

`cargo test -p lightmap` — one-light one-plane scene yields brighter
texels near the light (centre > mid-edge > corner, centre > 1.5×
corner), baking is deterministic for the same input (byte-identical),
serde round-trips (atlas + scene), resolution param respected,
bounces never darken + params validate, empty scene bakes ambient-only
and a directional light lights uniformly with no falloff.
