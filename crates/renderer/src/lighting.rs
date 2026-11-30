//! Automatic lighting for the STANBEYOND Spark renderer.
//!
//! The engine owns lighting like it owns physics: the user places a
//! light object and picks a type + intensity from dropdowns, and the
//! engine handles falloff and PBR response. Dispatch is
//! **light type × material kind** through the same
//! [`engine_core::DispatchRegistry`] as physics collisions — see
//! [`engine_core::lighting_dispatch_key`].
//!
//! ## Tiers (automatic, tiered lighting)
//!
//! Lighting is tiered (see [`engine_core::LightingTier`]):
//! (1) raster PBR with shadow maps, (2) ray-traced shadows +
//! reflections, (3) ray-traced global illumination, (4) full path
//! tracing. The quality mode (`Scene.lighting_quality`) has separate
//! hardware and active-render resolutions: [`hardware_tier`] reports
//! the adapter ceiling, while [`effective_tier`] only reports paths the
//! renderer actually draws. Forced modes fall back to raster when the
//! hardware or implementation cannot do ray tracing.
//!
//! ## What is real in v0.1
//! * Dispatch: every (light, material) pair resolves to a shading
//!   path (15 pairs: 5 light types × 3 material kinds), and every
//!   (light, material, tier) triple resolves too (60 triples) —
//!   proven by the tests in this module.
//! * Falloff: point/spot lights attenuate with distance and range
//!   (see the WGSL shader); spot lights respect their cone angle.
//! * PBR response: simplified PBR — Lambert diffuse + Blinn-Phong
//!   specular modulated by the material's metallic/roughness. This
//!   is NOT full Cook-Torrance; that is a later phase.
//! * Ambient / hemisphere lights contribute directionless terms.
//! * Unlit materials ignore lights; emissive materials glow from
//!   their own emissive strength.
//! * If a scene has no lights, the renderer adds one default
//!   directional light so the scene is not black (documented
//!   fallback, not a scene light).
//! * Tier 1 shadows: a directional light with `shadows` on gets a
//!   real 1024×1024 shadow map (see [`shadow_caster`] /
//!   [`light_space_matrix`]): the renderer renders scene depth from
//!   the light and the fragment shader compares against it. Point /
//!   spot shadow maps are NOT in v0.1 (their `shadows` flag is
//!   accepted and uploaded but has no effect — see below).
//!
//! ## What is placeholder in v0.1
//! * Tiers (2)–(4): scaffolded only. [`ray_tracing_supported`]
//!   reports what the wgpu adapter exposes (some software adapters
//!   expose the experimental feature too), while [`effective_tier`]
//!   stays at tier 1 because no ray-tracing pipeline exists yet. The
//!   dispatch registry covers all triples, but no tier claims to
//!   ray-trace in v0.1.
//! * Point/spot shadows: flag accepted, no shadow map computed.
//! * No light gizmos: Light objects are not drawn (they are not
//!   visible geometry).

use bytemuck::{Pod, Zeroable};
use engine_core::{
    lighting_dispatch_key, lighting_dispatch_key_for_tier, tier_for_quality, DispatchRegistry,
    GameObject, Light, LightType, LightingTier, MaterialKind, QualityMode, Scene,
};

use crate::math::Mat4;

/// Maximum lights uploaded to the GPU per frame. Extra scene lights
/// are ignored (documented cap, not silent magic — see
/// [`collect_lights`]).
pub const MAX_LIGHTS: usize = 8;

/// Shadow map resolution (square) for the tier-1 directional shadow
/// pass. 1024×1024 Depth32Float.
pub const SHADOW_MAP_SIZE: u32 = 1024;

/// Whether this renderer has real ray-tracing lighting pipelines.
/// Keep false until a path is created and exercised by the frame renderer.
pub const RAY_TRACING_LIGHTING_IMPLEMENTED: bool = false;

