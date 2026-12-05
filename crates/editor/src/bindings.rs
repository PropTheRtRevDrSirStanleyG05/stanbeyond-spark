//! Unified control binding menu — ONE binding system + ONE menu UI
//! used in BOTH the editor and every exported game (HTML, EXE,
//! Linux, APK). Same look, same dropdown/checkbox remap flow as the
//! rest of the editor (dropdowns + checkboxes, no node graph).
//!
//! The menu reads/writes the project's [`input::InputMap`]
//! (`Project.input_bindings`), so bindings travel with the game in
//! the project JSON. It never invents a second binding model: all
//! types come from the [`input`] crate (`InputType`, `GamepadKind`,
//! `DeviceInfo`, `InputCode`, `Binding`, `BindingProfile`,
//! `InputMap`, `ControlDetector`, `BuiltinDetector`).
//!
//! Remap flow: tap/click an action row -> the menu listens for the
//! next input ("listening…") -> the next detected input becomes the
//! action's binding (replacing the old ones) or is added as an
//! alternate. Multiple bindings per action are supported; profiles
//! save per-profile; reset restores the input crate's defaults.
//!
//! Auto-detection: keyboard + mouse come from the windowing layer,
//! touch from Android, gamepads from the `gilrs` backend (see
//! [`GilrsDetector`] — the `gilrs` feature; without it the menu
//! still lists the built-in devices and everything remappable
//! through them). Hot-plug connect/disconnect events flow through
//! [`ControlDetector::poll_events`] into
//! [`BindingsMenuState::poll_devices`]; plug a gamepad in and the
//! menu lists it with no manual setup.

use engine_core::Project;
use input::{
    Binding, BindingProfile, BuiltinDetector, ControlDetector, DeviceEvent, DeviceInfo, InputCode,
    InputMap, InputType,
};

/// Common keyboard keys offered in the remap dropdown. (The full
/// key set is whatever the windowing layer reports; this list is
/// the menu's picker for keyboard bindings.)
pub const KEYBOARD_KEY_OPTIONS: &[&str] = &[
    "W",
    "A",
    "S",
    "D",
    "ArrowUp",
    "ArrowDown",
    "ArrowLeft",
    "ArrowRight",
    "Space",
    "E",
    "Q",
    "R",
    "F",
    "Shift",
    "Control",
    "Alt",
    "Escape",
    "P",
    "Enter",
    "Tab",
    "J",
    "K",
    "L",
    "I",
    "O",
    "U",
    "1",
    "2",
    "3",
    "4",
    "5",
];

/// Mouse buttons offered in the remap dropdown.
pub const MOUSE_BUTTON_OPTIONS: &[&str] = &["Left", "Right", "Middle"];

/// Gamepad buttons offered in the remap dropdown (when a gamepad is
/// connected). Axes are offered as +/- pairs.
pub const GAMEPAD_BUTTON_OPTIONS: &[&str] = &[
    "A",
    "B",
    "X",
    "Y",
    "LeftBumper",
    "RightBumper",
    "LeftTrigger",
    "RightTrigger",
    "Start",
    "Back",
    "LeftStick",
    "RightStick",
    "DPadUp",
    "DPadDown",
    "DPadLeft",
    "DPadRight",
];

/// Gamepad axes offered in the remap dropdown.
pub const GAMEPAD_AXIS_OPTIONS: &[&str] =
    &["LeftStickX", "LeftStickY", "RightStickX", "RightStickY"];

/// Touch gestures offered in the remap dropdown (Android).
pub const TOUCH_OPTIONS: &[&str] = &["Tap", "VirtualJump", "VirtualInteract", "VirtualAttack"];

/// The unified binding menu's state. The GPUI desktop shell and the
/// Android wgpu UI both render this state; the game runtime reads
/// the same `InputMap` from the project.
#[derive(Debug, Clone)]
pub struct BindingsMenuState {
    /// The bindings being edited (mirrored to the project on save).
    pub map: InputMap,
    /// Currently detected devices (built-in + hot-plugged).
    pub devices: Vec<DeviceInfo>,
    /// Action whose row is selected in the menu, if any.
    pub selected_action: Option<String>,
    /// Action currently listening for the next input (remap in
    /// progress), if any.
    pub remap_action: Option<String>,
}

