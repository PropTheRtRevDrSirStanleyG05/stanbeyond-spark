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
//! During native Play, the 2D/3D scene view also shows a bounded 320x180
//! image from the existing wgpu renderer, linked to the editor's 3D orbit/dolly
//! controls and aimed at the world origin. While stopped, the same bridge
//! renders the scene the same way (see `ensure_stopped_scene_frame`) —
//! the stopped view is a rendered frame, not a text list; the text list
//! of objects is still shown below it. Script drawing
//! stays in its own clipped GPUI shapes panel, separate from the rendered scene image.
//! The bindings menu is rendered in this shell from `BindingsMenuState`
//! (dropdown/checkbox remap flow, same as Android); chat input is
//! multi-line (Shift+Enter inserts a newline, Enter sends).
//! The 3D Modeling tab is NOT a placeholder: search + RAG retrieval
//! run against the real embedded `glb-tab` index, and code-gen runs
//! through the user's BYOK endpoint with a headless Node + three
//! export (see `modeling.rs`).

use crate::bindings::BindingsMenuState;
use crate::catalog::DropdownOption;
use crate::catalog::{
    ACTION_OPTIONS, COLLIDER_KIND_OPTIONS, CONDITION_OPTIONS, FRAME_GEN_MODE_OPTIONS, KIND_OPTIONS,
    LIGHT_TYPE_OPTIONS, QUALITY_MODE_OPTIONS, SHAPE_OPTIONS, WHEN_OPTIONS,
};
use crate::mod_browser_panel::ModBrowserPanel;
use crate::modeling::{self, ModelingBackend};
use crate::mods_panel::{EnableOutcome, ModWatcher, ModsPanelState};
use viewport_tools::CommandAction;
use crate::tabs::EditorTab;
use crate::vr_panel::VrMode;
use crate::{hand_off_generated_to_script_panel, ChatSession, EditorState};
use engine_core::{
    CameraProjection, ColliderKind, EventRow, FrameGenMode, GameObject, Light, LightType,
    MaterialKind, ObjectKind, Project, QualityMode, Scene, Shape,
};
use gpui::prelude::*;
use gpui::*;
use image::{Frame, ImageBuffer, Rgba};
use input::InputCode;
use physics::PhysicsWorld;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
#[cfg(not(target_family = "wasm"))]
use std::time::Instant;
use std::time::SystemTime;
use video::VideoAsset;
#[cfg(not(target_family = "wasm"))]
mod play_scene_viewport;
#[cfg(not(target_family = "wasm"))]
use self::play_scene_viewport::{
    editor_orbit_camera, scene_rgba_to_gpui_image, PlayScenePreview, PlaySceneRenderWorker,
    PLAY_SCENE_RENDER_INTERVAL_TICKS, PLAY_SCENE_VIEWPORT_HEIGHT, PLAY_SCENE_VIEWPORT_WIDTH,
};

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
    launch_editor_inner(state, opts, None)
}

/// Open the editor with an app-owned Play session factory. The editor
/// supplies its active Lua/Basic buffer (or `None` for physics-only Play)
/// and delegates lifecycle/stepping to the app without depending on it.
pub fn launch_editor_with_play_factory(
    state: EditorState,
    opts: ShellOptions,
    play_factory: crate::PlaySessionFactory,
) -> i32 {
    launch_editor_inner(state, opts, Some(play_factory))
}

fn launch_editor_inner(
    state: EditorState,
    opts: ShellOptions,
    play_factory: Option<crate::PlaySessionFactory>,
) -> i32 {
    let auto_quit = opts.auto_quit_after;
    Application::new().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1280.0), px(800.0)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, cx| cx.new(|cx| EditorView::new(cx, state, opts, play_factory)),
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

/// Highest numeric `obj-N` suffix among the scene's object ids (0
/// when none use that shape). The `obj_counter` is a floor, not the
/// truth: a loaded project may already contain `obj-105` while the
/// counter still says 100, so the counter must be re-derived from
/// the ids on init and on load (see [`next_obj_id`]).
fn max_obj_suffix(scene: &Scene) -> u64 {
    scene
        .objects
        .iter()
        .filter_map(|o| o.id.strip_prefix("obj-")?.parse::<u64>().ok())
        .max()
        .unwrap_or(0)
}

/// The next free `obj-N` id for a scene, and the counter value to
/// store afterwards. Always above both the stored counter and the
/// highest id already in the scene, and never an id that already
/// exists (a loaded project may have gaps or hand-made ids).
fn next_obj_id(scene: &Scene, counter: u64) -> (String, u64) {
    let mut n = counter.max(max_obj_suffix(scene)).max(100) + 1;
    while scene.objects.iter().any(|o| o.id == format!("obj-{n}")) {
        n += 1;
    }
    (format!("obj-{n}"), n)
}

/// Counter value for a scene: at least 100 (the historical floor —
/// the example scene's ids are `obj-coin` / `obj-tree`, so fresh
/// adds start at `obj-101`), at least the object count, and at
/// least the highest `obj-N` suffix already present.
fn obj_counter_for(scene: &Scene) -> u64 {
    let count = scene.objects.len() as u64;
    count.max(100).max(max_obj_suffix(scene))
}

/// Fixed ticks due for `dt` seconds of elapsed Play time, given
/// the leftover fraction from the last call. Returns
/// `(ticks, leftover)`. Capped at 10 ticks per call with the
/// backlog dropped past the cap — the same spiral-of-death guard
/// the physics world's own accumulator applies
/// (`PhysicsWorld::step` caps at `MAX_TICKS_PER_STEP`). A caller
/// that feeds timer fires instead of elapsed time would step one
/// tick per fire regardless of how late the timer ran; feeding
/// elapsed time here keeps tick count == simulated time.
fn ticks_for_elapsed(accumulator: f32, dt: f32) -> (u64, f32) {
    if !dt.is_finite() || dt <= 0.0 {
        return (0, accumulator);
    }
    let total = accumulator + dt;
    // f32 division by 1/60 lands a hair either side of a whole
    // tick (0.5 tick + 0.5 tick must be exactly 1 tick), so use
    // the physics world's own nearest-tick tolerance rather
    // than a bare floor.
    let tick_ratio = total as f64 / (1.0f64 / 60.0);
    let nearest = tick_ratio.round();
    let tolerance = tick_ratio.abs().max(1.0) * f32::EPSILON as f64 * 2.0;
    let ticks = if (tick_ratio - nearest).abs() <= tolerance {
        nearest as u64
    } else {
        tick_ratio.floor() as u64
    };
    if ticks > 10 {
        return (10, 0.0);
    }
    let leftover = (total - ticks as f32 * (1.0 / 60.0)).max(0.0);
    (ticks, leftover)
}

/// Signature of the scene + orbit the stopped viewport renders.
/// The stopped frame is re-requested only when this changes, so
/// the render worker is not spammed on every GPUI redraw.
fn stopped_scene_signature(scene: &Scene, yaw_deg: f32, pitch_deg: f32, distance: f32) -> String {
    let mut sig = format!("orbit:{yaw_deg:.1}/{pitch_deg:.1}/{distance:.1}|");
    for obj in &scene.objects {
        sig.push_str(&format!(
            "{}:{:.2},{:.2},{:.2};",
            obj.id, obj.position.x, obj.position.y, obj.position.z
        ));
    }
    sig
}

/// What a keypress in the chat input means. Pure, so the
/// multi-line rules are testable without a GPUI window:
/// Shift+Enter inserts a newline, Enter sends.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ChatKeyAction {
    Send,
    Newline,
    Backspace,
    Insert(String),
    Ignore,
}

fn chat_key_action(key: &str, shift: bool, key_char: Option<&str>) -> ChatKeyAction {
    match key {
        "enter" if shift => ChatKeyAction::Newline,
        "enter" => ChatKeyAction::Send,
        "backspace" => ChatKeyAction::Backspace,
        _ => {
            if let Some(c) = key_char {
                ChatKeyAction::Insert(c.to_string())
            } else if key.chars().count() == 1 {
                ChatKeyAction::Insert(key.to_string())
            } else {
                ChatKeyAction::Ignore
            }
        }
    }
}

/// What one live-poll tick found. The shell loop polls the mod
/// watcher, the script panel's hot-reload and the project assets
/// folder on a 1 s timer, so a dropped-in mod / script / asset is
/// picked up without a restart (polling rescan — no `notify`
/// watcher is required by the spec).
#[derive(Debug, Default, PartialEq, Eq)]
struct LivePollReport {
    /// Mod entries listed after the poll.
    mods: usize,
    /// Scripts re-run by hot-reload this tick.
    scripts_rerun: usize,
    /// Asset paths whose bytes changed since the last poll.
    assets_changed: Vec<PathBuf>,
    /// Changed assets successfully reimported this tick.
    assets_reimported: usize,
    /// Changed assets whose reimport failed (last-good kept).
    assets_reimport_failed: usize,
    /// Changed assets the reimporter cannot handle
    /// (detection-only).
    assets_detection_only: usize,
}

/// Asset extensions the live poll watches under the project's
/// `assets/` folder (the same set `live-reimport` tracks).
const LIVE_ASSET_EXTENSIONS: &[&str] = &["png", "glb", "gltf", "obj"];

/// (m-time, len) snapshot of the watched asset files under `dir`
/// (recursive, `LIVE_ASSET_EXTENSIONS` only). Missing dir = empty.
fn scan_asset_mtimes(dir: &Path) -> HashMap<PathBuf, (SystemTime, u64)> {
    fn walk(dir: &Path, out: &mut HashMap<PathBuf, (SystemTime, u64)>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                walk(&path, out);
            } else if kind.is_file()
                && path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| LIVE_ASSET_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
            {
                if let Ok(meta) = entry.metadata() {
                    if let Ok(mtime) = meta.modified() {
                        out.insert(path, (mtime, meta.len()));
                    }
                }
            }
        }
    }
    let mut out = HashMap::new();
    walk(dir, &mut out);
    out
}

/// Short label for an [`input::InputCode`] in the bindings menu
/// (dropdown chips show `Space`, `Mouse Left`, `Pad A` …).
fn input_code_label(code: &InputCode) -> String {
    match code {
        InputCode::Key(k) => k.clone(),
        InputCode::MouseButton(b) => format!("Mouse {b}"),
        InputCode::GamepadButton(b) => format!("Pad {b}"),
        InputCode::GamepadAxis(a, d) => format!("Pad {a}{}", if *d > 0 { "+" } else { "-" }),
        InputCode::Touch(t) => format!("Touch {t}"),
    }
}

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
    let pos = options.iter().position(|o| o.value == current).unwrap_or(0);
    options[(pos + 1) % options.len()].value
}

/// Resolve a project-relative video path against the folder containing the
/// current project file. Absolute paths are kept unchanged.
fn resolve_video_path(input: &str, project_path: &Path) -> PathBuf {
    let path = PathBuf::from(input.trim());
    if path.is_absolute() {
        return path;
    }
    project_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .join(path)
}

/// Convert tightly packed RGBA frame data into GPUI's BGRA image byte order.
pub(super) fn rgba_to_bgra(rgba: &[u8]) -> Option<Vec<u8>> {
    if rgba.len() % 4 != 0 {
        return None;
    }
    let mut bgra = rgba.to_vec();
    for pixel in bgra.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Some(bgra)
}

fn frame_to_gpui_image(frame: &video::VideoFrame) -> Option<Arc<RenderImage>> {
    let bgra = rgba_to_bgra(&frame.rgba)?;
    let buffer = ImageBuffer::<Rgba<u8>, _>::from_raw(frame.width, frame.height, bgra)?;
    Some(Arc::new(RenderImage::new(vec![Frame::new(buffer)])))
}

const SCRIPT_DRAW_PREVIEW_WIDTH: f32 = 320.0;
const SCRIPT_DRAW_PREVIEW_HEIGHT: f32 = 160.0;

fn bounded_script_draw_commands(
    commands: Vec<scripting::ScriptDrawCommand>,
) -> Vec<scripting::ScriptDrawCommand> {
    commands
        .into_iter()
        .take(scripting::MAX_SCRIPT_DRAW_COMMANDS)
        .collect()
}

fn visible_script_draw_commands<'a>(
    scripted_play_active: bool,
    play_commands: &'a [scripting::ScriptDrawCommand],
    manual_commands: &'a [scripting::ScriptDrawCommand],
) -> &'a [scripting::ScriptDrawCommand] {
    if scripted_play_active {
        play_commands
    } else {
        manual_commands
    }
}

/// Convert a script-local pixel coordinate into the GPUI window coordinate
/// used by paths, without scaling or changing the script's pixel semantics.
fn script_canvas_point(origin: Point<Pixels>, x: f32, y: f32) -> Point<Pixels> {
    point(origin.x + px(x), origin.y + px(y))
}

/// Tessellate validated renderer-independent script commands into native GPUI paths.
/// Each command stays separate so mixed fills and strokes retain emission order.
fn script_draw_paths(
    commands: &[scripting::ScriptDrawCommand],
    origin: Point<Pixels>,
) -> anyhow::Result<Vec<(gpui::Path<Pixels>, gpui::Rgba)>> {
    let mut paths = Vec::with_capacity(commands.len().min(scripting::MAX_SCRIPT_DRAW_COMMANDS));
    for command in commands.iter().take(scripting::MAX_SCRIPT_DRAW_COMMANDS) {
        let (builder, colour) = match command {
            scripting::ScriptDrawCommand::Rect {
                x,
                y,
                width,
                height,
                colour,
            } => {
                let mut builder = PathBuilder::fill();
                builder.move_to(script_canvas_point(origin, *x, *y));
                builder.line_to(script_canvas_point(origin, *x + *width, *y));
                builder.line_to(script_canvas_point(origin, *x + *width, *y + *height));
                builder.line_to(script_canvas_point(origin, *x, *y + *height));
                builder.close();
                (builder, *colour)
            }
            scripting::ScriptDrawCommand::Circle {
                x,
                y,
                radius,
                colour,
            } => {
                const CIRCLE_KAPPA: f32 = 0.552_284_8;
                let point_on_circle = |dx: f32, dy: f32| {
                    script_canvas_point(origin, *x + dx * *radius, *y + dy * *radius)
                };
                let mut builder = PathBuilder::fill();
                builder.move_to(point_on_circle(1.0, 0.0));
                builder.cubic_bezier_to(
                    point_on_circle(0.0, 1.0),
                    point_on_circle(1.0, CIRCLE_KAPPA),
                    point_on_circle(CIRCLE_KAPPA, 1.0),
                );
                builder.cubic_bezier_to(
                    point_on_circle(-1.0, 0.0),
                    point_on_circle(-CIRCLE_KAPPA, 1.0),
                    point_on_circle(-1.0, CIRCLE_KAPPA),
                );
                builder.cubic_bezier_to(
                    point_on_circle(0.0, -1.0),
                    point_on_circle(-1.0, -CIRCLE_KAPPA),
                    point_on_circle(-CIRCLE_KAPPA, -1.0),
                );
                builder.cubic_bezier_to(
                    point_on_circle(1.0, 0.0),
                    point_on_circle(CIRCLE_KAPPA, -1.0),
                    point_on_circle(1.0, -CIRCLE_KAPPA),
                );
                builder.close();
                (builder, *colour)
            }
            scripting::ScriptDrawCommand::Line {
                from,
                to,
                width,
                colour,
            } => {
                let mut builder = PathBuilder::stroke(px(*width));
                builder.move_to(script_canvas_point(origin, from[0], from[1]));
                builder.line_to(script_canvas_point(origin, to[0], to[1]));
                (builder, *colour)
            }
            scripting::ScriptDrawCommand::CubicBezier {
                from,
                control1,
                control2,
                to,
                width,
                colour,
            } => {
                let mut builder = PathBuilder::stroke(px(*width));
                builder.move_to(script_canvas_point(origin, from[0], from[1]));
                builder.cubic_bezier_to(
                    script_canvas_point(origin, to[0], to[1]),
                    script_canvas_point(origin, control1[0], control1[1]),
                    script_canvas_point(origin, control2[0], control2[1]),
                );
                (builder, *colour)
            }
        };
        let colour = gpui::Rgba {
            r: colour[0],
            g: colour[1],
            b: colour[2],
            a: colour[3],
        };
        paths.push((builder.build()?, colour));
    }
    Ok(paths)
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
    mcp_server::PhysicsStepper(Arc::new(
        |scene: &mut engine_core::Scene, steps: u64| -> bool {
            let mut world = PhysicsWorld::from_scene_auto(scene);
            for _ in 0..steps {
                world.step_tick();
            }
            world.sync_to_scene(scene);
            true
        },
    ))
}

/// Take chat text only after the session and BYOK prerequisites pass.
/// This small helper keeps failure-path input preservation testable.
fn take_chat_input_if_ready(
    input: &mut String,
    session_available: bool,
    byok_available: bool,
) -> Option<String> {
    if !session_available || !byok_available {
        return None;
    }
    Some(std::mem::take(input))
}

// ---------------------------------------------------------------------------
// Phase 2c panel picker (shell.rs) — the 14 Phase 2b panels + the
// mod browser + the VR panel. Fourteen panels do not fit in the
// right column at once, so the picker shows one at a time below
// the chat / scripts panels; the picker row itself is a
// dropdown (click cycles), so the whole shell stays
// dropdown / checkbox / button UI — no node graph, ever.
// ---------------------------------------------------------------------------

/// Panel picker entries: `(id, label)`, in cycle order. The id is
/// the element-id prefix and the match arm in
/// [`EditorView::render_selected_panel`].
const PANEL_PICKER_ENTRIES: &[(&str, &str)] = &[
    ("versioning", "Versioning"),
    ("save", "Save System"),
    ("localization", "Localization"),
    ("dialogue", "Dialogue + Quests"),
    ("sprite", "Sprite Editor"),
    ("prefabs", "Prefabs"),
    ("hud", "HUD"),
    ("timeline", "Timeline"),
    ("enemy-ai", "Enemy AI"),
    ("viewport-tools", "Viewport Tools"),
    ("layouts", "Editor Layouts"),
    ("docs", "Docs"),
    ("platform", "Platform Services"),
    ("build-presets", "Build Presets"),
    ("mod-browser", "Mod Browser"),
    ("vr", "VR / XR"),
];

/// Index after `current` in the picker cycle (wraps around).
/// Pure, so the picker cycle is testable without a GPUI window.
fn next_panel_index(current: usize) -> usize {
    (current + 1) % PANEL_PICKER_ENTRIES.len()
}

