//! STANBEYOND Spark — app wiring library (v0.1).
//!
//! The headless-testable half of `app/src/main.rs`: Play sessions
//! with REAL physics stepping, project save/load (GDevelop-JSON-
//! compatible via `engine_core::Project`), the real-physics stepper
//! the MCP server accepts when hosted in-process, and the CLI
//! argument runner (`run`). The GPUI editor shell itself lives in
//! the `editor` crate (`editor::shell`, feature `gpui`); `run`
//! launches it by default on desktop.
//!
//! Play model: a [`PlaySession`] owns a [`physics::PhysicsWorld`]
//! built from the scene with automatic collision setup
//! (`PhysicsWorld::from_scene_auto`, so placed objects get their
//! collider pick written back into the scene) and steps it at the
//! fixed 1/60 s tick with 4 Rapier substeps, syncing positions back
//! into the scene after every step. The MCP stepper
//! ([`real_physics_stepper`]) is the same stepping in callback form:
//! it rebuilds the world from the server's current scene on every
//! call, so a play test always steps the scene as it stands.

use crate::play_seams::{tick_play_seams, PlaySeamsInput, PlaySeamsReport, PlaySeamsState};
use engine_core::events::{
    apply_actions, build_contexts, evaluate_event_rows, AppliedActions, CollisionEvent,
    EventAction, SpawnRequest, TickInput,
};
#[cfg(any(test, all(feature = "native-audio", not(target_family = "wasm"))))]
use engine_core::EventRow;
use engine_core::{PlayStats, Project, Scene, SoftBodySpec, Vec3};
use physics::PhysicsWorld;
#[cfg(not(target_family = "wasm"))]
use scripting::{ScriptDrawCommand, ScriptEngine, ScriptLanguage};
#[cfg(all(feature = "native-audio", not(target_family = "wasm")))]
use sfx::kira_output::{KiraAudioOutput, KiraOutputError};
#[cfg(any(test, all(feature = "native-audio", not(target_family = "wasm"))))]
use sfx::SfxParams;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(not(target_family = "wasm"))]
use video::{FfmpegCliDecoder, VideoAsset, VideoPlaybackSession, VideoPlayer};

/// Web (HTML / WASM) entry point — `#[wasm_bindgen]` (`src/web.rs`).
/// wasm32 only; native builds never compile it.
#[cfg(target_arch = "wasm32")]
pub mod web;

/// Raw C-style 64-bit pointer ABI for headless wasm64 hosts; this is
/// separate from the wasm32 JavaScript/browser binding.
#[cfg(target_arch = "wasm64")]
pub mod wasm64;

/// Android entry point (NativeActivity): `android_main` + the wgpu
/// UI event loop. Android-only; see `android.rs`. This is what the
/// APK's `android.app.NativeActivity` starts — without it the `.so`
/// exported no entry point and the app crashed on launch.
#[cfg(target_os = "android")]
mod android;

/// Play-loop seams (Phase 2b, `play_seams.rs`): the one per-tick
/// call driving the ~29 model-only crates (anim-state,
/// destructible, adaptive-music, particles, postfx, lod,
/// environment, spatial-audio, spine, origin, streaming, regions,
/// navmesh, video, soft-body). Public so hosts can register systems
/// and read the tick report; [`PlaySession`] owns the state and
/// drives it once per fixed tick.
pub mod play_seams;

/// Fixed physics tick, seconds (1/60). Matches
/// `physics::DEFAULT_TIMESTEP`; stated here so the app's Play loop
/// and the MCP play test agree on it.
pub const PLAY_TIMESTEP: f32 = 1.0 / 60.0;

/// Kill plane for the fall / death contract (see
/// `crates/ai-playtest/src/driver.rs`): a player whose `y` drops
/// below this has fallen out of the world. Mirrors
/// `ai_playtest::driver::KILL_PLANE_Y` (duplicated here because the
/// app does not depend on the ai-playtest crate; keep the two in
/// sync if the value ever changes).
pub const KILL_PLANE_Y: f32 = -10.0;

/// Default project file name used by Save / Load when no path was
/// given on the command line or in the editor.
pub const DEFAULT_PROJECT_PATH: &str = "stanbeyond-project.json";

// ---------------------------------------------------------------------------
// Play session — real physics stepping, synced back to the scene
// ---------------------------------------------------------------------------

/// A running Play session: the scene being played plus the physics
/// world built from it. Created when the user presses Play; dropped
/// (or rebuilt) when Play stops, so edits made while stopped are
/// picked up fresh on the next Play.
///
/// Each fixed tick runs, in order: the physics step + sync, the
/// script `on_update` callback (scripted sessions only), the
/// scene's event rows (engine-core evaluator — score changes and
/// object mutations), the PlayStats diff (falls / deaths / damage /
/// kills), registration of video / soft-body sessions for any new
/// scene specs, and one [`play_seams::tick_play_seams`] call
/// driving the model-only crates.
pub struct PlaySession {
    scene: Scene,
    world: PhysicsWorld,
    step_accumulator: f32,
    ticks: u64,
    /// Live play score (event rows add to it).
    score: u32,
    /// Score as of the previous tick, for `on_score_change` rows.
    previous_score: u32,
    /// Live play counters (deaths / damage / kills / falls). This
    /// is the ONE instance the loop records into and
    /// [`PlaySession::play_stats`] reads; the event evaluator only
    /// ever sees a copy of it, via `TickInput`.
    play_stats: PlayStats,
    /// Per-tick runtime state for the play seams (anim controllers,
    /// emitters, music, video sessions, soft bodies, ...).
    seams: PlaySeamsState,
    /// Tick inputs rebuilt each tick from the live scene / world
    /// (player + camera positions, collisions). Keys / touch /
    /// gameplay state stay at their defaults: the editor shell owns
    /// input and has no channel into this loop yet.
    seams_input: PlaySeamsInput,
    /// Ids destroyed by the previous tick's event actions (plus
    /// fracture prop names from the seams tick) — feeds
    /// `on_destroy` rows via the next tick's contexts.
    destroyed_last_tick: Vec<String>,
    /// Display names of objects removed by event rows on the previous
    /// tick; `on_destroy` accepts either an object ID or its name.
    destroyed_names_last_tick: Vec<String>,
    /// Last tick's applied event actions (sounds / spawns / scene
    /// change / texts / pause / resume), for the shell / UI.
    last_applied: AppliedActions,
    /// Last tick's seams report (video frames, fractures, music,
    /// environment, ...), if any tick has run.
    last_seams_report: Option<PlaySeamsReport>,
    /// True while a `pause_game` action has paused the session;
    /// paused sessions stop ticking (see [`PlaySession::set_paused`]
    /// for the resume path — event rows cannot resume a paused
    /// session, since paused sessions stop evaluating rows).
    paused: bool,
    /// Player y as of the previous tick, for kill-plane crossing
    /// detection (a fall + death is recorded once, on the crossing).
    prev_player_y: Option<f32>,
    /// Enemy health by object id as of the previous tick, for kill
    /// detection (health crossing from > 0 to <= 0).
    prev_enemy_health: HashMap<String, f32>,
    /// Scene object ids whose `video` / `soft_body` specs have
    /// already been attempted with the seams state (registered, or
    /// failed once — failures are recorded in `seam_errors` and
    /// not retried every tick).
    video_registered: HashSet<String>,
    soft_body_registered: HashSet<String>,
    /// Video / soft-body registration failures (missing file, no
    /// decoder, bad spec) — recorded, never fatal to the session.
    seam_errors: Vec<String>,
    /// Spawn counter for unique ids of event-spawned objects.
    spawn_counter: u64,
    #[cfg(not(target_family = "wasm"))]
    script_runtime: Option<PlayScriptRuntime>,
    #[cfg(not(target_family = "wasm"))]
    script_accumulator: f32,
    #[cfg(all(feature = "native-audio", not(target_family = "wasm")))]
    _audio_output: Option<KiraAudioOutput>,
}

/// Session-owned persistent Lua VM (also used by transpiled Basic).
/// Script output is drained every callback, so it never accumulates
/// beyond the scripting crate's per-callback command cap.
#[cfg(not(target_family = "wasm"))]
struct PlayScriptRuntime {
    engine: ScriptEngine,
    draw_commands: Vec<ScriptDrawCommand>,
    error: Option<String>,
}

/// Baseline the PlayStats diff trackers from a fresh scene: the
/// player's current y and every enemy's current health, so the
/// first tick only records a genuine crossing (a player starting
/// below the kill plane, or an enemy starting at 0 health, records
/// nothing).
fn stats_baseline(scene: &Scene) -> (Option<f32>, HashMap<String, f32>) {
    let player_y = scene
        .objects
        .iter()
        .find(|obj| obj.name.eq_ignore_ascii_case("player"))
        .map(|obj| obj.position.y);
    let enemy_health = scene
        .objects
        .iter()
        .filter_map(|obj| {
            obj.enemy
                .as_ref()
                .map(|enemy| (obj.id.clone(), enemy.health))
        })
        .collect();
    (player_y, enemy_health)
}

impl PlaySession {
    /// Build a session from a scene. The scene is taken by value and
    /// the automatic-collider picks are written back into it (see
    /// `PhysicsWorld::from_scene_auto`).
    pub fn new(scene: Scene) -> Self {
        let mut scene = scene;
        let world = PhysicsWorld::from_scene_auto(&mut scene);
        let (prev_player_y, prev_enemy_health) = stats_baseline(&scene);
        let mut session = Self {
            scene,
            world,
            ticks: 0,
            score: 0,
            previous_score: 0,
            play_stats: PlayStats::default(),
            seams: PlaySeamsState::new(),
            seams_input: PlaySeamsInput::default(),
            destroyed_last_tick: Vec::new(),
            destroyed_names_last_tick: Vec::new(),
            last_applied: AppliedActions::default(),
            last_seams_report: None,
            paused: false,
            prev_player_y,
            prev_enemy_health,
            video_registered: HashSet::new(),
            soft_body_registered: HashSet::new(),
            seam_errors: Vec::new(),
            spawn_counter: 0,
            #[cfg(not(target_family = "wasm"))]
            script_runtime: None,
            step_accumulator: 0.0,
            #[cfg(not(target_family = "wasm"))]
            script_accumulator: 0.0,
            #[cfg(all(feature = "native-audio", not(target_family = "wasm")))]
            _audio_output: None,
        };
        // Video / soft-body sessions for the specs already in the
        // scene (later specs — e.g. on spawned objects — are picked
        // up by the per-tick registration pass).
        session.register_scene_specs();
        session
    }