/// All lighting tiers, for table-driven tests and registration.
pub const ALL_TIERS: &[LightingTier] = &[
    LightingTier::RasterPbr,
    LightingTier::RayTracedShadowsReflections,
    LightingTier::RayTracedGlobalIllumination,
    LightingTier::FullPathTracing,
];

/// True when the wgpu adapter exposes the experimental RT-pipelines
/// feature. This is a hardware/backend report, not proof that an RT
/// rendering path is implemented or active.
pub fn ray_tracing_supported(features: wgpu::Features) -> bool {
    features.contains(wgpu::Features::EXPERIMENTAL_RAY_TRACING_PIPELINES)
}

/// Resolve the highest lighting tier this adapter could support from
/// its exposed features, without claiming the renderer implements it.
pub fn hardware_tier(mode: QualityMode, features: wgpu::Features) -> LightingTier {
    tier_for_quality(mode, ray_tracing_supported(features))
}

/// Resolve the lighting tier that this renderer will actually render.
/// Hardware feature detection is not enough: tiers 2–4 remain on raster
/// until real ray-tracing pipelines are implemented and used by a frame.
pub fn effective_tier(mode: QualityMode, features: wgpu::Features) -> LightingTier {
    let ray_tracing_available = RAY_TRACING_LIGHTING_IMPLEMENTED && ray_tracing_supported(features);
    tier_for_quality(mode, ray_tracing_available)
}

/// The shading path a (light, material, tier) triple resolves to.
/// Tier 1 is the real raster path; tiers 2–4 resolve to the same
/// raster path in v0.1 (scaffolded — see module docs), so the
/// dispatch always has an answer and the renderer never has to
/// special-case a tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TieredShadingPath {
    pub tier: LightingTier,
    pub path: ShadingPath,
}

/// Build the tiered lighting dispatch registry: one
/// [`TieredShadingPath`] per (light type, material kind, tier)
/// triple — 5 × 3 × 4 = 60 entries.
///
/// `DispatchRegistry` is two-keyed, so the triple's (material,
/// tier) pair is folded into the second key as
/// `"{material}|{tier}"` (both from
/// [`engine_core::lighting_dispatch_key_for_tier`]).
pub fn tiered_shading_registry() -> DispatchRegistry<TieredShadingPath> {
    let mut reg = DispatchRegistry::new();
    let base = shading_registry();
    for tier in ALL_TIERS {
        for light in ALL_LIGHT_TYPES {
            for material in ALL_MATERIAL_KINDS {
                let (l, m, t) = lighting_dispatch_key_for_tier(*light, *material, *tier);
                let path = resolve_shading(&base, *light, *material)
                    .expect("base registry resolves every (light, material) pair");
                reg.register(
                    &l,
                    &format!("{m}|{t}"),
                    TieredShadingPath { tier: *tier, path },
                );
            }
        }
    }
    reg
}

/// Resolve the shading path for one (light, material, tier) triple
/// through the tiered registry.
pub fn resolve_tiered_shading(
    registry: &DispatchRegistry<TieredShadingPath>,
    light: LightType,
    material: MaterialKind,
    tier: LightingTier,
) -> Option<TieredShadingPath> {
    let (l, m, t) = lighting_dispatch_key_for_tier(light, material, tier);
    registry.dispatch(&l, &format!("{m}|{t}")).copied()
}

/// Which shading path a (light, material) pair resolves to.
/// This is the dispatch result: the shader implements one branch per
/// path, selected by light kind + material kind per fragment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShadingPath {
    PbrDirectional,
    PbrPoint,
    PbrSpot,
    PbrAmbient,
    PbrHemisphere,
    Unlit,
    Emissive,
}

/// All light types, for table-driven tests and registration.
pub const ALL_LIGHT_TYPES: &[LightType] = &[
    LightType::Directional,
    LightType::Point,
    LightType::Spot,
    LightType::Ambient,
    LightType::Hemisphere,
];

