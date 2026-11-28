# profiler

In-editor profiler (Phase 1, item 4): frame time, draw calls, physics
cost, VRAM estimate, per-system breakdown, and plain-language
"what's slow" hints. It wraps/times the existing systems — it
modifies no renderer or physics code.

## The struct the shell displays: `FrameReport`

One serde-serializable struct per frame. The shell should render it
directly (frame time vs budget, per-system bars, draw calls, VRAM
estimate, hints list). No other struct needs displaying.

```rust
pub struct FrameReport {
    pub frame_index: u64,
    pub frame_time: Duration,        // wall clock for the frame
    pub frame_budget: Duration,      // default 16.7 ms (60 fps)
    pub systems: Vec<SystemTiming>,  // { name, duration, share } — slowest first
    pub unaccounted: Duration,       // frame time not covered by any system
    pub draw_calls: u32,
    pub vram_estimate_bytes: u64,    // ESTIMATE, not a GPU measurement
    pub vram_budget_bytes: Option<u64>,
    pub hints: Vec<ProfilerHint>,    // { code, message, severity }
    pub avg_frame_time: Duration,    // rolling average
    pub p95_frame_time: Duration,
    pub max_frame_time: Duration,
    pub fps: f64,
}
```

Example hint: `"physics took 75% of the frame (15.0 ms) — try fewer
dynamic bodies, simpler colliders (Box instead of Mesh), or fewer
substeps"`.

## How the shell wires it (per frame)

```rust
use profiler::Profiler;

let mut profiler = Profiler::new();
profiler.set_adapter_budget(&AdapterBudget {
    adapter_name: renderer.adapter_info().name.clone(),
    backend: format!("{:?}", renderer.adapter_info().backend),
    max_texture_dimension_2d: Some(8192), // from device.limits()
    total_memory_bytes: None,              // wgpu does not expose this; None is normal
});

// Per frame:
profiler.begin_frame();
profiler.step_physics_timed(&mut world, dt);          // times the real step
let t0 = Instant::now();
let _pixels = renderer.render_to_image(&scene, 1280, 720)?;
profiler.record_render(t0.elapsed(), profiler::estimate_draw_calls(&scene));
profiler.record_scene(&scene, 1280, 720);             // draw calls + VRAM estimate
let report = profiler.end_frame();                    // <-- display this
```

`Profiler::time("script", || ...)` times any other system the same way.

## What is measured vs estimated (honest labels)

| Value | Status |
|---|---|
| Frame time, per-system durations | Measured (wall clock, `Instant`) |
| Physics cost | Measured — real `PhysicsWorld::step` timed |
| Render cost | Measured by the shell timing `render_to_image` |
| Draw calls | **Estimated** from the scene (1 per visible object + 1 per object per shadow-casting light) — the renderer exposes no counter in v0.1 |
| VRAM | **Estimated** from the scene (assumed 1,000 verts × 32 B per 3D object, 256×256 RGBA per sprite, 1024² depth map per shadow light, double-buffered framebuffer) — wgpu exposes no "VRAM used" counter in v0.1 |

Both estimates are labelled as estimates in every report and hint;
they are never presented as GPU measurements.

## Renderer seam (for the renderer worker — this crate does not edit it)

To replace the two estimates with measurements, the renderer needs
to expose, per `render_to_image` call:

1. A draw-call count (e.g. `Renderer::last_draw_calls(&self) -> u32`,
   incremented per `draw_indexed`/pass in the render encoder).
2. Device limits (`Renderer::device_limits(&self) -> wgpu::Limits`)
   so the shell can fill `AdapterBudget::max_texture_dimension_2d`
   from real hardware instead of a constant.

Until those land, `estimate_draw_calls` / `estimate_vram_bytes` are
the documented stand-ins, and their formulas are in the rustdoc.

## Verification

`cargo test -p profiler` — 6 tests: breakdown sums to frame time
(systems + unaccounted == frame time, shares ~1.0); hints fire on a
deliberately slow synthetic workload (physics 75% of frame) and stay
silent on a trivial scene (plus draw-call and VRAM-pressure rules);
a real 301-body physics step is timed and recorded (share > 50%);
draw-call estimate (visible objects + shadow pass, hidden excluded);
VRAM estimate scaling (empty scene == framebuffer only); rolling
avg/p95/max/fps stats.
