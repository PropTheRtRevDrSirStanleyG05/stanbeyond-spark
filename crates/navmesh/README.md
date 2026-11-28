# navmesh — Navmesh + A* Pathfinding (launch item 27)

Pure-Rust navmesh builder, A* pathfinder, and path follower. No GPU,
no dependency on the physics crate's internals.

## What it does

- `NavmeshBuilder` — takes plain inputs (a bounds `Rect`, obstacle
  rects, optional rough-terrain rects, an `AgentRadiusPreset`) and
  emits a `NavMesh` of walkable triangles. Obstacles are inflated by
  the agent radius; grid cells are sized to the agent diameter; two
  triangles per walkable cell; edge adjacency precomputed. A* cost is
  step distance × the target triangle's terrain multiplier
  (Walkable 1.0 / Rough 2.0 / Slow 4.0), so paths prefer cheap ground.
- `NavMesh::find_path(start, goal)` — A* over triangle centroids,
  then line-of-sight smoothing against the inflated obstacles.
  Returns `Result<Vec<Vec2>, NavmeshError>` — an unreachable goal is
  a clean error (`GoalUnreachable` when the goal sits on blocked
  ground, `NoPath` when it is walled off), never a panic.
- `PathFollower` — advances an agent along the waypoint list at a
  speed; consumes as many waypoints as the travelled distance covers
  and stops exactly on the goal (no overshoot, even on a huge `dt`).

## Editor seam (UI worker)

- Setup is dropdowns only: `AgentRadiusPreset::dropdown_options()`
  (Small 0.3 m / Medium 0.5 m / Large 0.8 m / Custom) and the
  `AreaKind` of each rough rect. Obstacles come from placed objects
  (the editor already knows their footprints) — there is no collider
  import here.
- Store `NavmeshConfig` (serde JSON) in the project file; rebuild the
  mesh when objects move. Keep one mesh per agent-size preset that is
  actually used (rebuilding is cheap: a 10×10 m Medium mesh is 200
  triangles).
- Enemy AI (item 25) calls `find_path` once per repath and feeds the
  waypoints to a `PathFollower` stepped each frame.

## Renderer / physics seams

- No renderer work: the mesh is data, not drawn geometry. (A debug
  draw of `mesh.triangles` is a one-liner for the renderer worker if
  wanted.)
- No physics dependency by design: if the physics worker later wants
  obstacle rects derived from Rapier colliders, it hands this crate
  `Rect`s — this crate never reads physics types.
- **Known gap:** the mesh is a flat grid triangulation, not a
  Recast-style polygon mesh — triangle counts grow with area
  (~2 triangles per agent-diameter cell), and there is no heightfield
  slope input yet (callers pass unwalkable cells as obstacle rects).
  Slopes, off-mesh links (jumps/ladders), and 3D (multi-floor) meshes
  are future work, not in v0.1 scope.

## Tests

`cargo test -p navmesh` — 16 tests: straight path, detour around a
wall (waypoints + legs clear the inflated wall), unreachable-goal
error, sealed-off `NoPath`, fully-blocked `NoWalkableArea`, terrain
costs, agent-size gap test (Small fits a 2 m gap, Large does not),
serde round-trips, triangle/adjacency counts, follower reaches goal
/ never overshoots / empty path / remaining distance.
