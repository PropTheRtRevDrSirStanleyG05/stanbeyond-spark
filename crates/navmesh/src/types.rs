//! Core navmesh types: points, rects, triangles, errors, dropdown enums.

use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

/// A point on the XZ ground plane.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Vec2 {
    pub x: f32,
    pub z: f32,
}

impl Vec2 {
    pub fn new(x: f32, z: f32) -> Self {
        Self { x, z }
    }

    pub fn distance(self, other: Vec2) -> f32 {
        ((self.x - other.x).powi(2) + (self.z - other.z).powi(2)).sqrt()
    }

    fn distance_squared_f64(self, other: Vec2) -> f64 {
        let dx = f64::from(self.x) - f64::from(other.x);
        let dz = f64::from(self.z) - f64::from(other.z);
        dx * dx + dz * dz
    }

    pub fn sub(self, other: Vec2) -> Vec2 {
        Vec2::new(self.x - other.x, self.z - other.z)
    }
}

/// An axis-aligned rectangle on the XZ plane.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub min_x: f32,
    pub min_z: f32,
    pub max_x: f32,
    pub max_z: f32,
}

impl Rect {
    pub fn new(min_x: f32, min_z: f32, max_x: f32, max_z: f32) -> Self {
        debug_assert!(max_x >= min_x && max_z >= min_z, "inverted rect");
        Self {
            min_x,
            min_z,
            max_x,
            max_z,
        }
    }

    pub fn width(&self) -> f32 {
        self.max_x - self.min_x
    }

    pub fn depth(&self) -> f32 {
        self.max_z - self.min_z
    }

    /// Whether the rectangle is ordered and its coordinates and extents are finite.
    pub fn is_finite(&self) -> bool {
        [self.min_x, self.min_z, self.max_x, self.max_z]
            .into_iter()
            .all(f32::is_finite)
            && self.max_x >= self.min_x
            && self.max_z >= self.min_z
            && self.width().is_finite()
            && self.depth().is_finite()
    }

    pub fn contains(&self, p: Vec2) -> bool {
        p.x >= self.min_x && p.x <= self.max_x && p.z >= self.min_z && p.z <= self.max_z
    }

    /// Inflate by `amount` on every side (agent-radius clearance).
    pub fn inflated(&self, amount: f32) -> Rect {
        Rect::new(
            self.min_x - amount,
            self.min_z - amount,
            self.max_x + amount,
            self.max_z + amount,
        )
    }

    /// True when the two rects overlap with positive area.
    pub fn overlaps(&self, other: &Rect) -> bool {
        self.min_x < other.max_x
            && self.max_x > other.min_x
            && self.min_z < other.max_z
            && self.max_z > other.min_z
    }
}

/// Dropdown-friendly agent-size presets. The builder inflates obstacles
/// by the radius and sizes grid cells to the diameter.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentRadiusPreset {
    /// Small creature / child NPC — radius 0.3 m.
    Small,
    /// Human-sized character — radius 0.5 m (default).
    Medium,
    /// Large creature / vehicle — radius 0.8 m.
    Large,
    /// Explicit radius in metres (must be > 0).
    Custom { radius: f32 },
}

impl Default for AgentRadiusPreset {
    fn default() -> Self {
        AgentRadiusPreset::Medium
    }
}

impl AgentRadiusPreset {
    pub fn radius(&self) -> f32 {
        match self {
            AgentRadiusPreset::Small => 0.3,
            AgentRadiusPreset::Medium => 0.5,
            AgentRadiusPreset::Large => 0.8,
            AgentRadiusPreset::Custom { radius } => radius.max(0.05),
        }
    }

    /// Dropdown labels in editor order.
    pub fn dropdown_options() -> &'static [&'static str] {
        &["Small (0.3 m)", "Medium (0.5 m)", "Large (0.8 m)", "Custom"]
    }
}

/// Terrain cost kind of a navmesh triangle. A* multiplies the step
/// distance by the triangle's cost, so paths prefer cheap terrain.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AreaKind {
    /// Normal ground, cost multiplier 1.0.
    Walkable,
    /// Rough ground (mud, rubble), cost multiplier 2.0.
    Rough,
    /// Slow ground (deep water, thick snow), cost multiplier 4.0.
    Slow,
}

