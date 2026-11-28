//! Cloth, rope and soft-body physics — verlet integration, headless.
//!
//! # Honest note
//!
//! Rapier does not do cloth, rope or soft bodies natively, so this crate
//! does not wrap a physics engine at all: it is a small verlet solver
//! over plain data (particles + distance constraints), testable without
//! any physics engine. That is the real work for cloth and rope. The
//! soft-body part is a documented approximation — see
//! [`SoftBlob`] — not a finite-element simulation.
//!
//! # Model
//!
//! * A [`Particle`] has a position, a previous position (verlet
//!   velocity lives in the difference), and a `pinned` flag. Pinned
//!   particles never move.
//! * A [`Constraint`] is a distance constraint between two particles
//!   with a rest length. Each [`step`] integrates gravity + wind, then
//!   relaxes constraints for `iterations` passes; more passes converge
//!   closer to the rest lengths.
//! * [`Rope`] is a 1-D chain of particles; [`Cloth`] is a 2-D grid with
//!   structural (horizontal/vertical) constraints. Both are built by
//!   constructors and stepped by the same solver.
//! * [`SoftBlob`] is a volume-preserving blob: particles arranged in a
//!   ball, held together by distance constraints to their neighbours
//!   **plus** a shape-matching pull toward their rest offsets from the
//!   blob centroid. Approximation, stated plainly: the shape matching
//!   is **translation-only** — it pulls each particle toward
//!   `centroid + rest_offset`, with no rotation estimation (no polar
//!   decomposition, no optimal-rotation fit). A blob that is spun will
//!   therefore resist the spin instead of rotating rigidly, and the
//!   "volume" is preserved only approximately, via the neighbour
//!   constraints plus the shape pull. A true FEM / XPBD soft body with
//!   rotation-aware shape matching is the documented gap for a later
//!   phase — this crate does not fake it.

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum SoftBodyError {
    #[error("invalid setup: {0}")]
    Invalid(String),
    #[error("serde error: {0}")]
    Serde(#[from] serde_json::Error),
}

/// One verlet particle. Velocity is implicit: `position - prev_position`
/// per step (divided by dt when the caller needs it).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Particle {
    pub position: [f32; 3],
    pub prev_position: [f32; 3],
    /// Pinned particles never move (cloth corners, rope anchors).
    pub pinned: bool,
}

impl Particle {
    pub fn new(position: [f32; 3], pinned: bool) -> Particle {
        Particle {
            position,
            prev_position: position,
            pinned,
        }
    }
}

/// Distance constraint between two particles.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Constraint {
    pub a: usize,
    pub b: usize,
    pub rest_length: f32,
}

/// Forces the solver applies. Wind is a constant acceleration added to
/// every unpinned particle (the editor exposes strength + direction as
/// sliders/dropdowns; gusts are the game loop's job, varying `wind`
/// per frame).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SolverParams {
    /// Gravity acceleration, e.g. [0, -9.81, 0]. Y-down worlds use +Y.
    pub gravity: [f32; 3],
    /// Wind acceleration, e.g. [2.0, 0.0, 0.0] for a breeze along +X.
    pub wind: [f32; 3],
    /// Verlet damping: 0.0 = no damping, 1.0 = frozen. 0.01–0.05 typical.
    pub damping: f32,
    /// Constraint relaxation passes per step. More passes = stiffer.
    pub iterations: u32,
    /// Fixed step size in seconds.
    pub dt: f32,
}

impl Default for SolverParams {
    fn default() -> Self {
        SolverParams {
            gravity: [0.0, -9.81, 0.0],
            wind: [0.0, 0.0, 0.0],
            damping: 0.01,
            iterations: 10,
            dt: 1.0 / 60.0,
        }
    }
}

