//! Tracking data into the scene: head pose → camera object,
//! controller poses → controller objects.
//!
//! The VR layer does NOT own a second scene graph. It writes poses
//! into the engine's own `Scene`; scripts read controller objects
//! with the existing `get_object` calls. Standard scene rendering can
//! resolve an explicitly active camera, but OpenXR still has no stereo
//! submitter to render and compose per-eye views.

use crate::pose::Pose;
use crate::runtime::{ControllerState, Hand, TrackingState};
use engine_core::{GameObject, ObjectKind, Scene, Vec3};

/// Id of the camera object VR creates when the scene has none.
pub const VR_CAMERA_ID: &str = "vr_head_camera";
/// Ids of the controller objects VR keeps in sync.
pub const VR_CONTROLLER_LEFT_ID: &str = "vr_controller_left";
pub const VR_CONTROLLER_RIGHT_ID: &str = "vr_controller_right";

/// Split a head pose into the two values a scene camera object
/// carries: `position` (metres) and `rotation` (Euler radians,
/// `Rz * Ry * Rx` — the order the renderer applies).
pub fn head_pose_to_camera_euler(head: &Pose) -> (Vec3, Vec3) {
    let e = head.to_euler();
    (head.position_vec3(), Vec3::new(e[0], e[1], e[2]))
}

/// Drive the scene camera from the head pose.
///
/// - If the scene already has a `Camera` object, the first one in
///   object order is moved and becomes the active camera
///   (`Scene.active_camera_id` is set to it, so standard scene
///   rendering resolves it). This does not submit OpenXR per-eye
///   views to the renderer — that is the stereo submitter's job.
/// - Otherwise a `vr_head_camera` object is created, moved, and
///   made active.
/// - An invalid pose (NaN, non-unit quaternion) is refused and
///   the camera is left where it was — a bad pose must never
///   teleport the player.
pub fn apply_head_pose_to_scene(scene: &mut Scene, head: &Pose) -> Option<String> {
    if !head.is_valid() {
        return None;
    }
    let (position, rotation) = head_pose_to_camera_euler(head);
    if let Some(cam) = scene
        .objects
        .iter_mut()
        .find(|o| o.kind == ObjectKind::Camera)
    {
        cam.position = position;
        cam.rotation = rotation;
        let id = cam.id.clone();
        scene.active_camera_id = Some(id.clone());
        return Some(id);
    }
    let mut cam = GameObject {
        id: VR_CAMERA_ID.to_string(),
        name: "VR Head Camera".to_string(),
        kind: ObjectKind::Camera,
        asset: None,
        position,
        rotation,
        scale: Vec3::new(1.0, 1.0, 1.0),
        visible: true,
        physics: Default::default(),
        behaviours: Default::default(),
        light: None,
        camera_settings: Some(Default::default()),
        material: Default::default(),
        auto_collider: Default::default(),
        video: None,
        enemy: None,
        soft_body: None,
    };
    // The VR camera is not a physics body and never collides.
    cam.physics.enabled = false;
    scene.objects.push(cam);
    scene.active_camera_id = Some(VR_CAMERA_ID.to_string());
    Some(VR_CAMERA_ID.to_string())
}

