//! Tetrahedral finite-element soft-body dynamics using a compressible
//! Neo-Hookean constitutive law. This is a continuum-mechanics model
//! discretized over linear tetrahedra, not a spring network or a
//! shape-matching heuristic. Time integration is explicit and uses a
//! conservative wave-speed/element-altitude substep hint; callers should
//! still validate material and mesh choices for their scale and workload.

use super::SoftBodyError;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

mod auto_cells;
mod convex_decomposition;
mod hull;
#[cfg(not(target_family = "wasm"))]
mod ftetwild;

#[cfg(not(target_family = "wasm"))]
pub use ftetwild::{FtetwildError, FtetwildOptions};

const MIN_JACOBIAN: f64 = 1.0e-8;
const REST_DETERMINANT_RELATIVE_EPSILON: f64 = 1.0e-10;
const CFL_FACTOR: f64 = 0.2;
const MAX_SUBSTEPS: usize = 4096;

type Vec3 = [f64; 3];
type Mat3 = [[f64; 3]; 3];

/// Isotropic compressible Neo-Hookean material parameters.
///
/// `youngs_modulus` and `density` use one consistent unit system; for SI,
/// use pascals and kg/m³. The Poisson ratio must lie strictly between -1
/// and 0.5 so the isotropic elastic energy is stable.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "NeoHookeanMaterialRaw")]
pub struct NeoHookeanMaterial {
    pub youngs_modulus: f32,
    pub poisson_ratio: f32,
    pub density: f32,
}

#[derive(Deserialize)]
struct NeoHookeanMaterialRaw {
    youngs_modulus: f32,
    poisson_ratio: f32,
    density: f32,
}

impl TryFrom<NeoHookeanMaterialRaw> for NeoHookeanMaterial {
    type Error = SoftBodyError;

    fn try_from(raw: NeoHookeanMaterialRaw) -> Result<Self, Self::Error> {
        let material = Self {
            youngs_modulus: raw.youngs_modulus,
            poisson_ratio: raw.poisson_ratio,
            density: raw.density,
        };
        material.validate()?;
        Ok(material)
    }
}

impl NeoHookeanMaterial {
    pub fn new(
        youngs_modulus: f32,
        poisson_ratio: f32,
        density: f32,
    ) -> Result<Self, SoftBodyError> {
        let material = Self {
            youngs_modulus,
            poisson_ratio,
            density,
        };
        material.validate()?;
        Ok(material)
    }

    pub fn validate(&self) -> Result<(), SoftBodyError> {
        if !self.youngs_modulus.is_finite() || self.youngs_modulus <= 0.0 {
            return Err(SoftBodyError::Invalid(
                "Young's modulus must be finite and positive".into(),
            ));
        }
        if !self.poisson_ratio.is_finite()
            || self.poisson_ratio <= -1.0
            || self.poisson_ratio >= 0.5
        {
            return Err(SoftBodyError::Invalid(
                "Poisson ratio must be finite and strictly between -1 and 0.5".into(),
            ));
        }
        if !self.density.is_finite() || self.density <= 0.0 {
            return Err(SoftBodyError::Invalid(
                "density must be finite and positive".into(),
            ));
        }
        Ok(())
    }

    fn lame_parameters(self) -> (f64, f64) {
        let young = f64::from(self.youngs_modulus);
        let poisson = f64::from(self.poisson_ratio);
        let mu = young / (2.0 * (1.0 + poisson));
        let lambda = young * poisson / ((1.0 + poisson) * (1.0 - 2.0 * poisson));
        (lambda, mu)
    }
}

/// Inputs for one FEM body step. Gravity and wind are accelerations;
/// damping is a linear velocity-decay rate in inverse seconds.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "FemStepParamsRaw")]
pub struct FemStepParams {
    pub gravity: [f32; 3],
    pub wind: [f32; 3],
    pub damping: f32,
    /// Requested elapsed time. The solver subdivides this using its CFL
    /// estimate and rejects requests requiring more than 4096 substeps.
    pub dt: f32,
}

#[derive(Deserialize)]
struct FemStepParamsRaw {
    gravity: [f32; 3],
    wind: [f32; 3],
    damping: f32,
    dt: f32,
}

impl TryFrom<FemStepParamsRaw> for FemStepParams {
    type Error = SoftBodyError;

    fn try_from(raw: FemStepParamsRaw) -> Result<Self, Self::Error> {
        let params = Self {
            gravity: raw.gravity,
            wind: raw.wind,
            damping: raw.damping,
            dt: raw.dt,
        };
        params.validate()?;
        Ok(params)
    }
}

impl Default for FemStepParams {
    fn default() -> Self {
        Self {
            gravity: [0.0, -9.81, 0.0],
            wind: [0.0; 3],
            damping: 0.0,
            dt: 1.0 / 120.0,
        }
    }
}

impl FemStepParams {
    pub fn validate(&self) -> Result<(), SoftBodyError> {
        if self
            .gravity
            .iter()
            .chain(self.wind.iter())
            .any(|component| !component.is_finite())
        {
            return Err(SoftBodyError::Invalid(
                "FEM gravity and wind components must be finite".into(),
            ));
        }
        if !self.damping.is_finite() || self.damping < 0.0 {
            return Err(SoftBodyError::Invalid(
                "FEM damping must be finite and non-negative".into(),
            ));
        }
        if !self.dt.is_finite() || self.dt <= 0.0 || self.dt > 0.1 {
            return Err(SoftBodyError::Invalid(format!(
                "FEM dt must be finite and in (0, 0.1], got {}",
                self.dt
            )));
        }
        Ok(())
    }
}

/// A vertex of a [`TetrahedralBody`]. Velocity is explicit so the FEM
/// integrator does not depend on a fixed or implicit Verlet timestep.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FemNode {
    pub position: [f32; 3],
    pub velocity: [f32; 3],
    pub pinned: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "TetrahedralBodyRaw")]
pub struct TetrahedralBody {
    /// Undeformed material coordinates. Every tetrahedron must have
    /// positive signed rest volume in the supplied index order.
    pub rest_positions: Vec<[f32; 3]>,
    pub nodes: Vec<FemNode>,
    /// Four distinct node indices per linear tetrahedral element.
    pub tetrahedra: Vec<[usize; 4]>,
    pub material: NeoHookeanMaterial,
}

#[derive(Deserialize)]
struct TetrahedralBodyRaw {
    rest_positions: Vec<[f32; 3]>,
    nodes: Vec<FemNode>,
    tetrahedra: Vec<[usize; 4]>,
    material: NeoHookeanMaterial,
}

impl TryFrom<TetrahedralBodyRaw> for TetrahedralBody {
    type Error = SoftBodyError;

    fn try_from(raw: TetrahedralBodyRaw) -> Result<Self, Self::Error> {
        let body = Self {
            rest_positions: raw.rest_positions,
            nodes: raw.nodes,
            tetrahedra: raw.tetrahedra,
            material: raw.material,
        };
        body.validate()?;
        Ok(body)
    }
}

#[derive(Clone)]
struct RestElement {
    inverse_rest: Mat3,
    volume: f64,
    gradients: [Vec3; 4],
    minimum_altitude: f64,
}

/// Compact triangle-list data for the current exterior of a tetrahedral body.
/// `node_indices[i]` maps each surface vertex back to its FEM node. Normals
/// are area-weighted and derived from the current deformed triangles; faces
/// are outward-wound when the body has a consistently oriented rest mesh.
/// This is renderer-facing CPU data only and does not upload GPU buffers.
#[derive(Debug, Clone, PartialEq)]
pub struct DeformedSurfaceMesh {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub indices: Vec<u32>,
    pub node_indices: Vec<usize>,
}

struct FaceRecord {
    oriented: [usize; 3],
    orientation: bool,
    occurrences: u8,
}

impl TetrahedralBody {
    /// Build a body from a positively oriented tetrahedral rest mesh.
    /// All vertices start at rest with zero velocity and are unpinned.
    pub fn new(
        rest_positions: Vec<[f32; 3]>,
        tetrahedra: Vec<[usize; 4]>,
        material: NeoHookeanMaterial,
    ) -> Result<Self, SoftBodyError> {
        let nodes = rest_positions
            .iter()
            .map(|&position| FemNode {
                position,
                velocity: [0.0; 3],
                pinned: false,
            })
            .collect();
        let body = Self {
            rest_positions,
            nodes,
            tetrahedra,
            material,
        };
        body.validate()?;
        Ok(body)
    }

