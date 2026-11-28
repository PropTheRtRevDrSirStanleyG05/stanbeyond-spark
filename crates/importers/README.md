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
| FBX | ✅ Supported | `ufbx` crate 0.11.5 (MIT OR Unlicense bindings over the MIT ufbx C library, checked on crates.io 2026-11-27) — `ufbx::load_file` / `load_memory`, nodes/meshes/materials read off the scene | **No real .fbx fixture was available in this VM**, so FBX is proven only negatively so far: garbage bytes are rejected, not mis-parsed. A real-FBX positive test is still open — see below |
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
`vertex_count`, `triangle_count`.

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

- **GLB/glTF:** positions + indices collected across all primitives
  (indices rebased per primitive); unindexed primitives get sequential
  triangles. `mesh_info` is `None` only when no POSITION data exists.
- **OBJ:** `v` positions parsed as floats (a 4th `w` is ignored);
  faces resolve negative indices and fan-triangulate. Malformed `v`
  lines and out-of-range face indices are errors now (previously
  silently counted).
- **FBX:** positions from `vertex_position` (skipped per-mesh when
  `exists` is false); faces fan-triangulated over `vertex_indices`.
  No real `.fbx` fixture exists in this VM, so FBX mesh analysis is
  compiled + garbage-tested but has no positive real-file test yet
  (see Open items).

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

`CARGO_BUILD_JOBS=1 cargo test -p importers` — **22 tests, all passing**
(2026-11-27), in two groups:

Core (11):

- GLB: minimal synthetic GLB (1 mesh, node `CubeNode`, material `RedMat`,
  3 verts, 1 tri), garbage rejection, file round-trip via `import_file`,
  real Goblin GLB, real three.js-exported GLB.
- OBJ: fixture parse, n-gon fan triangulation, `.mtl` sidecar materials.
- FBX: garbage rejection (positive real-file test still open).
- Unsupported extension errors; `ImportedModel` → `GameObject` conversion
  (id/name/kind `Model3d`/asset path asserted).

MeshInfo (11, scope addition 2026-11-27):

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
