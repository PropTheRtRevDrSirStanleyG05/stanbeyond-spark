//! STANBEYOND Spark — input crate v0.1
//!
//! Automatic control detection + unified control bindings.
//!
//! Design (binding): actions, not raw keys. A game action (Move, Jump,
//! Interact, Pause, …) is bound to one or more detected inputs. The
//! player remaps any action to any detected input in ONE binding menu
//! used both by the editor and by every exported game (HTML, EXE,
//! Linux, APK) — same look, same dropdown/checkbox remap flow.
//!
//! Auto-detection covers keyboard, mouse, gamepads (Xbox / PlayStation /
//! Switch Pro / generic HID) and touch on Android, with hot-plug
//! connect/disconnect events. No manual device setup: plug a gamepad
//! in, the engine lists it.
//!
//! This crate is platform-neutral: it defines devices, inputs,
//! bindings, profiles and the dispatch keys. Real OS event plumbing
//! (gilrs gamepads, winit keyboard/mouse, Android touch) lives in the
//! editor/renderer crates, which feed `InputEvent`s in through the
//! `ControlDetector` trait. Bindings are stored in the project JSON
//! (GDevelop-compatible) so they travel with the game.

use serde::{Deserialize, Serialize};

/// What kind of input device this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputType {
    Keyboard,
    Mouse,
    Gamepad,
    Touch,
}

/// Gamepad family, for display names and button glyphs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GamepadKind {
    Xbox,
    PlayStation,
    SwitchPro,
    Generic,
}

/// One detected device. Hot-plug events add/remove these.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub input_type: InputType,
    pub gamepad_kind: Option<GamepadKind>,
    pub connected: bool,
}

impl DeviceInfo {
    pub fn keyboard() -> Self {
        Self {
            id: "keyboard-0".to_string(),
            name: "Keyboard".to_string(),
            input_type: InputType::Keyboard,
            gamepad_kind: None,
            connected: true,
        }
    }

    pub fn mouse() -> Self {
        Self {
            id: "mouse-0".to_string(),
            name: "Mouse".to_string(),
            input_type: InputType::Mouse,
            gamepad_kind: None,
            connected: true,
        }
    }

    pub fn touch() -> Self {
        Self {
            id: "touch-0".to_string(),
            name: "Touch Screen".to_string(),
            input_type: InputType::Touch,
            gamepad_kind: None,
            connected: true,
        }
    }
}

/// A single physical input: a key, mouse button, gamepad button/axis,
/// or touch gesture. Stored as plain strings so bindings survive
/// across devices and platforms.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputCode {
    /// Keyboard key by name, e.g. "W", "Space", "Escape", "ArrowUp".
    Key(String),
    /// Mouse button, e.g. "Left", "Right", "Middle".
    MouseButton(String),
    /// Gamepad button, e.g. "A", "B", "X", "Y", "LeftBumper".
    GamepadButton(String),
    /// Gamepad axis with direction, e.g. ("LeftStickX", 1.0).
    GamepadAxis(String, i8),
    /// Touch gesture / virtual control, e.g. "Tap", "VirtualJump".
    Touch(String),
}

impl InputCode {
    pub fn input_type(&self) -> InputType {
        match self {
            InputCode::Key(_) => InputType::Keyboard,
            InputCode::MouseButton(_) => InputType::Mouse,
            InputCode::GamepadButton(_) | InputCode::GamepadAxis(_, _) => InputType::Gamepad,
            InputCode::Touch(_) => InputType::Touch,
        }
    }

    /// Human-readable label for the binding menu.
    pub fn label(&self) -> String {
        match self {
            InputCode::Key(k) => k.clone(),
            InputCode::MouseButton(b) => format!("Mouse {}", b),
            InputCode::GamepadButton(b) => format!("Pad {}", b),
            InputCode::GamepadAxis(a, d) => {
                format!("Pad {} {}", a, if *d > 0 { "+" } else { "-" })
            }
            InputCode::Touch(t) => format!("Touch {}", t),
        }
    }
}

/// Hot-plug event from a detector.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DeviceEvent {
    Connected(DeviceInfo),
    Disconnected(String),
}

/// One live input event, delivered to the game.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InputEvent {
    pub code: InputCode,
    /// Device that produced this event. `None` means the origin is unknown;
    /// it does not match a binding restricted to a specific device.
    #[serde(default)]
    pub device_id: Option<String>,
    /// true = pressed / axis active, false = released.
    pub pressed: bool,
    /// Axis value -1.0..=1.0 for axis events, 1.0 for buttons.
    pub value: f32,
}

