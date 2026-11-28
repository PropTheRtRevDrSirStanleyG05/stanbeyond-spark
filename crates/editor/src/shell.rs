//! GPUI desktop editor shell (v0.1) — compiled only with the `gpui`
//! feature (`cargo build -p editor --features gpui`).
//!
//! A real editor window rendering [`EditorState`]:
//! object list, inspector (dropdown option lists + checkbox toggles
//! from the catalogs), event sheet (linear When / If / Do rows —
//! dropdowns only, NO node graph, NO wires, ever), scene view,
//! chat panel, script panel, three top-level tabs (2D viewport /
//! 3D viewport / 3D Modeling), mods panel.
//!
//! Functional over pretty: every control calls the validated
//! `EditorState` functions, so a bad value can never corrupt the
//! scene — a rejected edit shows up in the status bar instead.
//!
//! Wiring the shell owns:
//! * **Play with REAL physics** — the Play button builds a
//!   [`physics::PhysicsWorld`] from the scene (automatic collision
//!   setup) and steps it at the fixed 1/60 s tick (4 Rapier
//!   substeps) on a 16 ms timer, syncing positions back into the
//!   editor scene after every tick.
//! * **Project save / load** — the scene as a GDevelop-JSON-
//!   compatible project (`engine_core::Project`), written to /
//!   read from the project path.
//! * **Chat auto-start with MCP** — the shell creates the
//!   [`ChatSession`] at startup (in-process MCP auto-started +
//!   auto-connected, no config file; BYOK only when
//!   `STANBEYOND_BYOK_BASE_URL` is set) and injects the live
//!   physics stepper into it, so the chat's `run_play_test` steps
//!   real physics.
//! * **Chat -> script-panel handoff** — after every chat turn, the
//!   generated ```basic / ```lua blocks in the assistant's replies
//!   are opened in the script panel as unsaved buffers
//!   (`hand_off_generated_to_script_panel`); the chat never writes
//!   files.
//! * **AI-assist gates (Stanley 2026-11-27, binding)** — the top
//!   bar has three checkboxes: the AI master switch + the
//!   playtester + the balancer (all default OFF, each needs the
//!   master AND its own checkbox). Toggling one pushes the gates
//!   into the chat session (system prompt gate section + hosted
//!   MCP gate state) via `ChatSession::set_ai_assist`; nothing AI
//!   runs unless enabled.
//!
//! What is still a placeholder here (honest list): the scene views
//! are text lists of objects, not rendered viewports (that is
//! renderer work); there is no bindings menu in this shell yet (see
//! `bindings.rs` — the menu state is tested, the GPUI rendering is
//! not); chat input is a single-line field (type, Enter to send).
//! The 3D Modeling tab is NOT a placeholder: search + RAG retrieval
//! run against the real embedded `glb-tab` index, and code-gen runs
//! through the user's BYOK endpoint with a headless Node + three
//! export (see `modeling.rs`).

use crate::catalog::{
    ACTION_OPTIONS, COLLIDER_KIND_OPTIONS, CONDITION_OPTIONS, FRAME_GEN_MODE_OPTIONS,
    KIND_OPTIONS, LIGHT_TYPE_OPTIONS, QUALITY_MODE_OPTIONS, SHAPE_OPTIONS, WHEN_OPTIONS,
};
use crate::catalog::DropdownOption;
use crate::modeling::{self, ModelingBackend};
use crate::mods_panel::{EnableOutcome, ModsPanelState};
use crate::tabs::EditorTab;
use crate::{hand_off_generated_to_script_panel, ChatSession, EditorState};
use engine_core::{
    ColliderKind, EventRow, FrameGenMode, GameObject, Light, LightType, MaterialKind,
    ObjectKind, Project, QualityMode, Shape,
};
use gpui::prelude::*;
use gpui::*;
use physics::PhysicsWorld;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// Options for [`launch_editor`].
pub struct ShellOptions {
    /// Project file for Save / Load (default
    /// `stanbeyond-project.json` in the working directory).
    pub project_path: PathBuf,
    /// When set, the window auto-quits after this long — the smoke
    /// run used by `app --smoke-secs N` and by headless checks.
    /// `None` means a normal interactive session.
    pub auto_quit_after: Option<Duration>,
}

/// Open the editor window and run the GPUI event loop until the
/// window closes (or `auto_quit_after` fires). Returns 0 on a clean
/// exit. The window is 1280x800, centred.
pub fn launch_editor(state: EditorState, opts: ShellOptions) -> i32 {
    let auto_quit = opts.auto_quit_after;
    Application::new().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1280.0), px(800.0)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, cx| cx.new(|cx| EditorView::new(cx, state, opts)),
        )
        .expect("STANBEYOND Spark editor: failed to open window");
        cx.activate(true);

        // Smoke-run auto-quit (same shape as the gpui_probe).
        if let Some(delay) = auto_quit {
            cx.spawn(async move |cx| {
                cx.background_executor().timer(delay).await;
                let _ = cx.update(|cx| cx.quit());
            })
            .detach();
        }
    });
    println!("STANBEYOND Spark editor: window closed, exiting cleanly");
    0
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

/// Label for a catalog value, or the raw value when it is not in
/// the catalog (never happens for validated state).
fn label_of(options: &[DropdownOption], value: &str) -> String {
    options
        .iter()
        .find(|o| o.value == value)
        .map(|o| o.label.to_string())
        .unwrap_or_else(|| value.to_string())
}

/// The catalog value after `current` (wraps around).
fn next_value(options: &[DropdownOption], current: &str) -> &'static str {
    let pos = options
        .iter()
        .position(|o| o.value == current)
        .unwrap_or(0);
    options[(pos + 1) % options.len()].value
}

/// A clickable button. `action` runs on click with the view, the
/// window and the context; the shell calls `cx.notify()` after it.
fn btn(
    cx: &mut Context<EditorView>,
    id: SharedString,
    label: String,
    action: impl Fn(&mut EditorView, &mut Window, &mut Context<EditorView>) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .px_3()
        .py_1()
        .rounded_md()
        .bg(rgb(0x2a2f3d))
        .text_color(rgb(0xe8e8e8))
        .child(label)
        .hover(|this| this.bg(rgb(0x3a4052)))
        .active(|this| this.bg(rgb(0x4a5165)))
        .on_click(cx.listener(move |this, _ev, window, cx| {
            action(this, window, cx);
            cx.notify();
        }))
}

/// A clickable checkbox row: "[x] Label" / "[ ] Label".
fn checkbox(
    cx: &mut Context<EditorView>,
    id: SharedString,
    label: String,
    checked: bool,
    action: impl Fn(&mut EditorView, &mut Window, &mut Context<EditorView>) + 'static,
) -> Stateful<Div> {
    let mark = if checked { "[x]" } else { "[ ]" };
    div()
        .id(id)
        .flex()
        .gap_2()
        .px_2()
        .py_1()
        .rounded_md()
        .hover(|this| this.bg(rgb(0x232733)))
        .on_click(cx.listener(move |this, _ev, window, cx| {
            action(this, window, cx);
            cx.notify();
        }))
        .child(format!("{mark} {label}"))
}

/// A clickable dropdown row: "Label: Current value ▸" — each click
/// advances to the next catalog value.
fn dropdown_row(
    cx: &mut Context<EditorView>,
    id: SharedString,
    label: String,
    current_label: String,
    action: impl Fn(&mut EditorView, &mut Window, &mut Context<EditorView>) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .justify_between()
        .px_2()
        .py_1()
        .rounded_md()
        .bg(rgb(0x232733))
        .hover(|this| this.bg(rgb(0x2e3342)))
        .on_click(cx.listener(move |this, _ev, window, cx| {
            action(this, window, cx);
            cx.notify();
        }))
        .child(label)
        .child(format!("{current_label} ▸"))
}

/// Section header text.
fn header(text: &str) -> Div {
    div()
        .flex()
        .px_2()
        .py_1()
        .text_color(rgb(0x9fb4d8))
        .child(text.to_string())
}

/// Which resume action the debugger buttons request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DebugStep {
    Continue,
    Into,
    Over,
    Out,
}

// Current catalog values for the selected object / scene.
fn kind_value(obj: &GameObject) -> &'static str {
    match obj.kind {
        ObjectKind::Sprite2d => "sprite_2d",
        ObjectKind::Model3d => "model_3d",
        ObjectKind::Box3d => "box_3d",
        ObjectKind::Light => "light",
        ObjectKind::Camera => "camera",
        ObjectKind::Text => "text",
    }
}

fn shape_value(obj: &GameObject) -> &'static str {
    match obj.physics.shape {
        Shape::Sphere => "sphere",
        Shape::Box => "box",
        Shape::Capsule => "capsule",
        Shape::Mesh => "mesh",
        Shape::Plane => "plane",
    }
}

fn collider_value(obj: &GameObject) -> &'static str {
    match obj.auto_collider.manual_override {
        None => "auto",
        Some(ColliderKind::Box) => "box",
        Some(ColliderKind::Sphere) => "sphere",
        Some(ColliderKind::Capsule) => "capsule",
        Some(ColliderKind::ConvexHull) => "convex_hull",
        Some(ColliderKind::Trimesh) => "trimesh",
        Some(ColliderKind::Heightfield) => "heightfield",
        Some(ColliderKind::Box2d) => "box2d",
        Some(ColliderKind::Circle2d) => "circle2d",
        Some(ColliderKind::Auto) => "auto",
    }
}

fn light_value(obj: &GameObject) -> &'static str {
    match &obj.light {
        None => "none",
        Some(l) => match l.light_type {
            LightType::Directional => "directional",
            LightType::Point => "point",
            LightType::Spot => "spot",
            LightType::Ambient => "ambient",
            LightType::Hemisphere => "hemisphere",
        },
    }
}

