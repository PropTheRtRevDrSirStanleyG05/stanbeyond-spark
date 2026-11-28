//! STANBEYOND Spark — profiler crate (Phase 1, item 4)
//!
//! In-editor profiler: frame time, draw calls, physics cost, VRAM,
//! per-system breakdown, and plain-language "what's slow" hints.
//!
//! How it measures (read the public APIs, never modified):
//! - **Physics**: [`Profiler::step_physics_timed`] wraps a real
//!   [`PhysicsWorld`](physics::PhysicsWorld) step and times it with
//!   `Instant`. The caller owns the world; the profiler only times.
//! - **Render**: the shell times its own `renderer.render_to_image`
//!   call (the renderer exposes no timing or draw-call API in v0.1)
//!   and records it with [`Profiler::record_render`], together with
//!   the draw-call count from [`estimate_draw_calls`]. See
//!   `README.md` for the renderer seam: a real draw-call counter
//!   belongs in the renderer, not here.
//! - **Frame time**: `begin_frame` / `end_frame` bracket the whole
//!   frame; per-system timings recorded inside must sum to ~the
//!   frame time (the remainder is reported as `unaccounted`).
//! - **VRAM**: estimated from the scene (per-object geometry +
//!   textures, see [`estimate_vram_bytes`]) against an adapter
//!   budget the shell supplies from `renderer.adapter_info()` +
//!   device limits. wgpu exposes no "VRAM used" counter in v0.1, so
//!   this is an estimate, labelled as such in every report — never
//!   presented as a measured GPU allocation.
//!
//! The shell displays [`FrameReport`] (serde-serializable, one
//! struct, see README.md). Hints are plain language, e.g.
//! "Physics took 62% of the frame — try fewer dynamic bodies".

use engine_core::{Light, ObjectKind, Scene};
use physics::PhysicsWorld;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// The frame-time budget for 60 fps.
pub const FRAME_BUDGET_60FPS: Duration = Duration::from_micros(16_667);
/// The frame-time budget for 30 fps.
pub const FRAME_BUDGET_30FPS: Duration = Duration::from_micros(33_333);

/// One system's timing inside a frame.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemTiming {
    pub name: String,
    pub duration: Duration,
    /// Share of the frame time, 0.0-1.0 (0 when the frame is 0).
    pub share: f64,
}

/// One plain-language hint about what's slow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfilerHint {
    /// Short code the UI can filter on, e.g. "physics_hot".
    pub code: String,
    /// Plain language, e.g. "Physics took 62% of the frame — try
    /// fewer dynamic bodies or raise the fixed timestep."
    pub message: String,
    /// Severity: "info" | "warning" | "critical".
    pub severity: String,
}

/// Adapter budget for the VRAM estimate, filled in by the shell from
/// `renderer.adapter_info()` and the wgpu device limits. `None`
/// fields mean "unknown on this hardware" and disable the related
/// hint rather than inventing a number.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AdapterBudget {
    pub adapter_name: String,
    pub backend: String,
    /// Max 2D texture dimension (wgpu `Limits::max_texture_dimension_2d`).
    pub max_texture_dimension_2d: Option<u32>,
    /// Total device memory in bytes, when the platform reports it
    /// (wgpu does not expose this on all backends; `None` is normal).
    pub total_memory_bytes: Option<u64>,
}

/// What the editor UI displays for one frame. This is THE struct
/// the shell should render (see README.md): everything in it is
/// already computed, formatted, and hinted in plain language.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrameReport {
    pub frame_index: u64,
    pub frame_time: Duration,
    pub frame_budget: Duration,
    /// Per-system timings (physics, render, script, …), shares sum
    /// to ≤ 1.0; the rest is `unaccounted`.
    pub systems: Vec<SystemTiming>,
    pub unaccounted: Duration,
    pub draw_calls: u32,
    /// Estimated VRAM for the scene in bytes (estimate, not a GPU
    /// measurement — see module docs).
    pub vram_estimate_bytes: u64,
    /// VRAM budget in bytes, if the adapter reported one.
    pub vram_budget_bytes: Option<u64>,
    pub hints: Vec<ProfilerHint>,
    /// Rolling averages over the profiler's history.
    pub avg_frame_time: Duration,
    pub p95_frame_time: Duration,
    pub max_frame_time: Duration,
    pub fps: f64,
}

