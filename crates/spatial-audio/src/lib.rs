//! STANBEYOND Spark — spatial-audio crate (launch-competitiveness
//! item 31)
//!
//! 3D positional sound as pure functions over plain data:
//!
//! * [`Listener`] + [`SoundSource`] + [`FalloffCurve`] (dropdown
//!   enums: linear / inverse / exponential) -> per-source volume and
//!   stereo pan via [`source_mix`].
//! * [`ReverbZone`] — a volume + reverb params; [`reverb_for`] finds
//!   the zone a source sits in, [`apply_reverb`] splits dry/wet.
//!
//! No audio device, no samples: this crate computes the mix the
//! audio backend (or the SFX mixer) applies. See `README.md` for
//! the seam.

use serde::{Deserialize, Serialize};

/// A 3-component vector (world space).
pub type Vec3 = [f32; 3];

fn sub(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot(a: Vec3, b: Vec3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: Vec3, b: Vec3) -> Vec3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn length(a: Vec3) -> f32 {
    dot(a, a).sqrt()
}

fn normalize(a: Vec3) -> Vec3 {
    let l = length(a);
    if l < 1e-9 {
        [0.0, 0.0, 0.0]
    } else {
        [a[0] / l, a[1] / l, a[2] / l]
    }
}

/// The listener (usually the camera / player head).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Listener {
    pub position: Vec3,
    /// Direction the listener faces (need not be normalised).
    pub forward: Vec3,
    /// Up direction (need not be normalised).
    pub up: Vec3,
}

impl Default for Listener {
    fn default() -> Self {
        Self { position: [0.0, 0.0, 0.0], forward: [0.0, 0.0, -1.0], up: [0.0, 1.0, 0.0] }
    }
}

impl Listener {
    /// Unit vector pointing to the listener's right.
    pub fn right(&self) -> Vec3 {
        normalize(cross(normalize(self.forward), normalize(self.up)))
    }
}

/// Distance falloff curve (dropdown in the editor / per source).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FalloffCurve {
    /// Linear fade from `reference_distance` (full) to `max_distance`
    /// (silent): `1 - (d - ref) / (max - ref)`.
    Linear,
    /// Inverse: `ref / d` (classic 3D-audio rolloff).
    Inverse,
    /// Inverse-square: `(ref / d)^2` (physically accurate, fast fade).
    Exponential,
}

impl Default for FalloffCurve {
    fn default() -> Self {
        FalloffCurve::Inverse
    }
}

impl FalloffCurve {
    pub fn dropdown_options() -> &'static [&'static str] {
        &["Linear", "Inverse", "Exponential"]
    }

    /// Attenuation 0..1 at `distance` metres. `reference_distance`
    /// is the distance at/below which the sound is at full volume;
    /// `max_distance` caps audibility (only Linear uses it as a
    /// hard cutoff; Inverse/Exponential fade toward 0 and are cut
    /// to exactly 0 beyond it).
    pub fn attenuation(
        self,
        distance: f32,
        reference_distance: f32,
        max_distance: f32,
    ) -> f32 {
        let d = distance.max(0.0);
        let r = reference_distance.max(0.01);
        let m = max_distance.max(r);
        if d <= r {
            return 1.0;
        }
        if d >= m {
            return 0.0;
        }
        match self {
            FalloffCurve::Linear => 1.0 - (d - r) / (m - r),
            FalloffCurve::Inverse => r / d,
            FalloffCurve::Exponential => (r / d) * (r / d),
        }
        .clamp(0.0, 1.0)
    }
}

/// A positioned sound source.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SoundSource {
    pub name: String,
    pub position: Vec3,
    /// Base volume 0..1 before falloff.
    #[serde(default = "default_volume")]
    pub base_volume: f32,
    #[serde(default)]
    pub falloff: FalloffCurve,
    /// Distance (m) at/below which the sound is at full volume.
    #[serde(default = "default_reference_distance")]
    pub reference_distance: f32,
    /// Distance (m) beyond which the sound is silent.
    #[serde(default = "default_max_distance")]
    pub max_distance: f32,
    /// If true, distance does not attenuate (UI/music source).
    #[serde(default)]
    pub omnidirectional: bool,
}

