//! Cloth, rope and volumetric soft-body physics — headless.
//!
//! # Honest note
//!
//! Rapier does not do cloth, rope or soft bodies natively. Cloth and rope
//! use a standalone Verlet constraint solver. [`TetrahedralBody`] adds a
//! physically based volumetric model: linear tetrahedral finite elements,
//! a compressible Neo-Hookean energy law, and forces assembled from the
//! energy gradient. It is not a spring graph or a shape-matching pull.
//! Finite elements and time integration are still numerical
//! discretizations of continuum mechanics; this crate does not claim an
//! exact closed-form continuum solution. The older [`SoftBlob`] API is
//! deprecated but retained for compatibility and remains an explicitly
//! documented, translation-only shape-matching approximation; new code
//! should use [`TetrahedralBody::from_sphere_surface`] instead.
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
//! * [`SoftBlob`] is deprecated (legacy approximate sphere model);
//!   use [`TetrahedralBody::from_sphere_surface`] when material-based
//!   volumetric deformation is required, or convert with
//!   [`SoftBlob::to_fem_body`]. FEM nodes use explicit velocities,
//!   lumped masses, positive tetrahedral rest volumes, and reject
//!   inverted elements transactionally.
//!   Surface tetrahedralization is available for closed convex boundaries,
//!   closed genus-zero star-shaped boundaries with an explicit kernel witness,
//!   and non-star-shaped volumes supplied as conforming convex-cell
//!   decompositions. Arbitrary PLC support is not guaranteed. An optional,
//!   no-vendor adapter can invoke a caller-supplied fTetWild CLI for closed
//!   triangle surfaces; it is not bundled or linked into this crate.

pub mod fem;
pub mod seam;
pub use fem::{DeformedSurfaceMesh, FemNode, FemStepParams, NeoHookeanMaterial, TetrahedralBody};
#[cfg(not(target_family = "wasm"))]
pub use fem::{FtetwildError, FtetwildOptions};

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
#[serde(try_from = "ParticleRaw")]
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

#[derive(Deserialize)]
struct ParticleRaw {
    position: [f32; 3],
    prev_position: [f32; 3],
    pinned: bool,
}

impl TryFrom<ParticleRaw> for Particle {
    type Error = SoftBodyError;

    fn try_from(raw: ParticleRaw) -> Result<Self, Self::Error> {
        if raw
            .position
            .iter()
            .chain(raw.prev_position.iter())
            .any(|v| !v.is_finite())
        {
            return Err(SoftBodyError::Invalid(
                "particle positions must be finite".into(),
            ));
        }
        Ok(Self {
            position: raw.position,
            prev_position: raw.prev_position,
            pinned: raw.pinned,
        })
    }
}

/// Distance constraint between two particles.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "ConstraintRaw")]
pub struct Constraint {
    pub a: usize,
    pub b: usize,
    pub rest_length: f32,
}

#[derive(Deserialize)]
struct ConstraintRaw {
    a: usize,
    b: usize,
    rest_length: f32,
}

impl TryFrom<ConstraintRaw> for Constraint {
    type Error = SoftBodyError;

    fn try_from(raw: ConstraintRaw) -> Result<Self, Self::Error> {
        if !raw.rest_length.is_finite() || raw.rest_length < 0.0 {
            return Err(SoftBodyError::Invalid(
                "constraint rest length must be finite and non-negative".into(),
            ));
        }
        Ok(Self {
            a: raw.a,
            b: raw.b,
            rest_length: raw.rest_length,
        })
    }
}

