//! STANBEYOND Spark — touch-controls (Round 5, item 42)
//!
//! Auto touch controls for mobile exports: an on-screen layout
//! generated from the [`input`] crate's [`BindingProfile`] model
//! (read-only use — this crate never mutates a profile), plus a
//! headless touch-state machine the Android (wgpu) UI and exported
//! games feed raw touch slots into.
//!
//! Rules (binding, Stanley 2026-11-27):
//! - Movement actions (`move_up` / `move_down` / `move_left` /
//!   `move_right`, and any action named `move` / starting `move_`)
//!   collapse into ONE virtual joystick. Every other action gets
//!   its own on-screen button.
//! - Every touch target is at least [`MIN_TOUCH_TARGET_DP`] dp on
//!   each side (the same 44dp minimum the editor's Android UI uses).
//! - No rendering here: positions/sizes are data. The Android UI
//!   worker draws them; exported games consume [`TouchLayout`]
//!   through the same model.

use input::BindingProfile;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Minimum touch-target size, in dp. Enforced on every button and
/// on the joystick knob (the joystick radius is larger still).
pub const MIN_TOUCH_TARGET_DP: f32 = 44.0;

/// Default on-screen joystick radius (dp) and knob radius (dp).
pub const DEFAULT_JOYSTICK_RADIUS_DP: f32 = 64.0;
pub const DEFAULT_KNOB_RADIUS_DP: f32 = 28.0;

/// Dead zone: joystick deflection below this magnitude reads as 0.
pub const JOYSTICK_DEAD_ZONE: f32 = 0.15;

/// Default button size (dp) before the 44dp floor is applied.
pub const DEFAULT_BUTTON_SIZE_DP: f32 = 64.0;

/// An action is a movement action iff it is `move` or starts with
/// `move_` (covers `move_up/down/left/right` and any custom
/// `move_*` action a game defines).
pub fn is_movement_action(action: &str) -> bool {
    action == "move" || action.starts_with("move_")
}

/// One virtual joystick, as layout data (dp, origin top-left).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VirtualJoystick {
    pub id: String,
    /// Centre of the joystick base.
    pub center_x_dp: f32,
    pub center_y_dp: f32,
    /// Radius of the base circle. Always >= [`MIN_TOUCH_TARGET_DP`].
    pub radius_dp: f32,
    /// Radius of the draggable knob. Always >= [`MIN_TOUCH_TARGET_DP`] / 2.
    pub knob_radius_dp: f32,
    /// Movement actions this joystick drives (e.g. the four move_*).
    pub actions: Vec<String>,
}

/// One on-screen button, as layout data (dp, origin top-left).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TouchButton {
    pub id: String,
    pub action: String,
    pub label: String,
    pub x_dp: f32,
    pub y_dp: f32,
    /// Always >= [`MIN_TOUCH_TARGET_DP`].
    pub width_dp: f32,
    /// Always >= [`MIN_TOUCH_TARGET_DP`].
    pub height_dp: f32,
}

/// A complete generated on-screen layout for one screen size.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TouchLayout {
    pub profile_name: String,
    pub screen_width_dp: f32,
    pub screen_height_dp: f32,
    pub joystick: Option<VirtualJoystick>,
    pub buttons: Vec<TouchButton>,
}

impl TouchLayout {
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
    pub fn from_json(s: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(s)
    }

    /// Every control in this layout meets the 44dp minimum.
    pub fn respects_minimum_size(&self) -> bool {
        if let Some(j) = &self.joystick {
            if j.radius_dp < MIN_TOUCH_TARGET_DP || j.knob_radius_dp * 2.0 < MIN_TOUCH_TARGET_DP {
                return false;
            }
        }
        self.buttons
            .iter()
            .all(|b| b.width_dp >= MIN_TOUCH_TARGET_DP && b.height_dp >= MIN_TOUCH_TARGET_DP)
    }

    pub fn button_for_action(&self, action: &str) -> Option<&TouchButton> {
        self.buttons.iter().find(|b| b.action == action)
    }
}

