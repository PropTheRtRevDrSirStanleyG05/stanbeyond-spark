//! Small incremental 3D convex hull over a point set.
//!
//! Used by the automatic convex decomposition
//! ([`TetrahedralBody::from_auto_convex_cells`](super::TetrahedralBody::from_auto_convex_cells)):
//! a piece is convex exactly when its convex hull encloses the same
//! volume as the piece itself. The hull is also the boundary of a convex
//! piece, so no separate hull triangulation is needed elsewhere.
//!
//! The algorithm is the textbook incremental hull: start from a
//! non-degenerate tetrahedron of extreme points, then insert the
//! remaining points one at a time, removing the faces visible from the
//! new point and stitching the horizon to it. It is O(n · f) and
//! intended for authoring-scale meshes (hundreds to low thousands of
//! points), not for million-vertex scans. Coincident points (within a
//! relative tolerance) are merged; coplanar / collinear / degenerate
//! inputs are rejected rather than hulled approximately.

use super::{cross, dot, length, sub, Vec3};

/// The convex hull of a point set: outward-oriented triangles over the
/// input point indices, plus the enclosed volume.
#[derive(Debug, Clone)]
pub struct ConvexHull {
    /// Triangle indices into the deduplicated point list returned by
    /// [`convex_hull`]. Public hull output for future callers (e.g.
    /// debug drawing); unused inside this crate today.
    #[allow(dead_code)]
    pub triangles: Vec<[usize; 3]>,
    /// Enclosed volume (always positive for a successful hull).
    pub volume: f64,
}