/// Label of the picker entry at `index` (`"Versioning"`, …).
fn panel_picker_label(index: usize) -> &'static str {
    PANEL_PICKER_ENTRIES
        .get(index)
        .map(|(_, label)| *label)
        .unwrap_or("Versioning")
}

/// What [`EditorView::sync_vr_session`] should do on one tick.
/// Pure decision table, so the VR lifecycle is testable without a
/// session, a runtime or a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VrSyncAction {
    /// Panel wants a session and none runs — build + start one.
    Start,
    /// A session runs and the panel still wants it — poll a frame.
    Poll,
    /// A session runs but the panel no longer wants one — stop it.
    Stop,
    /// Nothing to do (no session, panel does not want one).
    Idle,
}

fn vr_sync_action(panel_wants_session: bool, session_running: bool) -> VrSyncAction {
    match (panel_wants_session, session_running) {
        (true, false) => VrSyncAction::Start,
        (true, true) => VrSyncAction::Poll,
        (false, true) => VrSyncAction::Stop,
        (false, false) => VrSyncAction::Idle,
    }
}

/// (project dir, project file name) for a project path — the two
/// pieces [`versioning::VersionStore::open`] needs. Pure, so the
/// snapshot-on-save path derivation is testable without a window.
/// The file name defaults to `stanbeyond-project.json` when the
/// path has none (a bare directory path).
fn version_store_paths(project_path: &Path) -> (PathBuf, String) {
    let dir = project_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    let file = project_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "stanbeyond-project.json".to_string());
    (dir, file)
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
    /// Paused mid-Play: the world is kept, stepping is frozen,
    /// resume continues from the same tick.
    paused: bool,
    /// Scene as it stood when Play started. Play syncs simulated
    /// positions into `editor.scene` every tick, so Stop restores
    /// this snapshot — otherwise the next Play would rebuild from
    /// the moved positions.
    pre_play_scene: Option<Scene>,
    play_ticks: u64,
    play_world: Option<PhysicsWorld>,
    play_session: Option<Box<dyn crate::PlaySessionAdapter>>,
    /// Leftover elapsed fraction for the scripted-Play path
    /// (the physics world keeps its own accumulator inside
    /// `PhysicsWorld::step`; see `ticks_for_elapsed`).
    play_time_accumulator: f32,
    play_has_script: bool,
    play_script_draw_commands: Vec<scripting::ScriptDrawCommand>,
    #[cfg(not(target_family = "wasm"))]
    play_scene_render_worker: Option<PlaySceneRenderWorker>,
    #[cfg(not(target_family = "wasm"))]
    play_scene_preview: PlayScenePreview,
    /// Stopped-state rendered viewport (same worker/bridge as
    /// Play, its own generation + signature so it only
    /// re-renders when the scene or the orbit changes).
    #[cfg(not(target_family = "wasm"))]
    stopped_preview: PlayScenePreview,
    #[cfg(not(target_family = "wasm"))]
    stopped_generation: u64,
    #[cfg(not(target_family = "wasm"))]
    stopped_scene_sig: Option<String>,
    #[cfg(not(target_family = "wasm"))]
    play_scene_generation: u64,
    play_factory: Option<crate::PlaySessionFactory>,
    play_loop_running: bool,
    /// Unified bindings menu (GPUI rendering of
    /// `BindingsMenuState`); built at startup from the default
    /// bindings and rebuilt from the project on Load.
    bindings_menu: Option<BindingsMenuState>,
    /// Whether the bindings panel is shown in the right column.
    bindings_open: bool,
    /// Phase 2c panel picker: index into
    /// [`PANEL_PICKER_ENTRIES`] — the 14 Phase 2b panels + the
    /// mod browser + the VR panel. The picker shows one panel at
    /// a time below the chat / scripts panels (see
    /// `render_panel_picker` / `render_selected_panel`).
    selected_panel: usize,
    /// Last layout the shell applied from the layouts panel
    /// (change detection for `poll_layouts_panel` — the shell's
    /// dock is fixed, so applying a layout only records it).
    applied_layout: Option<String>,
    /// Mod-browser panel (community catalogs + install), built in
    /// `new` from the project `mods/` folder.
    mod_browser_panel: Option<ModBrowserPanel>,
    /// Mod-browser search text (filters the listing rows).
    mod_browser_search: String,
    mod_browser_search_focus: FocusHandle,
    /// Native mod awaiting its second, explicit enable click in
    /// the mod browser (trust flow — same as the Mods panel's
    /// `pending_native_confirm`).
    mod_browser_pending_native_confirm: Option<String>,
    /// DLSS runtime download awaiting its second, explicit
    /// confirm click in the frame-generation settings
    /// (trust flow — same shape as
    /// `mod_browser_pending_native_confirm`): the first click
    /// shows the prompt (official NVIDIA source, file size,
    /// purpose), the second starts the download. Never
    /// downloads silently.
    dlss_download_pending: bool,
    /// A DLSS runtime download is running on the background
    /// executor (started only after the confirming second
    /// click). While true the inspector row shows
    /// "Downloading…" and clicks are ignored.
    dlss_download_running: bool,
    /// Shell-owned version store for the open project — the
    /// snapshot-on-save handle (the versioning panel holds its
    /// own handle for list / rollback). `None` until the first
    /// save or load attaches it; see `version_store_for_project`.
    version_store: Option<versioning::VersionStore>,
    /// Shell-owned renderer for the VR stereo submitter, created
    /// lazily on the first Headset-mode session start and kept so
    /// the renderer outlives the session. Native only — wasm has
    /// no Vulkan HAL, so no submitter is installed there.
    #[cfg(not(target_family = "wasm"))]
    vr_renderer: Option<Arc<renderer::Renderer>>,
    /// Scene the VR submitter draws: synced from the editor scene
    /// on every VR poll tick, with the head pose applied, so the
    /// editor scene itself is never moved by VR.
    vr_scene: Arc<Mutex<Scene>>,
    /// Last VR start error already reported on the status line.
    /// A failed start retries on every tick (the runtime might
    /// appear), but the status line is only overwritten when the
    /// message changes — otherwise the VR error would clobber
    /// every other status message once a second. The panel's own
    /// status line records every failure regardless.
    vr_last_start_error: Option<String>,
    /// Live detection: mod watcher + asset m-times + poll state.
    /// Polled on a 1 s timer by `start_live_poll_loop`.
    mod_watcher: ModWatcher,
    asset_mtimes: HashMap<PathBuf, (SystemTime, u64)>,
    /// Live reimport store (`live-reimport` crate): the last-good
    /// reimported asset per path. `poll_live_changes` reimports
    /// every changed asset the crate can handle (png/glb/gltf/
    /// obj) through this store; a failed reimport keeps the old
    /// asset and is reported in the poll note instead of breaking
    /// the frame. Extensions the crate cannot handle stay
    /// detection-only (see `poll_live_changes`).
    live_asset_store: live_reimport::AssetStore,
    live_poll_count: u64,
    live_poll_note: String,
    live_poll_running: bool,
    #[cfg(all(feature = "native-audio-preview", not(target_family = "wasm")))]
    sfx_output: Option<sfx::kira_output::KiraAudioOutput>,
    #[cfg(not(target_family = "wasm"))]
    video_path_input: String,
    #[cfg(not(target_family = "wasm"))]
    video_seek_input: String,
    #[cfg(not(target_family = "wasm"))]
    video_path_focus: FocusHandle,
    #[cfg(not(target_family = "wasm"))]
    video_seek_focus: FocusHandle,
    #[cfg(not(target_family = "wasm"))]
    video_preview: Option<crate::VideoPreviewController<video::FfmpegCliDecoder>>,
    #[cfg(not(target_family = "wasm"))]
    video_image: Option<Arc<RenderImage>>,
    #[cfg(not(target_family = "wasm"))]
    video_frame_timestamp: Option<f32>,
    #[cfg(not(target_family = "wasm"))]
    video_loop_running: bool,
    status: String,
    project_path: PathBuf,
    obj_counter: u64,
}

impl EditorView {
    fn new(
        cx: &mut Context<Self>,
        mut state: EditorState,
        opts: ShellOptions,
        play_factory: Option<crate::PlaySessionFactory>,
    ) -> Self {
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
        // Save slots / settings live in the project's saves/
        // folder (the save panel's manager points at it).
        state.save_panel.set_saves_dir(project_dir.join("saves"));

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
        let obj_counter = obj_counter_for(&state.scene);
        let bindings_menu = Some(BindingsMenuState::from_project_desktop(&Project::new(
            &state.scene.name,
        )));
        let asset_mtimes = scan_asset_mtimes(&project_dir.join("assets"));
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
        // The VR submitter draws this shared scene (synced from
        // the editor scene on every VR poll tick — see
        // `sync_vr_session`); the editor scene itself is never
        // moved by VR.
        let vr_scene = Arc::new(Mutex::new(state.scene.clone()));
        let mut view = Self {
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
            paused: false,
            pre_play_scene: None,
            play_ticks: 0,
            play_world: None,
            play_session: None,
            play_time_accumulator: 0.0,
            play_has_script: false,
            play_script_draw_commands: Vec::new(),
            #[cfg(not(target_family = "wasm"))]
            play_scene_render_worker: None,
            #[cfg(not(target_family = "wasm"))]
            play_scene_preview: PlayScenePreview::default(),
            #[cfg(not(target_family = "wasm"))]
            stopped_preview: PlayScenePreview::default(),
            #[cfg(not(target_family = "wasm"))]
            stopped_generation: 0,
            #[cfg(not(target_family = "wasm"))]
            stopped_scene_sig: None,
            #[cfg(not(target_family = "wasm"))]
            play_scene_generation: 0,
            play_factory,
            play_loop_running: false,
            bindings_menu,
            bindings_open: false,
            selected_panel: 0,
            applied_layout: None,
            mod_browser_panel: Some(ModBrowserPanel::new(
                project_dir.join("mods"),
                project_dir.join("mods").join("community"),
            )),
            mod_browser_search: String::new(),
            mod_browser_search_focus: cx.focus_handle(),
            mod_browser_pending_native_confirm: None,
            dlss_download_pending: false,
            dlss_download_running: false,
            version_store: None,
            #[cfg(not(target_family = "wasm"))]
            vr_renderer: None,
            vr_scene,
            vr_last_start_error: None,
            mod_watcher: ModWatcher::new(),
            asset_mtimes,
            live_asset_store: live_reimport::AssetStore::new(),
            live_poll_count: 0,
            live_poll_note: String::new(),
            live_poll_running: false,
            #[cfg(all(feature = "native-audio-preview", not(target_family = "wasm")))]
            sfx_output: None,
            #[cfg(not(target_family = "wasm"))]
            video_path_input: String::new(),
            #[cfg(not(target_family = "wasm"))]
            video_seek_input: "0.0".to_string(),
            #[cfg(not(target_family = "wasm"))]
            video_path_focus: cx.focus_handle(),
            #[cfg(not(target_family = "wasm"))]
            video_seek_focus: cx.focus_handle(),
            #[cfg(not(target_family = "wasm"))]
            video_preview: None,
            #[cfg(not(target_family = "wasm"))]
            video_image: None,
            #[cfg(not(target_family = "wasm"))]
            video_frame_timestamp: None,
            #[cfg(not(target_family = "wasm"))]
            video_loop_running: false,
            status,
            project_path: opts.project_path,
            obj_counter,
        };
        // Live detection starts with the editor: mods, scripts and
        // assets dropped in after startup are picked up by the
        // 1 s poll loop, no restart.
        view.start_live_poll_loop(cx);
        view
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
        self.play_has_script = false;
        self.play_script_draw_commands.clear();
        // Snapshot the scene BEFORE Play mutates it: Play syncs
        // simulated positions back into the editor scene every
        // tick, and Stop restores this snapshot so the next Play
        // rebuilds from the placed positions, not the moved ones.
        self.pre_play_scene = Some(self.editor.scene.clone());
        self.play_ticks = 0;
        self.paused = false;
        self.play_time_accumulator = 0.0;
        if let Some(factory) = self.play_factory.as_mut() {
            let source = self.editor.scripts_panel.play_source();
            let play_has_script = source.is_some();
            let language_label = source.as_ref().map(|selected| match selected.language {
                scripting::ScriptLanguage::Lua => "Lua",
                scripting::ScriptLanguage::Basic => "STANBEYOND Basic",
                scripting::ScriptLanguage::Wasm => "Wasm",
            });
            match factory(self.editor.scene.clone(), source) {
                Ok(mut session) => {
                    let bodies = session.body_count();
                    self.play_script_draw_commands = if play_has_script {
                        bounded_script_draw_commands(session.take_script_draw_commands())
                    } else {
                        Vec::new()
                    };
                    self.play_has_script = play_has_script;
                    self.editor.scene = session.scene().clone();
                    self.play_session = Some(session);
                    self.play_world = None;
                    self.playing = true;
                    #[cfg(not(target_family = "wasm"))]
                    self.begin_play_scene_viewport();
                    self.status = match language_label {
                        Some(language) => format!(
                            "Play ({language}): {bodies} bodies, fixed 1/60s tick, 4 substeps"
                        ),
                        None => format!(
                            "Play (physics only): {bodies} bodies, fixed 1/60s tick, 4 substeps"
                        ),
                    };
                    self.start_play_loop(cx);
                }
                Err(error) => {
                    self.status = format!("Play failed: {error}");
                }
            }
            return;
        }

        let world = PhysicsWorld::from_scene_auto(&mut self.editor.scene);
        let bodies = world.body_count();
        self.play_world = Some(world);
        self.playing = true;
        #[cfg(not(target_family = "wasm"))]
        self.begin_play_scene_viewport();
        self.status = format!("Play: {bodies} bodies, fixed 1/60s tick, 4 substeps");
        self.start_play_loop(cx);
    }

