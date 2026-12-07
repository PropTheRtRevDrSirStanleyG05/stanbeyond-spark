//! Particle system model + headless runtime.
//!
//! Editor seam: the inspector binds dropdowns to [`EmitterShape`] and
//! numeric/checkbox fields to the fields of [`EmitterParams`]. All
//! params are plain data (serde) so they live in the project JSON.
//! The runtime ([`Emitter::step`]) is deterministic: a fixed-seed
//! xorshift PRNG, so the same params + same `dt` sequence always
//! produce the same particles — replays and tests are exact.

use serde::{Deserialize, Serialize};

/// Spawn volume of an emitter. Dropdown in the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmitterShape {
    /// All particles spawn at the emitter origin.
    Point,
    /// Random point in a disc of radius `extent[0]` (XY plane).
    Circle,
    /// Random point in a sphere of radius `extent[0]`.
    Sphere,
    /// Random point in a box of half-extents `extent`.
    Box,
    /// Cone along +Y: base radius `extent[0]`, height `extent[1]`.
    /// Initial velocity follows the cone direction within `spread_degrees`.
    Cone,
}

/// Serializable emitter parameters. One emitter = one entry in the
/// particle-editor panel; the whole struct goes into the project JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EmitterParams {
    /// Display name shown in the editor list.
    pub name: String,
    pub shape: EmitterShape,
    /// Particles spawned per second (fractional rates accumulate).
    pub rate_per_sec: f32,
    /// Hard cap on live particles (spawn stalls at the cap).
    pub max_particles: usize,
    /// Particle lifetime range in seconds [min, max].
    pub lifetime_secs: [f32; 2],
    /// Initial speed range in units/second [min, max].
    pub speed: [f32; 2],
    /// Base launch direction (unit-ish; normalised at spawn).
    pub direction: [f32; 3],
    /// Cone spread in degrees around `direction` (0 = straight).
    pub spread_degrees: f32,
    /// Constant acceleration applied to every particle.
    pub gravity: [f32; 3],
    /// Particle size range [min, max] (world units).
    pub size: [f32; 2],
    /// RGBA colour at birth (0.0–1.0 per channel).
    pub color_start: [f32; 4],
    /// RGBA colour at death; colour lerps start -> end over life.
    pub color_end: [f32; 4],
    /// Shape extent: radius for Circle/Sphere, [base radius, height] for
    /// Cone, and half-extents for Box.
    pub extent: [f32; 3],
    /// Looping emitter (false = one-shot burst, stops after `burst_count`).
    pub looping: bool,
    /// Particles emitted by a one-shot burst.
    pub burst_count: usize,
}

impl Default for EmitterParams {
    fn default() -> Self {
        Self {
            name: "Emitter".to_string(),
            shape: EmitterShape::Point,
            rate_per_sec: 10.0,
            max_particles: 256,
            lifetime_secs: [0.5, 1.0],
            speed: [1.0, 2.0],
            direction: [0.0, 1.0, 0.0],
            spread_degrees: 15.0,
            gravity: [0.0, -9.8, 0.0],
            size: [0.1, 0.2],
            color_start: [1.0, 1.0, 1.0, 1.0],
            color_end: [1.0, 1.0, 1.0, 0.0],
            extent: [0.5, 0.5, 0.5],
            looping: true,
            burst_count: 32,
        }
    }
}

/// One live particle.
#[derive(Debug, Clone, PartialEq)]
pub struct Particle {
    pub position: [f32; 3],
    pub velocity: [f32; 3],
    /// Seconds since spawn.
    pub age: f32,
    /// Total lifetime for this particle (seconds).
    pub lifetime: f32,
    pub size: f32,
}

impl Particle {
    /// 0.0 at birth, 1.0 at death.
    pub fn life_t(&self) -> f32 {
        if self.lifetime <= 0.0 {
            1.0
        } else {
            (self.age / self.lifetime).clamp(0.0, 1.0)
        }
    }

    /// Current colour, lerped start -> end over life.
    pub fn color(&self, start: [f32; 4], end: [f32; 4]) -> [f32; 4] {
        let t = self.life_t();
        let mut out = [0.0; 4];
        for i in 0..4 {
            out[i] = start[i] + (end[i] - start[i]) * t;
        }
        out
    }
}

/// Deterministic xorshift64 PRNG (fixed seed -> reproducible spawns).
#[derive(Debug, Clone)]
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(if seed == 0 { 0x9E3779B97F4A7C15 } else { seed })
    }
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    /// Uniform float in [0, 1).
    fn f32(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) / 16_777_216.0
    }
    fn range(&mut self, min: f32, max: f32) -> f32 {
        min + (max - min) * self.f32()
    }
}

