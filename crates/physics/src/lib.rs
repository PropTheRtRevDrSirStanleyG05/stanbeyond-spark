//! STANBEYOND Spark — physics crate (v0.1)
//!
//! Rapier 2D + 3D physics (Rapier 0.36.1, Apache-2.0), wrapped for the
//! engine-core scene model.
//!
//! Design:
//! - One [`PhysicsWorld`] owns a Rapier 2D world **and** a Rapier 3D world.
//!   `Sprite2d` objects step in 2D; `Model3d` / `Box3d` objects step in 3D.
//! - Fixed timestep (default 1/60 s) with an accumulator; each tick is
//!   split into `substeps` (default 4) Rapier substeps.
//! - Continuous collision detection is enabled per body when
//!   [`PhysicsProps::ccd`](engine_core::PhysicsProps::ccd) is set.
//! - Collision pairs are resolved through the engine-core
//!   [`DispatchRegistry`](engine_core::DispatchRegistry): the pair of
//!   [`Shape`](engine_core::Shape)s decides the handler name, e.g.
//!   `(Sphere, Box) -> "collide_sphere_box"`.
//! - Jolt is the *later* swap, behind this same dispatch layer — not v0.1.
//!
//! v0.1 limitations (honest, see README.md):
//! - `Shape::Mesh` has no mesh data in [`GameObject`](engine_core::GameObject)
//!   (only an asset path), so it is approximated by its scale box. Real
//!   trimesh colliders need mesh data from the importers crate (roadmap).
//! - Rotation is synced back to the scene for 2D bodies as
//!   `rotation.z` and for 3D bodies as Euler XYZ angles.
//!
//! Automatic collision setup (see [`auto_collider_for`],
//! [`PhysicsWorld::from_scene_auto`], [`PhysicsWorld::add_object_auto`]):
//! when an object is placed, the engine picks its collider from the
//! coordinator's engine-core [`pick_collider`](engine_core::pick_collider)
//! rules (manual override wins, else the pick, else Box) and writes the
//! pick back into `object.auto_collider.picked`. The pick is refined into
//! a real Rapier shape where the available geometry allows it —
//! [`ColliderKind::ConvexHull`](engine_core::ColliderKind::ConvexHull) is a
//! real `SharedShape::convex_hull`, [`ColliderKind::Trimesh`](engine_core::ColliderKind::Trimesh)
//! (static only) is a real `SharedShape::trimesh` — but both are built
//! from the object's bounding-box corners, NOT from mesh vertices, because
//! [`MeshInfo`](engine_core::MeshInfo) carries counts + extents only and
//! [`GameObject`](engine_core::GameObject) carries no vertex data at all.
//! [`ColliderKind::Heightfield`](engine_core::ColliderKind::Heightfield) is
//! NOT a real Rapier heightfield in v0.1: no height samples exist anywhere
//! in the pipeline, so it is a scale-box approximation, honestly labelled
//! as such (see README.md). Never claim a Trimesh/Heightfield collider
//! that is really a box: `rapier_shape_kind(id)` reports the actual
//! Rapier shape type in the simulation, so tests can check the real
//! shape, not just the recorded pick.

use engine_core::{
    pick_collider, ColliderKind, DispatchRegistry, GameObject, MeshInfo, ObjectKind, Scene, Shape,
    Vec3,
};
/// Rapier 2D prelude (aliased so the 2D and 3D types never collide).
use rapier2d::prelude as r2;
/// Rapier 3D prelude.
use rapier3d::prelude as r3;
use serde::{Deserialize, Serialize};
use softbody::{
    Constraint, DeformedSurfaceMesh, FemStepParams, NeoHookeanMaterial, Particle, SolverParams,
    TetrahedralBody,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::mpsc;
// NOTE on Rapier 0.36 math: parry 0.31 moved from nalgebra to glam
// (`glamx`). `r2::Vector` is a glam `Vec2`, `r3::Vector` a glam `Vec3`,
// so vectors are built with `Vector::new(...)` — never the nalgebra
// `vector!` macro or `na::Vector2/3`, which are different types and
// fail to compile against Rapier's signatures. Likewise the `Plane`
// half-space goes through `SharedShape::halfspace(raw Vector)`, not
// `ColliderBuilder::halfspace`, whose `nalgebra::Unit<Vector>` argument
// cannot be constructed for a glam vector (no `Normed` impl).

/// Default fixed timestep: 60 ticks per second.
pub const DEFAULT_TIMESTEP: f32 = 1.0 / 60.0;
/// Default substeps per fixed tick.
pub const DEFAULT_SUBSTEPS: usize = 4;
/// Default gravity: Earth, -9.81 m/s^2 on Y.
pub const DEFAULT_GRAVITY: Vec3 = Vec3 {
    x: 0.0,
    y: -9.81,
    z: 0.0,
};
/// Hard cap on fixed ticks consumed by a single [`PhysicsWorld::step`] call,
/// so a long frame hiatus can never spiral into unbounded catch-up work.
pub const MAX_TICKS_PER_STEP: usize = 600;
/// Guard against accidental runaway work from the public `substeps` field.
pub const MAX_SUBSTEPS_PER_TICK: usize = 256;

/// Lower-case name of a shape, used as the dispatch-registry key.
pub fn shape_name(shape: Shape) -> &'static str {
    match shape {
        Shape::Sphere => "sphere",
        Shape::Box => "box",
        Shape::Capsule => "capsule",
        Shape::Mesh => "mesh",
        Shape::Plane => "plane",
    }
}

/// Canonical order for a shape pair, so `(Box, Sphere)` and
/// `(Sphere, Box)` name the same handler. Sphere first, then Box,
/// Capsule, Mesh, Plane — matching the spec example
/// `(Sphere, Box) -> collide_sphere_box`.
fn shape_rank(shape: Shape) -> u8 {
    match shape {
        Shape::Sphere => 0,
        Shape::Box => 1,
        Shape::Capsule => 2,
        Shape::Mesh => 3,
        Shape::Plane => 4,
    }
}

/// Handler name for a shape pair, e.g. `collide_sphere_box`.
///
/// All 15 pairs of the 5 shapes are registered in v0.1, so this returns
/// `Some` for every pair; `None` is reserved for future unregistered pairs.
pub fn collision_handler_name(a: Shape, b: Shape) -> Option<&'static str> {
    let (first, second) = if shape_rank(a) <= shape_rank(b) {
        (a, b)
    } else {
        (b, a)
    };
    let name = match (first, second) {
        (Shape::Sphere, Shape::Sphere) => "collide_sphere_sphere",
        (Shape::Sphere, Shape::Box) => "collide_sphere_box",
        (Shape::Sphere, Shape::Capsule) => "collide_sphere_capsule",
        (Shape::Sphere, Shape::Mesh) => "collide_sphere_mesh",
        (Shape::Sphere, Shape::Plane) => "collide_sphere_plane",
        (Shape::Box, Shape::Box) => "collide_box_box",
        (Shape::Box, Shape::Capsule) => "collide_box_capsule",
        (Shape::Box, Shape::Mesh) => "collide_box_mesh",
        (Shape::Box, Shape::Plane) => "collide_box_plane",
        (Shape::Capsule, Shape::Capsule) => "collide_capsule_capsule",
        (Shape::Capsule, Shape::Mesh) => "collide_capsule_mesh",
        (Shape::Capsule, Shape::Plane) => "collide_capsule_plane",
        (Shape::Mesh, Shape::Mesh) => "collide_mesh_mesh",
        (Shape::Mesh, Shape::Plane) => "collide_mesh_plane",
        (Shape::Plane, Shape::Plane) => "collide_plane_plane",
        // Unreachable: every pair above is covered once canonically ordered.
        _ => return None,
    };
    Some(name)
}

/// The multiple-dispatch collision registry: every shape pair maps to its
/// handler name. Built once; [`PhysicsWorld`] keeps a copy.
pub fn default_collision_registry() -> DispatchRegistry<String> {
    let mut reg = DispatchRegistry::new();
    for a in [
        Shape::Sphere,
        Shape::Box,
        Shape::Capsule,
        Shape::Mesh,
        Shape::Plane,
    ] {
        for b in [
            Shape::Sphere,
            Shape::Box,
            Shape::Capsule,
            Shape::Mesh,
            Shape::Plane,
        ] {
            // Register each unordered pair once (canonical order);
            // dispatch() already falls back to the reversed key.
            if shape_rank(a) > shape_rank(b) {
                continue;
            }
            if let Some(name) = collision_handler_name(a, b) {
                reg.register(shape_name(a), shape_name(b), name.to_string());
            }
        }
    }
    reg
}

// ---------------------------------------------------------------------------
// Automatic collision setup
// ---------------------------------------------------------------------------

/// Build a [`MeshInfo`] from an object's scale alone (no importer data).
/// Extents are the absolute scale; convexity is unknown, so it is assumed
/// convex (no evidence of concavity) and terrain is false. This is the
/// "pick from object kind + scale/extents only" fallback for primitives
/// and un-analyzed imports.
pub fn mesh_info_from_scale(scale: Vec3) -> MeshInfo {
    MeshInfo {
        vertex_count: 0,
        triangle_count: 0,
        is_convex: true,
        is_terrain: false,
        extents: [scale.x.abs(), scale.y.abs(), scale.z.abs()],
    }
}

/// Build a [`MeshInfo`] from importer-supplied analysis. This is the
/// bridge the importers crate should call once it can supply bounds:
/// today [`ImportedModel`](https://docs.rs/) carries only counts
/// (`vertex_count`, `triangle_count`, `mesh_count`) — no bounds, no
/// convexity, no terrain flag, no vertex positions — so a full
/// `MeshInfo` cannot be derived from it yet. The physics crate takes
/// **no dependency on importers** (it may not be finished); callers pass
/// `Option<&MeshInfo>` and this constructor is how importer-side code
/// builds one when the data exists.
pub fn mesh_info_from_bounds(
    vertex_count: u32,
    triangle_count: u32,
    extents: [f32; 3],
    is_convex: bool,
    is_terrain: bool,
) -> MeshInfo {
    MeshInfo {
        vertex_count,
        triangle_count,
        is_convex,
        is_terrain,
        extents,
    }
}

/// Pick the collider for a placed object, using the coordinator's
/// engine-core [`pick_collider`](engine_core::pick_collider) rules —
/// no different rules are invented here.
///
/// Precedence: a manual override wins, else the engine-core pick, else
/// `Box`. `ColliderKind::Auto` as an override means "no override" and
/// falls through to the pick. When no [`MeshInfo`] is supplied
/// (primitives, un-analyzed imports), the pick runs on a synthetic
/// `MeshInfo` built from the object's scale via [`mesh_info_from_scale`],
/// so a tall narrow scaled object still picks `Capsule` and a near-cubic
/// one still picks `Sphere` instead of everything degrading to `Box`.
///
/// One deliberate exception to "manual override wins": a `Trimesh`
/// override on a **dynamic** object is downgraded to `ConvexHull`.
/// Engine-core marks Trimesh "static concave meshes only (never
/// dynamic)", and the coordinator's pick rule sends dynamic concave
/// meshes to `ConvexHull`; a dynamic Rapier trimesh would violate that
/// rule, so the downgrade is applied and documented, not silently built.
pub fn auto_collider_for(object: &GameObject, mesh: Option<&MeshInfo>) -> ColliderKind {
    if let Some(manual) = object.auto_collider.manual_override {
        if manual != ColliderKind::Auto {
            if manual == ColliderKind::Trimesh && !object.physics.is_static {
                return ColliderKind::ConvexHull;
            }
            return manual;
        }
    }
    let synthetic;
    let mesh = match mesh {
        Some(m) => Some(m),
        None => {
            synthetic = mesh_info_from_scale(object.scale);
            Some(&synthetic)
        }
    };
    pick_collider(object.kind, mesh, object.physics.is_static)
}

/// The 8 corners of a 3D box centred on the origin, for
/// [`SharedShape::convex_hull`](r3::SharedShape::convex_hull) /
/// [`SharedShape::trimesh`](r3::SharedShape::trimesh).
fn box_corners_3d(hx: f32, hy: f32, hz: f32) -> Vec<r3::Vector> {
    vec![
        r3::Vector::new(-hx, -hy, -hz),
        r3::Vector::new(hx, -hy, -hz),
        r3::Vector::new(hx, hy, -hz),
        r3::Vector::new(-hx, hy, -hz),
        r3::Vector::new(-hx, -hy, hz),
        r3::Vector::new(hx, -hy, hz),
        r3::Vector::new(hx, hy, hz),
        r3::Vector::new(-hx, hy, hz),
    ]
}

/// The 12 outward-facing triangles of the box in [`box_corners_3d`]
/// (winding checked: each triangle's normal points out of its face).
fn box_triangles_3d() -> Vec<[u32; 3]> {
    vec![
        [0, 1, 5],
        [0, 5, 4], // bottom (-y)
        [3, 7, 6],
        [3, 6, 2], // top (+y)
        [4, 5, 6],
        [4, 6, 7], // front (+z)
        [1, 0, 3],
        [1, 3, 2], // back (-z)
        [5, 1, 2],
        [5, 2, 6], // right (+x)
        [0, 4, 7],
        [0, 7, 3], // left (-x)
    ]
}

/// The 4 corners of a 2D rect centred on the origin, for the 2D
/// convex-hull / trimesh refinements.
fn box_corners_2d(hx: f32, hy: f32) -> Vec<r2::Vector> {
    vec![
        r2::Vector::new(-hx, -hy),
        r2::Vector::new(hx, -hy),
        r2::Vector::new(hx, hy),
        r2::Vector::new(-hx, hy),
    ]
}

fn half_extent(scale: f32) -> f32 {
    (scale.abs() / 2.0).max(0.001)
}

/// Build a 3D Rapier collider for an auto-picked [`ColliderKind`].
///
/// Real Rapier shapes vs approximations (see README.md for the table):
/// - `Box` / `Box2d` / `Auto` -> `Cuboid` (real).
/// - `Sphere` / `Circle2d` -> `Ball` (real).
/// - `Capsule` -> `Capsule` (real; radius from the horizontal extent,
///   half-height from the vertical extent — unlike the legacy
///   `physics.shape = Capsule` path, which uses the max extent as the
///   radius and degenerates tall capsules into spheres).
/// - `ConvexHull` -> real `SharedShape::convex_hull` of the 8
///   bounding-box corners (a real `ConvexPolyhedron`, but bounding-box
///   geometry, NOT mesh vertices — `MeshInfo` has no vertices).
/// - `Trimesh` -> real `SharedShape::trimesh` of the bounding box
///   (8 vertices, 12 triangles; a real `TriMesh`, but bounding-box
///   geometry, NOT mesh triangles). Only ever built for static bodies;
///   [`auto_collider_for`] already downgrades dynamic Trimesh.
/// - `Heightfield` -> `Cuboid` scale-box **approximation**. No height
///   samples exist in `MeshInfo` / `GameObject`, so a real
///   `SharedShape::heightfield` cannot be built honestly; a flat
///   heightfield would be a worse lie (a plane pretending to be terrain).
fn collider_builder_3d_auto(kind: ColliderKind, obj: &GameObject) -> r3::ColliderBuilder {
    let p = &obj.physics;
    let s = obj.scale;
    let hx = half_extent(s.x);
    let hy = half_extent(s.y);
    let hz = half_extent(s.z);
    let density = density_for(p.mass_kg, shape_volume_3d(kind.to_shape(), s));
    let builder = match kind {
        ColliderKind::Sphere | ColliderKind::Circle2d => {
            r3::ColliderBuilder::ball(half_extent(s.x.abs().max(s.y.abs()).max(s.z.abs())))
        }
        ColliderKind::Capsule => {
            let radius = half_extent(s.x.abs().max(s.z.abs()));
            let half_height = (hy - radius).max(0.0);
            r3::ColliderBuilder::capsule_y(half_height, radius)
        }
        ColliderKind::ConvexHull => {
            match r3::SharedShape::convex_hull(&box_corners_3d(hx, hy, hz)) {
                Some(shape) => r3::ColliderBuilder::new(shape),
                None => r3::ColliderBuilder::cuboid(hx, hy, hz),
            }
        }
        ColliderKind::Trimesh => {
            match r3::SharedShape::trimesh(box_corners_3d(hx, hy, hz), box_triangles_3d()) {
                Ok(shape) => r3::ColliderBuilder::new(shape),
                Err(_) => r3::ColliderBuilder::cuboid(hx, hy, hz),
            }
        }
        // Heightfield: scale-box approximation (see doc comment above).
        ColliderKind::Heightfield
        | ColliderKind::Box
        | ColliderKind::Box2d
        | ColliderKind::Auto => r3::ColliderBuilder::cuboid(hx, hy, hz),
    };
    builder
        .friction(p.friction)
        .restitution(p.restitution)
        .density(density)
        .active_events(r3::ActiveEvents::COLLISION_EVENTS)
}

/// Build a 2D Rapier collider for an auto-picked [`ColliderKind`].
/// Same real-vs-approximation contract as [`collider_builder_3d_auto`]:
/// `ConvexHull` is a real `ConvexPolygon` of the sprite corners,
/// `Trimesh` a real 2D trimesh of the sprite quad, `Heightfield` a
/// scale-rect approximation (never occurs for sprites via the pick
/// rules; only via a manual override).
fn collider_builder_2d_auto(kind: ColliderKind, obj: &GameObject) -> r2::ColliderBuilder {
    let p = &obj.physics;
    let s = obj.scale;
    let hx = half_extent(s.x);
    let hy = half_extent(s.y);
    let density = density_for(p.mass_kg, shape_volume_2d(kind.to_shape(), s));
    let builder = match kind {
        ColliderKind::Sphere | ColliderKind::Circle2d => {
            r2::ColliderBuilder::ball(half_extent(s.x.abs().max(s.y.abs())))
        }
        ColliderKind::Capsule => {
            let radius = half_extent(s.x);
            let half_height = (hy - radius).max(0.0);
            r2::ColliderBuilder::capsule_y(half_height, radius)
        }
        ColliderKind::ConvexHull => match r2::SharedShape::convex_hull(&box_corners_2d(hx, hy)) {
            Some(shape) => r2::ColliderBuilder::new(shape),
            None => r2::ColliderBuilder::cuboid(hx, hy),
        },
        ColliderKind::Trimesh => {
            let corners = box_corners_2d(hx, hy);
            match r2::SharedShape::trimesh(corners, vec![[0, 1, 2], [0, 2, 3]]) {
                Ok(shape) => r2::ColliderBuilder::new(shape),
                Err(_) => r2::ColliderBuilder::cuboid(hx, hy),
            }
        }
        // Heightfield: scale-rect approximation (see 3D doc comment).
        ColliderKind::Heightfield
        | ColliderKind::Box
        | ColliderKind::Box2d
        | ColliderKind::Auto => r2::ColliderBuilder::cuboid(hx, hy),
    };
    builder
        .friction(p.friction)
        .restitution(p.restitution)
        .density(density)
        .active_events(r2::ActiveEvents::COLLISION_EVENTS)
}

/// Name of a 2D Rapier shape type, for [`PhysicsWorld::rapier_shape_kind`].
fn shape_type_name_2d(t: rapier2d::parry::shape::ShapeType) -> &'static str {
    use rapier2d::parry::shape::ShapeType as T;
    match t {
        T::Ball => "ball",
        T::Cuboid => "cuboid",
        T::Capsule => "capsule",
        T::Segment => "segment",
        T::Triangle => "triangle",
        T::Voxels => "voxels",
        T::TriMesh => "trimesh",
        T::Polyline => "polyline",
        T::HalfSpace => "halfspace",
        T::HeightField => "heightfield",
        T::Compound => "compound",
        T::ConvexPolygon => "convex_polygon",
        T::RoundCuboid => "round_cuboid",
        T::RoundTriangle => "round_triangle",
        T::RoundConvexPolygon => "round_convex_polygon",
        T::Custom => "custom",
    }
}

/// Name of a 3D Rapier shape type, for [`PhysicsWorld::rapier_shape_kind`].
fn shape_type_name_3d(t: rapier3d::parry::shape::ShapeType) -> &'static str {
    use rapier3d::parry::shape::ShapeType as T;
    match t {
        T::Ball => "ball",
        T::Cuboid => "cuboid",
        T::Capsule => "capsule",
        T::Segment => "segment",
        T::Triangle => "triangle",
        T::Voxels => "voxels",
        T::TriMesh => "trimesh",
        T::Polyline => "polyline",
        T::HalfSpace => "halfspace",
        T::HeightField => "heightfield",
        T::Compound => "compound",
        T::ConvexPolyhedron => "convex_polyhedron",
        T::Cylinder => "cylinder",
        T::Cone => "cone",
        T::RoundCuboid => "round_cuboid",
        T::RoundTriangle => "round_triangle",
        T::RoundCylinder => "round_cylinder",
        T::RoundCone => "round_cone",
        T::RoundConvexPolyhedron => "round_convex_polyhedron",
        T::Custom => "custom",
    }
}

/// One collision event, translated from Rapier handles back to scene
/// object ids and resolved through the dispatch registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollisionEventInfo {
    /// Object id of the first collider.
    pub a_id: String,
    /// Object id of the second collider.
    pub b_id: String,
    pub a_shape: Shape,
    pub b_shape: Shape,
    /// Dispatch handler name, e.g. `"collide_sphere_box"`.
    pub handler: String,
    /// `true` when the pair started touching, `false` when it separated.
    pub started: bool,
    /// `true` when the pair lives in the 2D world.
    pub is_2d: bool,
}

/// One scene object mirrored into a Rapier world.
#[derive(Debug)]
struct BodyRecord {
    object_id: String,
    shape: Shape,
    snapshot_identity: SnapshotBodyIdentity,
    /// The auto-collider pick that built this body, if it came through
    /// the auto path (`add_object_auto` / `from_scene_auto*`). `None`
    /// for bodies built by the legacy `add_object` / `from_scene` path,
    /// which is driven by `physics.shape` and never picks.
    collider_kind: Option<ColliderKind>,
    is_2d: bool,
    is_static: bool,
    body2d: Option<r2::RigidBodyHandle>,
    collider2d: Option<r2::ColliderHandle>,
    body3d: Option<r3::RigidBodyHandle>,
    collider3d: Option<r3::ColliderHandle>,
}

/// Handle-sized copy of a [`BodyRecord`]'s lookup fields, so the
/// velocity/force setters can look a body up and then borrow the
/// Rapier world mutably without holding a borrow of `bodies`.
#[derive(Debug, Clone, Copy)]
struct BodyRecordRef {
    is_2d: bool,
    is_static: bool,
    body2d: Option<r2::RigidBodyHandle>,
    body3d: Option<r3::RigidBodyHandle>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SnapshotBodyIdentity {
    object_id: String,
    shape: Shape,
    collider_kind: Option<ColliderKind>,
    is_2d: bool,
    is_static: bool,
    authored_position_bits: [u32; 3],
    authored_rotation_bits: [u32; 3],
    authored_scale_bits: [u32; 3],
    physics_config_bits: [u32; 4],
    ccd: bool,
}

#[derive(Serialize)]
struct PhysicsSnapshotRef<'a> {
    version: u8,
    topology: Vec<SnapshotBodyIdentity>,
    world2d: &'a r2::PhysicsWorld,
    world3d: &'a r3::PhysicsWorld,
    soft_bodies: &'a BTreeMap<String, TetrahedralBody>,
    soft_body_proxies: &'a BTreeMap<String, r3::SoftBodyHandle>,
    /// Last controller force per body (see `PhysicsWorld::
    /// controller_forces`): restored with the worlds so a
    /// resimulated frame subtracts the force the snapshotted
    /// timeline actually had.
    controller_forces: &'a HashMap<String, Vec3>,
}

