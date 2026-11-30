# physics — STANBEYOND Spark v0.1

Rapier 2D + 3D physics for the engine, wrapped for the `engine-core`
scene model.

## Engine + licence

| Crate | Version | Licence | Source |
|---|---|---|---|
| `rapier2d` | **0.36.1** (pinned exactly, 2026-10-10) | Apache-2.0 | [crates.io/crates/rapier2d](https://crates.io/crates/rapier2d) |
| `rapier3d` | **0.36.1** (pinned exactly, 2026-10-10) | Apache-2.0 | [crates.io/crates/rapier3d](https://crates.io/crates/rapier3d) |

Both are MIT/Apache-permissive (Apache-2.0 only — no GPL anywhere).
Default features are off: no `parallel` (rayon), so the crate builds
lean on low-RAM machines. Rapier 0.36's built-in `PhysicsWorld`
convenience wrapper is used under the hood (one per dimension).

## What is implemented (v0.1)

- `PhysicsWorld` owns a Rapier 2D world **and** a Rapier 3D world.
  `Sprite2d` objects step in 2D; `Model3d` / `Box3d` in 3D. It can
  also own tetrahedral Neo-Hookean FEM bodies keyed by scene-object id.
- `PhysicsWorld::new()` / `::from_scene(&Scene)` / `::step(dt)` /
  `::step_tick()` / `::sync_to_scene(&mut Scene)`, plus
  `position_of` / `velocity_of` / `is_ccd_enabled` / `is_static` /
  `body_count(_2d/_3d)` / `take_collision_events`.
- Driving bodies (character controllers): `set_linear_velocity(id,
  velocity)` writes a dynamic body's velocity (wakes it);
  `apply_force(id, force)` adds a persistent user force (Rapier
  semantics: applied every step until `reset_forces(id)` — a
  per-frame controller must reset first, see the doc comment);
  `apply_impulse(id, impulse)` changes velocity now by
  `impulse / mass`; `mass(id)` returns the simulated mass (≈ the
  configured `mass_kg`); `is_grounded(id)` reports whether a body
  rests on something below it (active contact with an upward normal
  within 45° of +Y; false in mid-air and for wall contacts). All
  five return `false` / `None` for unknown ids and refuse static
  bodies.
- Fixed timestep, default **1/60 s**, with an accumulator; each tick is
  split into **4 substeps** by default (`timestep` / `substeps` are
  public fields). `step()` caps catch-up at 600 ticks per call.
- CCD: `PhysicsProps.ccd` is passed to `RigidBodyBuilder::ccd_enabled`
  per body; verifiable via `is_ccd_enabled(id)`.
- Scene sync: colliders built from `PhysicsProps` — shape
  (Sphere / Box / Capsule / Mesh / Plane), `mass_kg` (via density =
  mass / shape volume), `friction`, `restitution`, static vs dynamic,
  `gravity_scale`. `Plane` is always a fixed half-space. Objects with
  physics disabled, or kinds Light / Camera / Text, get no body.
- Gravity configurable via `set_gravity(Vec3)`; default Earth
  `(0, -9.81, 0)` on Y.
- FEM integration: `add_tetrahedral_body(id, body)` validates and owns a
  volumetric body; each Rapier 3D substep advances the custom Neo-Hookean
  solver and synchronizes a zero-elasticity Rapier soft-body proxy for
  two-way rigid/deformable contact. Only contact-induced position and
  velocity changes are transferred back; FEM remains the sole source of
  elasticity and gravity. Use `deformed_surface_mesh(id)` for current CPU
  geometry, and `tetrahedral_body_step_error(id)` for a rejected update.
- Verlet contact helpers: `step_verlet_with_contacts(particles, constraints,
  params, particle_radius)` keeps the original one-way projection behavior.
  `step_verlet_with_two_way_contacts(particles, constraints, params,
  particle_radius, particle_masses)` additionally exchanges frictionless,
  zero-restitution normal impulses with dynamic 3D rigid bodies. Supply one
  positive mass in kilograms per particle; off-center contacts transfer torque
  as well as linear impulse. Both helpers should be called after stepping
  `PhysicsWorld` so the broad phase is current.
- `add_tetrahedral_surface(id, positions, triangles, material)` provides
  an exact centroid fan for closed convex triangle surfaces.
  `add_star_shaped_tetrahedral_surface(id, positions, triangles,
  interior_point, material)` preserves every input facet as an exact
  boundary constraint for a closed, connected, genus-zero surface visible
  from the supplied kernel point. It validates winding, manifold topology,
  degeneracy, triangle intersections, and positive tetrahedron volumes; the
  regression suite demonstrates one concave roof-dent case. For a non-star-
  shaped shell, `TetrahedralBody::from_convex_cells(...)` supports a caller-
  supplied conforming decomposition into closed convex cells; pass the
  resulting body to `add_tetrahedral_body`. Its C-prism regression verifies
  exact exterior facets, non-overlap, and volume. General automatic PLC
  tetrahedralization remains unsupported; cavities, handles, non-manifold
  boundaries, and nonconforming interfaces are rejected, not approximated.
- Rollback snapshots include FEM node state, Rapier contact-proxy state,
  and proxy handles, and validate their IDs/topology before restoring the
  serialized Rapier worlds.
- Multiple dispatch: `collision_handler_name(a, b)` and
  `default_collision_registry()` register **all 15 pairs** of the 5
  shapes (minimum required: `(Sphere,Box)`, `(Sphere,Sphere)`,
  `(Box,Box)`, `(Sphere,Mesh)`, `(Box,Plane)` — all present), e.g.
  `(Sphere, Box) -> "collide_sphere_box"`, symmetric in both orders.
  Collision events carry the resolved handler name.
- Collision events: Rapier `ChannelEventCollector` per substep, drained
  into `CollisionEventInfo { a_id, b_id, a_shape, b_shape, handler,
  started, is_2d }`.

## Automatic collision setup (placement)

When an object is dropped/placed in the viewport, the engine picks its
collider automatically — no manual collider setup. Entry points in
`src/lib.rs`:

- `auto_collider_for(object, mesh: Option<&MeshInfo>) -> ColliderKind` —
  pure pick function. Precedence: manual override wins, else the
  coordinator's engine-core `pick_collider` rules, else `Box`.
  `ColliderKind::Auto` as an override means "no override".
- `PhysicsWorld::add_object_auto(obj: &mut GameObject, mesh)` — the
  single-placement path. Picks, writes the pick back into the scene
  object (`auto_collider.picked`, `physics.shape = pick.to_shape()`,
  `physics.enabled = true`), and inserts the body with the refined
  Rapier shape. Returns `false` and touches nothing when
  `auto_collider.enabled` is false, the kind is unphysical
  (Light/Camera/Text), or the id is already present.
- `PhysicsWorld::from_scene_auto(scene: &mut Scene)` — whole-scene
  placement, picks from kind + scale only.
- `PhysicsWorld::from_scene_auto_with_meshes(scene, &HashMap<id, MeshInfo>)`
  — same, with per-object importer analysis when it exists.
- `PhysicsWorld::collider_kind_of(id)` — the recorded pick for a body
  (`None` for legacy-path bodies); `PhysicsWorld::rapier_shape_kind(id)`
  — the actual Rapier shape type in the simulation (`"ball"`,
  `"cuboid"`, `"capsule"`, `"convex_polyhedron"`, `"trimesh"`, …), so a
  test can prove the real shape, not just the recorded pick.

The legacy `from_scene(&Scene)` / `add_object` path is unchanged: it
builds from `physics.shape` exactly as authored and never consults
`auto_collider`. The auto path's gate is `auto_collider.enabled` only —
it does **not** require `physics.enabled` first (placement auto-adds
the collider and turns physics on for that object); an object with
`auto_collider.enabled == false` gets no collider in the auto path.

### Pick rules (engine-core `pick_collider` — not re-invented here)

| Object / mesh | Pick |
|---|---|
| 2D sprite (`Sprite2d`) | `Box2d` |
| `Box3d` prop | `Box` |
| No mesh info (primitive / un-analyzed import) | pick from kind + **scale extents** (see below), else `Box` |
| Terrain / heightmap mesh (`is_terrain`) | `Heightfield` |
| Tall narrow mesh, height > 2× max horizontal extent | `Capsule` |
| Near-spherical extents (min/max > 0.8) | `Sphere` |
| Concave mesh, static | `Trimesh` |
| Concave mesh, dynamic | `ConvexHull` |
| Everything else (convex, boxy) | `Box` |
| Light / Camera / Text | no body at all |

No-mesh-info fallback: a synthetic `MeshInfo` is built from the
object's scale (`mesh_info_from_scale` — extents = |scale|, assumed
convex, not terrain), so a tall narrow scaled object still picks
`Capsule` and a near-cubic one still picks `Sphere` instead of
everything degrading to `Box`.

One deliberate exception to "manual override wins": a `Trimesh`
override on a **dynamic** object is downgraded to `ConvexHull`
(engine-core marks Trimesh "static concave meshes only (never
dynamic)"; the coordinator's pick rule sends dynamic concave meshes
to `ConvexHull`).

