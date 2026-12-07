//! Play-loop seams (Phase 2b).
//!
//! The ~29 model-only crates have no Play-loop entry point; this
//! module is the one per-tick call that drives them. The play loop
//! (app `PlaySession`) calls [`tick_play_seams`] once per fixed tick
//! and [`tick_video`] once per rendered frame; the renderer's upload
//! calls for video frames and deformed soft-body surfaces go through
//! the thin wrappers [`present_video_frame`] /
//! [`present_deformed_surface`] so the play loop has one line each.
//!
//! What each system does per tick:
//!
//! | System | Per-tick work | Hook lives in |
//! |---|---|---|
//! | anim-state | `AnimController::step` per animated object | anim-state crate |
//! | destructible | collision-derived impacts -> fracture, prop removed, pieces spawned | destructible crate (`DestructibleRuntime`) |
//! | adaptive-music | `Mixer::update` with the gameplay state | adaptive-music crate |
//! | touch-controls | drain `TouchActionEvent`s — **only while a touch session exists** (`input.touch_active`); raw touch down/move/up are fed by the UI layer, not the tick | touch-controls crate |
//! | particles | `Emitter::step`, `SpriteAnimation::step`, `SkeletalAnimation::step` | particles crate |
//! | postfx | `evaluate_frame` (global chain + volumes at the camera) — the report is the ordered effect list; the renderer applies it | postfx crate |
//! | lod | distance-based level selection per registered model | lod crate |
//! | environment | `EnvironmentState::step` (time of day + ocean clock) | environment crate (`EnvironmentState`, added Phase 2b) |
//! | spatial-audio | `spatial_mix` per source (volume/pan + reverb zone) | spatial-audio crate |
//! | spine | `SpinePlayer::step` per skeletal object | spine crate (`SpinePlayer`, added Phase 2b) |
//! | rich-text | **nothing per tick** — text layout (`rich_text::layout`) is pure and computed on demand by the dialogue/HUD systems when text changes; there is no per-frame state to advance | — |
//! | origin | `OriginManager::update`; on rebase the scene's f32 positions shift by the offset | origin crate |
//! | terrain-stream + world-streaming | `StreamingScheduler::update` at the player position (terrain tiles via `TerrainChunkLoader`) | world-streaming + terrain-stream crates |
//! | regions | region load on entry / unload when the player is far | regions crate |
//! | navmesh | `PathFollower::advance` per object with an active path; positions written back into the scene | navmesh crate |
//! | video | `VideoPlaybackSession::step` per session; latest frame returned for the renderer upload | video crate (+ renderer `render_presented_with_video`) |
//! | soft-body / cloth | build from the scene spec via `softbody::seam::build_from_spec`; Verlet (Cloth/Rope) stepped per tick through `PhysicsWorld::step_verlet_with_two_way_contacts`, FEM (Blob/Fem) stepped inside `PhysicsWorld::step_tick` already — this seam only hands their deformed surface to the renderer | softbody crate (`seam` module) + physics crate |
//!
//! Registration: the play loop (or editor, at Play start) registers
//! objects into a [`PlaySeamsState`] — anim controllers, emitters,
//! LOD models, spine players, destructible props, navmesh, music set,
//! postfx chain/volumes, audio sources, regions, cloth, video
//! sessions. A system with nothing registered costs nothing that tick
//! (except streaming/environment/postfx, which run from their own
//! state). Population NPC walking is NOT driven here: the population
//! crate owns NPC schedules/tick-scaling, and this seam only walks
//! scene objects with an active navmesh path registered via
//! [`PlaySeamsState::request_path`].
//!
//! Known gaps (for the coordinator / owning workers, not hidden):
//!
//! * `PhysicsWorld` has no rigid-body removal API, so a fractured
//!   prop's physics body stays in the world after its scene object is
//!   removed (a ghost collider). The fracture is reported in
//!   [`PlaySeamsReport::fractures`] so the loop can rebuild the world
//!   or drop the body once a remove API lands.
//! * `PhysicsWorld::add_soft_body_from_spec` (named in the Phase 2b
//!   brief) does not exist yet — the softbody worker's `seam.rs`
//!   documents it as a to-be-added physics method, with
//!   `build_from_spec` as the constructor. This seam does the
//!   equivalent inline in
//!   [`PlaySeamsState::register_soft_body`]: Fem/Blob bodies go in
//!   through the existing `PhysicsWorld::add_tetrahedral_body`, and
//!   Verlet (Cloth/Rope) instances are stored here and stepped
//!   through `step_verlet_with_two_way_contacts`. Once physics gains
//!   `add_soft_body_from_spec`, `register_soft_body` should delegate
//!   to it. (Also note: that seam doc writes `world.gravity()` —
//!   gravity is the pub field `PhysicsWorld::gravity`, not a method.)
//! * `VideoPlaybackSession` has no `advance` method (brief name); the
//!   real per-frame advance is `VideoPlaybackSession::step(dt)`.
//! * `rich-text` has no per-tick hook by design (see the table).

use adaptive_music::{GameplayState, Mixer, MixerOutput, MusicError, MusicSet};
use anim_state::{AnimContext, AnimController, StepOutcome};
use destructible::{DestructibleError, DestructibleRuntime, FractureEvent, Impact, Prop};
use engine_core::events::CollisionEvent;
use engine_core::{GameObject, ObjectKind, Scene, SoftBodySpec, Vec3};
use environment::{EnvironmentFrame, EnvironmentPreset, EnvironmentState, Weather};
use lod::LodModel;
use navmesh::{NavMesh, NavmeshError, PathFollower, Vec2 as NavVec2};
use origin::{OriginManager, WorldPos};
use particles::{BonePose, Emitter, EmitterParams, SkeletalAnimation, SpriteAnimation};
use physics::PhysicsWorld;
use postfx::{evaluate_frame, EffectChain, FrameEffectReport, FrameStats, PostVolume};
use regions::{load_region, unload_region, Region, RegionError, RegionManager};
use softbody::seam::{build_from_spec, SoftBodyInstance, SoftBodyStepParams};
use softbody::DeformedSurfaceMesh;
use spatial_audio::{Listener, ReverbZone, SoundSource, SpatialMix, spatial_mix};
use spine::SpinePlayer;
use std::collections::{HashMap, HashSet};
use terrain_stream::TerrainChunkLoader;
use touch_controls::{TouchActionEvent, TouchLayout, TouchState};
use video::{VideoDecoder, VideoError, VideoFrame, VideoPlaybackSession};
use world_streaming::{ChunkId, ChunkLoader, FrameStats as StreamFrameStats, StreamingScheduler};

/// Fixed physics tick, seconds. Matches `PLAY_TIMESTEP` in app.
pub const PLAY_SEAMS_TIMESTEP: f32 = 1.0 / 60.0;

/// Contact sphere radius (metres) for Verlet soft-body particles in
/// the two-way contact step.
pub const SOFT_BODY_PARTICLE_RADIUS: f32 = 0.05;