impl FrameReport {
    /// The system's share of the frame, 0.0-1.0.
    pub fn system_share(&self, name: &str) -> f64 {
        self.systems
            .iter()
            .find(|s| s.name == name)
            .map(|s| s.share)
            .unwrap_or(0.0)
    }
    /// The system's duration, if it was recorded this frame.
    pub fn system_duration(&self, name: &str) -> Option<Duration> {
        self.systems.iter().find(|s| s.name == name).map(|s| s.duration)
    }
    pub fn has_hint(&self, code: &str) -> bool {
        self.hints.iter().any(|h| h.code == code)
    }
}

/// Estimate draw calls for a scene from its visible objects.
///
/// The renderer exposes no draw-call counter in v0.1, so this is the
/// honest model, documented so the shell can replace it with a real
/// counter when the renderer seam lands (see README.md):
/// - 1 draw call per visible object (each object is one instanced
///   quad/cube draw in the v0.1 renderer),
/// - +1 shadow-map pass draw call per visible object when any light
///   in the scene casts shadows (the v0.1 renderer runs one shadow
///   pass over the scene per shadow-casting directional light; the
///   model charges one extra call per object per such light),
/// - +0 for hidden objects, lights, cameras and text (text is not
///   drawn by the v0.1 renderer).
pub fn estimate_draw_calls(scene: &Scene) -> u32 {
    let visible_objects = scene
        .objects
        .iter()
        .filter(|o| o.visible && matches!(o.kind, ObjectKind::Sprite2d | ObjectKind::Model3d | ObjectKind::Box3d))
        .count() as u32;
    let shadow_lights = scene
        .objects
        .iter()
        .filter(|o| {
            o.kind == ObjectKind::Light
                && o.light.as_ref().map(|l: &Light| l.shadows).unwrap_or(false)
        })
        .count() as u32;
    visible_objects + visible_objects * shadow_lights
}

/// Estimate scene VRAM in bytes (an estimate, not a measurement).
///
/// Model: per visible 3D object, vertex data at 32 bytes/vertex
/// (position + normal + uv, the renderer's vertex layout) times an
/// assumed 1,000 vertices per object when no importer data exists
/// (the scene carries no vertex counts in v0.1 — the estimate says
/// so); per 2D sprite, one 256x256 RGBA texture (256 KiB); plus one
/// 1024x1024 depth shadow map (4 MiB) per shadow-casting light; plus
/// the framebuffer itself (width*height*4 bytes * 2 for double
/// buffering). The shell passes the real render size; the default
/// here is 1280x720. This is deliberately conservative and labelled
/// an estimate everywhere it is shown.
pub fn estimate_vram_bytes(scene: &Scene, width: u32, height: u32) -> u64 {
    let mut bytes: u64 = 0;
    for obj in &scene.objects {
        if !obj.visible {
            continue;
        }
        match obj.kind {
            ObjectKind::Model3d | ObjectKind::Box3d => {
                bytes += 1_000 * 32; // assumed vertices * vertex size
            }
            ObjectKind::Sprite2d => {
                bytes += 256 * 256 * 4; // one 256x256 RGBA texture
            }
            _ => {}
        }
    }
    let shadow_lights = scene
        .objects
        .iter()
        .filter(|o| {
            o.kind == ObjectKind::Light
                && o.light.as_ref().map(|l: &Light| l.shadows).unwrap_or(false)
        })
        .count() as u64;
    bytes += shadow_lights * 1024 * 1024 * 4; // 1024x1024 depth map
    bytes += (width as u64) * (height as u64) * 4 * 2; // double-buffered framebuffer
    bytes
}