#[derive(Deserialize)]
struct PhysicsSnapshotOwned {
    version: u8,
    topology: Vec<SnapshotBodyIdentity>,
    world2d: r2::PhysicsWorld,
    world3d: r3::PhysicsWorld,
    #[serde(default)]
    soft_bodies: BTreeMap<String, TetrahedralBody>,
    #[serde(default)]
    soft_body_proxies: BTreeMap<String, r3::SoftBodyHandle>,
    #[serde(default)]
    controller_forces: HashMap<String, Vec3>,
}

fn snapshot_body_identity(
    object: &GameObject,
    shape: Shape,
    collider_kind: Option<ColliderKind>,
    is_2d: bool,
    is_static: bool,
) -> SnapshotBodyIdentity {
    let p = &object.physics;
    SnapshotBodyIdentity {
        object_id: object.id.clone(),
        shape,
        collider_kind,
        is_2d,
        is_static,
        authored_position_bits: [
            object.position.x.to_bits(),
            object.position.y.to_bits(),
            object.position.z.to_bits(),
        ],
        authored_rotation_bits: [
            object.rotation.x.to_bits(),
            object.rotation.y.to_bits(),
            object.rotation.z.to_bits(),
        ],
        authored_scale_bits: [
            object.scale.x.to_bits(),
            object.scale.y.to_bits(),
            object.scale.z.to_bits(),
        ],
        physics_config_bits: [
            p.mass_kg.to_bits(),
            p.friction.to_bits(),
            p.restitution.to_bits(),
            p.gravity_scale.to_bits(),
        ],
        ccd: p.ccd,
    }
}

/// One ray hit in the 3D world, from [`PhysicsWorld::cast_ray_3d`].
/// (`Clone`, not `Copy`: `object_id` is a `String`.)
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RayHit {
    /// Distance from the ray origin to the hit, in metres.
    pub distance: f32,
    /// World-space hit point.
    pub point: Vec3,
    /// World-space surface normal at the hit (unit, pointing out of
    /// the hit surface, toward the ray's origin side).
    pub normal: Vec3,
    /// Id of the object hit, if the collider belongs to a body.
    pub object_id: Option<String>,
}

/// The physics simulation: a Rapier 2D world and a Rapier 3D world driven
/// from an [`engine_core::Scene`].
///
/// ```rust
/// use engine_core::example_scene;
/// use physics::PhysicsWorld;
///
/// let scene = example_scene();
/// let mut world = PhysicsWorld::from_scene(&scene);
/// world.step(1.0 / 60.0);
/// let mut scene = scene;
/// world.sync_to_scene(&mut scene);
/// ```
pub struct PhysicsWorld {
    /// Gravity applied to both worlds. Default Earth `(0, -9.81, 0)`.
    /// Change via [`PhysicsWorld::set_gravity`].
    pub gravity: Vec3,
    /// Fixed tick length in seconds. Default [`DEFAULT_TIMESTEP`] (1/60);
    /// stepping accepts finite values in `(0, 1]`.
    pub timestep: f32,
    /// Rapier substeps per fixed tick. Default [`DEFAULT_SUBSTEPS`] (4),
    /// so each Rapier substep is `timestep / 4` seconds. Valid range:
    /// `1..=MAX_SUBSTEPS_PER_TICK`.
    pub substeps: usize,
    world2d: r2::PhysicsWorld,
    world3d: r3::PhysicsWorld,
    bodies: Vec<BodyRecord>,
    by_id: HashMap<String, usize>,
    /// FEM bodies keyed in stable order for deterministic rollback snapshots.
    soft_bodies: BTreeMap<String, TetrahedralBody>,
    /// Rapier native deformable proxies used only for two-way contact solving.
    soft_body_proxies: BTreeMap<String, r3::SoftBodyHandle>,
    /// Last transactional-step failure for each FEM body, cleared on success.
    soft_body_errors: HashMap<String, String>,
    /// Last controller force applied to each body, by object id (see
    /// [`apply_controller_force`](Self::apply_controller_force)).
    /// The controller sink is built fresh every frame, so the
    /// bookkeeping has to live in the world, not in the sink — a
    /// per-sink map would forget the last force at the end of the
    /// frame and the next frame would stack a new force on top of
    /// the old one. Part of the rollback snapshot (see
    /// `snapshot_worlds_json`): restoring a snapshot restores the
    /// map with it, so a resimulated frame subtracts the force the
    /// snapshotted timeline actually had.
    controller_forces: HashMap<String, Vec3>,
    accumulator: f32,
    collision_events: Vec<CollisionEventInfo>,
    dispatch: DispatchRegistry<String>,
}

impl Default for PhysicsWorld {
    fn default() -> Self {
        Self::new()
    }
}

fn finite_vec3(value: Vec3) -> bool {
    value.x.is_finite() && value.y.is_finite() && value.z.is_finite()
}

/// "Up" for a gravity vector: the direction opposite the pull, i.e.
/// the direction things fall away from. At zero (or non-finite)
/// gravity there is no down, so it falls back to +Y.
fn up_from_gravity(gravity: Vec3) -> Vec3 {
    let len = (gravity.x * gravity.x + gravity.y * gravity.y + gravity.z * gravity.z).sqrt();
    if !len.is_finite() || len < 1e-9 {
        Vec3::new(0.0, 1.0, 0.0)
    } else {
        Vec3::new(-gravity.x / len, -gravity.y / len, -gravity.z / len)
    }
}

/// Pending impulses and their predicted velocity change while a batch of
/// Verlet contacts is solved against the same rigid-body state.
struct PendingVerletBodyImpulses {
    body: r3::RigidBodyHandle,
    linear_velocity_delta: r3::Vector,
    angular_velocity_delta: r3::Vector,
    impulses: Vec<(r3::Vector, r3::Vector)>,
}

/// Build Rapier's native deformable contact representation for a custom FEM
/// body. Rapier owns collision detection and contact impulses only; its
/// elasticity, gravity, and damping are disabled so the Neo-Hookean solver
/// remains the sole source of soft-body motion.
fn rapier_contact_proxy(body: &TetrahedralBody) -> Result<r3::SoftBodyBuilder, String> {
    if body.nodes.len() > u32::MAX as usize {
        return Err("FEM body has too many nodes for Rapier contact topology".into());
    }
    let masses = body
        .nodal_masses()
        .map_err(|error| format!("could not build FEM contact masses: {error}"))?;
    let masses: Vec<f32> = masses.into_iter().map(|mass| mass as f32).collect();
    if masses.iter().any(|mass| !mass.is_finite() || *mass <= 0.0) {
        return Err("FEM nodal masses must be representable as positive Rapier f32 masses".into());
    }
    let total_mass: f64 = masses.iter().map(|mass| f64::from(*mass)).sum();
    if !total_mass.is_finite() || total_mass <= 0.0 || total_mass > f64::from(f32::MAX) {
        return Err("FEM total mass is outside Rapier's supported range".into());
    }
    for axis in 0..3 {
        let weighted_extent: f64 = body
            .nodes
            .iter()
            .zip(&masses)
            .map(|(node, mass)| f64::from(node.position[axis]).abs() * f64::from(*mass))
            .sum();
        if !weighted_extent.is_finite() || weighted_extent > f64::from(f32::MAX) {
            return Err("FEM mass-weighted position is outside Rapier's supported range".into());
        }
    }
    let positions = body
        .nodes
        .iter()
        .map(|node| r3::Vector::new(node.position[0], node.position[1], node.position[2]))
        .collect();
    let cells = body
        .tetrahedra
        .iter()
        .map(|tetrahedron| {
            Ok([
                u32::try_from(tetrahedron[0])
                    .map_err(|_| "FEM node index exceeds Rapier u32 range")?,
                u32::try_from(tetrahedron[1])
                    .map_err(|_| "FEM node index exceeds Rapier u32 range")?,
                u32::try_from(tetrahedron[2])
                    .map_err(|_| "FEM node index exceeds Rapier u32 range")?,
                u32::try_from(tetrahedron[3])
                    .map_err(|_| "FEM node index exceeds Rapier u32 range")?,
            ])
        })
        .collect::<Result<Vec<_>, &str>>()?;
    let pinned = body
        .nodes
        .iter()
        .enumerate()
        .filter_map(|(index, node)| node.pinned.then_some(index as u32));
    let material = r3::SoftBodyMaterial {
        young_modulus: 0.0,
        elastic_damping_ratio: 0.0,
        ..r3::SoftBodyMaterial::default()
    };
    let particle_settings = r3::SoftBodyParticleSettings {
        gravity_scale: 0.0,
        linear_damping: 0.0,
        can_sleep: false,
        ..r3::SoftBodyParticleSettings::default()
    };
    Ok(r3::SoftBodyBuilder::new(positions)
        .cells(cells)
        .masses(masses)
        .pinned_particles(pinned)
        .cell_model(r3::SoftBodyCellModel::Corotational)
        .material(material)
        .particle_settings(particle_settings)
        .particle_radius(0.0)
        .shape_matching(false)
        .volume_preservation(false))
}

fn valid_authored_object(obj: &GameObject, mesh: Option<&MeshInfo>) -> bool {
    let p = &obj.physics;
    finite_vec3(obj.position)
        && finite_vec3(obj.rotation)
        && finite_vec3(obj.scale)
        && p.mass_kg.is_finite()
        && p.friction.is_finite()
        && p.restitution.is_finite()
        && p.gravity_scale.is_finite()
        && mesh.is_none_or(|m| m.extents.iter().all(|v| v.is_finite()))
}

impl PhysicsWorld {
    /// Empty world: Earth gravity, 1/60 s fixed timestep, 4 substeps.
    pub fn new() -> Self {
        let mut world2d = r2::PhysicsWorld::new();
        let mut world3d = r3::PhysicsWorld::new();
        world2d.gravity = r2::Vector::new(DEFAULT_GRAVITY.x, DEFAULT_GRAVITY.y);
        world3d.gravity = r3::Vector::new(DEFAULT_GRAVITY.x, DEFAULT_GRAVITY.y, DEFAULT_GRAVITY.z);
        Self {
            gravity: DEFAULT_GRAVITY,
            timestep: DEFAULT_TIMESTEP,
            substeps: DEFAULT_SUBSTEPS,
            world2d,
            world3d,
            bodies: Vec::new(),
            by_id: HashMap::new(),
            soft_bodies: BTreeMap::new(),
            soft_body_proxies: BTreeMap::new(),
            soft_body_errors: HashMap::new(),
            controller_forces: HashMap::new(),
            accumulator: 0.0,
            collision_events: Vec::new(),
            dispatch: default_collision_registry(),
        }
    }

    /// Build a world from a scene: every object with
    /// `physics.enabled` gets a rigid body + collider. `Sprite2d` goes to
    /// the 2D world, `Model3d` / `Box3d` to the 3D world; other kinds
    /// (Light, Camera, Text) never get bodies.
    ///
    /// Legacy manual-shape path: colliders come from
    /// `physics.shape` exactly as authored; `auto_collider` is not
    /// consulted and `auto_collider.picked` is left untouched. Use
    /// [`from_scene_auto`](Self::from_scene_auto) for placement, where
    /// the engine picks the collider.
    pub fn from_scene(scene: &Scene) -> Self {
        let mut world = Self::new();
        for obj in &scene.objects {
            world.add_object(obj);
        }
        world
    }

    /// Build a world from a scene with automatic collision setup: every
    /// object whose `auto_collider.enabled` is true gets its collider
    /// picked by [`auto_collider_for`] (manual override wins, else the
    /// engine-core pick from scale-derived extents, else Box) and the
    /// pick is written back into the scene object
    /// (`auto_collider.picked`, plus `physics.shape` set to the pick's
    /// [`to_shape`](ColliderKind::to_shape), and `physics.enabled` set
    /// so the placed object participates in physics). Objects with
    /// `auto_collider.enabled == false` get **no** collider in this
    /// path; non-physical kinds (Light, Camera, Text) never get bodies.
    /// Mesh info is not available here, so picks run on kind + scale
    /// only — see [`from_scene_auto_with_meshes`](Self::from_scene_auto_with_meshes)
    /// when importer analysis exists for an object.
    pub fn from_scene_auto(scene: &mut Scene) -> Self {
        Self::from_scene_auto_with_meshes(scene, &HashMap::new())
    }

    /// Like [`from_scene_auto`](Self::from_scene_auto), but with
    /// per-object [`MeshInfo`] (from the importers crate) keyed by
    /// object id. Objects absent from `meshes` fall back to the
    /// scale-derived pick, exactly as in `from_scene_auto`.
    pub fn from_scene_auto_with_meshes(
        scene: &mut Scene,
        meshes: &HashMap<String, MeshInfo>,
    ) -> Self {
        let mut world = Self::new();
        for obj in &mut scene.objects {
            let mesh = meshes.get(&obj.id);
            world.add_object_auto(obj, mesh);
        }
        world
    }

    /// Change gravity for both worlds (takes effect on the next step).
    /// Returns `false` without changing gravity when any component is non-finite.
    pub fn set_gravity(&mut self, gravity: Vec3) -> bool {
        if !finite_vec3(gravity) {
            return false;
        }
        self.gravity = gravity;
        self.world2d.gravity = r2::Vector::new(gravity.x, gravity.y);
        self.world3d.gravity = r3::Vector::new(gravity.x, gravity.y, gravity.z);
        true
    }

    /// The multiple-dispatch collision registry backing this world.
    pub fn dispatch_registry(&self) -> &DispatchRegistry<String> {
        &self.dispatch
    }

    /// Handler name for a shape pair, looked up in this world's registry.
    /// Symmetric: `(Box, Sphere)` finds the `(Sphere, Box)` handler.
    pub fn handler_for_shapes(&self, a: Shape, b: Shape) -> Option<&str> {
        self.dispatch
            .dispatch(shape_name(a), shape_name(b))
            .map(String::as_str)
            .or_else(|| collision_handler_name(a, b))
    }

    /// Number of bodies in the 2D world.
    pub fn body_count_2d(&self) -> usize {
        self.bodies.iter().filter(|b| b.is_2d).count()
    }

    /// Number of bodies in the 3D world.
    pub fn body_count_3d(&self) -> usize {
        self.bodies.iter().filter(|b| !b.is_2d).count()
    }

    /// Total number of bodies.
    pub fn body_count(&self) -> usize {
        self.bodies.len()
    }

    /// Number of owned tetrahedral finite-element bodies.
    pub fn tetrahedral_body_count(&self) -> usize {
        self.soft_bodies.len()
    }

    /// Automatically tetrahedralize a closed convex triangle surface and add
    /// the resulting FEM body with Rapier contact coupling. Non-convex input
    /// is rejected explicitly rather than filled with overlapping tetrahedra.
    pub fn add_tetrahedral_surface(
        &mut self,
        id: impl Into<String>,
        surface_positions: Vec<[f32; 3]>,
        surface_triangles: Vec<[usize; 3]>,
        material: NeoHookeanMaterial,
    ) -> Result<(), String> {
        let body =
            TetrahedralBody::from_convex_surface(surface_positions, surface_triangles, material)
                .map_err(|error| error.to_string())?;
        self.add_tetrahedral_body(id, body)
    }

    /// Tetrahedralize a closed genus-zero surface that is star-shaped with
    /// respect to `interior_point`, then add the FEM body with Rapier contact
    /// coupling. Each input surface triangle remains an exact FEM boundary
    /// facet. Concave surfaces are accepted only when the supplied point is
    /// strictly visible from every boundary face; non-star-shaped or invalid
    /// surfaces are rejected instead of being approximated.
    pub fn add_star_shaped_tetrahedral_surface(
        &mut self,
        id: impl Into<String>,
        surface_positions: Vec<[f32; 3]>,
        surface_triangles: Vec<[usize; 3]>,
        interior_point: [f32; 3],
        material: NeoHookeanMaterial,
    ) -> Result<(), String> {
        let body = TetrahedralBody::from_star_shaped_surface(
            surface_positions,
            surface_triangles,
            interior_point,
            material,
        )
        .map_err(|error| error.to_string())?;
        self.add_tetrahedral_body(id, body)
    }

    /// Add a validated FEM body to this world. It is advanced with this
    /// world's gravity and timestep using stable CFL substeps, and coupled
    /// to Rapier's native contact solver through a zero-elasticity proxy with
    /// the same nodes, masses, pins, and tetrahedral boundary. IDs are shared
    /// with rigid bodies so renderer handoff by scene-object id stays unique.
    pub fn add_tetrahedral_body(
        &mut self,
        id: impl Into<String>,
        body: TetrahedralBody,
    ) -> Result<(), String> {
        let id = id.into();
        if id.trim().is_empty() {
            return Err("tetrahedral body id must not be empty".into());
        }
        if self.by_id.contains_key(&id) || self.soft_bodies.contains_key(&id) {
            return Err(format!("physics body id '{id}' is already in use"));
        }
        body.validate().map_err(|error| error.to_string())?;
        let proxy_builder = rapier_contact_proxy(&body)?;
        let proxy_handle = self.world3d.insert_soft_body(proxy_builder);
        if let Some(proxy) = self.world3d.soft_bodies.get_mut(proxy_handle) {
            for (index, node) in body.nodes.iter().enumerate() {
                proxy.set_particle_velocity(
                    index,
                    r3::Vector::new(node.velocity[0], node.velocity[1], node.velocity[2]),
                );
            }
        } else {
            self.world3d.remove_soft_body(proxy_handle);
            return Err("Rapier failed to create the FEM contact proxy".into());
        }
        self.soft_body_errors.remove(&id);
        self.soft_body_proxies.insert(id.clone(), proxy_handle);
        self.soft_bodies.insert(id, body);
        Ok(())
    }

    /// Remove and return an owned tetrahedral body, if present.
    pub fn remove_tetrahedral_body(&mut self, id: &str) -> Option<TetrahedralBody> {
        self.soft_body_errors.remove(id);
        if let Some(handle) = self.soft_body_proxies.remove(id) {
            self.world3d.remove_soft_body(handle);
        }
        self.soft_bodies.remove(id)
    }

    /// Borrow an owned tetrahedral body by its scene-object id.
    pub fn tetrahedral_body(&self, id: &str) -> Option<&TetrahedralBody> {
        self.soft_bodies.get(id)
    }

    /// Mutably borrow an owned tetrahedral body. State is validated by the
    /// FEM solver before its next step, which will leave it unchanged and
    /// expose the failure through [`tetrahedral_body_step_error`](Self::tetrahedral_body_step_error).
    pub fn tetrahedral_body_mut(&mut self, id: &str) -> Option<&mut TetrahedralBody> {
        self.soft_bodies.get_mut(id)
    }

    /// Extract the body's current compact exterior for the renderer.
    /// Returns `Ok(None)` when the id is not an FEM body.
    pub fn deformed_surface_mesh(&self, id: &str) -> Result<Option<DeformedSurfaceMesh>, String> {
        self.soft_bodies
            .get(id)
            .map(|body| {
                body.deformed_surface_mesh()
                    .map_err(|error| error.to_string())
            })
            .transpose()
    }

    /// Last FEM integration error for this id, if its most recent world
    /// tick could not be committed transactionally.
    pub fn tetrahedral_body_step_error(&self, id: &str) -> Option<&str> {
        self.soft_body_errors.get(id).map(String::as_str)
    }

    /// Advance a Verlet particle system and project its nodes out of solid
    /// Rapier 3D colliders. This compatibility path is one-way: Rapier supplies
    /// scene geometry, while the Verlet solver retains ownership of particle
    /// motion and does not push impulses back into rigid bodies. Call after
    /// stepping this world so Rapier's broad phase reflects current collider
    /// positions. `particle_radius` is the contact sphere radius in meters.
    pub fn step_verlet_with_contacts(
        &self,
        particles: &mut [Particle],
        constraints: &[Constraint],
        params: &SolverParams,
        particle_radius: f32,
    ) -> Result<usize, String> {
        let (candidate, contacted, _) =
            self.verlet_contact_candidate(particles, constraints, params, particle_radius, None)?;
        particles.clone_from_slice(&candidate);
        Ok(contacted)
    }

    /// Advance Verlet particles with reciprocal contact impulses against
    /// Rapier 3D colliders. Each particle has the mass at the same index in
    /// `particle_masses`; masses are in kilograms and must be finite and
    /// positive. Pinned particles remain immovable and do not exchange
    /// impulses. Contacts use zero restitution (matching
    /// [`step_verlet_with_contacts`](Self::step_verlet_with_contacts)) and are
    /// frictionless; impulses are applied at the projected surface point, so
    /// off-center impacts also affect a dynamic body's angular velocity.
    ///
    /// Call after stepping this world so Rapier's broad phase reflects current
    /// collider positions. The Verlet state and rigid bodies are only changed
    /// after input and computed contact state have passed validation.
    pub fn step_verlet_with_two_way_contacts(
        &mut self,
        particles: &mut [Particle],
        constraints: &[Constraint],
        params: &SolverParams,
        particle_radius: f32,
        particle_masses: &[f32],
    ) -> Result<usize, String> {
        let (candidate, contacted, pending_impulses) = self.verlet_contact_candidate(
            particles,
            constraints,
            params,
            particle_radius,
            Some(particle_masses),
        )?;

        for pending in pending_impulses {
            if let Some(body) = self.world3d.bodies.get_mut(pending.body) {
                for (impulse, point) in pending.impulses {
                    body.apply_impulse_at_point(impulse, point, true);
                }
            }
        }
        particles.clone_from_slice(&candidate);
        Ok(contacted)
    }

