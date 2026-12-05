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
//!   call and records it with [`Profiler::record_render`], together
//!   with `renderer.last_draw_calls()`. [`estimate_draw_calls`] remains
//!   available as a fallback for hosts without renderer measurements.
//! - **Frame time**: `begin_frame` / `end_frame` bracket the whole
//!   frame; per-system timings recorded inside are proportionally
//!   capped at the reported frame time (the remainder is `unaccounted`).
//! - **VRAM**: estimated from the scene (per-object geometry +
//!   textures, see [`estimate_vram_bytes`]) against an adapter
//!   budget the shell supplies from `renderer.adapter_info()` +
//!   device limits. wgpu exposes no "VRAM used" counter in v0.1, so
//!   this is an estimate, labelled as such in every report — never
//!   presented as a measured GPU allocation. The grounded variant
//!   ([`estimate_vram_bytes_grounded`], fed by
//!   [`GroundedVramInput`] — which the shell builds from
//!   `renderer.gpu_stats_for_scene`, the renderer's real cache
//!   figures) replaces the assumed per-object numbers with real
//!   uploaded bytes wherever the renderer has them; only objects
//!   the renderer has never uploaded keep an assumption, and the
//!   input says how many those are. The result is still labelled
//!   a grounded *estimate*, not a measurement, because wgpu
//!   exposes no GPU-allocated-bytes counter.
//!
//! The shell displays [`FrameReport`] (serde-serializable, one
//! struct, see README.md). Hints are plain language, e.g.
//! "Physics took 62% of the frame — try fewer dynamic bodies".

use engine_core::{Light, LightType, ObjectKind, Scene};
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
        self.systems
            .iter()
            .find(|s| s.name == name)
            .map(|s| s.duration)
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
/// - Visible sprites and text share one quad submission group; visible
///   3D models and boxes share one cube submission group.
/// - Each nonempty group is submitted once in the scene and, if a
///   shadow caster is active, once in the shadow pass.
/// - v0.1 uses at most the first visible shadow-enabled directional
///   light. Point/spot lights and hidden lights do not cast shadows.
/// - Hidden objects and other non-rendered kinds add no submissions.
pub fn estimate_draw_calls(scene: &Scene) -> u32 {
    let has_quads = scene
        .objects
        .iter()
        .any(|o| o.visible && matches!(o.kind, ObjectKind::Sprite2d | ObjectKind::Text));
    let has_cubes = scene
        .objects
        .iter()
        .any(|o| o.visible && matches!(o.kind, ObjectKind::Model3d | ObjectKind::Box3d));
    let groups = u32::from(has_quads) + u32::from(has_cubes);
    groups * (1 + u32::from(has_shadow_caster(scene)))
}

/// v0.1 supports shadows from at most one visible directional light.
fn has_shadow_caster(scene: &Scene) -> bool {
    scene.objects.iter().any(|o| {
        o.visible
            && o.kind == ObjectKind::Light
            && o.light
                .as_ref()
                .map(|light: &Light| light.shadows && light.light_type == LightType::Directional)
                .unwrap_or(false)
    })
}

/// Estimate scene VRAM in bytes (an estimate, not a measurement).
///
/// Model: per visible 3D object, vertex data at 32 bytes/vertex
/// (position + normal + uv, the renderer's vertex layout) times an
/// assumed 1,000 vertices per object when no importer data exists
/// (the scene carries no vertex counts in v0.1 — the estimate says
/// so); per 2D sprite, one 256x256 RGBA texture (256 KiB); plus one
/// 1024x1024 depth shadow map (4 MiB) when a visible directional
/// shadow caster is active (v0.1 uses at most one); plus
/// the framebuffer itself (width*height*4 bytes * 2 for double
/// buffering). The shell passes the real render size; the default
/// here is 1280x720. This is deliberately conservative and labelled
/// an estimate everywhere it is shown. Arithmetic saturates at
/// `u64::MAX` rather than panicking or wrapping.
pub fn estimate_vram_bytes(scene: &Scene, width: u32, height: u32) -> u64 {
    let mut bytes: u64 = 0;
    for obj in &scene.objects {
        if !obj.visible {
            continue;
        }
        match obj.kind {
            ObjectKind::Model3d | ObjectKind::Box3d => {
                bytes = bytes.saturating_add(1_000 * 32); // assumed vertices * vertex size
            }
            ObjectKind::Sprite2d => {
                bytes = bytes.saturating_add(256 * 256 * 4); // one 256x256 RGBA texture
            }
            _ => {}
        }
    }
    if has_shadow_caster(scene) {
        bytes = bytes.saturating_add(1024 * 1024 * 4); // one 1024x1024 depth map
    }
    let framebuffer_bytes = (width as u64)
        .saturating_mul(height as u64)
        .saturating_mul(4)
        .saturating_mul(2);
    bytes.saturating_add(framebuffer_bytes)
}

