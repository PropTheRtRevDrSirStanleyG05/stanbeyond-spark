//! Multi-voice mixer: play several rendered SFX at once with
//! per-voice volume and a master volume.
//!
//! Output ceiling (documented, pinned by test): voices are summed,
//! multiplied by `master_volume`, and then hard-clamped to [-1, 1],
//! so the mixer can never emit a sample outside unit range no matter
//! how many loud voices overlap. Clipping is therefore bounded and
//! explicit — the editor should show a clip indicator when the clamp
//! actually engages (see [`Mixer::mix`] return note / `clipped` count
//! on [`Mixer::last_clipped`]).

use serde::{Deserialize, Serialize};

/// One playing voice: pre-rendered samples + playback state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Voice {
    /// PCM samples (f32, mono).
    pub samples: Vec<f32>,
    /// Next sample index to play.
    pub position: usize,
    /// Per-voice gain 0.0–1.0.
    pub volume: f32,
    /// Display name (preset name, e.g. "jump").
    pub name: String,
}

impl Voice {
    pub fn new(name: &str, samples: Vec<f32>, volume: f32) -> Self {
        Self {
            samples,
            position: 0,
            volume,
            name: name.to_string(),
        }
    }

    pub fn finished(&self) -> bool {
        self.position >= self.samples.len()
    }
}

/// The mixer: voices + master volume. Not `Sync`-guarded — the
/// editor owns it on one thread (or wraps it in a Mutex).
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Mixer {
    /// Master gain 0.0–1.0 applied after summing voices.
    pub master_volume: f32,
    pub voices: Vec<Voice>,
    /// Samples clipped to the [-1, 1] ceiling on the last `mix` call.
    #[serde(skip)]
    pub last_clipped: usize,
}

impl Mixer {
    pub fn new(master_volume: f32) -> Self {
        Self {
            master_volume: master_volume.clamp(0.0, 1.0),
            voices: Vec::new(),
            last_clipped: 0,
        }
    }

    /// Add a voice (e.g. `render(&jump(), 44100)`).
    pub fn add_voice(&mut self, voice: Voice) {
        self.voices.push(voice);
    }

    /// Number of voices still playing.
    pub fn active_voices(&self) -> usize {
        self.voices.iter().filter(|v| !v.finished()).count()
    }

