//! Test fakes for `ai-balance`, shared by the session and MCP tests.
//!
//! [`ScriptedRunDriver`] replays canned [`RunMetrics`](crate::RunMetrics)
//! and counts runs (the gating proof). [`CountingApplier`] wraps any
//! applier and counts calls.

use crate::applier::SuggestionApplier;
use crate::session::BalanceRunDriver;
use crate::{ApplyOutcome, BalancingSuggestion, RunMetrics};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// A [`BalanceRunDriver`] that returns canned metrics, one per seed,
/// cycling if more runs are requested than metrics supplied.
#[derive(Debug)]
pub struct ScriptedRunDriver {
    metrics: Vec<RunMetrics>,
    runs: Arc<AtomicUsize>,
}

impl ScriptedRunDriver {
    pub fn new(metrics: Vec<RunMetrics>) -> Self {
        Self {
            metrics,
            runs: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn runs(&self) -> usize {
        self.runs.load(Ordering::SeqCst)
    }

    /// Five hard runs: 4 deaths each, 1 of 5 completed.
    pub fn hard() -> Self {
        Self::new(
            (0..5)
                .map(|i| RunMetrics {
                    seed: i + 1,
                    deaths: 4,
                    damage_taken: 80.0,
                    ticks_to_complete: if i == 0 { Some(3600) } else { None },
                    completed: i == 0,
                    time_seconds: 60.0,
                })
                .collect(),
        )
    }

    /// Five easy runs: 0 deaths, all completed in 10 s.
    pub fn easy() -> Self {
        Self::new(
            (0..5)
                .map(|i| RunMetrics {
                    seed: i + 1,
                    deaths: 0,
                    damage_taken: 0.0,
                    ticks_to_complete: Some(600),
                    completed: true,
                    time_seconds: 10.0,
                })
                .collect(),
        )
    }
}

impl BalanceRunDriver for ScriptedRunDriver {
    fn run_once(&self, seed: u64) -> Result<RunMetrics, String> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        let idx = (seed as usize - 1) % self.metrics.len().max(1);
        let mut m = self.metrics[idx].clone();
        m.seed = seed;
        Ok(m)
    }
}

/// Counts `apply` calls on a wrapped applier.
#[derive(Debug)]
pub struct CountingApplier<A: SuggestionApplier> {
    inner: A,
    calls: Arc<AtomicUsize>,
}

impl<A: SuggestionApplier> CountingApplier<A> {
    pub fn new(inner: A) -> Self {
        Self {
            inner,
            calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl<A: SuggestionApplier> SuggestionApplier for CountingApplier<A> {
    fn apply(&self, suggestion: &BalancingSuggestion) -> Result<ApplyOutcome, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.apply(suggestion)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::applier::InMemoryApplier;
    use crate::session::{
        BalanceError, BalanceReport, BalanceRunDriver, BalanceSession, PlaytestRunDriver,
    };
    use crate::suggest::{BalanceConfig, EnemyStats, TweakKind};
    use ai_playtest::AiAssist;

    fn both_on() -> AiAssist {
        AiAssist {
            ai_enabled: true,
            balance_enabled: true,
            ..AiAssist::default()
        }
    }

    #[test]
    fn disabled_session_runs_nothing() {
        // THE gating proof for item 12: either gate off, zero runs,
        // zero applier calls. (The balancer never calls BYOK at all —
        // there is no interpreter parameter — so zero runs is the
        // whole off-state proof.)
        for cfg in [
            AiAssist {
                ai_enabled: false,
                balance_enabled: true,
                ..AiAssist::default()
            },
            AiAssist {
                ai_enabled: true,
                balance_enabled: false,
                ..AiAssist::default()
            },
            AiAssist::default(),
        ] {
            let runs = ScriptedRunDriver::hard();
            let applier = CountingApplier::new(InMemoryApplier::new());
            let session = BalanceSession::new(&cfg, BalanceConfig::default(), &runs, &applier);
            let err = session
                .run_balance("obj-goblin", "Goblin", EnemyStats::default())
                .unwrap_err();
            assert!(matches!(err, BalanceError::Disabled), "got: {err}");
            assert_eq!(runs.runs(), 0, "disabled pass must run zero levels");
            assert_eq!(applier.calls(), 0, "disabled pass must apply nothing");
        }
    }

    #[test]
    fn session_runs_n_times_and_reports() {
        let cfg = both_on();
        let runs = ScriptedRunDriver::hard();
        let applier = InMemoryApplier::new();
        let session = BalanceSession::new(&cfg, BalanceConfig::default(), &runs, &applier);
        let report = session
            .run_balance("obj-goblin", "Goblin", EnemyStats::default())
            .expect("enabled pass must run");
        assert_eq!(runs.runs(), 5, "default config runs 5 times");
        assert_eq!(report.runs.len(), 5);
        assert_eq!(
            report.runs.iter().map(|r| r.seed).collect::<Vec<_>>(),
            vec![1, 2, 3, 4, 5],
            "seeds are distinct per run"
        );
        assert_eq!(report.suggestions.len(), 3, "hard runs suggest 3 tweaks");
        assert!(report.summary.contains("Played the level 5 time(s)"));
        assert!(report.summary.contains("3 tweak(s) suggested"));
    }

    #[test]
    fn session_rejects_zero_and_excessive_run_counts() {
        let cfg = both_on();
        for count in [0, usize::MAX] {
            let runs = ScriptedRunDriver::hard();
            let applier = InMemoryApplier::new();
            let session = BalanceSession::new(
                &cfg,
                BalanceConfig {
                    runs: count,
                    ..BalanceConfig::default()
                },
                &runs,
                &applier,
            );
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                session.run_balance("obj-goblin", "Goblin", EnemyStats::default())
            }));
            assert!(outcome.is_ok(), "run count {count} must not panic");
            assert!(
                outcome.unwrap().is_err(),
                "run count {count} must be rejected"
            );
            assert_eq!(runs.runs(), 0, "invalid count must start no runs");
        }
    }

