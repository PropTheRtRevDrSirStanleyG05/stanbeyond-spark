//! Navmesh generation from plain inputs (bounds + obstacle rects).
//!
//! The builder deliberately takes no physics-crate types: the editor
//! (or the physics worker, later) hands it the obstacle rects it
//! already knows — e.g. derived from placed objects — and gets back a
//! [`NavMesh`]. A heightfield input is supported as a list of blocked
//! cells: callers that own height data pass `block_cell` rects for
//! cells whose slope/height is unwalkable.

use crate::types::{AgentRadiusPreset, AreaKind, NavMesh, NavmeshError, Rect, Triangle, Vec2};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Limit generated grids to keep an accidental or hostile config from
/// allocating an unbounded number of cells and triangles.
const MAX_GRID_CELLS: usize = 65_536;

/// Serializable builder input — what the editor stores in the project
/// file and hands to the builder (dropdown values only).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NavmeshConfig {
    pub bounds: Rect,
    #[serde(default)]
    pub agent: AgentRadiusPreset,
    #[serde(default)]
    pub obstacles: Vec<Rect>,
    /// (rect, terrain kind) pairs; later entries win on overlap.
    #[serde(default)]
    pub rough_areas: Vec<(Rect, AreaKind)>,
}

/// Builder for [`NavMesh`].
#[derive(Debug, Clone)]
pub struct NavmeshBuilder {
    config: NavmeshConfig,
}

impl NavmeshBuilder {
    pub fn new(bounds: Rect) -> Self {
        Self {
            config: NavmeshConfig {
                bounds,
                agent: AgentRadiusPreset::default(),
                obstacles: Vec::new(),
                rough_areas: Vec::new(),
            },
        }
    }

    pub fn from_config(config: NavmeshConfig) -> Self {
        Self { config }
    }

    pub fn agent(mut self, preset: AgentRadiusPreset) -> Self {
        self.config.agent = preset;
        self
    }

    /// Add one obstacle rect (a wall, building, prop footprint…).
    pub fn obstacle(mut self, rect: Rect) -> Self {
        self.config.obstacles.push(rect);
        self
    }

    pub fn obstacles(mut self, rects: impl IntoIterator<Item = Rect>) -> Self {
        self.config.obstacles.extend(rects);
        self
    }

    /// Mark a rect as rough/slow terrain (mud, deep snow). Triangles
    /// whose centroid falls inside get the higher traversal cost.
    pub fn rough_area(mut self, rect: Rect, kind: AreaKind) -> Self {
        self.config.rough_areas.push((rect, kind));
        self
    }