/// All material kinds, for table-driven tests and registration.
pub const ALL_MATERIAL_KINDS: &[MaterialKind] = &[
    MaterialKind::Pbr,
    MaterialKind::Unlit,
    MaterialKind::Emissive,
];

/// Build the lighting dispatch registry: one [`ShadingPath`] per
/// (light type, material kind) pair. PBR gets one path per light
/// type; Unlit/Emissive get one path each regardless of light type
/// (their shading ignores the light).
pub fn shading_registry() -> DispatchRegistry<ShadingPath> {
    let mut reg = DispatchRegistry::new();
    for light in ALL_LIGHT_TYPES {
        let (l, _) = lighting_dispatch_key(*light, MaterialKind::Pbr);
        let path = match light {
            LightType::Directional => ShadingPath::PbrDirectional,
            LightType::Point => ShadingPath::PbrPoint,
            LightType::Spot => ShadingPath::PbrSpot,
            LightType::Ambient => ShadingPath::PbrAmbient,
            LightType::Hemisphere => ShadingPath::PbrHemisphere,
        };
        reg.register(&l, "Pbr", path);
        reg.register(&l, "Unlit", ShadingPath::Unlit);
        reg.register(&l, "Emissive", ShadingPath::Emissive);
    }
    reg
}

/// Resolve the shading path for one (light, material) pair through
/// the registry. Returns `None` only if the pair was never
/// registered (never happens for the registry from
/// [`shading_registry`]).
pub fn resolve_shading(
    registry: &DispatchRegistry<ShadingPath>,
    light: LightType,
    material: MaterialKind,
) -> Option<ShadingPath> {
    let (a, b) = lighting_dispatch_key(light, material);
    registry.dispatch(&a, &b).copied()
}

/// Material-kind code uploaded per instance (shader branch selector):
/// 0 = PBR, 1 = Unlit, 2 = Emissive.
pub fn material_code(kind: MaterialKind) -> f32 {
    match kind {
        MaterialKind::Pbr => 0.0,
        MaterialKind::Unlit => 1.0,
        MaterialKind::Emissive => 2.0,
    }
}

/// Light-kind code uploaded per light: 0 = directional, 1 = point,
/// 2 = spot, 3 = ambient, 4 = hemisphere.
pub fn light_code(kind: LightType) -> u32 {
    match kind {
        LightType::Directional => 0,
        LightType::Point => 1,
        LightType::Spot => 2,
        LightType::Ambient => 3,
        LightType::Hemisphere => 4,
    }
}

/// One light, in the exact layout the WGSL shader expects.
/// `#[repr(C)]` + explicit padding matches the WGSL struct field
/// alignment (vec3 fields are 16-byte ALIGNED but only 12 bytes
/// long: a `vec3` at offset 48 ends at 60, so the next `f32` packs
/// at 60 — there is NO padding after `direction`. The 4-byte pads
/// after `colour` and `position` exist because the NEXT field is a
/// vec3, which must start on a 16-byte boundary). 80 bytes.
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct LightUniform {
    pub kind: u32,
    pub intensity: f32,
    pub _pad0: [f32; 2],
    pub colour: [f32; 3],
    pub _pad1: f32,
    pub position: [f32; 3],
    pub _pad2: f32,
    pub direction: [f32; 3],
    // NOTE: no pad here — `range` packs at offset 60 (see above).
    pub range: f32,
    pub angle_cos: f32,
    pub shadows: u32,
    pub _pad4: [u32; 2],
}

impl LightUniform {
    /// Default directional light used when a scene has no lights at
    /// all, so the frame is not black. Shines down and slightly
    /// towards the camera at intensity 1.
    pub fn default_directional() -> Self {
        Self {
            kind: light_code(LightType::Directional),
            intensity: 1.0,
            _pad0: [0.0; 2],
            colour: [1.0, 1.0, 1.0],
            _pad1: 0.0,
            position: [0.0, 0.0, 0.0],
            _pad2: 0.0,
            direction: [0.3, -1.0, 0.2],
            range: 0.0,
            angle_cos: 0.0,
            shadows: 0,
            _pad4: [0; 2],
        }
    }

