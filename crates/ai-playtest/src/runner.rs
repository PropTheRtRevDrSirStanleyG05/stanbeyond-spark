//! The playtest session runner (item 11).
//!
//! Gating is the first thing [`PlaytestRunner::run`] does: when the
//! feature is off it returns [`PlaytestError::Disabled`] without
//! touching the driver or the interpreter — no MCP session starts,
//! no BYOK call happens. The tests prove this with counting fakes.
//!
//! The session itself is deterministic: each tick it snapshots the
//! scene, records a [`TickObservation`](crate::observe::TickObservation),
//! moves the player one policy step toward the objective (or a slow
//! +x patrol when there is no objective), and steps the game one
//! tick through `run_play_test`. Only after the session ends is the
//! model optionally consulted, once, to interpret the findings.

use crate::config::AiAssist;
use crate::driver::PlayDriver;
use crate::interpreter::ModelInterpreter;
use crate::observe::{
    DifficultyAssessor, LostDetector, RunSummary, StallDetector, TickObservation,
};
use crate::report::PlaytestReport;
use thiserror::Error;

/// Errors from a playtest run. `Disabled` is the gating outcome:
/// the user has not opted in, so nothing ran at all.
#[derive(Debug, Error)]
pub enum PlaytestError {
    #[error("AI playtester is disabled — enable AI, then enable this feature (AiAssist.ai_enabled + playtest_enabled must both be on)")]
    Disabled,
    #[error("play driver failed: {0}")]
    Driver(String),
}

/// Runs one playtest session against a [`PlayDriver`].
pub struct PlaytestRunner<'a, D: PlayDriver> {
    config: &'a AiAssist,
    driver: &'a D,
}

impl<'a, D: PlayDriver> PlaytestRunner<'a, D> {
    pub fn new(config: &'a AiAssist, driver: &'a D) -> Self {
        Self { config, driver }
    }

    /// Run the session. The `interpreter` is consulted at most once,
    /// after the deterministic session, and only when it is `Some`.
    /// Pass `None` for a model-free run: the report is identical
    /// except `model_notes` is `None`.
    pub fn run(
        &self,
        interpreter: Option<&dyn ModelInterpreter>,
    ) -> Result<PlaytestReport, PlaytestError> {
        // ---- GATE FIRST: nothing below runs while the feature is off.
        if !self.config.playtest_on() {
            return Err(PlaytestError::Disabled);
        }
        self.run_session(interpreter, 0)
    }

    /// Run the deterministic session WITHOUT the playtest-gate
    /// check, and never consulting a model.
    ///
    /// For the `ai-balance` crate ONLY (`PlaytestRunDriver`): a
    /// balance pass auto-plays the level through this same
    /// deterministic session, but it is authorized by the BALANCE
    /// gates (`AiAssist::balance_on`), not the playtest gate —
    /// `BalanceSession` / `BalanceTools` check those first, before
    /// any run starts. Without this, a balance pass with only the
    /// balance gates on would die inside the driver on the
    /// playtest gate, and `run_ai_balance` would silently need a
    /// third opt-in nobody asked for. The playtest tool path must
    /// keep using [`PlaytestRunner::run`]: calling this from there
    /// would bypass the playtest opt-in.
    pub fn run_for_balance(&self) -> Result<PlaytestReport, PlaytestError> {
        self.run_session(None, 0)
    }

    /// Like [`PlaytestRunner::run_for_balance`], but for one SEEDED
    /// run of a balance pass: the driver resets the scene to a
    /// seed-derived start ([`crate::driver::PlayDriver::begin_run`])
    /// and the movement policy is jittered by the seed (see
    /// [`seeded_step_multiplier`]), so N runs with different seeds
    /// actually differ instead of replaying one playthrough N
    /// times. Same seed → same run (reproducible). Seed 0 is
    /// unseeded legacy behaviour (exact old policy, no reset).
    pub fn run_for_balance_seeded(&self, seed: u64) -> Result<PlaytestReport, PlaytestError> {
        if seed != 0 {
            self.driver.begin_run(seed);
        }
        self.run_session(None, seed)
    }

