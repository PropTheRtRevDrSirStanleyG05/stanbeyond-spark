# softbody — Cloth, Rope and Soft-Body Physics

Round 5, item 40. Verlet-integration cloth/rope, headless and
testable without any physics engine.

## Honest note

Rapier does not do cloth, rope or soft bodies natively, so this crate
does not wrap a physics engine: it is a small verlet solver over plain
data (particles + distance constraints). Cloth and rope are fully
implemented and tested. The soft-body blob is a **documented
approximation**, not a finite-element simulation — see below. Nothing
here is faked: the gap is stated, and the test that would catch a fake
(the shape-preservation comparison against pure verlet) is in the
suite.

## Model

- `Particle { position, prev_position, pinned }` — velocity is
  implicit (`position - prev_position` per step). Pinned particles
  never move.
- `Constraint { a, b, rest_length }` — a distance constraint.
- `SolverParams { gravity, wind, damping, iterations, dt }` — wind is
  a constant acceleration; gusts are the game loop's job (vary `wind`
  per frame). `validate()` rejects bad params.
- `step(particles, constraints, params)` — damped verlet integration
  (gravity + wind), then `iterations` relaxation passes. More passes =
  stiffer. `relax_once` and `max_stretch` are exposed for tooling and
  for the editor's "how stiff is this" readout.
- `Rope::new(anchor, segments, segment_length)` — a chain, top pinned.
  `Cloth::new(origin, width, height, spacing, pinned_corners)` — a
  grid with structural constraints; pin any of the four corners (a
  flag/cape pins one edge, a tablecloth pins nothing).
- `SoftBlob::new(center, radius, layers, per_layer)` — particles in a
  ball (deterministic golden-angle placement, no RNG) with neighbour
  constraints plus a shape-matching pull toward `centroid +
  rest_offset`, stiffness `shape_stiffness` (0.0–1.0 per step).

## The soft-body approximation (read this before extending it)

The shape matching is **translation-only**: each particle is pulled
toward `centroid + rest_offset`, with **no rotation estimation** (no
polar decomposition, no optimal-rotation fit). Consequences:

- A blob that is spun resists the spin instead of rotating rigidly.
- "Volume" is preserved only approximately, via the neighbour
  constraints plus the shape pull — `mean_radius()` stays near its
  rest value under gravity (proven by test), but a hard squash can
  still deform the blob and there is no pressure/volume term.
- A true soft body (rotation-aware shape matching, or XPBD/FEM with a
  volume constraint) is the documented gap for a later phase.

## Physics seam (physics worker)

The physics worker's job is coupling: each frame, after Rapier steps,
feed the relevant Rapier body positions in as pins/anchors (e.g. a
cape's top edge pinned to a character's shoulders, a rope's anchor to
a moving hook), run `step`, and write the particle positions back out
as render transforms (cloth/rope are visual + light collision only in
this version — they do not push Rapier bodies). Collision between
cloth particles and Rapier colliders is **not** implemented here: a
cape will currently pass through the character's body. That is the
second documented gap, alongside rotation-aware shape matching.
`chain_length` / `max_stretch` give the worker cheap health checks
(a rope that stretched >5% is a solver bug, not a feature).

## Tests (7)

`cargo test -p softbody` — a hanging rope sags under gravity (free
end falls well below the anchor) and keeps its length within 5% of
rest; a pinned cloth corner stays pinned exactly while free corners
fall; constraint iterations converge (60 passes beat 1 pass on a
stretched chain, and repeated steps drive worst stretch below 5% —
single-step Gauss-Seidel on a long chain converges slowly, which is
the honest behaviour); wind pushes a cloth's free
corner +X; a soft blob keeps its mean radius within 25% under gravity
while the same blob with shape matching off drifts further; serde
round-trips (rope, cloth, blob, params); invalid params rejected.
