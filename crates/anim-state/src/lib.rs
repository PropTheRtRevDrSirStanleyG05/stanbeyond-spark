//! Animation state machine as dropdown rows — idle → run → jump.
//!
//! There is no node graph. A state machine is a list of states (dropdown
//! enum values) plus a list of transition rows. Each row is four
//! dropdown/number cells: from-state, condition, to-state, blend time in
//! seconds. [`AnimController::step`] is headless: it evaluates the rows
//! that match the current state **in list order**, takes the first whose
//! condition holds, and blends into the new state over the row's blend
//! time. Row order is therefore priority order.
//!
//! The editor renders states as dropdowns, conditions as dropdowns with a
//! number/flag parameter next to them, and rows as a linear list — the
//! same "When / If / Do" row shape as the rest of the engine's visual
//! scripting. The runtime (game loop / animation playback) consumes
//! [`StepOutcome`]: current state, whether a blend is in progress, and
//! blend progress 0.0–1.0.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum AnimError {
    #[error("unknown condition name '{0}' (known: {1})")]
    UnknownCondition(String, String),
    #[error("unknown state name '{0}' (known: {1})")]
    UnknownState(String, String),
    #[error("state machine '{0}' is invalid: {1}")]
    InvalidMachine(String, String),
    #[error("serde error: {0}")]
    Serde(#[from] serde_json::Error),
}

/// Animation states — one dropdown value in the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnimState {
    Idle,
    Run,
    Jump,
    Fall,
    Attack,
    Crouch,
}

impl AnimState {
    /// All states, in the order the editor dropdown lists them.
    pub fn all() -> &'static [AnimState] {
        &[
            AnimState::Idle,
            AnimState::Run,
            AnimState::Jump,
            AnimState::Fall,
            AnimState::Attack,
            AnimState::Crouch,
        ]
    }

    /// Parse a dropdown value by name. Unknown names are a clean error,
    /// never a panic and never a silent fallback state.
    pub fn from_name(name: &str) -> Result<AnimState, AnimError> {
        match name.to_ascii_lowercase().as_str() {
            "idle" => Ok(AnimState::Idle),
            "run" => Ok(AnimState::Run),
            "jump" => Ok(AnimState::Jump),
            "fall" => Ok(AnimState::Fall),
            "attack" => Ok(AnimState::Attack),
            "crouch" => Ok(AnimState::Crouch),
            other => Err(AnimError::UnknownState(
                other.to_string(),
                "idle, run, jump, fall, attack, crouch".to_string(),
            )),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            AnimState::Idle => "idle",
            AnimState::Run => "run",
            AnimState::Jump => "jump",
            AnimState::Fall => "fall",
            AnimState::Attack => "attack",
            AnimState::Crouch => "crouch",
        }
    }
}

/// Transition conditions — one dropdown value in the editor, with a
/// number / flag parameter next to it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Condition {
    /// Character speed is above `threshold` world units / second.
    SpeedAbove { threshold: f32 },
    /// Character speed is below `threshold` world units / second.
    SpeedBelow { threshold: f32 },
    /// The jump input was pressed this frame.
    JumpPressed,
    /// The character is (or is not) touching the ground.
    Grounded { grounded: bool },
    /// The character has been in the current state for at least `seconds`.
    TimerElapsed { seconds: f32 },
    /// A named game flag equals `value` (or is set to anything when `None`).
    FlagSet { flag: String, value: Option<String> },
    /// Always true. Useful as a catch-all row at the bottom of the list.
    Always,
}