    /// Build an opt-in native scripted session. The source must define
    /// `on_start()` and `on_update(dt)`; Lua and STANBEYOND Basic use
    /// the same persistent ScriptEngine and callback contract. Startup
    /// runs exactly once before the physics world is built, so authored
    /// startup scene changes become the initial simulated state.
    ///
    /// Per fixed tick, physics steps and syncs into the scene first,
    /// then `on_update(PLAY_TIMESTEP)` runs against that synchronized
    /// scene. Until PhysicsWorld has a safe write-through API, updates
    /// may not alter physics-relevant state or add/remove physics
    /// participants; such a callback is rolled back and faults this
    /// script runtime. A Lua/script error likewise rolls back scene and
    /// draw output and faults the runtime; physics continues normally.
    /// VM globals and internal diagnostics are not transactional, so a
    /// failed runtime is permanently disabled rather than resumed.
    ///
    /// This constructor is unavailable on wasm-family targets, where
    /// Lua execution is not supported. `ScriptLanguage::Wasm` is also
    /// rejected: this lifecycle currently hosts only Lua and Basic.
    #[cfg(not(target_family = "wasm"))]
    pub fn new_with_script(
        scene: Scene,
        language: ScriptLanguage,
        source: &str,
    ) -> Result<Self, String> {
        if language == ScriptLanguage::Wasm {
            return Err("PlaySession lifecycle supports Lua and STANBEYOND Basic only".into());
        }

        let engine = ScriptEngine::with_scene(scene).map_err(|error| error.to_string())?;
        match language {
            ScriptLanguage::Lua => engine.run_lua(source),
            ScriptLanguage::Basic => engine.run_basic(source),
            ScriptLanguage::Wasm => unreachable!("rejected above"),
        }
        .map_err(|error| error.to_string())?;
        // Constructor failure leaves no partially initialized session.
        engine.call("on_start").map_err(|error| error.to_string())?;
        let mut scene = engine.scene();
        let world = PhysicsWorld::from_scene_auto(&mut scene);
        // The auto-collider pass may update the scene; keep the persistent
        // script host aligned with the exact state now owned by the session.
        engine.set_scene(scene.clone());
        let draw_commands = engine.take_draw_commands();
        let (prev_player_y, prev_enemy_health) = stats_baseline(&scene);

        let mut session = Self {
            scene,
            world,
            ticks: 0,
            score: 0,
            previous_score: 0,
            play_stats: PlayStats::default(),
            seams: PlaySeamsState::new(),
            seams_input: PlaySeamsInput::default(),
            destroyed_last_tick: Vec::new(),
            destroyed_names_last_tick: Vec::new(),
            last_applied: AppliedActions::default(),
            last_seams_report: None,
            paused: false,
            prev_player_y,
            prev_enemy_health,
            video_registered: HashSet::new(),
            soft_body_registered: HashSet::new(),
            seam_errors: Vec::new(),
            spawn_counter: 0,
            script_runtime: Some(PlayScriptRuntime {
                engine,
                draw_commands,
                error: None,
            }),
            step_accumulator: 0.0,
            script_accumulator: 0.0,
            #[cfg(all(feature = "native-audio", not(target_family = "wasm")))]
            _audio_output: None,
        };
        session.register_scene_specs();
        Ok(session)
    }

    /// Build a native PlaySession with Kira device output and dispatch
    /// supported `on_start` / `always` / `play_sound` rows. For this
    /// first slice, `action_arg` must be exactly one built-in preset
    /// name: `jump`, `coin`, `explosion`, or `hit`. Asset paths and
    /// decoding are not handled. Returns an error if the default audio
    /// device cannot be opened or playback cannot be started.
    #[cfg(all(feature = "native-audio", not(target_family = "wasm")))]
    pub fn new_with_native_audio(scene: Scene) -> Result<Self, KiraOutputError> {
        let mut session = Self::new(scene);
        let mut output = KiraAudioOutput::new()?;
        for row in &session.scene.events {
            if let Some(params) = start_event_sfx(row) {
                let _handle = output.play_sfx(&params, 48_000)?;
            }
        }
        session._audio_output = Some(output);
        Ok(session)
    }

    /// Advance exactly `n` fixed ticks (1/60 s each, 4 Rapier
    /// substeps per tick) and sync positions back into the scene.
    /// Every tick also runs the event rows, PlayStats diffing,
    /// spec registration and the play seams (see the
    /// [`PlaySession`] docs). Stops early if a `pause_game` action
    /// pauses the session mid-call.
    pub fn step_ticks(&mut self, n: u64) {
        #[cfg(not(target_family = "wasm"))]
        if self.script_runtime.is_some() {
            for _ in 0..n {
                if self.paused {
                    break;
                }
                self.step_scripted_tick();
            }
            return;
        }
        for _ in 0..n {
            self.step_play_tick();
        }
    }

    /// Advance `dt` seconds of game time through the fixed-timestep
    /// accumulator. Complete ticks run individually so a pause action
    /// stops this call before later physics ticks can advance. A leftover
    /// fraction waits for the next call, subject to the per-call catch-up
    /// cap. Collision starts are delivered on the tick that produces them.
    pub fn step_seconds(&mut self, dt: f32) {
        #[cfg(not(target_family = "wasm"))]
        if self.script_runtime.is_some() {
            self.step_scripted_seconds(dt);
            return;
        }
        if self.paused {
            return;
        }
        if dt <= 0.0 || !dt.is_finite() {
            return;
        }
        self.step_accumulator += dt;
        if !self.step_accumulator.is_finite() {
            self.step_accumulator = 0.0;
            return;
        }
        let tick_ratio = self.step_accumulator as f64 / PLAY_TIMESTEP as f64;
        let ticks = if tick_ratio >= physics::MAX_TICKS_PER_STEP as f64 {
            physics::MAX_TICKS_PER_STEP
        } else {
            let nearest_tick = tick_ratio.round();
            let rounding_tolerance = tick_ratio.abs().max(1.0) * f32::EPSILON as f64 * 2.0;
            if (tick_ratio - nearest_tick).abs() <= rounding_tolerance {
                nearest_tick as usize
            } else {
                tick_ratio.floor() as usize
            }
        };
        for _ in 0..ticks {
            self.step_accumulator = (self.step_accumulator - PLAY_TIMESTEP).max(0.0);
            self.step_play_tick();
            if self.paused {
                // Discard elapsed time after the tick that paused play;
                // it must not become a backlog on a later resume.
                self.step_accumulator = 0.0;
                break;
            }
        }
        if self.step_accumulator >= PLAY_TIMESTEP {
            // Match PhysicsWorld's catch-up policy: drop whole-tick
            // backlog rather than spiralling on a long stall.
            self.step_accumulator = 0.0;
        }
    }

    /// The scene, with simulated positions synced in.
    pub fn scene(&self) -> &Scene {
        &self.scene
    }

    /// Take the scene back out of the session.
    pub fn into_scene(self) -> Scene {
        self.scene
    }

    /// Fixed ticks stepped so far this session.
    pub fn tick_count(&self) -> u64 {
        self.ticks
    }

    /// Bodies in the physics world (objects with physics enabled).
    pub fn body_count(&self) -> usize {
        self.world.body_count()
    }

    /// Live play score (event rows add to it).
    pub fn score(&self) -> u32 {
        self.score
    }

    /// Live play counters — the same instance the loop records
    /// into (deaths / damage / kills / falls).
    pub fn play_stats(&self) -> PlayStats {
        self.play_stats
    }

    /// Whether a `pause_game` action has paused the session.
    pub fn paused(&self) -> bool {
        self.paused
    }

    /// Set the pause flag directly. This is the resume path: a
    /// paused session stops evaluating event rows, so no
    /// `resume_game` row can ever fire while paused — the shell /
    /// UI resumes by calling this.
    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    /// Last tick's applied event actions (sounds / spawns / scene
    /// change / texts / pause / resume / score delta).
    pub fn last_applied_actions(&self) -> &AppliedActions {
        &self.last_applied
    }

    /// Last tick's seams report, if any tick has run.
    pub fn last_seams_report(&self) -> Option<&PlaySeamsReport> {
        self.last_seams_report.as_ref()
    }

    /// Ids destroyed by the most recent tick's event actions (plus
    /// fracture prop names from the seams tick).
    pub fn destroyed_last_tick(&self) -> &[String] {
        &self.destroyed_last_tick
    }

    /// Video / soft-body registration failures, recorded not fatal.
    pub fn seam_errors(&self) -> &[String] {
        &self.seam_errors
    }

    /// Direct access to the seams state (register music, touch
    /// layout, navmesh, ...).
    pub fn seams(&self) -> &PlaySeamsState {
        &self.seams
    }

    /// Direct mutable access to the seams state.
    pub fn seams_mut(&mut self) -> &mut PlaySeamsState {
        &mut self.seams
    }

    /// Whether the opt-in lifecycle exists and has not faulted.
    #[cfg(not(target_family = "wasm"))]
    pub fn script_runtime_running(&self) -> bool {
        self.script_runtime
            .as_ref()
            .is_some_and(|runtime| runtime.error.is_none())
    }

    /// Last script callback error, if the opt-in runtime faulted.
    #[cfg(not(target_family = "wasm"))]
    pub fn script_error(&self) -> Option<&str> {
        self.script_runtime
            .as_ref()
            .and_then(|runtime| runtime.error.as_deref())
    }

    /// Take the bounded output from startup or the most recent successful
    /// update. The desktop editor consumes this for its clipped, shapes-only
    /// Play preview; it is not a full gameplay scene renderer.
    #[cfg(not(target_family = "wasm"))]
    pub fn take_script_draw_commands(&mut self) -> Vec<ScriptDrawCommand> {
        self.script_runtime
            .as_mut()
            .map(|runtime| std::mem::take(&mut runtime.draw_commands))
            .unwrap_or_default()
    }

    #[cfg(not(target_family = "wasm"))]
    fn step_scripted_tick(&mut self) {
        if self.paused {
            return;
        }
        self.world.step_tick();
        self.world.sync_to_scene(&mut self.scene);
        self.run_script_update();
        let collisions = self.take_started_collisions();
        self.post_physics_tick(collisions);
    }

    /// One physics-only fixed tick plus the shared post-physics
    /// pass (events, PlayStats, spec registration, seams).
    fn step_play_tick(&mut self) {
        if self.paused {
            return;
        }
        self.world.step_tick();
        self.world.sync_to_scene(&mut self.scene);
        let collisions = self.take_started_collisions();
        self.post_physics_tick(collisions);
    }

    /// Drain the physics world's collision events and keep only
    /// contact starts, as evaluator / seams [`CollisionEvent`]s.
    /// Separations are dropped: neither an `on_collision` row nor
    /// a destructible impact should fire when a pair stops
    /// touching.
    fn take_started_collisions(&mut self) -> Vec<CollisionEvent> {
        self.world
            .take_collision_events()
            .into_iter()
            .filter(|info| info.started)
            .map(|info| CollisionEvent::new(info.a_id, info.b_id))
            .collect()
    }

