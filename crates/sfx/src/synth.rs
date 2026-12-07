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
    /// White noise (used for explosions / hits). When selected, noise
    /// is the waveform; `noise_mix` blends noise into tonal waveforms.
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
        Self {
            attack_secs: 0.005,
            decay_secs: 0.05,
            sustain_level: 0.7,
            release_secs: 0.05,
        }
    }
}

impl Envelope {
    /// Envelope level in [0, 1] at time `t` within a note of total
    /// `duration`. Release occupies the final `release_secs` and begins
    /// from the ADS level at the start of that interval.
    pub fn level(&self, t: f32, duration: f32) -> f32 {
        if t < 0.0 || t >= duration {
            return 0.0;
        }
        let release_start = (duration - self.release_secs).max(0.0);
        if t >= release_start {
            if self.release_secs <= 0.0 {
                return 0.0;
            }
            let u = (t - release_start) / self.release_secs;
            return self.ads_level(release_start) * (1.0 - u);
        }
        self.ads_level(t)
    }

    fn ads_level(&self, t: f32) -> f32 {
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
    /// 0.0 = pure tonal oscillator, 1.0 = pure noise (blended per-sample).
    /// Ignored when `oscillator` is `Noise`, which is already pure noise.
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
    // Keep malformed persisted/editor input from contaminating output PCM.
    // Treat every non-finite numeric parameter as zero at this public boundary.
    let finite_or_zero = |value: f32| if value.is_finite() { value } else { 0.0 };
    let duration_secs = finite_or_zero(params.duration_secs);
    let freq_start_hz = f64::from(finite_or_zero(params.freq_start_hz));
    let freq_end_hz = f64::from(finite_or_zero(params.freq_end_hz));
    let volume = finite_or_zero(params.volume);
    let noise_mix = finite_or_zero(params.noise_mix).clamp(0.0, 1.0);
    let envelope = Envelope {
        attack_secs: finite_or_zero(params.envelope.attack_secs),
        decay_secs: finite_or_zero(params.envelope.decay_secs),
        sustain_level: finite_or_zero(params.envelope.sustain_level),
        release_secs: finite_or_zero(params.envelope.release_secs),
    };
    // Compute in f64 so finite durations cannot overflow during multiplication.
    let sample_count = (f64::from(duration_secs) * f64::from(sample_rate)).round();
    if !sample_count.is_finite() || sample_count < 0.0 || sample_count > usize::MAX as f64 {
        return Vec::new();
    }
    let n = sample_count as usize;
    let mut out = Vec::new();
    if out.try_reserve_exact(n).is_err() {
        return Vec::new();
    }
    let mut rng = Rng::new(params.seed);
    let mut phase = 0.0f32;
    for i in 0..n {
        let t = i as f32 / sample_rate as f32;
        // Linear pitch slide.
        let u = if duration_secs > 0.0 {
            t / duration_secs
        } else {
            1.0
        };
        let freq = freq_start_hz + (freq_end_hz - freq_start_hz) * f64::from(u);
        phase = (phase + (freq / f64::from(sample_rate)) as f32).fract();
        let osc = params.oscillator.sample(phase);
        let noise = rng.noise();
        let mixed = if params.oscillator == Oscillator::Noise {
            noise
        } else {
            osc * (1.0 - noise_mix) + noise * noise_mix
        };
        let env = envelope.level(t, duration_secs);
        out.push((mixed * env * volume).clamp(-1.0, 1.0));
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
        let env = Envelope {
            attack_secs: 0.1,
            decay_secs: 0.1,
            sustain_level: 0.5,
            release_secs: 0.2,
        };
        assert!((env.level(0.0, 1.0) - 0.0).abs() < 1e-6);
        assert!(
            (env.level(0.05, 1.0) - 0.5).abs() < 1e-6,
            "mid-attack is half"
        );
        assert!((env.level(0.1, 1.0) - 1.0).abs() < 1e-6, "attack peak is 1");
        assert!(
            (env.level(0.15, 1.0) - 0.75).abs() < 1e-6,
            "mid-decay is halfway to sustain"
        );
        assert!((env.level(0.5, 1.0) - 0.5).abs() < 1e-6, "sustain holds");
        assert!(
            (env.level(0.9, 1.0) - 0.25).abs() < 1e-6,
            "mid-release is half of sustain"
        );
        assert!((env.level(1.0, 1.0) - 0.0).abs() < 1e-6);
    }

    #[test]
    fn short_note_release_starts_from_current_ads_level() {
        let env = Envelope {
            attack_secs: 0.5,
            decay_secs: 0.1,
            sustain_level: 0.2,
            release_secs: 0.2,
        };
        let duration = 0.4;
        let release_start = duration - env.release_secs;
        let before_release = env.level(release_start - 1e-5, duration);
        let at_release_start = env.level(release_start, duration);

        assert!((at_release_start - 0.4).abs() < 1e-6);
        assert!(
            (before_release - at_release_start).abs() < 1e-4,
            "release must be continuous: {before_release} -> {at_release_start}"
        );
        assert!(env.level(duration - 1e-4, duration) < 0.001);
        assert_eq!(env.level(duration, duration), 0.0);
    }

    #[test]
    fn render_length_matches_duration_and_rate() {
        let p = SfxParams {
            duration_secs: 0.25,
            ..Default::default()
        };
        let s = render(&p, 44100);
        assert_eq!(s.len(), 11025, "0.25s at 44100Hz");
        let s2 = render(&p, 22050);
        assert_eq!(s2.len(), 5513, "0.25s at 22050Hz (5512.5 rounds to 5513)");
    }

    #[test]
    fn render_returns_empty_when_sample_count_cannot_be_allocated() {
        let params = SfxParams {
            duration_secs: f32::MAX,
            ..Default::default()
        };
        assert!(render(&params, 1).is_empty());
    }

    #[test]
    fn render_is_deterministic() {
        let p = SfxParams {
            oscillator: Oscillator::Noise,
            noise_mix: 1.0,
            ..Default::default()
        };
        assert_eq!(render(&p, 44100), render(&p, 44100));
    }

    #[test]
    fn standalone_noise_oscillator_is_audible_with_default_noise_mix() {
        let p = SfxParams {
            oscillator: Oscillator::Noise,
            duration_secs: 0.1,
            volume: 1.0,
            noise_mix: 0.0,
            ..Default::default()
        };
        let rendered = render(&p, 44100);
        assert!(!rendered.is_empty());
        assert!(rendered.iter().any(|sample| *sample != 0.0));
        assert_eq!(rendered, render(&p, 44100));
    }

    #[test]
    fn render_stays_within_unit_range() {
        let p = SfxParams {
            oscillator: Oscillator::Square,
            volume: 1.0,
            noise_mix: 0.5,
            ..Default::default()
        };
        for s in render(&p, 44100) {
            assert!(s.abs() <= 1.0);
        }
    }

    #[test]
    fn render_sanitizes_nan_frequency() {
        let p = SfxParams {
            freq_start_hz: f32::NAN,
            ..Default::default()
        };
        let samples = render(&p, 8000);
        assert!(!samples.is_empty());
        assert!(samples.iter().all(|sample| sample.is_finite()));
    }

    #[test]
    fn extreme_finite_frequency_slide_keeps_pcm_finite() {
        let params = SfxParams {
            freq_start_hz: f32::MAX,
            freq_end_hz: -f32::MAX,
            duration_secs: 0.5,
            ..Default::default()
        };
        let samples = render(&params, 8000);

        assert!(!samples.is_empty());
        assert!(samples.iter().all(|sample| sample.is_finite()));
    }

    #[test]
    fn render_sanitizes_nan_noise_mix() {
        let p = SfxParams {
            noise_mix: f32::NAN,
            ..Default::default()
        };
        let samples = render(&p, 8000);
        assert!(!samples.is_empty());
        assert!(samples.iter().all(|sample| sample.is_finite()));
    }

    #[test]
    fn sfx_params_serde_round_trip() {
        let p = SfxParams::default();
        let json = serde_json::to_string(&p).unwrap();
        let back: SfxParams = serde_json::from_str(&json).unwrap();
        assert_eq!(p, back);
    }
}
