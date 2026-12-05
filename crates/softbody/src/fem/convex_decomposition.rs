//! Exact tetrahedralization of non-star-shaped PLCs from explicit convex cells.
//!
//! This deliberately does not attempt general automatic PLC meshing. Each
//! supplied cell must be convex, closed, genus zero, and triangulated with
//! matching shared facets; the combined tetrahedral boundary must exactly
//! equal the requested exterior shell.

use super::{
    cross, determinant, dot, edge_matrix, length, scale, sub, to_vec3,
    validate_triangle_intersections, NeoHookeanMaterial, SoftBodyError, TetrahedralBody, Vec3,
};
use std::collections::{HashMap, HashSet};

struct ConvexCellGeometry {
    points: Vec<Vec3>,
    faces: Vec<[usize; 3]>,
}

impl TetrahedralBody {
    /// Tetrahedralize a closed, genus-zero volume described as a conforming
    /// union of explicitly supplied convex cells.
    ///
    /// `positions` is a shared vertex pool for both the outer boundary and
    /// every cell boundary, including vertices on internal interfaces.
    /// `boundary_triangles` is the exact exterior shell. Each entry in
    /// `convex_cells` is the closed triangular boundary of one convex cell;
    /// adjacent cells must use the same vertex indices and matching interface
    /// triangulation. The constructor fans each cell to its own interior point,
    /// then rejects overlapping cells, mismatched exterior facets, invalid
    /// topology, and volume discrepancies. This supports non-star-shaped
    /// domains such as C-shaped unions of convex cells without approximating
    /// their input boundary. It is not a general constrained tetrahedralizer:
    /// arbitrary PLCs still require a separately licensed meshing backend or
    /// a caller-provided convex decomposition.
    pub fn from_convex_cells(
        positions: Vec<[f32; 3]>,
        boundary_triangles: Vec<[usize; 3]>,
        convex_cells: Vec<Vec<[usize; 3]>>,
        material: NeoHookeanMaterial,
    ) -> Result<Self, SoftBodyError> {
        let invalid = |message: &str| {
            SoftBodyError::Invalid(format!("convex-cell FEM decomposition {message}"))
        };
        material.validate()?;
        if positions.len() < 4 || boundary_triangles.len() < 4 || convex_cells.is_empty() {
            return Err(invalid(
                "needs at least four positions, four exterior triangles, and one cell",
            ));
        }
        if positions
            .iter()
            .flatten()
            .any(|component| !component.is_finite())
        {
            return Err(invalid("positions must be finite"));
        }

        let points: Vec<Vec3> = positions.iter().copied().map(to_vec3).collect();
        let (scale, bounds_min) = bounds(&points);
        if !scale.is_finite() || scale <= 0.0 {
            return Err(invalid("has no finite three-dimensional extent"));
        }
        let position_tolerance = scale * 1.0e-8;
        reject_coincident_vertices(&points, bounds_min, position_tolerance).map_err(invalid)?;
        let boundary_volume =
            validate_closed_shell(&points, &boundary_triangles, scale, "exterior boundary")?;

        let mut rest_positions = positions;
        let mut tetrahedra = Vec::new();
        let mut cells = Vec::with_capacity(convex_cells.len());
        for (cell_index, cell_faces) in convex_cells.iter().enumerate() {
            if cell_faces.len() < 4 {
                return Err(invalid("contains a cell with fewer than four facets"));
            }
            let mut global_vertex_ids = Vec::new();
            let mut global_to_local = HashMap::new();
            for triangle in cell_faces {
                for &global_index in triangle {
                    if global_index >= points.len() {
                        return Err(invalid("cell facet index is out of range"));
                    }
                    if !global_to_local.contains_key(&global_index) {
                        let local_index = global_vertex_ids.len();
                        global_vertex_ids.push(global_index);
                        global_to_local.insert(global_index, local_index);
                    }
                }
            }
            if global_vertex_ids.len() < 4 {
                return Err(invalid("contains a cell with fewer than four vertices"));
            }
            let local_points: Vec<Vec3> = global_vertex_ids
                .iter()
                .map(|&index| points[index])
                .collect();
            let local_positions: Vec<[f32; 3]> = global_vertex_ids
                .iter()
                .map(|&index| rest_positions[index])
                .collect();
            let local_faces: Vec<[usize; 3]> = cell_faces
                .iter()
                .map(|triangle| {
                    [
                        global_to_local[&triangle[0]],
                        global_to_local[&triangle[1]],
                        global_to_local[&triangle[2]],
                    ]
                })
                .collect();
            let (cell_scale, _) = bounds(&local_points);
            validate_closed_shell(
                &local_points,
                &local_faces,
                cell_scale,
                "convex cell boundary",
            )?;

            let cell_body =
                Self::from_convex_surface(local_positions, local_faces.clone(), material).map_err(
                    |error| {
                        invalid(&format!(
                            "cell {cell_index} is not a valid convex volume: {error}"
                        ))
                    },
                )?;
            let local_center = global_vertex_ids.len();
            let global_center = rest_positions.len();
            rest_positions.push(cell_body.rest_positions[local_center]);
            for tetrahedron in &cell_body.tetrahedra {
                let mapped = tetrahedron.map(|local_index| {
                    if local_index == local_center {
                        global_center
                    } else {
                        global_vertex_ids[local_index]
                    }
                });
                tetrahedra.push(mapped);
            }
            cells.push(ConvexCellGeometry {
                points: local_points,
                faces: local_faces,
            });
        }

        let overlap_tolerance = scale * (64.0 * f64::EPSILON);
        for first in 0..cells.len() {
            for second in first + 1..cells.len() {
                if convex_cells_overlap(&cells[first], &cells[second], overlap_tolerance) {
                    return Err(invalid("contains convex cells with overlapping interiors"));
                }
            }
        }

        let body = Self::new(rest_positions, tetrahedra, material)?;
        let extracted = body.deformed_surface_mesh()?;
        let actual_boundary = extracted_boundary_faces(&extracted);
        let expected_boundary: HashSet<[usize; 3]> = boundary_triangles
            .iter()
            .copied()
            .map(sorted_face)
            .collect();
        if actual_boundary.len() != boundary_triangles.len() || actual_boundary != expected_boundary
        {
            return Err(invalid(
                "does not reproduce the supplied exterior facets exactly; cell interfaces must be conforming",
            ));
        }

        let tetrahedral_volume: f64 = body
            .tetrahedra
            .iter()
            .map(|tetrahedron| determinant(edge_matrix(&body.rest_positions, tetrahedron)) / 6.0)
            .sum();
        let volume_tolerance = (scale * scale * scale * 1.0e-6).max(boundary_volume.abs() * 1.0e-6);
        if !tetrahedral_volume.is_finite()
            || (tetrahedral_volume - boundary_volume.abs()).abs() > volume_tolerance
        {
            return Err(invalid(
                "cell volumes do not exactly cover the supplied exterior volume",
            ));
        }
        Ok(body)
    }
}