/// Generate an on-screen layout from a bindings profile.
///
/// - Joystick (when any movement action exists): bottom-left,
///   centre inset from the corner by radius + 16dp margin.
/// - Buttons: bottom-right, in a column/row cluster above the
///   bottom edge, spaced 12dp apart, largest/first action nearest
///   the corner. Actions are taken in profile order, deduplicated.
/// - `pause` (and any action the game marks menu-only) still gets
///   a button — the UI worker may move it to a top corner; the
///   layout only guarantees it exists and meets the size floor.
/// - Screen sizes are clamped to sane minimums so a tiny screen
///   still yields a usable (overlapping-free as far as possible)
///   layout; positions are never negative.
pub fn generate_layout(
    profile: &BindingProfile,
    screen_width_dp: f32,
    screen_height_dp: f32,
) -> TouchLayout {
    let w = screen_width_dp.max(200.0);
    let h = screen_height_dp.max(200.0);
    let actions = profile.actions();
    let movement: Vec<String> = actions
        .iter()
        .filter(|a| is_movement_action(a))
        .cloned()
        .collect();
    let others: Vec<String> = actions
        .iter()
        .filter(|a| !is_movement_action(a))
        .cloned()
        .collect();

    let joystick = if movement.is_empty() {
        None
    } else {
        let radius = DEFAULT_JOYSTICK_RADIUS_DP.max(MIN_TOUCH_TARGET_DP);
        Some(VirtualJoystick {
            id: "joystick-move".to_string(),
            center_x_dp: radius + 16.0,
            center_y_dp: h - radius - 16.0,
            radius_dp: radius,
            knob_radius_dp: DEFAULT_KNOB_RADIUS_DP.max(MIN_TOUCH_TARGET_DP / 2.0),
            actions: movement,
        })
    };

    // Buttons: bottom-right cluster. First action at the bottom-right
    // corner, subsequent ones stacked up (and, past 3, a second column
    // to the left) so thumbs can reach them.
    let size = DEFAULT_BUTTON_SIZE_DP.max(MIN_TOUCH_TARGET_DP);
    let gap = 12.0f32;
    let margin = 16.0f32;
    let mut buttons = Vec::new();
    for (i, action) in others.iter().enumerate() {
        let col = (i / 3) as f32;
        let row = (i % 3) as f32;
        let x = (w - margin - size - col * (size + gap)).max(0.0);
        let y = (h - margin - size - row * (size + gap)).max(0.0);
        buttons.push(TouchButton {
            id: format!("btn-{action}"),
            action: action.clone(),
            label: action_label(action),
            x_dp: x,
            y_dp: y,
            width_dp: size,
            height_dp: size,
        });
    }

    TouchLayout {
        profile_name: profile.name.clone(),
        screen_width_dp: w,
        screen_height_dp: h,
        joystick,
        buttons,
    }
}

fn action_label(action: &str) -> String {
    // "jump" -> "Jump", "dash_attack" -> "Dash Attack".
    action
        .split('_')
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_ascii_uppercase().to_string() + c.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

// ---------------------------------------------------------------------------
// Headless touch-state machine
// ---------------------------------------------------------------------------

/// One discrete action event produced by the state machine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TouchActionEvent {
    pub action: String,
    /// true = pressed, false = released.
    pub pressed: bool,
}

/// Which control a multi-touch slot is currently holding.
#[derive(Debug, Clone, PartialEq)]
enum SlotTarget {
    Joystick,
    Button(String), // action
}

#[derive(Debug, Clone)]
struct SlotState {
    target: SlotTarget,
    /// Last touch point (dp) for this slot.
    x_dp: f32,
    y_dp: f32,
}

/// Headless touch state: feed raw touch slots in, read action
/// values / events out. No rendering, no platform code — the
/// Android UI worker (and exported games) call `touch_down` /
/// `touch_move` / `touch_up` with the slot id the OS assigned, and
/// read [`TouchState::action_values`] + [`TouchState::drain_events`]
/// each frame.
///
/// Multi-touch: each slot is tracked independently, so a joystick
/// thumb and a button thumb can be down at the same time.
#[derive(Debug, Default)]
pub struct TouchState {
    layout: Option<TouchLayout>,
    slots: HashMap<u32, SlotState>,
    /// Current joystick deflection, -1.0..=1.0 per axis (x right,
    /// y down), after dead zone + clamping. (0, 0) when untouched.
    joystick_deflection: (f32, f32),
    pressed_buttons: HashMap<String, bool>,
    pending_events: Vec<TouchActionEvent>,
}

impl TouchState {
    pub fn new(layout: TouchLayout) -> Self {
        Self {
            layout: Some(layout),
            ..Default::default()
        }
    }

