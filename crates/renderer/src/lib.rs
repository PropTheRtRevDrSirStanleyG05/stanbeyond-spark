//! STANBEYOND Spark — renderer v0.1 (wgpu).
//!
//! Headless wgpu renderer: initialises an adapter/device with no
//! window and renders an [`engine_core::Scene`] to an offscreen
//! texture, returned as raw RGBA8 pixels via
//! [`Renderer::render_to_image`].
//!
//! Surface presentation ([`Presenter`]): the same frame can also be
//! rendered straight into a native window's swapchain and presented
//! with [`Renderer::render_presented`]. The surface is created from
//! raw window/display handles
//! ([`Renderer::create_presenter`]) — on Android that is the
//! `ANativeWindow` behind `android-activity`'s `NativeWindow`, so
//! the app needs no desktop window dependency; the API is
//! platform-generic and desktop can reuse it later. The headless
//! path is untouched by the surface path: the scene is encoded once
//! ([`Renderer::encode_scene_frame`]) and both targets share it,
//! differing only in colour-target format (a surface whose format
//! is not `Rgba8UnormSrgb` gets its own pipeline set, built lazily
//! in `create_presenter`).
//!
//! v0.1 drawing model (placeholders with correct transforms):
//! * `Sprite2d` / `Text` objects are drawn as coloured quads in the
//!   XY plane at their position/rotation/scale. Textures are NOT
//!   loaded yet — the quad colour is a deterministic hash of the
//!   object name, so each object is visually distinct. Real texture
//!   loading (PNG via the `asset` path) is a later phase.
//! * `Model3d` / `Box3d` objects are drawn as coloured cubes with
//!   per-face shading, at their position/rotation/scale. Full glTF
//!   mesh rendering is a later phase — the cube is a stand-in with
//!   the correct transform, not a mesh.
//! * `Light` and `Camera` objects are not drawn (they are not
//!   visible geometry); the camera used here is a fixed perspective
//!   camera, not a scene camera yet.
//!
//! Automatic lighting (see [`lighting`]): every visible `Light`
//! object in the scene is uploaded to the shader (up to 8) and
//! evaluated per fragment against each object's material via the
//! (light type × material kind) dispatch registry. Falloff,
//! spot cones and PBR response are real. Lighting is tiered (see
//! [`lighting::effective_tier`]): tier 1 is raster PBR with a real
//! directional shadow map in v0.1; tiers 2–4 (ray tracing) are
//! scaffolded — the adapter reports no ray tracing on this VM, so
//! they fall back to tier 1 (see `lighting` docs + README).
//!
//! Frame generation (see [`frame_gen`]): vendor + capability
//! detection from the adapter info, resolved via
//! `engine_core::frame_gen_for_mode`. In v0.1 neither FSR nor DLSS
//! generates frames (no SDK integrated); the effective mode is
//! always off — see `frame_gen` docs + README for the honest status
//! and the licences.
//!
//! Backend preference — Vulkan first (Stanley's binding choice,
//! 2026-11-27): `Renderer::new` tries adapters in the order
//! returned by [`preferred_backend_order`]: Vulkan (then Vulkan
//! fallback), then DirectX 12 (then DX12 fallback), then any
//! backend with a fallback adapter, then GLES. Vulkan is preferred
//! wherever it is available — including on Windows — and DirectX 12
//! is only a fallback; hardware with neither falls back gracefully
//! to GLES. On this VM `mesa-vulkan-drivers` (lavapipe) is installed,
//! so the Vulkan path wins: the adapter reports as
//! `llvmpipe (LLVM 20.1.2, 256 bits) (Vulkan, Cpu)`.

pub mod frame_gen;
pub mod lighting;
mod math;

use anyhow::{bail, Context, Result};
use bytemuck::{Pod, Zeroable};
use engine_core::{FrameGenCapability, FrameGenMode, LightingTier, ObjectKind, Scene};
use frame_gen::{detect_capabilities, FrameGenState};
use lighting::{
    collect_lights, effective_tier, light_space_matrix, material_code, shadow_caster,
    LightingUniforms, ShadowUniforms, SHADOW_MAP_SIZE,
};
use math::Mat4;
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use wgpu::util::DeviceExt;

/// One vertex: position + normal + a face-shading factor (1.0 = full bright).
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct Vertex {
    position: [f32; 3],
    normal: [f32; 3],
    shade: f32,
}

impl Vertex {
    const fn new(x: f32, y: f32, z: f32, nx: f32, ny: f32, nz: f32, shade: f32) -> Self {
        Self {
            position: [x, y, z],
            normal: [nx, ny, nz],
            shade,
        }
    }
}

/// Unit quad in the XY plane, centred on the origin, 1x1 units.
/// Two triangles, counter-clockwise when viewed from +Z. Normal +Z.
const QUAD_VERTICES: &[Vertex] = &[
    Vertex::new(-0.5, -0.5, 0.0, 0.0, 0.0, 1.0, 1.0),
    Vertex::new(0.5, -0.5, 0.0, 0.0, 0.0, 1.0, 1.0),
    Vertex::new(0.5, 0.5, 0.0, 0.0, 0.0, 1.0, 1.0),
    Vertex::new(-0.5, -0.5, 0.0, 0.0, 0.0, 1.0, 1.0),
    Vertex::new(0.5, 0.5, 0.0, 0.0, 0.0, 1.0, 1.0),
    Vertex::new(-0.5, 0.5, 0.0, 0.0, 0.0, 1.0, 1.0),
];

/// Unit cube centred on the origin, 1x1x1 units. 12 triangles with
/// per-face shading and outward normals.
const CUBE_VERTICES: &[Vertex] = &[
    // +Z front (bright)
    Vertex::new(-0.5, -0.5, 0.5, 0.0, 0.0, 1.0, 1.0),
    Vertex::new(0.5, -0.5, 0.5, 0.0, 0.0, 1.0, 1.0),
    Vertex::new(0.5, 0.5, 0.5, 0.0, 0.0, 1.0, 1.0),
    Vertex::new(-0.5, -0.5, 0.5, 0.0, 0.0, 1.0, 1.0),
    Vertex::new(0.5, 0.5, 0.5, 0.0, 0.0, 1.0, 1.0),
    Vertex::new(-0.5, 0.5, 0.5, 0.0, 0.0, 1.0, 1.0),
    // -Z back (dark)
    Vertex::new(0.5, -0.5, -0.5, 0.0, 0.0, -1.0, 0.45),
    Vertex::new(-0.5, -0.5, -0.5, 0.0, 0.0, -1.0, 0.45),
    Vertex::new(-0.5, 0.5, -0.5, 0.0, 0.0, -1.0, 0.45),
    Vertex::new(0.5, -0.5, -0.5, 0.0, 0.0, -1.0, 0.45),
    Vertex::new(-0.5, 0.5, -0.5, 0.0, 0.0, -1.0, 0.45),
    Vertex::new(0.5, 0.5, -0.5, 0.0, 0.0, -1.0, 0.45),
    // +X right
    Vertex::new(0.5, -0.5, 0.5, 1.0, 0.0, 0.0, 0.8),
    Vertex::new(0.5, -0.5, -0.5, 1.0, 0.0, 0.0, 0.8),
    Vertex::new(0.5, 0.5, -0.5, 1.0, 0.0, 0.0, 0.8),
    Vertex::new(0.5, -0.5, 0.5, 1.0, 0.0, 0.0, 0.8),
    Vertex::new(0.5, 0.5, -0.5, 1.0, 0.0, 0.0, 0.8),
    Vertex::new(0.5, 0.5, 0.5, 1.0, 0.0, 0.0, 0.8),
    // -X left
    Vertex::new(-0.5, -0.5, -0.5, -1.0, 0.0, 0.0, 0.8),
    Vertex::new(-0.5, -0.5, 0.5, -1.0, 0.0, 0.0, 0.8),
    Vertex::new(-0.5, 0.5, 0.5, -1.0, 0.0, 0.0, 0.8),
    Vertex::new(-0.5, -0.5, -0.5, -1.0, 0.0, 0.0, 0.8),
    Vertex::new(-0.5, 0.5, 0.5, -1.0, 0.0, 0.0, 0.8),
    Vertex::new(-0.5, 0.5, -0.5, -1.0, 0.0, 0.0, 0.8),
    // +Y top (brightest)
    Vertex::new(-0.5, 0.5, 0.5, 0.0, 1.0, 0.0, 1.0),
    Vertex::new(0.5, 0.5, 0.5, 0.0, 1.0, 0.0, 1.0),
    Vertex::new(0.5, 0.5, -0.5, 0.0, 1.0, 0.0, 1.0),
    Vertex::new(-0.5, 0.5, 0.5, 0.0, 1.0, 0.0, 1.0),
    Vertex::new(0.5, 0.5, -0.5, 0.0, 1.0, 0.0, 1.0),
    Vertex::new(-0.5, 0.5, -0.5, 0.0, 1.0, 0.0, 1.0),
    // -Y bottom (darkest)
    Vertex::new(-0.5, -0.5, -0.5, 0.0, -1.0, 0.0, 0.35),
    Vertex::new(0.5, -0.5, -0.5, 0.0, -1.0, 0.0, 0.35),
    Vertex::new(0.5, -0.5, 0.5, 0.0, -1.0, 0.0, 0.35),
    Vertex::new(-0.5, -0.5, -0.5, 0.0, -1.0, 0.0, 0.35),
    Vertex::new(0.5, -0.5, 0.5, 0.0, -1.0, 0.0, 0.35),
    Vertex::new(-0.5, -0.5, 0.5, 0.0, -1.0, 0.0, 0.35),
];

