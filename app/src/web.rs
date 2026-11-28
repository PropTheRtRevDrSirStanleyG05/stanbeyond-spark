//! Web (HTML / WASM) entry point — `#[wasm_bindgen]`.
//!
//! Compiled only for `wasm32` targets (`#[cfg(target_arch =
//! "wasm32")]` in `lib.rs`); native builds never see this module.
//! The HTML export (`packaging/html-wasm.sh`, wasm-pack `--target
//! web`) loads the wasm module and drives the game through
//! [`WebGame`].
//!
//! What the entry point DOES (real, wired to the engine):
//! * create an engine from the built-in example scene
//!   ([`WebGame::new`]) or from project JSON
//!   ([`WebGame::from_project_json`] / `load_project_json` — the
//!   same `engine_core::Project::from_json` the desktop loader
//!   uses, GDevelop-JSON-compatible);
//! * step real physics ([`WebGame::step_ticks`] / `step_seconds` —
//!   the same fixed 1/60 s `PlaySession` stepping as desktop Play,
//!   with positions synced back into the scene);
//! * expose the live scene as JSON (`scene_json`) so the page (or
//!   a later JS renderer) can read object positions every frame;
//! * initialise real WebGPU on a `<canvas>` (`init_render`) and
//!   present one frame per call (`render_frame`) — adapter +
//!   device + surface + configure, all awaited through the
//!   browser's event loop (no `pollster::block_on`, which cannot
//!   drive async WebGPU in a browser).
//!
//! What is STILL STUBBED (honest limits, not hidden):
//! * `render_frame` only CLEARS the canvas to the scene's
//!   background colour and presents it. It does NOT draw objects
//!   yet: the `renderer` crate only has a headless offscreen path
//!   (`Renderer::render_to_image`) and no surface render path, so
//!   there are no pipelines to draw with on a surface. The frame
//!   proves the WebGPU context, surface, swap chain and present
//!   loop all work; per-object drawing needs a surface path in
//!   the renderer crate (future work).
//! * Lua / Basic scripts and Wasm plugins do NOT run in the web
//!   export: the scripting crate gates both out on wasm32
//!   (vendored Lua needs a C library, wasmtime needs an OS —
//!   neither exists for wasm32-unknown-unknown). A project whose
//!   scripts create objects will load, but the scripts will not
//!   execute; `load_project_json` does not fail for that.
//! * No frame generation in web exports (see the Web Balanced
//!   preset) and no BYOK / MCP / editor in the browser — the web
//!   export is a game player, not the editor.

use crate::{PlaySession, PLAY_TIMESTEP};
use engine_core::Project;
use std::cell::RefCell;
use wasm_bindgen::prelude::*;
use web_sys::HtmlCanvasElement;

fn js_err(msg: impl Into<String>) -> JsValue {
    JsValue::from_str(&msg.into())
}

/// The live WebGPU state for the export's canvas. One canvas per
/// game in v0.1 — a second `init_render` call replaces the first.
///
/// Held per-`WebGame` (not in a `static`): wgpu's web backend
/// types are `!Send` (Rc-based), so they cannot live in a
/// `static Mutex` (which requires `Send`).
struct WebRenderer {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
}

/// A game running in the browser: a [`PlaySession`] (real physics)
/// plus the project's name. Created from JS with `new WebGame()`
/// or `WebGame.from_project_json(json)`.
#[wasm_bindgen]
pub struct WebGame {
    session: PlaySession,
    project_name: String,
    renderer: RefCell<Option<WebRenderer>>,
}

#[wasm_bindgen]
impl WebGame {
    /// Create a game from the built-in example scene (one dynamic
    /// coin over a static tree — the same scene the desktop app
    /// opens with no project file).
    #[wasm_bindgen(constructor)]
    pub fn new() -> WebGame {
        WebGame {
            session: PlaySession::new(engine_core::example_scene()),
            project_name: "Example".to_string(),
            renderer: RefCell::new(None),
        }
    }

    /// Create a game from project JSON (the format
    /// `engine_core::Project::from_json` reads — what the desktop
    /// Save / Load writes). Uses the project's first scene; a
    /// project with no scenes is an error.
    pub fn from_project_json(json: &str) -> Result<WebGame, JsValue> {
        let mut game = WebGame::new();
        game.load_project_json(json)?;
        Ok(game)
    }

    /// Replace this game's scene with the first scene of the given
    /// project JSON (same parsing as `from_project_json`).
    pub fn load_project_json(&mut self, json: &str) -> Result<(), JsValue> {
        let project = Project::from_json(json)
            .map_err(|e| js_err(format!("invalid project JSON: {e}")))?;
        let scene = project
            .scenes
            .into_iter()
            .next()
            .ok_or_else(|| js_err("project JSON has no scenes"))?;
        self.project_name = project.name;
        self.session = PlaySession::new(scene);
        // A new scene means a new background: keep the renderer
        // (same canvas), the next render_frame picks the new colour
        // up from the session.
        Ok(())
    }

    /// Advance exactly `n` fixed physics ticks (1/60 s each) and
    /// sync positions back into the scene.
    pub fn step_ticks(&mut self, n: u32) {
        self.session.step_ticks(n as u64);
    }