    fn start_play_loop(&mut self, cx: &mut Context<Self>) {
        if self.play_loop_running {
            return;
        }
        self.play_loop_running = true;
        cx.spawn(async move |this, cx| {
            #[cfg(not(target_family = "wasm"))]
            let mut last_tick = Instant::now();
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
                // Drive Play from ELAPSED time, not from timer
                // fires: a late timer must step the time that
                // actually passed (capped per fire so a stall
                // cannot spiral). The physics world's own
                // accumulator keeps the leftover fraction for the
                // native path; the scripted path keeps it in
                // `play_time_accumulator` (see `play_tick_elapsed`).
                #[cfg(not(target_family = "wasm"))]
                let elapsed = {
                    let e = last_tick.elapsed().as_secs_f32();
                    last_tick = Instant::now();
                    e
                };
                #[cfg(target_family = "wasm")]
                let elapsed = 1.0 / 60.0;
                let keep = this.update(cx, |view, cx| {
                    if !view.playing {
                        view.play_loop_running = false;
                        return false;
                    }
                    view.play_tick_elapsed(elapsed.min(0.25));
                    cx.notify();
                    true
                });
                match keep {
                    Ok(true) => continue,
                    _ => break,
                }
            }
        })
        .detach();
    }

    /// One Play step for `elapsed_secs` of real time. While
    /// paused this is a no-op — the world is kept, stepping is
    /// frozen, and resume continues from the same tick.
    fn play_tick_elapsed(&mut self, elapsed_secs: f32) {
        if self.paused {
            return;
        }
        let scripted_play = self.play_has_script;
        let mut stepped = false;
        if let Some(session) = self.play_session.as_mut() {
            // The session trait only steps whole ticks, so the
            // shell keeps the leftover fraction itself: ticks
            // due = elapsed time, not timer fires.
            let (ticks, leftover) =
                ticks_for_elapsed(self.play_time_accumulator, elapsed_secs);
            self.play_time_accumulator = leftover;
            if ticks > 0 {
                session.step_ticks(ticks);
                // Mirror the session's live play counters into the
                // chat session's MCP state, so the AI playtester's
                // `McpDriver` snapshots see the same deaths /
                // damage / kills / falls the Play loop recorded.
                // No chat session (it failed to start) is a
                // silent no-op — Play never depends on chat.
                let stats = session.play_stats();
                if let Some(chat) = self.chat.as_mut() {
                    chat.sync_play_stats(stats);
                }
                self.editor.scene = session.scene().clone();
                if scripted_play {
                    self.play_script_draw_commands =
                        bounded_script_draw_commands(session.take_script_draw_commands());
                }
                if let Some(error) = session.script_error().map(str::to_owned) {
                    self.status =
                        format!("Play script disabled after error; physics continues: {error}");
                }
                self.play_ticks += ticks;
                stepped = true;
            }
        } else if let Some(world) = self.play_world.as_mut() {
            // Elapsed-time drive through the physics
            // accumulator: `step` returns the fixed ticks
            // actually run and keeps the leftover fraction.
            let ticks = world.step(elapsed_secs);
            world.sync_to_scene(&mut self.editor.scene);
            self.play_ticks += ticks;
            stepped = ticks > 0;
        }
        #[cfg(target_family = "wasm")]
        let _ = stepped;
        #[cfg(not(target_family = "wasm"))]
        if stepped {
            if self.play_ticks % PLAY_SCENE_RENDER_INTERVAL_TICKS == 0 {
                self.request_play_scene_frame();
            }
            self.poll_play_scene_frame();
        }
        // Timeline advance at Play frame rate (the panel's own
        // play button drives this; `tick` is a no-op while the
        // timeline is paused — see `Player::advance`). The 1 s
        // live poll covers the stopped-editor case (see
        // `poll_live_changes`). VR polls here too, so a running
        // session gets frames at 16 ms while playing instead of
        // only on the 1 s poll.
        let events = self.editor.timeline_panel.tick(elapsed_secs);
        self.apply_timeline_events(events);
        self.sync_vr_session();
    }

    /// Pause / resume Play. Pausing freezes stepping and keeps
    /// the world (positions, ticks, script state); resuming
    /// continues from the same tick. No-op while stopped.
    fn toggle_pause(&mut self) {
        if !self.playing {
            self.status = "Play is not running — nothing to pause".to_string();
            return;
        }
        self.paused = !self.paused;
        self.status = if self.paused {
            format!("Play paused at {} ticks — world kept, resume to continue", self.play_ticks)
        } else {
            format!("Play resumed at {} ticks", self.play_ticks)
        };
    }

    fn stop_play(&mut self) {
        self.playing = false;
        self.paused = false;
        self.play_world = None;
        self.play_session = None;
        self.play_has_script = false;
        self.play_script_draw_commands.clear();
        // Restore the pre-Play scene: Play syncs simulated
        // positions into the editor scene every tick, so without
        // this the next Play would rebuild from the moved
        // positions (and the editor would keep the drift).
        // Load clears `pre_play_scene` first, so a load-then-stop
        // never restores a stale scene over the loaded one.
        if let Some(scene) = self.pre_play_scene.take() {
            self.editor.scene = scene;
        }
        #[cfg(not(target_family = "wasm"))]
        {
            self.play_scene_generation = self.play_scene_generation.wrapping_add(1);
            if let Some(worker) = &self.play_scene_render_worker {
                worker.begin_generation(self.play_scene_generation);
            }
            self.play_scene_preview.stop();
        }
        self.status = format!(
            "Stopped after {} physics ticks — scene restored to pre-Play positions",
            self.play_ticks
        );
    }

    #[cfg(not(target_family = "wasm"))]
    fn begin_play_scene_viewport(&mut self) {
        self.play_scene_generation = self.play_scene_generation.wrapping_add(1);
        self.play_scene_preview.begin_play();
        if self.play_scene_render_worker.is_none() {
            match PlaySceneRenderWorker::new() {
                Ok(worker) => self.play_scene_render_worker = Some(worker),
                Err(error) => {
                    self.play_scene_preview.set_error(error);
                    return;
                }
            }
        }
        if let Some(worker) = &self.play_scene_render_worker {
            worker.begin_generation(self.play_scene_generation);
            let camera = self.current_play_scene_camera();
            worker.request_scene(
                self.play_scene_generation,
                self.editor.scene.clone(),
                camera,
            );
        }
    }

    #[cfg(not(target_family = "wasm"))]
    fn request_play_scene_frame(&mut self) {
        let camera = self.current_play_scene_camera();
        if let Some(worker) = &self.play_scene_render_worker {
            worker.request_scene(
                self.play_scene_generation,
                self.editor.scene.clone(),
                camera,
            );
        }
    }

    #[cfg(not(target_family = "wasm"))]
    fn current_play_scene_camera(&self) -> renderer::RenderCamera {
        let orbit = &self.editor.tabs.viewport_3d;
        editor_orbit_camera(orbit.yaw_deg, orbit.pitch_deg, orbit.distance)
    }

    #[cfg(not(target_family = "wasm"))]
    fn poll_play_scene_frame(&mut self) {
        let output = self
            .play_scene_render_worker
            .as_ref()
            .and_then(|worker| worker.take_output(self.play_scene_generation));
        let Some(output) = output else {
            return;
        };
        match output {
            Ok(pixels) => match scene_rgba_to_gpui_image(pixels) {
                Ok(image) => self.play_scene_preview.set_frame(image),
                Err(error) => self.play_scene_preview.set_error(error),
            },
            Err(error) => self.play_scene_preview.set_error(error),
        }
    }

    /// Stopped-state rendered viewport, on the same worker/bridge
    /// as the Play preview: render the scene from the scene (3D
    /// orbit) camera. Called from `render_viewport` while
    /// stopped — render is the only place the shell learns the
    /// scene/orbit changed while idle, and the signature guard
    /// makes the request idempotent, so no worker spam. The
    /// worker is shared with Play (one renderer thread); Play
    /// and stopped never render at the same time, and each has
    /// its own generation, so a Play start invalidates any
    /// pending stopped request and vice versa. A frame (or an
    /// error, e.g. no GPU in this VM) is sticky until the scene
    /// or orbit changes again.
    #[cfg(not(target_family = "wasm"))]
    fn ensure_stopped_scene_frame(&mut self) {
        // Pick up a finished frame first (previous generation).
        if let Some(worker) = &self.play_scene_render_worker {
            if let Some(output) = worker.take_output(self.stopped_generation) {
                match output {
                    Ok(pixels) => match scene_rgba_to_gpui_image(pixels) {
                        Ok(image) => self.stopped_preview.set_frame(image),
                        Err(error) => self.stopped_preview.set_error(error),
                    },
                    Err(error) => self.stopped_preview.set_error(error),
                }
            }
        }
        let orbit = &self.editor.tabs.viewport_3d;
        let sig = stopped_scene_signature(
            &self.editor.scene,
            orbit.yaw_deg,
            orbit.pitch_deg,
            orbit.distance,
        );
        let changed = self.stopped_scene_sig.as_deref() != Some(sig.as_str());
        // `PlayScenePreview::frame` takes a `playing` flag; the
        // stopped preview reuses the same struct, so `true` here
        // just means "a frame is present, show it".
        let settled = self.stopped_preview.frame(true).is_some()
            || self.stopped_preview.error(true).is_some();
        if !changed && settled {
            return;
        }
        if self.play_scene_render_worker.is_none() {
            match PlaySceneRenderWorker::new() {
                Ok(worker) => self.play_scene_render_worker = Some(worker),
                Err(error) => {
                    self.stopped_preview.set_error(error);
                    self.stopped_scene_sig = Some(sig);
                    return;
                }
            }
        }
        self.stopped_generation = self.stopped_generation.wrapping_add(1);
        self.stopped_scene_sig = Some(sig);
        if let Some(worker) = &self.play_scene_render_worker {
            worker.begin_generation(self.stopped_generation);
            let camera = self.current_play_scene_camera();
            worker.request_scene(
                self.stopped_generation,
                self.editor.scene.clone(),
                camera,
            );
        }
    }

    // ---- Live detection (mods / scripts / assets) ----------------

    /// One live-poll tick: rescan mods, hot-reload changed
    /// scripts, and detect changed asset files. Returns what
    /// changed; the status line reports it. The script panel's
    /// hot-reload only re-runs scripts whose bytes changed since
    /// they last ran, and the loader's refresh baseline is the
    /// startup scan — so a quiet tick re-runs nothing.
    fn poll_live_changes(&mut self) -> LivePollReport {
        let mods = self.mod_watcher.poll(&mut self.editor.mods_panel);
        let mut panel = std::mem::take(&mut self.editor.scripts_panel);
        let runs = panel.hot_reload(&mut self.editor).unwrap_or_default();
        let scripts_rerun = runs.len();
        self.editor.scripts_panel = panel;
        // Assets: detected by m-time + length under the project's
        // `assets/` folder, then actually reimported through the
        // `live-reimport` crate (`live_asset_store`): every changed
        // png/glb/gltf/obj is validated + re-parsed, and the store
        // keeps the last-good version when a reimport fails, so a
        // broken edit never breaks the running frame. The renderer
        // keeps loading textures/models by path + content hash, so
        // the new bytes are what the next load reads; the store is
        // the validation + last-good record, not a second loader.
        // Extensions the crate cannot handle stay detection-only
        // and are reported as such in the poll note.
        let assets_dir = self
            .project_path
            .parent()
            .map(|p| p.join("assets"))
            .unwrap_or_else(|| PathBuf::from("assets"));
        let fresh = scan_asset_mtimes(&assets_dir);
        let mut assets_changed: Vec<PathBuf> = fresh
            .iter()
            .filter(|(path, stamp)| self.asset_mtimes.get(*path) != Some(stamp))
            .map(|(path, _)| path.clone())
            .collect();
        assets_changed.sort();
        let mut assets_reimported = 0usize;
        let mut assets_failed: Vec<String> = Vec::new();
        let mut assets_detection_only: Vec<String> = Vec::new();
        for path in &assets_changed {
            let Some(kind) = live_reimport::AssetKind::from_path(path) else {
                assets_detection_only.push(path.display().to_string());
                continue;
            };
            // New to the watch map = Created, already watched =
            // Modified (checked before the map update below).
            let event = if self.asset_mtimes.contains_key(path) {
                live_reimport::ChangeEvent::Modified
            } else {
                live_reimport::ChangeEvent::Created
            };
            let change = live_reimport::AssetChange {
                path: path.clone(),
                kind,
                event,
            };
            match self.live_asset_store.apply(&change) {
                Ok(_) => assets_reimported += 1,
                Err(error) => assets_failed.push(format!("{}: {error}", path.display())),
            }
        }
        // A file that vanished stops being watched (and leaves
        // the reimport store, so a deleted asset is not served
        // stale).
        let vanished: Vec<PathBuf> = self
            .asset_mtimes
            .keys()
            .filter(|path| !fresh.contains_key(*path))
            .cloned()
            .collect();
        for path in vanished {
            if let Some(kind) = live_reimport::AssetKind::from_path(&path) {
                let _ = self.live_asset_store.apply(&live_reimport::AssetChange {
                    path,
                    kind,
                    event: live_reimport::ChangeEvent::Deleted,
                });
            }
        }
        self.asset_mtimes.retain(|path, _| fresh.contains_key(path));
        for (path, stamp) in fresh {
            self.asset_mtimes.insert(path, stamp);
        }
        // Phase 2c panel ticks on the same 1 s hook — this is the
        // shell's only always-running tick (the 16 ms Play loop
        // covers the frame-rate path while playing, see
        // `play_tick_elapsed`): VR session lifecycle + frame poll,
        // timeline advance while the game is not playing, and the
        // mod-browser rescan (local catalogs only — refresh never
        // fetches the network).
        self.sync_vr_session();
        if !self.playing {
            let events = self.editor.timeline_panel.tick(1.0);
            self.apply_timeline_events(events);
        }
        if let Some(browser) = self.mod_browser_panel.as_mut() {
            browser.refresh();
        }
        self.live_poll_count += 1;
        let report = LivePollReport {
            mods,
            scripts_rerun,
            assets_changed,
            assets_reimported,
            assets_reimport_failed: assets_failed.len(),
            assets_detection_only: assets_detection_only.len(),
        };
        self.live_poll_note = if report.scripts_rerun == 0 && report.assets_changed.is_empty() {
            format!("Live poll #{}: {} mod(s), nothing changed", self.live_poll_count, mods)
        } else {
            let mut note = format!(
                "Live poll #{}: {} mod(s), {} script(s) re-run, {} asset(s) changed ({} reimported",
                self.live_poll_count,
                mods,
                report.scripts_rerun,
                report.assets_changed.len(),
                report.assets_reimported,
            );
            if report.assets_reimport_failed > 0 {
                note.push_str(&format!(", {} failed: {}", report.assets_reimport_failed, assets_failed.join("; ")));
            }
            if report.assets_detection_only > 0 {
                note.push_str(&format!(
                    ", {} detection-only: {}",
                    report.assets_detection_only,
                    assets_detection_only.join(", ")
                ));
            }
            note.push(')');
            note
        };
        report
    }

    fn start_live_poll_loop(&mut self, cx: &mut Context<Self>) {
        if self.live_poll_running {
            return;
        }
        self.live_poll_running = true;
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_secs(1))
                .await;
            let keep = this.update(cx, |view, cx| {
                let report = view.poll_live_changes();
                if report.scripts_rerun > 0 || !report.assets_changed.is_empty() {
                    view.status = view.live_poll_note.clone();
                    cx.notify();
                }
                true
            });
            match keep {
                Ok(true) => continue,
                _ => break,
            }
        })
        .detach();
    }

    // ---- Bindings menu (GPUI rendering of BindingsMenuState) ----

    fn bindings_menu(&mut self) -> &mut BindingsMenuState {
        if self.bindings_menu.is_none() {
            self.bindings_menu = Some(BindingsMenuState::from_project_desktop(
                &Project::new(&self.editor.scene.name),
            ));
        }
        self.bindings_menu.as_mut().expect("menu built above")
    }

    fn bindings_start_remap(&mut self, action: String) {
        if self.bindings_menu().start_remap(&action) {
            self.status = format!("Remap '{action}': click an input chip below, or Cancel");
        } else {
            self.status = format!("No action '{action}' to remap");
        }
    }

    fn bindings_capture(&mut self, code: InputCode) {
        match self.bindings_menu().capture_input(code) {
            Some(action) => {
                self.status = format!("'{action}' remapped — Save the project to keep it");
            }
            None => self.status = "No remap in progress".to_string(),
        }
    }

    fn bindings_cancel_remap(&mut self) {
        self.bindings_menu().cancel_remap();
        self.status = "Remap cancelled".to_string();
    }

    fn bindings_cycle(&mut self, action: String) {
        if self.bindings_menu().cycle_binding(&action) {
            self.status = format!("'{action}' binding cycled — Save the project to keep it");
        } else {
            self.status = format!("No action '{action}' to cycle");
        }
    }

    fn bindings_remove(&mut self, action: String, code: InputCode) {
        if self.bindings_menu().remove_binding(&action, &code) {
            self.status = format!("Removed a binding for '{action}'");
        } else {
            self.status = format!("Cannot remove that binding for '{action}' (an action keeps at least one)");
        }
    }

    fn bindings_reset(&mut self) {
        self.bindings_menu().reset_active_to_defaults();
        self.status = "Bindings reset to defaults — Save the project to keep them".to_string();
    }

    #[cfg(all(feature = "native-audio-preview", not(target_family = "wasm")))]
    fn preview_sfx(&mut self, preset: &'static str) {
        let params = match preset {
            "jump" => sfx::jump(),
            "coin" => sfx::coin(),
            "explosion" => sfx::explosion(),
            "hit" => sfx::hit(),
            _ => {
                self.status = format!("Unknown built-in SFX preset: {preset}");
                return;
            }
        };

        if self.sfx_output.is_none() {
            match sfx::kira_output::KiraAudioOutput::new() {
                Ok(output) => self.sfx_output = Some(output),
                Err(error) => {
                    self.status = format!("SFX preview could not open native audio: {error}");
                    return;
                }
            }
        }

        let result = self
            .sfx_output
            .as_mut()
            .expect("native output was initialized above")
            .play_sfx(&params, 48_000);
        self.status = match result {
            Ok(_handle) => format!("SFX preview playing: {preset}"),
            Err(error) => format!("SFX preview failed ({preset}): {error}"),
        };
    }

    #[cfg(not(target_family = "wasm"))]
    fn open_video_preview(&mut self) {
        let entered_path = self.video_path_input.trim();
        if entered_path.is_empty() {
            self.status = "Enter a video file path first".to_string();
            return;
        }
        let path = resolve_video_path(entered_path, &self.project_path);
        let asset = match VideoAsset::new("gpui-preview", path.to_string_lossy().into_owned()) {
            Ok(asset) => asset,
            Err(error) => {
                self.status = format!("Video preview could not open: {error}");
                return;
            }
        };
        let mut preview = crate::VideoPreviewController::native(asset);
        match preview.open() {
            Ok(()) => {
                let duration = preview.player().duration_secs;
                self.video_preview = Some(preview);
                self.video_frame_timestamp = None;
                self.refresh_video_image();
                self.video_seek_input = "0.0".to_string();
                self.status = format!(
                    "Video preview opened: {} ({duration:.2}s). FFmpeg decoding is synchronous.",
                    path.display()
                );
            }
            Err(error) => {
                self.status = format!(
                    "Video preview open failed: {error} (the previous preview, if any, is unchanged)"
                );
            }
        }
    }

    #[cfg(not(target_family = "wasm"))]
    fn toggle_video_playback(&mut self, cx: &mut Context<Self>) {
        let result = match self.video_preview.as_mut() {
            Some(preview) => preview.toggle_play(),
            None => {
                self.status = "Open a video before using its transport controls".to_string();
                return;
            }
        };
        match result {
            Ok(()) => {
                let is_playing = self
                    .video_preview
                    .as_ref()
                    .is_some_and(|preview| preview.player().state == video::PlaybackState::Playing);
                self.status = if is_playing {
                    "Video preview playing (synchronous decode may briefly block the editor)".into()
                } else {
                    "Video preview paused".into()
                };
                if is_playing {
                    self.start_video_playback_loop(cx);
                }
            }
            Err(error) => self.status = format!("Video playback failed: {error}"),
        }
    }

    #[cfg(not(target_family = "wasm"))]
    fn stop_video_preview(&mut self) {
        match self.video_preview.as_mut() {
            Some(preview) => match preview.stop() {
                Ok(()) => {
                    self.refresh_video_image();
                    self.video_seek_input = "0.0".to_string();
                    self.status = "Video preview stopped and rewound".to_string();
                }
                Err(error) => self.status = format!("Video stop failed: {error}"),
            },
            None => self.status = "Open a video before using its transport controls".to_string(),
        }
    }

    #[cfg(not(target_family = "wasm"))]
    fn seek_video_by(&mut self, delta_secs: f32) {
        let Some(position) = self
            .video_preview
            .as_ref()
            .map(|preview| preview.player().position_secs)
        else {
            self.status = "Open a video before seeking".to_string();
            return;
        };
        self.seek_video_to(position + delta_secs);
    }

    #[cfg(not(target_family = "wasm"))]
    fn seek_video_from_input(&mut self) {
        let target = match self.video_seek_input.trim().parse::<f32>() {
            Ok(target) if target.is_finite() => target,
            _ => {
                self.status = "Seek time must be a finite number of seconds".to_string();
                return;
            }
        };
        self.seek_video_to(target);
    }

    #[cfg(not(target_family = "wasm"))]
    fn seek_video_to(&mut self, target_secs: f32) {
        let result = self.video_preview.as_mut().map(|preview| {
            preview
                .seek(target_secs)
                .map(|()| preview.player().position_secs)
        });
        match result {
            Some(Ok(position)) => {
                self.refresh_video_image();
                self.video_seek_input = format!("{position:.3}");
                self.status = format!("Video preview seeked to {position:.3}s");
            }
            Some(Err(error)) => self.status = format!("Video seek failed: {error}"),
            None => self.status = "Open a video before seeking".to_string(),
        }
    }

    #[cfg(not(target_family = "wasm"))]
    fn refresh_video_image(&mut self) {
        let frame = self
            .video_preview
            .as_ref()
            .and_then(|preview| preview.latest_frame());
        let Some(frame) = frame else {
            self.video_frame_timestamp = None;
            self.video_image = None;
            return;
        };
        if self.video_frame_timestamp == Some(frame.timestamp_secs) {
            return;
        }
        self.video_frame_timestamp = Some(frame.timestamp_secs);
        self.video_image = frame_to_gpui_image(frame);
    }

    #[cfg(not(target_family = "wasm"))]
    fn advance_video_preview(&mut self, elapsed_secs: f32) -> bool {
        let result = match self.video_preview.as_mut() {
            Some(preview) => preview.advance(elapsed_secs.clamp(0.0, 0.25)),
            None => return false,
        };
        match result {
            Ok(()) => {
                self.refresh_video_image();
                self.video_preview
                    .as_ref()
                    .is_some_and(|preview| preview.player().state == video::PlaybackState::Playing)
            }
            Err(error) => {
                if let Some(preview) = self.video_preview.as_mut() {
                    preview.pause();
                }
                self.status = format!("Video decode paused after an error: {error}");
                false
            }
        }
    }

    #[cfg(not(target_family = "wasm"))]
    fn start_video_playback_loop(&mut self, cx: &mut Context<Self>) {
        if self.video_loop_running {
            return;
        }
        self.video_loop_running = true;
        cx.spawn(async move |this, cx| {
            let mut last_tick = Instant::now();
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(33))
                    .await;
                let elapsed = last_tick.elapsed().as_secs_f32();
                last_tick = Instant::now();
                let keep_playing = this.update(cx, |view, cx| {
                    let still_playing = view.video_preview.as_ref().is_some_and(|preview| {
                        preview.player().state == video::PlaybackState::Playing
                    });
                    if !still_playing {
                        view.video_loop_running = false;
                        return false;
                    }
                    let keep = view.advance_video_preview(elapsed);
                    if !keep {
                        view.video_loop_running = false;
                    }
                    cx.notify();
                    keep
                });
                match keep_playing {
                    Ok(true) => continue,
                    _ => break,
                }
            }
        })
        .detach();
    }

    // ---- Object list -------------------------------------------------

    fn add_object(&mut self, kind: &str) {
        let (id, n) = next_obj_id(&self.editor.scene, self.obj_counter);
        self.obj_counter = n;
        let obj = match kind {
            "sprite_2d" => {
                GameObject::sprite_2d(&id, &format!("Sprite {n}"), "sprites/placeholder.png")
            }
            "box_3d" => {
                let mut o = GameObject::model_3d(&id, &format!("Box {n}"), "");
                o.kind = ObjectKind::Box3d;
                o.asset = None;
                o
            }
            "light" => GameObject::light_object(&id, &format!("Light {n}"), Light::point(1.0, 5.0)),
            "camera" => GameObject::camera_object(&id, &format!("Camera {n}")),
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
        let next = next_value(crate::catalog::MATERIAL_KIND_OPTIONS, material_value(&obj));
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
            Ok(()) => {
                self.status = if next == "dlss"
                    && renderer::dlss_download::dlss_runtime_download_url().is_some()
                    && !renderer::dlss_download::dlss_runtime_file_present()
                {
                    "Frame gen -> dlss — DLSS runtime not downloaded yet; use the \"DLSS runtime\" row below to download it from NVIDIA's official DLSS release.".to_string()
                } else {
                    format!("Frame gen -> {next}")
                };
            }
            Err(e) => self.status = format!("{e}"),
        }
    }

    /// Inspector label for the "DLSS runtime" row: cheap
    /// presence only (no checksum — the inspector renders
    /// often, so it must not hash 7 MB per render). A corrupt
    /// file still reads "Downloaded ✓" here; the click path
    /// runs the verified status check and offers a fresh
    /// download when verification fails.
    fn dlss_runtime_row_label(&self) -> String {
        if self.dlss_download_running {
            return "Downloading…".to_string();
        }
        if renderer::dlss_download::dlss_runtime_download_url().is_none() {
            return "Not available on this platform".to_string();
        }
        if renderer::dlss_download::dlss_runtime_file_present() {
            return "Downloaded ✓".to_string();
        }
        match renderer::dlss_download::dlss_runtime_expected_bytes() {
            Some(bytes) => format!(
                "Not downloaded — click to download ({:.1} MB)",
                bytes as f64 / 1_000_000.0
            ),
            None => "Not downloaded — click to download".to_string(),
        }
    }

    /// "DLSS runtime" row action, with the pending-confirm
    /// trust flow (same shape as the mod browser's native
    /// confirm): first click shows the prompt — official
    /// NVIDIA source, file size, purpose — second click
    /// starts the download on the background executor.
    /// Offline, a declined download, or a bad checksum leaves
    /// a clear message and DLSS off — never a crash, never a
    /// silent pretend.
    fn request_dlss_runtime_download(&mut self, cx: &mut Context<Self>) {
        if self.dlss_download_running {
            self.status = "DLSS runtime download already running…".to_string();
            return;
        }
        // Already usable, or no runtime exists for this
        // platform: no prompt, no download.
        match renderer::dlss_download::dlss_runtime_status() {
            renderer::dlss_download::DlssRuntimeStatus::Ready(_) => {
                self.status = "DLSS runtime is already available.".to_string();
                return;
            }
            renderer::dlss_download::DlssRuntimeStatus::UnsupportedPlatform => {
                self.status = "DLSS runtime download is not available on this platform (needs Windows or Linux x86_64).".to_string();
                return;
            }
            renderer::dlss_download::DlssRuntimeStatus::Missing
            | renderer::dlss_download::DlssRuntimeStatus::Corrupt { .. } => {}
        }
        // First click: show the prompt, arm the confirm.
        if !self.dlss_download_pending {
            let Some(prompt) = renderer::dlss_download::dlss_download_prompt() else {
                self.status = "DLSS runtime is already available.".to_string();
                return;
            };
            self.dlss_download_pending = true;
            self.status = format!("{} — click again to download.", prompt.describe());
            return;
        }
        // Second click: start the download. Blocking HTTP runs
        // on the background executor (one pool thread), never
        // the UI thread; completion / failure reports back on
        // the status line.
        self.dlss_download_pending = false;
        self.dlss_download_running = true;
        self.status = "Downloading DLSS runtime from NVIDIA's official DLSS release…".to_string();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { renderer::dlss_download::download_runtime_default() })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.dlss_download_running = false;
                view.status = match &result {
                    Ok(path) => format!(
                        "DLSS runtime downloaded and verified: {}. Frame generation can now use DLSS on an RTX GPU.",
                        path.display()
                    ),
                    Err(e) => format!("{e} DLSS stays off."),
                };
                cx.notify();
            });
        })
        .detach();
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

    fn toggle_active_camera(&mut self) {
        let selected = self.editor.selected_object().cloned();
        let Some(selected) = selected else {
            self.status = "Select a camera first".to_string();
            return;
        };
        let active = self.editor.selected_camera_is_active();
        match self.editor.set_selected_camera_active(!active) {
            Ok(()) if active => {
                self.status = "Active camera cleared; renderer default restored".to_string()
            }
            Ok(()) => self.status = format!("Active scene camera -> {}", selected.name),
            Err(error) => self.status = format!("Camera selection failed: {error}"),
        }
    }

    fn cycle_camera_projection(&mut self) {
        let Some(object) = self.editor.selected_object().cloned() else {
            self.status = "Select a camera first".to_string();
            return;
        };
        let projection = object.camera_settings.unwrap_or_default().projection;
        let next = match projection {
            CameraProjection::Perspective => "orthographic",
            CameraProjection::Orthographic => "perspective",
        };
        match self.editor.set_selected_camera_projection(next) {
            Ok(()) => self.status = format!("Camera projection -> {next}"),
            Err(error) => self.status = format!("Camera projection change failed: {error}"),
        }
    }

    fn step_camera_projection_value(&mut self, increase: bool) {
        match self.editor.step_selected_camera_projection_value(increase) {
            Ok(value) => {
                let projection = self
                    .editor
                    .selected_object()
                    .and_then(|object| object.camera_settings)
                    .unwrap_or_default()
                    .projection;
                self.status = match projection {
                    CameraProjection::Perspective => {
                        format!("Camera vertical FOV -> {value:.1}°")
                    }
                    CameraProjection::Orthographic => {
                        format!("Camera orthographic height -> {value:.3} world units")
                    }
                };
            }
            Err(error) => self.status = format!("Camera value change failed: {error}"),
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
        project.script_watches = self.editor.scripts_panel.watches_snapshot();
        if let Some(menu) = &self.bindings_menu {
            menu.save_to_project(&mut project);
        }
        match project.to_json() {
            Ok(json) => match std::fs::write(&self.project_path, json) {
                Ok(()) => {
                    self.status = format!("Saved project to {}", self.project_path.display());
                    // Snapshot-on-save (Phase 2c): every project
                    // save is a versioning restore point. The
                    // snapshot reads the just-written file, so it
                    // runs AFTER the write; a snapshot failure
                    // never fails the save — it is reported in the
                    // status line instead.
                    self.snapshot_version_on_save();
                }
                Err(e) => self.status = format!("Save failed: {e}"),
            },
            Err(e) => self.status = format!("Save failed: {e}"),
        }
    }

    /// Open (once) the shell-owned version store for the current
    /// project path and attach the versioning panel's own handle
    /// to the same project, so the panel lists the restore points
    /// the save path records. `VersionStore::open` is idempotent
    /// (an existing `.git` repo / `.versions` dir is reused).
    fn version_store_for_project(&mut self) -> &versioning::VersionStore {
        if self.version_store.is_none() {
            let (dir, file) = version_store_paths(&self.project_path);
            self.editor
                .versioning_panel
                .attach(versioning::VersionStore::open(dir.clone(), file.clone()));
            self.version_store = Some(versioning::VersionStore::open(dir, file));
        }
        self.version_store
            .as_ref()
            .expect("version store was opened above")
    }

    /// Record the just-saved project file as a restore point.
    /// Called from `save_project` after the write; never fails
    /// the save. The snapshot call itself is one statement so the
    /// borrow of the store ends before the panel refresh below.
    fn snapshot_version_on_save(&mut self) {
        let outcome = self
            .version_store_for_project()
            .save_snapshot("Project save");
        match outcome {
            Ok(point) => {
                self.editor.versioning_panel.refresh();
                self.status = format!(
                    "{} • Restore point {} recorded",
                    self.status,
                    point.id.chars().take(8).collect::<String>()
                );
            }
            Err(e) => {
                self.status = format!("{} • Restore point failed: {e}", self.status);
            }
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
                            self.editor.set_scripts_dir(project_dir.join("scripts"));
                            self.editor
                                .save_panel
                                .set_saves_dir(project_dir.join("saves"));
                            // A load opens the project: attach the
                            // versioning store (the panel's handle
                            // for list / rollback) and replace the
                            // shell's snapshot handle, so a save
                            // after this load snapshots the newly
                            // loaded project, not the previous one.
                            let (vdir, vfile) = version_store_paths(&self.project_path);
                            self.editor.versioning_panel.attach(
                                versioning::VersionStore::open(vdir.clone(), vfile.clone()),
                            );
                            self.version_store =
                                Some(versioning::VersionStore::open(vdir, vfile));
                            // Breakpoints + watches travel with the
                            // project.
                            let bps = std::mem::take(&mut project.script_breakpoints);
                            self.editor.scripts_panel.restore_breakpoints(bps);
                            let watches = std::mem::take(&mut project.script_watches);
                            self.editor.scripts_panel.restore_watches(watches);
                            // Bindings travel with the project too.
                            let input_map = std::mem::take(&mut project.input_bindings);
                            self.bindings_menu =
                                Some(BindingsMenuState::from_map(input_map));
                            // The counter is re-derived from the
                            // loaded ids: a project with obj-101..
                            // obj-105 must add obj-106 next, not
                            // collide with an existing id.
                            self.obj_counter = obj_counter_for(&self.editor.scene);
                            let _ = self.editor.select_object(None);
                            // Never restore a stale pre-Play scene
                            // over the loaded one.
                            self.pre_play_scene = None;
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
            Err(e) => self.status = format!("Load failed ({}): {e}", self.project_path.display()),
        }
    }

    // ---- Chat ----------------------------------------------------------

    fn chat_key(&mut self, ev: &KeyDownEvent) {
        match chat_key_action(
            ev.keystroke.key.as_str(),
            ev.keystroke.modifiers.shift,
            ev.keystroke.key_char.as_deref(),
        ) {
            ChatKeyAction::Send => self.send_chat(),
            // Shift+Enter inserts a newline; the input is
            // multi-line and Enter alone still sends.
            ChatKeyAction::Newline => self.chat_input.push('\n'),
            ChatKeyAction::Backspace => {
                self.chat_input.pop();
            }
            ChatKeyAction::Insert(c) => self.chat_input.push_str(&c),
            ChatKeyAction::Ignore => {}
        }
    }

    fn send_chat(&mut self) {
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
        let Some(text) = take_chat_input_if_ready(&mut self.chat_input, true, true) else {
            unreachable!("chat prerequisites were checked above");
        };
        if text.trim().is_empty() {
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
                    status.push_str(&format!(
                        "Code opened in script panel: {}. ",
                        opened.join(", ")
                    ));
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

    fn toggle_balance_suggestion(&mut self, index: usize) {
        let changed = if let Some(chat) = self.chat.as_mut() {
            let accepted = chat
                .balance_suggestions()
                .get(index)
                .map(|review| !review.suggestion.accepted);
            match accepted {
                Some(accepted) => chat.set_balance_suggestion_accepted(index, accepted),
                None => false,
            }
        } else {
            false
        };
        if changed {
            self.status = "AI balance: suggestion selection updated.".to_string();
        }
    }

    fn apply_balance_suggestions(&mut self) {
        let result = if let Some(chat) = self.chat.as_mut() {
            chat.apply_accepted_balance_suggestions(&mut self.editor)
        } else {
            Err("Chat session is unavailable.".to_string())
        };
        self.status = match result {
            Ok(summary) => format!("AI balance: {summary}"),
            Err(error) => format!("AI balance: {error}"),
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
                self.status = format!(
                    "Mod '{name}' {}",
                    if enabled { "disabled" } else { "enabled" }
                );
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
            .child(
                div()
                    .text_color(rgb(0x9fb4d8))
                    .child("STANBEYOND Spark v0.1 — Editor".to_string()),
            )
            .child(btn(
                cx,
                "add-sprite".into(),
                "+ Sprite".into(),
                |this, _, _| {
                    this.add_object("sprite_2d");
                },
            ))
            .child(btn(cx, "add-box".into(), "+ Box".into(), |this, _, _| {
                this.add_object("box_3d");
            }))
            .child(btn(
                cx,
                "add-light".into(),
                "+ Light".into(),
                |this, _, _| {
                    this.add_object("light");
                },
            ))
            .child(btn(
                cx,
                "add-model".into(),
                "+ Model".into(),
                |this, _, _| {
                    this.add_object("model_3d");
                },
            ))
            .child(btn(cx, "play".into(), play_label, |this, _, cx| {
                this.toggle_play(cx);
            }))
            .child(btn(
                cx,
                "pause".into(),
                if self.paused {
                    "▶ Resume".to_string()
                } else {
                    "⏸ Pause".to_string()
                },
                |this, _, _| {
                    this.toggle_pause();
                },
            ))
            .child(btn(cx, "save".into(), "Save".into(), |this, _, _| {
                this.save_project();
            }))
            .child(btn(cx, "load".into(), "Load".into(), |this, _, _| {
                this.load_project();
            }))
            .child(btn(
                cx,
                "bindings".into(),
                if self.bindings_open {
                    "✕ Bindings".to_string()
                } else {
                    "Bindings".to_string()
                },
                |this, _, _| {
                    this.bindings_open = !this.bindings_open;
                },
            ))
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
            .child(div().flex_1().text_color(rgb(0x8a8f9d)).child(format!(
                "Scene: {} ({} objects)",
                self.editor.scene.name,
                self.editor.scene.objects.len()
            )))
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
        col.child(btn(
            cx,
            "remove-obj".into(),
            "Remove selected".into(),
            |this, _, _| {
                this.remove_selected();
            },
        ))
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
        if obj.kind == ObjectKind::Camera {
            let settings = obj.camera_settings.unwrap_or_default();
            let projection_summary = match settings.projection {
                CameraProjection::Perspective => {
                    format!(
                        "Perspective • {:.0}° vertical FOV",
                        settings.vertical_fov_degrees
                    )
                }
                CameraProjection::Orthographic => {
                    format!(
                        "Orthographic • {:.2} world-unit height",
                        settings.orthographic_height
                    )
                }
            };
            col = col.child(header("Camera"));
            col = col.child(checkbox(
                cx,
                "insp-camera-active".into(),
                "Active scene camera".into(),
                self.editor.selected_camera_is_active(),
                |this, _, _| this.toggle_active_camera(),
            ));
            col = col.child(dropdown_row(
                cx,
                "insp-camera-projection".into(),
                "Projection".into(),
                match settings.projection {
                    CameraProjection::Perspective => "Perspective".into(),
                    CameraProjection::Orthographic => "Orthographic".into(),
                },
                |this, _, _| this.cycle_camera_projection(),
            ));
            let (value_label, value_text) = match settings.projection {
                CameraProjection::Perspective => (
                    "Vertical FOV",
                    format!("{:.1}°", settings.vertical_fov_degrees),
                ),
                CameraProjection::Orthographic => (
                    "Ortho height",
                    format!("{:.3} units", settings.orthographic_height),
                ),
            };
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(rgb(0x232733))
                    .child(format!("{value_label}: {value_text}"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(btn(
                                cx,
                                "insp-camera-value-down".into(),
                                "−".into(),
                                |this, _, _| this.step_camera_projection_value(false),
                            ))
                            .child(btn(
                                cx,
                                "insp-camera-value-up".into(),
                                "+".into(),
                                |this, _, _| this.step_camera_projection_value(true),
                            )),
                    ),
            );
            col = col.child(
                div()
                    .px_2()
                    .py_1()
                    .text_color(rgb(0x8a8f9d))
                    .child(format!("{projection_summary} • local -Z forward / +Y up")),
            );
        }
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
        col = col.child(dropdown_row(
            cx,
            "insp-dlss-runtime".into(),
            "DLSS runtime".into(),
            self.dlss_runtime_row_label(),
            |this, _, cx| this.request_dlss_runtime_download(cx),
        ));
        col
    }

    /// Top-level tab bar: 2D Viewport / 3D Viewport / 3D Modeling.
    /// The active tab is highlighted; switching never clobbers
    /// another tab's state (each tab keeps its own viewport /
    /// modeling state in `EditorState::tabs`).
    fn render_tab_bar(&mut self, cx: &mut Context<Self>) -> Div {
        let active = self.editor.active_tab();
        let mut bar = div().flex().gap_2().px_2().py_1().bg(rgb(0x1c1f28));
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
                    .bg(if is_active {
                        rgb(0x3a4052)
                    } else {
                        rgb(0x2a2f3d)
                    })
                    .text_color(rgb(0xe8e8e8))
                    .hover(|this| this.bg(rgb(0x4a5165)))
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        this.editor.switch_tab(tab);
                        // Layouts panel tracks the tab the editor
                        // is on, so "Save current layout" saves
                        // the panel set for this tab.
                        this.editor.layouts_panel.set_current_tab(match tab {
                            EditorTab::Viewport2d => editor_layouts::EditorTab::Viewport2d,
                            EditorTab::Viewport3d => editor_layouts::EditorTab::Viewport3d,
                            EditorTab::Modeling => editor_layouts::EditorTab::Modeling3d,
                        });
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

    #[cfg(not(target_family = "wasm"))]
    fn render_video_preview(&mut self, cx: &mut Context<Self>) -> Stateful<Div> {
        let playback_label = self
            .video_preview
            .as_ref()
            .map(|preview| {
                format!(
                    "{:?} • {:.2}s / {:.2}s",
                    preview.player().state,
                    preview.player().position_secs,
                    preview.player().duration_secs
                )
            })
            .unwrap_or_else(|| "No video open".to_string());
        let play_label = if self
            .video_preview
            .as_ref()
            .is_some_and(|preview| preview.player().state == video::PlaybackState::Playing)
        {
            "Pause"
        } else {
            "Play"
        };
        let path_label = if self.video_path_input.is_empty() {
            "Video path (absolute or relative to project folder)…".to_string()
        } else {
            self.video_path_input.clone()
        };
        let seek_label = if self.video_seek_input.is_empty() {
            "Seconds".to_string()
        } else {
            self.video_seek_input.clone()
        };
        let mut panel = div()
            .id("video-preview-panel")
            .flex()
            .flex_col()
            .gap_1()
            .px_2()
            .py_2()
            .rounded_md()
            .bg(rgb(0x1b1e27))
            .child(header("Video Preview — system FFmpeg"));

        let path_field = div()
            .id("video-path-input")
            .flex_1()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(rgb(0x11131a))
            .track_focus(&self.video_path_focus)
            .on_click(cx.listener(|this, _ev, window, _cx| {
                window.focus(&this.video_path_focus);
            }))
            .on_key_down(cx.listener(|this, ev, _window, cx| {
                if text_key(&mut this.video_path_input, ev) {
                    this.open_video_preview();
                }
                cx.notify();
            }))
            .child(path_label);
        panel = panel.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(path_field)
                .child(btn(cx, "video-open".into(), "Open".into(), |this, _, _| {
                    this.open_video_preview();
                })),
        );

        panel = panel.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(btn(
                    cx,
                    "video-play-pause".into(),
                    play_label.into(),
                    |this, _, cx| {
                        this.toggle_video_playback(cx);
                    },
                ))
                .child(btn(cx, "video-stop".into(), "Stop".into(), |this, _, _| {
                    this.stop_video_preview();
                }))
                .child(btn(
                    cx,
                    "video-seek-back".into(),
                    "−1s".into(),
                    |this, _, _| {
                        this.seek_video_by(-1.0);
                    },
                ))
                .child(btn(
                    cx,
                    "video-seek-forward".into(),
                    "+1s".into(),
                    |this, _, _| {
                        this.seek_video_by(1.0);
                    },
                ))
                .child(
                    div()
                        .flex_1()
                        .text_color(rgb(0xb5bdca))
                        .child(playback_label),
                ),
        );

        let seek_field = div()
            .id("video-seek-input")
            .flex_1()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(rgb(0x11131a))
            .track_focus(&self.video_seek_focus)
            .on_click(cx.listener(|this, _ev, window, _cx| {
                window.focus(&this.video_seek_focus);
            }))
            .on_key_down(cx.listener(|this, ev, _window, cx| {
                if text_key(&mut this.video_seek_input, ev) {
                    this.seek_video_from_input();
                }
                cx.notify();
            }))
            .child(seek_label);
        panel = panel.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(seek_field)
                .child(btn(cx, "video-seek".into(), "Seek".into(), |this, _, _| {
                    this.seek_video_from_input();
                }))
                .child(div().text_color(rgb(0x7f8796)).child("seconds".to_string())),
        );

        let frame_display: AnyElement = match self.video_image.clone() {
            Some(image) => img(image)
                .object_fit(ObjectFit::Contain)
                .w_full()
                .h(px(190.0))
                .into_any_element(),
            None => div()
                .flex()
                .items_center()
                .justify_center()
                .w_full()
                .h(px(190.0))
                .rounded_md()
                .bg(rgb(0x0d1016))
                .text_color(rgb(0x747c8a))
                .child("Open a video to display its current decoded frame".to_string())
                .into_any_element(),
        };
        panel.child(frame_display)
    }

    #[cfg(all(feature = "native-audio-preview", not(target_family = "wasm")))]
    fn render_sfx_preview(&mut self, cx: &mut Context<Self>) -> Stateful<Div> {
        div()
            .id("sfx-preview-panel")
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_2()
            .rounded_md()
            .bg(rgb(0x1b1e27))
            .child(header("SFX Preview — native audio (opt-in)"))
            .child(btn(
                cx,
                "sfx-preview-jump".into(),
                "Jump".into(),
                |this, _, _| {
                    this.preview_sfx("jump");
                },
            ))
            .child(btn(
                cx,
                "sfx-preview-coin".into(),
                "Coin".into(),
                |this, _, _| {
                    this.preview_sfx("coin");
                },
            ))
            .child(btn(
                cx,
                "sfx-preview-explosion".into(),
                "Explosion".into(),
                |this, _, _| this.preview_sfx("explosion"),
            ))
            .child(btn(
                cx,
                "sfx-preview-hit".into(),
                "Hit".into(),
                |this, _, _| {
                    this.preview_sfx("hit");
                },
            ))
    }

    fn render_script_draw_preview(&mut self) -> Stateful<Div> {
        let scripted_play_active = self.playing && self.play_has_script;
        let commands = visible_script_draw_commands(
            scripted_play_active,
            &self.play_script_draw_commands,
            &self.editor.script_draw_commands,
        )
        .to_vec();
        let has_commands = !commands.is_empty();
        let preview = canvas(
            move |bounds, _, _| script_draw_paths(&commands, bounds.origin),
            |bounds, result, window, _| match result {
                Ok(paths) => window.paint_layer(bounds, |window| {
                    for (path, colour) in paths {
                        window.paint_path(path, colour);
                    }
                }),
                Err(error) => eprintln!("script draw preview skipped: {error}"),
            },
        )
        .size_full();

        let mut panel = div()
            .id("script-draw-preview")
            .flex()
            .flex_col()
            .gap_1()
            .child(header(if scripted_play_active {
                "Play Script Draw Preview — shapes only"
            } else {
                "Script Draw Preview — shapes only"
            }))
            .child(
                div()
                    .px_2()
                    .text_color(rgb(0x8a8f9d))
                    .child("Lua + STANBEYOND Basic • local pixels • not a scene renderer"),
            );
        if !has_commands {
            panel = panel.child(div().px_2().text_color(rgb(0x8a8f9d)).child(
                if scripted_play_active {
                    "No drawing commands from the latest Play callback."
                } else {
                    "No drawing commands from the latest successful script run."
                },
            ));
        }
        panel.child(
            div()
                .id("script-draw-preview-canvas")
                .w(px(SCRIPT_DRAW_PREVIEW_WIDTH))
                .h(px(SCRIPT_DRAW_PREVIEW_HEIGHT))
                .rounded_md()
                .bg(rgb(0x0d1016))
                .overflow_hidden()
                .child(preview),
        )
    }

    #[cfg(not(target_family = "wasm"))]
    fn render_play_scene_viewport(&mut self) -> Stateful<Div> {
        let scene_image = self.play_scene_preview.frame(self.playing).cloned();
        let render_error = self
            .play_scene_preview
            .error(self.playing)
            .map(str::to_owned);
        let frame_display: AnyElement = match scene_image {
            Some(image) => img(image)
                .object_fit(ObjectFit::Contain)
                .w(px(PLAY_SCENE_VIEWPORT_WIDTH as f32))
                .h(px(PLAY_SCENE_VIEWPORT_HEIGHT as f32))
                .into_any_element(),
            None => div()
                .flex()
                .items_center()
                .justify_center()
                .w_full()
                .h_full()
                .px_3()
                .text_color(rgb(0x8a8f9d))
                .child(
                    render_error
                        .as_deref()
                        .map(|error| format!("Scene renderer unavailable: {error}"))
                        .unwrap_or_else(|| "Preparing scene renderer…".to_string()),
                )
                .into_any_element(),
        };
        div()
            .id("play-scene-viewport")
            .flex()
            .flex_col()
            .gap_1()
            .child(header("Play Scene Viewport — linked 3D orbit camera"))
            .child(
                div()
                    .px_2()
                    .text_color(rgb(0x8a8f9d))
                    .child("320×180 • 3D orbit/dolly controls • aim: world origin • scene cameras not selected"),
            )
            .child(
                div()
                    .id("play-scene-viewport-image")
                    .w(px(PLAY_SCENE_VIEWPORT_WIDTH as f32))
                    .h(px(PLAY_SCENE_VIEWPORT_HEIGHT as f32))
                    .rounded_md()
                    .bg(rgb(0x0d1016))
                    .overflow_hidden()
                    .child(frame_display),
            )
    }

    #[cfg(not(target_family = "wasm"))]
    fn render_stopped_scene_viewport(&mut self) -> Stateful<Div> {
        // `PlayScenePreview::frame` takes a `playing` flag; the
        // stopped preview reuses the same struct, so `true` here
        // just means "a frame is present, show it".
        let scene_image = self.stopped_preview.frame(true).cloned();
        let render_error = self.stopped_preview.error(true).map(str::to_owned);
        let frame_display: AnyElement = match scene_image {
            Some(image) => img(image)
                .object_fit(ObjectFit::Contain)
                .w(px(PLAY_SCENE_VIEWPORT_WIDTH as f32))
                .h(px(PLAY_SCENE_VIEWPORT_HEIGHT as f32))
                .into_any_element(),
            None => div()
                .flex()
                .items_center()
                .justify_center()
                .w_full()
                .h_full()
                .px_3()
                .text_color(rgb(0x8a8f9d))
                .child(
                    render_error
                        .as_deref()
                        .map(|error| format!("Scene renderer unavailable: {error}"))
                        .unwrap_or_else(|| "Preparing scene renderer…".to_string()),
                )
                .into_any_element(),
        };
        div()
            .id("stopped-scene-viewport")
            .flex()
            .flex_col()
            .gap_1()
            .child(header("Stopped Scene Viewport — rendered (3D orbit camera)"))
            .child(
                div()
                    .px_2()
                    .text_color(rgb(0x8a8f9d))
                    .child("320×180 • re-renders when the scene or orbit changes • aim: world origin • scene cameras not selected"),
            )
            .child(
                div()
                    .id("stopped-scene-viewport-image")
                    .w(px(PLAY_SCENE_VIEWPORT_WIDTH as f32))
                    .h(px(PLAY_SCENE_VIEWPORT_HEIGHT as f32))
                    .rounded_md()
                    .bg(rgb(0x0d1016))
                    .overflow_hidden()
                    .child(frame_display),
            )
    }

    /// One viewport tab: its own camera controls + the shared scene
    /// list + a bounded script-drawing preview + the shared event sheet. The 2D and 3D tabs share the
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
            .overflow_hidden()
            .overflow_y_scroll()
            .child(header(&format!(
                "{title} (rendered scene preview — Play or stopped)"
            )))
            .child(controls);
        #[cfg(not(target_family = "wasm"))]
        {
            if self.playing {
                scene_col = scene_col.child(self.render_play_scene_viewport());
            } else {
                self.ensure_stopped_scene_frame();
                scene_col = scene_col.child(self.render_stopped_scene_viewport());
            }
        }
        scene_col = scene_col.child(self.render_script_draw_preview());
        for obj in self.editor.scene.objects.clone() {
            scene_col = scene_col.child(div().px_2().py_1().child(format!(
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
            )));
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

        let mut center = div()
            .id("viewport-center")
            .flex()
            .flex_col()
            .flex_1()
            .gap_2()
            .child(scene_col);
        #[cfg(not(target_family = "wasm"))]
        {
            center = center.child(self.render_video_preview(cx));
        }
        #[cfg(all(feature = "native-audio-preview", not(target_family = "wasm")))]
        {
            center = center.child(self.render_sfx_preview(cx));
        }
        center.child(self.render_event_sheet(cx))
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
            .child(btn(
                cx,
                "v2-pan-right".into(),
                "▶".into(),
                |this, _, _| {
                    this.editor.tabs.viewport_2d.pan_by(20.0, 0.0);
                },
            ))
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
            .child(btn(
                cx,
                "v2-reset".into(),
                "Reset view".into(),
                |this, _, _| {
                    this.editor.tabs.viewport_2d.reset_view();
                },
            ))
            .child(checkbox(
                cx,
                "v2-grid".into(),
                "Grid".into(),
                grid,
                |this, _, _| {
                    this.editor.tabs.viewport_2d.show_grid =
                        !this.editor.tabs.viewport_2d.show_grid;
                },
            ))
    }

    fn render_viewport_controls_3d(&mut self, cx: &mut Context<Self>) -> Div {
        let grid = self.editor.tabs.viewport_3d.show_grid;
        div()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .child(btn(
                cx,
                "v3-yaw-left".into(),
                "◀ yaw".into(),
                |this, _, _| {
                    this.editor.tabs.viewport_3d.orbit_by(-15.0, 0.0);
                },
            ))
            .child(btn(
                cx,
                "v3-yaw-right".into(),
                "yaw ▶".into(),
                |this, _, _| {
                    this.editor.tabs.viewport_3d.orbit_by(15.0, 0.0);
                },
            ))
            .child(btn(
                cx,
                "v3-pitch-up".into(),
                "▲ pitch".into(),
                |this, _, _| {
                    this.editor.tabs.viewport_3d.orbit_by(0.0, 10.0);
                },
            ))
            .child(btn(
                cx,
                "v3-pitch-down".into(),
                "▼ pitch".into(),
                |this, _, _| {
                    this.editor.tabs.viewport_3d.orbit_by(0.0, -10.0);
                },
            ))
            .child(btn(
                cx,
                "v3-dolly-in".into(),
                "− dolly".into(),
                |this, _, _| {
                    this.editor.tabs.viewport_3d.dolly_in();
                },
            ))
            .child(btn(
                cx,
                "v3-dolly-out".into(),
                "+ dolly".into(),
                |this, _, _| {
                    this.editor.tabs.viewport_3d.dolly_out();
                },
            ))
            .child(btn(
                cx,
                "v3-reset".into(),
                "Reset view".into(),
                |this, _, _| {
                    this.editor.tabs.viewport_3d.reset_view();
                },
            ))
            .child(checkbox(
                cx,
                "v3-grid".into(),
                "Grid".into(),
                grid,
                |this, _, _| {
                    this.editor.tabs.viewport_3d.show_grid =
                        !this.editor.tabs.viewport_3d.show_grid;
                },
            ))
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
            .child(header(
                "Event sheet — When / If / Do (dropdowns only, no node graph)",
            ));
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
            col = col.child(div().px_2().py_1().text_color(rgb(0xd8a09f)).child(
                "Modeling backend unavailable — the embedded index failed to load.".to_string(),
            ));
            return col;
        }

        // --- Library search (dataset 1) ---
        let search_text = if modeling.query.is_empty() {
            "Search the asset library… (Enter to search)".to_string()
        } else {
            format!("> {}", modeling.query)
        };
        col = col.child(header("Asset library — search")).child(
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
                .child(btn(
                    cx,
                    "modeling-search".into(),
                    "Search".into(),
                    |this, _, _| {
                        this.do_modeling_search();
                    },
                ))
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
                    .child(format!(
                        "{} [{}] score {}",
                        hit.title, hit.domain, hit.score
                    )),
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
            .child(header(
                "RAG code-gen — retrieve examples, generate Three.js",
            ))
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
                    .child(btn(
                        cx,
                        "modeling-retrieve".into(),
                        "Retrieve".into(),
                        |this, _, _| {
                            this.do_modeling_retrieve();
                        },
                    )),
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
            col = col.child(btn(
                cx,
                "modeling-generate".into(),
                "Generate code (BYOK)".into(),
                |this, _, _| {
                    this.do_modeling_generate();
                },
            ));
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
                    .child(btn(
                        cx,
                        "modeling-export".into(),
                        "Export GLB".into(),
                        |this, _, _| {
                            this.do_modeling_export();
                        },
                    ))
                    .child(btn(
                        cx,
                        "modeling-import".into(),
                        "Import GLB into scene".into(),
                        |this, _, _| {
                            this.do_modeling_import();
                        },
                    )),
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
                    format!(
                        "MCP: connected ({} tools, live physics)",
                        chat.mcp_tools().len()
                    )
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
                col = col.child(
                    div()
                        .px_2()
                        .py_1()
                        .child(format!("[{}] {text}", msg.role.as_str())),
                );
            }
            if messages.is_empty() {
                col = col.child(
                    div().px_2().py_1().text_color(rgb(0x8a8f9d)).child(
                        "No messages yet. Type below and press Enter — the AI can \
                             create objects, set properties and write Basic / Lua via MCP."
                            .to_string(),
                    ),
                );
            }
        }
        let balance_rows = self
            .chat
            .as_ref()
            .map(|chat| chat.balance_suggestions().to_vec())
            .unwrap_or_default();
        if !balance_rows.is_empty() {
            col = col.child(header("AI balance suggestions (unchecked by default)"));
            for (index, review) in balance_rows.iter().enumerate() {
                let suggestion = &review.suggestion;
                let mapping = suggestion
                    .mcp_mapping
                    .as_deref()
                    .map(|mapping| format!(" — {mapping}"))
                    .unwrap_or_else(|| " — not addressable yet".to_string());
                let label = format!(
                    "{}: {:.2} → {:.2} — {}{}",
                    suggestion.kind.as_str(),
                    suggestion.before,
                    suggestion.after,
                    suggestion.rationale,
                    mapping,
                );
                if let Some(status) = &review.status {
                    col = col.child(
                        div()
                            .px_2()
                            .py_1()
                            .text_color(rgb(0x8a8f9d))
                            .child(format!("{label} — {status}")),
                    );
                } else {
                    col = col.child(checkbox(
                        cx,
                        format!("balance-suggestion-{index}").into(),
                        label,
                        suggestion.accepted,
                        move |this, _, _| this.toggle_balance_suggestion(index),
                    ));
                }
            }
            let selected_count = balance_rows
                .iter()
                .filter(|review| review.suggestion.accepted && review.status.is_none())
                .count();
            if selected_count > 0 {
                col = col.child(btn(
                    cx,
                    "balance-apply-selected".into(),
                    format!("Apply {selected_count} checked tweak(s)"),
                    |this, _, _| this.apply_balance_suggestions(),
                ));
            }
        }
        let input_text = if self.chat_input.is_empty() {
            "Type a message… (Enter to send, Shift+Enter for a new line)".to_string()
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
                    let row = if has_bp {
                        let hits = self.editor.scripts_panel.hit_count(&key, line_no);
                        let cond = self
                            .editor
                            .scripts_panel
                            .breakpoint_condition(&key, line_no);
                        format!(
                            "{mark} {line_no:>3}: {line_text}  [{hits} hit{}]{}",
                            if hits == 1 { "" } else { "s" },
                            cond.map(|c| format!(" if {c}")).unwrap_or_default()
                        )
                    } else {
                        format!("{mark} {line_no:>3}: {line_text}")
                    };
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
                    .child(btn(
                        cx,
                        "script-save".into(),
                        "Save".into(),
                        |this, _, _| {
                            this.save_open_script();
                        },
                    ))
                    .child(btn(
                        cx,
                        "script-close".into(),
                        "Close".into(),
                        |this, _, _| {
                            this.editor.scripts_panel.close();
                        },
                    ));
                // --- Step-through debugger controls ---
                col = col
                    .child(header("Debugger (breakpoints persist in the project)"))
                    .child(btn(
                        cx,
                        "script-debug".into(),
                        "Debug".into(),
                        |this, _, _| {
                            this.debug_start_open_script();
                        },
                    ))
                    .child(btn(
                        cx,
                        "script-continue".into(),
                        "Continue".into(),
                        |this, _, _| {
                            this.debug_resume_script(DebugStep::Continue);
                        },
                    ))
                    .child(btn(
                        cx,
                        "script-step-into".into(),
                        "Step Into".into(),
                        |this, _, _| {
                            this.debug_resume_script(DebugStep::Into);
                        },
                    ))
                    .child(btn(
                        cx,
                        "script-step-over".into(),
                        "Step Over".into(),
                        |this, _, _| {
                            this.debug_resume_script(DebugStep::Over);
                        },
                    ))
                    .child(btn(
                        cx,
                        "script-step-out".into(),
                        "Step Out".into(),
                        |this, _, _| {
                            this.debug_resume_script(DebugStep::Out);
                        },
                    ))
                    .child(btn(
                        cx,
                        "script-debug-stop".into(),
                        "Stop".into(),
                        |this, _, _| {
                            this.debug_stop_script();
                        },
                    ));
                if let Some(msg) = self.editor.scripts_panel.debug_message() {
                    col = col.child(div().px_2().py_1().child(msg.to_string()));
                }
                if let Some(err) = self.editor.scripts_panel.last_condition_error() {
                    col = col.child(
                        div()
                            .px_2()
                            .py_1()
                            .text_color(rgb(0xd8a09f))
                            .child(format!(
                                "Breakpoint condition error (never pauses): {err}"
                            )),
                    );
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
                                    f.line.map(|l| format!(":{l}")).unwrap_or_default()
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
                    col = col.child(div().px_2().child(format!("watch {expr} = {value}")));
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
                    div().px_2().py_1().text_color(rgb(0x8a8f9d)).child(
                        "No script open — click a script above, or let the chat generate one."
                            .to_string(),
                    ),
                );
            }
        }
        col
    }

    /// Unified bindings menu (GPUI rendering of
    /// [`BindingsMenuState`]): one row per action with its
    /// bindings, a dropdown-style Remap (click an input chip)
    /// and Cycle (step to the next offered input), per-binding
    /// removal, and Reset to defaults. The same state renders
    /// on Android; bindings travel with the project on Save.
    fn render_bindings(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let menu = self.bindings_menu();
        let devices = if menu.devices.is_empty() {
            "no devices detected".to_string()
        } else {
            menu.devices
                .iter()
                .map(|d| d.name.clone())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut col = div()
            .flex()
            .flex_col()
            .id("bindings-menu")
            .gap_1()
            .overflow_y_scroll()
            .child(header("Bindings — unified menu (dropdown remap)"))
            .child(
                div()
                    .px_2()
                    .text_color(rgb(0x8a8f9d))
                    .child(format!("Devices: {devices}")),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .child(format!("Profile: {}", menu.map.active_profile))
                    .child(btn(cx, "bindings-reset".into(), "Reset to defaults".into(), |this, _, _| {
                        this.bindings_reset();
                    })),
            );
        if let Some(listening) = menu.remap_action.clone() {
            col = col.child(
                div()
                    .px_2()
                    .py_1()
                    .text_color(rgb(0xd8c89f))
                    .child(format!("Listening for '{listening}' — click an input chip below")),
            );
            for code in menu.available_inputs().into_iter().take(16) {
                let label = input_code_label(&code);
                let code_for_click = code.clone();
                col = col.child(btn(
                    cx,
                    format!("bindings-chip-{label}").into(),
                    label,
                    move |this, _, _| this.bindings_capture(code_for_click.clone()),
                ));
            }
            col = col.child(btn(
                cx,
                "bindings-cancel".into(),
                "Cancel remap".into(),
                |this, _, _| {
                    this.bindings_cancel_remap();
                },
            ));
            return col;
        }
        for action in menu.actions() {
            let bindings = menu
                .bindings_for(&action)
                .iter()
                .map(|b| input_code_label(&b.input))
                .collect::<Vec<_>>()
                .join(", ");
            let action_for_remap = action.clone();
            let action_for_cycle = action.clone();
            let mut row = div()
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .py_1()
                .rounded_md()
                .bg(rgb(0x1e212b))
                .child(format!("{action}: {bindings}"));
            // Per-binding removal (✕ chip per input).
            for binding in menu.bindings_for(&action).iter().map(|b| b.input.clone()).collect::<Vec<_>>() {
                let label = input_code_label(&binding);
                let action_for_remove = action.clone();
                let code_for_remove = binding.clone();
                row = row.child(btn(
                    cx,
                    format!("bindings-remove-{action}-{label}").into(),
                    format!("✕ {label}"),
                    move |this, _, _| {
                        this.bindings_remove(action_for_remove.clone(), code_for_remove.clone());
                    },
                ));
            }
            row = row
                .child(btn(
                    cx,
                    format!("bindings-remap-{action}").into(),
                    "Remap…".into(),
                    move |this, _, _| {
                        this.bindings_start_remap(action_for_remap.clone());
                    },
                ))
                .child(btn(
                    cx,
                    format!("bindings-cycle-{action}").into(),
                    "Cycle ▾".into(),
                    move |this, _, _| {
                        this.bindings_cycle(action_for_cycle.clone());
                    },
                ));
            col = col.child(row);
        }
        col.child(
            div()
                .px_2()
                .text_color(rgb(0x8a8f9d))
                .child("Bindings save with the project (Save button).".to_string()),
        )
    }

    fn render_right(&mut self, cx: &mut Context<Self>) -> Div {
        // Panel drains first (prologue): pending requests the
        // panels recorded on the last render run against the live
        // scene now — save slots, prefab saves, guided-quest runs,
        // palette commands, aligned rects, activated layouts.
        self.drain_panel_requests(cx);
        let mut col = div().flex().flex_col().w(px(330.0)).gap_2();
        if self.bindings_open {
            col = col.child(self.render_bindings(cx));
        }
        col = col
            .child(self.render_chat(cx))
            .child(self.render_scripts(cx))
            .child(self.render_panel_picker(cx))
            .child(self.render_selected_panel(cx));
        col
    }

    // ---- Phase 2c panel wiring ------------------------------------

    /// Run every panel's pending request against the live scene
    /// (the `render_right` prologue). Panels never own the scene;
    /// they record requests and the shell executes them here, one
    /// drain line per panel — see each panel module's docs.
    fn drain_panel_requests(&mut self, cx: &mut Context<Self>) {
        // Save-system slots (Save / Load / Delete build the save
        // from the live scene).
        self.editor.save_panel.drain_pending(&self.editor.scene);
        // Prefabs: "Save selected object as prefab" runs on the
        // selected scene object (None = nothing selected; the
        // panel reports that itself).
        let selected = self
            .editor
            .selected_object_id()
            .and_then(|id| self.editor.scene.objects.iter().find(|o| o.id == id))
            .cloned();
        self.editor.prefabs_panel.drain_pending(selected);
        // Dialogue + quests: the guided-quest Run button runs
        // against a runner whose shared state mirrors the editor
        // scene (the same sync the chat's in-process MCP server
        // does — a fresh shared state built from the current
        // scene; the chat session itself is untouched).
        if self.editor.dialogue_panel.take_guided_run_request() {
            let shared = mcp_server::EngineState::new_shared();
            if let Ok(mut engine) = shared.lock() {
                engine.scene = self.editor.scene.clone();
            }
            let mut runner = quest_runner::QuestRunner::new(shared);
            self.editor.dialogue_panel.run_guided_quest(&mut runner);
        }
        // Viewport tools: palette commands + align/distribute.
        self.drain_viewport_tools(cx);
        // Layouts: an activated layout is recorded (the shell's
        // dock is fixed — there is nothing to rearrange).
        self.poll_layouts_panel();
    }

    /// Viewport-tools drain: feed the current selection as rects,
    /// run a queued palette command, apply aligned rects.
    fn drain_viewport_tools(&mut self, cx: &mut Context<Self>) {
        // The editor selects one object per tab; the panel works
        // on rects, so the selection is one 1×1 rect at the
        // object's position (size is unknown to the editor — the
        // panel aligns / snaps positions, never sizes).
        let selected_id = self.editor.selected_object_id().map(str::to_string);
        let rects: Vec<viewport_tools::Rect> = self
            .editor
            .selected_object()
            .map(|obj| viewport_tools::Rect::new(obj.position.x, obj.position.y, 1.0, 1.0))
            .into_iter()
            .collect();
        self.editor.viewport_tools_panel.set_selection(&rects);
        if let Some(action) = self.editor.viewport_tools_panel.take_pending_command() {
            self.run_palette_command(action, cx);
        }
        if let Some(rects) = self.editor.viewport_tools_panel.take_aligned_rects() {
            self.apply_aligned_rects(selected_id.as_deref(), rects);
        }
    }

    /// Map a palette [`CommandAction`] to the real editor action.
    /// Panel-local actions (grid snap, align, distribute, layers,
    /// the panel's own undo/redo) never reach the shell — the
    /// panel runs them itself — so any that arrive here are
    /// reported, not acted on.
    fn run_palette_command(&mut self, action: CommandAction, cx: &mut Context<Self>) {
        match action {
            CommandAction::NewObject => self.add_object("sprite_2d"),
            CommandAction::DeleteObject => self.remove_selected(),
            CommandAction::DuplicateObject => self.duplicate_selected(),
            CommandAction::SaveProject => self.save_project(),
            CommandAction::OpenProject => self.load_project(),
            CommandAction::Play => {
                if !self.playing {
                    self.start_play(cx);
                }
            }
            CommandAction::Stop => self.stop_play(),
            CommandAction::Undo | CommandAction::Redo => {
                self.status = "Undo/redo is not wired in this shell yet".to_string();
            }
            CommandAction::OpenSettings => {
                self.status = "No settings panel in this shell yet".to_string();
            }
            CommandAction::Custom(name) => {
                self.status = format!("Unknown custom palette command '{name}'");
            }
            // Panel-local: ToggleGridSnap, SnapAllToGrid,
            // Align*, Distribute*, NewLayer, ToggleLayer*.
            other => {
                self.status = format!("Palette command {other:?} needs no shell action");
            }
        }
    }

    /// Duplicate the selected object under a fresh `obj-N` id
    /// (palette command; the editor has no duplicate method, so
    /// this is clone + new id + add).
    fn duplicate_selected(&mut self) {
        let Some(obj) = self.editor.selected_object().cloned() else {
            self.status = "Select an object first".to_string();
            return;
        };
        let (id, n) = next_obj_id(&self.editor.scene, self.obj_counter);
        self.obj_counter = n;
        let mut copy = obj;
        copy.id = id.clone();
        copy.name = format!("{} copy", copy.name);
        match self.editor.add_object(copy) {
            Ok(()) => {
                let _ = self.editor.select_object(Some(&id));
                self.status = format!("Duplicated as {id}");
            }
            Err(e) => self.status = format!("Duplicate failed: {e}"),
        }
    }

    /// Write aligned / distributed / snapped rects back to the
    /// selected object. Rects arrive in the same order as the fed
    /// selection (one rect for the one selected object); the id
    /// guard means a selection change between feed and apply never
    /// writes to the wrong object.
    fn apply_aligned_rects(
        &mut self,
        selected_id: Option<&str>,
        rects: Vec<viewport_tools::Rect>,
    ) {
        let Some(id) = selected_id else {
            return;
        };
        let Some(rect) = rects.into_iter().next() else {
            return;
        };
        if self.editor.selected_object_id() != Some(id) {
            return;
        }
        let z = self
            .editor
            .selected_object()
            .map(|o| o.position.z)
            .unwrap_or(0.0);
        match self.editor.set_selected_position(rect.x(), rect.y(), z) {
            Ok(()) => {
                self.status = format!("Selection moved to ({:.1}, {:.1})", rect.x(), rect.y());
            }
            Err(e) => self.status = format!("Apply aligned rect failed: {e}"),
        }
    }

    /// Poll the layouts panel for an activated layout. The shell's
    /// dock is fixed (object list / inspector / center / right),
    /// so there is nothing to rearrange — activation is recorded
    /// once (change detection, not every render) and reported.
    fn poll_layouts_panel(&mut self) {
        if let Some(layout) = self.editor.layouts_panel.active_layout() {
            if self.applied_layout.as_deref() != Some(layout.name.as_str()) {
                self.applied_layout = Some(layout.name.clone());
                self.status = format!(
                    "Layout '{}' activated (this shell has a fixed dock — panels stay in place)",
                    layout.name
                );
            }
        }
    }

    /// Apply timeline playback events to the editor. Camera
    /// targets drive the 2D viewport's pan / zoom (the shell's
    /// only 2D camera); dialogue lines, fades, music cues and
    /// object actions are surfaced by the timeline panel's own
    /// rows / status, and `Finished` needs no shell action.
    fn apply_timeline_events(&mut self, events: Vec<timeline::PlaybackEvent>) {
        for event in events {
            if let timeline::PlaybackEvent::CameraTarget { x, y, zoom, .. } = event {
                let view = &mut self.editor.tabs.viewport_2d;
                view.pan_x = x;
                view.pan_y = y;
                view.zoom = zoom;
            }
        }
    }

    /// The panel picker row: a dropdown cycling the 16 panels
    /// (the picker itself is dropdown UI only, like everything
    /// else in this shell).
    fn render_panel_picker(&mut self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(header("Panels"))
            .child(dropdown_row(
                cx,
                "panel-picker".into(),
                "Panel".to_string(),
                panel_picker_label(self.selected_panel).to_string(),
                |this, _, _| {
                    this.selected_panel = next_panel_index(this.selected_panel);
                },
            ))
    }

    /// The picker-selected panel, rendered below the picker row.
    /// One call per panel, exactly as each panel module's docs
    /// specify.
    fn render_selected_panel(&mut self, cx: &mut Context<Self>) -> Stateful<Div> {
        match PANEL_PICKER_ENTRIES
            .get(self.selected_panel)
            .map(|(id, _)| *id)
            .unwrap_or("versioning")
        {
            "save" => crate::panels::save_system::render_save_panel(cx, &self.editor.save_panel),
            "localization" => crate::panels::localization::render_localization_panel(
                cx,
                &self.editor.localization_panel,
            ),
            "dialogue" => crate::panels::dialogue_quests::render_dialogue_panel(
                cx,
                &self.editor.dialogue_panel,
            ),
            "sprite" => {
                crate::panels::sprite_editor::render_sprite_panel(cx, &self.editor.sprite_panel)
            }
            "prefabs" => {
                crate::panels::prefabs::render_prefabs_panel(cx, &self.editor.prefabs_panel)
            }
            "hud" => crate::panels::hud::render_hud_panel(cx, &self.editor.hud_panel),
            "timeline" => {
                crate::panels::timeline::render_timeline_panel(cx, &self.editor.timeline_panel)
            }
            "enemy-ai" => {
                crate::panels::enemy_ai::render_enemy_ai_panel(cx, &self.editor.enemy_ai_panel)
            }
            "viewport-tools" => crate::panels::viewport_tools::render_viewport_tools_panel(
                cx,
                &self.editor.viewport_tools_panel,
            ),
            "layouts" => crate::panels::editor_layouts::render_layouts_panel(
                cx,
                &self.editor.layouts_panel,
            ),
            "docs" => crate::panels::docs::render_docs_panel(cx, &self.editor.docs_panel),
            "platform" => crate::panels::platform_services::render_platform_panel(
                cx,
                &self.editor.platform_panel,
            ),
            "build-presets" => crate::panels::build_presets::render_build_presets_panel(
                cx,
                &self.editor.build_presets_panel,
            ),
            "mod-browser" => self.render_mod_browser(cx),
            "vr" => self.render_vr_panel(cx),
            _ => crate::panels::versioning::render_versioning_panel(
                cx,
                &self.editor.versioning_panel,
            ),
        }
    }

    // ---- Mod browser (community catalogs + install) -------------

    /// Mod browser, rendered with the shell's own dropdown /
    /// checkbox / button rows — the panel module owns state, the
    /// shell owns the rows. Search filters through the panel's
    /// own `search` (one source of truth for matching); install /
    /// uninstall / enable are the panel's calls, so trust gating
    /// (native mods need a second, explicit click) is the panel's
    /// rule, enforced here by the pending-confirm flow — the same
    /// shape as the Mods panel. No fetch happens unless the user
    /// presses "Fetch remote catalog" (the live fetch was proven
    /// over HTTPS by the network worker; the button is the only
    /// call site in the shell).
    fn render_mod_browser(&mut self, cx: &mut Context<Self>) -> Stateful<Div> {
        let mut col = div()
            .flex()
            .flex_col()
            .id("mod-browser-panel")
            .gap_1()
            .overflow_y_scroll()
            .child(header("Mod Browser — community catalogs"));
        // Search input (same focus / key pattern as the chat input).
        let search_text = if self.mod_browser_search.is_empty() {
            "Search mods…".to_string()
        } else {
            format!("> {}", self.mod_browser_search)
        };
        col = col.child(
            div()
                .id("mod-browser-search")
                .flex()
                .px_2()
                .py_1()
                .rounded_md()
                .bg(rgb(0x1e212b))
                .track_focus(&self.mod_browser_search_focus)
                .on_click(cx.listener(|this, _ev, window, _cx| {
                    window.focus(&this.mod_browser_search_focus);
                }))
                .on_key_down(cx.listener(|this, ev, _window, cx| {
                    this.mod_browser_search_key(ev);
                    cx.notify();
                }))
                .child(search_text),
        );
        col = col.child(
            div()
                .flex()
                .gap_2()
                .child(btn(
                    cx,
                    "mod-browser-refresh".into(),
                    "Refresh".into(),
                    |this, _, _| this.mod_browser_refresh(),
                ))
                .child(btn(
                    cx,
                    "mod-browser-fetch-remote".into(),
                    "Fetch remote catalog".into(),
                    |this, _, _| this.mod_browser_fetch_remote(),
                )),
        );
        if let Some(pending) = &self.mod_browser_pending_native_confirm {
            col = col.child(
                div()
                    .px_2()
                    .py_1()
                    .text_color(rgb(0xd8a09f))
                    .child(format!(
                        "Native mod '{pending}' needs your confirmation (trust warning) — click its checkbox again to confirm."
                    )),
            );
        }
        let Some(panel) = self.mod_browser_panel.as_ref() else {
            return col.child(
                div()
                    .px_2()
                    .py_1()
                    .text_color(rgb(0x8a8f9d))
                    .child("Mod browser not initialised.".to_string()),
            );
        };
        let query = self.mod_browser_search.trim().to_string();
        let matched: std::collections::HashSet<String> = if query.is_empty() {
            std::collections::HashSet::new()
        } else {
            panel
                .search(&query, None, &[])
                .iter()
                .map(|entry| entry.id.clone())
                .collect()
        };
        let mut listings = panel.listings();
        if !query.is_empty() {
            listings.retain(|listing| matched.contains(&listing.entry.id));
        }
        let errors = panel.catalog_errors().to_vec();
        if listings.is_empty() {
            col = col.child(
                div()
                    .px_2()
                    .py_1()
                    .text_color(rgb(0x8a8f9d))
                    .child(if query.is_empty() {
                        "No mods in any catalog — drop a catalog.json into mods/community/."
                            .to_string()
                    } else {
                        format!("No mods match '{query}'.")
                    }),
            );
        }
        for listing in listings {
            let name = listing.entry.name.clone();
            let id = listing.entry.id.clone();
            let label = format!(
                "{} {} [{}]{}",
                listing.entry.name,
                listing.entry.version,
                if listing.installed {
                    "installed"
                } else {
                    "available"
                },
                if listing.trust.verified {
                    ""
                } else {
                    " (unverified community listing)"
                }
            );
            if listing.installed {
                let enabled = listing.installed_enabled.unwrap_or(false);
                let name_for_toggle = name.clone();
                let name_for_uninstall = name.clone();
                col = col.child(
                    div()
                        .flex()
                        .gap_2()
                        .px_2()
                        .child(checkbox(
                            cx,
                            format!("mod-browser-enabled-{id}").into(),
                            label,
                            enabled,
                            move |this, _, _| {
                                this.mod_browser_toggle(name_for_toggle.clone(), enabled)
                            },
                        ))
                        .child(btn(
                            cx,
                            format!("mod-browser-uninstall-{id}").into(),
                            "Uninstall".into(),
                            move |this, _, _| {
                                this.mod_browser_uninstall(name_for_uninstall.clone())
                            },
                        )),
                );
            } else {
                let id_for_install = id.clone();
                col = col.child(
                    div()
                        .flex()
                        .gap_2()
                        .px_2()
                        .child(
                            div()
                                .flex()
                                .px_2()
                                .py_1()
                                .text_color(rgb(0x8a8f9d))
                                .child(label),
                        )
                        .child(btn(
                            cx,
                            format!("mod-browser-install-{id}").into(),
                            "Install".into(),
                            move |this, _, _| {
                                this.mod_browser_install(id_for_install.clone())
                            },
                        )),
                );
            }
        }
        for error in errors {
            col = col.child(
                div()
                    .px_2()
                    .py_1()
                    .text_color(rgb(0xd8a09f))
                    .child(error),
            );
        }
        col
    }

    fn mod_browser_install(&mut self, id_or_name: String) {
        let Some(panel) = self.mod_browser_panel.as_mut() else {
            self.status = "Mod browser not initialised".to_string();
            return;
        };
        match panel.install(&id_or_name, false) {
            Ok(entry) => self.status = format!("Installed mod '{}'", entry.manifest.name),
            Err(e) => self.status = format!("Install failed: {e}"),
        }
    }

    fn mod_browser_uninstall(&mut self, name: String) {
        let Some(panel) = self.mod_browser_panel.as_mut() else {
            self.status = "Mod browser not initialised".to_string();
            return;
        };
        match panel.uninstall(&name) {
            Ok(()) => self.status = format!("Uninstalled mod '{name}'"),
            Err(e) => self.status = format!("Uninstall failed: {e}"),
        }
    }

    /// Toggle an installed mod, with the native-confirm flow (same
    /// as the Mods panel): enabling a native mod returns
    /// `NeedsConfirmation` with the trust warning, and only a
    /// second click on the same mod confirms it. Native mods are
    /// trusted code and are never auto-run.
    fn mod_browser_toggle(&mut self, name: String, currently_enabled: bool) {
        let target = !currently_enabled;
        if target
            && self.mod_browser_pending_native_confirm.as_deref() == Some(name.as_str())
        {
            let confirmed = self
                .mod_browser_panel
                .as_mut()
                .map(|panel| panel.confirm_enable_native(&name))
                .unwrap_or(false);
            self.mod_browser_pending_native_confirm = None;
            self.status = if confirmed {
                format!("Native mod '{name}' enabled (confirmed by you)")
            } else {
                format!("Could not enable '{name}'")
            };
            return;
        }
        if !target {
            self.mod_browser_pending_native_confirm = None;
        }
        let outcome = self
            .mod_browser_panel
            .as_mut()
            .map(|panel| panel.set_enabled(&name, target, false));
        match outcome {
            Some(Ok(mod_browser::EnableOutcome::Applied)) => {
                self.status = format!(
                    "Mod '{name}' {}",
                    if target { "enabled" } else { "disabled" }
                );
            }
            Some(Ok(mod_browser::EnableOutcome::NeedsConfirmation { warning })) => {
                self.mod_browser_pending_native_confirm = Some(name.clone());
                self.status = format!("{warning} — click again to confirm.");
            }
            Some(Err(e)) => self.status = format!("Could not change '{name}': {e}"),
            None => self.status = "Mod browser not initialised".to_string(),
        }
    }

    /// Fetch the configured remote catalog — ONLY from this
    /// button. No background fetch exists anywhere in the shell.
    fn mod_browser_fetch_remote(&mut self) {
        let Some(panel) = self.mod_browser_panel.as_mut() else {
            self.status = "Mod browser not initialised".to_string();
            return;
        };
        match panel.fetch_remote_catalog() {
            Ok(count) => self.status = format!("Remote catalog fetched: {count} entr(ies)"),
            Err(e) => self.status = format!("Remote catalog fetch failed: {e}"),
        }
    }

    fn mod_browser_refresh(&mut self) {
        if let Some(panel) = self.mod_browser_panel.as_mut() {
            panel.refresh();
        }
    }

    /// One keystroke in the mod-browser search box (same rules as
    /// the chat input: Enter is a no-op here, Backspace pops, any
    /// other key appends its character).
    fn mod_browser_search_key(&mut self, ev: &KeyDownEvent) {
        match chat_key_action(
            ev.keystroke.key.as_str(),
            ev.keystroke.modifiers.shift,
            ev.keystroke.key_char.as_deref(),
        ) {
            ChatKeyAction::Backspace => {
                self.mod_browser_search.pop();
            }
            ChatKeyAction::Insert(c) => self.mod_browser_search.push_str(&c),
            _ => {}
        }
    }

    // ---- VR / XR panel + session lifecycle --------------------------

    /// VR / XR panel rows (the panel module owns state; the shell
    /// owns the rows + the session lifecycle in
    /// `sync_vr_session`). Mode dropdown + enable checkbox + IPD
    /// read-out + status — dropdown / checkbox / text only.
    fn render_vr_panel(&mut self, cx: &mut Context<Self>) -> Stateful<Div> {
        let panel = &self.editor.vr_panel;
        let mode_label = panel.mode.label().to_string();
        let enabled = panel.enabled;
        let status = panel.status_line();
        let ipd_mm = panel.ipd_m * 1000.0;
        let live = panel.live;
        let frames_produced = panel.frames_produced;
        let frames_tracking_lost = panel.frames_tracking_lost;
        let runtime = panel.runtime.clone();
        let mut col = div()
            .flex()
            .flex_col()
            .id("vr-panel")
            .gap_1()
            .overflow_y_scroll()
            .child(header("VR / XR"))
            .child(dropdown_row(
                cx,
                "vr-mode".into(),
                "Mode".to_string(),
                mode_label,
                |this, _, _| this.cycle_vr_mode(),
            ))
            .child(checkbox(
                cx,
                "vr-enabled".into(),
                "Enabled".to_string(),
                enabled,
                |this, _, _| this.toggle_vr_enabled(),
            ))
            .child(
                div()
                    .px_2()
                    .py_1()
                    .text_color(rgb(0x8a8f9d))
                    .child(format!(
                        "IPD: {ipd_mm:.0} mm (Headset mode ignores this — the hardware owns IPD)"
                    )),
            )
            .child(
                div()
                    .px_2()
                    .py_1()
                    .text_color(rgb(0x8a8f9d))
                    .child(status),
            );
        if live {
            col = col.child(
                div()
                    .px_2()
                    .py_1()
                    .text_color(rgb(0x8a8f9d))
                    .child(format!(
                        "Live session: {frames_produced} frame(s), {frames_tracking_lost} tracking-lost"
                    )),
            );
        }
        if let Some(runtime) = runtime {
            col = col.child(
                div()
                    .px_2()
                    .py_1()
                    .text_color(rgb(0x8a8f9d))
                    .child(format!(
                        "Runtime: {} (available: {})",
                        runtime.name, runtime.available
                    )),
            );
        }
        col.child(
            div()
                .px_2()
                .py_1()
                .text_color(rgb(0x8a8f9d))
                .child(
                    "Headset rendering needs a real OpenXR runtime + headset — not verified on this machine."
                        .to_string(),
                ),
        )
    }

    fn cycle_vr_mode(&mut self) {
        let next = match self.editor.vr_panel.mode {
            VrMode::Off => VrMode::MockPreview,
            VrMode::MockPreview => VrMode::Headset,
            VrMode::Headset => VrMode::Off,
        };
        self.editor.vr_panel.set_mode(next);
        self.status = format!("VR mode: {}", next.label());
    }

    fn toggle_vr_enabled(&mut self) {
        let next = !self.editor.vr_panel.enabled;
        self.editor.vr_panel.set_enabled(next);
        self.status = if next {
            "VR enabled — session starts on the next tick".to_string()
        } else {
            "VR disabled — session stops on the next tick".to_string()
        };
    }

    /// One VR lifecycle step, from the shell's tick hooks: the 1 s
    /// live poll (`poll_live_changes`) and the 16 ms Play loop
    /// (`play_tick_elapsed` — so a running session gets frames at
    /// frame rate while playing). The panel decides (mode + enable
    /// checkbox — `can_start`); the session holder in
    /// `EditorState` carries the live session. The decision itself
    /// is the pure `vr_sync_action` table.
    fn sync_vr_session(&mut self) {
        match vr_sync_action(
            self.editor.vr_panel.can_start(),
            self.editor.vr_session_running(),
        ) {
            VrSyncAction::Start => self.start_vr_session(),
            VrSyncAction::Poll => self.poll_vr_session(),
            VrSyncAction::Stop => {
                let (frames, lost) = self
                    .editor
                    .vr_session
                    .as_ref()
                    .map(|s| (s.frames_produced, s.frames_tracking_lost))
                    .unwrap_or((0, 0));
                self.editor.clear_vr_session();
                self.editor.vr_panel.note_stopped(frames, lost);
                self.vr_last_start_error = None;
                self.status = "VR session stopped (VR turned off)".to_string();
            }
            VrSyncAction::Idle => {}
        }
    }

    /// Build + start the session the VR panel asked for. In
    /// Headset mode the renderer's Vulkan handles are installed on
    /// the session first (the mock backend has no Vulkan session
    /// and refuses the install); both installs must happen before
    /// `start()`. A failure is reported on the panel + status line
    /// and no session is stored.
    ///
    /// Stereo submitter (wired 2026-12-04, Phase 2c C2): the
    /// submitter install runs here, after the Vulkan handles,
    /// before `start()` — both installs are refused once the
    /// session is running. The format is the documented default
    /// (`Rgba8UnormSrgb` — see `renderer::stereo`); the runtime's
    /// real swapchain format is not known here and the trait
    /// carries no format, so a wrong format is a caller bug the
    /// HAL cannot detect. The submitter draws the shared
    /// `vr_scene` (synced from the editor scene on every VR poll
    /// tick, head pose applied — see `poll_vr_session`).
    /// Honest limits: no live-headset proof — a Headset session
    /// now starts with handles + submitter installed and poses
    /// flowing, but composition on real hardware still needs
    /// Stanley's headset + OpenXR runtime. Nothing here claims
    /// a headset renders.
    /// Report a VR start failure: always on the panel, on the
    /// shell status line only when the message changed (see
    /// `vr_last_start_error` — a failed start retries every tick).
    fn vr_start_failed(&mut self, message: String) {
        self.editor.vr_panel.note_error(message.clone());
        if self.vr_last_start_error.as_deref() != Some(message.as_str()) {
            self.vr_last_start_error = Some(message.clone());
            self.status = format!("VR start failed: {message}");
        }
    }

    fn start_vr_session(&mut self) {
        let config = match self.editor.vr_panel.to_config() {
            Ok(config) => config,
            Err(e) => {
                self.vr_start_failed(e);
                return;
            }
        };
        let mut session = match vr_xr::session::VrSession::new(config) {
            Ok(session) => session,
            Err(e) => {
                self.vr_start_failed(e.to_string());
                return;
            }
        };
        if self.editor.vr_panel.mode == VrMode::Headset {
            #[cfg(not(target_family = "wasm"))]
            {
                match self.vr_renderer_or_new() {
                    Ok(renderer) => match renderer.vulkan_handles() {
                        Some(handles) => {
                            if let Err(e) = session.install_vulkan_handles(handles) {
                                self.vr_start_failed(format!(
                                    "Vulkan handles rejected: {e}"
                                ));
                                return;
                            }
                            // Stereo submitter: the renderer draws
                            // the shared VR scene into the runtime's
                            // swapchain images (see the doc comment
                            // on `start_vr_session` for the format
                            // caveat). Refused by backends with no
                            // stereo slot (mock) — Headset mode only
                            // reaches here on a real backend.
                            let submitter = renderer::Renderer::stereo_submitter(
                                Arc::clone(&renderer),
                                Arc::clone(&self.vr_scene),
                                renderer::TextureFormat::Rgba8UnormSrgb,
                            );
                            if let Err(e) = session.install_submitter(Box::new(submitter)) {
                                self.vr_start_failed(format!(
                                    "Stereo submitter rejected: {e}"
                                ));
                                return;
                            }
                        }
                        None => {
                            self.vr_start_failed(
                                "renderer is not on Vulkan — VR stereo needs the Vulkan backend"
                                    .to_string(),
                            );
                            return;
                        }
                    },
                    Err(e) => {
                        self.vr_start_failed(e);
                        return;
                    }
                }
            }
            #[cfg(target_family = "wasm")]
            {
                self.vr_start_failed(
                    "Headset mode is not available on wasm (no Vulkan HAL)".to_string(),
                );
                return;
            }
        }
        match session.start() {
            Ok(()) => {
                let name = session.backend_name().to_string();
                self.editor.vr_session = Some(session);
                self.editor.vr_panel.note_started(&name);
                self.vr_last_start_error = None;
                self.status = format!("VR session started ({name})");
            }
            Err(e) => {
                self.vr_start_failed(e.to_string());
            }
        }
    }

    /// The shell-owned VR renderer, creating it on first use.
    /// Creating a renderer enumerates adapters, so this runs at
    /// most once per editor launch (and only when the user starts
    /// a Headset session). Native only.
    #[cfg(not(target_family = "wasm"))]
    fn vr_renderer_or_new(&mut self) -> Result<Arc<renderer::Renderer>, String> {
        if let Some(renderer) = &self.vr_renderer {
            return Ok(renderer.clone());
        }
        match renderer::Renderer::new() {
            Ok(renderer) => {
                let renderer = Arc::new(renderer);
                self.vr_renderer = Some(renderer.clone());
                Ok(renderer)
            }
            Err(e) => Err(format!("renderer could not start: {e}")),
        }
    }

    /// Poll one frame from the running session: sync the shared VR
    /// scene from the editor scene, ask for the next frame, and
    /// apply the head pose to the shared scene (the submitter
    /// draws it on the next submit). A poll error ends the session:
    /// stop + clear + report.
    fn poll_vr_session(&mut self) {
        // Sync the draw scene from the editor scene first, so the
        // submitter always draws the current scene.
        if let Ok(mut scene) = self.vr_scene.lock() {
            *scene = self.editor.scene.clone();
        }
        let Some(session) = self.editor.vr_session.as_mut() else {
            return;
        };
        match session.poll_frame() {
            Ok(Some(_frame)) => {
                // Head pose drives the shared scene's camera (not
                // the editor scene) for the next submit.
                if let Ok(mut scene) = self.vr_scene.lock() {
                    session.apply_to_scene(&mut scene);
                }
            }
            Ok(None) => {}
            Err(e) => {
                let frames = session.frames_produced;
                let lost = session.frames_tracking_lost;
                let message = e.to_string();
                self.editor.clear_vr_session();
                self.editor.vr_panel.note_stopped(frames, lost);
                self.status = format!("VR session ended: {message}");
            }
        }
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
        div().flex().gap_2().h(px(120.0)).px_2().py_1().child(mods)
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

#[cfg(test)]
mod script_draw_overlay_tests {
    use super::{
        bounded_script_draw_commands, script_canvas_point, script_draw_paths,
        visible_script_draw_commands,
    };
    use gpui::{point, px};
    use scripting::ScriptDrawCommand;

    fn marker(x: f32) -> ScriptDrawCommand {
        ScriptDrawCommand::Rect {
            x,
            y: 0.0,
            width: 1.0,
            height: 1.0,
            colour: [1.0; 4],
        }
    }

    #[test]
    fn preview_switches_between_play_and_manual_buffers_without_merging() {
        let manual = [marker(10.0)];
        let play = [marker(20.0), marker(21.0)];

        assert_eq!(
            visible_script_draw_commands(false, &play, &manual),
            &manual,
            "stopped editor keeps the last manual-run preview"
        );
        assert_eq!(
            visible_script_draw_commands(true, &play, &manual),
            &play,
            "scripted Play displays only the session output"
        );
        assert_eq!(
            visible_script_draw_commands(false, &[], &manual),
            &manual,
            "physics-only Play does not replace the manual preview"
        );
    }

    #[test]
    fn play_preview_retains_only_the_bounded_prefix_in_emission_order() {
        let commands = (0..scripting::MAX_SCRIPT_DRAW_COMMANDS + 5)
            .map(|index| marker(index as f32))
            .collect();
        let bounded = bounded_script_draw_commands(commands);

        assert_eq!(bounded.len(), scripting::MAX_SCRIPT_DRAW_COMMANDS);
        assert!(matches!(
            bounded.first(),
            Some(ScriptDrawCommand::Rect { x: 0.0, .. })
        ));
        assert!(matches!(
            bounded.last(),
            Some(ScriptDrawCommand::Rect { x, .. })
                if *x == (scripting::MAX_SCRIPT_DRAW_COMMANDS - 1) as f32
        ));
    }

    #[test]
    fn gpui_paths_keep_mixed_script_command_order_and_linear_colours() {
        let commands = [
            ScriptDrawCommand::Rect {
                x: 10.0,
                y: 20.0,
                width: 30.0,
                height: 40.0,
                colour: [1.0, 0.0, 0.0, 0.5],
            },
            ScriptDrawCommand::Circle {
                x: 24.0,
                y: 28.0,
                radius: 6.0,
                colour: [0.8, 0.2, 0.8, 1.0],
            },
            ScriptDrawCommand::Line {
                from: [1.0, 2.0],
                to: [50.0, 60.0],
                width: 3.0,
                colour: [0.0, 1.0, 0.0, 1.0],
            },
            ScriptDrawCommand::CubicBezier {
                from: [0.0, 0.0],
                control1: [10.0, 0.0],
                control2: [10.0, 10.0],
                to: [20.0, 10.0],
                width: 2.0,
                colour: [1.0, 1.0, 0.0, 1.0],
            },
            ScriptDrawCommand::Rect {
                x: 2.0,
                y: 3.0,
                width: 4.0,
                height: 5.0,
                colour: [0.0, 0.0, 1.0, 1.0],
            },
        ];

        let origin = point(px(100.0), px(200.0));
        let paths = script_draw_paths(&commands, origin).expect("validated shapes tessellate");
        assert_eq!(paths.len(), 5);
        assert_eq!(
            paths
                .iter()
                .map(|(_, colour)| [colour.r, colour.g, colour.b, colour.a])
                .collect::<Vec<_>>(),
            vec![
                [1.0, 0.0, 0.0, 0.5],
                [0.8, 0.2, 0.8, 1.0],
                [0.0, 1.0, 0.0, 1.0],
                [1.0, 1.0, 0.0, 1.0],
                [0.0, 0.0, 1.0, 1.0],
            ]
        );
    }

    #[test]
    fn preview_coordinates_keep_pixel_scale_and_translate_only_to_canvas_origin() {
        let origin = point(px(100.0), px(200.0));
        assert_eq!(
            script_canvas_point(origin, 10.0, 20.0),
            point(px(110.0), px(220.0))
        );
        assert_eq!(
            script_canvas_point(origin, 0.0, 0.0),
            point(px(100.0), px(200.0))
        );
    }
}

#[cfg(test)]
mod chat_input_tests {
    use super::take_chat_input_if_ready;

    #[test]
    fn absent_chat_session_preserves_pending_input() {
        let mut input = "keep this text".to_string();

        assert_eq!(take_chat_input_if_ready(&mut input, false, false), None);
        assert_eq!(input, "keep this text");
    }

    #[test]
    fn session_without_byok_preserves_pending_input() {
        let mut input = "keep this text".to_string();

        assert_eq!(take_chat_input_if_ready(&mut input, true, false), None);
        assert_eq!(input, "keep this text");
    }
}

#[cfg(test)]
mod video_preview_shell_tests {
    use super::{frame_to_gpui_image, resolve_video_path};
    use std::path::Path;
    use video::VideoFrame;

    #[test]
    fn project_relative_preview_paths_resolve_from_project_folder() {
        let resolved = resolve_video_path(
            "media/intro.mp4",
            Path::new("/projects/sample/sample-project.json"),
        );
        assert_eq!(resolved, Path::new("/projects/sample/media/intro.mp4"));

        let absolute = resolve_video_path(
            "/mnt/cutscenes/final.mov",
            Path::new("/projects/sample/sample-project.json"),
        );
        assert_eq!(absolute, Path::new("/mnt/cutscenes/final.mov"));
    }

    #[test]
    fn decoded_rgba_frame_uses_gpui_bgra_channel_order() {
        let frame = VideoFrame {
            rgba: vec![255, 20, 10, 255, 1, 2, 3, 128],
            width: 2,
            height: 1,
            timestamp_secs: 0.0,
        };
        let image = frame_to_gpui_image(&frame).expect("well-formed frame becomes an image");
        assert_eq!(image.size(0).width.0, 2);
        assert_eq!(image.size(0).height.0, 1);
        assert_eq!(
            image.as_bytes(0).unwrap(),
            &[10, 20, 255, 255, 3, 2, 1, 128]
        );
    }

    #[test]
    fn malformed_decoded_frame_is_not_rendered() {
        let frame = VideoFrame {
            rgba: vec![1, 2, 3, 4],
            width: 2,
            height: 1,
            timestamp_secs: 0.0,
        };
        assert!(frame_to_gpui_image(&frame).is_none());
    }
}

#[cfg(test)]
mod phase2b_shell_tests {
    // NOTE (2026-12-04): the `EditorView`-level tests for Play
    // pause/resume + scene restore, the stopped-viewport
    // generation, and the live-poll glue were written first
    // against `gpui::TestAppContext` — but that type is only
    // exported when gpui is built with the `test-support`
    // feature, which `crates/editor/Cargo.toml` (not owned by
    // this task) does not enable, and `App::new_app` is
    // `pub(crate)` in gpui, so no `EditorView` can be built in
    // a downstream test at all without it. Those behaviours are
    // therefore covered here at the layer that CAN be tested
    // without a view: the pure helpers the shell delegates to,
    // plus the exact persistence round-trips the shell's
    // save/load wrappers call (`BindingsMenuState` +
    // `Project` JSON, `ScriptPanelState` watches +
    // `Project::script_watches`). The view-level glue itself
    // (start/stop/pause wiring, generation bumps, poll loop)
    // is NOT verified by tests — it needs the Cargo.toml
    // one-liner (gpui `test-support` in dev-dependencies) or a
    // real GPUI run. See the final report.
    use super::{
        chat_key_action, max_obj_suffix, next_obj_id, obj_counter_for, scan_asset_mtimes,
        stopped_scene_signature, ticks_for_elapsed, ChatKeyAction,
    };
    use engine_core::{example_scene, GameObject, Project, Scene};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn tmp_dir(name: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "stanbeyond-shell-2b-{name}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn scene_with_ids(ids: &[&str]) -> Scene {
        let mut scene = example_scene();
        for id in ids {
            scene
                .objects
                .push(GameObject::sprite_2d(id, &format!("Obj {id}"), "sprites/x.png"));
        }
        scene
    }

    #[test]
    fn obj_ids_skip_loaded_suffixes_and_never_collide() {
        let scene = scene_with_ids(&["obj-101", "obj-102", "obj-105"]);
        assert_eq!(max_obj_suffix(&scene), 105);
        assert_eq!(obj_counter_for(&scene), 105);
        let (id, counter) = next_obj_id(&scene, 100);
        assert_eq!(id, "obj-106");
        assert_eq!(counter, 106);
        // A hand-made id at the next number is skipped, not
        // overwritten.
        let scene2 = scene_with_ids(&["obj-101", "obj-106"]);
        let (id, _) = next_obj_id(&scene2, 100);
        assert_eq!(id, "obj-107");
        // Gaps do not matter; only the max suffix + existence.
        let mut scene3 = scene_with_ids(&["obj-101", "obj-106"]);
        scene3.objects.push(GameObject::sprite_2d(
            "obj-200",
            "Far",
            "sprites/x.png",
        ));
        assert_eq!(next_obj_id(&scene3, 100).0, "obj-201");
        // No obj-N ids at all: the historical floor starts at 101.
        let empty = example_scene();
        assert_eq!(max_obj_suffix(&empty), 0);
        assert_eq!(next_obj_id(&empty, 100).0, "obj-101");
    }

    #[test]
    fn elapsed_ticks_follow_simulated_time_not_timer_fires() {
        let tick = 1.0 / 60.0;
        assert_eq!(ticks_for_elapsed(0.0, tick), (1, 0.0));
        // Two half-ticks make exactly one tick (the f32
        // nearest-tick tolerance matters here).
        let (t0, left) = ticks_for_elapsed(0.0, tick / 2.0);
        assert_eq!(t0, 0);
        assert!(left > 0.0);
        assert_eq!(ticks_for_elapsed(left, tick / 2.0), (1, 0.0));
        // A slow timer fire steps all the time that passed.
        assert_eq!(ticks_for_elapsed(0.0, tick * 3.0).0, 3);
        // A stall is capped and the backlog dropped, not banked.
        assert_eq!(ticks_for_elapsed(0.0, 1.0), (10, 0.0));
        // Invalid elapsed time steps nothing.
        assert_eq!(ticks_for_elapsed(0.0, 0.0), (0, 0.0));
        assert_eq!(ticks_for_elapsed(0.0, f32::NAN), (0, 0.0));
    }

    #[test]
    fn chat_key_shift_enter_is_a_newline_enter_sends() {
        assert_eq!(chat_key_action("enter", false, None), ChatKeyAction::Send);
        assert_eq!(
            chat_key_action("enter", true, None),
            ChatKeyAction::Newline
        );
        assert_eq!(
            chat_key_action("backspace", false, None),
            ChatKeyAction::Backspace
        );
        assert_eq!(
            chat_key_action("a", false, Some("a")),
            ChatKeyAction::Insert("a".to_string())
        );
        assert_eq!(
            chat_key_action("a", true, Some("A")),
            ChatKeyAction::Insert("A".to_string())
        );
        assert_eq!(chat_key_action("f1", false, None), ChatKeyAction::Ignore);
    }

    #[test]
    fn stopped_signature_changes_only_when_scene_or_orbit_changes() {
        let scene = example_scene();
        let sig = stopped_scene_signature(&scene, 0.0, 0.0, 10.0);
        assert_eq!(stopped_scene_signature(&scene, 0.0, 0.0, 10.0), sig);
        assert_ne!(stopped_scene_signature(&scene, 15.0, 0.0, 10.0), sig);
        assert_ne!(stopped_scene_signature(&scene, 0.0, 0.0, 12.0), sig);
        let mut moved = scene.clone();
        moved.objects[0].position.x += 1.0;
        assert_ne!(stopped_scene_signature(&moved, 0.0, 0.0, 10.0), sig);
    }

    #[test]
    fn asset_scan_watches_images_and_models_only() {
        let dir = tmp_dir("assets");
        let assets = dir.join("assets");
        std::fs::create_dir_all(&assets).unwrap();
        std::fs::write(assets.join("hero.png"), [137u8, 80, 78, 71]).unwrap();
        std::fs::write(assets.join("notes.txt"), "not an asset").unwrap();
        std::fs::write(assets.join("model.glb"), b"glTF").unwrap();
        let snap = scan_asset_mtimes(&assets);
        assert_eq!(snap.len(), 2);
        assert!(snap.contains_key(&assets.join("hero.png")));
        assert!(snap.contains_key(&assets.join("model.glb")));
        assert!(!snap.contains_key(&assets.join("notes.txt")));
        // A changed file has a different stamp.
        std::thread::sleep(std::time::Duration::from_millis(5));
        std::fs::write(assets.join("hero.png"), [137u8, 80, 78, 71, 1, 2, 3]).unwrap();
        let snap2 = scan_asset_mtimes(&assets);
        assert_ne!(snap.get(&assets.join("hero.png")), snap2.get(&assets.join("hero.png")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bindings_remap_round_trips_through_project_json() {
        // The exact path the shell's save/load wrappers call:
        // menu -> Project.input_bindings -> JSON -> Project ->
        // menu. (The wrappers themselves need an EditorView,
        // which cannot be built in a test without the gpui
        // `test-support` feature — see the module note.)
        use crate::bindings::BindingsMenuState;
        let mut menu = BindingsMenuState::from_project_desktop(&Project::new("Test"));
        assert!(menu.start_remap("jump"));
        menu.capture_input(input::InputCode::Key("J".into()));
        let mut project = Project::new("Test");
        menu.save_to_project(&mut project);
        let json = project.to_json().unwrap();
        assert!(json.contains("\"J\""));
        let loaded = Project::from_json(&json).unwrap();
        let back = BindingsMenuState::from_map(loaded.input_bindings);
        assert_eq!(
            back.bindings_for("jump")
                .iter()
                .map(|b| b.input.clone())
                .collect::<Vec<_>>(),
            vec![input::InputCode::Key("J".into())]
        );
    }

    #[test]
    fn watches_round_trip_through_project_json() {
        // Same path as the shell's save/load for watches:
        // panel -> Project.script_watches -> JSON -> Project ->
        // panel. The `script_watches` field name is the exact
        // engine-core schema name.
        use crate::script_panel::ScriptPanelState;
        let dir = tmp_dir("watches");
        let mut panel = ScriptPanelState::new(&dir);
        panel.add_watch("score");
        panel.add_watch("player.health");
        let mut project = Project::new("Test");
        project.script_watches = panel.watches_snapshot();
        let json = project.to_json().unwrap();
        assert!(json.contains("script_watches"));
        let loaded = Project::from_json(&json).unwrap();
        let mut panel2 = ScriptPanelState::new(&dir);
        panel2.restore_watches(loaded.script_watches);
        assert_eq!(panel2.watches(), &["score", "player.health"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn breakpoints_and_watches_share_one_project_file() {
        // save_project writes both maps into the same Project;
        // a load must not clobber one with the other.
        use crate::script_panel::ScriptPanelState;
        let dir = tmp_dir("both");
        let mut panel = ScriptPanelState::new(&dir);
        panel.toggle_breakpoint("main.lua", 3);
        panel.add_watch("score");
        let mut project = Project::new("Test");
        project.script_breakpoints = panel.breakpoints_snapshot();
        project.script_watches = panel.watches_snapshot();
        let json = project.to_json().unwrap();
        let loaded = Project::from_json(&json).unwrap();
        assert!(loaded.script_breakpoints["main.lua"].contains(&3));
        assert_eq!(loaded.script_watches, vec!["score"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod phase2c_shell_tests {
    use super::{
        next_panel_index, panel_picker_label, version_store_paths, vr_sync_action,
        VrSyncAction, PANEL_PICKER_ENTRIES,
    };
    use std::path::PathBuf;

    #[test]
    fn picker_cycles_all_sixteen_panels_and_wraps() {
        assert_eq!(PANEL_PICKER_ENTRIES.len(), 16);
        assert_eq!(panel_picker_label(0), "Versioning");
        assert_eq!(panel_picker_label(13), "Build Presets");
        assert_eq!(panel_picker_label(14), "Mod Browser");
        assert_eq!(panel_picker_label(15), "VR / XR");
        assert_eq!(panel_picker_label(99), "Versioning", "out of range falls back");
        let mut index = 0;
        for _ in 0..PANEL_PICKER_ENTRIES.len() {
            index = next_panel_index(index);
        }
        assert_eq!(index, 0, "a full cycle wraps back to the first panel");
        assert_eq!(next_panel_index(15), 0);
        assert_eq!(next_panel_index(5), 6);
    }

    #[test]
    fn vr_sync_action_truth_table() {
        // Panel wants a session, none runs -> start it.
        assert_eq!(vr_sync_action(true, false), VrSyncAction::Start);
        // Panel wants it and one runs -> poll a frame.
        assert_eq!(vr_sync_action(true, true), VrSyncAction::Poll);
        // Panel no longer wants it but one runs -> stop it.
        assert_eq!(vr_sync_action(false, true), VrSyncAction::Stop);
        // Nothing wanted, nothing running -> idle.
        assert_eq!(vr_sync_action(false, false), VrSyncAction::Idle);
    }

    #[test]
    fn version_store_paths_split_dir_and_file() {
        let (dir, file) = version_store_paths(&PathBuf::from("/games/mine/project.json"));
        assert_eq!(dir, PathBuf::from("/games/mine"));
        assert_eq!(file, "project.json");
        let (dir, file) = version_store_paths(&PathBuf::from("stanbeyond-project.json"));
        assert_eq!(dir, PathBuf::from("."));
        assert_eq!(file, "stanbeyond-project.json");
    }

    #[test]
    fn panel_picker_ids_are_unique() {
        let mut ids: Vec<&str> = PANEL_PICKER_ENTRIES.iter().map(|(id, _)| *id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(
            ids.len(),
            PANEL_PICKER_ENTRIES.len(),
            "duplicate picker id would render two panels under one element id"
        );
    }
}