/// Per-instance data: model matrix + albedo colour + material params
/// (metallic, roughness, emissive strength, material-kind code).
/// 96 bytes.
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct Instance {
    model: [f32; 16],
    colour: [f32; 4],
    material: [f32; 4],
}

/// Deterministic colour for an object, from a hash of its name.
/// v0.1 placeholder: no textures are loaded, so objects are
/// distinguished by a stable, saturated colour.
fn object_colour(name: &str, kind: ObjectKind) -> [f32; 4] {
    let mut h: u32 = 2166136261;
    for b in name.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(16777619);
    }
    // Golden-angle hue spread, fixed saturation/value.
    let hue = ((h % 360) as f32) / 360.0;
    let (r, g, b) = hsv_to_rgb(hue, 0.65, 0.95);
    match kind {
        ObjectKind::Text => [0.95, 0.95, 0.92, 1.0],
        _ => [r, g, b, 1.0],
    }
}

fn hsv_to_rgb(h: f32, s: f32, v: f32) -> (f32, f32, f32) {
    let c = v * s;
    let x = c * (1.0 - ((h * 6.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match (h * 6.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    (r + m, g + m, b + m)
}

/// A solid-colour rectangle in screen-pixel coordinates, drawn on
/// top of a rendered frame. Used by the Android wgpu UI for panel
/// backgrounds, tab bars and control swatches (see editor's
/// `android_ui` module). Colour is linear RGBA; the frame's sRGB
/// encoding applies on write.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UiRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub colour: [f32; 4],
}

impl UiRect {
    pub fn new(x: f32, y: f32, width: f32, height: f32, colour: [f32; 4]) -> Self {
        Self {
            x,
            y,
            width,
            height,
            colour,
        }
    }
}

/// Vertex attributes for the per-vertex buffer (position, normal,
/// face-shading factor). `'static` so the layout can be rebuilt for
/// a new colour format long after `Renderer::new` returns.
const VERTEX_ATTRIBUTES: &[wgpu::VertexAttribute] = &[
    wgpu::VertexAttribute {
        offset: 0,
        shader_location: 0,
        format: wgpu::VertexFormat::Float32x3,
    },
    wgpu::VertexAttribute {
        offset: 12,
        shader_location: 1,
        format: wgpu::VertexFormat::Float32x3,
    },
    wgpu::VertexAttribute {
        offset: 24,
        shader_location: 2,
        format: wgpu::VertexFormat::Float32,
    },
];

/// Vertex attributes for the per-instance buffer (model matrix rows
/// 0–3, albedo colour, material params).
const INSTANCE_ATTRIBUTES: &[wgpu::VertexAttribute] = &[
    wgpu::VertexAttribute {
        offset: 0,
        shader_location: 3,
        format: wgpu::VertexFormat::Float32x4,
    },
    wgpu::VertexAttribute {
        offset: 16,
        shader_location: 4,
        format: wgpu::VertexFormat::Float32x4,
    },
    wgpu::VertexAttribute {
        offset: 32,
        shader_location: 5,
        format: wgpu::VertexFormat::Float32x4,
    },
    wgpu::VertexAttribute {
        offset: 48,
        shader_location: 6,
        format: wgpu::VertexFormat::Float32x4,
    },
    wgpu::VertexAttribute {
        offset: 64,
        shader_location: 7,
        format: wgpu::VertexFormat::Float32x4,
    },
    wgpu::VertexAttribute {
        offset: 80,
        shader_location: 8,
        format: wgpu::VertexFormat::Float32x4,
    },
];

/// The vertex buffer layouts for the scene shader (per-vertex +
/// per-instance). One function so both `Renderer::new` and the
/// surface-format pipeline rebuild use the identical layouts.
fn vertex_buffer_layouts() -> [Option<wgpu::VertexBufferLayout<'static>>; 2] {
    [
        Some(wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Vertex>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: VERTEX_ATTRIBUTES,
        }),
        Some(wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Instance>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: INSTANCE_ATTRIBUTES,
        }),
    ]
}

/// One colour-target pipeline per draw kind (quad / cube / overlay).
/// The headless path uses the `Rgba8UnormSrgb` set; a surface whose
/// format differs gets its own set (see
/// [`Renderer::create_presenter`]).
struct ColorPipelines {
    quad: wgpu::RenderPipeline,
    cube: wgpu::RenderPipeline,
    overlay: wgpu::RenderPipeline,
}

/// Build one colour pipeline for `format` (same shader, same layout,
/// same vertex buffers; only the colour-target format and the depth
/// test differ). Used by [`Renderer::new`] (headless format) and by
/// [`Renderer::create_presenter`] (surface format).
#[allow(clippy::too_many_arguments)]
fn make_color_pipeline(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    layout: &wgpu::PipelineLayout,
    vertex_buffers: &[Option<wgpu::VertexBufferLayout<'_>>],
    label: &str,
    depth_tested: bool,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_main"),
            buffers: vertex_buffers,
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs_main"),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            strip_index_format: None,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: None,
            unclipped_depth: false,
            polygon_mode: wgpu::PolygonMode::Fill,
            conservative: false,
        },
        depth_stencil: if depth_tested {
            Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth24Plus,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            })
        } else {
            None
        },
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

/// The adapter strategies [`Renderer::new`] tries, in order. Each
/// entry is `(name, backends, force_fallback_adapter)`: wgpu 30's
/// `request_adapter` has no backend filter, so the returned adapter
/// is filtered manually against `backends` (see `Renderer::new`).
///
/// Backend preference — Vulkan first (Stanley's binding choice,
/// 2026-11-27): Vulkan is tried before DirectX 12 wherever it is
/// available, including on Windows; DX12 is only a fallback, and
/// hardware with neither falls back gracefully to GLES via the
/// any-backend fallback / GLES entries. This is the single source
/// of truth for the order: `Renderer::new` reads this list, and app
/// wiring can reuse/log it via [`preferred_backend_order`].
const PREFERRED_BACKEND_ORDER: &'static [(&'static str, wgpu::Backends, bool)] = &[
    ("vulkan", wgpu::Backends::VULKAN, false),
    ("vulkan/fallback", wgpu::Backends::VULKAN, true),
    ("dx12", wgpu::Backends::DX12, false),
    ("dx12/fallback", wgpu::Backends::DX12, true),
    ("any-backend/fallback", wgpu::Backends::all(), true),
    ("gles", wgpu::Backends::GL, false),
];

/// The adapter strategies [`Renderer::new`] tries, in order:
/// Vulkan (then Vulkan fallback), then DirectX 12 (then DX12
/// fallback), then any-backend fallback, then GLES. Vulkan is
/// preferred wherever it is available, including on Windows; DX12
/// is only a fallback. This returns the same list `Renderer::new`
/// uses — app wiring can reuse it (e.g. to log the order) instead
/// of duplicating it.
pub fn preferred_backend_order() -> &'static [(&'static str, wgpu::Backends, bool)] {
    PREFERRED_BACKEND_ORDER
}

/// A live presentation target: a wgpu surface bound to a native
/// window, configured at a size, counting the frames it presents.
///
/// Created by [`Renderer::create_presenter`] from raw window/display
/// handles and dropped when the window goes away — the surface must
/// never outlive the window behind the handles (see
/// `create_presenter`'s safety contract). Dropping a `Presenter`
/// destroys its swapchain; the [`Renderer`] itself is unaffected and
/// a new `Presenter` can be created for the next window.
#[derive(Debug)]
pub struct Presenter {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    /// Frames successfully presented so far. Exactly one per
    /// [`Renderer::render_presented`] call that returns `Ok(true)`.
    presents: u64,
}

impl Presenter {
    /// Current surface size in pixels.
    pub fn size(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }

    /// The surface's colour format (the pipelines render into this).
    pub fn format(&self) -> wgpu::TextureFormat {
        self.config.format
    }

    /// Frames presented so far (see the struct docs).
    pub fn presents(&self) -> u64 {
        self.presents
    }
}