/// Compute the convex hull of `points`.
///
/// Returns the hull triangles (indices into a deduplicated copy of the
/// points) and the enclosed volume. `Ok` always carries a strictly
/// positive volume. Errors name the degenerate input instead of
/// returning a flat or partial hull.
pub fn convex_hull(points: &[[f32; 3]]) -> Result<(Vec<[f32; 3]>, ConvexHull), String> {
    let invalid = |message: &str| message.to_string();
    if points.len() < 4 {
        return Err(invalid("convex hull needs at least four points"));
    }
    if points.iter().flatten().any(|value| !value.is_finite()) {
        return Err(invalid("convex hull points must be finite"));
    }
    let mut bounds_min = [f64::INFINITY; 3];
    let mut bounds_max = [f64::NEG_INFINITY; 3];
    for point in points {
        for axis in 0..3 {
            let value = f64::from(point[axis]);
            bounds_min[axis] = bounds_min[axis].min(value);
            bounds_max[axis] = bounds_max[axis].max(value);
        }
    }
    let scale = length(sub(bounds_max, bounds_min));
    if !scale.is_finite() || scale <= 0.0 {
        return Err(invalid("convex hull points have no three-dimensional extent"));
    }
    let tolerance = scale * 1.0e-9;

    // Deduplicate coincident points, keeping the first index of each.
    let mut unique: Vec<[f32; 3]> = Vec::new();
    let mut remap: Vec<usize> = Vec::with_capacity(points.len());
    for point in points {
        let candidate = super::to_vec3(*point);
        let found = unique.iter().position(|other| {
            length(sub(candidate, super::to_vec3(*other))) <= tolerance
        });
        match found {
            Some(index) => remap.push(index),
            None => {
                remap.push(unique.len());
                unique.push(*point);
            }
        }
    }
    if unique.len() < 4 {
        return Err(invalid(
            "convex hull needs at least four distinct points",
        ));
    }
    let points64: Vec<Vec3> = unique.iter().copied().map(super::to_vec3).collect();

    // Seed tetrahedron: extreme points on the longest axis, then the
    // farthest point from that line, then the farthest from that plane.
    let (a, b) = extreme_pair(&points64);
    let c = farthest_from_line(&points64, a, b, tolerance)
        .ok_or_else(|| invalid("convex hull points are collinear"))?;
    let d = farthest_from_plane(&points64, a, b, c, tolerance)
        .ok_or_else(|| invalid("convex hull points are coplanar"))?;

    // Outward-oriented faces of the seed tetrahedron: each face's
    // opposite vertex must lie on the interior side of the face.
    let mut faces: Vec<[usize; 3]> = vec![[a, b, c], [a, d, b], [a, c, d], [b, d, c]];
    for (face, opposite) in [
        ([a, b, c], d),
        ([a, d, b], c),
        ([a, c, d], b),
        ([b, d, c], a),
    ] {
        let index = faces.iter().position(|candidate| *candidate == face).unwrap();
        let normal = cross(
            sub(points64[face[1]], points64[face[0]]),
            sub(points64[face[2]], points64[face[0]]),
        );
        if dot(normal, sub(points64[opposite], points64[face[0]])) > 0.0 {
            faces[index].swap(1, 2);
        }
    }

    let mut used = vec![false; points64.len()];
    for vertex in [a, b, c, d] {
        used[vertex] = true;
    }
    for (index, point) in points64.iter().enumerate() {
        if used[index] {
            continue;
        }
        used[index] = true;
        // Faces visible from the new point.
        let mut visible = vec![false; faces.len()];
        let mut any_visible = false;
        for (face_index, face) in faces.iter().enumerate() {
            let normal = cross(
                sub(points64[face[1]], points64[face[0]]),
                sub(points64[face[2]], points64[face[0]]),
            );
            let distance = dot(normal, sub(*point, points64[face[0]]));
            // Points on a face's plane (within tolerance) are not
            // outside it: they do not change the hull.
            if distance > tolerance * length(normal).max(1.0) {
                visible[face_index] = true;
                any_visible = true;
            }
        }
        if !any_visible {
            continue;
        }
        // Horizon edges: edges of visible faces that border an
        // invisible face. The edge is stored in the visible face's
        // direction; the new face keeps that direction ([from, to, p])
        // so its normal points outward, matching the visible face's
        // orientation.
        let mut horizon: Vec<(usize, usize)> = Vec::new();
        for (face_index, face) in faces.iter().enumerate() {
            if !visible[face_index] {
                continue;
            }
            for edge in [(face[0], face[1]), (face[1], face[2]), (face[2], face[0])] {
                let twin = (edge.1, edge.0);
                // An edge is on the horizon when no *other visible*
                // face uses it in the opposite direction.
                let shared_with_visible = faces.iter().enumerate().any(|(other, other_face)| {
                    other != face_index
                        && visible[other]
                        && [(other_face[0], other_face[1]), (other_face[1], other_face[2]), (other_face[2], other_face[0])].contains(&twin)
                });
                if !shared_with_visible {
                    horizon.push(edge);
                }
            }
        }
        let mut next_faces: Vec<[usize; 3]> = faces
            .iter()
            .zip(&visible)
            .filter_map(|(face, is_visible)| (!is_visible).then_some(*face))
            .collect();
        for (from, to) in horizon {
            next_faces.push([from, to, index]);
        }
        faces = next_faces;
    }

    // Volume from the origin fan (faces are outward-oriented).
    let mut volume = 0.0;
    for [a, b, c] in &faces {
        volume += dot(
            points64[*a],
            cross(points64[*b], points64[*c]),
        ) / 6.0;
    }
    if !volume.is_finite() || volume <= scale.powi(3) * 1.0e-12 {
        return Err(invalid("convex hull encloses negligible volume"));
    }
    Ok((
        unique,
        ConvexHull {
            triangles: faces,
            volume,
        },
    ))
}

fn extreme_pair(points: &[Vec3]) -> (usize, usize) {
    let mut best = (0, 1);
    let mut best_distance = -1.0f64;
    for axis in 0..3 {
        let mut min = (0usize, f64::INFINITY);
        let mut max = (0usize, f64::NEG_INFINITY);
        for (index, point) in points.iter().enumerate() {
            if point[axis] < min.1 {
                min = (index, point[axis]);
            }
            if point[axis] > max.1 {
                max = (index, point[axis]);
            }
        }
        let distance = max.1 - min.1;
        if distance > best_distance {
            best_distance = distance;
            best = (min.0, max.0);
        }
    }
    best
}