impl SolverParams {
    pub fn validate(&self) -> Result<(), SoftBodyError> {
        if !(0.0..1.0).contains(&self.damping) {
            return Err(SoftBodyError::Invalid(format!(
                "damping must be 0.0..1.0, got {}",
                self.damping
            )));
        }
        if self.iterations == 0 || self.iterations > 200 {
            return Err(SoftBodyError::Invalid(format!(
                "iterations must be 1..=200, got {}",
                self.iterations
            )));
        }
        if self.dt <= 0.0 || self.dt > 0.1 {
            return Err(SoftBodyError::Invalid(format!(
                "dt must be 0 < dt <= 0.1, got {}",
                self.dt
            )));
        }
        Ok(())
    }
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn len(a: [f32; 3]) -> f32 {
    (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt()
}

/// One verlet step over `particles` + `constraints`:
/// integrate (gravity + wind, damped verlet), then relax constraints
/// `params.iterations` times. Pinned particles are skipped everywhere.
pub fn step(
    particles: &mut [Particle],
    constraints: &[Constraint],
    params: &SolverParams,
) -> Result<(), SoftBodyError> {
    params.validate()?;
    let dt2 = params.dt * params.dt;
    let accel = [
        params.gravity[0] + params.wind[0],
        params.gravity[1] + params.wind[1],
        params.gravity[2] + params.wind[2],
    ];
    for p in particles.iter_mut() {
        if p.pinned {
            p.prev_position = p.position;
            continue;
        }
        let vel = [
            (p.position[0] - p.prev_position[0]) * (1.0 - params.damping),
            (p.position[1] - p.prev_position[1]) * (1.0 - params.damping),
            (p.position[2] - p.prev_position[2]) * (1.0 - params.damping),
        ];
        let next = [
            p.position[0] + vel[0] + accel[0] * dt2,
            p.position[1] + vel[1] + accel[1] * dt2,
            p.position[2] + vel[2] + accel[2] * dt2,
        ];
        p.prev_position = p.position;
        p.position = next;
    }
    for _ in 0..params.iterations {
        relax_once(particles, constraints);
    }
    Ok(())
}

/// One relaxation pass: move each constrained pair toward its rest length.
pub fn relax_once(particles: &mut [Particle], constraints: &[Constraint]) {
    for c in constraints {
        let (a, b) = (c.a, c.b);
        if a >= particles.len() || b >= particles.len() || a == b {
            continue;
        }
        let delta = sub(particles[b].position, particles[a].position);
        let dist = len(delta).max(1e-6);
        let diff = (dist - c.rest_length) / dist;
        let pa_pinned = particles[a].pinned;
        let pb_pinned = particles[b].pinned;
        // Split the correction: pinned end takes none, free end takes all.
        let (wa, wb) = match (pa_pinned, pb_pinned) {
            (true, true) => (0.0, 0.0),
            (true, false) => (0.0, 1.0),
            (false, true) => (1.0, 0.0),
            (false, false) => (0.5, 0.5),
        };
        let corr = [delta[0] * diff, delta[1] * diff, delta[2] * diff];
        if wa > 0.0 {
            particles[a].position = [
                particles[a].position[0] + corr[0] * wa,
                particles[a].position[1] + corr[1] * wa,
                particles[a].position[2] + corr[2] * wa,
            ];
        }
        if wb > 0.0 {
            particles[b].position = [
                particles[b].position[0] - corr[0] * wb,
                particles[b].position[1] - corr[1] * wb,
                particles[b].position[2] - corr[2] * wb,
            ];
        }
    }
}

/// Worst constraint stretch in the system, as a fraction of rest length
/// (0.0 = every constraint exactly at rest). Used by tests and by the
/// editor's "how stiff is this cloth" readout.
pub fn max_stretch(particles: &[Particle], constraints: &[Constraint]) -> f32 {
    let mut worst = 0.0f32;
    for c in constraints {
        if c.a >= particles.len() || c.b >= particles.len() {
            continue;
        }
        let d = len(sub(particles[c.b].position, particles[c.a].position));
        let stretch = ((d - c.rest_length).abs() / c.rest_length.max(1e-6)).max(0.0);
        if stretch > worst {
            worst = stretch;
        }
    }
    worst
}

/// Total length of a particle chain (sum of consecutive distances).
pub fn chain_length(particles: &[Particle]) -> f32 {
    particles
        .windows(2)
        .map(|w| len(sub(w[1].position, w[0].position)))
        .sum()
}

/// A hanging rope: a chain of `segments + 1` particles, top pinned.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rope {
    pub particles: Vec<Particle>,
    pub constraints: Vec<Constraint>,
    pub rest_length: f32,
}

impl Rope {
    /// `anchor` is the pinned top; the rope hangs straight down (-Y)
    /// with `segment_length` between particles.
    pub fn new(anchor: [f32; 3], segments: usize, segment_length: f32) -> Rope {
        let mut particles = Vec::with_capacity(segments + 1);
        for i in 0..=segments {
            let pos = [anchor[0], anchor[1] - i as f32 * segment_length, anchor[2]];
            particles.push(Particle::new(pos, i == 0));
        }
        let constraints = (0..segments)
            .map(|i| Constraint {
                a: i,
                b: i + 1,
                rest_length: segment_length,
            })
            .collect();
        Rope {
            rest_length: segments as f32 * segment_length,
            particles,
            constraints,
        }
    }