    /// Tetrahedralize a closed, consistently oriented, convex triangular surface.
    ///
    /// The method adds one interior vertex (the mean of the surface vertices)
    /// and fans every boundary triangle to it. For a convex polyhedron this
    /// partitions the exact input volume without changing its boundary. Open,
    /// non-manifold, self-inconsistent, non-convex, or degenerate surfaces are
    /// rejected rather than silently filled with overlapping or inverted tets.
    /// Non-convex input requires a constrained tetrahedral mesher and is not
    /// approximated by this routine.
    pub fn from_convex_surface(
        surface_positions: Vec<[f32; 3]>,
        surface_triangles: Vec<[usize; 3]>,
        material: NeoHookeanMaterial,
    ) -> Result<Self, SoftBodyError> {
        if surface_positions.len() < 4 || surface_triangles.len() < 4 {
            return Err(SoftBodyError::Invalid(
                "convex FEM surface needs at least four vertices and four triangles".into(),
            ));
        }
        if surface_positions
            .iter()
            .flatten()
            .any(|component| !component.is_finite())
        {
            return Err(SoftBodyError::Invalid(
                "convex FEM surface positions must be finite".into(),
            ));
        }

        let points: Vec<Vec3> = surface_positions.iter().copied().map(to_vec3).collect();
        let mut bounds_min = [f64::INFINITY; 3];
        let mut bounds_max = [f64::NEG_INFINITY; 3];
        let mut interior = [0.0; 3];
        for point in &points {
            for axis in 0..3 {
                bounds_min[axis] = bounds_min[axis].min(point[axis]);
                bounds_max[axis] = bounds_max[axis].max(point[axis]);
                interior[axis] += point[axis] / points.len() as f64;
            }
        }
        let scale = length(sub(bounds_max, bounds_min));
        if !scale.is_finite() || scale <= 0.0 {
            return Err(SoftBodyError::Invalid(
                "convex FEM surface has no finite three-dimensional extent".into(),
            ));
        }
        let distance_tolerance = scale * 1.0e-6;
        let area_tolerance = scale * scale * 1.0e-12;
        let mut edge_winding: HashMap<(usize, usize), (usize, i32)> = HashMap::new();
        let mut unique_faces = HashSet::new();
        for triangle in &surface_triangles {
            let [a, b, c] = *triangle;
            if a >= points.len() || b >= points.len() || c >= points.len() {
                return Err(SoftBodyError::Invalid(
                    "convex FEM surface triangle index is out of range".into(),
                ));
            }
            if a == b || b == c || c == a {
                return Err(SoftBodyError::Invalid(
                    "convex FEM surface triangle must use three distinct vertices".into(),
                ));
            }
            let mut face_key = [a, b, c];
            face_key.sort_unstable();
            if !unique_faces.insert(face_key) {
                return Err(SoftBodyError::Invalid(
                    "convex FEM surface contains a duplicate triangle".into(),
                ));
            }
            let normal = cross(sub(points[b], points[a]), sub(points[c], points[a]));
            if length(normal) <= area_tolerance {
                return Err(SoftBodyError::Invalid(
                    "convex FEM surface contains a degenerate triangle".into(),
                ));
            }
            for (from, to) in [(a, b), (b, c), (c, a)] {
                let key = (from.min(to), from.max(to));
                let direction = if from < to { 1 } else { -1 };
                let entry = edge_winding.entry(key).or_default();
                entry.0 += 1;
                entry.1 += direction;
            }
        }
        if edge_winding
            .values()
            .any(|(occurrences, winding)| *occurrences != 2 || *winding != 0)
        {
            return Err(SoftBodyError::Invalid(
                "convex FEM surface must be a closed, consistently wound 2-manifold".into(),
            ));
        }

        let mut input_is_inward = None;
        let mut outward_triangles = Vec::with_capacity(surface_triangles.len());
        for triangle in &surface_triangles {
            let [a, b, c] = *triangle;
            let normal = cross(sub(points[b], points[a]), sub(points[c], points[a]));
            let side = dot(normal, sub(interior, points[a]));
            if side.abs() <= length(normal) * distance_tolerance {
                return Err(SoftBodyError::Invalid(
                    "mean surface point lies on a boundary face; cannot form non-degenerate tetrahedra".into(),
                ));
            }
            let inward = side > 0.0;
            if input_is_inward.is_some_and(|previous| previous != inward) {
                return Err(SoftBodyError::Invalid(
                    "surface winding does not enclose one convex volume".into(),
                ));
            }
            input_is_inward = Some(inward);
            outward_triangles.push(if inward { [a, c, b] } else { [a, b, c] });
        }

        for triangle in &outward_triangles {
            let [a, b, c] = *triangle;
            let normal = cross(sub(points[b], points[a]), sub(points[c], points[a]));
            let tolerance = length(normal) * distance_tolerance;
            if points
                .iter()
                .any(|point| dot(normal, sub(*point, points[a])) > tolerance)
            {
                return Err(SoftBodyError::Invalid(
                    "automatic FEM tetrahedralization currently requires a convex surface".into(),
                ));
            }
        }

        let center = to_f32_vec3(interior);
        if center.iter().any(|component| !component.is_finite()) {
            return Err(SoftBodyError::Invalid(
                "convex FEM surface interior point is outside the supported coordinate range"
                    .into(),
            ));
        }
        let center_index = surface_positions.len();
        let mut rest_positions = surface_positions;
        rest_positions.push(center);
        let determinant_tolerance = scale * scale * scale * REST_DETERMINANT_RELATIVE_EPSILON;
        let mut tetrahedra = Vec::with_capacity(outward_triangles.len());
        for [a, b, c] in outward_triangles {
            let mut tetrahedron = [a, b, c, center_index];
            let signed_volume_six = determinant(edge_matrix(&rest_positions, &tetrahedron));
            if signed_volume_six.abs() <= determinant_tolerance {
                return Err(SoftBodyError::Invalid(
                    "convex FEM surface produces a degenerate or excessively thin tetrahedron"
                        .into(),
                ));
            }
            if signed_volume_six < 0.0 {
                tetrahedron.swap(1, 2);
            }
            tetrahedra.push(tetrahedron);
        }
        Self::new(rest_positions, tetrahedra, material)
    }

    /// Tetrahedralize a sphere as a Neo-Hookean FEM body: an icosphere
    /// surface (subdivided icosahedron, `subdivisions` 0–3) fanned to
    /// its centre by [`Self::from_convex_surface`].
    ///
    /// This is the FEM replacement for the legacy [`SoftBlob`](crate::SoftBlob):
    /// a real continuum blob — volume-preserving through the material
    /// law, with rotation, instead of translation-only shape matching.
    /// `subdivisions = 1` (80 surface triangles) is the default-quality
    /// choice; 0 is coarse (20), 3 is fine (1280). Rejects non-positive
    /// radius, non-finite centre, and `subdivisions > 3`.
    pub fn from_sphere_surface(
        center: [f32; 3],
        radius: f32,
        subdivisions: usize,
        material: NeoHookeanMaterial,
    ) -> Result<Self, SoftBodyError> {
        let invalid = |message: &str| {
            SoftBodyError::Invalid(format!("FEM sphere surface {message}"))
        };
        if !radius.is_finite() || radius <= 0.0 {
            return Err(invalid("needs a finite positive radius"));
        }
        if center.iter().any(|component| !component.is_finite()) {
            return Err(invalid("centre must be finite"));
        }
        if subdivisions > 3 {
            return Err(invalid("subdivisions above 3 are not supported"));
        }
        // Icosahedron vertices; t is the golden ratio.
        let t = (1.0 + 5.0f64.sqrt()) * 0.5;
        let raw: [[f64; 3]; 12] = [
            [-1.0, t, 0.0],
            [1.0, t, 0.0],
            [-1.0, -t, 0.0],
            [1.0, -t, 0.0],
            [0.0, -1.0, t],
            [0.0, 1.0, t],
            [0.0, -1.0, -t],
            [0.0, 1.0, -t],
            [t, 0.0, -1.0],
            [t, 0.0, 1.0],
            [-t, 0.0, -1.0],
            [-t, 0.0, 1.0],
        ];
        let mut positions: Vec<[f32; 3]> = raw
            .iter()
            .map(|vertex| {
                let len = (vertex[0] * vertex[0] + vertex[1] * vertex[1] + vertex[2] * vertex[2])
                    .sqrt();
                [
                    center[0] + radius as f32 * (vertex[0] / len) as f32,
                    center[1] + radius as f32 * (vertex[1] / len) as f32,
                    center[2] + radius as f32 * (vertex[2] / len) as f32,
                ]
            })
            .collect();
        let mut triangles: Vec<[usize; 3]> = vec![
            [0, 11, 5],
            [0, 5, 1],
            [0, 1, 7],
            [0, 7, 10],
            [0, 10, 11],
            [1, 5, 9],
            [5, 11, 4],
            [11, 10, 2],
            [10, 7, 6],
            [7, 1, 8],
            [3, 9, 4],
            [3, 4, 2],
            [3, 2, 6],
            [3, 6, 8],
            [3, 8, 9],
            [4, 9, 5],
            [2, 4, 11],
            [6, 2, 10],
            [8, 6, 7],
            [9, 8, 1],
        ];
        let mut midpoint_cache: HashMap<(usize, usize), usize> = HashMap::new();
        for _ in 0..subdivisions {
            let mut next_triangles = Vec::with_capacity(triangles.len() * 4);
            for [a, b, c] in &triangles {
                let midpoint = |edge: (usize, usize),
                                positions: &mut Vec<[f32; 3]>,
                                cache: &mut HashMap<(usize, usize), usize>|
                 -> usize {
                    let key = (edge.0.min(edge.1), edge.0.max(edge.1));
                    if let Some(&index) = cache.get(&key) {
                        return index;
                    }
                    let pa = positions[edge.0];
                    let pb = positions[edge.1];
                    let mid = [
                        (f64::from(pa[0]) + f64::from(pb[0])) * 0.5,
                        (f64::from(pa[1]) + f64::from(pb[1])) * 0.5,
                        (f64::from(pa[2]) + f64::from(pb[2])) * 0.5,
                    ];
                    let offset = [
                        mid[0] - f64::from(center[0]),
                        mid[1] - f64::from(center[1]),
                        mid[2] - f64::from(center[2]),
                    ];
                    let len =
                        (offset[0] * offset[0] + offset[1] * offset[1] + offset[2] * offset[2])
                            .sqrt();
                    let point = [
                        center[0] + radius as f32 * (offset[0] / len) as f32,
                        center[1] + radius as f32 * (offset[1] / len) as f32,
                        center[2] + radius as f32 * (offset[2] / len) as f32,
                    ];
                    positions.push(point);
                    let index = positions.len() - 1;
                    cache.insert(key, index);
                    index
                };
                let ab = midpoint((*a, *b), &mut positions, &mut midpoint_cache);
                let bc = midpoint((*b, *c), &mut positions, &mut midpoint_cache);
                let ca = midpoint((*c, *a), &mut positions, &mut midpoint_cache);
                next_triangles.push([*a, ab, ca]);
                next_triangles.push([*b, bc, ab]);
                next_triangles.push([*c, ca, bc]);
                next_triangles.push([ab, bc, ca]);
            }
            triangles = next_triangles;
        }
        Self::from_convex_surface(positions, triangles, material)
    }

