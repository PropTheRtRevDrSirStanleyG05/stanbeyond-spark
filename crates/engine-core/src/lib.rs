//! STANBEYOND Spark — engine-core v0.1
//!
//! ECS-lite scene model, multiple-dispatch registry, and the
//! GDevelop-JSON-compatible project format. No node graphs anywhere:
//! logic is linear When / If / Do event rows built from dropdowns.

pub mod events;
pub mod mods;

pub use events::{EventAction, EventContext};

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// A 3D position / scale vector. 2D objects live at z = 0.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }
    pub fn zero() -> Self {
        Self::new(0.0, 0.0, 0.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectKind {
    Sprite2d,
    Model3d,
    Box3d,
    Light,
    Camera,
    Text,
}

/// Shape used for physics collision dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Shape {
    Sphere,
    Box,
    Capsule,
    Mesh,
    Plane,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PhysicsProps {
    /// Checkbox: participates in physics at all.
    pub enabled: bool,
    /// Checkbox: static (never moves) vs dynamic.
    pub is_static: bool,
    pub mass_kg: f32,
    pub friction: f32,
    pub restitution: f32,
    pub gravity_scale: f32,
    /// Checkbox: continuous collision detection (no tunnelling).
    pub ccd: bool,
    pub shape: Shape,
}

impl Default for PhysicsProps {
    fn default() -> Self {
        Self {
            enabled: false,
            is_static: false,
            mass_kg: 1.0,
            friction: 0.5,
            restitution: 0.0,
            gravity_scale: 1.0,
            ccd: true,
            shape: Shape::Box,
        }
    }
}

/// Behaviour toggles — checkboxes in the inspector, never code.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Behaviours {
    pub platformer: bool,
    pub top_down_movement: bool,
    pub draggable: bool,
    pub physics: bool,
    pub tween: bool,
    pub pathfinding: bool,
}

/// Light type. Picked from a dropdown; the engine owns shadows,
/// falloff and PBR response (automatic lighting).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LightType {
    #[default]
    Directional,
    Point,
    Spot,
    Ambient,
    Hemisphere,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Light {
    pub light_type: LightType,
    /// Intensity — slider/dropdown value in the inspector.
    pub intensity: f32,
    /// Colour as [r, g, b] 0.0-1.0.
    pub colour: [f32; 3],
    /// Checkbox: casts shadows.
    pub shadows: bool,
    /// Point/spot range in world units.
    pub range: f32,
    /// Spot cone angle in degrees.
    pub angle_deg: f32,
}

impl Default for Light {
    fn default() -> Self {
        Self {
            light_type: LightType::Directional,
            intensity: 1.0,
            colour: [1.0, 1.0, 1.0],
            shadows: false,
            range: 0.0,
            angle_deg: 0.0,
        }
    }
}

impl Light {
    pub fn directional(intensity: f32) -> Self {
        Self {
            light_type: LightType::Directional,
            intensity,
            colour: [1.0, 1.0, 1.0],
            shadows: true,
            range: 0.0,
            angle_deg: 0.0,
        }
    }

    pub fn point(intensity: f32, range: f32) -> Self {
        Self {
            light_type: LightType::Point,
            intensity,
            colour: [1.0, 1.0, 1.0],
            shadows: false,
            range,
            angle_deg: 0.0,
        }
    }
}

/// Projection used by a scene camera object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CameraProjection {
    #[default]
    Perspective,
    Orthographic,
}

/// Projection settings attached to a scene camera object. Camera objects
/// without an explicit component use these defaults when selected.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CameraSettings {
    /// Perspective or orthographic projection.
    pub projection: CameraProjection,
    /// Perspective vertical field of view in degrees.
    pub vertical_fov_degrees: f32,
    /// Vertical span of the orthographic view in world units.
    pub orthographic_height: f32,
    /// Positive near clipping distance in world units.
    pub near_plane: f32,
    /// Far clipping distance in world units; must exceed `near_plane`.
    pub far_plane: f32,
}

impl Default for CameraSettings {
    fn default() -> Self {
        Self {
            projection: CameraProjection::Perspective,
            vertical_fov_degrees: 55.0,
            orthographic_height: 10.0,
            near_plane: 0.1,
            far_plane: 100.0,
        }
    }
}

/// Material / surface type. The lighting dispatch key is
/// (LightType, MaterialKind) — see `lighting_dispatch_key`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MaterialKind {
    #[default]
    Pbr,
    Unlit,
    Emissive,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Material {
    pub kind: MaterialKind,
    /// Base colour / albedo as [r, g, b] 0.0-1.0.
    pub base_colour: [f32; 3],
    /// PBR metallic 0.0-1.0.
    pub metallic: f32,
    /// PBR roughness 0.0-1.0.
    pub roughness: f32,
    /// Emissive strength (Emissive kind only).
    pub emissive_strength: f32,
}

impl Default for Material {
    fn default() -> Self {
        Self {
            kind: MaterialKind::Pbr,
            base_colour: [1.0, 1.0, 1.0],
            metallic: 0.0,
            roughness: 0.8,
            emissive_strength: 0.0,
        }
    }
}

/// Dispatch key for automatic lighting: light type × material kind.
/// The renderer registers one shading handler per pair in a
/// `DispatchRegistry`, exactly like physics collision pairs.
pub fn lighting_dispatch_key(light: LightType, material: MaterialKind) -> (String, String) {
    (format!("{:?}", light), format!("{:?}", material))
}

/// Lighting quality override — a dropdown in the editor inspector.
/// `Auto` (default) lets the engine pick the highest tier the hardware
/// supports; the rest force a tier (falling back gracefully when the
/// hardware cannot do it — same scene, same project, no rework).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum QualityMode {
    #[default]
    Auto,
    Raster,
    RayTraced,
    FullPathTracing,
}

/// Automatic lighting tiers, lowest to highest. The engine picks the
/// highest tier the hardware supports (or the forced quality mode).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LightingTier {
    /// (1) Raster PBR with shadow maps. Works everywhere, including
    /// integrated GPUs, Android and HTML.
    RasterPbr,
    /// (2) Ray-traced shadows + reflections.
    RayTracedShadowsReflections,
    /// (3) Ray-traced global illumination.
    RayTracedGlobalIllumination,
    /// (4) Full path tracing / full ray tracing.
    FullPathTracing,
}