    /// The session itself, after gating. Shared by [`PlaytestRunner::run`]
    /// (playtest-gated, optionally model-interpreted) and
    /// [`PlaytestRunner::run_for_balance`] / [`PlaytestRunner::run_for_balance_seeded`]
    /// (balance-gated by the caller, never model-interpreted).
    /// `policy_seed` 0 means the legacy unseeded policy.
    fn run_session(
        &self,
        interpreter: Option<&dyn ModelInterpreter>,
        policy_seed: u64,
    ) -> Result<PlaytestReport, PlaytestError> {
        let mut stall = StallDetector::new(self.config.stall_ticks, self.config.stall_epsilon);
        let mut lost = LostDetector::new();
        let mut stuck_points = Vec::new();
        let mut lost_spots = Vec::new();
        let mut ticks_run = 0u64;
        let mut completed = false;
        let mut ticks_to_complete = None;
        let mut live_physics = false;
        let mut deaths = 0u32;
        let mut damage = 0.0f32;
        let mut initial_dist: Option<f32> = None;
        // PlayStats belong to the live play session and are cumulative
        // across runs. Treat the first snapshot as this run's baseline.
        let mut counter_baseline: Option<(u32, f32)> = None;
        let mut final_step_counters_pending = false;
        // Seeded movement policy: seed 0 is the exact legacy policy
        // (step = move_step, patrol +x); any other seed jitters the
        // step by ±20% and may flip the no-objective patrol
        // direction, so seeded runs genuinely play differently.
        let move_step = if policy_seed == 0 {
            self.config.move_step
        } else {
            self.config.move_step * seeded_step_multiplier(policy_seed)
        };
        let patrol_sign = if policy_seed == 0 {
            1.0
        } else {
            seeded_patrol_sign(policy_seed)
        };

        for _ in 0..self.config.max_ticks {
            let snap = self.driver.snapshot().map_err(PlaytestError::Driver)?;
            ticks_run += 1;
            let baseline = *counter_baseline.get_or_insert((snap.deaths, snap.damage_taken));
            deaths = snap.deaths.saturating_sub(baseline.0);
            damage = (snap.damage_taken - baseline.1).max(0.0);
            final_step_counters_pending = false;

            // Objective progress = 1 - (current distance / initial distance).
            let progress = match (snap.player_pos, snap.objective_pos) {
                (Some(p), Some(g)) => {
                    let d = dist(p, g);
                    let init = *initial_dist.get_or_insert(d);
                    if init <= f32::EPSILON {
                        1.0
                    } else {
                        (1.0 - d / init).clamp(0.0, 1.0)
                    }
                }
                _ => 0.0,
            };
            let obs = TickObservation {
                tick: snap.tick,
                player_pos: snap.player_pos,
                deaths,
                damage_taken: damage,
                objective_progress: progress,
                area: snap
                    .player_pos
                    .map(TickObservation::area_for)
                    .unwrap_or_else(|| "unknown".to_string()),
            };
            if let Some(p) = stall.observe(&obs) {
                stuck_points.push(p);
            }
            if let Some(s) = lost.observe(&obs) {
                lost_spots.push(s);
            }
            if progress >= 0.999 {
                completed = true;
                ticks_to_complete = Some(ticks_run);
                break;
            }

            // Deterministic policy move, then one physics tick.
            if let (Some(p), Some(g)) = (snap.player_pos, snap.objective_pos) {
                let next = step_toward(p, g, move_step);
                // A missing player is not fatal: the session observes
                // without moving. A failed move (e.g. player deleted
                // mid-run) ends the run with the findings so far.
                if self.driver.move_player(next).is_err() {
                    break;
                }
            } else if let Some(p) = snap.player_pos {
                let next = [p[0] + patrol_sign * move_step, p[1], p[2]];
                if self.driver.move_player(next).is_err() {
                    break;
                }
            }
            match self.driver.step(1) {
                Ok(info) => {
                    live_physics = info.live_physics;
                    final_step_counters_pending = true;
                }
                Err(_) => break,
            }
        }

        // The last successful step has no following loop iteration to
        // observe its cumulative counters when the tick cap is reached.
        if final_step_counters_pending {
            let snap = self.driver.snapshot().map_err(PlaytestError::Driver)?;
            let baseline = *counter_baseline.get_or_insert((snap.deaths, snap.damage_taken));
            deaths = snap.deaths.saturating_sub(baseline.0);
            damage = (snap.damage_taken - baseline.1).max(0.0);
        }

        let summary = RunSummary {
            ticks: ticks_run,
            seconds: ticks_run as f64 / 60.0,
            deaths,
            damage_taken: damage,
            completed,
            ticks_to_complete,
            stuck_points: stuck_points.len(),
            lost_spots: lost_spots.len(),
        };
        let (difficulty, evidence) = DifficultyAssessor::assess(&summary);
        let mcp_errors = self.driver.errors().unwrap_or_default();
        let text = PlaytestReport::build_summary(
            completed,
            ticks_to_complete,
            &stuck_points,
            &difficulty,
            &lost_spots,
            deaths,
            live_physics,
        );

        // ---- Model, last and only if supplied. A failure here never
        // kills the report: the deterministic findings stand alone.
        let (model_notes, model_error) = match interpreter {
            Some(interp) => {
                let prompt = model_prompt(&text, &stuck_points, &lost_spots, &evidence);
                match interp.interpret(&prompt) {
                    Ok(notes) => (Some(notes), None),
                    Err(e) => (None, Some(e)),
                }
            }
            None => (None, None),
        };

        Ok(PlaytestReport {
            ticks_run,
            completed,
            ticks_to_complete,
            live_physics,
            stuck_points,
            difficulty,
            difficulty_evidence: evidence,
            lost_spots,
            deaths,
            damage_taken: damage,
            model_notes,
            model_error,
            summary: text,
            mcp_errors,
        })
    }
}