/// Headless wgpu renderer: renders a [`Scene`] to offscreen RGBA pixels.
pub struct Renderer {
    /// Kept alive: the surface a [`Presenter`] wraps borrows its
    /// validity from this instance (dropping the instance would
    /// destroy the surface), and surface creation needs it.
    instance: wgpu::Instance,
    /// Kept for surface capability queries (`get_capabilities`).
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    adapter_info: wgpu::AdapterInfo,
    /// Features the adapter exposes (drives ray-tracing detection).
    features: wgpu::Features,
    /// Frame-gen capability detected from the adapter info.
    frame_gen_caps: FrameGenCapability,
    /// Colour pipelines for the headless format
    /// (`Rgba8UnormSrgb`) — used by `render_to_image`.
    headless_pipelines: ColorPipelines,
    /// Depth-only pipeline for the tier-1 directional shadow map.
    shadow_pipeline: wgpu::RenderPipeline,
    quad_vertices: wgpu::Buffer,
    cube_vertices: wgpu::Buffer,
    /// Scene bind group layout (bindings 0–3: lighting uniforms,
    /// shadow uniforms, shadow map texture, comparison sampler).
    bind_group_layout: wgpu::BindGroupLayout,
    /// Shadow-pass bind group layout (binding 0 only: light
    /// view-projection uniforms). Separate from the scene layout so
    /// the shadow pass never binds the shadow texture as sampled
    /// while rendering into it.
    shadow_bind_group_layout: wgpu::BindGroupLayout,
    /// Shader + scene pipeline layout, kept so a surface whose
    /// colour format is not `Rgba8UnormSrgb` can get its own
    /// pipeline set (see `create_presenter`).
    shader: wgpu::ShaderModule,
    scene_pipeline_layout: wgpu::PipelineLayout,
    /// Colour pipelines for the current surface format, when it
    /// differs from the headless format. `None` when no surface has
    /// needed a different format yet.
    surface_pipelines: Option<(wgpu::TextureFormat, ColorPipelines)>,
}

