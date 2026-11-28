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
//! - Rotation is synced back to the scene for 2D bodies only (as
//!   `rotation.z`); 3D rotation stays as authored until a quaternion->
//!   Euler conversion lands.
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
    pick_collider, ColliderKind, DispatchRegistry, GameObject, MeshInfo, ObjectKind, Scene,
    Shape, Vec3,
};
use std::collections::HashMap;
use std::sync::mpsc;

/// Rapier 2D prelude (aliased so the 2D and 3D types never collide).
use rapier2d::prelude as r2;
/// Rapier 3D prelude.
use rapier3d::prelude as r3;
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
    let hx = (s.x / 2.0).max(0.001);
    let hy = (s.y / 2.0).max(0.001);
    let hz = (s.z / 2.0).max(0.001);
    let density = density_for(p.mass_kg, shape_volume_3d(kind.to_shape(), s));
    let builder = match kind {
        ColliderKind::Sphere | ColliderKind::Circle2d => {
            r3::ColliderBuilder::ball((s.x.max(s.y).max(s.z) / 2.0).max(0.001))
        }
        ColliderKind::Capsule => {
            let radius = (s.x.max(s.z) / 2.0).max(0.001);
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
        ColliderKind::Heightfield | ColliderKind::Box | ColliderKind::Box2d | ColliderKind::Auto => {
            r3::ColliderBuilder::cuboid(hx, hy, hz)
        }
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
    let hx = (s.x / 2.0).max(0.001);
    let hy = (s.y / 2.0).max(0.001);
    let density = density_for(p.mass_kg, shape_volume_2d(kind.to_shape(), s));
    let builder = match kind {
        ColliderKind::Sphere | ColliderKind::Circle2d => {
            r2::ColliderBuilder::ball((s.x.max(s.y) / 2.0).max(0.001))
        }
        ColliderKind::Capsule => {
            let radius = (s.x / 2.0).max(0.001);
            let half_height = (hy - radius).max(0.0);
            r2::ColliderBuilder::capsule_y(half_height, radius)
        }
        ColliderKind::ConvexHull => {
            match r2::SharedShape::convex_hull(&box_corners_2d(hx, hy)) {
                Some(shape) => r2::ColliderBuilder::new(shape),
                None => r2::ColliderBuilder::cuboid(hx, hy),
            }
        }
        ColliderKind::Trimesh => {
            let corners = box_corners_2d(hx, hy);
            match r2::SharedShape::trimesh(corners, vec![[0, 1, 2], [0, 2, 3]]) {
                Ok(shape) => r2::ColliderBuilder::new(shape),
                Err(_) => r2::ColliderBuilder::cuboid(hx, hy),
            }
        }
        // Heightfield: scale-rect approximation (see 3D doc comment).
        ColliderKind::Heightfield | ColliderKind::Box | ColliderKind::Box2d | ColliderKind::Auto => {
            r2::ColliderBuilder::cuboid(hx, hy)
        }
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
    /// Fixed tick length in seconds. Default [`DEFAULT_TIMESTEP`] (1/60).
    pub timestep: f32,
    /// Rapier substeps per fixed tick. Default [`DEFAULT_SUBSTEPS`] (4),
    /// so each Rapier substep is `timestep / 4` seconds.
    pub substeps: usize,
    world2d: r2::PhysicsWorld,
    world3d: r3::PhysicsWorld,
    bodies: Vec<BodyRecord>,
    by_id: HashMap<String, usize>,
    accumulator: f32,
    collision_events: Vec<CollisionEventInfo>,
    dispatch: DispatchRegistry<String>,
}

impl Default for PhysicsWorld {
    fn default() -> Self {
        Self::new()
    }
}

impl PhysicsWorld {
    /// Empty world: Earth gravity, 1/60 s fixed timestep, 4 substeps.
    pub fn new() -> Self {
        let mut world2d = r2::PhysicsWorld::new();
        let mut world3d = r3::PhysicsWorld::new();
        world2d.gravity = r2::Vector::new(DEFAULT_GRAVITY.x, DEFAULT_GRAVITY.y);
        world3d.gravity =
            r3::Vector::new(DEFAULT_GRAVITY.x, DEFAULT_GRAVITY.y, DEFAULT_GRAVITY.z);
        Self {
            gravity: DEFAULT_GRAVITY,
            timestep: DEFAULT_TIMESTEP,
            substeps: DEFAULT_SUBSTEPS,
            world2d,
            world3d,
            bodies: Vec::new(),
            by_id: HashMap::new(),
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
    pub fn set_gravity(&mut self, gravity: Vec3) {
        self.gravity = gravity;
        self.world2d.gravity = r2::Vector::new(gravity.x, gravity.y);
        self.world3d.gravity = r3::Vector::new(gravity.x, gravity.y, gravity.z);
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
    /// Returns `false` — and changes nothing — when the id has no body
    /// or the body is static (a fixed body has no velocity to set).
    pub fn set_linear_velocity(&mut self, id: &str, velocity: Vec3) -> bool {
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
    /// body is static.
    pub fn set_angular_velocity(&mut self, id: &str, velocity: Vec3) -> bool {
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

    /// Add a continuous force (N) to a dynamic body, waking it up.
    /// Rapier semantics, documented because they surprise: the force
    /// is **added** to the body's persistent user force and is applied
    /// at **every** step until it is cleared with
    /// [`reset_forces`](Self::reset_forces). A controller that issues a
    /// force once per frame must therefore reset first (the
    /// controllers crate's `PhysicsWorldSink` does exactly that), or
    /// the same force accumulates without bound. Returns `false` —
    /// and changes nothing — when the id has no body or the body is
    /// static.
    pub fn apply_force(&mut self, id: &str, force: Vec3) -> bool {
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
    /// — and changes nothing — when the id has no body or the body is
    /// static.
    pub fn apply_impulse(&mut self, id: &str, impulse: Vec3) -> bool {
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

    /// Simulated mass of a body in kg, as computed by Rapier from its
    /// colliders' density × volume — approximately the configured
    /// `PhysicsProps::mass_kg` (the collider density is derived from
    /// it at insertion). Fixed bodies report the same collider-derived
    /// number they would have were they dynamic — Rapier 0.36.1's
    /// `RigidBody::mass()` reads the local mass props, and the "zero
    /// for fixed bodies" line in its doc comment does not hold in
    /// practice (a fixed ground with default `mass_kg` 1.0 reports
    /// 1.0). Only the solver treats a fixed body as infinitely heavy
    /// (effective inverse mass zero), so do not read this as "how
    /// heavy it acts". Unknown ids return `None`.
    pub fn mass(&self, id: &str) -> Option<f32> {
        let rec = self.bodies.get(*self.by_id.get(id)?)?;
        if rec.is_2d {
            Some(self.world2d.bodies[rec.body2d?].mass())
        } else {
            Some(self.world3d.bodies[rec.body3d?].mass())
        }
    }

    /// Whether a dynamic body is currently resting on something below
    /// it. True when the body has an active narrow-phase contact whose
    /// world-space normal points upward within 45° of +Y — i.e. the
    /// other body is underneath it. False in mid-air, and false for
    /// side-only (wall) contacts, which have a near-horizontal normal.
    /// The check reads the live narrow phase, so it reflects the
    /// contacts of the last step (before any step, nothing is in
    /// contact and this is `false`). Static bodies are never grounded
    /// (`Some(false)`); unknown ids return `None`.
    ///
    /// "Up" here is +Y, the world's up axis — not the gravity
    /// direction, so with a custom gravity (e.g. zero-gravity
    /// top-down) this still answers "is something below me", which is
    /// what the platformer jump gate needs.
    pub fn is_grounded(&self, id: &str) -> Option<bool> {
        let rec = self.bodies.get(*self.by_id.get(id)?)?;
        if rec.is_static {
            return Some(false);
        }
        if rec.is_2d {
            let collider = rec.collider2d?;
            Some(self.is_grounded_2d(collider))
        } else {
            let collider = rec.collider3d?;
            Some(self.is_grounded_3d(collider))
        }
    }

    /// Grounded check for a 2D collider: any active contact pair whose
    /// manifold normal points from the other collider toward this one
    /// with an upward component above cos(45°).
    fn is_grounded_2d(&self, collider: r2::ColliderHandle) -> bool {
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
                let up = if ours_is_first { -n.y } else { n.y };
                if up > UP_COS {
                    return true;
                }
            }
        }
        false
    }

    /// Grounded check for a 3D collider, same rule as
    /// [`is_grounded_2d`](Self::is_grounded_2d).
    fn is_grounded_3d(&self, collider: r3::ColliderHandle) -> bool {
        const UP_COS: f32 = std::f32::consts::FRAC_1_SQRT_2; // cos(45°)
        for pair in self.world3d.narrow_phase.contact_pairs_with(collider) {
            if !pair.has_any_active_contact() {
                continue;
            }
            let ours_is_first = pair.collider1 == collider;
            let iso = self.world3d.colliders[pair.collider1].position();
            for manifold in pair.solver_manifolds() {
                let n = iso.transform_vector(manifold.local_n1);
                let up = if ours_is_first { -n.y } else { n.y };
                if up > UP_COS {
                    return true;
                }
            }
        }
        false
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
    /// Returns `false` when the object has physics disabled, has an
    /// unphysical kind (Light/Camera/Text), or its id is already present.
    pub fn add_object(&mut self, obj: &GameObject) -> bool {
        if !obj.physics.enabled || self.by_id.contains_key(&obj.id) {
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

    /// Place one object with automatic collision setup (the viewport
    /// drop path): pick its collider via [`auto_collider_for`] from
    /// `mesh` when supplied, else from kind + scale, write the pick
    /// back into the object (`auto_collider.picked`,
    /// `physics.shape = pick.to_shape()`, `physics.enabled = true`),
    /// and insert the body with the refined Rapier shape.
    /// Returns `false` — and touches nothing — when
    /// `auto_collider.enabled` is false, the kind is unphysical
    /// (Light/Camera/Text), or the id is already present.
    pub fn add_object_auto(&mut self, obj: &mut GameObject, mesh: Option<&MeshInfo>) -> bool {
        if !obj.auto_collider.enabled || self.by_id.contains_key(&obj.id) {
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

    fn add_object_2d_auto(&mut self, obj: &GameObject, kind: ColliderKind, is_static: bool) -> bool {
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

    fn add_object_3d_auto(&mut self, obj: &GameObject, kind: ColliderKind, is_static: bool) -> bool {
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
        ));
        let (body_handle, collider_handle) = self.world3d.insert(body, collider);
        self.record(BodyRecord {
            object_id: obj.id.clone(),
            shape: p.shape,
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
        let hx = (s.x / 2.0).max(0.001);
        let hy = (s.y / 2.0).max(0.001);
        let radius = (s.x.max(s.y) / 2.0).max(0.001);
        let density = density_for(p.mass_kg, shape_volume_2d(p.shape, s));
        let collider = match p.shape {
            Shape::Sphere => r2::ColliderBuilder::ball(radius),
            Shape::Box => r2::ColliderBuilder::cuboid(hx, hy),
            Shape::Capsule => {
                let half_height = (hy - radius).max(0.0);
                r2::ColliderBuilder::capsule_y(half_height, radius)
            }
            // No mesh data on a GameObject (only an asset path): use the
            // scale box until the importers crate supplies trimesh data.
            Shape::Mesh => r2::ColliderBuilder::cuboid(hx, hy),
            Shape::Plane => r2::ColliderBuilder::new(r2::SharedShape::halfspace(
                r2::Vector::new(0.0, 1.0),
            )),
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
        let hx = (s.x / 2.0).max(0.001);
        let hy = (s.y / 2.0).max(0.001);
        let hz = (s.z / 2.0).max(0.001);
        let radius = (s.x.max(s.y).max(s.z) / 2.0).max(0.001);
        let density = density_for(p.mass_kg, shape_volume_3d(p.shape, s));
        let collider = match p.shape {
            Shape::Sphere => r3::ColliderBuilder::ball(radius),
            Shape::Box => r3::ColliderBuilder::cuboid(hx, hy, hz),
            Shape::Capsule => {
                let half_height = (hy - radius).max(0.0);
                r3::ColliderBuilder::capsule_y(half_height, radius)
            }
            // See 2D note: Mesh is a scale-box approximation in v0.1.
            Shape::Mesh => r3::ColliderBuilder::cuboid(hx, hy, hz),
            Shape::Plane => r3::ColliderBuilder::new(r3::SharedShape::halfspace(
                r3::Vector::new(0.0, 1.0, 0.0),
            )),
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
        ));
        let (body_handle, collider_handle) = self.world3d.insert(body, collider);
        self.record(BodyRecord {
            object_id: obj.id.clone(),
            shape: p.shape,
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
    /// smaller than one tick waits for the next call.
    pub fn step(&mut self, dt: f32) {
        if dt <= 0.0 || !dt.is_finite() {
            return;
        }
        self.accumulator += dt;
        let mut ticks = 0;
        while self.accumulator >= self.timestep && ticks < MAX_TICKS_PER_STEP {
            self.accumulator -= self.timestep;
            self.step_tick();
            ticks += 1;
        }
        // If the caller stalled for far longer than the cap, drop the
        // backlog instead of spiral-of-death catch-up.
        if self.accumulator >= self.timestep {
            self.accumulator = 0.0;
        }
    }

    /// Advance exactly one fixed tick (`timestep` seconds), split into
    /// `substeps` Rapier substeps of `timestep / substeps` each.
    pub fn step_tick(&mut self) {
        let substeps = self.substeps.max(1);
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
            self.world3d.step_with_events(&(), &collector);
            self.drain_3d_events(&collision_rx);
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
    /// id). 2D bodies also write their angle into `rotation.z`. 3D
    /// rotation is left as authored in v0.1 (see module docs).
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
        serde_json::to_string(&(&self.world2d, &self.world3d)).map_err(|e| e.to_string())
    }

    /// Restore both Rapier worlds from [`snapshot_worlds_json`](Self::snapshot_worlds_json).
    /// The engine-level records (`BodyRecord`s, `by_id`) are kept as
    /// they are — handles survive the round-trip — but the transient
    /// collision-event queue is cleared (its events belong to the
    /// discarded timeline) and `gravity` is re-read from the restored
    /// 3D world. The accumulator is untouched (the rollback adapter
    /// steps with `step_tick`, never the accumulator path).
    pub fn restore_worlds_json(&mut self, json: &str) -> Result<(), String> {
        let (world2d, world3d): (r2::PhysicsWorld, r3::PhysicsWorld) =
            serde_json::from_str(json).map_err(|e| e.to_string())?;
        let g = world3d.gravity;
        self.world2d = world2d;
        self.world3d = world3d;
        self.gravity = Vec3::new(g.x, g.y, g.z);
        self.collision_events.clear();
        Ok(())
    }
}

/// Density (mass / volume) for a collider so the simulated mass matches
/// `PhysicsProps.mass_kg`. Falls back to density 1.0 for degenerate input.
fn density_for(mass_kg: f32, volume: f32) -> f32 {
    if mass_kg > 0.0 && volume > 0.0 && volume.is_finite() {
        (mass_kg / volume).clamp(0.001, 1.0e6)
    } else {
        1.0
    }
}

fn shape_volume_3d(shape: Shape, scale: Vec3) -> f32 {
    let r = (scale.x.max(scale.y).max(scale.z) / 2.0).max(0.001);
    match shape {
        Shape::Sphere => 4.0 / 3.0 * std::f32::consts::PI * r * r * r,
        Shape::Box | Shape::Mesh | Shape::Plane => {
            (scale.x.max(0.001)) * (scale.y.max(0.001)) * (scale.z.max(0.001))
        }
        Shape::Capsule => {
            let cyl_len = (scale.y - 2.0 * r).max(0.0);
            std::f32::consts::PI * r * r * cyl_len + 4.0 / 3.0 * std::f32::consts::PI * r * r * r
        }
    }
}

fn shape_volume_2d(shape: Shape, scale: Vec3) -> f32 {
    let r = (scale.x.max(scale.y) / 2.0).max(0.001);
    match shape {
        Shape::Sphere => std::f32::consts::PI * r * r,
        Shape::Box | Shape::Mesh | Shape::Plane => {
            (scale.x.max(0.001)) * (scale.y.max(0.001))
        }
        Shape::Capsule => {
            let cyl_len = (scale.y - 2.0 * r).max(0.0);
            2.0 * r * cyl_len + std::f32::consts::PI * r * r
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
    use std::collections::HashMap;

    fn scene_with(objects: Vec<GameObject>) -> Scene {
        Scene {
            name: "Test".to_string(),
            objects,
            events: vec![],
            background: [0.0, 0.0, 0.0],
            lighting_quality: QualityMode::Auto,
            frame_gen: FrameGenMode::Auto,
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

    #[test]
    fn defaults_are_earth_gravity_60hz_4_substeps() {
        let w = PhysicsWorld::new();
        assert_eq!(w.gravity, Vec3::new(0.0, -9.81, 0.0));
        assert!((w.timestep - 1.0 / 60.0).abs() < f32::EPSILON);
        assert_eq!(w.substeps, 4);
        assert_eq!(w.body_count(), 0);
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
        meshes.insert("ball".to_string(), mesh_info([1.0, 1.05, 0.95], true, false));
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
        for id in ["sprite", "prop", "character", "ball", "concave", "terrain", "overridden"] {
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
        assert_eq!(world.collider_kind_of("dyn-concave"), Some(ColliderKind::ConvexHull));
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
    fn mass_returns_configured_mass_and_collider_derived_mass_for_fixed() {
        let scene = scene_with(vec![ground_3d(), falling_box_3d(), falling_box_2d()]);
        let w = PhysicsWorld::from_scene(&scene);
        // Both dynamic boxes were configured with mass_kg = 2.0.
        let m3 = w.mass("box").expect("box mass");
        assert!((m3 - 2.0).abs() < 0.01, "3D mass={m3} (expected ~2.0)");
        let m2 = w.mass("box2d").expect("box2d mass");
        assert!((m2 - 2.0).abs() < 0.01, "2D mass={m2} (expected ~2.0)");
        // Fixed bodies report their collider-derived mass (see the
        // `mass()` docs: Rapier 0.36.1 does not zero it) — the ground
        // was built with the default mass_kg, so it is positive, not 0.
        let mg = w.mass("ground").expect("ground mass");
        assert!(
            mg > 0.0,
            "fixed ground mass={mg} (expected collider-derived > 0)"
        );
        assert_eq!(w.mass("nope"), None);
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
}
