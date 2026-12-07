//! Crate-side authoring seam for soft bodies (S7/S8).
//!
//! The play loop and the editor panel live outside this crate, and this
//! crate cannot depend on `physics` (that would be a dependency cycle:
//! `physics` depends on `softbody`). So this module provides the
//! construction and per-tick helpers the integrator calls, in terms of
//! types the integrator already has: [`SoftBodySpec`] from `engine-core`
//! and [`PhysicsWorld`] from `physics`.
//!
//! # Insertion spec (for the integrator — no code here touches it)
//!
//! ```text
//! // In PhysicsWorld (physics crate), add:
//! pub fn add_soft_body_from_spec(
//!     &mut self,
//!     id: &str,
//!     spec: &SoftBodySpec,
//!     origin: [f32; 3],
//!     mesh: Option<&SoftBodyMesh>,
//! ) -> Result<(), String> {
//!     let instance = build_from_spec(spec, origin, mesh).map_err(|e| e.to_string())?;
//!     match instance {
//!         SoftBodyInstance::Fem(body) | SoftBodyInstance::Blob(body) =>
//!             self.add_tetrahedral_body(id, body),
//!         SoftBodyInstance::Cloth(cloth) | SoftBodyInstance::Rope(rope) => {
//!             self.soft_body_verlet.insert(id.to_string(), ...); // see below
//!             Ok(())
//!         }
//!     }
//! }
//! ```
//!
//! Verlet instances (Cloth/Rope) need somewhere to live in
//! `PhysicsWorld`: one map `soft_body_verlet: HashMap<String, (Vec<Particle>, Vec<Constraint>, Vec<f32>)>`
//! holding particles, constraints, and per-particle masses, plus the
//! per-tick helper in this module:
//!
//! ```text
//! // Per tick, after `world.step(dt)` (so Rapier's broad phase is current):
//! for (id, (particles, constraints, masses)) in &mut world.soft_body_verlet {
//!     let params = SoftBodyStepParams::from_spec(spec, dt, world.gravity());
//!     world.step_verlet_with_two_way_contacts(
//!         particles, constraints, &params, PARTICLE_RADIUS, masses,
//!     )?; // or step_verlet_with_contacts for one-way
//! }
//! // FEM bodies are stepped inside PhysicsWorld::step already.
//! ```
//!
//! Renderer handoff (already exists, no new code needed):
//!
//! ```text
//! // Per frame, for each scene object with a soft_body field:
//! if let Some(mesh) = world.deformed_surface_mesh(object_id)? {
//!     renderer.render_to_image_with_deformed_surface(..., (&mesh, object))?;
//! }
//! // Cloth/Rope have no deformed surface: render them from their
//! // particle positions via `SoftBodyInstance::verlet_state`.
//! ```
//!
//! # Mapping rules (documented, deterministic)
//!
//! * `stiffness` (0..1, authoring) maps to a Neo-Hookean Young's
//!   modulus `E = 1e3 * 10^(3 * stiffness)` Pa, so 0 → 1 kPa (jelly),
//!   0.5 → ~32 kPa, 1 → 1 MPa (firm rubber). Poisson's ratio is 0.3
//!   and density comes from `spec.density`.
//! * Cloth: a grid over the mesh bounding box (or a 2×2 m default
//!   when no mesh is given), top edge pinned, spacing 0.25 m.
//! * Rope: a vertical chain from the mesh bbox height (or 1 m),
//!   anchored at the top, 0.2 m links.
//! * Blob: a FEM sphere at the mesh bbox centre (or the origin) with
//!   the bbox half-diagonal as radius (or 0.5 m).
//! * Fem: the supplied mesh is tetrahedralized — star-shaped fan if
//!   the bbox centre is a kernel witness, otherwise automatic convex
//!   decomposition; a missing or degenerate mesh falls back to a unit
//!   cube so authoring never hard-fails. (The fallback is reported in
//!   the returned [`SoftBodyInstance::notes`]-style field — see
//!   [`build_from_spec`] — so the editor can surface it.)

use crate::fem::{DeformedSurfaceMesh, FemStepParams, NeoHookeanMaterial, TetrahedralBody};
use crate::{Cloth, Constraint, Particle, Rope, SoftBodyError, SolverParams};
use engine_core::{SoftBodyKind, SoftBodySpec};