    /// Shared per-tick work after the physics step + scene sync:
    /// event rows, PlayStats diffing, spec registration, seams
    /// tick. `collisions` are this tick's started collision pairs;
    /// they are fed to the event evaluator and the seams
    /// (destructible) exactly once. `elapsed` for the evaluator is
    /// the tick count BEFORE this tick, so `on_start` rows fire
    /// exactly on the session's first tick.
    fn post_physics_tick(&mut self, collisions: Vec<CollisionEvent>) {
        // -- event rows ------------------------------------------------
        let velocities: HashMap<String, [f32; 3]> = self
            .scene
            .objects
            .iter()
            .filter_map(|obj| {
                self.world
                    .velocity_of(&obj.id)
                    .map(|v| (obj.id.clone(), [v.x, v.y, v.z]))
            })
            .collect();
        let mut destroyed_for_events = self.destroyed_last_tick.clone();
        destroyed_for_events.extend(self.destroyed_names_last_tick.iter().cloned());
        let tick_input = TickInput {
            collisions: &collisions,
            elapsed_ticks: self.ticks,
            play_stats: self.play_stats,
            score: self.score,
            previous_score: self.previous_score,
            keys_down: &[],
            keys_pressed: &[],
            keys_released: &[],
            clicked_object: None,
            destroyed_since_last_tick: &destroyed_for_events,
            velocities: &velocities,
        };
        let contexts = build_contexts(&self.scene, &tick_input);
        let actions = evaluate_event_rows(&self.scene, &contexts);
        // `previous_score` becomes the score as of this tick,
        // pre-apply, so next tick's `on_score_change` sees the delta.
        self.previous_score = self.score;
        let mut names_by_id = HashMap::new();
        let mut applied = AppliedActions::default();
        for action in &actions {
            // Resolve the target against the live scene immediately
            // before applying the action. This handles both ids and
            // display names, including objects spawned by earlier
            // actions in the same ordered tick.
            if let EventAction::DestroyObject(reference) = action {
                let target = self
                    .scene
                    .objects
                    .iter()
                    .find(|obj| obj.id.as_str() == reference.as_str())
                    .or_else(|| {
                        self.scene
                            .objects
                            .iter()
                            .find(|obj| obj.name.as_str() == reference.as_str())
                    });
                if let Some(obj) = target {
                    names_by_id.insert(obj.id.clone(), obj.name.clone());
                }
            }
            let action_applied = apply_actions(
                &mut self.scene,
                std::slice::from_ref(action),
                &mut self.score,
            );
            // Spawn now, at this action's place in the ordered event
            // list. Deferring it until after all actions could make a
            // later destroy erase its template before the clone exists.
            for spawn in &action_applied.spawned {
                self.spawn_object_from_template(spawn);
            }
            applied.sounds.extend(action_applied.sounds);
            applied.destroyed.extend(action_applied.destroyed);
            applied.spawned.extend(action_applied.spawned);
            if action_applied.scene_change.is_some() {
                applied.scene_change = action_applied.scene_change;
            }
            applied.texts.extend(action_applied.texts);
            applied.pause |= action_applied.pause;
            applied.resume |= action_applied.resume;
            applied.score_delta = applied
                .score_delta
                .saturating_add(action_applied.score_delta);
        }
        // Destroyed objects leave the physics world too: without
        // this their rigid bodies + colliders survived the scene
        // object and kept colliding as ghosts. `remove_body` is a
        // no-op for ids with no body (a destroyed Light, say), so
        // this is safe for every destroyed id.
        for id in &applied.destroyed {
            self.world.remove_body(id);
        }
        // `MoveObject` wrote the new position into the scene, but
        // the next sync would overwrite it from the body — teleport
        // the body to the same position so the move sticks. The
        // destroy loop above runs first, so a move targeting an
        // object destroyed by an earlier action in the same tick
        // finds no body and is a safe no-op. Static bodies refuse
        // the teleport and keep the old transient behaviour (scene
        // move overwritten by the next sync); moving a static
        // platform is a scene edit, not a teleport.
        for action in &actions {
            if let EventAction::MoveObject { id, position } = action {
                self.world
                    .set_body_position(id, Vec3::new(position[0], position[1], position[2]));
            }
        }
        if applied.pause {
            self.paused = true;
        }
        if applied.resume {
            self.paused = false;
        }
        self.destroyed_last_tick = applied.destroyed.clone();
        self.destroyed_names_last_tick = applied
            .destroyed
            .iter()
            .filter_map(|id| names_by_id.get(id).cloned())
            .collect();
        self.last_applied = applied;

        // -- PlayStats diffing ----------------------------------------
        self.record_play_stats(&collisions);

        // -- spec registration (spawned objects may carry specs) -----
        self.register_scene_specs();

        // -- seams tick ------------------------------------------------
        // Player = first object named "Player" (same convention as
        // the ai-playtest McpDriver); camera = the active camera
        // object, else the player position.
        let (player_x, player_y, player_z) = self
            .scene
            .objects
            .iter()
            .find(|obj| obj.name.eq_ignore_ascii_case("player"))
            .map(|obj| (obj.position.x, obj.position.y, obj.position.z))
            .unwrap_or((0.0, 0.0, 0.0));
        let camera = self
            .scene
            .active_camera_id
            .as_ref()
            .and_then(|id| self.scene.objects.iter().find(|obj| &obj.id == id))
            .map(|obj| [obj.position.x, obj.position.y, obj.position.z])
            .unwrap_or([player_x, player_y, player_z]);
        self.seams_input.dt = PLAY_TIMESTEP;
        self.seams_input.player_position = [player_x as f64, player_z as f64];
        self.seams_input.player_height = player_y;
        self.seams_input.camera_position = camera;
        self.seams_input.collisions = collisions;
        // Disjoint field borrows: the seams state, scene, world and
        // input are separate fields, so this call borrows them
        // independently.
        let PlaySession {
            seams,
            scene,
            world,
            seams_input,
            ..
        } = &mut *self;
        let report = tick_play_seams(seams, scene, world, &*seams_input);
        // Fractured props left the scene in the seams tick; their
        // prop names join the destroyed list for next tick's
        // `on_destroy` rows.
        self.destroyed_last_tick
            .extend(report.fractures.iter().map(|f| f.prop_name.clone()));
        self.last_seams_report = Some(report);
        self.ticks += 1;
    }

    /// Diff the live scene against the previous tick and record
    /// deaths / damage / kills / falls into `self.play_stats`, per
    /// the ai-playtest driver's contract
    /// (`crates/ai-playtest/src/driver.rs`):
    ///
    /// * fall + death — the player crossing below
    ///   [`KILL_PLANE_Y`], once per crossing (a player resting
    ///   below the plane records nothing further);
    /// * damage — a started player↔enemy contact, magnitude = the
    ///   enemy's `damage` (`CollisionEventInfo` exposes no impulse,
    ///   so there is no impulse-derived value to record);
    /// * kill — an enemy's health crossing from > 0 to <= 0.
    ///
    /// Player health-to-0 deaths cannot fire here: no
    /// player-health field exists in the scene, so nothing reduces
    /// it. And the kill site has no in-loop producer yet — nothing
    /// in the loop reduces enemy health (no damage action, no
    /// script API for it) — so it fires only if a host mutates
    /// enemy health between ticks.
    ///
    /// Respawn after a fall: when the scene carries a respawn point
    /// (`Scene::respawn_point`), the player body is teleported there
    /// via `PhysicsWorld::set_body_position` on the fall tick (the
    /// scene object follows on the next sync). With no respawn point
    /// set the fall only records the death. The crossing check alone
    /// guarantees one death per fall.
    fn record_play_stats(&mut self, collisions: &[CollisionEvent]) {
        let player = self
            .scene
            .objects
            .iter()
            .find(|obj| obj.name.eq_ignore_ascii_case("player"))
            .map(|obj| (obj.id.clone(), obj.position.y));
        if let Some((player_id, y)) = &player {
            if let Some(prev) = self.prev_player_y {
                if prev >= KILL_PLANE_Y && *y < KILL_PLANE_Y {
                    self.play_stats.record_fall();
                    self.play_stats.record_death();
                    if let Some(point) = self.scene.respawn_point {
                        self.world.set_body_position(player_id.as_str(), point);
                    }
                }
            }
            self.prev_player_y = Some(*y);
            // Damage: started contact between the player and an
            // enemy object — one hit per contact start.
            for collision in collisions {
                let other = if collision.object_a == *player_id {
                    Some(collision.object_b.as_str())
                } else if collision.object_b == *player_id {
                    Some(collision.object_a.as_str())
                } else {
                    None
                };
                if let Some(other_id) = other {
                    if let Some(enemy) = self
                        .scene
                        .objects
                        .iter()
                        .find(|obj| obj.id == other_id)
                        .and_then(|obj| obj.enemy.as_ref())
                    {
                        self.play_stats.record_damage(enemy.damage);
                    }
                }
            }
        }
        // Kills: enemy health crossing from > 0 to <= 0.
        for obj in &self.scene.objects {
            if let Some(enemy) = &obj.enemy {
                if let Some(prev) = self.prev_enemy_health.get(&obj.id) {
                    if *prev > 0.0 && enemy.health <= 0.0 {
                        self.play_stats.record_kill();
                    }
                }
            }
        }
        self.prev_enemy_health = self
            .scene
            .objects
            .iter()
            .filter_map(|obj| {
                obj.enemy
                    .as_ref()
                    .map(|enemy| (obj.id.clone(), enemy.health))
            })
            .collect();
    }

    /// Fulfil one `SpawnObject` request: clone the template scene
    /// object (by id or name), give the copy a fresh id, place it,
    /// and add it to the scene + physics world. Unknown templates
    /// are skipped (the request stays visible in `last_applied`).
    fn spawn_object_from_template(&mut self, spawn: &SpawnRequest) {
        let Some(template) = self
            .scene
            .objects
            .iter()
            .find(|obj| obj.id == spawn.template || obj.name == spawn.template)
            .cloned()
        else {
            return;
        };
        self.spawn_counter += 1;
        let mut spawned = template;
        spawned.id = format!("{}-spawn-{}", spawned.id, self.spawn_counter);
        spawned.position = Vec3::new(spawn.position[0], spawn.position[1], spawn.position[2]);
        // A spawned copy starts with its template's enemy health
        // etc.; its physics body (if any) joins the world now.
        self.world.add_object(&spawned);
        self.scene.objects.push(spawned);
    }

    /// Register video / soft-body sessions for scene objects whose
    /// specs are not registered yet. Called at construction and
    /// once per tick (spawned objects can carry specs too).
    /// Failures are recorded in `seam_errors` and never fault the
    /// session: a video clip whose file is missing or whose decoder
    /// cannot open simply has no session, and a bad soft-body spec
    /// has no body.
    fn register_scene_specs(&mut self) {
        // Collect first: registration borrows the seams state +
        // world mutably while the scene is borrowed.
        let soft_bodies: Vec<(String, SoftBodySpec, [f32; 3])> = self
            .scene
            .objects
            .iter()
            .filter(|obj| obj.soft_body.is_some() && !self.soft_body_registered.contains(&obj.id))
            .map(|obj| {
                (
                    obj.id.clone(),
                    obj.soft_body.clone().unwrap(),
                    [obj.position.x, obj.position.y, obj.position.z],
                )
            })
            .collect();
        for (id, spec, origin) in soft_bodies {
            let result = self
                .seams
                .register_soft_body(&mut self.world, id.clone(), &spec, origin);
            // Attempted once: a failure is recorded, not retried
            // every tick (a Play restart re-attempts).
            self.soft_body_registered.insert(id.clone());
            if let Err(error) = result {
                self.seam_errors.push(format!("soft-body {id}: {error}"));
            }
        }
        #[cfg(not(target_family = "wasm"))]
        {
            let videos: Vec<(String, engine_core::VideoClip)> = self
                .scene
                .objects
                .iter()
                .filter(|obj| obj.video.is_some() && !self.video_registered.contains(&obj.id))
                .map(|obj| (obj.id.clone(), obj.video.clone().unwrap()))
                .collect();
            for (id, clip) in videos {
                let result = build_video_session(&clip, &id);
                // Attempted once: a failure is recorded, not
                // retried every tick (a Play restart re-attempts).
                self.video_registered.insert(id.clone());
                match result {
                    Ok(session) => {
                        self.seams.register_video_session(session);
                    }
                    Err(error) => self.seam_errors.push(format!("video {id}: {error}")),
                }
            }
        }
    }