    pub fn layout(&self) -> Option<&TouchLayout> {
        self.layout.as_ref()
    }

    pub fn set_layout(&mut self, layout: TouchLayout) {
        let mut releases = self
            .pressed_buttons
            .iter()
            .filter_map(|(action, pressed)| (*pressed).then(|| action.clone()))
            .collect::<Vec<_>>();
        releases.sort();
        self.pending_events
            .extend(releases.into_iter().map(|action| TouchActionEvent {
                action,
                pressed: false,
            }));
        self.layout = Some(layout);
        self.slots.clear();
        self.joystick_deflection = (0.0, 0.0);
        self.pressed_buttons.clear();
    }

    /// Current joystick deflection (x right, y down), -1..=1.0.
    pub fn joystick_deflection(&self) -> (f32, f32) {
        self.joystick_deflection
    }

    /// Is this button action currently held down?
    pub fn is_pressed(&self, action: &str) -> bool {
        self.pressed_buttons.get(action).copied().unwrap_or(false)
    }

    /// Continuous action values for this frame: movement actions
    /// from the joystick deflection (magnitude 0.0..=1.0, only the
    /// direction actually deflected is non-zero), button actions
    /// as 1.0 while held (absent once released).
    pub fn action_values(&self) -> HashMap<String, f32> {
        let mut out: HashMap<String, f32> = HashMap::new();
        let (dx, dy) = self.joystick_deflection;
        if let Some(joystick) = self
            .layout
            .as_ref()
            .and_then(|layout| layout.joystick.as_ref())
        {
            let magnitude = (dx * dx + dy * dy).sqrt();
            for action in &joystick.actions {
                let value = match action.as_str() {
                    "move_right" => dx.max(0.0),
                    "move_left" => (-dx).max(0.0),
                    "move_down" => dy.max(0.0),
                    "move_up" => (-dy).max(0.0),
                    // Custom movement actions share the joystick's
                    // analog magnitude instead of disappearing.
                    _ => magnitude,
                };
                if value > 0.0 {
                    out.insert(action.clone(), value);
                }
            }
        }
        for (action, pressed) in &self.pressed_buttons {
            // Only held buttons appear (as 1.0); a released button
            // contributes no value at all, so action_values() is
            // empty once every control is released.
            if *pressed {
                out.insert(action.clone(), 1.0);
            }
        }
        out
    }

    /// Drain queued press/release events (call once per frame).
    pub fn drain_events(&mut self) -> Vec<TouchActionEvent> {
        std::mem::take(&mut self.pending_events)
    }

    /// A finger went down in slot `slot` at (x, y) dp.
    pub fn touch_down(&mut self, slot: u32, x_dp: f32, y_dp: f32) {
        // Some input backends may reuse a slot without delivering an
        // intervening up. Release its previous target even if the new
        // touch has invalid coordinates.
        self.touch_up(slot);
        if !x_dp.is_finite() || !y_dp.is_finite() {
            return;
        }
        let Some(layout) = self.layout.clone() else {
            return;
        };
        // Joystick first: inside the base circle?
        if let Some(j) = &layout.joystick {
            let dx = x_dp - j.center_x_dp;
            let dy = y_dp - j.center_y_dp;
            if dx * dx + dy * dy <= j.radius_dp * j.radius_dp {
                self.slots.insert(
                    slot,
                    SlotState {
                        target: SlotTarget::Joystick,
                        x_dp,
                        y_dp,
                    },
                );
                self.update_joystick(x_dp, y_dp);
                return;
            }
        }
        // Then buttons: inside a button rect?
        for b in &layout.buttons {
            if x_dp >= b.x_dp
                && x_dp <= b.x_dp + b.width_dp
                && y_dp >= b.y_dp
                && y_dp <= b.y_dp + b.height_dp
            {
                self.slots.insert(
                    slot,
                    SlotState {
                        target: SlotTarget::Button(b.action.clone()),
                        x_dp,
                        y_dp,
                    },
                );
                let was_pressed = self
                    .pressed_buttons
                    .insert(b.action.clone(), true)
                    .unwrap_or(false);
                if !was_pressed {
                    self.pending_events.push(TouchActionEvent {
                        action: b.action.clone(),
                        pressed: true,
                    });
                }
                return;
            }
        }
        // Touch outside any control: tracked as an unbound slot so a
        // later move/up does not get misattributed; it produces nothing.
        self.slots.insert(
            slot,
            SlotState {
                target: SlotTarget::Button(String::new()),
                x_dp,
                y_dp,
            },
        );
    }