fn model_prompt(
    summary: &str,
    stuck: &[crate::observe::StuckPoint],
    lost: &[crate::observe::LostSpot],
    evidence: &[String],
) -> String {
    let mut p = format!("Playtest findings (deterministic observation, do not invent more):\n{summary}\nEvidence:\n");
    for e in evidence {
        p.push_str(&format!("- {e}\n"));
    }
    for s in stuck {
        p.push_str(&format!(
            "- Stuck at {:?} (area {}) for {} ticks.\n",
            s.position, s.area, s.ticks_stalled
        ));
    }
    for l in lost {
        p.push_str(&format!(
            "- Lost in area {} ({} visits).\n",
            l.area, l.visits
        ));
    }
    p.push_str("In 2-4 plain sentences, tell the designer what to fix first and why.");
    p
}

fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

/// Seeded movement-step multiplier: 0.8–1.2× the configured
/// `move_step`, deterministic per seed (same seed → same
/// multiplier, so a run is reproducible). Derived from the crate's
/// xorshift primitive with a salt distinct from the driver's.
pub(crate) fn seeded_step_multiplier(seed: u64) -> f32 {
    let r = crate::driver::xorshift64star(seed ^ 0x57ED_57ED_0000_0002);
    0.8 + (r % 1000) as f32 / 1000.0 * 0.4
}

/// Seeded no-objective patrol direction: +1.0 or -1.0, deterministic
/// per seed.
pub(crate) fn seeded_patrol_sign(seed: u64) -> f32 {
    let r = crate::driver::xorshift64star(seed ^ 0x57ED_57ED_0000_0003);
    if r % 2 == 0 {
        1.0
    } else {
        -1.0
    }
}

