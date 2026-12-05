# softbody — Cloth, Rope and Soft-Body Physics

Round 5, item 40. A headless physics crate for Verlet-based cloth/rope and tetrahedral finite-element soft bodies.

## Honest note

Rapier has a native deformable-body API; the engine uses it as a zero-elasticity contact proxy for the custom FEM solver, not as a second elasticity/gravity solver. Cloth and rope still use a standalone Verlet solver over particles and distance constraints. The legacy `SoftBlob` is deprecated (kept for compatibility, see below); new code uses `TetrahedralBody::from_sphere_surface` for a real FEM blob.

For volumetric deformation, use the new `TetrahedralBody`: it evaluates a compressible Neo-Hookean strain energy over linear tetrahedral elements, derives internal forces from the energy gradient, and assembles density-weighted lumped masses. This is a physical constitutive model rather than a spring graph or a centroid-rest-offset pull. As with any finite-element solver, the mesh and time integration discretize continuum mechanics; this is not an exact closed-form continuum solution.

## Existing cloth and rope model

- `Particle { position, prev_position, pinned }` stores implicit Verlet velocity. Pinned particles do not move.
- `Constraint { a, b, rest_length }` stores a pairwise distance constraint.
- `SolverParams { gravity, wind, damping, iterations, dt }` controls the Verlet solver. Wind is a constant acceleration for that step; vary it in the game loop for gusts.
- `step(particles, constraints, params)` integrates damped Verlet motion, then relaxes the constraints. More passes converge closer to rest lengths.
- `Rope::new(anchor, segments, segment_length)` creates a chain with the top pinned. `Cloth::new(origin, width, height, spacing, pinned_corners)` creates a grid with structural constraints.
- `SoftBlob::new(center, radius, layers, per_layer)` is deprecated; see below. New code uses `TetrahedralBody::from_sphere_surface(center, radius, subdivisions, material)`.

## Tetrahedral FEM model

Create a body with `TetrahedralBody::new(rest_positions, tetrahedra, material)`. Each tetrahedron contains four distinct vertex indices and must have a positive, non-degenerate signed rest volume in the supplied index order. Every vertex must belong to at least one tetrahedron. Invalid topology, non-finite state, degenerate rest elements, and inverted current elements are rejected.

`NeoHookeanMaterial` takes Young's modulus, Poisson ratio, and density in one consistent unit system (SI uses pascals and kg/m³). The compressible Neo-Hookean energy density is

`W = μ/2 (I₁ − 3) − μ ln(J) + λ/2 ln(J)²`, for `J > 0`,

with Lamé parameters derived from Young's modulus and Poisson ratio. Tetrahedral first Piola–Kirchhoff stresses are integrated over rest volume and assembled into nodal internal forces. Mass is lumped equally to each element's four vertices. Pinned nodes hold their current positions and have zero velocity.

`TetrahedralBody::step(&FemStepParams)` applies gravity and wind accelerations, material forces, linear velocity damping, and semi-implicit Euler. It automatically subdivides the requested step using a wave-speed/minimum-element-altitude CFL estimate, with a hard substep cap. This explicit solver is intended for appropriately scaled meshes and materials; the timestep hint is not a proof of stability for every mesh. If an update would invert or collapse a tetrahedron, the step is rejected transactionally. `elastic_energy`, `elastic_forces`, `nodal_masses`, and `recommended_max_dt` expose diagnostics for tests and tooling.

`TetrahedralBody::from_convex_surface(positions, triangles, material)` builds an exact centroid fan for a closed, consistently wound convex triangle surface. For concave input, `TetrahedralBody::from_star_shaped_surface(positions, triangles, interior_point, material)` accepts a closed, connected, genus-zero surface plus an explicit point in its visibility kernel. It checks finite and distinct vertices, triangle area and indices, duplicate faces, edge winding/manifoldness, vertex links, connectedness, Euler characteristic, geometric triangle intersections, and the kernel witness before producing one positive-volume tetrahedron per input facet. The original triangles remain exact FEM boundary constraints, and tests verify the boundary face set and enclosed volume for a concave roof-dent mesh.

For non-star-shaped inputs, `TetrahedralBody::from_convex_cells(positions, boundary_triangles, convex_cells, material)` accepts a closed genus-zero exterior shell plus an explicit decomposition into closed convex cells. Every cell uses indices from the shared position pool; neighboring cells must have matching interface triangles. The constructor checks each shell, cell convexity, non-overlap, exact exterior-facet equality, and total volume before returning. Regression coverage includes a C-shaped prism that has no single visibility-kernel point and is exactly filled by five convex cells.

For the common case where no explicit decomposition is available, `TetrahedralBody::from_auto_convex_cells(positions, boundary_triangles, material)` computes one automatically: a star-shaped fan when the vertex centroid is a kernel witness, otherwise recursive axis-aligned plane bisection into convex cells (cut faces capped with shared, conforming triangles). The exterior is preserved geometrically — split only where a cut plane crossed it — and the result is re-validated by `from_convex_cells`. Honest limits: genus-zero closed 2-manifolds only; nested cut loops and pieces that stay non-convex after 6 bisection levels are rejected with an error, never approximated. Arbitrary PLCs are still not guaranteed; the fTetWild adapter remains the path for those.

`TetrahedralBody::from_sphere_surface(center, radius, subdivisions, material)` tetrahedralizes a sphere (icosphere surface, 0–3 subdivisions) as the FEM replacement for the legacy blob. `SoftBlob::to_fem_body(material)` converts an existing blob's rest shape (rest centroid + rest mean radius) to the same.

