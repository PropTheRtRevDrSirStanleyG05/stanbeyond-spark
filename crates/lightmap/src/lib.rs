//! Baked lightmaps for static scenes.
//!
//! # What this is — and what it is not
//!
//! This crate pre-computes irradiance for static geometry so weak
//! hardware can render lit scenes without ray tracing (lighting tier 1,
//! raster PBR). It is **not a full path tracer**. The approximation is
//! stated exactly here so nobody mistakes it for one:
//!
//! * Each static mesh is treated as an axis-aligned box. Its lightmap
//!   covers **all six faces** of that box (one texture per face, in
//!   `Face` order Top, Bottom, Front, Back, Right, Left); a texel is a
//!   point on its face, with that face's outward normal.
//! * Direct light: for every light, Lambert diffuse
//!   `albedo * color * intensity * max(0, dot(N, L)) / (1 + d²)`
//!   (point/spot; directional lights use no distance falloff). Spot
//!   lights add a cone falloff. **Shadow rays are traced**: for each
//!   texel and light, a CPU ray-vs-AABB test against the scene's own
//!   box list (slab method, skipping the texel's own mesh) decides
//!   whether the light reaches the texel — an occluded texel gets no
//!   direct light from that light. Directional lights test the ray
//!   to infinity; point/spot lights only up to the light distance.
//! * Indirect light ("bounces"): a fixed number of bounce rounds
//!   (`bounces`, 0–3). Each round adds
//!   `albedo * mean_direct_irradiance_of_the_scene * 0.5`, i.e. one
//!   diffuse bounce approximated as a scene-wide average, not traced
//!   between surfaces. It is energy-plausible (each round is smaller
//!   than the last) but it cannot produce colour bleeding or contact
//!   darkening.
//! * Hemisphere sampling (`samples`): the direct term is averaged over
//!   `samples` deterministic jittered directions around the light
//!   direction (golden-angle spiral, seeded LCG — no RNG, so a bake is
//!   bit-for-bit deterministic for the same input).
//! * A small `ambient` term keeps unlit texels from going pure black.
//!
//! The result is a [`LightmapAtlas`]: one RGBA8 texture per mesh *face*
//! (six per mesh) plus a UV rect per face telling the renderer where
//! that face's lightmap lives in its own texture (the renderer worker's
//! job is to sample it in the shader — see the seam in README.md).

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum LightmapError {
    #[error("bake params invalid: {0}")]
    InvalidParams(String),
    #[error("serde error: {0}")]
    Serde(#[from] serde_json::Error),
}

/// A light in the static scene. Positions are world units.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Light {
    Point {
        position: [f32; 3],
        color: [f32; 3],
        intensity: f32,
    },
    Directional {
        /// Direction the light travels (pointing down from the sun); must be non-zero.
        direction: [f32; 3],
        color: [f32; 3],
        intensity: f32,
    },
    Spot {
        position: [f32; 3],
        /// Direction the spot light travels; must be non-zero.
        direction: [f32; 3],
        color: [f32; 3],
        intensity: f32,
        /// Cosine of the cone half-angle; 0.9 ≈ a narrow cone.
        cone_cos: f32,
    },
}

/// One static mesh, as plain data: an axis-aligned box with a colour.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StaticMesh {
    pub name: String,
    /// Box centre in world units.
    pub center: [f32; 3],
    /// Box full size in world units (x, y, z).
    pub size: [f32; 3],
    /// Diffuse albedo, linear RGB 0.0–1.0.
    pub albedo: [f32; 3],
}

/// Everything the baker needs: lights + static meshes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct StaticScene {
    pub meshes: Vec<StaticMesh>,
    pub lights: Vec<Light>,
}

/// Bake parameters — resolution / samples / bounces are the
/// dropdown/slider values the editor shows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BakeParams {
    /// Texels per side of each mesh's square lightmap texture.
    pub resolution: u32,
    /// Hemisphere jitter samples per texel per light (1–64).
    pub samples: u32,
    /// Diffuse bounce rounds (0–3).
    pub bounces: u32,
    /// Flat ambient term added to every texel (0.0–1.0).
    pub ambient: f32,
}

impl Default for BakeParams {
    fn default() -> Self {
        BakeParams {
            resolution: 16,
            samples: 8,
            bounces: 1,
            ambient: 0.02,
        }
    }
}

impl BakeParams {
    pub fn validate(&self) -> Result<(), LightmapError> {
        if self.resolution == 0 || self.resolution > 256 {
            return Err(LightmapError::InvalidParams(format!(
                "resolution must be 1..=256, got {}",
                self.resolution
            )));
        }
        if self.samples == 0 || self.samples > 64 {
            return Err(LightmapError::InvalidParams(format!(
                "samples must be 1..=64, got {}",
                self.samples
            )));
        }
        if self.bounces > 3 {
            return Err(LightmapError::InvalidParams(format!(
                "bounces must be 0..=3, got {}",
                self.bounces
            )));
        }
        if !(0.0..=1.0).contains(&self.ambient) {
            return Err(LightmapError::InvalidParams(format!(
                "ambient must be 0.0..=1.0, got {}",
                self.ambient
            )));
        }
        Ok(())
    }
}