    /// Match PhysicsWorld's fixed-timestep accumulator and catch-up cap,
    /// but execute the script between each individual physics tick.
    #[cfg(not(target_family = "wasm"))]
    fn step_scripted_seconds(&mut self, dt: f32) {
        if self.paused {
            return;
        }
        if dt <= 0.0 || !dt.is_finite() {
            return;
        }
        self.script_accumulator += dt;
        if !self.script_accumulator.is_finite() {
            self.script_accumulator = 0.0;
            return;
        }
        let tick_ratio = self.script_accumulator as f64 / PLAY_TIMESTEP as f64;
        let ticks = if tick_ratio >= physics::MAX_TICKS_PER_STEP as f64 {
            physics::MAX_TICKS_PER_STEP
        } else {
            let nearest_tick = tick_ratio.round();
            let rounding_tolerance = tick_ratio.abs().max(1.0) * f32::EPSILON as f64 * 2.0;
            if (tick_ratio - nearest_tick).abs() <= rounding_tolerance {
                nearest_tick as usize
            } else {
                tick_ratio.floor() as usize
            }
        };
        for _ in 0..ticks {
            self.script_accumulator = (self.script_accumulator - PLAY_TIMESTEP).max(0.0);
            if self.paused {
                self.script_accumulator = 0.0;
                break;
            }
            self.step_scripted_tick();
            if self.paused {
                // Do not carry elapsed time from after this pause-triggering
                // tick into the session after it is resumed.
                self.script_accumulator = 0.0;
                break;
            }
        }
        if self.script_accumulator >= PLAY_TIMESTEP {
            self.script_accumulator = 0.0;
        }
    }

    #[cfg(not(target_family = "wasm"))]
    fn run_script_update(&mut self) {
        let before = self.scene.clone();
        let Some(runtime) = self.script_runtime.as_mut() else {
            return;
        };
        if runtime.error.is_some() {
            return;
        }

        runtime.engine.set_scene(before.clone());
        runtime.engine.take_draw_commands();
        let result = runtime
            .engine
            .call_function::<_, ()>("on_update", (PLAY_TIMESTEP as f64,));
        let after = runtime.engine.scene();
        let error = match result {
            Ok(()) => validate_script_scene_update(&before, &after, &self.world).err(),
            Err(error) => Some(error.to_string()),
        };

        if let Some(error) = error {
            runtime.engine.set_scene(before);
            runtime.engine.take_draw_commands();
            runtime.draw_commands.clear();
            runtime.error = Some(error);
        } else {
            self.scene = after;
            runtime.draw_commands = runtime.engine.take_draw_commands();
        }
    }
}

impl editor::PlaySessionAdapter for PlaySession {
    fn scene(&self) -> &Scene {
        PlaySession::scene(self)
    }

    fn body_count(&self) -> usize {
        PlaySession::body_count(self)
    }

    fn step_ticks(&mut self, ticks: u64) {
        PlaySession::step_ticks(self, ticks);
    }

    fn play_stats(&self) -> engine_core::PlayStats {
        PlaySession::play_stats(self)
    }

    #[cfg(not(target_family = "wasm"))]
    fn script_error(&self) -> Option<&str> {
        PlaySession::script_error(self)
    }

    #[cfg(not(target_family = "wasm"))]
    fn take_script_draw_commands(&mut self) -> Vec<ScriptDrawCommand> {
        PlaySession::take_script_draw_commands(self)
    }
}

/// Create the session used by the desktop editor Play control. With an
/// open Lua/Basic buffer, this selects the persistent scripted lifecycle;
/// without one, the established physics-only session remains unchanged.
#[cfg(all(not(target_family = "wasm"), any(test, feature = "gpui")))]
fn editor_play_session(
    scene: Scene,
    source: Option<editor::PlayScriptSource>,
) -> Result<Box<dyn editor::PlaySessionAdapter>, String> {
    let session = match source {
        Some(source) => PlaySession::new_with_script(scene, source.language, &source.source)?,
        None => PlaySession::new(scene),
    };
    Ok(Box::new(session))
}

/// Check the parts of a scene object that determine PhysicsWorld membership
/// or body state. These fields are deliberately compared explicitly to avoid
/// serializing the whole scene on every fixed tick.
#[cfg(not(target_family = "wasm"))]
fn physics_state_matches(a: &engine_core::GameObject, b: &engine_core::GameObject) -> bool {
    a.kind == b.kind
        && a.position == b.position
        && a.rotation == b.rotation
        && a.scale == b.scale
        && a.physics.enabled == b.physics.enabled
        && a.physics.is_static == b.physics.is_static
        && a.physics.mass_kg == b.physics.mass_kg
        && a.physics.friction == b.physics.friction
        && a.physics.restitution == b.physics.restitution
        && a.physics.gravity_scale == b.physics.gravity_scale
        && a.physics.ccd == b.physics.ccd
        && a.physics.shape == b.physics.shape
        && a.auto_collider.enabled == b.auto_collider.enabled
        && a.auto_collider.picked == b.auto_collider.picked
        && a.auto_collider.manual_override == b.auto_collider.manual_override
}

#[cfg(not(target_family = "wasm"))]
fn could_be_physics_body(object: &engine_core::GameObject) -> bool {
    matches!(
        object.kind,
        engine_core::ObjectKind::Sprite2d
            | engine_core::ObjectKind::Model3d
            | engine_core::ObjectKind::Box3d
    ) && (object.physics.enabled || object.auto_collider.enabled)
}