fn quality_value(scene: &engine_core::Scene) -> &'static str {
    match scene.lighting_quality {
        QualityMode::Auto => "auto",
        QualityMode::Raster => "raster",
        QualityMode::RayTraced => "ray_traced",
        QualityMode::FullPathTracing => "full_path_tracing",
    }
}

fn frame_gen_value(scene: &engine_core::Scene) -> &'static str {
    match scene.frame_gen {
        FrameGenMode::Auto => "auto",
        FrameGenMode::Off => "off",
        FrameGenMode::Fsr => "fsr",
        FrameGenMode::Dlss => "dlss",
    }
}

fn material_value(obj: &GameObject) -> &'static str {
    match obj.material.kind {
        MaterialKind::Pbr => "pbr",
        MaterialKind::Unlit => "unlit",
        MaterialKind::Emissive => "emissive",
    }
}

/// The live-physics stepper the shell injects into the chat's MCP
/// server: rebuild the world from the current scene, step `steps`
/// fixed ticks, sync positions back. Same stepping as the app's
/// `real_physics_stepper` (the app owns the standalone MCP modes).
fn live_physics_stepper() -> mcp_server::PhysicsStepper {
    mcp_server::PhysicsStepper(Arc::new(|scene: &mut engine_core::Scene, steps: u64| -> bool {
        let mut world = PhysicsWorld::from_scene_auto(scene);
        for _ in 0..steps {
            world.step_tick();
        }
        world.sync_to_scene(scene);
        true
    }))
}

// ---------------------------------------------------------------------------
// Editor view
// ---------------------------------------------------------------------------

/// The whole editor window: [`EditorState`] + Play state + chat
/// session + input buffers + status line. The 3D Modeling tab's
/// live backend (`glb-tab` index + RAG set) is loaded once at
/// startup; `None` only when the embedded data failed to load.
pub struct EditorView {
    editor: EditorState,
    chat: Option<ChatSession>,
    chat_input: String,
    chat_focus: FocusHandle,
    watch_input: String,
    watch_focus: FocusHandle,
    modeling_backend: Option<ModelingBackend>,
    modeling_byok: Option<byok::ByokConfig>,
    search_focus: FocusHandle,
    rag_focus: FocusHandle,
    playing: bool,
    play_ticks: u64,
    play_world: Option<PhysicsWorld>,
    play_loop_running: bool,
    status: String,
    project_path: PathBuf,
    obj_counter: u64,
}

impl EditorView {
    fn new(cx: &mut Context<Self>, mut state: EditorState, opts: ShellOptions) -> Self {
        // Mods + scripts folders: engine root (cwd) and the project
        // folder, so the panels scan the real folders on startup.
        let cwd = std::env::current_dir().unwrap_or_default();
        let project_dir = opts
            .project_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| cwd.clone());
        state.mods_panel = ModsPanelState::new(vec![cwd, project_dir.clone()]);
        state.set_scripts_dir(project_dir.join("scripts"));