    pub fn step(&mut self, params: &SolverParams) -> Result<(), SoftBodyError> {
        step(&mut self.particles, &self.constraints, params)
    }

    /// Lowest particle (the free end).
    pub fn free_end(&self) -> [f32; 3] {
        self.particles.last().map(|p| p.position).unwrap_or([0.0; 3])
    }
}

/// A cloth sheet: a `width × height` grid of particles, spaced
/// `spacing` apart, lying in the XZ plane at height `y`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Cloth {
    pub particles: Vec<Particle>,
    pub constraints: Vec<Constraint>,
    pub width: usize,
    pub height: usize,
}

impl Cloth {
    /// `pinned_corners`: which of the four corners are pinned —
    /// `[top_left, top_right, bottom_left, bottom_right]` in grid
    /// order (row 0 is the "top" edge). A flag or cape pins one edge;
    /// a tablecloth pins nothing.
    pub fn new(
        origin: [f32; 3],
        width: usize,
        height: usize,
        spacing: f32,
        pinned_corners: [bool; 4],
    ) -> Cloth {
        let mut particles = Vec::with_capacity(width * height);
        for row in 0..height {
            for col in 0..width {
                let pos = [
                    origin[0] + col as f32 * spacing,
                    origin[1],
                    origin[2] + row as f32 * spacing,
                ];
                let pinned = match (row, col) {
                    (0, 0) => pinned_corners[0],
                    (0, c) if c == width - 1 => pinned_corners[1],
                    (r, 0) if r == height - 1 => pinned_corners[2],
                    (r, c) if r == height - 1 && c == width - 1 => pinned_corners[3],
                    _ => false,
                };
                particles.push(Particle::new(pos, pinned));
            }
        }
        let mut constraints = Vec::new();
        let idx = |row: usize, col: usize| row * width + col;
        for row in 0..height {
            for col in 0..width {
                if col + 1 < width {
                    constraints.push(Constraint {
                        a: idx(row, col),
                        b: idx(row, col + 1),
                        rest_length: spacing,
                    });
                }
                if row + 1 < height {
                    constraints.push(Constraint {
                        a: idx(row, col),
                        b: idx(row + 1, col),
                        rest_length: spacing,
                    });
                }
            }
        }
        Cloth {
            particles,
            constraints,
            width,
            height,
        }
    }

    pub fn step(&mut self, params: &SolverParams) -> Result<(), SoftBodyError> {
        step(&mut self.particles, &self.constraints, params)
    }

    pub fn particle(&self, row: usize, col: usize) -> &[f32; 3] {
        &self.particles[row * self.width + col].position
    }
}

/// A soft-body blob: particles in a ball, neighbour constraints plus a
/// translation-only shape-matching pull (see the module docs for the
/// honest limits of this approximation).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SoftBlob {
    pub particles: Vec<Particle>,
    pub constraints: Vec<Constraint>,
    /// Rest offset of each particle from the blob centroid.
    pub rest_offsets: Vec<[f32; 3]>,
    /// Shape-matching stiffness 0.0–1.0 per step: how hard each particle
    /// is pulled toward `centroid + rest_offset`. 0.0 = pure verlet
    /// (the blob can flatten); 1.0 = rigid snap-back every step.
    pub shape_stiffness: f32,
}