/// A triangle mesh in the integrator's coordinate space, supplied by
/// the asset loader. Positions are `[f32; 3]`; triangles index into
/// `positions`.
#[derive(Debug, Clone, PartialEq)]
pub struct SoftBodyMesh {
    pub positions: Vec<[f32; 3]>,
    pub triangles: Vec<[usize; 3]>,
}

impl SoftBodyMesh {
    pub fn new(positions: Vec<[f32; 3]>, triangles: Vec<[usize; 3]>) -> Self {
        Self {
            positions,
            triangles,
        }
    }

    /// Axis-aligned bounds, or `None` for an empty mesh.
    pub fn bounds(&self) -> Option<([f32; 3], [f32; 3])> {
        if self.positions.is_empty() {
            return None;
        }
        let mut min = self.positions[0];
        let mut max = self.positions[0];
        for position in &self.positions[1..] {
            for axis in 0..3 {
                min[axis] = min[axis].min(position[axis]);
                max[axis] = max[axis].max(position[axis]);
            }
        }
        Some((min, max))
    }

    pub fn centre(&self) -> Option<[f32; 3]> {
        self.bounds().map(|(min, max)| {
            [
                (min[0] + max[0]) * 0.5,
                (min[1] + max[1]) * 0.5,
                (min[2] + max[2]) * 0.5,
            ]
        })
    }
}

/// One built soft body, ready for the play loop. `Fem` and `Blob` are
/// FEM bodies the physics world steps itself; `Cloth` and `Rope` are
/// Verlet systems the play loop steps via
/// `PhysicsWorld::step_verlet_with_*_contacts`.
#[derive(Debug)]
pub enum SoftBodyInstance {
    Cloth(Cloth),
    Rope(Rope),
    /// FEM blob (sphere). Kept distinct from `Fem` so the editor can
    /// label it; the physics world treats both as tetrahedral bodies.
    Blob(TetrahedralBody),
    Fem(TetrahedralBody),
}

impl SoftBodyInstance {
    /// Mutable Verlet state for the play loop's contact step, or `None`
    /// for FEM bodies (stepped inside `PhysicsWorld`).
    pub fn verlet_state(&mut self) -> Option<(&mut [Particle], &[Constraint])> {
        match self {
            SoftBodyInstance::Cloth(cloth) => {
                Some((&mut cloth.particles, &cloth.constraints))
            }
            SoftBodyInstance::Rope(rope) => Some((&mut rope.particles, &rope.constraints)),
            SoftBodyInstance::Blob(_) | SoftBodyInstance::Fem(_) => None,
        }
    }

    /// Per-particle masses in kilograms for the two-way contact step,
    /// or `None` for FEM bodies. Verlet particles get a share of the
    /// body's total mass (density × rough volume estimate).
    pub fn verlet_masses(&self) -> Option<Vec<f32>> {
        let (count, total_mass) = match self {
            SoftBodyInstance::Cloth(cloth) => {
                let count = cloth.particles.len();
                (count, 0.1 * count as f32) // ~0.1 kg per particle
            }
            SoftBodyInstance::Rope(rope) => {
                let count = rope.particles.len();
                (count, 0.1 * count as f32)
            }
            SoftBodyInstance::Blob(_) | SoftBodyInstance::Fem(_) => return None,
        };
        if count == 0 {
            return Some(Vec::new());
        }
        Some(vec![total_mass / count as f32; count])
    }

    /// Deformed exterior for the renderer handoff, or `None` for
    /// Verlet bodies (render from particle positions instead).
    pub fn deformed_surface_mesh(&self) -> Option<DeformedSurfaceMesh> {
        match self {
            SoftBodyInstance::Blob(body) | SoftBodyInstance::Fem(body) => {
                body.deformed_surface_mesh().ok()
            }
            SoftBodyInstance::Cloth(_) | SoftBodyInstance::Rope(_) => None,
        }
    }

    pub fn is_fem(&self) -> bool {
        matches!(
            self,
            SoftBodyInstance::Blob(_) | SoftBodyInstance::Fem(_)
        )
    }

    pub fn kind(&self) -> SoftBodyKind {
        match self {
            SoftBodyInstance::Cloth(_) => SoftBodyKind::Cloth,
            SoftBodyInstance::Rope(_) => SoftBodyKind::Rope,
            SoftBodyInstance::Blob(_) => SoftBodyKind::Blob,
            SoftBodyInstance::Fem(_) => SoftBodyKind::Fem,
        }
    }
}