/// Per-tick inputs to [`tick_play_seams`]. Everything has a
/// default (player/camera at the origin, Explore music, no
/// collisions, no touch) so a headless caller fills in only what
/// it has.
pub struct PlaySeamsInput {
    /// Frame time in seconds (fixed 1/60 in play; clamped to
    /// (0, 0.1] for the soft-body solver, 0 when invalid).
    pub dt: f32,
    /// Player world position (x, z) in metres — drives streaming,
    /// regions, origin rebase and the audio listener.
    pub player_position: [f64; 2],
    /// Player height (y) in metres, for the audio listener and the
    /// origin check.
    pub player_height: f32,
    /// Camera position for LOD selection and postfx volumes.
    pub camera_position: [f32; 3],
    /// Camera speed in m/s (motion-blur gating).
    pub camera_speed: f32,
    /// Mean scene luminance 0..1 (bloom gating).
    pub avg_luminance: f32,
    /// Focus distance in metres (depth-of-field focus override).
    pub focus_distance: f32,
    /// Current gameplay state for adaptive music.
    pub gameplay_state: GameplayState,
    /// True while a touch session is active (Android / touch
    /// export). Touch controls are only driven then.
    pub touch_active: bool,
    /// Jump pressed this tick (anim-state input).
    pub jump_pressed: bool,
    /// Named game flags for anim-state `flag_set` conditions.
    pub flags: HashMap<String, String>,
    /// Listener facing direction (need not be normalised).
    pub listener_forward: [f32; 3],
    /// Collision pairs since the last tick (physics
    /// `CollisionEventInfo` mapped to [`CollisionEvent`] by id).
    /// Drives destructible impacts only.
    pub collisions: Vec<CollisionEvent>,
}

impl Default for PlaySeamsInput {
    fn default() -> Self {
        Self {
            dt: PLAY_SEAMS_TIMESTEP,
            player_position: [0.0, 0.0],
            player_height: 0.0,
            camera_position: [0.0, 0.0, 0.0],
            camera_speed: 0.0,
            avg_luminance: 0.5,
            focus_distance: 5.0,
            gameplay_state: GameplayState::Explore,
            touch_active: false,
            jump_pressed: false,
            flags: HashMap::new(),
            listener_forward: [0.0, 0.0, -1.0],
            collisions: Vec::new(),
        }
    }
}

/// Everything one [`tick_play_seams`] call produced, for the play
/// loop / renderer / profiler to consume.
pub struct PlaySeamsReport {
    /// Anim outcomes per stepped object id (all stepped, not just
    /// transitions — check `outcome.transitioned`).
    pub anim_outcomes: Vec<(String, StepOutcome)>,
    /// Props that fractured this tick.
    pub fractures: Vec<FractureEvent>,
    /// Piece objects spawned into the scene by fractures.
    pub fractured_pieces_spawned: usize,
    /// Music mixer output this tick (`None` when no music set).
    pub music: Option<MixerOutput>,
    /// Touch action events drained this tick (empty unless a touch
    /// session is active).
    pub touch_events: Vec<TouchActionEvent>,
    /// Ordered postfx effect list for this frame.
    pub postfx: FrameEffectReport,
    /// LOD selection per object id that has a registered model:
    /// the chosen level's mesh asset.
    pub lod_selection: HashMap<String, String>,
    /// Environment values for this frame.
    pub environment: EnvironmentFrame,
    /// Spatial mix per audio source name.
    pub spatial_mixes: Vec<(String, SpatialMix)>,
    /// Bone poses per spine object id.
    pub spine_poses: HashMap<String, Vec<BonePose>>,
    /// New origin after a rebase this tick (`None` when no rebase).
    pub origin_rebased_to: Option<WorldPos>,
    /// Streaming frame stats (loaded / unloaded / deferred / failed).
    pub streaming: StreamFrameStats,
    /// Chunks that became loaded this tick.
    pub streaming_loaded_now: Vec<ChunkId>,
    /// Object ids whose navmesh path reached its goal this tick.
    pub paths_finished: Vec<String>,
    /// Soft-body step failures: (object id, error).
    pub soft_body_errors: Vec<(String, String)>,
    /// Latest video frame per session (empty when no session has a
    /// frame yet). Hand to [`present_video_frame`].
    pub video_frames: Vec<VideoFrame>,
    /// Video session step failures, in session order.
    pub video_errors: Vec<String>,
}

/// All per-tick runtime state for the seams. Build with
/// [`PlaySeamsState::new`] and register what the scene uses; systems
/// with nothing registered are skipped. `scene` / `world` stay owned
/// by the play loop and are passed to [`tick_play_seams`] each tick.
pub struct PlaySeamsState {
    anim_controllers: HashMap<String, AnimController>,
    destructible: DestructibleRuntime,
    music: Option<Mixer>,
    touch: Option<TouchState>,
    emitters: HashMap<String, Emitter>,
    sprite_anims: HashMap<String, SpriteAnimation>,
    skeletal_anims: HashMap<String, SkeletalAnimation>,
    postfx_chain: EffectChain,
    postfx_volumes: Vec<PostVolume>,
    lod_models: HashMap<String, LodModel>,
    environment: EnvironmentState,
    audio_sources: Vec<SoundSource>,
    audio_zones: Vec<ReverbZone>,
    spine_players: HashMap<String, SpinePlayer>,
    origin: OriginManager,
    streaming: StreamingScheduler,
    chunk_loader: Box<dyn ChunkLoader>,
    regions: RegionManager,
    loaded_regions: HashSet<String>,
    navmesh: Option<NavMesh>,
    paths: HashMap<String, PathFollower>,
    /// Verlet soft bodies (Cloth/Rope instances built from the
    /// scene spec), with their spec for per-tick step params.
    /// Fem/Blob instances are NOT stored here — they are moved into
    /// the physics world at registration (see `fem_body_ids`).
    soft_bodies: HashMap<String, (SoftBodyInstance, SoftBodySpec)>,
    /// FEM soft-body ids, for the deformed-surface handoff (see
    /// [`deformed_surfaces`]). FEM bodies themselves live in the
    /// physics world and are stepped by its tick.
    fem_body_ids: HashSet<String>,
    video_sessions: Vec<Box<dyn VideoSession>>,
    last_music: Option<MixerOutput>,
    last_postfx: Option<FrameEffectReport>,
    last_environment: Option<EnvironmentFrame>,
}

impl PlaySeamsState {
    /// Empty state: sunny-day environment, default streaming
    /// scheduler + terrain loader, no music / touch / navmesh.
    pub fn new() -> Self {
        Self {
            anim_controllers: HashMap::new(),
            destructible: DestructibleRuntime::new(),
            music: None,
            touch: None,
            emitters: HashMap::new(),
            sprite_anims: HashMap::new(),
            skeletal_anims: HashMap::new(),
            postfx_chain: EffectChain::new(),
            postfx_volumes: Vec::new(),
            lod_models: HashMap::new(),
            environment: EnvironmentState::from_preset(EnvironmentPreset::sunny_day()),
            audio_sources: Vec::new(),
            audio_zones: Vec::new(),
            spine_players: HashMap::new(),
            origin: OriginManager::with_defaults(),
            streaming: StreamingScheduler::with_defaults(),
            chunk_loader: Box::new(TerrainChunkLoader::new(0)),
            regions: RegionManager::new(),
            loaded_regions: HashSet::new(),
            navmesh: None,
            paths: HashMap::new(),
            soft_bodies: HashMap::new(),
            fem_body_ids: HashSet::new(),
            video_sessions: Vec::new(),
            last_music: None,
            last_postfx: None,
            last_environment: None,
        }
    }