impl AreaKind {
    pub fn cost_multiplier(self) -> f32 {
        match self {
            AreaKind::Walkable => 1.0,
            AreaKind::Rough => 2.0,
            AreaKind::Slow => 4.0,
        }
    }
}

/// One walkable triangle of the navmesh.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Triangle {
    /// Indices into [`NavMesh::vertices`].
    pub verts: [u32; 3],
    /// Precomputed centroid (used as the A* node position).
    pub centroid: Vec2,
    /// Terrain kind / traversal cost of this triangle.
    pub area: AreaKind,
}

/// A generated navmesh: vertices, triangles, and edge adjacency.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "NavMeshRaw")]
pub struct NavMesh {
    pub vertices: Vec<Vec2>,
    pub triangles: Vec<Triangle>,
    /// `neighbours[i]` = indices of triangles sharing an edge with `i`.
    pub neighbours: Vec<Vec<usize>>,
    /// Obstacles inflated by the agent radius (used by line-of-sight
    /// smoothing, so smoothed paths never clip a corner).
    pub inflated_obstacles: Vec<Rect>,
    /// Bounds the mesh was built from.
    pub bounds: Rect,
    /// Agent radius the mesh was built for.
    pub agent_radius: f32,
}

#[derive(Deserialize)]
struct NavMeshRaw {
    vertices: Vec<Vec2>,
    triangles: Vec<Triangle>,
    neighbours: Vec<Vec<usize>>,
    inflated_obstacles: Vec<Rect>,
    bounds: Rect,
    agent_radius: f32,
}

impl TryFrom<NavMeshRaw> for NavMesh {
    type Error = NavmeshError;

    fn try_from(raw: NavMeshRaw) -> Result<Self, Self::Error> {
        let mesh = Self {
            vertices: raw.vertices,
            triangles: raw.triangles,
            neighbours: raw.neighbours,
            inflated_obstacles: raw.inflated_obstacles,
            bounds: raw.bounds,
            agent_radius: raw.agent_radius,
        };
        mesh.validate()?;
        Ok(mesh)
    }
}

