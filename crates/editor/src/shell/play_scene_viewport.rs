//! Native GPUI Play viewport bridge.
//!
//! This module reuses Spark's existing wgpu scene renderer, but keeps GPU
//! initialization and readback off GPUI's 16 ms Play tick. At most one scene
//! snapshot is queued, newer snapshots replace older ones, and the output is
//! fixed at 320x180 pixels before it is converted into a GPUI image.

use super::rgba_to_bgra;
use engine_core::Scene;
use gpui::RenderImage;
use image::{Frame, ImageBuffer, Rgba};
use renderer::{RenderCamera, Renderer};
use std::sync::{Arc, Condvar, Mutex};

pub(super) const PLAY_SCENE_VIEWPORT_WIDTH: u32 = 320;
pub(super) const PLAY_SCENE_VIEWPORT_HEIGHT: u32 = 180;
pub(super) const PLAY_SCENE_RENDER_INTERVAL_TICKS: u64 = 4;

/// Map the editor's existing 3D orbit controls into an offscreen render view.
/// The editor camera orbits the world origin; scene Camera objects remain a
/// separate runtime-selection concern.
pub(super) fn editor_orbit_camera(yaw_deg: f32, pitch_deg: f32, distance: f32) -> RenderCamera {
    if !yaw_deg.is_finite() || !pitch_deg.is_finite() || !distance.is_finite() {
        return RenderCamera::default();
    }

    let yaw = yaw_deg.to_radians();
    let pitch = pitch_deg.clamp(-89.0, 89.0).to_radians();
    let distance = distance.clamp(1.0, 100.0);
    let horizontal_distance = distance * pitch.cos();
    RenderCamera {
        position: [
            horizontal_distance * yaw.sin(),
            distance * pitch.sin(),
            horizontal_distance * yaw.cos(),
        ],
        target: [0.0, 0.0, 0.0],
        up: [0.0, 1.0, 0.0],
        vertical_fov_degrees: 55.0,
        near_plane: 0.1,
        far_plane: 200.0,
    }
}

/// Convert the existing renderer's packed RGBA8 readback into GPUI's BGRA
/// frame format. The fixed dimensions keep both the GPU target and CPU image
/// bounded independently of the surrounding window size.
pub(super) fn scene_rgba_to_gpui_image(rgba: Vec<u8>) -> Result<Arc<RenderImage>, String> {
    let expected_len = (PLAY_SCENE_VIEWPORT_WIDTH as usize)
        .checked_mul(PLAY_SCENE_VIEWPORT_HEIGHT as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| "Play scene image dimensions overflow".to_string())?;
    if rgba.len() != expected_len {
        return Err(format!(
            "Play scene renderer returned {} bytes; expected {expected_len}",
            rgba.len()
        ));
    }
    let bgra = rgba_to_bgra(&rgba)
        .ok_or_else(|| "Play scene renderer returned malformed RGBA pixels".to_string())?;
    let buffer = ImageBuffer::<Rgba<u8>, _>::from_raw(
        PLAY_SCENE_VIEWPORT_WIDTH,
        PLAY_SCENE_VIEWPORT_HEIGHT,
        bgra,
    )
    .ok_or_else(|| "Play scene pixels could not be wrapped as a GPUI image".to_string())?;
    Ok(Arc::new(RenderImage::new(vec![Frame::new(buffer)])))
}

#[derive(Default)]
pub(super) struct PlayScenePreview {
    frame: Option<Arc<RenderImage>>,
    error: Option<String>,
}

impl PlayScenePreview {
    pub(super) fn begin_play(&mut self) {
        self.frame = None;
        self.error = None;
    }

    pub(super) fn set_frame(&mut self, frame: Arc<RenderImage>) {
        self.frame = Some(frame);
        self.error = None;
    }

    pub(super) fn set_error(&mut self, error: String) {
        self.frame = None;
        self.error = Some(error);
    }

    pub(super) fn stop(&mut self) {
        self.begin_play();
    }

    pub(super) fn frame(&self, playing: bool) -> Option<&Arc<RenderImage>> {
        playing.then_some(self.frame.as_ref()).flatten()
    }

    pub(super) fn error(&self, playing: bool) -> Option<&str> {
        playing.then_some(self.error.as_deref()).flatten()
    }
}

