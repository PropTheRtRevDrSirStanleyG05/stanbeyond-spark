//! Small synthesiser: oscillators, ADSR-style envelope, pitch slide,
//! deterministic noise. Renders [`SfxParams`] to mono PCM samples
//! (`f32` in [-1, 1]) at any sample rate — no audio device, no deps.

use serde::{Deserialize, Serialize};

/// Oscillator waveform. Dropdown in the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Oscillator {
    Sine,
    Square,
    Triangle,
    Sawtooth,
    /// White noise (used for explosions / hits; `noise_mix` blends it
    /// with the oscillator instead — see `SfxParams::noise_mix`).
    Noise,
}

impl Oscillator {
    /// Sample the waveform at `phase` in [0, 1). Output in [-1, 1].
    pub fn sample(&self, phase: f32) -> f32 {
        match self {
            Oscillator::Sine => (phase * std::f32::consts::TAU).sin(),
            Oscillator::Square => {
                if phase < 0.5 {
                    1.0
                } else {
                    -1.0
                }
            }
            Oscillator::Triangle => {
                // 0 -> 1 -> 0 -> -1 -> 0 over one cycle.
                if phase < 0.25 {
                    phase * 4.0
                } else if phase < 0.75 {
                    2.0 - phase * 4.0
                } else {
                    -4.0 + phase * 4.0
                }
            }
            Oscillator::Sawtooth => phase * 2.0 - 1.0,
            Oscillator::Noise => 0.0, // Noise comes from the PRNG, not a phase.
        }
    }
}

/// Attack/decay/sustain/release envelope (times in seconds).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Envelope {
    pub attack_secs: f32,
    pub decay_secs: f32,
    /// Level held after decay (0.0–1.0) until release starts.
    pub sustain_level: f32,
    pub release_secs: f32,
}

impl Default for Envelope {
    fn default() -> Self {
        Self { attack_secs: 0.005, decay_secs: 0.05, sustain_level: 0.7, release_secs: 0.05 }
    }
}

impl Envelope {
    /// Envelope level in [0, 1] at time `t` within a note of total
    /// `duration`. Release occupies the final `release_secs`.
    pub fn level(&self, t: f32, duration: f32) -> f32 {
        if t < 0.0 || t >= duration {
            return 0.0;
        }
        let release_start = (duration - self.release_secs).max(0.0);
        if t >= release_start {
            // Linear release from the sustain level to 0.
            if self.release_secs <= 0.0 {
                return 0.0;
            }
            let u = (t - release_start) / self.release_secs;
            return self.sustain_level * (1.0 - u);
        }
        if t < self.attack_secs {
            if self.attack_secs <= 0.0 {
                return 1.0;
            }
            return t / self.attack_secs;
        }
        let d = t - self.attack_secs;
        if d < self.decay_secs {
            if self.decay_secs <= 0.0 {
                return self.sustain_level;
            }
            let u = d / self.decay_secs;
            return 1.0 + (self.sustain_level - 1.0) * u;
        }
        self.sustain_level
    }
}

/// All parameters of one synthesised sound effect. The editor binds
/// dropdowns to `oscillator` and numeric fields to the rest; presets
/// in [`crate::presets`] are just named instances of this struct.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SfxParams {
    pub name: String,
    pub oscillator: Oscillator,
    /// Start frequency in Hz (pitch slides linearly to `freq_end_hz`).
    pub freq_start_hz: f32,
    pub freq_end_hz: f32,
    pub duration_secs: f32,
    /// Overall gain 0.0–1.0 (before the mixer).
    pub volume: f32,
    pub envelope: Envelope,
    /// 0.0 = pure oscillator, 1.0 = pure noise (blended per-sample).
    pub noise_mix: f32,
    /// PRNG seed for the noise (fixed -> deterministic renders).
    pub seed: u64,
}

impl Default for SfxParams {
    fn default() -> Self {
        Self {
            name: "tone".to_string(),
            oscillator: Oscillator::Sine,
            freq_start_hz: 440.0,
            freq_end_hz: 440.0,
            duration_secs: 0.5,
            volume: 0.8,
            envelope: Envelope::default(),
            noise_mix: 0.0,
            seed: 0x5EED,
        }
    }
}

/// Deterministic xorshift64 PRNG (same seed -> same noise).
#[derive(Debug, Clone)]
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(if seed == 0 { 0x9E3779B97F4A7C15 } else { seed })
    }
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    /// Uniform float in [-1, 1).
    fn noise(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) / 8_388_608.0 - 1.0
    }
}