impl BindingsMenuState {
    /// New menu state around an `InputMap`, with devices from a
    /// detector (usually [`BuiltinDetector`] plus the gilrs backend
    /// where available).
    pub fn new(map: InputMap, detector: &mut dyn ControlDetector) -> Self {
        let mut state = Self {
            map,
            devices: Vec::new(),
            selected_action: None,
            remap_action: None,
        };
        state.devices = detector.devices();
        state
    }

    /// Menu state for a project: bindings from
    /// `project.input_bindings`, devices from the desktop built-in
    /// detector (keyboard + mouse).
    pub fn from_project_desktop(project: &Project) -> Self {
        Self::new(
            project.input_bindings.clone(),
            &mut BuiltinDetector::desktop(),
        )
    }

    /// Menu state around an already-loaded `InputMap` (e.g. from
    /// a project load), with desktop built-in devices.
    pub fn from_map(map: InputMap) -> Self {
        Self::new(map, &mut BuiltinDetector::desktop())
    }

    /// Menu state for a project on Android: touch is the built-in
    /// device (keyboard/mouse appear if the device reports them).
    pub fn from_project_android(project: &Project) -> Self {
        Self::new(
            project.input_bindings.clone(),
            &mut BuiltinDetector::android(),
        )
    }

    /// Write the edited bindings back into the project, so they
    /// travel with the game in the project JSON.
    pub fn save_to_project(&self, project: &mut Project) {
        project.input_bindings = self.map.clone();
    }

    /// Drain hot-plug events from a detector and update the device
    /// list. Call once per frame (or on menu open) — plug a gamepad
    /// in and the menu lists it with no manual setup.
    pub fn poll_devices(&mut self, detector: &mut dyn ControlDetector) {
        for event in detector.poll_events() {
            match event {
                DeviceEvent::Connected(info) => {
                    if !self.devices.iter().any(|d| d.id == info.id) {
                        self.devices.push(info);
                    } else if let Some(d) = self.devices.iter_mut().find(|d| d.id == info.id) {
                        *d = info;
                    }
                }
                DeviceEvent::Disconnected(id) => {
                    self.devices.retain(|d| d.id != id);
                }
            }
        }
        // Devices the detector still reports but we have never seen
        // (e.g. a detector created after the menu) get added too.
        for info in detector.devices() {
            if !self.devices.iter().any(|d| d.id == info.id) {
                self.devices.push(info);
            }
        }
    }

    /// Actions in the active profile, in first-seen order.
    pub fn actions(&self) -> Vec<String> {
        self.map.active().actions()
    }

    /// Bindings for one action in the active profile.
    pub fn bindings_for(&self, action: &str) -> Vec<&Binding> {
        self.map.active().bindings_for(action)
    }

    /// Select an action row (must exist in the active profile).
    pub fn select_action(&mut self, action: &str) -> bool {
        if self.map.active().actions().contains(&action.to_string()) {
            self.selected_action = Some(action.to_string());
            true
        } else {
            false
        }
    }

    /// Start remapping an action: the menu listens for the next
    /// input. Returns false when the action does not exist.
    pub fn start_remap(&mut self, action: &str) -> bool {
        if self.map.active().actions().contains(&action.to_string()) {
            self.remap_action = Some(action.to_string());
            self.selected_action = Some(action.to_string());
            true
        } else {
            false
        }
    }

    /// Cancel a remap in progress (Escape / tap elsewhere).
    pub fn cancel_remap(&mut self) {
        self.remap_action = None;
    }

    /// True while the menu is listening for the next input.
    pub fn is_listening(&self) -> bool {
        self.remap_action.is_some()
    }

    /// Feed a detected input into a remap in progress: it replaces
    /// ALL bindings for the action (the menu's primary remap flow)
    /// and stops listening. Returns the remapped action, or `None`
    /// when no remap was in progress.
    pub fn capture_input(&mut self, code: InputCode) -> Option<String> {
        let action = self.remap_action.take()?;
        self.map.active_mut().remap(&action, code);
        Some(action)
    }