/// A running emitter: params + live particles + spawn accumulator.
///
/// Created with [`Emitter::new`]; advance with [`Emitter::step`].
/// `step` is headless (no renderer) so the editor can preview and
/// tests can assert exact spawn counts.
#[derive(Debug, Clone)]
pub struct Emitter {
    pub params: EmitterParams,
    pub particles: Vec<Particle>,
    /// Fractional spawn remainder carried across steps.
    pub spawn_accumulator: f32,
    /// Remaining burst particles for a one-shot emitter.
    pub burst_remaining: usize,
    rng: Rng,
}

impl Emitter {
    pub fn new(params: EmitterParams) -> Self {
        let burst_remaining = params.burst_count;
        Self {
            params,
            particles: Vec::new(),
            spawn_accumulator: 0.0,
            burst_remaining,
            rng: Rng::new(0xC0FFEE),
        }
    }

    /// Advance the emitter by `dt` seconds: spawn + integrate + cull.
    /// Non-finite or `dt <= 0` is a no-op. Deterministic for a fixed `dt` sequence.
    pub fn step(&mut self, dt: f32) {
        if !dt.is_finite() || dt <= 0.0 {
            return;
        }
        let previous_accumulator = self.spawn_accumulator;
        let existing_count = self.particles.len();
        // --- spawn ---
        let mut to_spawn: usize;
        if self.params.looping {
            let accumulated = (self.spawn_accumulator.max(0.0) as f64)
                + (self.params.rate_per_sec.max(0.0) as f64) * dt as f64;
            to_spawn = accumulated.floor().min(usize::MAX as f64) as usize;
            self.spawn_accumulator = accumulated.fract() as f32;
        } else if self.burst_remaining == 0 {
            to_spawn = 0;
        } else {
            let accumulated = (self.spawn_accumulator.max(0.0) as f64)
                + (self.params.rate_per_sec.max(0.0) as f64) * dt as f64;
            to_spawn = self
                .burst_remaining
                .min(accumulated.floor().min(usize::MAX as f64) as usize);
            self.spawn_accumulator = accumulated.min(f32::MAX as f64) as f32;
            // One-shot: emit the whole burst as fast as the rate allows,
            // then stop. When rate is huge the burst lands in one step.
        }
        let room = self
            .params
            .max_particles
            .saturating_sub(self.particles.len());
        to_spawn = to_spawn.min(room);
        if !self.params.looping {
            self.burst_remaining -= to_spawn;
            self.spawn_accumulator -= to_spawn as f32;
            self.spawn_accumulator = self.spawn_accumulator.max(0.0);
        }
        let g = self.params.gravity;
        let rate = self.params.rate_per_sec;
        let first_spawn_at = if rate.is_finite() && rate > 0.0 {
            (1.0 - previous_accumulator) / rate
        } else {
            0.0
        };
        for index in 0..to_spawn {
            let spawn_at = if rate.is_finite() && rate > 0.0 {
                (first_spawn_at + index as f32 / rate).clamp(0.0, dt)
            } else {
                0.0
            };
            let mut p = self.spawn_particle();
            integrate_particle(&mut p, g, dt - spawn_at);
            self.particles.push(p);
        }
        // --- integrate + cull ---
        for p in &mut self.particles[..existing_count] {
            integrate_particle(p, g, dt);
        }
        self.particles.retain(|p| p.age < p.lifetime);
    }

    /// Number of live particles.
    pub fn alive(&self) -> usize {
        self.particles.len()
    }