fn validate_scene(scene: &StaticScene) -> Result<(), LightmapError> {
    let finite = |values: &[f32], field: &str| {
        if values.iter().all(|value| value.is_finite()) {
            Ok(())
        } else {
            Err(LightmapError::InvalidParams(format!(
                "scene {field} must contain only finite values"
            )))
        }
    };
    for mesh in &scene.meshes {
        finite(&mesh.center, "mesh center")?;
        finite(&mesh.size, "mesh size")?;
        if mesh.size.iter().any(|component| *component <= 0.0) {
            return Err(LightmapError::InvalidParams(format!(
                "mesh size components must be positive, got {:?}",
                mesh.size
            )));
        }
        finite(&mesh.albedo, "mesh albedo")?;
        if mesh
            .albedo
            .iter()
            .any(|component| !(0.0..=1.0).contains(component))
        {
            return Err(LightmapError::InvalidParams(format!(
                "mesh albedo must be within linear RGB range 0.0..=1.0, got {:?}",
                mesh.albedo
            )));
        }
    }
    for light in &scene.lights {
        match light {
            Light::Point {
                position,
                color,
                intensity,
            } => {
                finite(position, "light position")?;
                finite(color, "light color")?;
                finite(&[*intensity], "light intensity")?;
                if *intensity < 0.0 {
                    return Err(LightmapError::InvalidParams(
                        "light intensity must be non-negative".into(),
                    ));
                }
            }
            Light::Directional {
                direction,
                color,
                intensity,
            } => {
                finite(direction, "light direction")?;
                if direction.iter().all(|component| *component == 0.0) {
                    return Err(LightmapError::InvalidParams(
                        "directional light direction must be non-zero".into(),
                    ));
                }
                finite(color, "light color")?;
                finite(&[*intensity], "light intensity")?;
                if *intensity < 0.0 {
                    return Err(LightmapError::InvalidParams(
                        "light intensity must be non-negative".into(),
                    ));
                }
            }
            Light::Spot {
                position,
                direction,
                color,
                intensity,
                cone_cos,
            } => {
                finite(position, "light position")?;
                finite(direction, "light direction")?;
                if direction.iter().all(|component| *component == 0.0) {
                    return Err(LightmapError::InvalidParams(
                        "spot light direction must be non-zero".into(),
                    ));
                }
                finite(color, "light color")?;
                finite(&[*intensity, *cone_cos], "spot light parameters")?;
                if *intensity < 0.0 {
                    return Err(LightmapError::InvalidParams(
                        "light intensity must be non-negative".into(),
                    ));
                }
                if !(-1.0..=1.0).contains(cone_cos) {
                    return Err(LightmapError::InvalidParams(format!(
                        "spot light cone cosine must be within -1.0..=1.0, got {cone_cos}"
                    )));
                }
            }
        }
    }
    Ok(())
}

/// Which face of a mesh box a lightmap texture belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Face {
    Top,
    Bottom,
    Front,
    Back,
    Right,
    Left,
}

impl Default for Face {
    fn default() -> Self {
        Face::Top
    }
}

impl Face {
    /// All six faces, in bake order.
    pub fn all() -> [Face; 6] {
        [
            Face::Top,
            Face::Bottom,
            Face::Front,
            Face::Back,
            Face::Right,
            Face::Left,
        ]
    }

    /// Outward unit normal of this face.
    pub fn normal(&self) -> [f32; 3] {
        match self {
            Face::Top => [0.0, 1.0, 0.0],
            Face::Bottom => [0.0, -1.0, 0.0],
            Face::Front => [0.0, 0.0, 1.0],
            Face::Back => [0.0, 0.0, -1.0],
            Face::Right => [1.0, 0.0, 0.0],
            Face::Left => [-1.0, 0.0, 0.0],
        }
    }

    /// Point on this face of `mesh` at UV coordinates (u, v) in 0..=1.
    /// Front is +Z, Right is +X (right-handed, Y up).
    pub fn point(&self, mesh: &StaticMesh, u: f32, v: f32) -> [f32; 3] {
        let c = mesh.center;
        let s = mesh.size;
        match self {
            Face::Top => [
                c[0] + (u - 0.5) * s[0],
                c[1] + s[1] / 2.0,
                c[2] + (v - 0.5) * s[2],
            ],
            Face::Bottom => [
                c[0] + (u - 0.5) * s[0],
                c[1] - s[1] / 2.0,
                c[2] + (v - 0.5) * s[2],
            ],
            Face::Front => [
                c[0] + (u - 0.5) * s[0],
                c[1] + (v - 0.5) * s[1],
                c[2] + s[2] / 2.0,
            ],
            Face::Back => [
                c[0] + (u - 0.5) * s[0],
                c[1] + (v - 0.5) * s[1],
                c[2] - s[2] / 2.0,
            ],
            Face::Right => [
                c[0] + s[0] / 2.0,
                c[1] + (v - 0.5) * s[1],
                c[2] + (u - 0.5) * s[2],
            ],
            Face::Left => [
                c[0] - s[0] / 2.0,
                c[1] + (v - 0.5) * s[1],
                c[2] + (u - 0.5) * s[2],
            ],
        }
    }
}