impl Condition {
    /// Known condition names, for the editor dropdown and for error text.
    pub fn known_names() -> &'static [&'static str] {
        &[
            "speed_above",
            "speed_below",
            "jump_pressed",
            "grounded",
            "timer_elapsed",
            "flag_set",
            "always",
        ]
    }

    /// Build a condition from a dropdown name plus its parameter text.
    /// Unknown names return [`AnimError::UnknownCondition`]; malformed
    /// parameters return [`AnimError::InvalidMachine`]-style messages via
    /// the same error enum so the editor can show them verbatim.
    pub fn parse(name: &str, param: &str) -> Result<Condition, AnimError> {
        let known = Self::known_names().join(", ");
        match name.to_ascii_lowercase().as_str() {
            "speed_above" => Ok(Condition::SpeedAbove {
                threshold: parse_f32(param, name)?,
            }),
            "speed_below" => Ok(Condition::SpeedBelow {
                threshold: parse_f32(param, name)?,
            }),
            "jump_pressed" => Ok(Condition::JumpPressed),
            "grounded" => {
                let value = param.trim();
                let grounded = if value.eq_ignore_ascii_case("true") {
                    true
                } else if value.eq_ignore_ascii_case("false") {
                    false
                } else {
                    return Err(AnimError::UnknownCondition(
                        format!("grounded needs 'true' or 'false', got '{param}'"),
                        known,
                    ));
                };
                Ok(Condition::Grounded { grounded })
            }
            "timer_elapsed" => Ok(Condition::TimerElapsed {
                seconds: parse_f32(param, name)?,
            }),
            "flag_set" => {
                let mut parts = param.splitn(2, '=');
                let flag = parts.next().unwrap_or("").trim().to_string();
                if flag.is_empty() {
                    return Err(AnimError::UnknownCondition(
                        format!("flag_set with empty flag in '{param}'"),
                        known,
                    ));
                }
                let value = parts.next().map(|v| v.trim().to_string());
                Ok(Condition::FlagSet { flag, value })
            }
            "always" => Ok(Condition::Always),
            other => Err(AnimError::UnknownCondition(other.to_string(), known)),
        }
    }

    fn holds(&self, ctx: &AnimContext, time_in_state: f32) -> bool {
        match self {
            Condition::SpeedAbove { threshold } => ctx.speed > *threshold,
            Condition::SpeedBelow { threshold } => ctx.speed < *threshold,
            Condition::JumpPressed => ctx.jump_pressed,
            Condition::Grounded { grounded } => ctx.grounded == *grounded,
            Condition::TimerElapsed { seconds } => time_in_state >= *seconds,
            Condition::FlagSet { flag, value } => match ctx.flags.get(flag) {
                Some(actual) => match value {
                    Some(want) => actual == want,
                    None => true,
                },
                None => false,
            },
            Condition::Always => true,
        }
    }
}

fn parse_f32(param: &str, name: &str) -> Result<f32, AnimError> {
    let invalid = || {
        AnimError::UnknownCondition(
            format!("{name} needs a finite number parameter, got '{param}'"),
            Condition::known_names().join(", "),
        )
    };
    let value = param.trim().parse::<f32>().map_err(|_| invalid())?;
    if !value.is_finite() {
        return Err(invalid());
    }
    Ok(value)
}

/// One transition row: "when in `from`, if `condition`, go to `to`,
/// blending over `blend_seconds`".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransitionRow {
    pub from: AnimState,
    pub condition: Condition,
    pub to: AnimState,
    /// Blend time in seconds. 0.0 = instant cut.
    pub blend_seconds: f32,
}

/// A complete state machine: its states, its initial state, its rows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateMachine {
    pub name: String,
    /// States the editor offers for this machine. Rows may only use
    /// states from this list.
    pub states: Vec<AnimState>,
    pub initial: AnimState,
    /// Transition rows, evaluated in list order (first match wins).
    pub rows: Vec<TransitionRow>,
}

impl StateMachine {
    /// The classic locomotion machine: idle → jump on jump input (ahead
    /// of starting to run), idle → run on speed, then fall and land.
    pub fn locomotion() -> StateMachine {
        StateMachine {
            name: "locomotion".to_string(),
            states: vec![
                AnimState::Idle,
                AnimState::Run,
                AnimState::Jump,
                AnimState::Fall,
            ],
            initial: AnimState::Idle,
            rows: vec![
                TransitionRow {
                    from: AnimState::Idle,
                    condition: Condition::JumpPressed,
                    to: AnimState::Jump,
                    blend_seconds: 0.05,
                },
                TransitionRow {
                    from: AnimState::Idle,
                    condition: Condition::SpeedAbove { threshold: 0.5 },
                    to: AnimState::Run,
                    blend_seconds: 0.15,
                },
                TransitionRow {
                    from: AnimState::Run,
                    condition: Condition::SpeedBelow { threshold: 0.5 },
                    to: AnimState::Idle,
                    blend_seconds: 0.15,
                },
                TransitionRow {
                    from: AnimState::Run,
                    condition: Condition::JumpPressed,
                    to: AnimState::Jump,
                    blend_seconds: 0.05,
                },
                TransitionRow {
                    from: AnimState::Jump,
                    condition: Condition::Grounded { grounded: false },
                    to: AnimState::Fall,
                    blend_seconds: 0.1,
                },
                TransitionRow {
                    from: AnimState::Fall,
                    condition: Condition::Grounded { grounded: true },
                    to: AnimState::Idle,
                    blend_seconds: 0.2,
                },
            ],
        }
    }

