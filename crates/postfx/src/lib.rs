//! STANBEYOND Spark — postfx crate (launch-competitiveness item 28)
//!
//! Post-processing as data: an [`EffectChain`] is an ordered list of
//! dropdown-friendly [`Effect`]s, a [`PostVolume`] is a region carrying
//! its own chain + blend weight, and [`evaluate_frame`] computes —
//! headless, no GPU — the ordered effect list that would apply to a
//! frame plus a brightness estimate. The actual GPU passes (bloom
//! blur, DOF blur, tonemapping…) are the renderer worker's job; see
//! `README.md` for that seam.

use serde::{Deserialize, Serialize};

/// A colour-grading preset (dropdown). Each preset carries a fixed
/// brightness multiplier and warm/cool tint used by the headless
/// brightness estimate; the renderer maps the same preset to its LUT.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorGradePreset {
    /// No grading.
    None,
    /// Warmer highlights, slight lift.
    Warm,
    /// Cooler shadows.
    Cool,
    /// High-contrast black and white.
    Noir,
    /// Saturated, punchy colours.
    Vivid,
    /// Brownish aged-photo tint.
    Sepia,
}

impl Default for ColorGradePreset {
    fn default() -> Self {
        ColorGradePreset::None
    }
}

impl ColorGradePreset {
    /// Dropdown labels in editor order.
    pub fn dropdown_options() -> &'static [&'static str] {
        &["None", "Warm", "Cool", "Noir", "Vivid", "Sepia"]
    }

    /// (brightness multiplier, warm tint 0..1) used by
    /// [`evaluate_frame`]. Kept in sync with the renderer's LUT by
    /// convention — both read this table.
    pub fn factors(self) -> (f32, f32) {
        match self {
            ColorGradePreset::None => (1.0, 0.0),
            ColorGradePreset::Warm => (1.05, 0.35),
            ColorGradePreset::Cool => (0.98, -0.3),
            ColorGradePreset::Noir => (0.85, 0.0),
            ColorGradePreset::Vivid => (1.08, 0.1),
            ColorGradePreset::Sepia => (0.95, 0.5),
        }
    }
}

/// One post-processing effect. Every variant is a dropdown row with
/// slider params; all values are validated on construction
/// ([`Effect::validate`]) and clamped on evaluation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Effect {
    /// Glow above a luminance threshold.
    /// `threshold` 0..1, `strength` 0..2.
    Bloom { threshold: f32, strength: f32 },
    /// Blur away from the focus plane.
    /// `focus_distance` metres (> 0), `aperture` 0..1 (blur amount).
    DepthOfField { focus_distance: f32, aperture: f32 },
    /// Smear along camera motion. `strength` 0..1.
    MotionBlur { strength: f32 },
    /// Darken the frame corners. `intensity` 0..1.
    Vignette { intensity: f32 },
    /// Colour-grade preset (see [`ColorGradePreset`]).
    ColorGrade { preset: ColorGradePreset },
}

fn finite_clamp(value: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback
    }
}

