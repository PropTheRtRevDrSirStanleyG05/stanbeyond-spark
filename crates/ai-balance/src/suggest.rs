//! Deterministic balancing suggestions from repeated-run metrics.
//!
//! No model is involved: [`suggest_from_runs`] is pure arithmetic
//! over [`RunMetrics`]. Thresholds are documented here and tunable
//! through [`BalanceConfig`].

use serde::{Deserialize, Serialize};

/// Metrics from one auto-played run of a level.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunMetrics {
    pub seed: u64,
    pub deaths: u32,
    pub damage_taken: f32,
    pub ticks_to_complete: Option<u64>,
    pub completed: bool,
    /// Seconds of play (ticks at the 1/60 s fixed timestep).
    pub time_seconds: f32,
}

/// The enemy's current tunable stats, as the caller knows them
/// (from the project / editor — the scene itself has no such
/// fields; see the crate docs).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EnemyStats {
    pub health: f32,
    pub speed: f32,
    pub spawn_rate: f32,
}

impl Default for EnemyStats {
    fn default() -> Self {
        Self {
            health: 100.0,
            speed: 5.0,
            spawn_rate: 1.0,
        }
    }
}

/// Which enemy stat a suggestion tweaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TweakKind {
    Health,
    Speed,
    SpawnRate,
}

impl TweakKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            TweakKind::Health => "health",
            TweakKind::Speed => "speed",
            TweakKind::SpawnRate => "spawn_rate",
        }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "health" => Ok(TweakKind::Health),
            "speed" => Ok(TweakKind::Speed),
            "spawn_rate" | "spawnrate" | "spawn-rate" => Ok(TweakKind::SpawnRate),
            other => Err(format!(
                "Unknown tweak kind \"{other}\" (expected health, speed, or spawn_rate)"
            )),
        }
    }
}

/// One balancing suggestion. `accepted` is the checkbox: default
/// `false`, set by the user in the editor; only accepted suggestions
/// are ever applied. `mcp_mapping` names the MCP tool/property the
/// suggestion maps to — all three stats address real `EnemyComponent`
/// fields through `set_physics` (see the crate docs).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BalancingSuggestion {
    pub target_id: String,
    pub target_name: String,
    pub kind: TweakKind,
    pub before: f32,
    pub after: f32,
    /// Live `enemy.health` captured when a Health suggestion is
    /// generated (the compare-and-set baseline for applying it:
    /// apply refuses if the scene's current health moved since the
    /// run). This is separate from `before`, which is the scene
    /// health at run time as well in the normal path — but a
    /// suggestion built by hand (or by an older report) may carry a
    /// `before` that no longer matches the scene, and the baseline
    /// is what the guard checks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_health: Option<f32>,
    /// DEPRECATED — the removed `mass_kg` durability proxy's
    /// baseline. Never set by this crate anymore: health suggestions
    /// guard the real `enemy.health` via `expected_health` (and
    /// fall back to `before`, which IS the run-time scene health).
    /// Kept only so `crates/editor/src/chat.rs` — which reads this
    /// field to build apply args — keeps compiling until the editor
    /// is updated to send `expected_health`. It is always `None` in
    /// reports this crate produces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_mass_kg: Option<f32>,
    pub rationale: String,
    pub accepted: bool,
    pub mcp_mapping: Option<String>,
}

pub(crate) fn validate_suggestion_values(suggestion: &BalancingSuggestion) -> Result<(), String> {
    if !suggestion.before.is_finite() {
        return Err("suggestion before value must be finite".to_string());
    }
    if !suggestion.after.is_finite() {
        return Err("suggestion after value must be finite".to_string());
    }
    let (min, max) = match suggestion.kind {
        TweakKind::Health => (1.0, 10_000.0),
        TweakKind::Speed => (0.1, 50.0),
        TweakKind::SpawnRate => (0.05, 10.0),
    };
    if !(min..=max).contains(&suggestion.after) {
        return Err(format!(
            "{} after value must be between {min} and {max}",
            suggestion.kind.as_str()
        ));
    }
    Ok(())
}

/// Tunables for suggestion generation.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BalanceConfig {
    /// How many auto-play runs make one balance pass (default 5).
    pub runs: usize,
    /// Above this average deaths-per-run the level reads too hard.
    pub hard_deaths_per_run: f32,
    /// Below this completion rate the level reads too hard.
    pub hard_completion_rate: f32,
    /// A clean, completed run faster than this reads too easy.
    pub easy_seconds: f32,
}

impl Default for BalanceConfig {
    fn default() -> Self {
        Self {
            runs: 5,
            hard_deaths_per_run: 2.0,
            hard_completion_rate: 0.5,
            easy_seconds: 20.0,
        }
    }
}