impl NavMesh {
    /// Validate public mesh data before operations that index its topology.
    pub fn validate(&self) -> Result<(), NavmeshError> {
        if !self.bounds.is_finite()
            || self.bounds.width() <= 0.0
            || self.bounds.depth() <= 0.0
            || !self.agent_radius.is_finite()
            || self.agent_radius <= 0.0
        {
            return Err(NavmeshError::InvalidMesh(
                "invalid bounds or agent radius".into(),
            ));
        }
        if self
            .vertices
            .iter()
            .any(|v| !v.x.is_finite() || !v.z.is_finite())
        {
            return Err(NavmeshError::InvalidMesh(
                "vertices must contain only finite coordinates".into(),
            ));
        }
        if self.neighbours.len() != self.triangles.len() {
            return Err(NavmeshError::InvalidMesh(
                "neighbour list must match the triangle count".into(),
            ));
        }
        for triangle in &self.triangles {
            if triangle
                .verts
                .iter()
                .any(|&i| i as usize >= self.vertices.len())
                || !triangle.centroid.x.is_finite()
                || !triangle.centroid.z.is_finite()
            {
                return Err(NavmeshError::InvalidMesh(
                    "triangle has invalid vertices or centroid".into(),
                ));
            }
            let a = self.vertices[triangle.verts[0] as usize];
            let b = self.vertices[triangle.verts[1] as usize];
            let c = self.vertices[triangle.verts[2] as usize];
            let v0_x = c.x - a.x;
            let v0_z = c.z - a.z;
            let v1_x = b.x - a.x;
            let v1_z = b.z - a.z;
            let doubled_area = v0_x * v1_z - v1_x * v0_z;
            if !doubled_area.is_finite() || doubled_area.abs() < 1e-9 {
                return Err(NavmeshError::InvalidMesh(
                    "triangle has zero or unresolvable area".into(),
                ));
            }
            let expected_centroid = Vec2::new(
                ((a.x as f64 + b.x as f64 + c.x as f64) / 3.0) as f32,
                ((a.z as f64 + b.z as f64 + c.z as f64) / 3.0) as f32,
            );
            if triangle.centroid != expected_centroid {
                return Err(NavmeshError::InvalidMesh(
                    "triangle centroid does not match its vertices".into(),
                ));
            }
        }
        if self
            .neighbours
            .iter()
            .flatten()
            .any(|&i| i >= self.triangles.len())
        {
            return Err(NavmeshError::InvalidMesh(
                "neighbour index exceeds the triangle count".into(),
            ));
        }
        for (triangle_index, neighbours) in self.neighbours.iter().enumerate() {
            let mut seen = Vec::with_capacity(3);
            for &neighbour_index in neighbours {
                if neighbour_index == triangle_index || seen.contains(&neighbour_index) {
                    return Err(NavmeshError::InvalidMesh(
                        "triangle neighbours contain a self-link or duplicate".into(),
                    ));
                }
                seen.push(neighbour_index);
                if !self.neighbours[neighbour_index].contains(&triangle_index) {
                    return Err(NavmeshError::InvalidMesh(
                        "triangle neighbour links must be reciprocal".into(),
                    ));
                }
                let triangle = &self.triangles[triangle_index];
                let neighbour = &self.triangles[neighbour_index];
                let shared_vertices = triangle
                    .verts
                    .iter()
                    .filter(|&&vertex| neighbour.verts.contains(&vertex))
                    .count();
                if shared_vertices != 2 {
                    return Err(NavmeshError::InvalidMesh(
                        "neighbouring triangles must share exactly one edge".into(),
                    ));
                }
            }
        }
        let mut edge_owners: HashMap<(u32, u32), (usize, Option<usize>)> = HashMap::new();
        for (triangle_index, triangle) in self.triangles.iter().enumerate() {
            for [a, b] in [
                [triangle.verts[0], triangle.verts[1]],
                [triangle.verts[1], triangle.verts[2]],
                [triangle.verts[2], triangle.verts[0]],
            ] {
                let edge = if a <= b { (a, b) } else { (b, a) };
                if let Some(owners) = edge_owners.get_mut(&edge) {
                    if owners.0 == triangle_index || owners.1 == Some(triangle_index) {
                        return Err(NavmeshError::InvalidMesh(
                            "triangle repeats an edge".into(),
                        ));
                    }
                    if owners.1.is_some() {
                        return Err(NavmeshError::InvalidMesh(
                            "more than two triangles share an edge".into(),
                        ));
                    }
                    owners.1 = Some(triangle_index);
                } else {
                    edge_owners.insert(edge, (triangle_index, None));
                }
            }
        }
        for &(first, second) in edge_owners.values() {
            if let Some(second) = second {
                if !self.neighbours[first].contains(&second)
                    || !self.neighbours[second].contains(&first)
                {
                    return Err(NavmeshError::InvalidMesh(
                        "shared triangle edges must have reciprocal neighbour links".into(),
                    ));
                }
            }
        }
        if self.inflated_obstacles.iter().any(|r| !r.is_finite()) {
            return Err(NavmeshError::InvalidMesh(
                "inflated obstacles must have finite bounds".into(),
            ));
        }
        Ok(())
    }

    /// Triangle containing `p`, or `None` when `p` is on blocked ground.
    pub fn triangle_containing(&self, p: Vec2) -> Option<usize> {
        if !p.x.is_finite() || !p.z.is_finite() {
            return None;
        }
        self.triangles.iter().position(|t| {
            let Some(&a) = self.vertices.get(t.verts[0] as usize) else {
                return false;
            };
            let Some(&b) = self.vertices.get(t.verts[1] as usize) else {
                return false;
            };
            let Some(&c) = self.vertices.get(t.verts[2] as usize) else {
                return false;
            };
            point_in_triangle(p, a, b, c)
        })
    }