impl Effect {
    /// Stable kind name, used for merging and for the editor dropdown.
    pub fn kind_name(&self) -> &'static str {
        match self {
            Effect::Bloom { .. } => "bloom",
            Effect::DepthOfField { .. } => "depth_of_field",
            Effect::MotionBlur { .. } => "motion_blur",
            Effect::Vignette { .. } => "vignette",
            Effect::ColorGrade { .. } => "color_grade",
        }
    }

    /// Dropdown labels for the effect picker.
    pub fn dropdown_options() -> &'static [&'static str] {
        &[
            "Bloom",
            "Depth of Field",
            "Motion Blur",
            "Vignette",
            "Color Grade",
        ]
    }

    /// Validate parameter ranges. Evaluation clamps instead of
    /// erroring, but project files should be validated on load.
    pub fn validate(&self) -> Result<(), PostfxError> {
        match self {
            Effect::Bloom {
                threshold,
                strength,
            } => {
                if !(0.0..=1.0).contains(threshold) {
                    return Err(PostfxError::OutOfRange("bloom threshold", *threshold));
                }
                if !(0.0..=2.0).contains(strength) {
                    return Err(PostfxError::OutOfRange("bloom strength", *strength));
                }
            }
            Effect::DepthOfField {
                focus_distance,
                aperture,
            } => {
                if !focus_distance.is_finite() || *focus_distance <= 0.0 {
                    return Err(PostfxError::OutOfRange(
                        "dof focus_distance",
                        *focus_distance,
                    ));
                }
                if !(0.0..=1.0).contains(aperture) {
                    return Err(PostfxError::OutOfRange("dof aperture", *aperture));
                }
            }
            Effect::MotionBlur { strength }
            | Effect::Vignette {
                intensity: strength,
            } => {
                if !(0.0..=1.0).contains(strength) {
                    return Err(PostfxError::OutOfRange("strength/intensity", *strength));
                }
            }
            Effect::ColorGrade { .. } => {}
        }
        Ok(())
    }

    /// Clamp params into range (used by evaluation so a hand-edited
    /// project file can never produce a NaN strength).
    pub fn clamped(&self) -> Effect {
        match *self {
            Effect::Bloom {
                threshold,
                strength,
            } => Effect::Bloom {
                threshold: finite_clamp(threshold, 0.0, 1.0, 0.0),
                strength: finite_clamp(strength, 0.0, 2.0, 0.0),
            },
            Effect::DepthOfField {
                focus_distance,
                aperture,
            } => Effect::DepthOfField {
                focus_distance: if focus_distance.is_finite() && focus_distance > 0.0 {
                    focus_distance
                } else {
                    0.1
                },
                aperture: finite_clamp(aperture, 0.0, 1.0, 0.0),
            },
            Effect::MotionBlur { strength } => Effect::MotionBlur {
                strength: finite_clamp(strength, 0.0, 1.0, 0.0),
            },
            Effect::Vignette { intensity } => Effect::Vignette {
                intensity: finite_clamp(intensity, 0.0, 1.0, 0.0),
            },
            Effect::ColorGrade { preset } => Effect::ColorGrade { preset },
        }
    }
}

/// An ordered list of effects. Order is the render order: the
/// renderer applies them in list order, and evaluation preserves it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EffectChain {
    pub effects: Vec<Effect>,
}

impl EffectChain {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, effect: Effect) {
        self.effects.push(effect);
    }

    /// Move the effect at `from` to position `to` (editor drag/drop).
    /// Returns false when either index is out of range.
    pub fn move_effect(&mut self, from: usize, to: usize) -> bool {
        if from >= self.effects.len() || to >= self.effects.len() {
            return false;
        }
        let e = self.effects.remove(from);
        self.effects.insert(to, e);
        true
    }

    pub fn remove(&mut self, index: usize) -> Option<Effect> {
        if index < self.effects.len() {
            Some(self.effects.remove(index))
        } else {
            None
        }
    }

    pub fn validate(&self) -> Result<(), PostfxError> {
        for e in &self.effects {
            e.validate()?;
        }
        Ok(())
    }

    /// A ready-made chain for the editor's preset dropdown.
    pub fn preset(name: &str) -> Option<EffectChain> {
        let chain = match name {
            "cinematic" => EffectChain {
                effects: vec![
                    Effect::Bloom {
                        threshold: 0.8,
                        strength: 0.6,
                    },
                    Effect::Vignette { intensity: 0.35 },
                    Effect::ColorGrade {
                        preset: ColorGradePreset::Warm,
                    },
                ],
            },
            "dreamy" => EffectChain {
                effects: vec![
                    Effect::Bloom {
                        threshold: 0.5,
                        strength: 1.2,
                    },
                    Effect::DepthOfField {
                        focus_distance: 5.0,
                        aperture: 0.5,
                    },
                    Effect::ColorGrade {
                        preset: ColorGradePreset::Cool,
                    },
                ],
            },
            "action" => EffectChain {
                effects: vec![
                    Effect::MotionBlur { strength: 0.5 },
                    Effect::Vignette { intensity: 0.2 },
                    Effect::ColorGrade {
                        preset: ColorGradePreset::Vivid,
                    },
                ],
            },
            "none" => EffectChain::new(),
            _ => return None,
        };
        Some(chain)
    }

    pub fn preset_names() -> &'static [&'static str] {
        &["none", "cinematic", "dreamy", "action"]
    }
}