/// Produce suggestions from repeated-run metrics.
///
/// * **Too hard** (average deaths/run above `hard_deaths_per_run`,
///   or completion rate below `hard_completion_rate`): health ×0.8,
///   speed ×0.9, spawn rate ×0.8.
/// * **Too easy** (0 deaths, every run completed, average completed
///   time under `easy_seconds`): health ×1.25, speed ×1.1, spawn
///   rate ×1.2.
/// * Otherwise: no suggestions (the level is about right).
///
/// Every suggestion is clamped to sane bounds (health 1–10000,
/// speed 0.1–50, spawn rate 0.05–10) and starts `accepted: false`.
pub fn suggest_from_runs(
    target_id: &str,
    target_name: &str,
    current: EnemyStats,
    runs: &[RunMetrics],
    config: &BalanceConfig,
) -> Vec<BalancingSuggestion> {
    if runs.is_empty() {
        return vec![];
    }
    let n = runs.len() as f32;
    let avg_deaths = runs.iter().map(|r| u64::from(r.deaths)).sum::<u64>() as f32 / n;
    let completions = runs.iter().filter(|r| r.completed).count() as f32;
    let completion_rate = completions / n;
    let avg_time = {
        let done: Vec<f32> = runs
            .iter()
            .filter(|r| r.completed)
            .map(|r| r.time_seconds)
            .collect();
        if done.is_empty() {
            f32::INFINITY
        } else {
            done.iter().sum::<f32>() / done.len() as f32
        }
    };

    enum Direction {
        Easier,
        Harder,
    }
    let direction = if avg_deaths > config.hard_deaths_per_run
        || completion_rate < config.hard_completion_rate
    {
        Some(Direction::Easier)
    } else if avg_deaths == 0.0 && completion_rate >= 1.0 && avg_time < config.easy_seconds {
        Some(Direction::Harder)
    } else {
        None
    };
    let Some(direction) = direction else {
        return vec![];
    };
    let (h, s, sp, why) = match direction {
        Direction::Easier => (
            0.8f32,
            0.9f32,
            0.8f32,
            format!(
                "too hard: {avg_deaths:.1} deaths/run on average, {completion_rate:.0}% of runs completed"
            ),
        ),
        Direction::Harder => (
            1.25f32,
            1.1f32,
            1.2f32,
            format!(
                "too easy: 0 deaths, every run completed in {avg_time:.1} s on average"
            ),
        ),
    };
    let mk = |kind: TweakKind, before: f32, factor: f32, min: f32, max: f32| {
        let mapping = match kind {
            TweakKind::Health => {
                Some("set_physics enemy_health (real EnemyComponent field)".to_string())
            }
            TweakKind::Speed => {
                Some("set_physics enemy_speed (real EnemyComponent field)".to_string())
            }
            TweakKind::SpawnRate => {
                Some("set_physics enemy_spawn_rate (real EnemyComponent field)".to_string())
            }
        };
        BalancingSuggestion {
            target_id: target_id.to_string(),
            target_name: target_name.to_string(),
            kind,
            before,
            after: (before * factor).clamp(min, max),
            expected_health: None,
            expected_mass_kg: None,
            rationale: why.clone(),
            accepted: false,
            mcp_mapping: mapping,
        }
    };
    vec![
        mk(TweakKind::Health, current.health, h, 1.0, 10_000.0),
        mk(TweakKind::Speed, current.speed, s, 0.1, 50.0),
        mk(TweakKind::SpawnRate, current.spawn_rate, sp, 0.05, 10.0),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hard_runs() -> Vec<RunMetrics> {
        (0..5)
            .map(|i| RunMetrics {
                seed: i,
                deaths: 4,
                damage_taken: 80.0,
                ticks_to_complete: None,
                completed: i == 0, // 20% completion
                time_seconds: 60.0,
            })
            .collect()
    }

    fn easy_runs() -> Vec<RunMetrics> {
        (0..5)
            .map(|i| RunMetrics {
                seed: i,
                deaths: 0,
                damage_taken: 0.0,
                ticks_to_complete: Some(600),
                completed: true,
                time_seconds: 10.0,
            })
            .collect()
    }

    fn fair_runs() -> Vec<RunMetrics> {
        (0..5)
            .map(|i| RunMetrics {
                seed: i,
                deaths: 1,
                damage_taken: 20.0,
                ticks_to_complete: Some(2400),
                completed: true,
                time_seconds: 40.0,
            })
            .collect()
    }

    #[test]
    fn too_hard_runs_reduce_the_enemy() {
        let out = suggest_from_runs(
            "obj-goblin",
            "Goblin",
            EnemyStats::default(),
            &hard_runs(),
            &BalanceConfig::default(),
        );
        assert_eq!(out.len(), 3, "one suggestion per stat");
        let health = &out[0];
        assert_eq!(health.kind, TweakKind::Health);
        assert_eq!(health.before, 100.0);
        assert_eq!(health.after, 80.0);
        assert_eq!(out[1].after, 4.5, "speed 5.0 x 0.9");
        assert_eq!(out[2].after, 0.8, "spawn 1.0 x 0.8");
        assert!(health.rationale.contains("too hard"));
        assert!(health.rationale.contains("4.0 deaths/run"));
    }

    #[test]
    fn too_easy_runs_raise_the_enemy() {
        let out = suggest_from_runs(
            "obj-goblin",
            "Goblin",
            EnemyStats::default(),
            &easy_runs(),
            &BalanceConfig::default(),
        );
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].after, 125.0, "health 100 x 1.25");
        assert_eq!(out[1].after, 5.5, "speed 5.0 x 1.1");
        assert_eq!(out[2].after, 1.2, "spawn 1.0 x 1.2");
        assert!(out[0].rationale.contains("too easy"));
    }

    #[test]
    fn fair_runs_produce_no_suggestions() {
        let out = suggest_from_runs(
            "obj-goblin",
            "Goblin",
            EnemyStats::default(),
            &fair_runs(),
            &BalanceConfig::default(),
        );
        assert!(out.is_empty(), "a fair level needs no tweaks");
    }

    #[test]
    fn suggestions_default_to_unaccepted() {
        let out = suggest_from_runs(
            "obj-goblin",
            "Goblin",
            EnemyStats::default(),
            &hard_runs(),
            &BalanceConfig::default(),
        );
        assert!(out.iter().all(|s| !s.accepted), "checkbox starts unchecked");
    }

    #[test]
    fn suggestions_clamp_to_bounds() {
        let tiny = EnemyStats {
            health: 1.0,
            speed: 0.1,
            spawn_rate: 0.05,
        };
        let out = suggest_from_runs(
            "obj-goblin",
            "Goblin",
            tiny,
            &hard_runs(),
            &BalanceConfig::default(),
        );
        assert_eq!(out[0].after, 1.0, "health never drops below 1");
        assert_eq!(out[1].after, 0.1, "speed never drops below 0.1");
        assert_eq!(out[2].after, 0.05, "spawn never drops below 0.05");
        let huge = EnemyStats {
            health: 9_999.0,
            speed: 49.0,
            spawn_rate: 9.0,
        };
        let out = suggest_from_runs(
            "obj-goblin",
            "Goblin",
            huge,
            &easy_runs(),
            &BalanceConfig::default(),
        );
        assert_eq!(out[0].after, 10_000.0, "health never exceeds 10000");
        assert_eq!(out[1].after, 50.0, "speed never exceeds 50");
        assert_eq!(out[2].after, 10.0, "spawn never exceeds 10");
    }

    #[test]
    fn all_three_stats_are_mcp_addressable_via_real_fields() {
        let out = suggest_from_runs(
            "obj-goblin",
            "Goblin",
            EnemyStats::default(),
            &hard_runs(),
            &BalanceConfig::default(),
        );
        assert_eq!(
            out[0].mcp_mapping.as_deref(),
            Some("set_physics enemy_health (real EnemyComponent field)")
        );
        assert_eq!(
            out[1].mcp_mapping.as_deref(),
            Some("set_physics enemy_speed (real EnemyComponent field)")
        );
        assert_eq!(
            out[2].mcp_mapping.as_deref(),
            Some("set_physics enemy_spawn_rate (real EnemyComponent field)")
        );
    }

    #[test]
    fn empty_runs_produce_nothing() {
        let out = suggest_from_runs(
            "obj-goblin",
            "Goblin",
            EnemyStats::default(),
            &[],
            &BalanceConfig::default(),
        );
        assert!(out.is_empty());
    }

    #[test]
    fn maximum_deaths_across_runs_classify_as_too_hard() {
        let runs = (0..2)
            .map(|seed| RunMetrics {
                seed,
                deaths: u32::MAX,
                damage_taken: 0.0,
                ticks_to_complete: None,
                completed: true,
                time_seconds: 10.0,
            })
            .collect::<Vec<_>>();
        let out = suggest_from_runs(
            "obj-goblin",
            "Goblin",
            EnemyStats::default(),
            &runs,
            &BalanceConfig::default(),
        );
        assert_eq!(out.len(), 3);
        assert!(out[0].rationale.contains("too hard"));
        assert!(out[0].rationale.contains("4294967296.0 deaths/run"));
    }
}