/// Pick the tier for a quality mode given what the hardware supports.
/// `rt_supported` is true only when the GPU + backend expose ray
/// tracing (desktop Vulkan/DX12 RT). Integrated GPUs, Android and HTML
/// report false and fall back to raster — never an error, never a
/// different scene.
pub fn tier_for_quality(mode: QualityMode, rt_supported: bool) -> LightingTier {
    match mode {
        QualityMode::Auto => {
            if rt_supported {
                LightingTier::RayTracedShadowsReflections
            } else {
                LightingTier::RasterPbr
            }
        }
        QualityMode::Raster => LightingTier::RasterPbr,
        QualityMode::RayTraced => {
            if rt_supported {
                LightingTier::RayTracedShadowsReflections
            } else {
                LightingTier::RasterPbr
            }
        }
        QualityMode::FullPathTracing => {
            if rt_supported {
                LightingTier::FullPathTracing
            } else {
                LightingTier::RasterPbr
            }
        }
    }
}

/// Dispatch key for tiered lighting: light type × material kind × tier.
/// The dispatch picks the shader / RT pipeline per pair AND per tier.
pub fn lighting_dispatch_key_for_tier(
    light: LightType,
    material: MaterialKind,
    tier: LightingTier,
) -> (String, String, String) {
    (
        format!("{:?}", light),
        format!("{:?}", material),
        format!("{:?}", tier),
    )
}

/// Collider kind picked by automatic collision setup. The engine
/// analyzes each placed object and picks the best method — the user
/// never sets a collider by hand unless they want to override.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColliderKind {
    /// Let the engine pick (the default).
    Auto,
    Box,
    Sphere,
    Capsule,
    /// Convex hull of the mesh. Accurate + fast for convex shapes.
    ConvexHull,
    /// Full triangle mesh. Static concave meshes only (never dynamic).
    Trimesh,
    /// Terrain / heightmap.
    Heightfield,
    /// Flat 2D sprite collider (box in 2D).
    Box2d,
    /// Flat 2D sprite collider (circle in 2D).
    Circle2d,
}

/// Per-object auto-collider settings. Auto is the default; manual is
/// the exception. Shown in the inspector as a dropdown (picked kind,
/// overridable) + an "Auto Collider" on/off checkbox.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutoCollider {
    /// Checkbox: automatic collision setup on/off for this object.
    pub enabled: bool,
    /// What the engine picked (None until first analysis).
    #[serde(default)]
    pub picked: Option<ColliderKind>,
    /// Manual override chosen in the inspector (None = auto).
    #[serde(default)]
    pub manual_override: Option<ColliderKind>,
}

impl Default for AutoCollider {
    fn default() -> Self {
        Self {
            enabled: true,
            picked: None,
            manual_override: None,
        }
    }
}

impl AutoCollider {
    /// The collider kind actually in use: manual override wins, else
    /// the engine's pick, else Box as the safe fallback.
    pub fn effective(&self) -> ColliderKind {
        self.manual_override
            .unwrap_or(self.picked.unwrap_or(ColliderKind::Box))
    }
}

/// Minimal mesh analysis handed to the auto-collider picker, produced
/// by the importers crate (GLB/FBX/OBJ) or from primitive bounds.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeshInfo {
    pub vertex_count: u32,
    pub triangle_count: u32,
    /// True when the mesh is convex (hull == mesh).
    pub is_convex: bool,
    /// True for terrain / heightmap meshes.
    pub is_terrain: bool,
    /// Bounding-box extents (width, height, depth) in world units.
    pub extents: [f32; 3],
}

/// Pick the best collider for an object, via multiple dispatch on
/// object/mesh type. Rules (accuracy vs performance per object):
/// 2D sprite -> Box2d; terrain -> Heightfield; static concave mesh ->
/// Trimesh (static only) else ConvexHull; tall narrow mesh
/// (character-like, height > 2x width) -> Capsule; near-spherical
/// extents -> Sphere; everything else -> Box. Dynamic objects never
/// get Trimesh (too slow) — they get ConvexHull instead.
pub fn pick_collider(kind: ObjectKind, mesh: Option<&MeshInfo>, is_static: bool) -> ColliderKind {
    match kind {
        ObjectKind::Sprite2d => ColliderKind::Box2d,
        ObjectKind::Text | ObjectKind::Light | ObjectKind::Camera => ColliderKind::Box,
        ObjectKind::Box3d => ColliderKind::Box,
        ObjectKind::Model3d => {
            let Some(m) = mesh else {
                return ColliderKind::Box;
            };
            if m.is_terrain {
                return ColliderKind::Heightfield;
            }
            let (w, h, d) = (m.extents[0], m.extents[1], m.extents[2]);
            let max_horizontal = w.max(d);
            if h > 2.0 * max_horizontal && max_horizontal > 0.0 {
                return ColliderKind::Capsule;
            }
            let max_e = w.max(h).max(d);
            let min_e = w.min(h).min(d);
            if max_e > 0.0 && min_e / max_e > 0.8 {
                return ColliderKind::Sphere;
            }
            if !m.is_convex {
                if is_static {
                    return ColliderKind::Trimesh;
                }
                return ColliderKind::ConvexHull;
            }
            ColliderKind::Box
        }
    }
}

impl ColliderKind {
    /// Map an auto-collider pick onto the physics `Shape` used by the
    /// physics crate. ConvexHull / Trimesh / Heightfield currently map
    /// to `Shape::Mesh` (the physics crate refines them into real
    /// Rapier shapes); 2D kinds map to their 2D equivalents.
    pub fn to_shape(&self) -> Shape {
        match self {
            ColliderKind::Auto | ColliderKind::Box | ColliderKind::Box2d => Shape::Box,
            ColliderKind::Sphere | ColliderKind::Circle2d => Shape::Sphere,
            ColliderKind::Capsule => Shape::Capsule,
            ColliderKind::ConvexHull | ColliderKind::Trimesh | ColliderKind::Heightfield => {
                Shape::Mesh
            }
        }
    }
}

/// GPU vendor, from the wgpu adapter info. Drives frame-gen eligibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuVendor {
    Amd,
    Nvidia,
    Intel,
    Other,
    Unknown,
}