fn step_toward(from: [f32; 3], to: [f32; 3], step: f32) -> [f32; 3] {
    let d = dist(from, to);
    if d <= step || d <= f32::EPSILON {
        return to;
    }
    let t = step / d;
    [
        from[0] + (to[0] - from[0]) * t,
        from[1] + (to[1] - from[1]) * t,
        from[2] + (to[2] - from[2]) * t,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AiAssist;
    use crate::testing::{frozen_script, ScriptedDriver};

    fn runner_for<'a>(
        cfg: &'a AiAssist,
        driver: &'a ScriptedDriver,
    ) -> PlaytestRunner<'a, ScriptedDriver> {
        PlaytestRunner::new(cfg, driver)
    }

    #[test]
    fn run_still_refuses_when_playtest_gate_off() {
        // The playtest tool path keeps its own gate: `run` refuses
        // while playtest_enabled is off, even with the master on.
        let cfg = AiAssist {
            ai_enabled: true,
            playtest_enabled: false,
            max_ticks: 30,
            ..AiAssist::default()
        };
        let driver = ScriptedDriver::new(frozen_script(30, [1.0, 0.0, 0.0]));
        let err = runner_for(&cfg, &driver).run(None).unwrap_err();
        assert!(matches!(err, PlaytestError::Disabled), "got: {err}");
        assert_eq!(driver.steps(), 0, "refused run must not step");
    }

    #[test]
    fn run_for_balance_runs_without_playtest_gate_and_never_models() {
        // The balancer path: master on, playtest gate OFF (the
        // balance gates authorize the auto-play, not this one).
        // The session runs deterministically and never consults a
        // model — there is no interpreter parameter at all.
        let cfg = AiAssist {
            ai_enabled: true,
            playtest_enabled: false,
            balance_enabled: true,
            max_ticks: 30,
            ..AiAssist::default()
        };
        let driver = ScriptedDriver::new(frozen_script(30, [1.0, 0.0, 0.0]));
        let report = runner_for(&cfg, &driver)
            .run_for_balance()
            .expect("balance-authorized session must run");
        assert_eq!(report.ticks_run, 30);
        assert!(report.model_notes.is_none());
        assert!(driver.steps() > 0);
    }

    #[test]
    fn report_uses_per_run_driver_counter_deltas() {
        let cfg = AiAssist {
            ai_enabled: true,
            playtest_enabled: true,
            max_ticks: 3,
            stall_ticks: 30,
            ..AiAssist::default()
        };
        let mut script = frozen_script(3, [1.0, 0.0, 0.0]);
        // Counters already contain earlier play-session activity at
        // the first snapshot; only increases during this run count.
        script[0].deaths = 8;
        script[0].damage_taken = 100.0;
        script[1].deaths = 9;
        script[1].damage_taken = 102.5;
        script[2].deaths = 10;
        script[2].damage_taken = 107.5;
        let driver = ScriptedDriver::new(script);

        let report = runner_for(&cfg, &driver).run(None).unwrap();

        assert_eq!(report.deaths, 2);
        assert_eq!(report.damage_taken, 7.5);
        assert!(
            report.summary.contains("died 2 time(s)"),
            "{}",
            report.summary
        );
    }

    #[test]
    fn report_includes_counters_changed_by_final_successful_step() {
        use crate::driver::{DriverSnapshot, StepInfo};
        use crate::observe::DifficultyVerdict;
        use std::sync::Mutex;

        struct FinalStepDriver {
            snapshot: Mutex<DriverSnapshot>,
        }

        impl PlayDriver for FinalStepDriver {
            fn snapshot(&self) -> Result<DriverSnapshot, String> {
                Ok(self.snapshot.lock().unwrap().clone())
            }

            fn step(&self, steps: u64) -> Result<StepInfo, String> {
                let mut snapshot = self.snapshot.lock().unwrap();
                snapshot.tick += steps;
                snapshot.deaths += 1;
                snapshot.damage_taken += 2.5;
                Ok(StepInfo {
                    tick: snapshot.tick,
                    live_physics: true,
                })
            }

            fn move_player(&self, _target: [f32; 3]) -> Result<(), String> {
                Ok(())
            }

            fn player_id(&self) -> Option<String> {
                None
            }

            fn errors(&self) -> Result<Vec<String>, String> {
                Ok(Vec::new())
            }
        }

        let cfg = AiAssist {
            ai_enabled: true,
            playtest_enabled: true,
            max_ticks: 1,
            ..AiAssist::default()
        };
        let driver = FinalStepDriver {
            snapshot: Mutex::new(DriverSnapshot {
                tick: 0,
                player_pos: Some([0.0, 0.0, 0.0]),
                deaths: 8,
                damage_taken: 100.0,
                objective_pos: None,
                object_count: 1,
                live_physics: true,
            }),
        };

        let report = PlaytestRunner::new(&cfg, &driver).run(None).unwrap();

        assert_eq!(report.deaths, 1);
        assert_eq!(report.damage_taken, 2.5);
        assert_eq!(report.difficulty, DifficultyVerdict::TooHard);
    }

    #[test]
    fn too_hard_branch_is_reachable_from_live_driver_counters() {
        // The audit consequence: DifficultyAssessor's TooHard branch
        // (deaths_per_minute >= 3.0 || deaths >= 10) must be
        // reachable from LIVE driver data, not just a hand-built
        // RunSummary. A scripted driver whose cumulative deaths
        // climb to 12 over a 30-tick session is live data as far as
        // the runner is concerned — and the verdict must be TooHard.
        use crate::observe::DifficultyVerdict;
        let cfg = AiAssist {
            ai_enabled: true,
            playtest_enabled: true,
            max_ticks: 30,
            stall_ticks: 30,
            ..AiAssist::default()
        };
        let mut script = frozen_script(30, [1.0, 0.0, 0.0]);
        for (i, obs) in script.iter_mut().enumerate() {
            obs.deaths = (i as u32).min(12);
            obs.damage_taken = i as f32 * 2.5;
        }
        let driver = ScriptedDriver::new(script);
        let report = runner_for(&cfg, &driver).run(None).unwrap();
        assert_eq!(report.deaths, 12);
        assert_eq!(report.difficulty, DifficultyVerdict::TooHard);
        assert!(report
            .difficulty_evidence
            .iter()
            .any(|e| e.contains("12 death")));
    }

    #[test]
    fn seeded_policy_multipliers_vary_but_stay_in_range() {
        for seed in 1..=20u64 {
            let m = seeded_step_multiplier(seed);
            assert!(
                (0.8..1.2).contains(&m),
                "seed {seed} multiplier out of range: {m}"
            );
            assert_eq!(m, seeded_step_multiplier(seed), "same seed must repeat");
            assert!(matches!(seeded_patrol_sign(seed), 1.0 | -1.0));
        }
        let multipliers: Vec<f32> = (1..=20).map(seeded_step_multiplier).collect();
        let distinct = multipliers
            .iter()
            .map(|m| m.to_bits())
            .collect::<std::collections::HashSet<_>>()
            .len();
        assert!(
            distinct >= 10,
            "20 seeds must give varied multipliers, got {distinct} distinct: {multipliers:?}"
        );
        let signs: std::collections::HashSet<u32> =
            (1..=20).map(|s| seeded_patrol_sign(s).to_bits()).collect();
        assert_eq!(signs.len(), 2, "patrol direction must flip across seeds");
    }

    #[test]
    fn seeded_run_reproduces_the_same_session() {
        // Same seed, same script, same session: the seeded policy
        // must be deterministic, not random per call.
        let cfg = AiAssist {
            ai_enabled: true,
            playtest_enabled: true,
            stall_ticks: 5,
            max_ticks: 30,
            ..AiAssist::default()
        };
        let mk = || {
            let driver = ScriptedDriver::new(frozen_script(30, [1.0, 0.0, 0.0]));
            let runner = PlaytestRunner::new(&cfg, &driver);
            let report = runner.run_for_balance_seeded(7).unwrap();
            (report.ticks_run, report.stuck_points.len(), driver.moves())
        };
        assert_eq!(mk(), mk(), "seed 7 must replay identically");
    }
}
