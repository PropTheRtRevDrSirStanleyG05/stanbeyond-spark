# importers — STANBEYOND Spark v0.1

Normalises 3D model imports to one internal glTF-like shape,
`ImportedModel`. **GLB is canonical** (SPEC §2, §4). Every importer
converts into an `engine_core::GameObject` (`Model3d`, asset = source
path) via `ImportedModel::to_game_object`.

## Supported in v0.1 (all tested — see Tests)

| Format | Status | How | Evidence |
|---|---|---|---|
| GLB / glTF | ✅ Supported | `gltf` crate 1.4.1 (MIT OR Apache-2.0, checked on crates.io 2026-11-27) | Parses a minimal synthetic GLB (mesh/node/material/vertex/triangle counts asserted), the real dataset Goblin GLB (`tests/fixtures/goblin.glb`, asset-000002, 177,628 bytes), and a real three.js-exported GLB (`tests/fixtures/three_exported_cube.glb`) |
| OBJ | ✅ Supported | Small **hand parser** in `src/lib.rs` (no extra dependency): `v`/`f` (+ fan triangulation, negative indices), `o`/`g` names, `mtllib`/`usemtl` + `.mtl` `newmtl` names | Fixture OBJ (4 verts, 2 tris, RedMat), n-gon case, `.mtl` sidecar case |
| FBX | ✅ Supported | `ufbx` crate 0.11.5 (MIT OR Unlicense bindings over the MIT ufbx C library, checked on crates.io 2026-11-27) — `ufbx::load_file` / `load_memory`, nodes/meshes/materials read off the scene | Synthetic ASCII FBX fixture verifies translated, repeated, and mirrored mesh instances; garbage bytes are also rejected |
| DAE | ❌ Roadmap | Not implemented in v0.1 | — |
| USD / USDZ | ❌ Roadmap | Not implemented in v0.1 | — |
| .blend | ❌ Roadmap | Not implemented in v0.1 (Blender files need a Blender-linked reader; out of scope for v0.1) | `import_file("model.blend")` returns `ImportError::Unsupported` (tested) |
| Alembic | ❌ Roadmap | Not implemented in v0.1 | — |
| DXF | ❌ Roadmap | Not implemented in v0.1 | — |
| X3D / VRML | ❌ Roadmap | Not implemented in v0.1 | — |

No format above is claimed as supported without a test behind it.
Roadmap formats are honestly roadmap, per SPEC §2/§6.

## API

```rust
use importers::{import_file, import_bytes, import_glb_bytes, parse_obj_bytes};
use std::path::Path;

let m = import_file(Path::new("models/goblin.glb"))?;   // dispatch by extension
let m = import_glb_bytes(&bytes, "goblin.glb")?;
let m = parse_obj_bytes(obj_text.as_bytes(), "cube.obj")?;
println!("{} meshes, {} verts, {} tris", m.mesh_count, m.vertex_count, m.triangle_count);

let obj = m.to_game_object("obj-goblin"); // engine_core::GameObject, Model3d
```

`ImportedModel` fields: `source_path`, `format` (`Glb`/`Gltf`/`Obj`/`Fbx`),
`name`, `mesh_count`, `node_names`, `material_count`, `material_names`,
`vertex_count`, `triangle_count`, `mesh_info`, `primitives`, `images`, and
`textures`. Images are decoded to row-major RGBA8 pixels without gamma
conversion; renderers should interpret base-colour RGB as sRGB while keeping
alpha linear. Each texture entry maps to an image and retains its sampler's
wrap and texel-filter settings.

`primitives` is a serde-defaulted `Vec<ImportedPrimitive>` for downstream
renderers and asset tools. Each primitive retains its own model-space
`positions`, triangle-list `indices` (indices refer only to that primitive's
positions), source normals when available, optional source `material_index`,
optional glTF `pbr_factors`, and base-colour, metallic-roughness, and normal-map
texture-table indices. Each map retains its selected coordinate set and matching
UVs; normal maps also retain glTF `normalTexture.scale`. For glTF, source normals
are transformed by the inverse-transpose of the selected scene node transform,
which is baked into positions. OBJ homogeneous positions are normalized by
their optional `w`; FBX instance geometry is baked into scene space.
The renderer generates normals when source normals are absent and reconstructs
tangent frames from triangle geometry and the normal-map UV set. All added
geometry and material fields use serde defaults, so older serialized models and
primitives remain deserializable. Unsupported primitive modes that do not
describe triangles are not emitted as renderable triangle geometry.

