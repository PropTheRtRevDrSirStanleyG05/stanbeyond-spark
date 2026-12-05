//! Automatic convex decomposition by recursive plane bisection (S9b).
//!
//! [`TetrahedralBody::from_auto_convex_cells`](super::TetrahedralBody::from_auto_convex_cells)
//! fills the gap between the exact constructors and the external
//! fTetWild adapter: given only a closed triangle surface, it produces
//! a conforming convex-cell decomposition and feeds it to
//! [`TetrahedralBody::from_convex_cells`](super::TetrahedralBody::from_convex_cells).
//!
//! Method, in order:
//!
//! 1. **Star-shaped fast path.** If the vertex centroid lies in the
//!    visibility kernel, the surface is one fan
//!    (`from_star_shaped_surface`) — exact, no split.
//! 2. **Recursive bisection.** Otherwise the volume is cut by
//!    axis-aligned planes through the piece centroid (longest bbox axis
//!    first, then quartile offsets). Triangles straddling a plane are
//!    clipped; the cut is capped by triangulating the intersection
//!    loops in the plane, with the *same* cap triangles (opposite
//!    winding) on both sides, so the two pieces share a conforming
//!    interface. A piece is convex — and recursion stops — when its
//!    convex hull encloses the same volume as the piece itself. The
//!    search ranks candidate planes by how much non-convexity they
//!    remove (the sum of the children's convex-hull volume gaps) and
//!    backtracks to the next-ranked plane when a child fails, within a
//!    2048-attempt budget, so a failure is fast and honest rather than
//!    an exponential search. Candidate planes are balanced fractions
//!    of the piece's extent plus every distinct vertex coordinate on
//!    the axis — the latter is what resolves a notch, whose reflex
//!    edge sits exactly on a vertex coordinate.
//! 3. The refined exterior (original triangles, split where a plane cut
//!    them) plus the cells go to `from_convex_cells`, which re-validates
//!    everything: closed shells, convexity, non-overlap, exact exterior
//!    facets, and total volume.
//!
//! # Honest limits
//!
//! * Only genus-zero closed 2-manifolds (the same input contract as
//!   the other constructors). Handles, cavities, and open shells are
//!   rejected.
//! * A cut whose intersection loops are nested (one loop inside
//!   another in the cut plane) is rejected: capping nested loops needs
//!   holes-aware triangulation, which is not implemented.
//! * A cut through existing vertices, or a plane that produces a
//!   degenerate (zero-volume) side, is rejected and the next plane is
//!   tried. If no plane splits a piece within 6 bisection levels, the
//!   whole call fails with a clear error instead of returning an
//!   approximate mesh.
//! * Arbitrary PLCs are still not guaranteed: this handles the common
//!   case (C/L shapes, boxes with dents, unions of convex parts).
//!   For anything it rejects, the fTetWild adapter remains the path.

use super::convex_decomposition::validate_closed_shell;
use super::hull::convex_hull;
use super::{cross, dot, length, sub, to_vec3, NeoHookeanMaterial, SoftBodyError, TetrahedralBody, Vec3};
use std::collections::{HashMap, HashSet};

/// Maximum bisection depth (up to 256 cells).
const MAX_DEPTH: usize = 8;