    // -- registration -------------------------------------------------

    /// Register an animation state machine for a scene object id.
    pub fn register_anim_controller(
        &mut self,
        object_id: impl Into<String>,
        controller: AnimController,
    ) {
        self.anim_controllers.insert(object_id.into(), controller);
    }

    /// Register a destructible prop (fracture-checked per tick).
    pub fn register_destructible_prop(&mut self, prop: Prop) -> Result<(), DestructibleError> {
        self.destructible.register(prop)
    }

    /// Remove a destructible prop from the registry.
    pub fn remove_destructible_prop(&mut self, name: &str) -> Option<Prop> {
        self.destructible.remove(name)
    }

    /// Install the adaptive-music set (replaces any previous set).
    pub fn set_music_set(&mut self, set: MusicSet) -> Result<(), MusicError> {
        self.music = Some(Mixer::new(set)?);
        Ok(())
    }

    /// Build the on-screen touch layout from a binding profile and
    /// open a touch session. Touch events are only drained while
    /// the session exists; call [`clear_touch`](Self::clear_touch)
    /// when the touch session ends.
    pub fn set_touch_layout(&mut self, layout: TouchLayout) {
        self.touch = Some(TouchState::new(layout));
    }

    /// Direct access to the live touch state (the UI layer feeds
    /// raw touch down/move/up into it).
    pub fn touch_mut(&mut self) -> Option<&mut TouchState> {
        self.touch.as_mut()
    }

    /// Close the touch session (touch controls stop being driven).
    pub fn clear_touch(&mut self) {
        self.touch = None;
    }

    /// Register a particle emitter for a scene object id.
    pub fn register_emitter(&mut self, object_id: impl Into<String>, emitter: Emitter) {
        self.emitters.insert(object_id.into(), emitter);
    }

    /// Convenience: build + register an emitter from params.
    pub fn register_emitter_params(&mut self, object_id: impl Into<String>, params: EmitterParams) {
        self.emitters
            .insert(object_id.into(), Emitter::new(params));
    }

    /// Register a sprite animation for a scene object id.
    pub fn register_sprite_animation(
        &mut self,
        object_id: impl Into<String>,
        anim: SpriteAnimation,
    ) {
        self.sprite_anims.insert(object_id.into(), anim);
    }

    /// Register a skeletal (GLB) animation for a scene object id.
    pub fn register_skeletal_animation(
        &mut self,
        object_id: impl Into<String>,
        anim: SkeletalAnimation,
    ) {
        self.skeletal_anims.insert(object_id.into(), anim);
    }

    /// Replace the global postfx chain.
    pub fn set_postfx_chain(&mut self, chain: EffectChain) {
        self.postfx_chain = chain;
    }

    /// Add a postfx volume (applies inside its region).
    pub fn add_postfx_volume(&mut self, volume: PostVolume) {
        self.postfx_volumes.push(volume);
    }

    /// Register an LOD model, keyed by its `model_id`. The tick
    /// looks it up by scene-object id first, then by the object's
    /// asset path.
    pub fn register_lod_model(&mut self, model: LodModel) {
        self.lod_models.insert(model.model_id.clone(), model);
    }

    /// Replace the environment state (preset / time of day / weather).
    pub fn set_environment(&mut self, state: EnvironmentState) {
        self.environment = state;
    }

    /// Swap the weather (e.g. from a quest / dialogue cue).
    pub fn set_weather(&mut self, weather: Weather) {
        self.environment.set_weather(weather);
    }

    /// Add a positional audio source.
    pub fn add_audio_source(&mut self, source: SoundSource) {
        self.audio_sources.push(source);
    }

    /// Add a reverb zone.
    pub fn add_reverb_zone(&mut self, zone: ReverbZone) {
        self.audio_zones.push(zone);
    }

    /// Register a Spine player for a scene object id.
    pub fn register_spine_player(
        &mut self,
        object_id: impl Into<String>,
        player: SpinePlayer,
    ) {
        self.spine_players.insert(object_id.into(), player);
    }

    /// Install the navmesh scene objects walk on.
    pub fn set_navmesh(&mut self, mesh: NavMesh) {
        self.navmesh = Some(mesh);
    }

    /// Request a path for a scene object: A* from the object's
    /// current (x, z) to `goal`, walked at the object's enemy speed
    /// (or 3.0 m/s when it has none). Overwrites any active path
    /// for the object. `Err` when there is no navmesh or the goal
    /// cannot be reached.
    pub fn request_path(
        &mut self,
        scene: &Scene,
        object_id: &str,
        goal: [f32; 2],
    ) -> Result<(), NavmeshError> {
        let mesh = self
            .navmesh
            .as_ref()
            .ok_or_else(|| NavmeshError::InvalidMesh("no navmesh installed".to_string()))?;
        let obj = scene
            .objects
            .iter()
            .find(|obj| obj.id == object_id)
            .ok_or_else(|| NavmeshError::InvalidMesh(format!("unknown object '{object_id}'")))?;
        let start = NavVec2::new(obj.position.x, obj.position.z);
        let waypoints = mesh.find_path(start, NavVec2::new(goal[0], goal[1]))?;
        let speed = obj.enemy_stats().speed;
        self.paths.insert(
            object_id.to_string(),
            PathFollower::new(start, waypoints, speed),
        );
        Ok(())
    }

    /// Cancel an object's active path, if any.
    pub fn cancel_path(&mut self, object_id: &str) -> bool {
        self.paths.remove(object_id).is_some()
    }

    /// True when the object has an active (unfinished) path.
    pub fn has_path(&self, object_id: &str) -> bool {
        self.paths
            .get(object_id)
            .is_some_and(|follower| !follower.reached_goal())
    }

    /// Register a soft body from a scene object's `soft_body` spec.
    /// Builds the runnable instance with `softbody::seam::build_from_spec`
    /// (no mesh asset in v0.1 — `mesh: None`, so Fem falls back to a
    /// unit cube and Blob to a 0.5 m sphere; see that function's docs).
    /// Fem/Blob bodies are moved into the physics world (stepped by
    /// its tick) and only their id is kept, for the deformed-surface
    /// handoff; Cloth/Rope Verlet instances are stored here and
    /// stepped by [`tick_play_seams`] through
    /// `PhysicsWorld::step_verlet_with_two_way_contacts`.
    ///
    /// This is the inline equivalent of the
    /// `PhysicsWorld::add_soft_body_from_spec` the softbody worker's
    /// `seam.rs` specifies for the physics crate; once that method
    /// exists, this should delegate to it.
    pub fn register_soft_body(
        &mut self,
        world: &mut PhysicsWorld,
        object_id: impl Into<String>,
        spec: &SoftBodySpec,
        origin: [f32; 3],
    ) -> Result<(), String> {
        let object_id = object_id.into();
        let instance = build_from_spec(spec, origin, None).map_err(|error| error.to_string())?;
        match instance {
            SoftBodyInstance::Fem(body) | SoftBodyInstance::Blob(body) => {
                world.add_tetrahedral_body(&object_id, body)?;
                self.fem_body_ids.insert(object_id);
                Ok(())
            }
            SoftBodyInstance::Cloth(_) | SoftBodyInstance::Rope(_) => {
                self.soft_bodies
                    .insert(object_id, (instance, spec.clone()));
                Ok(())
            }
        }
    }