    /// Tetrahedralize a closed, connected, genus-zero surface that is
    /// star-shaped with respect to `interior_point`.
    ///
    /// The supplied point is a witness in the kernel of the surface: it must
    /// lie strictly on the interior side of every outward boundary triangle.
    /// One tetrahedron is created per input triangle, so every input facet is
    /// preserved as an exact boundary constraint and the fan covers the
    /// enclosed volume without Steiner points. Concave surfaces are supported
    /// only when this visibility condition holds; non-star-shaped domains,
    /// cavities, handles, and self-intersecting surfaces are rejected rather
    /// than approximated. Regression coverage currently demonstrates a
    /// concave roof-dent mesh; unrestricted non-convex PLC support is not
    /// claimed. The whole input winding may be inward or outward, but it must
    /// be consistent.
    pub fn from_star_shaped_surface(
        surface_positions: Vec<[f32; 3]>,
        surface_triangles: Vec<[usize; 3]>,
        interior_point: [f32; 3],
        material: NeoHookeanMaterial,
    ) -> Result<Self, SoftBodyError> {
        let invalid =
            |message: &str| SoftBodyError::Invalid(format!("star-shaped FEM surface {message}"));
        if surface_positions.len() < 4 || surface_triangles.len() < 4 {
            return Err(invalid("needs at least four vertices and four triangles"));
        }
        if surface_positions
            .iter()
            .flatten()
            .chain(interior_point.iter())
            .any(|component| !component.is_finite())
        {
            return Err(invalid("positions and interior point must be finite"));
        }

        let points: Vec<Vec3> = surface_positions.iter().copied().map(to_vec3).collect();
        let mut bounds_min = [f64::INFINITY; 3];
        let mut bounds_max = [f64::NEG_INFINITY; 3];
        for point in &points {
            for axis in 0..3 {
                bounds_min[axis] = bounds_min[axis].min(point[axis]);
                bounds_max[axis] = bounds_max[axis].max(point[axis]);
            }
        }
        let scale = length(sub(bounds_max, bounds_min));
        if !scale.is_finite() || scale <= 0.0 {
            return Err(invalid("has no finite three-dimensional extent"));
        }
        let position_tolerance = scale * 1.0e-8;
        let area_tolerance = scale * scale * 1.0e-12;
        let distance_tolerance = scale * 1.0e-6;
        let determinant_tolerance = scale * scale * scale * REST_DETERMINANT_RELATIVE_EPSILON;

        // Distinct indices at coincident (or numerically indistinguishable)
        // positions create zero-length topological edges and ambiguous fans.
        let mut position_cells: HashMap<(i64, i64, i64), Vec<usize>> = HashMap::new();
        for (index, point) in points.iter().enumerate() {
            let cell = (
                ((point[0] - bounds_min[0]) / position_tolerance).floor() as i64,
                ((point[1] - bounds_min[1]) / position_tolerance).floor() as i64,
                ((point[2] - bounds_min[2]) / position_tolerance).floor() as i64,
            );
            for dx in -1i64..=1 {
                for dy in -1i64..=1 {
                    for dz in -1i64..=1 {
                        if let Some(candidates) =
                            position_cells.get(&(cell.0 + dx, cell.1 + dy, cell.2 + dz))
                        {
                            if candidates.iter().any(|&other| {
                                length(sub(*point, points[other])) <= position_tolerance
                            }) {
                                return Err(invalid(
                                    "contains coincident or near-coincident vertices",
                                ));
                            }
                        }
                    }
                }
            }
            position_cells.entry(cell).or_default().push(index);
        }

        let mut edge_faces: HashMap<(usize, usize), Vec<(usize, i8)>> = HashMap::new();
        let mut unique_faces = HashSet::new();
        let mut used_vertices = vec![false; points.len()];
        let mut outward_triangles = surface_triangles.clone();
        for (face_index, triangle) in surface_triangles.iter().enumerate() {
            let [a, b, c] = *triangle;
            if a >= points.len() || b >= points.len() || c >= points.len() {
                return Err(invalid("triangle index is out of range"));
            }
            if a == b || b == c || c == a {
                return Err(invalid("triangle must use three distinct vertices"));
            }
            let mut face_key = [a, b, c];
            face_key.sort_unstable();
            if !unique_faces.insert(face_key) {
                return Err(invalid("contains a duplicate triangle"));
            }
            let normal = cross(sub(points[b], points[a]), sub(points[c], points[a]));
            if length(normal) <= area_tolerance {
                return Err(invalid("contains a degenerate triangle"));
            }
            for vertex in [a, b, c] {
                used_vertices[vertex] = true;
            }
            for (from, to) in [(a, b), (b, c), (c, a)] {
                let key = (from.min(to), from.max(to));
                let direction = if from < to { 1 } else { -1 };
                edge_faces
                    .entry(key)
                    .or_default()
                    .push((face_index, direction));
            }
        }
        if used_vertices.iter().any(|used| !used) {
            return Err(invalid("contains a vertex unused by its triangles"));
        }

        let mut face_neighbors = vec![Vec::new(); surface_triangles.len()];
        for occurrences in edge_faces.values() {
            if occurrences.len() != 2 || occurrences[0].1 + occurrences[1].1 != 0 {
                return Err(invalid(
                    "must be a closed, consistently wound two-manifold (each edge occurs twice with opposite directions)",
                ));
            }
            face_neighbors[occurrences[0].0].push(occurrences[1].0);
            face_neighbors[occurrences[1].0].push(occurrences[0].0);
        }
        let mut visited_faces = vec![false; surface_triangles.len()];
        let mut stack = vec![0usize];
        visited_faces[0] = true;
        while let Some(face) = stack.pop() {
            for &neighbor in &face_neighbors[face] {
                if !visited_faces[neighbor] {
                    visited_faces[neighbor] = true;
                    stack.push(neighbor);
                }
            }
        }
        if visited_faces.iter().any(|visited| !visited) {
            return Err(invalid("must have one connected boundary component"));
        }

        // A closed edge-manifold can still pinch at a vertex. Each vertex
        // link must itself be one cycle, and Euler characteristic 2 limits
        // this fan mesher to genus-zero boundaries.
        // Rebuild link adjacency directly to verify one cycle per vertex.
        let mut link_adjacency: Vec<HashMap<usize, HashSet<usize>>> =
            (0..points.len()).map(|_| HashMap::new()).collect();
        for [a, b, c] in &surface_triangles {
            for (vertex, first, second) in [(*a, *b, *c), (*b, *c, *a), (*c, *a, *b)] {
                link_adjacency[vertex]
                    .entry(first)
                    .or_default()
                    .insert(second);
                link_adjacency[vertex]
                    .entry(second)
                    .or_default()
                    .insert(first);
            }
        }
        for link in &link_adjacency {
            let Some((&start, _)) = link.iter().next() else {
                return Err(invalid("has a vertex without an incident link"));
            };
            if link.values().any(|neighbors| neighbors.len() != 2) {
                return Err(invalid("has a non-manifold vertex link"));
            }
            let mut reached = HashSet::new();
            let mut pending = vec![start];
            while let Some(vertex) = pending.pop() {
                if reached.insert(vertex) {
                    pending.extend(link[&vertex].iter().copied());
                }
            }
            if reached.len() != link.len() {
                return Err(invalid("has a disconnected vertex link"));
            }
        }
        let euler_characteristic =
            points.len() as isize - edge_faces.len() as isize + surface_triangles.len() as isize;
        if euler_characteristic != 2 {
            return Err(invalid(
                "must have genus-zero topology (Euler characteristic 2)",
            ));
        }

        // Reject geometric intersections, including adjacent triangles that
        // overlap beyond their shared edge or vertex. A sweep on X bounds
        // keeps the common case below quadratic.
        validate_triangle_intersections(&points, &surface_triangles, position_tolerance)
            .map_err(invalid)?;

        // Normalize one globally consistent winding to outward orientation
        // using a translation-stable signed volume sum.
        let origin = [
            (bounds_min[0] + bounds_max[0]) * 0.5,
            (bounds_min[1] + bounds_max[1]) * 0.5,
            (bounds_min[2] + bounds_max[2]) * 0.5,
        ];
        let mut signed_volume_six = 0.0;
        for [a, b, c] in &surface_triangles {
            let a = sub(points[*a], origin);
            let b = sub(points[*b], origin);
            let c = sub(points[*c], origin);
            signed_volume_six += dot(a, cross(b, c));
        }
        if !signed_volume_six.is_finite()
            || signed_volume_six.abs() <= scale * scale * scale * REST_DETERMINANT_RELATIVE_EPSILON
        {
            return Err(invalid("encloses negligible or non-finite volume"));
        }
        if signed_volume_six < 0.0 {
            for triangle in &mut outward_triangles {
                triangle.swap(1, 2);
            }
        }

        let interior = to_vec3(interior_point);
        for axis in 0..3 {
            if interior[axis] < bounds_min[axis] - distance_tolerance
                || interior[axis] > bounds_max[axis] + distance_tolerance
            {
                return Err(invalid("interior point lies outside the surface bounds"));
            }
        }
        for [a, b, c] in &outward_triangles {
            let normal = cross(sub(points[*b], points[*a]), sub(points[*c], points[*a]));
            let side = dot(normal, sub(interior, points[*a]));
            if !side.is_finite() || side >= -length(normal) * distance_tolerance {
                return Err(invalid(
                    "interior point must lie strictly in the visibility kernel, away from every boundary face",
                ));
            }
        }

        let center_index = surface_positions.len();
        let mut rest_positions = surface_positions;
        rest_positions.push(interior_point);
        let mut tetrahedra = Vec::with_capacity(outward_triangles.len());
        for [a, b, c] in outward_triangles {
            let mut tetrahedron = [a, b, c, center_index];
            let signed_volume_six = determinant(edge_matrix(&rest_positions, &tetrahedron));
            if !signed_volume_six.is_finite() || signed_volume_six.abs() <= determinant_tolerance {
                return Err(invalid(
                    "produces a degenerate or excessively thin tetrahedron",
                ));
            }
            if signed_volume_six < 0.0 {
                tetrahedron.swap(1, 2);
            }
            tetrahedra.push(tetrahedron);
        }
        Self::new(rest_positions, tetrahedra, material)
    }

    /// Validate topology, material, node state, positive element volumes,
    /// and current non-inverted deformation gradients.
    pub fn validate(&self) -> Result<(), SoftBodyError> {
        self.material.validate()?;
        if self.rest_positions.len() < 4 || self.nodes.len() != self.rest_positions.len() {
            return Err(SoftBodyError::Invalid(
                "FEM rest positions and nodes must have matching lengths of at least four".into(),
            ));
        }
        if self
            .nodes
            .iter()
            .flat_map(|node| node.position.iter().chain(node.velocity.iter()))
            .chain(self.rest_positions.iter().flatten())
            .any(|component| !component.is_finite())
        {
            return Err(SoftBodyError::Invalid(
                "FEM positions and velocities must be finite".into(),
            ));
        }
        let rest = build_rest_elements(&self.rest_positions, &self.tetrahedra)?;
        let masses = lumped_masses(self.nodes.len(), &rest, &self.tetrahedra, self.material)?;
        if masses.iter().any(|mass| !mass.is_finite() || *mass <= 0.0) {
            return Err(SoftBodyError::Invalid(
                "every FEM node must belong to at least one positive-volume tetrahedron".into(),
            ));
        }
        validate_deformation(&self.nodes, &self.tetrahedra, &rest)?;
        Ok(())
    }

    /// Pin or release one node. Pinned nodes remain at their current
    /// position and have zero velocity during each step.
    pub fn set_pinned(&mut self, index: usize, pinned: bool) -> Result<(), SoftBodyError> {
        let node = self.nodes.get_mut(index).ok_or_else(|| {
            SoftBodyError::Invalid(format!("FEM node index {index} is out of range"))
        })?;
        node.pinned = pinned;
        if pinned {
            node.velocity = [0.0; 3];
        }
        Ok(())
    }