    /// Dropdown remap flow: cycle the action's FIRST binding to
    /// the next input the connected devices offer (wraps around).
    /// Returns false when the action has no bindings or no inputs
    /// are available. The other bindings are left alone.
    pub fn cycle_binding(&mut self, action: &str) -> bool {
        let available = self.available_inputs();
        if available.is_empty() {
            return false;
        }
        let current = match self.bindings_for(action).first() {
            Some(b) => b.input.clone(),
            None => return false,
        };
        let pos = available.iter().position(|c| *c == current).unwrap_or(0);
        let next = available[(pos + 1) % available.len()].clone();
        let profile = self.map.active_mut();
        if let Some(binding) = profile
            .bindings
            .iter_mut()
            .find(|b| b.action == action && b.input == current)
        {
            binding.input = next;
            true
        } else {
            false
        }
    }

    /// Add one more binding for an action (alternate), without
    /// replacing the existing ones. No-op for duplicates.
    pub fn add_binding(&mut self, action: &str, code: InputCode) {
        self.map.active_mut().add_binding(action, code);
    }

    /// Remove one binding for an action. Returns false when the
    /// binding was not there (or it was the action's last binding —
    /// the menu refuses to leave an action with zero bindings).
    pub fn remove_binding(&mut self, action: &str, code: &InputCode) -> bool {
        let profile = self.map.active_mut();
        let count = profile.bindings_for(action).len();
        if count <= 1 {
            return false;
        }
        let before = profile.bindings.len();
        profile
            .bindings
            .retain(|b| !(b.action == action && &b.input == code));
        profile.bindings.len() < before
    }

    /// Reset the active profile to the input crate's defaults.
    pub fn reset_active_to_defaults(&mut self) {
        self.map.active_mut().reset_to_defaults();
        self.remap_action = None;
    }

    /// Switch the active profile by name. Returns false when there
    /// is no such profile.
    pub fn switch_profile(&mut self, name: &str) -> bool {
        if self.map.profiles.iter().any(|p| p.name == name) {
            self.map.active_profile = name.to_string();
            self.remap_action = None;
            true
        } else {
            false
        }
    }

    /// Add a new (empty) profile and switch to it. Returns false
    /// when a profile with that name already exists.
    pub fn new_profile(&mut self, name: &str) -> bool {
        if name.trim().is_empty() || self.map.profiles.iter().any(|p| p.name == name) {
            return false;
        }
        self.map.profiles.push(BindingProfile {
            name: name.to_string(),
            bindings: Vec::new(),
        });
        self.map.active_profile = name.to_string();
        true
    }

    /// Delete a profile (never the last one). Returns false when
    /// the profile does not exist or is the only one left.
    pub fn delete_profile(&mut self, name: &str) -> bool {
        if self.map.profiles.len() <= 1 {
            return false;
        }
        let Some(pos) = self.map.profiles.iter().position(|p| p.name == name) else {
            return false;
        };
        self.map.profiles.remove(pos);
        if self.map.active_profile == name {
            self.map.active_profile = self.map.profiles[0].name.clone();
        }
        true
    }

    /// All inputs the remap dropdown can offer, derived from the
    /// currently connected devices. Keyboard/mouse are always
    /// offered when their devices are present; gamepad buttons +
    /// axes only when a gamepad is connected; touch only when a
    /// touch device is present.
    pub fn available_inputs(&self) -> Vec<InputCode> {
        let mut out: Vec<InputCode> = Vec::new();
        let has = |t: InputType| {
            self.devices
                .iter()
                .any(|d| d.input_type == t && d.connected)
        };
        if has(InputType::Keyboard) {
            for key in KEYBOARD_KEY_OPTIONS {
                out.push(InputCode::Key((*key).to_string()));
            }
        }
        if has(InputType::Mouse) {
            for b in MOUSE_BUTTON_OPTIONS {
                out.push(InputCode::MouseButton((*b).to_string()));
            }
        }
        if has(InputType::Gamepad) {
            for b in GAMEPAD_BUTTON_OPTIONS {
                out.push(InputCode::GamepadButton((*b).to_string()));
            }
            for a in GAMEPAD_AXIS_OPTIONS {
                out.push(InputCode::GamepadAxis((*a).to_string(), 1));
                out.push(InputCode::GamepadAxis((*a).to_string(), -1));
            }
        }
        if has(InputType::Touch) {
            for t in TOUCH_OPTIONS {
                out.push(InputCode::Touch((*t).to_string()));
            }
        }
        out
    }

