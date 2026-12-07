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
//!   [`sway_offset_3d`] is the height-weighted version: the
//!   offset tapers linearly from the tip to the base (the base
//!   never moves) and the leaning tip drops vertically, with
//!   [`bend_angle`] reporting the lean angle.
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
    #[error("draw-call estimate overflow while summing {0}")]
    EstimateOverflow(&'static str),
    #[error("invalid non-finite or inconsistent numeric state: {0}")]
    InvalidNumericState(&'static str),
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
#[serde(try_from = "VegetationTypeRaw")]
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

#[derive(Deserialize)]
struct VegetationTypeRaw {
    id: String,
    mesh_ref: String,
    target_count: u32,
    scale_min: f32,
    scale_max: f32,
    #[serde(default = "default_true")]
    random_rotation: bool,
    #[serde(default = "default_slope")]
    max_slope: f32,
    #[serde(default)]
    height_min: f32,
    #[serde(default = "default_height_max")]
    height_max: f32,
}

impl TryFrom<VegetationTypeRaw> for VegetationType {
    type Error = FoliageError;

    fn try_from(raw: VegetationTypeRaw) -> Result<Self, Self::Error> {
        let limits = [
            raw.scale_min,
            raw.scale_max,
            raw.max_slope,
            raw.height_min,
            raw.height_max,
        ];
        if limits.iter().any(|v| !v.is_finite())
            || raw.scale_min < 0.0
            || raw.scale_min > raw.scale_max
            || raw.max_slope < 0.0
            || raw.height_min > raw.height_max
        {
            return Err(FoliageError::InvalidNumericState(
                "vegetation limits must be finite and ordered",
            ));
        }
        Ok(Self {
            id: raw.id,
            mesh_ref: raw.mesh_ref,
            target_count: raw.target_count,
            scale_min: raw.scale_min,
            scale_max: raw.scale_max,
            random_rotation: raw.random_rotation,
            max_slope: raw.max_slope,
            height_min: raw.height_min,
            height_max: raw.height_max,
        })
    }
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
#[serde(try_from = "InstanceRaw")]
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

#[derive(Deserialize)]
struct InstanceRaw {
    position: [f32; 3],
    scale: f32,
    rotation_y: f32,
    sway_phase: f32,
}

impl TryFrom<InstanceRaw> for Instance {
    type Error = FoliageError;

    fn try_from(raw: InstanceRaw) -> Result<Self, Self::Error> {
        if raw.position.iter().any(|v| !v.is_finite())
            || !raw.scale.is_finite()
            || !raw.rotation_y.is_finite()
            || !raw.sway_phase.is_finite()
        {
            return Err(FoliageError::InvalidNumericState(
                "instance values must be finite",
            ));
        }
        Ok(Self {
            position: raw.position,
            scale: raw.scale,
            rotation_y: raw.rotation_y,
            sway_phase: raw.sway_phase,
        })
    }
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
    if config
        .area_min
        .iter()
        .chain(config.area_max.iter())
        .any(|v| !v.is_finite())
    {
        return Err(FoliageError::InvalidNumericState(
            "scatter area bounds must be finite",
        ));
    }
    if config.area_min[0] >= config.area_max[0] || config.area_min[1] >= config.area_max[1] {
        return Err(FoliageError::BadArea(config.area_min, config.area_max));
    }
    if [
        veg.scale_min,
        veg.scale_max,
        veg.max_slope,
        veg.height_min,
        veg.height_max,
    ]
    .iter()
    .any(|v| !v.is_finite())
        || veg.scale_min < 0.0
        || veg.scale_min > veg.scale_max
        || veg.max_slope < 0.0
        || veg.height_min > veg.height_max
    {
        return Err(FoliageError::InvalidNumericState(
            "vegetation limits must be finite and ordered",
        ));
    }
    let mut rng = SeededRng::new(config.seed);
    // Grow only as placements are accepted: a large requested count may
    // produce no instances when terrain filters reject every candidate.
    let mut out = Vec::new();
    let mut attempts = 0u32;
    let budget = config
        .count
        .saturating_mul(config.max_attempts_per_instance.max(1));
    while out.len() < config.count as usize && attempts < budget {
        attempts += 1;
        // Compute the span in f64: finite f32 endpoints can have a
        // difference larger than f32::MAX, even though every sampled
        // point between them is representable as f32.
        let sample_axis = |min: f32, max: f32, unit: f32| {
            (f64::from(min) + f64::from(unit) * (f64::from(max) - f64::from(min))) as f32
        };
        let x = sample_axis(config.area_min[0], config.area_max[0], rng.next_f32());
        let z = sample_axis(config.area_min[1], config.area_max[1], rng.next_f32());
        let h = height_at(x, z);
        if !h.is_finite() {
            return Err(FoliageError::InvalidNumericState(
                "terrain height must be finite",
            ));
        }
        if h < veg.height_min || h > veg.height_max {
            continue;
        }
        // Slope from a 1 m central difference of the height fn.
        let hx_plus = height_at(x + 1.0, z);
        let hx_minus = height_at(x - 1.0, z);
        let hz_plus = height_at(x, z + 1.0);
        let hz_minus = height_at(x, z - 1.0);
        if [hx_plus, hx_minus, hz_plus, hz_minus]
            .iter()
            .any(|v| !v.is_finite())
        {
            return Err(FoliageError::InvalidNumericState(
                "terrain samples must be finite",
            ));
        }
        let hx = hx_plus - hx_minus;
        let hz = hz_plus - hz_minus;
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
#[serde(try_from = "WindRaw")]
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

#[derive(Deserialize)]
struct WindRaw {
    direction: [f32; 2],
    strength: f32,
    gust_strength: f32,
    gust_frequency: f32,
    #[serde(default = "default_gust_wave")]
    gust_wave_number: f32,
}

impl TryFrom<WindRaw> for Wind {
    type Error = FoliageError;

    fn try_from(raw: WindRaw) -> Result<Self, Self::Error> {
        if raw.direction.iter().any(|v| !v.is_finite())
            || [
                raw.strength,
                raw.gust_strength,
                raw.gust_frequency,
                raw.gust_wave_number,
            ]
            .iter()
            .any(|v| !v.is_finite())
        {
            return Err(FoliageError::InvalidNumericState(
                "wind values must be finite",
            ));
        }
        if raw.strength < 0.0 || raw.gust_strength < 0.0 || raw.gust_wave_number < 0.0 {
            return Err(FoliageError::InvalidNumericState(
                "wind magnitudes must be non-negative",
            ));
        }
        if raw.gust_frequency <= 0.0 {
            return Err(FoliageError::BadGustFrequency(raw.gust_frequency));
        }
        let length = raw.direction[0].hypot(raw.direction[1]);
        let direction = if length < 1e-9 {
            [1.0, 0.0]
        } else {
            [raw.direction[0] / length, raw.direction[1] / length]
        };
        Ok(Self {
            direction,
            strength: raw.strength,
            gust_strength: raw.gust_strength,
            gust_frequency: raw.gust_frequency,
            gust_wave_number: raw.gust_wave_number,
        })
    }
}

impl Wind {
    pub fn new(
        direction: [f32; 2],
        strength: f32,
        gust_strength: f32,
        gust_frequency: f32,
    ) -> Result<Self, FoliageError> {
        if direction.iter().any(|v| !v.is_finite()) {
            return Err(FoliageError::InvalidNumericState(
                "wind direction must be finite",
            ));
        }
        for (name, value) in [
            ("strength", strength),
            ("gust strength", gust_strength),
            ("gust frequency", gust_frequency),
        ] {
            if !value.is_finite() {
                return Err(FoliageError::InvalidNumericState(name));
            }
        }
        if strength < 0.0 {
            return Err(FoliageError::NegativeStrength(strength));
        }
        if gust_strength < 0.0 {
            return Err(FoliageError::NegativeGust(gust_strength));
        }
        if gust_frequency <= 0.0 || !gust_frequency.is_finite() {
            return Err(FoliageError::BadGustFrequency(gust_frequency));
        }
        let len = direction[0].hypot(direction[1]);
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
///
/// This is the offset at the **top** of the plant (taper 1).
/// For a vertex part-way up the stem — where the offset is
/// smaller and the tip drops as it leans — use
/// [`sway_offset_3d`], which tapers this value by height.
pub fn sway_offset(wind: &Wind, instance: &Instance, time_secs: f32) -> [f32; 2] {
    if wind.direction.iter().any(|v| !v.is_finite())
        || !wind.strength.is_finite()
        || !wind.gust_strength.is_finite()
        || !wind.gust_frequency.is_finite()
        || !wind.gust_wave_number.is_finite()
        || instance.position.iter().any(|v| !v.is_finite())
        || !instance.sway_phase.is_finite()
        || !time_secs.is_finite()
        || !wind.max_sway().is_finite()
        || wind.strength < 0.0
        || wind.gust_strength < 0.0
    {
        return [0.0, 0.0];
    }
    if wind.max_sway() <= 0.0 {
        return [0.0, 0.0];
    }
    let direction_length = f64::from(wind.direction[0]).hypot(f64::from(wind.direction[1]));
    let direction = if direction_length < 1e-9 {
        [1.0, 0.0]
    } else {
        [
            (f64::from(wind.direction[0]) / direction_length) as f32,
            (f64::from(wind.direction[1]) / direction_length) as f32,
        ]
    };
    // Every accepted f32 is finite, but the products/sums used for phases
    // can overflow f32. f64 comfortably holds their full finite-f32 range.
    let time = f64::from(time_secs);
    let phase = f64::from(instance.sway_phase);
    let steady = 0.5 + 0.5 * (time + phase).sin();
    let along = f64::from(instance.position[0]) * f64::from(direction[0])
        + f64::from(instance.position[2]) * f64::from(direction[1]);
    let gust_phase = std::f64::consts::TAU * f64::from(wind.gust_frequency) * time
        + f64::from(wind.gust_wave_number) * along
        + phase;
    let gust = 0.5 + 0.5 * gust_phase.sin();
    let magnitude =
        (f64::from(wind.strength) * steady + f64::from(wind.gust_strength) * gust) as f32;
    [direction[0] * magnitude, direction[1] * magnitude]
}

/// Height-weighted bend: the sway offset of one *vertex* of a plant
/// at time `t` seconds, as `[x, y, z]` metres.
///
/// The horizontal part is [`sway_offset`] (the top-of-plant value)
/// tapered linearly by height: a vertex at `vertex_height_m` on a
/// plant `plant_height_m` tall moves by `taper = vertex_height_m /
/// plant_height_m` of the top offset, so the base (`vertex_height_m`
/// = 0) never moves and the tip moves most — a tree sways at the
/// crown, not at the trunk. The vertical part is the tip drop of a
/// leaning stem: a stem of length `h` leaning far enough to displace
/// its tip horizontally by `m` drops by `h - sqrt(h² - m²)` (the
/// rigid-lean drop; `m` is capped at `h`, i.e. the lean saturates at
/// a horizontal stem). So `y` is always `<= 0`, and `|y| <=
/// vertex_height_m`.
///
/// Degenerate inputs fail closed to `[0, 0, 0]`: a non-positive or
/// non-finite plant height, or a non-finite vertex height. A vertex
/// above the plant top clamps to the top taper (1.0); below ground
/// clamps to the base (0.0). Driven by the same gust-wave wind model
/// as [`sway_offset`], so the bend travels across the forest with the
/// gusts. Pure function of (position, time, wind, heights).
pub fn sway_offset_3d(
    wind: &Wind,
    instance: &Instance,
    time_secs: f32,
    vertex_height_m: f32,
    plant_height_m: f32,
) -> [f32; 3] {
    if !vertex_height_m.is_finite()
        || !plant_height_m.is_finite()
        || plant_height_m <= 0.0
    {
        return [0.0, 0.0, 0.0];
    }
    let taper = (vertex_height_m / plant_height_m).clamp(0.0, 1.0);
    let flat = sway_offset(wind, instance, time_secs);
    let hx = flat[0] * taper;
    let hz = flat[1] * taper;
    let h = vertex_height_m.max(0.0);
    let m = (hx * hx + hz * hz).sqrt();
    let drop = if h > 0.0 {
        // Rigid-lean drop, with the horizontal lean capped at the
        // stem length so the square root stays real.
        let mc = m.min(h);
        h - (h * h - mc * mc).max(0.0).sqrt()
    } else {
        0.0
    };
    [hx, -drop, hz]
}

/// Lean angle of the whole plant (radians from vertical) at time
/// `t` seconds: `asin(top_offset / plant_height)`, where the top
/// offset is [`sway_offset`]'s magnitude. 0 in calm air; a short
/// plant leans further than a tall one under the same wind. 0 for a
/// non-positive or non-finite plant height.
pub fn bend_angle(
    wind: &Wind,
    instance: &Instance,
    time_secs: f32,
    plant_height_m: f32,
) -> f32 {
    if !plant_height_m.is_finite() || plant_height_m <= 0.0 {
        return 0.0;
    }
    let flat = sway_offset(wind, instance, time_secs);
    let m = (flat[0] * flat[0] + flat[1] * flat[1]).sqrt();
    (m / plant_height_m).min(1.0).asin()
}

// ---------------------------------------------------------------- cost

/// What one instanced draw costs, compared with drawing every
/// instance on its own. Numbers are draw calls, not GPU time:
/// the claim "costs almost nothing" is about call count, and
/// the profiler worker measures the time side.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "DrawCostEstimateRaw")]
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

#[derive(Deserialize)]
struct DrawCostEstimateRaw {
    instance_count: u32,
    type_count: u32,
    draw_calls_without_instancing: u32,
    draw_calls_with_instancing: u32,
    reduction_factor: f32,
    instances_per_draw_call: f32,
}

impl TryFrom<DrawCostEstimateRaw> for DrawCostEstimate {
    type Error = FoliageError;

    fn try_from(raw: DrawCostEstimateRaw) -> Result<Self, Self::Error> {
        if !raw.reduction_factor.is_finite() || !raw.instances_per_draw_call.is_finite() {
            return Err(FoliageError::InvalidNumericState(
                "draw estimate values must be finite",
            ));
        }
        Ok(Self {
            instance_count: raw.instance_count,
            type_count: raw.type_count,
            draw_calls_without_instancing: raw.draw_calls_without_instancing,
            draw_calls_with_instancing: raw.draw_calls_with_instancing,
            reduction_factor: raw.reduction_factor,
            instances_per_draw_call: raw.instances_per_draw_call,
        })
    }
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
    if type_count == 0 {
        return Ok(DrawCostEstimate {
            instance_count,
            type_count: 0,
            draw_calls_without_instancing: instance_count,
            draw_calls_with_instancing: 0,
            reduction_factor: 1.0,
            instances_per_draw_call: 0.0,
        });
    }
    let quotient = instance_count / type_count;
    let remainder = instance_count % type_count;
    let per_type_draws = |count: u32| u64::from(count.div_ceil(instances_per_draw));
    let with = u64::from(remainder) * per_type_draws(quotient.saturating_add(1))
        + u64::from(type_count - remainder) * per_type_draws(quotient);
    let with =
        u32::try_from(with).map_err(|_| FoliageError::EstimateOverflow("instanced draw calls"))?;
    let active_types = instance_count.min(type_count);
    let reduction = if with == 0 {
        1.0
    } else {
        instance_count as f32 / with as f32
    };
    Ok(DrawCostEstimate {
        instance_count,
        type_count: active_types,
        draw_calls_without_instancing: instance_count,
        draw_calls_with_instancing: with,
        reduction_factor: reduction,
        instances_per_draw_call: if with == 0 {
            0.0
        } else {
            instance_count as f32 / with as f32
        },
    })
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
    let type_count = instances_per_type.iter().filter(|&&c| c > 0).count() as u32;
    let with = instances_per_type
        .iter()
        .map(|&c| c.div_ceil(instances_per_draw))
        .try_fold(0u32, |total, draws| total.checked_add(draws))
        .ok_or(FoliageError::EstimateOverflow("instanced draw calls"))?;
    let instance_count = instances_per_type
        .iter()
        .try_fold(0u32, |total, &count| total.checked_add(count))
        .ok_or(FoliageError::EstimateOverflow("instance counts"))?;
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
        assert!(matches!(
            scatter(
                &oak(),
                &ScatterConfig::new([f32::NAN, 0.0], [10.0, 10.0], 5, 1),
                &flat
            ),
            Err(FoliageError::InvalidNumericState(_))
        ));
        assert!(matches!(
            scatter(
                &oak(),
                &ScatterConfig::new([0.0, 0.0], [10.0, 10.0], 5, 1),
                &|_, _| f32::NAN
            ),
            Err(FoliageError::InvalidNumericState(_))
        ));
        let mut bad_veg = oak();
        bad_veg.max_slope = f32::INFINITY;
        assert!(matches!(
            scatter(
                &bad_veg,
                &ScatterConfig::new([0.0, 0.0], [10.0, 10.0], 5, 1),
                &flat
            ),
            Err(FoliageError::InvalidNumericState(_))
        ));
    }

    #[test]
    fn scatter_handles_finite_bounds_with_overflowing_f32_span() {
        let config = ScatterConfig::new([-f32::MAX, 0.0], [f32::MAX, 1.0], 32, 7);
        let instances = scatter(&oak(), &config, &flat).unwrap();
        assert_eq!(instances.len(), 32);
        for instance in instances {
            assert!(instance.position[0].is_finite());
            assert!((-f32::MAX..=f32::MAX).contains(&instance.position[0]));
            assert!(instance.position[2].is_finite());
            assert!((0.0..1.0).contains(&instance.position[2]));
        }
    }

    #[test]
    fn scatter_rejected_large_request_returns_empty() {
        let mut config = ScatterConfig::new([0.0, 0.0], [1.0, 1.0], 100_000, 7);
        config.max_attempts_per_instance = 1;
        let attempts = std::cell::Cell::new(0u32);
        let rejected = |_: f32, _: f32| {
            attempts.set(attempts.get() + 1);
            20_000.0
        };
        let instances = scatter(&oak(), &config, &rejected).unwrap();
        assert!(instances.is_empty());
        assert_eq!(attempts.get(), config.count);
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
    fn sway_offset_fails_closed_for_negative_public_amplitudes() {
        let negative_base = Wind {
            direction: [1.0, 0.0],
            strength: -1.0,
            gust_strength: 1.5,
            gust_frequency: 1.0,
            gust_wave_number: 0.0,
        };
        let base_instance = Instance {
            position: [0.0; 3],
            scale: 1.0,
            rotation_y: 0.0,
            sway_phase: 0.0,
        };
        assert!(negative_base.max_sway() > 0.0);
        assert_eq!(
            sway_offset(&negative_base, &base_instance, std::f32::consts::FRAC_PI_2),
            [0.0, 0.0]
        );

        let negative_gust = Wind {
            strength: 1.5,
            gust_strength: -1.0,
            ..negative_base
        };
        let gust_instance = Instance {
            sway_phase: -std::f32::consts::FRAC_PI_2,
            ..base_instance
        };
        assert!(negative_gust.max_sway() > 0.0);
        assert_eq!(
            sway_offset(&negative_gust, &gust_instance, std::f32::consts::FRAC_PI_2),
            [0.0, 0.0]
        );
    }

    #[test]
    fn height_weighted_bend_tapers_to_the_base_and_drops_the_tip() {
        let wind = Wind::new([1.0, 0.0], 0.3, 0.5, 0.5).unwrap();
        let instance = Instance {
            position: [0.0, 0.0, 0.0],
            scale: 1.0,
            rotation_y: 0.0,
            sway_phase: std::f32::consts::FRAC_PI_2,
        };
        let plant_height = 4.0;
        let t = 0.0;
        // The base never moves.
        assert_eq!(
            sway_offset_3d(&wind, &instance, t, 0.0, plant_height),
            [0.0, 0.0, 0.0]
        );
        // Mid-height: half the horizontal offset of the top.
        let top = sway_offset_3d(&wind, &instance, t, plant_height, plant_height);
        let mid = sway_offset_3d(&wind, &instance, t, plant_height / 2.0, plant_height);
        assert!((mid[0] - top[0] / 2.0).abs() < 1e-6);
        assert!((mid[2] - top[2] / 2.0).abs() < 1e-6);
        // The top's horizontal offset is exactly the old 2D sway.
        let flat = sway_offset(&wind, &instance, t);
        assert!((top[0] - flat[0]).abs() < 1e-6 && (top[2] - flat[1]).abs() < 1e-6);
        // The tip drops (y <= 0) whenever it leans, and the drop
        // grows with the lean: stronger wind -> bigger drop.
        assert!(top[1] < 0.0, "leaning tip must drop: {:?}", top);
        let strong = Wind::new([1.0, 0.0], 1.0, 1.0, 0.5).unwrap();
        let top_strong = sway_offset_3d(&strong, &instance, t, plant_height, plant_height);
        assert!(
            top_strong[1] < top[1],
            "stronger wind must drop the tip further: {:?} vs {:?}",
            top_strong,
            top
        );
        // Calm wind: nothing moves at any height.
        let calm = Wind::calm();
        assert_eq!(
            sway_offset_3d(&calm, &instance, t, plant_height, plant_height),
            [0.0, 0.0, 0.0]
        );
        // Bounds at every height: horizontal never exceeds max_sway,
        // drop never exceeds the vertex height.
        for h in [0.5, 1.0, 2.0, 4.0] {
            let o = sway_offset_3d(&strong, &instance, 3.7, h, plant_height);
            assert!(
                (o[0] * o[0] + o[2] * o[2]).sqrt() <= strong.max_sway() + 1e-6,
                "horizontal sway exceeds max at h={h}: {o:?}"
            );
            assert!(o[1] <= 0.0 && o[1] >= -h, "drop out of range at h={h}: {o:?}");
        }
        // Degenerate heights fail closed to zero.
        assert_eq!(
            sway_offset_3d(&wind, &instance, t, 1.0, 0.0),
            [0.0, 0.0, 0.0]
        );
        assert_eq!(
            sway_offset_3d(&wind, &instance, t, f32::NAN, plant_height),
            [0.0, 0.0, 0.0]
        );
    }

    #[test]
    fn bend_angle_is_zero_in_calm_air_and_grows_with_wind() {
        let instance = Instance {
            position: [0.0, 0.0, 0.0],
            scale: 1.0,
            rotation_y: 0.0,
            sway_phase: std::f32::consts::FRAC_PI_2,
        };
        assert_eq!(bend_angle(&Wind::calm(), &instance, 0.0, 4.0), 0.0);
        let wind = Wind::new([1.0, 0.0], 0.3, 0.5, 0.5).unwrap();
        let angle = bend_angle(&wind, &instance, 0.0, 4.0);
        assert!(angle > 0.0 && angle < std::f32::consts::FRAC_PI_2);
        // At t=0 with phase pi/2 the top offset is max_sway 0.8 m on a
        // 4 m plant: asin(0.8 / 4.0).
        assert!((angle - 0.2f32.asin()).abs() < 1e-6, "angle = {angle}");
        // A shorter plant leans further under the same wind.
        assert!(bend_angle(&wind, &instance, 0.0, 1.0) > angle);
        // Degenerate height: no lean.
        assert_eq!(bend_angle(&wind, &instance, 0.0, 0.0), 0.0);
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
    fn sway_phases_remain_finite_for_extreme_finite_inputs() {
        let wind = Wind {
            direction: [1.0, 0.0],
            strength: 1.0,
            gust_strength: 1.0,
            gust_frequency: f32::MAX,
            gust_wave_number: f32::MAX,
        };
        let instance = Instance {
            position: [f32::MAX, 0.0, -f32::MAX],
            scale: 1.0,
            rotation_y: 0.0,
            sway_phase: f32::MAX,
        };
        let offset = sway_offset(&wind, &instance, f32::MAX);
        assert!(offset.iter().all(|value| value.is_finite()));
        assert!(offset[0] >= 0.0 && offset[0] <= wind.max_sway());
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
        assert!(matches!(
            Wind::new([1.0, 0.0], f32::NAN, 0.0, 1.0),
            Err(FoliageError::InvalidNumericState(_))
        ));
        assert!(matches!(
            Wind::new([1.0, 0.0], 0.1, f32::INFINITY, 1.0),
            Err(FoliageError::InvalidNumericState(_))
        ));
        assert!(matches!(
            Wind::new([f32::NAN, 0.0], 0.1, 0.0, 1.0),
            Err(FoliageError::InvalidNumericState(_))
        ));
        // A zero direction is normalised to east instead of failing.
        let w = Wind::new([0.0, 0.0], 0.1, 0.0, 1.0).unwrap();
        assert_eq!(w.direction, [1.0, 0.0]);
        let invalid_wind = Wind {
            gust_wave_number: f32::INFINITY,
            ..w
        };
        let instance = Instance {
            position: [0.0; 3],
            scale: 1.0,
            rotation_y: 0.0,
            sway_phase: 0.0,
        };
        assert_eq!(sway_offset(&invalid_wind, &instance, 1.0), [0.0, 0.0]);
    }

    #[test]
    fn wind_normalizes_maximum_finite_direction_on_construction_and_deserialization() {
        let wind = Wind::new([f32::MAX, 0.0], 0.1, 0.0, 1.0).unwrap();
        assert_eq!(wind.direction, [1.0, 0.0]);

        let encoded = format!(
            r#"{{"direction":[{},0.0],"strength":0.1,"gust_strength":0.0,"gust_frequency":1.0}}"#,
            f32::MAX
        );
        let decoded: Wind = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.direction, [1.0, 0.0]);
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
        let huge_empty_types = estimate_draw_calls(0, u32::MAX, 1024).unwrap();
        assert_eq!(huge_empty_types.instance_count, 0);
        assert_eq!(huge_empty_types.type_count, 0);
        assert_eq!(huge_empty_types.draw_calls_with_instancing, 0);
        assert_eq!(huge_empty_types.draw_calls_without_instancing, 0);
        assert_eq!(huge_empty_types.reduction_factor, 1.0);
        // Per-type version: empty types draw nothing.
        let per = estimate_draw_calls_per_type(&[1000, 0, 250], 1024).unwrap();
        assert_eq!(per.draw_calls_with_instancing, 2);
        assert_eq!(per.type_count, 2);
        assert_eq!(per.draw_calls_without_instancing, 1250);
        assert_eq!(
            estimate_draw_calls(10, 2, 0),
            Err(FoliageError::BadInstancesPerDraw(0))
        );
        for (instances, expected_without) in [(10, 10), (0, 0)] {
            let no_types = estimate_draw_calls(instances, 0, 1024).unwrap();
            assert_eq!(no_types.instance_count, instances);
            assert_eq!(no_types.type_count, 0);
            assert_eq!(no_types.draw_calls_without_instancing, expected_without);
            assert_eq!(no_types.draw_calls_with_instancing, 0);
            assert_eq!(no_types.reduction_factor, 1.0);
            assert_eq!(no_types.instances_per_draw_call, 0.0);
        }
    }

    #[test]
    fn per_type_estimator_rejects_overflowing_instance_total() {
        assert_eq!(
            estimate_draw_calls_per_type(&[u32::MAX, 1], u32::MAX),
            Err(FoliageError::EstimateOverflow("instance counts"))
        );
    }

    #[test]
    fn per_type_estimator_rejects_overflowing_draw_call_total() {
        assert_eq!(
            estimate_draw_calls_per_type(&[u32::MAX, u32::MAX], 1),
            Err(FoliageError::EstimateOverflow("instanced draw calls"))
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
    fn deserialization_rejects_invalid_numeric_rules() {
        let mut veg = serde_json::to_value(oak()).unwrap();
        veg["scale_min"] = serde_json::json!(-1.0);
        assert!(serde_json::from_value::<VegetationType>(veg).is_err());

        let mut wind = serde_json::to_value(Wind::calm()).unwrap();
        wind["gust_wave_number"] = serde_json::json!(-0.1);
        assert!(serde_json::from_value::<Wind>(wind).is_err());

        let mut instance = serde_json::to_value(Instance {
            position: [1.0, 2.0, 3.0],
            scale: 1.0,
            rotation_y: 0.0,
            sway_phase: 0.0,
        })
        .unwrap();
        instance["rotation_y"] = serde_json::json!("NaN");
        assert!(serde_json::from_value::<Instance>(instance).is_err());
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

#[cfg(test)]
mod audit_regressions {
    use super::*;

    #[test]
    fn non_unit_public_wind_direction_preserves_sway_bound() {
        let mut wind = Wind::new([1.0, 0.0], 0.3, 0.5, 0.5).unwrap();
        wind.direction = [2.0, 0.0];
        let instance = Instance {
            position: [0.0, 0.0, 0.0],
            scale: 1.0,
            rotation_y: 0.0,
            sway_phase: std::f32::consts::FRAC_PI_2,
        };
        let offset = sway_offset(&wind, &instance, 0.0);
        let magnitude = offset[0].hypot(offset[1]);
        assert!(magnitude <= wind.max_sway() + 1e-6);
    }
}