/// One baked texture: raw RGBA8 bytes, row-major, plus the UV rect the
/// mesh's face maps into (here always the full texture).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LightmapTexture {
    pub mesh_name: String,
    /// Which face of the mesh this texture covers.
    #[serde(default)]
    pub face: Face,
    pub width: u32,
    pub height: u32,
    /// `width * height * 4` bytes, RGBA, sRGB-encoded 0–255.
    pub texels: Vec<u8>,
    /// UV rect [u0, v0, u1, v1] of this mesh inside its texture.
    pub uv_rect: [f32; 4],
}

impl LightmapTexture {
    /// Irradiance of one texel as linear RGB 0.0–1.0 (inverse of the
    /// sRGB encode used when baking). Useful for tests and tooling.
    pub fn texel_linear(&self, x: u32, y: u32) -> [f32; 3] {
        let idx = ((y * self.width + x) * 4) as usize;
        let mut out = [0.0; 3];
        for c in 0..3 {
            let s = self.texels[idx + c] as f32 / 255.0;
            out[c] = if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            };
        }
        out
    }
}

/// The whole bake result: one texture per mesh face, in scene order
/// (mesh 0's six faces, then mesh 1's, ...). Face order within a mesh
/// is [`Face::all()`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LightmapAtlas {
    pub textures: Vec<LightmapTexture>,
    /// Params the atlas was baked with (reproducibility record).
    pub params: BakeParams,
}

impl LightmapAtlas {
    pub fn to_json(&self) -> Result<String, LightmapError> {
        Ok(serde_json::to_string(self)?)
    }
    pub fn from_json(json: &str) -> Result<LightmapAtlas, LightmapError> {
        Ok(serde_json::from_str(json)?)
    }
}

// --- deterministic helpers -------------------------------------------------

/// Tiny LCG, fixed seed per (texel, light) — deterministic by construction.
fn lcg(seed: u64) -> impl Iterator<Item = f32> {
    let mut state = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    std::iter::from_fn(move || {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        Some(((state >> 40) as f32) / ((1u64 << 24) as f32))
    })
}

fn clamp01(v: f32) -> f32 {
    v.clamp(0.0, 1.0)
}

/// Linear 0.0–1.0 to sRGB byte.
fn linear_to_srgb_byte(v: f32) -> u8 {
    let s = if v <= 0.0031308 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    };
    (clamp01(s) * 255.0).round() as u8
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn len(a: [f32; 3]) -> f32 {
    dot(a, a).sqrt()
}

/// Slab-method ray vs axis-aligned box: true when the ray from
/// `origin` along unit `dir` enters `mesh`'s box at a distance in
/// `(EPS, max_dist)`, or starts inside it (the ray then exits through
/// it). A ray that starts exactly on a face and leaves outward does
/// NOT count — so a texel never shadows itself through the box it
/// sits on, and touching boxes do not shadow each other.
fn ray_hits_box(origin: [f32; 3], dir: [f32; 3], mesh: &StaticMesh, max_dist: f32) -> bool {
    const EPS: f32 = 1e-3;
    let mut tmin = 0.0f32;
    let mut tmax = max_dist;
    for axis in 0..3 {
        let lo = mesh.center[axis] - mesh.size[axis] / 2.0;
        let hi = mesh.center[axis] + mesh.size[axis] / 2.0;
        if dir[axis].abs() < 1e-8 {
            if origin[axis] < lo || origin[axis] > hi {
                return false;
            }
        } else {
            let inv = 1.0 / dir[axis];
            let mut t0 = (lo - origin[axis]) * inv;
            let mut t1 = (hi - origin[axis]) * inv;
            if t0 > t1 {
                std::mem::swap(&mut t0, &mut t1);
            }
            if t0 > tmin {
                tmin = t0;
            }
            if t1 < tmax {
                tmax = t1;
            }
            if tmin > tmax {
                return false;
            }
        }
    }
    // tmax > EPS: the ray spends real distance inside the box (or
    // starts inside it). tmin < max_dist: the entry is before the
    // light. A ray starting on a face and leaving outward has
    // tmax ~= 0 and is rejected by the EPS test.
    tmax > EPS && tmin < max_dist
}

/// Is `point` shadowed from the light in direction `to_light` (unit
/// vector from the point toward the light)? Casts a ray against every
/// mesh in the scene except the texel's own mesh (`self_index`);
/// `max_dist` is the distance to the light (`f32::INFINITY` for a
/// directional light). The ray origin is nudged 1 mm toward the light
/// so a texel sitting on a shared face does not self-shadow.
fn occluded(
    scene: &StaticScene,
    self_index: usize,
    point: [f32; 3],
    to_light: [f32; 3],
    max_dist: f32,
) -> bool {
    let origin = [
        point[0] + to_light[0] * 1e-3,
        point[1] + to_light[1] * 1e-3,
        point[2] + to_light[2] * 1e-3,
    ];
    scene
        .meshes
        .iter()
        .enumerate()
        .any(|(i, mesh)| i != self_index && ray_hits_box(origin, to_light, mesh, max_dist))
}

