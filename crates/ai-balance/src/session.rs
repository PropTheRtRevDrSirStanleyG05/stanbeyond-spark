//! The balance session (item 12): N auto-play runs, then suggestions,
//! then checkbox-gated application.
//!
//! Gating is the first thing [`BalanceSession::run_balance`] does:
//! either gate off returns [`BalanceError::Disabled`] before any run
//! starts — no runs, no suggestions, no scene mutation, no BYOK call
//! (the balancer never consults a model at all). The tests prove the
//! off-state with a counting run driver and a counting applier.

use crate::applier::{ApplyOutcome, SuggestionApplier};
use crate::suggest::{
    suggest_from_runs, BalanceConfig, BalancingSuggestion, EnemyStats, RunMetrics,
};
use ai_playtest::{AiAssist, PlayDriver, PlaytestRunner};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Bound run requests so one balance pass cannot reserve unbounded memory or work.
pub const MAX_BALANCE_RUNS: usize = 100;

/// Errors from a balance pass. `Disabled` is the gating outcome.
#[derive(Debug, Error)]
pub enum BalanceError {
    #[error("AI difficulty balancing is disabled — enable AI, then enable this feature (AiAssist.ai_enabled + balance_enabled must both be on)")]
    Disabled,
    #[error("auto-play run failed: {0}")]
    Run(String),
    #[error("AI balance run count must be between 1 and {max}, got {count}")]
    InvalidRunCount { count: usize, max: usize },
}

/// One auto-play run of the level. The host supplies this; the
/// session calls it `runs` times with seeds 1..=runs.
pub trait BalanceRunDriver {
    fn run_once(&self, seed: u64) -> Result<RunMetrics, String>;
}

/// A balance pass report: the runs, the suggestions, and a
/// plain-language summary. Suggestions start `accepted: false`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BalanceReport {
    pub target_id: String,
    pub target_name: String,
    pub runs: Vec<RunMetrics>,
    pub suggestions: Vec<BalancingSuggestion>,
    pub summary: String,
}

impl BalanceReport {
    fn build_summary(
        target_name: &str,
        runs: &[RunMetrics],
        suggestions: &[BalancingSuggestion],
    ) -> String {
        let n = runs.len();
        let deaths: u64 = runs.iter().map(|r| u64::from(r.deaths)).sum();
        let completed = runs.iter().filter(|r| r.completed).count();
        let mut out = format!(
            "Played the level {n} time(s) against {target_name}: {deaths} death(s) in total, {completed}/{n} run(s) completed. "
        );
        if suggestions.is_empty() {
            out.push_str("The difficulty looks about right — no tweaks suggested.");
        } else {
            out.push_str(&format!(
                "{} tweak(s) suggested. Tick the checkbox next to each one you want, then apply — nothing changes until you do.",
                suggestions.len()
            ));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_reports_maximum_deaths_across_runs_without_overflow() {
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
        let summary = BalanceReport::build_summary("Goblin", &runs, &[]);
        assert!(summary.contains("8589934590 death(s) in total"));
    }
}

/// Runs a balance pass: N auto-play runs, deterministic suggestions,
/// checkbox-gated application.
pub struct BalanceSession<'a, R: BalanceRunDriver, A: SuggestionApplier> {
    config: &'a AiAssist,
    balance: BalanceConfig,
    runs: &'a R,
    applier: &'a A,
}

impl<'a, R: BalanceRunDriver, A: SuggestionApplier> BalanceSession<'a, R, A> {
    pub fn new(config: &'a AiAssist, balance: BalanceConfig, runs: &'a R, applier: &'a A) -> Self {
        Self {
            config,
            balance,
            runs,
            applier,
        }
    }

