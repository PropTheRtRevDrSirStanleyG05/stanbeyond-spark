//! Animation frames: the ordered frame list, per-frame durations,
//! onion-skin flags, and playback advance.

use crate::canvas::PixelCanvas;
use serde::{Deserialize, Serialize};

/// One animation frame: a canvas plus how long it shows, plus whether
/// the editor draws the previous/next frame ghosted behind it
/// (onion-skin — a checkbox in the panel, stored here as data).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frame {
    pub canvas: PixelCanvas,
    /// How long this frame shows, in milliseconds. Minimum 1.
    pub duration_ms: u32,
    /// Checkbox: onion-skin this frame (ghost of neighbours shown).
    pub onion_skin: bool,
}

impl Frame {
    pub fn new(canvas: PixelCanvas, duration_ms: u32) -> Self {
        Self {
            canvas,
            duration_ms: duration_ms.max(1),
            onion_skin: false,
        }
    }
}

/// An ordered animation: a list of frames with a playhead. Playback is
/// driven by `advance(dt_ms)` — deterministic, no wall clock — so the
/// editor and the runtime step it the same way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpriteAnimation {
    pub name: String,
    pub frames: Vec<Frame>,
    /// Index of the frame the playhead is on.
    pub current: usize,
    /// Milliseconds elapsed inside the current frame.
    pub elapsed_ms: u32,
    /// Checkbox: loop back to frame 0 at the end (default on).
    pub looping: bool,
}

impl SpriteAnimation {
    pub fn new(name: &str, first_frame: Frame) -> Self {
        Self {
            name: name.to_string(),
            frames: vec![first_frame],
            current: 0,
            elapsed_ms: 0,
            looping: true,
        }
    }

    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    pub fn current_frame(&self) -> Option<&Frame> {
        self.frames.get(self.current)
    }

    pub fn current_frame_mut(&mut self) -> Option<&mut Frame> {
        self.frames.get_mut(self.current)
    }

    /// Total duration of one loop, in milliseconds.
    pub fn total_duration_ms(&self) -> u32 {
        self.frames.iter().map(|f| f.duration_ms).sum()
    }

    pub fn add_frame(&mut self, frame: Frame) {
        self.frames.push(frame);
    }

    /// Remove a frame. Returns false out of range, or when it is the
    /// only frame (an animation always keeps at least one frame).
    pub fn remove_frame(&mut self, index: usize) -> bool {
        if self.frames.len() <= 1 || index >= self.frames.len() {
            return false;
        }
        self.frames.remove(index);
        if self.current >= self.frames.len() {
            self.current = self.frames.len() - 1;
        }
        if self.current > index {
            self.current -= 1;
        }
        true
    }

    /// Copy a frame and insert the copy right after it.
    pub fn duplicate_frame(&mut self, index: usize) -> bool {
        match self.frames.get(index).cloned() {
            Some(f) => {
                self.frames.insert(index + 1, f);
                true
            }
            None => false,
        }
    }

    /// Move a frame to a new position in the list.
    pub fn move_frame(&mut self, from: usize, to: usize) -> bool {
        if from >= self.frames.len() || to >= self.frames.len() {
            return false;
        }
        let f = self.frames.remove(from);
        self.frames.insert(to, f);
        // Keep the playhead on the same frame object it was on.
        if self.current == from {
            self.current = to;
        } else if from < self.current && to >= self.current {
            self.current -= 1;
        } else if from > self.current && to <= self.current {
            self.current += 1;
        }
        true
    }

    /// Advance the playhead by `dt_ms` of game time. Frames advance
    /// according to their own durations; at the end it loops (when
    /// `looping`) or stops on the last frame.
    pub fn advance(&mut self, dt_ms: u32) {
        if self.frames.is_empty() {
            return;
        }
        self.elapsed_ms += dt_ms;
        loop {
            let dur = self.frames[self.current].duration_ms;
            if self.elapsed_ms < dur {
                break;
            }
            self.elapsed_ms -= dur;
            if self.current + 1 < self.frames.len() {
                self.current += 1;
            } else if self.looping {
                self.current = 0;
            } else {
                self.elapsed_ms = dur; // pin at end of last frame
                break;
            }
        }
    }