    /// Register an FEM soft-body id for the deformed-surface
    /// handoff (see [`deformed_surfaces`]). The body itself must
    /// already be in the physics world (via
    /// `PhysicsWorld::add_tetrahedral_body`); FEM bodies are stepped
    /// by the physics tick, not by this seam.
    pub fn register_fem_body(&mut self, id: impl Into<String>) {
        self.fem_body_ids.insert(id.into());
    }

    /// Replace the chunk loader (terrain generation is the default).
    pub fn set_chunk_loader(&mut self, loader: Box<dyn ChunkLoader>) {
        self.chunk_loader = loader;
    }

    /// Add a world region (loaded on player entry, unloaded when
    /// the player is far).
    pub fn add_region(&mut self, region: Region) -> Result<(), RegionError> {
        self.regions.add_region(region)
    }

    /// Register a video session (built by the play loop from a
    /// `VideoPlayer` + decoder). Sessions are stepped by
    /// [`tick_play_seams`] / [`tick_video`].
    pub fn register_video_session(&mut self, session: Box<dyn VideoSession>) {
        self.video_sessions.push(session);
    }

    /// Last music mixer output (also in the tick report).
    pub fn last_music(&self) -> Option<&MixerOutput> {
        self.last_music.as_ref()
    }

    /// Last postfx frame report (also in the tick report).
    pub fn last_postfx(&self) -> Option<&FrameEffectReport> {
        self.last_postfx.as_ref()
    }

    /// Last environment frame (also in the tick report).
    pub fn last_environment(&self) -> Option<&EnvironmentFrame> {
        self.last_environment.as_ref()
    }

    /// Current origin (for the renderer / debug overlay).
    pub fn origin(&self) -> WorldPos {
        self.origin.origin()
    }

    /// Currently loaded chunk ids.
    pub fn loaded_chunks(&self) -> Vec<ChunkId> {
        self.streaming.loaded_chunks()
    }
}