## Mesh analysis — auto-colliders from the imported mesh

Every import computes an engine-core `MeshInfo` (`ImportedModel.mesh_info`)
and `to_game_object` attaches it: it runs
`pick_collider(Model3d, Some(&mesh_info), is_static)`, stores the result
in `auto_collider.picked`, and maps it onto `physics.shape` via
`ColliderKind::to_shape()`. The physics crate can then build the right
collider without re-analyzing the mesh. `to_game_object` is dynamic by
default; `to_game_object_with_static(id, true)` marks the object static
first (static concave → `Trimesh`, same mesh dynamic → `ConvexHull`).

### How MeshInfo is computed (`analyze_mesh`, same for all formats)

| Field | Computation |
|---|---|
| `extents` | Axis-aligned bounding-box size (max − min per axis) over all positions. Exact. |
| `vertex_count` / `triangle_count` | From the soup as given (GLB: POSITION + index accessors; OBJ: `v` lines + fan-triangulated faces; FBX: `vertex_position` + `faces`/`vertex_indices`). Exact. |
| `is_convex` | **Exact test, best-effort scope:** the mesh is convex iff EVERY vertex lies on the interior side of EVERY triangle's plane (within epsilon scaled to mesh size), with early exit on the first violation. Assumes closed, consistently outward-wound meshes. **Approximations, documented:** degenerate (zero-area) triangles are skipped (no plane); flat/open/inconsistently-wound meshes pass vacuously or fail into `false`; a single triangle is convex by this test (vacuous). Above 50M vertex×triangle pairs the test is skipped and the mesh reports non-convex (safe direction — never a wrong Box, at most a slower Trimesh/ConvexHull). Malformed indices report non-convex, never panic. |
| `is_terrain` | **Structural test, no name guessing:** true only if ≥ 25 vertices AND > 90% of (x, z) pairs are unique (bit-exact) — i.e. y = f(x, z), a heightfield. A mesh named "terrain" that is not shaped like one is NOT flagged; an unnamed grid that is, IS flagged. A lone quad is not a terrain (below the vertex minimum). |

### Per-format notes

- **GLB/glTF:** `primitives` preserves triangle-list geometry (or sequential
  indices for unindexed triangle primitives); triangle strips and fans are
  expanded to triangle lists. The default scene is imported, or the first
  scene when no default is set; nested node transforms are composed and baked
  into positions, and each mesh instance is emitted separately. Mirrored
  transforms reverse triangle winding. Without scenes, top-level nodes are
  traversed; mesh-only documents fall back to importing each mesh once with
  identity transform. `mesh_count` counts unique mesh definitions, while
  vertex/triangle counts and `mesh_info` describe emitted instances. Assigned
  material `baseColorFactor`, `metallicFactor` and `roughnessFactor` values are
  retained per primitive. Base-colour, metallic-roughness, and normal-texture
  references retain their independently selected `TEXCOORD_n` sets and per-vertex
  UVs; normal textures also retain `scale`. Decoded images, sampler settings,
  source normals, `alphaMode`, and `alphaCutoff` are preserved as applicable.
  glTF source normals are inverse-transpose transformed with the baked node
  transform. Added fields default when reading older serialized primitives.
  `import_gltf(path)` resolves
  URI-backed external buffers and images relative to the `.gltf`; the
  `external_gltf_image_paths` helper reports external image sidecars for
  cache/dependency tracking. Embedded GLB images and data-URI images do not
  have sidecar paths. OBJ and FBX do not yet preserve all source material
  assignments.
- **OBJ:** `v` positions are parsed as floats; a four-value `v x y z w` record
  is divided by its finite, non-zero homogeneous `w`. Longer vertex records
  retain the parser's existing extension-field behavior.
  faces resolve negative indices and fan-triangulate into a primitive with
  local positions/indices. Malformed `v` lines and out-of-range face indices
  are errors now (previously silently counted). Material names are read, but
  per-face `usemtl` associations are not preserved yet, so the primitive's
  `material_index` is `None`.