    /// Run the balance pass. GATE FIRST: either gate off refuses
    /// before a single run starts.
    pub fn run_balance(
        &self,
        target_id: &str,
        target_name: &str,
        current: EnemyStats,
    ) -> Result<BalanceReport, BalanceError> {
        if !self.config.balance_on() {
            return Err(BalanceError::Disabled);
        }
        if self.balance.runs == 0 || self.balance.runs > MAX_BALANCE_RUNS {
            return Err(BalanceError::InvalidRunCount {
                count: self.balance.runs,
                max: MAX_BALANCE_RUNS,
            });
        }
        let mut runs = Vec::with_capacity(self.balance.runs);
        for i in 0..self.balance.runs {
            let seed = (i as u64) + 1;
            runs.push(self.runs.run_once(seed).map_err(BalanceError::Run)?);
        }
        let suggestions = suggest_from_runs(target_id, target_name, current, &runs, &self.balance);
        let summary = BalanceReport::build_summary(target_name, &runs, &suggestions);
        Ok(BalanceReport {
            target_id: target_id.to_string(),
            target_name: target_name.to_string(),
            runs,
            suggestions,
            summary,
        })
    }

    /// Apply the accepted suggestions from a report. Rejected
    /// suggestions yield [`ApplyOutcome::SkippedRejected`] and the
    /// applier is never called for them. Accepted suggestions go to
    /// the applier, which may still refuse (`NotAddressable`) when
    /// the stat cannot be set through the MCP server. Both opt-in gates
    /// are checked again here so a stale or externally supplied report
    /// cannot mutate the scene after balancing has been disabled.
    pub fn apply_accepted(
        &self,
        report: &BalanceReport,
    ) -> Vec<(BalancingSuggestion, Result<ApplyOutcome, String>)> {
        let enabled = self.config.balance_on();
        report
            .suggestions
            .iter()
            .map(|s| {
                if !s.accepted {
                    (s.clone(), Ok(ApplyOutcome::SkippedRejected))
                } else if !enabled {
                    (s.clone(), Err(BalanceError::Disabled.to_string()))
                } else {
                    (s.clone(), self.applier.apply(s))
                }
            })
            .collect()
    }
}

/// A [`BalanceRunDriver`] built on the AI playtester: each run is one
/// deterministic playtest session (no model) against a [`PlayDriver`].
/// `RunMetrics` come from the playtest report. The runs are authorized
/// by the BALANCE gates (`BalanceSession` checks `balance_on` first),
/// so each run uses [`PlaytestRunner::run_for_balance_seeded`] — the
/// playtest-gated [`PlaytestRunner::run`] would refuse whenever
/// `playtest_enabled` is off and silently make the balancer need a
/// third opt-in.
///
/// Seeded variation (item 3): the seed reaches the session — the
/// driver resets the player to a seed-derived start and the runner's
/// movement policy is jittered by the seed — so N runs with different
/// seeds actually differ instead of replaying one playthrough N
/// times. Same seed → same run.
pub struct PlaytestRunDriver<'a, D: PlayDriver> {
    config: &'a AiAssist,
    driver: &'a D,
}

impl<'a, D: PlayDriver> PlaytestRunDriver<'a, D> {
    pub fn new(config: &'a AiAssist, driver: &'a D) -> Self {
        Self { config, driver }
    }
}

impl<'a, D: PlayDriver> BalanceRunDriver for PlaytestRunDriver<'a, D> {
    fn run_once(&self, seed: u64) -> Result<RunMetrics, String> {
        let runner = PlaytestRunner::new(self.config, self.driver);
        // `run_for_balance_seeded`, not `run`: the balance gates
        // (checked by `BalanceSession` before any run) authorize
        // this auto-play, not the playtest gate — `run` would refuse
        // whenever `playtest_enabled` is off, silently making the
        // balancer need a third opt-in. No model is ever consulted.
        // The seed is passed through, so each run varies (varied
        // start + jittered policy) instead of replaying run 1.
        let report = runner
            .run_for_balance_seeded(seed)
            .map_err(|e| e.to_string())?;
        Ok(RunMetrics {
            seed,
            deaths: report.deaths,
            damage_taken: report.damage_taken,
            ticks_to_complete: report.ticks_to_complete,
            completed: report.completed,
            time_seconds: report.ticks_run as f32 / 60.0,
        })
    }
}