    /// Build the navmesh. An empty result (zero triangles) is a valid mesh
    /// meaning "nowhere walkable"; invalid or oversized configs return an error.
    pub fn build(&self) -> Result<NavMesh, NavmeshError> {
        let bounds = self.config.bounds;
        if !bounds.is_finite() || bounds.width() <= 0.0 || bounds.depth() <= 0.0 {
            return Err(NavmeshError::InvalidConfig(
                "bounds must be finite and have positive width and depth".into(),
            ));
        }
        if let AgentRadiusPreset::Custom { radius } = self.config.agent {
            if !radius.is_finite() || radius <= 0.0 {
                return Err(NavmeshError::InvalidConfig(
                    "custom agent radius must be finite and positive".into(),
                ));
            }
        }
        let radius = self.config.agent.radius();
        if !radius.is_finite() || radius <= 0.0 {
            return Err(NavmeshError::InvalidConfig(
                "agent radius must be finite and positive".into(),
            ));
        }
        if self
            .config
            .obstacles
            .iter()
            .chain(self.config.rough_areas.iter().map(|(rect, _)| rect))
            .any(|rect| !rect.is_finite())
        {
            return Err(NavmeshError::InvalidConfig(
                "obstacles and rough areas must have finite ordered bounds".into(),
            ));
        }
        // Cell size = agent diameter (so one cell always fits the
        // agent), floored at 0.25 m so tiny agents don't explode the
        // grid on large maps.
        let cell = (radius * 2.0).max(0.25);
        if !cell.is_finite() || cell <= 0.0 {
            return Err(NavmeshError::InvalidConfig(
                "agent radius produces an invalid grid cell size".into(),
            ));
        }
        let nx_f = ((bounds.width() as f64) / (cell as f64)).ceil().max(1.0);
        let nz_f = ((bounds.depth() as f64) / (cell as f64)).ceil().max(1.0);
        if !nx_f.is_finite()
            || !nz_f.is_finite()
            || nx_f > MAX_GRID_CELLS as f64
            || nz_f > MAX_GRID_CELLS as f64
        {
            return Err(NavmeshError::InvalidConfig(
                "navmesh grid exceeds the per-axis cell limit".into(),
            ));
        }
        let nx = nx_f as usize;
        let nz = nz_f as usize;
        let cell_count = nx.checked_mul(nz).filter(|&n| n <= MAX_GRID_CELLS);
        if cell_count.is_none() {
            return Err(NavmeshError::InvalidConfig(format!(
                "navmesh grid exceeds the {MAX_GRID_CELLS}-cell limit"
            )));
        }
        let cell_w = bounds.width() / nx as f32;
        let cell_d = bounds.depth() / nz as f32;

        let inflated: Vec<Rect> = self
            .config
            .obstacles
            .iter()
            .map(|r| r.inflated(radius))
            .collect();
        if inflated.iter().any(|rect| !rect.is_finite()) {
            return Err(NavmeshError::InvalidConfig(
                "inflating an obstacle exceeds finite coordinate bounds".into(),
            ));
        }

        // Walkable cells: a cell is blocked when its rect overlaps any
        // inflated obstacle (touching an edge does not block).
        let mut walkable = vec![true; cell_count.unwrap()];
        for j in 0..nz {
            for i in 0..nx {
                let cell_rect = Rect::new(
                    bounds.min_x + i as f32 * cell_w,
                    bounds.min_z + j as f32 * cell_d,
                    bounds.min_x + (i + 1) as f32 * cell_w,
                    bounds.min_z + (j + 1) as f32 * cell_d,
                );
                if inflated.iter().any(|o| o.overlaps(&cell_rect)) {
                    walkable[j * nx + i] = false;
                }
            }
        }

        // Shared corner vertices, keyed by grid corner (i, j).
        let mut vertex_index: HashMap<(usize, usize), u32> = HashMap::new();
        let mut vertices: Vec<Vec2> = Vec::new();
        let corner = |i: usize,
                      j: usize,
                      vertex_index: &mut HashMap<(usize, usize), u32>,
                      vertices: &mut Vec<Vec2>|
         -> u32 {
            *vertex_index.entry((i, j)).or_insert_with(|| {
                vertices.push(Vec2::new(
                    bounds.min_x + i as f32 * cell_w,
                    bounds.min_z + j as f32 * cell_d,
                ));
                (vertices.len() - 1) as u32
            })
        };

        let mut triangles: Vec<Triangle> = Vec::new();
        for j in 0..nz {
            for i in 0..nx {
                if !walkable[j * nx + i] {
                    continue;
                }
                let a = corner(i, j, &mut vertex_index, &mut vertices);
                let b = corner(i + 1, j, &mut vertex_index, &mut vertices);
                let c = corner(i + 1, j + 1, &mut vertex_index, &mut vertices);
                let d = corner(i, j + 1, &mut vertex_index, &mut vertices);
                if vertices[b as usize].x <= vertices[a as usize].x
                    || vertices[d as usize].z <= vertices[a as usize].z
                {
                    return Err(NavmeshError::InvalidConfig(
                        "grid cell dimensions collapse at this coordinate precision".into(),
                    ));
                }
                for verts in [[a, b, c], [a, c, d]] {
                    let centroid = Vec2::new(
                        ((vertices[verts[0] as usize].x as f64
                            + vertices[verts[1] as usize].x as f64
                            + vertices[verts[2] as usize].x as f64)
                            / 3.0) as f32,
                        ((vertices[verts[0] as usize].z as f64
                            + vertices[verts[1] as usize].z as f64
                            + vertices[verts[2] as usize].z as f64)
                            / 3.0) as f32,
                    );
                    let mut area = AreaKind::Walkable;
                    for (rect, kind) in &self.config.rough_areas {
                        if rect.contains(centroid) {
                            area = *kind; // later entries win
                        }
                    }
                    triangles.push(Triangle {
                        verts,
                        centroid,
                        area,
                    });
                }
            }
        }

        // Edge adjacency: triangles sharing an (unordered) edge.
        let mut neighbours: Vec<Vec<usize>> = vec![Vec::new(); triangles.len()];
        let mut edge_map: HashMap<(u32, u32), Vec<usize>> = HashMap::new();
        for (ti, t) in triangles.iter().enumerate() {
            for e in 0..3 {
                let (v0, v1) = (t.verts[e], t.verts[(e + 1) % 3]);
                let key = if v0 < v1 { (v0, v1) } else { (v1, v0) };
                edge_map.entry(key).or_default().push(ti);
            }
        }
        for tris in edge_map.values() {
            for &a in tris {
                for &b in tris {
                    if a != b && !neighbours[a].contains(&b) {
                        neighbours[a].push(b);
                    }
                }
            }
        }

        Ok(NavMesh {
            vertices,
            triangles,
            neighbours,
            inflated_obstacles: inflated,
            bounds,
            agent_radius: radius,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builder_triangle_counts_match_walkable_cells() {
        // 10x10, medium agent -> 1 m cells -> 100 cells, 200 triangles.
        let mesh = NavmeshBuilder::new(Rect::new(0.0, 0.0, 10.0, 10.0))
            .build()
            .unwrap();
        assert_eq!(mesh.triangles.len(), 200);
        assert_eq!(mesh.vertices.len(), 121);
        // Every triangle has exactly the neighbours sharing its edges
        // (interior triangles have 3, edge triangles fewer).
        for (i, nbs) in mesh.neighbours.iter().enumerate() {
            assert!(nbs.len() <= 3, "triangle {i} has {} neighbours", nbs.len());
            for &nb in nbs {
                assert!(mesh.neighbours[nb].contains(&i), "adjacency not symmetric");
            }
        }
    }

    #[test]
    fn obstacle_removes_triangles_and_keeps_adjacency_symmetric() {
        let mesh = NavmeshBuilder::new(Rect::new(0.0, 0.0, 10.0, 10.0))
            .obstacle(Rect::new(4.0, 4.0, 6.0, 6.0))
            .build()
            .unwrap();
        assert!(mesh.triangles.len() < 200);
        assert!(mesh.triangles.len() > 100);
        for (i, nbs) in mesh.neighbours.iter().enumerate() {
            for &nb in nbs {
                assert!(mesh.neighbours[nb].contains(&i));
            }
        }
    }

    #[test]
    fn degenerate_bounds_error() {
        let err = NavmeshBuilder::new(Rect::new(0.0, 0.0, 0.0, 10.0))
            .build()
            .unwrap_err();
        assert!(matches!(err, NavmeshError::InvalidConfig(_)));
    }

    #[test]
    fn rejects_grid_steps_that_collapse_at_large_coordinates() {
        let err = NavmeshBuilder::new(Rect::new(100_000_000.0, 0.0, 100_000_016.0, 1.0))
            .build()
            .unwrap_err();
        assert!(matches!(
            err,
            NavmeshError::InvalidConfig(message) if message.contains("coordinate precision")
        ));
    }

    #[test]
    fn validation_rejects_degenerate_triangle_geometry() {
        let mut mesh = NavmeshBuilder::new(Rect::new(0.0, 0.0, 2.0, 2.0))
            .build()
            .unwrap();
        let triangle = mesh.triangles[0].verts;
        mesh.vertices[triangle[2] as usize] = mesh.vertices[triangle[1] as usize];
        assert!(matches!(
            mesh.validate(),
            Err(NavmeshError::InvalidMesh(message)) if message.contains("area")
        ));
    }

    #[test]
    fn rejects_non_finite_bounds_obstacles_and_custom_radii() {
        let bad_bounds = Rect {
            min_x: f32::NAN,
            min_z: 0.0,
            max_x: 10.0,
            max_z: 10.0,
        };
        assert!(matches!(
            NavmeshBuilder::new(bad_bounds).build(),
            Err(NavmeshError::InvalidConfig(_))
        ));

        let bad_obstacle = Rect {
            min_x: 1.0,
            min_z: 1.0,
            max_x: f32::INFINITY,
            max_z: 2.0,
        };
        assert!(matches!(
            NavmeshBuilder::new(Rect::new(0.0, 0.0, 10.0, 10.0))
                .obstacle(bad_obstacle)
                .build(),
            Err(NavmeshError::InvalidConfig(_))
        ));

        for radius in [f32::NAN, f32::INFINITY, 0.0, -1.0] {
            assert!(matches!(
                NavmeshBuilder::new(Rect::new(0.0, 0.0, 10.0, 10.0))
                    .agent(AgentRadiusPreset::Custom { radius })
                    .build(),
                Err(NavmeshError::InvalidConfig(_))
            ));
        }
    }

    #[test]
    fn oversized_grid_and_obstacle_inflation_overflow_are_rejected() {
        assert!(matches!(
            NavmeshBuilder::new(Rect::new(0.0, 0.0, 100_000.0, 100_000.0)).build(),
            Err(NavmeshError::InvalidConfig(_))
        ));

        let far_obstacle = Rect::new(3.0e38, 3.0e38, 3.1e38, 3.1e38);
        assert!(matches!(
            NavmeshBuilder::new(Rect::new(0.0, 0.0, 10.0, 10.0))
                .agent(AgentRadiusPreset::Custom {
                    radius: f32::MAX / 2.0
                })
                .obstacle(far_obstacle)
                .build(),
            Err(NavmeshError::InvalidConfig(_))
        ));
    }

    #[test]
    fn navmesh_serde_round_trip() {
        let mesh = NavmeshBuilder::new(Rect::new(0.0, 0.0, 4.0, 4.0))
            .build()
            .unwrap();
        let json = serde_json::to_string(&mesh).unwrap();
        let back: NavMesh = serde_json::from_str(&json).unwrap();
        assert_eq!(back.triangles.len(), mesh.triangles.len());
        assert_eq!(back.vertices, mesh.vertices);
    }
}