    /// Replace all current positions transactionally. A deformation that
    /// inverts any element is rejected without changing the body.
    pub fn set_positions(&mut self, positions: &[[f32; 3]]) -> Result<(), SoftBodyError> {
        if positions.len() != self.nodes.len()
            || positions
                .iter()
                .flatten()
                .any(|component| !component.is_finite())
        {
            return Err(SoftBodyError::Invalid(
                "FEM position update must be finite and match node count".into(),
            ));
        }
        let rest = build_rest_elements(&self.rest_positions, &self.tetrahedra)?;
        let mut candidate = self.nodes.clone();
        for (node, position) in candidate.iter_mut().zip(positions) {
            node.position = *position;
        }
        validate_deformation(&candidate, &self.tetrahedra, &rest)?;
        self.nodes = candidate;
        Ok(())
    }

    /// Replace one node's velocity after checking index and finiteness.
    pub fn set_velocity(&mut self, index: usize, velocity: [f32; 3]) -> Result<(), SoftBodyError> {
        if velocity.iter().any(|component| !component.is_finite()) {
            return Err(SoftBodyError::Invalid(
                "FEM velocity components must be finite".into(),
            ));
        }
        let node = self.nodes.get_mut(index).ok_or_else(|| {
            SoftBodyError::Invalid(format!("FEM node index {index} is out of range"))
        })?;
        node.velocity = velocity;
        Ok(())
    }

    /// Return the total strain energy in joules (or consistent unit-system
    /// energy units) for the current deformation.
    pub fn elastic_energy(&self) -> Result<f64, SoftBodyError> {
        let rest = self.validated_rest_and_state()?;
        let positions: Vec<Vec3> = self
            .nodes
            .iter()
            .map(|node| to_vec3(node.position))
            .collect();
        let (energy, _) =
            assemble_energy_and_forces(&positions, &self.tetrahedra, &rest, self.material)?;
        Ok(energy)
    }

    /// Return the assembled internal nodal forces in the body's unit system.
    /// These are the negative gradient of the declared Neo-Hookean energy.
    pub fn elastic_forces(&self) -> Result<Vec<[f64; 3]>, SoftBodyError> {
        let rest = self.validated_rest_and_state()?;
        let positions: Vec<Vec3> = self
            .nodes
            .iter()
            .map(|node| to_vec3(node.position))
            .collect();
        let (_, forces) =
            assemble_energy_and_forces(&positions, &self.tetrahedra, &rest, self.material)?;
        Ok(forces)
    }

    /// Return density-weighted lumped masses assembled from tetrahedral
    /// rest volumes. Each element contributes one quarter of its mass to
    /// each of its four nodes.
    pub fn nodal_masses(&self) -> Result<Vec<f64>, SoftBodyError> {
        let rest = self.validated_rest_and_state()?;
        lumped_masses(self.nodes.len(), &rest, &self.tetrahedra, self.material)
    }

    /// A conservative explicit-integration timestep hint based on the
    /// fastest longitudinal wave speed and the minimum tetrahedron altitude.
    /// `step` automatically subdivides to this bound.
    pub fn recommended_max_dt(&self) -> Result<f32, SoftBodyError> {
        let rest = self.validated_rest_and_state()?;
        let (lambda, mu) = self.material.lame_parameters();
        let density = f64::from(self.material.density);
        let wave_speed = ((lambda + 2.0 * mu) / density).sqrt();
        let minimum_altitude = rest
            .iter()
            .map(|element| element.minimum_altitude)
            .fold(f64::INFINITY, f64::min);
        let dt = CFL_FACTOR * minimum_altitude / wave_speed;
        if !dt.is_finite() || dt <= 0.0 || dt > f64::from(f32::MAX) {
            return Err(SoftBodyError::Invalid(
                "could not determine a finite FEM timestep bound".into(),
            ));
        }
        Ok(dt as f32)
    }

    /// Advance the body using energy-derived Neo-Hookean internal forces,
    /// density-weighted lumped masses, semi-implicit Euler, and automatic
    /// CFL substeps. Any invalid/inverted candidate aborts transactionally.
    pub fn step(&mut self, params: &FemStepParams) -> Result<(), SoftBodyError> {
        params.validate()?;
        let rest = self.validated_rest_and_state()?;
        let masses = lumped_masses(self.nodes.len(), &rest, &self.tetrahedra, self.material)?;
        let (lambda, mu) = self.material.lame_parameters();
        let wave_speed = ((lambda + 2.0 * mu) / f64::from(self.material.density)).sqrt();
        let min_altitude = rest
            .iter()
            .map(|element| element.minimum_altitude)
            .fold(f64::INFINITY, f64::min);
        let stable_dt = CFL_FACTOR * min_altitude / wave_speed;
        let requested_dt = f64::from(params.dt);
        let count_f64 = (requested_dt / stable_dt).ceil().max(1.0);
        if !count_f64.is_finite() || count_f64 > MAX_SUBSTEPS as f64 {
            return Err(SoftBodyError::Invalid(format!(
                "FEM step needs more than {MAX_SUBSTEPS} CFL substeps; reduce dt or soften the material"
            )));
        }
        let substeps = count_f64 as usize;
        let dt = requested_dt / substeps as f64;
        let damping = (-f64::from(params.damping) * dt).exp();
        let external_acceleration = add(to_vec3(params.gravity), to_vec3(params.wind));

        // Work on local state and only commit after every substep succeeds.
        let mut positions: Vec<Vec3> = self
            .nodes
            .iter()
            .map(|node| to_vec3(node.position))
            .collect();
        let mut velocities: Vec<Vec3> = self
            .nodes
            .iter()
            .map(|node| to_vec3(node.velocity))
            .collect();
        let pinned: Vec<bool> = self.nodes.iter().map(|node| node.pinned).collect();
        for _ in 0..substeps {
            let (_, forces) =
                assemble_energy_and_forces(&positions, &self.tetrahedra, &rest, self.material)?;
            let mut next_positions = positions.clone();
            let mut next_velocities = velocities.clone();
            for index in 0..positions.len() {
                if pinned[index] {
                    next_velocities[index] = [0.0; 3];
                    continue;
                }
                let inverse_mass = 1.0 / masses[index];
                for axis in 0..3 {
                    let acceleration =
                        forces[index][axis] * inverse_mass + external_acceleration[axis];
                    next_velocities[index][axis] =
                        (velocities[index][axis] + acceleration * dt) * damping;
                    next_positions[index][axis] =
                        positions[index][axis] + next_velocities[index][axis] * dt;
                }
            }
            if next_positions
                .iter()
                .chain(next_velocities.iter())
                .flatten()
                .any(|component| !component.is_finite() || component.abs() > f64::from(f32::MAX))
            {
                return Err(SoftBodyError::Invalid(
                    "FEM integration produced non-finite or out-of-range state".into(),
                ));
            }
            validate_deformation_f64(&next_positions, &self.tetrahedra, &rest)?;
            positions = next_positions;
            velocities = next_velocities;
        }

        for (node, (&position, &velocity)) in
            self.nodes.iter_mut().zip(positions.iter().zip(&velocities))
        {
            node.position = to_f32_vec3(position);
            node.velocity = to_f32_vec3(velocity);
        }
        Ok(())
    }

    /// Extract the current exterior as compact, outward-wound triangles with
    /// deformed positions and area-weighted vertex normals. Internal faces
    /// shared by two consistently oriented tetrahedra are omitted. This
    /// prepares CPU mesh data for a renderer; it does not perform GPU upload.
    pub fn deformed_surface_mesh(&self) -> Result<DeformedSurfaceMesh, SoftBodyError> {
        self.validate()?;
        build_surface_mesh(&self.nodes, &self.tetrahedra)
    }

    fn validated_rest_and_state(&self) -> Result<Vec<RestElement>, SoftBodyError> {
        self.validate()?;
        build_rest_elements(&self.rest_positions, &self.tetrahedra)
    }
}

fn build_surface_mesh(
    nodes: &[FemNode],
    tetrahedra: &[[usize; 4]],
) -> Result<DeformedSurfaceMesh, SoftBodyError> {
    if nodes.len() > u32::MAX as usize {
        return Err(SoftBodyError::Invalid(
            "FEM surface mesh exceeds the renderer's u32 index range".into(),
        ));
    }

    // For positively oriented [v0, v1, v2, v3], these four oriented faces
    // follow the boundary orientation and therefore point out of the element.
    const LOCAL_FACES: [[usize; 3]; 4] = [[1, 2, 3], [0, 3, 2], [0, 1, 3], [0, 2, 1]];
    let mut faces = Vec::<FaceRecord>::new();
    let mut face_lookup = HashMap::<[usize; 3], usize>::new();
    for (element_index, tetrahedron) in tetrahedra.iter().enumerate() {
        for local_face in LOCAL_FACES {
            let oriented = [
                tetrahedron[local_face[0]],
                tetrahedron[local_face[1]],
                tetrahedron[local_face[2]],
            ];
            let mut key = oriented;
            key.sort_unstable();
            let orientation = face_orientation(oriented);
            if let Some(&record_index) = face_lookup.get(&key) {
                let record = &mut faces[record_index];
                if record.occurrences >= 2 {
                    return Err(SoftBodyError::Invalid(format!(
                        "FEM face shared by more than two elements near tetrahedron {element_index}"
                    )));
                }
                if record.orientation == orientation {
                    return Err(SoftBodyError::Invalid(format!(
                        "FEM tetrahedron {element_index} has inconsistent winding across a shared face"
                    )));
                }
                record.occurrences += 1;
            } else {
                face_lookup.insert(key, faces.len());
                faces.push(FaceRecord {
                    oriented,
                    orientation,
                    occurrences: 1,
                });
            }
        }
    }

    let boundary_faces: Vec<[usize; 3]> = faces
        .into_iter()
        .filter(|face| face.occurrences == 1)
        .map(|face| face.oriented)
        .collect();
    if boundary_faces.is_empty() {
        return Err(SoftBodyError::Invalid(
            "FEM mesh has no exterior faces to render".into(),
        ));
    }

    let mut source_to_surface = vec![None; nodes.len()];
    let mut positions = Vec::new();
    let mut node_indices = Vec::new();
    let mut indices = Vec::with_capacity(boundary_faces.len() * 3);
    for face in &boundary_faces {
        for &node_index in face {
            let surface_index = match source_to_surface[node_index] {
                Some(index) => index,
                None => {
                    let index = u32::try_from(positions.len()).map_err(|_| {
                        SoftBodyError::Invalid(
                            "FEM surface mesh exceeds the renderer's u32 index range".into(),
                        )
                    })?;
                    source_to_surface[node_index] = Some(index);
                    positions.push(nodes[node_index].position);
                    node_indices.push(node_index);
                    index
                }
            };
            indices.push(surface_index);
        }
    }

    let mut normal_sums = vec![[0.0; 3]; positions.len()];
    for face in &boundary_faces {
        let p0 = to_vec3(nodes[face[0]].position);
        let p1 = to_vec3(nodes[face[1]].position);
        let p2 = to_vec3(nodes[face[2]].position);
        let face_normal = cross(sub(p1, p0), sub(p2, p0));
        if !face_normal.iter().all(|component| component.is_finite()) || length(face_normal) <= 0.0
        {
            return Err(SoftBodyError::Invalid(
                "FEM deformed surface contains a degenerate triangle".into(),
            ));
        }
        for &node_index in face {
            let surface_index = source_to_surface[node_index]
                .expect("boundary face nodes were compacted before normal assembly")
                as usize;
            normal_sums[surface_index] = add(normal_sums[surface_index], face_normal);
        }
    }

    let mut normals = Vec::with_capacity(normal_sums.len());
    for normal in normal_sums {
        let magnitude = length(normal);
        if !magnitude.is_finite() || magnitude <= 0.0 {
            return Err(SoftBodyError::Invalid(
                "FEM deformed surface has an undefined vertex normal".into(),
            ));
        }
        normals.push([
            (normal[0] / magnitude) as f32,
            (normal[1] / magnitude) as f32,
            (normal[2] / magnitude) as f32,
        ]);
    }

    Ok(DeformedSurfaceMesh {
        positions,
        normals,
        indices,
        node_indices,
    })
}