fn farthest_from_line(points: &[Vec3], a: usize, b: usize, tolerance: f64) -> Option<usize> {
    let direction = sub(points[b], points[a]);
    let dir_length = length(direction);
    if dir_length <= tolerance {
        return None;
    }
    let mut best: Option<(usize, f64)> = None;
    for (index, point) in points.iter().enumerate() {
        if index == a || index == b {
            continue;
        }
        let distance = length(cross(sub(*point, points[a]), direction)) / dir_length;
        if best.is_none_or(|(_, best_distance)| distance > best_distance) {
            best = Some((index, distance));
        }
    }
    best.filter(|(_, distance)| *distance > tolerance)
        .map(|(index, _)| index)
}

fn farthest_from_plane(
    points: &[Vec3],
    a: usize,
    b: usize,
    c: usize,
    tolerance: f64,
) -> Option<usize> {
    let normal = cross(sub(points[b], points[a]), sub(points[c], points[a]));
    let length = length(normal);
    if length <= tolerance {
        return None;
    }
    let mut best: Option<(usize, f64)> = None;
    for (index, point) in points.iter().enumerate() {
        if index == a || index == b || index == c {
            continue;
        }
        let distance = dot(normal, sub(*point, points[a])).abs() / length;
        if best.is_none_or(|(_, best_distance)| distance > best_distance) {
            best = Some((index, distance));
        }
    }
    best.filter(|(_, distance)| *distance > tolerance)
        .map(|(index, _)| index)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cube_points() -> Vec<[f32; 3]> {
        let mut points = Vec::new();
        for x in [0.0, 1.0] {
            for y in [0.0, 1.0] {
                for z in [0.0, 1.0] {
                    points.push([x, y, z]);
                }
            }
        }
        points
    }

    #[test]
    fn hull_of_a_cube_is_twelve_triangles_with_unit_volume() {
        let (_unique, hull) = convex_hull(&cube_points()).unwrap();
        assert_eq!(hull.triangles.len(), 12);
        assert!((hull.volume - 1.0).abs() < 1e-6, "volume {}", hull.volume);
    }

    #[test]
    fn hull_ignores_interior_points_and_merges_coincident_ones() {
        let mut points = cube_points();
        points.push([0.5, 0.5, 0.5]);
        points.push([0.0, 0.0, 0.0]);
        points.push([1.0, 1.0, 1.0]);
        let (unique, hull) = convex_hull(&points).unwrap();
        // 8 corners + 1 interior point (distinct, but it does not
        // change the hull).
        assert_eq!(unique.len(), 9);
        assert_eq!(hull.triangles.len(), 12);
        assert!((hull.volume - 1.0).abs() < 1e-6);
    }

    #[test]
    fn hull_of_a_tetrahedron_is_four_triangles() {
        let points = vec![
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
        ];
        let (_unique, hull) = convex_hull(&points).unwrap();
        assert_eq!(hull.triangles.len(), 4);
        assert!((hull.volume - 1.0 / 6.0).abs() < 1e-6);
    }

    #[test]
    fn hull_rejects_collinear_coplanar_and_tiny_inputs() {
        assert!(convex_hull(&[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [2.0, 0.0, 0.0], [3.0, 0.0, 0.0]])
            .is_err());
        assert!(convex_hull(&[
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [1.0, 1.0, 0.0]
        ])
        .is_err());
        assert!(convex_hull(&[[0.0, 0.0, 0.0]; 4]).is_err());
        assert!(convex_hull(&[[0.0, 0.0, 0.0]; 3]).is_err());
    }

    #[test]
    fn hull_volume_matches_a_stretched_box() {
        let mut points = Vec::new();
        for x in [0.0, 2.0] {
            for y in [0.0, 3.0] {
                for z in [0.0, 4.0] {
                    points.push([x, y, z]);
                }
            }
        }
        let (_unique, hull) = convex_hull(&points).unwrap();
        assert!((hull.volume - 24.0).abs() < 1e-5, "volume {}", hull.volume);
    }
}
