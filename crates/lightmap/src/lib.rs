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
//!   covers the **top face** of that box (the face a ceiling light or the
//!   sun sees most); a texel is a point on that face, with normal +Y.
//! * Direct light: for every light, Lambert diffuse
//!   `albedo * color * intensity * max(0, dot(N, L)) / (1 + d²)`
//!   (point/spot; directional lights use no distance falloff). Spot
//!   lights add a cone falloff. No shadow rays — occluders are ignored,
//!   so a mesh under another mesh is lit as if nothing were above it.
//!   (That is the documented gap: real occlusion needs the renderer
//!   worker's shadow-map pass, or a future visibility term here.)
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
//! The result is a [`LightmapAtlas`]: one RGBA8 texture per mesh plus a
//! UV rect per mesh telling the renderer where that mesh's lightmap
//! lives in its own texture (the renderer worker's job is to sample it
//! in the shader — see the seam in README.md).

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
        /// Direction the light travels (pointing down from the sun).
        direction: [f32; 3],
        color: [f32; 3],
        intensity: f32,
    },
    Spot {
        position: [f32; 3],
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

/// One baked texture: raw RGBA8 bytes, row-major, plus the UV rect the
/// mesh's top face maps into (here always the full texture).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LightmapTexture {
    pub mesh_name: String,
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

/// The whole bake result: one texture per mesh, in scene order.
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

/// Direct irradiance at `point` (normal +Y) from one light, averaged
/// over `samples` jittered directions. Returns linear RGB.
fn direct_light(
    light: &Light,
    point: [f32; 3],
    albedo: [f32; 3],
    samples: u32,
    seed: u64,
) -> [f32; 3] {
    let normal = [0.0f32, 1.0, 0.0];
    let mut acc = [0.0f32; 3];
    let mut rng = lcg(seed);
    for _ in 0..samples {
        // Golden-angle jitter around the light direction: a small cone
        // of directions, so a point light's hard edge softens slightly
        // and the result is stable under the sample count.
        let j1 = rng.next().unwrap_or(0.5) - 0.5;
        let j2 = rng.next().unwrap_or(0.5) - 0.5;
        let jitter = [j1 * 0.05, 0.0, j2 * 0.05];
        let (to_light, atten, cone) = match light {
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
                    (cos_a - cone_cos) / (1.0 - cone_cos + 1e-6)
                } else {
                    0.0
                };
                (to_l, 1.0 / (1.0 + dist * dist), cone)
            }
        };
        let l_dir = [
            (to_light[0] + jitter[0]).clamp(-1.0, 1.0),
            (to_light[1] + jitter[1]).clamp(-1.0, 1.0),
            (to_light[2] + jitter[2]).clamp(-1.0, 1.0),
        ];
        let l_len = len(l_dir).max(0.001);
        let l_dir = [l_dir[0] / l_len, l_dir[1] / l_len, l_dir[2] / l_len];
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
    for mesh in &scene.meshes {
        let top = [
            mesh.center[0],
            mesh.center[1] + mesh.size[1] / 2.0,
            mesh.center[2],
        ];
        for (i, light) in scene.lights.iter().enumerate() {
            let d = direct_light(
                light,
                top,
                mesh.albedo,
                params.samples,
                (i as u64) * 7919 + 13,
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

    let mut textures = Vec::with_capacity(scene.meshes.len());
    for (mi, mesh) in scene.meshes.iter().enumerate() {
        let mut texels = Vec::with_capacity((res * res * 4) as usize);
        let top_y = mesh.center[1] + mesh.size[1] / 2.0;
        for y in 0..res {
            for x in 0..res {
                let u = (x as f32 + 0.5) / res as f32;
                let v = (y as f32 + 0.5) / res as f32;
                let point = [
                    mesh.center[0] + (u - 0.5) * mesh.size[0],
                    top_y,
                    mesh.center[2] + (v - 0.5) * mesh.size[2],
                ];
                let mut rgb = [params.ambient; 3];
                for c in 0..3 {
                    rgb[c] += mesh.albedo[c] * bounce[c];
                }
                for (li, light) in scene.lights.iter().enumerate() {
                    let seed = (mi as u64) * 1_000_003
                        + (y as u64) * 10_007
                        + (x as u64) * 101
                        + (li as u64) * 7919;
                    let d = direct_light(light, point, mesh.albedo, params.samples, seed);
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
            width: res,
            height: res,
            texels,
            uv_rect: [0.0, 0.0, 1.0, 1.0],
        });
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
        assert_eq!(atlas.textures.len(), 1);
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
}
