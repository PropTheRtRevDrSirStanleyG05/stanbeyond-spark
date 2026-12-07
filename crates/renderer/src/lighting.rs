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
//! * PBR response: Cook-Torrance — GGX normal distribution +
//!   Schlick Fresnel + Smith (Schlick-GGX) geometry, with an
//!   energy-conserving Lambert diffuse term scaled by
//!   `(1 - metallic) * (1 - F)`. The WGSL shader implements the
//!   same three terms; the scalar reference functions in this
//!   module ([`ggx_distribution`], [`schlick_fresnel`],
//!   [`smith_geometry`], [`cook_torrance_specular`]) pin the
//!   math and are unit-tested.
//! * Ambient / hemisphere lights contribute directionless terms.
//! * Unlit materials ignore lights; emissive materials glow from
//!   their own emissive strength.
//! * If a scene has no lights, the renderer adds one default
//!   directional light so the scene is not black (documented
//!   fallback, not a scene light).
//! * Tier 1 shadows: a directional light with `shadows` on gets a
//!   real 1024×1024 shadow map (see [`shadow_caster`] /
//!   [`light_space_matrix`]): the renderer renders scene depth from
//!   the light and the fragment shader compares against it. The
//!   directional frustum is fitted to the scene bounds (see
//!   [`scene_bounds`] / [`light_space_matrix_for_bounds`]) instead
//!   of the old fixed ±12-unit box.
//! * Point / spot shadows: the first visible point or spot light
//!   with `shadows` on gets a real 1024×1024 cube shadow map (see
//!   [`omni_shadow_caster`] / [`omni_face_view_proj`]): the
//!   renderer renders scene depth from the light into all six
//!   cube faces and the fragment shader compares the fragment's
//!   distance from the light against it. Only one omni caster is
//!   supported per frame (same single-caster rule as directional).
//! * Light gizmos: every visible `Light` object is drawn as a
//!   small emissive cube at its position (see [`light_gizmos`]),
//!   so lights are visible in the viewport.
//!
//! ## What is placeholder in v0.1
//! * Tiers (2)–(4): scaffolded only. [`ray_tracing_supported`]
//!   reports what the wgpu adapter exposes (some software adapters
//!   expose the experimental feature too), while [`effective_tier`]
//!   stays at tier 1 because no ray-tracing pipeline exists yet. The
//!   dispatch registry covers all triples, but no tier claims to
//!   ray-trace in v0.1.

use bytemuck::{Pod, Zeroable};
use engine_core::{
    lighting_dispatch_key, lighting_dispatch_key_for_tier, tier_for_quality, DispatchRegistry,
    GameObject, Light, LightType, LightingTier, MaterialKind, QualityMode, Scene,
};
use std::collections::HashMap;

use crate::math::Mat4;

/// Maximum lights uploaded to the GPU per frame. Extra scene lights
/// are ignored (documented cap, not silent magic — see
/// [`collect_lights`]).
pub const MAX_LIGHTS: usize = 8;

/// Shadow map resolution (square) for the tier-1 directional shadow
/// pass. 1024×1024 Depth32Float.
pub const SHADOW_MAP_SIZE: u32 = 1024;

/// Shadow map resolution (square per face) for the tier-1 point /
/// spot cube shadow pass. 6 × 1024×1024 Depth32Float.
pub const OMNI_SHADOW_MAP_SIZE: u32 = 1024;

/// Cube shadow maps are rendered from the light position with a
/// 90° perspective per face. Near plane for every shadow camera.
pub const SHADOW_NEAR: f32 = 0.1;
/// Far plane for a directional shadow camera (fixed ±12-unit box
/// legacy path) and the default omni far plane when a point/spot
/// light has no range.
pub const SHADOW_FAR: f32 = 40.0;

/// World size of a light gizmo cube (see [`light_gizmos`]).
pub const LIGHT_GIZMO_SIZE: f32 = 0.18;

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

/// One RT-quality dropdown option as the renderer reports it to
/// the editor: the mode value, the label the UI shows, whether
/// the mode can actually render on this hardware/build, and why
/// not when it cannot. The editor reads
/// [`crate::Renderer::quality_options`] and must label
/// `supported == false` options as unsupported / disabled
/// instead of offering them as working modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QualityOption {
    pub mode: QualityMode,
    pub label: &'static str,
    pub supported: bool,
    pub note: &'static str,
}

