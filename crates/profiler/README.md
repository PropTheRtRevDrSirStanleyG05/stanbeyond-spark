# profiler

In-editor profiler (Phase 1, item 4): frame time, draw calls, physics
cost, VRAM estimate, per-system breakdown, and plain-language
"what's slow" hints. It wraps/times the existing systems — it
times physics directly and consumes the renderer's measured draw-call
count and device limits. VRAM use remains an explicitly labelled estimate.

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
    max_texture_dimension_2d: Some(renderer.device_limits().max_texture_dimension_2d),
    total_memory_bytes: None,              // wgpu does not expose this; None is normal
});

// Per frame:
profiler.begin_frame();
profiler.step_physics_timed(&mut world, dt);          // times the real step
let t0 = Instant::now();
let _pixels = renderer.render_to_image(&scene, 1280, 720)?;
profiler.record_render(t0.elapsed(), renderer.last_draw_calls());
profiler.record_scene(&scene, 1280, 720);             // VRAM estimate; preserves measured draw calls
let report = profiler.end_frame();                    // <-- display this
```

`Profiler::time("script", || ...)` times any other system the same way.

## What is measured vs estimated (honest labels)

| Value | Status |
|---|---|
| Frame time, per-system durations | Measured (wall clock, `Instant`) |
| Physics cost | Measured — real `PhysicsWorld::step` timed |
| Render cost | Measured by the shell timing `render_to_image` |
| Draw calls | **Measured** from renderer commands via `Renderer::last_draw_calls()`; counts scene, shadow, and overlay draw submissions, not objects. `estimate_draw_calls` remains a fallback for hosts without a renderer counter. |
| VRAM | **Estimated** from the scene (assumed 1,000 verts × 32 B per visible 3D object, 256×256 RGBA per visible sprite, one 1024² depth map when a visible shadow-enabled directional light exists, double-buffered framebuffer) — wgpu exposes no "VRAM used" counter in v0.1 |

In v0.1, at most one visible shadow-enabled directional light casts
shadows. Point/spot lights and hidden lights do not cast. Text joins
the sprite quad submission group; it adds no separate estimated texture
allocation.

VRAM is labelled as an estimate in every report and hint; it is never
presented as a GPU measurement.

## Renderer integration

The renderer exposes two measurements/accessors:

- `Renderer::last_draw_calls()` returns the actual number of draw
  commands recorded for the most recent rendered frame (scene,
  shadow, and overlay).
- `Renderer::device_limits()` returns the negotiated wgpu device
  limits, including `max_texture_dimension_2d`.

Only `estimate_vram_bytes` remains a stand-in; wgpu does not expose
allocated VRAM usage on all backends.

## Verification

`cargo test -p profiler` — focused tests cover breakdown sums to frame time
(systems + unaccounted == frame time, shares ~1.0); hints fire on a
deliberately slow synthetic workload (physics 75% of frame) and stay
silent on a trivial scene (plus draw-call and VRAM-pressure rules);
a real 301-body physics step is timed and recorded (share > 50%);
draw-call estimate (batched quad/cube groups, eligible shadow pass);
VRAM estimate scaling (empty scene == framebuffer only); rolling
avg/p95/max/fps stats.