impl TetrahedralBody {
    /// Tetrahedralize a closed triangle surface automatically.
    ///
    /// Tries, in order: the star-shaped fan (centroid witness), then
    /// recursive plane bisection into convex cells. The result is an
    /// exact tetrahedralization of the input volume: the exterior is
    /// preserved geometrically (split only where a cut plane crossed
    /// it), every cell is convex, and the total volume matches the
    /// input. See the module docs for the limits; anything outside them
    /// is an error, never an approximation.
    pub fn from_auto_convex_cells(
        positions: Vec<[f32; 3]>,
        boundary_triangles: Vec<[usize; 3]>,
        material: NeoHookeanMaterial,
    ) -> Result<Self, SoftBodyError> {
        let invalid = |message: &str| {
            SoftBodyError::Invalid(format!("automatic convex decomposition {message}"))
        };
        material.validate()?;
        if positions.len() < 4 || boundary_triangles.len() < 4 {
            return Err(invalid(
                "needs at least four positions and four boundary triangles",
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
        let scale = {
            let mut bounds_min = [f64::INFINITY; 3];
            let mut bounds_max = [f64::NEG_INFINITY; 3];
            for point in &points {
                for axis in 0..3 {
                    bounds_min[axis] = bounds_min[axis].min(point[axis]);
                    bounds_max[axis] = bounds_max[axis].max(point[axis]);
                }
            }
            length(sub(bounds_max, bounds_min))
        };
        if !scale.is_finite() || scale <= 0.0 {
            return Err(invalid("has no finite three-dimensional extent"));
        }
        // Rejects open / non-manifold / self-intersecting / non-genus-zero
        // shells before any decomposition work, and yields the volume.
        let boundary_volume =
            validate_closed_shell(&points, &boundary_triangles, scale, "exterior boundary")?;

        // Fast path: star-shaped with respect to the vertex centroid.
        let mut centroid = [0.0; 3];
        for point in &points {
            for axis in 0..3 {
                centroid[axis] += point[axis] / points.len() as f64;
            }
        }
        if let Ok(body) = Self::from_star_shaped_surface(
            positions.clone(),
            boundary_triangles.clone(),
            [
                centroid[0] as f32,
                centroid[1] as f32,
                centroid[2] as f32,
            ],
            material,
        ) {
            return Ok(body);
        }

        let mut pool = positions;
        let mut pool64 = points;
        let mut attempts = 0;
        let cells = decompose(&mut pool, &mut pool64, &boundary_triangles, 0, scale, &mut attempts)
            .map_err(|message| invalid(&message))?;
        if cells.is_empty() {
            return Err(invalid("decomposition produced no cells"));
        }
        // Refined exterior: every triangle occurring exactly once across
        // the cells. Cap triangles occur twice (shared interface) and
        // drop out; split boundary triangles occur once each.
        let mut occurrences: HashMap<[usize; 3], usize> = HashMap::new();
        let mut refined: HashMap<[usize; 3], [usize; 3]> = HashMap::new();
        for cell in &cells {
            for triangle in cell {
                let mut key = *triangle;
                key.sort_unstable();
                *occurrences.entry(key).or_default() += 1;
                refined.entry(key).or_insert(*triangle);
            }
        }
        let refined_boundary: Vec<[usize; 3]> = occurrences
            .iter()
            .filter_map(|(key, count)| (*count == 1).then(|| refined[key]))
            .collect();
        let _ = boundary_volume;
        // Prune the pool to vertices actually used by the refined
        // boundary or a cell. Ranked backtracking tries many splits and
        // discards most; their cut vertices would otherwise reach
        // `from_convex_cells` as zero-mass nodes.
        let mut used = vec![false; pool.len()];
        for triangle in refined_boundary.iter().chain(cells.iter().flatten()) {
            for &index in triangle {
                used[index] = true;
            }
        }
        let mut remap = vec![usize::MAX; pool.len()];
        let mut pruned: Vec<[f32; 3]> = Vec::new();
        for (index, position) in pool.into_iter().enumerate() {
            if used[index] {
                remap[index] = pruned.len();
                pruned.push(position);
            }
        }
        let remap_tri = |triangle: [usize; 3]| -> [usize; 3] {
            [
                remap[triangle[0]],
                remap[triangle[1]],
                remap[triangle[2]],
            ]
        };
        let refined_boundary: Vec<[usize; 3]> =
            refined_boundary.into_iter().map(remap_tri).collect();
        let cells: Vec<Vec<[usize; 3]>> = cells
            .into_iter()
            .map(|cell| cell.into_iter().map(remap_tri).collect())
            .collect();
        Self::from_convex_cells(pruned, refined_boundary, cells, material)
            .map_err(|error| invalid(&format!("decomposed cells were rejected: {error}")))
    }
}

/// Recursively bisect `triangles` (indices into the shared `pool`) into
/// convex cells. Returns each cell's closed boundary.
///
/// Candidate planes are ranked by how much non-convexity they remove
/// (the sum of the children's convex-hull volume gaps) and tried in
/// that order, backtracking to the next-ranked plane when a child
/// fails to decompose. The attempt budget bounds the total search, so
/// a failure is fast and honest rather than an exponential search.
fn decompose(
    pool: &mut Vec<[f32; 3]>,
    pool64: &mut Vec<Vec3>,
    triangles: &[[usize; 3]],
    depth: usize,
    scale: f64,
    attempts: &mut usize,
) -> Result<Vec<Vec<[usize; 3]>>, String> {
    let piece_volume = signed_volume(pool64, triangles).abs();
    if piece_volume <= scale.powi(3) * 1.0e-12 {
        return Err("piece encloses negligible volume".to_string());
    }
    if is_convex_piece(pool, triangles, piece_volume, scale)? {
        return Ok(vec![triangles.to_vec()]);
    }
    if depth >= MAX_DEPTH {
        let (bounds_min, bounds_max) = piece_bounds(pool64, triangles);
        // Diagnostic: how non-convex is the piece that ran out of levels?
        let mut used: Vec<usize> = triangles.iter().flatten().copied().collect();
        used.sort_unstable();
        used.dedup();
        let positions: Vec<[f32; 3]> = used.iter().map(|&index| pool[index]).collect();
        let hull_gap = convex_hull(&positions)
            .map(|(_unique, hull)| hull.volume - piece_volume)
            .unwrap_or(f64::NAN);
        return Err(format!(
            "piece is still non-convex after {MAX_DEPTH} bisection levels ({} triangles, extents {:?}, hull gap {hull_gap:.6})",
            triangles.len(),
            [
                bounds_max[0] - bounds_min[0],
                bounds_max[1] - bounds_min[1],
                bounds_max[2] - bounds_min[2],
            ]
        ));
    }
    let (bounds_min, bounds_max) = piece_bounds(pool64, triangles);
    let mut axes: Vec<(usize, f64)> = (0..3)
        .map(|axis| (axis, bounds_max[axis] - bounds_min[axis]))
        .collect();
    axes.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());
    // Ranked candidates: (score, a_tris, b_tris). Score is the total
    // hull gap of the two children — 0 when both are convex.
    let mut ranked: Vec<(f64, Vec<[usize; 3]>, Vec<[usize; 3]>)> = Vec::new();
    let mut last_error = String::new();
    for (axis, extent) in axes {
        if extent <= scale * 1.0e-9 {
            continue;
        }
        let center = (bounds_min[axis] + bounds_max[axis]) * 0.5;
        // Candidate planes: balanced fractions first, then every
        // distinct vertex coordinate strictly inside the piece on this
        // axis. The second set is what resolves a notch: its reflex
        // edge sits exactly on a vertex coordinate, which no fraction
        // offset need hit.
        let mut offsets = vec![
            center,
            center - extent * 0.25,
            center + extent * 0.25,
            center - extent * 0.125,
            center + extent * 0.125,
            center - extent * 0.375,
            center + extent * 0.375,
        ];
        let mut coords: Vec<f64> = triangles
            .iter()
            .flatten()
            .map(|&index| pool64[index][axis])
            .collect();
        coords.sort_by(|a, b| a.partial_cmp(b).unwrap());
        coords.dedup_by(|b, a| (*b - *a).abs() <= scale * 1.0e-9);
        for coord in coords {
            if coord > bounds_min[axis] + scale * 1.0e-9
                && coord < bounds_max[axis] - scale * 1.0e-9
                && !offsets
                    .iter()
                    .any(|offset| (*offset - coord).abs() <= scale * 1.0e-9)
            {
                offsets.push(coord);
            }
        }
        for offset in offsets {
            *attempts += 1;
            if *attempts > 2048 {
                return Err("split attempt budget exceeded".to_string());
            }
            match split_piece(pool, pool64, triangles, axis, offset, scale) {
                Ok((a_tris, b_tris)) => {
                    let a_volume = signed_volume(pool64, &a_tris).abs();
                    let b_volume = signed_volume(pool64, &b_tris).abs();
                    if a_tris.len() < 4
                        || b_tris.len() < 4
                        || a_volume <= scale.powi(3) * 1.0e-12
                        || b_volume <= scale.powi(3) * 1.0e-12
                    {
                        last_error = "split produced a degenerate side".to_string();
                        continue;
                    }
                    let score = match (
                        convexity_gap(pool, &a_tris, a_volume),
                        convexity_gap(pool, &b_tris, b_volume),
                    ) {
                        (Ok(gap_a), Ok(gap_b)) => gap_a + gap_b,
                        _ => {
                            last_error = "convexity check failed".to_string();
                            continue;
                        }
                    };
                    ranked.push((score, a_tris, b_tris));
                }
                Err(error) => {
                    last_error = error;
                }
            }
        }
    }
    ranked.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    for (_score, a_tris, b_tris) in ranked {
        match (
            decompose(pool, pool64, &a_tris, depth + 1, scale, attempts),
            decompose(pool, pool64, &b_tris, depth + 1, scale, attempts),
        ) {
            (Ok(mut a_cells), Ok(mut b_cells)) => {
                a_cells.append(&mut b_cells);
                return Ok(a_cells);
            }
            (Err(error), _) | (_, Err(error)) => {
                last_error = error;
            }
        }
    }
    Err(format!("could not split piece: {last_error}"))
}

/// Convex-hull volume gap of a piece: how much volume its convex hull
/// adds (0 when the piece is convex). Negative gaps are clamped to 0.
fn convexity_gap(
    pool: &[[f32; 3]],
    triangles: &[[usize; 3]],
    piece_volume: f64,
) -> Result<f64, String> {
    let mut used: Vec<usize> = triangles.iter().flatten().copied().collect();
    used.sort_unstable();
    used.dedup();
    let positions: Vec<[f32; 3]> = used.iter().map(|&index| pool[index]).collect();
    let (_unique, hull) = convex_hull(&positions)?;
    Ok((hull.volume - piece_volume).max(0.0))
}

/// True when the piece's convex hull encloses (within tolerance) the
/// same volume as the piece: the piece is convex.
fn is_convex_piece(
    pool: &[[f32; 3]],
    triangles: &[[usize; 3]],
    piece_volume: f64,
    scale: f64,
) -> Result<bool, String> {
    let gap = convexity_gap(pool, triangles, piece_volume)?;
    let tolerance = (scale.powi(3) * 1.0e-6).max(piece_volume * 1.0e-6);
    Ok(gap <= tolerance)
}

fn piece_bounds(pool64: &[Vec3], triangles: &[[usize; 3]]) -> (Vec3, Vec3) {
    let mut bounds_min = [f64::INFINITY; 3];
    let mut bounds_max = [f64::NEG_INFINITY; 3];
    for triangle in triangles {
        for &index in triangle {
            for axis in 0..3 {
                bounds_min[axis] = bounds_min[axis].min(pool64[index][axis]);
                bounds_max[axis] = bounds_max[axis].max(pool64[index][axis]);
            }
        }
    }
    (bounds_min, bounds_max)
}

fn signed_volume(points: &[Vec3], triangles: &[[usize; 3]]) -> f64 {
    triangles
        .iter()
        .map(|[a, b, c]| {
            dot(points[*a], cross(points[*b], points[*c])) / 6.0
        })
        .sum()
}

/// Split one closed piece by the plane `point[axis] = offset`.
/// Returns the two closed pieces (outer triangles + shared cap).
///
/// The cap loop has two sources: segments where the plane cuts a
/// triangle transversally, and *in-plane edges* — boundary edges lying
/// in the plane whose two incident triangles sit on opposite sides.
/// The second source is what makes splits through a face plane work
/// (e.g. separating two boxes along their shared interface): there
/// the plane cuts no triangle, but the interface rectangle's boundary
/// is made of in-plane edges. Cut vertices are welded by position
/// (see [`clip_triangle`]) so coincident cuts share one vertex.
fn split_piece(
    pool: &mut Vec<[f32; 3]>,
    pool64: &mut Vec<Vec3>,
    triangles: &[[usize; 3]],
    axis: usize,
    offset: f64,
    scale: f64,
) -> Result<(Vec<[usize; 3]>, Vec<[usize; 3]>), String> {
    let eps = scale * 1.0e-9;
    let mut a_tris: Vec<[usize; 3]> = Vec::new();
    let mut b_tris: Vec<[usize; 3]> = Vec::new();
    let mut segments: Vec<(usize, usize)> = Vec::new();
    // True when any triangle touches the plane (within tolerance): a
    // clean separation needs every triangle strictly on one side.
    let mut touched_plane = false;
    // Cut vertices are shared between adjacent triangles: cache by the
    // unordered edge they lie on so the cap is watertight.
    let mut cut_cache: HashMap<(usize, usize), usize> = HashMap::new();
    // Side of each non-straddling triangle (true = A, false = B),
    // for the in-plane-edge rule below. Straddling triangles have no
    // single side and never own an in-plane edge.
    let mut sides: Vec<Option<bool>> = Vec::with_capacity(triangles.len());
    for triangle in triangles {
        let distances: [f64; 3] = [
            pool64[triangle[0]][axis] - offset,
            pool64[triangle[1]][axis] - offset,
            pool64[triangle[2]][axis] - offset,
        ];
        if distances.iter().any(|d| d.abs() <= eps) {
            touched_plane = true;
        }
        let all_a = distances.iter().all(|d| *d >= -eps);
        let all_b = distances.iter().all(|d| *d <= eps);
        if all_a && all_b {
            // Coplanar triangle: assign by outward normal — the volume
            // lies on the side the normal points away from.
            let normal = cross(
                sub(pool64[triangle[1]], pool64[triangle[0]]),
                sub(pool64[triangle[2]], pool64[triangle[0]]),
            );
            let side_a = normal[axis] < 0.0;
            sides.push(Some(side_a));
            if side_a {
                a_tris.push(*triangle);
            } else {
                b_tris.push(*triangle);
            }
            continue;
        }
        if all_a {
            sides.push(Some(true));
            a_tris.push(*triangle);
            continue;
        }
        if all_b {
            sides.push(Some(false));
            b_tris.push(*triangle);
            continue;
        }
        sides.push(None);
        // Straddling triangle: clip to each side, fan the polygons.
        let (a_poly, b_poly, cuts) = clip_triangle(
            pool,
            pool64,
            *triangle,
            &distances,
            axis,
            offset,
            &mut cut_cache,
            eps,
        );
        for poly in fan_triangulate(&a_poly) {
            a_tris.push(poly);
        }
        for poly in fan_triangulate(&b_poly) {
            b_tris.push(poly);
        }
        if cuts.len() == 2 {
            segments.push((cuts[0], cuts[1]));
        } else {
            return Err("cut produced a degenerate intersection".to_string());
        }
    }
    // In-plane cap edges: a boundary edge lying in the plane is part
    // of the cap loop exactly when its incident triangles sit on
    // opposite sides of the plane (a coplanar quad's diagonal has both
    // incident triangles on the same side and is excluded).
    let mut edge_sides: HashMap<(usize, usize), (bool, bool)> = HashMap::new();
    for (triangle, side) in triangles.iter().zip(&sides) {
        let Some(side) = side else {
            continue;
        };
        for (from, to) in [
            (triangle[0], triangle[1]),
            (triangle[1], triangle[2]),
            (triangle[2], triangle[0]),
        ] {
            let d_from = pool64[from][axis] - offset;
            let d_to = pool64[to][axis] - offset;
            if d_from.abs() <= eps && d_to.abs() <= eps {
                let entry = edge_sides
                    .entry((from.min(to), from.max(to)))
                    .or_default();
                if *side {
                    entry.0 = true;
                } else {
                    entry.1 = true;
                }
            }
        }
    }
    for (edge, (has_a, has_b)) in edge_sides {
        if has_a && has_b {
            segments.push(edge);
        }
    }
    // A straddling segment and an in-plane edge can name the same
    // unordered pair (a cut welded onto a pool vertex); dedupe so no
    // vertex collects the same segment twice.
    segments.sort_unstable();
    segments.dedup();
    if segments.is_empty() {
        // No triangle crosses the plane. When every triangle is
        // strictly on one side and both sides are non-empty, the piece
        // is two disconnected components and the plane separates them
        // cleanly — no cap is needed (there is no shared interface).
        // A plane that merely misses the piece leaves one side empty
        // and is rejected; a plane touching a triangle is rejected
        // here so the two sides never share a plane-edge.
        if !touched_plane && !a_tris.is_empty() && !b_tris.is_empty() {
            return Ok((a_tris, b_tris));
        }
        return Err("split plane does not cut the piece".to_string());
    }
    let loops = chain_segments(&segments).map_err(|error| {
        format!("cut loop failed for plane axis {axis} offset {offset}: {error}")
    })?;
    // Reject nested cut loops (holes-aware capping is not implemented).
    let loops_2d: Vec<Vec<[f64; 2]>> = loops
        .iter()
        .map(|cut_loop| {
            cut_loop
                .iter()
                .map(|&index| project_2d(pool64[index], axis))
                .collect()
        })
        .collect();
    for first in 0..loops_2d.len() {
        for second in 0..loops_2d.len() {
            if first != second && point_in_polygon(loops_2d[first][0], &loops_2d[second]) {
                return Err("split produced nested cut loops".to_string());
            }
        }
    }
    for (cut_loop, loop_2d) in loops.iter().zip(&loops_2d) {
        let cap = triangulate_polygon(loop_2d)?;
        for triangle in cap {
            let mut tri = [
                cut_loop[triangle[0]],
                cut_loop[triangle[1]],
                cut_loop[triangle[2]],
            ];
            // Cap outward normal for piece A is -axis; for piece B +axis.
            let normal = cross(
                sub(pool64[tri[1]], pool64[tri[0]]),
                sub(pool64[tri[2]], pool64[tri[0]]),
            );
            if normal[axis] > 0.0 {
                // Wound for B; A needs the opposite.
                b_tris.push(tri);
                tri.swap(1, 2);
                a_tris.push(tri);
            } else {
                a_tris.push(tri);
                tri.swap(1, 2);
                b_tris.push(tri);
            }
        }
    }
    Ok((a_tris, b_tris))
}

/// Clip one triangle by the plane, returning the polygon on each side
/// (as vertex indices) plus the two vertices forming the cut segment.
/// A cut that lands exactly on an existing endpoint reuses that vertex
/// instead of creating a coincident duplicate (which downstream
/// validation would reject); the segment endpoints are the vertices
/// both polygons share that lie on the plane.
///
/// Cut vertices are *welded by position*: when two different edges
/// cross the plane at (numerically) the same point — e.g. a cap
/// diagonal crossing an outer edge — they share one pool vertex.
/// Without welding, the two coincident vertices each collect one
/// segment and the cut loop breaks into open chains (degree 1).
fn clip_triangle(
    pool: &mut Vec<[f32; 3]>,
    pool64: &mut Vec<Vec3>,
    triangle: [usize; 3],
    distances: &[f64],
    axis: usize,
    offset: f64,
    cut_cache: &mut HashMap<(usize, usize), usize>,
    weld_tol: f64,
) -> (Vec<usize>, Vec<usize>, Vec<usize>) {
    let a_poly = clip_halfspace(pool, pool64, triangle, distances, true, cut_cache, weld_tol);
    let b_poly = clip_halfspace(pool, pool64, triangle, distances, false, cut_cache, weld_tol);
    let mut cuts: Vec<usize> = a_poly
        .iter()
        .filter(|index| {
            b_poly.contains(index) && (pool64[**index][axis] - offset).abs() <= weld_tol
        })
        .copied()
        .collect();
    cuts.sort_unstable();
    cuts.dedup();
    (a_poly, b_poly, cuts)
}

/// Sutherland–Hodgman clip of one triangle against the half-space
/// `dist >= 0` (`keep_positive`) or `dist <= 0`. Vertices exactly on
/// the plane belong to both sides.
fn clip_halfspace(
    pool: &mut Vec<[f32; 3]>,
    pool64: &mut Vec<Vec3>,
    triangle: [usize; 3],
    distances: &[f64],
    keep_positive: bool,
    cut_cache: &mut HashMap<(usize, usize), usize>,
    weld_tol: f64,
) -> Vec<usize> {
    let inside = |d: f64| if keep_positive { d >= 0.0 } else { d <= 0.0 };
    let mut output: Vec<usize> = Vec::new();
    for i in 0..3 {
        let current = triangle[i];
        let previous = triangle[(i + 2) % 3];
        let current_d = distances[i];
        let previous_d = distances[(i + 2) % 3];
        let current_in = inside(current_d);
        let previous_in = inside(previous_d);
        if current_in != previous_in {
            // Edge (previous -> current) crosses the plane.
            let t = previous_d / (previous_d - current_d);
            let cut = if t <= 1.0e-12 {
                previous
            } else if t >= 1.0 - 1.0e-12 {
                current
            } else {
                let edge = (previous.min(current), previous.max(current));
                if let Some(&index) = cut_cache.get(&edge) {
                    index
                } else {
                    let point = [
                        pool64[previous][0]
                            + t * (pool64[current][0] - pool64[previous][0]),
                        pool64[previous][1]
                            + t * (pool64[current][1] - pool64[previous][1]),
                        pool64[previous][2]
                            + t * (pool64[current][2] - pool64[previous][2]),
                    ];
                    // Weld to an existing vertex at (nearly) this
                    // position before creating a coincident duplicate.
                    let index = match pool64.iter().position(|other| {
                        length(sub(*other, point)) <= weld_tol
                    }) {
                        Some(index) => index,
                        None => {
                            pool64.push(point);
                            pool.push([
                                point[0] as f32,
                                point[1] as f32,
                                point[2] as f32,
                            ]);
                            pool64.len() - 1
                        }
                    };
                    cut_cache.insert(edge, index);
                    index
                }
            };
            // Never emit a vertex twice in a row: a cut equal to an
            // endpoint is already (or about to be) in the polygon.
            if cut != previous && cut != current {
                output.push(cut);
            }
        }
        if current_in {
            output.push(current);
        }
    }
    output
}

/// Fan-triangulate a convex polygon (3–4 vertices from clipping).
fn fan_triangulate(polygon: &[usize]) -> Vec<[usize; 3]> {
    if polygon.len() < 3 {
        return Vec::new();
    }
    (1..polygon.len() - 1)
        .map(|i| [polygon[0], polygon[i], polygon[i + 1]])
        .collect()
}

/// Chain cut segments into closed loops. Every cut vertex must have
/// exactly two incident segments (a clean planar cut).
fn chain_segments(segments: &[(usize, usize)]) -> Result<Vec<Vec<usize>>, String> {
    let mut adjacency: HashMap<usize, Vec<usize>> = HashMap::new();
    for &(a, b) in segments {
        adjacency.entry(a).or_default().push(b);
        adjacency.entry(b).or_default().push(a);
    }
    if adjacency.values().any(|neighbors| neighbors.len() != 2) {
        let mut details = String::new();
        for (vertex, neighbors) in &adjacency {
            if neighbors.len() != 2 {
                details.push_str(&format!("vertex {vertex}: {} segments; ", neighbors.len()));
            }
        }
        return Err(format!(
            "cut loop is degenerate (a cut vertex has != 2 segments: {details})"
        ));
    }
    let mut visited: HashSet<(usize, usize)> = HashSet::new();
    let mut loops = Vec::new();
    for &(start, _) in segments {
        if visited.contains(&(start, adjacency[&start][0]))
            && visited.contains(&(start, adjacency[&start][1]))
        {
            continue;
        }
        let mut cut_loop = vec![start];
        let mut previous = start;
        let mut current = adjacency[&start][0];
        visited.insert((start, current));
        visited.insert((current, start));
        while current != start {
            cut_loop.push(current);
            let neighbors = &adjacency[&current];
            let next = if neighbors[0] == previous {
                neighbors[1]
            } else {
                neighbors[0]
            };
            visited.insert((current, next));
            visited.insert((next, current));
            previous = current;
            current = next;
            if cut_loop.len() > segments.len() + 1 {
                return Err("cut loop does not close".to_string());
            }
        }
        if cut_loop.len() < 3 {
            return Err("cut loop has fewer than three vertices".to_string());
        }
        loops.push(cut_loop);
    }
    if loops.is_empty() {
        return Err("split produced no cut loop".to_string());
    }
    Ok(loops)
}

/// Drop the plane axis: 2D coordinates of a point in the cut plane.
fn project_2d(point: Vec3, axis: usize) -> [f64; 2] {
    let axes: Vec<usize> = (0..3).filter(|a| *a != axis).collect();
    [point[axes[0]], point[axes[1]]]
}

/// Even-odd point-in-polygon test in 2D.
fn point_in_polygon(point: [f64; 2], polygon: &[[f64; 2]]) -> bool {
    let mut inside = false;
    for i in 0..polygon.len() {
        let a = polygon[i];
        let b = polygon[(i + 1) % polygon.len()];
        if (a[1] > point[1]) != (b[1] > point[1]) {
            let x = a[0] + (point[1] - a[1]) * (b[0] - a[0]) / (b[1] - a[1]);
            if point[0] < x {
                inside = !inside;
            }
        }
    }
    inside
}

/// Ear-clipping triangulation of a simple polygon (indices into the
/// polygon's vertex list). Collinear vertices are dropped first.
fn triangulate_polygon(polygon: &[[f64; 2]]) -> Result<Vec<[usize; 3]>, String> {
    let area2: f64 = polygon
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let q = polygon[(i + 1) % polygon.len()];
            p[0] * q[1] - q[0] * p[1]
        })
        .sum();
    if area2.abs() <= 1.0e-18 {
        return Err("cut loop has zero area".to_string());
    }
    let mut remaining: Vec<usize> = (0..polygon.len()).collect();
    // NOTE: collinear loop vertices are deliberately KEPT, not dropped.
    // They are cut vertices that the outer faces also use (a clipped
    // face subdivides its boundary at the same points), so dropping
    // them here would make the cap span an edge the outer faces split
    // in half — a T-junction that breaks the cell's closed manifold.
    // Collinear vertices are never chosen as ears (cross == 0), so
    // they simply survive until the final triangles absorb them.
    let mut triangles = Vec::new();
    let mut guard = 0;
    while remaining.len() > 3 {
        guard += 1;
        if guard > polygon.len() * polygon.len() + 16 {
            return Err("ear clipping failed to triangulate the cut loop".to_string());
        }
        let mut ear_found = false;
        for i in 0..remaining.len() {
            let a = remaining[(i + remaining.len() - 1) % remaining.len()];
            let b = remaining[i];
            let c = remaining[(i + 1) % remaining.len()];
            let pa = polygon[a];
            let pb = polygon[b];
            let pc = polygon[c];
            let cross = (pb[0] - pa[0]) * (pc[1] - pa[1]) - (pb[1] - pa[1]) * (pc[0] - pa[0]);
            // Convex ear in the polygon's winding (area2 sign).
            if cross * area2 <= 0.0 {
                continue;
            }
            let inside = remaining.iter().any(|&other| {
                other != a
                    && other != b
                    && other != c
                    && point_in_triangle_strict(polygon[other], pa, pb, pc)
            });
            if inside {
                continue;
            }
            triangles.push([a, b, c]);
            remaining.remove(i);
            ear_found = true;
            break;
        }
        if !ear_found {
            return Err("ear clipping found no ear in the cut loop".to_string());
        }
    }
    triangles.push([remaining[0], remaining[1], remaining[2]]);
    Ok(triangles)
}