/// Render `params` to mono PCM samples (`f32`, nominally [-1, 1])
/// at `sample_rate` Hz. Sample count is exactly
/// `round(duration_secs * sample_rate)`. Deterministic for fixed params.
pub fn render(params: &SfxParams, sample_rate: u32) -> Vec<f32> {
    let n = (params.duration_secs * sample_rate as f32).round().max(0.0) as usize;
    let mut out = Vec::with_capacity(n);
    let mut rng = Rng::new(params.seed);
    let mut phase = 0.0f32;
    let noise_mix = params.noise_mix.clamp(0.0, 1.0);
    for i in 0..n {
        let t = i as f32 / sample_rate as f32;
        // Linear pitch slide.
        let u = if params.duration_secs > 0.0 { t / params.duration_secs } else { 1.0 };
        let freq = params.freq_start_hz + (params.freq_end_hz - params.freq_start_hz) * u;
        phase = (phase + freq / sample_rate as f32).fract();
        let osc = params.oscillator.sample(phase);
        let noise = rng.noise();
        let mixed = osc * (1.0 - noise_mix) + noise * noise_mix;
        let env = params.envelope.level(t, params.duration_secs);
        out.push((mixed * env * params.volume).clamp(-1.0, 1.0));
    }
    out
}

/// RMS level of a sample buffer (0.0 = silence).
pub fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f32 = samples.iter().map(|s| s * s).sum();
    (sum / samples.len() as f32).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oscillator_waveforms_have_expected_shapes() {
        assert!((Oscillator::Sine.sample(0.0) - 0.0).abs() < 1e-6);
        assert!((Oscillator::Sine.sample(0.25) - 1.0).abs() < 1e-6);
        assert!((Oscillator::Sine.sample(0.75) + 1.0).abs() < 1e-6);
        assert_eq!(Oscillator::Square.sample(0.1), 1.0);
        assert_eq!(Oscillator::Square.sample(0.9), -1.0);
        assert!((Oscillator::Triangle.sample(0.25) - 1.0).abs() < 1e-6);
        assert!((Oscillator::Triangle.sample(0.75) + 1.0).abs() < 1e-6);
        assert!((Oscillator::Sawtooth.sample(0.0) + 1.0).abs() < 1e-6);
        assert!((Oscillator::Sawtooth.sample(0.5) - 0.0).abs() < 1e-6);
    }

    #[test]
    fn envelope_shape_is_adsr() {
        let env = Envelope { attack_secs: 0.1, decay_secs: 0.1, sustain_level: 0.5, release_secs: 0.2 };
        assert!((env.level(0.0, 1.0) - 0.0).abs() < 1e-6);
        assert!((env.level(0.05, 1.0) - 0.5).abs() < 1e-6, "mid-attack is half");
        assert!((env.level(0.1, 1.0) - 1.0).abs() < 1e-6, "attack peak is 1");
        assert!((env.level(0.15, 1.0) - 0.75).abs() < 1e-6, "mid-decay is halfway to sustain");
        assert!((env.level(0.5, 1.0) - 0.5).abs() < 1e-6, "sustain holds");
        assert!((env.level(0.9, 1.0) - 0.25).abs() < 1e-6, "mid-release is half of sustain");
        assert!((env.level(1.0, 1.0) - 0.0).abs() < 1e-6);
    }

    #[test]
    fn render_length_matches_duration_and_rate() {
        let p = SfxParams { duration_secs: 0.25, ..Default::default() };
        let s = render(&p, 44100);
        assert_eq!(s.len(), 11025, "0.25s at 44100Hz");
        let s2 = render(&p, 22050);
        assert_eq!(s2.len(), 5513, "0.25s at 22050Hz (5512.5 rounds to 5513)");
    }

    #[test]
    fn render_is_deterministic() {
        let p = SfxParams { oscillator: Oscillator::Noise, noise_mix: 1.0, ..Default::default() };
        assert_eq!(render(&p, 44100), render(&p, 44100));
    }

    #[test]
    fn render_stays_within_unit_range() {
        let p = SfxParams { oscillator: Oscillator::Square, volume: 1.0, noise_mix: 0.5, ..Default::default() };
        for s in render(&p, 44100) {
            assert!(s.abs() <= 1.0);
        }
    }

    #[test]
    fn sfx_params_serde_round_trip() {
        let p = SfxParams::default();
        let json = serde_json::to_string(&p).unwrap();
        let back: SfxParams = serde_json::from_str(&json).unwrap();
        assert_eq!(p, back);
    }
}