    /// A finger in slot `slot` moved to (x, y) dp.
    pub fn touch_move(&mut self, slot: u32, x_dp: f32, y_dp: f32) {
        if !x_dp.is_finite() || !y_dp.is_finite() {
            return;
        }
        let Some(s) = self.slots.get_mut(&slot) else {
            return;
        };
        s.x_dp = x_dp;
        s.y_dp = y_dp;
        if s.target == SlotTarget::Joystick {
            self.update_joystick(x_dp, y_dp);
        }
    }

    /// A finger in slot `slot` lifted.
    pub fn touch_up(&mut self, slot: u32) {
        let Some(s) = self.slots.remove(&slot) else {
            return;
        };
        match s.target {
            SlotTarget::Joystick => {
                // Only reset if no other slot still holds the joystick.
                if !self
                    .slots
                    .values()
                    .any(|o| o.target == SlotTarget::Joystick)
                {
                    self.joystick_deflection = (0.0, 0.0);
                } else if let Some(remaining) = self
                    .slots
                    .values()
                    .find(|o| o.target == SlotTarget::Joystick)
                {
                    self.update_joystick(remaining.x_dp, remaining.y_dp);
                }
            }
            SlotTarget::Button(action) => {
                if action.is_empty() {
                    return;
                }
                // Only release if no other slot still holds this button.
                let still_held = self.slots.values().any(|o| match &o.target {
                    SlotTarget::Button(a) => a == &action,
                    _ => false,
                });
                if !still_held {
                    self.pressed_buttons.insert(action.clone(), false);
                    self.pending_events.push(TouchActionEvent {
                        action,
                        pressed: false,
                    });
                }
            }
        }
    }