#[cfg(not(target_family = "wasm"))]
fn validate_script_scene_update(
    before: &Scene,
    after: &Scene,
    world: &PhysicsWorld,
) -> Result<(), String> {
    let before_by_id: HashMap<&str, &engine_core::GameObject> = before
        .objects
        .iter()
        .map(|object| (object.id.as_str(), object))
        .collect();
    let after_by_id: HashMap<&str, &engine_core::GameObject> = after
        .objects
        .iter()
        .map(|object| (object.id.as_str(), object))
        .collect();

    for (id, old) in &before_by_id {
        match after_by_id.get(*id) {
            Some(new) if could_be_physics_body(old) || could_be_physics_body(new) => {
                if !physics_state_matches(old, new) {
                    return Err(format!(
                        "on_update changed physics-relevant state for object `{}`; this session cannot write script changes through to PhysicsWorld",
                        old.id
                    ));
                }
            }
            Some(_) => {}
            None if world.position_of(id).is_some() => {
                return Err(format!(
                    "on_update removed physics body `{}`; this session cannot reconcile PhysicsWorld topology",
                    id
                ));
            }
            None => {}
        }
    }
    for (id, new) in &after_by_id {
        if !before_by_id.contains_key(*id) && could_be_physics_body(new) {
            return Err(format!(
                "on_update added physics-capable object `{}`; this session cannot reconcile PhysicsWorld topology",
                id
            ));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// MCP stepper — the same stepping as a host-injected callback
// ---------------------------------------------------------------------------
/// Build one video session from a scene object's `VideoClip`
/// spec: asset + loop + volume from the clip, decoded by the
/// native ffmpeg CLI decoder. `autoplay` clips start playing.
/// Non-wasm only — wasm has no ffmpeg CLI decoder, so wasm
/// sessions never register video (see `register_scene_specs`).
/// `Err` when the asset path has an unsupported format, the file
/// is missing, or the decoder cannot open it; the caller records
/// the error and carries on without a session.
#[cfg(not(target_family = "wasm"))]
fn build_video_session(
    clip: &engine_core::VideoClip,
    id: &str,
) -> Result<Box<dyn play_seams::VideoSession>, String> {
    let asset = VideoAsset::new(id, &clip.asset)
        .map_err(|error| error.to_string())?
        .with_loop(clip.loop_play)
        .with_volume(clip.volume);
    let player = VideoPlayer::new(asset);
    let mut session = VideoPlaybackSession::new(player, FfmpegCliDecoder::new());
    session.open().map_err(|error| error.to_string())?;
    if clip.autoplay {
        session.play().map_err(|error| error.to_string())?;
    }
    Ok(Box::new(session))
}

/// Convert one event row into a built-in SFX only when this narrow
/// runtime slice can faithfully execute it. Unknown asset paths,
/// triggers, conditions and actions remain unhandled.
#[cfg(any(test, all(feature = "native-audio", not(target_family = "wasm"))))]
fn start_event_sfx(row: &EventRow) -> Option<SfxParams> {
    if !row.enabled
        || row.when != "on_start"
        || row.condition != "always"
        || row.action != "play_sound"
    {
        return None;
    }
    let name = row.action_arg.as_deref()?.trim();
    if name.eq_ignore_ascii_case("jump") {
        Some(sfx::jump())
    } else if name.eq_ignore_ascii_case("coin") {
        Some(sfx::coin())
    } else if name.eq_ignore_ascii_case("explosion") {
        Some(sfx::explosion())
    } else if name.eq_ignore_ascii_case("hit") {
        Some(sfx::hit())
    } else {
        None
    }
}

/// The real-physics stepper for the MCP server, in the callback form
/// `mcp_server::PhysicsStepper` takes: `(&mut scene, steps) -> stepped`.
///
/// Each call rebuilds the physics world from the server's current
/// scene (automatic collision setup, picks written back), steps
/// `steps` fixed ticks, and syncs positions back. It always returns
/// `true` — the physics crate is present in-process, so there is no
/// "could not step" case here. The app attaches this to the MCP
/// `SharedState` it hosts (editor chat session + `--mcp-stdio` /
/// `--mcp-http` modes) so `run_play_test` reports
/// `live_physics: true` and moves bodies for real.
pub fn real_physics_stepper() -> mcp_server::PhysicsStepper {
    mcp_server::PhysicsStepper(Arc::new(|scene: &mut Scene, steps: u64| -> bool {
        let mut world = PhysicsWorld::from_scene_auto(scene);
        for _ in 0..steps {
            world.step_tick();
        }
        world.sync_to_scene(scene);
        true
    }))
}

// ---------------------------------------------------------------------------
// Project save / load — GDevelop-JSON-compatible
// ---------------------------------------------------------------------------

/// Wrap one scene in a new project named `name`.
pub fn project_from_scene(name: &str, scene: Scene) -> Project {
    Project {
        scenes: vec![scene],
        ..Project::new(name)
    }
}

/// Save a project as pretty JSON to `path` (parent dirs are created).
pub fn save_project(project: &Project, path: &Path) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    std::fs::write(path, project.to_json()?)?;
    Ok(())
}

/// Load a project from `path` (JSON written by [`save_project`], or
/// any `engine_core::Project::from_json`-compatible file).
pub fn load_project(path: &Path) -> anyhow::Result<Project> {
    let text = std::fs::read_to_string(path)?;
    Ok(Project::from_json(&text)?)
}

// ---------------------------------------------------------------------------
// CLI runner
// ---------------------------------------------------------------------------

/// The exact line `--version` prints (also the first line of
/// `--help`). Kept as one constant so the two can never drift.
pub const VERSION_LINE: &str = "stanbeyond-engine 0.1.2 — STANBEYOND Spark";

fn usage() -> String {
    format!(
        "{VERSION_LINE}\n\
         \n\
         Usage:\n\
         \x20 stanbeyond-engine                  launch the GPUI editor (desktop)\n\
         \x20 stanbeyond-engine --version        print the version\n\
         \x20 stanbeyond-engine --help           print this help\n\
         \x20 stanbeyond-engine --mcp-stdio      MCP server on stdio (live physics)\n\
         \x20 stanbeyond-engine --mcp-http [ADDR] MCP server on localhost HTTP\n\
         \x20 \x20 \x20 \x20 \x20 \x20 \x20 \x20 \x20 \x20 \x20 \x20 \x20 \x20 \x20 \x20 \x20 \x20 \x20 (default ADDR {})\n\
         \x20 stanbeyond-engine --project PATH   open project file PATH in the editor\n\
         \x20 stanbeyond-engine --smoke-secs N   launch the editor, auto-quit after N seconds\n\
         \n\
         BYOK AI for the in-app chat comes from the environment:\n\
         \x20 STANBEYOND_BYOK_BASE_URL, STANBEYOND_BYOK_API_KEY, STANBEYOND_BYOK_MODEL.\n\
         \x20 Without STANBEYOND_BYOK_BASE_URL the chat starts without an LLM endpoint\n\
         \x20 (MCP tools still work); the MCP server still auto-starts in-process.",
        mcp_server::DEFAULT_HTTP_ADDR
    )
}

/// Run the app from already-split arguments (including the program
/// name at index 0). Returns the process exit code; the caller exits
/// with it. `--version` / `--help` / bad flags never launch the
/// editor, so they are safe to call from tests.
pub fn run(args: &[String]) -> i32 {
    // `run` is public and may be called without a process-style argv
    // (for example, by an embedding application or a test).
    if args.is_empty() {
        eprintln!("stanbeyond-engine: missing program name");
        eprintln!("{}", usage());
        return 2;
    }
    let flags = args.get(1..).unwrap_or_default();
    if flags.iter().any(|a| a == "--version") {
        println!("{VERSION_LINE}");
        return 0;
    }
    if flags.iter().any(|a| a == "--help" || a == "-h") {
        println!("{}", usage());
        return 0;
    }
    if flags.iter().any(|a| a == "--mcp-stdio") {
        let state = mcp_server::EngineState::new_shared();
        mcp_server::EngineState::attach_physics_stepper(&state, real_physics_stepper());
        mcp_server::serve_stdio(&state);
        return 0;
    }
    if let Some(pos) = flags.iter().position(|a| a == "--mcp-http") {
        let addr = flags
            .get(pos + 1)
            .filter(|a| !a.starts_with('-'))
            .cloned()
            .unwrap_or_else(|| mcp_server::DEFAULT_HTTP_ADDR.to_string());
        let state = mcp_server::EngineState::new_shared();
        mcp_server::EngineState::attach_physics_stepper(&state, real_physics_stepper());
        eprintln!("stanbeyond-engine: MCP listening on http://{addr}/mcp (live physics)");
        if let Err(e) = mcp_server::serve_http_on(&state, &addr) {
            eprintln!("stanbeyond-engine: MCP HTTP server failed: {e}");
            return 1;
        }
        return 0;
    }

    // Editor launch: optional --project PATH, optional --smoke-secs N.
    let mut project_path: Option<PathBuf> = None;
    let mut smoke_secs: Option<u64> = None;
    let mut i = 0;
    while i < flags.len() {
        match flags[i].as_str() {
            "--project" => {
                let Some(p) = flags.get(i + 1) else {
                    eprintln!("stanbeyond-engine: --project needs a path");
                    eprintln!("{}", usage());
                    return 2;
                };
                project_path = Some(PathBuf::from(p));
                i += 2;
            }
            "--smoke-secs" => {
                let Some(n) = flags.get(i + 1).and_then(|s| s.parse::<u64>().ok()) else {
                    eprintln!("stanbeyond-engine: --smoke-secs needs a number of seconds");
                    eprintln!("{}", usage());
                    return 2;
                };
                smoke_secs = Some(n);
                i += 2;
            }
            other => {
                eprintln!("stanbeyond-engine: unknown argument: {other}");
                eprintln!("{}", usage());
                return 2;
            }
        }
    }

    let scene = match &project_path {
        Some(path) => match load_project(path) {
            Ok(project) => {
                println!(
                    "stanbeyond-engine: loaded project '{}' from {}",
                    project.name,
                    path.display()
                );
                project
                    .scenes
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| engine_core::Scene {
                        name: "Main".to_string(),
                        objects: vec![],
                        events: vec![],
                        active_camera_id: None,
                        background: [0.1, 0.12, 0.18],
                        lighting_quality: engine_core::QualityMode::Auto,
                        frame_gen: engine_core::FrameGenMode::Auto,
                        respawn_point: None,
                    })
            }
            Err(e) => {
                eprintln!(
                    "stanbeyond-engine: could not load project {}: {e}",
                    path.display()
                );
                return 1;
            }
        },
        None => engine_core::example_scene(),
    };
    let project_path = project_path.unwrap_or_else(|| PathBuf::from(DEFAULT_PROJECT_PATH));

    launch_editor(scene, project_path, smoke_secs)
}

/// Launch the GPUI editor shell (desktop). With the `gpui` feature
/// this opens the real window; without it the build cannot offer a
/// desktop editor and says so honestly instead of pretending.
#[cfg(feature = "gpui")]
fn launch_editor(scene: Scene, project_path: PathBuf, smoke_secs: Option<u64>) -> i32 {
    let state = editor::EditorState::new(scene);
    let opts = editor::shell::ShellOptions {
        project_path,
        auto_quit_after: smoke_secs.map(std::time::Duration::from_secs),
    };
    #[cfg(not(target_family = "wasm"))]
    {
        editor::shell::launch_editor_with_play_factory(state, opts, Box::new(editor_play_session))
    }
    #[cfg(target_family = "wasm")]
    {
        editor::shell::launch_editor(state, opts)
    }
}

#[cfg(not(feature = "gpui"))]
fn launch_editor(_scene: Scene, _project_path: PathBuf, _smoke_secs: Option<u64>) -> i32 {
    eprintln!(
        "stanbeyond-engine: the desktop editor needs the GPUI shell — rebuild with \
         `cargo run -p stanbeyond-engine --features gpui` (default features include it; \
         this binary was built with --no-default-features)."
    );
    2
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_core::{EnemyComponent, GameObject, Shape, Vec3};

    fn empty_scene() -> Scene {
        Scene {
            name: "Test".to_string(),
            objects: vec![],
            events: vec![],
            active_camera_id: None,
            background: [0.1, 0.12, 0.18],
            lighting_quality: engine_core::QualityMode::Auto,
            frame_gen: engine_core::FrameGenMode::Auto,
            respawn_point: None,
        }
    }

    fn event_row(
        when: &str,
        when_arg: Option<&str>,
        condition: &str,
        action: &str,
        target: Option<&str>,
        arg: Option<&str>,
    ) -> EventRow {
        let mut row = EventRow::new(when, condition, action);
        row.when_arg = when_arg.map(str::to_string);
        row.action_target = target.map(str::to_string);
        row.action_arg = arg.map(str::to_string);
        row
    }

    fn falling_box_scene() -> Scene {
        let mut scene = Scene {
            name: "Main".to_string(),
            objects: vec![],
            events: vec![],
            active_camera_id: None,
            background: [0.1, 0.12, 0.18],
            lighting_quality: engine_core::QualityMode::Auto,
            frame_gen: engine_core::FrameGenMode::Auto,
            respawn_point: None,
        };
        // Dynamic box 10 units up; a static ground slab underneath.
        let mut ball = GameObject::model_3d("obj-ball", "Ball", "models/ball.glb");
        ball.position = Vec3::new(0.0, 10.0, 0.0);
        ball.physics.enabled = true;
        ball.physics.is_static = false;
        ball.physics.shape = Shape::Box;
        scene.objects.push(ball);
        let mut ground = GameObject::model_3d("obj-ground", "Ground", "models/ground.glb");
        ground.position = Vec3::new(0.0, -1.0, 0.0);
        ground.scale = Vec3::new(20.0, 1.0, 20.0);
        ground.physics.enabled = true;
        ground.physics.is_static = true;
        ground.physics.shape = Shape::Box;
        scene.objects.push(ground);
        scene
    }

    #[cfg(not(target_family = "wasm"))]
    fn script_marker_scene() -> Scene {
        let mut scene = Scene {
            name: "Scripted Main".to_string(),
            objects: vec![],
            events: vec![],
            active_camera_id: None,
            background: [0.1, 0.12, 0.18],
            lighting_quality: engine_core::QualityMode::Auto,
            frame_gen: engine_core::FrameGenMode::Auto,
            respawn_point: None,
        };
        let mut marker = GameObject::sprite_2d("script-marker", "Marker", "");
        marker.kind = engine_core::ObjectKind::Text;
        scene.objects.push(marker);
        scene
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn lua_and_basic_share_the_persistent_play_lifecycle() {
        let cases = [
            (
                "Lua",
                ScriptLanguage::Lua,
                r#"
                    function on_start()
                        move_object("script-marker", 1, 0, 0)
                    end
                    function on_update(dt)
                        local x = get_property("script-marker", "x")
                        move_object("script-marker", x + 1, 0, 0)
                        draw_circle(x, 5, 1, 1, 0, 0, 1)
                    end
                "#,
            ),
            (
                "STANBEYOND Basic",
                ScriptLanguage::Basic,
                "FUNCTION on_start()\n\
                 move_object(\"script-marker\", 1, 0, 0)\n\
                 ENDFUNCTION\n\
                 FUNCTION on_update(dt)\n\
                 x = get_property(\"script-marker\", \"x\")\n\
                 move_object(\"script-marker\", x + 1, 0, 0)\n\
                 DRAW CIRCLE x, 5, 1, 1, 0, 0, 1\n\
                 ENDFUNCTION",
            ),
        ];

        for (language_name, language, source) in cases {
            let mut session = PlaySession::new_with_script(script_marker_scene(), language, source)
                .unwrap_or_else(|error| panic!("{language_name} session: {error}"));
            assert!(session.script_runtime_running(), "{language_name} starts");
            let marker = session
                .scene()
                .objects
                .iter()
                .find(|object| object.id == "script-marker")
                .unwrap();
            assert_eq!(marker.position.x, 1.0, "{language_name} startup runs once");

            // Fractional elapsed time waits for one complete tick; the
            // accumulator path then runs once per tick, including catch-up.
            session.step_seconds(PLAY_TIMESTEP / 2.0);
            assert_eq!(session.tick_count(), 0, "{language_name} half tick waits");
            session.step_seconds(PLAY_TIMESTEP / 2.0);
            assert_eq!(session.tick_count(), 1, "{language_name} tick completes");
            session.step_ticks(1);
            session.step_seconds(PLAY_TIMESTEP * 2.0);
            assert_eq!(session.tick_count(), 4, "{language_name} tick count");
            let marker = session
                .scene()
                .objects
                .iter()
                .find(|object| object.id == "script-marker")
                .unwrap();
            assert_eq!(marker.position.x, 5.0, "{language_name} updates per tick");

            let commands = session.take_script_draw_commands();
            assert_eq!(commands.len(), 1, "only the latest tick output is exposed");
            assert!(matches!(
                commands.as_slice(),
                [ScriptDrawCommand::Circle { x: 4.0, .. }]
            ));
            assert!(session.script_error().is_none());
        }
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn scripted_step_seconds_does_not_accumulate_time_while_paused() {
        let source = "function on_start() end\nfunction on_update(dt) end";
        let mut session =
            PlaySession::new_with_script(script_marker_scene(), ScriptLanguage::Lua, source)
                .unwrap();
        let half_tick = PLAY_TIMESTEP / 2.0;

        session.set_paused(true);
        session.step_seconds(half_tick);
        assert_eq!(session.tick_count(), 0);

        session.set_paused(false);
        session.step_seconds(half_tick);
        assert_eq!(session.tick_count(), 0, "paused elapsed time is discarded");
        session.step_seconds(half_tick);
        assert_eq!(
            session.tick_count(),
            1,
            "active elapsed time still accumulates"
        );
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn scripted_pause_discards_fractional_backlog_before_resume() {
        let mut scene = script_marker_scene();
        scene.events.push(event_row(
            "on_start",
            None,
            "always",
            "pause_game",
            None,
            None,
        ));
        let source = "function on_start() end\nfunction on_update(dt) end";
        let mut session = PlaySession::new_with_script(scene, ScriptLanguage::Lua, source).unwrap();

        session.step_seconds(PLAY_TIMESTEP * 1.5);
        assert_eq!(session.tick_count(), 1);
        assert!(session.paused());

        session.set_paused(false);
        session.step_seconds(PLAY_TIMESTEP / 2.0);
        assert_eq!(session.tick_count(), 1, "post-pause fraction was discarded");
        session.step_seconds(PLAY_TIMESTEP / 2.0);
        assert_eq!(session.tick_count(), 2);
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn editor_play_factory_runs_selected_lua_and_basic_and_keeps_physics_only_mode() {
        let cases = [
            (
                "Lua",
                ScriptLanguage::Lua,
                "function on_start() move_object(\"script-marker\", 1, 0, 0) end\n\
                 function on_update(dt) move_object(\"script-marker\", get_property(\"script-marker\", \"x\") + 1, 0, 0) end",
            ),
            (
                "STANBEYOND Basic",
                ScriptLanguage::Basic,
                "FUNCTION on_start()\n\
                 move_object(\"script-marker\", 1, 0, 0)\n\
                 ENDFUNCTION\n\
                 FUNCTION on_update(dt)\n\
                 move_object(\"script-marker\", get_property(\"script-marker\", \"x\") + 1, 0, 0)\n\
                 ENDFUNCTION",
            ),
        ];

        for (language_name, language, source) in cases {
            let mut session = editor_play_session(
                script_marker_scene(),
                Some(editor::PlayScriptSource {
                    language,
                    source: source.to_string(),
                }),
            )
            .unwrap_or_else(|error| panic!("{language_name} editor Play: {error}"));
            assert_eq!(session.scene().objects[0].position.x, 1.0);
            session.step_ticks(1);
            assert_eq!(session.scene().objects[0].position.x, 2.0);
            assert!(session.script_error().is_none());
        }

        let mut physics_only = editor_play_session(falling_box_scene(), None).unwrap();
        assert_eq!(physics_only.body_count(), 2);
        physics_only.step_ticks(1);
        assert!(physics_only.scene().objects[0].position.y < 10.0);
        assert!(physics_only.script_error().is_none());
        assert!(physics_only.take_script_draw_commands().is_empty());
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn editor_play_adapter_forwards_ordered_startup_and_latest_lua_basic_draws() {
        let cases = [
            (
                ScriptLanguage::Lua,
                "function on_start()\n\
                 draw_rect(1, 2, 3, 4, 1, 0, 0, 1)\n\
                 draw_circle(5, 6, 2, 0, 1, 0, 1)\n\
                 end\n\
                 function on_update(dt)\n\
                 draw_line(1, 2, 3, 4, 2, 0, 0, 1, 1)\n\
                 draw_cubic_bezier(0, 0, 1, 2, 3, 4, 5, 6, 2, 1, 1, 0, 1)\n\
                 end",
            ),
            (
                ScriptLanguage::Basic,
                "FUNCTION on_start()\n\
                 DRAW RECT 1, 2, 3, 4, 1, 0, 0, 1\n\
                 DRAW CIRCLE 5, 6, 2, 0, 1, 0, 1\n\
                 ENDFUNCTION\n\
                 FUNCTION on_update(dt)\n\
                 DRAW LINE 1, 2, 3, 4, 2, 0, 0, 1, 1\n\
                 DRAW BEZIER 0, 0, 1, 2, 3, 4, 5, 6, 2, 1, 1, 0, 1\n\
                 ENDFUNCTION",
            ),
        ];
        let mut lua_tick_output = None;

        for (language, source) in cases {
            let mut session = editor_play_session(
                script_marker_scene(),
                Some(editor::PlayScriptSource {
                    language,
                    source: source.to_string(),
                }),
            )
            .unwrap();
            let startup = session.take_script_draw_commands();
            assert!(matches!(
                startup.as_slice(),
                [
                    ScriptDrawCommand::Rect { x: 1.0, .. },
                    ScriptDrawCommand::Circle { x: 5.0, .. }
                ]
            ));

            session.step_ticks(1);
            let tick_output = session.take_script_draw_commands();
            assert!(matches!(
                tick_output.as_slice(),
                [
                    ScriptDrawCommand::Line { .. },
                    ScriptDrawCommand::CubicBezier { .. }
                ]
            ));
            if language == ScriptLanguage::Lua {
                lua_tick_output = Some(tick_output);
            } else {
                assert_eq!(tick_output, lua_tick_output.clone().unwrap());
            }
            assert!(session.script_error().is_none());
        }

        let mut faulted = editor_play_session(
            script_marker_scene(),
            Some(editor::PlayScriptSource {
                language: ScriptLanguage::Lua,
                source: "function on_start() end\n\
                         function on_update(dt)\n\
                         draw_circle(1, 2, 1, 1, 0, 0, 1)\n\
                         error('failed update')\n\
                         end"
                .to_string(),
            }),
        )
        .unwrap();
        faulted.step_ticks(1);
        assert!(faulted.script_error().is_some());
        assert!(faulted.take_script_draw_commands().is_empty());
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn script_callback_error_rolls_back_scene_and_draws_then_faults_runtime() {
        let source = r#"
            function on_start() end
            function on_update(dt)
                move_object("script-marker", 99, 0, 0)
                draw_circle(10, 10, 2, 1, 0, 0, 1)
                error("intentional callback failure")
            end
        "#;
        let mut session =
            PlaySession::new_with_script(script_marker_scene(), ScriptLanguage::Lua, source)
                .unwrap();

        session.step_ticks(1);
        assert!(!session.script_runtime_running());
        assert!(session
            .script_error()
            .unwrap()
            .contains("intentional callback failure"));
        assert_eq!(session.scene().objects[0].position.x, 0.0);
        assert!(session.take_script_draw_commands().is_empty());

        // A fault is terminal for script execution, while physics/session
        // ticking continues and does not rerun the partially failed callback.
        session.step_ticks(1);
        assert_eq!(session.tick_count(), 2);
        assert_eq!(session.scene().objects[0].position.x, 0.0);
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn scripted_updates_cannot_desynchronize_live_physics_bodies() {
        let source = r#"
            function on_start()
                move_object("obj-ball", 5, 10, 0)
            end
            function on_update(dt)
                move_object("obj-ball", 99, 10, 0)
                draw_rect(1, 2, 3, 4, 1, 0, 0, 1)
            end
        "#;
        let mut session =
            PlaySession::new_with_script(falling_box_scene(), ScriptLanguage::Lua, source).unwrap();

        assert_eq!(
            session.scene().objects[0].position.x,
            5.0,
            "startup scene changes are included when the initial physics world is built"
        );
        session.step_ticks(1);
        let ball = session
            .scene()
            .objects
            .iter()
            .find(|object| object.id == "obj-ball")
            .unwrap();
        assert_eq!(ball.position.x, 5.0, "script transform is rolled back");
        assert!(ball.position.y < 10.0, "physics sync remains authoritative");
        assert!(session
            .script_error()
            .unwrap()
            .contains("physics-relevant state"));
        assert!(session.take_script_draw_commands().is_empty());
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn scripted_updates_reject_unreconciled_physics_topology_changes() {
        let source = r#"
            function on_start() end
            function on_update(dt)
                create_object("new-body", "sprite", 0, 0, 0)
                draw_circle(10, 10, 2, 1, 0, 0, 1)
            end
        "#;
        let mut session =
            PlaySession::new_with_script(script_marker_scene(), ScriptLanguage::Lua, source)
                .unwrap();

        session.step_ticks(1);
        assert_eq!(session.scene().objects.len(), 1);
        assert_eq!(session.body_count(), 0);
        assert!(session
            .script_error()
            .unwrap()
            .contains("added physics-capable object"));
        assert!(session.take_script_draw_commands().is_empty());
    }

    #[test]
    fn start_sound_dispatch_only_accepts_enabled_always_builtin_rows() {
        let mut row = EventRow::new("on_start", "always", "play_sound");
        row.action_arg = Some("coin".to_string());
        assert_eq!(start_event_sfx(&row).unwrap().name, "coin");

        row.action_arg = Some("sounds/coin.wav".to_string());
        assert!(
            start_event_sfx(&row).is_none(),
            "asset decoding is not wired"
        );
        row.action_arg = Some("jump".to_string());
        row.condition = "is_visible".to_string();
        assert!(
            start_event_sfx(&row).is_none(),
            "conditions are not dispatched"
        );
        row.condition = "always".to_string();
        row.when = "on_collision".to_string();
        assert!(
            start_event_sfx(&row).is_none(),
            "other triggers are not dispatched"
        );
        row.when = "on_start".to_string();
        row.enabled = false;
        assert!(start_event_sfx(&row).is_none(), "disabled rows do not fire");
    }

    #[test]
    fn lua_and_basic_start_sound_rows_reach_the_same_native_preset_dispatch() {
        let cases = [
            (
                "Lua",
                false,
                r#"add_event_row("on_start", "always", "play_sound", nil, nil, nil, "coin")"#,
            ),
            ("Basic", true, "ON START\n  PLAY SOUND \"coin\"\nENDON"),
        ];

        for (language, is_basic, source) in cases {
            let engine = scripting::ScriptEngine::new().unwrap();
            if is_basic {
                engine.run_basic(source).unwrap();
            } else {
                engine.run_lua(source).unwrap();
            }
            let events = &engine.scene().events;
            assert_eq!(events.len(), 1, "{language} registers one event row");
            let params = start_event_sfx(&events[0])
                .unwrap_or_else(|| panic!("{language} startup sound row is not dispatched"));
            assert_eq!(params.name, "coin", "{language} selects the same preset");
        }
    }

    #[test]
    fn play_session_steps_real_physics_and_syncs_positions() {
        let mut session = PlaySession::new(falling_box_scene());
        assert_eq!(session.body_count(), 2, "ball + ground both get bodies");
        let y0 = session.scene().objects[0].position.y;
        assert!((y0 - 10.0).abs() < 1e-6);
        session.step_ticks(180);
        assert_eq!(session.tick_count(), 180);
        let y1 = session.scene().objects[0].position.y;
        assert!(
            y1 < y0,
            "a dynamic body must fall under gravity (y {y0} -> {y1})"
        );
        // It lands on the ground slab (top at y=-0.5) instead of
        // falling through: after 3 s of falling it is at rest on it.
        assert!(
            y1 > -0.5 && y1 < 2.0,
            "ball must rest on the ground slab, got y={y1}"
        );
        // The static ground never moves.
        assert!((session.scene().objects[1].position.y - -1.0).abs() < 1e-6);
    }

    #[test]
    fn play_session_step_seconds_accumulates_fixed_ticks() {
        let mut session = PlaySession::new(falling_box_scene());
        session.step_seconds(0.5);
        assert_eq!(session.tick_count(), 30);
        let y = session.scene().objects[0].position.y;
        assert!(y < 10.0 && y > 8.0, "half a second of falling: y={y}");
    }

    #[test]
    fn step_seconds_tick_count_preserves_fraction_and_respects_catch_up_cap() {
        let mut session = PlaySession::new(falling_box_scene());
        let half_tick = PLAY_TIMESTEP / 2.0;
        session.step_seconds(half_tick);
        assert_eq!(
            session.tick_count(),
            0,
            "a partial tick is not simulated yet"
        );
        session.step_seconds(half_tick);
        assert_eq!(
            session.tick_count(),
            1,
            "the accumulated full tick is simulated"
        );

        // Physics drops backlog beyond its per-call cap, so count only
        // the fixed ticks actually run, not all elapsed frame time.
        session.step_seconds(PLAY_TIMESTEP * 1_000.0);
        assert_eq!(session.tick_count(), 1 + physics::MAX_TICKS_PER_STEP as u64);
    }

    #[test]
    fn real_physics_stepper_moves_a_body() {
        let stepper = real_physics_stepper();
        let mut scene = falling_box_scene();
        assert!(stepper.0(&mut scene, 30));
        let y = scene.objects[0].position.y;
        assert!(y < 10.0 && y > 8.5, "30 ticks of falling: y={y}");
    }

    #[test]
    fn project_save_load_round_trip() {
        let dir = std::env::temp_dir().join(format!("stanbeyond-app-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("roundtrip.json");
        let scene = falling_box_scene();
        let project = project_from_scene("RoundTrip", scene);
        save_project(&project, &path).unwrap();
        assert!(path.is_file());
        let back = load_project(&path).unwrap();
        assert_eq!(back.name, "RoundTrip");
        assert_eq!(back.scenes.len(), 1);
        assert_eq!(back.scenes[0].objects.len(), 2);
        assert!((back.scenes[0].objects[0].position.y - 10.0).abs() < 1e-6);
        assert_eq!(back.scenes[0].objects[0].id, "obj-ball");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn project_load_missing_file_errors() {
        let missing = std::env::temp_dir().join("stanbeyond-app-test-no-such-project.json");
        assert!(load_project(&missing).is_err());
    }

    #[test]
    fn version_line_names_spark() {
        // (d) `--version` prints the engine name, not just the
        // bare version: the binary run below is the live proof,
        // this pins the string `run` prints.
        assert_eq!(VERSION_LINE, "stanbeyond-engine 0.1.2 — STANBEYOND Spark");
        assert!(VERSION_LINE.contains("STANBEYOND Spark"));
        assert!(usage().starts_with(VERSION_LINE));
    }

    #[test]
    fn run_empty_args_returns_usage_error() {
        assert_eq!(run(&[]), 2);
    }

    #[test]
    fn run_version_help_and_unknown_flags() {
        assert_eq!(
            run(&["stanbeyond-engine".to_string(), "--version".to_string()]),
            0
        );
        assert_eq!(
            run(&["stanbeyond-engine".to_string(), "--help".to_string()]),
            0
        );
        assert_eq!(
            run(&["stanbeyond-engine".to_string(), "--bogus".to_string()]),
            2
        );
        assert_eq!(
            run(&["stanbeyond-engine".to_string(), "--project".to_string()]),
            2
        );
        assert_eq!(
            run(&[
                "stanbeyond-engine".to_string(),
                "--smoke-secs".to_string(),
                "abc".to_string()
            ]),
            2
        );
    }

    #[test]
    fn play_tick_evaluates_event_rows_once_and_destroy_feeds_on_destroy() {
        let mut scene = empty_scene();
        scene
            .objects
            .push(GameObject::sprite_2d("obj-coin", "Coin", ""));
        scene
            .objects
            .push(GameObject::sprite_2d("obj-vase", "Vase", ""));
        scene.events.push(event_row(
            "on_start",
            None,
            "always",
            "add_score",
            None,
            Some("5"),
        ));
        scene.events.push(event_row(
            "every_frame",
            None,
            "always",
            "add_score",
            None,
            Some("1"),
        ));
        scene.events.push(event_row(
            "every_frame",
            None,
            "always",
            "destroy_object",
            Some("obj-vase"),
            None,
        ));
        scene.events.push(event_row(
            "on_destroy",
            Some("Vase"),
            "always",
            "add_score",
            None,
            Some("10"),
        ));
        let mut session = PlaySession::new(scene);

        session.step_ticks(1);
        assert_eq!(session.score(), 6, "on_start 5 + every_frame 1");
        assert_eq!(session.last_applied_actions().score_delta, 6);
        assert!(
            !session
                .scene()
                .objects
                .iter()
                .any(|obj| obj.id == "obj-vase"),
            "destroyed object leaves the scene"
        );
        assert_eq!(session.destroyed_last_tick(), ["obj-vase"]);
        assert!(session.last_seams_report().is_some(), "seams tick ran");

        session.step_ticks(1);
        assert_eq!(session.score(), 17, "every_frame 1 + on_destroy 10");
        assert!(session.destroyed_last_tick().is_empty());
        // on_start never refires.
        session.step_ticks(1);
        assert_eq!(session.score(), 18);
    }

    #[test]
    fn play_tick_destroy_by_name_feeds_name_to_on_destroy() {
        let mut scene = empty_scene();
        scene
            .objects
            .push(GameObject::sprite_2d("obj-vase", "Vase", ""));
        scene.events.push(event_row(
            "every_frame",
            None,
            "always",
            "destroy_object",
            Some("Vase"),
            None,
        ));
        scene.events.push(event_row(
            "on_destroy",
            Some("Vase"),
            "always",
            "add_score",
            None,
            Some("7"),
        ));
        let mut session = PlaySession::new(scene);

        session.step_ticks(1);
        assert_eq!(session.destroyed_last_tick(), ["obj-vase"]);
        session.step_ticks(1);
        assert_eq!(
            session.score(),
            7,
            "on_destroy matches the removed object's name"
        );
    }

    #[test]
    fn play_tick_destroy_event_removes_physics_body() {
        // A `destroy_object` row must drop the body from the
        // physics world as well as the object from the scene, or
        // the collider keeps colliding as a ghost.
        let mut scene = empty_scene();
        for (id, name) in [("obj-coin", "Coin"), ("obj-vase", "Vase")] {
            let mut obj = GameObject::sprite_2d(id, name, "");
            obj.physics.enabled = true;
            obj.physics.is_static = false;
            obj.physics.shape = Shape::Box;
            scene.objects.push(obj);
        }
        scene.events.push(event_row(
            "every_frame",
            None,
            "always",
            "destroy_object",
            Some("obj-vase"),
            None,
        ));
        let mut session = PlaySession::new(scene);
        assert_eq!(session.body_count(), 2);
        session.step_ticks(1);
        assert!(
            !session
                .scene()
                .objects
                .iter()
                .any(|obj| obj.id == "obj-vase"),
            "destroyed object leaves the scene"
        );
        assert_eq!(
            session.body_count(),
            1,
            "destroyed object's body leaves the physics world with it"
        );
        // The surviving body is still addressable and simulating.
        session.step_ticks(1);
        assert_eq!(session.body_count(), 1);
    }

    #[test]
    fn play_tick_move_object_event_teleports_physics_body() {
        // A `move_to` row must move the BODY, not just the scene
        // object: without the teleport the next sync overwrites
        // the scene position from the unmoved body. `on_start`
        // fires once, so later ticks prove the body itself moved —
        // after two ticks the scene position must still be at the
        // target (x = 3), not back at the body's old x = 0.
        let mut scene = empty_scene();
        let mut obj = GameObject::sprite_2d("obj-crate", "Crate", "");
        obj.position = Vec3::new(0.0, 5.0, 0.0);
        obj.physics.enabled = true;
        obj.physics.is_static = false;
        obj.physics.shape = Shape::Box;
        scene.objects.push(obj);
        scene.events.push(event_row(
            "on_start",
            None,
            "always",
            "move_to",
            Some("obj-crate"),
            Some("3,4,0"),
        ));
        let mut session = PlaySession::new(scene);
        session.step_ticks(2);
        let pos = session.scene().objects[0].position;
        assert!(
            (pos.x - 3.0).abs() < 0.05 && (pos.y - 4.0).abs() < 0.05,
            "MoveObject move sticks across syncs: ({}, {}) (unmoved body would read ~(0, 4.99))",
            pos.x,
            pos.y
        );
    }

    #[test]
    fn play_tick_records_fall_and_death_once_below_kill_plane() {
        let mut scene = empty_scene();
        let mut player = GameObject::sprite_2d("obj-player", "Player", "");
        player.position = Vec3::new(0.0, 0.0, 0.0);
        player.physics.enabled = true;
        player.physics.is_static = false;
        player.physics.shape = Shape::Box;
        scene.objects.push(player);
        let mut session = PlaySession::new(scene);
        assert_eq!(session.body_count(), 1);

        session.step_ticks(120);
        let stats = session.play_stats();
        assert_eq!(stats.falls, 1, "one fall on the crossing");
        assert_eq!(stats.deaths, 1, "one death on the crossing");
        assert_eq!(stats.kills, 0);
        assert_eq!(stats.damage_taken, 0.0);
        assert!(
            session.scene().objects[0].position.y < KILL_PLANE_Y,
            "player must be below the kill plane, y={}",
            session.scene().objects[0].position.y
        );
        // Resting below the plane records nothing further.
        session.step_ticks(120);
        assert_eq!(session.play_stats().falls, 1);
        assert_eq!(session.play_stats().deaths, 1);
    }

    #[test]
    fn play_tick_respawns_player_at_respawn_point_after_fall() {
        let mut scene = empty_scene();
        let mut player = GameObject::sprite_2d("obj-player", "Player", "");
        player.position = Vec3::new(0.0, 0.0, 0.0);
        player.physics.enabled = true;
        player.physics.is_static = false;
        player.physics.shape = Shape::Box;
        scene.objects.push(player);
        scene.respawn_point = Some(Vec3::new(0.0, 5.0, 0.0));
        let mut session = PlaySession::new(scene);
        assert_eq!(session.body_count(), 1);

        // Step one tick at a time until the fall is recorded.
        for _ in 0..240 {
            if session.play_stats().deaths == 1 {
                break;
            }
            session.step_ticks(1);
        }
        assert_eq!(session.play_stats().falls, 1, "one fall on the crossing");
        assert_eq!(session.play_stats().deaths, 1, "one death on the crossing");
        // The teleport lands in the body on the death tick; the next
        // tick's sync writes it into the scene object.
        session.step_ticks(2);
        let pos = session.scene().objects[0].position;
        assert!(
            (pos.x - 0.0).abs() < 0.1 && (pos.y - 5.0).abs() < 0.5 && (pos.z - 0.0).abs() < 0.1,
            "player teleported to the respawn point, pos=({:.2}, {:.2}, {:.2})",
            pos.x,
            pos.y,
            pos.z
        );
        // Falling from the respawn point does not re-trigger the
        // death until the player crosses the plane again.
        session.step_ticks(30);
        assert_eq!(session.play_stats().deaths, 1, "no second death yet");
        assert!(
            session.scene().objects[0].position.y > KILL_PLANE_Y,
            "player still above the kill plane after respawn, y={}",
            session.scene().objects[0].position.y
        );
    }

    #[test]
    fn adapter_play_stats_flow_into_chat_mcp_engine_state_after_fall() {
        // End-to-end wiring proof for the shell's Play tick: the
        // session is stepped through the same `PlaySessionAdapter`
        // trait object the shell holds, its live counters are read
        // off the adapter and synced into the chat session, and the
        // MCP `read_scene` tool — the same `EngineState.play_stats`
        // the AI playtester's `McpDriver` snapshots — reports the
        // death. Before this wiring the MCP copy stayed zeroed.
        let mut scene = empty_scene();
        let mut player = GameObject::sprite_2d("obj-player", "Player", "");
        player.position = Vec3::new(0.0, 0.0, 0.0);
        player.physics.enabled = true;
        player.physics.is_static = false;
        player.physics.shape = Shape::Box;
        scene.objects.push(player);
        let mut session: Box<dyn editor::PlaySessionAdapter> = Box::new(PlaySession::new(scene));
        session.step_ticks(120);
        assert!(
            session.scene().objects[0].position.y < KILL_PLANE_Y,
            "player must be below the kill plane, y={}",
            session.scene().objects[0].position.y
        );
        assert_eq!(session.play_stats().falls, 1);
        assert_eq!(session.play_stats().deaths, 1);

        let mut chat = editor::ChatSession::new_without_byok().expect("session must start");
        chat.sync_play_stats(session.play_stats());
        let mut editor_state = editor::EditorState::new_empty("PlayStats flow");
        let report = chat
            .call_mcp_tool(&mut editor_state, "read_scene", &serde_json::json!({}))
            .expect("read_scene must succeed");
        let report: serde_json::Value =
            serde_json::from_str(&report).expect("read_scene returns JSON");
        assert_eq!(
            report["play_stats"]["deaths"], 1,
            "synced death visible: {report}"
        );
        assert_eq!(
            report["play_stats"]["falls"], 1,
            "synced fall visible: {report}"
        );
        assert_eq!(report["play_stats"]["kills"], 0);
        assert_eq!(report["play_stats"]["damage_taken"], 0.0);
    }

    #[test]
    fn play_tick_records_damage_on_started_player_enemy_contact() {
        let mut scene = empty_scene();
        let mut player = GameObject::sprite_2d("obj-player", "Player", "");
        player.position = Vec3::new(0.0, 0.0, 0.0);
        player.physics.enabled = true;
        player.physics.is_static = false;
        player.physics.shape = Shape::Box;
        scene.objects.push(player);
        let mut goblin = GameObject::sprite_2d("obj-goblin", "Goblin", "");
        goblin.position = Vec3::new(0.0, 0.0, 0.0);
        goblin.physics.enabled = true;
        goblin.physics.is_static = false;
        goblin.physics.shape = Shape::Box;
        goblin.enemy = Some(EnemyComponent {
            damage: 25.0,
            ..EnemyComponent::default()
        });
        scene.objects.push(goblin);
        let mut session = PlaySession::new(scene);
        assert_eq!(session.body_count(), 2);

        session.step_ticks(1);
        assert_eq!(
            session.play_stats().damage_taken,
            25.0,
            "one started contact records the enemy's damage once"
        );
        assert_eq!(
            session.play_stats().deaths,
            0,
            "damage alone never kills: there is no player health to reduce to 0"
        );
        // Staying in contact starts nothing new.
        session.step_ticks(9);
        assert_eq!(session.play_stats().damage_taken, 25.0);
    }

    #[test]
    fn enemy_health_without_crossing_records_no_kill() {
        // No in-loop producer reduces enemy health (no damage
        // action, no script API for it), so the kill site can only
        // fire on a host-driven health change; pin the no-op cases.
        let mut scene = empty_scene();
        let mut healthy = GameObject::sprite_2d("obj-healthy", "Healthy", "");
        healthy.enemy = Some(EnemyComponent::default());
        scene.objects.push(healthy);
        let mut already_dead = GameObject::sprite_2d("obj-dead", "Dead", "");
        already_dead.enemy = Some(EnemyComponent {
            health: 0.0,
            ..EnemyComponent::default()
        });
        scene.objects.push(already_dead);
        let mut session = PlaySession::new(scene);
        session.step_ticks(5);
        assert_eq!(session.play_stats().kills, 0);
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn missing_video_clip_and_cloth_spec_register_without_faulting() {
        let mut scene = empty_scene();
        let mut screen = GameObject::sprite_2d("obj-screen", "Screen", "");
        screen.video = Some(engine_core::VideoClip {
            asset: "videos/no-such-clip.mp4".to_string(),
            autoplay: true,
            loop_play: false,
            volume: 1.0,
        });
        scene.objects.push(screen);
        let mut flag = GameObject::sprite_2d("obj-flag", "Flag", "");
        flag.soft_body = Some(engine_core::SoftBodySpec {
            kind: engine_core::SoftBodyKind::Cloth,
            density: 1000.0,
            stiffness: 0.5,
            mesh: None,
        });
        scene.objects.push(flag);
        let mut session = PlaySession::new(scene);
        assert_eq!(
            session.seam_errors().len(),
            1,
            "one video failure: {:?}",
            session.seam_errors()
        );
        assert!(session.seam_errors()[0].contains("obj-screen"));
        assert!(
            !session
                .seam_errors()
                .iter()
                .any(|e| e.contains("soft-body")),
            "cloth spec registers cleanly"
        );

        session.step_ticks(2);
        assert_eq!(session.tick_count(), 2);
        assert_eq!(
            session.seam_errors().len(),
            1,
            "failures are recorded once, not retried per tick"
        );
        assert!(session.last_seams_report().is_some());
    }

    #[test]
    fn pause_game_action_freezes_ticks_until_resumed() {
        let mut scene = empty_scene();
        scene.events.push(event_row(
            "every_frame",
            None,
            "always",
            "pause_game",
            None,
            None,
        ));
        let mut session = PlaySession::new(scene);
        session.step_ticks(5);
        assert_eq!(session.tick_count(), 1, "first tick runs, then pauses");
        assert!(session.paused());
        session.step_ticks(5);
        assert_eq!(session.tick_count(), 1);
        session.set_paused(false);
        session.step_ticks(1);
        assert_eq!(session.tick_count(), 2);
        assert!(session.paused(), "the every_frame row pauses again");
    }

    #[test]
    fn step_seconds_pause_does_not_advance_physics_past_the_pausing_tick() {
        let mut scene = falling_box_scene();
        scene.events.push(event_row(
            "every_frame",
            None,
            "always",
            "pause_game",
            None,
            None,
        ));
        let mut session = PlaySession::new(scene);
        let mut reference = PlaySession::new(falling_box_scene());

        session.step_seconds(PLAY_TIMESTEP * 3.0);
        reference.step_ticks(1);
        assert_eq!(session.tick_count(), 1, "the first tick triggers pause");
        assert!(session.paused());
        assert!(
            (session.scene().objects[0].position.y - reference.scene().objects[0].position.y).abs()
                < 1e-6,
            "physics must match exactly one fixed tick"
        );

        session.set_paused(false);
        session.step_seconds(PLAY_TIMESTEP);
        reference.step_ticks(1);
        assert_eq!(session.tick_count(), 2);
        assert!(
            (session.scene().objects[0].position.y - reference.scene().objects[0].position.y).abs()
                < 1e-6,
            "elapsed time beyond the pause must not be replayed after resume"
        );
    }

    #[test]
    fn spawn_object_request_creates_object_with_physics_body() {
        let mut scene = empty_scene();
        let mut coin = GameObject::sprite_2d("obj-coin", "Coin", "");
        coin.physics.enabled = true;
        coin.physics.is_static = false;
        coin.physics.shape = Shape::Box;
        scene.objects.push(coin);
        scene.events.push(event_row(
            "on_start",
            None,
            "always",
            "spawn_object",
            Some("obj-coin"),
            Some("5, 0, 0"),
        ));
        let mut session = PlaySession::new(scene);
        assert_eq!(session.body_count(), 1);
        session.step_ticks(1);
        assert_eq!(session.scene().objects.len(), 2);
        let spawned = session
            .scene()
            .objects
            .iter()
            .find(|obj| obj.id == "obj-coin-spawn-1")
            .expect("spawned copy");
        assert_eq!(spawned.position, Vec3::new(5.0, 0.0, 0.0));
        assert_eq!(
            session.body_count(),
            2,
            "spawned copy joins the physics world"
        );
        assert_eq!(session.last_applied_actions().spawned.len(), 1);
        // on_start never refires.
        session.step_ticks(1);
        assert_eq!(session.scene().objects.len(), 2);
    }

    #[test]
    fn spawn_and_destroy_actions_preserve_event_order() {
        let mut spawn_then_destroy = empty_scene();
        spawn_then_destroy
            .objects
            .push(GameObject::sprite_2d("obj-coin", "Coin", ""));
        spawn_then_destroy.events.push(event_row(
            "on_start",
            None,
            "always",
            "spawn_object",
            Some("obj-coin"),
            Some("5, 0, 0"),
        ));
        spawn_then_destroy.events.push(event_row(
            "on_start",
            None,
            "always",
            "destroy_object",
            Some("obj-coin"),
            None,
        ));
        let mut session = PlaySession::new(spawn_then_destroy);
        session.step_ticks(1);
        assert!(session
            .scene()
            .objects
            .iter()
            .any(|obj| obj.id == "obj-coin-spawn-1"));
        assert!(!session
            .scene()
            .objects
            .iter()
            .any(|obj| obj.id == "obj-coin"));

        let mut destroy_then_spawn = empty_scene();
        destroy_then_spawn
            .objects
            .push(GameObject::sprite_2d("obj-coin", "Coin", ""));
        destroy_then_spawn.events.push(event_row(
            "on_start",
            None,
            "always",
            "destroy_object",
            Some("obj-coin"),
            None,
        ));
        destroy_then_spawn.events.push(event_row(
            "on_start",
            None,
            "always",
            "spawn_object",
            Some("obj-coin"),
            Some("5, 0, 0"),
        ));
        let mut session = PlaySession::new(destroy_then_spawn);
        session.step_ticks(1);
        assert!(session.scene().objects.is_empty());
    }

    #[test]
    fn mcp_run_play_test_with_app_stepper_is_live() {
        // End-to-end: the app's stepper injected into an MCP server
        // makes run_play_test step REAL physics and move a body.
        let state = mcp_server::EngineState::new_shared();
        mcp_server::EngineState::attach_physics_stepper(&state, real_physics_stepper());
        {
            let mut s = state.lock().unwrap();
            s.scene = falling_box_scene();
        }
        let req = serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "run_play_test", "arguments": { "steps": 30 } }
        });
        let resp = mcp_server::handle_request(&state, &req).unwrap();
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        let play: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(play["live_physics"], true);
        assert_eq!(play["physics"], "live");
        assert_eq!(play["tick"], 30);
        let ball = play["objects"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["id"] == "obj-ball")
            .unwrap();
        let y = ball["position"][1].as_f64().unwrap();
        assert!(
            y < 10.0 && y > 8.5,
            "live play test must drop the ball: y={y}"
        );
        // The scene stored in the server moved too.
        let scene = state.lock().unwrap().scene.objects[0].position.y;
        assert!((scene - y as f32).abs() < 1e-4);
    }
}