    fn verlet_contact_candidate(
        &self,
        particles: &[Particle],
        constraints: &[Constraint],
        params: &SolverParams,
        particle_radius: f32,
        particle_masses: Option<&[f32]>,
    ) -> Result<(Vec<Particle>, usize, Vec<PendingVerletBodyImpulses>), String> {
        if !particle_radius.is_finite() || particle_radius <= 0.0 {
            return Err("Verlet contact particle radius must be finite and positive".into());
        }
        if let Some(masses) = particle_masses {
            if masses.len() != particles.len() {
                return Err("Verlet contact needs one mass for each particle".into());
            }
            if masses
                .iter()
                .any(|mass| !mass.is_finite() || *mass <= 0.0 || !(1.0 / *mass).is_finite())
            {
                return Err(
                    "Verlet contact particle masses must be positive with finite inverse masses"
                        .into(),
                );
            }
        }
        let mut candidate = particles.to_vec();
        softbody::step(&mut candidate, constraints, params).map_err(|error| error.to_string())?;
        let query = self.world3d.broad_phase.as_query_pipeline(
            self.world3d.narrow_phase.query_dispatcher(),
            &self.world3d.bodies,
            &self.world3d.colliders,
            r3::QueryFilter::default().exclude_sensors(),
        );
        let mut contacted = 0;
        let mut pending_impulses: Vec<PendingVerletBodyImpulses> = Vec::new();
        for (particle_index, particle) in candidate.iter_mut().enumerate() {
            if particle.pinned {
                continue;
            }
            let particle_mass = particle_masses.map(|masses| masses[particle_index]);
            let mut velocity = [
                (particle.position[0] - particle.prev_position[0]) / params.dt,
                (particle.position[1] - particle.prev_position[1]) / params.dt,
                (particle.position[2] - particle.prev_position[2]) / params.dt,
            ];
            let mut touched = false;
            for _ in 0..4 {
                let point = r3::Vector::new(
                    particle.position[0],
                    particle.position[1],
                    particle.position[2],
                );
                let Some((collider_handle, projection)) =
                    query.project_point(point, f32::MAX, false)
                else {
                    break;
                };
                let to_surface = projection.point - point;
                let distance = to_surface.length();
                let penetration = if projection.is_inside {
                    distance + particle_radius
                } else {
                    particle_radius - distance
                };
                if penetration <= 0.0 {
                    break;
                }
                let direction = if projection.is_inside {
                    to_surface
                } else {
                    -to_surface
                };
                let direction_length = direction.length();
                if !direction_length.is_finite() || direction_length <= 1.0e-7 {
                    break;
                }
                let normal = direction / direction_length;
                let corrected = point + normal * penetration;
                particle.position = [corrected.x, corrected.y, corrected.z];

                let particle_velocity = r3::Vector::new(velocity[0], velocity[1], velocity[2]);
                let mut contact_velocity = r3::Vector::ZERO;
                let mut dynamic_body = None;
                if let Some(collider) = self.world3d.colliders.get(collider_handle) {
                    if let Some(body_handle) = collider.parent() {
                        if let Some(body) = self.world3d.bodies.get(body_handle) {
                            contact_velocity = body.velocity_at_point(projection.point);
                            if body.is_dynamic() {
                                let mass_properties = body.mass_properties();
                                let center_of_mass = mass_properties.world_com;
                                let arm = projection.point - center_of_mass;
                                let angular_normal = arm.cross(normal);
                                let angular_response =
                                    mass_properties.effective_world_inv_inertia * angular_normal;
                                let effective_inverse_mass =
                                    mass_properties.effective_inv_mass.dot(normal)
                                        + angular_normal.dot(angular_response);
                                dynamic_body = Some((
                                    body_handle,
                                    center_of_mass,
                                    mass_properties.effective_inv_mass,
                                    mass_properties.effective_world_inv_inertia,
                                    effective_inverse_mass.max(0.0),
                                ));
                            }
                        }
                    }
                }

                if let Some(mass) = particle_mass {
                    if let Some((body_handle, center_of_mass, _, _, _)) = dynamic_body {
                        if let Some(pending) = pending_impulses
                            .iter()
                            .find(|pending| pending.body == body_handle)
                        {
                            let arm = projection.point - center_of_mass;
                            contact_velocity += pending.linear_velocity_delta
                                + pending.angular_velocity_delta.cross(arm);
                        }
                    }

                    let relative_normal_speed = (particle_velocity - contact_velocity).dot(normal);
                    if relative_normal_speed < 0.0 {
                        let inverse_particle_mass = 1.0 / mass;
                        let body_inverse_mass = dynamic_body
                            .map(|(_, _, _, _, inverse_mass)| inverse_mass)
                            .unwrap_or(0.0);
                        let inverse_effective_mass = inverse_particle_mass + body_inverse_mass;
                        if inverse_effective_mass.is_finite() && inverse_effective_mass > 0.0 {
                            let impulse_magnitude = -relative_normal_speed / inverse_effective_mass;
                            let particle_impulse = normal * impulse_magnitude;
                            let updated_velocity =
                                particle_velocity + particle_impulse * inverse_particle_mass;
                            velocity = [updated_velocity.x, updated_velocity.y, updated_velocity.z];

                            if let Some((
                                body_handle,
                                center_of_mass,
                                inverse_mass,
                                inverse_inertia,
                                _,
                            )) = dynamic_body
                            {
                                let arm = projection.point - center_of_mass;
                                let body_impulse = -particle_impulse;
                                let torque_impulse = arm.cross(body_impulse);
                                let linear_velocity_delta = body_impulse * inverse_mass;
                                let angular_velocity_delta = inverse_inertia * torque_impulse;
                                if !impulse_magnitude.is_finite()
                                    || !linear_velocity_delta.is_finite()
                                    || !angular_velocity_delta.is_finite()
                                {
                                    return Err(
                                        "Verlet contact produced a non-finite rigid-body impulse"
                                            .into(),
                                    );
                                }

                                let pending = if let Some(index) = pending_impulses
                                    .iter()
                                    .position(|pending| pending.body == body_handle)
                                {
                                    &mut pending_impulses[index]
                                } else {
                                    pending_impulses.push(PendingVerletBodyImpulses {
                                        body: body_handle,
                                        linear_velocity_delta: r3::Vector::ZERO,
                                        angular_velocity_delta: r3::Vector::ZERO,
                                        impulses: Vec::new(),
                                    });
                                    pending_impulses.last_mut().expect("just inserted")
                                };
                                pending.linear_velocity_delta += linear_velocity_delta;
                                pending.angular_velocity_delta += angular_velocity_delta;
                                pending.impulses.push((body_impulse, projection.point));
                            }
                        }
                    }
                } else {
                    let normal_speed = particle_velocity.dot(normal);
                    let inward_speed = normal_speed.min(0.0);
                    let updated_velocity = particle_velocity - normal * inward_speed;
                    velocity = [updated_velocity.x, updated_velocity.y, updated_velocity.z];
                }
                particle.prev_position = [
                    particle.position[0] - velocity[0] * params.dt,
                    particle.position[1] - velocity[1] * params.dt,
                    particle.position[2] - velocity[2] * params.dt,
                ];
                touched = true;
            }
            if touched {
                contacted += 1;
            }
        }
        if candidate.iter().any(|particle| {
            particle
                .position
                .iter()
                .chain(particle.prev_position.iter())
                .any(|value| !value.is_finite())
        }) {
            return Err("Rapier contact projection produced non-finite Verlet state".into());
        }
        Ok((candidate, contacted, pending_impulses))
    }

    /// Current simulated position of an object, if it has a body.
    pub fn position_of(&self, id: &str) -> Option<Vec3> {
        let rec = self.bodies.get(*self.by_id.get(id)?)?;
        if rec.is_2d {
            let body = &self.world2d.bodies[rec.body2d?];
            let t = body.translation();
            Some(Vec3::new(t.x, t.y, 0.0))
        } else {
            let body = &self.world3d.bodies[rec.body3d?];
            let t = body.translation();
            Some(Vec3::new(t.x, t.y, t.z))
        }
    }

    /// Current linear velocity of an object, if it has a body.
    pub fn velocity_of(&self, id: &str) -> Option<Vec3> {
        let rec = self.bodies.get(*self.by_id.get(id)?)?;
        if rec.is_2d {
            let body = &self.world2d.bodies[rec.body2d?];
            let v = body.linvel();
            Some(Vec3::new(v.x, v.y, 0.0))
        } else {
            let body = &self.world3d.bodies[rec.body3d?];
            let v = body.linvel();
            Some(Vec3::new(v.x, v.y, v.z))
        }
    }

    /// Current angular velocity of an object, if it has a body.
    /// 2D bodies spin around Z only, so the result is `(0, 0, w)`;
    /// 3D bodies report the full `(wx, wy, wz)` vector (rad/s).
    /// Added for the netcode crate: a rollback snapshot must restore
    /// spin as well as linear velocity, or a rolling body resimulates
    /// differently after a restore (friction couples spin to motion).
    pub fn angular_velocity_of(&self, id: &str) -> Option<Vec3> {
        let rec = self.bodies.get(*self.by_id.get(id)?)?;
        if rec.is_2d {
            let body = &self.world2d.bodies[rec.body2d?];
            Some(Vec3::new(0.0, 0.0, body.angvel()))
        } else {
            let body = &self.world3d.bodies[rec.body3d?];
            let w = body.angvel();
            Some(Vec3::new(w.x, w.y, w.z))
        }
    }

    /// Set the linear velocity of a dynamic body (m/s), waking it up.
    /// This is the write half of [`velocity_of`](Self::velocity_of):
    /// character controllers drive bodies through this, and the
    /// [`controllers`](https://docs.rs/) crate's `PhysicsWorldSink`
    /// calls it once per frame with the controller's desired velocity.
    /// Returns `false` — and changes nothing — when the id has no body,
    /// the body is static, or the velocity contains a non-finite component.
    pub fn set_linear_velocity(&mut self, id: &str, velocity: Vec3) -> bool {
        if !finite_vec3(velocity) {
            return false;
        }
        let Some(rec) = self.record_for(id) else {
            return false;
        };
        if rec.is_static {
            return false;
        }
        if rec.is_2d {
            let Some(handle) = rec.body2d else {
                return false;
            };
            self.world2d.bodies[handle].set_linvel(r2::Vector::new(velocity.x, velocity.y), true);
        } else {
            let Some(handle) = rec.body3d else {
                return false;
            };
            self.world3d.bodies[handle]
                .set_linvel(r3::Vector::new(velocity.x, velocity.y, velocity.z), true);
        }
        true
    }

    /// Set the angular velocity of a dynamic body (rad/s), waking it
    /// up. 2D bodies use only the `z` component. The write half of
    /// [`angular_velocity_of`](Self::angular_velocity_of); the netcode
    /// crate restores spin from snapshots through this. Returns
    /// `false` — and changes nothing — when the id has no body or the
    /// body is static or the velocity contains a non-finite component.
    pub fn set_angular_velocity(&mut self, id: &str, velocity: Vec3) -> bool {
        if !finite_vec3(velocity) {
            return false;
        }
        let Some(rec) = self.record_for(id) else {
            return false;
        };
        if rec.is_static {
            return false;
        }
        if rec.is_2d {
            let Some(handle) = rec.body2d else {
                return false;
            };
            self.world2d.bodies[handle].set_angvel(velocity.z, true);
        } else {
            let Some(handle) = rec.body3d else {
                return false;
            };
            self.world3d.bodies[handle]
                .set_angvel(r3::Vector::new(velocity.x, velocity.y, velocity.z), true);
        }
        true
    }

    /// Remove a rigid body and its collider from the world, by scene
    /// object id. This is the counterpart of [`add_object`](Self::add_object):
    /// the play loop calls it when an event destroys an object, so
    /// no ghost collider survives the scene object (a destroyed
    /// crate must stop blocking the player). Rapier's own
    /// `remove_body` drops the body together with its attached
    /// collider(s); the record and its id index are removed here
    /// too, so the id can be reused by a later `add_object`.
    ///
    /// Returns `true` when a body was removed, `false` — and changes
    /// nothing — when the id has no rigid body. That includes
    /// unknown ids and FEM-only ids (tetrahedral bodies live in
    /// `soft_bodies`, not here; remove those with
    /// [`remove_tetrahedral_body`](Self::remove_tetrahedral_body)),
    /// so callers can invoke it for every destroyed id without
    /// checking first.
    pub fn remove_body(&mut self, id: &str) -> bool {
        let Some(&idx) = self.by_id.get(id) else {
            return false;
        };
        let Some(rec) = self.bodies.get(idx) else {
            return false;
        };
        // Copy the handles out first: removing from the Rapier
        // world borrows `self` mutably, which a live borrow of
        // `self.bodies` would forbid.
        let (is_2d, body2d, body3d) = (rec.is_2d, rec.body2d, rec.body3d);
        if is_2d {
            if let Some(handle) = body2d {
                self.world2d.remove_body(handle);
            }
        } else if let Some(handle) = body3d {
            self.world3d.remove_body(handle);
        }
        // Forget any remembered controller force: a later object
        // reusing this id must not inherit a force subtracted from
        // a body that no longer exists.
        self.controller_forces.remove(id);
        self.by_id.remove(id);
        // `swap_remove` moves the last record into `idx`; fix its
        // index so later lookups still find it.
        let removed = self.bodies.swap_remove(idx);
        debug_assert_eq!(removed.object_id, id);
        if idx < self.bodies.len() {
            let moved_id = self.bodies[idx].object_id.clone();
            self.by_id.insert(moved_id, idx);
        }
        true
    }

    /// Teleport a dynamic body to a new position, waking it if it
    /// was sleeping. The write half of [`position_of`](Self::position_of)
    /// for moves the simulation must keep: the play loop uses it
    /// for `MoveObject` event actions (a scene-only move would be
    /// overwritten by the next sync) and for fall respawns. Linear
    /// velocity is zeroed — a teleported body keeps no momentum
    /// from where it was, so a respawned player does not keep
    /// falling and a moved crate does not keep sliding. Rotation
    /// is untouched. For 2D bodies only `x`/`y` are used (`z` is
    /// always 0 in the 2D world, matching `position_of`).
    ///
    /// Returns `false` — and changes nothing — when the id has no
    /// body, the body is static, or the position contains a
    /// non-finite component. Static bodies are refused like the
    /// other mutators (`set_linear_velocity` et al.): moving a
    /// static platform is a scene edit, not a teleport.
    pub fn set_body_position(&mut self, id: &str, position: Vec3) -> bool {
        if !finite_vec3(position) {
            return false;
        }
        let Some(rec) = self.record_for(id) else {
            return false;
        };
        if rec.is_static {
            return false;
        }
        if rec.is_2d {
            let Some(handle) = rec.body2d else {
                return false;
            };
            let body = &mut self.world2d.bodies[handle];
            body.set_translation(r2::Vector::new(position.x, position.y), true);
            body.set_linvel(r2::Vector::ZERO, true);
        } else {
            let Some(handle) = rec.body3d else {
                return false;
            };
            let body = &mut self.world3d.bodies[handle];
            body.set_translation(r3::Vector::new(position.x, position.y, position.z), true);
            body.set_linvel(r3::Vector::ZERO, true);
        }
        true
    }

    /// Add a continuous force (N) to a dynamic body, waking it up.
    /// Rapier semantics, documented because they surprise: the force
    /// is **added** to the body's persistent user force and is applied
    /// at **every** step until it is cleared with
    /// [`reset_forces`](Self::reset_forces). A controller that issues a
    /// force once per frame must therefore reset first (the
    /// controllers crate's `PhysicsWorldSink` does exactly that), or
    /// the same force accumulates without bound. Returns `false` —
    /// and changes nothing — when the id has no body, the body is
    /// static, or the force contains a non-finite component.
    pub fn apply_force(&mut self, id: &str, force: Vec3) -> bool {
        if !finite_vec3(force) {
            return false;
        }
        let Some(rec) = self.record_for(id) else {
            return false;
        };
        if rec.is_static {
            return false;
        }
        if rec.is_2d {
            let Some(handle) = rec.body2d else {
                return false;
            };
            self.world2d.bodies[handle].add_force(r2::Vector::new(force.x, force.y), true);
        } else {
            let Some(handle) = rec.body3d else {
                return false;
            };
            self.world3d.bodies[handle].add_force(r3::Vector::new(force.x, force.y, force.z), true);
        }
        true
    }

    /// Apply an instantaneous impulse (N·s) to a dynamic body, waking
    /// it up: the velocity changes **now** by `impulse / mass`, with no
    /// step needed and nothing persisting afterwards. Returns `false`
    /// — and changes nothing — when the id has no body, the body is
    /// static, or the impulse contains a non-finite component.
    pub fn apply_impulse(&mut self, id: &str, impulse: Vec3) -> bool {
        if !finite_vec3(impulse) {
            return false;
        }
        let Some(rec) = self.record_for(id) else {
            return false;
        };
        if rec.is_static {
            return false;
        }
        if rec.is_2d {
            let Some(handle) = rec.body2d else {
                return false;
            };
            self.world2d.bodies[handle].apply_impulse(r2::Vector::new(impulse.x, impulse.y), true);
        } else {
            let Some(handle) = rec.body3d else {
                return false;
            };
            self.world3d.bodies[handle]
                .apply_impulse(r3::Vector::new(impulse.x, impulse.y, impulse.z), true);
        }
        true
    }

    /// Clear the persistent user force (and torque) previously added
    /// with [`apply_force`](Self::apply_force) on a dynamic body.
    /// Returns `false` when the id has no body or the body is static.
    pub fn reset_forces(&mut self, id: &str) -> bool {
        let Some(rec) = self.record_for(id) else {
            return false;
        };
        if rec.is_static {
            return false;
        }
        if rec.is_2d {
            let Some(handle) = rec.body2d else {
                return false;
            };
            self.world2d.bodies[handle].reset_forces(true);
        } else {
            let Some(handle) = rec.body3d else {
                return false;
            };
            self.world3d.bodies[handle].reset_forces(true);
        }
        true
    }

    /// Set the controller's force on a dynamic body, per-frame **set**
    /// semantics for the controller's own force only: the world
    /// remembers the last force applied through this method for each
    /// body and subtracts just that one before applying the new one,
    /// because Rapier user forces persist until reset — adding a
    /// controller's per-frame force on top of last frame's would
    /// accumulate without bound. Forces from other sources (an
    /// explosion applied with [`apply_force`](Self::apply_force), a
    /// script, another system) are left intact: this method never
    /// calls `reset_forces`. This is the method the controllers
    /// crate's `PhysicsWorldSink` calls; the sink itself is built
    /// fresh every frame, so the bookkeeping lives here, in the
    /// world, where it survives across sink instances.
    ///
    /// Two assumptions, both documented, not hidden. (1) One
    /// controller per body: the record is per body id, not per sink,
    /// so two controllers driving the same body fight over the slot
    /// (each subtracts the other's last force). (2) Nothing else
    /// calls `reset_forces` on a driven body between controller
    /// frames: if it does, the recorded last force is already gone
    /// from the world, and the next call subtracts a force that is
    /// not there — the body briefly feels the negative of the old
    /// controller force for one frame, until the following call
    /// corrects it.
    ///
    /// Returns `false` — and changes nothing — when the id has no
    /// body, the body is static, or the force contains a non-finite
    /// component. On a failed apply the previously subtracted force
    /// is restored, so the body is left exactly as it was.
    pub fn apply_controller_force(&mut self, id: &str, force: Vec3) -> bool {
        let last = self
            .controller_forces
            .get(id)
            .copied()
            .unwrap_or(Vec3::zero());
        if last != Vec3::zero() {
            // `apply_force` adds to the persistent user force, so a
            // negated last force subtracts it. A failure here (the
            // body vanished or is static) means there is no live
            // force to subtract; fall through and let the new apply
            // fail the same way.
            let _ = self.apply_force(id, Vec3::new(-last.x, -last.y, -last.z));
        }
        if self.apply_force(id, force) {
            if force == Vec3::zero() {
                self.controller_forces.remove(id);
            } else {
                self.controller_forces.insert(id.to_string(), force);
            }
            true
        } else if last != Vec3::zero() {
            let _ = self.apply_force(id, last);
            false
        } else {
            false
        }
    }

    /// Simulated mass of a body in kg, as computed by Rapier from its
    /// colliders' density × volume — approximately the configured
    /// `PhysicsProps::mass_kg` (the collider density is derived from
    /// it at insertion). Fixed bodies report `f32::INFINITY`: the
    /// solver treats them as infinitely heavy (effective inverse mass
    /// zero), so this reports how heavy they act, not the
    /// collider-derived number Rapier 0.36.1's `RigidBody::mass()`
    /// returns for them (which is positive and meaningless for a
    /// body that can never move). Unknown ids return `None`.
    pub fn mass(&self, id: &str) -> Option<f32> {
        let rec = self.bodies.get(*self.by_id.get(id)?)?;
        if rec.is_static {
            return Some(f32::INFINITY);
        }
        if rec.is_2d {
            Some(self.world2d.bodies[rec.body2d?].mass())
        } else {
            Some(self.world3d.bodies[rec.body3d?].mass())
        }
    }

    /// Whether a dynamic body is currently resting on something below
    /// it — "below" meaning opposite the world's gravity. True when
    /// the body has an active narrow-phase contact whose world-space
    /// normal points along "up" within 45° of it, i.e. the other body
    /// is underneath it relative to gravity. False in mid-air, and
    /// false for side-only (wall) contacts, which have a
    /// near-horizontal normal. The check reads the live narrow phase,
    /// so it reflects the contacts of the last step (before any step,
    /// nothing is in contact and this is `false`). Static bodies are
    /// never grounded (`Some(false)`); unknown ids return `None`.
    ///
    /// "Up" is `-gravity.normalized()` — the direction things fall
    /// away from. With default Earth gravity that is +Y, so the
    /// platformer jump gate works exactly as before; with sideways
    /// gravity (a wall is "down") or upside-down gravity (a ceiling
    /// is "down") the answer follows the gravity, not the world
    /// axis. At zero gravity there is no down, so it falls back to
    /// +Y: the check answers "is something below me" in world terms,
    /// which is what the platformer jump gate needs in a
    /// zero-gravity top-down scene.
    pub fn is_grounded(&self, id: &str) -> Option<bool> {
        let rec = self.bodies.get(*self.by_id.get(id)?)?;
        if rec.is_static {
            return Some(false);
        }
        let up = up_from_gravity(self.gravity);
        if rec.is_2d {
            let collider = rec.collider2d?;
            Some(self.is_grounded_2d(collider, [up.x, up.y]))
        } else {
            let collider = rec.collider3d?;
            Some(self.is_grounded_3d(collider, [up.x, up.y, up.z]))
        }
    }

    /// Grounded check for a 2D collider: any active contact pair whose
    /// manifold normal points from the other collider toward this one
    /// with an upward component above cos(45°), where "up" is the
    /// `up` vector (opposite gravity, or +Y at zero gravity).
    fn is_grounded_2d(&self, collider: r2::ColliderHandle, up: [f32; 2]) -> bool {
        // Rapier's contact normal (`local_n1`) points from collider1
        // toward collider2, in collider1's local space.
        const UP_COS: f32 = std::f32::consts::FRAC_1_SQRT_2; // cos(45°)
        for pair in self.world2d.narrow_phase.contact_pairs_with(collider) {
            if !pair.has_any_active_contact() {
                continue;
            }
            let ours_is_first = pair.collider1 == collider;
            let iso = self.world2d.colliders[pair.collider1].position();
            for manifold in pair.solver_manifolds() {
                let n = iso.transform_vector(manifold.local_n1);
                // n points from collider1 to collider2: if we are
                // collider2 it points from the other body toward us
                // (grounded when it points up); if we are collider1
                // it points from us toward the other body (grounded
                // when it points down).
                let along = if ours_is_first {
                    -(n.x * up[0] + n.y * up[1])
                } else {
                    n.x * up[0] + n.y * up[1]
                };
                if along > UP_COS {
                    return true;
                }
            }
        }
        false
    }