    fn update_joystick(&mut self, x_dp: f32, y_dp: f32) {
        let Some(layout) = &self.layout else {
            return;
        };
        let Some(j) = &layout.joystick else {
            return;
        };
        if !x_dp.is_finite()
            || !y_dp.is_finite()
            || !j.center_x_dp.is_finite()
            || !j.center_y_dp.is_finite()
            || !j.radius_dp.is_finite()
            || j.radius_dp <= 0.0
        {
            return;
        }
        let radius = f64::from(j.radius_dp);
        let mut dx = (f64::from(x_dp) - f64::from(j.center_x_dp)) / radius;
        let mut dy = (f64::from(y_dp) - f64::from(j.center_y_dp)) / radius;
        // Clamp to the unit circle.
        let len = dx.hypot(dy);
        if len > 1.0 {
            dx /= len;
            dy /= len;
        }
        // Dead zone.
        let mag = dx.hypot(dy);
        if mag < f64::from(JOYSTICK_DEAD_ZONE) {
            self.joystick_deflection = (0.0, 0.0);
        } else {
            self.joystick_deflection = (dx as f32, dy as f32);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use input::InputCode;

    fn profile_move_jump_attack() -> BindingProfile {
        let mut p = BindingProfile {
            name: "Test".to_string(),
            bindings: vec![],
        };
        for a in ["move_up", "move_down", "move_left", "move_right"] {
            p.add_binding(a, InputCode::Key("W".into()));
        }
        p.add_binding("jump", InputCode::Key("Space".into()));
        p.add_binding("attack", InputCode::MouseButton("Left".into()));
        p
    }

    #[test]
    fn move_jump_attack_generates_joystick_plus_two_buttons() {
        let layout = generate_layout(&profile_move_jump_attack(), 800.0, 400.0);
        let joy = layout.joystick.as_ref().expect("movement -> joystick");
        assert_eq!(joy.actions.len(), 4);
        assert_eq!(layout.buttons.len(), 2);
        assert!(layout.button_for_action("jump").is_some());
        assert!(layout.button_for_action("attack").is_some());
        assert!(
            layout.button_for_action("move_up").is_none(),
            "movement must not also get buttons"
        );
    }

    #[test]
    fn defaults_profile_generates_joystick_and_buttons() {
        let layout = generate_layout(&BindingProfile::defaults(), 800.0, 400.0);
        assert!(layout.joystick.is_some());
        // jump, interact, attack, pause -> 4 buttons.
        assert_eq!(layout.buttons.len(), 4);
        assert!(layout.respects_minimum_size());
    }

    #[test]
    fn no_movement_means_no_joystick() {
        let mut p = BindingProfile {
            name: "Menu".to_string(),
            bindings: vec![],
        };
        p.add_binding("jump", InputCode::Key("Space".into()));
        let layout = generate_layout(&p, 800.0, 400.0);
        assert!(layout.joystick.is_none());
        assert_eq!(layout.buttons.len(), 1);
    }

    #[test]
    fn layout_respects_44dp_minimum() {
        // Even on a tiny screen every target meets the floor.
        let layout = generate_layout(&profile_move_jump_attack(), 200.0, 200.0);
        assert!(layout.respects_minimum_size());
        for b in &layout.buttons {
            assert!(b.width_dp >= MIN_TOUCH_TARGET_DP && b.height_dp >= MIN_TOUCH_TARGET_DP);
        }
        let joy = layout.joystick.unwrap();
        assert!(joy.radius_dp >= MIN_TOUCH_TARGET_DP);
        assert!(joy.knob_radius_dp * 2.0 >= MIN_TOUCH_TARGET_DP);
    }

    #[test]
    fn layout_positions_are_on_screen() {
        let layout = generate_layout(&profile_move_jump_attack(), 800.0, 400.0);
        let joy = layout.joystick.unwrap();
        assert!(joy.center_x_dp > 0.0 && joy.center_x_dp < 800.0);
        assert!(joy.center_y_dp > 0.0 && joy.center_y_dp < 400.0);
        for b in &layout.buttons {
            assert!(b.x_dp >= 0.0 && b.y_dp >= 0.0);
            assert!(b.x_dp + b.width_dp <= 800.0);
            assert!(b.y_dp + b.height_dp <= 400.0);
        }
    }

    #[test]
    fn layout_json_round_trips() {
        let layout = generate_layout(&profile_move_jump_attack(), 800.0, 400.0);
        let back = TouchLayout::from_json(&layout.to_json().unwrap()).unwrap();
        assert_eq!(back, layout);
    }

    #[test]
    fn joystick_deflection_maps_to_right_action_magnitude() {
        let layout = generate_layout(&profile_move_jump_attack(), 800.0, 400.0);
        let joy = layout.joystick.clone().unwrap();
        let mut state = TouchState::new(layout);
        // Push the stick halfway right: centre + radius/2 on x.
        state.touch_down(0, joy.center_x_dp + joy.radius_dp / 2.0, joy.center_y_dp);
        let (dx, dy) = state.joystick_deflection();
        assert!((dx - 0.5).abs() < 0.01, "dx={dx}");
        assert!(dy.abs() < 0.01);
        let values = state.action_values();
        assert!((values["move_right"] - 0.5).abs() < 0.01);
        assert!(!values.contains_key("move_left"));
        // Push up: negative y deflection -> move_up.
        state.touch_move(0, joy.center_x_dp, joy.center_y_dp - joy.radius_dp);
        let values = state.action_values();
        assert!((values["move_up"] - 1.0).abs() < 0.01);
        assert!(!values.contains_key("move_down"));
        // Release resets to zero.
        state.touch_up(0);
        assert_eq!(state.joystick_deflection(), (0.0, 0.0));
        assert!(state.action_values().is_empty());
    }

    #[test]
    fn custom_movement_actions_receive_joystick_values() {
        let mut profile = profile_move_jump_attack();
        profile.add_binding("move_dash", InputCode::Key("Shift".into()));
        let layout = generate_layout(&profile, 800.0, 400.0);
        let joystick = layout.joystick.clone().unwrap();
        assert!(joystick.actions.iter().any(|action| action == "move_dash"));
        let mut state = TouchState::new(layout);
        state.touch_down(
            0,
            joystick.center_x_dp + joystick.radius_dp / 2.0,
            joystick.center_y_dp,
        );
        assert!((state.action_values()["move_dash"] - 0.5).abs() < 0.01);
    }

    #[test]
    fn releasing_one_joystick_finger_recomputes_remaining_finger() {
        let layout = generate_layout(&profile_move_jump_attack(), 800.0, 400.0);
        let joy = layout.joystick.clone().unwrap();
        let mut state = TouchState::new(layout);
        state.touch_down(1, joy.center_x_dp + joy.radius_dp * 0.5, joy.center_y_dp);
        state.touch_down(2, joy.center_x_dp, joy.center_y_dp - joy.radius_dp * 0.75);
        state.touch_up(2);
        let (dx, dy) = state.joystick_deflection();
        assert!((dx - 0.5).abs() < 0.01);
        assert!(dy.abs() < 0.01);
    }

    #[test]
    fn joystick_deflection_clamps_and_dead_zones() {
        let layout = generate_layout(&profile_move_jump_attack(), 800.0, 400.0);
        let joy = layout.joystick.clone().unwrap();
        let mut state = TouchState::new(layout);
        // Far outside the circle clamps to magnitude 1.
        state.touch_down(0, joy.center_x_dp + joy.radius_dp * 3.0, joy.center_y_dp);
        // Touch-down outside the base circle does not grab the stick,
        // so this must NOT deflect: proves hit-testing, not clamping.
        assert_eq!(state.joystick_deflection(), (0.0, 0.0));
        // Inside, then dragged far out: clamps.
        state.touch_down(0, joy.center_x_dp, joy.center_y_dp);
        state.touch_move(0, joy.center_x_dp + joy.radius_dp * 3.0, joy.center_y_dp);
        let (dx, _) = state.joystick_deflection();
        assert!((dx - 1.0).abs() < 0.01, "clamped dx={dx}");
        // Tiny nudge inside the dead zone reads as zero.
        state.touch_move(0, joy.center_x_dp + 2.0, joy.center_y_dp);
        assert_eq!(state.joystick_deflection(), (0.0, 0.0));
    }

    #[test]
    fn button_events_fire_press_and_release() {
        let layout = generate_layout(&profile_move_jump_attack(), 800.0, 400.0);
        let btn = layout.button_for_action("jump").unwrap().clone();
        let mut state = TouchState::new(layout);
        let cx = btn.x_dp + btn.width_dp / 2.0;
        let cy = btn.y_dp + btn.height_dp / 2.0;
        state.touch_down(1, cx, cy);
        assert!(state.is_pressed("jump"));
        assert_eq!(state.action_values().get("jump").copied(), Some(1.0));
        let events = state.drain_events();
        assert_eq!(
            events,
            vec![TouchActionEvent {
                action: "jump".to_string(),
                pressed: true
            }]
        );
        state.touch_up(1);
        assert!(!state.is_pressed("jump"));
        let events = state.drain_events();
        assert_eq!(
            events,
            vec![TouchActionEvent {
                action: "jump".to_string(),
                pressed: false
            }]
        );
        // Draining twice yields nothing new.
        assert!(state.drain_events().is_empty());
    }

    #[test]
    fn reusing_slot_releases_previous_button_before_retargeting() {
        let layout = generate_layout(&profile_move_jump_attack(), 800.0, 400.0);
        let button = layout.button_for_action("jump").unwrap().clone();
        let x = button.x_dp + button.width_dp / 2.0;
        let y = button.y_dp + button.height_dp / 2.0;
        let mut state = TouchState::new(layout);

        state.touch_down(7, x, y);
        assert!(state.is_pressed("jump"));
        state.drain_events();

        // Same slot is reported down outside the controls without an up.
        state.touch_down(7, 400.0, 100.0);
        assert!(!state.is_pressed("jump"));
        assert_eq!(
            state.drain_events(),
            vec![TouchActionEvent {
                action: "jump".to_string(),
                pressed: false,
            }]
        );
    }

    #[test]
    fn multiple_fingers_emit_button_events_only_on_pressed_edges() {
        let layout = generate_layout(&profile_move_jump_attack(), 800.0, 400.0);
        let button = layout.button_for_action("jump").unwrap().clone();
        let x = button.x_dp + button.width_dp / 2.0;
        let y = button.y_dp + button.height_dp / 2.0;
        let mut state = TouchState::new(layout);

        state.touch_down(1, x, y);
        assert_eq!(state.drain_events().len(), 1);
        state.touch_down(2, x, y);
        assert!(state.drain_events().is_empty());
        state.touch_up(1);
        assert!(state.is_pressed("jump"));
        assert!(state.drain_events().is_empty());
        state.touch_up(2);
        assert_eq!(
            state.drain_events(),
            vec![TouchActionEvent {
                action: "jump".to_string(),
                pressed: false,
            }]
        );
    }

    #[test]
    fn multi_touch_joystick_and_button_are_independent() {
        let layout = generate_layout(&profile_move_jump_attack(), 800.0, 400.0);
        let joy = layout.joystick.clone().unwrap();
        let btn = layout.button_for_action("attack").unwrap().clone();
        let mut state = TouchState::new(layout);
        state.touch_down(0, joy.center_x_dp, joy.center_y_dp - joy.radius_dp / 2.0);
        state.touch_down(
            1,
            btn.x_dp + btn.width_dp / 2.0,
            btn.y_dp + btn.height_dp / 2.0,
        );
        assert!(state.is_pressed("attack"));
        assert!((state.action_values()["move_up"] - 0.5).abs() < 0.01);
        // Releasing the button leaves the joystick alone.
        state.touch_up(1);
        assert!(!state.is_pressed("attack"));
        assert!((state.action_values()["move_up"] - 0.5).abs() < 0.01);
        state.touch_up(0);
        assert!(state.action_values().is_empty());
    }

    #[test]
    fn touch_outside_any_control_produces_nothing() {
        let layout = generate_layout(&profile_move_jump_attack(), 800.0, 400.0);
        let mut state = TouchState::new(layout);
        state.touch_down(0, 400.0, 100.0); // middle of the screen
        assert!(state.drain_events().is_empty());
        assert!(state.action_values().is_empty());
        state.touch_up(0);
        assert!(state.drain_events().is_empty());
    }
}

#[cfg(test)]
mod audit_regressions {
    use super::*;

    #[test]
    fn replacing_layout_releases_held_button_actions() {
        let profile = BindingProfile::defaults();
        let layout = generate_layout(&profile, 800.0, 400.0);
        let button = layout.button_for_action("jump").unwrap().clone();
        let mut state = TouchState::new(layout.clone());
        state.touch_down(
            1,
            button.x_dp + button.width_dp / 2.0,
            button.y_dp + button.height_dp / 2.0,
        );
        assert!(state.is_pressed("jump"));
        assert_eq!(state.drain_events().len(), 1);

        state.set_layout(layout);
        let events = state.drain_events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].action, "jump");
        assert!(!events[0].pressed);
    }