fn bounds(points: &[Vec3]) -> (f64, Vec3) {
    let mut minimum = [f64::INFINITY; 3];
    let mut maximum = [f64::NEG_INFINITY; 3];
    for point in points {
        for axis in 0..3 {
            minimum[axis] = minimum[axis].min(point[axis]);
            maximum[axis] = maximum[axis].max(point[axis]);
        }
    }
    (length(sub(maximum, minimum)), minimum)
}

fn reject_coincident_vertices(
    points: &[Vec3],
    bounds_min: Vec3,
    tolerance: f64,
) -> Result<(), &'static str> {
    let mut cells = HashMap::<(i64, i64, i64), Vec<usize>>::new();
    for (index, point) in points.iter().enumerate() {
        let cell = (
            ((point[0] - bounds_min[0]) / tolerance).floor() as i64,
            ((point[1] - bounds_min[1]) / tolerance).floor() as i64,
            ((point[2] - bounds_min[2]) / tolerance).floor() as i64,
        );
        for dx in -1i64..=1 {
            for dy in -1i64..=1 {
                for dz in -1i64..=1 {
                    if let Some(candidates) = cells.get(&(cell.0 + dx, cell.1 + dy, cell.2 + dz)) {
                        if candidates
                            .iter()
                            .any(|&other| length(sub(*point, points[other])) <= tolerance)
                        {
                            return Err("contains coincident or near-coincident vertex indices");
                        }
                    }
                }
            }
        }
        cells.entry(cell).or_default().push(index);
    }
    Ok(())
}

