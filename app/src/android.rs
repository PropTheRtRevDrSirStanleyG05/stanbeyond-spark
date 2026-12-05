//! Android entry point — NativeActivity glue (v0.1).
//!
//! Only compiled on Android (`#[cfg(target_os = "android")]` in
//! `lib.rs`). The APK's manifest names
//! `android.app.NativeActivity`, which looks up
//! `ANativeActivity_onCreate` in the `.so`; that symbol comes from
//! the `android-activity` crate (MIT OR Apache-2.0), whose glue
//! spawns a thread running our [`android_main`] below. Without this
//! module the `.so` exported no entry point at all and the app
//! crashed on launch.
//!
//! What `android_main` does:
//! * owns one [`EditorState`] — the saved project from internal
//!   storage when one exists, else the example scene — one shared
//!   [`editor::ChatSession`] and one [`AndroidUiState`] — the
//!   full-wgpu Android UI, no GPUI on Android;
//! * polls lifecycle, touch and key events; the chat uses the shared
//!   session for BYOK sends, unchecked balance review and gated apply;
//! * persists the project JSON to internal storage on `Pause` and
//!   on `SaveState` (and into the OS saved-state slot on
//!   `SaveState`, restored from the `Resume` loader when present);
//! * on window/redraw/resize/input renders one frame through the
//!   real wgpu pipeline and presents it to the `ANativeWindow`
//!   surface (`render_frame` below): the surface is created from
//!   the window when it appears (`renderer::create_presenter`),
//!   reconfigured on resize, dropped on window loss, and recreated
//!   for the next window. A failed present drops the surface so the
//!   next frame recreates it; a failed render is logged, never
//!   fatal — the event loop keeps running so a later frame can
//!   retry.
//!
//! Honest limit (v0.1): the present path is implemented and
//! compile-checked for Android, and proven end-to-end on a real
//! X11 window under Xvfb (renderer tests) — but no Android device
//! or emulator exists in this VM, so the APK itself is still
//! launch-untested. Stanley's phone is the test.

use android_activity::{
    input::{InputEvent, KeyAction, KeyMapChar, Keycode, MotionAction},
    AndroidApp, InputStatus, MainEvent, PollEvent,
};
use editor::{android_ui::AndroidUiState, ChatSession, EditorState};
use engine_core::Project;
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Pixels per dp at this density, from the config dpi
/// (160 dpi = 1.0). `None` (density unknown) falls back to 1.0.
fn density_factor(dpi: Option<u32>) -> f32 {
    dpi.map(|d| d as f32 / 160.0).unwrap_or(1.0)
}

/// Current window size (px) + density factor, or `None` when there
/// is no window yet (between `TerminateWindow` and the next
/// `InitWindow`) or the size is not usable.
fn window_geometry(app: &AndroidApp) -> Option<(f32, f32, f32)> {
    let window = app.native_window()?;
    let (w, h) = (window.width(), window.height());
    if w <= 0 || h <= 0 {
        return None;
    }
    let density = density_factor(app.config().copy().density());
    Some((w as f32, h as f32, density))
}

