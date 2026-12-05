//! Editor state and the validated editing API.
//!
//! [`EditorState`] is the single source of truth for the editor UI:
//! the scene being edited, which object is selected, and the GLB tab
//! placeholder state. All mutation goes through methods on
//! `EditorState` that validate their inputs (dropdown values must be
//! in the catalogs, ids must exist, indices must be in range) and
//! return `Err` on bad input instead of corrupting state.

use crate::catalog::{
    is_valid_option, ACTION_OPTIONS, BEHAVIOUR_OPTIONS, CONDITION_OPTIONS, KIND_OPTIONS,
    LIGHT_TYPE_OPTIONS, MATERIAL_KIND_OPTIONS, PHYSICS_FLAG_OPTIONS, SHAPE_OPTIONS, WHEN_OPTIONS,
};
use crate::mods_panel::ModsPanelState;
use crate::script_panel::ScriptPanelState;
use crate::share_panel::SharePanelState;
use anyhow::{bail, Result};
use engine_core::{
    CameraProjection, EventRow, FrameGenMode, GameObject, ObjectKind, QualityMode, Scene, Shape,
};
use std::path::PathBuf;

const CAMERA_FOV_MIN_DEGREES: f32 = 0.1;
const CAMERA_FOV_MAX_DEGREES: f32 = 179.9;
const CAMERA_ORTHOGRAPHIC_HEIGHT_MIN: f32 = 0.001;
const CAMERA_ORTHOGRAPHIC_HEIGHT_MAX: f32 = 1_000_000.0;

/// Which editor panel is focused. The shell renders all panels; this
/// only records focus for keyboard shortcuts and status display.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FocusedPanel {
    #[default]
    ObjectList,
    Inspector,
    EventSheet,
    SceneView,
    /// The 2D game building viewport tab.
    Viewport2d,
    /// The 3D game building viewport tab.
    Viewport3d,
    /// The 3D Modeling tab (GLB tab).
    GlbTab,
    Mods,
    Chat,
    Bindings,
    Scripts,
    /// The Share panel (Round 1, item 9): export / zip / publish /
    /// play link.
    Share,
    /// The VR/XR panel (Round 4, item 36): mode dropdown, enable
    /// checkbox, IPD. Off by default.
    Vr,
}

/// The whole editable state of one editor window.
#[derive(Debug)]
pub struct EditorState {
    pub scene: Scene,
    /// The three tabs (2D viewport / 3D viewport / 3D Modeling)
    /// and their per-tab state. Selection is per viewport tab —
    /// see [`EditorState::selected_object`]: the 2D and 3D tabs
    /// each remember their own selected object, and switching
    /// tabs never clobbers the other tab's selection.
    pub tabs: crate::tabs::EditorTabs,
    pub focused_panel: FocusedPanel,
    /// Mods panel state (startup scan + toggles). Empty roots until
    /// the app supplies engine/project roots.
    pub mods_panel: ModsPanelState,
    /// Script panel state (scripts/ list + open editor buffer).
    /// Defaults to a `scripts/` folder relative to the working
    /// directory; the app sets the real project folder with
    /// [`with_scripts_dir`](Self::with_scripts_dir) /
    /// [`set_scripts_dir`](Self::set_scripts_dir).
    pub scripts_panel: ScriptPanelState,
    /// Transient renderer-independent draw output from the latest
    /// successful editor script run. Not persisted in the project.
    pub script_draw_commands: Vec<scripting::ScriptDrawCommand>,
    /// AI-assist gating (Stanley 2026-11-27, binding — ALL AI is
    /// optional): the shared `ai-playtest::AiAssist` config. Gate 1
    /// `ai_enabled` (master switch) AND gate 2 per feature
    /// (`playtest_enabled` item 11, `balance_enabled` item 12).
    /// ALL default OFF; a sub-flag on its own enables nothing.
    /// Session setting only in v0.1: it is NOT stored in the
    /// project JSON (the `Project` format carries the scene only),
    /// so every launch starts with all AI off until the user
    /// toggles it on in the editor.
    pub ai_assist: ai_playtest::AiAssist,
    /// Share panel state (Round 1, item 9): export progress,
    /// publish state, key-missing guidance, play-link display.
    /// The panel never holds the itch.io API key — only whether
    /// one is present in the key slot.
    pub share_panel: SharePanelState,
    /// Collaboration panel state (Round 2, item 18): Off/Host/Join,
    /// peer status, presence list, pending join offer. Off by
    /// default — single-player editing is untouched until the user
    /// starts a session from the panel.
    pub collab_panel: crate::collab_panel::CollabPanelState,
    /// VR/XR panel state (Round 4, item 36): mode dropdown +
    /// enable checkbox + IPD. Off by default — VR does nothing
    /// until the user picks a mode and ticks the checkbox.
    pub vr_panel: crate::vr_panel::VrPanelState,
    /// Live VR session behind the VR panel, if the shell started
    /// one (Round 4, item 36 — Phase 2b session holder). The
    /// shell builds it from `vr_panel.to_config()` (installing
    /// the renderer's Vulkan handles + stereo submitter on it
    /// first, via `VrSession::install_vulkan_handles` /
    /// `install_submitter`) and stores it here while it runs.
    /// Session-only state, never in the project JSON. `None`
    /// until a session starts; the shell clears this when the
    /// session ends (see `clear_vr_session`). The panel's
    /// `live` flag mirrors this for display.
    pub vr_session: Option<vr_xr::session::VrSession>,
    /// Phase 2b editor panels (one state per panel module under
    /// `crate::panels` — the shell renders them behind its panel
    /// picker; see each panel module's docs for its shell
    /// insertion). All default-constructed; the app/shell points
    /// the ones with a folder at the real project folders when a
    /// project opens (saves, version store). Never in the project
    /// JSON.
    pub versioning_panel: crate::panels::versioning::VersioningPanelState,
    pub save_panel: crate::panels::save_system::SavePanelState,
    pub localization_panel: crate::panels::localization::LocalizationPanelState,
    pub dialogue_panel: crate::panels::dialogue_quests::DialogueQuestsPanelState,
    pub sprite_panel: crate::panels::sprite_editor::SpriteEditorPanelState,
    pub prefabs_panel: crate::panels::prefabs::PrefabsPanelState,
    pub hud_panel: crate::panels::hud::HudPanelState,
    pub timeline_panel: crate::panels::timeline::TimelinePanelState,
    pub enemy_ai_panel: crate::panels::enemy_ai::EnemyAiPanelState,
    pub viewport_tools_panel: crate::panels::viewport_tools::ViewportToolsPanelState,
    pub layouts_panel: crate::panels::editor_layouts::EditorLayoutsPanelState,
    pub docs_panel: crate::panels::docs::DocsPanelState,
    pub platform_panel: crate::panels::platform_services::PlatformServicesPanelState,
    pub build_presets_panel: crate::panels::build_presets::BuildPresetsPanelState,
}

impl EditorState {
    /// New editor state around an existing scene.
    pub fn new(scene: Scene) -> Self {
        Self {
            scene,
            tabs: crate::tabs::EditorTabs::default(),
            focused_panel: FocusedPanel::default(),
            mods_panel: ModsPanelState::default(),
            scripts_panel: ScriptPanelState::default(),
            script_draw_commands: Vec::new(),
            ai_assist: ai_playtest::AiAssist::default(),
            share_panel: SharePanelState::default(),
            collab_panel: crate::collab_panel::CollabPanelState::default(),
            vr_panel: crate::vr_panel::VrPanelState::default(),
            vr_session: None,
            versioning_panel: crate::panels::versioning::VersioningPanelState::default(),
            save_panel: crate::panels::save_system::SavePanelState::default(),
            localization_panel: crate::panels::localization::LocalizationPanelState::default(),
            dialogue_panel: crate::panels::dialogue_quests::DialogueQuestsPanelState::default(),
            sprite_panel: crate::panels::sprite_editor::SpriteEditorPanelState::default(),
            prefabs_panel: crate::panels::prefabs::PrefabsPanelState::default(),
            hud_panel: crate::panels::hud::HudPanelState::default(),
            timeline_panel: crate::panels::timeline::TimelinePanelState::default(),
            enemy_ai_panel: crate::panels::enemy_ai::EnemyAiPanelState::default(),
            viewport_tools_panel:
                crate::panels::viewport_tools::ViewportToolsPanelState::default(),
            layouts_panel: crate::panels::editor_layouts::EditorLayoutsPanelState::default(),
            docs_panel: crate::panels::docs::DocsPanelState::default(),
            platform_panel: crate::panels::platform_services::PlatformServicesPanelState::default(
            ),
            build_presets_panel:
                crate::panels::build_presets::BuildPresetsPanelState::default(),
        }
    }