const GOLDEN_ANGLE: f32 = 2.399_963_1;
const MAX_SAMPLE_OFFSET: f32 = 0.035_355_34;

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// Build a stable tangent frame around the normalized light direction.
fn tangent_frame(direction: [f32; 3]) -> ([f32; 3], [f32; 3], [f32; 3]) {
    let direction_len = len(direction);
    let axis = if direction_len.is_finite() && direction_len > 1e-6 {
        [
            direction[0] / direction_len,
            direction[1] / direction_len,
            direction[2] / direction_len,
        ]
    } else {
        [0.0, 1.0, 0.0]
    };
    let reference = if axis[1].abs() < 0.9 {
        [0.0, 1.0, 0.0]
    } else {
        [1.0, 0.0, 0.0]
    };
    let tangent_raw = cross(axis, reference);
    let tangent_len = len(tangent_raw).max(1e-6);
    let tangent = [
        tangent_raw[0] / tangent_len,
        tangent_raw[1] / tangent_len,
        tangent_raw[2] / tangent_len,
    ];
    let bitangent = cross(axis, tangent);
    (axis, tangent, bitangent)
}

fn golden_angle_sample(
    axis: [f32; 3],
    tangent: [f32; 3],
    bitangent: [f32; 3],
    sample_index: u32,
    sample_count: u32,
    phase: f32,
) -> [f32; 3] {
    let radius = MAX_SAMPLE_OFFSET * ((sample_index as f32 + 0.5) / sample_count as f32).sqrt();
    let angle = phase + sample_index as f32 * GOLDEN_ANGLE;
    let tangent_offset = [
        tangent[0] * angle.cos() + bitangent[0] * angle.sin(),
        tangent[1] * angle.cos() + bitangent[1] * angle.sin(),
        tangent[2] * angle.cos() + bitangent[2] * angle.sin(),
    ];
    let sample = [
        axis[0] + tangent_offset[0] * radius,
        axis[1] + tangent_offset[1] * radius,
        axis[2] + tangent_offset[2] * radius,
    ];
    let sample_len = len(sample).max(1e-6);
    [
        sample[0] / sample_len,
        sample[1] / sample_len,
        sample[2] / sample_len,
    ]
}

/// Direct irradiance at `point` (face normal `normal`) from one light,
/// averaged over `samples` jittered directions. Returns linear RGB.
/// When `occluders` is `Some((scene, self_index))`, a shadow ray is
/// cast per light (using the un-jittered direction to the light) and
/// an occluded texel gets no direct light from that light.
fn direct_light(
    light: &Light,
    point: [f32; 3],
    normal: [f32; 3],
    albedo: [f32; 3],
    samples: u32,
    seed: u64,
    occluders: Option<(&StaticScene, usize)>,
) -> [f32; 3] {
    let mut acc = [0.0f32; 3];
    let mut rng = lcg(seed);
    // Central (un-jittered) direction to the light + distance, for
    // the shadow ray. The jitter below only softens the Lambert edge.
    let (to_light_central, max_dist) = match light {
        Light::Point { position, .. } => {
            let d = sub(*position, point);
            let dist = len(d).max(0.001);
            ([d[0] / dist, d[1] / dist, d[2] / dist], dist)
        }
        Light::Directional { direction, .. } => {
            let l = len(*direction).max(0.001);
            (
                [-direction[0] / l, -direction[1] / l, -direction[2] / l],
                f32::INFINITY,
            )
        }
        Light::Spot { position, .. } => {
            let d = sub(*position, point);
            let dist = len(d).max(0.001);
            ([d[0] / dist, d[1] / dist, d[2] / dist], dist)
        }
    };
    if let Some((scene, self_index)) = occluders {
        if occluded(scene, self_index, point, to_light_central, max_dist) {
            return [0.0; 3];
        }
    }
    let (sample_axis, tangent, bitangent) = tangent_frame(to_light_central);
    let phase = rng.next().unwrap_or(0.5) * std::f32::consts::TAU;
    for sample_index in 0..samples {
        // Golden-angle jitter around the light direction: a small cone
        // in its local tangent frame, so the sample pattern follows the
        // light orientation instead of favoring fixed world axes.
        let (_to_light, atten, cone) = match light {
            Light::Point { position, .. } => {
                let d = sub(*position, point);
                let dist = len(d).max(0.001);
                (
                    [d[0] / dist, d[1] / dist, d[2] / dist],
                    1.0 / (1.0 + dist * dist),
                    1.0,
                )
            }
            Light::Directional { direction, .. } => {
                let l = len(*direction).max(0.001);
                (
                    [-direction[0] / l, -direction[1] / l, -direction[2] / l],
                    1.0,
                    1.0,
                )
            }
            Light::Spot {
                position,
                direction,
                cone_cos,
                ..
            } => {
                let d = sub(*position, point);
                let dist = len(d).max(0.001);
                let to_l = [d[0] / dist, d[1] / dist, d[2] / dist];
                let dl = len(*direction).max(0.001);
                let dir_n = [direction[0] / dl, direction[1] / dl, direction[2] / dl];
                // Cone test on the direction FROM the light TO the point.
                let cos_a = -dot(to_l, dir_n);
                let cone = if cos_a >= *cone_cos {
                    if *cone_cos == 1.0 {
                        1.0
                    } else {
                        (cos_a - cone_cos) / (1.0 - cone_cos + 1e-6)
                    }
                } else {
                    0.0
                };
                (to_l, 1.0 / (1.0 + dist * dist), cone)
            }
        };
        let l_dir = golden_angle_sample(
            sample_axis,
            tangent,
            bitangent,
            sample_index,
            samples,
            phase,
        );
        let ndl = dot(normal, l_dir).max(0.0);
        let (color, intensity) = match light {
            Light::Point {
                color, intensity, ..
            }
            | Light::Directional {
                color, intensity, ..
            }
            | Light::Spot {
                color, intensity, ..
            } => (*color, *intensity),
        };
        for c in 0..3 {
            acc[c] += albedo[c] * color[c] * intensity * ndl * atten * cone;
        }
    }
    let inv = 1.0 / samples as f32;
    [acc[0] * inv, acc[1] * inv, acc[2] * inv]
}