struct SceneRenderJob {
    generation: u64,
    scene: Scene,
    camera: RenderCamera,
}

struct SceneRenderOutput {
    generation: u64,
    pixels: Result<Vec<u8>, String>,
}

#[derive(Default)]
struct WorkerState {
    generation: u64,
    pending: Option<SceneRenderJob>,
    shutdown: bool,
}

/// One lazy background renderer per editor window. The scene mailbox is
/// replaceable rather than queued, so slow GPU readback never builds an
/// unbounded backlog or blocks PlaySession stepping.
pub(super) struct PlaySceneRenderWorker {
    state: Arc<(Mutex<WorkerState>, Condvar)>,
    output: Arc<Mutex<Option<SceneRenderOutput>>>,
}

impl PlaySceneRenderWorker {
    pub(super) fn new() -> Result<Self, String> {
        let state = Arc::new((Mutex::new(WorkerState::default()), Condvar::new()));
        let output = Arc::new(Mutex::new(None));
        let worker_state = Arc::clone(&state);
        let worker_output = Arc::clone(&output);
        let handle = std::thread::Builder::new()
            .name("stanbeyond-play-scene-renderer".to_string())
            .spawn(move || render_worker_loop(worker_state, worker_output))
            .map_err(|error| format!("could not start Play scene renderer thread: {error}"))?;
        // The worker exits when this object is dropped; joining here would
        // make closing the editor wait for any render currently in flight.
        drop(handle);
        Ok(Self { state, output })
    }

    pub(super) fn begin_generation(&self, generation: u64) {
        let (state_lock, wake) = &*self.state;
        let mut state = state_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.generation = generation;
        state.pending = None;
        *self
            .output
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        wake.notify_one();
    }

    pub(super) fn request_scene(&self, generation: u64, scene: Scene, camera: RenderCamera) {
        let (state_lock, wake) = &*self.state;
        let mut state = state_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.shutdown || state.generation != generation {
            return;
        }
        state.pending = Some(SceneRenderJob {
            generation,
            scene,
            camera,
        });
        wake.notify_one();
    }

    pub(super) fn take_output(&self, generation: u64) -> Option<Result<Vec<u8>, String>> {
        let mut output = self
            .output
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match output.as_ref() {
            Some(frame) if frame.generation == generation => {
                output.take().map(|frame| frame.pixels)
            }
            Some(_) => {
                *output = None;
                None
            }
            None => None,
        }
    }
}

impl Drop for PlaySceneRenderWorker {
    fn drop(&mut self) {
        let (state_lock, wake) = &*self.state;
        let mut state = state_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.shutdown = true;
        state.pending = None;
        wake.notify_one();
    }
}

