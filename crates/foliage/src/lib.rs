//! STANBEYOND Spark — foliage crate (open-world item 50)
//!
//! Instanced foliage / grass / vegetation with wind, as pure
//! functions over plain data. Dense forests that cost almost
//! nothing, because the GPU draws them instanced:
//!
//! * [`VegetationType`] + [`scatter`] — per-vegetation-type
//!   instance lists. Positions are generated from a seeded
//!   scatter over terrain data (a height function supplied by
//!   the caller — the terrain editor / world-streaming worker
//!   owns the real heightfield; this crate never invents one).
//!   Same seed + same terrain -> same forest, every run.
//! * [`Wind`] + [`sway_offset`] — wind direction / strength /
//!   gust as params; per-instance sway offset is a pure function
//!   of position + time. Deterministic and bounded.
//! * [`estimate_draw_calls`] / [`DrawCostEstimate`] — instance
//!   count -> estimated draw calls with instancing vs without,
//!   proving the "costs almost nothing" claim numerically.
//!
//! No GPU work here: the renderer issues one instanced draw per
//! vegetation type (plus one per LOD band, if it splits them)
//! using the instance buffers built from these lists. See
//! `README.md` for the seam.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Errors from scatter / wind configuration.
#[derive(Debug, Error, PartialEq)]
pub enum FoliageError {
    #[error("scatter count must be > 0, got {0}")]
    ZeroCount(u32),
    #[error("scatter area is degenerate: min {0:?} must be < max {1:?} on both axes")]
    BadArea([f32; 2], [f32; 2]),
    #[error("wind strength must be >= 0, got {0}")]
    NegativeStrength(f32),
    #[error("wind gust strength must be >= 0, got {0}")]
    NegativeGust(f32),
    #[error("wind gust frequency must be > 0, got {0}")]
    BadGustFrequency(f32),
    #[error("instances per draw must be >= 1, got {0}")]
    BadInstancesPerDraw(u32),
}

// ---------------------------------------------------------------- RNG
//
// A tiny deterministic PRNG (splitmix64, public-domain algorithm,
// reimplemented here so the crate has no RNG dependency and the
// scatter is identical on every platform / Rust version).

/// Deterministic 64-bit PRNG. Seeded once; every call advances
/// the state. Same seed -> same stream, forever.
#[derive(Debug, Clone)]
pub struct SeededRng(u64);

impl SeededRng {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        // splitmix64
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform float in [0, 1).
    pub fn next_f32(&mut self) -> f32 {
        // Top 24 bits -> [0, 1).
        ((self.next_u64() >> 40) as f32) / 16_777_216.0
    }

    /// Uniform float in [min, max).
    pub fn range(&mut self, min: f32, max: f32) -> f32 {
        min + self.next_f32() * (max - min)
    }
}

// ---------------------------------------------------------------- types

/// One vegetation type: one mesh, one instanced draw call (per
/// LOD band). A forest is several types, each with its own list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VegetationType {
    /// Stable id, e.g. `"oak"`, `"pine"`, `"grass_tuft"`.
    pub id: String,
    /// Mesh asset ref for this type.
    pub mesh_ref: String,
    /// How many instances the scatter should aim for in a
    /// region of this type (the caller may ask for fewer).
    pub target_count: u32,
    /// Scale range (uniform multiplier on the mesh).
    pub scale_min: f32,
    pub scale_max: f32,
    /// Rotation is always full 0..2pi around Y; this flag is
    /// kept so the editor can lock rotation for e.g. hedges.
    #[serde(default = "default_true")]
    pub random_rotation: bool,
    /// Steepest ground slope (rise/run, 0 = flat) this type
    /// grows on. Grass tolerates more slope than trees.
    #[serde(default = "default_slope")]
    pub max_slope: f32,
    /// Ground-height band this type grows in (metres). Trees
    /// below the treeline, alpine grass above it, etc.
    #[serde(default)]
    pub height_min: f32,
    #[serde(default = "default_height_max")]
    pub height_max: f32,
}

fn default_true() -> bool {
    true
}
fn default_slope() -> f32 {
    1.0
}
fn default_height_max() -> f32 {
    10_000.0
}

