//! Built-in SFX presets: `jump` / `coin` / `explosion` / `hit`.
//!
//! Each preset is a named [`SfxParams`](crate::synth::SfxParams)
//! instance — the editor's SFX panel lists them as preset buttons and
//! lets the user tweak any field afterwards (the tweaked copy is what
//! goes into the project JSON). All durations are short game-SFX
//! lengths; all renders are deterministic.

use crate::synth::{Envelope, Oscillator, SfxParams};

/// Jump: quick square-wave sweep up (300 -> 900 Hz, 0.25 s).
pub fn jump() -> SfxParams {
    SfxParams {
        name: "jump".to_string(),
        oscillator: Oscillator::Square,
        freq_start_hz: 300.0,
        freq_end_hz: 900.0,
        duration_secs: 0.25,
        volume: 0.6,
        envelope: Envelope {
            attack_secs: 0.005,
            decay_secs: 0.05,
            sustain_level: 0.8,
            release_secs: 0.08,
        },
        noise_mix: 0.0,
        seed: 0x5EED,
    }
}

/// Coin: two-tone sine chime (B5 -> E6, 0.35 s) — the classic
/// two-beep pickup, done as one pitch slide with a fast decay.
pub fn coin() -> SfxParams {
    SfxParams {
        name: "coin".to_string(),
        oscillator: Oscillator::Sine,
        freq_start_hz: 987.77, // B5
        freq_end_hz: 1318.51,  // E6
        duration_secs: 0.35,
        volume: 0.7,
        envelope: Envelope {
            attack_secs: 0.002,
            decay_secs: 0.1,
            sustain_level: 0.6,
            release_secs: 0.1,
        },
        noise_mix: 0.0,
        seed: 0xC01A,
    }
}

/// Explosion: mostly noise with a low sine thump (0.8 s). The noise
/// mix plus the long decay gives the burst-then-rumble shape.
pub fn explosion() -> SfxParams {
    SfxParams {
        name: "explosion".to_string(),
        oscillator: Oscillator::Sine,
        freq_start_hz: 120.0,
        freq_end_hz: 40.0,
        duration_secs: 0.8,
        volume: 0.9,
        envelope: Envelope {
            attack_secs: 0.002,
            decay_secs: 0.3,
            sustain_level: 0.3,
            release_secs: 0.3,
        },
        noise_mix: 0.7,
        seed: 0xB00B,
    }
}

/// Hit: short square + noise burst (0.15 s).
pub fn hit() -> SfxParams {
    SfxParams {
        name: "hit".to_string(),
        oscillator: Oscillator::Square,
        freq_start_hz: 220.0,
        freq_end_hz: 110.0,
        duration_secs: 0.15,
        volume: 0.7,
        envelope: Envelope {
            attack_secs: 0.001,
            decay_secs: 0.05,
            sustain_level: 0.4,
            release_secs: 0.05,
        },
        noise_mix: 0.4,
        seed: 0x4111,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth::{render, rms};

    /// Every preset renders non-silent PCM of exactly the expected
    /// duration at 44.1 kHz.
    #[test]
    fn each_preset_renders_non_silent_pcm_of_expected_duration() {
        // Expected lengths use the same formula as render():
        // round(duration_secs * sample_rate) — f32 rounding matters
        // (0.35f32 * 44100 rounds to 15435, not 15434).
        let cases: Vec<(SfxParams, usize)> = vec![
            (jump(), (0.25f32 * 44100.0).round() as usize),
            (coin(), (0.35f32 * 44100.0).round() as usize),
            (explosion(), (0.8f32 * 44100.0).round() as usize),
            (hit(), (0.15f32 * 44100.0).round() as usize),
        ];
        for (p, expected_len) in cases {
            let samples = render(&p, 44100);
            assert_eq!(
                samples.len(),
                expected_len,
                "{}: wrong sample count",
                p.name
            );
            let level = rms(&samples);
            assert!(level > 0.05, "{}: unexpectedly quiet (RMS {level})", p.name);
            assert!(level <= 1.0, "{}: RMS above unit range", p.name);
            assert!(
                samples.iter().any(|s| s.abs() > 0.1),
                "{}: no audible peak",
                p.name
            );
        }
    }

    #[test]
    fn explosion_is_noisier_than_coin() {
        // Explosion (noise_mix 0.7) must have a higher zero-crossing
        // rate than the pure-sine coin — a real content check, not
        // just "non-silent".
        fn zero_crossings(samples: &[f32]) -> usize {
            samples
                .windows(2)
                .filter(|w| (w[0] < 0.0) != (w[1] < 0.0))
                .count()
        }
        let boom = zero_crossings(&render(&explosion(), 44100));
        let chime = zero_crossings(&render(&coin(), 44100));
        assert!(
            boom > chime * 2,
            "explosion crossings {boom} should dwarf coin {chime}"
        );
    }

    #[test]
    fn jump_pitch_rises() {
        // First 10 ms of the jump should be lower-pitched than the
        // last 10 ms: count zero crossings in each window.
        fn crossings(samples: &[f32]) -> usize {
            samples
                .windows(2)
                .filter(|w| (w[0] < 0.0) != (w[1] < 0.0))
                .count()
        }
        let s = render(&jump(), 44100);
        let first = crossings(&s[..441]);
        let last = crossings(&s[s.len() - 441..]);
        assert!(
            last > first,
            "jump must sweep up: first {first} vs last {last}"
        );
    }
}