    /// Convert a scene light object to shader data. The light
    /// direction is the object's local -Y axis rotated by its
    /// rotation: a directional/spot light with zero rotation shines
    /// straight down (-Y).
    pub fn from_object(obj: &GameObject, light: &Light) -> Self {
        let dir = Mat4::rotation_euler(obj.rotation.x, obj.rotation.y, obj.rotation.z)
            .rotate_vector([0.0, -1.0, 0.0]);
        let angle_cos = if light.light_type == LightType::Spot {
            (light.angle_deg.to_radians() * 0.5).cos()
        } else {
            0.0
        };
        Self {
            kind: light_code(light.light_type),
            intensity: light.intensity,
            _pad0: [0.0; 2],
            colour: light.colour,
            _pad1: 0.0,
            position: [obj.position.x, obj.position.y, obj.position.z],
            _pad2: 0.0,
            direction: dir,
            range: light.range,
            angle_cos,
            shadows: light.shadows as u32,
            _pad4: [0; 2],
        }
    }
}

/// Collect the scene's lights into shader data.
///
/// * Only visible `Light` objects with a `light` attached count.
/// * Order is scene order; at most [`MAX_LIGHTS`] are kept.
/// * If the scene has no lights, returns one
///   [`LightUniform::default_directional`] so the frame is not black.
pub fn collect_lights(scene: &Scene) -> Vec<LightUniform> {
    let mut lights: Vec<LightUniform> = scene
        .objects
        .iter()
        .filter(|o| o.visible)
        .filter_map(|o| o.light.as_ref().map(|l| LightUniform::from_object(o, l)))
        .take(MAX_LIGHTS)
        .collect();
    if lights.is_empty() {
        lights.push(LightUniform::default_directional());
    }
    lights
}

/// Full uniform block uploaded per frame: view-projection matrix,
/// camera position, light count, and the light array. 720 bytes.
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct LightingUniforms {
    pub view_proj: [f32; 16],
    pub camera_pos: [f32; 3],
    pub light_count: u32,
    pub lights: [LightUniform; MAX_LIGHTS],
}

/// Shadow uniforms uploaded per frame (binding 1): the light-space
/// view-projection matrix for the shadow map + whether the shadow
/// map is active this frame. 80 bytes.
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct ShadowUniforms {
    pub view_proj: [f32; 16],
    pub shadow_active: u32,
    pub _pad: [u32; 3],
}

impl ShadowUniforms {
    pub fn inactive() -> Self {
        Self {
            view_proj: Mat4::identity().0,
            shadow_active: 0,
            _pad: [0; 3],
        }
    }

    pub fn active(view_proj: Mat4) -> Self {
        Self {
            view_proj: view_proj.0,
            shadow_active: 1,
            _pad: [0; 3],
        }
    }
}

/// The tier-1 shadow caster for a scene: the first visible
/// directional light with `shadows` on, in scene order. Returns
/// `None` when there is no such light (then the frame renders
/// unshadowed). v0.1 casts shadows for directional lights only:
/// point/spot shadow maps (cube maps) are a later phase — their
/// `shadows` flag is accepted and uploaded but has no effect.
pub fn shadow_caster(scene: &Scene) -> Option<LightUniform> {
    scene
        .objects
        .iter()
        .filter(|o| o.visible)
        .filter_map(|o| {
            let l = o.light.as_ref()?;
            if l.light_type == LightType::Directional && l.shadows {
                Some(LightUniform::from_object(o, l))
            } else {
                None
            }
        })
        .next()
}