    /// Which frame the playhead would be on `t_ms` into a loop from
    /// frame 0 (pure function, does not move the playhead).
    pub fn frame_at(&self, t_ms: u32) -> usize {
        let total = self.total_duration_ms();
        if total == 0 || self.frames.is_empty() {
            return 0;
        }
        let mut t = t_ms % total;
        for (i, f) in self.frames.iter().enumerate() {
            if t < f.duration_ms {
                return i;
            }
            t -= f.duration_ms;
        }
        self.frames.len() - 1
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    pub fn from_json(s: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::Rgba;

    fn frame_with(colour: Rgba, duration_ms: u32) -> Frame {
        let mut c = PixelCanvas::transparent(2, 2);
        c.set(0, 0, colour);
        Frame::new(c, duration_ms)
    }

    #[test]
    fn frame_list_add_remove_duplicate_move() {
        let mut anim = SpriteAnimation::new("walk", frame_with(Rgba::rgb(255, 0, 0), 100));
        anim.add_frame(frame_with(Rgba::rgb(0, 255, 0), 100));
        anim.add_frame(frame_with(Rgba::rgb(0, 0, 255), 100));
        assert_eq!(anim.frame_count(), 3);
        assert!(anim.duplicate_frame(0));
        assert_eq!(anim.frame_count(), 4);
        assert_eq!(
            anim.frames[1].canvas.get(0, 0),
            Some(Rgba::rgb(255, 0, 0)),
            "duplicate lands right after its source"
        );
        assert!(anim.move_frame(3, 0));
        assert_eq!(
            anim.frames[0].canvas.get(0, 0),
            Some(Rgba::rgb(0, 0, 255)),
            "moved frame is now first"
        );
        assert!(anim.remove_frame(0));
        assert_eq!(anim.frame_count(), 3);
        assert!(!anim.remove_frame(99));
    }

    #[test]
    fn last_frame_cannot_be_removed() {
        let mut anim = SpriteAnimation::new("idle", frame_with(Rgba::BLACK, 100));
        assert!(!anim.remove_frame(0));
        assert_eq!(anim.frame_count(), 1);
    }

    #[test]
    fn advance_respects_per_frame_durations_and_loops() {
        let mut anim = SpriteAnimation::new("walk", frame_with(Rgba::rgb(255, 0, 0), 100));
        anim.add_frame(frame_with(Rgba::rgb(0, 255, 0), 200));
        anim.add_frame(frame_with(Rgba::rgb(0, 0, 255), 100));
        assert_eq!(anim.current, 0);
        anim.advance(99);
        assert_eq!(anim.current, 0, "still inside frame 0");
        anim.advance(1);
        assert_eq!(anim.current, 1, "frame 0 lasted exactly 100ms");
        anim.advance(199);
        assert_eq!(anim.current, 1, "frame 1 lasts 200ms");
        anim.advance(1);
        assert_eq!(anim.current, 2);
        anim.advance(100);
        assert_eq!(anim.current, 0, "loops to frame 0 after 400ms total");
        assert_eq!(anim.total_duration_ms(), 400);
    }

    #[test]
    fn advance_stops_on_last_frame_when_not_looping() {
        let mut anim = SpriteAnimation::new("once", frame_with(Rgba::BLACK, 50));
        anim.add_frame(frame_with(Rgba::WHITE, 50));
        anim.looping = false;
        anim.advance(1000);
        assert_eq!(anim.current, 1);
        anim.advance(1000);
        assert_eq!(anim.current, 1, "pinned on the last frame");
    }

    #[test]
    fn frame_at_matches_advance() {
        let mut anim = SpriteAnimation::new("walk", frame_with(Rgba::rgb(255, 0, 0), 100));
        anim.add_frame(frame_with(Rgba::rgb(0, 255, 0), 200));
        assert_eq!(anim.frame_at(0), 0);
        assert_eq!(anim.frame_at(99), 0);
        assert_eq!(anim.frame_at(100), 1);
        assert_eq!(anim.frame_at(299), 1);
        assert_eq!(anim.frame_at(300), 0, "wraps at total duration");
        assert_eq!(anim.frame_at(450), 1);
    }

    #[test]
    fn onion_skin_flag_round_trips_in_json() {
        let mut anim = SpriteAnimation::new("walk", frame_with(Rgba::BLACK, 100));
        anim.frames[0].onion_skin = true;
        let back = SpriteAnimation::from_json(&anim.to_json().unwrap()).unwrap();
        assert!(back.frames[0].onion_skin);
        assert_eq!(back, anim);
    }
}