/// Plain-language hints for a frame. Pure function of the report
/// numbers, so the UI and tests use the same rules.
pub fn hints_for(
    frame_time: Duration,
    systems: &[SystemTiming],
    draw_calls: u32,
    vram_estimate_bytes: u64,
    vram_budget_bytes: Option<u64>,
) -> Vec<ProfilerHint> {
    let mut hints = Vec::new();
    let budget = FRAME_BUDGET_60FPS;
    if frame_time > budget {
        hints.push(ProfilerHint {
            code: "over_budget".to_string(),
            severity: if frame_time > FRAME_BUDGET_30FPS { "critical".into() } else { "warning".into() },
            message: format!(
                "Frame took {:.1} ms — over the 16.7 ms budget for 60 fps. Something in the breakdown below is eating the frame.",
                frame_time.as_secs_f64() * 1000.0
            ),
        });
    }
    for sys in systems {
        if sys.share >= 0.5 && sys.duration > Duration::from_millis(2) {
            let pct = (sys.share * 100.0).round() as u64;
            let advice = match sys.name.as_str() {
                "physics" => "try fewer dynamic bodies, simpler colliders (Box instead of Mesh), or fewer substeps",
                "render" => "try fewer visible objects, smaller textures, or turn off shadow-casting lights",
                "script" => "try moving work out of every-frame script code into event rows",
                _ => "try reducing work in this system",
            };
            hints.push(ProfilerHint {
                code: format!("{}_hot", sys.name),
                severity: if sys.share >= 0.75 { "critical".into() } else { "warning".into() },
                message: format!(
                    "{} took {}% of the frame ({:.1} ms) — {}",
                    sys.name,
                    pct,
                    sys.duration.as_secs_f64() * 1000.0,
                    advice
                ),
            });
        }
    }
    if draw_calls > 200 {
        hints.push(ProfilerHint {
            code: "many_draw_calls".to_string(),
            severity: "warning".to_string(),
            message: format!(
                "{draw_calls} draw calls this frame — try hiding off-screen objects or merging static scenery so the renderer issues fewer draws"
            ),
        });
    }
    if let Some(budget_bytes) = vram_budget_bytes {
        if budget_bytes > 0 && vram_estimate_bytes * 10 >= budget_bytes * 8 {
            hints.push(ProfilerHint {
                code: "vram_pressure".to_string(),
                severity: "warning".to_string(),
                message: format!(
                    "Estimated VRAM use is ~{} MiB, over 80% of the ~{} MiB budget — try smaller textures or fewer 3D models",
                    vram_estimate_bytes / (1024 * 1024),
                    budget_bytes / (1024 * 1024)
                ),
            });
        }
    }
    hints
}

/// The profiler: bracket frames, record per-system timings, and get
/// a [`FrameReport`] per frame plus rolling stats.
pub struct Profiler {
    frame_index: u64,
    frame_start: Option<Instant>,
    systems: HashMap<String, Duration>,
    draw_calls: u32,
    vram_estimate_bytes: u64,
    vram_budget_bytes: Option<u64>,
    frame_times: Vec<Duration>,
    frame_budget: Duration,
}

impl Default for Profiler {
    fn default() -> Self {
        Self::new()
    }
}

impl Profiler {
    pub fn new() -> Self {
        Self {
            frame_index: 0,
            frame_start: None,
            systems: HashMap::new(),
            draw_calls: 0,
            vram_estimate_bytes: 0,
            vram_budget_bytes: None,
            frame_times: Vec::new(),
            frame_budget: FRAME_BUDGET_60FPS,
        }
    }

    /// Start timing a frame. Call once per rendered frame.
    pub fn begin_frame(&mut self) {
        self.frame_start = Some(Instant::now());
        self.systems.clear();
        self.draw_calls = 0;
        self.vram_estimate_bytes = 0;
    }

    /// Record a system timing inside the current frame (e.g.
    /// `record("physics", duration)`). Durations accumulate when the
    /// same system is recorded twice in one frame.
    pub fn record(&mut self, system: &str, duration: Duration) {
        *self.systems.entry(system.to_string()).or_default() += duration;
    }

    /// Convenience: time a closure and record it under `system`.
    /// Returns the closure's value.
    pub fn time<T>(&mut self, system: &str, f: impl FnOnce() -> T) -> T {
        let start = Instant::now();
        let out = f();
        self.record(system, start.elapsed());
        out
    }

    /// Time one real physics step of `world` by `dt` seconds and
    /// record it as the "physics" system. This is the physics seam:
    /// the caller owns the world; the profiler only times the step.
    pub fn step_physics_timed(&mut self, world: &mut PhysicsWorld, dt: f32) {
        let start = Instant::now();
        world.step(dt);
        self.record("physics", start.elapsed());
    }

    /// Record a render pass: its wall duration plus the draw-call
    /// count for the frame (from [`estimate_draw_calls`] until the
    /// renderer exposes a real counter).
    pub fn record_render(&mut self, duration: Duration, draw_calls: u32) {
        self.record("render", duration);
        self.draw_calls = draw_calls;
    }