/// One action -> input mapping. An action may have MANY bindings
/// (e.g. Jump = Space AND gamepad A AND touch VirtualJump).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Binding {
    /// Game action, e.g. "move_up", "jump", "interact", "pause".
    pub action: String,
    pub input: InputCode,
    /// Optional device id this binding is tied to ("any" when None).
    #[serde(default)]
    pub device_id: Option<String>,
}

/// A named set of bindings — one profile per player / play style.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BindingProfile {
    pub name: String,
    pub bindings: Vec<Binding>,
}

impl BindingProfile {
    /// Sensible defaults. Every action has at least a keyboard binding;
    /// the common actions also have gamepad + touch bindings.
    pub fn defaults() -> Self {
        let b = |action: &str, input: InputCode| Binding {
            action: action.to_string(),
            input,
            device_id: None,
        };
        Self {
            name: "Default".to_string(),
            bindings: vec![
                b("move_up", InputCode::Key("W".into())),
                b("move_up", InputCode::Key("ArrowUp".into())),
                b("move_up", InputCode::GamepadAxis("LeftStickY".into(), -1)),
                b("move_down", InputCode::Key("S".into())),
                b("move_down", InputCode::Key("ArrowDown".into())),
                b("move_down", InputCode::GamepadAxis("LeftStickY".into(), 1)),
                b("move_left", InputCode::Key("A".into())),
                b("move_left", InputCode::Key("ArrowLeft".into())),
                b("move_left", InputCode::GamepadAxis("LeftStickX".into(), -1)),
                b("move_right", InputCode::Key("D".into())),
                b("move_right", InputCode::Key("ArrowRight".into())),
                b("move_right", InputCode::GamepadAxis("LeftStickX".into(), 1)),
                b("jump", InputCode::Key("Space".into())),
                b("jump", InputCode::GamepadButton("A".into())),
                b("jump", InputCode::Touch("VirtualJump".into())),
                b("interact", InputCode::Key("E".into())),
                b("interact", InputCode::GamepadButton("X".into())),
                b("interact", InputCode::Touch("VirtualInteract".into())),
                b("attack", InputCode::MouseButton("Left".into())),
                b("attack", InputCode::GamepadButton("B".into())),
                b("pause", InputCode::Key("Escape".into())),
                b("pause", InputCode::Key("P".into())),
                b("pause", InputCode::GamepadButton("Start".into())),
            ],
        }
    }

    /// All bindings for one action (may be several).
    pub fn bindings_for(&self, action: &str) -> Vec<&Binding> {
        self.bindings
            .iter()
            .filter(|b| b.action == action)
            .collect()
    }

    /// All distinct actions in this profile.
    pub fn actions(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for b in &self.bindings {
            if !out.contains(&b.action) {
                out.push(b.action.clone());
            }
        }
        out
    }

    /// Remap: replace ALL bindings for `action` with a single new one.
    /// Use `add_binding` to keep the old ones as alternates.
    pub fn remap(&mut self, action: &str, input: InputCode) {
        self.bindings.retain(|b| b.action != action);
        self.bindings.push(Binding {
            action: action.to_string(),
            input,
            device_id: None,
        });
    }

    /// Add one more binding for an action (multiple bindings allowed).
    pub fn add_binding(&mut self, action: &str, input: InputCode) {
        if !self
            .bindings
            .iter()
            .any(|b| b.action == action && b.input == input && b.device_id.is_none())
        {
            self.bindings.push(Binding {
                action: action.to_string(),
                input,
                device_id: None,
            });
        }
    }

    pub fn reset_to_defaults(&mut self) {
        *self = Self::defaults();
    }

    pub fn to_json(&self) -> anyhow::Result<String> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    pub fn from_json(s: &str) -> anyhow::Result<Self> {
        Ok(serde_json::from_str(s)?)
    }
}

impl Default for BindingProfile {
    fn default() -> Self {
        Self::defaults()
    }
}

/// All profiles + the active one. Stored in the project JSON.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InputMap {
    pub profiles: Vec<BindingProfile>,
    pub active_profile: String,
}

impl Default for InputMap {
    fn default() -> Self {
        Self {
            profiles: vec![BindingProfile::defaults()],
            active_profile: "Default".to_string(),
        }
    }
}

impl InputMap {
    pub fn active(&self) -> &BindingProfile {
        self.profiles
            .iter()
            .find(|p| p.name == self.active_profile)
            .or_else(|| self.profiles.first())
            .unwrap_or_else(|| {
                static DEFAULT_PROFILE: std::sync::OnceLock<BindingProfile> =
                    std::sync::OnceLock::new();
                DEFAULT_PROFILE.get_or_init(BindingProfile::defaults)
            })
    }