/// Real GPU-resource figures for a scene, as measured from the
/// renderer's caches — the input to
/// [`estimate_vram_bytes_grounded`]. The shell builds this from
/// `renderer.gpu_stats_for_scene(scene)` (same field names, same
/// meanings); it is a plain data struct on purpose, so the
/// profiler never depends on the renderer crate.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroundedVramInput {
    /// Uploaded imported-mesh vertex bytes (vertices × 32).
    pub mesh_vertex_bytes: u64,
    /// Uploaded imported-mesh index bytes (indices × 4).
    pub mesh_index_bytes: u64,
    /// Uploaded imported-mesh texture bytes.
    pub mesh_texture_bytes: u64,
    /// Uploaded sprite texture bytes (real PNG dimensions).
    pub sprite_texture_bytes: u64,
    /// Number of distinct sprite textures behind the byte count.
    pub sprite_texture_count: usize,
    /// Shadow-map bytes for the active casters (directional
    /// 1024×1024×4 + omni 6×1024×1024×4 when present).
    pub shadow_map_bytes: u64,
    /// Model3d objects whose asset was NOT in the mesh cache
    /// (fallback cubes excluded — their real 36-vertex cost is
    /// already in `mesh_vertex_bytes`).
    pub uncached_model_objects: usize,
    /// Sprite2d objects whose PNG was missing/undecodable and
    /// fell back to the hash colour (no texture uploaded).
    pub untextured_sprite_objects: usize,
}