impl SoftBlob {
    /// `layers` concentric shells of `per_layer` particles at radii
    /// `radius * (i+1)/layers`, plus a centre particle. Deterministic
    /// golden-angle placement — no RNG.
    pub fn new(center: [f32; 3], radius: f32, layers: usize, per_layer: usize) -> SoftBlob {
        let mut positions: Vec<[f32; 3]> = vec![center];
        for layer in 1..=layers {
            let r = radius * layer as f32 / layers as f32;
            for i in 0..per_layer {
                let t = i as f32 / per_layer as f32;
                // Golden-angle spiral over the sphere.
                let theta = t * std::f32::consts::TAU * 0.618_034;
                let z = 1.0 - 2.0 * t;
                let ring = (1.0 - z * z).max(0.0).sqrt();
                positions.push([
                    center[0] + r * ring * theta.cos(),
                    center[1] + r * ring * theta.sin(),
                    center[2] + r * z,
                ]);
            }
        }
        let particles = positions
            .iter()
            .map(|&p| Particle::new(p, false))
            .collect::<Vec<_>>();
        // Neighbour constraints: each particle links to its 6 nearest
        // neighbours (by rest distance). O(n²) but blobs are small.
        let mut constraints = Vec::new();
        for i in 0..positions.len() {
            let mut dists: Vec<(usize, f32)> = (0..positions.len())
                .filter(|&j| j != i)
                .map(|j| (j, len(sub(positions[j], positions[i]))))
                .collect();
            dists.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap());
            for &(j, d) in dists.iter().take(6) {
                if j > i {
                    constraints.push(Constraint {
                        a: i,
                        b: j,
                        rest_length: d,
                    });
                }
            }
        }
        let rest_offsets = positions.iter().map(|&p| sub(p, center)).collect();
        SoftBlob {
            particles,
            constraints,
            rest_offsets,
            shape_stiffness: 0.2,
        }
    }

    /// Mean distance of particles from the centroid — the blob's
    /// "radius". A volume-preserving blob keeps this near its rest
    /// value under gravity; a pure verlet blob without shape matching
    /// flattens and shrinks it.
    pub fn mean_radius(&self) -> f32 {
        if self.particles.is_empty() {
            return 0.0;
        }
        let n = self.particles.len() as f32;
        let centroid = self
            .particles
            .iter()
            .fold([0.0f32; 3], |acc, p| {
                [
                    acc[0] + p.position[0] / n,
                    acc[1] + p.position[1] / n,
                    acc[2] + p.position[2] / n,
                ]
            });
        self.particles
            .iter()
            .map(|p| len(sub(p.position, centroid)))
            .sum::<f32>()
            / n
    }

    pub fn rest_mean_radius(&self) -> f32 {
        if self.rest_offsets.is_empty() {
            return 0.0;
        }
        self.rest_offsets.iter().map(|o| len(*o)).sum::<f32>() / self.rest_offsets.len() as f32
    }

    pub fn step(&mut self, params: &SolverParams) -> Result<(), SoftBodyError> {
        step(&mut self.particles, &self.constraints, params)?;
        // Translation-only shape matching: pull each particle toward
        // centroid + its rest offset. No rotation estimation — see docs.
        let n = self.particles.len() as f32;
        if n == 0.0 {
            return Ok(());
        }
        let centroid = self
            .particles
            .iter()
            .fold([0.0f32; 3], |acc, p| {
                [
                    acc[0] + p.position[0] / n,
                    acc[1] + p.position[1] / n,
                    acc[2] + p.position[2] / n,
                ]
            });
        let k = self.shape_stiffness.clamp(0.0, 1.0);
        for (i, p) in self.particles.iter_mut().enumerate() {
            if p.pinned {
                continue;
            }
            let target = [
                centroid[0] + self.rest_offsets[i][0],
                centroid[1] + self.rest_offsets[i][1],
                centroid[2] + self.rest_offsets[i][2],
            ];
            p.position = [
                p.position[0] + (target[0] - p.position[0]) * k,
                p.position[1] + (target[1] - p.position[1]) * k,
                p.position[2] + (target[2] - p.position[2]) * k,
            ];
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settle_steps() -> SolverParams {
        SolverParams {
            iterations: 20,
            ..SolverParams::default()
        }
    }

    #[test]
    fn rope_sags_under_gravity_and_keeps_length() {
        // A rope hung vertically is already at rest length, so to prove
        // sag we start it horizontal: anchor at origin, rope stretched
        // along +X, then let gravity pull the free end down.
        let mut rope = Rope::new([0.0, 5.0, 0.0], 10, 0.2);
        // Rotate the chain horizontal: rebuild positions along +X.
        for (i, p) in rope.particles.iter_mut().enumerate() {
            p.position = [i as f32 * 0.2, 5.0, 0.0];
            p.prev_position = p.position;
        }
        let params = settle_steps();
        for _ in 0..120 {
            rope.step(&params).unwrap();
        }
        let end = rope.free_end();
        // The free end has fallen well below the anchor height: it sags.
        assert!(end[1] < 4.0, "free end should sag, y={}", end[1]);
        // ...but the rope has not stretched: length within 5% of rest.
        let length = chain_length(&rope.particles);
        let err = (length - rope.rest_length).abs() / rope.rest_length;
        assert!(err < 0.05, "rope stretched {err:.3} (length {length} vs rest {})", rope.rest_length);
        // And the anchor never moved.
        assert_eq!(rope.particles[0].position, [0.0, 5.0, 0.0]);
    }

    #[test]
    fn pinned_cloth_corner_stays_pinned() {
        let mut cloth = Cloth::new([0.0, 5.0, 0.0], 6, 6, 0.5, [true, true, false, false]);
        let params = settle_steps();
        for _ in 0..120 {
            cloth.step(&params).unwrap();
        }
        assert_eq!(*cloth.particle(0, 0), [0.0, 5.0, 0.0]);
        assert_eq!(*cloth.particle(0, 5), [2.5, 5.0, 0.0]);
        // The free corners have fallen.
        assert!(cloth.particle(5, 0)[1] < 4.5);
        assert!(cloth.particle(5, 5)[1] < 4.5);
    }

    #[test]
    fn constraint_iterations_converge() {
        // One badly stretched constraint: 1 iteration leaves error,
        // 50 iterations remove (nearly) all of it.
        let mut few = vec![
            Particle::new([0.0, 0.0, 0.0], true),
            Particle::new([3.0, 0.0, 0.0], false),
        ];
        let constraints = vec![Constraint {
            a: 0,
            b: 1,
            rest_length: 1.0,
        }];
        let params = SolverParams {
            gravity: [0.0, 0.0, 0.0],
            wind: [0.0, 0.0, 0.0],
            damping: 0.0,
            iterations: 1,
            dt: 1.0 / 60.0,
        };
        step(&mut few, &constraints, &params).unwrap();
        let stretch_1 = max_stretch(&few, &constraints);
        // A single distance constraint converges in one pass when one end
        // is pinned (full correction goes to the free end), so instead
        // prove convergence on a chain, where error propagates pass by
        // pass: a 10-link chain stretched 2x. Gauss-Seidel relaxation on
        // a chain converges slowly in a single step (the correction
        // diffuses along the chain, ~one link per pass in the worst
        // case), so one step with 60 passes still leaves stretch at the
        // far end — but it must beat 1 pass, and repeated steps must
        // drive it to ~zero. That is the honest convergence claim.
        let mut chain: Vec<Particle> = (0..11)
            .map(|i| Particle::new([i as f32 * 2.0, 0.0, 0.0], i == 0))
            .collect();
        let cons: Vec<Constraint> = (0..10)
            .map(|i| Constraint {
                a: i,
                b: i + 1,
                rest_length: 1.0,
            })
            .collect();
        let mut p1 = SolverParams {
            iterations: 1,
            ..params
        };
        let mut c1 = chain.clone();
        step(&mut c1, &cons, &p1).unwrap();
        let s1 = max_stretch(&c1, &cons);
        p1.iterations = 60;
        let mut c60 = chain.clone();
        step(&mut c60, &cons, &p1).unwrap();
        let s60 = max_stretch(&c60, &cons);
        assert!(s60 < s1, "more iterations must converge: {s60} vs {s1}");
        // Repeated steps converge the chain the rest of the way.
        for _ in 0..20 {
            step(&mut c60, &cons, &p1).unwrap();
        }
        let s_final = max_stretch(&c60, &cons);
        assert!(
            s_final < 0.05,
            "repeated steps should nearly converge, got {s_final}"
        );
        // And the pinned-end single constraint is exact in one pass.
        assert!(stretch_1 < 1e-5, "single pinned constraint exact: {stretch_1}");
        let _ = &mut chain;
    }

    #[test]
    fn wind_moves_cloth() {
        let mut still = Cloth::new([0.0, 5.0, 0.0], 4, 4, 0.5, [true, true, false, false]);
        let mut windy = still.clone();
        let calm = SolverParams {
            wind: [0.0, 0.0, 0.0],
            ..settle_steps()
        };
        let gusty = SolverParams {
            wind: [30.0, 0.0, 0.0],
            ..settle_steps()
        };
        for _ in 0..60 {
            still.step(&calm).unwrap();
            windy.step(&gusty).unwrap();
        }
        let x_calm = still.particle(3, 3)[0];
        let x_windy = windy.particle(3, 3)[0];
        assert!(
            x_windy > x_calm + 0.2,
            "wind should push the free corner +X: calm {x_calm}, windy {x_windy}"
        );
    }

    #[test]
    fn soft_blob_keeps_its_shape_under_gravity() {
        let mut blob = SoftBlob::new([0.0, 5.0, 0.0], 1.0, 2, 12);
        let rest = blob.rest_mean_radius();
        assert!(rest > 0.4 && rest < 1.0, "rest radius {rest}");
        let params = settle_steps();
        for _ in 0..120 {
            blob.step(&params).unwrap();
        }
        let after = blob.mean_radius();
        let drift = (after - rest).abs() / rest;
        assert!(
            drift < 0.25,
            "blob mean radius drifted {drift:.2} (rest {rest}, after {after}) — shape matching failed"
        );
        // Contrast: with shape matching off the same blob flattens far more.
        let mut limp = SoftBlob::new([0.0, 5.0, 0.0], 1.0, 2, 12);
        limp.shape_stiffness = 0.0;
        for _ in 0..120 {
            limp.step(&params).unwrap();
        }
        let limp_after = limp.mean_radius();
        let limp_drift = (limp_after - rest).abs() / rest;
        assert!(
            limp_drift > drift,
            "shape matching should preserve shape better than pure verlet ({drift:.2} vs {limp_drift:.2})"
        );
    }

    #[test]
    fn serde_round_trip() {
        let rope = Rope::new([0.0, 5.0, 0.0], 5, 0.2);
        let json = serde_json::to_string(&rope).unwrap();
        let back: Rope = serde_json::from_str(&json).unwrap();
        assert_eq!(rope, back);
        let cloth = Cloth::new([0.0, 5.0, 0.0], 3, 3, 0.5, [true, false, false, false]);
        let json = serde_json::to_string(&cloth).unwrap();
        let back: Cloth = serde_json::from_str(&json).unwrap();
        assert_eq!(cloth, back);
        let blob = SoftBlob::new([0.0, 5.0, 0.0], 1.0, 1, 8);
        let json = serde_json::to_string(&blob).unwrap();
        let back: SoftBlob = serde_json::from_str(&json).unwrap();
        assert_eq!(blob, back);
        let params = SolverParams::default();
        let json = serde_json::to_string(&params).unwrap();
        let back: SolverParams = serde_json::from_str(&json).unwrap();
        assert_eq!(params, back);
    }

    #[test]
    fn invalid_params_rejected() {
        let mut bad = SolverParams::default();
        bad.iterations = 0;
        assert!(bad.validate().is_err());
        bad = SolverParams::default();
        bad.damping = 1.5;
        assert!(bad.validate().is_err());
    }
}