### Real Rapier shape vs approximation

`MeshInfo` carries counts + extents only, and `GameObject` carries no
vertex data at all, so hull/trimesh geometry can only come from the
bounding box in v0.1. The table states exactly what Rapier builds:

| Pick | Rapier shape built | Real or approximation? |
|---|---|---|
| `Box` / `Box2d` | `Cuboid` | Real |
| `Sphere` / `Circle2d` | `Ball` | Real |
| `Capsule` | `Capsule` (radius from horizontal extent) | Real |
| `ConvexHull` | `SharedShape::convex_hull` of the 8 bounding-box corners (`ConvexPolyhedron` 3D / `ConvexPolygon` 2D) | **Real Rapier convex-hull shape, bounding-box geometry** — not mesh vertices |
| `Trimesh` (static only) | `SharedShape::trimesh` of the bounding box (8 vertices, 12 outward-facing triangles) | **Real Rapier `TriMesh`, bounding-box geometry** — not mesh triangles |
| `Heightfield` | `Cuboid` scale box | **Approximation, not a real heightfield.** No height samples exist in `MeshInfo` / `GameObject`, so `SharedShape::heightfield` cannot be built honestly; a flat heightfield would be a worse lie (a plane pretending to be terrain). Real heightfields need importer-supplied height samples — future work, see below. |