pub(super) fn validate_closed_shell(
    points: &[Vec3],
    triangles: &[[usize; 3]],
    scale: f64,
    label: &str,
) -> Result<f64, SoftBodyError> {
    let invalid =
        |message: &str| SoftBodyError::Invalid(format!("convex-cell FEM {label} {message}"));
    if points.len() < 4 || triangles.len() < 4 {
        return Err(invalid("needs at least four vertices and four facets"));
    }
    let area_tolerance = scale * scale * 1.0e-12;
    let mut edge_winding = HashMap::<(usize, usize), (usize, i32)>::new();
    let mut unique_faces = HashSet::new();
    let mut used = vec![false; points.len()];
    for triangle in triangles {
        let [a, b, c] = *triangle;
        if a >= points.len() || b >= points.len() || c >= points.len() {
            return Err(invalid("facet index is out of range"));
        }
        if a == b || b == c || c == a {
            return Err(invalid("facet must use three distinct vertices"));
        }
        let mut face_key = [a, b, c];
        face_key.sort_unstable();
        if !unique_faces.insert(face_key) {
            return Err(invalid("contains a duplicate facet"));
        }
        let normal = cross(sub(points[b], points[a]), sub(points[c], points[a]));
        if length(normal) <= area_tolerance {
            return Err(invalid("contains a degenerate facet"));
        }
        used[a] = true;
        used[b] = true;
        used[c] = true;
        for (from, to) in [(a, b), (b, c), (c, a)] {
            let entry = edge_winding
                .entry((from.min(to), from.max(to)))
                .or_default();
            entry.0 += 1;
            entry.1 += if from < to { 1 } else { -1 };
        }
    }
    if edge_winding
        .values()
        .any(|(count, winding)| *count != 2 || *winding != 0)
    {
        return Err(invalid("must be a closed, consistently wound two-manifold"));
    }

    let mut face_adjacency = vec![Vec::new(); triangles.len()];
    let mut edge_faces = HashMap::<(usize, usize), Vec<usize>>::new();
    for (face_index, triangle) in triangles.iter().enumerate() {
        for (from, to) in [
            (triangle[0], triangle[1]),
            (triangle[1], triangle[2]),
            (triangle[2], triangle[0]),
        ] {
            edge_faces
                .entry((from.min(to), from.max(to)))
                .or_default()
                .push(face_index);
        }
    }
    for incident in edge_faces.values() {
        face_adjacency[incident[0]].push(incident[1]);
        face_adjacency[incident[1]].push(incident[0]);
    }
    let mut reached_faces = HashSet::new();
    let mut pending_faces = vec![0usize];
    while let Some(face) = pending_faces.pop() {
        if reached_faces.insert(face) {
            pending_faces.extend(face_adjacency[face].iter().copied());
        }
    }
    if reached_faces.len() != triangles.len() {
        return Err(invalid("must have one connected boundary component"));
    }

    let mut links: Vec<HashMap<usize, HashSet<usize>>> =
        (0..points.len()).map(|_| HashMap::new()).collect();
    for [a, b, c] in triangles {
        for (vertex, first, second) in [(*a, *b, *c), (*b, *c, *a), (*c, *a, *b)] {
            links[vertex].entry(first).or_default().insert(second);
            links[vertex].entry(second).or_default().insert(first);
        }
    }
    for (vertex, link) in links.iter().enumerate() {
        if !used[vertex] {
            continue;
        }
        let start = *link
            .keys()
            .next()
            .ok_or_else(|| invalid("has a vertex with no incident link"))?;
        if link.values().any(|adjacent| adjacent.len() != 2) {
            return Err(invalid("has a non-manifold vertex link"));
        }
        let mut reached = HashSet::new();
        let mut pending = vec![start];
        while let Some(current) = pending.pop() {
            if reached.insert(current) {
                pending.extend(link[&current].iter().copied());
            }
        }
        if reached.len() != link.len() {
            return Err(invalid("has a disconnected vertex link"));
        }
    }
    let used_vertex_count = used.iter().filter(|&&value| value).count();
    if used_vertex_count as isize - edge_winding.len() as isize + triangles.len() as isize != 2 {
        return Err(invalid(
            "must have genus-zero topology (Euler characteristic 2)",
        ));
    }

    let position_tolerance = scale * 1.0e-8;
    validate_triangle_intersections(points, triangles, position_tolerance).map_err(invalid)?;

    let used_points: Vec<Vec3> = points
        .iter()
        .zip(&used)
        .filter_map(|(&point, &is_used)| is_used.then_some(point))
        .collect();
    let origin = used_points
        .iter()
        .fold([0.0; 3], |sum, point| add_vec(sum, *point))
        .map(|component| component / used_points.len() as f64);
    let mut signed_volume = 0.0;
    for [a, b, c] in triangles {
        let a = sub(points[*a], origin);
        let b = sub(points[*b], origin);
        let c = sub(points[*c], origin);
        signed_volume += dot(a, cross(b, c)) / 6.0;
    }
    if !signed_volume.is_finite() || signed_volume.abs() <= scale.powi(3) * 1.0e-10 {
        return Err(invalid("encloses negligible or non-finite volume"));
    }
    Ok(signed_volume)
}