/// Frame generation mode — a dropdown in the editor and in exported
/// games (Off / AMD FSR Frame Gen / NVIDIA DLSS Frame Gen / Auto).
/// Default is Auto: the engine picks the applicable option for the
/// detected GPU, or off when nothing applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FrameGenMode {
    Off,
    #[default]
    Auto,
    Fsr,
    Dlss,
}

/// What frame generation the current GPU + install actually support.
/// Detected renderer-side (wgpu adapter info + DLSS SDK presence).
/// FSR is GPUOpen open source and cross-vendor; DLSS is the NVIDIA
/// SDK, RTX GPUs only, under NVIDIA terms. `dlss_supported` means
/// the DLSS plumbing is complete and the mode is selectable — it
/// does NOT claim an RTX GPU is present; hardware absence is
/// proven at activation time (clear error + fallback), not here.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct FrameGenCapability {
    pub vendor: GpuVendor,
    pub fsr_supported: bool,
    pub dlss_supported: bool,
}

impl FrameGenCapability {
    /// No frame generation (integrated GPUs, Android, HTML fallback).
    pub fn none(vendor: GpuVendor) -> Self {
        Self {
            vendor,
            fsr_supported: false,
            dlss_supported: false,
        }
    }
}

/// Resolve the effective frame-gen mode. Returns None when frame gen
/// is off or unsupported — the game just renders normally, never an
/// error. Auto prefers DLSS on NVIDIA RTX hardware, else FSR where
/// supported, else off.
pub fn frame_gen_for_mode(mode: FrameGenMode, caps: FrameGenCapability) -> Option<FrameGenMode> {
    match mode {
        FrameGenMode::Off => None,
        FrameGenMode::Fsr => caps.fsr_supported.then_some(FrameGenMode::Fsr),
        FrameGenMode::Dlss => caps.dlss_supported.then_some(FrameGenMode::Dlss),
        FrameGenMode::Auto => {
            if caps.vendor == GpuVendor::Nvidia && caps.dlss_supported {
                Some(FrameGenMode::Dlss)
            } else if caps.fsr_supported {
                Some(FrameGenMode::Fsr)
            } else {
                None
            }
        }
    }
}

/// In-game cutscene video attached to an object (item 35).
/// The video crate owns decoding/playback; this is the scene-side
/// authoring record: which asset, and how it plays.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoClip {
    /// Asset path, e.g. "videos/intro.mp4".
    pub asset: String,
    /// Checkbox: start playing as soon as the object appears.
    pub autoplay: bool,
    /// Checkbox: loop when the clip ends.
    pub loop_play: bool,
    /// Playback volume 0.0..=1.0.
    pub volume: f32,
}

impl Default for VideoClip {
    fn default() -> Self {
        Self {
            asset: String::new(),
            autoplay: false,
            loop_play: false,
            volume: 1.0,
        }
    }
}

/// Enemy tuning values on a scene object (item 12, AI difficulty
/// balancing apply path). Defaults match the enemy-ai crate's
/// `Enemy::new` where the field exists there (health / max_health
/// 100.0, speed 3.0, damage 10.0); `spawn_rate` has no enemy-ai
/// counterpart and defaults to 1.0 spawns per second.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EnemyComponent {
    pub health: f32,
    pub max_health: f32,
    /// Movement speed in world units per second.
    pub speed: f32,
    /// Spawns per second (spawner objects).
    pub spawn_rate: f32,
    /// Damage dealt per attack.
    pub damage: f32,
}

impl Default for EnemyComponent {
    fn default() -> Self {
        Self {
            health: 100.0,
            max_health: 100.0,
            speed: 3.0,
            spawn_rate: 1.0,
            damage: 10.0,
        }
    }
}

/// Soft-body / cloth kind. Picked from a dropdown in the inspector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SoftBodyKind {
    Cloth,
    Rope,
    Blob,
    /// Finite-element soft body.
    #[default]
    Fem,
}

/// Soft-body / cloth authoring record (item 40). The softbody crate
/// owns the simulation; this is the scene-side authoring record.
/// Rapier does not do soft bodies natively — see the softbody crate
/// for the honest implementation status.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SoftBodySpec {
    pub kind: SoftBodyKind,
    /// Density in kg/m^3 (water ~1000).
    pub density: f32,
    /// Stiffness 0.0..=1.0 (1.0 = rigid-ish).
    pub stiffness: f32,
    /// Optional mesh asset for the soft body, e.g. "models/cape.glb".
    pub mesh: Option<String>,
}

impl Default for SoftBodySpec {
    fn default() -> Self {
        Self {
            kind: SoftBodyKind::Fem,
            density: 1000.0,
            stiffness: 1.0,
            mesh: None,
        }
    }
}

/// Runtime play counters. This is NOT scene data and is NOT
/// serialized into the project/scene JSON: the play loop owns one
/// `PlayStats`, updates it as the game runs, and the AI playtester
/// driver (item 11) reads it. Deliberately no serde impls, so it
/// can never leak into a saved project by accident.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PlayStats {
    pub deaths: u32,
    pub damage_taken: f32,
    pub kills: u32,
    pub falls: u32,
}

impl PlayStats {
    pub fn record_death(&mut self) {
        self.deaths += 1;
    }

    pub fn record_damage(&mut self, amount: f32) {
        self.damage_taken += amount;
    }

    pub fn record_kill(&mut self) {
        self.kills += 1;
    }