/// An axis-aligned box region in world space.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Region {
    pub center: [f32; 3],
    pub half_extents: [f32; 3],
}

impl Region {
    pub fn contains(&self, p: [f32; 3]) -> bool {
        (0..3).all(|i| (p[i] - self.center[i]).abs() <= self.half_extents[i])
    }
}

/// A post-processing volume: a region carrying its own effect chain
/// that blends in with `weight` (0 = off, 1 = full) when the camera
/// is inside the region.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PostVolume {
    pub name: String,
    pub region: Region,
    pub chain: EffectChain,
    /// Blend weight 0..1.
    pub weight: f32,
}

impl PostVolume {
    pub fn blend_weight(&self) -> f32 {
        finite_clamp(self.weight, 0.0, 1.0, 0.0)
    }
}

/// Per-frame input to the headless evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FrameStats {
    /// Mean scene luminance 0..1 (from the renderer's histogram).
    pub avg_luminance: f32,
    /// Camera speed in m/s this frame (drives motion-blur gating).
    pub camera_speed: f32,
    /// Distance to the current focus target in metres.
    pub focus_distance: f32,
}

impl Default for FrameStats {
    fn default() -> Self {
        Self {
            avg_luminance: 0.5,
            camera_speed: 0.0,
            focus_distance: 5.0,
        }
    }
}

/// One effect as it will actually be applied this frame, with its
/// effective blend weight.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppliedEffect {
    pub effect: Effect,
    /// 0..1. Global-chain effects are 1.0; volume effects carry the
    /// volume's blend weight (interpolated when several volumes
    /// overlap — see [`evaluate_frame`]).
    pub weight: f32,
}

/// Headless evaluation result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrameEffectReport {
    /// Ordered effect list that would apply, global chain first
    /// (in chain order), then each containing volume's effects in
    /// volume order. Same-kind duplicates are merged: the later
    /// entry's params win and weights combine as
    /// `1 - (1-w1)(1-w2)`.
    pub applied: Vec<AppliedEffect>,
    /// Estimated output brightness multiplier (colour-grade factors
    /// × vignette darkening × bloom lift), for the profiler / editor
    /// preview. 1.0 = unchanged.
    pub estimated_brightness: f32,
}