impl VegetationType {
    pub fn new(
        id: impl Into<String>,
        mesh_ref: impl Into<String>,
        target_count: u32,
        scale_min: f32,
        scale_max: f32,
    ) -> Self {
        Self {
            id: id.into(),
            mesh_ref: mesh_ref.into(),
            target_count,
            scale_min,
            scale_max,
            random_rotation: true,
            max_slope: 1.0,
            height_min: 0.0,
            height_max: 10_000.0,
        }
    }
}

/// One placed plant: position + per-instance variation. This is
/// the instance-buffer row the renderer uploads.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Instance {
    /// World position (x = east, y = up = terrain height, z = south).
    pub position: [f32; 3],
    /// Uniform scale multiplier.
    pub scale: f32,
    /// Rotation around Y (radians, 0..2pi).
    pub rotation_y: f32,
    /// Sway phase (radians, 0..2pi): decorrelates the wind
    /// motion between neighbours so the forest does not move
    /// as one rigid sheet. Derived from position + seed, so it
    /// is stable across frames.
    pub sway_phase: f32,
}

/// Scatter configuration: the rectangle + terrain rules for one
/// scatter pass. The terrain itself is a caller-supplied height
/// function — this crate never samples a heightfield it does
/// not own.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScatterConfig {
    /// World-space rectangle, [x, z] corners.
    pub area_min: [f32; 2],
    pub area_max: [f32; 2],
    /// How many instances to attempt (rejections for slope /
    /// height reduce the final count; see [`scatter`]).
    pub count: u32,
    /// Seed: same seed + same terrain + same config -> same
    /// instance list, bit for bit.
    pub seed: u64,
    /// Maximum attempts per accepted instance before giving
    /// up (bounds the work when the terrain rejects most
    /// candidates, e.g. a cliff face).
    pub max_attempts_per_instance: u32,
}

impl ScatterConfig {
    pub fn new(area_min: [f32; 2], area_max: [f32; 2], count: u32, seed: u64) -> Self {
        Self {
            area_min,
            area_max,
            count,
            seed,
            max_attempts_per_instance: 16,
        }
    }
}

/// Generate an instance list for one vegetation type.
///
/// Pure function: positions come from the seeded RNG, heights
/// from `height_at(x, z)`, slopes from a finite-difference of
/// the same function (1 m step). A candidate is rejected when
/// its height is outside the type's band or its slope exceeds
/// `max_slope`; rejected candidates consume RNG draws but the
/// stream is deterministic, so the result is reproducible.
/// Returns fewer than `config.count` instances only when the
/// terrain rejects too many candidates (attempt budget spent).
///
/// The height function is `&dyn Fn` (not a generic) so the
/// same entry point serves the terrain editor, world streaming,
/// and tests with different heightfields.
pub fn scatter(
    veg: &VegetationType,
    config: &ScatterConfig,
    height_at: &dyn Fn(f32, f32) -> f32,
) -> Result<Vec<Instance>, FoliageError> {
    if config.count == 0 {
        return Err(FoliageError::ZeroCount(0));
    }
    if config.area_min[0] >= config.area_max[0] || config.area_min[1] >= config.area_max[1] {
        return Err(FoliageError::BadArea(config.area_min, config.area_max));
    }
    let mut rng = SeededRng::new(config.seed);
    let mut out = Vec::with_capacity(config.count as usize);
    let mut attempts = 0u32;
    let budget = config
        .count
        .saturating_mul(config.max_attempts_per_instance.max(1));
    while out.len() < config.count as usize && attempts < budget {
        attempts += 1;
        let x = rng.range(config.area_min[0], config.area_max[0]);
        let z = rng.range(config.area_min[1], config.area_max[1]);
        let h = height_at(x, z);
        if h < veg.height_min || h > veg.height_max {
            continue;
        }
        // Slope from a 1 m central difference of the height fn.
        let hx = height_at(x + 1.0, z) - height_at(x - 1.0, z);
        let hz = height_at(x, z + 1.0) - height_at(x, z - 1.0);
        let slope = (hx * hx + hz * hz).sqrt() / 2.0;
        if slope > veg.max_slope {
            continue;
        }
        let scale = rng.range(veg.scale_min, veg.scale_max);
        let rotation_y = if veg.random_rotation {
            rng.range(0.0, std::f32::consts::TAU)
        } else {
            0.0
        };
        // Phase from the RNG stream (not from position): two
        // instances at the same spot in different forests must
        // still sway differently if their seeds differ.
        let sway_phase = rng.range(0.0, std::f32::consts::TAU);
        out.push(Instance {
            position: [x, h, z],
            scale,
            rotation_y,
            sway_phase,
        });
    }
    Ok(out)
}