/// Keep the `vr_controller_*` objects in sync with the tracked
/// controller poses. Objects are created on first sight (as
/// `Model3d` placeholders with no asset — nothing draws a
/// controller glyph for them yet; the renderer renders an
/// asset-less `Model3d` as its own untextured placeholder, if
/// at all — the objects exist so scripts can read the poses
/// with `get_object`) and then moved.
/// A controller whose tracking is `Lost` is hidden rather than
/// moved to a stale pose; `Limited` still updates (a shaky pose
/// beats a frozen one for hands, unlike the head).
/// Returns the ids that were created or updated.
pub fn sync_controllers_to_scene(
    scene: &mut Scene,
    controllers: &[ControllerState; 2],
) -> Vec<String> {
    let mut touched = Vec::new();
    for controller in controllers {
        let (id, name) = match controller.hand {
            Hand::Left => (VR_CONTROLLER_LEFT_ID, "VR Controller (Left)"),
            Hand::Right => (VR_CONTROLLER_RIGHT_ID, "VR Controller (Right)"),
        };
        if controller.tracking == TrackingState::Lost {
            if let Some(obj) = scene.objects.iter_mut().find(|o| o.id == id) {
                obj.visible = false;
            }
            touched.push(id.to_string());
            continue;
        }
        if !controller.pose.is_valid() {
            continue;
        }
        let (position, rotation) = head_pose_to_camera_euler(&controller.pose);
        match scene.objects.iter_mut().find(|o| o.id == id) {
            Some(obj) => {
                obj.position = position;
                obj.rotation = rotation;
                obj.visible = true;
            }
            None => {
                let mut obj = GameObject {
                    id: id.to_string(),
                    name: name.to_string(),
                    kind: ObjectKind::Model3d,
                    asset: None,
                    position,
                    rotation,
                    scale: Vec3::new(1.0, 1.0, 1.0),
                    visible: true,
                    physics: Default::default(),
                    behaviours: Default::default(),
                    light: None,
                    camera_settings: None,
                    material: Default::default(),
                    auto_collider: Default::default(),
                    video: None,
                    enemy: None,
                    soft_body: None,
                };
                obj.physics.enabled = false;
                scene.objects.push(obj);
            }
        }
        touched.push(id.to_string());
    }
    touched
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_scene() -> Scene {
        Scene {
            name: "test".into(),
            objects: vec![],
            events: vec![],
            active_camera_id: None,
            background: [0.0; 3],
            lighting_quality: Default::default(),
            frame_gen: Default::default(),
            respawn_point: None,
        }
    }

    fn camera_object(id: &str) -> GameObject {
        GameObject {
            id: id.into(),
            name: "Cam".into(),
            kind: ObjectKind::Camera,
            asset: None,
            position: Vec3::zero(),
            rotation: Vec3::zero(),
            scale: Vec3::new(1.0, 1.0, 1.0),
            visible: true,
            physics: Default::default(),
            behaviours: Default::default(),
            light: None,
            camera_settings: Some(Default::default()),
            material: Default::default(),
            auto_collider: Default::default(),
            video: None,
            enemy: None,
            soft_body: None,
        }
    }

    #[test]
    fn head_pose_moves_existing_camera() {
        let mut scene = empty_scene();
        scene.objects.push(camera_object("cam"));
        let head = Pose::from_position_euler([1.0, 1.6, -2.0], 0.0, 0.5, 0.0);
        let moved = apply_head_pose_to_scene(&mut scene, &head);
        assert_eq!(moved.as_deref(), Some("cam"));
        assert_eq!(scene.active_camera_id.as_deref(), Some("cam"));
        let cam = &scene.objects[0];
        assert_eq!(cam.position, Vec3::new(1.0, 1.6, -2.0));
        assert!((cam.rotation.y - 0.5).abs() < 1e-6);
        assert_eq!(scene.objects.len(), 1, "no duplicate camera created");
    }

    #[test]
    fn head_pose_creates_camera_when_scene_has_none() {
        let mut scene = empty_scene();
        let head = Pose::from_position_euler([0.0, 1.6, 0.0], 0.1, 0.0, 0.0);
        let moved = apply_head_pose_to_scene(&mut scene, &head);
        assert_eq!(moved.as_deref(), Some(VR_CAMERA_ID));
        assert_eq!(scene.active_camera_id.as_deref(), Some(VR_CAMERA_ID));
        assert_eq!(scene.objects.len(), 1);
        assert_eq!(scene.objects[0].kind, ObjectKind::Camera);
        assert!(!scene.objects[0].physics.enabled);
        // Second call moves the same object, never duplicates it.
        apply_head_pose_to_scene(&mut scene, &head);
        assert_eq!(scene.objects.len(), 1);
    }

    #[test]
    fn invalid_head_pose_is_refused() {
        let mut scene = empty_scene();
        scene.objects.push(camera_object("cam"));
        let bad = Pose {
            position: [f32::NAN, 0.0, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        assert_eq!(apply_head_pose_to_scene(&mut scene, &bad), None);
        assert_eq!(scene.objects[0].position, Vec3::zero());
    }

    #[test]
    fn controllers_sync_create_move_and_hide_on_loss() {
        let mut scene = empty_scene();
        let mk = |hand: Hand, tracking: TrackingState| ControllerState {
            hand,
            pose: Pose::from_position_euler([0.5, 1.2, -0.4], 0.0, 0.0, 0.0),
            tracking,
            trigger: 0.0,
            grip: 0.0,
            thumbstick: [0.0, 0.0],
            buttons: 0,
        };
        let both = [
            mk(Hand::Left, TrackingState::Valid),
            mk(Hand::Right, TrackingState::Valid),
        ];
        sync_controllers_to_scene(&mut scene, &both);
        assert_eq!(scene.objects.len(), 2);
        assert!(scene.objects.iter().all(|o| o.visible));
        // Move the left controller; lose the right one.
        let moved = [
            mk(Hand::Left, TrackingState::Valid),
            mk(Hand::Right, TrackingState::Lost),
        ];
        let mut moved_left = moved;
        moved_left[0].pose = Pose::from_position_euler([0.9, 1.1, -0.3], 0.0, 0.0, 0.0);
        sync_controllers_to_scene(&mut scene, &moved_left);
        assert_eq!(scene.objects.len(), 2, "still no duplicates");
        let left = scene
            .objects
            .iter()
            .find(|o| o.id == VR_CONTROLLER_LEFT_ID)
            .unwrap();
        assert!((left.position.x - 0.9).abs() < 1e-6);
        let right = scene
            .objects
            .iter()
            .find(|o| o.id == VR_CONTROLLER_RIGHT_ID)
            .unwrap();
        assert!(!right.visible, "lost controller is hidden, not moved");
    }
}