    fn spawn_particle(&mut self) -> Particle {
        // Copy the params we need into locals first: the helpers below
        // take `&mut self`, so no `&self.params` borrow may be live.
        let shape = self.params.shape;
        let extent = self.params.extent;
        let speed_range = self.params.speed;
        let lifetime_range = self.params.lifetime_secs;
        let size_range = self.params.size;
        let pos = match shape {
            EmitterShape::Point => [0.0, 0.0, 0.0],
            EmitterShape::Circle => {
                let a = self.rng.f32() * std::f32::consts::TAU;
                let r = self.rng.f32().sqrt() * extent[0];
                [a.cos() * r, a.sin() * r, 0.0]
            }
            EmitterShape::Sphere => {
                // Uniform direction * cbrt radius for uniform volume.
                let (dx, dy, dz) = self.random_unit_vector();
                let r = self.rng.f32().cbrt() * extent[0];
                [dx * r, dy * r, dz * r]
            }
            EmitterShape::Box => [
                (self.rng.f32() * 2.0 - 1.0) * extent[0],
                (self.rng.f32() * 2.0 - 1.0) * extent[1],
                (self.rng.f32() * 2.0 - 1.0) * extent[2],
            ],
            EmitterShape::Cone => {
                let a = self.rng.f32() * std::f32::consts::TAU;
                // Uniform volume sampling: y is distributed by cbrt(u),
                // then the disk radius scales linearly from the apex.
                let height = extent[1];
                let y = self.rng.f32().cbrt() * height;
                let radial_scale = if height == 0.0 { 1.0 } else { y / height };
                let r = self.rng.f32().sqrt() * extent[0] * radial_scale;
                [a.cos() * r, y, a.sin() * r]
            }
        };
        let dir = self.spread_direction();
        let speed = self.rng.range(speed_range[0], speed_range[1]);
        Particle {
            position: pos,
            velocity: [dir[0] * speed, dir[1] * speed, dir[2] * speed],
            age: 0.0,
            lifetime: self.rng.range(lifetime_range[0], lifetime_range[1]),
            size: self.rng.range(size_range[0], size_range[1]),
        }
    }

    fn random_unit_vector(&mut self) -> (f32, f32, f32) {
        // Marsaglia: uniform point in the unit sphere, normalised.
        loop {
            let x = self.rng.f32() * 2.0 - 1.0;
            let y = self.rng.f32() * 2.0 - 1.0;
            let z = self.rng.f32() * 2.0 - 1.0;
            let l2 = x * x + y * y + z * z;
            if l2 > 1e-6 && l2 <= 1.0 {
                let l = l2.sqrt();
                return (x / l, y / l, z / l);
            }
        }
    }

    fn spread_direction(&mut self) -> [f32; 3] {
        let d = self.params.direction;
        let len = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
        let base = if len < 1e-6 {
            [0.0, 1.0, 0.0]
        } else {
            [d[0] / len, d[1] / len, d[2] / len]
        };
        let spread = self.params.spread_degrees.to_radians();
        if spread <= 0.0 {
            return base;
        }
        // Random direction inside the cone around `base`: pick a random
        // perpendicular offset scaled by tan(spread) * sqrt(u).
        let (mut px, mut py, mut pz) = self.random_unit_vector();
        // Remove the component along base -> perpendicular vector.
        let dot = px * base[0] + py * base[1] + pz * base[2];
        px -= dot * base[0];
        py -= dot * base[1];
        pz -= dot * base[2];
        let pl = (px * px + py * py + pz * pz).sqrt();
        if pl < 1e-6 {
            return base;
        }
        let off = spread.tan() * self.rng.f32().sqrt();
        let mut out = [
            base[0] + (px / pl) * off,
            base[1] + (py / pl) * off,
            base[2] + (pz / pl) * off,
        ];
        let l = (out[0] * out[0] + out[1] * out[1] + out[2] * out[2]).sqrt();
        out[0] /= l;
        out[1] /= l;
        out[2] /= l;
        out
    }
}