/// Render one frame for the current window and present it:
/// (re)build the UI layout when the size/density changed, lazily
/// initialise the wgpu renderer and the surface, and render scene +
/// UI chrome straight into the swapchain. Window loss drops the
/// surface immediately — it must never outlive the `ANativeWindow`.
/// A failed surface creation, resize or present is logged, never
/// fatal — the event loop keeps running so a later frame can retry;
/// a failed present also drops the surface, forcing recreation on
/// the next frame.
#[cfg(feature = "android-ui")]
fn render_frame(
    app: &AndroidApp,
    ui: &mut Option<AndroidUiState>,
    editor: &mut EditorState,
    chat: Option<&ChatSession>,
    chat_status: &str,
    renderer: &mut Option<renderer::Renderer>,
    presenter: &mut Option<renderer::Presenter>,
) {
    let Some(window) = app.native_window() else {
        // No window (between TerminateWindow and the next
        // InitWindow): drop the surface now — it must not outlive
        // the ANativeWindow.
        if presenter.is_some() {
            eprintln!("stanbeyond-engine: window lost, dropping presenter");
            *presenter = None;
        }
        return;
    };
    let (w, h) = (window.width(), window.height());
    if w <= 0 || h <= 0 {
        return;
    }
    let density = density_factor(app.config().copy().density());
    let (w, h) = (w as f32, h as f32);
    let size_changed = match ui.as_ref() {
        Some(u) => u.layout.screen_w != w || u.layout.screen_h != h || u.layout.density != density,
        None => true,
    };
    if size_changed {
        if let Some(existing) = ui.as_mut() {
            existing.layout = editor::AndroidLayout::compute(w, h, density);
        } else {
            let mut fresh = AndroidUiState::new(w, h, density);
            fresh.set_chat_status(chat_status);
            *ui = Some(fresh);
        }
        eprintln!("stanbeyond-engine: window {w}x{h} px, density {density}");
    }
    let Some(ui) = ui.as_mut() else {
        return;
    };
    if renderer.is_none() {
        match renderer::Renderer::new() {
            Ok(r) => {
                eprintln!("stanbeyond-engine: wgpu adapter: {:?}", r.adapter_info());
                *renderer = Some(r);
            }
            Err(e) => {
                eprintln!("stanbeyond-engine: wgpu init failed: {e:#}");
                return;
            }
        }
    }
    let Some(renderer) = renderer.as_mut() else {
        return;
    };
    // (Re)create the surface when the window is (re)available.
    if presenter.is_none() {
        // The raw handle is built straight from the NativeWindow
        // pointer: android-activity's ndk is built without its
        // `rwh_06` feature, so `NativeWindow` has no
        // `HasWindowHandle` impl in this build and `ptr()` (public,
        // valid while the NativeWindow lives) is the way in. The
        // Presenter's safety contract (dropped on window loss,
        // before the ANativeWindow is destroyed) is what keeps the
        // pointer valid for the surface's lifetime.
        let raw_window = RawWindowHandle::AndroidNdk(
            raw_window_handle::AndroidNdkWindowHandle::new(window.ptr().cast()),
        );
        // ndk's NativeWindow has no HasDisplayHandle impl; the
        // Android display handle is empty by construction.
        let raw_display = RawDisplayHandle::Android(raw_window_handle::AndroidDisplayHandle::new());
        // SAFETY: `raw_window` comes from the current Android NativeWindow.
        // The event loop drops the presenter synchronously on TerminateWindow
        // and before android_main returns, before the activity destroys that
        // ANativeWindow. The Android display handle has no borrowed object.
        match unsafe { renderer.create_presenter(raw_window, raw_display, w as u32, h as u32) } {
            Ok(p) => {
                eprintln!(
                    "stanbeyond-engine: surface created ({:?}, {}x{})",
                    p.format(),
                    p.size().0,
                    p.size().1
                );
                *presenter = Some(p);
            }
            Err(e) => {
                eprintln!("stanbeyond-engine: surface creation failed: {e:#}");
                return;
            }
        }
    }
    // Scope the &mut Presenter borrow so the slot can be cleared
    // afterwards when the surface must be dropped.
    let mut drop_presenter = false;
    {
        let Some(p) = presenter.as_mut() else {
            return;
        };
        if size_changed {
            if let Err(e) = renderer.resize_presenter(p, w as u32, h as u32) {
                eprintln!("stanbeyond-engine: surface resize failed: {e:#}; dropping presenter");
                drop_presenter = true;
            }
        }
        if !drop_presenter {
            match editor::android_ui::present_android_frame_with_chat(renderer, p, ui, editor, chat)
            {
                Ok(true) => eprintln!(
                    "stanbeyond-engine: frame presented ({} presents)",
                    p.presents()
                ),
                Ok(false) => {
                    eprintln!("stanbeyond-engine: frame skipped (surface timeout/occluded)")
                }
                Err(e) => {
                    eprintln!("stanbeyond-engine: frame present failed: {e:#}; dropping presenter");
                    drop_presenter = true;
                }
            }
        }
    }
    if drop_presenter {
        *presenter = None;
    }
}

/// Without the `android-ui` feature there is no frame renderer to
/// call; the event loop still runs (touches still dispatch into the
/// editor state) and the window size is still tracked. The
/// presenter slot is unused (no surface is ever created).
#[cfg(not(feature = "android-ui"))]
fn render_frame(
    app: &AndroidApp,
    ui: &mut Option<AndroidUiState>,
    _editor: &mut EditorState,
    _chat: Option<&ChatSession>,
    chat_status: &str,
    _renderer: &mut Option<renderer::Renderer>,
    _presenter: &mut Option<renderer::Presenter>,
) {
    let Some((w, h, density)) = window_geometry(app) else {
        return;
    };
    let size_changed = match ui.as_ref() {
        Some(u) => u.layout.screen_w != w || u.layout.screen_h != h || u.layout.density != density,
        None => true,
    };
    if size_changed {
        if let Some(existing) = ui.as_mut() {
            existing.layout = editor::AndroidLayout::compute(w, h, density);
        } else {
            let mut fresh = AndroidUiState::new(w, h, density);
            fresh.set_chat_status(chat_status);
            *ui = Some(fresh);
        }
        eprintln!(
            "stanbeyond-engine: window {w}x{h} px, density {density} (frame render off: built without the android-ui feature)"
        );
    }
}