    /// Nearest triangle centroid to `p` (used when `p` itself is on
    /// blocked ground: the agent starts from the closest walkable spot).
    pub fn nearest_triangle(&self, p: Vec2) -> Option<usize> {
        if !p.x.is_finite()
            || !p.z.is_finite()
            || self
                .triangles
                .iter()
                .any(|t| !t.centroid.x.is_finite() || !t.centroid.z.is_finite())
        {
            return None;
        }
        self.triangles
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| {
                a.centroid
                    .distance_squared_f64(p)
                    .total_cmp(&b.centroid.distance_squared_f64(p))
            })
            .map(|(i, _)| i)
    }

    /// A* from `start` to `goal`, returning a smoothed waypoint list
    /// (start point, intermediate waypoints, goal point). A start outside
    /// walkable ground is snapped to the nearest triangle centroid.
    ///
    /// Errors are values, never panics: an unreachable goal, a start
    /// with no walkable ground anywhere, or an empty mesh all return
    /// [`NavmeshError`].
    pub fn find_path(&self, start: Vec2, goal: Vec2) -> Result<Vec<Vec2>, NavmeshError> {
        if !start.x.is_finite()
            || !start.z.is_finite()
            || !goal.x.is_finite()
            || !goal.z.is_finite()
        {
            return Err(NavmeshError::InvalidInput(
                "path endpoints must be finite".into(),
            ));
        }
        self.validate()?;
        if self.triangles.is_empty() {
            return Err(NavmeshError::NoWalkableArea);
        }
        let (start_tri, path_start) = match self.triangle_containing(start) {
            Some(triangle) => (triangle, start),
            None => {
                let triangle = self
                    .nearest_triangle(start)
                    .ok_or(NavmeshError::NoWalkableArea)?;
                (triangle, self.triangles[triangle].centroid)
            }
        };
        // The goal must be on walkable ground: a goal inside an
        // obstacle (or sealed off from it) is unreachable, not
        // silently snapped to somewhere else.
        let goal_tri = self
            .triangle_containing(goal)
            .ok_or(NavmeshError::GoalUnreachable { goal })?;
        if path_start == goal {
            return Ok(vec![path_start]);
        }

        let tri_path =
            astar(self, start_tri, goal_tri).ok_or(NavmeshError::NoPath { start, goal })?;

        // Raw waypoints: walkable start (snapped when needed), then each
        // triangle centroid, then goal.
        let mut raw: Vec<Vec2> = Vec::with_capacity(tri_path.len() + 2);
        raw.push(path_start);
        for &t in &tri_path {
            raw.push(self.triangles[t].centroid);
        }
        raw.push(goal);
        Ok(smooth_path(&raw, &self.inflated_obstacles))
    }
}

/// Errors from navmesh building / pathfinding. All are plain values;
/// `find_path` never panics on bad input.
#[derive(Debug, Clone, PartialEq, thiserror::Error, Serialize, Deserialize)]
pub enum NavmeshError {
    #[error("no walkable area: the bounds are fully blocked or empty")]
    NoWalkableArea,
    #[error("goal {goal:?} is on blocked ground and cannot be reached")]
    GoalUnreachable { goal: Vec2 },
    #[error("no path exists from {start:?} to {goal:?}: the goal is sealed off by obstacles")]
    NoPath { start: Vec2, goal: Vec2 },
    #[error("invalid navmesh config: {0}")]
    InvalidConfig(String),
    #[error("invalid navmesh data: {0}")]
    InvalidMesh(String),
    #[error("invalid path input: {0}")]
    InvalidInput(String),
}

fn point_in_triangle(p: Vec2, a: Vec2, b: Vec2, c: Vec2) -> bool {
    // Barycentric test with a small epsilon so shared edges count.
    let v0 = c.sub(a);
    let v1 = b.sub(a);
    let v2 = p.sub(a);
    let den = v0.x * v1.z - v1.x * v0.z;
    if den.abs() < 1e-9 {
        return false;
    }
    let u = (v2.x * v1.z - v1.x * v2.z) / den;
    let v = (v0.x * v2.z - v2.x * v0.z) / den;
    let eps = -1e-4;
    u >= eps && v >= eps && u + v <= 1.0 - eps
}