/// Grounded VRAM estimate for a scene: the renderer's real
/// uploaded bytes from `input` (mesh vertices/indices/textures,
/// sprite textures, shadow maps) plus the framebuffer, plus the
/// old assumptions ONLY for objects the renderer has never
/// uploaded — one assumed 1,000-vertex model (32 KiB) per
/// uncached model object and one assumed 256×256 RGBA texture
/// (256 KiB) per untextured sprite. The result is a
/// **grounded estimate**, not a measured allocation: wgpu
/// exposes no GPU-allocated-bytes counter, so no function here
/// can report one. Arithmetic saturates at `u64::MAX`.
pub fn estimate_vram_bytes_grounded(
    scene: &Scene,
    width: u32,
    height: u32,
    input: &GroundedVramInput,
) -> u64 {
    // `scene` is accepted for call-site symmetry with
    // `estimate_vram_bytes` (and so a future revision can count
    // objects itself); every figure here comes from `input`,
    // which the renderer measured from its caches.
    let _ = scene;
    let mut bytes: u64 = 0;
    bytes = bytes.saturating_add(input.mesh_vertex_bytes);
    bytes = bytes.saturating_add(input.mesh_index_bytes);
    bytes = bytes.saturating_add(input.mesh_texture_bytes);
    bytes = bytes.saturating_add(input.sprite_texture_bytes);
    bytes = bytes.saturating_add(input.shadow_map_bytes);
    bytes = bytes.saturating_add((input.uncached_model_objects as u64).saturating_mul(1_000 * 32));
    bytes = bytes
        .saturating_add((input.untextured_sprite_objects as u64).saturating_mul(256 * 256 * 4));
    let framebuffer_bytes = (width as u64)
        .saturating_mul(height as u64)
        .saturating_mul(4)
        .saturating_mul(2);
    bytes.saturating_add(framebuffer_bytes)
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
                severity: if sys.share >= 0.75 {
                    "critical".into()
                } else {
                    "warning".into()
                },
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
        if budget_bytes > 0 && u128::from(vram_estimate_bytes) * 10 >= u128::from(budget_bytes) * 8
        {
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
    render_recorded: bool,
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
            render_recorded: false,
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
        self.render_recorded = false;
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

    /// Record a render pass: its wall duration plus a draw-call count.
    /// Prefer the real value from `Renderer::last_draw_calls`; an
    /// estimate from [`estimate_draw_calls`] remains a valid fallback.
    pub fn record_render(&mut self, duration: Duration, draw_calls: u32) {
        self.record("render", duration);
        self.draw_calls = draw_calls;
        self.render_recorded = true;
    }

    /// Record the scene's VRAM estimate for this frame (see
    /// [`estimate_vram_bytes`]). If no render count was recorded, also
    /// preserve the historical estimated draw-call fallback.
    pub fn record_scene(&mut self, scene: &Scene, width: u32, height: u32) {
        if !self.render_recorded {
            self.draw_calls = estimate_draw_calls(scene);
        }
        self.vram_estimate_bytes = estimate_vram_bytes(scene, width, height);
    }

    /// Record the scene's *grounded* VRAM estimate for this frame
    /// (see [`estimate_vram_bytes_grounded`]): the shell passes
    /// the [`GroundedVramInput`] it built from
    /// `renderer.gpu_stats_for_scene(scene)`, so the estimate
    /// uses the renderer's real uploaded bytes instead of the
    /// per-object assumptions in [`record_scene`]. Prefer this
    /// whenever the shell has a renderer; `record_scene` remains
    /// the fallback for hosts without one.
    pub fn record_scene_grounded(
        &mut self,
        scene: &Scene,
        width: u32,
        height: u32,
        input: &GroundedVramInput,
    ) {
        if !self.render_recorded {
            self.draw_calls = estimate_draw_calls(scene);
        }
        self.vram_estimate_bytes = estimate_vram_bytes_grounded(scene, width, height, input);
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
    /// breakdown invariant holds either way: reported system durations
    /// + `unaccounted` == `frame_time`. If recorded system timings
    /// exceed the given frame time, they are proportionally scaled in
    /// the report so accounted time and normalized shares cannot
    /// exceed the authoritative frame duration.
    pub fn end_frame_with_duration(&mut self, frame_time: Duration) -> FrameReport {
        self.frame_start.take();
        let accounted: Duration = self.systems.values().sum();
        let reported_accounted = accounted.min(frame_time);
        let unaccounted = frame_time - reported_accounted;
        let mut systems: Vec<SystemTiming> = self
            .systems
            .iter()
            .map(|(name, duration)| SystemTiming {
                name: name.clone(),
                duration: if accounted > frame_time && !accounted.is_zero() {
                    Duration::from_nanos(
                        ((duration.as_nanos() * frame_time.as_nanos()) / accounted.as_nanos())
                            as u64,
                    )
                } else {
                    *duration
                },
                share: if frame_time.is_zero() {
                    0.0
                } else {
                    if accounted > frame_time && !accounted.is_zero() {
                        duration.as_secs_f64() / accounted.as_secs_f64()
                    } else {
                        duration.as_secs_f64() / frame_time.as_secs_f64()
                    }
                },
            })
            .collect();
        systems.sort_by(|a, b| b.duration.cmp(&a.duration));
        let mut hints = hints_for(
            frame_time,
            &systems,
            self.draw_calls,
            self.vram_estimate_bytes,
            self.vram_budget_bytes,
        );
        // `hints_for` remains the compatibility API with its 60 fps default.
        if frame_time <= self.frame_budget {
            hints.retain(|hint| hint.code != "over_budget");
        } else if let Some(hint) = hints.iter_mut().find(|hint| hint.code == "over_budget") {
            hint.severity = if frame_time > self.frame_budget.saturating_mul(2) {
                "critical".into()
            } else {
                "warning".into()
            };
            hint.message = format!(
                "Frame took {:.1} ms — over the {:.1} ms budget. Something in the breakdown below is eating the frame.",
                frame_time.as_secs_f64() * 1000.0,
                self.frame_budget.as_secs_f64() * 1000.0
            );
        } else {
            hints.push(ProfilerHint {
                code: "over_budget".into(),
                severity: if frame_time > self.frame_budget.saturating_mul(2) { "critical".into() } else { "warning".into() },
                message: format!("Frame took {:.1} ms — over the {:.1} ms budget. Something in the breakdown below is eating the frame.", frame_time.as_secs_f64() * 1000.0, self.frame_budget.as_secs_f64() * 1000.0),
            });
        }
        self.frame_index += 1;
        self.frame_times.push(frame_time);
        if self.frame_times.len() > 600 {
            self.frame_times.remove(0);
        }
        let mut sorted = self.frame_times.clone();
        sorted.sort();
        let p95 = *sorted
            .get(
                ((sorted.len() as f64 * 0.95).ceil() as usize)
                    .saturating_sub(1)
                    .min(sorted.len().saturating_sub(1)),
            )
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
    use engine_core::{
        FrameGenMode, GameObject, Light, LightType, ObjectKind, PhysicsProps, QualityMode, Shape,
        Vec3,
    };

    fn scene_with(objects: Vec<GameObject>) -> Scene {
        Scene {
            name: "Test".to_string(),
            objects,
            events: vec![],
            active_camera_id: None,
            background: [0.0, 0.0, 0.0],
            lighting_quality: QualityMode::Auto,
            frame_gen: FrameGenMode::Auto,
            respawn_point: None,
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
        assert_eq!(
            report.systems[0].name, "render",
            "systems sorted slowest first"
        );

        // Wall-clock path: no recorded systems, so the whole (tiny)
        // frame is unaccounted and the invariant still holds.
        let mut p2 = Profiler::new();
        p2.begin_frame();
        let report2 = p2.end_frame();
        assert_eq!(report2.unaccounted, report2.frame_time);
        assert!(report2.systems.is_empty());
    }

    #[test]
    fn over_recorded_system_time_is_scaled_to_frame_duration() {
        let mut p = Profiler::new();
        p.begin_frame();
        p.record("physics", Duration::from_millis(10));
        p.record("render", Duration::from_millis(10));

        let report = p.end_frame_with_duration(Duration::from_millis(10));
        let accounted: Duration = report.systems.iter().map(|s| s.duration).sum();
        let share_sum: f64 = report.systems.iter().map(|s| s.share).sum();
        assert_eq!(accounted, Duration::from_millis(10));
        assert_eq!(accounted + report.unaccounted, report.frame_time);
        assert_eq!(report.unaccounted, Duration::ZERO);
        assert!(report
            .systems
            .iter()
            .all(|s| s.duration == Duration::from_millis(5)));
        assert!(share_sum <= 1.0, "share sum {share_sum}");
        assert!((share_sum - 1.0).abs() < 1e-9, "share sum {share_sum}");
    }

    #[test]
    fn measured_render_calls_survive_scene_estimate_recording() {
        let scene = scene_with(vec![dynamic_box("box", 0.0, 0.0)]);
        let mut profiler = Profiler::new();
        profiler.begin_frame();
        profiler.record_render(Duration::from_millis(2), 7);
        profiler.record_scene(&scene, 64, 64);
        let report = profiler.end_frame_with_duration(Duration::from_millis(4));
        assert_eq!(report.draw_calls, 7);
        assert!(report.vram_estimate_bytes > 0);

        let mut fallback_profiler = Profiler::new();
        fallback_profiler.begin_frame();
        fallback_profiler.record_scene(&scene, 64, 64);
        let fallback = fallback_profiler.end_frame_with_duration(Duration::from_millis(1));
        assert_eq!(fallback.draw_calls, estimate_draw_calls(&scene));
    }

    #[test]
    fn explicit_duration_then_end_frame_falls_back_to_recorded_durations() {
        let mut p = Profiler::new();
        p.begin_frame();
        p.record("physics", Duration::from_millis(37));
        let explicit = p.end_frame_with_duration(Duration::from_millis(50));
        assert_eq!(explicit.frame_time, Duration::from_millis(50));

        let fallback = p.end_frame();
        assert_eq!(fallback.frame_time, Duration::from_millis(37));
        assert_eq!(fallback.unaccounted, Duration::ZERO);
    }

    #[test]
    fn hints_fire_on_slow_physics_and_stay_silent_on_trivial_scene() {
        // Deliberately slow synthetic workload: physics 15 ms of a
        // 20 ms frame (75%, over the 16.7 ms budget) -> physics_hot
        // + over_budget hints.
        let hints = hints_for(
            Duration::from_millis(20),
            &[SystemTiming {
                name: "physics".into(),
                duration: Duration::from_millis(15),
                share: 0.75,
            }],
            10,
            1_000_000,
            None,
        );
        assert!(
            hints.iter().any(|h| h.code == "physics_hot"),
            "hints: {hints:?}"
        );
        assert!(hints.iter().any(|h| h.code == "over_budget"));
        let hot = hints.iter().find(|h| h.code == "physics_hot").unwrap();
        assert!(hot.message.contains("75%"), "hint message: {}", hot.message);
        assert!(
            hot.message.contains("fewer dynamic bodies"),
            "hint message: {}",
            hot.message
        );

        // Trivial scene: 1 ms frame, tiny systems, few draw calls.
        let hints = hints_for(
            Duration::from_millis(1),
            &[SystemTiming {
                name: "physics".into(),
                duration: Duration::from_micros(100),
                share: 0.1,
            }],
            3,
            1_000_000,
            None,
        );
        assert!(
            hints.is_empty(),
            "trivial scene should produce no hints, got {hints:?}"
        );

        // Many draw calls on their own fire a hint.
        let hints = hints_for(Duration::from_millis(10), &[], 500, 1_000_000, None);
        assert!(hints.iter().any(|h| h.code == "many_draw_calls"));

        // VRAM pressure only fires when a budget is known and exceeded.
        let hints = hints_for(
            Duration::from_millis(10),
            &[],
            10,
            900_000_000,
            Some(1_000_000_000),
        );
        assert!(hints.iter().any(|h| h.code == "vram_pressure"));
        let hints = hints_for(Duration::from_millis(10), &[], 10, 900_000_000, None);
        assert!(!hints.iter().any(|h| h.code == "vram_pressure"));
    }

    #[test]
    fn vram_pressure_ratio_is_overflow_safe_at_u64_boundaries() {
        let max = u64::MAX;

        // A tiny budget with a maximal estimate must not panic or lose
        // the pressure hint when the ratio comparison is evaluated.
        let hints = hints_for(Duration::from_millis(10), &[], 0, max, Some(1));
        assert!(hints.iter().any(|h| h.code == "vram_pressure"));

        // Near-max values exercise both sides of the 80% threshold.
        let hints = hints_for(Duration::from_millis(10), &[], 0, max - 1, Some(max));
        assert!(hints.iter().any(|h| h.code == "vram_pressure"));
        let hints = hints_for(Duration::from_millis(10), &[], 0, max / 2, Some(max));
        assert!(!hints.iter().any(|h| h.code == "vram_pressure"));
    }

    #[test]
    fn vram_estimate_saturates_for_maximum_framebuffer_dimensions() {
        let scene = scene_with(vec![]);
        assert_eq!(estimate_vram_bytes(&scene, u32::MAX, u32::MAX), u64::MAX);
    }

    #[test]
    fn real_physics_step_is_timed_and_recorded() {
        // 300 dynamic bodies: a genuinely heavy (for this VM) step
        // that must take measurable time and be recorded honestly.
        let mut objects = vec![ground()];
        for i in 0..300 {
            objects.push(dynamic_box(
                &format!("box-{i}"),
                (i % 20) as f32 - 10.0,
                5.0 + (i / 20) as f32,
            ));
        }
        let scene = scene_with(objects);
        let mut world = PhysicsWorld::from_scene(&scene);
        assert_eq!(world.body_count(), 301);
        let mut p = Profiler::new();
        p.begin_frame();
        p.step_physics_timed(&mut world, 1.0 / 60.0);
        let report = p.end_frame();
        let physics = report.system_duration("physics").expect("physics recorded");
        assert!(
            !physics.is_zero(),
            "a 301-body step must take measurable time"
        );
        println!(
            "301-body physics step took {physics:?} (frame {:?})",
            report.frame_time
        );
        // With 301 bodies the physics share of the frame should be
        // dominant — and if it crosses 50% the hint fires. The
        // assertion is on the recorded share, not on the hint, so a
        // fast machine does not fail the test.
        assert!(
            report.system_share("physics") > 0.5,
            "physics share {}",
            report.system_share("physics")
        );
    }

    #[test]
    fn draw_call_estimate_batches_submission_groups_and_shadow_pass() {
        let mut scene = scene_with(vec![dynamic_box("a", 0.0, 1.0), dynamic_box("b", 2.0, 1.0)]);
        assert_eq!(estimate_draw_calls(&scene), 1, "boxes share the cube group");
        // A single eligible directional light adds one shadow submission
        // for the nonempty cube group, not one per object.
        let mut sun = GameObject::light_object("sun", "Sun", Light::directional(1.0));
        sun.position = Vec3::new(0.0, 5.0, 0.0);
        scene.objects.push(sun);
        assert_eq!(estimate_draw_calls(&scene), 2);
        // Hiding one object does not empty the batched group.
        scene.objects[0].visible = false;
        assert_eq!(estimate_draw_calls(&scene), 2);
        // Hiding the shadow light removes its shadow pass and shadow map.
        scene.objects[2].visible = false;
        assert_eq!(estimate_draw_calls(&scene), 1);
        assert_eq!(estimate_vram_bytes(&scene, 1, 1), 1_000 * 32 + 8);
    }

    #[test]
    fn draw_call_estimate_batches_text_and_sprites_as_quads() {
        let mut sprite = GameObject::sprite_2d("sprite", "Sprite", "sprites/s.png");
        sprite.visible = true;
        let mut text = GameObject::model_3d("text", "Text", "");
        text.kind = ObjectKind::Text;
        let scene = scene_with(vec![sprite, text, dynamic_box("box", 0.0, 0.0)]);
        assert_eq!(estimate_draw_calls(&scene), 2);
    }

    #[test]
    fn only_visible_directional_shadow_caster_adds_one_map_and_group_passes() {
        let mut quad = GameObject::sprite_2d("sprite", "Sprite", "sprites/s.png");
        quad.visible = true;
        let cube = dynamic_box("box", 0.0, 0.0);
        let baseline = scene_with(vec![quad.clone(), cube.clone()]);
        let framebuffer = 8;
        let objects_vram = 256 * 256 * 4 + 1_000 * 32;

        let mut point = GameObject::light_object("point", "Point", Light::point(1.0, 10.0));
        point.light.as_mut().unwrap().shadows = true;
        let point_scene = scene_with(vec![quad.clone(), cube.clone(), point]);
        assert_eq!(estimate_draw_calls(&point_scene), 2);
        assert_eq!(
            estimate_vram_bytes(&point_scene, 1, 1),
            objects_vram + framebuffer
        );

        let mut spot = GameObject::light_object("spot", "Spot", Light::directional(1.0));
        spot.light.as_mut().unwrap().light_type = LightType::Spot;
        spot.light.as_mut().unwrap().shadows = true;
        let spot_scene = scene_with(vec![quad.clone(), cube.clone(), spot]);
        assert_eq!(estimate_draw_calls(&spot_scene), 2);
        assert_eq!(
            estimate_vram_bytes(&spot_scene, 1, 1),
            objects_vram + framebuffer
        );

        let mut hidden_sun = GameObject::light_object("hidden", "Hidden", Light::directional(1.0));
        hidden_sun.visible = false;
        let hidden_scene = scene_with(vec![quad.clone(), cube.clone(), hidden_sun]);
        assert_eq!(estimate_draw_calls(&hidden_scene), 2);
        assert_eq!(
            estimate_vram_bytes(&hidden_scene, 1, 1),
            objects_vram + framebuffer
        );

        let mut sun = GameObject::light_object("sun", "Sun", Light::directional(1.0));
        sun.light.as_mut().unwrap().shadows = true;
        let mut another_sun = GameObject::light_object("sun2", "Sun 2", Light::directional(1.0));
        another_sun.light.as_mut().unwrap().shadows = true;
        let multiple = scene_with(vec![quad, cube, sun, another_sun]);
        assert_eq!(estimate_draw_calls(&multiple), 4);
        assert_eq!(
            estimate_vram_bytes(&multiple, 1, 1),
            objects_vram + framebuffer + 1024 * 1024 * 4
        );
        assert_eq!(estimate_draw_calls(&baseline), 2);
    }

    #[test]
    fn grounded_vram_uses_real_cache_bytes_not_assumptions() {
        let scene = scene_with(vec![]);
        let fb = 1280u64 * 720 * 4 * 2;
        // A real 2x2 sprite texture is 16 bytes of uploaded data;
        // the old assumed estimate charges 256 KiB for any sprite.
        let input = GroundedVramInput {
            sprite_texture_bytes: 2 * 2 * 4,
            sprite_texture_count: 1,
            ..Default::default()
        };
        assert_eq!(
            estimate_vram_bytes_grounded(&scene, 1280, 720, &input),
            fb + 16,
            "grounded sprite cost is the real texture size"
        );
        // Real mesh figures are summed exactly: 100 vertices,
        // 300 indices, one 64x64 texture, one directional map.
        let mesh = GroundedVramInput {
            mesh_vertex_bytes: 100 * 32,
            mesh_index_bytes: 300 * 4,
            mesh_texture_bytes: 64 * 64 * 4,
            shadow_map_bytes: 1024 * 1024 * 4,
            ..Default::default()
        };
        assert_eq!(
            estimate_vram_bytes_grounded(&scene, 1, 1, &mesh),
            100 * 32 + 300 * 4 + 64 * 64 * 4 + 1024 * 1024 * 4 + 8,
            "grounded mesh + shadow cost is the exact sum"
        );
        // Only never-uploaded objects keep an assumption: one
        // uncached model costs the assumed 1,000 vertices, one
        // untextured sprite the assumed 256x256 texture.
        let partial = GroundedVramInput {
            uncached_model_objects: 1,
            untextured_sprite_objects: 1,
            ..Default::default()
        };
        assert_eq!(
            estimate_vram_bytes_grounded(&scene, 1, 1, &partial),
            1_000 * 32 + 256 * 256 * 4 + 8
        );
        // An omni cube map costs 6 faces, not 1.
        let omni = GroundedVramInput {
            shadow_map_bytes: 6 * 1024 * 1024 * 4,
            ..Default::default()
        };
        assert_eq!(
            estimate_vram_bytes_grounded(&scene, 1, 1, &omni),
            6 * 1024 * 1024 * 4 + 8
        );
        // Saturates instead of wrapping at u64::MAX.
        let maxed = GroundedVramInput {
            mesh_vertex_bytes: u64::MAX,
            ..Default::default()
        };
        assert_eq!(
            estimate_vram_bytes_grounded(&scene, u32::MAX, u32::MAX, &maxed),
            u64::MAX
        );
    }

    #[test]
    fn record_scene_grounded_feeds_the_report() {
        let scene = scene_with(vec![]);
        let mut p = Profiler::new();
        p.begin_frame();
        let input = GroundedVramInput {
            sprite_texture_bytes: 16,
            sprite_texture_count: 1,
            ..Default::default()
        };
        p.record_scene_grounded(&scene, 1, 1, &input);
        let report = p.end_frame_with_duration(Duration::from_millis(5));
        assert_eq!(report.vram_estimate_bytes, 16 + 8);
    }

    #[test]
    fn vram_estimate_scales_with_scene_and_labels_are_honest() {
        let empty = scene_with(vec![]);
        let one = scene_with(vec![dynamic_box("a", 0.0, 1.0)]);
        let fb = 1280u64 * 720 * 4 * 2;
        assert_eq!(
            estimate_vram_bytes(&empty, 1280, 720),
            fb,
            "empty scene VRAM is just the framebuffer"
        );
        assert!(
            estimate_vram_bytes(&one, 1280, 720) > fb,
            "a 3D object must add VRAM"
        );
        // A sprite adds one 256x256 RGBA texture.
        let mut sprite = GameObject::sprite_2d("s", "S", "sprites/s.png");
        sprite.visible = true;
        let with_sprite = scene_with(vec![sprite]);
        assert_eq!(
            estimate_vram_bytes(&with_sprite, 1280, 720),
            fb + 256 * 256 * 4
        );
    }

    #[test]
    fn configured_frame_budget_drives_over_budget_hint() {
        let mut p = Profiler::new();
        p.set_frame_budget(Duration::from_millis(40));
        let report = p.end_frame_with_duration(Duration::from_millis(30));
        assert!(!report.has_hint("over_budget"));
        assert_eq!(report.frame_budget, Duration::from_millis(40));
        let report = p.end_frame_with_duration(Duration::from_millis(41));
        let hint = report
            .hints
            .iter()
            .find(|h| h.code == "over_budget")
            .unwrap();
        assert!(hint.message.contains("40.0 ms"));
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