/// Forces the solver applies. Wind is a constant acceleration added to
/// every unpinned particle (the editor exposes strength + direction as
/// sliders/dropdowns; gusts are the game loop's job, varying `wind`
/// per frame).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "SolverParamsRaw")]
pub struct SolverParams {
    /// Gravity acceleration, e.g. [0, -9.81, 0]. Y-down worlds use +Y.
    pub gravity: [f32; 3],
    /// Wind acceleration, e.g. [2.0, 0.0, 0.0] for a breeze along +X.
    pub wind: [f32; 3],
    /// Verlet damping: 0.0 = no damping, 1.0 = zero prior motion (forces still act).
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
        if self
            .gravity
            .iter()
            .chain(self.wind.iter())
            .any(|v| !v.is_finite())
        {
            return Err(SoftBodyError::Invalid(
                "gravity and wind components must be finite".into(),
            ));
        }
        if !(0.0..=1.0).contains(&self.damping) {
            return Err(SoftBodyError::Invalid(format!(
                "damping must be 0.0..=1.0, got {}",
                self.damping
            )));
        }
        if self.iterations == 0 || self.iterations > 200 {
            return Err(SoftBodyError::Invalid(format!(
                "iterations must be 1..=200, got {}",
                self.iterations
            )));
        }
        if !self.dt.is_finite() || self.dt <= 0.0 || self.dt > 0.1 {
            return Err(SoftBodyError::Invalid(format!(
                "dt must be 0 < dt <= 0.1, got {}",
                self.dt
            )));
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct SolverParamsRaw {
    gravity: [f32; 3],
    wind: [f32; 3],
    damping: f32,
    iterations: u32,
    dt: f32,
}

impl TryFrom<SolverParamsRaw> for SolverParams {
    type Error = SoftBodyError;

    fn try_from(raw: SolverParamsRaw) -> Result<Self, Self::Error> {
        let params = Self {
            gravity: raw.gravity,
            wind: raw.wind,
            damping: raw.damping,
            iterations: raw.iterations,
            dt: raw.dt,
        };
        params.validate()?;
        Ok(params)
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
    if particles.iter().any(|p| {
        p.position
            .iter()
            .chain(p.prev_position.iter())
            .any(|v| !v.is_finite())
    }) {
        return Err(SoftBodyError::Invalid(
            "particle positions must be finite".into(),
        ));
    }
    if constraints
        .iter()
        .any(|c| !c.rest_length.is_finite() || c.rest_length < 0.0)
    {
        return Err(SoftBodyError::Invalid(
            "constraint rest lengths must be finite and non-negative".into(),
        ));
    }
    if constraints
        .iter()
        .any(|c| c.a >= particles.len() || c.b >= particles.len())
    {
        return Err(SoftBodyError::Invalid(
            "constraint particle endpoint is out of range".into(),
        ));
    }
    let mut next_particles = particles.to_vec();
    let dt2 = params.dt * params.dt;
    let accel = [
        params.gravity[0] + params.wind[0],
        params.gravity[1] + params.wind[1],
        params.gravity[2] + params.wind[2],
    ];
    for p in next_particles.iter_mut() {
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
        relax_once(&mut next_particles, constraints);
    }
    if next_particles.iter().any(|particle| {
        particle
            .position
            .iter()
            .chain(particle.prev_position.iter())
            .any(|value| !value.is_finite())
    }) {
        return Err(SoftBodyError::Invalid(
            "solver step produced non-finite particle state".into(),
        ));
    }
    particles.clone_from_slice(&next_particles);
    Ok(())
}

/// One relaxation pass: move each constrained pair toward its rest length.
pub fn relax_once(particles: &mut [Particle], constraints: &[Constraint]) {
    for c in constraints {
        let (a, b) = (c.a, c.b);
        if a >= particles.len() || b >= particles.len() || a == b {
            continue;
        }
        let mut delta = sub(particles[b].position, particles[a].position);
        let mut dist = len(delta);
        if dist == 0.0 {
            if c.rest_length <= 0.0 {
                continue;
            }
            // Coincident particles have no geometric direction to resolve
            // along. Choose +X deterministically so positive rest lengths
            // can still separate instead of producing a zero correction.
            delta = [1e-6, 0.0, 0.0];
            dist = 1e-6;
        } else {
            dist = dist.max(1e-6);
        }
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
#[serde(try_from = "RopeRaw")]
pub struct Rope {
    pub particles: Vec<Particle>,
    pub constraints: Vec<Constraint>,
    pub rest_length: f32,
}

#[derive(Deserialize)]
struct RopeRaw {
    particles: Vec<Particle>,
    constraints: Vec<Constraint>,
    rest_length: f32,
}

impl TryFrom<RopeRaw> for Rope {
    type Error = SoftBodyError;

    fn try_from(raw: RopeRaw) -> Result<Self, Self::Error> {
        if !raw.rest_length.is_finite() || raw.rest_length < 0.0 {
            return Err(SoftBodyError::Invalid(
                "rope rest length must be finite and non-negative".into(),
            ));
        }
        Ok(Self {
            particles: raw.particles,
            constraints: raw.constraints,
            rest_length: raw.rest_length,
        })
    }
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
        self.particles
            .last()
            .map(|p| p.position)
            .unwrap_or([0.0; 3])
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
///
/// Deprecated: kept as a compatibility alias over the legacy verlet
/// behaviour. New code should use
/// [`TetrahedralBody::from_sphere_surface`] for a real continuum blob
/// (volume-preserving, with rotation); an existing blob converts with
/// [`SoftBlob::to_fem_body`]. The type and its tests keep passing; it
/// is not deleted.
#[deprecated(
    note = "legacy translation-only shape matching; use TetrahedralBody::from_sphere_surface, or SoftBlob::to_fem_body to convert"
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "SoftBlobRaw")]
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

#[derive(Deserialize)]
struct SoftBlobRaw {
    particles: Vec<Particle>,
    constraints: Vec<Constraint>,
    rest_offsets: Vec<[f32; 3]>,
    shape_stiffness: f32,
}

#[allow(deprecated)]
impl TryFrom<SoftBlobRaw> for SoftBlob {
    type Error = SoftBodyError;

    fn try_from(raw: SoftBlobRaw) -> Result<Self, Self::Error> {
        if !raw.shape_stiffness.is_finite()
            || raw.rest_offsets.len() != raw.particles.len()
            || raw.rest_offsets.iter().flatten().any(|v| !v.is_finite())
        {
            return Err(SoftBodyError::Invalid(
                "soft-blob shape state must be finite and match particle count".into(),
            ));
        }
        Ok(Self {
            particles: raw.particles,
            constraints: raw.constraints,
            rest_offsets: raw.rest_offsets,
            shape_stiffness: raw.shape_stiffness,
        })
    }
}

#[allow(deprecated)]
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
        let centroid = self.particles.iter().fold([0.0f32; 3], |acc, p| {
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

    /// Convert this blob's rest shape to a real FEM blob: a sphere at
    /// the rest centroid with the rest mean radius, tetrahedralized by
    /// [`TetrahedralBody::from_sphere_surface`] (80 surface triangles).
    /// The legacy particle state is not carried over — the FEM body
    /// starts at rest with zero velocity.
    pub fn to_fem_body(
        &self,
        material: NeoHookeanMaterial,
    ) -> Result<TetrahedralBody, SoftBodyError> {
        if self.particles.is_empty() || self.rest_offsets.len() != self.particles.len() {
            return Err(SoftBodyError::Invalid(
                "soft-blob has no usable rest state to convert".into(),
            ));
        }
        let n = self.particles.len() as f32;
        let rest_centroid = self
            .particles
            .iter()
            .zip(&self.rest_offsets)
            .fold([0.0f32; 3], |mut sum, (particle, offset)| {
                for axis in 0..3 {
                    sum[axis] += (particle.position[axis] - offset[axis]) / n;
                }
                sum
            });
        let radius = self.rest_mean_radius();
        TetrahedralBody::from_sphere_surface(rest_centroid, radius, 1, material)
    }

    pub fn step(&mut self, params: &SolverParams) -> Result<(), SoftBodyError> {
        if !self.shape_stiffness.is_finite()
            || self.rest_offsets.len() != self.particles.len()
            || self.rest_offsets.iter().flatten().any(|v| !v.is_finite())
        {
            return Err(SoftBodyError::Invalid(
                "soft-blob shape state must be finite and match particle count".into(),
            ));
        }
        let mut particles = self.particles.clone();
        step(&mut particles, &self.constraints, params)?;
        // Translation-only shape matching: pull each particle toward
        // centroid + its rest offset. No rotation estimation — see docs.
        let n = particles.len() as f32;
        if n == 0.0 {
            self.particles = particles;
            return Ok(());
        }
        let centroid = particles.iter().fold([0.0f32; 3], |acc, p| {
            [
                acc[0] + p.position[0] / n,
                acc[1] + p.position[1] / n,
                acc[2] + p.position[2] / n,
            ]
        });
        let k = self.shape_stiffness.clamp(0.0, 1.0);
        for (i, p) in particles.iter_mut().enumerate() {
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
        if particles.iter().any(|particle| {
            particle
                .position
                .iter()
                .chain(particle.prev_position.iter())
                .any(|value| !value.is_finite())
        }) {
            return Err(SoftBodyError::Invalid(
                "shape matching produced non-finite particle state".into(),
            ));
        }
        self.particles = particles;
        Ok(())
    }
}

#[cfg(test)]
#[allow(deprecated)]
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
        assert!(
            err < 0.05,
            "rope stretched {err:.3} (length {length} vs rest {})",
            rope.rest_length
        );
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
    fn coincident_unpinned_particles_separate_to_rest_length() {
        let mut particles = vec![
            Particle::new([0.0, 0.0, 0.0], false),
            Particle::new([0.0, 0.0, 0.0], false),
        ];
        let constraints = [Constraint {
            a: 0,
            b: 1,
            rest_length: 2.0,
        }];

        relax_once(&mut particles, &constraints);

        assert!((particles[0].position[0] + 1.0).abs() < 1e-5);
        assert!((particles[1].position[0] - 1.0).abs() < 1e-5);
        assert_eq!(particles[0].position[1..], [0.0, 0.0]);
        assert_eq!(particles[1].position[1..], [0.0, 0.0]);
        assert!((len(sub(particles[1].position, particles[0].position)) - 2.0).abs() < 1e-6);
    }

    #[test]
    fn coincident_particles_with_zero_rest_length_stay_together() {
        let original = [
            Particle::new([0.0, 0.0, 0.0], false),
            Particle::new([0.0, 0.0, 0.0], false),
        ];
        let mut particles = original.clone();
        let constraints = [Constraint {
            a: 0,
            b: 1,
            rest_length: 0.0,
        }];

        relax_once(&mut particles, &constraints);

        assert_eq!(particles, original);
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
        assert!(
            stretch_1 < 1e-5,
            "single pinned constraint exact: {stretch_1}"
        );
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
    fn soft_blob_converts_to_fem_blob_with_the_same_rest_shape() {
        let blob = SoftBlob::new([0.0, 5.0, 0.0], 1.0, 2, 12);
        let material = NeoHookeanMaterial::new(1_000.0, 0.3, 1_000.0).unwrap();
        let body = blob.to_fem_body(material).unwrap();
        assert_eq!(body.tetrahedra.len(), 80);
        let surface_count = body.nodes.len() - 1;
        let centroid = body.nodes[..surface_count]
            .iter()
            .fold([0.0f32; 3], |mut sum, node| {
                for axis in 0..3 {
                    sum[axis] += node.position[axis] / surface_count as f32;
                }
                sum
            });
        for axis in 0..3 {
            assert!((centroid[axis] - [0.0, 5.0, 0.0][axis]).abs() < 1.0e-5);
        }
        let mean_radius = body.nodes[..surface_count]
            .iter()
            .map(|node| {
                let delta = [
                    node.position[0] - centroid[0],
                    node.position[1] - centroid[1],
                    node.position[2] - centroid[2],
                ];
                (delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2]).sqrt()
            })
            .sum::<f32>()
            / surface_count as f32;
        assert!(
            (mean_radius - blob.rest_mean_radius()).abs() < 1.0e-5,
            "converted FEM blob radius {mean_radius} vs legacy rest radius {}",
            blob.rest_mean_radius()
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

    #[test]
    fn maximum_damping_is_valid_and_zeroes_prior_motion() {
        let params = SolverParams {
            gravity: [0.0; 3],
            wind: [0.0; 3],
            damping: 1.0,
            ..SolverParams::default()
        };
        assert!(params.validate().is_ok());
        let json = serde_json::to_value(&params).unwrap();
        let decoded: SolverParams = serde_json::from_value(json).unwrap();
        assert_eq!(decoded.damping, 1.0);

        let mut particle = Particle::new([1.0, 2.0, 3.0], false);
        particle.prev_position = [0.0, 1.0, 2.0];
        step(std::slice::from_mut(&mut particle), &[], &params).unwrap();
        assert_eq!(particle.position, [1.0, 2.0, 3.0]);
        assert_eq!(particle.prev_position, [1.0, 2.0, 3.0]);
    }

    #[test]
    fn non_finite_solver_state_is_rejected_before_mutation() {
        let mut bad = SolverParams::default();
        bad.dt = f32::NAN;
        assert!(bad.validate().is_err());
        bad = SolverParams::default();
        bad.gravity[0] = f32::INFINITY;
        assert!(bad.validate().is_err());
        bad = SolverParams::default();
        bad.wind[2] = f32::NEG_INFINITY;
        assert!(bad.validate().is_err());

        let params = SolverParams::default();
        let mut particle = Particle::new([1.0, 2.0, 3.0], false);
        particle.prev_position[0] = f32::NAN;
        let before_position = particle.position;
        assert!(step(std::slice::from_mut(&mut particle), &[], &params).is_err());
        assert_eq!(particle.position, before_position);
        assert!(particle.prev_position[0].is_nan());

        let mut particle = Particle::new([1.0, 2.0, 3.0], false);
        let before = particle.position;
        let constraints = [Constraint {
            a: 0,
            b: 0,
            rest_length: f32::INFINITY,
        }];
        assert!(step(std::slice::from_mut(&mut particle), &constraints, &params).is_err());
        assert_eq!(particle.position, before);
    }

    #[test]
    fn finite_extreme_particle_state_cannot_overflow_into_successful_step() {
        let params = SolverParams {
            gravity: [0.0; 3],
            wind: [0.0; 3],
            damping: 0.0,
            ..SolverParams::default()
        };
        let mut particle = Particle::new([f32::MAX, 0.0, 0.0], false);
        particle.prev_position[0] = -f32::MAX;
        let before = particle.clone();

        assert!(step(std::slice::from_mut(&mut particle), &[], &params).is_err());
        assert_eq!(
            particle, before,
            "failed steps must not partially mutate state"
        );
    }

    #[test]
    fn out_of_range_constraint_endpoint_is_rejected_before_mutation() {
        let params = SolverParams::default();
        let mut particle = Particle::new([1.0, 2.0, 3.0], false);
        particle.prev_position = [0.5, 1.5, 2.5];
        let before = particle.clone();
        let constraints = [Constraint {
            a: 0,
            b: 1,
            rest_length: 1.0,
        }];

        assert!(step(std::slice::from_mut(&mut particle), &constraints, &params).is_err());
        assert_eq!(particle, before);
    }

    #[test]
    fn serde_loaded_topology_with_out_of_range_endpoint_is_rejected_by_step() {
        let mut rope: Rope = serde_json::from_value(serde_json::json!({
            "particles": [{
                "position": [1.0, 2.0, 3.0],
                "prev_position": [0.5, 1.5, 2.5],
                "pinned": false
            }],
            "constraints": [{"a": 0, "b": 1, "rest_length": 1.0}],
            "rest_length": 1.0
        }))
        .unwrap();
        let before = rope.particles.clone();

        assert!(rope.step(&SolverParams::default()).is_err());
        assert_eq!(rope.particles, before);
    }

    #[test]
    fn deserialization_rejects_invalid_numeric_state() {
        let bad_constraint = serde_json::json!({"a": 0, "b": 1, "rest_length": -1.0});
        assert!(serde_json::from_value::<Constraint>(bad_constraint).is_err());

        let mut params = serde_json::to_value(SolverParams::default()).unwrap();
        params["dt"] = serde_json::json!(-1.0);
        assert!(serde_json::from_value::<SolverParams>(params).is_err());

        let rope = Rope::new([0.0, 0.0, 0.0], 1, 1.0);
        let mut rope_json = serde_json::to_value(rope).unwrap();
        rope_json["rest_length"] = serde_json::json!(-1.0);
        assert!(serde_json::from_value::<Rope>(rope_json).is_err());

        let blob = SoftBlob::new([0.0, 0.0, 0.0], 1.0, 1, 4);
        let mut blob_json = serde_json::to_value(blob).unwrap();
        blob_json["rest_offsets"] = serde_json::json!([]);
        assert!(serde_json::from_value::<SoftBlob>(blob_json).is_err());

        // serde_json cannot encode IEEE NaN/Infinity numeric tokens. The
        // same conversion layer used by `try_from` rejects such wire values
        // for formats that can represent them.
        assert!(Particle::try_from(ParticleRaw {
            position: [f32::NAN, 0.0, 0.0],
            prev_position: [0.0; 3],
            pinned: false,
        })
        .is_err());
        assert!(SolverParams::try_from(SolverParamsRaw {
            gravity: [0.0, f32::INFINITY, 0.0],
            wind: [0.0; 3],
            damping: 0.01,
            iterations: 10,
            dt: 1.0 / 60.0,
        })
        .is_err());
    }

    #[test]
    fn soft_blob_rejects_invalid_shape_state_before_step() {
        let mut blob = SoftBlob::new([0.0, 5.0, 0.0], 1.0, 1, 8);
        let before = blob.particles.clone();
        blob.shape_stiffness = f32::INFINITY;
        assert!(blob.step(&SolverParams::default()).is_err());
        assert_eq!(blob.particles, before);
    }

    #[test]
    fn soft_blob_shape_matching_overflow_is_rejected_without_mutation() {
        let mut blob = SoftBlob {
            particles: vec![Particle::new([f32::MAX, 0.0, 0.0], false)],
            constraints: vec![],
            rest_offsets: vec![[f32::MAX, 0.0, 0.0]],
            shape_stiffness: 1.0,
        };
        let before = blob.particles.clone();
        let params = SolverParams {
            gravity: [0.0; 3],
            wind: [0.0; 3],
            ..SolverParams::default()
        };

        assert!(blob.step(&params).is_err());
        assert_eq!(blob.particles, before);
    }
}