/// Drain the pending input events; on a touch-down, dispatch the
/// first pointer's position into the Android UI and report whether
/// anything was tapped (a tap means the frame needs re-rendering).
fn drain_input(
    app: &AndroidApp,
    ui: &mut Option<AndroidUiState>,
    editor: &mut EditorState,
    chat: &mut Option<ChatSession>,
) -> bool {
    let mut changed = false;
    match app.input_events_iter() {
        Ok(mut iter) => {
            while iter.next(|event| match event {
                InputEvent::MotionEvent(ev) => {
                    if matches!(ev.action(), MotionAction::Down | MotionAction::PointerDown) {
                        if let Some(p) = ev.pointers().next() {
                            if let Some(screen) = ui.as_mut() {
                                let was_focused = screen.chat_input_focused();
                                let outcome = if let Some(session) = chat.as_mut() {
                                    editor::android_ui::handle_tap_with_chat(
                                        screen,
                                        editor,
                                        session,
                                        p.x(),
                                        p.y(),
                                    )
                                } else if screen.panel == editor::AndroidPanel::Chat
                                    && screen.layout.chat_input_rect().contains(p.x(), p.y())
                                {
                                    screen.focus_chat_input();
                                    editor::TapOutcome::ChatInputFocused
                                } else if screen.panel == editor::AndroidPanel::Chat
                                    && screen.layout.chat_send_rect().contains(p.x(), p.y())
                                {
                                    screen.blur_chat_input();
                                    editor::TapOutcome::ChatSendRequested
                                } else {
                                    editor::android_ui::handle_tap(screen, editor, p.x(), p.y())
                                };
                                match outcome {
                                    editor::TapOutcome::ChatInputFocused => {
                                        app.show_soft_input(true);
                                    }
                                    editor::TapOutcome::ChatSendRequested => {
                                        app.hide_soft_input(false);
                                        dispatch_chat_send(screen, editor, chat);
                                        if screen.chat_input_focused() {
                                            app.show_soft_input(true);
                                        }
                                    }
                                    editor::TapOutcome::PanelSwitched(_) if was_focused => {
                                        app.hide_soft_input(false);
                                    }
                                    _ => {}
                                }
                                eprintln!(
                                    "stanbeyond-engine: tap ({}, {}) -> {outcome:?}",
                                    p.x(),
                                    p.y()
                                );
                                changed = true;
                            }
                        }
                        InputStatus::Handled
                    } else {
                        InputStatus::Unhandled
                    }
                }
                InputEvent::KeyEvent(ev) => {
                    let Some(screen) = ui.as_mut() else {
                        return InputStatus::Unhandled;
                    };
                    if ev.action() != KeyAction::Down || !screen.chat_input_focused() {
                        return InputStatus::Unhandled;
                    }
                    match ev.key_code() {
                        Keycode::Del => {
                            screen.backspace_chat_input();
                            changed = true;
                            InputStatus::Handled
                        }
                        Keycode::Enter => {
                            dispatch_chat_send(screen, editor, chat);
                            if screen.chat_input_focused() {
                                app.show_soft_input(true);
                            } else {
                                app.hide_soft_input(false);
                            }
                            changed = true;
                            InputStatus::Handled
                        }
                        Keycode::Back => {
                            screen.blur_chat_input();
                            app.hide_soft_input(false);
                            changed = true;
                            InputStatus::Handled
                        }
                        key => match app
                            .device_key_character_map(ev.device_id())
                            .and_then(|map| map.get(key, ev.meta_state()))
                        {
                            Ok(
                                KeyMapChar::Unicode(character)
                                | KeyMapChar::CombiningAccent(character),
                            ) if !character.is_control() => {
                                screen.push_chat_input(&character.to_string());
                                changed = true;
                                InputStatus::Handled
                            }
                            _ => InputStatus::Unhandled,
                        },
                    }
                }
                _ => InputStatus::Unhandled,
            }) {}
        }
        Err(e) => eprintln!("stanbeyond-engine: input iterator failed: {e}"),
    }
    changed
}