    pub fn active_mut(&mut self) -> &mut BindingProfile {
        let name = self.active_profile.clone();
        if let Some(i) = self.profiles.iter().position(|p| p.name == name) {
            &mut self.profiles[i]
        } else {
            if self.profiles.is_empty() {
                self.profiles.push(BindingProfile::defaults());
            }
            &mut self.profiles[0]
        }
    }

    /// Is this action currently triggered by this input event?
    pub fn action_triggered(&self, action: &str, event: &InputEvent) -> bool {
        !self.profiles.is_empty()
            && event.pressed
            && self.active().bindings_for(action).iter().any(|b| {
                b.input == event.code
                    && b.device_id.as_ref().map_or(true, |device_id| {
                        event.device_id.as_ref() == Some(device_id)
                    })
            })
    }
}

/// Multiple-dispatch key for input handling: input type × action.
/// e.g. ("Gamepad", "jump") and ("Touch", "jump") can resolve to
/// different handlers in the same registry as physics/lighting.
pub fn input_action_dispatch_key(input_type: InputType, action: &str) -> (String, String) {
    (format!("{:?}", input_type), action.to_string())
}

/// A control detector: polls OS devices and produces hot-plug events
/// + the current device list. Platform backends (gilrs for gamepads,
///   winit for keyboard/mouse, Android touch) implement this trait in
///   the editor/renderer crates.
pub trait ControlDetector {
    /// Drain pending hot-plug events (connect/disconnect).
    fn poll_events(&mut self) -> Vec<DeviceEvent>;
    /// Currently connected devices.
    fn devices(&self) -> Vec<DeviceInfo>;
}

/// Built-in detector: keyboard + mouse on desktop, touch on Android.
/// Gamepads are added by the platform backend (gilrs probe).
pub struct BuiltinDetector {
    devices: Vec<DeviceInfo>,
}

impl BuiltinDetector {
    pub fn desktop() -> Self {
        Self {
            devices: vec![DeviceInfo::keyboard(), DeviceInfo::mouse()],
        }
    }

    pub fn android() -> Self {
        Self {
            devices: vec![DeviceInfo::touch()],
        }
    }

    pub fn html() -> Self {
        Self {
            devices: vec![DeviceInfo::keyboard(), DeviceInfo::mouse()],
        }
    }
}

impl ControlDetector for BuiltinDetector {
    fn poll_events(&mut self) -> Vec<DeviceEvent> {
        Vec::new()
    }