    /// Gate 1: the general AI master switch. Toggling it on does
    /// NOT enable either feature on its own — each feature needs
    /// its own checkbox too (see `AiAssist::playtest_on` /
    /// `balance_on`). Toggling it off disables everything,
    /// whatever the sub-flags say.
    pub fn set_ai_enabled(&mut self, on: bool) {
        self.ai_assist.ai_enabled = on;
    }

    /// Gate 2 for item 11 (AI playtester). On its own it enables
    /// nothing: gate 1 must also be on.
    pub fn set_ai_playtest_enabled(&mut self, on: bool) {
        self.ai_assist.playtest_enabled = on;
    }

    /// Gate 2 for item 12 (AI difficulty balancing). On its own it
    /// enables nothing: gate 1 must also be on.
    pub fn set_ai_balance_enabled(&mut self, on: bool) {
        self.ai_assist.balance_enabled = on;
    }

    /// True while a live VR session is held and running.
    pub fn vr_session_running(&self) -> bool {
        self.vr_session
            .as_ref()
            .map(|s| s.is_running())
            .unwrap_or(false)
    }

    /// Stop the held VR session, if any, and clear the holder.
    /// Safe to call with no session held (no-op). The panel's
    /// `live` flag is NOT cleared here — the shell reports the
    /// stop to the panel via `vr_panel.note_stopped` so the
    /// frame counts are recorded.
    pub fn clear_vr_session(&mut self) {
        if let Some(session) = self.vr_session.as_mut() {
            session.stop();
        }
        self.vr_session = None;
    }

    /// Switch to one of the three top-level tabs (2D viewport /
    /// 3D viewport / 3D Modeling). Only the active tab changes —
    /// every tab keeps its own viewport / modeling state.
    pub fn switch_tab(&mut self, tab: crate::tabs::EditorTab) {
        self.tabs.switch_to(tab);
    }

    /// The active tab.
    pub fn active_tab(&self) -> crate::tabs::EditorTab {
        self.tabs.active
    }

    /// Id of the object selected in the active viewport tab, if
    /// any (the Modeling tab reports the 2D viewport's selection).
    pub fn selected_object_id(&self) -> Option<&str> {
        self.tabs.active_selection()
    }

    /// New editor state around a scene, with the Mods panel scanning
    /// `mods/` / `addons/` / `scripts/` under each root (engine
    /// install first, then project).
    pub fn with_mod_roots(scene: Scene, roots: Vec<PathBuf>) -> Self {
        let mut state = Self::new(scene);
        state.mods_panel = ModsPanelState::new(roots);
        state
    }

    /// New editor state around a scene, with the script panel
    /// scanning the given scripts folder.
    pub fn with_scripts_dir(scene: Scene, dir: impl AsRef<std::path::Path>) -> Self {
        let mut state = Self::new(scene);
        state.scripts_panel = ScriptPanelState::new(dir);
        state
    }

    /// Point the script panel at a (project) scripts folder and
    /// re-scan it. Any open editor buffer is closed.
    pub fn set_scripts_dir(&mut self, dir: impl AsRef<std::path::Path>) {
        self.scripts_panel = ScriptPanelState::new(dir);
    }

    /// New editor state with an empty scene named `name`.
    pub fn new_empty(name: &str) -> Self {
        Self::new(Scene {
            name: name.to_string(),
            objects: vec![],
            events: vec![],
            active_camera_id: None,
            background: [0.1, 0.12, 0.18],
            lighting_quality: QualityMode::Auto,
            frame_gen: FrameGenMode::Auto,
            respawn_point: None,
        })
    }

    // ---- object list -------------------------------------------------

    /// Add an object. Fails if the id already exists in the scene.
    ///
    /// Placement hook (automatic collision setup): the moment the
    /// object lands, the engine picks its collider via
    /// `engine_core::pick_collider` (kind + static-ness; no mesh
    /// info at placement time, so models pick Box until the
    /// importers crate supplies `MeshInfo`) and stores it in
    /// `auto_collider.picked` — the inspector shows the pick
    /// immediately. An object that already carries a pick (e.g.
    /// loaded from a project file) keeps it; a manual override is
    /// never overwritten.
    pub fn add_object(&mut self, object: GameObject) -> Result<()> {
        if self.scene.objects.iter().any(|o| o.id == object.id) {
            bail!("an object with id '{}' already exists", object.id);
        }
        let mut object = object;
        if object.auto_collider.enabled && object.auto_collider.picked.is_none() {
            object.auto_collider.picked = Some(engine_core::pick_collider(
                object.kind,
                None,
                object.physics.is_static,
            ));
        }
        self.scene.objects.push(object);
        Ok(())
    }

    /// Remove an object by id. Also clears the selection in BOTH
    /// viewport tabs if it was the selected object there. Fails if
    /// the id does not exist.
    pub fn remove_object(&mut self, id: &str) -> Result<GameObject> {
        let idx = self
            .scene
            .objects
            .iter()
            .position(|o| o.id == id)
            .ok_or_else(|| anyhow::anyhow!("no object with id '{id}'"))?;
        self.tabs.clear_selection(id);
        if self.scene.active_camera_id.as_deref() == Some(id) {
            self.scene.active_camera_id = None;
        }
        Ok(self.scene.objects.remove(idx))
    }

    /// Select an object by id (must exist), or pass `None` to clear.
    /// The selection belongs to the ACTIVE viewport tab — the other
    /// tab's selection is untouched, so switching tabs restores
    /// each tab's own selection.
    pub fn select_object(&mut self, id: Option<&str>) -> Result<()> {
        match id {
            None => {
                self.tabs.set_active_selection(None);
                Ok(())
            }
            Some(id) => {
                if self.scene.objects.iter().any(|o| o.id == id) {
                    self.tabs.set_active_selection(Some(id.to_string()));
                    Ok(())
                } else {
                    bail!("no object with id '{id}'")
                }
            }
        }
    }

    /// The currently selected object in the active viewport tab,
    /// if any.
    pub fn selected_object(&self) -> Option<&GameObject> {
        self.tabs
            .active_selection()
            .and_then(|id| self.scene.objects.iter().find(|o| o.id == id))
    }

    /// Whether the selected Camera object is the scene's active render camera.
    pub fn selected_camera_is_active(&self) -> bool {
        self.selected_object().is_some_and(|object| {
            object.kind == ObjectKind::Camera
                && self.scene.active_camera_id.as_deref() == Some(object.id.as_str())
        })
    }

    /// Select or clear the selected Camera as the active scene camera.
    /// Non-camera selections are rejected; no camera is chosen implicitly.
    pub fn set_selected_camera_active(&mut self, active: bool) -> Result<()> {
        let object = self
            .selected_object()
            .ok_or_else(|| anyhow::anyhow!("no object is selected"))?;
        if object.kind != ObjectKind::Camera {
            bail!("the selected object is not a camera");
        }
        let id = object.id.clone();
        if active {
            self.scene.active_camera_id = Some(id);
        } else if self.scene.active_camera_id.as_deref() == Some(id.as_str()) {
            self.scene.active_camera_id = None;
        }
        Ok(())
    }

    /// Set the selected Camera's projection from a dropdown value.
    /// The camera's FOV and orthographic height are left unchanged.
    pub fn set_selected_camera_projection(&mut self, projection: &str) -> Result<()> {
        let projection = match projection {
            "perspective" => CameraProjection::Perspective,
            "orthographic" => CameraProjection::Orthographic,
            _ => bail!("unknown camera projection '{projection}'"),
        };
        let object = self.selected_object_mut()?;
        if object.kind != ObjectKind::Camera {
            bail!("the selected object is not a camera");
        }
        object
            .camera_settings
            .get_or_insert_with(Default::default)
            .projection = projection;
        Ok(())
    }

