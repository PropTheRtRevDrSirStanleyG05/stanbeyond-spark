//! Sprite-animation model + headless runtime.
//!
//! Editor seam: the sprite-animation panel binds a frame list (frame
//! ids / texture paths, in order), an `fps` numeric field and a
//! [`SpriteLoop`] dropdown. The runtime advances frames purely from
//! accumulated `dt`, so it is testable without a renderer.

use serde::{Deserialize, Serialize};

/// What happens at the last frame. Dropdown in the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpriteLoop {
    /// Loop back to the first frame forever.
    Loop,
    /// Stop on the last frame (`finished == true`).
    Once,
}

/// A sprite animation: ordered frames played at a fixed rate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpriteAnimation {
    /// Frame identifiers in play order (texture/region ids).
    pub frames: Vec<String>,
    /// Frames per second.
    pub fps: f32,
    pub loop_mode: SpriteLoop,
    /// Seconds accumulated toward the next frame.
    #[serde(default)]
    pub timer: f32,
    /// Index of the frame currently shown.
    #[serde(default)]
    pub current_frame: usize,
    /// True while the animation is advancing.
    #[serde(default = "default_true")]
    pub playing: bool,
    /// True once a `Once` animation has shown its last frame.
    #[serde(default)]
    pub finished: bool,
}

fn default_true() -> bool {
    true
}

impl SpriteAnimation {
    pub fn new(frames: Vec<String>, fps: f32, loop_mode: SpriteLoop) -> Self {
        Self {
            frames,
            fps,
            loop_mode,
            timer: 0.0,
            current_frame: 0,
            playing: true,
            finished: false,
        }
    }

    /// Identifier of the frame currently shown (`None` when no frames).
    pub fn current(&self) -> Option<&str> {
        self.frames.get(self.current_frame).map(|s| s.as_str())
    }

    /// Advance by `dt` seconds; returns the current frame index.
    /// No-op when paused, finished, or when there are no frames.
    pub fn step(&mut self, dt: f32) -> usize {
        if !dt.is_finite()
            || !self.fps.is_finite()
            || dt <= 0.0
            || !self.playing
            || self.finished
            || self.frames.is_empty()
        {
            return self.current_frame;
        }
        if self.current_frame >= self.frames.len() {
            self.current_frame = 0;
            self.timer = 0.0;
        }
        let frame_len = 1.0 / self.fps.max(1e-6);
        let total = self.timer as f64 + dt as f64;
        let interval = frame_len as f64;
        let advances = (total / interval).floor();
        if advances >= 1.0 {
            match self.loop_mode {
                SpriteLoop::Loop => {
                    let count = self.frames.len() as f64;
                    let advance_frames = (advances % count) as usize;
                    self.current_frame = (self.current_frame + advance_frames) % self.frames.len();
                    self.timer = (total % interval) as f32;
                }
                SpriteLoop::Once => {
                    let until_finished = self.frames.len() - self.current_frame;
                    if advances >= until_finished as f64 {
                        self.current_frame = self.frames.len() - 1;
                        self.finished = true;
                        self.timer = 0.0;
                    } else {
                        self.current_frame += advances as usize;
                        self.timer = (total % interval) as f32;
                    }
                }
            }
        } else {
            self.timer = total as f32;
        }
        self.current_frame
    }

    pub fn play(&mut self) {
        self.playing = true;
    }

    pub fn pause(&mut self) {
        self.playing = false;
    }

    /// Restart from the first frame.
    pub fn restart(&mut self) {
        self.current_frame = 0;
        self.timer = 0.0;
        self.finished = false;
        self.playing = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn anim() -> SpriteAnimation {
        SpriteAnimation::new(
            vec!["f0".into(), "f1".into(), "f2".into(), "f3".into()],
            10.0,
            SpriteLoop::Loop,
        )
    }

    #[test]
    fn sprite_advances_frames_at_fps() {
        let mut a = anim();
        assert_eq!(a.current(), Some("f0"));
        a.step(0.05);
        assert_eq!(a.current_frame, 0, "half a frame interval: still f0");
        a.step(0.05);
        assert_eq!(a.current(), Some("f1"), "0.1s at 10fps = frame 1");
        a.step(0.25);
        assert_eq!(a.current(), Some("f3"), "0.35s total = frame 3");
    }

    #[test]
    fn sprite_loops_back_to_first_frame() {
        let mut a = anim();
        a.step(0.4);
        assert_eq!(
            a.current(),
            Some("f0"),
            "4 frames at 10fps = exactly one loop"
        );
        a.step(0.1);
        assert_eq!(a.current(), Some("f1"));
    }

    #[test]
    fn sprite_once_stops_on_last_frame() {
        let mut a = SpriteAnimation::new(vec!["a".into(), "b".into()], 2.0, SpriteLoop::Once);
        a.step(0.5);
        assert_eq!(a.current(), Some("b"));
        assert!(
            !a.finished,
            "just reached last frame, not finished until its interval elapses"
        );
        a.step(0.5);
        assert!(a.finished);
        assert_eq!(a.current(), Some("b"), "stays on the last frame");
        a.step(5.0);
        assert_eq!(a.current(), Some("b"));
    }

    #[test]
    fn sprite_large_delta_loop_advances_in_bounded_time() {
        let mut a = anim();
        // 1 / 10 is represented slightly above 0.1 in f32, so the exact
        // number of elapsed frame intervals is not a multiple of four.
        assert_eq!(a.step(1.0e9), 2);
        assert!(a.timer >= 0.0 && a.timer < 0.1);
    }

    #[test]
    fn sprite_loop_wraps_when_large_step_starts_from_nonzero_frame() {
        let mut a = anim();
        a.current_frame = 3;
        assert_eq!(a.step(0.2), 1);
        assert_eq!(a.current(), Some("f1"));
    }

    #[test]
    fn sprite_step_recovers_from_invalid_serialized_frame_index() {
        let mut a = anim();
        a.current_frame = usize::MAX;
        assert_eq!(a.step(0.1), 1);
        assert_eq!(a.current(), Some("f1"));
    }

    #[test]
    fn sprite_large_delta_once_finishes_on_last_frame() {
        let mut a = SpriteAnimation::new(vec!["a".into(), "b".into()], 2.0, SpriteLoop::Once);
        assert_eq!(a.step(1.0e9), 1);
        assert!(a.finished);
        assert_eq!(a.timer, 0.0);
    }

    #[test]
    fn sprite_pause_freezes_frame() {
        let mut a = anim();
        a.pause();
        a.step(1.0);
        assert_eq!(a.current_frame, 0);
        a.play();
        a.step(0.1);
        assert_eq!(a.current_frame, 1);
    }

    #[test]
    fn sprite_empty_frames_are_safe() {
        let mut a = SpriteAnimation::new(vec![], 10.0, SpriteLoop::Loop);
        assert_eq!(a.step(1.0), 0);
        assert_eq!(a.current(), None);
    }

    #[test]
    fn sprite_non_finite_fps_or_dt_does_not_advance() {
        let mut a = anim();
        a.fps = f32::INFINITY;
        assert_eq!(a.step(1.0), 0);
        a.fps = 10.0;
        assert_eq!(a.step(f32::INFINITY), 0);
        assert_eq!(a.step(f32::NAN), 0);
        assert_eq!(a.current_frame, 0);
    }

    #[test]
    fn sprite_serde_round_trip() {
        let a = anim();
        let json = serde_json::to_string(&a).unwrap();
        let back: SpriteAnimation = serde_json::from_str(&json).unwrap();
        assert_eq!(a, back);
    }
}