fn add_vec(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn convex_cells_overlap(
    first: &ConvexCellGeometry,
    second: &ConvexCellGeometry,
    tolerance: f64,
) -> bool {
    let mut first_edges = HashSet::new();
    let mut second_edges = HashSet::new();
    let mut axes = Vec::new();
    for triangle in &first.faces {
        let [a, b, c] = *triangle;
        axes.push(cross(
            sub(first.points[b], first.points[a]),
            sub(first.points[c], first.points[a]),
        ));
        for (from, to) in [(a, b), (b, c), (c, a)] {
            first_edges.insert((from.min(to), from.max(to)));
        }
    }
    for triangle in &second.faces {
        let [a, b, c] = *triangle;
        axes.push(cross(
            sub(second.points[b], second.points[a]),
            sub(second.points[c], second.points[a]),
        ));
        for (from, to) in [(a, b), (b, c), (c, a)] {
            second_edges.insert((from.min(to), from.max(to)));
        }
    }
    for &(a0, a1) in &first_edges {
        let first_edge = sub(first.points[a1], first.points[a0]);
        for &(b0, b1) in &second_edges {
            let second_edge = sub(second.points[b1], second.points[b0]);
            axes.push(cross(first_edge, second_edge));
        }
    }

    for axis in axes {
        let magnitude = length(axis);
        if !magnitude.is_finite() || magnitude <= f64::MIN_POSITIVE {
            continue;
        }
        let axis = scale(axis, magnitude.recip());
        let (first_min, first_max) = project_points(&first.points, axis);
        let (second_min, second_max) = project_points(&second.points, axis);
        let overlap = first_max.min(second_max) - first_min.max(second_min);
        if overlap <= tolerance {
            return false;
        }
    }
    true
}

fn project_points(points: &[Vec3], axis: Vec3) -> (f64, f64) {
    points
        .iter()
        .map(|&point| dot(point, axis))
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(min, max), value| {
            (min.min(value), max.max(value))
        })
}

fn sorted_face(mut face: [usize; 3]) -> [usize; 3] {
    face.sort_unstable();
    face
}