impl Renderer {
    /// Initialise a headless wgpu device. Tries adapter strategies
    /// in the order from [`preferred_backend_order`] (Vulkan first,
    /// then DX12, then fallback/GL) and returns the first that
    /// works. No window or surface is created.
    pub fn new() -> Result<Self> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::all(),
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });

        // Single source of truth for the strategy order — do not
        // duplicate this list anywhere else.
        let strategies = preferred_backend_order();

        let mut last_err = String::new();
        let mut found: Option<(wgpu::Adapter, wgpu::Device, wgpu::Queue)> = None;
        for (name, backends, force_fallback) in strategies {
            let adapter =
                pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::default(),
                    compatible_surface: None,
                    force_fallback_adapter: *force_fallback,
                    apply_limit_buckets: false,
                }));
            // request_adapter has no backend filter in wgpu 30, so
            // filter the returned adapter manually.
            let adapter = match adapter {
                Ok(a) if backends.contains(a.get_info().backend.into()) => a,
                Ok(a) => {
                    last_err = format!(
                        "{name}: adapter backend {:?} not in requested set",
                        a.get_info().backend
                    );
                    continue;
                }
                Err(e) => {
                    last_err = format!("{name}: {e}");
                    continue;
                }
            };
            match pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("stanbeyond-renderer-device"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                ..Default::default()
            })) {
                Ok((device, queue)) => {
                    found = Some((adapter, device, queue));
                    break;
                }
                Err(e) => {
                    last_err = format!("{name}: device request failed: {e}");
                }
            }
        }

        let (adapter, device, queue) = found.with_context(|| {
            format!("no wgpu adapter/device available headless; last error: {last_err}")
        })?;
        let adapter_info = adapter.get_info();
        // Adapter features drive the lighting-tier resolution (ray
        // tracing) and the frame-gen capability detection.
        let features = adapter.features();
        let frame_gen_caps = detect_capabilities(&adapter_info);

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("stanbeyond-shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shader.wgsl").into()),
        });

        // Scene bind group layout: binding 0 = lighting uniforms,
        // binding 1 = shadow uniforms, binding 2 = shadow map
        // texture, binding 3 = comparison sampler.
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("scene-bind-group-layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
                    count: None,
                },
            ],
        });

        // Shadow-pass bind group layout: binding 0 only (light
        // view-projection). The shadow pass has no fragment shader
        // and must not bind the shadow map it renders into.
        let shadow_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("shadow-bind-group-layout"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                }],
            });

        let scene_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("stanbeyond-pipeline-layout"),
                bind_group_layouts: &[Some(&bind_group_layout)],
                immediate_size: 0,
            });
        let shadow_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("shadow-pipeline-layout"),
                bind_group_layouts: &[Some(&shadow_bind_group_layout)],
                immediate_size: 0,
            });

        let vertex_buffers = vertex_buffer_layouts();

        let headless_format = wgpu::TextureFormat::Rgba8UnormSrgb;
        let headless_pipelines = ColorPipelines {
            quad: make_color_pipeline(
                &device,
                &shader,
                &scene_pipeline_layout,
                &vertex_buffers,
                "quad-pipeline",
                true,
                headless_format,
            ),
            cube: make_color_pipeline(
                &device,
                &shader,
                &scene_pipeline_layout,
                &vertex_buffers,
                "cube-pipeline",
                true,
                headless_format,
            ),
            // The overlay pipeline uses the same shader (fs_main
            // declares the shadow bindings), so it needs the scene
            // layout too — its bind group carries dummy shadow
            // resources. No depth test: UI overlay rects always draw
            // on top of the scene frame.
            overlay: make_color_pipeline(
                &device,
                &shader,
                &scene_pipeline_layout,
                &vertex_buffers,
                "overlay-pipeline",
                false,
                headless_format,
            ),
        };

        // Tier-1 shadow pass: depth-only (no fragment shader),
        // same vertex shader + buffers, writing depth from the
        // light's view into a Depth32Float texture.
        let shadow_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("shadow-pipeline"),
            layout: Some(&shadow_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &vertex_buffers,
                compilation_options: Default::default(),
            },
            fragment: None,
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let quad_vertices = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("quad-vertices"),
            contents: bytemuck::cast_slice(QUAD_VERTICES),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let cube_vertices = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("cube-vertices"),
            contents: bytemuck::cast_slice(CUBE_VERTICES),
            usage: wgpu::BufferUsages::VERTEX,
        });

        Ok(Self {
            instance,
            adapter,
            device,
            queue,
            adapter_info,
            features,
            frame_gen_caps,
            headless_pipelines,
            shadow_pipeline,
            quad_vertices,
            cube_vertices,
            bind_group_layout,
            shadow_bind_group_layout,
            shader,
            scene_pipeline_layout,
            surface_pipelines: None,
        })
    }

    /// Info about the adapter this renderer is running on
    /// (name, backend, device type) — useful for diagnostics and tests.
    pub fn adapter_info(&self) -> &wgpu::AdapterInfo {
        &self.adapter_info
    }

    /// True when the adapter exposes ray tracing (wgpu 30
    /// experimental ray-tracing pipelines). False on this VM's
    /// llvmpipe/GLES adapter and on mobile GPUs.
    pub fn rt_supported(&self) -> bool {
        lighting::ray_tracing_supported(self.features)
    }

    /// The lighting tier this scene resolves to on this hardware
    /// (`Scene.lighting_quality` against adapter support). In v0.1
    /// this is always `RasterPbr` here — tiers 2–4 fall back to it.
    pub fn effective_lighting_tier(&self, scene: &Scene) -> LightingTier {
        effective_tier(scene.lighting_quality, self.features)
    }

    /// The frame-generation capability detected from the adapter
    /// info (vendor real; `fsr_supported`/`dlss_supported` false
    /// in v0.1 — see [`frame_gen`]).
    pub fn frame_gen_capabilities(&self) -> FrameGenCapability {
        self.frame_gen_caps
    }

    /// The frame-gen mode actually in effect for this scene
    /// (`Scene.frame_gen` resolved against the detected capability).
    /// `None` = plain rendering. Always `None` in v0.1.
    pub fn effective_frame_gen(&self, scene: &Scene) -> Option<FrameGenMode> {
        FrameGenState::new(scene.frame_gen, self.frame_gen_caps).effective()
    }

    /// Render `scene` to an offscreen `width` x `height` image and
    /// return raw RGBA8 pixels (row-major, top row first, 4 bytes/px).
    ///
    /// Invalid sizes return an error.
    pub fn render_to_image(&self, scene: &Scene, width: u32, height: u32) -> Result<Vec<u8>> {
        self.render_to_image_with_overlay(scene, width, height, &[])
    }

    /// Record the shadow + scene + overlay passes for one frame
    /// into `encoder`, targeting `target_view` (colour) +
    /// `depth_view`. Shared by the headless readback path
    /// ([`Renderer::render_to_image_with_overlay`]) and the
    /// surface-present path ([`Renderer::render_presented`]) — both
    /// render the identical frame; only the target and the pipeline
    /// set (colour format) differ.
    #[allow(clippy::too_many_arguments)]
    fn encode_scene_frame(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target_view: &wgpu::TextureView,
        depth_view: &wgpu::TextureView,
        scene: &Scene,
        overlay: &[UiRect],
        width: u32,
        height: u32,
        pipelines: &ColorPipelines,
    ) {
        // Fixed perspective camera (scene cameras are a later phase).
        let aspect = width as f32 / height as f32;
        let eye = [0.0, 3.5, 9.0];
        let view_proj = Mat4::perspective(55.0f32.to_radians(), aspect, 0.1, 100.0)
            .mul(&Mat4::look_at(eye, [0.0, 0.5, 0.0], [0.0, 1.0, 0.0]));
        // Automatic lighting: scene lights (or one default light if
        // the scene has none) + view-projection in one uniform block.
        let lights = collect_lights(scene);
        let uniforms = LightingUniforms::new(view_proj, eye, &lights);
        let uniform_buffer = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("lighting-uniform"),
                contents: bytemuck::cast_slice(&[uniforms]),
                usage: wgpu::BufferUsages::UNIFORM,
            });

        // Tier-1 shadow map (directional light only): render scene
        // depth from the light into a 1024x1024 depth texture. When
        // there is no shadow caster, bind a 1x1 dummy depth texture
        // and mark the shadow map inactive.
        let shadow_sampler = self.device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("shadow-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            compare: Some(wgpu::CompareFunction::LessEqual),
            ..Default::default()
        });
        let (shadow_view, shadow_uniforms, shadow_caster_light) = match shadow_caster(scene) {
            Some(caster) => {
                let shadow_tex = self.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("shadow-map"),
                    size: wgpu::Extent3d {
                        width: SHADOW_MAP_SIZE,
                        height: SHADOW_MAP_SIZE,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Depth32Float,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                });
                let vp = light_space_matrix(&caster);
                (
                    shadow_tex.create_view(&wgpu::TextureViewDescriptor::default()),
                    ShadowUniforms::active(vp),
                    Some(caster),
                )
            }
            None => {
                let dummy = self.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("shadow-dummy"),
                    size: wgpu::Extent3d {
                        width: 1,
                        height: 1,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Depth32Float,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                });
                (
                    dummy.create_view(&wgpu::TextureViewDescriptor::default()),
                    ShadowUniforms::inactive(),
                    None,
                )
            }
        };
        let shadow_uniform_buffer =
            self.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("shadow-uniform"),
                    contents: bytemuck::cast_slice(&[shadow_uniforms]),
                    usage: wgpu::BufferUsages::UNIFORM,
                });
        // The shadow pass reuses the vertex shader with the light
        // view-projection in binding 0. Its layout has only binding
        // 0 (it must not bind the shadow map it renders into).
        let shadow_uniforms_for_light = if let Some(caster) = shadow_caster_light {
            let vp = light_space_matrix(&caster);
            LightingUniforms::new(vp, eye, &lights)
        } else {
            uniforms
        };
        let shadow_light_buffer =
            self.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("shadow-light-uniform"),
                    contents: bytemuck::cast_slice(&[shadow_uniforms_for_light]),
                    usage: wgpu::BufferUsages::UNIFORM,
                });
        let shadow_bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("shadow-bind-group"),
            layout: &self.shadow_bind_group_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: shadow_light_buffer.as_entire_binding(),
            }],
        });
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("view-proj-bind-group"),
            layout: &self.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniform_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: shadow_uniform_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&shadow_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(&shadow_sampler),
                },
            ],
        });

        // Split visible objects into quads (2D) and cubes (3D).
        let mut quad_instances: Vec<Instance> = Vec::new();
        let mut cube_instances: Vec<Instance> = Vec::new();
        for obj in &scene.objects {
            if !obj.visible {
                continue;
            }
            let model = Mat4::trs(
                obj.position.x,
                obj.position.y,
                obj.position.z,
                obj.rotation.x,
                obj.rotation.y,
                obj.rotation.z,
                obj.scale.x,
                obj.scale.y,
                obj.scale.z,
            );
            // Albedo = placeholder hash colour x material base colour
            // (default material base colour is white, so the hash
            // colour shows through until the user sets a material).
            let hash = object_colour(&obj.name, obj.kind);
            let base = obj.material.base_colour;
            let inst = Instance {
                model: model.0,
                colour: [hash[0] * base[0], hash[1] * base[1], hash[2] * base[2], 1.0],
                material: [
                    obj.material.metallic,
                    obj.material.roughness,
                    obj.material.emissive_strength,
                    material_code(obj.material.kind),
                ],
            };
            match obj.kind {
                ObjectKind::Sprite2d | ObjectKind::Text => quad_instances.push(inst),
                ObjectKind::Model3d | ObjectKind::Box3d => cube_instances.push(inst),
                ObjectKind::Light | ObjectKind::Camera => {}
            }
        }

        let instance_buffer = |instances: &[Instance]| -> Option<wgpu::Buffer> {
            if instances.is_empty() {
                None
            } else {
                Some(
                    self.device
                        .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                            label: Some("instances"),
                            contents: bytemuck::cast_slice(instances),
                            usage: wgpu::BufferUsages::VERTEX,
                        }),
                )
            }
        };
        let quad_instance_buffer = instance_buffer(&quad_instances);
        let cube_instance_buffer = instance_buffer(&cube_instances);

        // Tier-1 shadow pass (directional light only): render scene
        // depth from the light into the shadow map. Skipped entirely
        // when there is no shadow caster.
        if shadow_caster_light.is_some() {
            let mut shadow_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("shadow-pass"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &shadow_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                occlusion_query_set: None,
                timestamp_writes: None,
                multiview_mask: None,
            });
            shadow_pass.set_pipeline(&self.shadow_pipeline);
            shadow_pass.set_bind_group(0, &shadow_bind_group, &[]);
            if let Some(buf) = &quad_instance_buffer {
                shadow_pass.set_vertex_buffer(0, self.quad_vertices.slice(..));
                shadow_pass.set_vertex_buffer(1, buf.slice(..));
                shadow_pass.draw(
                    0..QUAD_VERTICES.len() as u32,
                    0..quad_instances.len() as u32,
                );
            }
            if let Some(buf) = &cube_instance_buffer {
                shadow_pass.set_vertex_buffer(0, self.cube_vertices.slice(..));
                shadow_pass.set_vertex_buffer(1, buf.slice(..));
                shadow_pass.draw(
                    0..CUBE_VERTICES.len() as u32,
                    0..cube_instances.len() as u32,
                );
            }
        }
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("scene-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: scene.background[0] as f64,
                            g: scene.background[1] as f64,
                            b: scene.background[2] as f64,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Discard,
                    }),
                    stencil_ops: None,
                }),
                occlusion_query_set: None,
                timestamp_writes: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &bind_group, &[]);
            if let Some(buf) = &quad_instance_buffer {
                pass.set_pipeline(&pipelines.quad);
                pass.set_vertex_buffer(0, self.quad_vertices.slice(..));
                pass.set_vertex_buffer(1, buf.slice(..));
                pass.draw(
                    0..QUAD_VERTICES.len() as u32,
                    0..quad_instances.len() as u32,
                );
            }
            if let Some(buf) = &cube_instance_buffer {
                pass.set_pipeline(&pipelines.cube);
                pass.set_vertex_buffer(0, self.cube_vertices.slice(..));
                pass.set_vertex_buffer(1, buf.slice(..));
                pass.draw(
                    0..CUBE_VERTICES.len() as u32,
                    0..cube_instances.len() as u32,
                );
            }
        }

        // UI overlay pass: solid rects on top of the scene frame.
        // Unlit material so the shader returns the colour directly.
        if !overlay.is_empty() {
            let ortho = Mat4::orthographic(0.0, width as f32, 0.0, height as f32, -1.0, 1.0);
            let overlay_uniforms = LightingUniforms::new(ortho, [0.0, 0.0, 0.0], &[]);
            let overlay_uniform_buffer =
                self.device
                    .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("overlay-uniform"),
                        contents: bytemuck::cast_slice(&[overlay_uniforms]),
                        usage: wgpu::BufferUsages::UNIFORM,
                    });
            let overlay_bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("overlay-bind-group"),
                layout: &self.bind_group_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: overlay_uniform_buffer.as_entire_binding(),
                    },
                    // Dummy shadow resources: the overlay shader
                    // declares the shadow bindings (light_count
                    // is 0, so it never samples them), but the
                    // layout requires all entries to be present.
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: shadow_uniform_buffer.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&shadow_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::Sampler(&shadow_sampler),
                    },
                ],
            });
            let rect_instances: Vec<Instance> = overlay
                .iter()
                .map(|r| Instance {
                    model: Mat4::trs(
                        r.x + r.width * 0.5,
                        r.y + r.height * 0.5,
                        0.0,
                        0.0,
                        0.0,
                        0.0,
                        r.width,
                        r.height,
                        1.0,
                    )
                    .0,
                    colour: r.colour,
                    material: [0.0, 1.0, 0.0, 1.0],
                })
                .collect();
            let rect_buffer = self
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("overlay-instances"),
                    contents: bytemuck::cast_slice(&rect_instances),
                    usage: wgpu::BufferUsages::VERTEX,
                });
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("overlay-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                occlusion_query_set: None,
                timestamp_writes: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&pipelines.overlay);
            pass.set_bind_group(0, &overlay_bind_group, &[]);
            pass.set_vertex_buffer(0, self.quad_vertices.slice(..));
            pass.set_vertex_buffer(1, rect_buffer.slice(..));
            pass.draw(
                0..QUAD_VERTICES.len() as u32,
                0..rect_instances.len() as u32,
            );
        }
    }

    /// Like [`Renderer::render_to_image`], but draws solid-colour
    /// [`UiRect`]s on top of the frame afterwards (Android UI chrome).
    /// Rects are in screen-pixel coordinates with (0, 0) at the top
    /// left; they always draw on top (no depth test) and are drawn
    /// in order, so later rects cover earlier ones.
    pub fn render_to_image_with_overlay(
        &self,
        scene: &Scene,
        width: u32,
        height: u32,
        overlay: &[UiRect],
    ) -> Result<Vec<u8>> {
        if width == 0 || height == 0 {
            bail!("render_to_image: width and height must be > 0");
        }
        if width > 4096 || height > 4096 {
            bail!("render_to_image: max dimension is 4096");
        }

        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let format = wgpu::TextureFormat::Rgba8UnormSrgb;

        let target = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("offscreen-target"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let target_view = target.create_view(&wgpu::TextureViewDescriptor::default());

        let depth = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("offscreen-depth"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth24Plus,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let depth_view = depth.create_view(&wgpu::TextureViewDescriptor::default());

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("offscreen-encoder"),
            });
        self.encode_scene_frame(
            &mut encoder,
            &target_view,
            &depth_view,
            scene,
            overlay,
            width,
            height,
            &self.headless_pipelines,
        );

        // Copy the texture to a staging buffer. Rows must be padded
        // to a multiple of COPY_BYTES_PER_ROW_ALIGNMENT (256).
        let bytes_per_row = width * 4;
        let padded_row = bytes_per_row.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
            * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback-staging"),
            size: (padded_row * height) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &target,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_row),
                    rows_per_image: Some(height),
                },
            },
            size,
        );
        self.queue.submit(std::iter::once(encoder.finish()));

        // Map and read back, stripping row padding.
        let slice = staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .context("wgpu device poll failed during readback")?;
        rx.recv()
            .context("readback callback never fired")?
            .context("failed to map readback buffer")?;

        let mut pixels = Vec::with_capacity((bytes_per_row * height) as usize);
        {
            let data = slice
                .get_mapped_range()
                .context("failed to read mapped range")?;
            for y in 0..height as usize {
                let start = y * padded_row as usize;
                pixels.extend_from_slice(&data[start..start + bytes_per_row as usize]);
            }
        }
        staging.unmap();
        Ok(pixels)
    }

    /// Build a colour-pipeline set for `format` (same shader, layout
    /// and vertex buffers as the headless set).
    fn make_color_pipelines(&self, format: wgpu::TextureFormat) -> ColorPipelines {
        let vertex_buffers = vertex_buffer_layouts();
        ColorPipelines {
            quad: make_color_pipeline(
                &self.device,
                &self.shader,
                &self.scene_pipeline_layout,
                &vertex_buffers,
                "quad-pipeline",
                true,
                format,
            ),
            cube: make_color_pipeline(
                &self.device,
                &self.shader,
                &self.scene_pipeline_layout,
                &vertex_buffers,
                "cube-pipeline",
                true,
                format,
            ),
            overlay: make_color_pipeline(
                &self.device,
                &self.shader,
                &self.scene_pipeline_layout,
                &vertex_buffers,
                "overlay-pipeline",
                false,
                format,
            ),
        }
    }

    /// The colour pipelines that match `format`: the headless set for
    /// `Rgba8UnormSrgb`, the lazily built surface set otherwise.
    fn pipelines_for(&self, format: wgpu::TextureFormat) -> Result<&ColorPipelines> {
        if format == wgpu::TextureFormat::Rgba8UnormSrgb {
            return Ok(&self.headless_pipelines);
        }
        match &self.surface_pipelines {
            Some((f, p)) if *f == format => Ok(p),
            _ => bail!(
                "surface pipelines missing for format {format:?} (create the presenter through Renderer::create_presenter)"
            ),
        }
    }

    /// Create a presentation surface from raw window/display handles
    /// and configure it at `width` x `height` — the surface-present
    /// path for a native window. On Android the handles come from
    /// the `ANativeWindow` behind `android-activity`'s
    /// `NativeWindow` (`window_handle().as_raw()` for the window
    /// handle, `RawDisplayHandle::Android(...)` for the display);
    /// desktop callers build them from their own window handle the
    /// same way. No desktop window dependency is added here.
    ///
    /// The format is the surface's preferred sRGB format
    /// (`Rgba8UnormSrgb` when the surface offers it, so the headless
    /// pipelines can be reused; otherwise the first sRGB format,
    /// with its own pipeline set built lazily). Present mode prefers
    /// `Fifo` (vsync) and falls back to the surface's first mode.
    ///
    /// Errors (never panics) when the size is zero, the adapter
    /// cannot present to the surface (no formats), or surface
    /// creation itself fails — e.g. an Android handle on a Linux
    /// host, where the driver has no `VK_KHR_android_surface`.
    ///
    /// # Safety contract
    ///
    /// The window behind the handles must stay alive and keep the
    /// same native window until the returned [`Presenter`] is
    /// dropped. The caller must drop the `Presenter` on window loss
    /// (before the window is destroyed) and recreate it for the
    /// next window.
    pub fn create_presenter(
        &mut self,
        window: RawWindowHandle,
        display: RawDisplayHandle,
        width: u32,
        height: u32,
    ) -> Result<Presenter> {
        if width == 0 || height == 0 {
            bail!("create_presenter: width and height must be > 0");
        }
        // `create_surface_unsafe` yields a `Surface<'static>` here
        // because the target carries no lifetime; the safety
        // contract above (window outlives the Presenter) is what
        // makes that sound, and `create_presenter` is the only way
        // to obtain a `Presenter`.
        let surface = unsafe {
            self.instance
                .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                    raw_display_handle: Some(display),
                    raw_window_handle: window,
                })
        }
        .context("wgpu surface creation from raw window handle failed")?;
        let caps = surface.get_capabilities(&self.adapter);
        if caps.formats.is_empty() {
            bail!(
                "adapter '{}' cannot present to this surface (no surface formats)",
                self.adapter_info.name
            );
        }
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| *f == wgpu::TextureFormat::Rgba8UnormSrgb)
            .or_else(|| caps.formats.iter().copied().find(|f| f.is_srgb()))
            .unwrap_or(caps.formats[0]);
        let present_mode = caps
            .present_modes
            .iter()
            .copied()
            .find(|m| *m == wgpu::PresentMode::Fifo)
            .unwrap_or(
                caps.present_modes
                    .first()
                    .copied()
                    .unwrap_or(wgpu::PresentMode::Fifo),
            );
        let alpha_mode = caps
            .alpha_modes
            .first()
            .copied()
            .unwrap_or(wgpu::CompositeAlphaMode::Auto);
        if format != wgpu::TextureFormat::Rgba8UnormSrgb {
            let pipelines = self.make_color_pipelines(format);
            self.surface_pipelines = Some((format, pipelines));
        }
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width,
            height,
            present_mode,
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: vec![],
            color_space: wgpu::SurfaceColorSpace::Auto,
        };
        surface.configure(&self.device, &config);
        Ok(Presenter {
            surface,
            config,
            presents: 0,
        })
    }

    /// Reconfigure `presenter` for a new size (window resize). The
    /// size is validated first — `Surface::configure` panics on a
    /// zero dimension, so that can never reach it — and a failed
    /// resize leaves the previous size in place. No-op cost when
    /// the size is unchanged.
    pub fn resize_presenter(
        &self,
        presenter: &mut Presenter,
        width: u32,
        height: u32,
    ) -> Result<()> {
        if width == 0 || height == 0 {
            bail!("resize_presenter: width and height must be > 0");
        }
        if presenter.config.width == width && presenter.config.height == height {
            return Ok(());
        }
        presenter.config.width = width;
        presenter.config.height = height;
        presenter.surface.configure(&self.device, &presenter.config);
        Ok(())
    }

    /// Render `scene` (+ `overlay` rects, as in
    /// [`Renderer::render_to_image_with_overlay`]) into the
    /// presenter's current surface texture and present it.
    ///
    /// Returns `Ok(true)` when a frame was presented (and the
    /// present count advanced by exactly one), `Ok(false)` when the
    /// frame was skipped because the surface timed out or is
    /// occluded (nothing presented, count unchanged — retry on the
    /// next frame). `Outdated`/`Lost` reconfigure and retry once;
    /// a `Lost` surface that stays lost is an error — the caller
    /// should drop the `Presenter` and recreate it from the live
    /// window (Android: window loss / `TerminateWindow`).
    pub fn render_presented(
        &self,
        presenter: &mut Presenter,
        scene: &Scene,
        overlay: &[UiRect],
    ) -> Result<bool> {
        let frame = match presenter.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f)
            | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                return Ok(false)
            }
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                presenter.surface.configure(&self.device, &presenter.config);
                match presenter.surface.get_current_texture() {
                    wgpu::CurrentSurfaceTexture::Success(f)
                    | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
                    wgpu::CurrentSurfaceTexture::Timeout
                    | wgpu::CurrentSurfaceTexture::Occluded => return Ok(false),
                    wgpu::CurrentSurfaceTexture::Outdated => {
                        bail!("surface still outdated after reconfigure")
                    }
                    wgpu::CurrentSurfaceTexture::Lost => {
                        bail!(
                            "surface lost; drop the Presenter and recreate it from the live window"
                        )
                    }
                    wgpu::CurrentSurfaceTexture::Validation => {
                        bail!("surface validation error acquiring a frame")
                    }
                }
            }
            wgpu::CurrentSurfaceTexture::Validation => {
                bail!("surface validation error acquiring a frame")
            }
        };
        let (width, height) = (presenter.config.width, presenter.config.height);
        let pipelines = self.pipelines_for(presenter.config.format)?;
        let depth = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("surface-depth"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth24Plus,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let depth_view = depth.create_view(&wgpu::TextureViewDescriptor::default());
        let frame_view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("surface-encoder"),
            });
        self.encode_scene_frame(
            &mut encoder,
            &frame_view,
            &depth_view,
            scene,
            overlay,
            width,
            height,
            pipelines,
        );
        self.queue.submit(std::iter::once(encoder.finish()));
        self.queue.present(frame);
        presenter.presents += 1;
        Ok(true)
    }
}