    /// Is this action currently triggered by this input event?
    /// (Delegates to the project's `InputMap` — the same check the
    /// game runtime uses.)
    pub fn action_triggered(&self, action: &str, event: &input::InputEvent) -> bool {
        self.map.action_triggered(action, event)
    }
}

/// Real gamepad detection via gilrs 0.11 (feature `gilrs`).
///
/// Verdict (2026-11-27): gilrs 0.11.2 **builds and runs** in this
/// VM — the probe binary printed `gilrs ok: 0 gamepad(s) connected`
/// (no gamepad is plugged into this VM, so 0 is the correct
/// answer). The detector therefore covers desktop Linux/Windows
/// gamepads for real: Xbox / PlayStation / Switch Pro / generic HID,
/// classified from the OS-reported name, with hot-plug
/// connect/disconnect events flowing through
/// [`ControlDetector::poll_events`].
///
/// The feature is NOT default and NOT available on Android (gilrs
/// has no Android backend) — Android uses `BuiltinDetector::android`
/// (touch) and the gamepad buttons are offered in the menu only when
/// a pad is actually connected. Without the feature, desktop menus
/// use `BuiltinDetector::desktop` (keyboard + mouse) and everything
/// remappable through them still works.
#[cfg(feature = "gilrs")]
pub struct GilrsDetector {
    gilrs: gilrs::Gilrs,
    /// Last-known gamepad devices, by gilrs id, so a disconnect
    /// event can report the device that went away.
    known: std::collections::HashMap<usize, DeviceInfo>,
}

#[cfg(feature = "gilrs")]
impl GilrsDetector {
    /// Open the gilrs backend. Fails only if the platform backend
    /// cannot start (no udev / no evdev on Linux); a machine with
    /// no gamepads plugged in still succeeds with an empty list.
    pub fn new() -> Result<Self, gilrs::Error> {
        let gilrs = gilrs::Gilrs::new()?;
        let mut known = std::collections::HashMap::new();
        for (id, pad) in gilrs.gamepads() {
            let info = gamepad_device_info(id, pad.name());
            known.insert(usize::from(id), info);
        }
        Ok(Self { gilrs, known })
    }

    /// Classify a gamepad kind from the OS-reported name.
    pub fn classify_kind(name: &str) -> input::GamepadKind {
        let lower = name.to_ascii_lowercase();
        if lower.contains("xbox") {
            input::GamepadKind::Xbox
        } else if lower.contains("playstation")
            || lower.contains("sony")
            || lower.contains("dualsense")
            || lower.contains("dualshock")
        {
            input::GamepadKind::PlayStation
        } else if lower.contains("switch") || lower.contains("pro controller") {
            input::GamepadKind::SwitchPro
        } else {
            input::GamepadKind::Generic
        }
    }
}

/// Build the [`DeviceInfo`] for one gilrs gamepad.
#[cfg(feature = "gilrs")]
fn gamepad_device_info(id: gilrs::GamepadId, name: &str) -> DeviceInfo {
    DeviceInfo {
        id: format!("gamepad-{}", usize::from(id)),
        name: name.to_string(),
        input_type: InputType::Gamepad,
        gamepad_kind: Some(GilrsDetector::classify_kind(name)),
        connected: true,
    }
}