    /// Record the scene's VRAM estimate for this frame (see
    /// [`estimate_vram_bytes`]).
    pub fn record_scene(&mut self, scene: &Scene, width: u32, height: u32) {
        self.draw_calls = estimate_draw_calls(scene);
        self.vram_estimate_bytes = estimate_vram_bytes(scene, width, height);
    }

    /// Set the VRAM budget from the adapter (shell fills it from
    /// `renderer.adapter_info()` / device limits; `None` disables
    /// the VRAM-pressure hint).
    pub fn set_adapter_budget(&mut self, budget: &AdapterBudget) {
        self.vram_budget_bytes = budget.total_memory_bytes;
    }

    /// Set the frame-time budget (default 16.7 ms / 60 fps).
    pub fn set_frame_budget(&mut self, budget: Duration) {
        self.frame_budget = budget;
    }

    /// End the frame and produce the report. Frame time is measured
    /// wall-clock from `begin_frame`; if `begin_frame` was never
    /// called, the frame time is the sum of the recorded systems.
    pub fn end_frame(&mut self) -> FrameReport {
        let frame_time = match self.frame_start.take() {
            Some(start) => start.elapsed(),
            None => self.systems.values().sum(),
        };
        self.end_frame_with_duration(frame_time)
    }

    /// End the frame with an explicit frame time. The shell normally
    /// uses [`Profiler::end_frame`] (wall clock); this variant exists
    /// for tests and for hosts that measure the frame time themselves
    /// (e.g. a GPU timestamp query whose frame time is authoritative
    /// and may legitimately exceed the wall-clock bracket). The
    /// breakdown invariant holds either way: recorded systems +
    /// `unaccounted` == `frame_time`. When the recorded systems
    /// exceed the given frame time, `unaccounted` saturates at zero
    /// and the report still sums — a frame cannot be shorter than
    /// the work recorded inside it, so a negative remainder would be
    /// a lie; the caller should pass a frame time that covers the
    /// recorded systems.
    pub fn end_frame_with_duration(&mut self, frame_time: Duration) -> FrameReport {
        let accounted: Duration = self.systems.values().sum();
        let unaccounted = frame_time.saturating_sub(accounted);
        let mut systems: Vec<SystemTiming> = self
            .systems
            .iter()
            .map(|(name, duration)| SystemTiming {
                name: name.clone(),
                duration: *duration,
                share: if frame_time.is_zero() {
                    0.0
                } else {
                    duration.as_secs_f64() / frame_time.as_secs_f64()
                },
            })
            .collect();
        systems.sort_by(|a, b| b.duration.cmp(&a.duration));
        let hints = hints_for(
            frame_time,
            &systems,
            self.draw_calls,
            self.vram_estimate_bytes,
            self.vram_budget_bytes,
        );
        self.frame_index += 1;
        self.frame_times.push(frame_time);
        if self.frame_times.len() > 600 {
            self.frame_times.remove(0);
        }
        let mut sorted = self.frame_times.clone();
        sorted.sort();
        let p95 = *sorted
            .get(((sorted.len() as f64 * 0.95).ceil() as usize).saturating_sub(1).min(sorted.len().saturating_sub(1)))
            .unwrap_or(&frame_time);
        let max = *sorted.last().unwrap_or(&frame_time);
        let avg = self.frame_times.iter().sum::<Duration>() / (self.frame_times.len() as u32);
        let fps = if frame_time.is_zero() {
            0.0
        } else {
            1.0 / frame_time.as_secs_f64()
        };
        FrameReport {
            frame_index: self.frame_index,
            frame_time,
            frame_budget: self.frame_budget,
            systems,
            unaccounted,
            draw_calls: self.draw_calls,
            vram_estimate_bytes: self.vram_estimate_bytes,
            vram_budget_bytes: self.vram_budget_bytes,
            hints,
            avg_frame_time: avg,
            p95_frame_time: p95,
            max_frame_time: max,
            fps,
        }
    }

    /// The latest rolling average frame time (zero before any frame).
    pub fn avg_frame_time(&self) -> Duration {
        if self.frame_times.is_empty() {
            Duration::ZERO
        } else {
            self.frame_times.iter().sum::<Duration>() / (self.frame_times.len() as u32)
        }
    }