These in-process constructors are not general automatic constrained tetrahedralizers. For an optional native mesher, `TetrahedralBody::from_ftetwild_surface(positions, triangles, material, &options)` invokes an explicitly supplied fTetWild executable; the Rust crate does not fetch, link, build, or bundle fTetWild. The adapter writes a temporary OBJ, requests ASCII Medit output, enforces a timeout, parses and validates positive tetrahedra, then checks sampled output-boundary points plus aggregate surface area and enclosed volume against the input within tolerance. These are safety sanity checks, not a formal proof of exact PLC preservation. The input must be a closed, consistently wound triangle surface; the adapter does not guarantee support for every PLC, open/non-manifold complex, self-intersection, or cavity configuration. A configured integration test meshes the non-star-shaped C-prism and checks its volume within the configured envelope tolerance.

`FtetwildOptions::new(path)` defaults to an ideal edge length of 5% of the bounding-box diagonal, envelope tolerance ratio `0.001`, one worker, and a five-minute timeout. The path must name a compatible native `FloatTetwild_bin` executable. fTetWild is MPL-2.0; its configured dependency chain also carries notices and obligations (including Geogram BSD-3-Clause, oneTBB Apache-2.0, and GMP LGPLv3/GPLv2 choice when dynamically linked). Process separation is not a license safe harbor. If distributing the executable, package its exact source and notices and all runtime libraries appropriately. The audited scratch binary is not relocatable: it dynamically needs GMP, libgomp, and oneTBB and has a RUNPATH into its build directory, so do not ship that artifact as-is. No fTetWild or dependency source has been added to this workspace.

## Deformed surface mesh handoff

`TetrahedralBody::deformed_surface_mesh()` extracts a compact triangle list from the current FEM state. It removes faces shared by two tetrahedra, preserves outward winding for consistently oriented elements, computes area-weighted normals from the deformed positions, and includes `node_indices` to map each output vertex back to its FEM node. The method validates the body before producing the mesh and rejects non-manifold or inconsistently wound shared faces.

The renderer accepts this mesh through `render_to_image_with_deformed_surface` and `render_presented_with_deformed_surface`. It uploads the current positions, normals, and indices to GPU buffers each frame, applies the supplied `GameObject` transform/material, and replaces a matching scene object's normal draw. FEM positions are body-local for rendering.

## The legacy `SoftBlob` approximation (deprecated)

`SoftBlob` is deprecated: it is kept as a compatibility alias over the legacy verlet behaviour (the type and its tests keep passing; it is not deleted). New code should use `TetrahedralBody::from_sphere_surface` for a real continuum blob, or `SoftBlob::to_fem_body(material)` to convert an existing blob's rest shape.

The shape matching is translation-only: each particle is pulled toward `centroid + rest_offset`, with no rotation estimation, polar decomposition, or optimal-rotation fit. A spun blob therefore resists rotation, and its radius is preserved only approximately through neighbor constraints plus the shape pull; there is no pressure or volume term. Keep this API only where its low-cost heuristic behavior is acceptable. Use `TetrahedralBody` for material-based volumetric deformation.

## Physics seam

`PhysicsWorld` owns and advances `TetrahedralBody`, synchronizes its particles with a Rapier soft-body proxy at each 3D substep, and transfers contact-induced position/velocity changes back to the custom Neo-Hookean body. The proxy's elasticity, gravity, and damping are disabled; the custom FEM remains the sole material solver. `PhysicsWorld::add_tetrahedral_surface` offers the convex-only centroid-fan path; `add_star_shaped_tetrahedral_surface` accepts the validated star-shaped path when a kernel witness is supplied. For a convex-cell decomposition, build a body with `TetrahedralBody::from_convex_cells(...)` and pass it to `PhysicsWorld::add_tetrahedral_body`. For the optional fTetWild path, build the body with `TetrahedralBody::from_ftetwild_surface(...)` and pass it to the same method. `PhysicsWorld::step_verlet_with_contacts` retains one-way projection for externally owned Verlet particles; `step_verlet_with_two_way_contacts` adds mass-aware, frictionless, zero-restitution impulses to dynamic rigid bodies, including angular response for off-center contacts.

The crate-side authoring seam is `softbody::seam`: `build_from_spec(spec, origin, mesh)` turns a scene object's `SoftBodySpec` (kind/density/stiffness/mesh) into a runnable `SoftBodyInstance` — FEM bodies for `Fem`/`Blob`, Verlet systems for `Cloth`/`Rope` — with the stiffness→Young's-modulus mapping and mesh fallbacks documented in the module. `SoftBodyInstance::verlet_state` / `verlet_masses` feed the play loop's `step_verlet_with_*_contacts` call; `deformed_surface_mesh` feeds the renderer handoff. The integrator's `PhysicsWorld::add_soft_body_from_spec` and per-tick helper are integration work in the physics crate; the exact insertion spec is in `seam.rs` module docs.

## Tests

Run `cargo test -p softbody`. The suite covers rope sag and length, pinned cloth, constraint convergence, wind, the legacy blob's approximation, serde validation, and invalid state. FEM tests cover constitutive forces, mass conservation, gravity/pins, transactional inversion checks, boundary extraction, convex centroid fans, concave star-shaped tetrahedralization, and a non-star-shaped C-prism filled by an exact convex-cell decomposition, with overlap, nonconforming-interface, topology, volume, and boundary regressions. New coverage: automatic convex decomposition (C-prism and L-prism via `from_auto_convex_cells`, with open-shell rejection), the incremental convex hull (cube, stretched box, tetrahedron, interior/coincident points, degenerate rejections), the FEM sphere blob (radius preserved under gravity; conversion from a legacy `SoftBlob`), and the authoring seam (`build_from_spec` for all four kinds, mesh use, unit-cube fallback, Verlet state/masses). To also run the external fTetWild C-prism smoke test, set `STANBEYOND_FTETWILD_BIN=/path/to/FloatTetwild_bin` for that test invocation.