Never claim a Trimesh/Heightfield collider that is really a box: the
tests assert `rapier_shape_kind` (the live Rapier type) for every pick,
including asserting terrain is `"cuboid"`.

### Mesh info and the importers crate

The physics crate takes **no dependency on importers** (it may not be
finished). It accepts `Option<&MeshInfo>`; `mesh_info_from_bounds(...)`
is the constructor importer-side code should call once it can supply
bounds. Honest gap, found while implementing: today's `ImportedModel`
carries only counts (`vertex_count`, `triangle_count`, `mesh_count`) —
**no bounds/extents, no convexity flag, no terrain flag, no vertex
positions** — so a full `MeshInfo` cannot be derived from it yet, and
real mesh-geometry hulls/trimeshes/heightfields are blocked on the
importers crate growing bounds (+ vertex positions for trimesh, +
height samples for heightfield). Until then, imported GLBs pick from
kind + scale like primitives, and the bounding-box refinements above
are what actually simulates.

## What is NOT in v0.1 (roadmap, honest)

- **Mesh is a scale-box approximation.** A `GameObject` carries only an
  asset path, no mesh data, so `Shape::Mesh` uses its scale box.
  Real trimesh colliders need mesh data from the `importers` crate.
  (Auto path: `ConvexHull` / `Trimesh` are real Rapier shapes but of
  bounding-box geometry — see the table above; `Heightfield` is a
  scale-box approximation, not a real heightfield.)
- **3D rotation is not synced back** to the scene (2D angle is, as
  `rotation.z`). Needs a quaternion → Euler conversion.
- **Jolt is a later swap**, behind this same dispatch layer — not v0.1,
  per spec §2 / §6.
- No joints, character controllers, sensors, or raycasts yet. Those are
  additive on top of this wrapper.
- General automatic constrained tetrahedralization for arbitrary non-star-
  shaped surfaces is not implemented. Non-star-shaped inputs are supported
  when the caller supplies a conforming convex-cell decomposition; the exact
  centroid fan handles closed convex surfaces, and the explicit-kernel fan
  handles closed genus-zero star-shaped surfaces, including the tested
  concave roof-dent case. The separate Verlet cloth/rope solver retains its
  one-way projection helper and also offers a mass-aware two-way contact
  method for dynamic rigid bodies.

## Tests

`CARGO_BUILD_JOBS=1 cargo test -p physics` — **45 unit tests + 1 doc
test, all passing**, including FEM ownership, gravity stepping, unique ids,
surface extraction, convex and star-shaped concave surface insertion,
Rapier soft-body contact and
proxy removal, Verlet node projection, snapshot restoration, and auto-collider behavior, all
with real assertions against the live Rapier simulation (see
`src/lib.rs`):
3D + 2D box drops landing at rest, statics never moving, zero-gravity
no-fall, sphere-onto-box and overlapping sphere/box collision events
via the dispatch registry, per-body CCD flags, registry coverage,
`sync_to_scene` write-back, disabled/non-physical kinds getting no
body, and `gravity_scale = 0` floating while a sibling falls — plus the
auto-collider tests: manual-override-wins / `Auto`-means-pick,
scale-only picks with no mesh info, dynamic-`Trimesh`-override
downgrade to `ConvexHull`, the six-object placement test (2D sprite →
`Box2d`, box prop → `Box`, tall character mesh → `Capsule`,
near-spherical mesh → `Sphere`, static concave mesh → `Trimesh`,
terrain mesh → `Heightfield`, plus an auto-disabled object getting no
body and a manual override winning), `ConvexHull` proven to be a real
Rapier `ConvexPolyhedron`/`ConvexPolygon` (not a cuboid), a dynamic
auto-picked sphere dropped above an auto-picked box colliding
(`collide_sphere_box` event) and coming to rest at y ≈ 0.5 with speed
< 0.1, legacy `from_scene` bodies recording no auto kind, and
single-object `add_object_auto` placement with write-back, duplicate-id
refusal, and auto-off refusal.