    /// Grounded check for a 3D collider, same rule as
    /// [`is_grounded_2d`](Self::is_grounded_2d).
    fn is_grounded_3d(&self, collider: r3::ColliderHandle, up: [f32; 3]) -> bool {
        const UP_COS: f32 = std::f32::consts::FRAC_1_SQRT_2; // cos(45°)
        for pair in self.world3d.narrow_phase.contact_pairs_with(collider) {
            if !pair.has_any_active_contact() {
                continue;
            }
            let ours_is_first = pair.collider1 == collider;
            let iso = self.world3d.colliders[pair.collider1].position();
            for manifold in pair.solver_manifolds() {
                let n = iso.transform_vector(manifold.local_n1);
                let along = if ours_is_first {
                    -(n.x * up[0] + n.y * up[1] + n.z * up[2])
                } else {
                    n.x * up[0] + n.y * up[1] + n.z * up[2]
                };
                if along > UP_COS {
                    return true;
                }
            }
        }
        false
    }

    /// Cast a ray through the 3D world and return the closest hit, if
    /// any. `origin` + `direction` (normalised here), up to
    /// `max_distance` metres. Sensors are excluded; static and dynamic
    /// colliders both count. When `exclude_id` names a body, that
    /// body's collider is skipped (so a rider's own body never blocks
    /// its own ground/look ray).
    ///
    /// This is the traversal crate's ground-following / collision
    /// query: it reads the query pipeline built from the current
    /// broad phase. The broad-phase BVH is built by the pipeline
    /// step, so rays only see colliders after at least one `step()`
    /// since the world was built or bodies were added/removed — on a
    /// fresh world they return `None` until then. Between steps the
    /// BVH reflects the last step's positions. A 2D-only world has
    /// no 3D colliders and always returns `None`. Returns `None`
    /// for non-finite inputs, a near-zero direction, or a
    /// non-positive `max_distance`.
    pub fn cast_ray_3d(
        &self,
        origin: Vec3,
        direction: Vec3,
        max_distance: f32,
        exclude_id: Option<&str>,
    ) -> Option<RayHit> {
        if !finite_vec3(origin) || !finite_vec3(direction) {
            return None;
        }
        if !max_distance.is_finite() || max_distance <= 0.0 {
            return None;
        }
        // Convert before taking the norm: squaring large but finite
        // f32 components can overflow and collapse the normalized ray
        // to zero. f64 has ample range for every finite f32 input.
        let dir_len = (direction.x as f64)
            .hypot(direction.y as f64)
            .hypot(direction.z as f64);
        if dir_len < 1e-9 {
            return None;
        }
        let mut filter = r3::QueryFilter::default().exclude_sensors();
        if let Some(exclude) = exclude_id {
            if let Some(&index) = self.by_id.get(exclude) {
                if let Some(handle) = self.bodies.get(index).and_then(|r| r.collider3d) {
                    filter = filter.exclude_collider(handle);
                }
            }
        }
        let query = self.world3d.broad_phase.as_query_pipeline(
            self.world3d.narrow_phase.query_dispatcher(),
            &self.world3d.bodies,
            &self.world3d.colliders,
            filter,
        );
        let ray = r3::Ray::new(
            r3::Vector::new(origin.x, origin.y, origin.z),
            r3::Vector::new(
                (direction.x as f64 / dir_len) as f32,
                (direction.y as f64 / dir_len) as f32,
                (direction.z as f64 / dir_len) as f32,
            ),
        );
        let (handle, hit) = query.cast_ray_and_get_normal(&ray, max_distance, true)?;
        let point = ray.point_at(hit.time_of_impact);
        let object_id = self
            .bodies
            .iter()
            .find(|rec| rec.collider3d == Some(handle))
            .map(|rec| rec.object_id.clone());
        Some(RayHit {
            distance: hit.time_of_impact,
            point: Vec3::new(point.x, point.y, point.z),
            normal: Vec3::new(hit.normal.x, hit.normal.y, hit.normal.z),
            object_id,
        })
    }

    /// Height of the ground under (`x`, `z`): casts a ray straight
    /// down from (`x`, `from_y`, `z`) and returns the first hit's y,
    /// if any. `None` means open sky below (or no 3D colliders at
    /// all). Ground above `from_y` is invisible to the ray — pass a
    /// `from_y` safely above the rider (e.g. current y + 2 m).
    /// `exclude_id` is forwarded to [`cast_ray_3d`](Self::cast_ray_3d).
    pub fn ground_height_at(
        &self,
        x: f32,
        z: f32,
        from_y: f32,
        exclude_id: Option<&str>,
    ) -> Option<f32> {
        let hit = self.cast_ray_3d(
            Vec3::new(x, from_y, z),
            Vec3::new(0.0, -1.0, 0.0),
            f32::MAX,
            exclude_id,
        )?;
        Some(hit.point.y)
    }

    /// Copy of a body's record fields (handle-sized only, no id
    /// string), so the setters can borrow `self` mutably for the
    /// Rapier world after looking the body up.
    fn record_for(&self, id: &str) -> Option<BodyRecordRef> {
        let rec = self.bodies.get(*self.by_id.get(id)?)?;
        Some(BodyRecordRef {
            is_2d: rec.is_2d,
            is_static: rec.is_static,
            body2d: rec.body2d,
            body3d: rec.body3d,
        })
    }

    /// Whether the object's Rapier body has CCD enabled — i.e. whether
    /// the `PhysicsProps.ccd` flag survived into the simulation.
    pub fn is_ccd_enabled(&self, id: &str) -> Option<bool> {
        let rec = self.bodies.get(*self.by_id.get(id)?)?;
        if rec.is_2d {
            Some(self.world2d.bodies[rec.body2d?].is_ccd_enabled())
        } else {
            Some(self.world3d.bodies[rec.body3d?].is_ccd_enabled())
        }
    }

    /// Whether the object was inserted as a static (never moves) body.
    pub fn is_static(&self, id: &str) -> Option<bool> {
        self.bodies.get(*self.by_id.get(id)?).map(|r| r.is_static)
    }

    /// The auto-collider pick that built this object's body, if it came
    /// through the auto path. `None` when the object has no body, or its
    /// body was built by the legacy `from_scene` / `add_object` path.
    pub fn collider_kind_of(&self, id: &str) -> Option<ColliderKind> {
        self.bodies.get(*self.by_id.get(id)?)?.collider_kind
    }

    /// The actual Rapier shape type in the simulation for this object
    /// (e.g. `"ball"`, `"cuboid"`, `"capsule"`, `"convex_polyhedron"`,
    /// `"trimesh"`, `"heightfield"`), or `None` when it has no body.
    /// This reports what Rapier really built — not the recorded pick —
    /// so a test can prove a `ConvexHull` is a real convex polyhedron
    /// and a `Heightfield` is (honestly) only a cuboid.
    pub fn rapier_shape_kind(&self, id: &str) -> Option<&'static str> {
        let rec = self.bodies.get(*self.by_id.get(id)?)?;
        if rec.is_2d {
            let handle = rec.collider2d?;
            let shape = self.world2d.colliders[handle].shape();
            Some(shape_type_name_2d(shape.shape_type()))
        } else {
            let handle = rec.collider3d?;
            let shape = self.world3d.colliders[handle].shape();
            Some(shape_type_name_3d(shape.shape_type()))
        }
    }

    /// Collision events collected since the last [`PhysicsWorld::take_collision_events`]
    /// call (does not drain).
    pub fn collision_events(&self) -> &[CollisionEventInfo] {
        &self.collision_events
    }

    /// Drain and return all collected collision events.
    pub fn take_collision_events(&mut self) -> Vec<CollisionEventInfo> {
        std::mem::take(&mut self.collision_events)
    }

    /// Insert one scene object into the matching Rapier world.
    /// Returns `false` when physics is disabled, the kind is unphysical
    /// (Light/Camera/Text), the id is already present, or authored numeric
    /// physics data contains a non-finite value.
    pub fn add_object(&mut self, obj: &GameObject) -> bool {
        if !obj.physics.enabled
            || self.by_id.contains_key(&obj.id)
            || self.soft_bodies.contains_key(&obj.id)
            || !valid_authored_object(obj, None)
        {
            return false;
        }
        let is_2d = match obj.kind {
            ObjectKind::Sprite2d => true,
            ObjectKind::Model3d | ObjectKind::Box3d => false,
            _ => return false,
        };
        // A Plane is an infinite half-space: it can never be dynamic.
        let is_static = obj.physics.is_static || obj.physics.shape == Shape::Plane;
        if is_2d {
            self.add_object_2d(obj, is_static)
        } else {
            self.add_object_3d(obj, is_static)
        }
    }

    fn rotation_3d(obj: &GameObject) -> r3::Vector {
        r3::Rotation::from_euler(
            r3::glamx::EulerRot::XYZ,
            obj.rotation.x,
            obj.rotation.y,
            obj.rotation.z,
        )
        .to_scaled_axis()
    }

    /// Place one object with automatic collision setup (the viewport
    /// drop path): pick its collider via [`auto_collider_for`] from
    /// `mesh` when supplied, else from kind + scale, write the pick
    /// back into the object (`auto_collider.picked`,
    /// `physics.shape = pick.to_shape()`, `physics.enabled = true`),
    /// and insert the body with the refined Rapier shape.
    /// Returns `false` — and touches nothing — when
    /// `auto_collider.enabled` is false, the kind is unphysical
    /// (Light/Camera/Text), the id is already present, or authored/mesh
    /// numeric input contains a non-finite value.
    pub fn add_object_auto(&mut self, obj: &mut GameObject, mesh: Option<&MeshInfo>) -> bool {
        if !obj.auto_collider.enabled
            || self.by_id.contains_key(&obj.id)
            || self.soft_bodies.contains_key(&obj.id)
            || !valid_authored_object(obj, mesh)
        {
            return false;
        }
        let is_2d = match obj.kind {
            ObjectKind::Sprite2d => true,
            ObjectKind::Model3d | ObjectKind::Box3d => false,
            _ => return false,
        };
        let kind = auto_collider_for(obj, mesh);
        obj.auto_collider.picked = Some(kind);
        obj.physics.shape = kind.to_shape();
        obj.physics.enabled = true;
        let is_static = obj.physics.is_static;
        if is_2d {
            self.add_object_2d_auto(obj, kind, is_static)
        } else {
            self.add_object_3d_auto(obj, kind, is_static)
        }
    }

    fn add_object_2d_auto(
        &mut self,
        obj: &GameObject,
        kind: ColliderKind,
        is_static: bool,
    ) -> bool {
        let p = &obj.physics;
        let collider = collider_builder_2d_auto(kind, obj);
        let body = if is_static {
            r2::RigidBodyBuilder::fixed()
        } else {
            r2::RigidBodyBuilder::dynamic()
                .gravity_scale(p.gravity_scale)
                .ccd_enabled(p.ccd)
        }
        .translation(r2::Vector::new(obj.position.x, obj.position.y))
        .rotation(obj.rotation.z);
        let (body_handle, collider_handle) = self.world2d.insert(body, collider);
        self.record(BodyRecord {
            object_id: obj.id.clone(),
            shape: p.shape,
            snapshot_identity: snapshot_body_identity(obj, p.shape, Some(kind), true, is_static),
            collider_kind: Some(kind),
            is_2d: true,
            is_static,
            body2d: Some(body_handle),
            collider2d: Some(collider_handle),
            body3d: None,
            collider3d: None,
        });
        true
    }

    fn add_object_3d_auto(
        &mut self,
        obj: &GameObject,
        kind: ColliderKind,
        is_static: bool,
    ) -> bool {
        let p = &obj.physics;
        let collider = collider_builder_3d_auto(kind, obj);
        let body = if is_static {
            r3::RigidBodyBuilder::fixed()
        } else {
            r3::RigidBodyBuilder::dynamic()
                .gravity_scale(p.gravity_scale)
                .ccd_enabled(p.ccd)
        }
        .translation(r3::Vector::new(
            obj.position.x,
            obj.position.y,
            obj.position.z,
        ))
        .rotation(Self::rotation_3d(obj));
        let (body_handle, collider_handle) = self.world3d.insert(body, collider);
        self.record(BodyRecord {
            object_id: obj.id.clone(),
            shape: p.shape,
            snapshot_identity: snapshot_body_identity(obj, p.shape, Some(kind), false, is_static),
            collider_kind: Some(kind),
            is_2d: false,
            is_static,
            body2d: None,
            collider2d: None,
            body3d: Some(body_handle),
            collider3d: Some(collider_handle),
        });
        true
    }

    fn add_object_2d(&mut self, obj: &GameObject, is_static: bool) -> bool {
        let p = &obj.physics;
        let s = obj.scale;
        let hx = half_extent(s.x);
        let hy = half_extent(s.y);
        let radius = half_extent(s.x.abs().max(s.y.abs()));
        let density = density_for(p.mass_kg, shape_volume_2d(p.shape, s));
        let collider = match p.shape {
            Shape::Sphere => r2::ColliderBuilder::ball(radius),
            Shape::Box => r2::ColliderBuilder::cuboid(hx, hy),
            Shape::Capsule => {
                let capsule_radius = half_extent(s.x);
                let half_height = (hy - capsule_radius).max(0.0);
                r2::ColliderBuilder::capsule_y(half_height, capsule_radius)
            }
            // No mesh data on a GameObject (only an asset path): use the
            // scale box until the importers crate supplies trimesh data.
            Shape::Mesh => r2::ColliderBuilder::cuboid(hx, hy),
            Shape::Plane => {
                r2::ColliderBuilder::new(r2::SharedShape::halfspace(r2::Vector::new(0.0, 1.0)))
            }
        }
        .friction(p.friction)
        .restitution(p.restitution)
        .density(density)
        .active_events(r2::ActiveEvents::COLLISION_EVENTS);
        let body = if is_static {
            r2::RigidBodyBuilder::fixed()
        } else {
            r2::RigidBodyBuilder::dynamic()
                .gravity_scale(p.gravity_scale)
                .ccd_enabled(p.ccd)
        }
        .translation(r2::Vector::new(obj.position.x, obj.position.y))
        .rotation(obj.rotation.z);
        let (body_handle, collider_handle) = self.world2d.insert(body, collider);
        self.record(BodyRecord {
            object_id: obj.id.clone(),
            shape: p.shape,
            snapshot_identity: snapshot_body_identity(obj, p.shape, None, true, is_static),
            collider_kind: None,
            is_2d: true,
            is_static,
            body2d: Some(body_handle),
            collider2d: Some(collider_handle),
            body3d: None,
            collider3d: None,
        });
        true
    }

    fn add_object_3d(&mut self, obj: &GameObject, is_static: bool) -> bool {
        let p = &obj.physics;
        let s = obj.scale;
        let hx = half_extent(s.x);
        let hy = half_extent(s.y);
        let hz = half_extent(s.z);
        let radius = half_extent(s.x.abs().max(s.y.abs()).max(s.z.abs()));
        let density = density_for(p.mass_kg, shape_volume_3d(p.shape, s));
        let collider = match p.shape {
            Shape::Sphere => r3::ColliderBuilder::ball(radius),
            Shape::Box => r3::ColliderBuilder::cuboid(hx, hy, hz),
            Shape::Capsule => {
                let capsule_radius = half_extent(s.x.abs().max(s.z.abs()));
                let half_height = (hy - capsule_radius).max(0.0);
                r3::ColliderBuilder::capsule_y(half_height, capsule_radius)
            }
            // See 2D note: Mesh is a scale-box approximation in v0.1.
            Shape::Mesh => r3::ColliderBuilder::cuboid(hx, hy, hz),
            Shape::Plane => {
                r3::ColliderBuilder::new(r3::SharedShape::halfspace(r3::Vector::new(0.0, 1.0, 0.0)))
            }
        }
        .friction(p.friction)
        .restitution(p.restitution)
        .density(density)
        .active_events(r3::ActiveEvents::COLLISION_EVENTS);
        let body = if is_static {
            r3::RigidBodyBuilder::fixed()
        } else {
            r3::RigidBodyBuilder::dynamic()
                .gravity_scale(p.gravity_scale)
                .ccd_enabled(p.ccd)
        }
        .translation(r3::Vector::new(
            obj.position.x,
            obj.position.y,
            obj.position.z,
        ))
        .rotation(Self::rotation_3d(obj));
        let (body_handle, collider_handle) = self.world3d.insert(body, collider);
        self.record(BodyRecord {
            object_id: obj.id.clone(),
            shape: p.shape,
            snapshot_identity: snapshot_body_identity(obj, p.shape, None, false, is_static),
            collider_kind: None,
            is_2d: false,
            is_static,
            body2d: None,
            collider2d: None,
            body3d: Some(body_handle),
            collider3d: Some(collider_handle),
        });
        true
    }

    fn record(&mut self, rec: BodyRecord) {
        self.by_id.insert(rec.object_id.clone(), self.bodies.len());
        self.bodies.push(rec);
    }

    /// Advance the simulation by `dt` seconds of game time, using the
    /// fixed timestep: `dt` accumulates and whole `timestep` ticks run,
    /// each split into `substeps` Rapier substeps. A leftover fraction
    /// smaller than one tick waits for the next call. Returns the number
    /// of fixed ticks actually executed (after the per-call catch-up cap).
    /// Returns zero without advancing if `dt` or the public timing
    /// configuration is invalid.
    pub fn step(&mut self, dt: f32) -> u64 {
        if !self.step_configuration_valid() || dt <= 0.0 || !dt.is_finite() {
            return 0;
        }
        self.accumulator += dt;
        if !self.accumulator.is_finite() {
            self.accumulator = 0.0;
            return 0;
        }
        let tick_ratio = self.accumulator as f64 / self.timestep as f64;
        let ticks = if tick_ratio >= MAX_TICKS_PER_STEP as f64 {
            MAX_TICKS_PER_STEP
        } else {
            let nearest_tick = tick_ratio.round();
            let rounding_tolerance = tick_ratio.abs().max(1.0) * f32::EPSILON as f64 * 2.0;
            if (tick_ratio - nearest_tick).abs() <= rounding_tolerance {
                nearest_tick as usize
            } else {
                tick_ratio.floor() as usize
            }
        };
        for _ in 0..ticks {
            self.accumulator = (self.accumulator - self.timestep).max(0.0);
            self.step_tick();
        }
        // If the caller stalled for far longer than the cap, drop the
        // backlog instead of spiral-of-death catch-up.
        if self.accumulator >= self.timestep {
            self.accumulator = 0.0;
        }
        ticks as u64
    }

    /// Advance exactly one fixed tick (`timestep` seconds), split into
    /// `substeps` Rapier substeps of `timestep / substeps` each.
    pub fn step_tick(&mut self) {
        if !self.step_configuration_valid() {
            return;
        }
        let substeps = self.substeps;
        let sub_dt = self.timestep / substeps as f32;
        for _ in 0..substeps {
            // 2D substep, collecting its collision events.
            let (collision_tx, collision_rx) = mpsc::channel();
            let (force_tx, _force_rx) = mpsc::channel();
            let (tear_tx, _tear_rx) = mpsc::channel();
            let collector = r2::ChannelEventCollector::new(collision_tx, force_tx, tear_tx);
            self.world2d.integration_parameters.dt = sub_dt;
            self.world2d.step_with_events(&(), &collector);
            self.drain_2d_events(&collision_rx);
            // 3D substep, collecting its collision events.
            let (collision_tx, collision_rx) = mpsc::channel();
            let (force_tx, _force_rx) = mpsc::channel();
            let (tear_tx, _tear_rx) = mpsc::channel();
            let collector = r3::ChannelEventCollector::new(collision_tx, force_tx, tear_tx);
            self.world3d.integration_parameters.dt = sub_dt;
            self.sync_tetrahedral_contact_proxies();
            self.world3d.step_with_events(&(), &collector);
            self.drain_3d_events(&collision_rx);
            self.step_tetrahedral_bodies(sub_dt);
        }
    }

    /// Push custom FEM state into Rapier immediately before a 3D substep so
    /// its deformable contact colliders follow the current mesh.
    fn sync_tetrahedral_contact_proxies(&mut self) {
        let mut errors = Vec::new();
        for (id, body) in &self.soft_bodies {
            let Some(handle) = self.soft_body_proxies.get(id).copied() else {
                errors.push((
                    id.clone(),
                    "Rapier FEM contact proxy is missing".to_string(),
                ));
                continue;
            };
            let Some(proxy) = self.world3d.soft_bodies.get_mut(handle) else {
                errors.push((
                    id.clone(),
                    "Rapier FEM contact proxy handle is invalid".to_string(),
                ));
                continue;
            };
            if proxy.num_particles() != body.nodes.len() {
                errors.push((
                    id.clone(),
                    "Rapier FEM contact proxy node count changed".to_string(),
                ));
                continue;
            }
            for (index, node) in body.nodes.iter().enumerate() {
                proxy.set_particle_position(
                    index,
                    r3::Vector::new(node.position[0], node.position[1], node.position[2]),
                );
                proxy.set_particle_velocity(
                    index,
                    r3::Vector::new(node.velocity[0], node.velocity[1], node.velocity[2]),
                );
            }
        }
        for (id, error) in errors {
            self.soft_body_errors.insert(id, error);
        }
    }

    /// Advance the custom Neo-Hookean solver for one coupled Rapier substep.
    /// The zero-elasticity proxy contributes contact-induced node deltas;
    /// the custom solver remains the sole source of elasticity and gravity.
    fn step_tetrahedral_bodies(&mut self, dt: f32) {
        if self.soft_bodies.is_empty() {
            return;
        }
        let gravity = [self.gravity.x, self.gravity.y, self.gravity.z];
        let ids: Vec<String> = self.soft_bodies.keys().cloned().collect();
        for id in ids {
            let Some(body) = self.soft_bodies.get(&id) else {
                continue;
            };
            let Some(handle) = self.soft_body_proxies.get(&id).copied() else {
                self.soft_body_errors
                    .insert(id, "Rapier FEM contact proxy is missing".into());
                continue;
            };
            let Some(proxy) = self.world3d.soft_bodies.get(handle) else {
                self.soft_body_errors
                    .insert(id, "Rapier FEM contact proxy handle is invalid".into());
                continue;
            };
            if proxy.num_particles() != body.nodes.len() {
                self.soft_body_errors
                    .insert(id, "Rapier FEM contact proxy node count changed".into());
                continue;
            }
            let contact_deltas: Vec<([f32; 3], [f32; 3])> = body
                .nodes
                .iter()
                .enumerate()
                .map(|(index, node)| {
                    let position = proxy.particle_position(index);
                    let velocity = proxy.particle_velocity(index);
                    let predicted = [
                        node.position[0] + node.velocity[0] * dt,
                        node.position[1] + node.velocity[1] * dt,
                        node.position[2] + node.velocity[2] * dt,
                    ];
                    (
                        [
                            position.x - predicted[0],
                            position.y - predicted[1],
                            position.z - predicted[2],
                        ],
                        [
                            velocity.x - node.velocity[0],
                            velocity.y - node.velocity[1],
                            velocity.z - node.velocity[2],
                        ],
                    )
                })
                .collect();
            let mut candidate = body.clone();
            let chunk_count = (dt / 0.1).ceil().max(1.0) as usize;
            let chunk_dt = dt / chunk_count as f32;
            let params = FemStepParams {
                gravity,
                dt: chunk_dt,
                ..FemStepParams::default()
            };
            if let Err(error) = (0..chunk_count).try_for_each(|_| candidate.step(&params)) {
                self.soft_body_errors.insert(id, error.to_string());
                continue;
            }
            let mut corrected_positions: Vec<[f32; 3]> =
                candidate.nodes.iter().map(|node| node.position).collect();
            let mut contact_error = None;
            for (index, (position_delta, velocity_delta)) in contact_deltas.iter().enumerate() {
                if candidate.nodes[index].pinned {
                    continue;
                }
                let node = &candidate.nodes[index];
                let velocity = [
                    node.velocity[0] + velocity_delta[0],
                    node.velocity[1] + velocity_delta[1],
                    node.velocity[2] + velocity_delta[2],
                ];
                if let Err(error) = candidate.set_velocity(index, velocity) {
                    contact_error = Some(error.to_string());
                    break;
                }
                for axis in 0..3 {
                    corrected_positions[index][axis] += position_delta[axis];
                }
            }
            if contact_error.is_none() {
                if let Err(error) = candidate.set_positions(&corrected_positions) {
                    contact_error = Some(format!("Rapier contact correction rejected: {error}"));
                }
            }
            if contact_error.is_none() {
                if let Err(error) = candidate.validate() {
                    contact_error = Some(error.to_string());
                }
            }
            if let Some(error) = contact_error {
                self.soft_body_errors.insert(id, error);
                continue;
            }
            if let Some(body) = self.soft_bodies.get_mut(&id) {
                *body = candidate;
            }
            self.soft_body_errors.remove(&id);
        }
    }

    fn drain_2d_events(&mut self, rx: &mpsc::Receiver<r2::CollisionEvent>) {
        while let Ok(event) = rx.try_recv() {
            let started = event.started();
            let (h1, h2) = match event {
                r2::CollisionEvent::Started(a, b, _) | r2::CollisionEvent::Stopped(a, b, _) => {
                    (a, b)
                }
            };
            if let Some(info) = self.event_info_2d(h1, h2, started) {
                self.collision_events.push(info);
            }
        }
    }

    fn drain_3d_events(&mut self, rx: &mpsc::Receiver<r3::CollisionEvent>) {
        while let Ok(event) = rx.try_recv() {
            let started = event.started();
            let (h1, h2) = match event {
                r3::CollisionEvent::Started(a, b, _) | r3::CollisionEvent::Stopped(a, b, _) => {
                    (a, b)
                }
            };
            if let Some(info) = self.event_info_3d(h1, h2, started) {
                self.collision_events.push(info);
            }
        }
    }

    fn event_info_2d(
        &self,
        h1: r2::ColliderHandle,
        h2: r2::ColliderHandle,
        started: bool,
    ) -> Option<CollisionEventInfo> {
        let a = self.bodies.iter().find(|r| r.collider2d == Some(h1))?;
        let b = self.bodies.iter().find(|r| r.collider2d == Some(h2))?;
        Some(CollisionEventInfo {
            a_id: a.object_id.clone(),
            b_id: b.object_id.clone(),
            a_shape: a.shape,
            b_shape: b.shape,
            handler: collision_handler_name(a.shape, b.shape)?.to_string(),
            started,
            is_2d: true,
        })
    }

    fn event_info_3d(
        &self,
        h1: r3::ColliderHandle,
        h2: r3::ColliderHandle,
        started: bool,
    ) -> Option<CollisionEventInfo> {
        let a = self.bodies.iter().find(|r| r.collider3d == Some(h1))?;
        let b = self.bodies.iter().find(|r| r.collider3d == Some(h2))?;
        Some(CollisionEventInfo {
            a_id: a.object_id.clone(),
            b_id: b.object_id.clone(),
            a_shape: a.shape,
            b_shape: b.shape,
            handler: collision_handler_name(a.shape, b.shape)?.to_string(),
            started,
            is_2d: false,
        })
    }

    /// Write simulated positions back into the scene objects (matched by
    /// id). 2D bodies also write their angle into `rotation.z`; 3D
    /// bodies write their orientation back as Euler XYZ angles.
    pub fn sync_to_scene(&self, scene: &mut Scene) {
        for obj in &mut scene.objects {
            let Some(&idx) = self.by_id.get(&obj.id) else {
                continue;
            };
            let Some(rec) = self.bodies.get(idx) else {
                continue;
            };
            if rec.is_2d {
                if let Some(handle) = rec.body2d {
                    let body = &self.world2d.bodies[handle];
                    let t = body.translation();
                    obj.position = Vec3::new(t.x, t.y, obj.position.z);
                    obj.rotation.z = body.rotation().angle();
                }
            } else if let Some(handle) = rec.body3d {
                let body = &self.world3d.bodies[handle];
                let t = body.translation();
                obj.position = Vec3::new(t.x, t.y, t.z);
                let (rx, ry, rz) = body.rotation().to_euler(r3::glamx::EulerRot::XYZ);
                obj.rotation = Vec3::new(rx, ry, rz);
            }
        }
    }

    /// Serialize both Rapier worlds (2D + 3D) to one JSON string.
    ///
    /// This is the snapshot the netcode crate's rollback restores are
    /// built on. Rapier 0.36's `serde-serialize` support serializes
    /// the bodies, colliders, islands (sleep state), broad-phase, and
    /// narrow-phase contact manifolds **including the warm-start
    /// impulses** — so a restore is bit-exact, unlike rebuilding the
    /// world from the scene (which loses the solver's warm-start state
    /// and makes resimulation after ground contact diverge in the last
    /// float bits; proven by the netcode two-instance proof). Only the
    /// workspace-only pipelines (physics/collision pipeline, CCD
    /// solver) are skipped by Rapier's own serde impls — they are
    /// rebuilt fresh on deserialize, which is their designed state.
    ///
    /// Body/collider handles are preserved by the serialization (the
    /// arenas serialize whole), so this world's `BodyRecord`s stay
    /// valid after a restore. `serde_json` round-trips f32 exactly
    /// (ryu shortest-representation), so the bytes are deterministic
    /// for a given world state.
    ///
    /// Fails only when the world holds non-finite floats (a physics
    /// explosion — serde_json refuses NaN/infinity). The netcode
    /// adapter falls back to a positions+velocities snapshot then.
    pub fn snapshot_worlds_json(&self) -> Result<String, String> {
        let snapshot = PhysicsSnapshotRef {
            version: 2,
            topology: self.snapshot_topology(),
            world2d: &self.world2d,
            world3d: &self.world3d,
            soft_bodies: &self.soft_bodies,
            soft_body_proxies: &self.soft_body_proxies,
            controller_forces: &self.controller_forces,
        };
        serde_json::to_string(&snapshot).map_err(|e| e.to_string())
    }

    /// Restore both Rapier worlds from [`snapshot_worlds_json`](Self::snapshot_worlds_json).
    /// The engine-level records (`BodyRecord`s, `by_id`) are kept as
    /// they are — handles survive the round-trip — but the transient
    /// collision-event queue is cleared (its events belong to the
    /// discarded timeline) and `gravity` is re-read from the restored
    /// 3D world. The last-controller-force map is restored with the
    /// worlds, so the next controller frame subtracts the force the
    /// snapshotted timeline actually had. The snapshot's version, body identities, collider choices,
    /// and authored physics settings must match this world; mismatch is
    /// rejected before any state is changed. The accumulator is untouched
    /// (the rollback adapter steps with `step_tick`, never the accumulator
    /// path).
    pub fn restore_worlds_json(&mut self, json: &str) -> Result<(), String> {
        let snapshot: PhysicsSnapshotOwned =
            serde_json::from_str(json).map_err(|e| e.to_string())?;
        if snapshot.version != 2 {
            return Err(format!(
                "unsupported physics snapshot version {}",
                snapshot.version
            ));
        }
        if snapshot.topology != self.snapshot_topology() {
            return Err("physics snapshot body topology does not match this world".into());
        }
        self.validate_snapshot_worlds(
            &snapshot.world2d,
            &snapshot.world3d,
            &snapshot.soft_body_proxies,
        )?;
        self.validate_snapshot_soft_bodies(&snapshot.soft_bodies)?;
        self.validate_snapshot_soft_body_proxies(
            &snapshot.soft_bodies,
            &snapshot.soft_body_proxies,
            &snapshot.world3d,
        )?;
        let world2d = snapshot.world2d;
        let world3d = snapshot.world3d;
        let soft_bodies = snapshot.soft_bodies;
        let soft_body_proxies = snapshot.soft_body_proxies;
        let controller_forces = snapshot.controller_forces;
        let g = world3d.gravity;
        self.world2d = world2d;
        self.world3d = world3d;
        self.soft_bodies = soft_bodies;
        self.soft_body_proxies = soft_body_proxies;
        self.controller_forces = controller_forces;
        self.soft_body_errors.clear();
        self.gravity = Vec3::new(g.x, g.y, g.z);
        self.collision_events.clear();
        Ok(())
    }

    fn step_configuration_valid(&self) -> bool {
        self.timestep.is_finite()
            && self.timestep > 0.0
            && self.timestep <= 1.0
            && self.substeps > 0
            && self.substeps <= MAX_SUBSTEPS_PER_TICK
            && (self.timestep / self.substeps as f32).is_finite()
            && self.timestep / self.substeps as f32 > 0.0
    }

    fn snapshot_topology(&self) -> Vec<SnapshotBodyIdentity> {
        self.bodies
            .iter()
            .map(|record| record.snapshot_identity.clone())
            .collect()
    }

    fn validate_snapshot_worlds(
        &self,
        world2d: &r2::PhysicsWorld,
        world3d: &r3::PhysicsWorld,
        soft_body_proxies: &BTreeMap<String, r3::SoftBodyHandle>,
    ) -> Result<(), String> {
        let count_2d = self.bodies.iter().filter(|record| record.is_2d).count();
        let count_3d = self.bodies.len() - count_2d;
        if world2d.bodies.len() != count_2d
            || world2d.colliders.len() != count_2d
            || world3d.bodies.len() != count_3d + soft_body_proxies.len()
            || world3d.colliders.len() != count_3d + soft_body_proxies.len()
            || world3d.soft_bodies.len() != soft_body_proxies.len()
        {
            return Err("physics snapshot body/collider counts do not match this world".into());
        }
        for record in &self.bodies {
            let handles_exist = if record.is_2d {
                record
                    .body2d
                    .is_some_and(|handle| world2d.bodies.get(handle).is_some())
                    && record
                        .collider2d
                        .is_some_and(|handle| world2d.colliders.get(handle).is_some())
            } else {
                record
                    .body3d
                    .is_some_and(|handle| world3d.bodies.get(handle).is_some())
                    && record
                        .collider3d
                        .is_some_and(|handle| world3d.colliders.get(handle).is_some())
            };
            if !handles_exist {
                return Err("physics snapshot handles do not match this world's records".into());
            }
        }
        Ok(())
    }

    fn validate_snapshot_soft_body_proxies(
        &self,
        snapshot_bodies: &BTreeMap<String, TetrahedralBody>,
        proxies: &BTreeMap<String, r3::SoftBodyHandle>,
        world3d: &r3::PhysicsWorld,
    ) -> Result<(), String> {
        if proxies.len() != snapshot_bodies.len() || proxies.keys().ne(snapshot_bodies.keys()) {
            return Err("physics snapshot FEM contact-proxy IDs do not match FEM bodies".into());
        }
        let mut handles = HashSet::new();
        for (id, handle) in proxies {
            if !handles.insert(*handle) {
                return Err(format!(
                    "physics snapshot FEM contact proxy handle for '{id}' is duplicated"
                ));
            }
            let Some(proxy) = world3d.soft_bodies.get(*handle) else {
                return Err(format!(
                    "physics snapshot FEM contact proxy for '{id}' is missing from Rapier"
                ));
            };
            let body = &snapshot_bodies[id];
            if proxy.num_particles() != body.nodes.len()
                || proxy.cells().len() != body.tetrahedra.len()
            {
                return Err(format!(
                    "physics snapshot FEM contact proxy topology for '{id}' does not match"
                ));
            }
        }
        Ok(())
    }

    fn validate_snapshot_soft_bodies(
        &self,
        snapshot: &BTreeMap<String, TetrahedralBody>,
    ) -> Result<(), String> {
        if snapshot.len() != self.soft_bodies.len() {
            return Err("physics snapshot FEM body count does not match this world".into());
        }
        for (id, snapshot_body) in snapshot {
            let Some(current) = self.soft_bodies.get(id) else {
                return Err(format!(
                    "physics snapshot FEM body '{id}' is not in this world"
                ));
            };
            if current.rest_positions != snapshot_body.rest_positions
                || current.tetrahedra != snapshot_body.tetrahedra
                || current.material != snapshot_body.material
            {
                return Err(format!(
                    "physics snapshot FEM topology or material for '{id}' does not match this world"
                ));
            }
            snapshot_body
                .validate()
                .map_err(|error| format!("invalid FEM body '{id}' in physics snapshot: {error}"))?;
        }
        Ok(())
    }
}

