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

    /// Build the navmesh. Always succeeds (an empty result — zero
    /// triangles — is a valid mesh meaning "nowhere walkable"); only
    /// a degenerate config (zero-size bounds, non-positive radius)
    /// errors.
    pub fn build(&self) -> Result<NavMesh, NavmeshError> {
        let bounds = self.config.bounds;
        if bounds.width() <= 0.0 || bounds.depth() <= 0.0 {
            return Err(NavmeshError::InvalidConfig(
                "bounds must have positive width and depth".into(),
            ));
        }
        let radius = self.config.agent.radius();
        if !(radius > 0.0) {
            return Err(NavmeshError::InvalidConfig(
                "agent radius must be positive".into(),
            ));
        }
        // Cell size = agent diameter (so one cell always fits the
        // agent), floored at 0.25 m so tiny agents don't explode the
        // grid on large maps.
        let cell = (radius * 2.0).max(0.25);
        let nx = (bounds.width() / cell).ceil().max(1.0) as usize;
        let nz = (bounds.depth() / cell).ceil().max(1.0) as usize;
        let cell_w = bounds.width() / nx as f32;
        let cell_d = bounds.depth() / nz as f32;

        let inflated: Vec<Rect> = self
            .config
            .obstacles
            .iter()
            .map(|r| r.inflated(radius))
            .collect();

        // Walkable cells: a cell is blocked when its rect overlaps any
        // inflated obstacle (touching an edge does not block).
        let mut walkable = vec![true; nx * nz];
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
        let corner = |i: usize, j: usize,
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
                for verts in [[a, b, c], [a, c, d]] {
                    let centroid = Vec2::new(
                        (vertices[verts[0] as usize].x
                            + vertices[verts[1] as usize].x
                            + vertices[verts[2] as usize].x)
                            / 3.0,
                        (vertices[verts[0] as usize].z
                            + vertices[verts[1] as usize].z
                            + vertices[verts[2] as usize].z)
                            / 3.0,
                    );
                    let mut area = AreaKind::Walkable;
                    for (rect, kind) in &self.config.rough_areas {
                        if rect.contains(centroid) {
                            area = *kind; // later entries win
                        }
                    }
                    triangles.push(Triangle { verts, centroid, area });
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