/// Headless baker. Pure function of (scene, params): no GPU, no files,
/// deterministic — the same input always produces identical bytes.
pub fn bake(scene: &StaticScene, params: &BakeParams) -> Result<LightmapAtlas, LightmapError> {
    params.validate()?;
    validate_scene(scene)?;
    let res = params.resolution;
    // Scene-wide mean direct irradiance, for the bounce approximation:
    // average the direct term at every mesh centre first.
    let mut mean_direct = [0.0f32; 3];
    let mut count = 0usize;
    for (mi, mesh) in scene.meshes.iter().enumerate() {
        let top = [
            mesh.center[0],
            mesh.center[1] + mesh.size[1] / 2.0,
            mesh.center[2],
        ];
        for (i, light) in scene.lights.iter().enumerate() {
            let d = direct_light(
                light,
                top,
                Face::Top.normal(),
                mesh.albedo,
                params.samples,
                (i as u64) * 7919 + 13,
                Some((scene, mi)),
            );
            for c in 0..3 {
                mean_direct[c] += d[c];
            }
            count += 1;
        }
    }
    if count > 0 {
        let inv = 1.0 / count as f32;
        for c in 0..3 {
            mean_direct[c] *= inv;
        }
    }
    // Bounce rounds: each adds albedo * mean_direct * 0.5^round, so the
    // series converges (total bounce <= albedo * mean_direct).
    let mut bounce = [0.0f32; 3];
    let mut weight = 0.5f32;
    for _ in 0..params.bounces {
        for c in 0..3 {
            bounce[c] += mean_direct[c] * weight;
        }
        weight *= 0.5;
    }

    // One texture per mesh *face* (six per mesh), in Face::all() order.
    let mut textures = Vec::with_capacity(scene.meshes.len() * 6);
    for (mi, mesh) in scene.meshes.iter().enumerate() {
        for (fi, face) in Face::all().iter().enumerate() {
            let normal = face.normal();
            let mut texels = Vec::with_capacity((res * res * 4) as usize);
            for y in 0..res {
                for x in 0..res {
                    let u = (x as f32 + 0.5) / res as f32;
                    let v = (y as f32 + 0.5) / res as f32;
                    let point = face.point(mesh, u, v);
                    let mut rgb = [params.ambient; 3];
                    for c in 0..3 {
                        rgb[c] += mesh.albedo[c] * bounce[c];
                    }
                    for (li, light) in scene.lights.iter().enumerate() {
                        let seed = (mi as u64) * 1_000_003
                            + (fi as u64) * 100_003
                            + (y as u64) * 10_007
                            + (x as u64) * 101
                            + (li as u64) * 7919;
                        let d = direct_light(
                            light,
                            point,
                            normal,
                            mesh.albedo,
                            params.samples,
                            seed,
                            Some((scene, mi)),
                        );
                        for c in 0..3 {
                            rgb[c] += d[c];
                        }
                    }
                    for c in 0..3 {
                        texels.push(linear_to_srgb_byte(rgb[c]));
                    }
                    texels.push(255); // alpha: fully opaque
                }
            }
            textures.push(LightmapTexture {
                mesh_name: mesh.name.clone(),
                face: *face,
                width: res,
                height: res,
                texels,
                uv_rect: [0.0, 0.0, 1.0, 1.0],
            });
        }
    }
    Ok(LightmapAtlas {
        textures,
        params: params.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one_light_one_plane() -> (StaticScene, BakeParams) {
        let scene = StaticScene {
            meshes: vec![StaticMesh {
                name: "floor".into(),
                center: [0.0, 0.0, 0.0],
                size: [10.0, 0.1, 10.0],
                albedo: [0.8, 0.8, 0.8],
            }],
            lights: vec![Light::Point {
                position: [0.0, 5.0, 0.0],
                color: [1.0, 1.0, 1.0],
                intensity: 4.0,
            }],
        };
        (scene, BakeParams::default())
    }

    fn brightness(tex: &LightmapTexture, x: u32, y: u32) -> f32 {
        let rgb = tex.texel_linear(x, y);
        rgb[0] + rgb[1] + rgb[2]
    }

    #[test]
    fn brighter_texels_near_the_light() {
        let (scene, params) = one_light_one_plane();
        let atlas = bake(&scene, &params).unwrap();
        assert_eq!(atlas.textures.len(), 6, "one mesh bakes six faces");
        assert_eq!(
            atlas
                .textures
                .iter()
                .map(|t| t.face)
                .collect::<Vec<_>>(),
            Face::all(),
            "faces bake in Face::all() order"
        );
        let tex = &atlas.textures[0];
        let res = params.resolution;
        let centre = brightness(tex, res / 2, res / 2);
        let corner = brightness(tex, 0, 0);
        assert!(
            centre > corner * 1.5,
            "centre {centre} should be clearly brighter than corner {corner}"
        );
        // And the falloff is monotonic-ish along the row through the centre.
        let mid_edge = brightness(tex, res / 2, 0);
        assert!(centre > mid_edge && mid_edge > corner);
    }

    #[test]
    fn baking_is_deterministic() {
        let (scene, params) = one_light_one_plane();
        let a = bake(&scene, &params).unwrap();
        let b = bake(&scene, &params).unwrap();
        assert_eq!(a, b, "same input must bake to identical bytes");
    }

    #[test]
    fn directional_sampling_varies_around_the_light_axis() {
        let light = Light::Directional {
            direction: [-1.0, 0.0, 0.0],
            color: [1.0; 3],
            intensity: 1.0,
        };

        let irradiance = direct_light(&light, [0.0; 3], [0.0, 1.0, 0.0], [1.0; 3], 32, 17, None);

        assert!(
            irradiance[0] > 0.0,
            "an X-axis light's sample cone must include Y-tangent directions"
        );
    }

    #[test]
    fn serde_round_trip() {
        let (scene, params) = one_light_one_plane();
        let atlas = bake(&scene, &params).unwrap();
        let json = atlas.to_json().unwrap();
        let back = LightmapAtlas::from_json(&json).unwrap();
        assert_eq!(atlas, back);
        // Scene + params round-trip too.
        let scene_json = serde_json::to_string(&scene).unwrap();
        let scene_back: StaticScene = serde_json::from_str(&scene_json).unwrap();
        assert_eq!(scene, scene_back);
    }

    #[test]
    fn resolution_param_is_respected() {
        let (scene, mut params) = one_light_one_plane();
        params.resolution = 8;
        let atlas = bake(&scene, &params).unwrap();
        assert_eq!(atlas.textures[0].width, 8);
        assert_eq!(atlas.textures[0].height, 8);
        assert_eq!(atlas.textures[0].texels.len(), 8 * 8 * 4);
    }

    #[test]
    fn bounces_never_darken_and_params_validate() {
        let (scene, mut params) = one_light_one_plane();
        params.bounces = 0;
        let no_bounce = bake(&scene, &params).unwrap();
        params.bounces = 2;
        let bounced = bake(&scene, &params).unwrap();
        let res = params.resolution;
        let b0 = brightness(&no_bounce.textures[0], res / 2, res / 2);
        let b2 = brightness(&bounced.textures[0], res / 2, res / 2);
        assert!(b2 >= b0, "bounces add light, never remove it: {b2} vs {b0}");

        let mut bad = BakeParams::default();
        bad.resolution = 0;
        assert!(bake(&scene, &bad).is_err());
        bad = BakeParams::default();
        bad.bounces = 4;
        assert!(bake(&scene, &bad).is_err());
        bad = BakeParams::default();
        bad.samples = 0;
        assert!(bake(&scene, &bad).is_err());
    }

    #[test]
    fn empty_scene_bakes_ambient_only_and_directional_light_works() {
        let scene = StaticScene {
            meshes: vec![StaticMesh {
                name: "floor".into(),
                center: [0.0, 0.0, 0.0],
                size: [4.0, 0.1, 4.0],
                albedo: [1.0, 1.0, 1.0],
            }],
            lights: vec![],
        };
        let atlas = bake(&scene, &BakeParams::default()).unwrap();
        let tex = &atlas.textures[0];
        // Ambient only: every texel equal, and dim.
        assert_eq!(tex.texels[0], tex.texels[4]);
        assert!(brightness(tex, 0, 0) < 0.2);

        let sun_scene = StaticScene {
            meshes: scene.meshes.clone(),
            lights: vec![Light::Directional {
                direction: [0.0, -1.0, 0.0],
                color: [1.0, 1.0, 1.0],
                intensity: 1.0,
            }],
        };
        let sun = bake(&sun_scene, &BakeParams::default()).unwrap();
        // Directional light has no falloff: centre == corner.
        let t = &sun.textures[0];
        let res = t.width;
        assert!((brightness(t, res / 2, res / 2) - brightness(t, 0, 0)).abs() < 0.05);
        assert!(brightness(t, 0, 0) > brightness(tex, 0, 0));
    }

    #[test]
    fn bake_rejects_non_finite_directional_intensity() {
        let (mut scene, params) = one_light_one_plane();
        scene.lights = vec![Light::Directional {
            direction: [0.0, -1.0, 0.0],
            color: [1.0, 1.0, 1.0],
            intensity: f32::NAN,
        }];
        assert!(bake(&scene, &params).is_err());
    }

    #[test]
    fn bake_rejects_negative_light_intensity() {
        let (mut scene, params) = one_light_one_plane();
        scene.lights = vec![Light::Directional {
            direction: [0.0, -1.0, 0.0],
            color: [1.0, 1.0, 1.0],
            intensity: -1.0,
        }];
        assert!(matches!(
            bake(&scene, &params),
            Err(LightmapError::InvalidParams(_))
        ));
    }

    #[test]
    fn bake_rejects_zero_directional_and_spot_vectors() {
        let zero_direction_lights = [
            Light::Directional {
                direction: [0.0, 0.0, 0.0],
                color: [1.0, 1.0, 1.0],
                intensity: 1.0,
            },
            Light::Spot {
                position: [0.0, 5.0, 0.0],
                direction: [0.0, 0.0, 0.0],
                color: [1.0, 1.0, 1.0],
                intensity: 1.0,
                cone_cos: 0.9,
            },
        ];

        for light in zero_direction_lights {
            let (mut scene, params) = one_light_one_plane();
            scene.lights = vec![light];
            assert!(matches!(
                bake(&scene, &params),
                Err(LightmapError::InvalidParams(_))
            ));
        }
    }

    #[test]
    fn bake_rejects_non_finite_mesh_coordinate() {
        let (mut scene, params) = one_light_one_plane();
        scene.meshes[0].center[0] = f32::INFINITY;
        assert!(bake(&scene, &params).is_err());
    }

    #[test]
    fn bake_rejects_non_positive_mesh_dimensions() {
        for size in [[0.0, 0.1, 1.0], [-2.0, 0.0, 1.0], [1.0, -0.1, 1.0]] {
            let (mut scene, params) = one_light_one_plane();
            scene.meshes[0].size = size;
            assert!(
                matches!(bake(&scene, &params), Err(LightmapError::InvalidParams(_))),
                "mesh dimensions {size:?} must be rejected"
            );
        }
    }

    #[test]
    fn bake_rejects_mesh_albedo_outside_linear_rgb_range() {
        for albedo_component in [-0.01, 1.01] {
            let (mut scene, params) = one_light_one_plane();
            scene.meshes[0].albedo[0] = albedo_component;

            assert!(
                bake(&scene, &params).is_err(),
                "out-of-range albedo component {albedo_component} must be rejected"
            );
        }
    }

    #[test]
    fn spot_cone_cosine_accepts_physical_range_endpoints() {
        for cone_cos in [-1.0, 1.0] {
            let (mut scene, params) = one_light_one_plane();
            scene.lights = vec![Light::Spot {
                position: [0.0, 5.0, 0.0],
                direction: [0.0, -1.0, 0.0],
                color: [1.0, 1.0, 1.0],
                intensity: 1.0,
                cone_cos,
            }];

            assert!(
                bake(&scene, &params).is_ok(),
                "cone cosine {cone_cos} should be accepted"
            );
        }
    }

    #[test]
    fn zero_width_spot_cone_keeps_peak_irradiance_on_axis() {
        let spot = Light::Spot {
            position: [0.0, 5.0, 0.0],
            direction: [0.0, -1.0, 0.0],
            color: [1.0, 1.0, 1.0],
            intensity: 1.0,
            cone_cos: 1.0,
        };
        let irradiance = direct_light(&spot, [0.0; 3], [0.0, 1.0, 0.0], [1.0; 3], 8, 13, None);
        assert!(
            irradiance.iter().all(|value| *value > 0.0),
            "an exactly aligned zero-width spot must retain peak light"
        );
    }

    #[test]
    fn spot_cone_cosine_rejects_values_outside_physical_range() {
        for cone_cos in [-1.000_001, 1.000_001] {
            let (mut scene, params) = one_light_one_plane();
            scene.lights = vec![Light::Spot {
                position: [0.0, 5.0, 0.0],
                direction: [0.0, -1.0, 0.0],
                color: [1.0, 1.0, 1.0],
                intensity: 1.0,
                cone_cos,
            }];

            assert!(
                matches!(bake(&scene, &params), Err(LightmapError::InvalidParams(_))),
                "out-of-range cone cosine {cone_cos} must be rejected as invalid params"
            );
        }
    }

    fn face_texture<'a>(
        atlas: &'a LightmapAtlas,
        mesh: &str,
        face: Face,
    ) -> &'a LightmapTexture {
        atlas
            .textures
            .iter()
            .find(|t| t.mesh_name == mesh && t.face == face)
            .expect("face texture must exist")
    }

    #[test]
    fn occluded_texel_is_darker_and_side_occluder_does_not_shadow() {
        // Floor + point light overhead; bounces off so only direct +
        // ambient remain and the shadow is unambiguous.
        let mut scene = StaticScene {
            meshes: vec![StaticMesh {
                name: "floor".into(),
                center: [0.0, 0.0, 0.0],
                size: [10.0, 0.1, 10.0],
                albedo: [0.8, 0.8, 0.8],
            }],
            lights: vec![Light::Point {
                position: [0.0, 5.0, 0.0],
                color: [1.0, 1.0, 1.0],
                intensity: 4.0,
            }],
        };
        let params = BakeParams {
            bounces: 0,
            ..BakeParams::default()
        };
        let bare = bake(&scene, &params).unwrap();
        let bare_centre = brightness(face_texture(&bare, "floor", Face::Top), 8, 8);
        assert!(bare_centre > 0.2, "bare centre must be lit: {bare_centre}");

        // Lid box between the light and the floor: the whole floor is
        // in its point-light shadow (projection covers +/-6 m).
        scene.meshes.push(StaticMesh {
            name: "lid".into(),
            center: [0.0, 2.5, 0.0],
            size: [6.0, 0.5, 6.0],
            albedo: [0.8, 0.8, 0.8],
        });
        let shadowed = bake(&scene, &params).unwrap();
        let dark_centre = brightness(face_texture(&shadowed, "floor", Face::Top), 8, 8);
        assert!(
            dark_centre < bare_centre * 0.3,
            "occluded centre {dark_centre} should be much darker than bare {bare_centre}"
        );
        // The lid's own top face is lit, not shadowed by the floor.
        let lid_top = brightness(face_texture(&shadowed, "lid", Face::Top), 8, 8);
        assert!(
            lid_top > dark_centre * 3.0,
            "lid top {lid_top} must be lit while the floor under it is dark ({dark_centre})"
        );

        // Control: slide the lid to the side, out of the light path —
        // the floor centre recovers its bare brightness exactly.
        scene.meshes[1].center = [8.0, 2.5, 0.0];
        let side = bake(&scene, &params).unwrap();
        let side_centre = brightness(face_texture(&side, "floor", Face::Top), 8, 8);
        assert!(
            (side_centre - bare_centre).abs() < 1e-4,
            "side occluder must not shadow: {side_centre} vs bare {bare_centre}"
        );
    }

    #[test]
    fn directional_light_is_blocked_by_an_occluder() {
        let mut scene = StaticScene {
            meshes: vec![StaticMesh {
                name: "floor".into(),
                center: [0.0, 0.0, 0.0],
                size: [10.0, 0.1, 10.0],
                albedo: [0.8, 0.8, 0.8],
            }],
            lights: vec![Light::Directional {
                direction: [0.0, -1.0, 0.0],
                color: [1.0, 1.0, 1.0],
                intensity: 1.0,
            }],
        };
        let params = BakeParams {
            bounces: 0,
            ..BakeParams::default()
        };
        let bare = bake(&scene, &params).unwrap();
        let bare_centre = brightness(face_texture(&bare, "floor", Face::Top), 8, 8);
        // Roof directly above the floor blocks the sun (infinite ray).
        scene.meshes.push(StaticMesh {
            name: "roof".into(),
            center: [0.0, 3.0, 0.0],
            size: [10.0, 0.5, 10.0],
            albedo: [0.8, 0.8, 0.8],
        });
        let shadowed = bake(&scene, &params).unwrap();
        let dark_centre = brightness(face_texture(&shadowed, "floor", Face::Top), 8, 8);
        assert!(
            dark_centre < bare_centre * 0.3,
            "sun-blocked centre {dark_centre} should be much darker than bare {bare_centre}"
        );
    }

    #[test]
    fn all_six_faces_bake_and_face_normals_drive_lighting() {
        let scene = StaticScene {
            meshes: vec![StaticMesh {
                name: "cube".into(),
                center: [0.0, 0.0, 0.0],
                size: [2.0, 2.0, 2.0],
                albedo: [0.8, 0.8, 0.8],
            }],
            // Light travels upward (+Y): it strikes the bottom face
            // head-on, grazes the sides, never reaches the top.
            lights: vec![Light::Directional {
                direction: [0.0, 1.0, 0.0],
                color: [1.0, 1.0, 1.0],
                intensity: 1.0,
            }],
        };
        let params = BakeParams {
            bounces: 0,
            ..BakeParams::default()
        };
        let atlas = bake(&scene, &params).unwrap();
        assert_eq!(atlas.textures.len(), 6, "one mesh bakes six faces");
        assert_eq!(
            atlas
                .textures
                .iter()
                .map(|t| t.face)
                .collect::<Vec<_>>(),
            Face::all()
        );
        let bottom = brightness(face_texture(&atlas, "cube", Face::Bottom), 8, 8);
        let top = brightness(face_texture(&atlas, "cube", Face::Top), 8, 8);
        let front = brightness(face_texture(&atlas, "cube", Face::Front), 8, 8);
        let right = brightness(face_texture(&atlas, "cube", Face::Right), 8, 8);
        assert!(
            bottom > top * 3.0,
            "bottom {bottom} must be lit, top {top} ambient-only"
        );
        assert!(
            (front - top).abs() < 0.05,
            "side faces get no light from below: front {front} vs top {top}"
        );
        assert!(
            (right - top).abs() < 0.05,
            "side faces get no light from below: right {right} vs top {top}"
        );

        // Reverse: a light from above lights the top, not the bottom.
        let mut scene2 = scene.clone();
        scene2.lights = vec![Light::Directional {
            direction: [0.0, -1.0, 0.0],
            color: [1.0, 1.0, 1.0],
            intensity: 1.0,
        }];
        let atlas2 = bake(&scene2, &params).unwrap();
        let top2 = brightness(face_texture(&atlas2, "cube", Face::Top), 8, 8);
        let bottom2 = brightness(face_texture(&atlas2, "cube", Face::Bottom), 8, 8);
        assert!(
            top2 > bottom2 * 3.0,
            "top {top2} must be lit, bottom {bottom2} ambient-only"
        );
    }
}