/// Density (mass / volume) for a collider so the simulated mass matches
/// `PhysicsProps.mass_kg`. Falls back to density 1.0 for degenerate input.
fn density_for(mass_kg: f32, volume: f32) -> f32 {
    if mass_kg > 0.0 && volume > 0.0 && volume.is_finite() {
        let density = mass_kg / volume;
        if density.is_finite() && density > 0.0 {
            density
        } else {
            1.0
        }
    } else {
        1.0
    }
}

fn shape_volume_3d(shape: Shape, scale: Vec3) -> f32 {
    let hx = half_extent(scale.x);
    let hy = half_extent(scale.y);
    let hz = half_extent(scale.z);
    let r = half_extent(scale.x.abs().max(scale.y.abs()).max(scale.z.abs()));
    match shape {
        Shape::Sphere => 4.0 / 3.0 * std::f32::consts::PI * r * r * r,
        Shape::Box | Shape::Mesh | Shape::Plane => 8.0 * hx * hy * hz,
        Shape::Capsule => {
            let capsule_radius = half_extent(scale.x.abs().max(scale.z.abs()));
            let cyl_len = 2.0 * (hy - capsule_radius).max(0.0);
            std::f32::consts::PI * capsule_radius * capsule_radius * cyl_len
                + 4.0 / 3.0
                    * std::f32::consts::PI
                    * capsule_radius
                    * capsule_radius
                    * capsule_radius
        }
    }
}