    pub fn record_fall(&mut self) {
        self.falls += 1;
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GameObject {
    pub id: String,
    pub name: String,
    pub kind: ObjectKind,
    /// Asset path, e.g. "models/tree.glb" or "sprites/coin.png".
    pub asset: Option<String>,
    pub position: Vec3,
    pub rotation: Vec3,
    pub scale: Vec3,
    pub visible: bool,
    pub physics: PhysicsProps,
    pub behaviours: Behaviours,
    /// Some for Light objects; None for everything else.
    #[serde(default)]
    pub light: Option<Light>,
    /// Projection settings for Camera objects. Missing values on older project
    /// files remain valid and use `CameraSettings::default`.
    #[serde(default)]
    pub camera_settings: Option<CameraSettings>,
    #[serde(default)]
    pub material: Material,
    /// Automatic collision setup for this object (default on).
    #[serde(default)]
    pub auto_collider: AutoCollider,
    /// In-game cutscene video (item 35). None = no video.
    #[serde(default)]
    pub video: Option<VideoClip>,
    /// Enemy tuning values (item 12). None = not an enemy.
    #[serde(default)]
    pub enemy: Option<EnemyComponent>,
    /// Soft-body / cloth spec (item 40). None = rigid object.
    #[serde(default)]
    pub soft_body: Option<SoftBodySpec>,
}

impl GameObject {
    /// Enemy tuning values for this object: the attached component,
    /// or the `EnemyComponent` defaults when the object is not an
    /// enemy (item 12 apply path reads this, never the raw field).
    pub fn enemy_stats(&self) -> EnemyComponent {
        self.enemy.clone().unwrap_or_default()
    }

    pub fn sprite_2d(id: &str, name: &str, asset: &str) -> Self {
        Self {
            id: id.to_string(),
            name: name.to_string(),
            kind: ObjectKind::Sprite2d,
            asset: Some(asset.to_string()),
            position: Vec3::zero(),
            rotation: Vec3::zero(),
            scale: Vec3::new(1.0, 1.0, 1.0),
            visible: true,
            physics: PhysicsProps::default(),
            behaviours: Behaviours::default(),
            light: None,
            camera_settings: None,
            material: Material::default(),
            auto_collider: AutoCollider::default(),
            video: None,
            enemy: None,
            soft_body: None,
        }
    }

    pub fn model_3d(id: &str, name: &str, asset: &str) -> Self {
        Self {
            id: id.to_string(),
            name: name.to_string(),
            kind: ObjectKind::Model3d,
            asset: Some(asset.to_string()),
            position: Vec3::zero(),
            rotation: Vec3::zero(),
            scale: Vec3::new(1.0, 1.0, 1.0),
            visible: true,
            physics: PhysicsProps::default(),
            behaviours: Behaviours::default(),
            light: None,
            camera_settings: None,
            material: Material::default(),
            auto_collider: AutoCollider::default(),
            video: None,
            enemy: None,
            soft_body: None,
        }
    }

    pub fn light_object(id: &str, name: &str, light: Light) -> Self {
        Self {
            id: id.to_string(),
            name: name.to_string(),
            kind: ObjectKind::Light,
            asset: None,
            position: Vec3::zero(),
            rotation: Vec3::zero(),
            scale: Vec3::new(1.0, 1.0, 1.0),
            visible: true,
            physics: PhysicsProps::default(),
            behaviours: Behaviours::default(),
            light: Some(light),
            camera_settings: None,
            material: Material::default(),
            auto_collider: AutoCollider::default(),
            video: None,
            enemy: None,
            soft_body: None,
        }
    }
    pub fn camera_object(id: &str, name: &str) -> Self {
        Self {
            id: id.to_string(),
            name: name.to_string(),
            kind: ObjectKind::Camera,
            asset: None,
            position: Vec3::zero(),
            rotation: Vec3::zero(),
            scale: Vec3::new(1.0, 1.0, 1.0),
            visible: true,
            physics: PhysicsProps::default(),
            behaviours: Behaviours::default(),
            light: None,
            camera_settings: Some(CameraSettings::default()),
            material: Material::default(),
            auto_collider: AutoCollider::default(),
            video: None,
            enemy: None,
            soft_body: None,
        }
    }
}

/// One linear event row: When / If / Do. Every field is a dropdown
/// value in the editor; there are no wires and no node graph.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventRow {
    /// e.g. "on_collision", "on_key_press", "on_start", "every_frame"
    pub when: String,
    pub when_arg: Option<String>,
    /// e.g. "is_visible", "score_greater_than", "always"
    pub condition: String,
    pub condition_arg: Option<String>,
    /// e.g. "play_sound", "add_score", "destroy_object", "move_to"
    pub action: String,
    pub action_target: Option<String>,
    pub action_arg: Option<String>,
    pub enabled: bool,
}

impl EventRow {
    pub fn new(when: &str, condition: &str, action: &str) -> Self {
        Self {
            when: when.to_string(),
            when_arg: None,
            condition: condition.to_string(),
            condition_arg: None,
            action: action.to_string(),
            action_target: None,
            action_arg: None,
            enabled: true,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Scene {
    pub name: String,
    pub objects: Vec<GameObject>,
    pub events: Vec<EventRow>,
    /// Explicitly selected 3D camera object. `None` preserves the renderer's
    /// legacy default view; a selected id must match exactly one Camera.
    #[serde(default)]
    pub active_camera_id: Option<String>,
    /// Background colour as [r, g, b] 0.0-1.0.
    pub background: [f32; 3],
    /// Lighting quality override (dropdown). Auto = engine picks the
    /// highest tier the hardware supports. Serde-defaulted so older
    /// project JSON loads as Auto.
    #[serde(default)]
    pub lighting_quality: QualityMode,
    /// Frame generation mode (dropdown). Auto = engine picks the
    /// applicable option for the detected GPU, or off. Serde-defaulted.
    #[serde(default)]
    pub frame_gen: FrameGenMode,
    /// Respawn point for the player after a fall below the kill
    /// plane (Y = -10). `None` = no respawn (the old behaviour:
    /// the fall is recorded and the player stays where it fell).
    /// Serde-defaulted so older project JSON loads as None.
    #[serde(default)]
    pub respawn_point: Option<Vec3>,
}

/// Multiple dispatch registry (Julia/Mojo-style).
///
/// A handler is registered for a PAIR of types, e.g.
/// `(Shape::Sphere, Shape::Box)`. Dispatch looks the pair up;
/// there is no single-dispatch `self` receiver. The same registry
/// shape is reused for physics collisions, interactions and animation.
pub struct DispatchRegistry<T> {
    handlers: HashMap<(String, String), T>,
}

impl<T> Default for DispatchRegistry<T> {
    fn default() -> Self {
        Self {
            handlers: HashMap::new(),
        }
    }
}

impl<T> DispatchRegistry<T> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, a: &str, b: &str, handler: T) {
        let key = if a <= b {
            (a.to_string(), b.to_string())
        } else {
            (b.to_string(), a.to_string())
        };
        self.handlers.insert(key, handler);
    }

    pub fn dispatch(&self, a: &str, b: &str) -> Option<&T> {
        let key = if a <= b {
            (a.to_string(), b.to_string())
        } else {
            (b.to_string(), a.to_string())
        };
        self.handlers.get(&key)
    }

    pub fn len(&self) -> usize {
        self.handlers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.handlers.is_empty()
    }
}

/// Project file: GDevelop-JSON-compatible shape.
///
/// Native STANBEYOND Spark projects are JSON with `format: "stanbeyond-1"`
/// and a `gdevelopCompat` block so GDevelop can read the scene list,
/// objects and events. This is the v0.1 format; fields grow, the
/// top-level keys do not break.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub format: String,
    pub name: String,
    pub version: String,
    pub scenes: Vec<Scene>,
    /// Control bindings (actions -> inputs, per profile). Stored in the
    /// project JSON so they travel with the game. GDevelop-compatible:
    /// also mirrored into `gdevelop_compat` on save by the editor.
    #[serde(default)]
    pub input_bindings: input::InputMap,
    #[serde(default)]
    pub gdevelop_compat: serde_json::Value,
    /// Breakpoints per script, keyed by the script's path relative
    /// to the project's `scripts/` folder (e.g. `"hero.lua"`).
    /// Session-only editor state in v0.1 would lose them on reload;
    /// persisting them here means a breakpoint survives a
    /// save/load round-trip. Old project JSON without the field
    /// loads with an empty map (`#[serde(default)]`).
    #[serde(default)]
    pub script_breakpoints: HashMap<String, std::collections::BTreeSet<usize>>,
    /// Persisted debugger watches (script panel): watch expressions
    /// the user added, e.g. `"player.health"`. Serde-defaulted so
    /// old project JSON loads with no watches.
    #[serde(default)]
    pub script_watches: Vec<String>,
}

impl Project {
    pub fn new(name: &str) -> Self {
        Self {
            format: "stanbeyond-1".to_string(),
            name: name.to_string(),
            version: "0.1.0".to_string(),
            scenes: vec![Scene {
                name: "Main".to_string(),
                objects: vec![],
                events: vec![],
                active_camera_id: None,
                background: [0.1, 0.12, 0.18],
                lighting_quality: QualityMode::Auto,
                frame_gen: FrameGenMode::Auto,
                respawn_point: None,
            }],
            input_bindings: input::InputMap::default(),
            script_breakpoints: HashMap::new(),
            script_watches: Vec::new(),
            gdevelop_compat: serde_json::json!({
                "properties": { "name": name, "version": "5.0.0" },
                "layouts": [],
            }),
        }
    }