    /// Set the numeric value belonging to the selected Camera's current
    /// projection. Perspective FOV is limited to 0.1–179.9 degrees and
    /// orthographic height to 0.001–1,000,000 world units. The inactive
    /// projection value is preserved when either mode is edited.
    pub fn set_selected_camera_projection_value(&mut self, value: f32) -> Result<()> {
        let projection = self
            .selected_object()
            .ok_or_else(|| anyhow::anyhow!("no object is selected"))?;
        if projection.kind != ObjectKind::Camera {
            bail!("the selected object is not a camera");
        }
        let projection = projection.camera_settings.unwrap_or_default().projection;
        match projection {
            CameraProjection::Perspective
                if !value.is_finite()
                    || !(CAMERA_FOV_MIN_DEGREES..=CAMERA_FOV_MAX_DEGREES).contains(&value) =>
            {
                bail!("camera vertical FOV must be finite and between 0.1 and 179.9 degrees")
            }
            CameraProjection::Orthographic
                if !value.is_finite()
                    || !(CAMERA_ORTHOGRAPHIC_HEIGHT_MIN..=CAMERA_ORTHOGRAPHIC_HEIGHT_MAX)
                        .contains(&value) =>
            {
                bail!("camera orthographic height must be finite and between 0.001 and 1,000,000 world units")
            }
            _ => {}
        }

        let settings = self
            .selected_object_mut()?
            .camera_settings
            .get_or_insert_with(Default::default);
        match projection {
            CameraProjection::Perspective => settings.vertical_fov_degrees = value,
            CameraProjection::Orthographic => settings.orthographic_height = value,
        }
        Ok(())
    }

    /// Nudge the selected Camera's current projection value by one editor
    /// step: 5 degrees for perspective FOV or 1 world unit for orthographic
    /// height. Values remain inside the same safe ranges as the numeric setter.
    pub fn step_selected_camera_projection_value(&mut self, increase: bool) -> Result<f32> {
        let object = self
            .selected_object()
            .ok_or_else(|| anyhow::anyhow!("no object is selected"))?;
        if object.kind != ObjectKind::Camera {
            bail!("the selected object is not a camera");
        }
        let settings = object.camera_settings.unwrap_or_default();
        let (projection, current, minimum, maximum, default, step) = match settings.projection {
            CameraProjection::Perspective => (
                settings.projection,
                settings.vertical_fov_degrees,
                CAMERA_FOV_MIN_DEGREES,
                CAMERA_FOV_MAX_DEGREES,
                55.0,
                5.0,
            ),
            CameraProjection::Orthographic => (
                settings.projection,
                settings.orthographic_height,
                CAMERA_ORTHOGRAPHIC_HEIGHT_MIN,
                CAMERA_ORTHOGRAPHIC_HEIGHT_MAX,
                10.0,
                1.0,
            ),
        };
        let base = if current.is_finite() {
            current.clamp(minimum, maximum)
        } else {
            default
        };
        let value = (base + if increase { step } else { -step }).clamp(minimum, maximum);
        self.set_selected_camera_projection_value(value)?;
        debug_assert_eq!(
            self.selected_object()
                .and_then(|object| object.camera_settings)
                .unwrap_or_default()
                .projection,
            projection
        );
        Ok(value)
    }

    fn selected_object_mut(&mut self) -> Result<&mut GameObject> {
        let id = self
            .tabs
            .active_selection()
            .map(|s| s.to_string())
            .ok_or_else(|| anyhow::anyhow!("no object is selected"))?;
        self.scene
            .objects
            .iter_mut()
            .find(|o| o.id == id)
            .ok_or_else(|| anyhow::anyhow!("selected object '{id}' no longer exists"))
    }

    // ---- inspector: properties of the selected object ---------------

    /// Rename the selected object.
    pub fn set_selected_name(&mut self, name: &str) -> Result<()> {
        if name.trim().is_empty() {
            bail!("object name must not be empty");
        }
        self.selected_object_mut()?.name = name.to_string();
        Ok(())
    }

    /// Set the selected object's kind from a dropdown value
    /// (must be in [`KIND_OPTIONS`]).
    pub fn set_selected_kind(&mut self, kind: &str) -> Result<()> {
        if !is_valid_option(KIND_OPTIONS, kind) {
            bail!("unknown object kind '{kind}'");
        }
        let k = match kind {
            "sprite_2d" => ObjectKind::Sprite2d,
            "model_3d" => ObjectKind::Model3d,
            "box_3d" => ObjectKind::Box3d,
            "light" => ObjectKind::Light,
            "camera" => ObjectKind::Camera,
            "text" => ObjectKind::Text,
            _ => unreachable!(),
        };
        let selected_id = self
            .selected_object_id()
            .ok_or_else(|| anyhow::anyhow!("no object is selected"))?
            .to_string();
        self.selected_object_mut()?.kind = k;
        if k != ObjectKind::Camera && self.scene.active_camera_id.as_deref() == Some(&selected_id) {
            self.scene.active_camera_id = None;
        }
        Ok(())
    }

    /// Set the selected object's position.
    pub fn set_selected_position(&mut self, x: f32, y: f32, z: f32) -> Result<()> {
        if !x.is_finite() || !y.is_finite() || !z.is_finite() {
            bail!("position components must be finite");
        }
        let obj = self.selected_object_mut()?;
        obj.position = engine_core::Vec3::new(x, y, z);
        Ok(())
    }

    /// Set the selected object's scale. All components must be > 0.
    pub fn set_selected_scale(&mut self, x: f32, y: f32, z: f32) -> Result<()> {
        if !x.is_finite() || !y.is_finite() || !z.is_finite() {
            bail!("scale components must be finite");
        }
        if x <= 0.0 || y <= 0.0 || z <= 0.0 {
            bail!("scale components must be > 0 (got {x}, {y}, {z})");
        }
        let obj = self.selected_object_mut()?;
        obj.scale = engine_core::Vec3::new(x, y, z);
        Ok(())
    }

    /// Toggle the selected object's visibility checkbox.
    pub fn set_selected_visible(&mut self, visible: bool) -> Result<()> {
        self.selected_object_mut()?.visible = visible;
        Ok(())
    }

    /// Toggle one behaviour checkbox on the selected object.
    /// `name` must be in [`BEHAVIOUR_OPTIONS`].
    pub fn set_behaviour(&mut self, name: &str, enabled: bool) -> Result<()> {
        if !is_valid_option(BEHAVIOUR_OPTIONS, name) {
            bail!("unknown behaviour '{name}'");
        }
        let obj = self.selected_object_mut()?;
        match name {
            "platformer" => obj.behaviours.platformer = enabled,
            "top_down_movement" => obj.behaviours.top_down_movement = enabled,
            "draggable" => obj.behaviours.draggable = enabled,
            "physics" => obj.behaviours.physics = enabled,
            "tween" => obj.behaviours.tween = enabled,
            "pathfinding" => obj.behaviours.pathfinding = enabled,
            _ => unreachable!(),
        }
        Ok(())
    }

    /// Toggle one physics checkbox on the selected object.
    /// `name` must be in [`PHYSICS_FLAG_OPTIONS`].
    pub fn set_physics_flag(&mut self, name: &str, enabled: bool) -> Result<()> {
        if !is_valid_option(PHYSICS_FLAG_OPTIONS, name) {
            bail!("unknown physics flag '{name}'");
        }
        let obj = self.selected_object_mut()?;
        match name {
            "enabled" => obj.physics.enabled = enabled,
            "is_static" => obj.physics.is_static = enabled,
            "ccd" => obj.physics.ccd = enabled,
            _ => unreachable!(),
        }
        Ok(())
    }

    /// Set a physics numeric property on the selected object.
    /// `name` is one of `mass_kg`, `friction`, `restitution`,
    /// `gravity_scale`. Mass must be > 0; friction/restitution >= 0.
    pub fn set_physics_value(&mut self, name: &str, value: f32) -> Result<()> {
        if !value.is_finite() {
            bail!("physics value must be finite");
        }
        let obj = self.selected_object_mut()?;
        match name {
            "mass_kg" => {
                if value <= 0.0 {
                    bail!("mass_kg must be > 0");
                }
                obj.physics.mass_kg = value;
            }
            "friction" => {
                if value < 0.0 {
                    bail!("friction must be >= 0");
                }
                obj.physics.friction = value;
            }
            "restitution" => {
                if !(0.0..=1.0).contains(&value) {
                    bail!("restitution must be between 0 and 1");
                }
                obj.physics.restitution = value;
            }
            "gravity_scale" => obj.physics.gravity_scale = value,
            _ => bail!("unknown physics value '{name}'"),
        }
        Ok(())
    }