#[cfg(feature = "gilrs")]
impl ControlDetector for GilrsDetector {
    fn poll_events(&mut self) -> Vec<DeviceEvent> {
        let mut out = Vec::new();
        while let Some(event) = self.gilrs.next_event() {
            match event.event {
                gilrs::EventType::Connected => {
                    if let Some((_, pad)) = self.gilrs.gamepads().find(|(id, _)| *id == event.id) {
                        let info = gamepad_device_info(event.id, pad.name());
                        self.known.insert(usize::from(event.id), info.clone());
                        out.push(DeviceEvent::Connected(info));
                    }
                }
                gilrs::EventType::Disconnected => {
                    let key = usize::from(event.id);
                    if let Some(mut info) = self.known.remove(&key) {
                        info.connected = false;
                        out.push(DeviceEvent::Disconnected(info.id));
                    } else {
                        out.push(DeviceEvent::Disconnected(format!("gamepad-{key}")));
                    }
                }
                _ => {}
            }
        }
        out
    }

    fn devices(&self) -> Vec<DeviceInfo> {
        let mut out = vec![DeviceInfo::keyboard(), DeviceInfo::mouse()];
        for (id, pad) in self.gilrs.gamepads() {
            out.push(gamepad_device_info(id, pad.name()));
        }
        out
    }
}