    /// Validate the machine: initial state listed, every row's from/to
    /// listed, blend times non-negative. Returns the first problem found.
    pub fn validate(&self) -> Result<(), AnimError> {
        if !self.states.contains(&self.initial) {
            return Err(AnimError::InvalidMachine(
                self.name.clone(),
                format!(
                    "initial state {} is not in the states list",
                    self.initial.name()
                ),
            ));
        }
        for (i, row) in self.rows.iter().enumerate() {
            if !self.states.contains(&row.from) {
                return Err(AnimError::InvalidMachine(
                    self.name.clone(),
                    format!(
                        "row {i}: from-state {} is not in the states list",
                        row.from.name()
                    ),
                ));
            }
            if !self.states.contains(&row.to) {
                return Err(AnimError::InvalidMachine(
                    self.name.clone(),
                    format!(
                        "row {i}: to-state {} is not in the states list",
                        row.to.name()
                    ),
                ));
            }
            let has_non_finite_condition_value = match &row.condition {
                Condition::SpeedAbove { threshold } | Condition::SpeedBelow { threshold } => {
                    !threshold.is_finite()
                }
                Condition::TimerElapsed { seconds } => !seconds.is_finite(),
                _ => false,
            };
            if has_non_finite_condition_value {
                return Err(AnimError::InvalidMachine(
                    self.name.clone(),
                    format!("row {i}: condition numeric parameter must be finite"),
                ));
            }
            if row.blend_seconds < 0.0 || !row.blend_seconds.is_finite() {
                return Err(AnimError::InvalidMachine(
                    self.name.clone(),
                    format!(
                        "row {i}: blend_seconds must be >= 0, got {}",
                        row.blend_seconds
                    ),
                ));
            }
            if row.from == row.to {
                return Err(AnimError::InvalidMachine(
                    self.name.clone(),
                    format!("row {i}: from and to are both {}", row.from.name()),
                ));
            }
        }
        Ok(())
    }

    pub fn to_json(&self) -> Result<String, AnimError> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    pub fn from_json(json: &str) -> Result<StateMachine, AnimError> {
        Ok(serde_json::from_str(json)?)
    }
}

/// Per-frame inputs the game loop feeds into the state machine.
#[derive(Debug, Clone, Default)]
pub struct AnimContext {
    /// Character speed in world units / second.
    pub speed: f32,
    /// True only on the frame the jump input was pressed.
    pub jump_pressed: bool,
    /// True while touching the ground.
    pub grounded: bool,
    /// Named game flags (e.g. "has_sword" -> "true").
    pub flags: HashMap<String, String>,
}

/// What one [`AnimController::step`] reports to the animation player.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepOutcome {
    /// State after this step.
    pub state: AnimState,
    /// State we are blending from, while a blend is in progress.
    pub blend_from: Option<AnimState>,
    /// Blend progress 0.0 (just started) to 1.0 (finished). Always 1.0
    /// when no blend is in progress.
    pub blend_progress: f32,
    /// True when this step caused a transition.
    pub transitioned: bool,
}

/// Headless runtime for one [`StateMachine`]. No rendering, no engine
/// dependency — the game loop calls `step` once per frame.
#[derive(Debug, Clone)]
pub struct AnimController {
    machine: StateMachine,
    current: AnimState,
    time_in_state: f32,
    blend_from: Option<AnimState>,
    blend_elapsed: f32,
    blend_total: f32,
}