/// Submit the current chat draft through the shared session. Errors
/// stay visible in the panel and preserve the draft for correction.
fn dispatch_chat_send(
    ui: &mut AndroidUiState,
    editor: &mut EditorState,
    chat: &mut Option<ChatSession>,
) {
    if let Some(session) = chat.as_mut() {
        let outcome = editor::android_ui::send_chat_with_session(ui, editor, session);
        eprintln!("stanbeyond-engine: chat send -> {outcome:?}");
    } else {
        ui.set_chat_status("Chat session is unavailable.");
        ui.focus_chat_input();
    }
}

/// Mirror desktop startup: BYOK is optional, MCP starts in-process,
/// both AI gates are synchronized from the editor, and playtests use
/// the app's real physics stepper.
fn initialize_chat(editor: &EditorState) -> (Option<ChatSession>, String) {
    let byok_config = match std::env::var(byok::ENV_BASE_URL) {
        Ok(value) if !value.trim().is_empty() => Some(byok::ByokConfig::from_env()),
        _ => None,
    };
    match ChatSession::new(byok_config) {
        Ok(mut session) => {
            session.attach_physics_stepper(crate::real_physics_stepper());
            session.set_ai_assist(&editor.ai_assist);
            let byok_status = if session.has_byok() {
                "BYOK configured"
            } else {
                "BYOK not configured (set STANBEYOND_BYOK_BASE_URL)"
            };
            let mcp_status = if session.mcp_connected() {
                format!(
                    "MCP connected ({} tools, live physics)",
                    session.mcp_tools().len()
                )
            } else {
                "MCP handshake failed (chat still works without tools)".to_string()
            };
            (Some(session), format!("{mcp_status} • {byok_status}"))
        }
        Err(error) => (
            None,
            format!("Chat session failed to start: {error} (MCP unavailable)"),
        ),
    }
}

/// Project JSON file name in the app's internal storage
/// (`AndroidApp::internal_data_path()`).
pub const ANDROID_PROJECT_FILE: &str = "stanbeyond-project.json";

/// Internal-storage path for the project file, or `None` when the
/// app reports no internal data dir.
pub fn android_project_path(app: &AndroidApp) -> Option<PathBuf> {
    app.internal_data_path()
        .map(|dir| dir.join(ANDROID_PROJECT_FILE))
}

/// Build the `Project` the editor currently holds: the scene plus
/// the script panel's breakpoints and watches. (Bindings are not
/// included: Android has no `BindingsMenuState` of its own — the
/// bindings panel edits the project directly through the shell.)
pub fn project_from_editor(editor: &EditorState) -> Project {
    let mut project = Project::new(&editor.scene.name);
    project.scenes = vec![editor.scene.clone()];
    project.script_breakpoints = editor.scripts_panel.breakpoints_snapshot();
    project.script_watches = editor.scripts_panel.watches_snapshot();
    project
}

/// Rebuild an `EditorState` from a loaded project (first scene),
/// restoring breakpoints + watches into the script panel. A project
/// with no scenes yields the example scene.
pub fn editor_from_project(project: Project) -> EditorState {
    let scene = project
        .scenes
        .into_iter()
        .next()
        .unwrap_or_else(engine_core::example_scene);
    let mut editor = EditorState::new(scene);
    editor
        .scripts_panel
        .restore_breakpoints(project.script_breakpoints);
    editor
        .scripts_panel
        .restore_watches(project.script_watches);
    editor
}

/// Serialise the editor's project to JSON. Pure (no fs) so the
/// `SaveState` arm can hand the same bytes to the OS saved-state
/// slot as well as to the file.
pub fn project_json(editor: &EditorState) -> Result<String, String> {
    project_from_editor(editor)
        .to_json()
        .map_err(|e| e.to_string())
}

/// Save the editor's project as JSON to `path` (creating parent
/// dirs). Pure fs + serde — host-testable in shape; the module is
/// only compiled for Android, so these tests run under an
/// Android-target `cargo check` / test build, not on the host.
pub fn save_project_to_path(editor: &EditorState, path: &Path) -> Result<(), String> {
    let json = project_json(editor)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(path, json).map_err(|e| e.to_string())
}