/// Light-space view-projection matrix for a directional shadow
/// caster: an orthographic projection from the light's direction
/// looking at the scene centre.
///
/// v0.1 uses fixed bounds (±12 world units around the origin,
/// near 0.1, far 40) — enough for the v0.1 scenes (objects within a
/// few units of the origin). Scene-bounds fitting is a later phase.
/// The up vector switches to (0, 0, -1) when the light shines
/// near-vertically, so `look_at` never degenerates.
pub fn light_space_matrix(light: &LightUniform) -> Mat4 {
    let dir = normalize3(light.direction);
    let target = [0.0, 0.5, 0.0];
    let dist = 18.0;
    let eye = [
        target[0] - dir[0] * dist,
        target[1] - dir[1] * dist,
        target[2] - dir[2] * dist,
    ];
    let up: [f32; 3] = if dir[1].abs() > 0.9 {
        [0.0, 0.0, -1.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    let view = Mat4::look_at(eye, target, up);
    // Camera-style orthographic (looks down -Z, depth 0..1): the
    // UI orthographic helper maps +Z toward the viewer, which is
    // the wrong sign for a view-space camera.
    let proj = Mat4::orthographic_camera(-12.0, 12.0, 12.0, -12.0, 0.1, 40.0);
    proj.mul(&view)
}

fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1e-8);
    [v[0] / len, v[1] / len, v[2] / len]
}