    /// Set the physics collision shape from a dropdown value
    /// (must be in [`SHAPE_OPTIONS`]).
    pub fn set_physics_shape(&mut self, shape: &str) -> Result<()> {
        if !is_valid_option(SHAPE_OPTIONS, shape) {
            bail!("unknown physics shape '{shape}'");
        }
        let s = match shape {
            "sphere" => Shape::Sphere,
            "box" => Shape::Box,
            "capsule" => Shape::Capsule,
            "mesh" => Shape::Mesh,
            "plane" => Shape::Plane,
            _ => unreachable!(),
        };
        self.selected_object_mut()?.physics.shape = s;
        Ok(())
    }

    // ---- inspector: auto collider ------------------------------------
    //
    // Automatic collision setup: the engine picks a collider when
    // the object is placed (see `add_object`). The inspector shows
    // the pick as a dropdown the user can override (manual is the
    // exception) plus an "Auto Collider" on/off checkbox.

    /// Turn automatic collision setup on/off for the selected
    /// object (the "Auto Collider" checkbox). Turning it off leaves
    /// the last pick in place but the physics side ignores it.
    pub fn set_auto_collider_enabled(&mut self, enabled: bool) -> Result<()> {
        self.selected_object_mut()?.auto_collider.enabled = enabled;
        Ok(())
    }

    /// Override the collider kind on the selected object from a
    /// dropdown value (must be in [`crate::catalog::COLLIDER_KIND_OPTIONS`]).
    /// `"auto"` clears the override — the engine's pick stands.
    /// Any other value sets `manual_override`, which wins over the
    /// pick in `AutoCollider::effective()`.
    pub fn set_collider_override(&mut self, kind: &str) -> Result<()> {
        use crate::catalog::COLLIDER_KIND_OPTIONS;
        use engine_core::ColliderKind;
        if !is_valid_option(COLLIDER_KIND_OPTIONS, kind) {
            bail!("unknown collider kind '{kind}'");
        }
        let obj = self.selected_object_mut()?;
        obj.auto_collider.manual_override = match kind {
            "auto" => None,
            "box" => Some(ColliderKind::Box),
            "sphere" => Some(ColliderKind::Sphere),
            "capsule" => Some(ColliderKind::Capsule),
            "convex_hull" => Some(ColliderKind::ConvexHull),
            "trimesh" => Some(ColliderKind::Trimesh),
            "heightfield" => Some(ColliderKind::Heightfield),
            "box2d" => Some(ColliderKind::Box2d),
            "circle2d" => Some(ColliderKind::Circle2d),
            _ => unreachable!(),
        };
        Ok(())
    }

    /// The collider kind actually in use on the selected object
    /// (manual override, else engine pick, else Box fallback), or
    /// `None` when nothing is selected.
    pub fn collider_effective(&self) -> Option<engine_core::ColliderKind> {
        self.selected_object().map(|o| o.auto_collider.effective())
    }

    // ---- inspector: light (automatic lighting) ----------------------
    //
    // The user picks a light type + intensity; the engine owns
    // shadows, falloff and PBR response. No node graph, ever.

    /// Set the light type on the selected object from a dropdown
    /// value (must be in [`LIGHT_TYPE_OPTIONS`]). If the object has
    /// no light yet, one is attached with default values (intensity
    /// 1.0, white, shadows on for directional, range 5 for point).
    pub fn set_light_type(&mut self, light_type: &str) -> Result<()> {
        if !is_valid_option(LIGHT_TYPE_OPTIONS, light_type) {
            bail!("unknown light type '{light_type}'");
        }
        let ty = match light_type {
            "directional" => engine_core::LightType::Directional,
            "point" => engine_core::LightType::Point,
            "spot" => engine_core::LightType::Spot,
            "ambient" => engine_core::LightType::Ambient,
            "hemisphere" => engine_core::LightType::Hemisphere,
            _ => unreachable!(),
        };
        let obj = self.selected_object_mut()?;
        match &mut obj.light {
            Some(light) => {
                light.light_type = ty;
                // Sensible defaults when switching into a type that
                // needs range/angle.
                if ty == engine_core::LightType::Point && light.range <= 0.0 {
                    light.range = 5.0;
                }
                if ty == engine_core::LightType::Spot {
                    if light.range <= 0.0 {
                        light.range = 10.0;
                    }
                    if light.angle_deg <= 0.0 {
                        light.angle_deg = 45.0;
                    }
                }
            }
            None => {
                obj.light = Some(match ty {
                    engine_core::LightType::Directional => engine_core::Light::directional(1.0),
                    engine_core::LightType::Point => engine_core::Light::point(1.0, 5.0),
                    engine_core::LightType::Spot => engine_core::Light {
                        light_type: ty,
                        intensity: 1.0,
                        colour: [1.0, 1.0, 1.0],
                        shadows: false,
                        range: 10.0,
                        angle_deg: 45.0,
                    },
                    engine_core::LightType::Ambient => engine_core::Light {
                        light_type: ty,
                        intensity: 0.3,
                        colour: [1.0, 1.0, 1.0],
                        shadows: false,
                        range: 0.0,
                        angle_deg: 0.0,
                    },
                    engine_core::LightType::Hemisphere => engine_core::Light {
                        light_type: ty,
                        intensity: 0.6,
                        colour: [0.6, 0.8, 1.0],
                        shadows: false,
                        range: 0.0,
                        angle_deg: 0.0,
                    },
                });
            }
        }
        Ok(())
    }

    /// Detach the light from the selected object (if any).
    pub fn remove_light(&mut self) -> Result<bool> {
        let obj = self.selected_object_mut()?;
        Ok(obj.light.take().is_some())
    }