        // Chat auto-start: the session creates the in-process MCP
        // server and runs the initialize + tools/list handshake
        // immediately (no config file, no manual setup). BYOK only
        // when the endpoint env var is set; otherwise the session
        // still starts and MCP tools work without an LLM.
        let byok_config = match std::env::var(byok::ENV_BASE_URL) {
            Ok(v) if !v.trim().is_empty() => Some(byok::ByokConfig::from_env()),
            _ => None,
        };
        let (chat, chat_status) = match ChatSession::new(byok_config) {
            Ok(mut session) => {
                session.attach_physics_stepper(live_physics_stepper());
                let tools = session.mcp_tools().len();
                let byok = if session.has_byok() {
                    "BYOK configured"
                } else {
                    "BYOK not configured (set STANBEYOND_BYOK_BASE_URL)"
                };
                let mcp = if session.mcp_connected() {
                    format!("MCP connected ({tools} tools, live physics)")
                } else {
                    "MCP handshake failed (chat still works without tools)".to_string()
                };
                (Some(session), format!("{mcp} • {byok}"))
            }
            Err(e) => (
                None,
                format!("Chat session failed to start: {e} (MCP unavailable)"),
            ),
        };
        let obj_counter = state
            .scene
            .objects
            .len()
            .try_into()
            .unwrap_or(0u64)
            .max(100);
        // 3D Modeling tab backend: the embedded glb-tab index +
        // RAG set (no network, no files). When it loads, the tab's
        // search is genuinely available from the first click.
        let (modeling_backend, modeling_note) = match ModelingBackend::load() {
            Ok(backend) => {
                let note = format!(
                    "Modeling index: {} assets, {} domains, {} RAG examples",
                    backend.index_count(),
                    backend.domains.len(),
                    backend.rag_count()
                );
                state.tabs.modeling.search_available = true;
                (Some(backend), note)
            }
            Err(e) => (None, format!("Modeling backend failed to load: {e}")),
        };
        let modeling_byok = match std::env::var(byok::ENV_BASE_URL) {
            Ok(v) if !v.trim().is_empty() => Some(byok::ByokConfig::from_env()),
            _ => None,
        };
        let status = format!("{chat_status} • {modeling_note}");
        Self {
            editor: state,
            chat,
            chat_input: String::new(),
            chat_focus: cx.focus_handle(),
            watch_input: String::new(),
            watch_focus: cx.focus_handle(),
            modeling_backend,
            modeling_byok,
            search_focus: cx.focus_handle(),
            rag_focus: cx.focus_handle(),
            playing: false,
            play_ticks: 0,
            play_world: None,
            play_loop_running: false,
            status,
            project_path: opts.project_path,
            obj_counter,
        }
    }

    // ---- Play (real physics) ----------------------------------------

    fn toggle_play(&mut self, cx: &mut Context<Self>) {
        if self.playing {
            self.stop_play();
        } else {
            self.start_play(cx);
        }
        cx.notify();
    }

    fn start_play(&mut self, cx: &mut Context<Self>) {
        let world = PhysicsWorld::from_scene_auto(&mut self.editor.scene);
        let bodies = world.body_count();
        self.play_world = Some(world);
        self.playing = true;
        self.status = format!("Play: {bodies} bodies, fixed 1/60s tick, 4 substeps");
        self.start_play_loop(cx);
    }

    fn start_play_loop(&mut self, cx: &mut Context<Self>) {
        if self.play_loop_running {
            return;
        }
        self.play_loop_running = true;
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(16))
                .await;
            let keep = this.update(cx, |view, cx| {
                if !view.playing {
                    view.play_loop_running = false;
                    return false;
                }
                view.play_tick();
                cx.notify();
                true
            });
            match keep {
                Ok(true) => continue,
                _ => break,
            }
        })
        .detach();
    }

    fn play_tick(&mut self) {
        if let Some(world) = self.play_world.as_mut() {
            world.step_tick();
            world.sync_to_scene(&mut self.editor.scene);
            self.play_ticks += 1;
        }
    }

    fn stop_play(&mut self) {
        self.playing = false;
        self.play_world = None;
        self.status = format!("Stopped after {} physics ticks", self.play_ticks);
    }

    // ---- Object list -------------------------------------------------

    fn add_object(&mut self, kind: &str) {
        self.obj_counter += 1;
        let n = self.obj_counter;
        let id = format!("obj-{n}");
        let obj = match kind {
            "sprite_2d" => {
                GameObject::sprite_2d(&id, &format!("Sprite {n}"), "sprites/placeholder.png")
            }
            "box_3d" => {
                let mut o =
                    GameObject::model_3d(&id, &format!("Box {n}"), "");
                o.kind = ObjectKind::Box3d;
                o.asset = None;
                o
            }
            "light" => GameObject::light_object(&id, &format!("Light {n}"), Light::point(1.0, 5.0)),
            _ => GameObject::model_3d(&id, &format!("Model {n}"), "models/placeholder.glb"),
        };
        match self.editor.add_object(obj) {
            Ok(()) => {
                let _ = self.editor.select_object(Some(&id));
                self.status = format!("Added {kind} {id}");
            }
            Err(e) => self.status = format!("Add failed: {e}"),
        }
    }

    fn remove_selected(&mut self) {
        let Some(id) = self.editor.selected_object_id().map(|s| s.to_string()) else {
            self.status = "Select an object first".to_string();
            return;
        };
        match self.editor.remove_object(&id) {
            Ok(obj) => self.status = format!("Removed {}", obj.name),
            Err(e) => self.status = format!("Remove failed: {e}"),
        }
    }

    // ---- Inspector cycles / toggles ----------------------------------

    fn cycle_kind(&mut self) {
        let Some(obj) = self.editor.selected_object().cloned() else {
            self.status = "Select an object first".to_string();
            return;
        };
        let next = next_value(KIND_OPTIONS, kind_value(&obj));
        match self.editor.set_selected_kind(next) {
            Ok(()) => self.status = format!("Kind -> {next}"),
            Err(e) => self.status = format!("{e}"),
        }
    }

    fn cycle_shape(&mut self) {
        let Some(obj) = self.editor.selected_object().cloned() else {
            self.status = "Select an object first".to_string();
            return;
        };
        let next = next_value(SHAPE_OPTIONS, shape_value(&obj));
        match self.editor.set_physics_shape(next) {
            Ok(()) => self.status = format!("Physics shape -> {next}"),
            Err(e) => self.status = format!("{e}"),
        }
    }

    fn cycle_collider(&mut self) {
        let Some(obj) = self.editor.selected_object().cloned() else {
            self.status = "Select an object first".to_string();
            return;
        };
        let next = next_value(COLLIDER_KIND_OPTIONS, collider_value(&obj));
        match self.editor.set_collider_override(next) {
            Ok(()) => self.status = format!("Collider override -> {next}"),
            Err(e) => self.status = format!("{e}"),
        }
    }

    fn cycle_light_type(&mut self) {
        let Some(obj) = self.editor.selected_object().cloned() else {
            self.status = "Select an object first".to_string();
            return;
        };
        let cur = light_value(&obj);
        // "none" is not in the catalog — the first click attaches a
        // directional light; after that it cycles the catalog.
        let next = if cur == "none" {
            "directional"
        } else {
            next_value(LIGHT_TYPE_OPTIONS, cur)
        };
        match self.editor.set_light_type(next) {
            Ok(()) => self.status = format!("Light type -> {next}"),
            Err(e) => self.status = format!("{e}"),
        }
    }

    fn cycle_material(&mut self) {
        let Some(obj) = self.editor.selected_object().cloned() else {
            self.status = "Select an object first".to_string();
            return;
        };
        // Material kind options live in the catalog as
        // MATERIAL_KIND_OPTIONS; cycle them the same way.
        let next = next_value(
            crate::catalog::MATERIAL_KIND_OPTIONS,
            material_value(&obj),
        );
        match self.editor.set_material_kind(next) {
            Ok(()) => self.status = format!("Material -> {next}"),
            Err(e) => self.status = format!("{e}"),
        }
    }

    fn cycle_quality(&mut self) {
        let next = next_value(QUALITY_MODE_OPTIONS, quality_value(&self.editor.scene));
        match self.editor.set_lighting_quality(next) {
            Ok(()) => self.status = format!("Lighting quality -> {next}"),
            Err(e) => self.status = format!("{e}"),
        }
    }

    fn cycle_frame_gen(&mut self) {
        let next = next_value(FRAME_GEN_MODE_OPTIONS, frame_gen_value(&self.editor.scene));
        match self.editor.set_frame_gen(next) {
            Ok(()) => self.status = format!("Frame gen -> {next}"),
            Err(e) => self.status = format!("{e}"),
        }
    }

    fn toggle_visible(&mut self) {
        let Some(obj) = self.editor.selected_object().cloned() else {
            self.status = "Select an object first".to_string();
            return;
        };
        if let Err(e) = self.editor.set_selected_visible(!obj.visible) {
            self.status = format!("{e}");
        }
    }

    fn toggle_auto_collider(&mut self) {
        let Some(obj) = self.editor.selected_object().cloned() else {
            self.status = "Select an object first".to_string();
            return;
        };
        if let Err(e) = self
            .editor
            .set_auto_collider_enabled(!obj.auto_collider.enabled)
        {
            self.status = format!("{e}");
        }
    }

    fn toggle_behaviour(&mut self, name: &'static str) {
        let Some(obj) = self.editor.selected_object().cloned() else {
            self.status = "Select an object first".to_string();
            return;
        };
        let cur = match name {
            "platformer" => obj.behaviours.platformer,
            "top_down_movement" => obj.behaviours.top_down_movement,
            "draggable" => obj.behaviours.draggable,
            "physics" => obj.behaviours.physics,
            "tween" => obj.behaviours.tween,
            "pathfinding" => obj.behaviours.pathfinding,
            _ => false,
        };
        if let Err(e) = self.editor.set_behaviour(name, !cur) {
            self.status = format!("{e}");
        }
    }

    fn toggle_physics_flag(&mut self, name: &'static str) {
        let Some(obj) = self.editor.selected_object().cloned() else {
            self.status = "Select an object first".to_string();
            return;
        };
        let cur = match name {
            "enabled" => obj.physics.enabled,
            "is_static" => obj.physics.is_static,
            "ccd" => obj.physics.ccd,
            _ => false,
        };
        if let Err(e) = self.editor.set_physics_flag(name, !cur) {
            self.status = format!("{e}");
        }
    }

    // ---- Event sheet -------------------------------------------------

    fn add_event_row(&mut self) {
        match self
            .editor
            .add_event_row(EventRow::new("on_start", "always", "show_text"))
        {
            Ok(idx) => self.status = format!("Event row {idx} added"),
            Err(e) => self.status = format!("{e}"),
        }
    }

    fn cycle_event_field(&mut self, index: usize, field: &'static str) {
        let Some(row) = self.editor.scene.events.get(index).cloned() else {
            return;
        };
        let mut row = row;
        match field {
            "when" => row.when = next_value(WHEN_OPTIONS, &row.when).to_string(),
            "condition" => {
                row.condition = next_value(CONDITION_OPTIONS, &row.condition).to_string()
            }
            "action" => row.action = next_value(ACTION_OPTIONS, &row.action).to_string(),
            _ => return,
        }
        if let Err(e) = self.editor.edit_event_row(index, row) {
            self.status = format!("{e}");
        }
    }

    fn toggle_event_enabled(&mut self, index: usize) {
        let Some(row) = self.editor.scene.events.get(index) else {
            return;
        };
        let enabled = !row.enabled;
        if let Err(e) = self.editor.set_event_row_enabled(index, enabled) {
            self.status = format!("{e}");
        }
    }

    fn remove_event_row(&mut self, index: usize) {
        match self.editor.remove_event_row(index) {
            Ok(_) => self.status = format!("Event row {index} removed"),
            Err(e) => self.status = format!("{e}"),
        }
    }

    // ---- Project save / load ------------------------------------------

    fn save_project(&mut self) {
        let mut project = Project::new(&self.editor.scene.name);
        project.scenes = vec![self.editor.scene.clone()];
        project.script_breakpoints = self.editor.scripts_panel.breakpoints_snapshot();
        match project.to_json() {
            Ok(json) => match std::fs::write(&self.project_path, json) {
                Ok(()) => {
                    self.status = format!("Saved project to {}", self.project_path.display())
                }
                Err(e) => self.status = format!("Save failed: {e}"),
            },
            Err(e) => self.status = format!("Save failed: {e}"),
        }
    }

    fn load_project(&mut self) {
        match std::fs::read_to_string(&self.project_path) {
            Ok(text) => match Project::from_json(&text) {
                Ok(mut project) => {
                    let name = project.name.clone();
                    match project.scenes.into_iter().next() {
                        Some(scene) => {
                            let cwd = std::env::current_dir().unwrap_or_default();
                            let project_dir = self
                                .project_path
                                .parent()
                                .filter(|p| !p.as_os_str().is_empty())
                                .map(|p| p.to_path_buf())
                                .unwrap_or_else(|| cwd.clone());
                            self.editor = EditorState::new(scene);
                            // Keep the panels pointed at the real
                            // folders (a fresh EditorState has empty
                            // mod roots / default scripts dir).
                            self.editor.mods_panel =
                                ModsPanelState::new(vec![cwd, project_dir.clone()]);
                            self.editor
                                .set_scripts_dir(project_dir.join("scripts"));
                            // Breakpoints travel with the project.
                            let bps = std::mem::take(&mut project.script_breakpoints);
                            self.editor.scripts_panel.restore_breakpoints(bps);
                            let _ = self.editor.select_object(None);
                            self.stop_play();
                            self.status = format!(
                                "Loaded project '{name}' from {}",
                                self.project_path.display()
                            );
                        }
                        None => self.status = "Project has no scenes".to_string(),
                    }
                }
                Err(e) => self.status = format!("Load failed: {e}"),
            },
            Err(e) => {
                self.status = format!("Load failed ({}): {e}", self.project_path.display())
            }
        }
    }

    // ---- Chat ----------------------------------------------------------

    fn chat_key(&mut self, ev: &KeyDownEvent) {
        match ev.keystroke.key.as_str() {
            "enter" => self.send_chat(),
            "backspace" => {
                self.chat_input.pop();
            }
            _ => {
                // The typed character (shift/caps aware); fall back
                // to the key itself for single characters.
                if let Some(c) = &ev.keystroke.key_char {
                    self.chat_input.push_str(c);
                } else if ev.keystroke.key.chars().count() == 1 {
                    self.chat_input.push_str(&ev.keystroke.key);
                }
            }
        }
    }

    fn send_chat(&mut self) {
        let text = std::mem::take(&mut self.chat_input);
        if text.trim().is_empty() {
            return;
        }
        let Some(chat) = self.chat.as_mut() else {
            self.status = "Chat unavailable (session failed to start)".to_string();
            return;
        };
        if !chat.has_byok() {
            self.status = "No BYOK endpoint configured — set STANBEYOND_BYOK_BASE_URL \
                (local Ollama / LM Studio or cloud) before chatting"
                .to_string();
            return;
        }
        let before = chat.messages().len();
        match chat.send(&mut self.editor, &text) {
            Ok(turn) => {
                // Hand off generated code from every assistant reply
                // this turn into the script panel (unsaved buffers).
                let mut opened: Vec<String> = Vec::new();
                for msg in &chat.messages()[before..] {
                    if msg.role == crate::ChatRole::Assistant {
                        opened.extend(hand_off_generated_to_script_panel(
                            &mut self.editor,
                            &msg.content,
                        ));
                    }
                }
                let mut status = if turn.scene_changed {
                    "Chat: scene changed. ".to_string()
                } else {
                    "Chat: ".to_string()
                };
                if !opened.is_empty() {
                    status.push_str(&format!("Code opened in script panel: {}. ", opened.join(", ")));
                }
                if let Some(pending) = &turn.pending {
                    status.push_str(&format!(
                        "Needs your confirmation: {} — {}",
                        pending.tool, pending.warning
                    ));
                } else {
                    let reply: String = turn.reply.chars().take(120).collect();
                    status.push_str(&reply);
                }
                self.status = status;
            }
            Err(e) => self.status = format!("Chat error: {e}"),
        }
    }

    // ---- Script panel --------------------------------------------------

    fn run_open_script(&mut self) {
        // The panel lives inside EditorState but run_open takes
        // &mut EditorState, so take the panel out, run, put it back.
        let mut panel = std::mem::take(&mut self.editor.scripts_panel);
        let result = panel.run_open(&mut self.editor);
        self.editor.scripts_panel = panel;
        match result {
            Ok(run) => {
                self.status = if run.ok {
                    format!("Script ran: {} (logs: {})", run.name, run.logs.join(" | "))
                } else {
                    format!(
                        "Script failed: {} — {}",
                        run.name,
                        run.error.unwrap_or_default()
                    )
                };
            }
            Err(e) => self.status = format!("Run failed: {e}"),
        }
    }

    fn save_open_script(&mut self) {
        match self.editor.scripts_panel.save() {
            Ok(path) => self.status = format!("Script saved to {}", path.display()),
            Err(e) => self.status = format!("Save failed: {e}"),
        }
    }

    // ---- Script debugger (panel owns the session) -------------------
    //
    // The panel methods take &mut EditorState, so (like
    // run_open_script) the panel is taken out, used, and put back.

    fn debug_start_open_script(&mut self) {
        let mut panel = std::mem::take(&mut self.editor.scripts_panel);
        let result = panel.debug_start_open(&mut self.editor);
        self.editor.scripts_panel = panel;
        self.status = match result {
            Ok(outcome) => self
                .editor
                .scripts_panel
                .debug_message()
                .map(|m| m.to_string())
                .unwrap_or_else(|| format!("Debug: {outcome:?}")),
            Err(e) => format!("Debug start failed: {e}"),
        };
    }

    fn debug_resume_script(&mut self, step: DebugStep) {
        let mut panel = std::mem::take(&mut self.editor.scripts_panel);
        let result = match step {
            DebugStep::Continue => panel.debug_continue(&mut self.editor),
            DebugStep::Into => panel.debug_step_into(&mut self.editor),
            DebugStep::Over => panel.debug_step_over(&mut self.editor),
            DebugStep::Out => panel.debug_step_out(&mut self.editor),
        };
        self.editor.scripts_panel = panel;
        self.status = match result {
            Ok(_) => self
                .editor
                .scripts_panel
                .debug_message()
                .map(|m| m.to_string())
                .unwrap_or_else(|| "Debug resumed".to_string()),
            Err(e) => format!("Debug step failed: {e}"),
        };
    }

    fn debug_stop_script(&mut self) {
        self.editor.scripts_panel.debug_stop();
        self.status = self
            .editor
            .scripts_panel
            .debug_message()
            .map(|m| m.to_string())
            .unwrap_or_else(|| "Debug stopped".to_string());
    }

    fn watch_key(&mut self, ev: &KeyDownEvent) {
        if text_key(&mut self.watch_input, ev) {
            let expr = std::mem::take(&mut self.watch_input);
            if !expr.trim().is_empty() {
                self.editor.scripts_panel.add_watch(&expr);
                self.status = format!("Watch added: {expr}");
            }
        }
    }

    // ---- 3D Modeling tab --------------------------------------------

    fn modeling_search_key(&mut self, ev: &KeyDownEvent) {
        if text_key(&mut self.editor.tabs.modeling.query, ev) {
            self.do_modeling_search();
        }
    }

    fn modeling_rag_key(&mut self, ev: &KeyDownEvent) {
        if text_key(&mut self.editor.tabs.modeling.rag_prompt, ev) {
            self.do_modeling_retrieve();
        }
    }

    fn do_modeling_search(&mut self) {
        let Some(backend) = &self.modeling_backend else {
            self.status = "Modeling backend unavailable".to_string();
            return;
        };
        let n = modeling::run_search(backend, &mut self.editor.tabs.modeling, 10);
        self.status = if n > 0 {
            format!("Modeling search: {n} hit(s) in the asset library")
        } else {
            self.editor
                .tabs
                .modeling
                .error
                .clone()
                .unwrap_or_else(|| "No results".to_string())
        };
    }

    fn do_modeling_retrieve(&mut self) {
        let Some(backend) = &self.modeling_backend else {
            self.status = "Modeling backend unavailable".to_string();
            return;
        };
        let n = modeling::run_retrieve(backend, &mut self.editor.tabs.modeling, 3);
        self.status = if n > 0 {
            format!("Modeling RAG: retrieved {n} example(s)")
        } else {
            self.editor
                .tabs
                .modeling
                .error
                .clone()
                .unwrap_or_else(|| "No examples".to_string())
        };
    }

    fn do_modeling_generate(&mut self) {
        let Some(config) = self.modeling_byok.clone() else {
            self.status = "Modeling code-gen needs a BYOK endpoint — set \
                STANBEYOND_BYOK_BASE_URL (local Ollama / LM Studio or cloud)"
                .to_string();
            return;
        };
        let Some(backend) = &self.modeling_backend else {
            self.status = "Modeling backend unavailable".to_string();
            return;
        };
        if self.editor.tabs.modeling.rag_prompt.trim().is_empty() {
            self.status = "Type a RAG prompt first (what should the model be?)".to_string();
            return;
        }
        let messages = modeling::generation_messages(backend, &self.editor.tabs.modeling);
        match modeling::generate_code(&config, &messages) {
            Ok(code) => {
                let lines = code.lines().count();
                self.editor.tabs.modeling.generated_code = Some(code);
                self.editor.tabs.modeling.error = None;
                self.status = format!(
                    "Generated {lines} lines of Three.js code — export to GLB to validate it"
                );
            }
            Err(e) => {
                self.editor.tabs.modeling.error = Some(e.clone());
                self.status = format!("Code-gen failed: {e}");
            }
        }
    }

    fn do_modeling_export(&mut self) {
        let out_dir = self
            .project_path
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(std::env::temp_dir);
        let out_path = out_dir.join("exports").join("generated-model.glb");
        if let Some(parent) = out_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match modeling::export_generated(&mut self.editor.tabs.modeling, &out_path) {
            Ok(path) => {
                self.status = format!("Exported GLB (validated): {}", path.display());
            }
            Err(e) => self.status = format!("Export failed: {e}"),
        }
    }

    fn do_modeling_import(&mut self) {
        let modeling = self.editor.tabs.modeling.clone();
        match modeling::import_exported(&mut self.editor, &modeling, "Generated Model") {
            Ok(id) => self.status = format!("Imported generated GLB as {id}"),
            Err(e) => self.status = format!("Import failed: {e}"),
        }
    }

    fn do_library_import(&mut self) {
        let Some(hit_id) = self.editor.tabs.modeling.selected_asset.clone() else {
            self.status = "Select a search result first".to_string();
            return;
        };
        let Some(backend) = &self.modeling_backend else {
            self.status = "Modeling backend unavailable".to_string();
            return;
        };
        match modeling::import_library_asset(&mut self.editor, backend, &hit_id) {
            Ok((id, note)) => self.status = format!("Imported {id}: {note}"),
            Err(e) => self.status = format!("Import failed: {e}"),
        }
    }

    fn cycle_domain_filter(&mut self) {
        let Some(backend) = &self.modeling_backend else {
            self.status = "Modeling backend unavailable".to_string();
            return;
        };
        let domains = backend.domains.clone();
        let current = self.editor.tabs.modeling.domain_filter.clone();
        let next = match current {
            None => domains.first().cloned(),
            Some(d) => match domains.iter().position(|x| x == &d) {
                Some(i) if i + 1 < domains.len() => Some(domains[i + 1].clone()),
                _ => None,
            },
        };
        self.editor.tabs.modeling.domain_filter = next.clone();
        self.status = match next {
            Some(d) => format!("Domain filter: {d}"),
            None => "Domain filter: all domains".to_string(),
        };
    }

    // ---- AI-assist toggles (Stanley 2026-11-27, binding) --------

    /// Push the editor's current AI gates into the chat session
    /// (system prompt gate section + hosted MCP gate state).
    fn sync_ai_assist(&mut self) {
        if let Some(chat) = self.chat.as_mut() {
            chat.set_ai_assist(&self.editor.ai_assist);
        }
    }

    /// Gate 1: the general AI master switch. Toggling it on does
    /// NOT enable either feature — each needs its own checkbox too.
    fn toggle_ai_master(&mut self) {
        let next = !self.editor.ai_assist.ai_enabled;
        self.editor.set_ai_enabled(next);
        self.sync_ai_assist();
        self.status = format!(
            "AI master: {} (playtester {}, balancer {} — each needs its own checkbox too)",
            if next { "ON" } else { "OFF" },
            if self.editor.ai_assist.playtest_on() {
                "ENABLED"
            } else {
                "disabled"
            },
            if self.editor.ai_assist.balance_on() {
                "ENABLED"
            } else {
                "disabled"
            },
        );
    }

    /// Gate 2 for item 11 (AI playtester). On its own it enables
    /// nothing: the master switch must also be on.
    fn toggle_ai_playtest(&mut self) {
        let next = !self.editor.ai_assist.playtest_enabled;
        self.editor.set_ai_playtest_enabled(next);
        self.sync_ai_assist();
        self.status = if self.editor.ai_assist.playtest_on() {
            "AI playtester: ENABLED (master + playtester on)".to_string()
        } else if next {
            "AI playtester checkbox ON, but the master switch is OFF — the playtester stays disabled"
                .to_string()
        } else {
            "AI playtester: DISABLED".to_string()
        };
    }

    /// Gate 2 for item 12 (AI difficulty balancing). On its own it
    /// enables nothing: the master switch must also be on.
    fn toggle_ai_balance(&mut self) {
        let next = !self.editor.ai_assist.balance_enabled;
        self.editor.set_ai_balance_enabled(next);
        self.sync_ai_assist();
        self.status = if self.editor.ai_assist.balance_on() {
            "AI difficulty balancing: ENABLED (master + balancer on)".to_string()
        } else if next {
            "AI balancer checkbox ON, but the master switch is OFF — balancing stays disabled"
                .to_string()
        } else {
            "AI difficulty balancing: DISABLED".to_string()
        };
    }
}