/// Count pixels that differ from the given background RGBA colour by
/// more than `tolerance` per channel. Test helper, also handy for
/// screenshot assertions elsewhere.
pub fn count_non_background_pixels(pixels: &[u8], bg: [u8; 4], tolerance: u8) -> usize {
    pixels
        .chunks_exact(4)
        .filter(|px| {
            (px[0] as i32 - bg[0] as i32).abs() > tolerance as i32
                || (px[1] as i32 - bg[1] as i32).abs() > tolerance as i32
                || (px[2] as i32 - bg[2] as i32).abs() > tolerance as i32
                || (px[3] as i32 - bg[3] as i32).abs() > tolerance as i32
        })
        .count()
}

/// Approximate the background colour a clear of `scene.background`
/// produces in the returned RGBA8 pixels. The clear colour is given
/// in linear space and stored through an sRGB texture, so the bytes
/// are the sRGB encoding of the linear values.
pub fn expected_background_bytes(background: [f32; 3]) -> [u8; 4] {
    let enc = |c: f32| -> u8 {
        let s = if c <= 0.0031308 {
            c * 12.92
        } else {
            1.055 * c.powf(1.0 / 2.4) - 0.055
        };
        (s.clamp(0.0, 1.0) * 255.0).round() as u8
    };
    [
        enc(background[0]),
        enc(background[1]),
        enc(background[2]),
        255,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_core::{example_scene, GameObject, Scene};

    fn blank_scene() -> Scene {
        Scene {
            name: "Blank".to_string(),
            objects: vec![],
            events: vec![],
            background: [0.1, 0.12, 0.18],
            lighting_quality: engine_core::QualityMode::Auto,
            frame_gen: engine_core::FrameGenMode::Auto,
        }
    }

    #[test]
    fn headless_device_initializes() {
        let renderer = Renderer::new().expect("headless wgpu init must succeed");
        let info = renderer.adapter_info();
        assert!(!info.name.is_empty(), "adapter must have a name");
        eprintln!(
            "renderer adapter: {} ({:?}, {:?})",
            info.name, info.backend, info.device_type
        );
    }

    #[test]
    fn preferred_backend_order_is_vulkan_then_dx12_then_gl() {
        let order = preferred_backend_order();
        // Pin the exact strategy sequence: this is the single source
        // of truth `Renderer::new` reads, so the names must not
        // drift silently.
        let names: Vec<&str> = order.iter().map(|(n, _, _)| *n).collect();
        assert_eq!(
            names,
            [
                "vulkan",
                "vulkan/fallback",
                "dx12",
                "dx12/fallback",
                "any-backend/fallback",
                "gles",
            ],
            "strategy order must be Vulkan, then DX12, then fallback/GL"
        );
        // Order invariants (must hold even if strategy names change):
        // every Vulkan entry precedes every DX12 entry, and every
        // DX12 entry precedes every GL entry.
        let first = |backends: wgpu::Backends| {
            order.iter().position(|(_, b, _)| *b == backends)
        };
        let last = |backends: wgpu::Backends| {
            order.iter().rposition(|(_, b, _)| *b == backends)
        };
        assert!(
            last(wgpu::Backends::VULKAN).unwrap() < first(wgpu::Backends::DX12).unwrap(),
            "all Vulkan entries must precede all DX12 entries"
        );
        assert!(
            last(wgpu::Backends::DX12).unwrap() < first(wgpu::Backends::GL).unwrap(),
            "all DX12 entries must precede all GL entries"
        );
    }

    #[test]
    fn renderer_selects_vulkan_adapter_on_this_vm() {
        // `Renderer::new` reads `preferred_backend_order()`, so with
        // Vulkan first it must pick the Vulkan adapter on this VM
        // (lavapipe ICD installed — see README). This pins the
        // end-to-end behaviour, not just the list contents.
        let renderer = Renderer::new().unwrap();
        let info = renderer.adapter_info();
        eprintln!(
            "renderer adapter: {} ({:?}, {:?})",
            info.name, info.backend, info.device_type
        );
        assert_eq!(
            info.backend,
            wgpu::Backend::Vulkan,
            "Vulkan-first order must select the Vulkan adapter here, got {:?}",
            info.backend
        );
    }

    #[test]
    fn blank_frame_renders_background() {
        let renderer = Renderer::new().unwrap();
        let scene = blank_scene();
        let px = renderer.render_to_image(&scene, 64, 64).unwrap();
        assert_eq!(px.len(), 64 * 64 * 4, "RGBA8 pixel count");
        let bg = expected_background_bytes(scene.background);
        let non_bg = count_non_background_pixels(&px, bg, 4);
        assert_eq!(
            non_bg, 0,
            "blank scene must be all background, got {non_bg} other pixels"
        );
    }

    #[test]
    fn scene_with_objects_draws_non_background_pixels() {
        let renderer = Renderer::new().unwrap();
        let scene = example_scene();
        let px = renderer.render_to_image(&scene, 256, 256).unwrap();
        assert_eq!(px.len(), 256 * 256 * 4);
        let bg = expected_background_bytes(scene.background);
        let non_bg = count_non_background_pixels(&px, bg, 4);
        assert!(
            non_bg > 100,
            "example scene should draw visible objects, only {non_bg} non-bg pixels"
        );
        eprintln!(
            "example scene: {non_bg} non-background pixels of {}",
            256 * 256
        );
    }

    #[test]
    fn hidden_objects_are_not_drawn() {
        let renderer = Renderer::new().unwrap();
        let mut scene = example_scene();
        for obj in &mut scene.objects {
            obj.visible = false;
        }
        let px = renderer.render_to_image(&scene, 128, 128).unwrap();
        let bg = expected_background_bytes(scene.background);
        assert_eq!(count_non_background_pixels(&px, bg, 4), 0);
    }

    #[test]
    fn sprite_and_box_both_drawn() {
        let renderer = Renderer::new().unwrap();
        let mut scene = blank_scene();
        scene
            .objects
            .push(GameObject::sprite_2d("s1", "Hero", "sprites/hero.png"));
        scene
            .objects
            .push(GameObject::model_3d("b1", "Crate", "models/crate.glb"));
        let px = renderer.render_to_image(&scene, 256, 256).unwrap();
        let bg = expected_background_bytes(scene.background);
        let non_bg = count_non_background_pixels(&px, bg, 4);
        assert!(non_bg > 100, "sprite + box should both draw, got {non_bg}");
    }

    #[test]
    fn invalid_sizes_are_rejected() {
        let renderer = Renderer::new().unwrap();
        assert!(renderer.render_to_image(&blank_scene(), 0, 64).is_err());
        assert!(renderer.render_to_image(&blank_scene(), 64, 0).is_err());
        assert!(renderer.render_to_image(&blank_scene(), 5000, 64).is_err());
    }

    #[test]
    fn object_colours_are_deterministic_and_distinct() {
        let a = object_colour("Coin", ObjectKind::Sprite2d);
        let b = object_colour("Coin", ObjectKind::Sprite2d);
        let c = object_colour("Tree", ObjectKind::Model3d);
        assert_eq!(a, b, "same name must give same colour");
        assert_ne!(a, c, "different names should differ");
    }

    #[test]
    fn scene_with_directional_and_point_light_renders_non_blank() {
        use engine_core::{GameObject, Light};
        let renderer = Renderer::new().unwrap();
        let mut scene = blank_scene();
        scene
            .objects
            .push(GameObject::sprite_2d("s1", "Hero", "sprites/hero.png"));
        scene
            .objects
            .push(GameObject::model_3d("b1", "Crate", "models/crate.glb"));
        scene.objects.push(GameObject::light_object(
            "l1",
            "Sun",
            Light::directional(1.2),
        ));
        let mut lamp = GameObject::light_object("l2", "Lamp", Light::point(2.0, 10.0));
        lamp.position = engine_core::Vec3::new(2.0, 2.0, 3.0);
        scene.objects.push(lamp);
        let px = renderer.render_to_image(&scene, 256, 256).unwrap();
        assert_eq!(px.len(), 256 * 256 * 4);
        let bg = expected_background_bytes(scene.background);
        let non_bg = count_non_background_pixels(&px, bg, 4);
        assert!(
            non_bg > 100,
            "lit scene should draw visible objects, only {non_bg} non-bg pixels"
        );
    }

    #[test]
    fn shadow_map_darkens_ground_behind_occluder() {
        use engine_core::{GameObject, Light, Vec3};
        let renderer = Renderer::new().unwrap();
        // Ground slab + a tall occluder + one tilted directional
        // light. The shadow falls toward the camera (+Z), onto
        // ground the camera can see.
        let mut scene_with_shadow = |shadows: bool| -> Scene {
            let mut scene = blank_scene();
            let mut ground = GameObject::model_3d("g1", "Ground", "models/ground.glb");
            ground.position = Vec3::new(0.0, 0.0, 0.0);
            ground.scale = Vec3::new(10.0, 0.2, 10.0);
            scene.objects.push(ground);
            let mut tower = GameObject::model_3d("t1", "Tower", "models/tower.glb");
            tower.position = Vec3::new(0.0, 1.5, 0.0);
            tower.scale = Vec3::new(1.0, 3.0, 1.0);
            scene.objects.push(tower);
            let mut sun = GameObject::light_object(
                "l1",
                "Sun",
                Light {
                    light_type: engine_core::LightType::Directional,
                    intensity: 1.5,
                    colour: [1.0, 1.0, 1.0],
                    shadows,
                    range: 0.0,
                    angle_deg: 0.0,
                },
            );
            sun.position = Vec3::new(0.0, 5.0, 0.0);
            sun.rotation = Vec3::new(-0.61, 0.0, 0.0);
            scene.objects.push(sun);
            scene
        };
        let lit = renderer
            .render_to_image(&scene_with_shadow(false), 256, 256)
            .unwrap();
        let shadowed = renderer
            .render_to_image(&scene_with_shadow(true), 256, 256)
            .unwrap();
        let differing = lit
            .iter()
            .zip(shadowed.iter())
            .filter(|(a, b)| a != b)
            .count();
        eprintln!(
            "shadow on vs off: {differing} differing bytes of {}",
            256 * 256 * 4
        );
        assert!(
            differing > 200,
            "shadow map must visibly darken the ground, only {differing} bytes differ"
        );
        // The shadowed frame is darker overall in the shadow region:
        // the shadowed pixels are a subset of the lit frame, so the
        // total brightness must drop.
        let brightness = |px: &[u8]| -> u64 { px.iter().map(|b| *b as u64).sum() };
        assert!(
            brightness(&shadowed) < brightness(&lit),
            "shadowed frame must be darker than the unshadowed frame"
        );
    }

    #[test]
    fn lighting_tier_resolves_against_adapter_support() {
        let renderer = Renderer::new().unwrap();
        // This VM's adapter is llvmpipe (Mesa lavapipe) via Vulkan,
        // which DOES expose the experimental ray-tracing-pipelines
        // feature — so Auto resolves to tier 2 here. The renderer
        // still renders with the tier-1 raster path in v0.1 (no RT
        // pipeline exists yet): the tier is a dispatch/routing
        // decision, and the raster fallback is what draws the frame.
        // What this test pins: the resolution follows
        // tier_for_quality against the adapter's actual support,
        // and forced Raster stays raster.
        let rt = renderer.rt_supported();
        eprintln!(
            "adapter: {} — rt_supported = {rt}",
            renderer.adapter_info().name
        );
        for mode in [
            engine_core::QualityMode::Auto,
            engine_core::QualityMode::Raster,
            engine_core::QualityMode::RayTraced,
            engine_core::QualityMode::FullPathTracing,
        ] {
            let mut scene = blank_scene();
            scene.lighting_quality = mode;
            let expected = engine_core::tier_for_quality(mode, rt);
            assert_eq!(
                renderer.effective_lighting_tier(&scene),
                expected,
                "mode {mode:?} must resolve per tier_for_quality(rt={rt})"
            );
        }
        let mut raster = blank_scene();
        raster.lighting_quality = engine_core::QualityMode::Raster;
        assert_eq!(
            renderer.effective_lighting_tier(&raster),
            engine_core::LightingTier::RasterPbr,
            "forced Raster stays tier 1 even when RT is reported"
        );
    }

    #[test]
    fn frame_gen_is_off_on_this_adapter() {
        let renderer = Renderer::new().unwrap();
        // v0.1: neither FSR nor DLSS is integrated, so the effective
        // mode is always off — the vendor is still detected.
        let caps = renderer.frame_gen_capabilities();
        assert!(!caps.fsr_supported && !caps.dlss_supported);
        for mode in [
            engine_core::FrameGenMode::Off,
            engine_core::FrameGenMode::Auto,
            engine_core::FrameGenMode::Fsr,
            engine_core::FrameGenMode::Dlss,
        ] {
            let mut scene = blank_scene();
            scene.frame_gen = mode;
            assert_eq!(
                renderer.effective_frame_gen(&scene),
                None,
                "mode {mode:?} must resolve to off in v0.1"
            );
        }
    }
    #[test]
    fn adding_a_point_light_changes_rendered_pixels() {
        use engine_core::{GameObject, Light};
        let renderer = Renderer::new().unwrap();
        // Baseline: no scene lights -> default directional light.
        let mut plain = blank_scene();
        plain
            .objects
            .push(GameObject::sprite_2d("s1", "Hero", "sprites/hero.png"));
        let px_plain = renderer.render_to_image(&plain, 128, 128).unwrap();
        // Same scene + a bright red point light right in front of the sprite.
        let mut lit = plain.clone();
        let mut lamp = GameObject::light_object("l2", "Lamp", Light::point(3.0, 10.0));
        lamp.position = engine_core::Vec3::new(0.0, 0.0, 3.0);
        lamp.light.as_mut().unwrap().colour = [1.0, 0.0, 0.0];
        lit.objects.push(lamp);
        let px_lit = renderer.render_to_image(&lit, 128, 128).unwrap();
        let differing = px_plain
            .iter()
            .zip(px_lit.iter())
            .filter(|(a, b)| (**a as i32 - **b as i32).abs() > 4)
            .count();
        assert!(
            differing > 100,
            "point light must change the image, only {differing} bytes differ"
        );
        // And the lit pixels skew red.
        let red_px = px_lit
            .chunks_exact(4)
            .filter(|px| px[0] > 100 && px[0] as i32 - px[1] as i32 > 30)
            .count();
        assert!(
            red_px > 20,
            "red point light should tint pixels red, got {red_px}"
        );
    }

    #[test]
    fn overlay_rects_draw_on_top_of_scene() {
        let renderer = Renderer::new().unwrap();
        let scene = blank_scene();
        // A solid red rect over the centre; background stays elsewhere.
        let px = renderer
            .render_to_image_with_overlay(
                &scene,
                64,
                64,
                &[UiRect::new(16.0, 16.0, 32.0, 32.0, [1.0, 0.0, 0.0, 1.0])],
            )
            .unwrap();
        assert_eq!(px.len(), 64 * 64 * 4);
        let at = |x: usize, y: usize| -> [u8; 4] {
            let i = (y * 64 + x) * 4;
            [px[i], px[i + 1], px[i + 2], px[i + 3]]
        };
        let centre = at(32, 32);
        assert!(
            centre[0] > 200 && centre[1] < 50 && centre[2] < 50,
            "centre should be red from the overlay rect, got {centre:?}"
        );
        let bg = expected_background_bytes(scene.background);
        let corner = at(2, 2);
        assert!(
            (corner[0] as i32 - bg[0] as i32).abs() <= 4
                && (corner[1] as i32 - bg[1] as i32).abs() <= 4,
            "corner should stay background, got {corner:?} vs {bg:?}"
        );
    }

    #[test]
    fn emissive_object_glows_without_scene_lights() {
        use engine_core::{GameObject, Material, MaterialKind};
        let renderer = Renderer::new().unwrap();
        let mut scene = blank_scene();
        let mut orb = GameObject::model_3d("e1", "Orb", "models/orb.glb");
        orb.material = Material {
            kind: MaterialKind::Emissive,
            base_colour: [1.0, 0.0, 0.0],
            metallic: 0.0,
            roughness: 0.5,
            emissive_strength: 1.0,
        };
        scene.objects.push(orb);
        let px = renderer.render_to_image(&scene, 128, 128).unwrap();
        // Emissive red should appear even though the only light is the
        // default directional (which barely lights the front face).
        let bright_red = px
            .chunks_exact(4)
            .filter(|p| p[0] > 150 && p[1] < 80)
            .count();
        assert!(
            bright_red > 20,
            "emissive object should glow red, got {bright_red}"
        );
    }

    /// An Android window handle on a Linux host: the driver has no
    /// `VK_KHR_android_surface`, so surface creation must fail
    /// cleanly — never panic, never pretend a surface exists. The
    /// dangling pointer is never dereferenced: wgpu-hal checks for
    /// the extension first (see `create_surface_android`).
    fn android_mock_handles() -> (
        raw_window_handle::RawWindowHandle,
        raw_window_handle::RawDisplayHandle,
    ) {
        let window = raw_window_handle::RawWindowHandle::AndroidNdk(
            raw_window_handle::AndroidNdkWindowHandle::new(std::ptr::NonNull::dangling()),
        );
        let display = raw_window_handle::RawDisplayHandle::Android(
            raw_window_handle::AndroidDisplayHandle::new(),
        );
        (window, display)
    }

    #[test]
    fn surface_creation_from_unsupported_handle_reports_error_without_panicking() {
        let mut renderer = Renderer::new().unwrap();
        let (window, display) = android_mock_handles();
        let err = renderer
            .create_presenter(window, display, 64, 64)
            .expect_err("an Android handle on a Linux host must not yield a surface");
        let msg = format!("{err:#}");
        eprintln!("mock-handle surface creation failed as expected: {msg}");
        assert!(
            msg.contains("android_surface"),
            "error must name the missing support, got: {msg}"
        );
    }

    #[test]
    fn surface_creation_rejects_zero_size_before_touching_wgpu() {
        // `Surface::configure` panics on a zero dimension; the size
        // guard must fire first, before any surface is created.
        let mut renderer = Renderer::new().unwrap();
        let (window, display) = android_mock_handles();
        let err = renderer
            .create_presenter(window, display, 0, 64)
            .expect_err("zero-width surface creation must fail");
        assert!(
            format!("{err:#}").contains("width and height"),
            "error must name the size problem, got: {err:#}"
        );
    }

    /// A real X11 window (under Xvfb in VM runs) so the surface
    /// tests present for real instead of faking it. `None` when no
    /// X display is available — the surface tests then skip with a
    /// note instead of failing, so plain `cargo test` without X
    /// still passes. Run under `xvfb-run -a` for the real test.
    #[cfg(target_os = "linux")]
    struct X11Window {
        display: *mut x11::xlib::Display,
        window: x11::xlib::Window,
        screen: std::os::raw::c_int,
    }

    #[cfg(target_os = "linux")]
    impl X11Window {
        fn open(width: u32, height: u32) -> Option<Self> {
            if std::env::var_os("DISPLAY").is_none() {
                return None;
            }
            unsafe {
                let display = x11::xlib::XOpenDisplay(std::ptr::null());
                if display.is_null() {
                    return None;
                }
                let screen = x11::xlib::XDefaultScreen(display);
                let root = x11::xlib::XRootWindow(display, screen);
                let window =
                    x11::xlib::XCreateSimpleWindow(display, root, 0, 0, width, height, 0, 0, 0);
                if window == 0 {
                    x11::xlib::XCloseDisplay(display);
                    return None;
                }
                x11::xlib::XMapWindow(display, window);
                x11::xlib::XFlush(display);
                Some(Self {
                    display,
                    window,
                    screen,
                })
            }
        }

        fn raw_handles(
            &self,
        ) -> (
            raw_window_handle::RawWindowHandle,
            raw_window_handle::RawDisplayHandle,
        ) {
            let display_ptr =
                std::ptr::NonNull::new(self.display.cast()).expect("X display pointer");
            (
                raw_window_handle::RawWindowHandle::Xlib(raw_window_handle::XlibWindowHandle::new(
                    self.window,
                )),
                raw_window_handle::RawDisplayHandle::Xlib(
                    raw_window_handle::XlibDisplayHandle::new(Some(display_ptr), self.screen),
                ),
            )
        }
    }

    #[cfg(target_os = "linux")]
    impl Drop for X11Window {
        fn drop(&mut self) {
            unsafe {
                x11::xlib::XDestroyWindow(self.display, self.window);
                x11::xlib::XCloseDisplay(self.display);
            }
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn x11_surface_presents_and_counts_frames() {
        let Some(win) = X11Window::open(320, 240) else {
            eprintln!("SKIP x11_surface_presents_and_counts_frames: no X display (run under xvfb-run -a for the real surface test)");
            return;
        };
        let mut renderer = Renderer::new().unwrap();
        let (raw_window, raw_display) = win.raw_handles();
        let mut presenter = renderer
            .create_presenter(raw_window, raw_display, 320, 240)
            .expect("lavapipe must present to a real X11 window under Xvfb");
        eprintln!(
            "surface format: {:?}, size: {:?}",
            presenter.format(),
            presenter.size()
        );
        let scene = example_scene();
        assert_eq!(presenter.presents(), 0, "no frames presented yet");
        assert!(
            renderer
                .render_presented(&mut presenter, &scene, &[])
                .unwrap(),
            "first frame must present"
        );
        assert_eq!(
            presenter.presents(),
            1,
            "exactly one present per rendered frame"
        );
        assert!(
            renderer
                .render_presented(&mut presenter, &scene, &[])
                .unwrap(),
            "second frame must present"
        );
        assert_eq!(presenter.presents(), 2);
        // The headless readback path is untouched by the surface:
        // the same renderer still renders offscreen pixels
        // afterwards, even when the surface format differs from the
        // headless format (its own pipeline set was built lazily).
        let px = renderer.render_to_image(&scene, 64, 64).unwrap();
        assert_eq!(px.len(), 64 * 64 * 4);
        let bg = expected_background_bytes(scene.background);
        assert!(
            count_non_background_pixels(&px, bg, 4) > 0,
            "headless render after presenting must still draw the scene"
        );
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn x11_surface_resize_reconfigures() {
        let Some(win) = X11Window::open(320, 240) else {
            eprintln!("SKIP x11_surface_resize_reconfigures: no X display (run under xvfb-run -a for the real surface test)");
            return;
        };
        let mut renderer = Renderer::new().unwrap();
        let (raw_window, raw_display) = win.raw_handles();
        let mut presenter = renderer
            .create_presenter(raw_window, raw_display, 320, 240)
            .expect("lavapipe must present to a real X11 window under Xvfb");
        renderer
            .resize_presenter(&mut presenter, 640, 480)
            .expect("resize must reconfigure without error");
        assert_eq!(presenter.size(), (640, 480));
        assert!(
            renderer
                .render_presented(&mut presenter, &blank_scene(), &[])
                .unwrap(),
            "a frame after resize must present"
        );
        assert_eq!(presenter.presents(), 1);
        // A zero-size resize is rejected, not a configure panic, and
        // leaves the previous size in place.
        assert!(
            renderer.resize_presenter(&mut presenter, 0, 480).is_err(),
            "zero-width resize must fail"
        );
        assert_eq!(presenter.size(), (640, 480));
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn x11_surface_loop_presents_once_per_frame() {
        // The Android render loop calls `render_presented` once per
        // frame it renders; simulate that loop here and count.
        let Some(win) = X11Window::open(320, 240) else {
            eprintln!("SKIP x11_surface_loop_presents_once_per_frame: no X display (run under xvfb-run -a for the real surface test)");
            return;
        };
        let mut renderer = Renderer::new().unwrap();
        let (raw_window, raw_display) = win.raw_handles();
        let mut presenter = renderer
            .create_presenter(raw_window, raw_display, 320, 240)
            .expect("lavapipe must present to a real X11 window under Xvfb");
        let scene = blank_scene();
        for i in 0..3 {
            assert!(
                renderer
                    .render_presented(&mut presenter, &scene, &[])
                    .unwrap(),
                "loop frame {i} must present"
            );
            assert_eq!(
                presenter.presents(),
                (i + 1) as u64,
                "present count must track rendered frames exactly"
            );
        }
    }
}