/// Parse project JSON bytes. Returns `None` for bad JSON — callers
/// fall back to the example scene.
pub fn project_from_json(bytes: &[u8]) -> Option<Project> {
    let text = std::str::from_utf8(bytes).ok()?;
    Project::from_json(text).ok()
}

/// Load a project JSON from `path`. `None` when the file is missing
/// or unparseable — callers fall back to the example scene.
pub fn load_project_from_path(path: &Path) -> Option<Project> {
    let bytes = std::fs::read(path).ok()?;
    project_from_json(&bytes)
}

/// The NativeActivity main-loop thread entry point, spawned by the
/// `android-activity` glue from `ANativeActivity_onCreate`.
/// Signature + `#[unsafe(no_mangle)]` are exactly what the glue
/// declares (`extern "Rust" fn android_main(app: AndroidApp)`).
///
/// Returns when the activity is destroyed. Project persistence
/// (v0.1.1): the project JSON is loaded from internal storage on
/// start (example scene when nothing is saved), written back to
/// internal storage on `Pause` and on `SaveState`, and also handed
/// to the OS saved-state slot on `SaveState` (restored from the
/// `Resume` loader when present, so a process kill + resume keeps
/// the project even if the file write raced it).
#[unsafe(no_mangle)]
pub fn android_main(app: AndroidApp) {
    eprintln!("stanbeyond-engine: android_main started (STANBEYOND Spark v0.1)");
    // Load the saved project when one exists; fall back to the
    // example scene when nothing is saved (or the file is bad).
    let project_path = android_project_path(&app);
    let mut editor = match project_path
        .as_ref()
        .and_then(|p| load_project_from_path(p))
    {
        Some(project) => {
            eprintln!("stanbeyond-engine: loaded saved project from internal storage");
            editor_from_project(project)
        }
        None => EditorState::new(engine_core::example_scene()),
    };
    let (mut chat, chat_status) = initialize_chat(&editor);
    eprintln!("stanbeyond-engine: {chat_status}");
    let mut ui: Option<AndroidUiState> = None;
    let mut renderer: Option<renderer::Renderer> = None;
    // Declared after `renderer` so it drops first: the surface must
    // be destroyed before the renderer (and before the window, which
    // the activity destroys after this function returns).
    let mut presenter: Option<renderer::Presenter> = None;
    let mut destroyed = false;
    let mut needs_render = false;

    while !destroyed {
        app.poll_events(Some(Duration::from_millis(16)), |event| match event {
            PollEvent::Main(MainEvent::Destroy) => {
                eprintln!("stanbeyond-engine: activity destroyed");
                destroyed = true;
            }
            PollEvent::Main(MainEvent::TerminateWindow { .. }) => {
                // The ANativeWindow is going away: drop the surface
                // now, not lazily on the next render — it must never
                // outlive the window.
                if presenter.is_some() {
                    eprintln!("stanbeyond-engine: window terminated, dropping presenter");
                    presenter = None;
                }
            }
            PollEvent::Main(MainEvent::Pause) => {
                // The app is going to the background: persist now —
                // the process may be killed before it resumes.
                if let Some(path) = &project_path {
                    match save_project_to_path(&editor, path) {
                        Ok(()) => {
                            eprintln!("stanbeyond-engine: project saved on pause")
                        }
                        Err(e) => {
                            eprintln!("stanbeyond-engine: save on pause failed: {e}")
                        }
                    }
                }
            }
            PollEvent::Main(MainEvent::SaveState { saver, .. }) => {
                // Belt + braces: the OS saved-state slot (handed
                // back on the next Resume) AND the internal-storage
                // file. Either one alone restores the project.
                match project_json(&editor) {
                    Ok(json) => {
                        saver.store(json.as_bytes());
                        if let Some(path) = &project_path {
                            if let Err(e) = std::fs::write(path, &json) {
                                eprintln!(
                                    "stanbeyond-engine: save-state file write failed: {e}"
                                );
                            }
                        }
                        eprintln!("stanbeyond-engine: project saved to state slot");
                    }
                    Err(e) => {
                        eprintln!("stanbeyond-engine: save-state serialise failed: {e}")
                    }
                }
            }
            PollEvent::Main(MainEvent::InitWindow { .. })
            | PollEvent::Main(MainEvent::WindowResized { .. })
            | PollEvent::Main(MainEvent::ContentRectChanged { .. })
            | PollEvent::Main(MainEvent::RedrawNeeded { .. }) => {
                needs_render = true;
            }
            PollEvent::Main(MainEvent::Resume { loader, .. }) => {
                // Prefer the OS saved-state slot (freshest — it was
                // written at SaveState); fall back to the file, then
                // to the editor already in memory.
                if let Some(bytes) = loader.load() {
                    if let Some(project) = project_from_json(&bytes) {
                        eprintln!(
                            "stanbeyond-engine: restored project from saved state"
                        );
                        editor = editor_from_project(project);
                    }
                }
                needs_render = true;
            }
            PollEvent::Main(MainEvent::InputAvailable) => {
                if drain_input(&app, &mut ui, &mut editor, &mut chat) {
                    needs_render = true;
                }
            }
            PollEvent::Main(_) => {}
            PollEvent::Wake | PollEvent::Timeout => {}
            // PollEvent is #[non_exhaustive]: future variants
            // must not break this loop.
            _ => {}
        });
        if destroyed {
            break;
        }
        if needs_render {
            needs_render = false;
            render_frame(
                &app,
                &mut ui,
                &mut editor,
                chat.as_ref(),
                &chat_status,
                &mut renderer,
                &mut presenter,
            );
        }
    }
    eprintln!("stanbeyond-engine: android_main exiting");
}