    fn selected_light_mut(&mut self) -> Result<&mut engine_core::Light> {
        self.selected_object_mut()?
            .light
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("selected object has no light (set a light type first)"))
    }

    /// Set the selected light's intensity (must be >= 0).
    pub fn set_light_intensity(&mut self, intensity: f32) -> Result<()> {
        if !intensity.is_finite() {
            bail!("light intensity must be finite");
        }
        if intensity < 0.0 {
            bail!("light intensity must be >= 0 (got {intensity})");
        }
        self.selected_light_mut()?.intensity = intensity;
        Ok(())
    }

    /// Set the selected light's colour (each component 0.0–1.0).
    pub fn set_light_colour(&mut self, r: f32, g: f32, b: f32) -> Result<()> {
        for (name, v) in [("r", r), ("g", g), ("b", b)] {
            if !(0.0..=1.0).contains(&v) {
                bail!("light colour {name} must be between 0 and 1 (got {v})");
            }
        }
        self.selected_light_mut()?.colour = [r, g, b];
        Ok(())
    }

    /// Toggle the selected light's shadows checkbox.
    /// NOTE (v0.1): the flag is stored and uploaded to the renderer,
    /// but no shadow mapping runs yet — see renderer README.
    pub fn set_light_shadows(&mut self, shadows: bool) -> Result<()> {
        self.selected_light_mut()?.shadows = shadows;
        Ok(())
    }

    /// Set the selected light's range in world units (point/spot).
    /// Must be > 0.
    pub fn set_light_range(&mut self, range: f32) -> Result<()> {
        if !range.is_finite() {
            bail!("light range must be finite");
        }
        if range <= 0.0 {
            bail!("light range must be > 0 (got {range})");
        }
        self.selected_light_mut()?.range = range;
        Ok(())
    }

    /// Set the selected spot light's cone angle in degrees (0–180).
    pub fn set_light_angle_deg(&mut self, angle_deg: f32) -> Result<()> {
        if !(0.0..=180.0).contains(&angle_deg) {
            bail!("light angle must be between 0 and 180 degrees (got {angle_deg})");
        }
        self.selected_light_mut()?.angle_deg = angle_deg;
        Ok(())
    }

    // ---- inspector: material ----------------------------------------

    /// Set the selected object's material kind from a dropdown value
    /// (must be in [`MATERIAL_KIND_OPTIONS`]).
    pub fn set_material_kind(&mut self, kind: &str) -> Result<()> {
        if !is_valid_option(MATERIAL_KIND_OPTIONS, kind) {
            bail!("unknown material kind '{kind}'");
        }
        let k = match kind {
            "pbr" => engine_core::MaterialKind::Pbr,
            "unlit" => engine_core::MaterialKind::Unlit,
            "emissive" => engine_core::MaterialKind::Emissive,
            _ => unreachable!(),
        };
        self.selected_object_mut()?.material.kind = k;
        Ok(())
    }

    /// Set the selected object's material base colour (0.0–1.0 each).
    pub fn set_material_base_colour(&mut self, r: f32, g: f32, b: f32) -> Result<()> {
        for (name, v) in [("r", r), ("g", g), ("b", b)] {
            if !(0.0..=1.0).contains(&v) {
                bail!("material base colour {name} must be between 0 and 1 (got {v})");
            }
        }
        self.selected_object_mut()?.material.base_colour = [r, g, b];
        Ok(())
    }

    /// Set PBR metallic (0.0–1.0).
    pub fn set_material_metallic(&mut self, metallic: f32) -> Result<()> {
        if !(0.0..=1.0).contains(&metallic) {
            bail!("metallic must be between 0 and 1 (got {metallic})");
        }
        self.selected_object_mut()?.material.metallic = metallic;
        Ok(())
    }

    /// Set PBR roughness (0.0–1.0).
    pub fn set_material_roughness(&mut self, roughness: f32) -> Result<()> {
        if !(0.0..=1.0).contains(&roughness) {
            bail!("roughness must be between 0 and 1 (got {roughness})");
        }
        self.selected_object_mut()?.material.roughness = roughness;
        Ok(())
    }

    /// Set emissive strength (Emissive kind; must be >= 0).
    pub fn set_material_emissive_strength(&mut self, strength: f32) -> Result<()> {
        if !strength.is_finite() {
            bail!("emissive strength must be finite");
        }
        if strength < 0.0 {
            bail!("emissive strength must be >= 0 (got {strength})");
        }
        self.selected_object_mut()?.material.emissive_strength = strength;
        Ok(())
    }

    // ---- event sheet -------------------------------------------------

    /// Validate one event row against the catalogs.
    pub fn validate_event_row(row: &EventRow) -> Result<()> {
        if !is_valid_option(WHEN_OPTIONS, &row.when) {
            bail!("unknown 'when' value '{}'", row.when);
        }
        if !is_valid_option(CONDITION_OPTIONS, &row.condition) {
            bail!("unknown 'condition' value '{}'", row.condition);
        }
        if !is_valid_option(ACTION_OPTIONS, &row.action) {
            bail!("unknown 'action' value '{}'", row.action);
        }
        Ok(())
    }

    /// Append a validated event row. Returns its index.
    pub fn add_event_row(&mut self, row: EventRow) -> Result<usize> {
        Self::validate_event_row(&row)?;
        self.scene.events.push(row);
        Ok(self.scene.events.len() - 1)
    }

    /// Replace the event row at `index` with a validated row.
    pub fn edit_event_row(&mut self, index: usize, row: EventRow) -> Result<()> {
        Self::validate_event_row(&row)?;
        if index >= self.scene.events.len() {
            bail!("no event row at index {index}");
        }
        self.scene.events[index] = row;
        Ok(())
    }

    /// Remove the event row at `index`, returning it.
    pub fn remove_event_row(&mut self, index: usize) -> Result<EventRow> {
        if index >= self.scene.events.len() {
            bail!("no event row at index {index}");
        }
        Ok(self.scene.events.remove(index))
    }

    /// Move the event row at `index` one step up (towards 0).
    /// Returns false if it is already first.
    pub fn move_event_row_up(&mut self, index: usize) -> Result<bool> {
        if index >= self.scene.events.len() {
            bail!("no event row at index {index}");
        }
        if index == 0 {
            return Ok(false);
        }
        self.scene.events.swap(index, index - 1);
        Ok(true)
    }

    /// Move the event row at `index` one step down. Returns false if
    /// it is already last.
    pub fn move_event_row_down(&mut self, index: usize) -> Result<bool> {
        if index >= self.scene.events.len() {
            bail!("no event row at index {index}");
        }
        if index + 1 >= self.scene.events.len() {
            return Ok(false);
        }
        self.scene.events.swap(index, index + 1);
        Ok(true)
    }

    /// Toggle the `enabled` checkbox of the event row at `index`.
    pub fn set_event_row_enabled(&mut self, index: usize, enabled: bool) -> Result<()> {
        if index >= self.scene.events.len() {
            bail!("no event row at index {index}");
        }
        self.scene.events[index].enabled = enabled;
        Ok(())
    }

    // ---- scene -------------------------------------------------------

    /// Set the scene background colour (each component 0.0–1.0).
    pub fn set_background(&mut self, r: f32, g: f32, b: f32) -> Result<()> {
        for (name, v) in [("r", r), ("g", g), ("b", b)] {
            if !(0.0..=1.0).contains(&v) {
                bail!("background {name} must be between 0 and 1 (got {v})");
            }
        }
        self.scene.background = [r, g, b];
        Ok(())
    }

    /// Set the lighting quality mode (scene-level dropdown: Auto /
    /// Raster / Ray-Traced / Full Path Tracing). The value must be in
    /// [`crate::catalog::QUALITY_MODE_OPTIONS`]. Auto picks the
    /// highest tier the hardware supports; a forced mode falls back
    /// to raster when the hardware cannot do it — the renderer
    /// resolves it via `engine_core::tier_for_quality`.
    pub fn set_lighting_quality(&mut self, mode: &str) -> Result<()> {
        use crate::catalog::QUALITY_MODE_OPTIONS;
        if !is_valid_option(QUALITY_MODE_OPTIONS, mode) {
            bail!("unknown lighting quality mode '{mode}'");
        }
        self.scene.lighting_quality = match mode {
            "raster" => QualityMode::Raster,
            "ray_traced" => QualityMode::RayTraced,
            "full_path_tracing" => QualityMode::FullPathTracing,
            _ => QualityMode::Auto,
        };
        Ok(())
    }

    /// Set the frame generation mode (scene-level dropdown: Off /
    /// Auto / AMD FSR / NVIDIA DLSS). The value must be in
    /// [`crate::catalog::FRAME_GEN_MODE_OPTIONS`]. The renderer
    /// resolves it via `engine_core::frame_gen_for_mode` against
    /// the detected GPU capability — forced DLSS without an RTX GPU
    /// (or SDK) resolves to off, never faked.
    pub fn set_frame_gen(&mut self, mode: &str) -> Result<()> {
        use crate::catalog::FRAME_GEN_MODE_OPTIONS;
        if !is_valid_option(FRAME_GEN_MODE_OPTIONS, mode) {
            bail!("unknown frame generation mode '{mode}'");
        }
        self.scene.frame_gen = match mode {
            "off" => FrameGenMode::Off,
            "fsr" => FrameGenMode::Fsr,
            "dlss" => FrameGenMode::Dlss,
            _ => FrameGenMode::Auto,
        };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_core::{example_scene, GameObject};

    fn state() -> EditorState {
        EditorState::new(example_scene())
    }

    #[test]
    fn add_and_select_object() {
        let mut ed = state();
        let obj = GameObject::sprite_2d("obj-hero", "Hero", "sprites/hero.png");
        ed.add_object(obj).unwrap();
        assert_eq!(ed.scene.objects.len(), 3);
        ed.select_object(Some("obj-hero")).unwrap();
        assert_eq!(ed.selected_object().unwrap().name, "Hero");
        // Duplicate id is rejected.
        assert!(ed
            .add_object(GameObject::sprite_2d("obj-hero", "Copy", "sprites/x.png"))
            .is_err());
        // Selecting a missing id is rejected and keeps the old selection.
        assert!(ed.select_object(Some("nope")).is_err());
        assert_eq!(ed.selected_object().unwrap().id, "obj-hero");
    }

    #[test]
    fn remove_object_clears_selection() {
        let mut ed = state();
        ed.select_object(Some("obj-coin")).unwrap();
        let removed = ed.remove_object("obj-coin").unwrap();
        assert_eq!(removed.name, "Coin");
        assert!(ed.selected_object().is_none());
        assert!(ed.remove_object("obj-coin").is_err());
    }

    #[test]
    fn active_camera_selection_is_explicit_and_clears_on_mutation() {
        let mut ed = state();
        ed.add_object(GameObject::camera_object("camera-1", "Camera 1"))
            .unwrap();
        ed.select_object(Some("camera-1")).unwrap();
        assert!(!ed.selected_camera_is_active());
        ed.set_selected_camera_active(true).unwrap();
        assert!(ed.selected_camera_is_active());
        assert_eq!(ed.scene.active_camera_id.as_deref(), Some("camera-1"));

        ed.set_selected_camera_active(false).unwrap();
        assert_eq!(ed.scene.active_camera_id, None);
        ed.set_selected_camera_active(true).unwrap();
        ed.set_selected_kind("box_3d").unwrap();
        assert_eq!(ed.scene.active_camera_id, None);

        ed.set_selected_kind("camera").unwrap();
        ed.set_selected_camera_active(true).unwrap();
        ed.remove_object("camera-1").unwrap();
        assert_eq!(ed.scene.active_camera_id, None);
        assert!(ed.set_selected_camera_active(true).is_err());
    }

    #[test]
    fn camera_projection_edits_are_validated_and_preserve_projection_values() {
        let mut ed = state();
        let mut camera = GameObject::camera_object("camera-1", "Camera 1");
        let settings = camera.camera_settings.as_mut().unwrap();
        settings.vertical_fov_degrees = 72.0;
        settings.orthographic_height = 16.0;
        ed.add_object(camera).unwrap();
        ed.select_object(Some("camera-1")).unwrap();

        ed.set_selected_camera_projection_value(80.0).unwrap();
        let settings = ed.selected_object().unwrap().camera_settings.unwrap();
        assert_eq!(settings.vertical_fov_degrees, 80.0);
        assert_eq!(settings.orthographic_height, 16.0);
        for invalid in [0.0, 180.0, f32::NAN, f32::INFINITY] {
            assert!(ed.set_selected_camera_projection_value(invalid).is_err());
        }
        assert_eq!(
            ed.selected_object()
                .unwrap()
                .camera_settings
                .unwrap()
                .vertical_fov_degrees,
            80.0
        );

        ed.set_selected_camera_projection("orthographic").unwrap();
        ed.set_selected_camera_projection_value(24.5).unwrap();
        let settings = ed.selected_object().unwrap().camera_settings.unwrap();
        assert_eq!(settings.projection, CameraProjection::Orthographic);
        assert_eq!(settings.vertical_fov_degrees, 80.0);
        assert_eq!(settings.orthographic_height, 24.5);
        for invalid in [0.0, 0.0005, 1_000_001.0, f32::NAN, f32::INFINITY] {
            assert!(ed.set_selected_camera_projection_value(invalid).is_err());
        }
        assert_eq!(
            ed.step_selected_camera_projection_value(true).unwrap(),
            25.5
        );
        assert_eq!(
            ed.step_selected_camera_projection_value(false).unwrap(),
            24.5
        );

        ed.set_selected_camera_projection("perspective").unwrap();
        assert_eq!(
            ed.selected_object()
                .unwrap()
                .camera_settings
                .unwrap()
                .projection,
            CameraProjection::Perspective
        );
        ed.set_selected_camera_projection_value(178.0).unwrap();
        assert_eq!(
            ed.step_selected_camera_projection_value(true).unwrap(),
            179.9
        );
        assert_eq!(
            ed.step_selected_camera_projection_value(true).unwrap(),
            179.9
        );
        assert_eq!(
            ed.step_selected_camera_projection_value(false).unwrap(),
            174.9
        );
        assert!(ed.set_selected_camera_projection("fish_eye").is_err());

        ed.select_object(Some("obj-coin")).unwrap();
        assert!(ed.set_selected_camera_projection("orthographic").is_err());
        assert!(ed.set_selected_camera_projection_value(10.0).is_err());
        assert!(ed.step_selected_camera_projection_value(true).is_err());
    }

    #[test]
    fn inspector_property_edits() {
        let mut ed = state();
        ed.select_object(Some("obj-coin")).unwrap();
        ed.set_selected_name("Gold Coin").unwrap();
        assert_eq!(ed.selected_object().unwrap().name, "Gold Coin");
        assert!(ed.set_selected_name("   ").is_err());

        ed.set_selected_kind("box_3d").unwrap();
        assert_eq!(ed.selected_object().unwrap().kind, ObjectKind::Box3d);
        assert!(ed.set_selected_kind("portal").is_err());

        ed.set_selected_position(1.0, 2.0, 3.0).unwrap();
        assert_eq!(ed.selected_object().unwrap().position.x, 1.0);
        let original_position = ed.selected_object().unwrap().position;
        assert!(ed.set_selected_position(f32::NAN, 0.0, 0.0).is_err());
        assert_eq!(ed.selected_object().unwrap().position, original_position);
        ed.set_selected_scale(2.0, 2.0, 2.0).unwrap();
        assert!(ed.set_selected_scale(0.0, 1.0, 1.0).is_err());
        assert!(ed.set_selected_scale(-1.0, 1.0, 1.0).is_err());
        let original_scale = ed.selected_object().unwrap().scale;
        assert!(ed.set_selected_scale(f32::INFINITY, 1.0, 1.0).is_err());
        assert_eq!(ed.selected_object().unwrap().scale, original_scale);

        ed.set_selected_visible(false).unwrap();
        assert!(!ed.selected_object().unwrap().visible);
    }

    #[test]
    fn behaviour_and_physics_checkboxes() {
        let mut ed = state();
        ed.select_object(Some("obj-tree")).unwrap();
        ed.set_behaviour("platformer", true).unwrap();
        ed.set_behaviour("draggable", true).unwrap();
        let obj = ed.selected_object().unwrap();
        assert!(obj.behaviours.platformer && obj.behaviours.draggable);
        assert!(!obj.behaviours.physics);
        assert!(ed.set_behaviour("fly", true).is_err());

        ed.set_physics_flag("is_static", false).unwrap();
        assert!(!ed.selected_object().unwrap().physics.is_static);
        assert!(ed.set_physics_flag("anti_gravity", true).is_err());

        ed.set_physics_value("mass_kg", 2.5).unwrap();
        assert_eq!(ed.selected_object().unwrap().physics.mass_kg, 2.5);
        assert!(ed.set_physics_value("mass_kg", 0.0).is_err());
        assert!(ed.set_physics_value("mass_kg", f32::INFINITY).is_err());
        let gravity_scale = ed.selected_object().unwrap().physics.gravity_scale;
        assert!(ed
            .set_physics_value("gravity_scale", f32::NEG_INFINITY)
            .is_err());
        assert!(ed.set_physics_value("friction", f32::NAN).is_err());
        assert_eq!(
            ed.selected_object().unwrap().physics.gravity_scale,
            gravity_scale
        );
        assert!(ed.set_physics_value("restitution", 1.5).is_err());
        ed.set_physics_value("restitution", 0.8).unwrap();

        ed.set_physics_shape("capsule").unwrap();
        assert_eq!(ed.selected_object().unwrap().physics.shape, Shape::Capsule);
        assert!(ed.set_physics_shape("torus").is_err());
    }

    #[test]
    fn edits_require_a_selection() {
        let mut ed = state();
        assert!(ed.set_selected_name("X").is_err());
        assert!(ed.set_behaviour("physics", true).is_err());
        assert!(ed.set_physics_shape("box").is_err());
    }

    #[test]
    fn event_row_crud_with_validation() {
        let mut ed = state();
        assert_eq!(ed.scene.events.len(), 1);

        let idx = ed
            .add_event_row(EventRow::new("on_key_press", "always", "play_sound"))
            .unwrap();
        assert_eq!(idx, 1);
        assert_eq!(ed.scene.events.len(), 2);

        // Unknown dropdown values are rejected.
        assert!(ed
            .add_event_row(EventRow::new("on_teleport", "always", "play_sound"))
            .is_err());
        assert!(ed
            .add_event_row(EventRow::new("on_start", "maybe", "play_sound"))
            .is_err());
        assert!(ed
            .add_event_row(EventRow::new("on_start", "always", "explode"))
            .is_err());
        assert_eq!(ed.scene.events.len(), 2);

        // Edit, disable, reorder, remove.
        let mut row = EventRow::new("every_frame", "score_greater_than", "add_score");
        row.condition_arg = Some("10".to_string());
        ed.edit_event_row(1, row).unwrap();
        assert_eq!(ed.scene.events[1].when, "every_frame");
        assert!(ed
            .edit_event_row(9, EventRow::new("on_start", "always", "play_sound"))
            .is_err());

        ed.set_event_row_enabled(1, false).unwrap();
        assert!(!ed.scene.events[1].enabled);
        assert!(ed.set_event_row_enabled(9, false).is_err());

        assert!(ed.move_event_row_up(1).unwrap());
        assert_eq!(ed.scene.events[0].when, "every_frame");
        assert!(!ed.move_event_row_up(0).unwrap());
        assert!(ed.move_event_row_down(0).unwrap());
        assert!(!ed.move_event_row_down(1).unwrap());
        assert!(ed.move_event_row_down(9).is_err());

        let removed = ed.remove_event_row(1).unwrap();
        assert_eq!(removed.when, "every_frame");
        assert_eq!(ed.scene.events.len(), 1);
        assert!(ed.remove_event_row(5).is_err());
    }

    #[test]
    fn background_validation() {
        let mut ed = state();
        ed.set_background(0.2, 0.3, 0.4).unwrap();
        assert_eq!(ed.scene.background, [0.2, 0.3, 0.4]);
        assert!(ed.set_background(1.2, 0.0, 0.0).is_err());
        assert!(ed.set_background(0.0, -0.1, 0.0).is_err());
    }

    #[test]
    fn lighting_quality_and_frame_gen_dropdowns() {
        let mut ed = state();
        // Defaults are Auto (serde-defaulted in engine-core).
        assert_eq!(ed.scene.lighting_quality, engine_core::QualityMode::Auto);
        assert_eq!(ed.scene.frame_gen, engine_core::FrameGenMode::Auto);
        ed.set_lighting_quality("ray_traced").unwrap();
        assert_eq!(
            ed.scene.lighting_quality,
            engine_core::QualityMode::RayTraced
        );
        ed.set_lighting_quality("full_path_tracing").unwrap();
        assert_eq!(
            ed.scene.lighting_quality,
            engine_core::QualityMode::FullPathTracing
        );
        ed.set_lighting_quality("raster").unwrap();
        assert_eq!(ed.scene.lighting_quality, engine_core::QualityMode::Raster);
        assert!(ed.set_lighting_quality("ultra").is_err());
        ed.set_frame_gen("fsr").unwrap();
        assert_eq!(ed.scene.frame_gen, engine_core::FrameGenMode::Fsr);
        ed.set_frame_gen("dlss").unwrap();
        assert_eq!(ed.scene.frame_gen, engine_core::FrameGenMode::Dlss);
        ed.set_frame_gen("off").unwrap();
        assert_eq!(ed.scene.frame_gen, engine_core::FrameGenMode::Off);
        assert!(ed.set_frame_gen("xess").is_err());
        // Both survive a project JSON round-trip.
        let project = engine_core::Project {
            scenes: vec![ed.scene.clone()],
            ..engine_core::Project::new("T")
        };
        let json = serde_json::to_string(&project).unwrap();
        let back: engine_core::Project = serde_json::from_str(&json).unwrap();
        assert_eq!(
            back.scenes[0].lighting_quality,
            engine_core::QualityMode::Raster
        );
        assert_eq!(back.scenes[0].frame_gen, engine_core::FrameGenMode::Off);
    }

    #[test]
    fn auto_collider_picked_on_placement_and_overridable() {
        let mut ed = EditorState::new_empty("Collider");
        // 2D sprite -> Box2d the moment it lands.
        ed.add_object(GameObject::sprite_2d("obj-coin", "Coin", "coin.png"))
            .unwrap();
        let coin = ed
            .scene
            .objects
            .iter()
            .find(|o| o.id == "obj-coin")
            .unwrap();
        assert!(coin.auto_collider.enabled, "auto collider is on by default");
        assert_eq!(
            coin.auto_collider.picked,
            Some(engine_core::ColliderKind::Box2d)
        );
        assert_eq!(
            coin.auto_collider.effective(),
            engine_core::ColliderKind::Box2d
        );
        // 3D box -> Box; model without mesh info -> Box.
        ed.add_object(GameObject::model_3d("obj-tree", "Tree", "tree.glb"))
            .unwrap();
        let tree = ed
            .scene
            .objects
            .iter()
            .find(|o| o.id == "obj-tree")
            .unwrap();
        assert_eq!(
            tree.auto_collider.picked,
            Some(engine_core::ColliderKind::Box)
        );

        // Inspector: override the pick, then clear it back to auto.
        ed.select_object(Some("obj-coin")).unwrap();
        assert_eq!(
            ed.collider_effective(),
            Some(engine_core::ColliderKind::Box2d)
        );
        ed.set_collider_override("capsule").unwrap();
        assert_eq!(
            ed.selected_object().unwrap().auto_collider.manual_override,
            Some(engine_core::ColliderKind::Capsule)
        );
        assert_eq!(
            ed.collider_effective(),
            Some(engine_core::ColliderKind::Capsule)
        );
        ed.set_collider_override("auto").unwrap();
        assert_eq!(
            ed.selected_object().unwrap().auto_collider.manual_override,
            None
        );
        assert_eq!(
            ed.collider_effective(),
            Some(engine_core::ColliderKind::Box2d)
        );
        assert!(ed.set_collider_override("banana").is_err());

        // Checkbox: turning auto-collider off keeps the pick stored.
        ed.set_auto_collider_enabled(false).unwrap();
        assert!(!ed.selected_object().unwrap().auto_collider.enabled);
        assert_eq!(
            ed.selected_object().unwrap().auto_collider.picked,
            Some(engine_core::ColliderKind::Box2d)
        );
        ed.set_auto_collider_enabled(true).unwrap();

        // Edits require a selection; placement keeps an existing pick.
        ed.select_object(None).unwrap();
        assert!(ed.set_collider_override("box").is_err());
        assert!(ed.set_auto_collider_enabled(false).is_err());
        assert_eq!(ed.collider_effective(), None);
        let mut pre_picked = GameObject::sprite_2d("obj-keep", "Keep", "k.png");
        pre_picked.auto_collider.picked = Some(engine_core::ColliderKind::Circle2d);
        ed.add_object(pre_picked).unwrap();
        assert_eq!(
            ed.scene
                .objects
                .iter()
                .find(|o| o.id == "obj-keep")
                .unwrap()
                .auto_collider
                .picked,
            Some(engine_core::ColliderKind::Circle2d),
            "placement must not overwrite an existing pick"
        );
    }

    #[test]
    fn light_type_attach_and_edit() {
        let mut ed = state();
        ed.select_object(Some("obj-tree")).unwrap();
        // Attaching a point light gives sane defaults.
        ed.set_light_type("point").unwrap();
        let light = ed.selected_object().unwrap().light.as_ref().unwrap();
        assert_eq!(light.light_type, engine_core::LightType::Point);
        assert!((light.intensity - 1.0).abs() < 1e-6);
        assert!((light.range - 5.0).abs() < 1e-6);

        ed.set_light_intensity(2.5).unwrap();
        assert!(
            (ed.selected_object()
                .unwrap()
                .light
                .as_ref()
                .unwrap()
                .intensity
                - 2.5)
                .abs()
                < 1e-6
        );
        assert!(ed.set_light_intensity(-1.0).is_err());
        assert!(ed.set_light_intensity(f32::INFINITY).is_err());
        assert_eq!(
            ed.selected_object()
                .unwrap()
                .light
                .as_ref()
                .unwrap()
                .intensity,
            2.5
        );

        ed.set_light_colour(1.0, 0.5, 0.0).unwrap();
        assert_eq!(
            ed.selected_object().unwrap().light.as_ref().unwrap().colour,
            [1.0, 0.5, 0.0]
        );
        assert!(ed.set_light_colour(1.5, 0.0, 0.0).is_err());

        ed.set_light_shadows(true).unwrap();
        assert!(
            ed.selected_object()
                .unwrap()
                .light
                .as_ref()
                .unwrap()
                .shadows
        );

        ed.set_light_range(8.0).unwrap();
        assert!(ed.set_light_range(0.0).is_err());
        assert!(ed.set_light_range(f32::NAN).is_err());
        assert_eq!(
            ed.selected_object().unwrap().light.as_ref().unwrap().range,
            8.0
        );

        // Switching to spot fills in a default cone angle.
        ed.set_light_type("spot").unwrap();
        let light = ed.selected_object().unwrap().light.as_ref().unwrap();
        assert_eq!(light.light_type, engine_core::LightType::Spot);
        assert!((light.angle_deg - 45.0).abs() < 1e-6);
        ed.set_light_angle_deg(60.0).unwrap();
        assert!(ed.set_light_angle_deg(200.0).is_err());
        assert!(ed.set_light_angle_deg(-5.0).is_err());

        // Unknown light type is rejected.
        assert!(ed.set_light_type("laser").is_err());
    }

    #[test]
    fn light_edits_require_a_light() {
        let mut ed = state();
        ed.select_object(Some("obj-coin")).unwrap();
        assert!(ed.selected_object().unwrap().light.is_none());
        assert!(ed.set_light_intensity(1.0).is_err());
        assert!(ed.set_light_colour(1.0, 1.0, 1.0).is_err());
        assert!(ed.set_light_shadows(true).is_err());
        assert!(ed.set_light_range(5.0).is_err());
        assert!(ed.set_light_angle_deg(30.0).is_err());
        assert!(!ed.remove_light().unwrap());
        // Attach, then detach.
        ed.set_light_type("ambient").unwrap();
        assert!(ed.selected_object().unwrap().light.is_some());
        assert!(ed.remove_light().unwrap());
        assert!(ed.selected_object().unwrap().light.is_none());
    }

    #[test]
    fn material_edits() {
        let mut ed = state();
        ed.select_object(Some("obj-tree")).unwrap();
        ed.set_material_kind("emissive").unwrap();
        assert_eq!(
            ed.selected_object().unwrap().material.kind,
            engine_core::MaterialKind::Emissive
        );
        assert!(ed.set_material_kind("glass").is_err());

        ed.set_material_base_colour(0.2, 0.4, 0.6).unwrap();
        assert_eq!(
            ed.selected_object().unwrap().material.base_colour,
            [0.2, 0.4, 0.6]
        );
        assert!(ed.set_material_base_colour(2.0, 0.0, 0.0).is_err());

        ed.set_material_metallic(0.9).unwrap();
        ed.set_material_roughness(0.2).unwrap();
        ed.set_material_emissive_strength(2.0).unwrap();
        let m = &ed.selected_object().unwrap().material;
        assert!((m.metallic - 0.9).abs() < 1e-6);
        assert!((m.roughness - 0.2).abs() < 1e-6);
        assert!((m.emissive_strength - 2.0).abs() < 1e-6);
        assert!(ed.set_material_emissive_strength(f32::INFINITY).is_err());
        assert_eq!(
            ed.selected_object().unwrap().material.emissive_strength,
            2.0
        );
        assert!(ed.set_material_metallic(1.5).is_err());
        assert!(ed.set_material_roughness(-0.1).is_err());
        assert!(ed.set_material_emissive_strength(-1.0).is_err());
    }

    #[test]
    fn light_and_material_round_trip_through_project_json() {
        let mut ed = state();
        ed.select_object(Some("obj-tree")).unwrap();
        ed.set_light_type("directional").unwrap();
        ed.set_light_intensity(1.5).unwrap();
        ed.set_material_kind("pbr").unwrap();
        ed.set_material_metallic(0.8).unwrap();
        let project = engine_core::Project {
            format: "stanbeyond-1".to_string(),
            name: "T".to_string(),
            version: "0.1.0".to_string(),
            scenes: vec![ed.scene.clone()],
            input_bindings: input::InputMap::default(),
            gdevelop_compat: serde_json::json!({}),
            script_breakpoints: std::collections::HashMap::new(),
            script_watches: Vec::new(),
        };
        let back = engine_core::Project::from_json(&project.to_json().unwrap()).unwrap();
        let tree = back.scenes[0]
            .objects
            .iter()
            .find(|o| o.id == "obj-tree")
            .unwrap();
        let light = tree.light.as_ref().unwrap();
        assert_eq!(light.light_type, engine_core::LightType::Directional);
        assert!((light.intensity - 1.5).abs() < 1e-6);
        assert!((tree.material.metallic - 0.8).abs() < 1e-6);
    }

    #[test]
    fn tab_switching_keeps_per_tab_selection() {
        let mut ed = state();
        // Select the coin in the 2D tab.
        ed.select_object(Some("obj-coin")).unwrap();
        assert_eq!(ed.selected_object().unwrap().id, "obj-coin");
        // Switch to the 3D tab: no selection there yet, and the
        // 2D selection is untouched.
        ed.switch_tab(crate::tabs::EditorTab::Viewport3d);
        assert!(ed.selected_object().is_none());
        ed.select_object(Some("obj-tree")).unwrap();
        assert_eq!(ed.selected_object().unwrap().id, "obj-tree");
        // Back to 2D: the coin is still selected there.
        ed.switch_tab(crate::tabs::EditorTab::Viewport2d);
        assert_eq!(ed.selected_object().unwrap().id, "obj-coin");
        // The Modeling tab reports the 2D selection.
        ed.switch_tab(crate::tabs::EditorTab::Modeling);
        assert_eq!(ed.selected_object().unwrap().id, "obj-coin");
        // Removing an object clears it from both tabs' selections.
        ed.switch_tab(crate::tabs::EditorTab::Viewport3d);
        ed.remove_object("obj-tree").unwrap();
        assert!(ed.selected_object().is_none());
        ed.switch_tab(crate::tabs::EditorTab::Viewport2d);
        assert_eq!(ed.selected_object().unwrap().id, "obj-coin");
        ed.remove_object("obj-coin").unwrap();
        assert!(ed.selected_object().is_none());
    }

    #[test]
    fn modeling_tab_starts_without_search() {
        let ed = state();
        assert_eq!(ed.active_tab(), crate::tabs::EditorTab::Viewport2d);
        assert!(!ed.tabs.modeling.search_available);
        assert!(ed.tabs.modeling.selected_asset.is_none());
        assert!(ed.tabs.modeling.results.is_empty());
    }

    #[test]
    fn ai_assist_gates_default_off() {
        // Stanley 2026-11-27, binding: ALL AI optional, both gates
        // default OFF. A fresh editor state enables nothing.
        let ed = state();
        assert!(!ed.ai_assist.ai_enabled);
        assert!(!ed.ai_assist.playtest_enabled);
        assert!(!ed.ai_assist.balance_enabled);
        assert!(!ed.ai_assist.playtest_on());
        assert!(!ed.ai_assist.balance_on());
    }

    #[test]
    fn ai_master_on_alone_enables_neither_feature() {
        let mut ed = state();
        ed.set_ai_enabled(true);
        assert!(ed.ai_assist.ai_enabled);
        assert!(!ed.ai_assist.playtest_on());
        assert!(!ed.ai_assist.balance_on());
    }

    #[test]
    fn ai_sub_flag_on_alone_enables_nothing() {
        // Either sub-flag on with the master off: still off. The
        // two-gate rule is enforced by AiAssist itself; the editor
        // only flips the flags, never the semantics.
        let mut ed = state();
        ed.set_ai_playtest_enabled(true);
        ed.set_ai_balance_enabled(true);
        assert!(!ed.ai_assist.playtest_on());
        assert!(!ed.ai_assist.balance_on());
        // Both gates on: each feature is on independently.
        ed.set_ai_enabled(true);
        assert!(ed.ai_assist.playtest_on());
        assert!(ed.ai_assist.balance_on());
        // Master off again: everything off, sub-flags remembered
        // but inert.
        ed.set_ai_enabled(false);
        assert!(!ed.ai_assist.playtest_on());
        assert!(!ed.ai_assist.balance_on());
        assert!(ed.ai_assist.playtest_enabled);
        assert!(ed.ai_assist.balance_enabled);
    }

    #[test]
    fn state_round_trips_through_project_json() {
        let mut ed = state();
        ed.add_event_row(EventRow::new("on_start", "always", "show_text"))
            .unwrap();
        let project = engine_core::Project {
            format: "stanbeyond-1".to_string(),
            name: "T".to_string(),
            version: "0.1.0".to_string(),
            scenes: vec![ed.scene.clone()],
            input_bindings: input::InputMap::default(),
            gdevelop_compat: serde_json::json!({}),
            script_breakpoints: std::collections::HashMap::new(),
            script_watches: Vec::new(),
        };
        let json = project.to_json().unwrap();
        let back = engine_core::Project::from_json(&json).unwrap();
        assert_eq!(back.scenes[0].events.len(), 2);
    }

    #[test]
    fn vr_session_holder_starts_empty_and_clears() {
        let mut ed = state();
        assert!(!ed.vr_session_running());
        assert!(ed.vr_session.is_none());
        ed.clear_vr_session(); // no-op with no session held
        assert!(ed.vr_session.is_none());
        // Hold a mock session: the holder only stores it; the
        // shell owns starting/stopping.
        ed.vr_panel.set_mode(crate::vr_panel::VrMode::MockPreview);
        ed.vr_panel.set_enabled(true);
        let config = ed.vr_panel.to_config().unwrap();
        let session = vr_xr::session::VrSession::new(config).unwrap();
        ed.vr_session = Some(session);
        assert!(!ed.vr_session_running());
        ed.vr_session.as_mut().unwrap().start().unwrap();
        assert!(ed.vr_session_running());
        ed.clear_vr_session();
        assert!(ed.vr_session.is_none());
        assert!(!ed.vr_session_running());
    }
}