    /// Advance `dt` seconds of game time through the fixed-timestep
    /// accumulator (whole ticks run, a leftover fraction waits for
    /// the next call).
    pub fn step_seconds(&mut self, dt: f32) {
        self.session.step_seconds(dt);
    }

    /// Fixed ticks stepped so far this session.
    pub fn tick_count(&self) -> u64 {
        self.session.tick_count()
    }

    /// Bodies in the physics world (objects with physics enabled).
    pub fn body_count(&self) -> usize {
        self.session.body_count()
    }

    /// Objects in the current scene.
    pub fn object_count(&self) -> usize {
        self.session.scene().objects.len()
    }

    /// The project name (`"Example"` for the built-in scene).
    pub fn project_name(&self) -> String {
        self.project_name.clone()
    }

    /// The fixed physics tick, seconds (1/60).
    pub fn timestep(&self) -> f32 {
        PLAY_TIMESTEP
    }

    /// The current scene (with simulated positions synced in) as
    /// JSON — the same shape as a saved scene. Read it every frame
    /// from JS to place objects, or to save the played state.
    pub fn scene_json(&self) -> Result<String, JsValue> {
        serde_json::to_string(self.session.scene())
            .map_err(|e| js_err(format!("cannot serialize scene: {e}")))
    }

    /// Initialise WebGPU on the `<canvas id="canvas_id">` in the
    /// page: request a WebGPU adapter (the browser exposes Vulkan
    /// through WebGPU where it has it — the renderer still prefers
    /// Vulkan wherever the browser exposes it), a device, and
    /// configure the surface for the canvas size. Awaits the
    /// browser's async adapter/device requests — returns a Promise
    /// to JS. Call once before `render_frame`; calling again
    /// re-initialises (e.g. after a canvas resize, re-call with the
    /// same id to pick up the new size).
    pub async fn init_render(&self, canvas_id: &str) -> Result<(), JsValue> {
        let window = web_sys::window().ok_or_else(|| js_err("no window object"))?;
        let document = window
            .document()
            .ok_or_else(|| js_err("no document object"))?;
        let element = document
            .get_element_by_id(canvas_id)
            .ok_or_else(|| js_err(format!("no element with id `{canvas_id}`")))?;
        let canvas: HtmlCanvasElement = element
            .dyn_into()
            .map_err(|_| js_err(format!("element `{canvas_id}` is not a <canvas>")))?;
        let width = canvas.width().max(1);
        let height = canvas.height().max(1);

        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::BROWSER_WEBGPU,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let surface = instance
            .create_surface(wgpu::SurfaceTarget::Canvas(canvas))
            .map_err(|e| js_err(format!("cannot create WebGPU surface: {e}")))?;
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: Some(&surface),
                force_fallback_adapter: false,
                apply_limit_buckets: false,
            })
            .await
            .map_err(|e| js_err(format!("no WebGPU adapter available: {e}")))?;
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("stanbeyond-web-device"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                ..Default::default()
            })
            .await
            .map_err(|e| js_err(format!("cannot open WebGPU device: {e}")))?;
        let config = surface
            .get_default_config(&adapter, width, height)
            .ok_or_else(|| js_err("WebGPU surface has no default configuration"))?;
        surface.configure(&device, &config);

        *self.renderer.borrow_mut() = Some(WebRenderer {
            surface,
            device,
            queue,
            config,
        });
        Ok(())
    }

    /// Present one frame: clear the canvas to the scene's
    /// background colour. Errors when `init_render` has not been
    /// called yet, or the surface was lost (call `init_render`
    /// again after a resize / context loss).
    ///
    /// STUBBED (see the module docs): clears only — no objects are
    /// drawn yet, because the renderer crate has no surface path.
    pub fn render_frame(&self) -> Result<(), JsValue> {
        let mut renderer = self.renderer.borrow_mut();
        let renderer = renderer
            .as_mut()
            .ok_or_else(|| js_err("call init_render(canvas_id) before render_frame"))?;
        // wgpu 30 returns an enum, not a Result: a timeout or an
        // occluded canvas just skips this frame; an outdated/lost
        // surface must be re-initialised by the page.
        let frame = match renderer.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame)
            | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
            wgpu::CurrentSurfaceTexture::Timeout
            | wgpu::CurrentSurfaceTexture::Occluded => return Ok(()),
            other => {
                return Err(js_err(format!(
                    "WebGPU surface is {other:?} — call init_render(canvas_id) again"
                )))
            }
        };
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let bg = self.session.scene().background;
        let mut encoder =
            renderer
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("stanbeyond-web-frame"),
                });
        {
            let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("web-clear-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: bg[0] as f64,
                            g: bg[1] as f64,
                            b: bg[2] as f64,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                occlusion_query_set: None,
                timestamp_writes: None,
                multiview_mask: None,
            });
        }
        renderer.queue.submit([encoder.finish()]);
        // wgpu 30 presents via the queue, not the texture:
        // `Queue::present` schedules the texture for presentation
        // (dropping it without this would discard the frame).
        renderer.queue.present(frame);
        // Keep the stored config in sync (surface.configure is
        // re-run by init_render; nothing here mutates it).
        let _ = &renderer.config;
        Ok(())
    }

    /// The engine version line (same string `--version` prints).
    pub fn version() -> String {
        crate::VERSION_LINE.to_string()
    }
}