    /// Mix the next `n` samples. Finished voices are dropped.
    /// Returns mono PCM in [-1, 1]; allocation failure returns empty without
    /// advancing voices. `self.last_clipped` counts how
    /// many samples hit the ceiling on this call (0 = clean mix).
    pub fn mix(&mut self, n: usize) -> Vec<f32> {
        // Accumulate wider than the public f32 sample format so a large
        // collection of finite voices cannot overflow into infinity/NaN.
        let mut sums = Vec::new();
        if sums.try_reserve_exact(n).is_err() {
            self.last_clipped = 0;
            return Vec::new();
        }
        sums.resize(n, 0.0f64);
        let mut out = Vec::new();
        if out.try_reserve_exact(n).is_err() {
            self.last_clipped = 0;
            return Vec::new();
        }
        let mut clipped = 0usize;
        for v in &mut self.voices {
            let sample_count = n.min(v.samples.len().saturating_sub(v.position));
            for i in 0..sample_count {
                let sample_index = v.position + i;
                if v.samples[sample_index].is_finite() {
                    let gain = if v.volume.is_finite() {
                        v.volume.clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    sums[i] += f64::from(v.samples[sample_index]) * f64::from(gain);
                }
            }
            v.position = v.position.saturating_add(n);
        }
        let master = if self.master_volume.is_finite() {
            self.master_volume.clamp(0.0, 1.0)
        } else {
            0.0
        };
        for sum in sums {
            let sample = sum * f64::from(master);
            out.push(if sample > 1.0 {
                clipped += 1;
                1.0
            } else if sample < -1.0 {
                clipped += 1;
                -1.0
            } else {
                sample as f32
            });
        }
        self.last_clipped = clipped;
        self.voices.retain(|v| !v.finished());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth::render;
    use crate::{coin, jump};

    #[test]
    fn mixer_sums_voices() {
        let mut m = Mixer::new(1.0);
        // Two identical quiet voices: the mix must be exactly double
        // (no ceiling involved at these levels).
        let a = vec![0.2f32; 100];
        let b = vec![0.2f32; 100];
        m.add_voice(Voice::new("a", a, 1.0));
        m.add_voice(Voice::new("b", b, 1.0));
        let out = m.mix(100);
        assert_eq!(out.len(), 100);
        for s in &out {
            assert!(
                (*s - 0.4).abs() < 1e-6,
                "sum of two 0.2 voices must be 0.4, got {s}"
            );
        }
        assert_eq!(m.last_clipped, 0);
        assert_eq!(m.active_voices(), 0, "finished voices are dropped");
    }

    #[test]
    fn mixer_returns_empty_when_requested_output_cannot_be_allocated() {
        let mut mixer = Mixer::new(1.0);
        assert!(mixer.mix(usize::MAX).is_empty());
        assert_eq!(mixer.last_clipped, 0);
        assert!(mixer.voices.is_empty());
    }

    #[test]
    fn mixer_per_voice_and_master_volume_apply() {
        let mut m = Mixer::new(0.5);
        m.add_voice(Voice::new("a", vec![0.8f32; 10], 0.5));
        let out = m.mix(10);
        for s in &out {
            assert!(
                (*s - 0.2).abs() < 1e-6,
                "0.8 * 0.5 voice * 0.5 master = 0.2, got {s}"
            );
        }
    }

    #[test]
    fn mixer_never_exceeds_documented_ceiling() {
        let mut m = Mixer::new(1.0);
        // Four full-scale voices: the raw sum would be 4.0.
        for i in 0..4 {
            m.add_voice(Voice::new(&format!("v{i}"), vec![1.0f32; 50], 1.0));
        }
        let out = m.mix(50);
        for s in &out {
            assert!(*s <= 1.0 && *s >= -1.0, "mixer output escaped [-1, 1]: {s}");
        }
        assert_eq!(out[0], 1.0);
        assert!(
            m.last_clipped > 0,
            "the ceiling must have engaged and been counted"
        );
    }

    #[test]
    fn mixer_plays_real_presets_together() {
        let mut m = Mixer::new(0.8);
        m.add_voice(Voice::new("jump", render(&jump(), 44100), 0.7));
        m.add_voice(Voice::new("coin", render(&coin(), 44100), 0.7));
        let out = m.mix(44100);
        assert_eq!(out.len(), 44100);
        assert!(
            out.iter().any(|s| s.abs() > 0.05),
            "mixed presets must be audible"
        );
        assert!(out.iter().all(|s| s.abs() <= 1.0));
        assert_eq!(m.active_voices(), 0, "both presets finish within 1s");
    }

    #[test]
    fn mixer_partial_mix_keeps_voice_position() {
        let mut m = Mixer::new(1.0);
        m.add_voice(Voice::new("a", vec![0.1, 0.2, 0.3, 0.4], 1.0));
        assert_eq!(m.mix(2), vec![0.1, 0.2]);
        assert_eq!(m.mix(2), vec![0.3, 0.4]);
        assert_eq!(m.mix(2), vec![0.0, 0.0], "voice exhausted -> silence");
    }
    #[test]
    fn mixer_sanitizes_non_finite_audio_inputs() {
        let mut m = Mixer::new(1.0);
        m.master_volume = f32::NAN;
        m.add_voice(Voice::new(
            "bad",
            vec![f32::NAN, f32::INFINITY, 0.5],
            f32::INFINITY,
        ));
        let out = m.mix(3);
        assert!(out.iter().all(|sample| sample.is_finite()));
    }

    #[test]
    fn mixer_drops_voice_with_maximum_finished_position() {
        let mut voice = Voice::new("finished", vec![0.5], 1.0);
        voice.position = usize::MAX;
        let mut m = Mixer::new(1.0);
        m.add_voice(voice);

        assert_eq!(m.mix(1), vec![0.0]);
        assert!(m.voices.is_empty(), "finished voices are dropped");
    }

    #[test]
    fn mixer_sanitizes_overflow_from_finite_voice_samples() {
        let mut m = Mixer::new(1.0);
        for sample in [f32::MAX, f32::MAX, -f32::MAX, -f32::MAX] {
            m.add_voice(Voice::new("extreme", vec![sample], 1.0));
        }

        let output = m.mix(1);
        assert!(output[0].is_finite(), "overflow must not leak NaN/inf");
        assert_eq!(output[0], 0.0, "symmetric voices cancel");
    }
}