- **FBX:** every mesh-bearing node emits an instance primitive; positions are
  transformed by `geometry_to_world`, and mirrored transforms reverse triangle
  winding. A mesh not referenced by a node falls back to one identity-space
  primitive. `mesh_count` counts unique definitions; vertex and triangle counts
  include emitted instances. FBX material assignments are not preserved yet.
  The fixture is synthetic; an exporter-generated production asset remains
  useful additional coverage.

### Measured on real fixtures (2026-11-27)

- **Goblin** (`tests/fixtures/goblin.glb`, asset-000002):
  `MeshInfo { vertex_count: 3384, triangle_count: 1493, is_convex: false,
  is_terrain: false, extents: [1.64, 2.3, 1.64] }` → dynamic pick
  `ConvexHull`, static pick `Trimesh`.
- **three.js-exported cube:** 24 verts, 12 tris, extents `[1, 1, 1]`,
  convex, not terrain → pick `Sphere` (engine-core's near-spherical
  rule fires first: min/max extents 1.0 > 0.8 — the Box pick is proven
  by the `[2, 1, 1.5]` prism test instead).
- **Box prism `[2, 1, 1.5]`:** convex → `Box`. **L-prism:** concave →
  static `Trimesh`, dynamic `ConvexHull`. **5×5 grid heightfield:**
  terrain → `Heightfield`. **Tall box `[0.6, 1.8, 0.6]`:** `Capsule`.
  **Near-cube `[1.0, 1.05, 0.95]`:** `Sphere`.

## Tests

`cargo test --offline -p importers` — **38 tests, all passing** in the
current suite. Coverage includes:

Core import/geometry behavior (24):

- GLB: minimal synthetic GLB (1 mesh, node `CubeNode`, material `RedMat`,
  3 verts, 1 tri), garbage rejection, file round-trip via `import_file`,
  real Goblin GLB, real three.js-exported GLB.
- OBJ: fixture parse, n-gon fan triangulation, `.mtl` sidecar materials.
- FBX: garbage rejection (positive real-file test still open).
- Unsupported extension errors; `ImportedModel` → `GameObject` conversion
  (id/name/kind `Model3d`/asset path asserted).
- Geometry and material regressions: GLB triangle-list and strip/fan
  normalization, OBJ primitive positions/indices, source material indices,
  glTF base-colour/metallic/roughness factor extraction, embedded GLB image
  decoding, UV/material/sampler/alpha metadata, normal-texture UV set and scale,
  inverse-transpose transformed source normals, external image sidecar resolution,
  and backward-compatible deserialization without geometry, PBR, or new texture
  fields. glTF coverage also checks external buffer URI
  resolution, nested node transforms, repeated mesh instances, and winding
  under mirrored transforms.

MeshInfo and collider selection (14):

- Box prism convex (extents/counts asserted, pick `Box` both static
  and dynamic); L-prism concave (static `Trimesh`, dynamic
  `ConvexHull`); 5×5 grid heightfield is terrain (`Heightfield`);
  tall box → `Capsule`; near-cube → `Sphere`; empty mesh is safe
  (`None` → `Box` fallback).
- Real fixtures: minimal GLB (extents `[1, 1, 0]`, 3 verts, 1 tri),
  three.js-exported cube (24 verts, 12 tris, `[1, 1, 1]`, convex),
  real Goblin GLB (3,384 verts, 1,493 tris, extents `[1.64, 2.3, 1.64]`,
  concave, not terrain; static/dynamic picks differ exactly as
  specified).
- OBJ: fixture mesh info + `GameObject` pick (`Box`, shape `Box`,
  auto-collider on); L-prism written out as OBJ text parses concave
  end-to-end (static `Trimesh`, dynamic `ConvexHull`).

One test fixture note: the minimal-GLB test originally set the mesh
`indices` accessor to the POSITION accessor (index 0); the `gltf` crate
panicked (`mesh/mod.rs` unreachable) on that malformed input. The fixture
was fixed to reference the real index accessor (index 1) — a malformed
fixture bug, not a crate bug.

## Open items

1. **FBX positive test**: no `.fbx` file exists in this VM and none was
   downloaded (no fixture source was in scope). The ufbx path compiles
   and rejects garbage, but a real FBX round-trip has NOT been run yet.
   To close it: place any binary FBX next to the fixtures and assert
   `mesh_count >= 1` via `import_file`.
2. Roadmap formats (DAE/USD/.blend/Alembic/DXF/X3D) need implementers;
   none is stubbed as "supported".