/// Capability-aware RT-quality dropdown options for `features`.
/// `Auto` and `Raster` always render (raster PBR + shadow maps);
/// `RayTraced` / `FullPathTracing` are reported unsupported in
/// this build — no RT pipeline exists yet, so they would fall
/// back to raster, and the dropdown must say so instead of
/// offering them as working modes.
pub fn quality_options(features: wgpu::Features) -> Vec<QualityOption> {
    let rt_hardware = ray_tracing_supported(features);
    let rt_note = if rt_hardware {
        "The adapter exposes ray-tracing pipelines, but this build has no RT rendering path yet (scaffolded only); selecting it falls back to raster."
    } else {
        "This hardware/backend does not expose ray-tracing pipelines, and this build has no RT rendering path yet (scaffolded only); selecting it falls back to raster."
    };
    vec![
        QualityOption {
            mode: QualityMode::Auto,
            label: "Auto",
            supported: true,
            note: "Picks the highest tier the hardware and this build support (raster PBR + shadow maps in this build).",
        },
        QualityOption {
            mode: QualityMode::Raster,
            label: "Raster",
            supported: true,
            note: "Raster PBR + shadow maps — the tier this build actually renders.",
        },
        QualityOption {
            mode: QualityMode::RayTraced,
            label: "Ray-Traced — unsupported",
            supported: false,
            note: rt_note,
        },
        QualityOption {
            mode: QualityMode::FullPathTracing,
            label: "Full Path Tracing — unsupported",
            supported: false,
            note: rt_note,
        },
    ]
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
/// view-projection matrix for the directional shadow map + whether
/// that map is active, plus the omni (point/spot cube) shadow
/// caster's position, range and active flag. 112 bytes. The WGSL
/// `ShadowUniforms` struct in `shader.wgsl` must match this layout
/// field for field (offsets: view_proj 0, shadow_active 64,
/// omni_position 80, omni_range 92, omni_active 96).
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct ShadowUniforms {
    pub view_proj: [f32; 16],
    pub shadow_active: u32,
    pub _pad: [u32; 3],
    pub omni_position: [f32; 3],
    pub omni_range: f32,
    pub omni_active: u32,
    pub _pad2: [u32; 3],
}

impl ShadowUniforms {
    pub fn inactive() -> Self {
        Self {
            view_proj: Mat4::identity().0,
            shadow_active: 0,
            _pad: [0; 3],
            omni_position: [0.0; 3],
            omni_range: 0.0,
            omni_active: 0,
            _pad2: [0; 3],
        }
    }

    pub fn active(view_proj: Mat4) -> Self {
        Self {
            view_proj: view_proj.0,
            shadow_active: 1,
            _pad: [0; 3],
            omni_position: [0.0; 3],
            omni_range: 0.0,
            omni_active: 0,
            _pad2: [0; 3],
        }
    }

    /// Directional shadow map state + an active omni (point/spot
    /// cube) shadow caster at `omni_position` with the given
    /// `omni_range` (the far plane used by the cube-face perspective
    /// projection and the matching depth comparison).
    pub fn with_omni(
        view_proj: Mat4,
        shadow_active: bool,
        omni_position: [f32; 3],
        omni_range: f32,
    ) -> Self {
        Self {
            view_proj: view_proj.0,
            shadow_active: shadow_active as u32,
            _pad: [0; 3],
            omni_position,
            omni_range,
            omni_active: 1,
            _pad2: [0; 3],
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

/// Axis-aligned bounds of a scene's visible objects, in world
/// units. Each object contributes its position ± half its scale
/// on every axis (a scale-1 sprite/model is a 1-unit box), so the
/// bounds cover the rendered geometry, not just object origins.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SceneBounds {
    pub min: [f32; 3],
    pub max: [f32; 3],
}

impl SceneBounds {
    /// Centre of the bounds.
    pub fn centre(&self) -> [f32; 3] {
        [
            (self.min[0] + self.max[0]) * 0.5,
            (self.min[1] + self.max[1]) * 0.5,
            (self.min[2] + self.max[2]) * 0.5,
        ]
    }

    /// Half the diagonal length — the bounding-sphere radius.
    pub fn radius(&self) -> f32 {
        let dx = self.max[0] - self.min[0];
        let dy = self.max[1] - self.min[1];
        let dz = self.max[2] - self.min[2];
        0.5 * (dx * dx + dy * dy + dz * dz).sqrt()
    }

    /// Largest half-extent on any single axis.
    pub fn max_half_extent(&self) -> f32 {
        let hx = (self.max[0] - self.min[0]) * 0.5;
        let hy = (self.max[1] - self.min[1]) * 0.5;
        let hz = (self.max[2] - self.min[2]) * 0.5;
        hx.max(hy).max(hz)
    }
}

/// Bounds of the visible objects in `scene`. An empty scene (or
/// one with no visible objects) returns the legacy default box
/// (±12 units around the origin, y 0..1) so the shadow camera
/// still has a defined frustum.
pub fn scene_bounds(scene: &Scene) -> SceneBounds {
    scene_bounds_with_model_bounds(scene, &HashMap::new())
}

/// Bounds of visible scene objects, using imported model-local bounds
/// when available. The model bounds are keyed by the object's asset path;
/// other objects and unresolved models retain the legacy unit-box bounds.
pub fn scene_bounds_with_model_bounds(
    scene: &Scene,
    model_bounds: &HashMap<String, SceneBounds>,
) -> SceneBounds {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for obj in scene.objects.iter().filter(|o| o.visible) {
        let imported_bounds = if obj.kind == engine_core::ObjectKind::Model3d {
            obj.asset
                .as_deref()
                .and_then(|asset| model_bounds.get(asset))
        } else {
            None
        }
        .filter(|bounds| {
            (0..3).all(|axis| {
                bounds.min[axis].is_finite()
                    && bounds.max[axis].is_finite()
                    && bounds.min[axis] <= bounds.max[axis]
            })
        });
        let (local_min, local_max) = imported_bounds
            .map(|bounds| (bounds.min, bounds.max))
            .unwrap_or(([-0.5; 3], [0.5; 3]));
        let local_centre = [
            (local_min[0] + local_max[0]) * 0.5,
            (local_min[1] + local_max[1]) * 0.5,
            (local_min[2] + local_max[2]) * 0.5,
        ];
        let local_half = [
            (local_max[0] - local_min[0]) * 0.5,
            (local_max[1] - local_min[1]) * 0.5,
            (local_max[2] - local_min[2]) * 0.5,
        ];
        let scale = [obj.scale.x, obj.scale.y, obj.scale.z];
        let scaled_centre = [
            local_centre[0] * scale[0],
            local_centre[1] * scale[1],
            local_centre[2] * scale[2],
        ];
        let scaled_half = [
            local_half[0] * scale[0].abs(),
            local_half[1] * scale[1].abs(),
            local_half[2] * scale[2].abs(),
        ];
        let rotation = Mat4::rotation_euler(obj.rotation.x, obj.rotation.y, obj.rotation.z);
        // The model transform is T * R * S. Rotate both the potentially
        // off-centre local box centre and its half-extents.
        let world_centre = [
            obj.position.x
                + rotation.0[0] * scaled_centre[0]
                + rotation.0[4] * scaled_centre[1]
                + rotation.0[8] * scaled_centre[2],
            obj.position.y
                + rotation.0[1] * scaled_centre[0]
                + rotation.0[5] * scaled_centre[1]
                + rotation.0[9] * scaled_centre[2],
            obj.position.z
                + rotation.0[2] * scaled_centre[0]
                + rotation.0[6] * scaled_centre[1]
                + rotation.0[10] * scaled_centre[2],
        ];
        let half = [
            rotation.0[0].abs() * scaled_half[0]
                + rotation.0[4].abs() * scaled_half[1]
                + rotation.0[8].abs() * scaled_half[2],
            rotation.0[1].abs() * scaled_half[0]
                + rotation.0[5].abs() * scaled_half[1]
                + rotation.0[9].abs() * scaled_half[2],
            rotation.0[2].abs() * scaled_half[0]
                + rotation.0[6].abs() * scaled_half[1]
                + rotation.0[10].abs() * scaled_half[2],
        ];
        for axis in 0..3 {
            min[axis] = min[axis].min(world_centre[axis] - half[axis]);
            max[axis] = max[axis].max(world_centre[axis] + half[axis]);
        }
    }
    if min[0].is_infinite() {
        return SceneBounds {
            min: [-12.0, 0.0, -12.0],
            max: [12.0, 1.0, 12.0],
        };
    }
    SceneBounds { min, max }
}

/// Light-space view-projection matrix for a directional shadow
/// caster, fitted to `bounds`: an orthographic projection from
/// the light's direction looking at the bounds centre, with a
/// half-extent covering the bounds plus a 1-unit margin and a
/// near/far range covering the bounding sphere from the light.
/// The up vector switches to (0, 0, -1) when the light shines
/// near-vertically, so `look_at` never degenerates.
pub fn light_space_matrix_for_bounds(light: &LightUniform, bounds: &SceneBounds) -> Mat4 {
    let dir = normalize3(light.direction);
    let target = bounds.centre();
    let radius = bounds.radius().max(1.0);
    let half = bounds.max_half_extent().max(1.0) + 1.0;
    let dist = radius + 10.0;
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
    let near = SHADOW_NEAR;
    let far = dist + radius + 10.0;
    let proj = Mat4::orthographic_camera(-half, half, half, -half, near, far);
    proj.mul(&view)
}

/// Light-space view-projection matrix for a directional shadow
/// caster with the legacy fixed bounds (±12 world units around
/// the origin, near 0.1, far 40). Kept for the fixed-bounds
/// behaviour the original tests pin; the renderer uses
/// [`light_space_matrix_for_bounds`] with [`scene_bounds`].
pub fn light_space_matrix(light: &LightUniform) -> Mat4 {
    let bounds = SceneBounds {
        min: [-12.0, 0.0, -12.0],
        max: [12.0, 1.0, 12.0],
    };
    // The legacy path used target [0, 0.5, 0] and dist 18 with
    // half-extent 12; the fitted formula with these bounds gives
    // centre [0, 0.5, 0], half 13 and a slightly larger far plane,
    // which still maps the scene centre and the ±11 edge inside
    // the frustum (see the test below).
    light_space_matrix_for_bounds(light, &bounds)
}

/// Which omni (point/spot) shadow caster a light is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OmniCasterKind {
    Point,
    Spot,
}

/// The tier-1 omni shadow caster for a scene: the first visible
/// point or spot light with `shadows` on, in scene order, plus
/// the far plane for its cube-face perspective projection (the
/// light's `range` when set, else [`SHADOW_FAR`]). Returns `None`
/// when there is no such light. Only one omni caster is supported
/// per frame — the same single-caster rule as directional
/// ([`shadow_caster`]).
#[derive(Debug, Clone, Copy)]
pub struct OmniShadowCaster {
    pub light: LightUniform,
    pub kind: OmniCasterKind,
    pub far: f32,
}

pub fn omni_shadow_caster(scene: &Scene) -> Option<OmniShadowCaster> {
    scene
        .objects
        .iter()
        .filter(|o| o.visible)
        .filter_map(|o| {
            let l = o.light.as_ref()?;
            if !l.shadows {
                return None;
            }
            let kind = match l.light_type {
                LightType::Point => OmniCasterKind::Point,
                LightType::Spot => OmniCasterKind::Spot,
                _ => return None,
            };
            let uniform = LightUniform::from_object(o, l);
            let far = if uniform.range > 0.0 {
                uniform.range
            } else {
                SHADOW_FAR
            };
            Some(OmniShadowCaster {
                light: uniform,
                kind,
                far,
            })
        })
        .next()
}

/// Cube-face look directions and up vectors for the omni shadow
/// pass, in wgpu cube-map face order: +X, -X, +Y, -Y, +Z, -Z.
/// (WGSL `textureSampleCompare` on a depth cube selects the face
/// from the direction vector, so the renderer only needs these
/// matrices to *render* each face.)
pub const OMNI_FACE_DIRECTIONS: [[f32; 3]; 6] = [
    [1.0, 0.0, 0.0],
    [-1.0, 0.0, 0.0],
    [0.0, 1.0, 0.0],
    [0.0, -1.0, 0.0],
    [0.0, 0.0, 1.0],
    [0.0, 0.0, -1.0],
];

pub const OMNI_FACE_UPS: [[f32; 3]; 6] = [
    [0.0, 1.0, 0.0],
    [0.0, 1.0, 0.0],
    [0.0, 0.0, -1.0],
    [0.0, 0.0, 1.0],
    [0.0, 1.0, 0.0],
    [0.0, 1.0, 0.0],
];

/// View-projection matrix for one face of an omni (point/spot)
/// cube shadow map: a 90° perspective from the light position
/// looking along the face direction, near [`SHADOW_NEAR`], far
/// `caster.far`. Panics on an out-of-range face index in debug
/// builds (callers iterate 0..6).
pub fn omni_face_view_proj(caster: &OmniShadowCaster, face: usize) -> Mat4 {
    let eye = caster.light.position;
    let dir = OMNI_FACE_DIRECTIONS[face];
    let up = OMNI_FACE_UPS[face];
    let target = [eye[0] + dir[0], eye[1] + dir[1], eye[2] + dir[2]];
    let view = Mat4::look_at(eye, target, up);
    let proj = Mat4::perspective(std::f32::consts::FRAC_PI_2, 1.0, SHADOW_NEAR, caster.far);
    proj.mul(&view)
}

/// Perspective depth in the 0..1 depth-buffer convention used for
/// omni cube faces. `face_distance` is positive view-space distance
/// along the selected cube face's forward axis.
#[cfg(test)]
fn omni_perspective_depth(face_distance: f32, far: f32) -> f32 {
    let near = SHADOW_NEAR;
    far / (far - near) - (far * near) / ((far - near) * face_distance.max(0.001))
}

/// Cook-Torrance GGX normal distribution function. `n_dot_h` is
/// the cosine between the surface normal and the half-vector,
/// `roughness` the material roughness in [0, 1].
pub fn ggx_distribution(n_dot_h: f32, roughness: f32) -> f32 {
    let alpha = roughness.clamp(0.0, 1.0);
    let alpha2 = alpha * alpha;
    let denom = n_dot_h * n_dot_h * (alpha2 - 1.0) + 1.0;
    alpha2 / (std::f32::consts::PI * denom * denom)
}

/// Schlick Fresnel approximation (scalar form; the shader uses
/// the vec3 form with an F0 per channel). `cos_theta` is the
/// cosine between the view direction and the half-vector, `f0`
/// the reflectance at normal incidence.
pub fn schlick_fresnel(cos_theta: f32, f0: f32) -> f32 {
    let m = (1.0 - cos_theta.clamp(0.0, 1.0)).powi(5);
    f0 + (1.0 - f0) * m
}

/// Smith geometry term with the Schlick-GGX approximation:
/// `G = G1(n_dot_v) * G1(n_dot_l)` with
/// `G1(x) = x / (x * (1 - k) + k)`, `k = (roughness + 1)^2 / 8`.
pub fn smith_geometry(n_dot_v: f32, n_dot_l: f32, roughness: f32) -> f32 {
    let k = (roughness.clamp(0.0, 1.0) + 1.0).powi(2) / 8.0;
    let g1 = |x: f32| x / (x * (1.0 - k) + k).max(1e-6);
    g1(n_dot_v.clamp(0.0, 1.0)) * g1(n_dot_l.clamp(0.0, 1.0))
}

/// Cook-Torrance specular BRDF factor `D * G * F / (4 * NdotL *
/// NdotV)` (the scalar form; the shader multiplies by the light
/// colour and `NdotL` again for the outgoing radiance). Returns
/// 0 when either cosine is 0.
pub fn cook_torrance_specular(
    n_dot_l: f32,
    n_dot_v: f32,
    n_dot_h: f32,
    roughness: f32,
    f0: f32,
) -> f32 {
    if n_dot_l <= 0.0 || n_dot_v <= 0.0 {
        return 0.0;
    }
    let d = ggx_distribution(n_dot_h, roughness);
    let g = smith_geometry(n_dot_v, n_dot_l, roughness);
    let v_dot_h = ((n_dot_l + n_dot_v) * 0.5).clamp(0.0, 1.0);
    let f = schlick_fresnel(v_dot_h, f0);
    d * g * f / (4.0 * n_dot_l * n_dot_v)
}

/// One light gizmo: a small emissive cube drawn at a light
/// object's position so the light is visible in the viewport.
#[derive(Debug, Clone, PartialEq)]
pub struct LightGizmo {
    /// Id of the `Light` object this gizmo is drawn for.
    pub object_id: String,
    pub position: [f32; 3],
    pub colour: [f32; 3],
    pub size: f32,
}

/// Gizmos for every visible `Light` object in the scene, in
/// scene order. The gizmo colour is the light colour; its size
/// is [`LIGHT_GIZMO_SIZE`] on every axis.
pub fn light_gizmos(scene: &Scene) -> Vec<LightGizmo> {
    scene
        .objects
        .iter()
        .filter(|o| o.visible)
        .filter_map(|o| {
            let light = o.light.as_ref()?;
            Some(LightGizmo {
                object_id: o.id.clone(),
                position: [o.position.x, o.position.y, o.position.z],
                colour: light.colour,
                size: LIGHT_GIZMO_SIZE,
            })
        })
        .collect()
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
        // 64 (view_proj) + 16 (shadow_active + pad) + 16
        // (omni_position + omni_range) + 16 (omni_active + pad2).
        assert_eq!(std::mem::size_of::<ShadowUniforms>(), 112);
    }

    #[test]
    fn shadow_uniforms_field_offsets_match_wgsl() {
        // WGSL ShadowUniforms: view_proj 0, shadow_active 64,
        // omni_position 80, omni_range 92, omni_active 96.
        let u = ShadowUniforms::with_omni(Mat4::identity(), true, [1.0, 2.0, 3.0], 9.0);
        let base = &u as *const ShadowUniforms as usize;
        let off = |p: *const u32| p as usize - base;
        assert_eq!(off(&u.shadow_active), 64);
        assert_eq!(
            &u.omni_position as *const [f32; 3] as *const u8 as usize - base,
            80
        );
        assert_eq!(off(&u.omni_range as *const f32 as *const u32), 92);
        assert_eq!(off(&u.omni_active), 96);
        assert_eq!(u.omni_active, 1);
        assert_eq!(u.shadow_active, 1);
        let inactive = ShadowUniforms::inactive();
        assert_eq!(inactive.omni_active, 0);
        assert_eq!(inactive.shadow_active, 0);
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
    fn quality_options_label_rt_modes_unsupported() {
        for features in [
            wgpu::Features::empty(),
            wgpu::Features::EXPERIMENTAL_RAY_TRACING_PIPELINES,
        ] {
            let options = quality_options(features);
            assert_eq!(options.len(), 4);
            let by_mode = |m: QualityMode| {
                options
                    .iter()
                    .find(|o| o.mode == m)
                    .expect("every mode has an option")
            };
            assert!(by_mode(QualityMode::Auto).supported);
            assert!(by_mode(QualityMode::Raster).supported);
            assert!(!by_mode(QualityMode::RayTraced).supported);
            assert!(!by_mode(QualityMode::FullPathTracing).supported);
            assert!(by_mode(QualityMode::RayTraced)
                .label
                .contains("unsupported"));
            assert!(by_mode(QualityMode::FullPathTracing)
                .label
                .contains("unsupported"));
            // Even with the RT feature exposed, the modes stay
            // unsupported: no RT pipeline exists yet.
            assert_eq!(
                effective_tier(QualityMode::RayTraced, features),
                LightingTier::RasterPbr
            );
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
    fn omni_depth_matches_perspective_projection_and_cube_face_axis() {
        let near = SHADOW_NEAR;
        let far = 12.0;
        for face_distance in [near, 0.5, 3.0, far] {
            let expected = far / (far - near) - (far * near) / ((far - near) * face_distance);
            assert!((omni_perspective_depth(face_distance, far) - expected).abs() < 1e-6);
        }
        assert!((omni_perspective_depth(near, far)).abs() < 1e-6);
        assert!((omni_perspective_depth(far, far) - 1.0).abs() < 1e-6);

        // Off-axis rays on one cube face use the dominant component,
        // matching that face's view-space Z rather than Euclidean length.
        let direction = [4.0_f32, 3.0, 2.0];
        let face_distance = direction[0]
            .abs()
            .max(direction[1].abs())
            .max(direction[2].abs());
        assert_eq!(face_distance, 4.0);
        assert!(
            (omni_perspective_depth(face_distance, far) - omni_perspective_depth(4.0, far)).abs()
                < 1e-6
        );
        assert!((face_distance - direction.iter().map(|v| v * v).sum::<f32>().sqrt()).abs() > 1.0);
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

    #[test]
    fn scene_bounds_cover_visible_objects_and_default_when_empty() {
        let scene = engine_core::example_scene();
        let bounds = scene_bounds(&scene);
        // example_scene objects sit near the origin at scale 1.
        assert!(bounds.min[0] <= -0.5 && bounds.max[0] >= 0.5);
        let empty = Scene {
            name: "Empty".to_string(),
            objects: vec![],
            events: vec![],
            active_camera_id: None,
            background: [0.0, 0.0, 0.0],
            lighting_quality: QualityMode::Auto,
            frame_gen: engine_core::FrameGenMode::Auto,
            respawn_point: None,
        };
        let d = scene_bounds(&empty);
        assert_eq!(d.min, [-12.0, 0.0, -12.0]);
        assert_eq!(d.max, [12.0, 1.0, 12.0]);
        // A far-away object moves the bounds with it.
        let mut far = engine_core::example_scene();
        let mut obj = GameObject::sprite_2d("far", "Far", "sprites/f.png");
        obj.position = engine_core::Vec3::new(100.0, 0.0, 0.0);
        far.objects.push(obj);
        let b = scene_bounds(&far);
        assert!(b.max[0] >= 100.0, "bounds {b:?}");
        assert!(b.min[0] <= -0.5);
    }

    #[test]
    fn scene_bounds_cover_all_rotated_object_corners() {
        let mut scene = engine_core::example_scene();
        scene.objects.clear();
        let mut object = GameObject::model_3d("rotated", "Rotated", "");
        object.position = engine_core::Vec3::new(3.0, -2.0, 4.0);
        object.rotation = engine_core::Vec3::new(0.2, std::f32::consts::FRAC_PI_4, -0.1);
        object.scale = engine_core::Vec3::new(10.0, 1.0, 2.0);
        scene.objects.push(object.clone());

        let bounds = scene_bounds(&scene);
        let rotation =
            Mat4::rotation_euler(object.rotation.x, object.rotation.y, object.rotation.z);
        let centre = [object.position.x, object.position.y, object.position.z];
        for sx in [-1.0, 1.0] {
            for sy in [-1.0, 1.0] {
                for sz in [-1.0, 1.0] {
                    let local = [
                        sx * object.scale.x.abs() * 0.5,
                        sy * object.scale.y.abs() * 0.5,
                        sz * object.scale.z.abs() * 0.5,
                    ];
                    let world = [
                        centre[0]
                            + rotation.0[0] * local[0]
                            + rotation.0[4] * local[1]
                            + rotation.0[8] * local[2],
                        centre[1]
                            + rotation.0[1] * local[0]
                            + rotation.0[5] * local[1]
                            + rotation.0[9] * local[2],
                        centre[2]
                            + rotation.0[2] * local[0]
                            + rotation.0[6] * local[1]
                            + rotation.0[10] * local[2],
                    ];
                    for axis in 0..3 {
                        assert!(
                            bounds.min[axis] <= world[axis] + 1e-5
                                && bounds.max[axis] >= world[axis] - 1e-5,
                            "corner {world:?} outside bounds {bounds:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn imported_model_extents_are_included_in_directional_shadow_fit() {
        let mut scene = engine_core::example_scene();
        scene.objects.clear();
        let mut model = GameObject::model_3d("large-model", "Large model", "large.glb");
        model.position = engine_core::Vec3::new(6.0, -2.0, 3.0);
        model.rotation = engine_core::Vec3::new(0.2, 0.7, -0.1);
        model.scale = engine_core::Vec3::new(1.5, 0.75, -2.0);
        scene.objects.push(model.clone());

        // Deliberately off-centre geometry that extends well beyond the
        // nominal ±0.5 object box used for sprites and fallback meshes.
        let mut model_bounds = HashMap::new();
        model_bounds.insert(
            "large.glb".to_string(),
            SceneBounds {
                min: [-3.0, -1.0, -0.25],
                max: [2.0, 4.0, 1.5],
            },
        );
        let bounds = scene_bounds_with_model_bounds(&scene, &model_bounds);
        let rotation = Mat4::rotation_euler(model.rotation.x, model.rotation.y, model.rotation.z);
        let shadow = light_space_matrix_for_bounds(&LightUniform::default_directional(), &bounds);
        let apply = |point: [f32; 3]| -> [f32; 3] {
            let x = shadow.0[0] * point[0]
                + shadow.0[4] * point[1]
                + shadow.0[8] * point[2]
                + shadow.0[12];
            let y = shadow.0[1] * point[0]
                + shadow.0[5] * point[1]
                + shadow.0[9] * point[2]
                + shadow.0[13];
            let z = shadow.0[2] * point[0]
                + shadow.0[6] * point[1]
                + shadow.0[10] * point[2]
                + shadow.0[14];
            [x, y, z]
        };
        for x in [-3.0, 2.0] {
            for y in [-1.0, 4.0] {
                for z in [-0.25, 1.5] {
                    let local = [x * model.scale.x, y * model.scale.y, z * model.scale.z];
                    let world = [
                        model.position.x
                            + rotation.0[0] * local[0]
                            + rotation.0[4] * local[1]
                            + rotation.0[8] * local[2],
                        model.position.y
                            + rotation.0[1] * local[0]
                            + rotation.0[5] * local[1]
                            + rotation.0[9] * local[2],
                        model.position.z
                            + rotation.0[2] * local[0]
                            + rotation.0[6] * local[1]
                            + rotation.0[10] * local[2],
                    ];
                    let ndc = apply(world);
                    assert!(ndc[0].abs() <= 1.0, "x outside shadow map: {ndc:?}");
                    assert!(ndc[1].abs() <= 1.0, "y outside shadow map: {ndc:?}");
                    assert!(
                        (0.0..=1.0).contains(&ndc[2]),
                        "depth outside shadow map: {ndc:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn fitted_shadow_frustum_covers_a_far_scene() {
        // A scene 100 units out: the fitted frustum must still map
        // its centre inside NDC, where the old fixed ±12 box would
        // have clipped it entirely.
        let mut scene = engine_core::example_scene();
        let mut obj = GameObject::sprite_2d("far", "Far", "sprites/f.png");
        obj.position = engine_core::Vec3::new(100.0, 0.0, 0.0);
        scene.objects.push(obj);
        let bounds = scene_bounds(&scene);
        let light = LightUniform::default_directional();
        let m = light_space_matrix_for_bounds(&light, &bounds);
        let apply = |p: [f32; 3]| -> [f32; 3] {
            let x = m.0[0] * p[0] + m.0[4] * p[1] + m.0[8] * p[2] + m.0[12];
            let y = m.0[1] * p[0] + m.0[5] * p[1] + m.0[9] * p[2] + m.0[13];
            let z = m.0[2] * p[0] + m.0[6] * p[1] + m.0[10] * p[2] + m.0[14];
            [x, y, z]
        };
        let centre = apply(bounds.centre());
        assert!(
            centre[0].abs() < 1.0 && centre[1].abs() < 1.0,
            "fitted centre NDC: {centre:?}"
        );
        assert!((0.0..=1.0).contains(&centre[2]), "depth: {centre:?}");
        let corner = apply(bounds.max);
        assert!(
            corner[0].abs() <= 1.0 && corner[1].abs() <= 1.0,
            "fitted corner NDC: {corner:?}"
        );
    }

    #[test]
    fn omni_shadow_caster_picks_first_shadowed_point_or_spot() {
        let mut scene = engine_core::example_scene();
        assert!(omni_shadow_caster(&scene).is_none());
        let mut lamp = GameObject::light_object(
            "obj-lamp",
            "Lamp",
            Light {
                light_type: LightType::Point,
                intensity: 2.0,
                colour: [1.0, 0.5, 0.25],
                shadows: true,
                range: 8.0,
                angle_deg: 0.0,
            },
        );
        lamp.position = engine_core::Vec3::new(2.0, 2.0, 3.0);
        scene.objects.push(lamp);
        let caster = omni_shadow_caster(&scene).expect("point light must cast");
        assert_eq!(caster.kind, OmniCasterKind::Point);
        assert!((caster.far - 8.0).abs() < 1e-6, "far = light range");
        assert_eq!(caster.light.position, [2.0, 2.0, 3.0]);
        // A spot light with no range falls back to SHADOW_FAR.
        let mut scene2 = engine_core::example_scene();
        let mut spot = GameObject::light_object(
            "obj-spot",
            "Spot",
            Light {
                light_type: LightType::Spot,
                intensity: 1.0,
                colour: [1.0, 1.0, 1.0],
                shadows: true,
                range: 0.0,
                angle_deg: 60.0,
            },
        );
        spot.position = engine_core::Vec3::new(0.0, 3.0, 0.0);
        scene2.objects.push(spot);
        let caster2 = omni_shadow_caster(&scene2).expect("spot light must cast");
        assert_eq!(caster2.kind, OmniCasterKind::Spot);
        assert!((caster2.far - SHADOW_FAR).abs() < 1e-6);
        // Shadows off, or a directional light, is not an omni caster.
        let mut scene3 = engine_core::example_scene();
        let mut off = GameObject::light_object("off", "Off", Light::point(1.0, 5.0));
        off.light.as_mut().unwrap().shadows = false;
        scene3.objects.push(off);
        let mut sun = GameObject::light_object("sun", "Sun", Light::directional(1.0));
        sun.light.as_mut().unwrap().shadows = true;
        scene3.objects.push(sun);
        assert!(omni_shadow_caster(&scene3).is_none());
    }

    #[test]
    fn omni_face_matrices_look_down_each_face_direction() {
        // A point 1 unit out along each face direction, from a
        // light at the origin, must land near the NDC centre of
        // that face's render (x~0, y~0, depth in (0, 1)).
        let caster = OmniShadowCaster {
            light: LightUniform {
                kind: light_code(LightType::Point),
                intensity: 1.0,
                _pad0: [0.0; 2],
                colour: [1.0, 1.0, 1.0],
                _pad1: 0.0,
                position: [0.0, 0.0, 0.0],
                _pad2: 0.0,
                direction: [0.0, -1.0, 0.0],
                range: 10.0,
                angle_cos: 0.0,
                shadows: 1,
                _pad4: [0; 2],
            },
            kind: OmniCasterKind::Point,
            far: 10.0,
        };
        for face in 0..6 {
            let m = omni_face_view_proj(&caster, face);
            let dir = OMNI_FACE_DIRECTIONS[face];
            let p = [dir[0], dir[1], dir[2]];
            let x = m.0[0] * p[0] + m.0[4] * p[1] + m.0[8] * p[2] + m.0[12];
            let y = m.0[1] * p[0] + m.0[5] * p[1] + m.0[9] * p[2] + m.0[13];
            let z = m.0[2] * p[0] + m.0[6] * p[1] + m.0[10] * p[2] + m.0[14];
            let w = m.0[3] * p[0] + m.0[7] * p[1] + m.0[11] * p[2] + m.0[15];
            let ndc = [x / w, y / w, z / w];
            assert!(
                ndc[0].abs() < 1e-4 && ndc[1].abs() < 1e-4,
                "face {face} centre NDC: {ndc:?}"
            );
            assert!((0.0..1.0).contains(&ndc[2]), "face {face} depth: {ndc:?}");
        }
    }

    #[test]
    fn cook_torrance_reference_functions_match_theory() {
        // GGX: at normal incidence (NdotH = 1) with roughness 0.5,
        // D = alpha^2 / (pi * alpha^4) = 1 / (pi * alpha^2).
        let d = ggx_distribution(1.0, 0.5);
        let expected = 1.0 / (std::f32::consts::PI * 0.25);
        assert!((d - expected).abs() < 1e-4, "D = {d}, expected {expected}");
        // Rougher surfaces spread the lobe: D falls as roughness rises.
        assert!(ggx_distribution(1.0, 0.9) < ggx_distribution(1.0, 0.5));
        // Schlick: at grazing (cos = 0) reflectance is 1; head-on it is F0.
        assert!((schlick_fresnel(0.0, 0.04) - 1.0).abs() < 1e-6);
        assert!((schlick_fresnel(1.0, 0.04) - 0.04).abs() < 1e-6);
        // Smith: fully facing geometry with a smooth surface is ~1.
        assert!((smith_geometry(1.0, 1.0, 0.0) - 1.0).abs() < 1e-4);
        assert!(smith_geometry(0.2, 0.2, 1.0) < smith_geometry(1.0, 1.0, 1.0));
        // Specular factor is 0 at grazing incidence, positive facing.
        assert_eq!(cook_torrance_specular(0.0, 1.0, 1.0, 0.5, 0.04), 0.0);
        assert!(cook_torrance_specular(1.0, 1.0, 1.0, 0.5, 0.04) > 0.0);
        // Smoother surfaces concentrate the specular peak.
        assert!(
            cook_torrance_specular(1.0, 1.0, 1.0, 0.1, 0.04)
                > cook_torrance_specular(1.0, 1.0, 1.0, 0.9, 0.04)
        );
    }

    #[test]
    fn light_gizmos_follow_light_objects() {
        let mut scene = engine_core::example_scene();
        assert!(light_gizmos(&scene).is_empty());
        let mut lamp = GameObject::light_object("lamp", "Lamp", Light::point(2.0, 8.0));
        lamp.position = engine_core::Vec3::new(1.0, 2.0, 3.0);
        lamp.light.as_mut().unwrap().colour = [1.0, 0.0, 0.0];
        scene.objects.push(lamp);
        let gizmos = light_gizmos(&scene);
        assert_eq!(gizmos.len(), 1);
        assert_eq!(gizmos[0].position, [1.0, 2.0, 3.0]);
        assert_eq!(gizmos[0].colour, [1.0, 0.0, 0.0]);
        assert!((gizmos[0].size - LIGHT_GIZMO_SIZE).abs() < 1e-6);
        // Hidden lights get no gizmo.
        scene.objects.last_mut().unwrap().visible = false;
        assert!(light_gizmos(&scene).is_empty());
    }
}