impl LightingUniforms {
    pub fn new(view_proj: Mat4, camera_pos: [f32; 3], lights: &[LightUniform]) -> Self {
        let mut arr = [LightUniform::zeroed(); MAX_LIGHTS];
        let n = lights.len().min(MAX_LIGHTS);
        arr[..n].copy_from_slice(&lights[..n]);
        Self {
            view_proj: view_proj.0,
            camera_pos,
            light_count: n as u32,
            lights: arr,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_core::{GameObject, Light};

    #[test]
    fn every_light_material_pair_resolves() {
        let reg = shading_registry();
        assert_eq!(reg.len(), 15, "5 light types x 3 material kinds");
        for light in ALL_LIGHT_TYPES {
            for material in ALL_MATERIAL_KINDS {
                let path = resolve_shading(&reg, *light, *material);
                assert!(
                    path.is_some(),
                    "no shading path for ({light:?}, {material:?})"
                );
            }
        }
    }

    #[test]
    fn pbr_paths_differ_per_light_type() {
        let reg = shading_registry();
        let dirs = resolve_shading(&reg, LightType::Directional, MaterialKind::Pbr);
        let point = resolve_shading(&reg, LightType::Point, MaterialKind::Pbr);
        let spot = resolve_shading(&reg, LightType::Spot, MaterialKind::Pbr);
        let amb = resolve_shading(&reg, LightType::Ambient, MaterialKind::Pbr);
        let hemi = resolve_shading(&reg, LightType::Hemisphere, MaterialKind::Pbr);
        assert_eq!(dirs, Some(ShadingPath::PbrDirectional));
        assert_eq!(point, Some(ShadingPath::PbrPoint));
        assert_eq!(spot, Some(ShadingPath::PbrSpot));
        assert_eq!(amb, Some(ShadingPath::PbrAmbient));
        assert_eq!(hemi, Some(ShadingPath::PbrHemisphere));
    }

    #[test]
    fn unlit_and_emissive_ignore_light_type() {
        let reg = shading_registry();
        for light in ALL_LIGHT_TYPES {
            assert_eq!(
                resolve_shading(&reg, *light, MaterialKind::Unlit),
                Some(ShadingPath::Unlit),
                "{light:?} x Unlit"
            );
            assert_eq!(
                resolve_shading(&reg, *light, MaterialKind::Emissive),
                Some(ShadingPath::Emissive),
                "{light:?} x Emissive"
            );
        }
    }

    #[test]
    fn dispatch_is_symmetric_like_physics() {
        // DispatchRegistry tries (a, b) then (b, a); the lighting
        // keys must resolve either way round, as physics pairs do.
        let reg = shading_registry();
        let (a, b) = lighting_dispatch_key(LightType::Point, MaterialKind::Pbr);
        assert_eq!(reg.dispatch(&a, &b), reg.dispatch(&b, &a));
        assert_eq!(reg.dispatch(&a, &b), Some(&ShadingPath::PbrPoint));
    }

    #[test]
    fn collect_lights_only_counts_visible_light_objects() {
        let mut scene = engine_core::example_scene();
        assert_eq!(collect_lights(&scene).len(), 1, "default light when none");
        assert_eq!(
            collect_lights(&scene)[0].kind,
            light_code(LightType::Directional)
        );

        let mut sun = GameObject::light_object("obj-sun", "Sun", Light::directional(1.5));
        sun.position = engine_core::Vec3::new(0.0, 5.0, 0.0);
        scene.objects.push(sun);
        let lamp = GameObject::light_object("obj-lamp", "Lamp", Light::point(2.0, 8.0));
        scene.objects.push(lamp);
        let lights = collect_lights(&scene);
        assert_eq!(lights.len(), 2, "no default light once scene has lights");
        assert_eq!(lights[0].kind, light_code(LightType::Directional));
        assert!((lights[0].intensity - 1.5).abs() < 1e-6);
        assert_eq!(lights[1].kind, light_code(LightType::Point));
        assert!((lights[1].range - 8.0).abs() < 1e-6);

        // Hidden lights do not count.
        scene.objects[2].visible = false;
        assert_eq!(collect_lights(&scene).len(), 1);
    }

    #[test]
    fn collect_lights_caps_at_max() {
        let mut scene = engine_core::example_scene();
        for i in 0..12 {
            scene.objects.push(GameObject::light_object(
                &format!("obj-l{i}"),
                &format!("Light {i}"),
                Light::point(1.0, 5.0),
            ));
        }
        assert_eq!(collect_lights(&scene).len(), MAX_LIGHTS);
    }

    #[test]
    fn spot_direction_comes_from_rotation() {
        let mut spot = GameObject::light_object(
            "obj-spot",
            "Spot",
            Light {
                light_type: LightType::Spot,
                intensity: 1.0,
                colour: [1.0, 1.0, 1.0],
                shadows: false,
                range: 10.0,
                angle_deg: 60.0,
            },
        );
        // Zero rotation: shines straight down (-Y).
        let u = LightUniform::from_object(&spot, spot.light.as_ref().unwrap());
        assert!(
            (u.direction[1] + 1.0).abs() < 1e-6,
            "dir = {:?}",
            u.direction
        );
        assert!((u.angle_cos - (30.0f32.to_radians()).cos()).abs() < 1e-6);
        // Rotate 90 degrees about X: -Y becomes -Z... check it moves.
        spot.rotation.x = std::f32::consts::FRAC_PI_2;
        let u2 = LightUniform::from_object(&spot, spot.light.as_ref().unwrap());
        assert!((u2.direction[1]).abs() < 1e-5, "dir = {:?}", u2.direction);
        assert!(u2.direction[2].abs() > 0.9, "dir = {:?}", u2.direction);
    }

    #[test]
    fn lighting_uniforms_layout_is_720_bytes() {
        assert_eq!(std::mem::size_of::<LightUniform>(), 80);
        assert_eq!(std::mem::size_of::<LightingUniforms>(), 720);
        assert_eq!(std::mem::size_of::<ShadowUniforms>(), 80);
    }

    #[test]
    fn light_uniform_field_offsets_match_wgsl() {
        // Pins the WGSL LightData layout. A vec3 is 12 bytes, so
        // `direction` (offset 48) ends at 60 and `range` packs at
        // 60 — there is no padding after `direction`. Getting this
        // wrong silently shifts range/angle_cos/shadows (this exact
        // bug hid the shadow flag: the shader read _pad4 instead
        // of shadows). WGSL offsets: kind 0, intensity 4, colour
        // 16, position 32, direction 48, range 60, angle_cos 64,
        // shadows 68.
        let u = LightUniform::default_directional();
        let base = &u as *const LightUniform as usize;
        let off = |p: *const u32| p as usize - base;
        assert_eq!(off(&u.kind), 0);
        assert_eq!(off(&u.intensity as *const f32 as *const u32), 4);
        assert_eq!(
            &u.colour as *const [f32; 3] as *const u8 as usize - base,
            16
        );
        assert_eq!(
            &u.position as *const [f32; 3] as *const u8 as usize - base,
            32
        );
        assert_eq!(
            &u.direction as *const [f32; 3] as *const u8 as usize - base,
            48
        );
        assert_eq!(off(&u.range as *const f32 as *const u32), 60);
        assert_eq!(off(&u.angle_cos as *const f32 as *const u32), 64);
        assert_eq!(off(&u.shadows), 68);
    }

    #[test]
    fn every_light_material_tier_triple_resolves() {
        let reg = tiered_shading_registry();
        assert_eq!(reg.len(), 60, "5 lights x 3 materials x 4 tiers");
        for tier in ALL_TIERS {
            for light in ALL_LIGHT_TYPES {
                for material in ALL_MATERIAL_KINDS {
                    let resolved = resolve_tiered_shading(&reg, *light, *material, *tier);
                    assert!(
                        resolved.is_some(),
                        "no tiered shading path for ({light:?}, {material:?}, {tier:?})"
                    );
                    let resolved = resolved.unwrap();
                    assert_eq!(resolved.tier, *tier);
                    // The tiered path agrees with the base registry.
                    let base = resolve_shading(&shading_registry(), *light, *material);
                    assert_eq!(resolved.path, base.unwrap());
                }
            }
        }
    }

    #[test]
    fn effective_tier_stays_raster_until_ray_tracing_paths_exist() {
        // Without adapter RT features, both hardware and effective tiers
        // resolve to raster.
        let no_rt = wgpu::Features::empty();
        assert!(!ray_tracing_supported(no_rt));
        assert_eq!(
            effective_tier(QualityMode::Auto, no_rt),
            LightingTier::RasterPbr
        );
        assert_eq!(
            hardware_tier(QualityMode::Auto, no_rt),
            LightingTier::RasterPbr
        );
        assert_eq!(
            effective_tier(QualityMode::FullPathTracing, no_rt),
            LightingTier::RasterPbr
        );
        assert_eq!(
            effective_tier(QualityMode::Raster, no_rt),
            LightingTier::RasterPbr
        );
        // The RT-pipelines feature changes the hardware ceiling, but
        // does not claim that the frame renderer implements RT yet.
        let rt = wgpu::Features::EXPERIMENTAL_RAY_TRACING_PIPELINES;
        assert!(ray_tracing_supported(rt));
        assert_eq!(
            hardware_tier(QualityMode::Auto, rt),
            LightingTier::RayTracedShadowsReflections
        );
        assert_eq!(
            hardware_tier(QualityMode::FullPathTracing, rt),
            LightingTier::FullPathTracing
        );
        for mode in [
            QualityMode::Auto,
            QualityMode::RayTraced,
            QualityMode::FullPathTracing,
        ] {
            assert_eq!(effective_tier(mode, rt), LightingTier::RasterPbr);
        }
        // Forced Raster stays raster regardless of the hardware ceiling.
        assert_eq!(
            hardware_tier(QualityMode::Raster, rt),
            LightingTier::RasterPbr
        );
        assert_eq!(
            effective_tier(QualityMode::Raster, rt),
            LightingTier::RasterPbr
        );
    }

    #[test]
    fn shadow_caster_picks_the_first_shadowed_directional_light() {
        let mut scene = engine_core::example_scene();
        assert!(shadow_caster(&scene).is_none(), "no shadow light yet");
        // A point light with shadows on does NOT cast (v0.1:
        // directional only).
        let mut lamp = GameObject::light_object(
            "obj-lamp",
            "Lamp",
            Light {
                light_type: LightType::Point,
                intensity: 2.0,
                colour: [1.0, 1.0, 1.0],
                shadows: true,
                range: 8.0,
                angle_deg: 0.0,
            },
        );
        lamp.position = engine_core::Vec3::new(2.0, 2.0, 3.0);
        scene.objects.push(lamp);
        assert!(
            shadow_caster(&scene).is_none(),
            "point lights do not cast in v0.1"
        );
        // A directional light with shadows off does not cast either.
        let mut sun_off = GameObject::light_object(
            "obj-sun-off",
            "SunOff",
            Light {
                light_type: LightType::Directional,
                intensity: 1.0,
                colour: [1.0, 1.0, 1.0],
                shadows: false,
                range: 0.0,
                angle_deg: 0.0,
            },
        );
        sun_off.position = engine_core::Vec3::new(0.0, 5.0, 0.0);
        scene.objects.push(sun_off);
        assert!(shadow_caster(&scene).is_none());
        // Shadows on: this one casts, and it is the first.
        let mut sun = GameObject::light_object(
            "obj-sun",
            "Sun",
            Light {
                light_type: LightType::Directional,
                intensity: 1.5,
                colour: [1.0, 1.0, 1.0],
                shadows: true,
                range: 0.0,
                angle_deg: 0.0,
            },
        );
        sun.position = engine_core::Vec3::new(0.0, 5.0, 0.0);
        scene.objects.push(sun);
        let caster = shadow_caster(&scene).expect("shadowed directional must cast");
        assert_eq!(caster.kind, light_code(LightType::Directional));
        assert!((caster.intensity - 1.5).abs() < 1e-6);
        // Hidden caster does not count.
        let idx = scene
            .objects
            .iter()
            .position(|o| o.id == "obj-sun")
            .unwrap();
        scene.objects[idx].visible = false;
        assert!(shadow_caster(&scene).is_none());
    }

    #[test]
    fn light_space_matrix_keeps_the_scene_centre_in_range() {
        // A straight-down shadow light: the scene centre must map
        // inside the ortho box with depth in [0, 1].
        let light = LightUniform {
            kind: light_code(LightType::Directional),
            intensity: 1.0,
            _pad0: [0.0; 2],
            colour: [1.0, 1.0, 1.0],
            _pad1: 0.0,
            position: [0.0, 5.0, 0.0],
            _pad2: 0.0,
            direction: [0.0, -1.0, 0.0],
            range: 0.0,
            angle_cos: 0.0,
            shadows: 1,
            _pad4: [0; 2],
        };
        let m = light_space_matrix(&light);
        let apply = |p: [f32; 3]| -> [f32; 3] {
            let x = m.0[0] * p[0] + m.0[4] * p[1] + m.0[8] * p[2] + m.0[12];
            let y = m.0[1] * p[0] + m.0[5] * p[1] + m.0[9] * p[2] + m.0[13];
            let z = m.0[2] * p[0] + m.0[6] * p[1] + m.0[10] * p[2] + m.0[14];
            [x, y, z]
        };
        let centre = apply([0.0, 0.5, 0.0]);
        assert!(
            centre[0].abs() < 1.0 && centre[1].abs() < 1.0,
            "centre NDC: {centre:?}"
        );
        assert!((0.0..=1.0).contains(&centre[2]), "centre depth: {centre:?}");
        // A point at the ortho edge maps near the NDC edge.
        let edge = apply([11.0, 0.5, 0.0]);
        assert!(edge[0].abs() > 0.8, "edge NDC: {edge:?}");
    }
}