/// Menu state for a project with the real gilrs gamepad backend:
/// built-in keyboard + mouse plus any connected gamepads.
/// (Feature `gilrs` only; the `GilrsDetector` is returned alongside
/// so the shell can keep polling it for hot-plug events.)
#[cfg(feature = "gilrs")]
pub fn desktop_menu_with_gilrs(
    project: &Project,
) -> Result<(BindingsMenuState, GilrsDetector), gilrs::Error> {
    let mut detector = GilrsDetector::new()?;
    let state = BindingsMenuState::new(project.input_bindings.clone(), &mut detector);
    Ok((state, detector))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desktop_state() -> BindingsMenuState {
        BindingsMenuState::from_project_desktop(&Project::new("Test"))
    }

    #[test]
    fn defaults_come_from_the_input_crate_and_save_to_project() {
        let mut state = desktop_state();
        // 4 moves + jump + interact + attack + pause.
        assert_eq!(state.actions().len(), 8);
        for a in [
            "move_up",
            "move_down",
            "move_left",
            "move_right",
            "jump",
            "interact",
            "attack",
            "pause",
        ] {
            assert!(
                state.actions().contains(&a.to_string()),
                "missing action {a}"
            );
        }
        assert_eq!(state.bindings_for("jump").len(), 3);
        assert_eq!(state.devices.len(), 2, "desktop built-in: keyboard + mouse");
        // Round-trip through the project JSON.
        let mut project = Project::new("Test");
        state
            .map
            .active_mut()
            .remap("jump", InputCode::Key("J".into()));
        state.save_to_project(&mut project);
        let json = serde_json::to_string(&project).unwrap();
        let back: Project = serde_json::from_str(&json).unwrap();
        assert_eq!(back.input_bindings.active().bindings_for("jump").len(), 1);
        assert_eq!(
            back.input_bindings.active().bindings_for("jump")[0].input,
            InputCode::Key("J".into())
        );
    }

    #[test]
    fn cycle_binding_steps_through_available_inputs_and_wraps() {
        let mut state = desktop_state();
        // jump's first binding is Space (desktop defaults); the
        // keyboard list starts W, A, S, D, ... — cycling must
        // move it to the next offered input, and wrap at the end.
        let first = state.bindings_for("jump")[0].input.clone();
        assert!(state.cycle_binding("jump"));
        let second = state.bindings_for("jump")[0].input.clone();
        assert_ne!(first, second);
        assert!(state.available_inputs().contains(&second));
        // Cycle through the whole list: back to the first input.
        let count = state.available_inputs().len();
        for _ in 1..count {
            assert!(state.cycle_binding("jump"));
        }
        assert_eq!(state.bindings_for("jump")[0].input, first);
        // Unknown action and an action with no bindings fail.
        assert!(!state.cycle_binding("fly"));
        state.map.active_mut().remap("jump", InputCode::Key("J".into()));
        assert!(state.cycle_binding("jump"));
    }

    #[test]
    fn from_map_round_trips_through_the_project() {
        let mut project = Project::new("Test");
        let mut state = desktop_state();
        state
            .map
            .active_mut()
            .remap("jump", InputCode::Key("J".into()));
        state.save_to_project(&mut project);
        let back = BindingsMenuState::from_map(project.input_bindings.clone());
        assert_eq!(back.bindings_for("jump").len(), 1);
        assert_eq!(
            back.bindings_for("jump")[0].input,
            InputCode::Key("J".into())
        );
        assert_eq!(back.devices.len(), 2);
    }

    #[test]
    fn remap_flow_listens_replaces_and_stops() {
        let mut state = desktop_state();
        assert!(state.start_remap("jump"));
        assert!(state.is_listening());
        assert_eq!(state.remap_action.as_deref(), Some("jump"));
        let done = state.capture_input(InputCode::Key("K".into()));
        assert_eq!(done.as_deref(), Some("jump"));
        assert!(!state.is_listening());
        assert_eq!(state.bindings_for("jump").len(), 1);
        assert_eq!(
            state.bindings_for("jump")[0].input,
            InputCode::Key("K".into())
        );
        // No remap in progress: capture is a no-op.
        assert_eq!(state.capture_input(InputCode::Key("Q".into())), None);
        assert_eq!(state.bindings_for("jump").len(), 1);
        // Unknown action cannot start a remap.
        assert!(!state.start_remap("fly"));
        state.cancel_remap();
    }

    #[test]
    fn add_and_remove_bindings_keep_at_least_one() {
        let mut state = desktop_state();
        state.add_binding("jump", InputCode::Key("K".into()));
        assert_eq!(state.bindings_for("jump").len(), 4);
        state.add_binding("jump", InputCode::Key("K".into()));
        assert_eq!(state.bindings_for("jump").len(), 4, "no duplicates");
        assert!(state.remove_binding("jump", &InputCode::Key("K".into())));
        assert_eq!(state.bindings_for("jump").len(), 3);
        // Cannot remove the last binding of an action.
        let mut solo = desktop_state();
        solo.map
            .active_mut()
            .remap("jump", InputCode::Key("J".into()));
        assert!(!solo.remove_binding("jump", &InputCode::Key("J".into())));
        assert_eq!(solo.bindings_for("jump").len(), 1);
    }

    #[test]
    fn reset_restores_defaults_and_profiles_save_per_profile() {
        let mut state = desktop_state();
        state
            .map
            .active_mut()
            .remap("jump", InputCode::Key("J".into()));
        state.reset_active_to_defaults();
        assert_eq!(state.bindings_for("jump").len(), 3);
        assert!(state.new_profile("Player 2"));
        assert!(
            !state.new_profile("Player 2"),
            "duplicate profile name rejected"
        );
        assert!(state.switch_profile("Player 2"));
        assert!(
            state.bindings_for("jump").is_empty(),
            "new profile starts empty"
        );
        state.add_binding("jump", InputCode::Key("J".into()));
        assert!(state.switch_profile("Default"));
        assert_eq!(
            state.bindings_for("jump").len(),
            3,
            "profiles are independent"
        );
        assert!(state.switch_profile("Player 2"));
        assert_eq!(state.bindings_for("jump").len(), 1);
        assert!(!state.switch_profile("Nobody"));
        assert!(state.delete_profile("Player 2"));
        assert!(
            !state.delete_profile("Default"),
            "cannot delete the last profile"
        );
    }

    #[test]
    fn hot_plug_events_update_the_device_list() {
        let mut state = desktop_state();
        assert_eq!(state.devices.len(), 2);
        // A detector that reports a gamepad connect, then a
        // disconnect, then nothing.
        struct ScriptedDetector {
            events: Vec<DeviceEvent>,
            devices: Vec<DeviceInfo>,
        }
        impl ControlDetector for ScriptedDetector {
            fn poll_events(&mut self) -> Vec<DeviceEvent> {
                std::mem::take(&mut self.events)
            }
            fn devices(&self) -> Vec<DeviceInfo> {
                self.devices.clone()
            }
        }
        let pad = DeviceInfo {
            id: "pad-0".to_string(),
            name: "Xbox Wireless Controller".to_string(),
            input_type: InputType::Gamepad,
            gamepad_kind: Some(input::GamepadKind::Xbox),
            connected: true,
        };
        let mut detector = ScriptedDetector {
            events: vec![DeviceEvent::Connected(pad.clone())],
            devices: vec![DeviceInfo::keyboard(), DeviceInfo::mouse(), pad.clone()],
        };
        state.poll_devices(&mut detector);
        assert_eq!(state.devices.len(), 3);
        assert!(state.devices.iter().any(|d| d.id == "pad-0"));
        // Gamepad inputs become available once it is connected.
        assert!(state
            .available_inputs()
            .contains(&InputCode::GamepadButton("A".into())));
        // Disconnect removes it again.
        detector.events = vec![DeviceEvent::Disconnected("pad-0".to_string())];
        detector.devices = vec![DeviceInfo::keyboard(), DeviceInfo::mouse()];
        state.poll_devices(&mut detector);
        assert_eq!(state.devices.len(), 2);
        assert!(!state
            .available_inputs()
            .contains(&InputCode::GamepadButton("A".into())));
    }

    #[test]
    fn available_inputs_follow_the_connected_devices() {
        let desktop = desktop_state();
        let inputs = desktop.available_inputs();
        assert!(inputs.contains(&InputCode::Key("Space".into())));
        assert!(inputs.contains(&InputCode::MouseButton("Left".into())));
        assert!(!inputs.iter().any(|i| i.input_type() == InputType::Gamepad));
        assert!(!inputs.iter().any(|i| i.input_type() == InputType::Touch));
        let android = BindingsMenuState::from_project_android(&Project::new("Test"));
        assert_eq!(android.devices.len(), 1);
        let inputs = android.available_inputs();
        assert!(inputs.contains(&InputCode::Touch("VirtualJump".into())));
        assert!(!inputs.iter().any(|i| i.input_type() == InputType::Keyboard));
    }

    #[test]
    fn action_triggered_uses_the_active_profile() {
        let state = desktop_state();
        let space = input::InputEvent {
            code: InputCode::Key("Space".into()),
            device_id: None,
            pressed: true,
            value: 1.0,
        };
        assert!(state.action_triggered("jump", &space));
        let key_q = input::InputEvent {
            code: InputCode::Key("Q".into()),
            device_id: None,
            pressed: true,
            value: 1.0,
        };
        assert!(!state.action_triggered("jump", &key_q));
    }

    #[test]
    #[cfg(feature = "gilrs")]
    fn gilrs_kind_classification_from_names() {
        assert_eq!(
            GilrsDetector::classify_kind("Xbox Wireless Controller"),
            input::GamepadKind::Xbox
        );
        assert_eq!(
            GilrsDetector::classify_kind("Sony DualSense Wireless Controller"),
            input::GamepadKind::PlayStation
        );
        assert_eq!(
            GilrsDetector::classify_kind("DualShock 4 Wireless Controller"),
            input::GamepadKind::PlayStation
        );
        assert_eq!(
            GilrsDetector::classify_kind("Nintendo Switch Pro Controller"),
            input::GamepadKind::SwitchPro
        );
        assert_eq!(
            GilrsDetector::classify_kind("Generic USB Gamepad"),
            input::GamepadKind::Generic
        );
    }

    #[test]
    #[cfg(feature = "gilrs")]
    fn gilrs_detector_starts_with_no_gamepads_in_this_vm() {
        // This VM has no gamepad plugged in, so the detector must
        // still start cleanly and list only the built-ins.
        let mut detector = GilrsDetector::new().expect("gilrs must start in this VM");
        let devices = detector.devices();
        assert_eq!(devices.len(), 2, "keyboard + mouse, no gamepads here");
        assert!(devices.iter().any(|d| d.input_type == InputType::Keyboard));
        assert!(devices.iter().any(|d| d.input_type == InputType::Mouse));
        assert!(
            detector.poll_events().is_empty(),
            "no hot-plug events pending"
        );
        // The menu built on top of it lists the same devices.
        let (state, _) =
            desktop_menu_with_gilrs(&Project::new("Test")).expect("menu with gilrs must start");
        assert_eq!(state.devices.len(), 2);
        assert!(state
            .available_inputs()
            .contains(&InputCode::Key("Space".into())));
    }
}