fn render_worker_loop(
    shared_state: Arc<(Mutex<WorkerState>, Condvar)>,
    output: Arc<Mutex<Option<SceneRenderOutput>>>,
) {
    let (renderer, init_error) = match Renderer::new() {
        Ok(renderer) => (Some(renderer), None),
        Err(error) => (None, Some(error.to_string())),
    };

    loop {
        let job = {
            let (state_lock, wake) = &*shared_state;
            let mut state = state_lock
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            while state.pending.is_none() && !state.shutdown {
                state = wake
                    .wait(state)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            if state.shutdown {
                return;
            }
            state
                .pending
                .take()
                .expect("pending render job was checked")
        };

        let pixels = match renderer.as_ref() {
            Some(renderer) => renderer
                .render_to_image_with_camera(
                    &job.scene,
                    PLAY_SCENE_VIEWPORT_WIDTH,
                    PLAY_SCENE_VIEWPORT_HEIGHT,
                    &job.camera,
                )
                .map_err(|error| error.to_string()),
            None => Err(init_error
                .as_deref()
                .unwrap_or("renderer initialization failed")
                .to_string()),
        };

        let (state_lock, _) = &*shared_state;
        let state = state_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.shutdown || state.generation != job.generation {
            continue;
        }
        *output
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(SceneRenderOutput {
            generation: job.generation,
            pixels,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{
        editor_orbit_camera, scene_rgba_to_gpui_image, PlayScenePreview, PlaySceneRenderWorker,
        PLAY_SCENE_VIEWPORT_HEIGHT, PLAY_SCENE_VIEWPORT_WIDTH,
    };
    use engine_core::{GameObject, Scene};
    use std::thread;
    use std::time::{Duration, Instant};

    fn wait_for_output(worker: &PlaySceneRenderWorker, generation: u64) -> Result<Vec<u8>, String> {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(output) = worker.take_output(generation) {
                return output;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for bounded Play scene render"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn existing_renderer_frames_update_from_scene_and_clear_when_play_stops() {
        let mut scene = Scene {
            name: "Play viewport fixture".to_string(),
            background: [0.12, 0.14, 0.18],
            ..Scene::default()
        };
        scene.objects.push(GameObject::model_3d(
            "viewport-box",
            "Viewport Box",
            "models/missing-viewport-fixture.glb",
        ));
        let mut offset_box = GameObject::model_3d(
            "offset-viewport-box",
            "Offset Viewport Box",
            "models/missing-offset-viewport-fixture.glb",
        );
        offset_box.position.x = 4.0;
        scene.objects.push(offset_box);
        let camera = editor_orbit_camera(0.0, 0.0, 10.0);

        let worker = PlaySceneRenderWorker::new().expect("renderer worker thread starts");
        let mut preview = PlayScenePreview::default();
        preview.begin_play();
        assert!(preview.frame(false).is_none(), "stopped viewport is hidden");

        worker.begin_generation(1);
        worker.request_scene(1, scene.clone(), camera);
        let first = scene_rgba_to_gpui_image(wait_for_output(&worker, 1).unwrap())
            .expect("renderer RGBA output converts to a bounded GPUI image");
        assert_eq!(first.frame_count(), 1);
        assert_eq!(
            first.as_bytes(0).unwrap().len(),
            PLAY_SCENE_VIEWPORT_WIDTH as usize * PLAY_SCENE_VIEWPORT_HEIGHT as usize * 4
        );
        preview.set_frame(Arc::clone(&first));
        assert!(
            preview.frame(true).is_some(),
            "Play displays its scene image"
        );

        let mut updated_scene = scene.clone();
        updated_scene.objects[0].visible = false;
        worker.request_scene(1, updated_scene, camera);
        let updated = scene_rgba_to_gpui_image(wait_for_output(&worker, 1).unwrap())
            .expect("updated scene is rendered into a fresh GPUI image");
        assert_ne!(
            first.as_bytes(0).unwrap(),
            updated.as_bytes(0).unwrap(),
            "the rendered image must reflect the latest PlaySession scene"
        );
        worker.request_scene(1, scene, editor_orbit_camera(90.0, 0.0, 10.0));
        let orbited = scene_rgba_to_gpui_image(wait_for_output(&worker, 1).unwrap())
            .expect("changed editor orbit controls render into a fresh image");
        assert_ne!(
            first.as_bytes(0).unwrap(),
            orbited.as_bytes(0).unwrap(),
            "the Play image must reflect editor orbit-camera changes"
        );
        preview.set_frame(updated);
        preview.stop();
        worker.begin_generation(2);
        assert!(
            preview.frame(false).is_none(),
            "stopping clears the Play image"
        );
        assert!(preview.error(false).is_none());
        assert!(
            worker.take_output(1).is_none(),
            "stale generation is discarded"
        );
    }

    #[test]
    fn scene_image_bridge_rejects_non_bounded_payloads() {
        assert!(scene_rgba_to_gpui_image(vec![0; 3]).is_err());
        assert!(scene_rgba_to_gpui_image(vec![0; 320 * 180 * 4 + 4]).is_err());
    }

    use std::sync::Arc;

    #[test]
    fn editor_orbit_camera_maps_controls_and_bounds_invalid_values() {
        let camera = editor_orbit_camera(0.0, 0.0, 10.0);
        assert!((camera.position[0]).abs() < 1.0e-5);
        assert!((camera.position[1]).abs() < 1.0e-5);
        assert!((camera.position[2] - 10.0).abs() < 1.0e-5);
        assert_eq!(camera.target, [0.0, 0.0, 0.0]);

        let pitched = editor_orbit_camera(90.0, 120.0, 500.0);
        assert_eq!(pitched.position[1], 100.0 * 89.0_f32.to_radians().sin());
        assert!(pitched
            .position
            .iter()
            .all(|component| component.is_finite()));

        let invalid = editor_orbit_camera(f32::NAN, 0.0, 10.0);
        assert_eq!(invalid, renderer::RenderCamera::default());
    }
}