fn integrate_particle(particle: &mut Particle, gravity: [f32; 3], dt: f32) {
    particle.velocity[0] += gravity[0] * dt;
    particle.velocity[1] += gravity[1] * dt;
    particle.velocity[2] += gravity[2] * dt;
    particle.position[0] += particle.velocity[0] * dt;
    particle.position[1] += particle.velocity[1] * dt;
    particle.position[2] += particle.velocity[2] * dt;
    particle.age += dt;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_params() -> EmitterParams {
        EmitterParams {
            name: "test".to_string(),
            shape: EmitterShape::Point,
            rate_per_sec: 10.0,
            max_particles: 1000,
            lifetime_secs: [10.0, 10.0],
            speed: [0.0, 0.0],
            direction: [0.0, 1.0, 0.0],
            spread_degrees: 0.0,
            gravity: [0.0, 0.0, 0.0],
            size: [0.1, 0.1],
            color_start: [1.0, 0.0, 0.0, 1.0],
            color_end: [0.0, 0.0, 1.0, 0.0],
            extent: [0.5, 0.5, 0.5],
            looping: true,
            burst_count: 0,
        }
    }

    #[test]
    fn emitter_spawns_expected_count_over_time() {
        let mut e = Emitter::new(test_params());
        for _ in 0..10 {
            e.step(0.1);
        }
        assert_eq!(e.alive(), 10, "10/s for 1.0s in 0.1s steps must spawn 10");
    }

    #[test]
    fn coarse_and_fine_steps_age_continuously_emitted_particles_consistently() {
        let mut params = test_params();
        params.rate_per_sec = 10.0;
        params.lifetime_secs = [0.5, 0.5];
        let mut coarse = Emitter::new(params.clone());
        let mut fine = Emitter::new(params);

        coarse.step(1.0);
        for _ in 0..10 {
            fine.step(0.1);
        }

        assert_eq!(coarse.alive(), 5);
        assert_eq!(fine.alive(), 5);
        for (coarse_particle, fine_particle) in coarse.particles.iter().zip(&fine.particles) {
            assert!((coarse_particle.age - fine_particle.age).abs() < 1e-5);
        }
    }

    #[test]
    fn emitter_fractional_rate_accumulates() {
        let mut p = test_params();
        p.rate_per_sec = 3.0;
        let mut e = Emitter::new(p);
        e.step(0.5);
        assert_eq!(e.alive(), 1, "3/s * 0.5s = 1.5 -> 1 spawned, 0.5 carried");
        e.step(0.5);
        assert_eq!(e.alive(), 3, "second 0.5s step: 1.5 + 0.5 carried = 2 more");
        e.step(1.0);
        assert_eq!(e.alive(), 6, "1.0s more at 3/s = 3 more");
    }

    #[test]
    fn emitter_particles_die_after_lifetime() {
        let mut p = test_params();
        p.rate_per_sec = 10.0;
        p.lifetime_secs = [0.3, 0.3];
        let mut e = Emitter::new(p);
        e.step(0.1);
        assert_eq!(e.alive(), 1);
        e.step(0.1);
        assert_eq!(e.alive(), 2);
        e.step(0.1);
        // The first particle was born at t=0.1 and is only 0.2s old.
        assert_eq!(e.alive(), 3);
        e.step(0.1);
        // It now reaches its 0.3s lifetime and is culled; three remain.
        assert_eq!(e.alive(), 3);
    }

    #[test]
    fn emitter_max_particles_caps_spawns() {
        let mut p = test_params();
        p.rate_per_sec = 1000.0;
        p.max_particles = 5;
        let mut e = Emitter::new(p);
        e.step(1.0);
        assert_eq!(e.alive(), 5);
        e.step(1.0);
        assert_eq!(e.alive(), 5, "cap holds while all are alive");
    }

    #[test]
    fn emitter_gravity_accelerates_particles() {
        let mut p = test_params();
        p.rate_per_sec = 1.0;
        p.gravity = [0.0, -10.0, 0.0];
        p.speed = [0.0, 0.0];
        let mut e = Emitter::new(p);
        // At 1/s, the first particle is emitted at the end of this second.
        e.step(1.0);
        e.params.rate_per_sec = 0.0;
        e.step(1.0);
        assert_eq!(e.alive(), 1);
        let v = e.particles[0].velocity;
        assert!(
            (v[1] - (-10.0)).abs() < 1e-5,
            "vy should be -10 after 1s, got {v:?}"
        );
        // Position integrates the post-gravity velocity (semi-implicit Euler).
        assert!((e.particles[0].position[1] - (-10.0)).abs() < 1e-5);
    }

    #[test]
    fn emitter_spawn_positions_respect_shape() {
        // Box: every spawn inside the half-extents.
        let mut p = test_params();
        p.shape = EmitterShape::Box;
        p.extent = [2.0, 3.0, 4.0];
        p.rate_per_sec = 500.0;
        let mut e = Emitter::new(p);
        e.step(1.0);
        assert_eq!(e.alive(), 500);
        for pt in &e.particles {
            assert!(pt.position[0].abs() <= 2.0);
            assert!(pt.position[1].abs() <= 3.0);
            assert!(pt.position[2].abs() <= 4.0);
        }
        // Sphere: every spawn inside the radius.
        let mut p2 = test_params();
        p2.shape = EmitterShape::Sphere;
        p2.extent = [1.5, 0.0, 0.0];
        p2.rate_per_sec = 500.0;
        let mut e2 = Emitter::new(p2);
        e2.step(1.0);
        for pt in &e2.particles {
            let r =
                (pt.position[0].powi(2) + pt.position[1].powi(2) + pt.position[2].powi(2)).sqrt();
            assert!(r <= 1.5 + 1e-6, "sphere spawn outside radius: {r}");
        }
    }

    #[test]
    fn cone_spawn_positions_respect_base_radius_and_height() {
        let mut p = test_params();
        p.shape = EmitterShape::Cone;
        p.extent = [2.0, 3.0, 0.0];
        p.rate_per_sec = 500.0;
        let mut e = Emitter::new(p);
        e.step(1.0);

        assert_eq!(e.alive(), 500);
        assert!(e
            .particles
            .iter()
            .any(|particle| particle.position[1] > 0.0));
        for particle in &e.particles {
            let [x, y, z] = particle.position;
            let radius = (x * x + z * z).sqrt();
            assert!((0.0..=3.0).contains(&y), "cone height out of bounds: {y}");
            assert!(
                radius <= 2.0 * (y / 3.0) + 1e-5,
                "outside cone: {particle:?}"
            );
        }
    }

    #[test]
    fn emitter_is_deterministic() {
        let mut a = Emitter::new(test_params());
        let mut b = Emitter::new(test_params());
        for _ in 0..5 {
            a.step(0.13);
            b.step(0.13);
        }
        assert_eq!(
            a.particles, b.particles,
            "same seed + same steps = same particles"
        );
    }

    #[test]
    fn emitter_one_shot_burst_stops() {
        let mut p = test_params();
        p.looping = false;
        p.burst_count = 7;
        p.rate_per_sec = 100.0;
        let mut e = Emitter::new(p);
        e.step(1.0);
        assert_eq!(e.alive(), 7, "whole burst lands when rate allows");
        e.step(1.0);
        assert_eq!(e.alive(), 7, "no more spawns after the burst");
    }

    #[test]
    fn emitter_one_shot_rate_accumulates_across_small_steps() {
        let mut p = test_params();
        p.looping = false;
        p.burst_count = 3;
        p.rate_per_sec = 1.0;
        let mut e = Emitter::new(p);

        for _ in 0..10 {
            e.step(0.1);
        }
        assert_eq!(e.alive(), 1, "one particle should spawn after one second");
        assert_eq!(e.burst_remaining, 2);

        for _ in 0..20 {
            e.step(0.1);
        }
        assert_eq!(e.alive(), 3, "the burst should finish after three seconds");
        assert_eq!(e.burst_remaining, 0);
    }

    #[test]
    fn emitter_one_shot_burst_waits_for_capacity_before_consuming_remaining() {
        let mut p = test_params();
        p.looping = false;
        p.burst_count = 3;
        p.rate_per_sec = 100.0;
        p.max_particles = 1;
        let mut e = Emitter::new(p);

        e.step(1.0);
        assert_eq!(e.alive(), 1);
        assert_eq!(e.burst_remaining, 2);

        e.particles.clear();
        e.step(0.01);
        assert_eq!(e.alive(), 1, "remaining burst spawns when capacity opens");
        assert_eq!(e.burst_remaining, 1);
    }

    #[test]
    fn non_finite_delta_preserves_live_particles_and_spawn_state() {
        let mut params = test_params();
        params.rate_per_sec = 1.0;
        let mut emitter = Emitter::new(params);
        emitter.step(1.0);
        assert_eq!(emitter.alive(), 1);
        let particles = emitter.particles.clone();
        let accumulator = emitter.spawn_accumulator;
        let burst_remaining = emitter.burst_remaining;

        emitter.step(f32::NAN);

        assert_eq!(emitter.particles, particles);
        assert_eq!(emitter.spawn_accumulator, accumulator);
        assert_eq!(emitter.burst_remaining, burst_remaining);
    }

    #[test]
    fn finite_extreme_rate_and_delta_preserve_finite_spawn_remainder() {
        let mut params = test_params();
        params.rate_per_sec = f32::MAX;
        params.max_particles = 1;
        let mut emitter = Emitter::new(params);
        emitter.step(2.0);
        assert!(emitter.spawn_accumulator.is_finite());
        assert!((0.0..1.0).contains(&emitter.spawn_accumulator));
    }

    #[test]
    fn particle_color_lerps_over_life() {
        let pt = Particle {
            position: [0.0; 3],
            velocity: [0.0; 3],
            age: 0.5,
            lifetime: 1.0,
            size: 0.1,
        };
        let c = pt.color([1.0, 0.0, 0.0, 1.0], [0.0, 0.0, 1.0, 0.0]);
        assert!((c[0] - 0.5).abs() < 1e-6 && (c[2] - 0.5).abs() < 1e-6);
    }

    #[test]
    fn emitter_params_serde_round_trip() {
        let p = test_params();
        let json = serde_json::to_string(&p).unwrap();
        let back: EmitterParams = serde_json::from_str(&json).unwrap();
        assert_eq!(p, back);
        assert!(
            json.contains("\"shape\":\"point\""),
            "shape serialises as snake_case: {json}"
        );
    }
}