/// A* over triangle centroids. `heuristic` is straight-line distance
/// to the goal triangle's centroid (admissible: no step can cost less
/// than the straight line, since multipliers are >= 1).
fn astar(mesh: &NavMesh, start: usize, goal: usize) -> Option<Vec<usize>> {
    struct Node {
        f: f32,
        idx: usize,
    }
    impl PartialEq for Node {
        fn eq(&self, other: &Self) -> bool {
            self.f.total_cmp(&other.f) == Ordering::Equal && self.idx == other.idx
        }
    }
    impl Eq for Node {}
    impl PartialOrd for Node {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }
    impl Ord for Node {
        fn cmp(&self, other: &Self) -> Ordering {
            // Reverse for a min-heap; for equal scores, lower indices
            // have higher priority. `total_cmp` keeps heap ordering valid
            // even if a future caller produces a non-finite score.
            other
                .f
                .total_cmp(&self.f)
                .then_with(|| other.idx.cmp(&self.idx))
        }
    }

    let goal_pos = mesh.triangles[goal].centroid;
    let mut open: BinaryHeap<Node> = BinaryHeap::new();
    let mut g_score: HashMap<usize, f32> = HashMap::new();
    let mut came_from: HashMap<usize, usize> = HashMap::new();
    g_score.insert(start, 0.0);
    open.push(Node {
        f: mesh.triangles[start].centroid.distance(goal_pos),
        idx: start,
    });

    while let Some(Node { idx, .. }) = open.pop() {
        if idx == goal {
            let mut path = vec![goal];
            let mut cur = goal;
            while let Some(&prev) = came_from.get(&cur) {
                path.push(prev);
                cur = prev;
            }
            path.reverse();
            return Some(path);
        }
        let cur_g = *g_score.get(&idx).unwrap_or(&f32::INFINITY);
        let cur_pos = mesh.triangles[idx].centroid;
        for &nb in &mesh.neighbours[idx] {
            let nb_tri = &mesh.triangles[nb];
            let step = cur_pos.distance(nb_tri.centroid) * nb_tri.area.cost_multiplier();
            let tentative = cur_g + step;
            if tentative < *g_score.get(&nb).unwrap_or(&f32::INFINITY) {
                g_score.insert(nb, tentative);
                came_from.insert(nb, idx);
                let f = tentative + nb_tri.centroid.distance(goal_pos);
                open.push(Node { f, idx: nb });
            }
        }
    }
    None
}

/// Greedy line-of-sight smoothing: from each kept waypoint, jump to
/// the furthest later waypoint visible (segment clears every inflated
/// obstacle). Never moves a waypoint — only drops redundant ones — so
/// the smoothed path stays on walkable ground.
fn smooth_path(raw: &[Vec2], obstacles: &[Rect]) -> Vec<Vec2> {
    if raw.len() <= 2 {
        return raw.to_vec();
    }
    let mut out = vec![raw[0]];
    let mut i = 0;
    while i < raw.len() - 1 {
        let mut furthest = i + 1;
        for j in (i + 2..raw.len()).rev() {
            if line_of_sight(raw[i], raw[j], obstacles) {
                furthest = j;
                break;
            }
        }
        out.push(raw[furthest]);
        i = furthest;
    }
    out
}

/// True when the segment `a..b` does not cross any obstacle rect.
/// Touching a rect edge counts as blocked (the agent has radius).
pub fn line_of_sight(a: Vec2, b: Vec2, obstacles: &[Rect]) -> bool {
    !obstacles.iter().any(|r| segment_hits_rect(a, b, r))
}