fn face_orientation(face: [usize; 3]) -> bool {
    let inversions = usize::from(face[0] > face[1])
        + usize::from(face[0] > face[2])
        + usize::from(face[1] > face[2]);
    inversions % 2 == 0
}

fn build_rest_elements(
    rest_positions: &[[f32; 3]],
    tetrahedra: &[[usize; 4]],
) -> Result<Vec<RestElement>, SoftBodyError> {
    if rest_positions.len() < 4 || tetrahedra.is_empty() {
        return Err(SoftBodyError::Invalid(
            "FEM mesh needs at least four vertices and one tetrahedron".into(),
        ));
    }
    if rest_positions
        .iter()
        .flatten()
        .any(|component| !component.is_finite())
    {
        return Err(SoftBodyError::Invalid(
            "FEM rest positions must be finite".into(),
        ));
    }
    let mut elements = Vec::with_capacity(tetrahedra.len());
    for (element_index, tetrahedron) in tetrahedra.iter().enumerate() {
        for i in 0..4 {
            if tetrahedron[i] >= rest_positions.len()
                || tetrahedron[i + 1..]
                    .iter()
                    .any(|&other| other == tetrahedron[i])
            {
                return Err(SoftBodyError::Invalid(format!(
                    "FEM tetrahedron {element_index} has a repeated or out-of-range node index"
                )));
            }
        }
        let rest_matrix = edge_matrix(rest_positions, tetrahedron);
        let determinant = determinant(rest_matrix);
        let scale = tetrahedron
            .iter()
            .enumerate()
            .flat_map(|(i, &a)| tetrahedron[i + 1..].iter().map(move |&b| (a, b)))
            .map(|(a, b)| length(sub(to_vec3(rest_positions[a]), to_vec3(rest_positions[b]))))
            .fold(0.0, f64::max);
        let threshold = scale.powi(3) * REST_DETERMINANT_RELATIVE_EPSILON;
        if !determinant.is_finite() || !scale.is_finite() || determinant <= threshold {
            return Err(SoftBodyError::Invalid(format!(
                "FEM tetrahedron {element_index} must have a non-degenerate, positively oriented rest volume"
            )));
        }
        let volume = determinant / 6.0;
        let inverse_rest = inverse_with_determinant(rest_matrix, determinant);
        let gradients = [
            [
                -(inverse_rest[0][0] + inverse_rest[1][0] + inverse_rest[2][0]),
                -(inverse_rest[0][1] + inverse_rest[1][1] + inverse_rest[2][1]),
                -(inverse_rest[0][2] + inverse_rest[1][2] + inverse_rest[2][2]),
            ],
            inverse_rest[0],
            inverse_rest[1],
            inverse_rest[2],
        ];
        let mut minimum_altitude = f64::INFINITY;
        for omitted in 0..4 {
            let face: Vec<usize> = tetrahedron
                .iter()
                .copied()
                .enumerate()
                .filter_map(|(index, node)| (index != omitted).then_some(node))
                .collect();
            let a = to_vec3(rest_positions[face[0]]);
            let b = to_vec3(rest_positions[face[1]]);
            let c = to_vec3(rest_positions[face[2]]);
            let area = 0.5 * length(cross(sub(b, a), sub(c, a)));
            if area > 0.0 {
                minimum_altitude = minimum_altitude.min(3.0 * volume / area);
            }
        }
        if !minimum_altitude.is_finite() || minimum_altitude <= 0.0 {
            return Err(SoftBodyError::Invalid(format!(
                "FEM tetrahedron {element_index} has a degenerate face"
            )));
        }
        elements.push(RestElement {
            inverse_rest,
            volume,
            gradients,
            minimum_altitude,
        });
    }
    Ok(elements)
}

fn lumped_masses(
    node_count: usize,
    rest: &[RestElement],
    tetrahedra: &[[usize; 4]],
    material: NeoHookeanMaterial,
) -> Result<Vec<f64>, SoftBodyError> {
    let density = f64::from(material.density);
    let mut masses = vec![0.0; node_count];
    for (tetrahedron, element) in tetrahedra.iter().zip(rest) {
        let quarter_mass = density * element.volume / 4.0;
        for &node in tetrahedron {
            masses[node] += quarter_mass;
        }
    }
    if masses.iter().any(|mass| !mass.is_finite() || *mass <= 0.0) {
        return Err(SoftBodyError::Invalid(
            "every FEM node must have positive lumped mass".into(),
        ));
    }
    Ok(masses)
}

fn validate_deformation(
    nodes: &[FemNode],
    tetrahedra: &[[usize; 4]],
    rest: &[RestElement],
) -> Result<(), SoftBodyError> {
    let positions: Vec<Vec3> = nodes.iter().map(|node| to_vec3(node.position)).collect();
    validate_deformation_f64(&positions, tetrahedra, rest)
}

fn validate_deformation_f64(
    positions: &[Vec3],
    tetrahedra: &[[usize; 4]],
    rest: &[RestElement],
) -> Result<(), SoftBodyError> {
    for (element_index, (tetrahedron, element)) in tetrahedra.iter().zip(rest).enumerate() {
        let deformation = mul(
            edge_matrix_f64(positions, tetrahedron),
            element.inverse_rest,
        );
        let jacobian = determinant(deformation);
        if !jacobian.is_finite() || jacobian <= MIN_JACOBIAN {
            return Err(SoftBodyError::Invalid(format!(
                "FEM tetrahedron {element_index} is inverted or collapsed (J={jacobian})"
            )));
        }
    }
    Ok(())
}

fn assemble_energy_and_forces(
    positions: &[Vec3],
    tetrahedra: &[[usize; 4]],
    rest: &[RestElement],
    material: NeoHookeanMaterial,
) -> Result<(f64, Vec<Vec3>), SoftBodyError> {
    let mut forces = vec![[0.0; 3]; positions.len()];
    let mut total_energy = 0.0;
    for (element_index, (tetrahedron, element)) in tetrahedra.iter().zip(rest).enumerate() {
        let deformation = mul(
            edge_matrix_f64(positions, tetrahedron),
            element.inverse_rest,
        );
        let (density_energy, first_piola) = neo_hookean_energy_and_stress(deformation, material)
            .map_err(|error| match error {
                SoftBodyError::Invalid(message) => {
                    SoftBodyError::Invalid(format!("FEM tetrahedron {element_index}: {message}"))
                }
                other => other,
            })?;
        total_energy += element.volume * density_energy;
        for local_node in 0..4 {
            let force = scale(
                mul_vec(first_piola, element.gradients[local_node]),
                -element.volume,
            );
            let global_node = tetrahedron[local_node];
            forces[global_node] = add(forces[global_node], force);
        }
    }
    if !total_energy.is_finite()
        || forces
            .iter()
            .flatten()
            .any(|component| !component.is_finite())
    {
        return Err(SoftBodyError::Invalid(
            "FEM energy or assembled force is non-finite".into(),
        ));
    }
    Ok((total_energy, forces))
}

/// Compressible Neo-Hookean energy density and first Piola-Kirchhoff
/// stress for `J > 0`:
/// `W = μ/2 (I1 - 3) - μ ln(J) + λ/2 ln(J)^2`.
fn neo_hookean_energy_and_stress(
    deformation: Mat3,
    material: NeoHookeanMaterial,
) -> Result<(f64, Mat3), SoftBodyError> {
    let jacobian = determinant(deformation);
    if !jacobian.is_finite() || jacobian <= MIN_JACOBIAN {
        return Err(SoftBodyError::Invalid(format!(
            "deformation is inverted or collapsed (J={jacobian})"
        )));
    }
    let inverse_transpose = transpose(inverse_with_determinant(deformation, jacobian));
    let i1 = deformation
        .iter()
        .flatten()
        .map(|value| value * value)
        .sum::<f64>();
    let (lambda, mu) = material.lame_parameters();
    let log_j = jacobian.ln();
    let energy = 0.5 * mu * (i1 - 3.0) - mu * log_j + 0.5 * lambda * log_j * log_j;
    let mut first_piola = [[0.0; 3]; 3];
    for row in 0..3 {
        for col in 0..3 {
            first_piola[row][col] = mu * (deformation[row][col] - inverse_transpose[row][col])
                + lambda * log_j * inverse_transpose[row][col];
        }
    }
    if !energy.is_finite() || first_piola.iter().flatten().any(|value| !value.is_finite()) {
        return Err(SoftBodyError::Invalid(
            "Neo-Hookean energy or stress is non-finite".into(),
        ));
    }
    Ok((energy, first_piola))
}

fn to_vec3(value: [f32; 3]) -> Vec3 {
    [
        f64::from(value[0]),
        f64::from(value[1]),
        f64::from(value[2]),
    ]
}

fn to_f32_vec3(value: Vec3) -> [f32; 3] {
    [value[0] as f32, value[1] as f32, value[2] as f32]
}