/// Compute the ordered effect list for a frame, headless.
///
/// * Global-chain effects apply at weight 1.0, in chain order.
/// * A volume applies only when `camera_position` is inside its
///   region; its effects blend in at the volume's weight.
/// * Motion blur is gated: it is dropped when `camera_speed` is
///   below 0.5 m/s (a still camera needs no blur).
/// * Bloom is gated: it is dropped when `avg_luminance` is below the
///   effect's threshold — nothing bright enough to bloom.
/// * DOF focus distance is overridden by `stats.focus_distance`
///   (the camera's actual focus target), keeping the chain's
///   aperture.
pub fn evaluate_frame(
    chain: &EffectChain,
    volumes: &[PostVolume],
    camera_position: [f32; 3],
    stats: FrameStats,
) -> FrameEffectReport {
    let mut applied: Vec<AppliedEffect> = Vec::new();
    let focus_distance = if stats.focus_distance.is_finite() && stats.focus_distance > 0.0 {
        stats.focus_distance
    } else {
        0.1
    };
    let merge = |applied: &mut Vec<AppliedEffect>, effect: Effect, weight: f32| {
        let kind = effect.kind_name();
        if let Some(existing) = applied.iter_mut().find(|a| a.effect.kind_name() == kind) {
            existing.effect = effect;
            existing.weight = 1.0 - (1.0 - existing.weight) * (1.0 - weight);
        } else {
            applied.push(AppliedEffect { effect, weight });
        }
    };

    for effect in &chain.effects {
        let effect = effect.clamped();
        match &effect {
            Effect::MotionBlur { .. }
                if !stats.camera_speed.is_finite() || stats.camera_speed < 0.5 =>
            {
                continue
            }
            Effect::Bloom { threshold, .. }
                if !stats.avg_luminance.is_finite() || stats.avg_luminance < *threshold =>
            {
                continue
            }
            Effect::DepthOfField { aperture, .. } => {
                merge(
                    &mut applied,
                    Effect::DepthOfField {
                        focus_distance,
                        aperture: *aperture,
                    },
                    1.0,
                );
                continue;
            }
            _ => {}
        }
        merge(&mut applied, effect, 1.0);
    }

    for volume in volumes {
        if !volume.region.contains(camera_position) {
            continue;
        }
        let w = volume.blend_weight();
        if w <= 0.0 {
            continue;
        }
        for effect in &volume.chain.effects {
            let effect = effect.clamped();
            match &effect {
                Effect::MotionBlur { .. }
                    if !stats.camera_speed.is_finite() || stats.camera_speed < 0.5 =>
                {
                    continue
                }
                Effect::Bloom { threshold, .. }
                    if !stats.avg_luminance.is_finite() || stats.avg_luminance < *threshold =>
                {
                    continue
                }
                Effect::DepthOfField { aperture, .. } => {
                    merge(
                        &mut applied,
                        Effect::DepthOfField {
                            focus_distance,
                            aperture: *aperture,
                        },
                        w,
                    );
                    continue;
                }
                _ => {}
            }
            merge(&mut applied, effect, w);
        }
    }

    // Brightness estimate: grade factor, vignette darkening
    // (corners only — approximate as intensity * 0.25 of the frame),
    // bloom lift (strength * 0.1 of the above-threshold luminance).
    let mut brightness = 1.0f32;
    for a in &applied {
        match &a.effect {
            Effect::ColorGrade { preset } => {
                let factor = preset.factors().0;
                brightness *= 1.0 + (factor - 1.0) * a.weight;
            }
            Effect::Vignette { intensity } => brightness *= 1.0 - 0.25 * intensity * a.weight,
            Effect::Bloom { strength, .. } => brightness *= 1.0 + 0.1 * strength * a.weight,
            _ => {}
        }
    }
    FrameEffectReport {
        applied,
        estimated_brightness: brightness,
    }
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum PostfxError {
    #[error("postfx parameter {0} out of range: {1}")]
    OutOfRange(&'static str, f32),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cinematic() -> EffectChain {
        EffectChain::preset("cinematic").unwrap()
    }

    #[test]
    fn chain_ordering_is_preserved() {
        let chain = cinematic();
        let report = evaluate_frame(
            &chain,
            &[],
            [0.0, 0.0, 0.0],
            FrameStats {
                avg_luminance: 0.9,
                ..Default::default()
            },
        );
        let kinds: Vec<&str> = report
            .applied
            .iter()
            .map(|a| a.effect.kind_name())
            .collect();
        assert_eq!(kinds, vec!["bloom", "vignette", "color_grade"]);
    }

    #[test]
    fn non_finite_effect_parameters_cannot_poison_frame_evaluation() {
        let chain = EffectChain {
            effects: vec![
                Effect::Bloom {
                    threshold: f32::NAN,
                    strength: f32::NAN,
                },
                Effect::DepthOfField {
                    focus_distance: f32::NAN,
                    aperture: f32::NAN,
                },
                Effect::MotionBlur { strength: f32::NAN },
                Effect::Vignette {
                    intensity: f32::NAN,
                },
            ],
        };
        let report = evaluate_frame(
            &chain,
            &[],
            [0.0; 3],
            FrameStats {
                avg_luminance: 1.0,
                camera_speed: 1.0,
                focus_distance: f32::NAN,
            },
        );
        assert!(report.estimated_brightness.is_finite());
        assert!(report.applied.iter().all(|applied| match &applied.effect {
            Effect::Bloom {
                threshold,
                strength,
            } => {
                threshold.is_finite() && strength.is_finite()
            }
            Effect::DepthOfField {
                focus_distance,
                aperture,
            } => focus_distance.is_finite() && aperture.is_finite(),
            Effect::MotionBlur { strength } => strength.is_finite(),
            Effect::Vignette { intensity } => intensity.is_finite(),
            Effect::ColorGrade { .. } => true,
        }));
    }

    #[test]
    fn move_effect_reorders_the_chain() {
        let mut chain = cinematic();
        assert!(chain.move_effect(2, 0));
        assert_eq!(chain.effects[0].kind_name(), "color_grade");
        assert_eq!(chain.effects[1].kind_name(), "bloom");
        assert!(!chain.move_effect(0, 99));
    }

    #[test]
    fn volume_blend_weights_interpolate() {
        // Global bloom at strength 1.0; a volume adds a vignette at
        // weight 0.5 -> the vignette applies at 0.5, bloom stays 1.0.
        let chain = EffectChain {
            effects: vec![Effect::Bloom {
                threshold: 0.5,
                strength: 1.0,
            }],
        };
        let volume = PostVolume {
            name: "cave".into(),
            region: Region {
                center: [0.0, 0.0, 0.0],
                half_extents: [5.0, 5.0, 5.0],
            },
            chain: EffectChain {
                effects: vec![Effect::Vignette { intensity: 0.8 }],
            },
            weight: 0.5,
        };
        let inside = evaluate_frame(
            &chain,
            &[volume.clone()],
            [0.0, 0.0, 0.0],
            FrameStats {
                avg_luminance: 0.9,
                ..Default::default()
            },
        );
        let vig = inside
            .applied
            .iter()
            .find(|a| a.effect.kind_name() == "vignette")
            .unwrap();
        assert!((vig.weight - 0.5).abs() < 1e-6, "weight {:?}", vig.weight);
        let bloom = inside
            .applied
            .iter()
            .find(|a| a.effect.kind_name() == "bloom")
            .unwrap();
        assert!((bloom.weight - 1.0).abs() < 1e-6);

        // Camera outside the volume: vignette absent entirely.
        let outside = evaluate_frame(
            &chain,
            &[volume],
            [100.0, 0.0, 0.0],
            FrameStats {
                avg_luminance: 0.9,
                ..Default::default()
            },
        );
        assert!(outside
            .applied
            .iter()
            .all(|a| a.effect.kind_name() != "vignette"));

        // Two overlapping volumes with the same effect merge weights:
        // 1 - (1-0.5)(1-0.5) = 0.75.
        let v2 = PostVolume {
            name: "tunnel".into(),
            region: Region {
                center: [0.0, 0.0, 0.0],
                half_extents: [5.0, 5.0, 5.0],
            },
            chain: EffectChain {
                effects: vec![Effect::Vignette { intensity: 0.8 }],
            },
            weight: 0.5,
        };
        let v1 = PostVolume {
            name: "cave".into(),
            region: Region {
                center: [0.0, 0.0, 0.0],
                half_extents: [5.0, 5.0, 5.0],
            },
            chain: EffectChain {
                effects: vec![Effect::Vignette { intensity: 0.8 }],
            },
            weight: 0.5,
        };
        let both = evaluate_frame(
            &EffectChain::new(),
            &[v1, v2],
            [0.0, 0.0, 0.0],
            FrameStats::default(),
        );
        let vig = both
            .applied
            .iter()
            .find(|a| a.effect.kind_name() == "vignette")
            .unwrap();
        assert!(
            (vig.weight - 0.75).abs() < 1e-6,
            "merged weight {:?}",
            vig.weight
        );
    }

    #[test]
    fn nan_volume_weight_cannot_produce_non_finite_applied_weights() {
        let volume = PostVolume {
            name: "nan-weight".into(),
            region: Region {
                center: [0.0, 0.0, 0.0],
                half_extents: [1.0, 1.0, 1.0],
            },
            chain: EffectChain {
                effects: vec![Effect::Vignette { intensity: 0.5 }],
            },
            weight: f32::NAN,
        };
        let report = evaluate_frame(
            &EffectChain::new(),
            &[volume],
            [0.0, 0.0, 0.0],
            FrameStats::default(),
        );

        assert!(report
            .applied
            .iter()
            .all(|applied| applied.weight.is_finite() && (0.0..=1.0).contains(&applied.weight)));
    }

    #[test]
    fn motion_blur_gated_by_camera_speed_and_bloom_by_luminance() {
        let chain = EffectChain {
            effects: vec![
                Effect::MotionBlur { strength: 0.7 },
                Effect::Bloom {
                    threshold: 0.8,
                    strength: 1.0,
                },
            ],
        };
        // Still camera, dim frame: both dropped.
        let still = evaluate_frame(&chain, &[], [0.0, 0.0, 0.0], FrameStats::default());
        assert!(still.applied.is_empty());
        // Fast camera, bright frame: both present.
        let moving = evaluate_frame(
            &chain,
            &[],
            [0.0, 0.0, 0.0],
            FrameStats {
                avg_luminance: 0.9,
                camera_speed: 3.0,
                ..Default::default()
            },
        );
        assert_eq!(moving.applied.len(), 2);
    }

    #[test]
    fn nan_frame_stats_do_not_bypass_motion_blur_or_bloom_gates() {
        let chain = EffectChain {
            effects: vec![
                Effect::MotionBlur { strength: 0.7 },
                Effect::Bloom {
                    threshold: 0.8,
                    strength: 1.0,
                },
            ],
        };
        let report = evaluate_frame(
            &chain,
            &[],
            [0.0; 3],
            FrameStats {
                avg_luminance: f32::NAN,
                camera_speed: f32::NAN,
                ..Default::default()
            },
        );

        assert!(report.applied.is_empty());
    }

    #[test]
    fn dof_focus_follows_frame_stats() {
        let chain = EffectChain {
            effects: vec![Effect::DepthOfField {
                focus_distance: 99.0,
                aperture: 0.4,
            }],
        };
        let report = evaluate_frame(
            &chain,
            &[],
            [0.0, 0.0, 0.0],
            FrameStats {
                focus_distance: 2.5,
                ..Default::default()
            },
        );
        assert_eq!(report.applied.len(), 1);
        assert_eq!(
            report.applied[0].effect,
            Effect::DepthOfField {
                focus_distance: 2.5,
                aperture: 0.4
            }
        );
    }

    #[test]
    fn dof_clamping_preserves_positive_near_field_focus_distance() {
        let effect = Effect::DepthOfField {
            focus_distance: 0.01,
            aperture: 0.4,
        };

        assert_eq!(
            effect.clamped(),
            Effect::DepthOfField {
                focus_distance: 0.01,
                aperture: 0.4,
            }
        );
    }

    #[test]
    fn dof_frame_evaluation_preserves_positive_near_field_focus_distance() {
        let chain = EffectChain {
            effects: vec![Effect::DepthOfField {
                focus_distance: 99.0,
                aperture: 0.4,
            }],
        };
        let report = evaluate_frame(
            &chain,
            &[],
            [0.0, 0.0, 0.0],
            FrameStats {
                focus_distance: 0.01,
                ..Default::default()
            },
        );

        assert_eq!(
            report.applied[0].effect,
            Effect::DepthOfField {
                focus_distance: 0.01,
                aperture: 0.4,
            }
        );
    }

    #[test]
    fn preset_serde_round_trips() {
        for name in EffectChain::preset_names() {
            let chain = EffectChain::preset(name).unwrap();
            chain.validate().unwrap();
            let json = serde_json::to_string(&chain).unwrap();
            let back: EffectChain = serde_json::from_str(&json).unwrap();
            assert_eq!(back, chain, "preset {name} did not round-trip");
        }
        // Individual effect + preset enum round-trips.
        let e = Effect::ColorGrade {
            preset: ColorGradePreset::Noir,
        };
        let json = serde_json::to_string(&e).unwrap();
        assert_eq!(serde_json::from_str::<Effect>(&json).unwrap(), e);
        assert!(EffectChain::preset("not-a-preset").is_none());
    }

    #[test]
    fn validation_rejects_out_of_range_params() {
        assert!(Effect::Bloom {
            threshold: 1.5,
            strength: 1.0
        }
        .validate()
        .is_err());
        assert!(Effect::Vignette { intensity: -0.1 }.validate().is_err());
        assert!(Effect::DepthOfField {
            focus_distance: 0.0,
            aperture: 0.5
        }
        .validate()
        .is_err());
        assert!(Effect::DepthOfField {
            focus_distance: f32::INFINITY,
            aperture: 0.5
        }
        .validate()
        .is_err());
        assert!(Effect::Bloom {
            threshold: 0.5,
            strength: 1.0
        }
        .validate()
        .is_ok());
        // Evaluation clamps instead of erroring (hand-edited files).
        let chain = EffectChain {
            effects: vec![Effect::Vignette { intensity: 5.0 }],
        };
        let report = evaluate_frame(&chain, &[], [0.0, 0.0, 0.0], FrameStats::default());
        assert_eq!(
            report.applied[0].effect,
            Effect::Vignette { intensity: 1.0 }
        );
    }

    #[test]
    fn brightness_estimate_moves_with_grade_and_vignette() {
        let plain = evaluate_frame(
            &EffectChain::new(),
            &[],
            [0.0, 0.0, 0.0],
            FrameStats::default(),
        );
        assert!((plain.estimated_brightness - 1.0).abs() < 1e-6);
        let graded = evaluate_frame(
            &EffectChain {
                effects: vec![
                    Effect::ColorGrade {
                        preset: ColorGradePreset::Noir,
                    },
                    Effect::Vignette { intensity: 1.0 },
                ],
            },
            &[],
            [0.0, 0.0, 0.0],
            FrameStats::default(),
        );
        // Noir 0.85 * vignette (1 - 0.25) = 0.6375.
        assert!(
            (graded.estimated_brightness - 0.6375).abs() < 1e-5,
            "got {}",
            graded.estimated_brightness
        );
    }

    #[test]
    fn volume_color_grade_blend_weight_scales_brightness_estimate() {
        let volume = PostVolume {
            name: "warm-zone".into(),
            region: Region {
                center: [0.0, 0.0, 0.0],
                half_extents: [1.0, 1.0, 1.0],
            },
            chain: EffectChain {
                effects: vec![Effect::ColorGrade {
                    preset: ColorGradePreset::Warm,
                }],
            },
            weight: 0.5,
        };
        let report = evaluate_frame(
            &EffectChain::new(),
            &[volume],
            [0.0, 0.0, 0.0],
            FrameStats::default(),
        );

        assert!((report.applied[0].weight - 0.5).abs() < 1e-6);
        // Warm is 1.05 at full weight; half weight interpolates from neutral 1.0.
        assert!((report.estimated_brightness - 1.025).abs() < 1e-6);
    }
}