// ---------------------------------------------------------------- wind

/// Wind parameters. One `Wind` describes the whole scene's wind
/// at a moment; the per-instance sway is a pure function of
/// position + time, so the renderer can evaluate it per frame
/// (or bake it into a shader uniform + per-instance phase).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Wind {
    /// Horizontal wind direction, [x, z]. Need not be unit
    /// length — it is normalized on construction.
    pub direction: [f32; 2],
    /// Base strength: peak sway offset in metres at the
    /// instance's top (0 = calm).
    pub strength: f32,
    /// Gust amplitude in metres, added on top of `strength`.
    pub gust_strength: f32,
    /// Gust frequency in Hz (how fast gusts roll through).
    pub gust_frequency: f32,
    /// Spatial frequency of the gust wave (radians per metre):
    /// how quickly the gust phase changes across the ground.
    /// A gust front travels across the forest instead of
    /// hitting every tree at once.
    #[serde(default = "default_gust_wave")]
    pub gust_wave_number: f32,
}

fn default_gust_wave() -> f32 {
    0.05
}

impl Wind {
    pub fn new(
        direction: [f32; 2],
        strength: f32,
        gust_strength: f32,
        gust_frequency: f32,
    ) -> Result<Self, FoliageError> {
        if strength < 0.0 {
            return Err(FoliageError::NegativeStrength(strength));
        }
        if gust_strength < 0.0 {
            return Err(FoliageError::NegativeGust(gust_strength));
        }
        if gust_frequency <= 0.0 || !gust_frequency.is_finite() {
            return Err(FoliageError::BadGustFrequency(gust_frequency));
        }
        let len = (direction[0] * direction[0] + direction[1] * direction[1]).sqrt();
        let direction = if len < 1e-9 {
            [1.0, 0.0]
        } else {
            [direction[0] / len, direction[1] / len]
        };
        Ok(Self {
            direction,
            strength,
            gust_strength,
            gust_frequency,
            gust_wave_number: 0.05,
        })
    }

    /// Calm air: no sway at all.
    pub fn calm() -> Self {
        Self {
            direction: [1.0, 0.0],
            strength: 0.0,
            gust_strength: 0.0,
            gust_frequency: 1.0,
            gust_wave_number: 0.05,
        }
    }

    /// Maximum possible sway magnitude (m) for any instance at
    /// any time: base + gust. [`sway_offset`] never exceeds it.
    pub fn max_sway(&self) -> f32 {
        self.strength + self.gust_strength
    }
}

/// Per-instance sway offset (horizontal, [x, z] metres) at time
/// `t` seconds.
///
/// `offset = direction * (strength * s + gust * g)` where `s`
/// is a smooth per-instance oscillation (`sin(t + phase)`,
/// mapped to 0..1 so the plant leans with the wind and returns,
/// never against it) and `g` is a travelling gust wave
/// (`sin(2*pi*f*t + k * (x*dir_x + z*dir_z) + phase)`, mapped
/// to 0..1). Pure function of (position, time, wind): same
/// inputs -> same offset, and `|offset| <= wind.max_sway()`
/// always (proven by the bound test below).
pub fn sway_offset(wind: &Wind, instance: &Instance, time_secs: f32) -> [f32; 2] {
    if wind.max_sway() <= 0.0 {
        return [0.0, 0.0];
    }
    let steady = 0.5 + 0.5 * (time_secs + instance.sway_phase).sin();
    let along = instance.position[0] * wind.direction[0]
        + instance.position[2] * wind.direction[1];
    let gust_phase = std::f32::consts::TAU * wind.gust_frequency * time_secs
        + wind.gust_wave_number * along
        + instance.sway_phase;
    let gust = 0.5 + 0.5 * gust_phase.sin();
    let magnitude = wind.strength * steady + wind.gust_strength * gust;
    [
        wind.direction[0] * magnitude,
        wind.direction[1] * magnitude,
    ]
}

// ---------------------------------------------------------------- cost