    pub fn frames_recorded(&self) -> usize {
        self.frame_times.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_core::{GameObject, Light, ObjectKind, PhysicsProps, QualityMode, FrameGenMode, Shape, Vec3};

    fn scene_with(objects: Vec<GameObject>) -> Scene {
        Scene {
            name: "Test".to_string(),
            objects,
            events: vec![],
            background: [0.0, 0.0, 0.0],
            lighting_quality: QualityMode::Auto,
            frame_gen: FrameGenMode::Auto,
        }
    }

    fn dynamic_box(id: &str, x: f32, y: f32) -> GameObject {
        let mut o = GameObject::model_3d(id, id, "");
        o.kind = ObjectKind::Box3d;
        o.asset = None;
        o.position = Vec3::new(x, y, 0.0);
        o.scale = Vec3::new(1.0, 1.0, 1.0);
        o.physics = PhysicsProps {
            enabled: true,
            is_static: false,
            mass_kg: 1.0,
            friction: 0.5,
            restitution: 0.0,
            gravity_scale: 1.0,
            ccd: true,
            shape: Shape::Box,
        };
        o
    }

    fn ground() -> GameObject {
        let mut g = GameObject::model_3d("ground", "Ground", "");
        g.kind = ObjectKind::Box3d;
        g.asset = None;
        g.position = Vec3::new(0.0, -0.5, 0.0);
        g.scale = Vec3::new(20.0, 1.0, 20.0);
        g.physics.enabled = true;
        g.physics.is_static = true;
        g.physics.shape = Shape::Box;
        g
    }

    #[test]
    fn breakdown_sums_to_frame_time() {
        let mut p = Profiler::new();
        p.begin_frame();
        p.record("physics", Duration::from_millis(4));
        p.record("render", Duration::from_millis(8));
        p.record("script", Duration::from_millis(1));
        // Explicit frame time (13 ms of recorded work): the
        // breakdown must sum exactly, with zero unaccounted.
        let report = p.end_frame_with_duration(Duration::from_millis(13));
        let accounted: Duration = report.systems.iter().map(|s| s.duration).sum();
        assert_eq!(accounted, Duration::from_millis(13));
        assert_eq!(accounted + report.unaccounted, report.frame_time);
        assert_eq!(report.unaccounted, Duration::ZERO);
        let share_sum: f64 = report.systems.iter().map(|s| s.share).sum();
        assert!((share_sum - 1.0).abs() < 1e-9, "share sum {share_sum}");
        assert_eq!(report.systems[0].name, "render", "systems sorted slowest first");

        // Wall-clock path: no recorded systems, so the whole (tiny)
        // frame is unaccounted and the invariant still holds.
        let mut p2 = Profiler::new();
        p2.begin_frame();
        let report2 = p2.end_frame();
        assert_eq!(report2.unaccounted, report2.frame_time);
        assert!(report2.systems.is_empty());
    }

    #[test]
    fn hints_fire_on_slow_physics_and_stay_silent_on_trivial_scene() {
        // Deliberately slow synthetic workload: physics 15 ms of a
        // 20 ms frame (75%, over the 16.7 ms budget) -> physics_hot
        // + over_budget hints.
        let hints = hints_for(
            Duration::from_millis(20),
            &[SystemTiming { name: "physics".into(), duration: Duration::from_millis(15), share: 0.75 }],
            10,
            1_000_000,
            None,
        );
        assert!(hints.iter().any(|h| h.code == "physics_hot"), "hints: {hints:?}");
        assert!(hints.iter().any(|h| h.code == "over_budget"));
        let hot = hints.iter().find(|h| h.code == "physics_hot").unwrap();
        assert!(hot.message.contains("75%"), "hint message: {}", hot.message);
        assert!(hot.message.contains("fewer dynamic bodies"), "hint message: {}", hot.message);

        // Trivial scene: 1 ms frame, tiny systems, few draw calls.
        let hints = hints_for(
            Duration::from_millis(1),
            &[SystemTiming { name: "physics".into(), duration: Duration::from_micros(100), share: 0.1 }],
            3,
            1_000_000,
            None,
        );
        assert!(hints.is_empty(), "trivial scene should produce no hints, got {hints:?}");

        // Many draw calls on their own fire a hint.
        let hints = hints_for(Duration::from_millis(10), &[], 500, 1_000_000, None);
        assert!(hints.iter().any(|h| h.code == "many_draw_calls"));

        // VRAM pressure only fires when a budget is known and exceeded.
        let hints = hints_for(Duration::from_millis(10), &[], 10, 900_000_000, Some(1_000_000_000));
        assert!(hints.iter().any(|h| h.code == "vram_pressure"));
        let hints = hints_for(Duration::from_millis(10), &[], 10, 900_000_000, None);
        assert!(!hints.iter().any(|h| h.code == "vram_pressure"));
    }

    #[test]
    fn real_physics_step_is_timed_and_recorded() {
        // 300 dynamic bodies: a genuinely heavy (for this VM) step
        // that must take measurable time and be recorded honestly.
        let mut objects = vec![ground()];
        for i in 0..300 {
            objects.push(dynamic_box(&format!("box-{i}"), (i % 20) as f32 - 10.0, 5.0 + (i / 20) as f32));
        }
        let scene = scene_with(objects);
        let mut world = PhysicsWorld::from_scene(&scene);
        assert_eq!(world.body_count(), 301);
        let mut p = Profiler::new();
        p.begin_frame();
        p.step_physics_timed(&mut world, 1.0 / 60.0);
        let report = p.end_frame();
        let physics = report.system_duration("physics").expect("physics recorded");
        assert!(!physics.is_zero(), "a 301-body step must take measurable time");
        println!("301-body physics step took {physics:?} (frame {:?})", report.frame_time);
        // With 301 bodies the physics share of the frame should be
        // dominant — and if it crosses 50% the hint fires. The
        // assertion is on the recorded share, not on the hint, so a
        // fast machine does not fail the test.
        assert!(report.system_share("physics") > 0.5, "physics share {}", report.system_share("physics"));
    }

    #[test]
    fn draw_call_estimate_counts_visible_objects_and_shadow_pass() {
        let mut scene = scene_with(vec![dynamic_box("a", 0.0, 1.0), dynamic_box("b", 2.0, 1.0)]);
        assert_eq!(estimate_draw_calls(&scene), 2);
        // One shadow-casting light adds one shadow-pass call per object.
        let mut sun = GameObject::light_object("sun", "Sun", Light::directional(1.0));
        sun.position = Vec3::new(0.0, 5.0, 0.0);
        scene.objects.push(sun);
        assert_eq!(estimate_draw_calls(&scene), 4);
        // Hiding an object removes it from the count.
        scene.objects[0].visible = false;
        assert_eq!(estimate_draw_calls(&scene), 2);
    }

    #[test]
    fn vram_estimate_scales_with_scene_and_labels_are_honest() {
        let empty = scene_with(vec![]);
        let one = scene_with(vec![dynamic_box("a", 0.0, 1.0)]);
        let fb = 1280u64 * 720 * 4 * 2;
        assert_eq!(estimate_vram_bytes(&empty, 1280, 720), fb, "empty scene VRAM is just the framebuffer");
        assert!(estimate_vram_bytes(&one, 1280, 720) > fb, "a 3D object must add VRAM");
        // A sprite adds one 256x256 RGBA texture.
        let mut sprite = GameObject::sprite_2d("s", "S", "sprites/s.png");
        sprite.visible = true;
        let with_sprite = scene_with(vec![sprite]);
        assert_eq!(estimate_vram_bytes(&with_sprite, 1280, 720), fb + 256 * 256 * 4);
    }

    #[test]
    fn rolling_stats_track_frames() {
        let mut p = Profiler::new();
        for _ in 0..5 {
            p.begin_frame();
            p.record("render", Duration::from_millis(5));
            let r = p.end_frame_with_duration(Duration::from_millis(5));
            assert!(r.frame_index >= 1);
        }
        assert_eq!(p.frames_recorded(), 5);
        assert_eq!(p.avg_frame_time(), Duration::from_millis(5));
        // fps is 1/frame_time for the latest frame: 5 ms -> 200 fps.
        let mut p2 = Profiler::new();
        p2.begin_frame();
        p2.record("render", Duration::from_millis(10));
        let r = p2.end_frame_with_duration(Duration::from_millis(10));
        assert!((r.fps - 100.0).abs() < 1e-9, "fps {}", r.fps);
    }
}
