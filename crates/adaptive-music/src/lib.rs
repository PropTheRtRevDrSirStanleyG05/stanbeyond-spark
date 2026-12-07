//! Adaptive music — layers shifting with gameplay state.
//!
//! Music is a list of [`Layer`]s (stems: drums / bass / melody /
//! ambience). Each layer names the gameplay states it plays in — a
//! dropdown multi-select — plus its target volume and its crossfade
//! time. [`Mixer::update`] is headless: given the current gameplay
//! state and a frame delta, it computes per-layer target volumes and
//! interpolates the live volumes toward them, reporting the volumes
//! and the crossfade progress as plain numbers. It plays no audio
//! itself: the sfx crate's mixer (see the seam in README.md) consumes
//! these numbers and sets real stem gains.
//!
//! Priority: layers are evaluated in list order. If two layers share a
//! stem kind, the first one whose condition matches the current state
//! wins; later duplicates are ignored. Put the most specific layer
//! first (e.g. a boss-only drums layer above a combat drums layer).

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum MusicError {
    #[error("music setup invalid: {0}")]
    Invalid(String),
    #[error("serde error: {0}")]
    Serde(#[from] serde_json::Error),
}

/// Gameplay states — one dropdown value in the editor (and in the
/// dialogue/quest system, which is what usually drives the state).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GameplayState {
    Calm,
    Explore,
    Combat,
    Boss,
}

impl GameplayState {
    pub fn all() -> &'static [GameplayState] {
        &[
            GameplayState::Calm,
            GameplayState::Explore,
            GameplayState::Combat,
            GameplayState::Boss,
        ]
    }
}

/// A music stem kind — one dropdown value in the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayerKind {
    Drums,
    Bass,
    Melody,
    Ambience,
}

impl LayerKind {
    pub fn all() -> &'static [LayerKind] {
        &[
            LayerKind::Drums,
            LayerKind::Bass,
            LayerKind::Melody,
            LayerKind::Ambience,
        ]
    }
}

/// One music layer (stem): which states it plays in, how loud, how
/// fast it fades in/out.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Layer {
    pub kind: LayerKind,
    /// States this layer is audible in. Empty = never audible (the
    /// editor forbids saving that; see [`MusicSet::validate`]).
    pub states: Vec<GameplayState>,
    /// Target volume 0.0–1.0 while this layer is active.
    pub target_volume: f32,
    /// Seconds to crossfade from the old volume to the new one.
    pub crossfade_seconds: f32,
}

/// The whole adaptive set: layers in priority order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MusicSet {
    pub name: String,
    pub layers: Vec<Layer>,
}

impl MusicSet {
    /// The default set: calm ambience, exploring melody, combat drums
    /// + bass, boss adds harder drums over the combat bed.
    pub fn default_set() -> MusicSet {
        MusicSet {
            name: "default".into(),
            layers: vec![
                Layer {
                    kind: LayerKind::Drums,
                    states: vec![GameplayState::Boss],
                    target_volume: 0.95,
                    crossfade_seconds: 1.0,
                },
                Layer {
                    kind: LayerKind::Drums,
                    states: vec![GameplayState::Combat],
                    target_volume: 0.8,
                    crossfade_seconds: 1.5,
                },
                Layer {
                    kind: LayerKind::Bass,
                    states: vec![GameplayState::Combat, GameplayState::Boss],
                    target_volume: 0.75,
                    crossfade_seconds: 1.5,
                },
                Layer {
                    kind: LayerKind::Melody,
                    states: vec![GameplayState::Explore, GameplayState::Combat],
                    target_volume: 0.6,
                    crossfade_seconds: 2.0,
                },
                Layer {
                    kind: LayerKind::Ambience,
                    states: vec![GameplayState::Calm, GameplayState::Explore],
                    target_volume: 0.7,
                    crossfade_seconds: 2.5,
                },
            ],
        }
    }