fn default_volume() -> f32 {
    1.0
}
fn default_reference_distance() -> f32 {
    1.0
}
fn default_max_distance() -> f32 {
    50.0
}

impl SoundSource {
    pub fn new(name: impl Into<String>, position: Vec3) -> Self {
        Self {
            name: name.into(),
            position,
            base_volume: 1.0,
            falloff: FalloffCurve::default(),
            reference_distance: 1.0,
            max_distance: 50.0,
            omnidirectional: false,
        }
    }

    pub fn distance_to(&self, listener: &Listener) -> f32 {
        length(sub(self.position, listener.position))
    }
}

/// The computed mix for one source: final volume and stereo pan.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SourceMix {
    /// Final volume 0..1 (base × attenuation).
    pub volume: f32,
    /// Stereo pan -1 (hard left) .. 0 (centre) .. +1 (hard right).
    pub pan: f32,
    /// Distance to the listener in metres.
    pub distance: f32,
}

/// Compute a source's volume and pan for a listener (pure function).
///
/// * Volume = `base_volume × attenuation(distance)`, 0 beyond
///   `max_distance` (or `base_volume` for omnidirectional sources).
/// * Pan = the source direction's component along the listener's
///   right vector: +1 directly right, -1 directly left, 0 dead
///   ahead / behind / overhead. A source at the listener's exact
///   position pans centre.
pub fn source_mix(source: &SoundSource, listener: &Listener) -> SourceMix {
    let to_source = sub(source.position, listener.position);
    let distance = length(to_source);
    let volume = if source.omnidirectional {
        source.base_volume.clamp(0.0, 1.0)
    } else {
        source.base_volume.clamp(0.0, 1.0)
            * source.falloff.attenuation(distance, source.reference_distance, source.max_distance)
    };
    let pan = if distance < 1e-6 {
        0.0
    } else {
        dot(normalize(to_source), listener.right()).clamp(-1.0, 1.0)
    };
    SourceMix { volume, pan, distance }
}

// ----------------------------------------------------------- reverb

/// Reverb parameters for a zone (all sliders in the editor).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ReverbParams {
    /// Decay time in seconds (0.1..10).
    pub decay_seconds: f32,
    /// Wet level 0..1 (how much reverberated signal is mixed in).
    pub wet_level: f32,
}

impl Default for ReverbParams {
    fn default() -> Self {
        Self { decay_seconds: 1.2, wet_level: 0.4 }
    }
}

/// A reverb zone: a box volume carrying reverb params. A source
/// inside the zone gets the zone's reverb; outside, it stays dry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReverbZone {
    pub name: String,
    pub center: Vec3,
    pub half_extents: Vec3,
    pub reverb: ReverbParams,
}

impl ReverbZone {
    pub fn contains(&self, p: Vec3) -> bool {
        (0..3).all(|i| (p[i] - self.center[i]).abs() <= self.half_extents[i])
    }
}

/// The reverb applying to a source position: the first containing
/// zone (zones are checked in list order — the editor orders them,
/// first match wins), or `None` when the source is in no zone.
pub fn reverb_for(source_position: Vec3, zones: &[ReverbZone]) -> Option<&ReverbZone> {
    zones.iter().find(|z| z.contains(source_position))
}

/// Split a source's volume into dry and wet parts under a reverb.
/// `wet = volume × wet_level`, `dry = volume × (1 − wet_level)`.
/// With no zone (`None`), everything is dry.
pub fn apply_reverb(volume: f32, zone: Option<&ReverbZone>) -> (f32, f32) {
    match zone {
        Some(z) => {
            let wet = z.reverb.wet_level.clamp(0.0, 1.0);
            (volume * (1.0 - wet), volume * wet)
        }
        None => (volume, 0.0),
    }
}

/// Convenience: full per-source mix including reverb, for one frame.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpatialMix {
    pub source: SourceMix,
    /// Dry (direct) volume after reverb split.
    pub dry: f32,
    /// Wet (reverberated) volume after reverb split.
    pub wet: f32,
    /// Name of the reverb zone applying, if any.
    pub zone_name: Option<String>,
}

