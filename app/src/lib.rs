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

use engine_core::{Project, Scene};
use physics::PhysicsWorld;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Web (HTML / WASM) entry point — `#[wasm_bindgen]` (`src/web.rs`).
/// wasm32 only; native builds never compile it.
#[cfg(target_arch = "wasm32")]
pub mod web;

/// Android entry point (NativeActivity): `android_main` + the wgpu
/// UI event loop. Android-only; see `android.rs`. This is what the
/// APK's `android.app.NativeActivity` starts — without it the `.so`
/// exported no entry point and the app crashed on launch.
#[cfg(target_os = "android")]
mod android;

/// Fixed physics tick, seconds (1/60). Matches
/// `physics::DEFAULT_TIMESTEP`; stated here so the app's Play loop
/// and the MCP play test agree on it.
pub const PLAY_TIMESTEP: f32 = 1.0 / 60.0;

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
pub struct PlaySession {
    scene: Scene,
    world: PhysicsWorld,
    ticks: u64,
}

impl PlaySession {
    /// Build a session from a scene. The scene is taken by value and
    /// the automatic-collider picks are written back into it (see
    /// `PhysicsWorld::from_scene_auto`).
    pub fn new(scene: Scene) -> Self {
        let mut scene = scene;
        let world = PhysicsWorld::from_scene_auto(&mut scene);
        Self {
            scene,
            world,
            ticks: 0,
        }
    }

    /// Advance exactly `n` fixed ticks (1/60 s each, 4 Rapier
    /// substeps per tick) and sync positions back into the scene.
    pub fn step_ticks(&mut self, n: u64) {
        for _ in 0..n {
            self.world.step_tick();
        }
        self.world.sync_to_scene(&mut self.scene);
        self.ticks += n;
    }

    /// Advance `dt` seconds of game time through the world's fixed-
    /// timestep accumulator (whole ticks run, a leftover fraction
    /// waits for the next call) and sync positions back.
    pub fn step_seconds(&mut self, dt: f32) {
        self.world.step(dt);
        self.world.sync_to_scene(&mut self.scene);
        self.ticks = (self.ticks as f32 + dt / PLAY_TIMESTEP) as u64;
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
}

// ---------------------------------------------------------------------------
// MCP stepper — the same stepping as a host-injected callback
// ---------------------------------------------------------------------------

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
pub const VERSION_LINE: &str = "stanbeyond-engine 0.1.0 — STANBEYOND Spark";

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
    let flags = &args[1..];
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
                project.scenes.into_iter().next().unwrap_or_else(|| {
                    engine_core::Scene {
                        name: "Main".to_string(),
                        objects: vec![],
                        events: vec![],
                        background: [0.1, 0.12, 0.18],
                        lighting_quality: engine_core::QualityMode::Auto,
                        frame_gen: engine_core::FrameGenMode::Auto,
                    }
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
    let project_path = project_path
        .unwrap_or_else(|| PathBuf::from(DEFAULT_PROJECT_PATH));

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
    editor::shell::launch_editor(state, opts)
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
    use engine_core::{GameObject, Shape, Vec3};

    fn falling_box_scene() -> Scene {
        let mut scene = Scene {
            name: "Main".to_string(),
            objects: vec![],
            events: vec![],
            background: [0.1, 0.12, 0.18],
            lighting_quality: engine_core::QualityMode::Auto,
            frame_gen: engine_core::FrameGenMode::Auto,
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
        let y = session.scene().objects[0].position.y;
        assert!(y < 10.0 && y > 8.0, "half a second of falling: y={y}");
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
        let dir = std::env::temp_dir().join(format!(
            "stanbeyond-app-test-{}",
            std::process::id()
        ));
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
        assert_eq!(
            VERSION_LINE,
            "stanbeyond-engine 0.1.0 — STANBEYOND Spark"
        );
        assert!(VERSION_LINE.contains("STANBEYOND Spark"));
        assert!(usage().starts_with(VERSION_LINE));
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
            run(&[
                "stanbeyond-engine".to_string(),
                "--project".to_string()
            ]),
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
        assert!(y < 10.0 && y > 8.5, "live play test must drop the ball: y={y}");
        // The scene stored in the server moved too.
        let scene = state.lock().unwrap().scene.objects[0].position.y;
        assert!((scene - y as f32).abs() < 1e-4);
    }
}
