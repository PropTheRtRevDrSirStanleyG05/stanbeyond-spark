//! Tween model + headless runtime.
//!
//! Editor seam: the inspector binds dropdowns to [`TweenProperty`],
//! [`Easing`] and [`LoopMode`]; `duration_secs`, `from` and `to` are
//! numeric fields. A tween drives one numeric property of one object
//! (position/scale/rotation/opacity, or a named custom property the
//! scripting layer resolves). Values are plain `f32`, serialised into
//! the project JSON.

use serde::{Deserialize, Serialize};

/// Which numeric property a tween drives. Dropdown in the editor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TweenProperty {
    PositionX,
    PositionY,
    PositionZ,
    ScaleX,
    ScaleY,
    ScaleZ,
    ScaleUniform,
    Rotation,
    Opacity,
    /// A named custom property (resolved by the scripting layer).
    Custom(String),
}

/// Easing curve applied to the normalised time t in [0, 1].
/// Dropdown in the editor; every variant is a pure function of t.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Easing {
    Linear,
    EaseInQuad,
    EaseOutQuad,
    EaseInOutQuad,
    EaseInCubic,
    EaseOutCubic,
    EaseInOutCubic,
    EaseInSine,
    EaseOutSine,
    EaseInOutSine,
    EaseOutBounce,
    EaseOutElastic,
}

impl Easing {
    /// Apply the easing curve to normalised time `t` (clamped to [0, 1]).
    pub fn apply(&self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        match self {
            Easing::Linear => t,
            Easing::EaseInQuad => t * t,
            Easing::EaseOutQuad => 1.0 - (1.0 - t) * (1.0 - t),
            Easing::EaseInOutQuad => {
                if t < 0.5 {
                    2.0 * t * t
                } else {
                    1.0 - (-2.0 * t + 2.0).powi(2) / 2.0
                }
            }
            Easing::EaseInCubic => t * t * t,
            Easing::EaseOutCubic => 1.0 - (1.0 - t).powi(3),
            Easing::EaseInOutCubic => {
                if t < 0.5 {
                    4.0 * t * t * t
                } else {
                    1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
                }
            }
            Easing::EaseInSine => 1.0 - (t * std::f32::consts::FRAC_PI_2).cos(),
            Easing::EaseOutSine => (t * std::f32::consts::FRAC_PI_2).sin(),
            Easing::EaseInOutSine => -((std::f32::consts::PI * t).cos() - 1.0) / 2.0,
            Easing::EaseOutBounce => {
                // Standard bounce-out (Robert Penner / easings.net).
                let n1 = 7.5625;
                let d1 = 2.75;
                if t < 1.0 / d1 {
                    n1 * t * t
                } else if t < 2.0 / d1 {
                    n1 * (t - 1.5 / d1) * (t - 1.5 / d1) + 0.75
                } else if t < 2.5 / d1 {
                    n1 * (t - 2.25 / d1) * (t - 2.25 / d1) + 0.9375
                } else {
                    n1 * (t - 2.625 / d1) * (t - 2.625 / d1) + 0.984375
                }
            }
            Easing::EaseOutElastic => {
                // easings.net easeOutElastic.
                if t == 0.0 {
                    0.0
                } else if t == 1.0 {
                    1.0
                } else {
                    let c4 = (2.0 * std::f32::consts::PI) / 3.0;
                    2.0f32.powf(-10.0 * t) * ((t * 10.0 - 0.75) * c4).sin() + 1.0
                }
            }
        }
    }
}

/// What happens when a tween reaches its end. Dropdown in the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoopMode {
    /// Run once, then stop at `to` (`finished == true`).
    Once,
    /// Restart from `from` forever.
    Loop,
    /// Reverse direction at each end, forever.
    PingPong,
}

/// A running tween: serialisable params + runtime state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tween {
    pub property: TweenProperty,
    pub from: f32,
    pub to: f32,
    /// Duration of one pass in seconds (must be > 0; clamped at runtime).
    pub duration_secs: f32,
    pub easing: Easing,
    pub loop_mode: LoopMode,
    /// Elapsed seconds within the current pass.
    #[serde(default)]
    pub elapsed: f32,
    /// True while running backwards (PingPong only).
    #[serde(default)]
    pub reversing: bool,
    /// True once a `Once` tween has reached its end.
    #[serde(default)]
    pub finished: bool,
}