fn segment_hits_rect(a: Vec2, b: Vec2, r: &Rect) -> bool {
    if r.contains(a) || r.contains(b) {
        return true;
    }
    // Slab test: parametric t range where the segment is inside the
    // rect's x-slab and z-slab simultaneously.
    let dx = b.x - a.x;
    let dz = b.z - a.z;
    let (mut t0, mut t1) = (0.0f32, 1.0f32);
    for (p, d, lo, hi) in [(a.x, dx, r.min_x, r.max_x), (a.z, dz, r.min_z, r.max_z)] {
        if d.abs() < 1e-9 {
            if p < lo || p > hi {
                return false;
            }
        } else {
            let mut ta = (lo - p) / d;
            let mut tb = (hi - p) / d;
            if ta > tb {
                std::mem::swap(&mut ta, &mut tb);
            }
            t0 = t0.max(ta);
            t1 = t1.min(tb);
            if t0 > t1 {
                return false;
            }
        }
    }
    t0 <= 1.0 && t1 >= 0.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_mesh() -> NavMesh {
        crate::NavmeshBuilder::new(Rect::new(0.0, 0.0, 10.0, 10.0))
            .build()
            .unwrap()
    }

    #[test]
    fn open_ground_straight_path_is_short() {
        let mesh = open_mesh();
        let path = mesh
            .find_path(Vec2::new(1.0, 1.0), Vec2::new(9.0, 9.0))
            .unwrap();
        // Smoothed: just start + goal (direct line of sight).
        assert_eq!(path.len(), 2, "path: {path:?}");
        assert_eq!(path[0], Vec2::new(1.0, 1.0));
        assert_eq!(path[1], Vec2::new(9.0, 9.0));
    }

    #[test]
    fn nearby_distinct_endpoints_keep_requested_goal() {
        let mesh = open_mesh();
        let start = Vec2::new(1.0, 1.0);
        let goal = Vec2::new(1.0000005, 1.0);

        let path = mesh.find_path(start, goal).unwrap();

        assert_eq!(path.first(), Some(&start));
        assert_eq!(path.last(), Some(&goal), "path: {path:?}");
    }

    #[test]
    fn path_routes_around_a_blocking_obstacle() {
        // A wall across the middle, with a gap on the left side only.
        let mesh = crate::NavmeshBuilder::new(Rect::new(0.0, 0.0, 10.0, 10.0))
            .obstacle(Rect::new(3.0, 4.0, 10.0, 6.0))
            .build()
            .unwrap();
        let path = mesh
            .find_path(Vec2::new(5.0, 1.0), Vec2::new(5.0, 9.0))
            .unwrap();
        // Every waypoint must clear the inflated wall (inflated by 0.5).
        let wall = Rect::new(3.0, 4.0, 10.0, 6.0).inflated(0.5);
        for w in &path {
            assert!(!wall.contains(*w), "waypoint {w:?} inside inflated wall");
        }
        // And every leg must clear it too.
        for leg in path.windows(2) {
            assert!(
                line_of_sight(leg[0], leg[1], &[wall]),
                "leg {leg:?} crosses the wall"
            );
        }
        // The route must actually go around the left end (x < 3).
        assert!(
            path.iter().any(|w| w.x < 3.0),
            "path never went around: {path:?}"
        );
        assert!(path.len() >= 3, "path should detour: {path:?}");
    }

    #[test]
    fn blocked_start_is_snapped_to_walkable_ground() {
        let mesh = crate::NavmeshBuilder::new(Rect::new(0.0, 0.0, 10.0, 10.0))
            .obstacle(Rect::new(4.0, 4.0, 6.0, 6.0))
            .build()
            .unwrap();
        let blocked_start = Vec2::new(5.0, 5.0);
        let path = mesh.find_path(blocked_start, Vec2::new(1.0, 1.0)).unwrap();

        assert_ne!(path[0], blocked_start);
        assert!(
            mesh.inflated_obstacles
                .iter()
                .all(|obstacle| !obstacle.contains(path[0])),
            "first waypoint must be outside inflated obstacles: {:?}",
            path[0]
        );
        for leg in path.windows(2) {
            assert!(line_of_sight(leg[0], leg[1], &mesh.inflated_obstacles));
        }
    }

    #[test]
    fn unreachable_goal_returns_clean_error_not_panic() {
        // Goal sealed inside a ring of obstacles (goal cell blocked).
        let mesh = crate::NavmeshBuilder::new(Rect::new(0.0, 0.0, 10.0, 10.0))
            .obstacle(Rect::new(4.0, 4.0, 6.0, 6.0))
            .build()
            .unwrap();
        let err = mesh
            .find_path(Vec2::new(1.0, 1.0), Vec2::new(5.0, 5.0))
            .unwrap_err();
        assert_eq!(
            err,
            NavmeshError::GoalUnreachable {
                goal: Vec2::new(5.0, 5.0)
            }
        );
    }

    #[test]
    fn identical_blocked_start_and_goal_are_unreachable() {
        let mesh = crate::NavmeshBuilder::new(Rect::new(0.0, 0.0, 10.0, 10.0))
            .obstacle(Rect::new(4.0, 4.0, 6.0, 6.0))
            .build()
            .unwrap();
        let point = Vec2::new(5.0, 5.0);
        assert_eq!(
            mesh.find_path(point, point),
            Err(NavmeshError::GoalUnreachable { goal: point })
        );
    }

    #[test]
    fn sealed_off_goal_with_walkable_ground_returns_no_path() {
        // Goal on walkable ground but walled off by a full barrier.
        let mesh = crate::NavmeshBuilder::new(Rect::new(0.0, 0.0, 10.0, 10.0))
            .obstacle(Rect::new(0.0, 4.0, 10.0, 6.0))
            .build()
            .unwrap();
        let err = mesh
            .find_path(Vec2::new(5.0, 1.0), Vec2::new(5.0, 9.0))
            .unwrap_err();
        assert!(
            matches!(err, NavmeshError::NoPath { .. }),
            "expected NoPath, got {err:?}"
        );
    }

    #[test]
    fn fully_blocked_bounds_reports_no_walkable_area() {
        let mesh = crate::NavmeshBuilder::new(Rect::new(0.0, 0.0, 4.0, 4.0))
            .obstacle(Rect::new(0.0, 0.0, 4.0, 4.0))
            .build()
            .unwrap();
        assert!(mesh.triangles.is_empty());
        let err = mesh
            .find_path(Vec2::new(1.0, 1.0), Vec2::new(3.0, 3.0))
            .unwrap_err();
        assert_eq!(err, NavmeshError::NoWalkableArea);
    }

    #[test]
    fn malformed_mesh_indices_are_rejected_without_panicking() {
        let mut mesh = open_mesh();
        for triangle in &mut mesh.triangles {
            triangle.verts[0] = u32::MAX;
        }
        assert!(matches!(
            mesh.find_path(Vec2::new(1.0, 1.0), Vec2::new(9.0, 9.0)),
            Err(NavmeshError::InvalidMesh(_))
        ));
        assert_eq!(mesh.triangle_containing(Vec2::new(1.0, 1.0)), None);

        let mut mesh = open_mesh();
        mesh.neighbours[0].push(usize::MAX);
        assert!(matches!(
            mesh.find_path(Vec2::new(1.0, 1.0), Vec2::new(9.0, 9.0)),
            Err(NavmeshError::InvalidMesh(_))
        ));

        let mut value = serde_json::to_value(open_mesh()).unwrap();
        value["triangles"][0]["verts"][0] = serde_json::json!(u32::MAX);
        assert!(serde_json::from_value::<NavMesh>(value).is_err());
    }

    #[test]
    fn fabricated_adjacency_between_disconnected_triangles_is_rejected() {
        let mut mesh = open_mesh();
        let mut disconnected_pair = None;
        'search: for i in 0..mesh.triangles.len() {
            for j in i + 1..mesh.triangles.len() {
                let shared = mesh.triangles[i]
                    .verts
                    .iter()
                    .filter(|&&vertex| mesh.triangles[j].verts.contains(&vertex))
                    .count();
                if shared != 2 {
                    disconnected_pair = Some((i, j));
                    break 'search;
                }
            }
        }
        let (a, b) = disconnected_pair.expect("open mesh must have non-adjacent triangles");
        mesh.neighbours[a].push(b);
        mesh.neighbours[b].push(a);

        assert!(matches!(
            mesh.find_path(Vec2::new(1.0, 1.0), Vec2::new(9.0, 9.0)),
            Err(NavmeshError::InvalidMesh(_))
        ));
    }

    #[test]
    fn omitted_shared_edge_adjacency_is_rejected() {
        let mut mesh = open_mesh();
        let (a, b) = mesh
            .neighbours
            .iter()
            .enumerate()
            .find_map(|(a, neighbours)| neighbours.first().map(|&b| (a, b)))
            .expect("open mesh has adjacent triangles");
        mesh.neighbours[a].retain(|&index| index != b);
        mesh.neighbours[b].retain(|&index| index != a);

        assert!(matches!(
            mesh.validate(),
            Err(NavmeshError::InvalidMesh(_))
        ));
        let serialized = serde_json::to_value(&mesh).unwrap();
        assert!(serde_json::from_value::<NavMesh>(serialized).is_err());
    }

    #[test]
    fn non_finite_path_endpoints_are_rejected() {
        let mesh = open_mesh();
        assert!(matches!(
            mesh.find_path(Vec2::new(f32::NAN, 1.0), Vec2::new(9.0, 9.0)),
            Err(NavmeshError::InvalidInput(_))
        ));
        assert_eq!(
            mesh.triangle_containing(Vec2::new(f32::INFINITY, 1.0)),
            None
        );
        assert_eq!(mesh.nearest_triangle(Vec2::new(f32::NAN, 1.0)), None);
    }

    #[test]
    fn nearest_triangle_ranks_extreme_finite_distances_without_overflow() {
        let triangle = |centroid| Triangle {
            verts: [0, 0, 0],
            centroid,
            area: AreaKind::Walkable,
        };
        let mesh = NavMesh {
            vertices: Vec::new(),
            triangles: vec![
                triangle(Vec2::new(-f32::MAX, 0.0)),
                triangle(Vec2::new(0.0, 0.0)),
            ],
            neighbours: vec![Vec::new(), Vec::new()],
            inflated_obstacles: Vec::new(),
            bounds: Rect::new(0.0, 0.0, 1.0, 1.0),
            agent_radius: 0.5,
        };

        assert_eq!(
            mesh.nearest_triangle(Vec2::new(f32::MAX, 0.0)),
            Some(1),
            "the origin triangle is closer than the triangle at negative f32::MAX"
        );
    }

    #[test]
    fn rough_terrain_costs_more_than_walkable() {
        assert_eq!(AreaKind::Walkable.cost_multiplier(), 1.0);
        assert_eq!(AreaKind::Rough.cost_multiplier(), 2.0);
        assert_eq!(AreaKind::Slow.cost_multiplier(), 4.0);
        // Triangles inside a rough rect carry the Rough kind.
        let mesh = crate::NavmeshBuilder::new(Rect::new(0.0, 0.0, 10.0, 10.0))
            .rough_area(Rect::new(0.0, 0.0, 5.0, 10.0), AreaKind::Rough)
            .build()
            .unwrap();
        assert!(mesh.triangles.iter().any(|t| t.area == AreaKind::Rough));
        assert!(mesh.triangles.iter().any(|t| t.area == AreaKind::Walkable));
    }

    #[test]
    fn agent_radius_presets() {
        assert_eq!(AgentRadiusPreset::Small.radius(), 0.3);
        assert_eq!(AgentRadiusPreset::Medium.radius(), 0.5);
        assert_eq!(AgentRadiusPreset::Large.radius(), 0.8);
        assert_eq!(AgentRadiusPreset::Custom { radius: 1.25 }.radius(), 1.25);
        // A large agent cannot fit through a 2 m gap; a small one can.
        let gap_mesh = |preset| {
            crate::NavmeshBuilder::new(Rect::new(0.0, 0.0, 10.0, 10.0))
                .agent(preset)
                .obstacle(Rect::new(0.0, 4.5, 4.0, 5.5))
                .obstacle(Rect::new(6.0, 4.5, 10.0, 5.5))
                .build()
                .unwrap()
        };
        assert!(gap_mesh(AgentRadiusPreset::Small)
            .find_path(Vec2::new(5.0, 1.0), Vec2::new(5.0, 9.0))
            .is_ok());
        assert!(gap_mesh(AgentRadiusPreset::Large)
            .find_path(Vec2::new(5.0, 1.0), Vec2::new(5.0, 9.0))
            .is_err());
    }

    #[test]
    fn astar_prefers_lower_triangle_index_on_equal_scores() {
        let triangle = Triangle {
            verts: [0, 1, 2],
            centroid: Vec2::new(0.0, 0.0),
            area: AreaKind::Walkable,
        };
        let mesh = NavMesh {
            vertices: Vec::new(),
            triangles: vec![triangle; 4],
            // Deliberately insert index 2 before index 1; the A* heap
            // must still expand index 1 first when their f-scores tie.
            neighbours: vec![vec![2, 1], vec![0, 3], vec![0, 3], vec![2, 1]],
            inflated_obstacles: Vec::new(),
            bounds: Rect::new(0.0, 0.0, 1.0, 1.0),
            agent_radius: 0.5,
        };

        assert_eq!(astar(&mesh, 0, 3), Some(vec![0, 1, 3]));
    }

    #[test]
    fn navmesh_config_serde_round_trip() {
        let cfg = crate::NavmeshConfig {
            bounds: Rect::new(0.0, 0.0, 10.0, 10.0),
            agent: AgentRadiusPreset::Large,
            obstacles: vec![Rect::new(2.0, 2.0, 4.0, 4.0)],
            rough_areas: vec![(Rect::new(6.0, 6.0, 8.0, 8.0), AreaKind::Slow)],
        };
        let json = serde_json::to_string(&cfg).unwrap();
        let back: crate::NavmeshConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back, cfg);
    }
}