    pub fn validate(&self) -> Result<(), MusicError> {
        if self.layers.is_empty() {
            return Err(MusicError::Invalid(
                "music set needs at least one layer".into(),
            ));
        }
        for (i, layer) in self.layers.iter().enumerate() {
            if layer.states.is_empty() {
                return Err(MusicError::Invalid(format!(
                    "layer {i} ({:?}) has no gameplay states — it would never play",
                    layer.kind
                )));
            }
            if !(0.0..=1.0).contains(&layer.target_volume) {
                return Err(MusicError::Invalid(format!(
                    "layer {i}: target_volume must be 0.0..=1.0, got {}",
                    layer.target_volume
                )));
            }
            if layer.crossfade_seconds < 0.0 || !layer.crossfade_seconds.is_finite() {
                return Err(MusicError::Invalid(format!(
                    "layer {i}: crossfade_seconds must be >= 0, got {}",
                    layer.crossfade_seconds
                )));
            }
        }
        Ok(())
    }

    /// Per-layer target volumes for a state, in priority order: the
    /// first matching layer per stem kind wins; unmatched kinds get 0.0.
    pub fn targets(&self, state: GameplayState) -> HashMap<LayerKind, f32> {
        let mut out: HashMap<LayerKind, f32> = HashMap::new();
        for layer in &self.layers {
            if out.contains_key(&layer.kind) {
                continue; // an earlier layer already claimed this stem
            }
            if layer.states.contains(&state) {
                out.insert(layer.kind, layer.target_volume);
            }
        }
        for kind in LayerKind::all() {
            out.entry(*kind).or_insert(0.0);
        }
        out
    }

    /// The crossfade time that applies to a stem when moving into
    /// `state`: the winning layer's crossfade, or 0.0 if it is silent.
    pub fn crossfade_for(&self, kind: LayerKind, state: GameplayState) -> f32 {
        for layer in &self.layers {
            if layer.kind == kind && layer.states.contains(&state) {
                return layer.crossfade_seconds;
            }
        }
        0.0
    }

    pub fn to_json(&self) -> Result<String, MusicError> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    pub fn from_json(json: &str) -> Result<MusicSet, MusicError> {
        let set: MusicSet = serde_json::from_str(json)?;
        set.validate()?;
        Ok(set)
    }
}

/// What one [`Mixer::update`] reports: live per-stem volumes plus how
/// far the current crossfade has progressed (0.0 = just changed state,
/// 1.0 = settled at the targets).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MixerOutput {
    pub volumes: HashMap<LayerKind, f32>,
    /// 0.0–1.0. 1.0 when no crossfade is in progress.
    pub crossfade_progress: f32,
    pub state: GameplayState,
}

/// Headless mixer runtime. The game loop calls `update` once per frame
/// with the current gameplay state; volumes glide toward the targets
/// linearly over each stem's crossfade time.
#[derive(Debug, Clone)]
pub struct Mixer {
    set: MusicSet,
    volumes: HashMap<LayerKind, f32>,
    /// Volume each stem had when the current crossfade started, so the
    /// glide is exactly linear over the fade time.
    fade_start: HashMap<LayerKind, f32>,
    /// Crossfade time in effect per stem for the current transition:
    /// the incoming layer's time when fading in, the outgoing layer's
    /// time when fading out (so a stem never cuts instantly on exit).
    fade_times: HashMap<LayerKind, f32>,
    current_state: Option<GameplayState>,
    /// Seconds since the last state change.
    time_since_change: f32,
    /// Longest crossfade among stems that are changing, for progress.
    active_crossfade: f32,
}

impl Mixer {
    pub fn new(set: MusicSet) -> Result<Mixer, MusicError> {
        set.validate()?;
        let mut volumes = HashMap::new();
        for kind in LayerKind::all() {
            volumes.insert(*kind, 0.0);
        }
        Ok(Mixer {
            set,
            volumes: volumes.clone(),
            fade_start: volumes.clone(),
            fade_times: volumes,
            current_state: None,
            time_since_change: 0.0,
            active_crossfade: 0.0,
        })
    }

    pub fn volumes(&self) -> &HashMap<LayerKind, f32> {
        &self.volumes
    }

    pub fn state(&self) -> Option<GameplayState> {
        self.current_state
    }