impl Tween {
    pub fn new(
        property: TweenProperty,
        from: f32,
        to: f32,
        duration_secs: f32,
        easing: Easing,
        loop_mode: LoopMode,
    ) -> Self {
        Self {
            property,
            from,
            to,
            duration_secs,
            easing,
            loop_mode,
            elapsed: 0.0,
            reversing: false,
            finished: false,
        }
    }

    /// Pure value at normalised time `t` in [0, 1] (no state touched).
    pub fn value_at(&self, t: f32) -> f32 {
        self.from + (self.to - self.from) * self.easing.apply(t)
    }

    /// Current value from the runtime state.
    pub fn value(&self) -> f32 {
        if self.finished {
            return self.to;
        }
        let dur = self.duration_secs.max(1e-6);
        let t = (self.elapsed / dur).clamp(0.0, 1.0);
        let t = if self.reversing { 1.0 - t } else { t };
        self.value_at(t)
    }

    /// Advance by `dt` seconds; returns the current value.
    /// `dt <= 0` is a no-op. A finished `Once` tween stays at `to`.
    pub fn step(&mut self, dt: f32) -> f32 {
        if !dt.is_finite() || dt <= 0.0 || self.finished {
            return self.value();
        }
        let dur = self.duration_secs.max(1e-6);
        let total = self.elapsed as f64 + dt as f64;
        match self.loop_mode {
            LoopMode::Once if total >= dur as f64 => {
                self.elapsed = dur;
                self.finished = true;
                return self.value();
            }
            LoopMode::Once => self.elapsed = total as f32,
            LoopMode::Loop => self.elapsed = (total % dur as f64) as f32,
            LoopMode::PingPong => {
                let period = 2.0 * dur as f64;
                let old_phase = if self.reversing {
                    dur as f64 + self.elapsed as f64
                } else {
                    self.elapsed as f64
                };
                let new_phase = (old_phase + dt as f64) % period;
                let new_reversing = new_phase >= dur as f64;
                self.reversing = new_reversing;
                self.elapsed = if new_reversing {
                    (new_phase - dur as f64) as f32
                } else {
                    new_phase as f32
                };
            }
        }
        self.value()
    }