fn edge_matrix(positions: &[[f32; 3]], tetrahedron: &[usize; 4]) -> Mat3 {
    let p0 = to_vec3(positions[tetrahedron[0]]);
    let p1 = to_vec3(positions[tetrahedron[1]]);
    let p2 = to_vec3(positions[tetrahedron[2]]);
    let p3 = to_vec3(positions[tetrahedron[3]]);
    edge_matrix_from_points(p0, p1, p2, p3)
}

fn edge_matrix_f64(positions: &[Vec3], tetrahedron: &[usize; 4]) -> Mat3 {
    edge_matrix_from_points(
        positions[tetrahedron[0]],
        positions[tetrahedron[1]],
        positions[tetrahedron[2]],
        positions[tetrahedron[3]],
    )
}

fn edge_matrix_from_points(p0: Vec3, p1: Vec3, p2: Vec3, p3: Vec3) -> Mat3 {
    let e1 = sub(p1, p0);
    let e2 = sub(p2, p0);
    let e3 = sub(p3, p0);
    [
        [e1[0], e2[0], e3[0]],
        [e1[1], e2[1], e3[1]],
        [e1[2], e2[2], e3[2]],
    ]
}

fn determinant(m: Mat3) -> f64 {
    m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
        - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
}

fn inverse_with_determinant(m: Mat3, determinant: f64) -> Mat3 {
    let inv_det = 1.0 / determinant;
    [
        [
            (m[1][1] * m[2][2] - m[1][2] * m[2][1]) * inv_det,
            (m[0][2] * m[2][1] - m[0][1] * m[2][2]) * inv_det,
            (m[0][1] * m[1][2] - m[0][2] * m[1][1]) * inv_det,
        ],
        [
            (m[1][2] * m[2][0] - m[1][0] * m[2][2]) * inv_det,
            (m[0][0] * m[2][2] - m[0][2] * m[2][0]) * inv_det,
            (m[0][2] * m[1][0] - m[0][0] * m[1][2]) * inv_det,
        ],
        [
            (m[1][0] * m[2][1] - m[1][1] * m[2][0]) * inv_det,
            (m[0][1] * m[2][0] - m[0][0] * m[2][1]) * inv_det,
            (m[0][0] * m[1][1] - m[0][1] * m[1][0]) * inv_det,
        ],
    ]
}

fn transpose(m: Mat3) -> Mat3 {
    [
        [m[0][0], m[1][0], m[2][0]],
        [m[0][1], m[1][1], m[2][1]],
        [m[0][2], m[1][2], m[2][2]],
    ]
}

fn mul(a: Mat3, b: Mat3) -> Mat3 {
    let mut result = [[0.0; 3]; 3];
    for row in 0..3 {
        for col in 0..3 {
            for inner in 0..3 {
                result[row][col] += a[row][inner] * b[inner][col];
            }
        }
    }
    result
}

fn mul_vec(matrix: Mat3, vector: Vec3) -> Vec3 {
    [
        matrix[0][0] * vector[0] + matrix[0][1] * vector[1] + matrix[0][2] * vector[2],
        matrix[1][0] * vector[0] + matrix[1][1] * vector[1] + matrix[1][2] * vector[2],
        matrix[2][0] * vector[0] + matrix[2][1] * vector[1] + matrix[2][2] * vector[2],
    ]
}

