# destructible — Destructible Props

Round 5, item 39. Fracture on impact. Headless: no physics engine,
no rendering — this crate decides *what* breaks into *what*, and the
physics worker turns the pieces into live bodies.

## API

- `FracturePlan { piece_count (2–64), fracture_threshold,
  min_piece_speed, max_piece_speed, max_spin }` — editor
  dropdown/slider values. `validate()` rejects bad plans.
- `Prop { name, center, half_extents, plan }` — an axis-aligned box.
- `fracture(&prop, impact_force, impact_point, impact_direction)` —
  returns `FractureResult::Intact { impact_force }` below the
  threshold, or `FractureResult::Fractured { pieces }` at/above it.
  Launch speed scales linearly from `min_piece_speed` at the threshold
  to `max_piece_speed` at 3× the threshold; pieces nearer the impact
  fly faster (40–100% of the launch speed). Deterministic: the same
  impact always spawns the same pieces (seeded hash jitter, no RNG).
- `Piece { id, center, half_extents, velocity, angular_velocity,
  mass_fraction }` — a sub-box of the prop's bounds. Mass fractions
  sum to exactly 1.0. `Piece::hull_vertices()` returns the 8 box
  corners in world space: the convex hull of the piece, ready for the
  physics worker. Velocities point away from the impact point.

## Physics seam (physics worker)

On a `Fractured` result the game loop should: remove (or disable) the
original prop's Rapier body, then spawn one dynamic Rapier body per
piece — collider from `piece.hull_vertices()` as a convex hull,
mass from `mass_fraction * prop_mass`, initial linear velocity from
`piece.velocity`, angular velocity from `piece.angular_velocity`.
Impact force comes from the physics worker's collision events, in the
same force units as `fracture_threshold` — the two sides must agree
on that unit, or the threshold will feel wrong. Pieces are plain
boxes today: a prop whose mesh is not a box still fractures into
box pieces (the hull of each piece is exact for its sub-box, but the
union of sub-boxes is the prop's box, not its mesh). Real
mesh-shaped fragments need the importers' mesh bounds — a later
phase.

## Tests (6)

`cargo test -p destructible` — soft tap stays whole (and exactly at
threshold fractures), hard impact spawns exactly the planned piece
count (checked for 2, 3, 5, 8, 12, 27 pieces), pieces fly apart from
the impact (velocity·away > 0 for every piece, every piece moves,
mass fractions sum to 1, pieces stay inside the prop bounds, hulls
have 8 vertices), harder hits fly faster, deterministic + serde
round-trip (prop and result), invalid plans rejected.