    /// Restart from the beginning (keeps params).
    pub fn restart(&mut self) {
        self.elapsed = 0.0;
        self.reversing = false;
        self.finished = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tween(easing: Easing, mode: LoopMode) -> Tween {
        Tween::new(TweenProperty::PositionX, 0.0, 100.0, 1.0, easing, mode)
    }

    #[test]
    fn tween_reaches_end_value_with_linear_easing() {
        let mut t = tween(Easing::Linear, LoopMode::Once);
        assert!((t.step(0.5) - 50.0).abs() < 1e-6);
        assert!((t.step(0.5) - 100.0).abs() < 1e-6);
        assert!(t.finished);
        assert!(
            (t.step(1.0) - 100.0).abs() < 1e-6,
            "finished tween stays at end"
        );
    }

    #[test]
    fn tween_easing_midpoints_are_correct() {
        // At t=0.5 the eased value must sit on the right side of linear.
        let lin = tween(Easing::Linear, LoopMode::Once).value_at(0.5);
        let in_quad = tween(Easing::EaseInQuad, LoopMode::Once).value_at(0.5);
        let out_quad = tween(Easing::EaseOutQuad, LoopMode::Once).value_at(0.5);
        let in_out = tween(Easing::EaseInOutQuad, LoopMode::Once).value_at(0.5);
        assert!((lin - 50.0).abs() < 1e-6);
        assert!((in_quad - 25.0).abs() < 1e-6, "ease-in lags: {in_quad}");
        assert!((out_quad - 75.0).abs() < 1e-6, "ease-out leads: {out_quad}");
        assert!(
            (in_out - 50.0).abs() < 1e-6,
            "ease-in-out is symmetric at midpoint"
        );
        // Cubic ease-in at t=0.25 is 1/64 of the way.
        let cubic = tween(Easing::EaseInCubic, LoopMode::Once).value_at(0.25);
        assert!(
            (cubic - 100.0 / 64.0).abs() < 1e-4,
            "cubic in at 0.25: {cubic}"
        );
        // All easings start at `from` and end at `to`.
        for e in [
            Easing::Linear,
            Easing::EaseInQuad,
            Easing::EaseOutQuad,
            Easing::EaseInOutQuad,
            Easing::EaseInCubic,
            Easing::EaseOutCubic,
            Easing::EaseInOutCubic,
            Easing::EaseInSine,
            Easing::EaseOutSine,
            Easing::EaseInOutSine,
            Easing::EaseOutBounce,
            Easing::EaseOutElastic,
        ] {
            let tw = tween(e, LoopMode::Once);
            assert!(
                (tw.value_at(0.0) - 0.0).abs() < 1e-5,
                "{e:?} must start at from"
            );
            assert!(
                (tw.value_at(1.0) - 100.0).abs() < 1e-4,
                "{e:?} must end at to"
            );
        }
    }

    #[test]
    fn tween_loop_wraps_to_start() {
        let mut t = tween(Easing::Linear, LoopMode::Loop);
        assert!(
            (t.step(1.0) - 0.0).abs() < 1e-6,
            "exact wrap lands back at from"
        );
        assert!(!t.finished);
        assert!((t.step(0.25) - 25.0).abs() < 1e-6);
    }

    #[test]
    fn tween_pingpong_reverses() {
        let mut t = tween(Easing::Linear, LoopMode::PingPong);
        assert!((t.step(1.0) - 100.0).abs() < 1e-6, "first pass ends at to");
        assert!(
            (t.step(0.5) - 50.0).abs() < 1e-6,
            "return pass is halfway back"
        );
        assert!((t.step(0.5) - 0.0).abs() < 1e-6, "return pass ends at from");
        assert!((t.step(0.25) - 25.0).abs() < 1e-6, "forward again");
    }

    #[test]
    fn tween_pingpong_fractional_steps_keep_phase_and_toggle_at_boundaries() {
        let mut t = Tween::new(
            TweenProperty::PositionX,
            0.0,
            100.0,
            1.0,
            Easing::Linear,
            LoopMode::PingPong,
        );
        assert!((t.step(1.5) - 50.0).abs() < 1e-6);
        assert!(t.reversing);
        assert!((t.step(0.3) - 20.0).abs() < 1e-5);
        assert!(t.reversing);
        assert!((t.step(0.2) - 0.0).abs() < 1e-5);
        assert!(!t.reversing);
    }

    #[test]
    fn tween_overshoot_step_is_not_lost() {
        // A 1.5s step on a 1s looping tween keeps the extra 0.5s.
        let mut t = tween(Easing::Linear, LoopMode::Loop);
        assert!((t.step(1.5) - 50.0).abs() < 1e-6);
    }

    #[test]
    fn tween_large_delta_loop_and_pingpong_advance_in_bounded_time() {
        let mut looping = tween(Easing::Linear, LoopMode::Loop);
        assert!((looping.step(1.0e9) - 0.0).abs() < 1e-6);
        assert_eq!(looping.elapsed, 0.0);

        let mut pingpong = tween(Easing::Linear, LoopMode::PingPong);
        assert!((pingpong.step(1.0e9) - 0.0).abs() < 1e-6);
        assert_eq!(pingpong.elapsed, 0.0);
        assert!(
            !pingpong.reversing,
            "even number of passes returns direction"
        );
    }

    #[test]
    fn tween_large_odd_pingpong_pass_count_reverses_direction() {
        let mut pingpong = tween(Easing::Linear, LoopMode::PingPong);
        assert!((pingpong.step(16_000_001.0) - 100.0).abs() < 1e-6);
        assert_eq!(pingpong.elapsed, 0.0);
        assert!(pingpong.reversing);
    }

    #[test]
    fn tween_non_finite_dt_does_not_hang_looping_modes() {
        for mode in [LoopMode::Loop, LoopMode::PingPong] {
            let mut t = tween(Easing::Linear, mode);
            assert!((t.step(f32::INFINITY) - 0.0).abs() < 1e-6);
            assert!((t.step(f32::NAN) - 0.0).abs() < 1e-6);
            assert_eq!(t.elapsed, 0.0);
            assert!(!t.reversing);
        }
    }

    #[test]
    fn tween_serde_round_trip() {
        let t = tween(Easing::EaseOutBounce, LoopMode::PingPong);
        let json = serde_json::to_string(&t).unwrap();
        let back: Tween = serde_json::from_str(&json).unwrap();
        assert_eq!(t, back);
        assert!(json.contains("\"easing\":\"ease_out_bounce\""));
    }
}