    #[test]
    fn nonfinite_touch_down_releases_reused_button_slot() {
        let layout = generate_layout(&BindingProfile::defaults(), 800.0, 400.0);
        let button = layout.button_for_action("jump").unwrap().clone();
        let x = button.x_dp + button.width_dp / 2.0;
        let y = button.y_dp + button.height_dp / 2.0;
        let mut state = TouchState::new(layout);

        state.touch_down(7, x, y);
        assert!(state.is_pressed("jump"));
        state.drain_events();

        state.touch_down(7, f32::NAN, y);
        assert!(!state.is_pressed("jump"));
        assert_eq!(
            state.drain_events(),
            vec![TouchActionEvent {
                action: "jump".to_string(),
                pressed: false,
            }]
        );
    }

    #[test]
    fn nonfinite_joystick_moves_do_not_poison_deflection_and_valid_moves_recover() {
        let layout = generate_layout(&BindingProfile::defaults(), 800.0, 400.0);
        let joystick = layout.joystick.clone().unwrap();
        let mut state = TouchState::new(layout);
        state.touch_down(3, joystick.center_x_dp, joystick.center_y_dp);

        for invalid_x in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            state.touch_move(3, invalid_x, joystick.center_y_dp);
            let (dx, dy) = state.joystick_deflection();
            assert!(dx.is_finite() && dy.is_finite());
            assert!((-1.0..=1.0).contains(&dx));
            assert!((-1.0..=1.0).contains(&dy));
            assert!(state.action_values().values().all(|value| value.is_finite()));

            state.touch_move(
                3,
                joystick.center_x_dp + joystick.radius_dp * 0.5,
                joystick.center_y_dp,
            );
            let (dx, dy) = state.joystick_deflection();
            assert!((dx - 0.5).abs() < 0.01);
            assert!(dy.abs() < 0.01);
            assert!((state.action_values()["move_right"] - 0.5).abs() < 0.01);
            state.touch_move(3, joystick.center_x_dp, joystick.center_y_dp);
        }
    }
}