/// What one instanced draw costs, compared with drawing every
/// instance on its own. Numbers are draw calls, not GPU time:
/// the claim "costs almost nothing" is about call count, and
/// the profiler worker measures the time side.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DrawCostEstimate {
    /// Total instances across all types.
    pub instance_count: u32,
    /// Number of vegetation types (one instanced draw each).
    pub type_count: u32,
    /// Draw calls if every instance were drawn separately.
    pub draw_calls_without_instancing: u32,
    /// Draw calls with instancing (one per type; a type with
    /// zero instances draws nothing).
    pub draw_calls_with_instancing: u32,
    /// `without / with` — the factor by which instancing cuts
    /// the call count. 1.0 means no saving (degenerate case).
    pub reduction_factor: f32,
    /// Instances per draw call with instancing (0 when empty).
    pub instances_per_draw_call: f32,
}

/// Estimate draw calls for `instance_count` instances spread
/// over `type_count` types, with at most `instances_per_draw`
/// instances in a single instanced draw (hardware / buffer
/// limit; a type needing more is split into several draws).
///
/// Without instancing: one draw call per instance.
/// With instancing: `ceil(instances_of_a_type / per_draw)`
/// per type, summed — here the instances are assumed evenly
/// spread over types, which is the conservative case for the
/// estimate (a lopsided split can only lower the with-count
/// when whole types are empty, handled by the caller passing
/// the real per-type counts to [`estimate_draw_calls_per_type`]).
pub fn estimate_draw_calls(
    instance_count: u32,
    type_count: u32,
    instances_per_draw: u32,
) -> Result<DrawCostEstimate, FoliageError> {
    if instances_per_draw == 0 {
        return Err(FoliageError::BadInstancesPerDraw(0));
    }
    let per_type = vec![instance_count / type_count.max(1); type_count.max(1) as usize];
    // Distribute the remainder one each so the total is exact.
    let mut counts = per_type;
    let mut rem = if type_count > 0 {
        instance_count % type_count
    } else {
        0
    };
    for c in counts.iter_mut() {
        if rem == 0 {
            break;
        }
        *c += 1;
        rem -= 1;
    }
    estimate_draw_calls_per_type(&counts, instances_per_draw)
}