    #[test]
    fn apply_accepted_changes_the_right_value() {
        let cfg = both_on();
        let runs = ScriptedRunDriver::hard();
        let applier = InMemoryApplier::new();
        applier.seed("obj-goblin", TweakKind::Health, 100.0);
        let session = BalanceSession::new(&cfg, BalanceConfig::default(), &runs, &applier);
        let mut report = session
            .run_balance("obj-goblin", "Goblin", EnemyStats::default())
            .unwrap();
        report.suggestions[0].accepted = true; // health only
        let outcomes = session.apply_accepted(&report);
        assert_eq!(outcomes.len(), 3);
        assert!(matches!(
            outcomes[0].1,
            Ok(ApplyOutcome::Applied { after: 80.0, .. })
        ));
        assert_eq!(applier.get("obj-goblin", TweakKind::Health), Some(80.0));
        assert_eq!(
            applier.calls(),
            1,
            "only the accepted suggestion is applied"
        );
    }

    #[test]
    fn apply_rejected_changes_nothing() {
        let cfg = both_on();
        let runs = ScriptedRunDriver::hard();
        let applier = CountingApplier::new(InMemoryApplier::new());
        let session = BalanceSession::new(&cfg, BalanceConfig::default(), &runs, &applier);
        let report = session
            .run_balance("obj-goblin", "Goblin", EnemyStats::default())
            .unwrap();
        assert!(report.suggestions.iter().all(|s| !s.accepted));
        let outcomes = session.apply_accepted(&report);
        assert!(outcomes
            .iter()
            .all(|(_, o)| matches!(o, Ok(ApplyOutcome::SkippedRejected))));
        assert_eq!(
            applier.calls(),
            0,
            "rejected suggestions never reach the applier"
        );
    }

    #[test]
    fn apply_accepted_rechecks_both_gates_before_mutation() {
        for cfg in [
            AiAssist {
                ai_enabled: false,
                balance_enabled: true,
                ..AiAssist::default()
            },
            AiAssist {
                ai_enabled: true,
                balance_enabled: false,
                ..AiAssist::default()
            },
        ] {
            let runs = ScriptedRunDriver::hard();
            let applier = CountingApplier::new(InMemoryApplier::new());
            let session = BalanceSession::new(&cfg, BalanceConfig::default(), &runs, &applier);
            let report = BalanceReport {
                target_id: "obj-goblin".to_string(),
                target_name: "Goblin".to_string(),
                runs: Vec::new(),
                suggestions: vec![BalancingSuggestion {
                    target_id: "obj-goblin".to_string(),
                    target_name: "Goblin".to_string(),
                    kind: TweakKind::Health,
                    before: 100.0,
                    after: 80.0,
                    expected_health: None,
                    expected_mass_kg: None,
                    rationale: "too hard".to_string(),
                    accepted: true,
                    mcp_mapping: Some("set_physics enemy_health".to_string()),
                }],
                summary: String::new(),
            };

            let outcomes = session.apply_accepted(&report);
            assert_eq!(outcomes.len(), 1);
            assert!(matches!(
                &outcomes[0].1,
                Err(message) if message.contains("disabled")
            ));
            assert_eq!(applier.calls(), 0, "disabled gates must block mutation");
        }
    }