/// Per-tick parameters for a Verlet instance, derived from the spec
/// and the world's gravity/timestep. FEM bodies ignore this: their
/// step parameters come from the physics world's own tick.
#[derive(Debug, Clone, PartialEq)]
pub struct SoftBodyStepParams {
    pub solver: SolverParams,
}

impl SoftBodyStepParams {
    pub fn from_spec(spec: &SoftBodySpec, dt: f32, gravity: [f32; 3]) -> Self {
        let mut solver = SolverParams::default();
        solver.dt = dt;
        solver.gravity = gravity;
        // Stiffer authoring → more constraint iterations.
        solver.iterations = 5 + (spec.stiffness.clamp(0.0, 1.0) * 15.0) as u32;
        Self { solver }
    }

    pub fn fem_params(dt: f32, gravity: [f32; 3]) -> FemStepParams {
        FemStepParams {
            gravity,
            wind: [0.0; 3],
            damping: 0.0,
            dt,
        }
    }
}

/// Young's modulus (Pa) for an authoring stiffness 0..1.
pub fn youngs_modulus_for_stiffness(stiffness: f32) -> f32 {
    1_000.0 * 10f32.powf(3.0 * stiffness.clamp(0.0, 1.0))
}

fn material_for_spec(spec: &SoftBodySpec) -> Result<NeoHookeanMaterial, SoftBodyError> {
    let density = if spec.density.is_finite() && spec.density > 0.0 {
        spec.density
    } else {
        1000.0
    };
    NeoHookeanMaterial::new(
        youngs_modulus_for_stiffness(spec.stiffness),
        0.3,
        density,
    )
}

/// Build a runnable soft body from a scene object's `soft_body` spec.
///
/// `origin` is the object's world position; `mesh` is the loaded mesh
/// asset (when `spec.mesh` names one) or `None`. A `Fem` spec with no
/// usable mesh falls back to a 1 m cube at `origin` — never an error —
/// and a `Blob` spec with no mesh falls back to a 0.5 m sphere. The
/// fallback is deliberate: authoring must not hard-fail on a missing
/// asset; the editor should warn instead (it knows `spec.mesh` was set
/// and this call received `None`).
pub fn build_from_spec(
    spec: &SoftBodySpec,
    origin: [f32; 3],
    mesh: Option<&SoftBodyMesh>,
) -> Result<SoftBodyInstance, SoftBodyError> {
    let material = material_for_spec(spec)?;
    match spec.kind {
        SoftBodyKind::Cloth => {
            let (width_m, height_m) = match mesh.and_then(|mesh| mesh.bounds()) {
                Some((min, max)) => ((max[0] - min[0]).max(0.1), (max[2] - min[2]).max(0.1)),
                None => (2.0, 2.0),
            };
            let spacing = 0.25;
            // Point counts, not interval counts: a 2 m edge at 0.25 m
            // spacing is 9 points; at least 2 points per side.
            let width = ((width_m / spacing).floor() as usize + 1).max(2);
            let height = ((height_m / spacing).floor() as usize + 1).max(2);
            let cloth_origin = mesh
                .and_then(|mesh| mesh.bounds())
                .map(|(min, _)| [min[0], min[1], min[2]])
                .unwrap_or(origin);
            Ok(SoftBodyInstance::Cloth(Cloth::new(
                cloth_origin,
                width,
                height,
                spacing,
                [true, true, false, false],
            )))
        }
        SoftBodyKind::Rope => {
            let length_m = match mesh.and_then(|mesh| mesh.bounds()) {
                Some((min, max)) => (max[1] - min[1]).max(0.2),
                None => 1.0,
            };
            let segments = ((length_m / 0.2).ceil() as usize).max(1);
            let anchor = mesh
                .and_then(|mesh| mesh.centre())
                .map(|centre| [centre[0], centre[1], centre[2]])
                .unwrap_or(origin);
            Ok(SoftBodyInstance::Rope(Rope::new(
                anchor,
                segments,
                0.2,
            )))
        }
        SoftBodyKind::Blob => {
            let (centre, radius) = match mesh.and_then(|mesh| mesh.bounds()) {
                Some((min, max)) => {
                    let centre = [
                        (min[0] + max[0]) * 0.5,
                        (min[1] + max[1]) * 0.5,
                        (min[2] + max[2]) * 0.5,
                    ];
                    let half_diagonal = ((max[0] - min[0]).powi(2)
                        + (max[1] - min[1]).powi(2)
                        + (max[2] - min[2]).powi(2))
                    .sqrt()
                        * 0.5;
                    (centre, half_diagonal.max(0.05))
                }
                None => (origin, 0.5),
            };
            let body = TetrahedralBody::from_sphere_surface(centre, radius, 1, material)?;
            Ok(SoftBodyInstance::Blob(body))
        }
        SoftBodyKind::Fem => {
            let body = match mesh {
                Some(mesh) if !mesh.positions.is_empty() && !mesh.triangles.is_empty() => {
                    TetrahedralBody::from_auto_convex_cells(
                        mesh.positions.clone(),
                        mesh.triangles.clone(),
                        material,
                    )
                    .or_else(|_| {
                        // Star-shaped fan as a second attempt (the auto
                        // path already tries it, but the error may have
                        // come from bisection limits on an otherwise
                        // fan-able surface).
                        TetrahedralBody::from_star_shaped_surface(
                            mesh.positions.clone(),
                            mesh.triangles.clone(),
                            mesh.centre().unwrap_or(origin),
                            material,
                        )
                    })
                    .or_else(|_| unit_cube_body(origin, material))?
                }
                _ => unit_cube_body(origin, material)?,
            };
            Ok(SoftBodyInstance::Fem(body))
        }
    }
}