fn add(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn sub(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot(a: Vec3, b: Vec3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn scale(a: Vec3, factor: f64) -> Vec3 {
    [a[0] * factor, a[1] * factor, a[2] * factor]
}

fn length(a: Vec3) -> f64 {
    (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt()
}

fn cross(a: Vec3, b: Vec3) -> Vec3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn validate_triangle_intersections(
    points: &[Vec3],
    triangles: &[[usize; 3]],
    tolerance: f64,
) -> Result<(), &'static str> {
    let bounds = |triangle: [usize; 3]| {
        let mut min = [f64::INFINITY; 3];
        let mut max = [f64::NEG_INFINITY; 3];
        for index in triangle {
            for axis in 0..3 {
                min[axis] = min[axis].min(points[index][axis]);
                max[axis] = max[axis].max(points[index][axis]);
            }
        }
        (min, max)
    };
    let mut order: Vec<usize> = (0..triangles.len()).collect();
    order.sort_by(|&a, &b| bounds(triangles[a]).0[0].total_cmp(&bounds(triangles[b]).0[0]));
    for (offset, &first_index) in order.iter().enumerate() {
        let first = triangles[first_index];
        let (first_min, first_max) = bounds(first);
        for &second_index in &order[offset + 1..] {
            let second = triangles[second_index];
            let (second_min, second_max) = bounds(second);
            if second_min[0] > first_max[0] + tolerance {
                break;
            }
            if (0..3).any(|axis| {
                first_max[axis] < second_min[axis] - tolerance
                    || second_max[axis] < first_min[axis] - tolerance
            }) {
                continue;
            }
            let shared: Vec<usize> = first
                .iter()
                .copied()
                .filter(|index| second.contains(index))
                .collect();
            let intersects = match shared.len() {
                0 => triangles_intersect(points, first, second, tolerance),
                1 | 2 => adjacent_triangles_overlap(points, first, second, &shared, tolerance),
                _ => false,
            };
            if intersects {
                return Err("contains intersecting or touching triangles");
            }
        }
    }
    Ok(())
}

fn adjacent_triangles_overlap(
    points: &[Vec3],
    first: [usize; 3],
    second: [usize; 3],
    shared: &[usize],
    tolerance: f64,
) -> bool {
    let first_opposite = first.iter().copied().find(|index| !shared.contains(index));
    let second_opposite = second.iter().copied().find(|index| !shared.contains(index));
    let (Some(first_opposite), Some(second_opposite)) = (first_opposite, second_opposite) else {
        return false;
    };
    let first_normal = cross(
        sub(points[first[1]], points[first[0]]),
        sub(points[first[2]], points[first[0]]),
    );
    let second_normal = cross(
        sub(points[second[1]], points[second[0]]),
        sub(points[second[2]], points[second[0]]),
    );
    let first_normal_length = length(first_normal);
    let second_normal_length = length(second_normal);
    let normal_cross = cross(first_normal, second_normal);
    let coplanar = length(normal_cross) <= first_normal_length * second_normal_length * 1.0e-10
        && dot(first_normal, sub(points[second_opposite], points[first[0]])).abs()
            <= first_normal_length * tolerance;

    if shared.len() == 2 {
        if !coplanar {
            return false;
        }
        let edge = sub(points[shared[1]], points[shared[0]]);
        let first_side = dot(
            cross(edge, sub(points[first_opposite], points[shared[0]])),
            first_normal,
        );
        let second_side = dot(
            cross(edge, sub(points[second_opposite], points[shared[0]])),
            first_normal,
        );
        return first_side * second_side >= 0.0;
    }

    let origin = points[shared[0]];
    let first_rays: Vec<Vec3> = first
        .iter()
        .copied()
        .filter(|index| *index != shared[0])
        .map(|index| sub(points[index], origin))
        .collect();
    let second_rays: Vec<Vec3> = second
        .iter()
        .copied()
        .filter(|index| *index != shared[0])
        .map(|index| sub(points[index], origin))
        .collect();
    if coplanar {
        return first_rays
            .iter()
            .any(|&ray| ray_in_triangle_cone(ray, second_rays[0], second_rays[1]))
            || second_rays
                .iter()
                .any(|&ray| ray_in_triangle_cone(ray, first_rays[0], first_rays[1]));
    }

    if length(normal_cross) <= first_normal_length * second_normal_length * 1.0e-12 {
        return false;
    }
    [normal_cross, scale(normal_cross, -1.0)]
        .into_iter()
        .any(|direction| {
            ray_in_triangle_cone(direction, first_rays[0], first_rays[1])
                && ray_in_triangle_cone(direction, second_rays[0], second_rays[1])
        })
}

fn ray_in_triangle_cone(direction: Vec3, first_edge: Vec3, second_edge: Vec3) -> bool {
    let uu = dot(first_edge, first_edge);
    let vv = dot(second_edge, second_edge);
    let uv = dot(first_edge, second_edge);
    let du = dot(direction, first_edge);
    let dv = dot(direction, second_edge);
    let gram_determinant = uu * vv - uv * uv;
    if !gram_determinant.is_finite() || gram_determinant <= 0.0 {
        return false;
    }
    let first_weight = (du * vv - dv * uv) / gram_determinant;
    let second_weight = (dv * uu - du * uv) / gram_determinant;
    first_weight >= -1.0e-10 && second_weight >= -1.0e-10
}

fn triangles_intersect(
    points: &[Vec3],
    first: [usize; 3],
    second: [usize; 3],
    coordinate_tolerance: f64,
) -> bool {
    let a = first.map(|index| points[index]);
    let b = second.map(|index| points[index]);
    let a_edges = [sub(a[1], a[0]), sub(a[2], a[1]), sub(a[0], a[2])];
    let b_edges = [sub(b[1], b[0]), sub(b[2], b[1]), sub(b[0], b[2])];
    let a_normal = cross(a_edges[0], sub(a[2], a[0]));
    let b_normal = cross(b_edges[0], sub(b[2], b[0]));
    let mut axes = Vec::with_capacity(20);
    axes.push(a_normal);
    axes.push(b_normal);
    for a_edge in a_edges {
        axes.push(cross(a_normal, a_edge));
        for b_edge in b_edges {
            axes.push(cross(a_edge, b_edge));
        }
    }
    for b_edge in b_edges {
        axes.push(cross(b_normal, b_edge));
    }

    for axis in axes {
        let axis_length = length(axis);
        if !axis_length.is_finite() || axis_length <= f64::MIN_POSITIVE {
            continue;
        }
        let unit_axis = scale(axis, axis_length.recip());
        let (a_min, a_max) = project_triangle(a, unit_axis);
        let (b_min, b_max) = project_triangle(b, unit_axis);
        let projection_tolerance = coordinate_tolerance;
        if a_max < b_min - projection_tolerance || b_max < a_min - projection_tolerance {
            return false;
        }
    }
    true
}

fn project_triangle(triangle: [Vec3; 3], axis: Vec3) -> (f64, f64) {
    let first = dot(triangle[0], axis);
    let second = dot(triangle[1], axis);
    let third = dot(triangle[2], axis);
    (first.min(second).min(third), first.max(second).max(third))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit_tetrahedron() -> TetrahedralBody {
        let material = NeoHookeanMaterial::new(1_000.0, 0.3, 1_000.0).unwrap();
        TetrahedralBody::new(
            vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, 0.0, 1.0],
            ],
            vec![[0, 1, 2, 3]],
            material,
        )
        .unwrap()
    }

    fn no_load(dt: f32) -> FemStepParams {
        FemStepParams {
            gravity: [0.0; 3],
            wind: [0.0; 3],
            damping: 0.0,
            dt,
        }
    }

    fn tetrahedron_surface() -> (Vec<[f32; 3]>, Vec<[usize; 3]>) {
        (
            vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, 0.0, 1.0],
            ],
            vec![[0, 2, 1], [0, 1, 3], [0, 3, 2], [1, 2, 3]],
        )
    }

    fn concave_star_surface() -> (Vec<[f32; 3]>, Vec<[usize; 3]>) {
        (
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
        )
    }

    #[test]
    fn convex_surface_fan_preserves_boundary_and_enclosed_volume() {
        let material = NeoHookeanMaterial::new(1_000.0, 0.3, 1_000.0).unwrap();
        let (positions, triangles) = tetrahedron_surface();
        let body =
            TetrahedralBody::from_convex_surface(positions.clone(), triangles.clone(), material)
                .unwrap();
        body.validate().unwrap();
        assert_eq!(body.rest_positions.len(), positions.len() + 1);
        assert_eq!(body.tetrahedra.len(), triangles.len());
        assert_eq!(body.deformed_surface_mesh().unwrap().indices.len(), 12);
        let total_mass: f64 = body.nodal_masses().unwrap().iter().sum();
        assert!((total_mass - 1_000.0 / 6.0).abs() < 1.0e-8);

        let inward_triangles = triangles.iter().map(|[a, b, c]| [*a, *c, *b]).collect();
        let inward = TetrahedralBody::from_convex_surface(positions, inward_triangles, material)
            .expect("consistent inward winding is normalized outward");
        inward.validate().unwrap();
    }

    #[test]
    fn convex_surface_fan_rejects_a_concave_dent() {
        let material = NeoHookeanMaterial::new(1_000.0, 0.3, 1_000.0).unwrap();
        let (mut positions, _) = tetrahedron_surface();
        positions.push([0.25, 0.25, 0.15]);
        let concave_triangles = vec![
            [0, 2, 4],
            [2, 1, 4],
            [1, 0, 4],
            [0, 1, 3],
            [0, 3, 2],
            [1, 2, 3],
        ];
        let error = TetrahedralBody::from_convex_surface(positions, concave_triangles, material)
            .expect_err("a non-convex boundary must not be centroid-fanned");
        assert!(error.to_string().contains("convex"));
    }

    #[test]
    fn constrained_star_fan_preserves_a_concave_boundary_and_volume() {
        let material = NeoHookeanMaterial::new(1_000.0, 0.3, 1_000.0).unwrap();
        let (positions, triangles) = concave_star_surface();
        let body = TetrahedralBody::from_star_shaped_surface(
            positions.clone(),
            triangles.clone(),
            [0.0, 0.0, 0.2],
            material,
        )
        .expect("the depressed roof is concave but visible from the supplied kernel point");
        body.validate().unwrap();
        assert_eq!(body.rest_positions.len(), positions.len() + 1);
        assert_eq!(body.tetrahedra.len(), triangles.len());
        assert!(body
            .tetrahedra
            .iter()
            .all(|tetrahedron| determinant(edge_matrix(&body.rest_positions, tetrahedron)) > 0.0));

        let surface = body.deformed_surface_mesh().unwrap();
        let actual_boundary: HashSet<[usize; 3]> = surface
            .indices
            .chunks_exact(3)
            .map(|triangle| {
                let mut nodes = [
                    surface.node_indices[triangle[0] as usize],
                    surface.node_indices[triangle[1] as usize],
                    surface.node_indices[triangle[2] as usize],
                ];
                nodes.sort_unstable();
                nodes
            })
            .collect();
        let expected_boundary: HashSet<[usize; 3]> = triangles
            .iter()
            .map(|triangle| {
                let mut triangle = *triangle;
                triangle.sort_unstable();
                triangle
            })
            .collect();
        assert_eq!(
            actual_boundary, expected_boundary,
            "all input facets remain constrained boundary faces"
        );

        let volume_from_tetrahedra: f64 = body
            .tetrahedra
            .iter()
            .map(|tetrahedron| determinant(edge_matrix(&body.rest_positions, tetrahedron)) / 6.0)
            .sum();
        let volume_from_boundary: f64 = triangles
            .iter()
            .map(|[a, b, c]| {
                let a = to_vec3(positions[*a]);
                let b = to_vec3(positions[*b]);
                let c = to_vec3(positions[*c]);
                dot(a, cross(b, c)) / 6.0
            })
            .sum();
        assert!((volume_from_tetrahedra - volume_from_boundary).abs() < 1.0e-6);
    }

    #[test]
    fn constrained_star_fan_rejects_invalid_topology_and_kernel_points() {
        let material = NeoHookeanMaterial::new(1_000.0, 0.3, 1_000.0).unwrap();
        let (positions, triangles) = concave_star_surface();

        let mut open_surface = triangles.clone();
        open_surface.pop();
        let error = TetrahedralBody::from_star_shaped_surface(
            positions.clone(),
            open_surface,
            [0.0, 0.0, 0.2],
            material,
        )
        .expect_err("an open boundary cannot define a volume");
        assert!(error.to_string().contains("closed"));

        let mut duplicate_face = triangles.clone();
        duplicate_face.push(triangles[0]);
        let error = TetrahedralBody::from_star_shaped_surface(
            positions.clone(),
            duplicate_face,
            [0.0, 0.0, 0.2],
            material,
        )
        .expect_err("duplicate facets must not create overlapping cells");
        assert!(error.to_string().contains("duplicate triangle"));

        let error = TetrahedralBody::from_star_shaped_surface(
            positions.clone(),
            triangles.clone(),
            [1.0, 0.0, 0.2],
            material,
        )
        .expect_err("a point on the non-convex kernel boundary is not a safe fan apex");
        assert!(error.to_string().contains("visibility kernel"));

        let mut degenerate = positions;
        degenerate[5] = [-0.5, -0.5, 0.75];
        degenerate[8] = [0.0, 0.0, 0.5];
        let error = TetrahedralBody::from_star_shaped_surface(
            degenerate,
            triangles,
            [0.0, 0.0, 0.2],
            material,
        )
        .expect_err("a zero-area boundary facet must be rejected");
        assert!(
            error.to_string().contains("degenerate triangle"),
            "unexpected validation error: {error}"
        );
    }

    #[test]
    fn surface_intersection_checks_reject_crossing_and_overlapping_facets() {
        let crossing_points = vec![
            [-1.0, -1.0, 0.0],
            [1.0, -1.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, -0.5, -1.0],
            [0.0, 0.5, 1.0],
            [0.0, 1.0, -1.0],
        ]
        .into_iter()
        .map(to_vec3)
        .collect::<Vec<_>>();
        assert!(
            validate_triangle_intersections(&crossing_points, &[[0, 1, 2], [3, 4, 5]], 1.0e-8)
                .is_err()
        );

        let coplanar_points = vec![
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.5, 1.0, 0.0],
            [0.0, -1.0, 0.0],
        ]
        .into_iter()
        .map(to_vec3)
        .collect::<Vec<_>>();
        assert!(
            validate_triangle_intersections(&coplanar_points, &[[0, 1, 2], [0, 1, 3]], 1.0e-8)
                .is_err()
        );
        assert!(
            validate_triangle_intersections(&coplanar_points, &[[0, 1, 2], [1, 0, 4]], 1.0e-8)
                .is_ok()
        );
    }

    #[test]
    fn undeformed_tetrahedron_has_zero_energy_and_force() {
        let body = unit_tetrahedron();
        assert!(body.elastic_energy().unwrap().abs() < 1.0e-12);
        assert!(body
            .elastic_forces()
            .unwrap()
            .iter()
            .flatten()
            .all(|force| force.abs() < 1.0e-10));
        let masses = body.nodal_masses().unwrap();
        assert!((masses.iter().sum::<f64>() - 1_000.0 / 6.0).abs() < 1.0e-10);
    }

    #[test]
    fn rigid_rotation_and_translation_are_stress_free() {
        let mut body = unit_tetrahedron();
        let angle = 0.73_f32;
        let (sin, cos) = angle.sin_cos();
        let transformed: Vec<[f32; 3]> = body
            .rest_positions
            .iter()
            .map(|p| {
                [
                    cos * p[0] - sin * p[1] + 4.0,
                    sin * p[0] + cos * p[1] - 2.0,
                    p[2] + 7.0,
                ]
            })
            .collect();
        body.set_positions(&transformed).unwrap();
        assert!(body.elastic_energy().unwrap().abs() < 1.0e-10);
        let maximum_force = body
            .elastic_forces()
            .unwrap()
            .iter()
            .flatten()
            .map(|force| force.abs())
            .fold(0.0_f64, f64::max);
        assert!(
            maximum_force < 1.0e-4,
            "rigid motion should be stress-free up to f32 coordinate roundoff: {maximum_force}"
        );
        let before = body.nodes.clone();
        body.step(&no_load(0.001)).unwrap();
        for (after, before) in body.nodes.iter().zip(before) {
            for axis in 0..3 {
                assert!((after.position[axis] - before.position[axis]).abs() < 1.0e-6);
                assert!(after.velocity[axis].abs() < 1.0e-8);
            }
        }
    }

    #[test]
    fn assembled_force_matches_finite_difference_of_energy() {
        let mut base = unit_tetrahedron();
        let mut stretched = base
            .nodes
            .iter()
            .map(|node| node.position)
            .collect::<Vec<_>>();
        stretched[3][2] = 1.15;
        base.set_positions(&stretched).unwrap();
        let force = base.elastic_forces().unwrap()[3][2];
        let epsilon = 1.0e-3_f32;
        let mut plus = base.clone();
        let mut minus = base.clone();
        let mut p = plus
            .nodes
            .iter()
            .map(|node| node.position)
            .collect::<Vec<_>>();
        p[3][2] += epsilon;
        plus.set_positions(&p).unwrap();
        let mut p = minus
            .nodes
            .iter()
            .map(|node| node.position)
            .collect::<Vec<_>>();
        p[3][2] -= epsilon;
        minus.set_positions(&p).unwrap();
        let derivative = (plus.elastic_energy().unwrap() - minus.elastic_energy().unwrap())
            / (2.0 * f64::from(epsilon));
        let negative_derivative = -derivative;
        assert!(
            (force + derivative).abs() < 0.05,
            "assembled force {force} should equal negative energy derivative {negative_derivative}"
        );
    }

    #[test]
    fn stretched_free_node_receives_a_restoring_force() {
        let mut body = unit_tetrahedron();
        for node in 0..3 {
            body.set_pinned(node, true).unwrap();
        }
        let mut stretched = body
            .nodes
            .iter()
            .map(|node| node.position)
            .collect::<Vec<_>>();
        stretched[3][2] = 1.2;
        body.set_positions(&stretched).unwrap();
        let before = body.nodes[3].position[2];
        body.step(&no_load(0.001)).unwrap();
        assert!(body.nodes[3].position[2] < before);
        assert!(body.elastic_energy().unwrap() > 0.0);
    }

    #[test]
    fn gravity_matches_lumped_mass_acceleration_and_pins_hold() {
        let mut body = unit_tetrahedron();
        body.set_pinned(0, true).unwrap();
        let initial = body.nodes[1].position;
        let dt = 0.01;
        let params = FemStepParams {
            gravity: [0.0, -9.81, 0.0],
            wind: [0.0; 3],
            damping: 0.0,
            dt,
        };
        body.step(&params).unwrap();
        assert!((body.nodes[1].velocity[1] + 9.81 * dt).abs() < 1.0e-6);
        assert!((body.nodes[1].position[1] - (initial[1] - 9.81 * dt * dt)).abs() < 1.0e-6);
        assert_eq!(body.nodes[0].position, [0.0; 3]);
        assert_eq!(body.nodes[0].velocity, [0.0; 3]);
    }

    #[test]
    fn fem_sphere_blob_keeps_its_radius_under_gravity() {
        let material = NeoHookeanMaterial::new(1_000.0, 0.3, 1_000.0).unwrap();
        let mut body =
            TetrahedralBody::from_sphere_surface([0.0, 5.0, 0.0], 1.0, 1, material).unwrap();
        assert_eq!(body.tetrahedra.len(), 80);
        // Surface nodes only: the fan centre node is appended last.
        let surface_count = body.nodes.len() - 1;
        let mean_surface_radius = |body: &TetrahedralBody| -> f32 {
            let centroid = body.nodes[..surface_count]
                .iter()
                .fold([0.0f32; 3], |mut sum, node| {
                    for axis in 0..3 {
                        sum[axis] += node.position[axis] / surface_count as f32;
                    }
                    sum
                });
            body.nodes[..surface_count]
                .iter()
                .map(|node| {
                    let delta = [
                        node.position[0] - centroid[0],
                        node.position[1] - centroid[1],
                        node.position[2] - centroid[2],
                    ];
                    (delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2]).sqrt()
                })
                .sum::<f32>()
                / surface_count as f32
        };
        let rest = mean_surface_radius(&body);
        assert!((rest - 1.0).abs() < 1.0e-5, "rest radius {rest}");
        let params = FemStepParams {
            gravity: [0.0, -9.81, 0.0],
            wind: [0.0; 3],
            damping: 0.0,
            dt: 1.0 / 60.0,
        };
        for _ in 0..120 {
            body.step(&params).unwrap();
        }
        let after = mean_surface_radius(&body);
        let drift = (after - rest).abs() / rest;
        assert!(
            drift < 0.25,
            "FEM blob mean radius drifted {drift:.2} (rest {rest}, after {after})"
        );
    }

    #[test]
    fn fem_sphere_surface_rejects_bad_inputs() {
        let material = NeoHookeanMaterial::new(1_000.0, 0.3, 1_000.0).unwrap();
        assert!(TetrahedralBody::from_sphere_surface([0.0, 0.0, 0.0], 0.0, 1, material).is_err());
        assert!(TetrahedralBody::from_sphere_surface([0.0, 0.0, 0.0], -1.0, 1, material).is_err());
        assert!(TetrahedralBody::from_sphere_surface([0.0, 0.0, 0.0], 1.0, 4, material).is_err());
        let body =
            TetrahedralBody::from_sphere_surface([0.0, 0.0, 0.0], 1.0, 0, material).unwrap();
        assert_eq!(body.tetrahedra.len(), 20);
    }

    #[test]
    fn inverted_updates_and_solver_candidates_are_transactional() {
        let mut body = unit_tetrahedron();
        let before = body.nodes.clone();
        let mut inverted = body
            .nodes
            .iter()
            .map(|node| node.position)
            .collect::<Vec<_>>();
        inverted[3][2] = -0.5;
        assert!(body.set_positions(&inverted).is_err());
        assert_eq!(body.nodes, before);

        body.set_velocity(3, [0.0, 0.0, -1_000.0]).unwrap();
        let before_failed_step = body.nodes.clone();
        assert!(body.step(&no_load(0.01)).is_err());
        assert_eq!(body.nodes, before_failed_step);
    }

    #[test]
    fn degenerate_mesh_and_invalid_material_are_rejected() {
        assert!(NeoHookeanMaterial::new(1_000.0, 0.5, 1_000.0).is_err());
        assert!(NeoHookeanMaterial::new(0.0, 0.3, 1_000.0).is_err());
        assert!(NeoHookeanMaterial::new(1_000.0, -1.0, 1_000.0).is_err());
        let material = NeoHookeanMaterial::new(1_000.0, 0.3, 1_000.0).unwrap();
        assert!(TetrahedralBody::new(
            vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [1.0, 1.0, 0.0],
            ],
            vec![[0, 1, 2, 3]],
            material,
        )
        .is_err());
        assert!(TetrahedralBody::new(
            vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, 0.0, -1.0],
            ],
            vec![[0, 1, 2, 3]],
            material,
        )
        .is_err());
    }

    #[test]
    fn serde_round_trip_revalidates_fem_state() {
        let body = unit_tetrahedron();
        let json = serde_json::to_string(&body).unwrap();
        let decoded: TetrahedralBody = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, body);

        let mut invalid: serde_json::Value = serde_json::from_str(&json).unwrap();
        invalid["tetrahedra"] = serde_json::json!([[0, 1, 2, 99]]);
        assert!(serde_json::from_value::<TetrahedralBody>(invalid).is_err());
    }

    #[test]
    fn deformed_surface_of_one_tetrahedron_is_compact_and_outward_wound() {
        let body = unit_tetrahedron();
        let surface = body.deformed_surface_mesh().unwrap();
        assert_eq!(surface.positions.len(), 4);
        assert_eq!(surface.normals.len(), 4);
        assert_eq!(surface.node_indices.len(), 4);
        assert_eq!(surface.indices.len(), 12);

        let body_center = body.nodes.iter().fold([0.0_f32; 3], |mut sum, node| {
            for axis in 0..3 {
                sum[axis] += node.position[axis] / body.nodes.len() as f32;
            }
            sum
        });
        for triangle in surface.indices.chunks_exact(3) {
            let [a, b, c] = [
                surface.positions[triangle[0] as usize],
                surface.positions[triangle[1] as usize],
                surface.positions[triangle[2] as usize],
            ];
            let ab = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
            let ac = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
            let face_normal = [
                ab[1] * ac[2] - ab[2] * ac[1],
                ab[2] * ac[0] - ab[0] * ac[2],
                ab[0] * ac[1] - ab[1] * ac[0],
            ];
            let face_center = [
                (a[0] + b[0] + c[0]) / 3.0,
                (a[1] + b[1] + c[1]) / 3.0,
                (a[2] + b[2] + c[2]) / 3.0,
            ];
            let outward = [
                face_center[0] - body_center[0],
                face_center[1] - body_center[1],
                face_center[2] - body_center[2],
            ];
            let dot = face_normal[0] * outward[0]
                + face_normal[1] * outward[1]
                + face_normal[2] * outward[2];
            assert!(dot > 0.0, "triangle winding must face away from the volume");
        }
    }

    #[test]
    fn deformed_surface_omits_shared_internal_faces() {
        let material = unit_tetrahedron().material;
        let body = TetrahedralBody::new(
            vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, 0.0, 1.0],
                [0.0, 0.0, -1.0],
            ],
            vec![[0, 1, 2, 3], [0, 2, 1, 4]],
            material,
        )
        .unwrap();
        let surface = body.deformed_surface_mesh().unwrap();
        assert_eq!(surface.indices.len(), 18, "six exterior triangles remain");
        for triangle in surface.indices.chunks_exact(3) {
            let mut source_nodes = [
                surface.node_indices[triangle[0] as usize],
                surface.node_indices[triangle[1] as usize],
                surface.node_indices[triangle[2] as usize],
            ];
            source_nodes.sort_unstable();
            assert_ne!(source_nodes, [0, 1, 2], "shared face is internal");
        }
    }

    #[test]
    fn deformed_surface_compacts_away_interior_fem_nodes() {
        let material = unit_tetrahedron().material;
        let positions = vec![
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
            [0.25, 0.25, 0.25],
        ];
        let outer_faces = [[1, 2, 3], [0, 3, 2], [0, 1, 3], [0, 2, 1]];
        let mut tetrahedra: Vec<[usize; 4]> = outer_faces
            .iter()
            .map(|face| [face[0], face[1], face[2], 4])
            .collect();
        for tetrahedron in &mut tetrahedra {
            if determinant(edge_matrix(&positions, tetrahedron)) < 0.0 {
                tetrahedron.swap(1, 2);
            }
        }
        let body = TetrahedralBody::new(positions, tetrahedra, material).unwrap();
        let surface = body.deformed_surface_mesh().unwrap();
        assert_eq!(surface.positions.len(), 4);
        assert_eq!(surface.indices.len(), 12);
        assert!(!surface.node_indices.contains(&4));
    }

    #[test]
    fn deformed_surface_rejects_inconsistent_shared_face_winding() {
        let material = unit_tetrahedron().material;
        let body = TetrahedralBody::new(
            vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, 0.0, 1.0],
                [0.0, 0.0, 2.0],
            ],
            vec![[0, 1, 2, 3], [0, 1, 2, 4]],
            material,
        )
        .unwrap();
        assert!(body.deformed_surface_mesh().is_err());
    }

    #[test]
    fn deformed_surface_tracks_node_positions_after_a_valid_update() {
        let mut body = unit_tetrahedron();
        let rest_surface = body.deformed_surface_mesh().unwrap();
        let mut positions: Vec<[f32; 3]> = body.nodes.iter().map(|node| node.position).collect();
        positions[3][0] = 0.25;
        body.set_positions(&positions).unwrap();
        let deformed_surface = body.deformed_surface_mesh().unwrap();
        let surface_index = deformed_surface
            .node_indices
            .iter()
            .position(|&node| node == 3)
            .unwrap();
        assert_eq!(deformed_surface.positions[surface_index], positions[3]);
        assert_ne!(deformed_surface.positions, rest_surface.positions);
        assert_ne!(deformed_surface.normals, rest_surface.normals);
    }
}