impl AnimController {
    pub fn new(machine: StateMachine) -> Result<AnimController, AnimError> {
        machine.validate()?;
        let initial = machine.initial;
        Ok(AnimController {
            machine,
            current: initial,
            time_in_state: 0.0,
            blend_from: None,
            blend_elapsed: 0.0,
            blend_total: 0.0,
        })
    }

    pub fn current(&self) -> AnimState {
        self.current
    }

    pub fn time_in_state(&self) -> f32 {
        self.time_in_state
    }

    pub fn machine(&self) -> &StateMachine {
        &self.machine
    }

    /// Advance one frame. Rows matching the current state are checked in
    /// list order; the first whose condition holds wins. A transition
    /// starts a blend from the old state over the row's blend time.
    pub fn step(&mut self, ctx: &AnimContext, dt: f32) -> StepOutcome {
        // Invalid frame deltas must not poison timers or rewind state time.
        let dt = if dt.is_finite() && dt >= 0.0 { dt } else { 0.0 };
        self.time_in_state = (self.time_in_state + dt).min(f32::MAX);
        let mut transitioned = false;

        // Advance any blend already in progress first, so a transition on
        // this frame replaces it cleanly rather than stacking blends.
        if let Some(_from) = self.blend_from {
            self.blend_elapsed += dt;
            if self.blend_total <= 0.0 || self.blend_elapsed >= self.blend_total {
                self.blend_from = None;
            }
        }

        for row in &self.machine.rows {
            if row.from != self.current {
                continue;
            }
            if row.condition.holds(ctx, self.time_in_state) {
                let from = self.current;
                self.current = row.to;
                self.time_in_state = 0.0;
                transitioned = true;
                if row.blend_seconds > 0.0 {
                    self.blend_from = Some(from);
                    self.blend_elapsed = 0.0;
                    self.blend_total = row.blend_seconds;
                } else {
                    self.blend_from = None;
                }
                break;
            }
        }

        let blend_progress = match self.blend_from {
            Some(_) if self.blend_total > 0.0 => {
                (self.blend_elapsed / self.blend_total).clamp(0.0, 1.0)
            }
            _ => 1.0,
        };
        StepOutcome {
            state: self.current,
            blend_from: self.blend_from,
            blend_progress,
            transitioned,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(speed: f32, jump: bool, grounded: bool) -> AnimContext {
        AnimContext {
            speed,
            jump_pressed: jump,
            grounded,
            flags: HashMap::new(),
        }
    }

    #[test]
    fn idle_to_run_on_speed() {
        let mut c = AnimController::new(StateMachine::locomotion()).unwrap();
        assert_eq!(c.current(), AnimState::Idle);
        let out = c.step(&ctx(0.0, false, true), 0.016);
        assert_eq!(out.state, AnimState::Idle);
        assert!(!out.transitioned);
        let out = c.step(&ctx(3.0, false, true), 0.016);
        assert_eq!(out.state, AnimState::Run);
        assert!(out.transitioned);
        assert_eq!(out.blend_from, Some(AnimState::Idle));
        assert!(out.blend_progress < 1.0, "blend just started");
    }

    #[test]
    fn idle_to_jump_wins_when_movement_and_jump_start_together() {
        let mut controller = AnimController::new(StateMachine::locomotion()).unwrap();
        let outcome = controller.step(&ctx(3.0, true, true), 0.016);

        assert_eq!(outcome.state, AnimState::Jump);
        assert!(outcome.transitioned);
        assert_eq!(outcome.blend_from, Some(AnimState::Idle));
    }

    #[test]
    fn run_to_jump_on_jump_input() {
        let mut c = AnimController::new(StateMachine::locomotion()).unwrap();
        c.step(&ctx(3.0, false, true), 0.016);
        assert_eq!(c.current(), AnimState::Run);
        let out = c.step(&ctx(3.0, true, true), 0.016);
        assert_eq!(out.state, AnimState::Jump);
        assert!(out.transitioned);
    }

    #[test]
    fn jump_to_fall_when_airborne_then_idle_on_landing() {
        let mut c = AnimController::new(StateMachine::locomotion()).unwrap();
        // Enter Run first, then verify jump/fall/landing transitions.
        c.step(&ctx(3.0, false, true), 0.016);
        assert_eq!(c.current(), AnimState::Run);
        let out = c.step(&ctx(3.0, true, true), 0.016);
        assert_eq!(out.state, AnimState::Jump);
        let out = c.step(&ctx(0.0, false, false), 0.016);
        assert_eq!(out.state, AnimState::Fall);
        let out = c.step(&ctx(0.0, false, true), 0.016);
        assert_eq!(out.state, AnimState::Idle);
        assert!(out.transitioned);
    }

    #[test]
    fn row_order_decides_priority() {
        // Two rows from Run both hold at once (speed high AND jump
        // pressed). Whichever row is listed first must win.
        let jump_first = StateMachine {
            name: "jump-first".into(),
            states: vec![AnimState::Run, AnimState::Jump, AnimState::Attack],
            initial: AnimState::Run,
            rows: vec![
                TransitionRow {
                    from: AnimState::Run,
                    condition: Condition::JumpPressed,
                    to: AnimState::Jump,
                    blend_seconds: 0.0,
                },
                TransitionRow {
                    from: AnimState::Run,
                    condition: Condition::SpeedAbove { threshold: 0.5 },
                    to: AnimState::Attack,
                    blend_seconds: 0.0,
                },
            ],
        };
        let mut c = AnimController::new(jump_first).unwrap();
        let out = c.step(&ctx(5.0, true, true), 0.016);
        assert_eq!(out.state, AnimState::Jump, "first row wins");

        let attack_first = StateMachine {
            name: "attack-first".into(),
            states: vec![AnimState::Run, AnimState::Jump, AnimState::Attack],
            initial: AnimState::Run,
            rows: vec![
                TransitionRow {
                    from: AnimState::Run,
                    condition: Condition::SpeedAbove { threshold: 0.5 },
                    to: AnimState::Attack,
                    blend_seconds: 0.0,
                },
                TransitionRow {
                    from: AnimState::Run,
                    condition: Condition::JumpPressed,
                    to: AnimState::Jump,
                    blend_seconds: 0.0,
                },
            ],
        };
        let mut c = AnimController::new(attack_first).unwrap();
        let out = c.step(&ctx(5.0, true, true), 0.016);
        assert_eq!(
            out.state,
            AnimState::Attack,
            "reordered rows flip the winner"
        );
    }

    #[test]
    fn unknown_condition_returns_clean_error() {
        let err = Condition::parse("teleport_now", "").unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("teleport_now"), "{msg}");
        assert!(msg.contains("speed_above"), "{msg}");
        // And the serde path: an unknown condition kind in JSON also fails
        // cleanly instead of silently becoming some other condition.
        let bad_json = r#"{"kind": "teleport_now"}"#;
        let err = serde_json::from_str::<Condition>(bad_json).unwrap_err();
        assert!(err.to_string().contains("teleport_now"));
    }

    #[test]
    fn grounded_condition_rejects_malformed_boolean_parameters() {
        assert_eq!(
            Condition::parse("grounded", " TRUE ").unwrap(),
            Condition::Grounded { grounded: true }
        );
        assert_eq!(
            Condition::parse("grounded", "false").unwrap(),
            Condition::Grounded { grounded: false }
        );
        let err = Condition::parse("grounded", "maybe").unwrap_err();
        assert!(err.to_string().contains("grounded"));
        assert!(err.to_string().contains("maybe"));
    }

    #[test]
    fn numeric_conditions_reject_non_finite_parameters() {
        for (name, param) in [
            ("speed_above", "NaN"),
            ("speed_below", "inf"),
            ("timer_elapsed", "-inf"),
        ] {
            let err = Condition::parse(name, param).unwrap_err();
            assert!(err.to_string().contains("finite"), "{err}");
        }
    }

    #[test]
    fn unknown_state_returns_clean_error() {
        let err = AnimState::from_name("fly").unwrap_err();
        assert!(err.to_string().contains("fly"));
    }

    #[test]
    fn blend_progress_advances_and_finishes() {
        let mut c = AnimController::new(StateMachine::locomotion()).unwrap();
        let out = c.step(&ctx(3.0, false, true), 0.016);
        assert_eq!(out.blend_from, Some(AnimState::Idle));
        assert!(out.blend_progress < 0.5);
        // Blend is 0.15s; stepping 0.2s with no further transitions ends it.
        let out = c.step(&ctx(3.0, false, true), 0.2);
        assert_eq!(out.blend_from, None);
        assert_eq!(out.blend_progress, 1.0);
        assert_eq!(out.state, AnimState::Run);
    }

    #[test]
    fn timer_and_flag_conditions() {
        let machine = StateMachine {
            name: "timed".into(),
            states: vec![AnimState::Idle, AnimState::Attack],
            initial: AnimState::Idle,
            rows: vec![TransitionRow {
                from: AnimState::Idle,
                condition: Condition::TimerElapsed { seconds: 1.0 },
                to: AnimState::Attack,
                blend_seconds: 0.0,
            }],
        };
        let mut c = AnimController::new(machine).unwrap();
        let out = c.step(&ctx(0.0, false, true), 0.5);
        assert_eq!(out.state, AnimState::Idle, "timer not elapsed yet");
        let out = c.step(&ctx(0.0, false, true), 0.6);
        assert_eq!(out.state, AnimState::Attack, "timer elapsed");

        let flag = Condition::parse("flag_set", "has_sword=true").unwrap();
        let mut ctx2 = ctx(0.0, false, true);
        assert!(!flag.holds(&ctx2, 0.0));
        ctx2.flags.insert("has_sword".into(), "true".into());
        assert!(flag.holds(&ctx2, 0.0));
    }

    #[test]
    fn validate_rejects_bad_machines() {
        let mut m = StateMachine::locomotion();
        m.rows[0].to = AnimState::Crouch; // not in locomotion's states list
        assert!(m.validate().is_err());
        let mut m = StateMachine::locomotion();
        m.rows[0].blend_seconds = -1.0;
        assert!(m.validate().is_err());
        let mut m = StateMachine::locomotion();
        m.initial = AnimState::Crouch;
        assert!(m.validate().is_err());
        assert!(AnimController::new(m).is_err());
    }

    #[test]
    fn validate_rejects_non_finite_condition_values() {
        let mut machine = StateMachine::locomotion();
        machine.rows[0].condition = Condition::SpeedAbove {
            threshold: f32::NAN,
        };
        assert!(machine.validate().is_err());

        let mut machine = StateMachine::locomotion();
        machine.rows[0].condition = Condition::TimerElapsed {
            seconds: f32::INFINITY,
        };
        assert!(AnimController::new(machine).is_err());
    }

    #[test]
    fn invalid_frame_delta_does_not_poison_controller() {
        let mut c = AnimController::new(StateMachine::locomotion()).unwrap();
        let out = c.step(&ctx(3.0, false, true), 0.1);
        assert_eq!(out.state, AnimState::Run);
        for dt in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.1] {
            let out = c.step(&ctx(3.0, false, true), dt);
            assert!(
                c.time_in_state().is_finite(),
                "timer was poisoned by {dt}: {:?}",
                c.time_in_state()
            );
            assert!(
                out.blend_progress.is_finite(),
                "blend was poisoned by {dt}: {:?}",
                out.blend_progress
            );
        }
    }

    #[test]
    fn finite_frame_deltas_cannot_overflow_state_time() {
        let mut c = AnimController::new(StateMachine::locomotion()).unwrap();
        let out = c.step(&AnimContext::default(), f32::MAX);
        assert_eq!(out.state, AnimState::Idle);
        assert!(!out.transitioned);
        assert_eq!(c.time_in_state(), f32::MAX);

        let out = c.step(&AnimContext::default(), f32::MAX);
        assert_eq!(out.state, AnimState::Idle);
        assert!(!out.transitioned);
        assert_eq!(c.time_in_state(), f32::MAX);
        assert!(c.time_in_state().is_finite());
    }

    #[test]
    fn serde_round_trip() {
        let m = StateMachine::locomotion();
        let json = m.to_json().unwrap();
        let back = StateMachine::from_json(&json).unwrap();
        assert_eq!(m, back);
        // A single row round-trips too, including its condition.
        let row = &m.rows[2];
        let row_json = serde_json::to_string(row).unwrap();
        let row_back: TransitionRow = serde_json::from_str(&row_json).unwrap();
        assert_eq!(*row, row_back);
    }
}