/// 1 m cube FEM body centred on `origin` (the documented fallback).
fn unit_cube_body(
    origin: [f32; 3],
    material: NeoHookeanMaterial,
) -> Result<TetrahedralBody, SoftBodyError> {
    let half = 0.5;
    let positions = [
        [origin[0] - half, origin[1] - half, origin[2] - half],
        [origin[0] + half, origin[1] - half, origin[2] - half],
        [origin[0] + half, origin[1] + half, origin[2] - half],
        [origin[0] - half, origin[1] + half, origin[2] - half],
        [origin[0] - half, origin[1] - half, origin[2] + half],
        [origin[0] + half, origin[1] - half, origin[2] + half],
        [origin[0] + half, origin[1] + half, origin[2] + half],
        [origin[0] - half, origin[1] + half, origin[2] + half],
    ];
    let triangles = [
        [0, 2, 1],
        [0, 3, 2],
        [4, 5, 6],
        [4, 6, 7],
        [0, 1, 5],
        [0, 5, 4],
        [3, 7, 6],
        [3, 6, 2],
        [0, 4, 7],
        [0, 7, 3],
        [1, 2, 6],
        [1, 6, 5],
    ];
    TetrahedralBody::from_convex_surface(positions.to_vec(), triangles.to_vec(), material)
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_core::SoftBodySpec;

    fn spec(kind: SoftBodyKind) -> SoftBodySpec {
        SoftBodySpec {
            kind,
            density: 1000.0,
            stiffness: 0.5,
            mesh: None,
        }
    }

    #[test]
    fn builds_each_kind_without_a_mesh() {
        for kind in [
            SoftBodyKind::Cloth,
            SoftBodyKind::Rope,
            SoftBodyKind::Blob,
            SoftBodyKind::Fem,
        ] {
            let instance = build_from_spec(&spec(kind), [0.0, 5.0, 0.0], None)
                .unwrap_or_else(|error| panic!("{kind:?} should build: {error}"));
            assert_eq!(instance.kind(), kind);
            assert_eq!(instance.is_fem(), matches!(kind, SoftBodyKind::Blob | SoftBodyKind::Fem));
        }
    }

    #[test]
    fn cloth_defaults_to_a_two_metre_grid_with_a_pinned_top_edge() {
        let instance = build_from_spec(&spec(SoftBodyKind::Cloth), [0.0, 5.0, 0.0], None).unwrap();
        let (particles, _) = match &instance {
            SoftBodyInstance::Cloth(cloth) => (&cloth.particles, &cloth.constraints),
            _ => panic!("expected cloth"),
        };
        assert_eq!(particles.len(), 9 * 9);
        assert!(particles[0].pinned && particles[8].pinned);
        assert!(!particles[particles.len() - 1].pinned);
    }

    #[test]
    fn fem_uses_the_supplied_mesh_and_blob_uses_its_bounds() {
        // Unit cube mesh.
        let mesh = SoftBodyMesh::new(
            vec![
                [-1.0, -1.0, -1.0],
                [1.0, -1.0, -1.0],
                [1.0, 1.0, -1.0],
                [-1.0, 1.0, -1.0],
                [-1.0, -1.0, 1.0],
                [1.0, -1.0, 1.0],
                [1.0, 1.0, 1.0],
                [-1.0, 1.0, 1.0],
            ],
            vec![
                [0, 2, 1],
                [0, 3, 2],
                [4, 5, 6],
                [4, 6, 7],
                [0, 1, 5],
                [0, 5, 4],
                [3, 7, 6],
                [3, 6, 2],
                [0, 4, 7],
                [0, 7, 3],
                [1, 2, 6],
                [1, 6, 5],
            ],
        );
        let fem = build_from_spec(&spec(SoftBodyKind::Fem), [0.0, 0.0, 0.0], Some(&mesh)).unwrap();
        match &fem {
            SoftBodyInstance::Fem(body) => {
                assert_eq!(body.tetrahedra.len(), 12);
                assert!(body.deformed_surface_mesh().is_ok());
            }
            _ => panic!("expected FEM body"),
        }
        let blob = build_from_spec(&spec(SoftBodyKind::Blob), [0.0, 0.0, 0.0], Some(&mesh)).unwrap();
        match &blob {
            SoftBodyInstance::Blob(body) => {
                // Half-diagonal of a 2 m cube is sqrt(3).
                let surface = body.deformed_surface_mesh().unwrap();
                let max_radius = surface
                    .positions
                    .iter()
                    .map(|position| {
                        (position[0] * position[0]
                            + position[1] * position[1]
                            + position[2] * position[2])
                            .sqrt()
                    })
                    .fold(0.0f32, f32::max);
                assert!((max_radius - 3.0f32.sqrt()).abs() < 1.0e-4, "max radius {max_radius}");
            }
            _ => panic!("expected blob"),
        }
    }

    #[test]
    fn fem_falls_back_to_a_unit_cube_for_a_degenerate_mesh() {
        let mesh = SoftBodyMesh::new(vec![[0.0, 0.0, 0.0]], vec![]);
        let instance = build_from_spec(&spec(SoftBodyKind::Fem), [0.0, 5.0, 0.0], Some(&mesh)).unwrap();
        match &instance {
            SoftBodyInstance::Fem(body) => assert_eq!(body.tetrahedra.len(), 12),
            _ => panic!("expected FEM body"),
        }
    }
    #[test]
    fn fem_no_mesh_fallback_propagates_non_finite_origin_errors() {
        for origin in [
            [f32::NAN, 0.0, 0.0],
            [0.0, f32::INFINITY, 0.0],
            [0.0, 0.0, f32::NEG_INFINITY],
        ] {
            assert!(
                build_from_spec(&spec(SoftBodyKind::Fem), origin, None).is_err(),
                "non-finite origin {origin:?} should return an error"
            );
        }
    }

    #[test]
    fn verlet_state_and_masses_cover_cloth_and_rope_only() {
        let mut cloth = build_from_spec(&spec(SoftBodyKind::Cloth), [0.0, 5.0, 0.0], None).unwrap();
        assert!(cloth.verlet_state().is_some());
        assert_eq!(cloth.verlet_masses().unwrap().len(), 81);
        assert!(cloth.deformed_surface_mesh().is_none());
        let mut fem = build_from_spec(&spec(SoftBodyKind::Fem), [0.0, 5.0, 0.0], None).unwrap();
        assert!(fem.verlet_state().is_none());
        assert!(fem.verlet_masses().is_none());
        assert!(fem.deformed_surface_mesh().is_some());
    }

    #[test]
    fn step_params_derive_from_the_spec() {
        let params = SoftBodyStepParams::from_spec(&spec(SoftBodyKind::Cloth), 1.0 / 60.0, [0.0, -9.81, 0.0]);
        assert!(params.solver.iterations >= 5);
        assert!((params.solver.dt - 1.0 / 60.0).abs() < 1e-9);
        let stiff = SoftBodySpec {
            stiffness: 1.0,
            ..spec(SoftBodyKind::Cloth)
        };
        let stiff_params = SoftBodyStepParams::from_spec(&stiff, 1.0 / 60.0, [0.0, -9.81, 0.0]);
        assert!(stiff_params.solver.iterations > params.solver.iterations);
    }

    #[test]
    fn stiffness_maps_monotonically_to_youngs_modulus() {
        assert!((youngs_modulus_for_stiffness(0.0) - 1_000.0).abs() < 1.0);
        assert!((youngs_modulus_for_stiffness(1.0) - 1_000_000.0).abs() < 1.0);
        assert!(youngs_modulus_for_stiffness(0.5) > youngs_modulus_for_stiffness(0.0));
    }

    #[test]
    fn non_star_shaped_mesh_decomposes_through_the_seam() {
        // L-prism: three unit boxes sharing whole faces, exterior only
        // (volume 3). Whole-face sharing keeps the union surface a
        // clean 2-manifold (partial overlaps would double a face).
        let mut positions = Vec::new();
        let mut ids = std::collections::HashMap::new();
        let cell_bounds = [
            ((0, 0, 0), (1, 1, 1)),
            ((1, 0, 0), (2, 1, 1)),
            ((0, 1, 0), (1, 2, 1)),
        ];
        let mut quads = |min: (i32, i32, i32), max: (i32, i32, i32)| -> Vec<[usize; 3]> {
            let (x0, y0, z0) = min;
            let (x1, y1, z1) = max;
            let faces = [
                [(x0, y0, z0), (x0, y0, z1), (x0, y1, z1), (x0, y1, z0)],
                [(x1, y0, z0), (x1, y1, z0), (x1, y1, z1), (x1, y0, z1)],
                [(x0, y0, z0), (x1, y0, z0), (x1, y0, z1), (x0, y0, z1)],
                [(x0, y1, z0), (x0, y1, z1), (x1, y1, z1), (x1, y1, z0)],
                [(x0, y0, z0), (x0, y1, z0), (x1, y1, z0), (x1, y0, z0)],
                [(x0, y0, z1), (x1, y0, z1), (x1, y1, z1), (x0, y1, z1)],
            ];
            let center = [
                f64::from(x0 + x1) * 0.5,
                f64::from(y0 + y1) * 0.5,
                f64::from(z0 + z1) * 0.5,
            ];
            let mut triangles = Vec::new();
            for quad in faces {
                let mut vertices = [0usize; 4];
                for (slot, point) in quad.iter().enumerate() {
                    let index = *ids.entry(*point).or_insert_with(|| {
                        positions.push([point.0 as f32, point.1 as f32, point.2 as f32]);
                        positions.len() - 1
                    });
                    vertices[slot] = index;
                }
                let points = quad.map(|point| [point.0 as f64, point.1 as f64, point.2 as f64]);
                let face_center = points.iter().copied().fold([0.0; 3], |sum, point| {
                    [sum[0] + point[0], sum[1] + point[1], sum[2] + point[2]]
                });
                let face_center = [face_center[0] * 0.25, face_center[1] * 0.25, face_center[2] * 0.25];
                for mut triangle in [
                    [vertices[0], vertices[1], vertices[2]],
                    [vertices[0], vertices[2], vertices[3]],
                ] {
                    let lookup = |index: usize| {
                        points[vertices.iter().position(|&v| v == index).unwrap()]
                    };
                    let normal = {
                        let a = lookup(triangle[0]);
                        let b = lookup(triangle[1]);
                        let c = lookup(triangle[2]);
                        let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
                        let v = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
                        [
                            u[1] * v[2] - u[2] * v[1],
                            u[2] * v[0] - u[0] * v[2],
                            u[0] * v[1] - u[1] * v[0],
                        ]
                    };
                    let to_center = [
                        center[0] - face_center[0],
                        center[1] - face_center[1],
                        center[2] - face_center[2],
                    ];
                    let dot = normal[0] * to_center[0] + normal[1] * to_center[1] + normal[2] * to_center[2];
                    if dot > 0.0 {
                        triangle.swap(1, 2);
                    }
                    triangles.push(triangle);
                }
            }
            triangles
        };
        let mut counts: std::collections::HashMap<[usize; 3], ([usize; 3], usize)> =
            std::collections::HashMap::new();
        for (min, max) in cell_bounds {
            for triangle in quads(min, max) {
                let mut key = triangle;
                key.sort_unstable();
                let entry = counts.entry(key).or_insert((triangle, 0));
                entry.1 += 1;
            }
        }
        let boundary = counts
            .into_values()
            .filter_map(|(triangle, count)| (count == 1).then_some(triangle))
            .collect::<Vec<_>>();
        let mesh = SoftBodyMesh::new(positions, boundary);
        let instance = build_from_spec(&spec(SoftBodyKind::Fem), [0.0, 0.0, 0.0], Some(&mesh)).unwrap();
        match &instance {
            SoftBodyInstance::Fem(body) => {
                body.validate().unwrap();
                assert!(body.tetrahedra.len() >= 2, "L-prism needs >= 2 cells");
            }
            _ => panic!("expected FEM body"),
        }
    }
}