fn extracted_boundary_faces(mesh: &super::DeformedSurfaceMesh) -> HashSet<[usize; 3]> {
    mesh.indices
        .chunks_exact(3)
        .map(|triangle| {
            sorted_face([
                mesh.node_indices[triangle[0] as usize],
                mesh.node_indices[triangle[1] as usize],
                mesh.node_indices[triangle[2] as usize],
            ])
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    type GridPoint = (i32, i32, i32);

    fn c_prism() -> (Vec<[f32; 3]>, Vec<[usize; 3]>, Vec<Vec<[usize; 3]>>) {
        let xy = [
            (0, 0),
            (1, 0),
            (3, 0),
            (3, 1),
            (1, 1),
            (0, 1),
            (0, 2),
            (1, 2),
            (3, 2),
            (3, 3),
            (1, 3),
            (0, 3),
        ];
        let mut ids = HashMap::<GridPoint, usize>::new();
        let mut positions = Vec::new();
        for z in 0..=1 {
            for &(x, y) in &xy {
                let index = positions.len();
                positions.push([x as f32, y as f32, z as f32]);
                ids.insert((x, y, z), index);
            }
        }
        let cells = vec![
            box_cell(&ids, (0, 0, 0), (1, 1, 1)),
            box_cell(&ids, (0, 1, 0), (1, 2, 1)),
            box_cell(&ids, (0, 2, 0), (1, 3, 1)),
            box_cell(&ids, (1, 0, 0), (3, 1, 1)),
            box_cell(&ids, (1, 2, 0), (3, 3, 1)),
        ];
        let mut face_counts = HashMap::<[usize; 3], ([usize; 3], usize)>::new();
        for cell in &cells {
            for &triangle in cell {
                let key = sorted_face(triangle);
                let entry = face_counts.entry(key).or_insert((triangle, 0));
                entry.1 += 1;
            }
        }
        let boundary = face_counts
            .into_values()
            .filter_map(|(triangle, count)| (count == 1).then_some(triangle))
            .collect();
        (positions, boundary, cells)
    }

    fn box_cell(
        ids: &HashMap<GridPoint, usize>,
        min: (i32, i32, i32),
        max: (i32, i32, i32),
    ) -> Vec<[usize; 3]> {
        let (x0, y0, z0) = min;
        let (x1, y1, z1) = max;
        let quads = [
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
        for quad in quads {
            let vertices = quad.map(|point| ids[&point]);
            let first_diagonal = {
                let mut pair = [vertices[0], vertices[2]];
                pair.sort_unstable();
                pair
            };
            let second_diagonal = {
                let mut pair = [vertices[1], vertices[3]];
                pair.sort_unstable();
                pair
            };
            let mut pair = if first_diagonal <= second_diagonal {
                [
                    [vertices[0], vertices[1], vertices[2]],
                    [vertices[0], vertices[2], vertices[3]],
                ]
            } else {
                [
                    [vertices[0], vertices[1], vertices[3]],
                    [vertices[1], vertices[2], vertices[3]],
                ]
            };
            let p = quad.map(|point| [point.0 as f64, point.1 as f64, point.2 as f64]);
            let face_center = scale(
                p.iter()
                    .copied()
                    .fold([0.0; 3], |sum, point| add_vec(sum, point)),
                0.25,
            );
            for triangle in &mut pair {
                let lookup = |index: usize| {
                    let local = vertices
                        .iter()
                        .position(|&candidate| candidate == index)
                        .unwrap();
                    p[local]
                };
                let normal = cross(
                    sub(lookup(triangle[1]), lookup(triangle[0])),
                    sub(lookup(triangle[2]), lookup(triangle[0])),
                );
                if dot(normal, sub(center, face_center)) > 0.0 {
                    triangle.swap(1, 2);
                }
            }
            triangles.extend(pair);
        }
        triangles
    }

    #[test]
    fn convex_cell_fan_tetrahedralizes_a_non_star_shaped_c_prism_exactly() {
        let material = NeoHookeanMaterial::new(1_000.0, 0.3, 1_000.0).unwrap();
        let (positions, boundary, cells) = c_prism();
        let star_error = TetrahedralBody::from_star_shaped_surface(
            positions.clone(),
            boundary.clone(),
            [0.5, 0.5, 0.5],
            material,
        )
        .expect_err("the C-shaped prism has no single visibility-kernel witness");
        assert!(star_error.to_string().contains("visibility kernel"));
        let body = TetrahedralBody::from_convex_cells(
            positions.clone(),
            boundary.clone(),
            cells,
            material,
        )
        .expect("the non-star-shaped C volume is exactly covered by conforming convex cells");
        body.validate().unwrap();
        assert_eq!(body.tetrahedra.len(), 60);
        let total_volume: f64 = body
            .tetrahedra
            .iter()
            .map(|tetrahedron| determinant(edge_matrix(&body.rest_positions, tetrahedron)) / 6.0)
            .sum();
        assert!((total_volume - 7.0).abs() < 1.0e-6);

        let actual = extracted_boundary_faces(&body.deformed_surface_mesh().unwrap());
        let expected: HashSet<_> = boundary.into_iter().map(sorted_face).collect();
        assert_eq!(
            actual, expected,
            "all supplied exterior facets remain constrained"
        );
        assert_eq!(body.rest_positions.len(), positions.len() + 5);
    }

    #[test]
    fn convex_cell_mesher_rejects_overlaps_open_shells_and_nonconforming_interfaces() {
        let material = NeoHookeanMaterial::new(1_000.0, 0.3, 1_000.0).unwrap();
        let (positions, boundary, cells) = c_prism();
        let overlapping = vec![cells[0].clone(), cells[0].clone()];
        let error = TetrahedralBody::from_convex_cells(
            positions.clone(),
            boundary.clone(),
            overlapping,
            material,
        )
        .expect_err("overlapping convex cells are unsafe");
        assert!(error.to_string().contains("overlapping interiors"));

        let vertex = |position| {
            positions
                .iter()
                .position(|candidate| *candidate == position)
                .unwrap()
        };
        let a = vertex([1.0, 0.0, 0.0]);
        let b = vertex([1.0, 1.0, 0.0]);
        let c = vertex([1.0, 1.0, 1.0]);
        let d = vertex([1.0, 0.0, 1.0]);
        let shared = [a, b, c, d];
        let mut nonconforming = cells.clone();
        nonconforming[0].retain(|face| !face.iter().all(|index| shared.contains(index)));
        nonconforming[0].extend([[a, b, d], [b, c, d]]);
        let error = TetrahedralBody::from_convex_cells(
            positions.clone(),
            boundary.clone(),
            nonconforming,
            material,
        )
        .expect_err(
            "a split interface with a different diagonal must not leave internal faces exposed",
        );
        assert!(error
            .to_string()
            .contains("does not reproduce the supplied exterior"));

        let mut incomplete = boundary;
        incomplete.pop();
        let error = TetrahedralBody::from_convex_cells(positions, incomplete, cells, material)
            .expect_err("an open exterior shell cannot define a volume");
        assert!(error.to_string().contains("closed"));
    }
}