fn shape_volume_2d(shape: Shape, scale: Vec3) -> f32 {
    let hx = half_extent(scale.x);
    let hy = half_extent(scale.y);
    let r = half_extent(scale.x.abs().max(scale.y.abs()));
    match shape {
        Shape::Sphere => std::f32::consts::PI * r * r,
        Shape::Box | Shape::Mesh | Shape::Plane => 4.0 * hx * hy,
        Shape::Capsule => {
            let capsule_radius = half_extent(scale.x);
            let cyl_len = 2.0 * (hy - capsule_radius).max(0.0);
            2.0 * capsule_radius * cyl_len + std::f32::consts::PI * capsule_radius * capsule_radius
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_core::{
        ColliderKind, FrameGenMode, GameObject, MeshInfo, ObjectKind, PhysicsProps, QualityMode,
        Scene, Shape, Vec3,
    };
    use softbody::NeoHookeanMaterial;
    use std::collections::HashMap;

    fn scene_with(objects: Vec<GameObject>) -> Scene {
        Scene {
            name: "Test".to_string(),
            objects,
            events: vec![],
            active_camera_id: None,
            background: [0.0, 0.0, 0.0],
            lighting_quality: QualityMode::Auto,
            frame_gen: FrameGenMode::Auto,
            respawn_point: None,
        }
    }

    // Helpers build objects via the engine-core constructors and then
    // mutate fields, instead of struct literals: engine-core gains
    // fields in parallel (e.g. `light`, `material`), and literals
    // would break every time it does.
    fn ground_3d() -> GameObject {
        let mut g = GameObject::model_3d("ground", "Ground", "");
        g.kind = ObjectKind::Box3d;
        g.asset = None;
        g.position = Vec3::new(0.0, -0.5, 0.0);
        g.scale = Vec3::new(20.0, 1.0, 20.0);
        g.physics.enabled = true;
        g.physics.is_static = true;
        g.physics.shape = Shape::Box;
        g.physics.friction = 0.8;
        g
    }

    fn falling_box_3d() -> GameObject {
        let mut b = GameObject::model_3d("box", "Box", "");
        b.kind = ObjectKind::Box3d;
        b.asset = None;
        b.position = Vec3::new(0.0, 5.0, 0.0);
        b.scale = Vec3::new(1.0, 1.0, 1.0);
        b.physics = PhysicsProps {
            enabled: true,
            is_static: false,
            mass_kg: 2.0,
            friction: 0.5,
            restitution: 0.0,
            gravity_scale: 1.0,
            ccd: true,
            shape: Shape::Box,
        };
        b
    }

    fn ground_2d() -> GameObject {
        let mut g = ground_3d();
        g.id = "ground2d".to_string();
        g.kind = ObjectKind::Sprite2d;
        g.scale = Vec3::new(20.0, 1.0, 1.0);
        g
    }

    fn falling_box_2d() -> GameObject {
        let mut b = falling_box_3d();
        b.id = "box2d".to_string();
        b.kind = ObjectKind::Sprite2d;
        b
    }

    fn step_seconds(world: &mut PhysicsWorld, seconds: f32) {
        let ticks = (seconds / world.timestep).round() as usize;
        for _ in 0..ticks {
            world.step(world.timestep);
        }
    }

    fn speed(v: Vec3) -> f32 {
        (v.x * v.x + v.y * v.y + v.z * v.z).sqrt()
    }

    fn tetrahedral_body() -> TetrahedralBody {
        let material = NeoHookeanMaterial::new(1_000.0, 0.25, 1.0).expect("valid material");
        TetrahedralBody::new(
            vec![
                [0.0, 5.0, 0.0],
                [1.0, 5.0, 0.0],
                [0.0, 6.0, 0.0],
                [0.0, 5.0, 1.0],
            ],
            vec![[0, 1, 2, 3]],
            material,
        )
        .expect("valid tetrahedron")
    }

    #[test]
    fn physics_world_owns_steps_and_exposes_fem_surface_data() {
        let mut world = PhysicsWorld::new();
        let body = tetrahedral_body();
        let initial_positions: Vec<_> = body.nodes.iter().map(|node| node.position).collect();
        world
            .add_tetrahedral_body("fem-object", body)
            .expect("add FEM body");

        assert_eq!(world.tetrahedral_body_count(), 1);
        assert_eq!(world.body_count(), 0, "FEM is not a Rapier rigid body");
        let surface = world
            .deformed_surface_mesh("fem-object")
            .expect("surface extraction")
            .expect("known FEM body");
        assert_eq!(surface.positions.len(), 4);
        assert_eq!(surface.indices.len(), 12);

        world.step_tick();
        let body = world.tetrahedral_body("fem-object").expect("owned body");
        assert!(body
            .nodes
            .iter()
            .zip(initial_positions)
            .all(|(node, initial)| node.position[1] < initial[1]));
        assert_eq!(world.tetrahedral_body_step_error("fem-object"), None);
    }

    #[test]
    fn convex_surface_fem_uses_rapier_contacts_and_removes_its_proxy() {
        let mut world = PhysicsWorld::from_scene(&scene_with(vec![ground_3d()]));
        world.set_gravity(Vec3::zero());
        let material = NeoHookeanMaterial::new(1_000.0, 0.3, 1.0).expect("valid material");
        world
            .add_tetrahedral_surface(
                "convex-fem",
                vec![
                    [0.0, 0.03, 0.0],
                    [0.5, 0.03, 0.0],
                    [0.0, 0.03, 0.5],
                    [0.0, 0.53, 0.0],
                ],
                vec![[0, 2, 1], [0, 1, 3], [0, 3, 2], [1, 2, 3]],
                material,
            )
            .expect("convex surface insertion");
        for node in &mut world.tetrahedral_body_mut("convex-fem").unwrap().nodes {
            node.velocity = [0.0, -2.0, 0.0];
        }
        assert_eq!(world.tetrahedral_body_count(), 1);
        assert_eq!(world.world3d.soft_bodies.len(), 1);
        assert_eq!(world.world3d.bodies.len(), 2, "ground plus proxy root");
        assert_eq!(
            world.world3d.colliders.len(),
            2,
            "ground plus soft boundary"
        );

        for _ in 0..12 {
            world.step_tick();
        }
        let body = world.tetrahedral_body("convex-fem").unwrap();
        let minimum_y = body
            .nodes
            .iter()
            .map(|node| node.position[1])
            .fold(f32::INFINITY, f32::min);
        assert!(
            minimum_y > -0.05,
            "FEM surface passed through ground: {minimum_y}"
        );
        assert_eq!(world.tetrahedral_body_step_error("convex-fem"), None);

        assert!(world.remove_tetrahedral_body("convex-fem").is_some());
        assert_eq!(world.tetrahedral_body_count(), 0);
        assert!(world.soft_body_proxies.is_empty());
        assert!(world.world3d.soft_bodies.is_empty());
        assert_eq!(world.world3d.bodies.len(), 1, "only ground remains");
        assert_eq!(world.world3d.colliders.len(), 1, "only ground remains");
    }

    #[test]
    fn star_shaped_concave_surface_is_owned_and_render_extractable() {
        let mut world = PhysicsWorld::new();
        world.set_gravity(Vec3::zero());
        let material = NeoHookeanMaterial::new(1_000.0, 0.3, 1.0).expect("valid material");
        world
            .add_star_shaped_tetrahedral_surface(
                "concave-fem",
                vec![
                    [-1.0, -1.0, 0.0],
                    [1.0, -1.0, 0.0],
                    [1.0, 1.0, 0.0],
                    [-1.0, 1.0, 0.0],
                    [-1.0, -1.0, 1.0],
                    [1.0, -1.0, 1.0],
                    [1.0, 1.0, 1.0],
                    [-1.0, 1.0, 1.0],
                    [0.0, 0.0, 0.55],
                ],
                vec![
                    [0, 2, 1],
                    [0, 3, 2],
                    [0, 1, 5],
                    [0, 5, 4],
                    [1, 2, 6],
                    [1, 6, 5],
                    [2, 3, 7],
                    [2, 7, 6],
                    [3, 0, 4],
                    [3, 4, 7],
                    [4, 5, 8],
                    [5, 6, 8],
                    [6, 7, 8],
                    [7, 4, 8],
                ],
                [0.0, 0.0, 0.2],
                material,
            )
            .expect("closed concave star-shaped surface should tetrahedralize");

        let body = world
            .tetrahedral_body("concave-fem")
            .expect("owned FEM body");
        assert_eq!(body.tetrahedra.len(), 14);
        assert_eq!(
            world.world3d.soft_bodies.len(),
            1,
            "Rapier contact proxy installed"
        );
        let surface = world
            .deformed_surface_mesh("concave-fem")
            .unwrap()
            .expect("deformed surface available to renderer");
        assert_eq!(surface.indices.len(), 14 * 3);
        world.step_tick();
        assert_eq!(world.tetrahedral_body_step_error("concave-fem"), None);
    }

    #[test]
    fn verlet_particles_project_out_of_rapier_ground_geometry() {
        let mut world = PhysicsWorld::from_scene(&scene_with(vec![ground_3d()]));
        world.set_gravity(Vec3::zero());
        world.step_tick();

        let mut particles = vec![Particle::new([0.0, -0.05, 0.0], false)];
        particles[0].prev_position[1] = 0.05;
        let params = SolverParams {
            gravity: [0.0; 3],
            wind: [0.0; 3],
            damping: 0.0,
            iterations: 4,
            dt: world.timestep,
        };
        let contacts = world
            .step_verlet_with_contacts(&mut particles, &[], &params, 0.1)
            .expect("Verlet contact projection");
        assert_eq!(contacts, 1);
        assert!(particles[0].position[1] >= 0.099);
        assert_eq!(particles[0].prev_position, particles[0].position);

        let before = particles.clone();
        assert!(world
            .step_verlet_with_contacts(&mut particles, &[], &params, 0.0)
            .is_err());
        assert_eq!(
            particles, before,
            "invalid contact inputs are transactional"
        );
    }

    #[test]
    fn two_way_verlet_contact_transfers_momentum_and_off_center_angular_impulse() {
        let mut body = falling_box_3d();
        body.position = Vec3::zero();
        body.physics.mass_kg = 2.0;
        let mut world = PhysicsWorld::from_scene(&scene_with(vec![body]));
        world.set_gravity(Vec3::zero());
        world.step_tick();

        let dt = world.timestep;
        let mut particles = vec![Particle::new([0.25, -0.55, 0.0], false)];
        particles[0].prev_position[1] -= 2.0 * dt;
        let params = SolverParams {
            gravity: [0.0; 3],
            wind: [0.0; 3],
            damping: 0.0,
            iterations: 4,
            dt,
        };

        let contacts = world
            .step_verlet_with_two_way_contacts(&mut particles, &[], &params, 0.1, &[1.0])
            .expect("two-way Verlet contact");
        assert_eq!(contacts, 1);

        let particle_velocity_y = (particles[0].position[1] - particles[0].prev_position[1]) / dt;
        let body_velocity = world.velocity_of("box").expect("dynamic body velocity");
        let body_angular_velocity = world
            .angular_velocity_of("box")
            .expect("dynamic body angular velocity");
        assert!(
            body_velocity.y > 0.1,
            "dynamic body did not receive the reaction impulse: {body_velocity:?}"
        );
        assert!(
            body_angular_velocity.z > 0.0,
            "off-center impact did not create the expected spin: {body_angular_velocity:?}"
        );
        let total_y_momentum = particle_velocity_y + 2.0 * body_velocity.y;
        assert!(
            (total_y_momentum - 2.0).abs() < 0.02,
            "normal momentum was not exchanged consistently: {total_y_momentum}"
        );
        assert!(particle_velocity_y < 2.0);
    }

    #[test]
    fn two_way_verlet_rejects_invalid_masses_transactionally_and_skips_pinned_nodes() {
        let mut body = falling_box_3d();
        body.position = Vec3::zero();
        let mut world = PhysicsWorld::from_scene(&scene_with(vec![body]));
        world.set_gravity(Vec3::zero());
        world.step_tick();
        let params = SolverParams {
            gravity: [0.0; 3],
            wind: [0.0; 3],
            damping: 0.0,
            iterations: 4,
            dt: world.timestep,
        };
        let mut particles = vec![Particle::new([0.0, -0.55, 0.0], false)];
        particles[0].prev_position[1] -= 2.0 * world.timestep;
        let before = particles.clone();
        assert!(world
            .step_verlet_with_two_way_contacts(&mut particles, &[], &params, 0.1, &[0.0])
            .is_err());
        assert_eq!(
            particles, before,
            "invalid masses must not advance Verlet state"
        );
        assert_eq!(world.velocity_of("box"), Some(Vec3::zero()));

        particles[0].pinned = true;
        assert_eq!(
            world
                .step_verlet_with_two_way_contacts(&mut particles, &[], &params, 0.1, &[1.0])
                .expect("pinned particle step"),
            0
        );
        assert_eq!(world.velocity_of("box"), Some(Vec3::zero()));
    }

    #[test]
    fn rigid_and_fem_bodies_share_a_unique_scene_id_namespace() {
        let mut world = PhysicsWorld::new();
        world
            .add_tetrahedral_body("box", tetrahedral_body())
            .expect("add FEM body");
        assert!(!world.add_object(&falling_box_3d()));

        let mut world = PhysicsWorld::new();
        assert!(world.add_object(&falling_box_3d()));
        assert!(world
            .add_tetrahedral_body("box", tetrahedral_body())
            .is_err());
    }

    #[test]
    fn defaults_are_earth_gravity_60hz_4_substeps() {
        let w = PhysicsWorld::new();
        assert_eq!(w.gravity, Vec3::new(0.0, -9.81, 0.0));
        assert!((w.timestep - 1.0 / 60.0).abs() < f32::EPSILON);
        assert_eq!(w.substeps, 4);
        assert_eq!(w.body_count(), 0);
    }

    #[test]
    fn accumulator_counts_whole_ticks_without_f32_frame_drift() {
        let mut world = PhysicsWorld::new();
        assert_eq!(world.step(0.5), 30);

        let mut world = PhysicsWorld::new();
        assert_eq!(world.step(DEFAULT_TIMESTEP / 2.0), 0);
        assert_eq!(world.step(DEFAULT_TIMESTEP / 2.0), 1);

        let mut world = PhysicsWorld::new();
        assert_eq!(
            world.step(DEFAULT_TIMESTEP * 1_000.0),
            MAX_TICKS_PER_STEP as u64
        );
    }

    #[test]
    fn invalid_public_timing_configuration_does_not_advance_world() {
        let scene = scene_with(vec![falling_box_3d()]);
        for (timestep, substeps) in [
            (0.0, DEFAULT_SUBSTEPS),
            (-0.01, DEFAULT_SUBSTEPS),
            (f32::NAN, DEFAULT_SUBSTEPS),
            (f32::INFINITY, DEFAULT_SUBSTEPS),
            (f32::MAX, DEFAULT_SUBSTEPS),
            (DEFAULT_TIMESTEP, 0),
            (DEFAULT_TIMESTEP, MAX_SUBSTEPS_PER_TICK + 1),
        ] {
            let mut world = PhysicsWorld::from_scene(&scene);
            world.timestep = timestep;
            world.substeps = substeps;
            let before = world.position_of("box");
            assert_eq!(world.step(DEFAULT_TIMESTEP), 0);
            world.step_tick();
            assert_eq!(world.position_of("box"), before);
        }
    }

    #[test]
    fn from_scene_routes_2d_and_3d() {
        let scene = scene_with(vec![falling_box_2d(), falling_box_3d(), ground_3d()]);
        let w = PhysicsWorld::from_scene(&scene);
        assert_eq!(w.body_count_2d(), 1);
        assert_eq!(w.body_count_3d(), 2);
        assert_eq!(w.body_count(), 3);
    }

    #[test]
    fn three_d_bodies_start_at_authored_rotation_and_sync_simulated_rotation() {
        let authored = Vec3::new(0.31, -0.47, 0.82);
        let mut object = falling_box_3d();
        object.rotation = authored;
        let mut world = PhysicsWorld::from_scene(&scene_with(vec![object.clone()]));
        let record = world
            .bodies
            .iter()
            .find(|r| r.object_id == object.id)
            .unwrap();
        let handle = record.body3d.unwrap();
        let actual = world.world3d.bodies[handle]
            .rotation()
            .to_euler(r3::glamx::EulerRot::XYZ);
        assert!((actual.0 - authored.x).abs() < 1e-5);
        assert!((actual.1 - authored.y).abs() < 1e-5);
        assert!((actual.2 - authored.z).abs() < 1e-5);

        let simulated = Vec3::new(-0.22, 0.36, -1.14);
        world.world3d.bodies[handle].set_rotation(
            r3::Rotation::from_euler(
                r3::glamx::EulerRot::XYZ,
                simulated.x,
                simulated.y,
                simulated.z,
            ),
            true,
        );
        let mut scene = scene_with(vec![object]);
        world.sync_to_scene(&mut scene);
        let synced = scene.objects[0].rotation;
        assert!((synced.x - simulated.x).abs() < 1e-5);
        assert!((synced.y - simulated.y).abs() < 1e-5);
        assert!((synced.z - simulated.z).abs() < 1e-5);
    }

    #[test]
    fn dynamic_box_3d_dropped_lands_and_rests_on_ground() {
        let scene = scene_with(vec![ground_3d(), falling_box_3d()]);
        let mut w = PhysicsWorld::from_scene(&scene);
        step_seconds(&mut w, 3.0);
        let pos = w.position_of("box").expect("box body");
        // Ground top is y=0, box half-height 0.5 -> rest y ~= 0.5.
        assert!(
            (pos.y - 0.5).abs() < 0.06,
            "box rest y={} (expected ~0.5)",
            pos.y
        );
        assert!(pos.x.abs() < 0.05, "box drifted in x: {}", pos.x);
        let vel = w.velocity_of("box").expect("box velocity");
        assert!(
            speed(vel) < 0.1,
            "box still moving at rest: speed={}",
            speed(vel)
        );
    }

    #[test]
    fn dynamic_box_2d_dropped_lands_and_rests_on_ground() {
        let scene = scene_with(vec![ground_2d(), falling_box_2d()]);
        let mut w = PhysicsWorld::from_scene(&scene);
        step_seconds(&mut w, 3.0);
        let pos = w.position_of("box2d").expect("box2d body");
        assert!(
            (pos.y - 0.5).abs() < 0.06,
            "2D box rest y={} (expected ~0.5)",
            pos.y
        );
        let vel = w.velocity_of("box2d").expect("box2d velocity");
        assert!(speed(vel) < 0.1, "2D box still moving: {}", speed(vel));
    }

    #[test]
    fn static_objects_never_move() {
        let mut floating = ground_3d();
        floating.id = "floater".to_string();
        floating.position = Vec3::new(0.0, 3.0, 0.0);
        let scene = scene_with(vec![floating]);
        let mut w = PhysicsWorld::from_scene(&scene);
        assert_eq!(w.is_static("floater"), Some(true));
        step_seconds(&mut w, 2.0);
        let pos = w.position_of("floater").expect("floater body");
        assert_eq!(pos, Vec3::new(0.0, 3.0, 0.0));
    }

    #[test]
    fn zero_gravity_means_no_fall() {
        let scene = scene_with(vec![falling_box_3d()]);
        let mut w = PhysicsWorld::from_scene(&scene);
        w.set_gravity(Vec3::zero());
        step_seconds(&mut w, 1.0);
        let pos = w.position_of("box").expect("box body");
        assert!(
            (pos.y - 5.0).abs() < 0.001,
            "box moved under zero gravity: y={}",
            pos.y
        );
    }

    #[test]
    fn sphere_falling_onto_box_produces_dispatched_collision_event() {
        let mut platform = ground_3d();
        platform.id = "platform".to_string();
        platform.position = Vec3::new(0.0, 0.5, 0.0);
        platform.scale = Vec3::new(2.0, 1.0, 2.0);
        let mut sphere = falling_box_3d();
        sphere.id = "ball".to_string();
        sphere.physics.shape = Shape::Sphere;
        sphere.position = Vec3::new(0.0, 3.0, 0.0);
        let scene = scene_with(vec![platform, sphere]);
        let mut w = PhysicsWorld::from_scene(&scene);
        step_seconds(&mut w, 2.0);
        let events = w.take_collision_events();
        let hit = events.iter().find(|e| {
            e.started
                && ((e.a_id == "ball" && e.b_id == "platform")
                    || (e.a_id == "platform" && e.b_id == "ball"))
        });
        assert!(
            hit.is_some(),
            "no Started event between ball and platform; events={events:?}"
        );
        let hit = hit.unwrap();
        assert_eq!(hit.handler, "collide_sphere_box");
        assert!(!hit.is_2d);
        // Sphere radius 0.5 rests on platform top y=1.0 -> y ~= 1.5.
        let pos = w.position_of("ball").expect("ball body");
        assert!(
            (pos.y - 1.5).abs() < 0.08,
            "ball rest y={} (expected ~1.5)",
            pos.y
        );
    }

    #[test]
    fn overlapping_sphere_and_box_produce_collision_event() {
        // Sphere spawned dead-centre inside the static box: the narrow
        // phase must still report the contact starting.
        let mut platform = ground_3d();
        platform.id = "platform".to_string();
        platform.position = Vec3::new(0.0, 0.5, 0.0);
        platform.scale = Vec3::new(2.0, 1.0, 2.0);
        let mut sphere = falling_box_3d();
        sphere.id = "ball".to_string();
        sphere.physics.shape = Shape::Sphere;
        sphere.position = Vec3::new(0.0, 0.5, 0.0);
        let scene = scene_with(vec![platform, sphere]);
        let mut w = PhysicsWorld::from_scene(&scene);
        step_seconds(&mut w, 0.25);
        let events = w.take_collision_events();
        assert!(
            events.iter().any(|e| e.started
                && ((e.a_id == "ball" && e.b_id == "platform")
                    || (e.a_id == "platform" && e.b_id == "ball"))),
            "no Started event for overlapping pair; events={events:?}"
        );
    }

    #[test]
    fn ccd_flag_is_respected_per_body() {
        let mut fast = falling_box_3d();
        fast.id = "fast".to_string();
        fast.physics.ccd = true;
        let mut slow = falling_box_3d();
        slow.id = "slow".to_string();
        slow.position = Vec3::new(3.0, 5.0, 0.0);
        slow.physics.ccd = false;
        let scene = scene_with(vec![fast, slow]);
        let w = PhysicsWorld::from_scene(&scene);
        assert_eq!(w.is_ccd_enabled("fast"), Some(true));
        assert_eq!(w.is_ccd_enabled("slow"), Some(false));
    }

    #[test]
    fn dispatch_registry_covers_required_pairs_and_is_symmetric() {
        assert_eq!(
            collision_handler_name(Shape::Sphere, Shape::Box),
            Some("collide_sphere_box")
        );
        assert_eq!(
            collision_handler_name(Shape::Box, Shape::Sphere),
            Some("collide_sphere_box")
        );
        assert_eq!(
            collision_handler_name(Shape::Sphere, Shape::Sphere),
            Some("collide_sphere_sphere")
        );
        assert_eq!(
            collision_handler_name(Shape::Box, Shape::Box),
            Some("collide_box_box")
        );
        assert_eq!(
            collision_handler_name(Shape::Sphere, Shape::Mesh),
            Some("collide_sphere_mesh")
        );
        assert_eq!(
            collision_handler_name(Shape::Box, Shape::Plane),
            Some("collide_box_plane")
        );
        let w = PhysicsWorld::new();
        assert_eq!(w.dispatch_registry().len(), 15);
        assert_eq!(
            w.handler_for_shapes(Shape::Box, Shape::Sphere),
            Some("collide_sphere_box")
        );
        assert_eq!(
            w.handler_for_shapes(Shape::Sphere, Shape::Plane),
            Some("collide_sphere_plane")
        );
    }

    #[test]
    fn sync_to_scene_writes_positions_back() {
        let mut scene = scene_with(vec![ground_3d(), falling_box_3d()]);
        let mut w = PhysicsWorld::from_scene(&scene);
        step_seconds(&mut w, 3.0);
        w.sync_to_scene(&mut scene);
        let b = scene.objects.iter().find(|o| o.id == "box").unwrap();
        assert!(
            (b.position.y - 0.5).abs() < 0.06,
            "synced y={} (expected ~0.5)",
            b.position.y
        );
        let g = scene.objects.iter().find(|o| o.id == "ground").unwrap();
        assert_eq!(g.position, Vec3::new(0.0, -0.5, 0.0));
    }

    #[test]
    fn disabled_physics_and_non_physical_kinds_get_no_body() {
        let mut ghost = falling_box_3d();
        ghost.id = "ghost".to_string();
        ghost.physics.enabled = false;
        let mut light = falling_box_3d();
        light.id = "light".to_string();
        light.kind = ObjectKind::Light;
        let scene = scene_with(vec![ghost, light, falling_box_3d()]);
        let w = PhysicsWorld::from_scene(&scene);
        assert_eq!(w.body_count(), 1);
        assert_eq!(w.position_of("ghost"), None);
        assert_eq!(w.position_of("light"), None);
    }

    #[test]
    fn gravity_scale_zero_body_floats_while_sibling_falls() {
        let mut floater = falling_box_3d();
        floater.id = "floater".to_string();
        floater.position = Vec3::new(3.0, 5.0, 0.0);
        floater.physics.gravity_scale = 0.0;
        let scene = scene_with(vec![floater, falling_box_3d()]);
        let mut w = PhysicsWorld::from_scene(&scene);
        step_seconds(&mut w, 1.0);
        let fp = w.position_of("floater").expect("floater");
        assert!((fp.y - 5.0).abs() < 0.001, "floater fell: y={}", fp.y);
        let bp = w.position_of("box").expect("box");
        assert!(bp.y < 4.0, "sibling did not fall: y={}", bp.y);
    }

    // --- Automatic collision setup ---

    fn mesh_info(extents: [f32; 3], is_convex: bool, is_terrain: bool) -> MeshInfo {
        MeshInfo {
            vertex_count: 1000,
            triangle_count: 2000,
            is_convex,
            is_terrain,
            extents,
        }
    }

    fn model(id: &str, scale: Vec3, is_static: bool) -> GameObject {
        let mut o = GameObject::model_3d(id, id, "");
        o.asset = None;
        o.scale = scale;
        o.physics.enabled = true;
        o.physics.is_static = is_static;
        o
    }

    #[test]
    fn auto_collider_for_manual_override_wins_and_auto_means_pick() {
        // Manual override beats even a contradictory pick: a near-spherical
        // mesh would pick Sphere, the override says Capsule.
        let mut o = model("ball", Vec3::new(1.0, 1.0, 1.0), false);
        o.auto_collider.manual_override = Some(ColliderKind::Capsule);
        let ball = mesh_info([1.0, 1.05, 0.95], true, false);
        assert_eq!(auto_collider_for(&o, Some(&ball)), ColliderKind::Capsule);
        // `Auto` as an override means "no override": the pick runs.
        o.auto_collider.manual_override = Some(ColliderKind::Auto);
        assert_eq!(auto_collider_for(&o, Some(&ball)), ColliderKind::Sphere);
        // No override, no mesh: scale-only pick, near-cubic -> Sphere.
        o.auto_collider.manual_override = None;
        assert_eq!(auto_collider_for(&o, None), ColliderKind::Sphere);
    }

    #[test]
    fn auto_collider_for_picks_from_scale_when_no_mesh_info() {
        // Tall narrow scale, no mesh info -> Capsule (character-like).
        let tall = model("tall", Vec3::new(0.6, 1.8, 0.6), false);
        assert_eq!(auto_collider_for(&tall, None), ColliderKind::Capsule);
        // Near-cubic scale -> Sphere.
        let round = model("round", Vec3::new(1.0, 1.05, 0.95), false);
        assert_eq!(auto_collider_for(&round, None), ColliderKind::Sphere);
        // Boxy scale -> Box.
        let boxy = model("boxy", Vec3::new(2.0, 1.0, 1.5), false);
        assert_eq!(auto_collider_for(&boxy, None), ColliderKind::Box);
        // Box3d and Sprite2d ignore mesh/scale shape entirely.
        let mut prop = model("prop", Vec3::new(1.0, 1.0, 1.0), false);
        prop.kind = ObjectKind::Box3d;
        assert_eq!(auto_collider_for(&prop, None), ColliderKind::Box);
        let sprite = GameObject::sprite_2d("spr", "Spr", "sprites/s.png");
        assert_eq!(auto_collider_for(&sprite, None), ColliderKind::Box2d);
    }

    #[test]
    fn auto_collider_for_dynamic_trimesh_override_downgrades_to_convex_hull() {
        // Trimesh is static-only per the coordinator rules: a manual
        // Trimesh override on a dynamic object becomes ConvexHull.
        let mut dyn_o = model("dyn", Vec3::new(3.0, 1.0, 3.0), false);
        dyn_o.auto_collider.manual_override = Some(ColliderKind::Trimesh);
        assert_eq!(
            auto_collider_for(&dyn_o, None),
            ColliderKind::ConvexHull,
            "dynamic Trimesh must never be built"
        );
        // The same override on a static object is honoured as-is.
        let mut stat_o = model("stat", Vec3::new(3.0, 1.0, 3.0), true);
        stat_o.auto_collider.manual_override = Some(ColliderKind::Trimesh);
        assert_eq!(auto_collider_for(&stat_o, None), ColliderKind::Trimesh);
    }

    #[test]
    fn placement_test_auto_colliders_for_six_object_types() {
        // The placement test: drop one of each kind into a scene and
        // verify each got a collider of the expected kind, written back
        // into the scene object, with a real Rapier body behind it.
        let mut sprite = GameObject::sprite_2d("sprite", "Coin", "sprites/coin.png");
        sprite.position = Vec3::new(2.0, 1.0, 0.0);
        // Deliberately left physics.enabled = false (the constructor
        // default): the auto-collider checkbox is the gate in the auto
        // path, and placement still auto-adds the collider.
        let mut prop = model("prop", Vec3::new(2.0, 1.0, 1.5), true);
        prop.kind = ObjectKind::Box3d;
        prop.position = Vec3::new(-3.0, 0.5, 0.0);
        let mut character = model("character", Vec3::new(0.6, 1.8, 0.6), false);
        character.position = Vec3::new(0.0, 2.0, 3.0);
        let mut ball = model("ball", Vec3::new(1.0, 1.05, 0.95), false);
        ball.position = Vec3::new(1.0, 2.0, -3.0);
        let mut concave = model("concave", Vec3::new(3.0, 1.0, 3.0), true);
        concave.position = Vec3::new(-5.0, 0.5, -5.0);
        let mut terrain = model("terrain", Vec3::new(50.0, 5.0, 50.0), true);
        terrain.position = Vec3::new(0.0, -2.5, 0.0);
        // Auto off -> no collider at all, pick stays unwritten.
        let mut disabled = model("disabled", Vec3::new(1.0, 1.0, 1.0), false);
        disabled.auto_collider.enabled = false;
        // Manual override wins over the mesh pick (ball-like -> Sphere).
        let mut overridden = model("overridden", Vec3::new(1.0, 1.0, 1.0), false);
        overridden.auto_collider.manual_override = Some(ColliderKind::Capsule);

        let mut meshes = HashMap::new();
        meshes.insert(
            "character".to_string(),
            mesh_info([0.6, 1.8, 0.6], true, false),
        );
        meshes.insert(
            "ball".to_string(),
            mesh_info([1.0, 1.05, 0.95], true, false),
        );
        meshes.insert(
            "concave".to_string(),
            mesh_info([3.0, 1.0, 3.0], false, false),
        );
        meshes.insert(
            "terrain".to_string(),
            mesh_info([50.0, 5.0, 50.0], false, true),
        );
        meshes.insert(
            "overridden".to_string(),
            mesh_info([1.0, 1.0, 1.0], true, false),
        );

        let mut scene = scene_with(vec![
            sprite, prop, character, ball, concave, terrain, disabled, overridden,
        ]);
        let world = PhysicsWorld::from_scene_auto_with_meshes(&mut scene, &meshes);

        // Bodies: 1 in 2D (sprite), 6 in 3D; the disabled object none.
        assert_eq!(world.body_count_2d(), 1);
        assert_eq!(world.body_count_3d(), 6);
        assert_eq!(world.body_count(), 7);
        assert_eq!(world.position_of("disabled"), None);
        assert_eq!(world.collider_kind_of("disabled"), None);

        let picked = |id: &str| -> ColliderKind {
            scene
                .objects
                .iter()
                .find(|o| o.id == id)
                .expect("object in scene")
                .auto_collider
                .picked
                .expect("picked must be written back")
        };
        assert_eq!(picked("sprite"), ColliderKind::Box2d);
        assert_eq!(picked("prop"), ColliderKind::Box);
        assert_eq!(picked("character"), ColliderKind::Capsule);
        assert_eq!(picked("ball"), ColliderKind::Sphere);
        assert_eq!(picked("concave"), ColliderKind::Trimesh);
        assert_eq!(picked("terrain"), ColliderKind::Heightfield);
        assert_eq!(picked("overridden"), ColliderKind::Capsule);
        assert_eq!(
            scene
                .objects
                .iter()
                .find(|o| o.id == "disabled")
                .unwrap()
                .auto_collider
                .picked,
            None
        );

        // The recorded kind matches the world, and physics.shape was
        // mapped through ColliderKind::to_shape().
        for id in [
            "sprite",
            "prop",
            "character",
            "ball",
            "concave",
            "terrain",
            "overridden",
        ] {
            assert_eq!(world.collider_kind_of(id), Some(picked(id)), "{id}");
            let obj = scene.objects.iter().find(|o| o.id == id).unwrap();
            assert_eq!(obj.physics.shape, picked(id).to_shape(), "{id}");
            assert!(obj.physics.enabled, "{id} must participate in physics");
        }

        // Real Rapier shapes (not just recorded picks): capsule is a
        // capsule, ball is a ball, concave is a REAL trimesh, character
        // capsule likewise. Terrain is honestly a cuboid: no height
        // samples exist, so Heightfield is a scale-box approximation.
        assert_eq!(world.rapier_shape_kind("sprite"), Some("cuboid"));
        assert_eq!(world.rapier_shape_kind("prop"), Some("cuboid"));
        assert_eq!(world.rapier_shape_kind("character"), Some("capsule"));
        assert_eq!(world.rapier_shape_kind("ball"), Some("ball"));
        assert_eq!(world.rapier_shape_kind("concave"), Some("trimesh"));
        assert_eq!(world.rapier_shape_kind("terrain"), Some("cuboid"));
        assert_eq!(world.rapier_shape_kind("overridden"), Some("capsule"));
        assert_eq!(world.rapier_shape_kind("disabled"), None);
    }

    #[test]
    fn auto_convex_hull_is_a_real_rapier_convex_shape() {
        // Dynamic concave mesh -> ConvexHull (never Trimesh): the Rapier
        // shape must be a real convex polyhedron, not a cuboid.
        let dyn_concave = model("dyn-concave", Vec3::new(3.0, 1.0, 3.0), false);
        let mut meshes = HashMap::new();
        meshes.insert(
            "dyn-concave".to_string(),
            mesh_info([3.0, 1.0, 3.0], false, false),
        );
        let mut scene = scene_with(vec![dyn_concave]);
        let world = PhysicsWorld::from_scene_auto_with_meshes(&mut scene, &meshes);
        assert_eq!(
            scene.objects[0].auto_collider.picked,
            Some(ColliderKind::ConvexHull)
        );
        assert_eq!(
            world.collider_kind_of("dyn-concave"),
            Some(ColliderKind::ConvexHull)
        );
        assert_eq!(
            world.rapier_shape_kind("dyn-concave"),
            Some("convex_polyhedron"),
            "ConvexHull must be a real Rapier convex hull, not a box"
        );

        // 2D: a manual ConvexHull override on a sprite is a real 2D
        // convex polygon of the sprite corners.
        let mut sprite = GameObject::sprite_2d("spr", "Spr", "sprites/s.png");
        sprite.auto_collider.manual_override = Some(ColliderKind::ConvexHull);
        let mut scene2 = scene_with(vec![sprite]);
        let world2 = PhysicsWorld::from_scene_auto(&mut scene2);
        assert_eq!(
            world2.rapier_shape_kind("spr"),
            Some("convex_polygon"),
            "2D ConvexHull must be a real Rapier convex polygon"
        );
    }

    #[test]
    fn dynamic_sphere_on_auto_collider_box_comes_to_rest() {
        // The auto path must produce bodies that really collide: a
        // dynamic auto-picked sphere dropped above an auto-picked static
        // box lands on it and comes to rest, with a dispatched event.
        let mut ground = model("ground", Vec3::new(20.0, 1.0, 20.0), true);
        ground.kind = ObjectKind::Box3d;
        ground.position = Vec3::new(0.0, -0.5, 0.0);
        ground.physics.friction = 0.8;
        let mut ball = model("ball", Vec3::new(1.0, 1.0, 1.0), false);
        ball.position = Vec3::new(0.0, 5.0, 0.0);
        let mut meshes = HashMap::new();
        meshes.insert("ball".to_string(), mesh_info([1.0, 1.0, 1.0], true, false));
        let mut scene = scene_with(vec![ground, ball]);
        let mut world = PhysicsWorld::from_scene_auto_with_meshes(&mut scene, &meshes);
        assert_eq!(world.collider_kind_of("ground"), Some(ColliderKind::Box));
        assert_eq!(world.collider_kind_of("ball"), Some(ColliderKind::Sphere));
        assert_eq!(world.rapier_shape_kind("ball"), Some("ball"));
        step_seconds(&mut world, 3.0);
        let pos = world.position_of("ball").expect("ball body");
        // Ball radius 0.5 rests on ground top y=0 -> y ~= 0.5.
        assert!(
            (pos.y - 0.5).abs() < 0.06,
            "auto sphere rest y={} (expected ~0.5)",
            pos.y
        );
        let vel = world.velocity_of("ball").expect("ball velocity");
        assert!(speed(vel) < 0.1, "auto sphere still moving: {}", speed(vel));
        let events = world.take_collision_events();
        assert!(
            events.iter().any(|e| e.started
                && e.handler == "collide_sphere_box"
                && ((e.a_id == "ball" && e.b_id == "ground")
                    || (e.a_id == "ground" && e.b_id == "ball"))),
            "no Started collide_sphere_box event; events={events:?}"
        );
    }

    #[test]
    fn legacy_from_scene_bodies_have_no_auto_kind() {
        // The legacy path is untouched by auto: it builds from
        // physics.shape and records no pick.
        let scene = scene_with(vec![falling_box_3d()]);
        let w = PhysicsWorld::from_scene(&scene);
        assert_eq!(w.body_count(), 1);
        assert_eq!(w.collider_kind_of("box"), None);
        assert_eq!(w.rapier_shape_kind("box"), Some("cuboid"));
    }

    #[test]
    fn add_object_auto_places_one_object_and_writes_back() {
        let mut world = PhysicsWorld::new();
        let mut o = model("solo", Vec3::new(0.6, 1.8, 0.6), false);
        assert!(world.add_object_auto(&mut o, None));
        assert_eq!(o.auto_collider.picked, Some(ColliderKind::Capsule));
        assert_eq!(o.physics.shape, Shape::Capsule);
        assert_eq!(world.body_count(), 1);
        assert_eq!(world.collider_kind_of("solo"), Some(ColliderKind::Capsule));
        // Second placement of the same id is refused, pick untouched.
        let mut dup = model("solo", Vec3::new(1.0, 1.0, 1.0), false);
        assert!(!world.add_object_auto(&mut dup, None));
        assert_eq!(world.body_count(), 1);
        // Auto off refuses and writes nothing.
        let mut off = model("off", Vec3::new(1.0, 1.0, 1.0), false);
        off.auto_collider.enabled = false;
        assert!(!world.add_object_auto(&mut off, None));
        assert_eq!(off.auto_collider.picked, None);
        assert_eq!(world.body_count(), 1);
    }

    // --- Velocity / force / impulse / mass / grounded ---

    #[test]
    fn set_linear_velocity_sets_velocity_read_back_2d_and_3d() {
        let scene = scene_with(vec![falling_box_2d(), falling_box_3d()]);
        let mut w = PhysicsWorld::from_scene(&scene);
        w.set_gravity(Vec3::zero());
        assert!(w.set_linear_velocity("box2d", Vec3::new(3.0, 0.0, 0.0)));
        assert!(w.set_linear_velocity("box", Vec3::new(0.0, 0.0, 4.0)));
        // Read back before any step: the setter takes effect now.
        let v2 = w.velocity_of("box2d").expect("box2d velocity");
        assert!((v2.x - 3.0).abs() < 0.001, "2D velocity read back: {v2:?}");
        assert!(v2.y.abs() < 0.001);
        let v3 = w.velocity_of("box").expect("box velocity");
        assert!((v3.z - 4.0).abs() < 0.001, "3D velocity read back: {v3:?}");
        // And the bodies actually move: 1 s at those velocities.
        step_seconds(&mut w, 1.0);
        let p2 = w.position_of("box2d").expect("box2d body");
        assert!((p2.x - 3.0).abs() < 0.05, "2D box moved to x={}", p2.x);
        assert!((p2.y - 5.0).abs() < 0.05, "2D box kept y={}", p2.y);
        let p3 = w.position_of("box").expect("box body");
        assert!((p3.z - 4.0).abs() < 0.05, "3D box moved to z={}", p3.z);
    }

    #[test]
    fn set_linear_velocity_refuses_static_and_unknown_ids() {
        let scene = scene_with(vec![ground_3d(), falling_box_3d()]);
        let mut w = PhysicsWorld::from_scene(&scene);
        assert!(!w.set_linear_velocity("ground", Vec3::new(1.0, 0.0, 0.0)));
        assert!(!w.set_linear_velocity("nope", Vec3::new(1.0, 0.0, 0.0)));
        assert!(!w.apply_force("ground", Vec3::new(1.0, 0.0, 0.0)));
        assert!(!w.apply_impulse("ground", Vec3::new(1.0, 0.0, 0.0)));
        assert!(!w.reset_forces("ground"));
        let gv = w.velocity_of("ground").expect("ground velocity");
        assert_eq!(gv, Vec3::zero(), "static body never gains velocity");
    }

    #[test]
    fn remove_body_drops_body_and_collider_no_ghost_collision() {
        // A box rests on the ground; removing it must drop the body
        // AND the collider, so a second box dropped through the same
        // spot falls all the way to the ground instead of landing on
        // the ghost of the first box.
        let scene = scene_with(vec![ground_3d(), falling_box_3d()]);
        let mut w = PhysicsWorld::from_scene(&scene);
        step_seconds(&mut w, 1.5);
        let rest_y = w.position_of("box").expect("box body").y;
        assert!(
            (rest_y - 0.5).abs() < 0.1,
            "box rests on the ground at y={rest_y} (expected ~0.5)"
        );
        assert_eq!(w.body_count(), 2);
        assert!(w.remove_body("box"));
        assert_eq!(w.body_count(), 1, "body count drops with the body");
        assert_eq!(w.position_of("box"), None, "removed body is gone");
        assert_eq!(w.velocity_of("box"), None);
        // Removing again, or an unknown id, is a safe no-op.
        assert!(!w.remove_body("box"));
        assert!(!w.remove_body("nope"));
        // Drop a fresh box through the removed box's old spot: it
        // must land on the ground (y ~= 0.5), not on a ghost
        // (y ~= 1.5, the old box's top).
        let mut second = falling_box_3d();
        second.id = "box2".to_string();
        assert!(w.add_object(&second));
        step_seconds(&mut w, 1.5);
        let y2 = w.position_of("box2").expect("box2 body").y;
        assert!(
            (y2 - 0.5).abs() < 0.1,
            "second box fell through the removed box: y={y2} (ghost would hold it at ~1.5)"
        );
        // The removed id can be reused: removal cleared the index.
        let mut again = falling_box_3d();
        again.position = Vec3::new(2.0, 5.0, 0.0);
        assert!(w.add_object(&again), "removed id is reusable");
        assert_eq!(w.body_count(), 3);
    }

    #[test]
    fn remove_body_middle_entry_keeps_other_bodies_addressable() {
        // `bodies` is a Vec indexed by `by_id`; removing a middle
        // entry swap-removes the last record into its slot, so the
        // moved record's index must be fixed or later lookups miss.
        let scene = scene_with(vec![ground_3d(), falling_box_3d(), falling_box_2d()]);
        let mut w = PhysicsWorld::from_scene(&scene);
        assert_eq!(w.body_count(), 3);
        assert!(w.remove_body("box"));
        assert_eq!(w.body_count(), 2);
        assert!(
            w.position_of("box2d").is_some(),
            "last record survived the swap"
        );
        assert!(
            w.position_of("ground").is_some(),
            "first record survived the swap"
        );
        assert!(w.remove_body("box2d"));
        assert_eq!(w.body_count(), 1);
        assert!(w.set_linear_velocity("ground", Vec3::zero()) == false);
    }

    #[test]
    fn set_body_position_teleports_zeroes_velocity_and_wakes() {
        let scene = scene_with(vec![ground_3d(), falling_box_3d(), falling_box_2d()]);
        let mut w = PhysicsWorld::from_scene(&scene);
        step_seconds(&mut w, 2.0); // 3D box rests (and sleeps) on the ground
        let rest_y = w.position_of("box").expect("box body").y;
        assert!((rest_y - 0.5).abs() < 0.1, "box rests first: y={rest_y}");
        // Give it momentum, then teleport: the position jumps and
        // the velocity is zeroed, so it does not keep sliding.
        assert!(w.set_linear_velocity("box", Vec3::new(2.0, 0.0, 0.0)));
        assert!(w.set_body_position("box", Vec3::new(5.0, 3.0, 0.0)));
        let p = w.position_of("box").expect("box body");
        assert!(
            (p.x - 5.0).abs() < 0.001 && (p.y - 3.0).abs() < 0.001,
            "teleported to (5, 3): {p:?}"
        );
        assert_eq!(
            w.velocity_of("box").expect("box velocity"),
            Vec3::zero(),
            "teleport zeroes momentum"
        );
        // The teleported body is awake: it falls under gravity
        // again, whether or not it had slept on the ground.
        step_seconds(&mut w, 0.5);
        let p2 = w.position_of("box").expect("box body");
        assert!(p2.y < 3.0, "teleported body fell again: y={}", p2.y);
        // 2D teleport uses x/y only; z is ignored (always 0 in 2D).
        assert!(w.set_body_position("box2d", Vec3::new(1.0, 2.0, 7.0)));
        let p2d = w.position_of("box2d").expect("box2d body");
        assert!(
            (p2d.x - 1.0).abs() < 0.001 && (p2d.y - 2.0).abs() < 0.001 && p2d.z == 0.0,
            "2D teleport: {p2d:?}"
        );
        // Refusals: static, unknown, non-finite — nothing changes.
        assert!(!w.set_body_position("ground", Vec3::new(0.0, 5.0, 0.0)));
        assert!(!w.set_body_position("nope", Vec3::zero()));
        assert!(!w.set_body_position("box", Vec3::new(f32::NAN, 0.0, 0.0)));
        let p3 = w.position_of("box").expect("box body");
        assert!(
            p3.x.is_finite() && p3.y.is_finite() && p3.z.is_finite(),
            "failed teleport left the body untouched: {p3:?}"
        );
    }

    #[test]
    fn apply_force_accelerates_after_a_step_and_reset_stops_it() {
        // 3D box, mass 2 kg, zero gravity: F=20 N -> a=10 m/s^2.
        let scene = scene_with(vec![falling_box_3d()]);
        let mut w = PhysicsWorld::from_scene(&scene);
        w.set_gravity(Vec3::zero());
        assert!(w.apply_force("box", Vec3::new(20.0, 0.0, 0.0)));
        w.step(w.timestep); // one 1/60 s tick
        let v = w.velocity_of("box").expect("box velocity");
        assert!(
            (v.x - 10.0 / 60.0).abs() < 0.02,
            "one tick at 10 m/s^2: vx={} (expected ~0.167)",
            v.x
        );
        // The force persists (Rapier user forces are not auto-cleared):
        // another second of stepping keeps accelerating the body.
        step_seconds(&mut w, 1.0);
        let v2 = w.velocity_of("box").expect("box velocity");
        assert!(v2.x > 5.0, "force persisted, vx={} after 1 s", v2.x);
        // After reset_forces, stepping no longer accelerates it.
        assert!(w.reset_forces("box"));
        step_seconds(&mut w, 1.0);
        let v3 = w.velocity_of("box").expect("box velocity");
        assert!(
            (v3.x - v2.x).abs() < 0.01,
            "velocity kept growing after reset: {} -> {}",
            v2.x,
            v3.x
        );
    }

    #[test]
    fn apply_impulse_changes_velocity_immediately() {
        // 2D box, mass 2 kg: impulse (4,0) -> dv = 2 m/s, right now.
        let scene = scene_with(vec![falling_box_2d(), falling_box_3d()]);
        let mut w = PhysicsWorld::from_scene(&scene);
        w.set_gravity(Vec3::zero());
        assert!(w.apply_impulse("box2d", Vec3::new(4.0, 0.0, 0.0)));
        let v2 = w.velocity_of("box2d").expect("box2d velocity");
        assert!((v2.x - 2.0).abs() < 0.001, "2D impulse dv: {v2:?}");
        // 3D box, mass 2 kg: impulse (0,6,0) -> dv = 3 m/s up.
        assert!(w.apply_impulse("box", Vec3::new(0.0, 6.0, 0.0)));
        let v3 = w.velocity_of("box").expect("box velocity");
        assert!((v3.y - 3.0).abs() < 0.001, "3D impulse dv: {v3:?}");
        // Impulse does not persist: stepping with no force keeps the
        // velocity (no drag), it does not keep growing it.
        step_seconds(&mut w, 1.0);
        let v2b = w.velocity_of("box2d").expect("box2d velocity");
        assert!((v2b.x - 2.0).abs() < 0.01, "impulse kept growing: {v2b:?}");
    }

    #[test]
    fn mass_returns_configured_mass_and_infinity_for_fixed() {
        let scene = scene_with(vec![ground_3d(), falling_box_3d(), falling_box_2d()]);
        let w = PhysicsWorld::from_scene(&scene);
        // Both dynamic boxes were configured with mass_kg = 2.0.
        let m3 = w.mass("box").expect("box mass");
        assert!((m3 - 2.0).abs() < 0.01, "3D mass={m3} (expected ~2.0)");
        let m2 = w.mass("box2d").expect("box2d mass");
        assert!((m2 - 2.0).abs() < 0.01, "2D mass={m2} (expected ~2.0)");
        // Fixed bodies are infinitely heavy to the solver, so they
        // report INFINITY — not the collider-derived number Rapier's
        // `mass()` returns for them.
        let mg = w.mass("ground").expect("ground mass");
        assert!(
            mg.is_infinite() && mg > 0.0,
            "fixed ground mass={mg} (expected +INFINITY)"
        );
        assert_eq!(w.mass("nope"), None);
    }

    #[test]
    fn configured_mass_is_preserved_for_small_and_large_box_scales() {
        let mut large = falling_box_3d();
        large.id = "large".into();
        large.scale = Vec3::new(100.0, 100.0, 100.0);
        large.physics.mass_kg = 2.0;

        let mut small = falling_box_3d();
        small.id = "small".into();
        small.scale = Vec3::new(0.01, 0.01, 0.01);
        small.physics.mass_kg = 2.0;

        let world = PhysicsWorld::from_scene(&scene_with(vec![large, small]));
        for id in ["large", "small"] {
            let actual = world.mass(id).expect("dynamic body mass");
            assert!(
                (actual - 2.0).abs() < 0.01,
                "{id} simulated mass={actual}, expected configured mass 2 kg"
            );
        }
    }

    #[test]
    fn apply_controller_force_sets_only_the_controllers_own_force() {
        // 3D box, mass 2 kg, zero gravity. An external 20 N force
        // (an explosion) plus a controller force of 10 N: after 1 s
        // v = 15 m/s. Changing the controller force to 0 the next
        // second leaves the explosion alone: v = 15 + 10 = 25 m/s
        // (not 15, and not 5 — the controller's 10 N was removed,
        // the explosion's 20 N was not).
        let scene = scene_with(vec![falling_box_3d()]);
        let mut w = PhysicsWorld::from_scene(&scene);
        w.set_gravity(Vec3::zero());
        assert!(w.apply_force("box", Vec3::new(20.0, 0.0, 0.0)));
        assert!(w.apply_controller_force("box", Vec3::new(10.0, 0.0, 0.0)));
        step_seconds(&mut w, 1.0);
        let v1 = w.velocity_of("box").expect("box velocity");
        assert!(
            (v1.x - 15.0).abs() < 0.5,
            "controller + external for 1 s: v={v1:?} (expected ~15)"
        );
        // Re-applying the same controller force is a no-op in effect
        // (set, not add): another second at 10 N controller + 20 N
        // external gives +15 m/s, not +20 (old 10) + 10 (new 10).
        assert!(w.apply_controller_force("box", Vec3::new(10.0, 0.0, 0.0)));
        step_seconds(&mut w, 1.0);
        let v2 = w.velocity_of("box").expect("box velocity");
        assert!(
            (v2.x - 30.0).abs() < 0.5,
            "re-applying the same controller force must not stack: v={v2:?} (expected ~30)"
        );
        // Zero controller force clears only the controller's 10 N.
        assert!(w.apply_controller_force("box", Vec3::zero()));
        step_seconds(&mut w, 1.0);
        let v3 = w.velocity_of("box").expect("box velocity");
        assert!(
            (v3.x - 40.0).abs() < 0.5,
            "zero controller force leaves the explosion: v={v3:?} (expected ~40)"
        );
        // Failures change nothing: unknown id / static body / NaN.
        assert!(!w.apply_controller_force("nope", Vec3::new(1.0, 0.0, 0.0)));
        assert!(!w.apply_controller_force("box", Vec3::new(f32::NAN, 0.0, 0.0)));
        let v4 = w.velocity_of("box").expect("box velocity");
        assert!(
            (v4.x - 40.0).abs() < 0.01,
            "failed applies must not disturb the body: v={v4:?}"
        );
    }

    #[test]
    fn signed_capsule_scales_match_horizontal_radius_geometry_and_mass_in_both_builders() {
        let scale = Vec3::new(-2.0, 6.0, -4.0);
        let expected_3d_volume = 8.0 * std::f32::consts::PI + 32.0 / 3.0 * std::f32::consts::PI;
        let expected_2d_volume = 8.0 + std::f32::consts::PI;
        assert!((shape_volume_3d(Shape::Capsule, scale) - expected_3d_volume).abs() < 1e-4);
        assert!((shape_volume_2d(Shape::Capsule, scale) - expected_2d_volume).abs() < 1e-4);

        let mass = 7.5;
        let mut legacy_3d = falling_box_3d();
        legacy_3d.id = "legacy3d".into();
        legacy_3d.scale = scale;
        legacy_3d.physics.shape = Shape::Capsule;
        legacy_3d.physics.mass_kg = mass;
        let mut legacy_2d = falling_box_2d();
        legacy_2d.id = "legacy2d".into();
        legacy_2d.scale = scale;
        legacy_2d.physics.shape = Shape::Capsule;
        legacy_2d.physics.mass_kg = mass;
        let legacy = PhysicsWorld::from_scene(&scene_with(vec![legacy_3d, legacy_2d]));

        let mut auto_3d = model("auto3d", scale, false);
        auto_3d.physics.mass_kg = mass;
        auto_3d.auto_collider.enabled = true;
        auto_3d.auto_collider.manual_override = Some(ColliderKind::Capsule);
        let mut auto_2d = GameObject::sprite_2d("auto2d", "Auto2d", "sprites/test.png");
        auto_2d.scale = scale;
        auto_2d.physics.mass_kg = mass;
        auto_2d.auto_collider.enabled = true;
        auto_2d.auto_collider.manual_override = Some(ColliderKind::Capsule);
        let mut auto_scene = scene_with(vec![auto_3d, auto_2d]);
        let automatic = PhysicsWorld::from_scene_auto(&mut auto_scene);

        let assert_geometry_and_mass =
            |world: &PhysicsWorld, id: &str, radius: f32, half_height: f32| {
                let record = world
                    .bodies
                    .iter()
                    .find(|record| record.object_id == id)
                    .unwrap();
                let actual_radius;
                let actual_half_height;
                if record.is_2d {
                    let handle = record.collider2d.unwrap();
                    let capsule = world.world2d.colliders[handle]
                        .shape()
                        .as_capsule()
                        .expect("built a 2D capsule");
                    actual_radius = capsule.radius;
                    actual_half_height = (capsule.segment.b.y - capsule.segment.a.y) / 2.0;
                } else {
                    let handle = record.collider3d.unwrap();
                    let capsule = world.world3d.colliders[handle]
                        .shape()
                        .as_capsule()
                        .expect("built a 3D capsule");
                    actual_radius = capsule.radius;
                    actual_half_height = (capsule.segment.b.y - capsule.segment.a.y) / 2.0;
                }
                assert!(
                    (actual_radius - radius).abs() < 1e-5,
                    "{id} radius={actual_radius}"
                );
                assert!(
                    (actual_half_height - half_height).abs() < 1e-5,
                    "{id} half-height={actual_half_height}"
                );
                let actual_mass = world.mass(id).unwrap();
                assert!((actual_mass - mass).abs() < 0.01, "{id} mass={actual_mass}");
            };

        assert_geometry_and_mass(&legacy, "legacy3d", 2.0, 1.0);
        assert_geometry_and_mass(&legacy, "legacy2d", 1.0, 2.0);
        assert_geometry_and_mass(&automatic, "auto3d", 2.0, 1.0);
        assert_geometry_and_mass(&automatic, "auto2d", 1.0, 2.0);
    }

    #[test]
    fn is_grounded_true_at_rest_false_in_air_2d_and_3d() {
        let scene = scene_with(vec![ground_3d(), falling_box_3d()]);
        let mut w = PhysicsWorld::from_scene(&scene);
        // Before any step there are no contacts at all.
        assert_eq!(w.is_grounded("box"), Some(false));
        // Still falling after 0.25 s: no contact yet.
        step_seconds(&mut w, 0.25);
        assert_eq!(w.is_grounded("box"), Some(false));
        // At rest on the ground after 3 s: grounded (even asleep).
        step_seconds(&mut w, 2.75);
        assert_eq!(w.is_grounded("box"), Some(true));
        // The static ground itself is never grounded; unknown is None.
        assert_eq!(w.is_grounded("ground"), Some(false));
        assert_eq!(w.is_grounded("nope"), None);

        // Same story in 2D.
        let scene2 = scene_with(vec![ground_2d(), falling_box_2d()]);
        let mut w2 = PhysicsWorld::from_scene(&scene2);
        assert_eq!(w2.is_grounded("box2d"), Some(false));
        step_seconds(&mut w2, 3.0);
        assert_eq!(w2.is_grounded("box2d"), Some(true));
    }

    #[test]
    fn is_grounded_false_for_side_only_wall_contact() {
        // Zero gravity, no floor: a box driven into a vertical wall has
        // an active contact, but its normal is horizontal — not ground.
        let mut wall = ground_3d();
        wall.id = "wall".to_string();
        wall.position = Vec3::new(2.0, 0.0, 0.0);
        wall.scale = Vec3::new(1.0, 10.0, 10.0);
        let mut mover = falling_box_3d();
        mover.id = "mover".to_string();
        mover.position = Vec3::new(0.0, 0.0, 0.0);
        let scene = scene_with(vec![wall, mover]);
        let mut w = PhysicsWorld::from_scene(&scene);
        w.set_gravity(Vec3::zero());
        assert!(w.set_linear_velocity("mover", Vec3::new(3.0, 0.0, 0.0)));
        step_seconds(&mut w, 1.0);
        let pos = w.position_of("mover").expect("mover body");
        // Wall face is at x=1.5, box half-width 0.5 -> rests near x=1.0
        // (a little short of it: the impact rotates the box slightly,
        // so its corner, not its face, is what touches).
        assert!(
            pos.x > 0.5 && pos.x < 1.3,
            "mover stopped by the wall at x={} (expected near 1.0, not 0 and not through)",
            pos.x
        );
        assert_eq!(
            w.is_grounded("mover"),
            Some(false),
            "a wall contact is not ground"
        );
    }

    #[test]
    fn is_grounded_follows_gravity_upside_down_and_sideways() {
        // Upside-down gravity: the ceiling is "down", so a box
        // resting against it is grounded.
        let mut ceiling = ground_3d();
        ceiling.id = "ceiling".to_string();
        ceiling.position = Vec3::new(0.0, 5.5, 0.0);
        let mut box_up = falling_box_3d();
        box_up.position = Vec3::new(0.0, 0.0, 0.0);
        let scene = scene_with(vec![ceiling, box_up]);
        let mut w = PhysicsWorld::from_scene(&scene);
        w.set_gravity(Vec3::new(0.0, 9.81, 0.0));
        step_seconds(&mut w, 3.0);
        let pos = w.position_of("box").expect("box body");
        assert!(
            pos.y > 3.5 && pos.y < 5.0,
            "box rose to the ceiling at y={} (expected near 4.5)",
            pos.y
        );
        assert_eq!(
            w.is_grounded("box"),
            Some(true),
            "a box resting on the ceiling under upside-down gravity is grounded"
        );

        // Sideways gravity: the -x wall is "down".
        let mut wall = ground_3d();
        wall.id = "wall".to_string();
        wall.position = Vec3::new(-2.0, 0.0, 0.0);
        wall.scale = Vec3::new(1.0, 10.0, 10.0);
        let mut box_side = falling_box_3d();
        box_side.position = Vec3::new(0.0, 0.0, 0.0);
        let scene2 = scene_with(vec![wall, box_side]);
        let mut w2 = PhysicsWorld::from_scene(&scene2);
        w2.set_gravity(Vec3::new(-9.81, 0.0, 0.0));
        step_seconds(&mut w2, 3.0);
        let pos2 = w2.position_of("box").expect("box body");
        assert!(
            pos2.x > -1.5 && pos2.x < -0.5,
            "box fell to the -x wall at x={} (expected near -1.0)",
            pos2.x
        );
        assert_eq!(
            w2.is_grounded("box"),
            Some(true),
            "a box resting against the -x wall under sideways gravity is grounded"
        );
    }

    #[test]
    fn is_grounded_falls_back_to_plus_y_at_zero_gravity() {
        // Zero gravity: no down, so +Y is "up" again — a box resting
        // on the floor (placed touching, no fall) is grounded.
        let mut box_rest = falling_box_3d();
        box_rest.position = Vec3::new(0.0, 0.5, 0.0);
        let scene = scene_with(vec![ground_3d(), box_rest]);
        let mut w = PhysicsWorld::from_scene(&scene);
        w.set_gravity(Vec3::zero());
        step_seconds(&mut w, 0.5);
        assert_eq!(
            w.is_grounded("box"),
            Some(true),
            "at zero gravity the +Y fallback makes a floor contact ground"
        );
    }

    #[test]
    fn cast_ray_3d_and_ground_height_at_report_the_world() {
        let scene = scene_with(vec![ground_3d(), falling_box_3d()]);
        let mut w = PhysicsWorld::from_scene(&scene);
        // Rays read the broad-phase BVH, which the pipeline step
        // builds: a fresh world has an empty BVH, so step once first
        // (zero gravity, so nothing moves and the exact heights
        // below still hold).
        w.set_gravity(Vec3::zero());
        w.step(w.timestep);
        // Ground top is y=0 (box at y=-0.5, 1 m thick). At x=0 the
        // falling box (1 m cube at y=5) is in the way first: its top
        // is y=5.5. Excluding the box, the ray reaches the ground.
        assert_eq!(w.ground_height_at(0.0, 0.0, 10.0, None), Some(5.5));
        // The falling box sits at y=5 (1 m cube): its top is y=5.5,
        // so a ray from above hits the box before the ground.
        assert_eq!(w.ground_height_at(0.0, 0.0, 10.0, Some("box")), Some(0.0));
        let hit = w
            .cast_ray_3d(
                Vec3::new(0.0, 10.0, 0.0),
                Vec3::new(0.0, -1.0, 0.0),
                100.0,
                None,
            )
            .expect("downward ray hits the box");
        assert!(
            (hit.distance - 4.5).abs() < 0.01,
            "hit distance={}",
            hit.distance
        );
        assert!(
            (hit.point.y - 5.5).abs() < 0.01,
            "hit point={:?}",
            hit.point
        );
        assert!(hit.normal.y > 0.9, "hit normal points up: {:?}", hit.normal);
        assert_eq!(hit.object_id.as_deref(), Some("box"));
        // Finite f32 directions can still overflow a squared f32 norm;
        // normalization must preserve their direction and hit distance.
        let huge_hit = w
            .cast_ray_3d(
                Vec3::new(0.0, 10.0, 0.0),
                Vec3::new(0.0, -f32::MAX, 0.0),
                100.0,
                None,
            )
            .expect("a very large finite downward direction still hits the box");
        assert!((huge_hit.distance - hit.distance).abs() < 0.01);
        assert_eq!(huge_hit.object_id.as_deref(), Some("box"));
        // Excluding the box, the same ray reaches the ground.
        let hit2 = w
            .cast_ray_3d(
                Vec3::new(0.0, 10.0, 0.0),
                Vec3::new(0.0, -1.0, 0.0),
                100.0,
                Some("box"),
            )
            .expect("ray excluding the box hits the ground");
        assert!(
            (hit2.distance - 10.0).abs() < 0.01,
            "hit2 distance={}",
            hit2.distance
        );
        assert_eq!(hit2.object_id.as_deref(), Some("ground"));
        // Open sky beside the box: the ground is still there (20 m
        // wide), so a ray at x=9 hits it; a ray from below the ground
        // pointing down finds nothing.
        assert_eq!(w.ground_height_at(9.0, 0.0, 10.0, None), Some(0.0));
        assert_eq!(
            w.cast_ray_3d(
                Vec3::new(0.0, -5.0, 0.0),
                Vec3::new(0.0, -1.0, 0.0),
                10.0,
                None
            ),
            None
        );
        // Bad inputs return None, never panic.
        assert_eq!(
            w.cast_ray_3d(Vec3::new(0.0, 10.0, 0.0), Vec3::zero(), 10.0, None),
            None
        );
        assert_eq!(
            w.cast_ray_3d(
                Vec3::new(0.0, 10.0, 0.0),
                Vec3::new(0.0, -1.0, 0.0),
                0.0,
                None
            ),
            None
        );
        assert_eq!(w.ground_height_at(f32::NAN, 0.0, 10.0, None), None);
    }

    // --- Whole-world snapshots (netcode rollback restores) ---

    #[test]
    fn snapshot_restore_is_bit_exact_mid_fall_and_at_rest() {
        // The netcode proof depends on this: a snapshot taken mid-fall
        // (and one taken at rest in contact) must restore a world
        // that steps onward BIT-EXACTLY like the uninterrupted run —
        // positions, velocities, and groundedness all equal, not just
        // close. A rebuild-from-scene restore fails this after ground
        // contact (warm-start loss); the serde whole-world snapshot
        // must not.
        let scene = scene_with(vec![ground_3d(), falling_box_3d()]);
        let mut w = PhysicsWorld::from_scene(&scene);
        // Mid-fall snapshot (30 ticks in, still airborne).
        step_seconds(&mut w, 0.5);
        let mid = w.snapshot_worlds_json().expect("snapshot mid-fall");
        // Run on to rest (3 s total), then restore the mid-fall
        // snapshot into a second world and re-run the same span: the
        // two must agree exactly at every checked point, including
        // through the landing.
        step_seconds(&mut w, 2.5);
        let rest_pos = w.position_of("box").expect("box rest");
        assert!((rest_pos.y - 0.5).abs() < 0.06, "box must be at rest");
        assert_eq!(w.is_grounded("box"), Some(true));

        let mut w2 = PhysicsWorld::from_scene(&scene);
        w2.restore_worlds_json(&mid).expect("restore mid-fall");
        // Handles survive the round-trip: lookups still work.
        assert_eq!(w2.body_count(), 2);
        assert!(w2.position_of("box").is_some());
        step_seconds(&mut w2, 2.5);
        assert_eq!(
            w2.position_of("box"),
            w.position_of("box"),
            "restored world must land at the exact same position"
        );
        assert_eq!(
            w2.velocity_of("box"),
            w.velocity_of("box"),
            "restored world must have the exact same rest velocity"
        );
        assert_eq!(w2.is_grounded("box"), Some(true));

        // At-rest snapshot: restore and step 60 more ticks — the ball
        // must not move at all (exact equality, not a tolerance).
        let at_rest = w.snapshot_worlds_json().expect("snapshot at rest");
        let mut w3 = PhysicsWorld::from_scene(&scene);
        w3.restore_worlds_json(&at_rest).expect("restore at rest");
        step_seconds(&mut w3, 1.0);
        assert_eq!(
            w3.position_of("box"),
            w.position_of("box"),
            "restored resting ball must not drift by even one float bit"
        );
        assert_eq!(w3.velocity_of("box"), w.velocity_of("box"));
    }

    #[test]
    fn snapshot_restore_rejects_garbage_and_keeps_gravity() {
        let scene = scene_with(vec![ground_3d(), falling_box_3d()]);
        let mut w = PhysicsWorld::from_scene(&scene);
        assert!(w.restore_worlds_json("").is_err());
        assert!(w.restore_worlds_json("not json").is_err());
        assert!(w.restore_worlds_json("{}").is_err());
        // Custom gravity survives the round-trip.
        w.set_gravity(Vec3::new(0.0, -3.0, 0.0));
        let snap = w.snapshot_worlds_json().expect("snapshot");
        let mut w2 = PhysicsWorld::from_scene(&scene);
        w2.restore_worlds_json(&snap).expect("restore");
        assert_eq!(w2.gravity, Vec3::new(0.0, -3.0, 0.0));
    }

    #[test]
    fn snapshot_restore_rejects_unrelated_world_without_mutating_target() {
        let source = PhysicsWorld::from_scene(&scene_with(vec![falling_box_3d()]));
        let snapshot = source.snapshot_worlds_json().expect("snapshot");

        let mut unrelated_box = falling_box_3d();
        unrelated_box.id = "unrelated-box".to_string();
        let mut target = PhysicsWorld::from_scene(&scene_with(vec![unrelated_box]));
        target.set_gravity(Vec3::new(0.0, -3.0, 0.0));
        let before = target.position_of("unrelated-box");
        let gravity_before = target.gravity;

        assert!(target.restore_worlds_json(&snapshot).is_err());
        assert_eq!(target.position_of("unrelated-box"), before);
        assert_eq!(target.gravity, gravity_before);

        let mut resized_box = falling_box_3d();
        resized_box.scale = Vec3::new(2.0, 2.0, 2.0);
        let mut resized_target = PhysicsWorld::from_scene(&scene_with(vec![resized_box]));
        let before = resized_target.position_of("box");
        assert!(resized_target.restore_worlds_json(&snapshot).is_err());
        assert_eq!(resized_target.position_of("box"), before);
    }

    #[test]
    fn snapshot_restore_round_trips_fem_state_and_rejects_other_topology() {
        let mut source = PhysicsWorld::new();
        source
            .add_tetrahedral_body("fem-object", tetrahedral_body())
            .expect("add source body");
        source.step_tick();
        let snapshot = source.snapshot_worlds_json().expect("FEM snapshot");
        let expected = source
            .tetrahedral_body("fem-object")
            .expect("source body")
            .nodes
            .clone();

        let mut target = PhysicsWorld::new();
        target
            .add_tetrahedral_body("fem-object", tetrahedral_body())
            .expect("add target body");
        target
            .restore_worlds_json(&snapshot)
            .expect("restore FEM snapshot");
        assert_eq!(
            target
                .tetrahedral_body("fem-object")
                .expect("restored body")
                .nodes,
            expected
        );
        source.step_tick();
        target.step_tick();
        assert_eq!(
            target.tetrahedral_body("fem-object").unwrap().nodes,
            source.tetrahedral_body("fem-object").unwrap().nodes,
            "restored FEM body must continue deterministically"
        );

        let mut mismatched_body = tetrahedral_body();
        mismatched_body.rest_positions[1][0] = 1.25;
        let mut mismatched = PhysicsWorld::new();
        mismatched
            .add_tetrahedral_body("fem-object", mismatched_body)
            .expect("add different valid topology");
        let before = mismatched
            .tetrahedral_body("fem-object")
            .unwrap()
            .nodes
            .clone();
        assert!(mismatched.restore_worlds_json(&snapshot).is_err());
        assert_eq!(
            mismatched.tetrahedral_body("fem-object").unwrap().nodes,
            before
        );
    }

    #[test]
    fn rejects_non_finite_mutations_and_keeps_snapshots_valid() {
        let scene = scene_with(vec![falling_box_3d()]);
        let mut world = PhysicsWorld::from_scene(&scene);
        let before = world.velocity_of("box").unwrap();
        let gravity_before = world.gravity;
        assert!(!world.set_gravity(Vec3::new(f32::NAN, 0.0, 0.0)));
        assert_eq!(world.gravity, gravity_before);
        assert!(!world.set_linear_velocity("box", Vec3::new(f32::INFINITY, 0.0, 0.0)));
        assert!(!world.set_angular_velocity("box", Vec3::new(0.0, f32::NAN, 0.0)));
        assert!(!world.apply_force("box", Vec3::new(0.0, 0.0, f32::INFINITY)));
        assert!(!world.apply_impulse("box", Vec3::new(f32::NAN, 0.0, 0.0)));
        assert_eq!(world.velocity_of("box"), Some(before));
        assert!(world.snapshot_worlds_json().is_ok());
    }

    #[test]
    fn rejects_invalid_authored_objects_without_insertion_or_auto_mutation() {
        let mut world = PhysicsWorld::new();
        for mut object in [falling_box_3d(), falling_box_3d()] {
            object.position.x = f32::NAN;
            assert!(!world.add_object(&object));
        }
        let mut object = falling_box_3d();
        object.rotation.z = f32::INFINITY;
        assert!(!world.add_object(&object));
        let mut object = falling_box_3d();
        object.scale.y = f32::NAN;
        assert!(!world.add_object(&object));
        let mut object = falling_box_3d();
        object.physics.mass_kg = f32::INFINITY;
        assert!(!world.add_object(&object));
        let mut object = falling_box_3d();
        object.physics.friction = f32::NAN;
        assert!(!world.add_object(&object));
        let mut object = falling_box_3d();
        object.physics.restitution = f32::INFINITY;
        assert!(!world.add_object(&object));
        let mut object = falling_box_3d();
        object.physics.gravity_scale = f32::NAN;
        assert!(!world.add_object(&object));
        assert_eq!(world.body_count(), 0);

        let mut auto = falling_box_3d();
        auto.auto_collider.enabled = true;
        auto.physics.enabled = false;
        auto.position.z = f32::INFINITY;
        let original = auto.clone();
        assert!(!world.add_object_auto(&mut auto, None));
        assert_eq!(auto.physics.enabled, original.physics.enabled);
        assert_eq!(auto.physics.shape, original.physics.shape);
        assert_eq!(auto.auto_collider.picked, original.auto_collider.picked);
        let mesh = MeshInfo {
            vertex_count: 0,
            triangle_count: 0,
            is_convex: true,
            is_terrain: false,
            extents: [1.0, f32::INFINITY, 1.0],
        };
        let mut auto = falling_box_3d();
        auto.auto_collider.enabled = true;
        let original = auto.clone();
        assert!(!world.add_object_auto(&mut auto, Some(&mesh)));
        assert_eq!(auto.physics.enabled, original.physics.enabled);
        assert_eq!(auto.physics.shape, original.physics.shape);
        assert_eq!(auto.auto_collider.picked, original.auto_collider.picked);
        assert_eq!(world.body_count(), 0);
        assert!(world.snapshot_worlds_json().is_ok());

        let scene = scene_with(vec![{
            let mut o = falling_box_3d();
            o.position.x = f32::NAN;
            o
        }]);
        assert_eq!(PhysicsWorld::from_scene(&scene).body_count(), 0);
        let mut scene = scene_with(vec![{
            let mut o = falling_box_3d();
            o.auto_collider.enabled = true;
            o.scale.x = f32::INFINITY;
            o
        }]);
        let enabled_before = scene.objects[0].physics.enabled;
        let shape_before = scene.objects[0].physics.shape;
        let picked_before = scene.objects[0].auto_collider.picked;
        assert_eq!(PhysicsWorld::from_scene_auto(&mut scene).body_count(), 0);
        assert_eq!(scene.objects[0].physics.enabled, enabled_before);
        assert_eq!(scene.objects[0].physics.shape, shape_before);
        assert_eq!(scene.objects[0].auto_collider.picked, picked_before);
        assert!(PhysicsWorld::new().snapshot_worlds_json().is_ok());
    }
}