/// One per-tick call driving every registered seam system. Call
/// after the physics step + scene sync, once per fixed tick, with
/// the session's tick inputs. The scene is mutated in place:
/// navmesh followers write positions back, fractured props are
/// removed and their pieces spawned as objects, and an origin
/// rebase shifts every object's position by the offset.
pub fn tick_play_seams(
    state: &mut PlaySeamsState,
    scene: &mut Scene,
    world: &mut PhysicsWorld,
    input: &PlaySeamsInput,
) -> PlaySeamsReport {
    let dt = if input.dt.is_finite() && input.dt > 0.0 {
        input.dt
    } else {
        0.0
    };

    // -- anim-state: one step per registered controller ------------
    let mut anim_outcomes = Vec::new();
    for (id, controller) in state.anim_controllers.iter_mut() {
        let speed = world
            .velocity_of(id)
            .map(|v| (v.x * v.x + v.y * v.y + v.z * v.z).sqrt())
            .unwrap_or(0.0);
        let grounded = world.is_grounded(id).unwrap_or(true);
        let ctx = AnimContext {
            speed,
            jump_pressed: input.jump_pressed,
            grounded,
            flags: input.flags.clone(),
        };
        let outcome = controller.step(&ctx, dt);
        anim_outcomes.push((id.clone(), outcome));
    }

    // -- destructible: collisions -> impacts -> fractures ----------
    let fractures = check_destructible(state, scene, world, &input.collisions);
    let mut fractured_pieces_spawned = 0usize;
    for event in &fractures {
        // Remove the prop's scene object (by name, then id) and
        // spawn one box object per piece with a physics body.
        let removed = scene
            .objects
            .iter()
            .position(|obj| obj.name == event.prop_name || obj.id == event.prop_name)
            .map(|index| scene.objects.remove(index));
        if let Some(prop_obj) = removed {
            for piece in &event.pieces {
                let piece_obj = GameObject {
                    id: format!("{}-piece-{}", prop_obj.id, piece.id),
                    name: format!("{} piece {}", prop_obj.name, piece.id),
                    kind: ObjectKind::Box3d,
                    asset: None,
                    position: Vec3::new(piece.center[0], piece.center[1], piece.center[2]),
                    rotation: Vec3::zero(),
                    scale: Vec3::new(
                        piece.half_extents[0],
                        piece.half_extents[1],
                        piece.half_extents[2],
                    ),
                    visible: true,
                    physics: {
                        let mut p = engine_core::PhysicsProps::default();
                        p.enabled = true;
                        p.mass_kg = piece.mass_fraction.max(0.01);
                        p.shape = engine_core::Shape::Box;
                        p
                    },
                    behaviours: engine_core::Behaviours::default(),
                    light: None,
                    camera_settings: None,
                    material: engine_core::Material::default(),
                    auto_collider: engine_core::AutoCollider::default(),
                    video: None,
                    enemy: None,
                    soft_body: None,
                };
                // Best effort: a piece that cannot join the physics
                // world still renders as a static box.
                let _ = world.add_object(&piece_obj);
                scene.objects.push(piece_obj);
                fractured_pieces_spawned += 1;
            }
        }
    }

    // -- adaptive music --------------------------------------------
    let music = state
        .music
        .as_mut()
        .map(|mixer| mixer.update(input.gameplay_state, dt));
    state.last_music = music.clone();

    // -- touch controls: drain only while a session is active ------
    let touch_events = if input.touch_active {
        state
            .touch
            .as_mut()
            .map(|touch| touch.drain_events())
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    // -- particles ---------------------------------------------------
    for emitter in state.emitters.values_mut() {
        emitter.step(dt);
    }
    for anim in state.sprite_anims.values_mut() {
        anim.step(dt);
    }
    for anim in state.skeletal_anims.values_mut() {
        anim.step(dt);
    }

    // -- postfx ------------------------------------------------------
    let postfx = evaluate_frame(
        &state.postfx_chain,
        &state.postfx_volumes,
        input.camera_position,
        FrameStats {
            avg_luminance: input.avg_luminance,
            camera_speed: input.camera_speed,
            focus_distance: input.focus_distance,
        },
    );
    state.last_postfx = Some(postfx.clone());

    // -- lod: distance-based level selection -----------------------
    let mut lod_selection = HashMap::new();
    for obj in &scene.objects {
        let model = state
            .lod_models
            .get(&obj.id)
            .or_else(|| obj.asset.as_ref().and_then(|asset| state.lod_models.get(asset)));
        if let Some(model) = model {
            let dx = obj.position.x - input.camera_position[0];
            let dy = obj.position.y - input.camera_position[1];
            let dz = obj.position.z - input.camera_position[2];
            let distance = (dx * dx + dy * dy + dz * dz).sqrt();
            if let Some(level) = model.select(distance) {
                lod_selection.insert(obj.id.clone(), level.mesh_ref.clone());
            }
        }
    }

    // -- environment -------------------------------------------------
    let environment = state.environment.step(dt);
    state.last_environment = Some(environment.clone());

    // -- spatial audio ----------------------------------------------
    let listener = Listener {
        position: [
            input.player_position[0] as f32,
            input.player_height,
            input.player_position[1] as f32,
        ],
        forward: input.listener_forward,
        up: [0.0, 1.0, 0.0],
    };
    let spatial_mixes = state
        .audio_sources
        .iter()
        .map(|source| {
            (
                source.name.clone(),
                spatial_mix(source, &listener, &state.audio_zones),
            )
        })
        .collect();

    // -- spine -------------------------------------------------------
    let mut spine_poses: HashMap<String, Vec<BonePose>> = HashMap::new();
    for (id, player) in state.spine_players.iter_mut() {
        spine_poses.insert(id.clone(), player.step(dt));
    }

    // -- origin: rebase check, shifting scene positions ------------
    let origin_rebased_to = state.origin.update(WorldPos::new(
        input.player_position[0],
        input.player_height as f64,
        input.player_position[1],
    ));
    if let Some(offset) = origin_rebased_to {
        // Scene positions are f32 render positions; shifting them by
        // the f32 offset is the lossy path the origin crate documents
        // (authoritative world positions do not exist in v0.1 — the
        // scene IS the position store). See `rebase_render_positions`.
        #[allow(deprecated)]
        {
            let mut positions: Vec<origin::RenderPos> = scene
                .objects
                .iter()
                .map(|obj| origin::RenderPos::new(obj.position.x, obj.position.y, obj.position.z))
                .collect();
            origin::rebase_render_positions(&mut positions, offset);
            for (obj, pos) in scene.objects.iter_mut().zip(positions) {
                obj.position.x = pos.x;
                obj.position.y = pos.y;
                obj.position.z = pos.z;
            }
        }
    }
    let origin_rebased_to = origin_rebased_to.map(|_| state.origin.origin());

    // -- streaming + regions ----------------------------------------
    let loaded_before: HashSet<ChunkId> = state.streaming.loaded_chunks().into_iter().collect();
    let player_world = (input.player_position[0], input.player_position[1]);
    // (loaded, unloaded, deferred) from the region steps' internal
    // scheduler frames this tick; folded into `streaming` below.
    let mut region_stats = (0usize, 0usize, 0usize);
    // Regions: load on entry, unload when the player is far.
    if let Ok(player_chunk) =
        ChunkId::from_world(player_world.0, player_world.1, state.streaming.chunk_size())
    {
        let mut to_load: Vec<String> = Vec::new();
        let mut to_unload: Vec<String> = Vec::new();
        for name in state.regions.region_names() {
            let Some(region) = state.regions.get(&name) else {
                continue;
            };
            let inside = region.contains(&player_chunk);
            let near = region
                .chunks()
                .iter()
                .any(|chunk| chunk.chebyshev_distance(&player_chunk) <= 2);
            if inside && !state.loaded_regions.contains(&name) {
                to_load.push(name.clone());
            } else if state.loaded_regions.contains(&name) && !inside && !near {
                to_unload.push(name.clone());
            }
        }
        // `load_region` / `unload_region` each run one scheduler frame
        // internally and return that frame's stats in their report.
        // Fold those stats into the tick report: the seam's own
        // `update()` below runs a second frame and would otherwise
        // find nothing left to load/unload, so the report would claim
        // e.g. `unloaded == 0` even though the region's chunks did
        // drop this tick. The two frames touch disjoint work (a chunk
        // cannot load twice in one tick), so summing is exact.
        let mut region_loaded = 0usize;
        let mut region_unloaded = 0usize;
        let mut region_deferred = 0usize;
        for name in to_load {
            match load_region(
                &mut state.streaming,
                &mut *state.chunk_loader,
                &state.regions,
                &name,
                player_world,
            ) {
                Ok(report) => {
                    region_loaded += report.loaded;
                    region_unloaded += report.unloaded;
                    region_deferred += report.deferred;
                    state.loaded_regions.insert(name);
                }
                Err(_) => {}
            }
        }
        for name in to_unload {
            match unload_region(
                &mut state.streaming,
                &mut *state.chunk_loader,
                &state.regions,
                &name,
                player_world,
            ) {
                Ok(report) => {
                    region_loaded += report.loaded;
                    region_unloaded += report.unloaded;
                    region_deferred += report.deferred;
                    state.loaded_regions.remove(&name);
                }
                Err(_) => {}
            }
        }
        region_stats = (region_loaded, region_unloaded, region_deferred);
    }
    let mut streaming = state
        .streaming
        .update(player_world, &mut *state.chunk_loader);
    streaming.loaded += region_stats.0;
    streaming.unloaded += region_stats.1;
    streaming.deferred += region_stats.2;
    let streaming_loaded_now: Vec<ChunkId> = state
        .streaming
        .loaded_chunks()
        .into_iter()
        .filter(|chunk| !loaded_before.contains(chunk))
        .collect();

    // -- navmesh: advance followers, write positions back -----------
    let mut paths_finished = Vec::new();
    let mut finished: Vec<String> = Vec::new();
    for (id, follower) in state.paths.iter_mut() {
        if follower.advance(dt) {
            finished.push(id.clone());
        }
        if let Some(obj) = scene.objects.iter_mut().find(|obj| obj.id == *id) {
            obj.position.x = follower.position.x;
            obj.position.z = follower.position.z;
        }
    }
    for id in finished {
        state.paths.remove(&id);
        paths_finished.push(id);
    }

    // -- soft-body verlet step (cloth / rope) -----------------------
    // FEM bodies are stepped inside `world.step_tick`; see
    // `deformed_surfaces` for their renderer handoff. Verlet
    // instances step here, after the physics step, through the
    // two-way contact step so they collide with Rapier bodies and
    // push impulses back into them. SolverParams caps dt at 0.1 s,
    // so a long frame substeps.
    let mut soft_body_errors = Vec::new();
    let gravity = [world.gravity.x, world.gravity.y, world.gravity.z];
    let substeps = if dt.is_finite() && dt > 0.0 {
        (dt / 0.1).ceil().max(1.0) as usize
    } else {
        0
    };
    let h = if substeps > 0 { dt / substeps as f32 } else { 0.0 };
    for _ in 0..substeps {
        for (id, (instance, spec)) in state.soft_bodies.iter_mut() {
            let Some(masses) = instance.verlet_masses() else {
                continue; // FEM never lives in this map.
            };
            let Some((particles, constraints)) = instance.verlet_state() else {
                continue;
            };
            let params = SoftBodyStepParams::from_spec(spec, h, gravity);
            if let Err(error) = world.step_verlet_with_two_way_contacts(
                particles,
                constraints,
                &params.solver,
                SOFT_BODY_PARTICLE_RADIUS,
                &masses,
            ) {
                soft_body_errors.push((id.clone(), error));
            }
        }
    }

    // -- video: per-frame session advance ---------------------------
    let video = tick_video(state, dt);

    PlaySeamsReport {
        anim_outcomes,
        fractures,
        fractured_pieces_spawned,
        music,
        touch_events,
        postfx,
        lod_selection,
        environment,
        spatial_mixes,
        spine_poses,
        origin_rebased_to,
        streaming,
        streaming_loaded_now,
        paths_finished,
        soft_body_errors,
        video_frames: video.frames,
        video_errors: video.errors,
    }
}

/// Collision-derived destructible impacts for one tick. For each
/// collision pair, each side that names a registered prop gets one
/// impact; force is the relative speed times the hitter's mass
/// (momentum-scale, same units as `FracturePlan::fracture_threshold`
/// by convention — authors tune the threshold against it). The
/// impact point is the pair midpoint; the direction is the relative
/// velocity (or +X when the pair is at rest).
fn check_destructible(
    state: &mut PlaySeamsState,
    scene: &Scene,
    world: &PhysicsWorld,
    collisions: &[CollisionEvent],
) -> Vec<FractureEvent> {
    let mut impacts = Vec::new();
    for collision in collisions {
        let sides = [&collision.object_a, &collision.object_b];
        for (i, side) in sides.iter().enumerate() {
            let other = sides[1 - i];
            // The prop may be registered under the scene object's
            // name or its id; resolve through the scene object.
            let Some(prop_obj) = scene
                .objects
                .iter()
                .find(|obj| obj.id == **side || obj.name == **side)
            else {
                continue;
            };
            let Some(prop_name) = state
                .destructible
                .prop(&prop_obj.name)
                .map(|prop| prop.name.clone())
                .or_else(|| {
                    state
                        .destructible
                        .prop(&prop_obj.id)
                        .map(|prop| prop.name.clone())
                })
            else {
                continue;
            };
            let other_obj = scene
                .objects
                .iter()
                .find(|obj| obj.id == **other || obj.name == **other);
            let Some(other_obj) = other_obj else {
                continue;
            };
            let v_prop = world
                .velocity_of(&prop_obj.id)
                .map(|v| [v.x, v.y, v.z])
                .unwrap_or([0.0, 0.0, 0.0]);
            let v_other = world
                .velocity_of(&other_obj.id)
                .map(|v| [v.x, v.y, v.z])
                .unwrap_or([0.0, 0.0, 0.0]);
            let rel = [
                v_other[0] - v_prop[0],
                v_other[1] - v_prop[1],
                v_other[2] - v_prop[2],
            ];
            let rel_speed = (rel[0] * rel[0] + rel[1] * rel[1] + rel[2] * rel[2]).sqrt();
            let mass = world.mass(&other_obj.id).unwrap_or(1.0).max(0.0);
            let direction = if rel_speed > 1e-6 {
                [rel[0] / rel_speed, rel[1] / rel_speed, rel[2] / rel_speed]
            } else {
                [1.0, 0.0, 0.0]
            };
            impacts.push(Impact {
                prop_name,
                force: rel_speed * mass,
                point: [
                    (prop_obj.position.x + other_obj.position.x) / 2.0,
                    (prop_obj.position.y + other_obj.position.y) / 2.0,
                    (prop_obj.position.z + other_obj.position.z) / 2.0,
                ],
                direction,
            });
        }
    }
    state.destructible.check_impacts(&impacts)
}

// ---------------------------------------------------------------------------
// Video
// ---------------------------------------------------------------------------

/// A video session the seam can step without knowing the decoder
/// type. Implemented for every [`VideoPlaybackSession<D>`] via the
/// blanket impl below; the play loop builds the concrete session
/// (player + decoder) and hands it in boxed.
pub trait VideoSession {
    /// Advance playback by `dt` seconds.
    fn step(&mut self, dt: f32) -> Result<(), VideoError>;
    /// Latest decoded frame at or before the playhead, if any.
    fn latest_frame(&self) -> Option<&VideoFrame>;
}

impl<D: VideoDecoder> VideoSession for VideoPlaybackSession<D> {
    fn step(&mut self, dt: f32) -> Result<(), VideoError> {
        VideoPlaybackSession::step(self, dt)
    }

    fn latest_frame(&self) -> Option<&VideoFrame> {
        VideoPlaybackSession::latest_frame(self)
    }
}

/// Outcome of one [`tick_video`] call.
pub struct VideoTick {
    /// Latest frame per session that has one (cloned — the renderer
    /// upload takes it by value).
    pub frames: Vec<VideoFrame>,
    /// Step failures, in session order.
    pub errors: Vec<String>,
}

/// Advance every registered video session by `dt` and return the
/// latest frame of each session that has one. Called by
/// [`tick_play_seams`] once per tick; call it directly instead only
/// for frames where the world does not tick (menus / loading) —
/// never both for the same frame, or sessions advance twice.
pub fn tick_video(state: &mut PlaySeamsState, dt: f32) -> VideoTick {
    let mut frames = Vec::new();
    let mut errors = Vec::new();
    for session in state.video_sessions.iter_mut() {
        if let Err(error) = session.step(dt) {
            errors.push(error.to_string());
        }
        if let Some(frame) = session.latest_frame() {
            frames.push(frame.clone());
        }
    }
    VideoTick { frames, errors }
}

// ---------------------------------------------------------------------------
// Soft-body deformed-surface handoff + renderer upload calls
// ---------------------------------------------------------------------------

/// Current deformed exterior meshes for the registered FEM bodies,
/// as (object id, mesh) pairs for the renderer. Call after the
/// physics tick; a body whose surface cannot be extracted is
/// skipped (its last error is on
/// `PhysicsWorld::tetrahedral_body_step_error`).
pub fn deformed_surfaces(
    state: &PlaySeamsState,
    world: &PhysicsWorld,
) -> Vec<(String, DeformedSurfaceMesh)> {
    let mut out = Vec::new();
    for id in &state.fem_body_ids {
        if let Ok(Some(mesh)) = world.deformed_surface_mesh(id) {
            out.push((id.clone(), mesh));
        }
    }
    out
}

/// Upload one video frame fullscreen after the scene + UI overlay.
/// Thin wrapper over `Renderer::render_presented_with_video` — the
/// play loop calls this once per frame with the latest frame from
/// [`tick_video`] / the tick report.
pub fn present_video_frame(
    renderer: &renderer::Renderer,
    presenter: &mut renderer::Presenter,
    scene: &Scene,
    overlay: &[renderer::UiRect],
    frame: &VideoFrame,
) -> anyhow::Result<bool> {
    renderer.render_presented_with_video(presenter, scene, overlay, frame)
}

/// Upload one deformed soft-body surface for its object. Thin
/// wrapper over `Renderer::render_presented_with_deformed_surface` —
/// the play loop calls this once per frame per surface from
/// [`deformed_surfaces`].
pub fn present_deformed_surface(
    renderer: &renderer::Renderer,
    presenter: &mut renderer::Presenter,
    scene: &Scene,
    overlay: &[renderer::UiRect],
    object: &GameObject,
    surface: &DeformedSurfaceMesh,
) -> anyhow::Result<bool> {
    renderer.render_presented_with_deformed_surface(presenter, scene, overlay, object, surface)
}

#[cfg(test)]
mod tests {
    use super::*;
    use anim_state::StateMachine;
    use destructible::{FracturePlan, Prop};
    use engine_core::example_scene;
    use lod::{LodLevel, LodModel};
    use navmesh::{NavmeshBuilder, Rect};
    use postfx::Effect;
    use regions::Bounds;
    use spatial_audio::SoundSource;
    use std::collections::BTreeSet;
    use touch_controls::{TouchButton, TouchLayout};
    use video::{MockDecoder, VideoAsset, VideoPlayer};

    fn scene_and_world() -> (Scene, PhysicsWorld) {
        let mut scene = example_scene();
        let world = PhysicsWorld::from_scene_auto(&mut scene);
        (scene, world)
    }

    fn locomotion_machine() -> StateMachine {
        StateMachine::locomotion()
    }

    #[test]
    fn tick_drives_anim_music_particles_postfx_environment() {
        let (mut scene, mut world) = scene_and_world();
        let mut state = PlaySeamsState::new();
        state.register_anim_controller(
            "obj-coin",
            AnimController::new(locomotion_machine()).unwrap(),
        );
        state
            .set_music_set(MusicSet::default_set())
            .unwrap();
        state.register_emitter_params(
            "obj-coin",
            EmitterParams {
                rate_per_sec: 60.0,
                ..EmitterParams::default()
            },
        );
        state.set_postfx_chain({
            let mut chain = EffectChain::new();
            chain.push(Effect::Vignette { intensity: 0.4 });
            chain
        });
        let mut input = PlaySeamsInput::default();
        input.gameplay_state = GameplayState::Combat;
        let report = tick_play_seams(&mut state, &mut scene, &mut world, &input);
        // Anim: coin is still (speed 0) so it stays Idle, but the
        // controller stepped (time_in_state advanced).
        assert_eq!(report.anim_outcomes.len(), 1);
        assert_eq!(report.anim_outcomes[0].0, "obj-coin");
        assert!(!report.anim_outcomes[0].1.transitioned);
        // Music: combat state drives the mixer off its initial state.
        let music = report.music.expect("music set");
        assert_eq!(music.state, GameplayState::Combat);
        // Particles: the emitter spawned (60/s * 1/60 = 1 particle).
        assert_eq!(state.emitters["obj-coin"].alive(), 1);
        // Postfx: the vignette applies at weight 1.0.
        assert_eq!(report.postfx.applied.len(), 1);
        assert_eq!(report.postfx.applied[0].effect.kind_name(), "vignette");
        // Environment: noon, sunny — daylight 1.0, no fog.
        assert!((report.environment.daylight - 1.0).abs() < 1e-6);
        assert_eq!(report.environment.fog_density, 0.0);
    }

    #[test]
    fn tick_shifts_music_layers_with_gameplay_state() {
        let (mut scene, mut world) = scene_and_world();
        let mut state = PlaySeamsState::new();
        state.set_music_set(MusicSet::default_set()).unwrap();
        let mut input = PlaySeamsInput::default();
        input.gameplay_state = GameplayState::Calm;
        input.dt = 1.0;
        let calm = tick_play_seams(&mut state, &mut scene, &mut world, &input);
        input.gameplay_state = GameplayState::Boss;
        input.dt = 1.0;
        let boss = tick_play_seams(&mut state, &mut scene, &mut world, &input);
        let calm_drums = calm.music.as_ref().unwrap().volumes[&adaptive_music::LayerKind::Drums];
        let boss_drums = boss.music.as_ref().unwrap().volumes[&adaptive_music::LayerKind::Drums];
        assert!(
            boss_drums > calm_drums,
            "boss drums {boss_drums} should exceed calm drums {calm_drums}"
        );
    }

    #[test]
    fn tick_streams_chunks_and_regions_at_player_position() {
        let (mut scene, mut world) = scene_and_world();
        let mut state = PlaySeamsState::new();
        // A region covering chunks (0,0)..(1,1).
        let mut chunks = BTreeSet::new();
        for x in 0..=1 {
            for z in 0..=1 {
                chunks.insert(ChunkId::new(x, z));
            }
        }
        let bounds = Bounds::from_chunks(&chunks).unwrap();
        let region = Region::from_bounds("meadow".to_string(), bounds);
        state.add_region(region).unwrap();
        let mut input = PlaySeamsInput::default();
        input.player_position = [0.0, 0.0];
        let report = tick_play_seams(&mut state, &mut scene, &mut world, &input);
        assert!(report.streaming.loaded > 0, "streaming loaded nothing");
        assert!(
            report.streaming_loaded_now.contains(&ChunkId::new(0, 0)),
            "player chunk (0,0) must load, got {:?}",
            report.streaming_loaded_now
        );
        assert!(state.loaded_regions.contains("meadow"));
        assert!(state.loaded_chunks().contains(&ChunkId::new(0, 0)));
        // Walk far away: the region unloads and far chunks drop.
        input.player_position = [10_000.0, 10_000.0];
        let report = tick_play_seams(&mut state, &mut scene, &mut world, &input);
        assert!(!state.loaded_regions.contains("meadow"));
        assert!(!state.loaded_chunks().contains(&ChunkId::new(0, 0)));
        assert!(report.streaming.unloaded > 0);
    }

    #[test]
    fn tick_fractures_prop_on_hard_collision_and_spawns_pieces() {
        let (mut scene, mut world) = scene_and_world();
        // A destructible vase (by name) + a fast hitter coin.
        let vase = GameObject::sprite_2d("obj-vase", "Vase", "sprites/vase.png");
        scene.objects.push(vase);
        let mut state = PlaySeamsState::new();
        state
            .register_destructible_prop(Prop {
                name: "Vase".to_string(),
                center: [0.0, 0.0, 0.0],
                half_extents: [0.5, 0.5, 0.5],
                plan: FracturePlan {
                    piece_count: 8,
                    fracture_threshold: 10.0,
                    min_piece_speed: 2.0,
                    max_piece_speed: 8.0,
                    max_spin: 6.0,
                },
            })
            .unwrap();
        // Coin moves at 20 m/s into the vase (coin mass 1.0 kg):
        // force = 20 * 1.0 = 20, above the vase's threshold of 10.
        world.set_linear_velocity("obj-coin", Vec3::new(20.0, 0.0, 0.0));
        let mut input = PlaySeamsInput::default();
        input.collisions = vec![CollisionEvent::new("obj-coin", "obj-vase")];
        let report = tick_play_seams(&mut state, &mut scene, &mut world, &input);
        assert_eq!(report.fractures.len(), 1, "vase must fracture");
        assert_eq!(report.fractures[0].prop_name, "Vase");
        assert_eq!(report.fractured_pieces_spawned, 8);
        assert!(!scene.objects.iter().any(|obj| obj.id == "obj-vase"));
        assert_eq!(
            scene.objects.iter().filter(|obj| obj.id.starts_with("obj-vase-piece-")).count(),
            8
        );
    }

    #[test]
    fn tick_advances_spine_and_cloth_and_navmesh_path() {
        let (mut scene, mut world) = scene_and_world();
        let mut state = PlaySeamsState::new();
        // Spine: hero fixture walk clip.
        let skeleton = spine::parse_spine_json(include_str!(
            "../../crates/spine/tests/fixtures/hero-spine.json"
        ))
        .unwrap();
        state.register_spine_player("obj-hero", SpinePlayer::new(&skeleton, "walk").unwrap());
        // Cloth: a 2 m flag built from its scene spec (no mesh), top
        // edge pinned, stepped through the two-way contact step.
        state
            .register_soft_body(
                &mut world,
                "obj-flag",
                &SoftBodySpec {
                    kind: engine_core::SoftBodyKind::Cloth,
                    density: 1000.0,
                    stiffness: 0.5,
                    mesh: None,
                },
                [0.0, 2.0, 0.0],
            )
            .unwrap();
        // Navmesh: flat 10x10 room, enemy walks from (1,1) to (9,9).
        let mesh = NavmeshBuilder::new(Rect::new(0.0, 0.0, 10.0, 10.0))
            .build()
            .unwrap();
        state.set_navmesh(mesh);
        let mut enemy = GameObject::sprite_2d("obj-enemy", "Goblin", "sprites/goblin.png");
        enemy.position = Vec3::new(1.0, 0.0, 1.0);
        scene.objects.push(enemy);
        state.request_path(&scene, "obj-enemy", [9.0, 9.0]).unwrap();
        assert!(state.has_path("obj-enemy"));
        let mut input = PlaySeamsInput::default();
        input.dt = 1.0;
        let report = tick_play_seams(&mut state, &mut scene, &mut world, &input);
        // Spine advanced half its 1 s clip (dt=1.0 wraps the loop).
        let pose = &report.spine_poses["obj-hero"];
        assert_eq!(pose.len(), 2);
        // Cloth free corner dropped under gravity.
        let (instance, _) = &state.soft_bodies["obj-flag"];
        let SoftBodyInstance::Cloth(cloth) = instance else {
            panic!("expected a cloth instance");
        };
        let free_end = cloth.particle(cloth.height - 1, cloth.width - 1);
        assert!(
            free_end[1] < 2.0,
            "cloth free corner must sag, y={}",
            free_end[1]
        );
        // Enemy walked 3 m/s * 1 s toward (9,9): both axes advanced.
        let enemy = scene.objects.iter().find(|o| o.id == "obj-enemy").unwrap();
        assert!(enemy.position.x > 1.0 && enemy.position.z > 1.0);
        assert!(!state.has_path("obj-enemy") || report.paths_finished.is_empty());
    }

    #[test]
    fn tick_drains_touch_only_with_active_session() {
        let (mut scene, mut world) = scene_and_world();
        let mut state = PlaySeamsState::new();
        // One 64dp "jump" button, bottom-right of an 800x400 screen.
        let layout = TouchLayout {
            profile_name: "test".to_string(),
            screen_width_dp: 800.0,
            screen_height_dp: 400.0,
            joystick: None,
            buttons: vec![TouchButton {
                id: "btn-jump".to_string(),
                action: "jump".to_string(),
                label: "Jump".to_string(),
                x_dp: 720.0,
                y_dp: 320.0,
                width_dp: 64.0,
                height_dp: 64.0,
            }],
        };
        state.set_touch_layout(layout);
        // Tap the button: down then up produces press + release.
        state.touch_mut().unwrap().touch_down(0, 752.0, 352.0);
        state.touch_mut().unwrap().touch_up(0);
        let mut input = PlaySeamsInput::default();
        input.touch_active = false;
        let report = tick_play_seams(&mut state, &mut scene, &mut world, &input);
        assert!(
            report.touch_events.is_empty(),
            "inactive session drains nothing"
        );
        input.touch_active = true;
        let report = tick_play_seams(&mut state, &mut scene, &mut world, &input);
        assert_eq!(report.touch_events.len(), 2, "press + release");
        assert_eq!(report.touch_events[0].action, "jump");
        assert!(report.touch_events[0].pressed);
        assert!(!report.touch_events[1].pressed);
        // Second tick with no new touches drains nothing.
        let report = tick_play_seams(&mut state, &mut scene, &mut world, &input);
        assert!(report.touch_events.is_empty());
    }

    #[test]
    fn tick_selects_lod_by_distance_and_mixes_spatial_audio() {
        let (mut scene, mut world) = scene_and_world();
        let mut state = PlaySeamsState::new();
        state.register_lod_model(
            LodModel::new(
                "obj-tree",
                vec![
                    LodLevel {
                        min_distance: 0.0,
                        mesh_ref: "models/oak_high.glb".to_string(),
                        triangle_count: 10_000,
                    },
                    LodLevel {
                        min_distance: 50.0,
                        mesh_ref: "models/oak_low.glb".to_string(),
                        triangle_count: 500,
                    },
                ],
            )
            .unwrap(),
        );
        state.add_audio_source(SoundSource::new("bell", [10.0, 0.0, 0.0]));
        let mut input = PlaySeamsInput::default();
        input.camera_position = [0.0, 0.0, 0.0];
        input.player_position = [0.0, 0.0];
        let report = tick_play_seams(&mut state, &mut scene, &mut world, &input);
        // Tree at (-3,0,-2): ~3.6 m from the camera -> high LOD.
        assert_eq!(
            report.lod_selection.get("obj-tree").map(String::as_str),
            Some("models/oak_high.glb")
        );
        // Bell 10 m to the +X of the listener: audible, panned right.
        let (_, mix) = report
            .spatial_mixes
            .iter()
            .find(|(name, _)| name == "bell")
            .unwrap();
        assert!(mix.source.volume > 0.0 && mix.source.volume <= 1.0);
        assert!(mix.source.pan > 0.0, "bell is to the right: pan {}", mix.source.pan);
        // Far camera: low LOD.
        input.camera_position = [100.0, 0.0, 0.0];
        let report = tick_play_seams(&mut state, &mut scene, &mut world, &input);
        assert_eq!(
            report.lod_selection.get("obj-tree").map(String::as_str),
            Some("models/oak_low.glb")
        );
    }

    #[test]
    fn tick_video_advances_mock_session_and_yields_frames() {
        let (mut scene, mut world) = scene_and_world();
        let mut state = PlaySeamsState::new();
        let asset = VideoAsset::new("clip", "videos/intro.mp4")
            .unwrap()
            .with_duration(10.0);
        let mut player = VideoPlayer::new(asset);
        player.play();
        let decoder = MockDecoder::synthetic(120, 30.0);
        let mut session = VideoPlaybackSession::new(player, decoder);
        session.open().unwrap();
        session.play().unwrap();
        state.register_video_session(Box::new(session));
        let input = PlaySeamsInput::default();
        let report = tick_play_seams(&mut state, &mut scene, &mut world, &input);
        assert_eq!(report.video_frames.len(), 1);
        assert!(report.video_errors.is_empty());
        assert!(report.video_frames[0].is_well_formed());
    }

    #[test]
    fn tick_rebases_origin_when_player_is_far() {
        let (mut scene, mut world) = scene_and_world();
        let mut state = PlaySeamsState::new();
        // Default threshold is 5000 m; walk the player past it.
        let mut input = PlaySeamsInput::default();
        input.player_position = [6000.0, 0.0];
        let report = tick_play_seams(&mut state, &mut scene, &mut world, &input);
        let new_origin = report.origin_rebased_to.expect("must rebase past 5000 m");
        assert!((new_origin.x - 6000.0).abs() < 1e-6);
        // Scene positions shifted by -6000 on x (coin was at x=2).
        let coin = scene.objects.iter().find(|o| o.id == "obj-coin").unwrap();
        assert!((coin.position.x - (2.0 - 6000.0)).abs() < 1e-3);
        // Next tick at the same place: no second rebase.
        let report = tick_play_seams(&mut state, &mut scene, &mut world, &input);
        assert!(report.origin_rebased_to.is_none());
    }

    #[test]
    fn tick_with_nothing_registered_still_streams_and_environments() {
        let (mut scene, mut world) = scene_and_world();
        let mut state = PlaySeamsState::new();
        let input = PlaySeamsInput::default();
        let report = tick_play_seams(&mut state, &mut scene, &mut world, &input);
        assert!(report.anim_outcomes.is_empty());
        assert!(report.fractures.is_empty());
        assert!(report.music.is_none());
        assert!(report.streaming.loaded > 0);
        assert!((report.environment.daylight - 1.0).abs() < 1e-6);
    }
}