    #[test]
    fn session_via_playtest_driver_runs_on_balance_gates_only() {
        // The wiring proof at crate level: a real balance pass
        // driven by `PlaytestRunDriver` over a real `McpDriver`
        // runs when ONLY the balance gates are on (master +
        // balance, playtest OFF). Before the `run_for_balance`
        // fix this died inside the driver on the playtest gate,
        // so `run_ai_balance` would have silently needed a third
        // opt-in. Short sessions: 30 ticks, no Player, so every
        // run completes 0/5 — "too hard" — hence 3 suggestions.
        let cfg = AiAssist {
            ai_enabled: true,
            balance_enabled: true,
            max_ticks: 30,
            ..AiAssist::default()
        };
        assert!(!cfg.playtest_on(), "playtest gate must stay off here");
        let state = mcp_server::EngineState::new_shared();
        let driver = ai_playtest::McpDriver::new(state);
        let run_driver = PlaytestRunDriver::new(&cfg, &driver);
        let applier = InMemoryApplier::new();
        let session = BalanceSession::new(&cfg, BalanceConfig::default(), &run_driver, &applier);
        let report = session
            .run_balance("obj-goblin", "Goblin", EnemyStats::default())
            .expect("balance-only gates must run the pass");
        assert_eq!(report.runs.len(), 5);
        assert_eq!(report.suggestions.len(), 3);
        assert!(report.suggestions.iter().all(|s| !s.accepted));
        assert_eq!(applier.calls(), 0, "a run must not apply anything");
    }

    #[test]
    fn session_with_no_runs_configured_still_gates_first() {
        // Even a 0-run config must refuse while disabled, not run 0
        // times and succeed.
        let cfg = AiAssist::default();
        let runs = ScriptedRunDriver::hard();
        let applier = InMemoryApplier::new();
        let session = BalanceSession::new(
            &cfg,
            BalanceConfig {
                runs: 0,
                ..BalanceConfig::default()
            },
            &runs,
            &applier,
        );
        assert!(matches!(
            session
                .run_balance("obj-goblin", "Goblin", EnemyStats::default())
                .unwrap_err(),
            BalanceError::Disabled
        ));
        assert_eq!(runs.runs(), 0);
    }

    /// A level with a Player and a Goal, for the seeded-variation
    /// proof: the runner moves the player toward the goal, so
    /// completion time measures the run.
    fn level_state() -> mcp_server::SharedState {
        use ai_playtest::driver::mcp_call;
        let state = mcp_server::EngineState::new_shared();
        mcp_call(
            &state,
            "create_object",
            serde_json::json!({"id": "obj-player", "name": "Player", "kind": "sprite_2d", "position": [0, 0, 0]}),
        )
        .unwrap();
        mcp_call(
            &state,
            "create_object",
            serde_json::json!({"id": "obj-goal", "name": "Goal", "kind": "sprite_2d", "position": [10, 0, 0]}),
        )
        .unwrap();
        state
    }

    #[test]
    fn balance_runs_with_different_seeds_produce_different_metrics() {
        // THE audit fix (item 3): N runs must actually differ.
        // Each run resets the player to a seed-derived start and
        // jitters the movement policy by the seed, so completion
        // times vary run to run instead of replaying run 1 five
        // times. (The old driver passed the seed only into
        // RunMetrics.seed and never used it.)
        let cfg = AiAssist {
            ai_enabled: true,
            balance_enabled: true,
            ..AiAssist::default()
        };
        let state = level_state();
        let driver = ai_playtest::McpDriver::new(state);
        let run_driver = PlaytestRunDriver::new(&cfg, &driver);
        let applier = InMemoryApplier::new();
        let session = BalanceSession::new(
            &cfg,
            BalanceConfig {
                runs: 5,
                ..BalanceConfig::default()
            },
            &run_driver,
            &applier,
        );
        let report = session
            .run_balance("obj-goblin", "Goblin", EnemyStats::default())
            .expect("enabled pass must run");
        assert_eq!(report.runs.len(), 5);
        assert_eq!(
            report.runs.iter().map(|r| r.seed).collect::<Vec<_>>(),
            vec![1, 2, 3, 4, 5],
            "seeds are distinct per run"
        );
        let completions: std::collections::HashSet<Option<u64>> =
            report.runs.iter().map(|r| r.ticks_to_complete).collect();
        assert!(
            completions.len() >= 2,
            "5 seeded runs must not all complete on the same tick: {:?}",
            report.runs
        );
        let times: std::collections::HashSet<u32> = report
            .runs
            .iter()
            .map(|r| r.time_seconds.to_bits())
            .collect();
        assert!(
            times.len() >= 2,
            "5 seeded runs must not all take the same time: {:?}",
            report.runs
        );
    }

    #[test]
    fn same_seed_reproduces_the_same_run_metrics() {
        // Seeded variation is deterministic, not random: the same
        // seed on two identical fresh levels must give identical
        // metrics, so a balance finding can be replayed.
        let cfg = AiAssist {
            ai_enabled: true,
            balance_enabled: true,
            ..AiAssist::default()
        };
        let run_once = |seed: u64| {
            let state = level_state();
            let driver = ai_playtest::McpDriver::new(state);
            let run_driver = PlaytestRunDriver::new(&cfg, &driver);
            run_driver.run_once(seed).expect("seeded run must succeed")
        };
        assert_eq!(run_once(7), run_once(7), "seed 7 must replay exactly");
        assert_ne!(
            run_once(7),
            run_once(8),
            "different seeds must play differently"
        );
    }
}