fn point_in_triangle_strict(point: [f64; 2], a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> bool {
    let d = |p: [f64; 2], q: [f64; 2], r: [f64; 2]| {
        (q[0] - p[0]) * (r[1] - p[1]) - (q[1] - p[1]) * (r[0] - p[0])
    };
    let d1 = d(point, a, b);
    let d2 = d(point, b, c);
    let d3 = d(point, c, a);
    let has_negative = d1 < -1.0e-12 || d2 < -1.0e-12 || d3 < -1.0e-12;
    let has_positive = d1 > 1.0e-12 || d2 > 1.0e-12 || d3 > 1.0e-12;
    !(has_negative && has_positive)
}

#[cfg(test)]
mod tests {
    use super::super::{determinant, edge_matrix};
    use super::*;
    use std::collections::HashMap;

    /// Box surface (12 triangles) for the axis-aligned box [min, max].
    fn box_surface(
        positions: &mut Vec<[f32; 3]>,
        ids: &mut HashMap<(i32, i32, i32), usize>,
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
            let mut vertices = [0usize; 4];
            for (slot, point) in quad.iter().enumerate() {
                let index = *ids.entry(*point).or_insert_with(|| {
                    positions.push([point.0 as f32, point.1 as f32, point.2 as f32]);
                    positions.len() - 1
                });
                vertices[slot] = index;
            }
            let mut pair = [
                [vertices[0], vertices[1], vertices[2]],
                [vertices[0], vertices[2], vertices[3]],
            ];
            let points = quad.map(|point| [point.0 as f64, point.1 as f64, point.2 as f64]);
            let face_center = points
                .iter()
                .copied()
                .fold([0.0; 3], |sum, point| {
                    [sum[0] + point[0], sum[1] + point[1], sum[2] + point[2]]
                })
                .map(|value| value * 0.25);
            for triangle in &mut pair {
                let lookup = |index: usize| {
                    points[vertices.iter().position(|&v| v == index).unwrap()]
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

    /// C-shaped prism surface: five unit boxes, exterior only (volume 7).
    fn c_prism_surface() -> (Vec<[f32; 3]>, Vec<[usize; 3]>) {
        let mut positions = Vec::new();
        let mut ids = HashMap::new();
        let cell_bounds = [
            ((0, 0, 0), (1, 1, 1)),
            ((0, 1, 0), (1, 2, 1)),
            ((0, 2, 0), (1, 3, 1)),
            ((1, 0, 0), (3, 1, 1)),
            ((1, 2, 0), (3, 3, 1)),
        ];
        let mut counts: HashMap<[usize; 3], ([usize; 3], usize)> = HashMap::new();
        for (min, max) in cell_bounds {
            for triangle in box_surface(&mut positions, &mut ids, min, max) {
                let mut key = triangle;
                key.sort_unstable();
                let entry = counts.entry(key).or_insert((triangle, 0));
                entry.1 += 1;
            }
        }
        let boundary = counts
            .into_values()
            .filter_map(|(triangle, count)| (count == 1).then_some(triangle))
            .collect();
        (positions, boundary)
    }

    fn material() -> NeoHookeanMaterial {
        NeoHookeanMaterial::new(1_000.0, 0.3, 1_000.0).unwrap()
    }

    fn total_volume(body: &TetrahedralBody) -> f64 {
        body.tetrahedra
            .iter()
            .map(|tet| determinant(edge_matrix(&body.rest_positions, tet)) / 6.0)
            .sum()
    }

    fn surface_area(positions: &[[f32; 3]], triangles: &[[usize; 3]]) -> f64 {
        triangles
            .iter()
            .map(|[a, b, c]| {
                let pa = to_vec3(positions[*a]);
                let pb = to_vec3(positions[*b]);
                let pc = to_vec3(positions[*c]);
                length(cross(sub(pb, pa), sub(pc, pa))) * 0.5
            })
            .sum()
    }

    #[test]
    fn auto_cells_tetrahedralize_the_non_star_shaped_c_prism() {
        let (positions, boundary) = c_prism_surface();
        let input_area = surface_area(&positions, &boundary);
        let body = TetrahedralBody::from_auto_convex_cells(positions, boundary, material())
            .expect("the C-prism decomposes automatically");
        body.validate().unwrap();
        let volume = total_volume(&body);
        assert!((volume - 7.0).abs() < 1.0e-6, "volume was {volume}");
        // The exterior is preserved geometrically: same area, and every
        // output boundary triangle lies on the input surface.
        let mesh = body.deformed_surface_mesh().unwrap();
        let output_area: f64 = mesh
            .indices
            .chunks_exact(3)
            .map(|face| {
                let pa = to_vec3(mesh.positions[face[0] as usize]);
                let pb = to_vec3(mesh.positions[face[1] as usize]);
                let pc = to_vec3(mesh.positions[face[2] as usize]);
                length(cross(sub(pb, pa), sub(pc, pa))) * 0.5
            })
            .sum();
        assert!(
            (output_area - input_area).abs() < 1.0e-6,
            "surface area changed: {output_area} vs {input_area}"
        );
        assert!(body.tetrahedra.len() >= 5, "one tet per cell at least");
    }

    #[test]
    fn auto_cells_handle_a_convex_box_without_splitting() {
        let mut positions = Vec::new();
        let mut ids = HashMap::new();
        let boundary = box_surface(&mut positions, &mut ids, (0, 0, 0), (2, 1, 1));
        let body = TetrahedralBody::from_auto_convex_cells(positions, boundary, material())
            .expect("a convex box decomposes trivially");
        assert!((total_volume(&body) - 2.0).abs() < 1.0e-6);
    }

    /// L-shaped prism surface: three unit boxes sharing whole faces,
    /// exterior only (volume 3). The boxes must share full faces (not
    /// partial overlaps) so the union surface is a clean 2-manifold.
    fn l_prism_surface() -> (Vec<[f32; 3]>, Vec<[usize; 3]>) {
        let mut positions = Vec::new();
        let mut ids = HashMap::new();
        let cell_bounds = [
            ((0, 0, 0), (1, 1, 1)),
            ((1, 0, 0), (2, 1, 1)),
            ((0, 1, 0), (1, 2, 1)),
        ];
        let mut counts: HashMap<[usize; 3], ([usize; 3], usize)> = HashMap::new();
        for (min, max) in cell_bounds {
            for triangle in box_surface(&mut positions, &mut ids, min, max) {
                let mut key = triangle;
                key.sort_unstable();
                let entry = counts.entry(key).or_insert((triangle, 0));
                entry.1 += 1;
            }
        }
        let boundary = counts
            .into_values()
            .filter_map(|(triangle, count)| (count == 1).then_some(triangle))
            .collect();
        (positions, boundary)
    }

    #[test]
    fn auto_cells_handle_an_l_shaped_prism() {
        let (positions, boundary) = l_prism_surface();
        let body = TetrahedralBody::from_auto_convex_cells(positions, boundary, material())
            .expect("the L-prism decomposes automatically");
        body.validate().unwrap();
        assert!((total_volume(&body) - 3.0).abs() < 1.0e-6);
    }

    #[test]
    fn decomposed_l_prism_exterior_is_a_closed_manifold() {
        // Diagnostic for the refined boundary: every edge must occur
        // exactly twice with opposite winding.
        let (positions, boundary) = l_prism_surface();
        let points: Vec<Vec3> = positions.iter().copied().map(to_vec3).collect();
        let scale = {
            let mut bounds_min = [f64::INFINITY; 3];
            let mut bounds_max = [f64::NEG_INFINITY; 3];
            for point in &points {
                for axis in 0..3 {
                    bounds_min[axis] = bounds_min[axis].min(point[axis]);
                    bounds_max[axis] = bounds_max[axis].max(point[axis]);
                }
            }
            length(sub(bounds_max, bounds_min))
        };
        let mut pool = positions;
        let mut pool64 = points;
        let mut attempts = 0;
        let cells = decompose(&mut pool, &mut pool64, &boundary, 0, scale, &mut attempts)
            .expect("L-prism decomposes");
        let mut occurrences: HashMap<[usize; 3], usize> = HashMap::new();
        let mut refined: HashMap<[usize; 3], [usize; 3]> = HashMap::new();
        for cell in &cells {
            for triangle in cell {
                let mut key = *triangle;
                key.sort_unstable();
                *occurrences.entry(key).or_default() += 1;
                refined.entry(key).or_insert(*triangle);
            }
        }
        let refined_boundary: Vec<[usize; 3]> = occurrences
            .iter()
            .filter_map(|(key, count)| (*count == 1).then_some(refined[key]))
            .collect();
        eprintln!("cells: {}, refined boundary: {} triangles", cells.len(), refined_boundary.len());
        for (index, cell) in cells.iter().enumerate() {
            eprintln!("cell {index}: {} triangles", cell.len());
        }
        let mut edge_winding: HashMap<(usize, usize), (usize, i32)> = HashMap::new();
        for triangle in &refined_boundary {
            for (from, to) in [
                (triangle[0], triangle[1]),
                (triangle[1], triangle[2]),
                (triangle[2], triangle[0]),
            ] {
                let entry = edge_winding
                    .entry((from.min(to), from.max(to)))
                    .or_default();
                entry.0 += 1;
                entry.1 += if from < to { 1 } else { -1 };
            }
        }
        let bad: Vec<_> = edge_winding
            .iter()
            .filter(|(_, (count, winding))| *count != 2 || *winding != 0)
            .collect();
        for (edge, (count, winding)) in &bad {
            eprintln!("bad edge {edge:?}: count {count}, winding {winding}");
        }
        assert!(bad.is_empty(), "{} bad edges in the refined boundary", bad.len());
    }

    #[test]
    fn auto_cells_reject_an_open_shell() {
        let (positions, mut boundary) = c_prism_surface();
        boundary.pop();
        let error = TetrahedralBody::from_auto_convex_cells(positions, boundary, material())
            .expect_err("an open shell cannot define a volume");
        assert!(error.to_string().contains("closed"));
    }

    #[test]
    fn decomposed_c_prism_cells_are_closed_manifolds() {
        // Diagnostic: every decomposed cell must be a closed,
        // consistently wound 2-manifold on its own.
        let (positions, boundary) = c_prism_surface();
        let points: Vec<Vec3> = positions.iter().copied().map(to_vec3).collect();
        let scale = {
            let mut bounds_min = [f64::INFINITY; 3];
            let mut bounds_max = [f64::NEG_INFINITY; 3];
            for point in &points {
                for axis in 0..3 {
                    bounds_min[axis] = bounds_min[axis].min(point[axis]);
                    bounds_max[axis] = bounds_max[axis].max(point[axis]);
                }
            }
            length(sub(bounds_max, bounds_min))
        };
        let mut pool = positions;
        let mut pool64 = points;
        let mut attempts = 0;
        let cells = decompose(&mut pool, &mut pool64, &boundary, 0, scale, &mut attempts)
            .expect("C-prism decomposes");
        eprintln!("{} cells", cells.len());
        for (cell_index, cell) in cells.iter().enumerate() {
            let mut edge_winding: HashMap<(usize, usize), (usize, i32)> = HashMap::new();
            let mut seen: HashMap<[usize; 3], usize> = HashMap::new();
            for triangle in cell {
                let mut key = *triangle;
                key.sort_unstable();
                *seen.entry(key).or_default() += 1;
                for (from, to) in [
                    (triangle[0], triangle[1]),
                    (triangle[1], triangle[2]),
                    (triangle[2], triangle[0]),
                ] {
                    let entry = edge_winding
                        .entry((from.min(to), from.max(to)))
                        .or_default();
                    entry.0 += 1;
                    entry.1 += if from < to { 1 } else { -1 };
                }
            }
            let bad: Vec<_> = edge_winding
                .iter()
                .filter(|(_, (count, winding))| *count != 2 || *winding != 0)
                .collect();
            let dupes: Vec<_> = seen.iter().filter(|(_, count)| **count > 1).collect();
            if !bad.is_empty() || !dupes.is_empty() {
                eprintln!("cell {cell_index}: {} tris, {} bad edges, {} duplicate facets", cell.len(), bad.len(), dupes.len());
                for (edge, (count, winding)) in bad.iter().take(10) {
                    eprintln!(
                        "  bad edge {edge:?} ({:?} <-> {:?}): count {count}, winding {winding}",
                        pool64[edge.0], pool64[edge.1]
                    );
                }
                for (facet, count) in dupes.iter().take(10) {
                    eprintln!("  duplicate facet {facet:?} x{count}");
                }
            }
            assert!(bad.is_empty(), "cell {cell_index} has bad edges");
            assert!(dupes.is_empty(), "cell {cell_index} has duplicate facets");
        }
    }

    #[test]
    fn ear_clipping_triangulates_concave_polygons() {
        // Arrow-shaped (concave) hexagon.
        let polygon = [
            [0.0, 0.0],
            [2.0, 0.0],
            [2.0, 2.0],
            [1.0, 1.0],
            [0.0, 2.0],
        ];
        let triangles = triangulate_polygon(&polygon).unwrap();
        assert_eq!(triangles.len(), 3);
        let area: f64 = triangles
            .iter()
            .map(|[a, b, c]| {
                let (pa, pb, pc) = (polygon[*a], polygon[*b], polygon[*c]);
                ((pb[0] - pa[0]) * (pc[1] - pa[1]) - (pb[1] - pa[1]) * (pc[0] - pa[0])).abs()
                    * 0.5
            })
            .sum();
        assert!((area - 3.0).abs() < 1e-9, "area {area}");
    }
}
