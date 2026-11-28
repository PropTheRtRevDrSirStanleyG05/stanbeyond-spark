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
//! * owns one [`EditorState`] (example scene) + one
//!   [`AndroidUiState`] — the full-wgpu Android UI, no GPUI on
//!   Android (GPUI does not target Android);
//! * polls lifecycle/input events and dispatches touch-down taps
//!   into `editor::android_ui::handle_tap` — the same hit-testing
//!   the headless editor tests exercise;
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
    input::{InputEvent, MotionAction},
    AndroidApp, InputStatus, MainEvent, PollEvent,
};
use editor::{android_ui::AndroidUiState, EditorState};
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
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
        Some(u) => {
            u.layout.screen_w != w || u.layout.screen_h != h || u.layout.density != density
        }
        None => true,
    };
    if size_changed {
        *ui = Some(AndroidUiState::new(w, h, density));
        eprintln!("stanbeyond-engine: window {w}x{h} px, density {density}");
    }
    let Some(ui) = ui.as_mut() else {
        return;
    };
    if renderer.is_none() {
        match renderer::Renderer::new() {
            Ok(r) => {
                eprintln!(
                    "stanbeyond-engine: wgpu adapter: {:?}",
                    r.adapter_info()
                );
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
        match renderer.create_presenter(raw_window, raw_display, w as u32, h as u32) {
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
            match editor::android_ui::present_android_frame(renderer, p, ui, editor) {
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
    _renderer: &mut Option<renderer::Renderer>,
    _presenter: &mut Option<renderer::Presenter>,
) {
    let Some((w, h, density)) = window_geometry(app) else {
        return;
    };
    let size_changed = match ui.as_ref() {
        Some(u) => {
            u.layout.screen_w != w || u.layout.screen_h != h || u.layout.density != density
        }
        None => true,
    };
    if size_changed {
        *ui = Some(AndroidUiState::new(w, h, density));
        eprintln!("stanbeyond-engine: window {w}x{h} px, density {density} (frame render off: built without the android-ui feature)");
    }
}

/// Drain the pending input events; on a touch-down, dispatch the
/// first pointer's position into the Android UI and report whether
/// anything was tapped (a tap means the frame needs re-rendering).
fn drain_input(
    app: &AndroidApp,
    ui: &mut Option<AndroidUiState>,
    editor: &mut EditorState,
) -> bool {
    let mut tap: Option<(f32, f32)> = None;
    match app.input_events_iter() {
        Ok(mut iter) => {
            while iter.next(|event| match event {
                InputEvent::MotionEvent(ev) => {
                    if matches!(
                        ev.action(),
                        MotionAction::Down | MotionAction::PointerDown
                    ) {
                        if let Some(p) = ev.pointers().next() {
                            tap = Some((p.x(), p.y()));
                        }
                        InputStatus::Handled
                    } else {
                        InputStatus::Unhandled
                    }
                }
                _ => InputStatus::Unhandled,
            }) {}
        }
        Err(e) => eprintln!("stanbeyond-engine: input iterator failed: {e}"),
    }
    match (tap, ui.as_mut()) {
        (Some((x, y)), Some(ui)) => {
            let outcome = editor::android_ui::handle_tap(ui, editor, x, y);
            eprintln!("stanbeyond-engine: tap ({x}, {y}) -> {outcome:?}");
            true
        }
        (Some(_), None) => false,
        (None, _) => false,
    }
}

/// The NativeActivity main-loop thread entry point, spawned by the
/// `android-activity` glue from `ANativeActivity_onCreate`.
/// Signature + `#[unsafe(no_mangle)]` are exactly what the glue
/// declares (`extern "Rust" fn android_main(app: AndroidApp)`).
///
/// Returns when the activity is destroyed. `SaveState` is currently
/// a no-op: the editor project is not yet persisted on Android
/// (the app always starts from the example scene in v0.1).
#[unsafe(no_mangle)]
pub fn android_main(app: AndroidApp) {
    eprintln!("stanbeyond-engine: android_main started (STANBEYOND Spark v0.1)");
    let mut editor = EditorState::new(engine_core::example_scene());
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
            PollEvent::Main(MainEvent::InitWindow { .. })
            | PollEvent::Main(MainEvent::WindowResized { .. })
            | PollEvent::Main(MainEvent::ContentRectChanged { .. })
            | PollEvent::Main(MainEvent::RedrawNeeded { .. })
            | PollEvent::Main(MainEvent::Resume { .. }) => {
                needs_render = true;
            }
            PollEvent::Main(MainEvent::InputAvailable) => {
                if drain_input(&app, &mut ui, &mut editor) {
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
            render_frame(&app, &mut ui, &mut editor, &mut renderer, &mut presenter);
        }
    }
    eprintln!("stanbeyond-engine: android_main exiting");
}