    fn devices(&self) -> Vec<DeviceInfo> {
        self.devices.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_cover_the_core_actions() {
        let p = BindingProfile::defaults();
        for action in [
            "move_up",
            "move_down",
            "move_left",
            "move_right",
            "jump",
            "interact",
            "pause",
        ] {
            assert!(!p.bindings_for(action).is_empty(), "missing {}", action);
        }
        // Jump has keyboard + gamepad + touch bindings.
        assert_eq!(p.bindings_for("jump").len(), 3);
    }

    #[test]
    fn remap_replaces_and_reset_restores() {
        let mut p = BindingProfile::defaults();
        p.remap("jump", InputCode::Key("J".into()));
        assert_eq!(p.bindings_for("jump").len(), 1);
        assert_eq!(p.bindings_for("jump")[0].input, InputCode::Key("J".into()));
        p.reset_to_defaults();
        assert_eq!(p.bindings_for("jump").len(), 3);
    }

    #[test]
    fn multiple_bindings_per_action_and_no_duplicates() {
        let mut p = BindingProfile::defaults();
        p.add_binding("jump", InputCode::Key("K".into()));
        assert_eq!(p.bindings_for("jump").len(), 4);
        p.add_binding("jump", InputCode::Key("K".into()));
        assert_eq!(p.bindings_for("jump").len(), 4);
    }

    #[test]
    fn profile_json_round_trips() {
        let p = BindingProfile::defaults();
        let json = p.to_json().unwrap();
        let back = BindingProfile::from_json(&json).unwrap();
        assert_eq!(back.name, "Default");
        assert_eq!(back.bindings.len(), p.bindings.len());
    }

    #[test]
    fn action_triggered_matches_bound_inputs_only() {
        let map = InputMap::default();
        let space = InputEvent {
            code: InputCode::Key("Space".into()),
            device_id: None,
            pressed: true,
            value: 1.0,
        };
        assert!(map.action_triggered("jump", &space));
        let key_q = InputEvent {
            code: InputCode::Key("Q".into()),
            device_id: None,
            pressed: true,
            value: 1.0,
        };
        assert!(!map.action_triggered("jump", &key_q));
        let released = InputEvent {
            code: InputCode::Key("Space".into()),
            device_id: None,
            pressed: false,
            value: 0.0,
        };
        assert!(!map.action_triggered("jump", &released));
    }

    #[test]
    fn action_triggered_respects_binding_device_identity() {
        let mut map = InputMap::default();
        map.active_mut().bindings = vec![Binding {
            action: "jump".into(),
            input: InputCode::GamepadButton("A".into()),
            device_id: Some("pad-1".into()),
        }];
        let event = |device_id: Option<&str>| InputEvent {
            code: InputCode::GamepadButton("A".into()),
            device_id: device_id.map(str::to_string),
            pressed: true,
            value: 1.0,
        };
        assert!(!map.action_triggered("jump", &event(Some("pad-2"))));
        assert!(map.action_triggered("jump", &event(Some("pad-1"))));
        assert!(!map.action_triggered("jump", &event(None)));
    }

    #[test]
    fn add_binding_preserves_unrestricted_binding_alongside_scoped_binding() {
        let mut map = InputMap::default();
        {
            let profile = map.active_mut();
            profile.bindings = vec![Binding {
                action: "jump".into(),
                input: InputCode::GamepadButton("A".into()),
                device_id: Some("pad-1".into()),
            }];

            profile.add_binding("jump", InputCode::GamepadButton("A".into()));
            assert_eq!(profile.bindings_for("jump").len(), 2);
            assert!(profile
                .bindings_for("jump")
                .iter()
                .any(|binding| binding.device_id.is_none()));
        }

        let event = InputEvent {
            code: InputCode::GamepadButton("A".into()),
            device_id: Some("pad-2".into()),
            pressed: true,
            value: 1.0,
        };
        assert!(map.action_triggered("jump", &event));

        let profile = map.active_mut();
        profile.add_binding("jump", InputCode::GamepadButton("A".into()));
        assert_eq!(profile.bindings_for("jump").len(), 2);
    }

    #[test]
    fn unrestricted_binding_accepts_any_or_unknown_device() {
        let mut map = InputMap::default();
        map.active_mut().bindings = vec![Binding {
            action: "jump".into(),
            input: InputCode::GamepadButton("A".into()),
            device_id: None,
        }];
        for device_id in [None, Some("pad-1"), Some("pad-2")] {
            let event = InputEvent {
                code: InputCode::GamepadButton("A".into()),
                device_id: device_id.map(str::to_string),
                pressed: true,
                value: 1.0,
            };
            assert!(map.action_triggered("jump", &event));
        }
    }

    #[test]
    fn empty_profiles_from_json_and_direct_construction_are_safe() {
        let json = r#"{"profiles":[],"active_profile":"Default"}"#;
        let mut decoded: InputMap = serde_json::from_str(json).unwrap();
        let mut direct = InputMap {
            profiles: Vec::new(),
            active_profile: "Default".to_string(),
        };
        let event = InputEvent {
            code: InputCode::Key("Space".into()),
            device_id: None,
            pressed: true,
            value: 1.0,
        };

        assert_eq!(decoded.active().name, "Default");
        assert!(!decoded.action_triggered("jump", &event));
        decoded
            .active_mut()
            .remap("jump", InputCode::Key("J".into()));
        assert_eq!(decoded.profiles.len(), 1);
        assert_eq!(decoded.active().bindings_for("jump").len(), 1);

        assert_eq!(direct.active().name, "Default");
        assert!(!direct.action_triggered("jump", &event));
        direct.active_mut().reset_to_defaults();
        assert_eq!(direct.profiles.len(), 1);
        assert!(direct.action_triggered("jump", &event));
    }

    #[test]
    fn input_action_dispatch_key_is_stable() {
        let (a, b) = input_action_dispatch_key(InputType::Gamepad, "jump");
        assert_eq!((a.as_str(), b.as_str()), ("Gamepad", "jump"));
        let (a, b) = input_action_dispatch_key(InputType::Touch, "jump");
        assert_eq!((a.as_str(), b.as_str()), ("Touch", "jump"));
    }

    #[test]
    fn builtin_detectors_list_their_devices() {
        assert_eq!(BuiltinDetector::desktop().devices().len(), 2);
        assert_eq!(BuiltinDetector::android().devices().len(), 1);
        assert_eq!(BuiltinDetector::html().devices().len(), 2);
        assert!(BuiltinDetector::desktop()
            .devices()
            .iter()
            .any(|d| d.input_type == InputType::Keyboard));
    }
}