/// Feed a key event into a single-line text buffer. Returns `true`
/// when Enter was pressed (the caller then runs the action).
fn text_key(target: &mut String, ev: &KeyDownEvent) -> bool {
    match ev.keystroke.key.as_str() {
        "enter" => true,
        "backspace" => {
            target.pop();
            false
        }
        _ => {
            if let Some(c) = &ev.keystroke.key_char {
                target.push_str(c);
            } else if ev.keystroke.key.chars().count() == 1 {
                target.push_str(&ev.keystroke.key);
            }
            false
        }
    }
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

impl EditorView {
    fn toggle_mod(&mut self, name: String) {
        let entry = self
            .editor
            .mods_panel
            .entries()
            .iter()
            .find(|e| e.manifest.name == name)
            .map(|e| (e.manifest.enabled, e.manifest.name.clone()));
        let Some((enabled, name)) = entry else {
            self.status = format!("No mod named '{name}'");
            return;
        };
        if !enabled && self.editor.mods_panel.pending_native_confirm.as_deref() == Some(&name) {
            if self.editor.mods_panel.confirm_enable_native(&name) {
                self.status = format!("Native mod '{name}' enabled (confirmed by you)");
            } else {
                self.status = format!("Could not enable '{name}'");
            }
            return;
        }
        match self.editor.mods_panel.set_enabled(&name, !enabled, false) {
            Ok(EnableOutcome::Applied) => {
                self.status = format!("Mod '{name}' {}", if enabled { "disabled" } else { "enabled" });
            }
            Ok(EnableOutcome::NeedsConfirmation { warning }) => {
                self.status = format!("{warning} Click again to confirm enabling '{name}'.");
            }
            Err(e) => self.status = format!("{e}"),
        }
    }

    fn render_top_bar(&mut self, cx: &mut Context<Self>) -> Div {
        let play_label = if self.playing {
            format!("■ Stop ({} ticks)", self.play_ticks)
        } else {
            "▶ Play".to_string()
        };
        div()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .bg(rgb(0x1c1f28))
            .child(div().text_color(rgb(0x9fb4d8)).child(
                "STANBEYOND Spark v0.1 — Editor".to_string(),
            ))
            .child(btn(cx, "add-sprite".into(), "+ Sprite".into(), |this, _, _| {
                this.add_object("sprite_2d");
            }))
            .child(btn(cx, "add-box".into(), "+ Box".into(), |this, _, _| {
                this.add_object("box_3d");
            }))
            .child(btn(cx, "add-light".into(), "+ Light".into(), |this, _, _| {
                this.add_object("light");
            }))
            .child(btn(cx, "add-model".into(), "+ Model".into(), |this, _, _| {
                this.add_object("model_3d");
            }))
            .child(btn(cx, "play".into(), play_label, |this, _, cx| {
                this.toggle_play(cx);
            }))
            .child(btn(cx, "save".into(), "Save".into(), |this, _, _| {
                this.save_project();
            }))
            .child(btn(cx, "load".into(), "Load".into(), |this, _, _| {
                this.load_project();
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .text_color(rgb(0x8a8f9d))
                    .child("AI:".to_string()),
            )
            .child(checkbox(
                cx,
                "ai-master".into(),
                "AI".into(),
                self.editor.ai_assist.ai_enabled,
                |this, _, _| this.toggle_ai_master(),
            ))
            .child(checkbox(
                cx,
                "ai-playtest".into(),
                "Playtest".into(),
                self.editor.ai_assist.playtest_enabled,
                |this, _, _| this.toggle_ai_playtest(),
            ))
            .child(checkbox(
                cx,
                "ai-balance".into(),
                "Balance".into(),
                self.editor.ai_assist.balance_enabled,
                |this, _, _| this.toggle_ai_balance(),
            ))
            .child(
                div()
                    .flex_1()
                    .text_color(rgb(0x8a8f9d))
                    .child(format!("Scene: {} ({} objects)", self.editor.scene.name, self.editor.scene.objects.len())),
            )
    }

    fn render_object_list(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut col = div()
            .flex()
            .flex_col()
            .id("obj-list")
            .w(px(230.0))
            .gap_1()
            .overflow_y_scroll()
            .child(header("Objects (click to select)"));
        let selected: Option<String> = self.editor.selected_object_id().map(|s| s.to_string());
        for obj in self.editor.scene.objects.clone() {
            let id = obj.id.clone();
            let is_sel = selected.as_deref() == Some(&id);
            let label = format!(
                "{} ({}) @ ({:.1}, {:.1}, {:.1})",
                obj.name,
                kind_value(&obj),
                obj.position.x,
                obj.position.y,
                obj.position.z
            );
            let row = div()
                .id(SharedString::from(format!("obj-row-{id}")))
                .flex()
                .px_2()
                .py_1()
                .rounded_md()
                .bg(if is_sel { rgb(0x2e3a55) } else { rgb(0x1e212b) })
                .hover(|this| this.bg(rgb(0x2a2f3d)))
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    if let Err(e) = this.editor.select_object(Some(&id)) {
                        this.status = format!("{e}");
                    }
                    cx.notify();
                }))
                .child(label);
            col = col.child(row);
        }
        col.child(btn(cx, "remove-obj".into(), "Remove selected".into(), |this, _, _| {
            this.remove_selected();
        }))
    }

    fn render_inspector(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut col = div()
            .flex()
            .flex_col()
            .id("inspector")
            .w(px(280.0))
            .gap_1()
            .overflow_y_scroll()
            .child(header("Inspector"));
        let Some(obj) = self.editor.selected_object().cloned() else {
            return col.child(
                div()
                    .px_2()
                    .py_1()
                    .text_color(rgb(0x8a8f9d))
                    .child("No object selected — click one in the list.".to_string()),
            );
        };
        let obj_id = obj.id.clone();
        let _ = obj_id;
        col = col.child(
            div()
                .px_2()
                .py_1()
                .child(format!("{} — {}", obj.name, obj.id)),
        );
        col = col.child(dropdown_row(
            cx,
            "insp-kind".into(),
            "Kind".into(),
            label_of(KIND_OPTIONS, kind_value(&obj)),
            |this, _, _| this.cycle_kind(),
        ));
        col = col.child(checkbox(
            cx,
            "insp-visible".into(),
            "Visible".into(),
            obj.visible,
            |this, _, _| this.toggle_visible(),
        ));
        col = col.child(header("Physics"));
        col = col.child(dropdown_row(
            cx,
            "insp-shape".into(),
            "Shape".into(),
            label_of(SHAPE_OPTIONS, shape_value(&obj)),
            |this, _, _| this.cycle_shape(),
        ));
        for (name, label) in [
            ("enabled", "Physics enabled"),
            ("is_static", "Static (never moves)"),
            ("ccd", "CCD (no tunnelling)"),
        ] {
            let cur = match name {
                "enabled" => obj.physics.enabled,
                "is_static" => obj.physics.is_static,
                "ccd" => obj.physics.ccd,
                _ => false,
            };
            col = col.child(checkbox(
                cx,
                format!("insp-phys-{name}").into(),
                label.to_string(),
                cur,
                move |this, _, _| this.toggle_physics_flag(name),
            ));
        }
        col = col.child(checkbox(
            cx,
            "insp-autocollider".into(),
            "Auto Collider (engine picks)".into(),
            obj.auto_collider.enabled,
            |this, _, _| this.toggle_auto_collider(),
        ));
        col = col.child(dropdown_row(
            cx,
            "insp-collider".into(),
            "Collider".into(),
            format!(
                "{} (effective: {:?})",
                label_of(COLLIDER_KIND_OPTIONS, collider_value(&obj)),
                obj.auto_collider.effective()
            ),
            |this, _, _| this.cycle_collider(),
        ));
        col = col.child(header("Light & material"));
        col = col.child(dropdown_row(
            cx,
            "insp-light".into(),
            "Light".into(),
            if light_value(&obj) == "none" {
                "No light".to_string()
            } else {
                label_of(LIGHT_TYPE_OPTIONS, light_value(&obj))
            },
            |this, _, _| this.cycle_light_type(),
        ));
        col = col.child(dropdown_row(
            cx,
            "insp-material".into(),
            "Material".into(),
            label_of(crate::catalog::MATERIAL_KIND_OPTIONS, material_value(&obj)),
            |this, _, _| this.cycle_material(),
        ));
        col = col.child(header("Behaviours"));
        for opt in crate::catalog::BEHAVIOUR_OPTIONS {
            let cur = match opt.value {
                "platformer" => obj.behaviours.platformer,
                "top_down_movement" => obj.behaviours.top_down_movement,
                "draggable" => obj.behaviours.draggable,
                "physics" => obj.behaviours.physics,
                "tween" => obj.behaviours.tween,
                "pathfinding" => obj.behaviours.pathfinding,
                _ => false,
            };
            let value = opt.value;
            col = col.child(checkbox(
                cx,
                format!("insp-beh-{}", opt.value).into(),
                opt.label.to_string(),
                cur,
                move |this, _, _| this.toggle_behaviour(value),
            ));
        }
        col = col.child(header("Scene"));
        col = col.child(dropdown_row(
            cx,
            "insp-quality".into(),
            "Lighting quality".into(),
            label_of(QUALITY_MODE_OPTIONS, quality_value(&self.editor.scene)),
            |this, _, _| this.cycle_quality(),
        ));
        col = col.child(dropdown_row(
            cx,
            "insp-framegen".into(),
            "Frame generation".into(),
            label_of(FRAME_GEN_MODE_OPTIONS, frame_gen_value(&self.editor.scene)),
            |this, _, _| this.cycle_frame_gen(),
        ));
        col
    }

    /// Top-level tab bar: 2D Viewport / 3D Viewport / 3D Modeling.
    /// The active tab is highlighted; switching never clobbers
    /// another tab's state (each tab keeps its own viewport /
    /// modeling state in `EditorState::tabs`).
    fn render_tab_bar(&mut self, cx: &mut Context<Self>) -> Div {
        let active = self.editor.active_tab();
        let mut bar = div()
            .flex()
            .gap_2()
            .px_2()
            .py_1()
            .bg(rgb(0x1c1f28));
        for tab in EditorTab::ALL {
            let is_active = active == tab;
            let label = if is_active {
                format!("● {}", tab.label())
            } else {
                tab.label().to_string()
            };
            bar = bar.child(
                div()
                    .id(SharedString::from(format!("tab-{}", tab.label())))
                    .flex()
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .bg(if is_active { rgb(0x3a4052) } else { rgb(0x2a2f3d) })
                    .text_color(rgb(0xe8e8e8))
                    .hover(|this| this.bg(rgb(0x4a5165)))
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        this.editor.switch_tab(tab);
                        cx.notify();
                    }))
                    .child(label),
            );
        }
        bar
    }

    fn render_center(&mut self, cx: &mut Context<Self>) -> Stateful<Div> {
        match self.editor.active_tab() {
            EditorTab::Viewport2d => self.render_viewport(cx, true),
            EditorTab::Viewport3d => self.render_viewport(cx, false),
            EditorTab::Modeling => self.render_modeling(cx),
        }
    }

    /// One viewport tab: its own camera controls + the shared scene
    /// list + the shared event sheet. The 2D and 3D tabs share the
    /// ECS / event system and project format underneath, but each
    /// remembers its own pan/zoom (2D) or orbit/dolly (3D).
    fn render_viewport(&mut self, cx: &mut Context<Self>, two_d: bool) -> Stateful<Div> {
        let (title, controls) = if two_d {
            let v2 = &self.editor.tabs.viewport_2d;
            (
                format!(
                    "2D Viewport — {} (pan {:.0},{:.0} zoom {:.2}x{})",
                    self.editor.scene.name,
                    v2.pan_x,
                    v2.pan_y,
                    v2.zoom,
                    if v2.show_grid { " grid" } else { "" }
                ),
                self.render_viewport_controls_2d(cx),
            )
        } else {
            let v3 = &self.editor.tabs.viewport_3d;
            (
                format!(
                    "3D Viewport — {} (yaw {:.0}° pitch {:.0}° dist {:.1}{})",
                    self.editor.scene.name,
                    v3.yaw_deg,
                    v3.pitch_deg,
                    v3.distance,
                    if v3.show_grid { " grid" } else { "" }
                ),
                self.render_viewport_controls_3d(cx),
            )
        };
        let mut scene_col = div()
            .flex()
            .flex_col()
            .id("scene-view")
            .flex_1()
            .gap_1()
            .overflow_y_scroll()
            .child(header(&format!(
                "{title} (text list in v0.1; rendered viewport is renderer work)"
            )))
            .child(controls);
        for obj in self.editor.scene.objects.clone() {
            scene_col = scene_col.child(
                div().px_2().py_1().child(format!(
                    "{} [{}] pos ({:.2}, {:.2}, {:.2}) rot z {:.2} scale ({:.1}, {:.1}, {:.1}){}",
                    obj.name,
                    kind_value(&obj),
                    obj.position.x,
                    obj.position.y,
                    obj.position.z,
                    obj.rotation.z,
                    obj.scale.x,
                    obj.scale.y,
                    obj.scale.z,
                    if obj.visible { "" } else { " (hidden)" }
                )),
            );
        }
        if self.editor.scene.objects.is_empty() {
            scene_col = scene_col.child(
                div()
                    .px_2()
                    .py_1()
                    .text_color(rgb(0x8a8f9d))
                    .child("Scene is empty — add a sprite, box, light or model.".to_string()),
            );
        }

        div()
            .id("viewport-center")
            .flex()
            .flex_col()
            .flex_1()
            .gap_2()
            .child(scene_col)
            .child(self.render_event_sheet(cx))
    }

    fn render_viewport_controls_2d(&mut self, cx: &mut Context<Self>) -> Div {
        let grid = self.editor.tabs.viewport_2d.show_grid;
        div()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .child(btn(cx, "v2-pan-left".into(), "◀".into(), |this, _, _| {
                this.editor.tabs.viewport_2d.pan_by(-20.0, 0.0);
            }))
            .child(btn(cx, "v2-pan-right".into(), "▶".into(), |this, _, _| {
                this.editor.tabs.viewport_2d.pan_by(20.0, 0.0);
            }))
            .child(btn(cx, "v2-pan-up".into(), "▲".into(), |this, _, _| {
                this.editor.tabs.viewport_2d.pan_by(0.0, -20.0);
            }))
            .child(btn(cx, "v2-pan-down".into(), "▼".into(), |this, _, _| {
                this.editor.tabs.viewport_2d.pan_by(0.0, 20.0);
            }))
            .child(btn(cx, "v2-zoom-out".into(), "−".into(), |this, _, _| {
                this.editor.tabs.viewport_2d.zoom_out();
            }))
            .child(btn(cx, "v2-zoom-in".into(), "+".into(), |this, _, _| {
                this.editor.tabs.viewport_2d.zoom_in();
            }))
            .child(btn(cx, "v2-reset".into(), "Reset view".into(), |this, _, _| {
                this.editor.tabs.viewport_2d.reset_view();
            }))
            .child(checkbox(cx, "v2-grid".into(), "Grid".into(), grid, |this, _, _| {
                this.editor.tabs.viewport_2d.show_grid = !this.editor.tabs.viewport_2d.show_grid;
            }))
    }

    fn render_viewport_controls_3d(&mut self, cx: &mut Context<Self>) -> Div {
        let grid = self.editor.tabs.viewport_3d.show_grid;
        div()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .child(btn(cx, "v3-yaw-left".into(), "◀ yaw".into(), |this, _, _| {
                this.editor.tabs.viewport_3d.orbit_by(-15.0, 0.0);
            }))
            .child(btn(cx, "v3-yaw-right".into(), "yaw ▶".into(), |this, _, _| {
                this.editor.tabs.viewport_3d.orbit_by(15.0, 0.0);
            }))
            .child(btn(cx, "v3-pitch-up".into(), "▲ pitch".into(), |this, _, _| {
                this.editor.tabs.viewport_3d.orbit_by(0.0, 10.0);
            }))
            .child(btn(cx, "v3-pitch-down".into(), "▼ pitch".into(), |this, _, _| {
                this.editor.tabs.viewport_3d.orbit_by(0.0, -10.0);
            }))
            .child(btn(cx, "v3-dolly-in".into(), "− dolly".into(), |this, _, _| {
                this.editor.tabs.viewport_3d.dolly_in();
            }))
            .child(btn(cx, "v3-dolly-out".into(), "+ dolly".into(), |this, _, _| {
                this.editor.tabs.viewport_3d.dolly_out();
            }))
            .child(btn(cx, "v3-reset".into(), "Reset view".into(), |this, _, _| {
                this.editor.tabs.viewport_3d.reset_view();
            }))
            .child(checkbox(cx, "v3-grid".into(), "Grid".into(), grid, |this, _, _| {
                this.editor.tabs.viewport_3d.show_grid = !this.editor.tabs.viewport_3d.show_grid;
            }))
    }

    /// Event sheet (linear When / If / Do rows — dropdowns only).
    /// Shared by both viewport tabs; the Modeling tab has its own
    /// panel instead.
    fn render_event_sheet(&mut self, cx: &mut Context<Self>) -> Stateful<Div> {
        let mut events_col = div()
            .flex()
            .flex_col()
            .id("event-sheet")
            .flex_1()
            .gap_1()
            .overflow_y_scroll()
            .child(header("Event sheet — When / If / Do (dropdowns only, no node graph)"));
        for (index, row) in self.editor.scene.events.clone().into_iter().enumerate() {
            let mut row_div = div().flex().items_center().gap_2().px_2().py_1();
            row_div = row_div.child(dropdown_row(
                cx,
                format!("ev-{index}-when").into(),
                "When".into(),
                label_of(WHEN_OPTIONS, &row.when),
                move |this, _, _| this.cycle_event_field(index, "when"),
            ));
            row_div = row_div.child(dropdown_row(
                cx,
                format!("ev-{index}-cond").into(),
                "If".into(),
                label_of(CONDITION_OPTIONS, &row.condition),
                move |this, _, _| this.cycle_event_field(index, "condition"),
            ));
            row_div = row_div.child(dropdown_row(
                cx,
                format!("ev-{index}-act").into(),
                "Do".into(),
                label_of(ACTION_OPTIONS, &row.action),
                move |this, _, _| this.cycle_event_field(index, "action"),
            ));
            let enabled = row.enabled;
            row_div = row_div.child(checkbox(
                cx,
                format!("ev-{index}-enabled").into(),
                "On".into(),
                enabled,
                move |this, _, _| this.toggle_event_enabled(index),
            ));
            row_div = row_div.child(btn(
                cx,
                format!("ev-{index}-del").into(),
                "✕".into(),
                move |this, _, _| this.remove_event_row(index),
            ));
            events_col = events_col.child(row_div);
        }
        events_col = events_col.child(btn(
            cx,
            "ev-add".into(),
            "+ Add event row".into(),
            |this, _, _| this.add_event_row(),
        ));
        events_col
    }

    /// The 3D Modeling tab: asset-library search (dataset 1) +
    /// RAG code-gen (dataset 2), headless GLB export + validation,
    /// import into the scene. Its state, system prompt and RAG
    /// index are isolated from the main chat assistant — this panel
    /// never reads or writes chat messages.
    fn render_modeling(&mut self, cx: &mut Context<Self>) -> Stateful<Div> {
        let modeling = self.editor.tabs.modeling.clone();
        let backend_available = self.modeling_backend.is_some();
        let byok_configured = self.modeling_byok.is_some();
        let mut col = div()
            .flex()
            .flex_col()
            .id("modeling-tab")
            .flex_1()
            .gap_2()
            .overflow_y_scroll()
            .child(header(&format!(
                "3D Modeling — asset library ({} assets) + RAG code-gen (isolated from main chat)",
                match &self.modeling_backend {
                    Some(b) => b.index_count(),
                    None => 0,
                }
            )));
        if !backend_available {
            col = col.child(
                div()
                    .px_2()
                    .py_1()
                    .text_color(rgb(0xd8a09f))
                    .child("Modeling backend unavailable — the embedded index failed to load.".to_string()),
            );
            return col;
        }

        // --- Library search (dataset 1) ---
        let search_text = if modeling.query.is_empty() {
            "Search the asset library… (Enter to search)".to_string()
        } else {
            format!("> {}", modeling.query)
        };
        col = col
            .child(header("Asset library — search"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .child(
                        div()
                            .id("modeling-search-input")
                            .flex()
                            .flex_1()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(0x1e212b))
                            .track_focus(&self.search_focus)
                            .on_click(cx.listener(|this, _ev, window, _cx| {
                                window.focus(&this.search_focus);
                            }))
                            .on_key_down(cx.listener(|this, ev, _window, cx| {
                                this.modeling_search_key(ev);
                                cx.notify();
                            }))
                            .child(search_text),
                    )
                    .child(btn(cx, "modeling-search".into(), "Search".into(), |this, _, _| {
                        this.do_modeling_search();
                    }))
                    .child(dropdown_row(
                        cx,
                        "modeling-domain".into(),
                        "Domain".into(),
                        modeling
                            .domain_filter
                            .clone()
                            .unwrap_or_else(|| "all".to_string()),
                        |this, _, _| this.cycle_domain_filter(),
                    )),
            );
        for hit in &modeling.results {
            let hit_id = hit.id.clone();
            let is_sel = modeling.selected_asset.as_deref() == Some(&hit_id);
            col = col.child(
                div()
                    .id(SharedString::from(format!("modeling-hit-{}", hit.id)))
                    .flex()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(if is_sel { rgb(0x2e3a55) } else { rgb(0x1e212b) })
                    .hover(|this| this.bg(rgb(0x2a2f3d)))
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        this.editor.tabs.modeling.selected_asset = Some(hit_id.clone());
                        cx.notify();
                    }))
                    .child(format!("{} [{}] score {}", hit.title, hit.domain, hit.score)),
            );
        }
        if modeling.results.is_empty() {
            col = col.child(
                div()
                    .px_2()
                    .py_1()
                    .text_color(rgb(0x8a8f9d))
                    .child("No results yet — search the library above.".to_string()),
            );
        }
        col = col
            .child(btn(cx, "modeling-import-lib".into(), "Import selected asset".into(), |this, _, _| {
                this.do_library_import();
            }))
            .child(
                div()
                    .px_2()
                    .text_color(rgb(0x8a8f9d))
                    .child("Library GLB links are signed and expire — the imported object stores the stable re-resolution URL; download the GLB before it renders.".to_string()),
            );

        // --- RAG code-gen (dataset 2) ---
        let rag_text = if modeling.rag_prompt.is_empty() {
            "Describe the model… (Enter to retrieve examples)".to_string()
        } else {
            format!("> {}", modeling.rag_prompt)
        };
        col = col
            .child(header("RAG code-gen — retrieve examples, generate Three.js"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .child(
                        div()
                            .id("modeling-rag-input")
                            .flex()
                            .flex_1()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(0x1e212b))
                            .track_focus(&self.rag_focus)
                            .on_click(cx.listener(|this, _ev, window, _cx| {
                                window.focus(&this.rag_focus);
                            }))
                            .on_key_down(cx.listener(|this, ev, _window, cx| {
                                this.modeling_rag_key(ev);
                                cx.notify();
                            }))
                            .child(rag_text),
                    )
                    .child(btn(cx, "modeling-retrieve".into(), "Retrieve".into(), |this, _, _| {
                        this.do_modeling_retrieve();
                    })),
            );
        for ex in &modeling.retrieved {
            col = col.child(div().px_2().py_1().child(format!(
                "RAG [{}] {} [{}] score {}",
                ex.source, ex.title, ex.domain, ex.score
            )));
        }
        if modeling.retrieved.is_empty() {
            col = col.child(
                div()
                    .px_2()
                    .py_1()
                    .text_color(rgb(0x8a8f9d))
                    .child("No examples retrieved yet.".to_string()),
            );
        }
        if byok_configured {
            col = col.child(btn(cx, "modeling-generate".into(), "Generate code (BYOK)".into(), |this, _, _| {
                this.do_modeling_generate();
            }));
        } else {
            col = col.child(
                div()
                    .px_2()
                    .py_1()
                    .text_color(rgb(0xd8a09f))
                    .child("Code-gen needs a BYOK endpoint — set STANBEYOND_BYOK_BASE_URL (local Ollama / LM Studio or cloud).".to_string()),
            );
        }
        let code_preview = match &modeling.generated_code {
            Some(code) => code.lines().take(12).collect::<Vec<_>>().join("\n"),
            None => "No code generated yet.".to_string(),
        };
        col = col.child(
            div()
                .flex()
                .flex_col()
                .id("modeling-code")
                .px_2()
                .py_1()
                .bg(rgb(0x1e212b))
                .child(code_preview),
        );
        let validation_line = match &modeling.validation {
            Some(crate::GlbValidation::Valid {
                version,
                total_length,
            }) => format!("GLB valid: version {version}, {total_length} bytes"),
            Some(crate::GlbValidation::Invalid(reason)) => format!("GLB invalid: {reason}"),
            None => "No export yet — export validates the GLB bytes.".to_string(),
        };
        col = col
            .child(
                div()
                    .flex()
                    .gap_2()
                    .px_2()
                    .child(btn(cx, "modeling-export".into(), "Export GLB".into(), |this, _, _| {
                        this.do_modeling_export();
                    }))
                    .child(btn(cx, "modeling-import".into(), "Import GLB into scene".into(), |this, _, _| {
                        this.do_modeling_import();
                    })),
            )
            .child(div().px_2().py_1().child(validation_line));
        if let Some(path) = &modeling.exported_path {
            col = col.child(
                div()
                    .px_2()
                    .text_color(rgb(0x8a8f9d))
                    .child(format!("Exported: {}", path.display())),
            );
        }
        if let Some(err) = &modeling.error {
            col = col.child(
                div()
                    .px_2()
                    .py_1()
                    .text_color(rgb(0xd8a09f))
                    .child(format!("Modeling: {err}")),
            );
        }
        col
    }

    fn render_chat(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let (mcp_line, byok_line) = match &self.chat {
            Some(chat) => (
                if chat.mcp_connected() {
                    format!("MCP: connected ({} tools, live physics)", chat.mcp_tools().len())
                } else {
                    "MCP: handshake failed".to_string()
                },
                if chat.has_byok() {
                    "BYOK: configured".to_string()
                } else {
                    "BYOK: not configured".to_string()
                },
            ),
            None => (
                "MCP: unavailable".to_string(),
                "BYOK: unavailable".to_string(),
            ),
        };
        let mut col = div()
            .flex()
            .flex_col()
            .id("chat-list")
            .flex_1()
            .gap_1()
            .overflow_y_scroll()
            .child(header("Chat — AI assistant (BYOK + MCP)"))
            .child(
                div()
                    .px_2()
                    .text_color(rgb(0x8a8f9d))
                    .child(format!("{mcp_line} • {byok_line}")),
            );
        if let Some(chat) = &self.chat {
            let messages = chat.messages();
            let start = messages.len().saturating_sub(8);
            for msg in &messages[start..] {
                let text: String = msg.content.chars().take(160).collect();
                col = col.child(div().px_2().py_1().child(format!(
                    "[{}] {text}",
                    msg.role.as_str()
                )));
            }
            if messages.is_empty() {
                col = col.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_color(rgb(0x8a8f9d))
                        .child(
                            "No messages yet. Type below and press Enter — the AI can \
                             create objects, set properties and write Basic / Lua via MCP."
                                .to_string(),
                        ),
                );
            }
        }
        let input_text = if self.chat_input.is_empty() {
            "Type a message… (Enter to send)".to_string()
        } else {
            format!("> {}", self.chat_input)
        };
        col = col
            .child(
                div()
                    .id("chat-input")
                    .flex()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(rgb(0x1e212b))
                    .track_focus(&self.chat_focus)
                    .on_click(cx.listener(|this, _ev, window, _cx| {
                        window.focus(&this.chat_focus);
                    }))
                    .on_key_down(cx.listener(|this, ev, _window, cx| {
                        this.chat_key(ev);
                        cx.notify();
                    }))
                    .child(input_text),
            )
            .child(btn(cx, "chat-send".into(), "Send".into(), |this, _, _| {
                this.send_chat();
            }));
        col
    }

    fn render_scripts(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut col = div()
            .flex()
            .flex_col()
            .id("script-list")
            .h(px(190.0))
            .gap_1()
            .overflow_y_scroll()
            .child(header("Scripts (Lua + STANBEYOND Basic)"));
        for entry in self.editor.scripts_panel.entries().iter().take(6).cloned() {
            let path = self
                .editor
                .scripts_panel
                .scripts_dir()
                .join(&entry.relative_path);
            let label = format!(
                "{} ({}){}",
                entry.name,
                entry.relative_path.to_string_lossy(),
                if entry.enabled { "" } else { " [disabled]" }
            );
            col = col.child(
                div()
                    .id(SharedString::from(format!("script-entry-{}", entry.name)))
                    .flex()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .hover(|this| this.bg(rgb(0x232733)))
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        if let Err(e) = this.editor.scripts_panel.open(&path) {
                            this.status = format!("Open failed: {e}");
                        }
                        cx.notify();
                    }))
                    .child(label),
            );
        }
        match self.editor.scripts_panel.open_script() {
            Some(open) => {
                let key = self
                    .editor
                    .scripts_panel
                    .open_script_key()
                    .unwrap_or_default();
                let lang = match open.language {
                    scripting::ScriptLanguage::Lua => "lua",
                    scripting::ScriptLanguage::Basic => "basic",
                    scripting::ScriptLanguage::Wasm => "wasm",
                };
                let dirty = open.is_dirty();
                let header_line = format!(
                    "Open: {} ({} — {}){}",
                    open.name,
                    open.path.display(),
                    lang,
                    if dirty { " • unsaved" } else { "" }
                );
                col = col.child(div().px_2().py_1().child(header_line));
                // Per-line rows with a breakpoint gutter: click a
                // line to toggle its breakpoint (● set, ○ clear).
                // The whole buffer is shown (the column scrolls).
                for (i, line_text) in open.contents.lines().enumerate() {
                    let line_no = i + 1;
                    let has_bp = self.editor.scripts_panel.has_breakpoint(&key, line_no);
                    let mark = if has_bp { "●" } else { "○" };
                    let row = format!("{mark} {line_no:>3}: {line_text}");
                    col = col.child(
                        div()
                            .id(SharedString::from(format!("script-line-{line_no}")))
                            .flex()
                            .px_2()
                            .on_click(cx.listener(move |this, _ev, _window, cx| {
                                this.editor
                                    .scripts_panel
                                    .toggle_breakpoint_for_open(line_no);
                                cx.notify();
                            }))
                            .child(row),
                    );
                }
                col = col
                    .child(btn(cx, "script-run".into(), "Run".into(), |this, _, _| {
                        this.run_open_script();
                    }))
                    .child(btn(cx, "script-save".into(), "Save".into(), |this, _, _| {
                        this.save_open_script();
                    }))
                    .child(btn(cx, "script-close".into(), "Close".into(), |this, _, _| {
                        this.editor.scripts_panel.close();
                    }));
                // --- Step-through debugger controls ---
                col = col
                    .child(header("Debugger (breakpoints persist in the project)"))
                    .child(btn(cx, "script-debug".into(), "Debug".into(), |this, _, _| {
                        this.debug_start_open_script();
                    }))
                    .child(btn(cx, "script-continue".into(), "Continue".into(), |this, _, _| {
                        this.debug_resume_script(DebugStep::Continue);
                    }))
                    .child(btn(cx, "script-step-into".into(), "Step Into".into(), |this, _, _| {
                        this.debug_resume_script(DebugStep::Into);
                    }))
                    .child(btn(cx, "script-step-over".into(), "Step Over".into(), |this, _, _| {
                        this.debug_resume_script(DebugStep::Over);
                    }))
                    .child(btn(cx, "script-step-out".into(), "Step Out".into(), |this, _, _| {
                        this.debug_resume_script(DebugStep::Out);
                    }))
                    .child(btn(cx, "script-debug-stop".into(), "Stop".into(), |this, _, _| {
                        this.debug_stop_script();
                    }));
                if let Some(msg) = self.editor.scripts_panel.debug_message() {
                    col = col.child(div().px_2().py_1().child(msg.to_string()));
                }
                if let Some(pause) = self.editor.scripts_panel.debug_pause().cloned() {
                    let locals = if pause.locals.is_empty() {
                        "locals: (none)".to_string()
                    } else {
                        format!(
                            "locals: {}",
                            pause
                                .locals
                                .iter()
                                .map(|l| format!("{} = {}", l.name, l.value))
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    };
                    let stack = if pause.stack.is_empty() {
                        "stack: (none)".to_string()
                    } else {
                        format!(
                            "stack: {}",
                            pause
                                .stack
                                .iter()
                                .map(|f| format!(
                                    "{}{}",
                                    f.name.clone().unwrap_or_else(|| "?".to_string()),
                                    f.line
                                        .map(|l| format!(":{l}"))
                                        .unwrap_or_default()
                                ))
                                .collect::<Vec<_>>()
                                .join(" ← ")
                        )
                    };
                    col = col
                        .child(div().px_2().child(format!(
                            "Paused: {:?} at line {} (depth {})",
                            pause.reason, pause.line, pause.depth
                        )))
                        .child(div().px_2().child(locals))
                        .child(div().px_2().child(stack));
                }
                for (expr, value) in self.editor.scripts_panel.watch_values() {
                    col = col.child(
                        div()
                            .px_2()
                            .child(format!("watch {expr} = {value}")),
                    );
                }
                let watch_text = if self.watch_input.is_empty() {
                    "Add watch… (Enter to add)".to_string()
                } else {
                    format!("> {}", self.watch_input)
                };
                col = col.child(
                    div()
                        .id("script-watch-input")
                        .flex()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(0x1e212b))
                        .track_focus(&self.watch_focus)
                        .on_click(cx.listener(|this, _ev, window, _cx| {
                            window.focus(&this.watch_focus);
                        }))
                        .on_key_down(cx.listener(|this, ev, _window, cx| {
                            this.watch_key(ev);
                            cx.notify();
                        }))
                        .child(watch_text),
                );
                let last_logs: Vec<String> = self
                    .editor
                    .scripts_panel
                    .debug_logs()
                    .into_iter()
                    .rev()
                    .take(3)
                    .collect();
                if !last_logs.is_empty() {
                    col = col.child(div().px_2().child(format!(
                        "debug logs: {}",
                        last_logs.into_iter().rev().collect::<Vec<_>>().join(" | ")
                    )));
                }
            }
            None => {
                col = col.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_color(rgb(0x8a8f9d))
                        .child("No script open — click a script above, or let the chat generate one.".to_string()),
                );
            }
        }
        col
    }

    fn render_right(&mut self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .w(px(330.0))
            .gap_2()
            .child(self.render_chat(cx))
            .child(self.render_scripts(cx))
    }

    fn render_bottom(&mut self, cx: &mut Context<Self>) -> Div {
        // Mods only now: the 3D Modeling tab lives in the center
        // column as its own top-level tab (see render_modeling).
        let mut mods = div()
            .flex()
            .flex_col()
            .id("mods-list")
            .flex_1()
            .gap_1()
            .overflow_y_scroll()
            .child(header("Mods (mods/ + addons/ + scripts/)"));
        for entry in self.editor.mods_panel.entries().iter().cloned() {
            let name = entry.manifest.name.clone();
            let label = format!(
                "{} [{}]{}",
                entry.manifest.name,
                entry.folder,
                if self.editor.mods_panel.is_pack(&entry.manifest.name) {
                    " (pack — install to use)"
                } else {
                    ""
                }
            );
            let enabled = entry.manifest.enabled;
            let name_for_click = name.clone();
            mods = mods.child(checkbox(
                cx,
                format!("mod-{}", entry.manifest.name).into(),
                label,
                enabled,
                move |this, _, _| this.toggle_mod(name_for_click.clone()),
            ));
        }
        if self.editor.mods_panel.entries().is_empty() {
            mods = mods.child(
                div()
                    .px_2()
                    .py_1()
                    .text_color(rgb(0x8a8f9d))
                    .child("No mods found — drop JSON / native / WASM / Lua mods into mods/, addons/ or scripts/.".to_string()),
            );
        }
        if let Some(pending) = &self.editor.mods_panel.pending_native_confirm {
            mods = mods.child(div().px_2().py_1().text_color(rgb(0xd8a09f)).child(format!(
                "Native mod '{pending}' needs your confirmation (trust warning) — click its checkbox again to confirm."
            )));
        }
        div()
            .flex()
            .gap_2()
            .h(px(120.0))
            .px_2()
            .py_1()
            .child(mods)
    }
}

impl Render for EditorView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = self.status.clone();
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(0x14161d))
            .text_color(rgb(0xe8e8e8))
            .text_sm()
            .child(self.render_top_bar(cx))
            .child(self.render_tab_bar(cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .gap_2()
                    .p_2()
                    .child(self.render_object_list(cx))
                    .child(self.render_inspector(cx))
                    .child(self.render_center(cx))
                    .child(self.render_right(cx)),
            )
            .child(self.render_bottom(cx))
            .child(
                div()
                    .flex()
                    .px_3()
                    .py_1()
                    .bg(rgb(0x1c1f28))
                    .text_color(rgb(0x8a8f9d))
                    .child(status),
            )
    }
}