    pub fn to_json(&self) -> anyhow::Result<String> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    pub fn from_json(s: &str) -> anyhow::Result<Self> {
        Ok(serde_json::from_str(s)?)
    }
}

pub fn example_scene() -> Scene {
    let mut scene = Scene {
        name: "Main".to_string(),
        objects: vec![],
        events: vec![],
        active_camera_id: None,
        background: [0.1, 0.12, 0.18],
        lighting_quality: QualityMode::Auto,
        frame_gen: FrameGenMode::Auto,
        respawn_point: None,
    };
    let mut coin = GameObject::sprite_2d("obj-coin", "Coin", "sprites/coin.png");
    coin.position = Vec3::new(2.0, 1.0, 0.0);
    coin.physics.enabled = true;
    coin.physics.shape = Shape::Sphere;
    scene.objects.push(coin);
    let mut tree = GameObject::model_3d("obj-tree", "Oak Tree", "models/oak.glb");
    tree.position = Vec3::new(-3.0, 0.0, -2.0);
    tree.physics.enabled = true;
    tree.physics.is_static = true;
    tree.physics.shape = Shape::Mesh;
    scene.objects.push(tree);
    scene
        .events
        .push(EventRow::new("on_collision", "is_visible", "add_score"));
    scene
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatch_pair_lookup_is_symmetric() {
        let mut reg: DispatchRegistry<&str> = DispatchRegistry::new();
        reg.register("Sphere", "Box", "sphere_box");
        assert_eq!(reg.dispatch("Sphere", "Box"), Some(&"sphere_box"));
        assert_eq!(reg.dispatch("Box", "Sphere"), Some(&"sphere_box"));
        assert_eq!(reg.dispatch("Sphere", "Mesh"), None);
        assert_eq!(reg.len(), 1);
    }

    #[test]
    fn dispatch_pair_registration_canonicalizes_reverse_orientation() {
        let mut reg: DispatchRegistry<&str> = DispatchRegistry::new();
        reg.register("Sphere", "Box", "first");
        reg.register("Box", "Sphere", "second");
        assert_eq!(reg.dispatch("Sphere", "Box"), Some(&"second"));
        assert_eq!(reg.dispatch("Box", "Sphere"), Some(&"second"));
        assert_eq!(reg.len(), 1);
    }

    #[test]
    fn lighting_dispatch_resolves_light_by_material() {
        let mut reg: DispatchRegistry<&str> = DispatchRegistry::new();
        reg.register("Point", "Pbr", "point_pbr");
        reg.register("Directional", "Pbr", "directional_pbr");
        reg.register("Spot", "Pbr", "spot_pbr");
        reg.register("Point", "Unlit", "point_unlit");
        reg.register("Point", "Emissive", "point_emissive");
        let (a, b) = lighting_dispatch_key(LightType::Point, MaterialKind::Pbr);
        assert_eq!(reg.dispatch(&a, &b), Some(&"point_pbr"));
        let (a, b) = lighting_dispatch_key(LightType::Directional, MaterialKind::Pbr);
        assert_eq!(reg.dispatch(&a, &b), Some(&"directional_pbr"));
        let (a, b) = lighting_dispatch_key(LightType::Spot, MaterialKind::Emissive);
        assert_eq!(reg.dispatch(&a, &b), None);
    }

    #[test]
    fn light_object_round_trips_in_project_json() {
        let mut p = Project::new("Light Test");
        let sun = GameObject::light_object("obj-sun", "Sun", Light::directional(1.5));
        p.scenes[0].objects.push(sun);
        let json = p.to_json().unwrap();
        let back = Project::from_json(&json).unwrap();
        let obj = &back.scenes[0].objects[0];
        assert_eq!(obj.kind, ObjectKind::Light);
        let l = obj.light.as_ref().unwrap();
        assert_eq!(l.light_type, LightType::Directional);
        assert!((l.intensity - 1.5).abs() < f32::EPSILON);
        assert!(l.shadows);
    }

    #[test]
    fn selected_camera_settings_round_trip_and_legacy_json_defaults() {
        let mut project = Project::new("Camera Test");
        let mut camera = GameObject::camera_object("main-camera", "Main Camera");
        camera.camera_settings = Some(CameraSettings {
            projection: CameraProjection::Orthographic,
            vertical_fov_degrees: 68.0,
            orthographic_height: 24.0,
            near_plane: 0.2,
            far_plane: 250.0,
        });
        project.scenes[0].active_camera_id = Some(camera.id.clone());
        project.scenes[0].objects.push(camera);

        let round_trip = Project::from_json(&project.to_json().unwrap()).unwrap();
        assert_eq!(
            round_trip.scenes[0].active_camera_id.as_deref(),
            Some("main-camera")
        );
        assert_eq!(
            round_trip.scenes[0].objects[0].camera_settings,
            Some(CameraSettings {
                projection: CameraProjection::Orthographic,
                vertical_fov_degrees: 68.0,
                orthographic_height: 24.0,
                near_plane: 0.2,
                far_plane: 250.0,
            })
        );

        let mut old_json = serde_json::to_value(project).unwrap();
        let scene = old_json["scenes"][0].as_object_mut().unwrap();
        scene.remove("active_camera_id");
        scene["objects"][0]
            .as_object_mut()
            .unwrap()
            .remove("camera_settings");
        let old_project = Project::from_json(&old_json.to_string()).unwrap();
        assert_eq!(old_project.scenes[0].active_camera_id, None);
        assert_eq!(old_project.scenes[0].objects[0].camera_settings, None);

        let mut older_camera_json =
            serde_json::to_value(GameObject::camera_object("legacy-camera", "Legacy Camera"))
                .unwrap();
        older_camera_json["camera_settings"] = serde_json::json!({
            "vertical_fov_degrees": 60.0,
            "near_plane": 0.5,
            "far_plane": 500.0
        });
        let legacy_camera: GameObject = serde_json::from_value(older_camera_json).unwrap();
        assert_eq!(
            legacy_camera.camera_settings,
            Some(CameraSettings {
                projection: CameraProjection::Perspective,
                vertical_fov_degrees: 60.0,
                orthographic_height: 10.0,
                near_plane: 0.5,
                far_plane: 500.0,
            })
        );
    }

    #[test]
    fn auto_collider_picks_per_object_type() {
        // Flat 2D sprite -> 2D box.
        assert_eq!(
            pick_collider(ObjectKind::Sprite2d, None, false),
            ColliderKind::Box2d
        );
        // Plain box object -> Box.
        assert_eq!(
            pick_collider(ObjectKind::Box3d, None, false),
            ColliderKind::Box
        );
        // No mesh info -> safe Box fallback.
        assert_eq!(
            pick_collider(ObjectKind::Model3d, None, false),
            ColliderKind::Box
        );
        // Tall narrow mesh (character-like) -> Capsule.
        let character = MeshInfo {
            vertex_count: 500,
            triangle_count: 800,
            is_convex: true,
            is_terrain: false,
            extents: [0.6, 1.8, 0.6],
        };
        assert_eq!(
            pick_collider(ObjectKind::Model3d, Some(&character), false),
            ColliderKind::Capsule
        );
        // Near-spherical extents -> Sphere.
        let ball = MeshInfo {
            vertex_count: 300,
            triangle_count: 500,
            is_convex: true,
            is_terrain: false,
            extents: [1.0, 1.05, 0.95],
        };
        assert_eq!(
            pick_collider(ObjectKind::Model3d, Some(&ball), false),
            ColliderKind::Sphere
        );
        // Static concave mesh -> Trimesh; the same mesh dynamic ->
        // ConvexHull (never Trimesh for dynamic objects).
        let concave = MeshInfo {
            vertex_count: 2000,
            triangle_count: 4000,
            is_convex: false,
            is_terrain: false,
            extents: [3.0, 1.0, 3.0],
        };
        assert_eq!(
            pick_collider(ObjectKind::Model3d, Some(&concave), true),
            ColliderKind::Trimesh
        );
        assert_eq!(
            pick_collider(ObjectKind::Model3d, Some(&concave), false),
            ColliderKind::ConvexHull
        );
        // Terrain -> Heightfield.
        let terrain = MeshInfo {
            vertex_count: 10000,
            triangle_count: 19000,
            is_convex: false,
            is_terrain: true,
            extents: [50.0, 5.0, 50.0],
        };
        assert_eq!(
            pick_collider(ObjectKind::Model3d, Some(&terrain), true),
            ColliderKind::Heightfield
        );
    }

    #[test]
    fn auto_collider_manual_override_wins() {
        let mut ac = AutoCollider::default();
        assert!(ac.enabled);
        assert_eq!(ac.effective(), ColliderKind::Box);
        ac.picked = Some(ColliderKind::Sphere);
        assert_eq!(ac.effective(), ColliderKind::Sphere);
        ac.manual_override = Some(ColliderKind::Capsule);
        assert_eq!(ac.effective(), ColliderKind::Capsule);
    }

    #[test]
    fn frame_gen_auto_prefers_dlss_on_nvidia_else_fsr_else_off() {
        let nvidia = FrameGenCapability {
            vendor: GpuVendor::Nvidia,
            fsr_supported: true,
            dlss_supported: true,
        };
        assert_eq!(
            frame_gen_for_mode(FrameGenMode::Auto, nvidia),
            Some(FrameGenMode::Dlss)
        );
        let amd = FrameGenCapability {
            vendor: GpuVendor::Amd,
            fsr_supported: true,
            dlss_supported: false,
        };
        assert_eq!(
            frame_gen_for_mode(FrameGenMode::Auto, amd),
            Some(FrameGenMode::Fsr)
        );
        let none = FrameGenCapability::none(GpuVendor::Intel);
        assert_eq!(frame_gen_for_mode(FrameGenMode::Auto, none), None);
        assert_eq!(
            frame_gen_for_mode(FrameGenMode::Dlss, amd),
            None,
            "forced DLSS without support must fall back to off, never fake it"
        );
        assert_eq!(
            frame_gen_for_mode(FrameGenMode::Fsr, amd),
            Some(FrameGenMode::Fsr)
        );
        assert_eq!(frame_gen_for_mode(FrameGenMode::Off, nvidia), None);
    }

    #[test]
    fn tier_selection_falls_back_gracefully_without_rt() {
        // No RT hardware: every mode lands on raster.
        assert_eq!(
            tier_for_quality(QualityMode::Auto, false),
            LightingTier::RasterPbr
        );
        assert_eq!(
            tier_for_quality(QualityMode::FullPathTracing, false),
            LightingTier::RasterPbr
        );
        // RT hardware: Auto gives RT shadows/reflections; forced full
        // path tracing gives the top tier.
        assert_eq!(
            tier_for_quality(QualityMode::Auto, true),
            LightingTier::RayTracedShadowsReflections
        );
        assert_eq!(
            tier_for_quality(QualityMode::FullPathTracing, true),
            LightingTier::FullPathTracing
        );
        assert_eq!(
            tier_for_quality(QualityMode::Raster, true),
            LightingTier::RasterPbr
        );
    }

    #[test]
    fn tiered_dispatch_key_includes_tier() {
        let (a, b, c) = lighting_dispatch_key_for_tier(
            LightType::Point,
            MaterialKind::Pbr,
            LightingTier::RasterPbr,
        );
        assert_eq!(
            (a.as_str(), b.as_str(), c.as_str()),
            ("Point", "Pbr", "RasterPbr")
        );
        let (_, _, c) = lighting_dispatch_key_for_tier(
            LightType::Point,
            MaterialKind::Pbr,
            LightingTier::FullPathTracing,
        );
        assert_eq!(c.as_str(), "FullPathTracing");
    }

    #[test]
    fn project_json_round_trips() {
        let mut p = Project::new("Test Game");
        p.scenes[0] = example_scene();
        let json = p.to_json().unwrap();
        let back = Project::from_json(&json).unwrap();
        assert_eq!(back.name, "Test Game");
        // Breakpoints round-trip with the project, and old JSON
        // without the field still loads (empty map).
        let mut p2 = Project::new("BP Game");
        p2.script_breakpoints
            .entry("hero.lua".to_string())
            .or_default()
            .extend([2usize, 5]);
        let back2 = Project::from_json(&p2.to_json().unwrap()).unwrap();
        assert_eq!(
            back2.script_breakpoints.get("hero.lua").map(|b| b.len()),
            Some(2)
        );
        assert!(back2
            .script_breakpoints
            .get("hero.lua")
            .unwrap()
            .contains(&5));
        let old_json = serde_json::json!({
            "format": "stanbeyond-1",
            "name": "Old",
            "version": "0.1.0",
            "scenes": [],
        })
        .to_string();
        let old = Project::from_json(&old_json).unwrap();
        assert!(old.script_breakpoints.is_empty());
    }

    #[test]
    fn sprite_and_model_share_scene() {
        let s = example_scene();
        assert!(s.objects.iter().any(|o| o.kind == ObjectKind::Sprite2d));
        assert!(s.objects.iter().any(|o| o.kind == ObjectKind::Model3d));
    }

    #[test]
    fn old_project_json_without_new_fields_still_loads() {
        // Pre-Phase-2a project JSON: no video / enemy / soft_body on
        // objects, no script_watches on the project. All three
        // object fields must default to None, watches to empty.
        let old_json = serde_json::json!({
            "format": "stanbeyond-1",
            "name": "Old",
            "version": "0.1.0",
            "scenes": [{
                "name": "Main",
                "objects": [{
                    "id": "obj-coin",
                    "name": "Coin",
                    "kind": "sprite2d",
                    "asset": "sprites/coin.png",
                    "position": {"x": 0.0, "y": 0.0, "z": 0.0},
                    "rotation": {"x": 0.0, "y": 0.0, "z": 0.0},
                    "scale": {"x": 1.0, "y": 1.0, "z": 1.0},
                    "visible": true,
                    "physics": {
                        "enabled": false, "is_static": false,
                        "mass_kg": 1.0, "friction": 0.5,
                        "restitution": 0.0, "gravity_scale": 1.0,
                        "ccd": true, "shape": "box"
                    },
                    "behaviours": {
                        "platformer": false, "top_down_movement": false,
                        "draggable": false, "physics": false,
                        "tween": false, "pathfinding": false
                    },
                    "material": {
                        "kind": "pbr", "base_colour": [1.0, 1.0, 1.0],
                        "metallic": 0.0, "roughness": 0.8,
                        "emissive_strength": 0.0
                    },
                    "auto_collider": {
                        "enabled": true, "picked": null,
                        "manual_override": null
                    }
                }],
                "events": [],
                "background": [0.1, 0.12, 0.18],
                "lighting_quality": "auto",
                "frame_gen": "auto"
            }],
        })
        .to_string();
        let p = Project::from_json(&old_json).unwrap();
        let obj = &p.scenes[0].objects[0];
        assert_eq!(obj.video, None);
        assert_eq!(obj.enemy, None);
        assert_eq!(obj.soft_body, None);
        assert!(p.script_watches.is_empty());
        // And the defaults helper agrees with the missing component.
        assert_eq!(obj.enemy_stats(), EnemyComponent::default());
    }

    #[test]
    fn new_object_fields_round_trip() {
        let mut p = Project::new("Phase 2a");
        let mut obj = GameObject::model_3d("obj-cutscene", "Intro", "models/portal.glb");
        obj.video = Some(VideoClip {
            asset: "videos/intro.mp4".to_string(),
            autoplay: true,
            loop_play: false,
            volume: 0.75,
        });
        obj.enemy = Some(EnemyComponent {
            health: 50.0,
            max_health: 80.0,
            speed: 4.5,
            spawn_rate: 2.0,
            damage: 15.0,
        });
        obj.soft_body = Some(SoftBodySpec {
            kind: SoftBodyKind::Cloth,
            density: 500.0,
            stiffness: 0.4,
            mesh: Some("models/cape.glb".to_string()),
        });
        p.scenes[0].objects.push(obj);
        p.script_watches = vec!["player.health".to_string(), "score".to_string()];

        let back = Project::from_json(&p.to_json().unwrap()).unwrap();
        let obj = &back.scenes[0].objects[0];
        let video = obj.video.as_ref().unwrap();
        assert_eq!(video.asset, "videos/intro.mp4");
        assert!(video.autoplay);
        assert!(!video.loop_play);
        assert!((video.volume - 0.75).abs() < f32::EPSILON);
        let enemy = obj.enemy.as_ref().unwrap();
        assert_eq!(*enemy, EnemyComponent {
            health: 50.0,
            max_health: 80.0,
            speed: 4.5,
            spawn_rate: 2.0,
            damage: 15.0,
        });
        let soft = obj.soft_body.as_ref().unwrap();
        assert_eq!(soft.kind, SoftBodyKind::Cloth);
        assert!((soft.density - 500.0).abs() < f32::EPSILON);
        assert!((soft.stiffness - 0.4).abs() < f32::EPSILON);
        assert_eq!(soft.mesh.as_deref(), Some("models/cape.glb"));
        assert_eq!(
            back.script_watches,
            vec!["player.health".to_string(), "score".to_string()]
        );
    }

    #[test]
    fn component_defaults_match_spec() {
        assert_eq!(
            VideoClip::default(),
            VideoClip {
                asset: String::new(),
                autoplay: false,
                loop_play: false,
                volume: 1.0,
            }
        );
        // Matches enemy-ai Enemy::new where the field exists there.
        assert_eq!(
            EnemyComponent::default(),
            EnemyComponent {
                health: 100.0,
                max_health: 100.0,
                speed: 3.0,
                spawn_rate: 1.0,
                damage: 10.0,
            }
        );
        assert_eq!(
            SoftBodySpec::default(),
            SoftBodySpec {
                kind: SoftBodyKind::Fem,
                density: 1000.0,
                stiffness: 1.0,
                mesh: None,
            }
        );
        // Partial JSON fills only the given fields, rest default.
        let partial: VideoClip =
            serde_json::from_str(r#"{"asset": "videos/x.mp4"}"#).unwrap();
        assert!(!partial.autoplay);
        assert!(!partial.loop_play);
        assert!((partial.volume - 1.0).abs() < f32::EPSILON);
        let partial: EnemyComponent =
            serde_json::from_str(r#"{"health": 25.0}"#).unwrap();
        assert!((partial.max_health - 100.0).abs() < f32::EPSILON);
        assert!((partial.speed - 3.0).abs() < f32::EPSILON);
        assert!((partial.spawn_rate - 1.0).abs() < f32::EPSILON);
        assert!((partial.damage - 10.0).abs() < f32::EPSILON);
        let partial: SoftBodySpec =
            serde_json::from_str(r#"{"kind": "rope"}"#).unwrap();
        assert_eq!(partial.kind, SoftBodyKind::Rope);
        assert!((partial.density - 1000.0).abs() < f32::EPSILON);
        assert!((partial.stiffness - 1.0).abs() < f32::EPSILON);
        assert_eq!(partial.mesh, None);
    }

    #[test]
    fn enemy_stats_returns_component_or_defaults() {
        let plain = GameObject::sprite_2d("obj-coin", "Coin", "sprites/coin.png");
        assert_eq!(plain.enemy_stats(), EnemyComponent::default());
        let mut foe = GameObject::model_3d("obj-goblin", "Goblin", "models/goblin.glb");
        foe.enemy = Some(EnemyComponent {
            health: 40.0,
            ..EnemyComponent::default()
        });
        assert!((foe.enemy_stats().health - 40.0).abs() < f32::EPSILON);
        assert!((foe.enemy_stats().speed - 3.0).abs() < f32::EPSILON);
    }

    #[test]
    fn play_stats_counters_accumulate() {
        let mut stats = PlayStats::default();
        assert_eq!(stats.deaths, 0);
        assert_eq!(stats.damage_taken, 0.0);
        assert_eq!(stats.kills, 0);
        assert_eq!(stats.falls, 0);
        stats.record_death();
        stats.record_death();
        stats.record_damage(12.5);
        stats.record_damage(7.5);
        stats.record_kill();
        stats.record_fall();
        assert_eq!(stats.deaths, 2);
        assert!((stats.damage_taken - 20.0).abs() < f32::EPSILON);
        assert_eq!(stats.kills, 1);
        assert_eq!(stats.falls, 1);
    }

    #[test]
    fn respawn_point_defaults_to_none() {
        // Plain default, Project::new's Main scene, and the example
        // scene all start with no respawn point: falls keep the old
        // behaviour (recorded, no teleport) until one is set.
        assert_eq!(Scene::default().respawn_point, None);
        assert_eq!(Project::new("Respawn Test").scenes[0].respawn_point, None);
        assert_eq!(example_scene().respawn_point, None);
    }

    #[test]
    fn respawn_point_round_trips_in_project_json() {
        let mut p = Project::new("Respawn Test");
        p.scenes[0].respawn_point = Some(Vec3::new(1.0, 2.0, 3.0));
        let json = p.to_json().unwrap();
        assert!(json.contains("respawn_point"));
        let back = Project::from_json(&json).unwrap();
        assert_eq!(
            back.scenes[0].respawn_point,
            Some(Vec3::new(1.0, 2.0, 3.0))
        );
        // Clearing it round-trips as an explicit null.
        p.scenes[0].respawn_point = None;
        let back = Project::from_json(&p.to_json().unwrap()).unwrap();
        assert_eq!(back.scenes[0].respawn_point, None);
    }

    #[test]
    fn respawn_point_missing_in_old_json_loads_as_none() {
        // Pre-C6 project JSON: no respawn_point key on the scene.
        // It must still load, with the field defaulting to None.
        let old_json = serde_json::json!({
            "format": "stanbeyond-1",
            "name": "Old",
            "version": "0.1.0",
            "scenes": [{
                "name": "Main",
                "objects": [],
                "events": [],
                "background": [0.1, 0.12, 0.18],
                "lighting_quality": "auto",
                "frame_gen": "auto"
            }],
        })
        .to_string();
        let p = Project::from_json(&old_json).unwrap();
        assert_eq!(p.scenes[0].respawn_point, None);
        // A scene literal without the key deserializes the same way.
        let scene_json = r#"{
            "name": "Main", "objects": [], "events": [],
            "background": [0.1, 0.12, 0.18],
            "lighting_quality": "auto", "frame_gen": "auto"
        }"#;
        let scene: Scene = serde_json::from_str(scene_json).unwrap();
        assert_eq!(scene.respawn_point, None);
    }
}