    pub fn update(&mut self, state: GameplayState, dt: f32) -> MixerOutput {
        // Invalid frame deltas must not poison mixer state with NaNs or rewind time.
        let dt = if dt.is_finite() && dt >= 0.0 { dt } else { 0.0 };
        if self.current_state != Some(state) {
            let prev_state = self.current_state;
            self.current_state = Some(state);
            self.time_since_change = 0.0;
            self.fade_start = self.volumes.clone();
            // Longest crossfade among stems whose target changes, using
            // the incoming layer's time for fades-in and the outgoing
            // layer's time for fades-out.
            let targets = self.set.targets(state);
            let mut longest: f32 = 0.0;
            for kind in LayerKind::all() {
                let target = targets[kind];
                let current = self.volumes[kind];
                let fade = if target > 0.0 {
                    self.set.crossfade_for(*kind, state)
                } else if let Some(prev) = prev_state {
                    self.set.crossfade_for(*kind, prev)
                } else {
                    0.0
                };
                self.fade_times.insert(*kind, fade);
                if target != current {
                    longest = longest.max(fade);
                }
            }
            self.active_crossfade = longest;
        }
        self.time_since_change += dt;
        let targets = self.set.targets(state);
        for kind in LayerKind::all() {
            let target = targets[kind];
            let fade = self.fade_times.get(kind).copied().unwrap_or(0.0);
            if fade <= 0.0 {
                self.volumes.insert(*kind, target);
                continue;
            }
            // Exact linear glide from the volume at fade start.
            let start = self.fade_start.get(kind).copied().unwrap_or(0.0);
            let frac = (self.time_since_change / fade).clamp(0.0, 1.0);
            self.volumes.insert(*kind, start + (target - start) * frac);
        }
        let crossfade_progress = if self.active_crossfade > 0.0 {
            (self.time_since_change / self.active_crossfade).clamp(0.0, 1.0)
        } else {
            1.0
        };
        MixerOutput {
            volumes: self.volumes.clone(),
            crossfade_progress,
            state,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combat_raises_drums_and_bass_lowers_ambience() {
        let set = MusicSet::default_set();
        let calm = set.targets(GameplayState::Calm);
        let combat = set.targets(GameplayState::Combat);
        assert_eq!(combat[&LayerKind::Drums], 0.8);
        assert_eq!(combat[&LayerKind::Bass], 0.75);
        assert_eq!(
            combat[&LayerKind::Ambience],
            0.0,
            "ambience must drop in combat"
        );
        assert!(combat[&LayerKind::Drums] > calm[&LayerKind::Drums]);
        assert!(combat[&LayerKind::Bass] > calm[&LayerKind::Bass]);
        assert_eq!(calm[&LayerKind::Ambience], 0.7);
        assert_eq!(calm[&LayerKind::Drums], 0.0);
    }

    #[test]
    fn boss_beats_combat_drums_by_priority() {
        let set = MusicSet::default_set();
        let boss = set.targets(GameplayState::Boss);
        assert_eq!(
            boss[&LayerKind::Drums],
            0.95,
            "boss drums layer is listed first and wins"
        );
        assert_eq!(boss[&LayerKind::Bass], 0.75);
    }

    #[test]
    fn crossfade_interpolates_over_configured_time() {
        let set = MusicSet::default_set();
        let mut mixer = Mixer::new(set).unwrap();
        // Settle in calm first: ambience 0.7, drums 0.
        let mut out = mixer.update(GameplayState::Calm, 0.1);
        for _ in 0..40 {
            out = mixer.update(GameplayState::Calm, 0.1);
        }
        assert!((out.volumes[&LayerKind::Ambience] - 0.7).abs() < 0.01);
        assert_eq!(out.crossfade_progress, 1.0);
        // Switch to combat: drums fade 0 -> 0.8 over 1.5s.
        let out = mixer.update(GameplayState::Combat, 0.75);
        let drums_half = out.volumes[&LayerKind::Drums];
        assert!(
            (drums_half - 0.4).abs() < 0.05,
            "halfway through a 1.5s fade drums should be ~0.4, got {drums_half}"
        );
        assert!(out.crossfade_progress < 1.0, "crossfade still in progress");
        assert!(out.crossfade_progress > 0.0);
        // Finish the fade: drums at target, ambience at 0.
        let mut out = mixer.update(GameplayState::Combat, 0.75);
        for _ in 0..10 {
            out = mixer.update(GameplayState::Combat, 0.5);
        }
        assert!((out.volumes[&LayerKind::Drums] - 0.8).abs() < 0.01);
        assert!((out.volumes[&LayerKind::Ambience]).abs() < 0.01);
        assert_eq!(out.crossfade_progress, 1.0);
    }

    #[test]
    fn small_nonzero_crossfade_delta_still_tracks_progress() {
        let set = MusicSet {
            name: "tiny fade".into(),
            layers: vec![Layer {
                kind: LayerKind::Drums,
                states: vec![GameplayState::Explore],
                target_volume: 0.00005,
                crossfade_seconds: 1.0,
            }],
        };
        let mut mixer = Mixer::new(set).unwrap();

        let halfway = mixer.update(GameplayState::Explore, 0.25);
        let volume = halfway.volumes[&LayerKind::Drums];
        assert!((volume - 0.0000125).abs() < 1e-8);
        assert!((halfway.crossfade_progress - 0.25).abs() < 1e-6);

        let settled = mixer.update(GameplayState::Explore, 0.75);
        assert!((settled.volumes[&LayerKind::Drums] - 0.00005).abs() < 1e-8);
        assert_eq!(settled.crossfade_progress, 1.0);
    }

    #[test]
    fn layer_conditions_evaluate_in_priority_order() {
        // Two melody layers: an explore-only one first, a combat one
        // second. In combat only the second can match; in explore only
        // the first. Swap the order and the explore volume changes.
        let set = MusicSet {
            name: "prio".into(),
            layers: vec![
                Layer {
                    kind: LayerKind::Melody,
                    states: vec![GameplayState::Explore],
                    target_volume: 0.9,
                    crossfade_seconds: 1.0,
                },
                Layer {
                    kind: LayerKind::Melody,
                    states: vec![GameplayState::Explore, GameplayState::Combat],
                    target_volume: 0.3,
                    crossfade_seconds: 1.0,
                },
            ],
        };
        assert_eq!(set.targets(GameplayState::Explore)[&LayerKind::Melody], 0.9);
        assert_eq!(set.targets(GameplayState::Combat)[&LayerKind::Melody], 0.3);

        let swapped = MusicSet {
            name: "prio-swapped".into(),
            layers: vec![
                Layer {
                    kind: LayerKind::Melody,
                    states: vec![GameplayState::Explore, GameplayState::Combat],
                    target_volume: 0.3,
                    crossfade_seconds: 1.0,
                },
                Layer {
                    kind: LayerKind::Melody,
                    states: vec![GameplayState::Explore],
                    target_volume: 0.9,
                    crossfade_seconds: 1.0,
                },
            ],
        };
        assert_eq!(
            swapped.targets(GameplayState::Explore)[&LayerKind::Melody],
            0.3
        );
    }

    #[test]
    fn serde_round_trip() {
        let set = MusicSet::default_set();
        let json = set.to_json().unwrap();
        let back = MusicSet::from_json(&json).unwrap();
        assert_eq!(set, back);
    }

    #[test]
    fn invalid_sets_rejected() {
        let empty = MusicSet {
            name: "empty".into(),
            layers: vec![],
        };
        assert!(empty.validate().is_err());
        let mut set = MusicSet::default_set();
        set.layers[0].states.clear();
        assert!(set.validate().is_err());
        let mut set = MusicSet::default_set();
        set.layers[0].target_volume = 1.5;
        assert!(set.validate().is_err());
        assert!(Mixer::new(set).is_err());
        let invalid_json = r#"{"name":"empty","layers":[]}"#;
        assert!(MusicSet::from_json(invalid_json).is_err());
    }

    #[test]
    fn non_finite_frame_delta_does_not_poison_mixer() {
        for dt in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.1] {
            let mut mixer = Mixer::new(MusicSet::default_set()).unwrap();
            let out = mixer.update(GameplayState::Calm, dt);
            assert!(out.crossfade_progress.is_finite());
            assert!(out.volumes.values().all(|volume| volume.is_finite()));
            assert_eq!(out.volumes[&LayerKind::Ambience], 0.0);
        }
    }
}