#[cfg(test)]
mod android_persistence_tests {
    use super::{
        editor_from_project, load_project_from_path, project_from_editor, project_from_json,
        project_json, save_project_to_path, ANDROID_PROJECT_FILE,
    };
    use editor::EditorState;
    use engine_core::{example_scene, GameObject, Project};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn tmp_dir(name: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "stanbeyond-android-2b-{name}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn project_round_trips_through_internal_storage_path() {
        let dir = tmp_dir("round-trip");
        let path = dir.join(ANDROID_PROJECT_FILE);
        let mut editor = EditorState::new(example_scene());
        // A moved object + a breakpoint + a watch must survive.
        editor.scene.objects[0].position.x = 9.0;
        assert!(editor
            .scripts_panel
            .toggle_breakpoint("main.lua", 3));
        editor.scripts_panel.add_watch("score");
        save_project_to_path(&editor, &path).unwrap();
        assert!(path.exists());
        let loaded = load_project_from_path(&path).expect("saved project parses");
        let restored = editor_from_project(loaded);
        assert_eq!(restored.scene.objects[0].position.x, 9.0);
        assert!(restored
            .scripts_panel
            .breakpoints_for("main.lua")
            .contains(&3));
        assert_eq!(restored.scripts_panel.watches(), &["score"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_falls_back_when_nothing_is_saved_or_the_file_is_bad() {
        let dir = tmp_dir("fallback");
        let missing = dir.join(ANDROID_PROJECT_FILE);
        assert!(load_project_from_path(&missing).is_none());
        let bad = dir.join("bad.json");
        std::fs::write(&bad, "{not json").unwrap();
        assert!(load_project_from_path(&bad).is_none());
        assert!(project_from_json(b"{not json").is_none());
        assert!(project_from_json(b"").is_none());
        // A project with no scenes still yields the example scene.
        let mut project = Project::new("Empty");
        project.scenes = Vec::new();
        let editor = editor_from_project(project);
        assert_eq!(editor.scene.name, example_scene().name);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn project_json_matches_the_saved_file_bytes() {
        let dir = tmp_dir("json");
        let path = dir.join(ANDROID_PROJECT_FILE);
        let mut editor = EditorState::new(example_scene());
        editor.scene.objects.push(GameObject::sprite_2d(
            "obj-201",
            "Added on Android",
            "sprites/x.png",
        ));
        let json = project_json(&editor).unwrap();
        save_project_to_path(&editor, &path).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), json);
        // The same bytes parse back (the SaveState-slot path).
        let project = project_from_json(json.as_bytes()).expect("json parses");
        assert_eq!(project.scenes[0].objects.len(), 4);
        assert_eq!(project.scenes[0].objects[3].id, "obj-201");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn project_from_editor_carries_breakpoints_and_watches() {
        let mut editor = EditorState::new(example_scene());
        assert!(editor.scripts_panel.toggle_breakpoint("hero.lua", 2));
        editor.scripts_panel.add_watch("player.x");
        let project = project_from_editor(&editor);
        assert!(project.script_breakpoints["hero.lua"].contains(&2));
        assert_eq!(project.script_watches, vec!["player.x"]);
    }
}