/// Exact version: one entry per type with its real instance
/// count. Types with 0 instances contribute 0 draws.
pub fn estimate_draw_calls_per_type(
    instances_per_type: &[u32],
    instances_per_draw: u32,
) -> Result<DrawCostEstimate, FoliageError> {
    if instances_per_draw == 0 {
        return Err(FoliageError::BadInstancesPerDraw(0));
    }
    let instance_count: u32 = instances_per_type.iter().sum();
    let type_count = instances_per_type
        .iter()
        .filter(|&&c| c > 0)
        .count() as u32;
    let with: u32 = instances_per_type
        .iter()
        .map(|&c| c.div_ceil(instances_per_draw))
        .sum();
    let without = instance_count;
    let reduction = if with == 0 {
        1.0
    } else {
        without as f32 / with as f32
    };
    Ok(DrawCostEstimate {
        instance_count,
        type_count,
        draw_calls_without_instancing: without,
        draw_calls_with_instancing: with,
        reduction_factor: reduction,
        instances_per_draw_call: if with == 0 {
            0.0
        } else {
            instance_count as f32 / with as f32
        },
    })
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(_x: f32, _z: f32) -> f32 {
        0.0
    }

    fn hills(x: f32, z: f32) -> f32 {
        // Gentle hill: height 0..~10, slope < 1 everywhere near
        // the origin, steepening further out.
        (x * 0.05).sin() * 3.0 + (z * 0.05).cos() * 3.0 + 4.0
    }

    fn oak() -> VegetationType {
        VegetationType::new("oak", "oak.glb", 500, 0.8, 1.4)
    }

    #[test]
    fn same_seed_same_scatter() {
        let cfg = ScatterConfig::new([-50.0, -50.0], [50.0, 50.0], 200, 42);
        let a = scatter(&oak(), &cfg, &flat).unwrap();
        let b = scatter(&oak(), &cfg, &flat).unwrap();
        assert_eq!(a.len(), 200);
        assert_eq!(a, b, "same seed must reproduce the forest exactly");
    }

    #[test]
    fn different_seed_different_scatter() {
        let base = ScatterConfig::new([-50.0, -50.0], [50.0, 50.0], 200, 42);
        let a = scatter(&oak(), &base, &flat).unwrap();
        let other = ScatterConfig::new([-50.0, -50.0], [50.0, 50.0], 200, 43);
        let b = scatter(&oak(), &other, &flat).unwrap();
        assert_ne!(a, b);
        // ...but the same shape: same count, all inside the area.
        assert_eq!(b.len(), 200);
        for inst in &b {
            assert!(inst.position[0] >= -50.0 && inst.position[0] < 50.0);
            assert!(inst.position[2] >= -50.0 && inst.position[2] < 50.0);
            assert!(inst.scale >= 0.8 && inst.scale < 1.4);
            assert!(inst.rotation_y >= 0.0 && inst.rotation_y < std::f32::consts::TAU);
        }
    }

    #[test]
    fn scatter_follows_terrain_height_and_slope() {
        let cfg = ScatterConfig::new([-20.0, -20.0], [20.0, 20.0], 100, 7);
        let list = scatter(&oak(), &cfg, &hills).unwrap();
        assert_eq!(list.len(), 100);
        for inst in &list {
            // y is exactly the terrain height at (x, z).
            assert!((inst.position[1] - hills(inst.position[0], inst.position[2])).abs() < 1e-5);
        }
        // A type that only grows above 100 m finds nothing here.
        let mut alpine = oak();
        alpine.height_min = 100.0;
        let none = scatter(&alpine, &cfg, &hills).unwrap();
        assert_eq!(none.len(), 0, "no ground in the height band: empty list");
        // A cliff terrain (huge slope) rejects everything.
        let cliff = |x: f32, _z: f32| x * 50.0;
        let steep = scatter(&oak(), &cfg, &cliff).unwrap();
        assert_eq!(steep.len(), 0, "slope exceeds max_slope everywhere");
    }

    #[test]
    fn scatter_rejects_bad_config() {
        assert_eq!(
            scatter(
                &oak(),
                &ScatterConfig::new([0.0, 0.0], [10.0, 10.0], 0, 1),
                &flat
            ),
            Err(FoliageError::ZeroCount(0))
        );
        assert_eq!(
            scatter(
                &oak(),
                &ScatterConfig::new([10.0, 0.0], [10.0, 10.0], 5, 1),
                &flat
            ),
            Err(FoliageError::BadArea([10.0, 0.0], [10.0, 10.0]))
        );
    }

    #[test]
    fn wind_sway_is_bounded_and_deterministic() {
        let wind = Wind::new([1.0, 0.0], 0.3, 0.5, 0.5).unwrap();
        assert!((wind.max_sway() - 0.8).abs() < 1e-6);
        let cfg = ScatterConfig::new([-10.0, -10.0], [10.0, 10.0], 50, 99);
        let list = scatter(&oak(), &cfg, &flat).unwrap();
        // Sweep many times: no offset may ever exceed max_sway,
        // and the same (instance, time) always gives the same offset.
        for t in [0.0, 0.25, 1.0, 3.7, 12.5, 100.0] {
            for inst in &list {
                let o = sway_offset(&wind, inst, t);
                let mag = (o[0] * o[0] + o[1] * o[1]).sqrt();
                assert!(
                    mag <= wind.max_sway() + 1e-6,
                    "sway {mag} exceeds max {} at t={t}",
                    wind.max_sway()
                );
                assert_eq!(o, sway_offset(&wind, inst, t), "deterministic at t={t}");
                // Wind blows east (+x) only: no z component, no
                // negative-x component (plants lean with the wind).
                assert!(o[1].abs() < 1e-6);
                assert!(o[0] >= -1e-6);
            }
        }
        // Calm wind never moves anything, at any time.
        let calm = Wind::calm();
        for inst in &list {
            assert_eq!(sway_offset(&calm, inst, 42.0), [0.0, 0.0]);
        }
    }

    #[test]
    fn wind_gusts_travel_so_neighbours_sway_out_of_phase() {
        // Two instances far apart along the wind direction must
        // not always sway in lockstep: the gust wave number
        // decorrelates them.
        let wind = Wind::new([1.0, 0.0], 0.0, 1.0, 0.25).unwrap();
        let a = Instance {
            position: [0.0, 0.0, 0.0],
            scale: 1.0,
            rotation_y: 0.0,
            sway_phase: 0.0,
        };
        let b = Instance {
            position: [60.0, 0.0, 0.0],
            scale: 1.0,
            rotation_y: 0.0,
            sway_phase: 0.0,
        };
        let mut differ = false;
        for i in 0..40 {
            let t = i as f32 * 0.1;
            if (sway_offset(&wind, &a, t)[0] - sway_offset(&wind, &b, t)[0]).abs() > 0.05 {
                differ = true;
                break;
            }
        }
        assert!(differ, "gust wave must decorrelate distant instances");
    }

    #[test]
    fn wind_rejects_bad_params() {
        assert_eq!(
            Wind::new([1.0, 0.0], -0.1, 0.0, 1.0),
            Err(FoliageError::NegativeStrength(-0.1))
        );
        assert_eq!(
            Wind::new([1.0, 0.0], 0.1, -1.0, 1.0),
            Err(FoliageError::NegativeGust(-1.0))
        );
        assert_eq!(
            Wind::new([1.0, 0.0], 0.1, 0.0, 0.0),
            Err(FoliageError::BadGustFrequency(0.0))
        );
        // A zero direction is normalised to east instead of failing.
        let w = Wind::new([0.0, 0.0], 0.1, 0.0, 1.0).unwrap();
        assert_eq!(w.direction, [1.0, 0.0]);
    }

    #[test]
    fn instancing_estimator_shows_the_expected_reduction() {
        // 10,000 trees, 4 types, 1024 instances per draw:
        // without instancing 10,000 calls; with it, ~10.
        let est = estimate_draw_calls(10_000, 4, 1024).unwrap();
        assert_eq!(est.draw_calls_without_instancing, 10_000);
        assert_eq!(est.draw_calls_with_instancing, 12);
        assert!((est.reduction_factor - 10_000.0 / 12.0).abs() < 1e-3);
        assert!(est.reduction_factor > 800.0);
        // One type, one draw, no matter how many instances fit.
        let one = estimate_draw_calls(500, 1, 1024).unwrap();
        assert_eq!(one.draw_calls_with_instancing, 1);
        assert!((one.reduction_factor - 500.0).abs() < 1e-3);
        // Empty forest: zero calls either way, factor 1.0.
        let empty = estimate_draw_calls(0, 3, 1024).unwrap();
        assert_eq!(empty.draw_calls_with_instancing, 0);
        assert_eq!(empty.draw_calls_without_instancing, 0);
        assert_eq!(empty.reduction_factor, 1.0);
        // Per-type version: empty types draw nothing.
        let per = estimate_draw_calls_per_type(&[1000, 0, 250], 1024).unwrap();
        assert_eq!(per.draw_calls_with_instancing, 2);
        assert_eq!(per.type_count, 2);
        assert_eq!(per.draw_calls_without_instancing, 1250);
        assert_eq!(
            estimate_draw_calls(10, 2, 0),
            Err(FoliageError::BadInstancesPerDraw(0))
        );
    }

    #[test]
    fn serde_round_trips() {
        let veg = oak();
        let json = serde_json::to_string(&veg).unwrap();
        let back: VegetationType = serde_json::from_str(&json).unwrap();
        assert_eq!(veg, back);
        let wind = Wind::new([0.6, 0.8], 0.3, 0.2, 0.7).unwrap();
        let json = serde_json::to_string(&wind).unwrap();
        let back: Wind = serde_json::from_str(&json).unwrap();
        assert_eq!(wind, back);
        let inst = Instance {
            position: [1.0, 2.0, 3.0],
            scale: 1.1,
            rotation_y: 0.5,
            sway_phase: 2.0,
        };
        let json = serde_json::to_string(&inst).unwrap();
        let back: Instance = serde_json::from_str(&json).unwrap();
        assert_eq!(inst, back);
        let est = estimate_draw_calls(100, 2, 64).unwrap();
        let json = serde_json::to_string(&est).unwrap();
        let back: DrawCostEstimate = serde_json::from_str(&json).unwrap();
        assert_eq!(est, back);
    }

    #[test]
    fn rng_stream_is_stable_across_constructions() {
        let mut a = SeededRng::new(1234);
        let mut b = SeededRng::new(1234);
        for _ in 0..100 {
            assert_eq!(a.next_u64(), b.next_u64());
            assert_eq!(a.next_f32(), b.next_f32());
        }
        let mut c = SeededRng::new(1235);
        assert_ne!(a.next_u64(), c.next_u64());
    }
}
