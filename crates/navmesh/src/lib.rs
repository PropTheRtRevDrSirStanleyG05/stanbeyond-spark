//! STANBEYOND Spark — navmesh crate (launch-competitiveness item 27)
//!
//! A* pathfinding over a generated navmesh, plus a path follower.
//! Pure Rust, no GPU, no dependency on the physics crate's internals:
//! the builder takes plain inputs (a bounds rect, obstacle rects, and
//! optional rough-terrain rects) and produces walkable triangles.
//!
//! Pipeline:
//! 1. [`NavmeshBuilder`] inflates every obstacle by the agent radius,
//!    rasterises the bounds into a grid of cells (cell size = agent
//!    diameter), and emits two triangles per walkable cell, with
//!    edge-adjacency precomputed.
//! 2. [`NavMesh::find_path`] runs A* over triangle centroids, then
//!    smooths the waypoint list with a line-of-sight pass against the
//!    inflated obstacles.
//! 3. [`PathFollower`] advances an agent along the waypoint list at a
//!    fixed speed.
//!
//! All setup values are dropdown-friendly enums ([`AgentRadiusPreset`],
//! [`AreaKind`]) and serde JSON, so the editor can expose them as
//! dropdowns/checkboxes with no free-form input.

pub mod builder;
pub mod follower;
pub mod types;

pub use builder::{NavmeshBuilder, NavmeshConfig};
pub use follower::PathFollower;
pub use types::{
    AgentRadiusPreset, AreaKind, NavMesh, NavmeshError, Rect, Triangle, Vec2,
};

/// Find a smoothed waypoint path across a navmesh.
///
/// Convenience wrapper over [`NavMesh::find_path`]: `start` and `goal`
/// are world positions on the XZ plane. Returns `Err` (never panics)
/// when the goal cannot be reached.
pub fn find_path(mesh: &NavMesh, start: Vec2, goal: Vec2) -> Result<Vec<Vec2>, NavmeshError> {
    mesh.find_path(start, goal)
}