pub fn spatial_mix(
    source: &SoundSource,
    listener: &Listener,
    zones: &[ReverbZone],
) -> SpatialMix {
    let mix = source_mix(source, listener);
    let zone = reverb_for(source.position, zones);
    let (dry, wet) = apply_reverb(mix.volume, zone);
    SpatialMix {
        source: mix,
        dry,
        wet,
        zone_name: zone.map(|z| z.name.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listener() -> Listener {
        Listener::default() // at origin, facing -Z, up +Y
    }

    #[test]
    fn pan_follows_source_position() {
        let l = listener();
        // Directly ahead: centre.
        let ahead = SoundSource::new("a", [0.0, 0.0, -10.0]);
        assert!((source_mix(&ahead, &l).pan - 0.0).abs() < 1e-6);
        // Directly right (+X when facing -Z): hard right.
        let right = SoundSource::new("r", [10.0, 0.0, 0.0]);
        assert!((source_mix(&right, &l).pan - 1.0).abs() < 1e-6);
        // Directly left: hard left.
        let left = SoundSource::new("l", [-10.0, 0.0, 0.0]);
        assert!((source_mix(&left, &l).pan + 1.0).abs() < 1e-6);
        // Behind: centre (no left/right component).
        let behind = SoundSource::new("b", [0.0, 0.0, 10.0]);
        assert!((source_mix(&behind, &l).pan - 0.0).abs() < 1e-6);
        // 45 degrees front-right: pan = sin(45 deg).
        let diag = SoundSource::new("d", [10.0, 0.0, -10.0]);
        let pan = source_mix(&diag, &l).pan;
        assert!((pan - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-5, "pan {pan}");
        // At the listener: centre, full volume.
        let here = SoundSource::new("h", [0.0, 0.0, 0.0]);
        let m = source_mix(&here, &l);
        assert_eq!(m.pan, 0.0);
        assert!((m.volume - 1.0).abs() < 1e-6);
    }

    #[test]
    fn volume_follows_distance_and_falloff() {
        let l = listener();
        // Same distance ahead vs behind: same volume (pan differs,
        // volume does not).
        let ahead = SoundSource::new("a", [0.0, 0.0, -10.0]);
        let behind = SoundSource::new("b", [0.0, 0.0, 10.0]);
        assert!((source_mix(&ahead, &l).volume - source_mix(&behind, &l).volume).abs() < 1e-6);
        // Nearer is louder.
        let near = SoundSource::new("n", [0.0, 0.0, -2.0]);
        assert!(source_mix(&near, &l).volume > source_mix(&ahead, &l).volume);
        // Beyond max distance: silent.
        let far = SoundSource::new("f", [0.0, 0.0, -100.0]);
        assert_eq!(source_mix(&far, &l).volume, 0.0);
        // Base volume scales the result.
        let mut quiet = SoundSource::new("q", [0.0, 0.0, -2.0]);
        quiet.base_volume = 0.5;
        let loud = SoundSource::new("l", [0.0, 0.0, -2.0]);
        assert!((source_mix(&quiet, &l).volume - source_mix(&loud, &l).volume * 0.5).abs() < 1e-6);
        // Omnidirectional ignores distance.
        let mut omni = SoundSource::new("o", [0.0, 0.0, -100.0]);
        omni.omnidirectional = true;
        assert!((source_mix(&omni, &l).volume - 1.0).abs() < 1e-6);
    }

    #[test]
    fn falloff_curves_match_their_formulas_at_sample_distances() {
        // ref = 1 m, max = 11 m.
        let (r, m) = (1.0, 11.0);
        // Linear: 1 - (d-1)/10.
        assert!((FalloffCurve::Linear.attenuation(1.0, r, m) - 1.0).abs() < 1e-6);
        assert!((FalloffCurve::Linear.attenuation(6.0, r, m) - 0.5).abs() < 1e-6);
        assert!((FalloffCurve::Linear.attenuation(11.0, r, m) - 0.0).abs() < 1e-6);
        // Inverse: 1/d.
        assert!((FalloffCurve::Inverse.attenuation(2.0, r, m) - 0.5).abs() < 1e-6);
        assert!((FalloffCurve::Inverse.attenuation(4.0, r, m) - 0.25).abs() < 1e-6);
        assert!((FalloffCurve::Inverse.attenuation(10.0, r, m) - 0.1).abs() < 1e-6);
        // Exponential: 1/d^2.
        assert!((FalloffCurve::Exponential.attenuation(2.0, r, m) - 0.25).abs() < 1e-6);
        assert!((FalloffCurve::Exponential.attenuation(4.0, r, m) - 0.0625).abs() < 1e-6);
        // All three are full volume at/below the reference distance
        // and silent at/beyond max.
        for curve in [FalloffCurve::Linear, FalloffCurve::Inverse, FalloffCurve::Exponential] {
            assert_eq!(curve.attenuation(0.5, r, m), 1.0);
            assert_eq!(curve.attenuation(11.0, r, m), 0.0);
            assert_eq!(curve.attenuation(50.0, r, m), 0.0);
        }
        // Exponential fades fastest, inverse middle, linear slowest
        // at the same mid distance.
        let d = 5.0;
        assert!(FalloffCurve::Exponential.attenuation(d, r, m)
            < FalloffCurve::Inverse.attenuation(d, r, m));
        assert!(FalloffCurve::Inverse.attenuation(d, r, m)
            < FalloffCurve::Linear.attenuation(d, r, m));
    }

    #[test]
    fn reverb_zone_applies_only_inside() {
        let cave = ReverbZone {
            name: "cave".into(),
            center: [0.0, 0.0, -10.0],
            half_extents: [5.0, 5.0, 5.0],
            reverb: ReverbParams { decay_seconds: 2.5, wet_level: 0.6 },
        };
        let zones = [cave];
        // Inside the zone: wet split 60/40.
        let inside = SoundSource::new("s", [0.0, 0.0, -10.0]);
        let mix = spatial_mix(&inside, &listener(), &zones);
        assert_eq!(mix.zone_name.as_deref(), Some("cave"));
        assert!((mix.wet - mix.source.volume * 0.6).abs() < 1e-6);
        assert!((mix.dry - mix.source.volume * 0.4).abs() < 1e-6);
        assert!((mix.dry + mix.wet - mix.source.volume).abs() < 1e-6);
        // Outside the zone: fully dry, no zone name.
        let outside = SoundSource::new("s", [0.0, 0.0, 20.0]);
        let mix = spatial_mix(&outside, &listener(), &zones);
        assert_eq!(mix.zone_name, None);
        assert_eq!(mix.wet, 0.0);
        assert_eq!(mix.dry, mix.source.volume);
        // reverb_for on the boundary counts as inside.
        assert!(reverb_for([5.0, 0.0, -10.0], &zones).is_some());
        assert!(reverb_for([5.01, 0.0, -10.0], &zones).is_none());
        // First matching zone wins when zones overlap.
        let hall = ReverbZone {
            name: "hall".into(),
            center: [0.0, 0.0, -10.0],
            half_extents: [10.0, 10.0, 10.0],
            reverb: ReverbParams { decay_seconds: 1.0, wet_level: 0.2 },
        };
        let both = [zones[0].clone(), hall];
        assert_eq!(reverb_for([0.0, 0.0, -10.0], &both).unwrap().name, "cave");
    }

    #[test]
    fn source_and_zone_serde_round_trips() {
        let s = SoundSource::new("bell", [1.0, 2.0, 3.0]);
        let json = serde_json::to_string(&s).unwrap();
        assert_eq!(serde_json::from_str::<SoundSource>(&json).unwrap(), s);
        let z = ReverbZone {
            name: "cave".into(),
            center: [0.0, 0.0, 0.0],
            half_extents: [5.0, 5.0, 5.0],
            reverb: ReverbParams::default(),
        };
        let json = serde_json::to_string(&z).unwrap();
        assert_eq!(serde_json::from_str::<ReverbZone>(&json).unwrap(), z);
        // Falloff enum serialises as snake_case.
        let json = serde_json::to_string(&FalloffCurve::Exponential).unwrap();
        assert_eq!(json, "\"exponential\"");
    }
}
