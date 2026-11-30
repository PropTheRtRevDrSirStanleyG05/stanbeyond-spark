//! Test fakes, shared with `ai-balance`'s tests.
//!
//! [`MockInterpreter`] counts every model call (the gating proof).
//! [`ScriptedDriver`] plays a canned script of observations so the
//! runner's deterministic behaviour is testable with no MCP server
//! and no model.

use crate::driver::{DriverSnapshot, PlayDriver, StepInfo};
use crate::interpreter::ModelInterpreter;
use crate::observe::TickObservation;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// A [`ModelInterpreter`] that counts calls and returns a canned
/// reply (or a canned error). The off-state proof is
/// `calls() == 0` after a disabled run.
#[derive(Debug, Clone)]
pub struct MockInterpreter {
    calls: Arc<AtomicUsize>,
    reply: String,
    fail: bool,
}

impl MockInterpreter {
    pub fn new(reply: &str) -> Self {
        Self {
            calls: Arc::new(AtomicUsize::new(0)),
            reply: reply.to_string(),
            fail: false,
        }
    }

    /// A mock that fails every call (proves a model error never
    /// kills the report).
    pub fn failing() -> Self {
        Self {
            calls: Arc::new(AtomicUsize::new(0)),
            reply: String::new(),
            fail: true,
        }
    }

    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl ModelInterpreter for MockInterpreter {
    fn interpret(&self, _prompt: &str) -> Result<String, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fail {
            Err("mock model failure".to_string())
        } else {
            Ok(self.reply.clone())
        }
    }
}

/// A [`PlayDriver`] that replays a script of [`TickObservation`]s.
/// Each `step` advances one script entry; `move_player` records the
/// target but the script decides where the player actually is, so a
/// frozen script really does freeze the player. Call/step counts
/// prove what the runner did and did not touch.
#[derive(Debug)]
pub struct ScriptedDriver {
    script: Vec<TickObservation>,
    index: Mutex<usize>,
    steps: Arc<AtomicUsize>,
    moves: Arc<AtomicUsize>,
    last_move: Mutex<Option<[f32; 3]>>,
}

impl ScriptedDriver {
    pub fn new(script: Vec<TickObservation>) -> Self {
        Self {
            script,
            index: Mutex::new(0),
            steps: Arc::new(AtomicUsize::new(0)),
            moves: Arc::new(AtomicUsize::new(0)),
            last_move: Mutex::new(None),
        }
    }

    /// How many `step` calls the runner made.
    pub fn steps(&self) -> usize {
        self.steps.load(Ordering::SeqCst)
    }

    /// How many `move_player` calls the runner made.
    pub fn moves(&self) -> usize {
        self.moves.load(Ordering::SeqCst)
    }

    pub fn last_move(&self) -> Option<[f32; 3]> {
        *self.last_move.lock().unwrap()
    }

    fn current(&self) -> TickObservation {
        let i = *self.index.lock().unwrap();
        self.script
            .get(i.min(self.script.len().saturating_sub(1)))
            .cloned()
            .unwrap_or(TickObservation {
                tick: i as u64,
                player_pos: Some([0.0, 0.0, 0.0]),
                deaths: 0,
                damage_taken: 0.0,
                objective_progress: 0.0,
                area: "0,0".to_string(),
            })
    }
}

impl PlayDriver for ScriptedDriver {
    fn snapshot(&self) -> Result<DriverSnapshot, String> {
        let obs = self.current();
        Ok(DriverSnapshot {
            tick: obs.tick,
            player_pos: obs.player_pos,
            deaths: obs.deaths,
            damage_taken: obs.damage_taken,
            objective_pos: None,
            object_count: 1,
            live_physics: true,
        })
    }

    fn step(&self, _steps: u64) -> Result<StepInfo, String> {
        self.steps.fetch_add(1, Ordering::SeqCst);
        let mut i = self.index.lock().unwrap();
        if *i + 1 < self.script.len() {
            *i += 1;
        }
        Ok(StepInfo {
            tick: *i as u64,
            live_physics: true,
        })
    }

    fn move_player(&self, target: [f32; 3]) -> Result<(), String> {
        self.moves.fetch_add(1, Ordering::SeqCst);
        *self.last_move.lock().unwrap() = Some(target);
        Ok(())
    }

    fn player_id(&self) -> Option<String> {
        Some("obj-player".to_string())
    }

    fn errors(&self) -> Result<Vec<String>, String> {
        Ok(vec![])
    }
}

/// Build a script: `ticks` observations at a fixed position with
/// flat objective progress (a frozen player).
pub fn frozen_script(ticks: u64, pos: [f32; 3]) -> Vec<TickObservation> {
    (0..ticks)
        .map(|t| TickObservation {
            tick: t,
            player_pos: Some(pos),
            deaths: 0,
            damage_taken: 0.0,
            objective_progress: 0.0,
            area: TickObservation::area_for(pos),
        })
        .collect()
}

/// Build a script: the player walks +x toward a goal, making steady
/// objective progress (a healthy run that completes).
pub fn walking_script(ticks: u64) -> Vec<TickObservation> {
    (0..ticks)
        .map(|t| {
            let x = t as f32 * 0.5;
            TickObservation {
                tick: t,
                player_pos: Some([x, 0.0, 0.0]),
                deaths: 0,
                damage_taken: 0.0,
                objective_progress: (t as f32 / ticks as f32).clamp(0.0, 1.0),
                area: TickObservation::area_for([x, 0.0, 0.0]),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AiAssist;
    use crate::runner::{PlaytestError, PlaytestRunner};

    fn both_on_cfg() -> AiAssist {
        AiAssist {
            ai_enabled: true,
            playtest_enabled: true,
            stall_ticks: 5,
            max_ticks: 30,
            ..AiAssist::default()
        }
    }

    #[test]
    fn disabled_runner_touches_nothing() {
        // THE gating proof: off-state, zero driver steps, zero
        // moves, zero model calls.
        let cfg = AiAssist::default();
        let driver = ScriptedDriver::new(frozen_script(10, [1.0, 0.0, 0.0]));
        let mock = MockInterpreter::new("notes");
        let runner = PlaytestRunner::new(&cfg, &driver);
        let err = runner.run(Some(&mock)).unwrap_err();
        assert!(matches!(err, PlaytestError::Disabled), "got: {err}");
        assert_eq!(driver.steps(), 0, "disabled run must not step the game");
        assert_eq!(driver.moves(), 0, "disabled run must not move the player");
        assert_eq!(mock.calls(), 0, "disabled run must never call the model");
    }

    #[test]
    fn disabled_master_overrides_playtest_flag() {
        let cfg = AiAssist {
            ai_enabled: false,
            playtest_enabled: true,
            ..AiAssist::default()
        };
        let driver = ScriptedDriver::new(frozen_script(10, [1.0, 0.0, 0.0]));
        let mock = MockInterpreter::new("notes");
        let runner = PlaytestRunner::new(&cfg, &driver);
        assert!(matches!(
            runner.run(Some(&mock)).unwrap_err(),
            PlaytestError::Disabled
        ));
        assert_eq!(mock.calls(), 0);
        assert_eq!(driver.steps(), 0);
    }

    #[test]
    fn runner_produces_report_without_a_model() {
        let cfg = both_on_cfg();
        let driver = ScriptedDriver::new(frozen_script(30, [1.0, 0.0, 0.0]));
        let runner = PlaytestRunner::new(&cfg, &driver);
        let report = runner.run(None).expect("model-free run must succeed");
        assert_eq!(report.stuck_points.len(), 1, "frozen player must stall");
        assert_eq!(report.stuck_points[0].position, [1.0, 0.0, 0.0]);
        assert!(!report.completed);
        assert!(report.model_notes.is_none());
        assert!(report.model_error.is_none());
        assert!(report.summary.contains("got stuck once"));
        assert!(driver.steps() > 0, "enabled run must actually step");
    }

    #[test]
    fn runner_consults_model_exactly_once_when_enabled() {
        let cfg = both_on_cfg();
        let driver = ScriptedDriver::new(walking_script(30));
        let mock = MockInterpreter::new("Fix the jump first.");
        let runner = PlaytestRunner::new(&cfg, &driver);
        let report = runner.run(Some(&mock)).expect("run must succeed");
        assert_eq!(mock.calls(), 1, "model consulted exactly once, at the end");
        assert_eq!(report.model_notes.as_deref(), Some("Fix the jump first."));
        assert!(report.model_error.is_none());
    }

    #[test]
    fn runner_model_error_does_not_kill_the_report() {
        let cfg = both_on_cfg();
        let driver = ScriptedDriver::new(frozen_script(30, [2.0, 0.0, 0.0]));
        let mock = MockInterpreter::failing();
        let runner = PlaytestRunner::new(&cfg, &driver);
        let report = runner
            .run(Some(&mock))
            .expect("report must survive a model failure");
        assert_eq!(mock.calls(), 1);
        assert!(report.model_notes.is_none());
        assert_eq!(report.model_error.as_deref(), Some("mock model failure"));
        assert_eq!(report.stuck_points.len(), 1, "deterministic findings stand");
    }

    #[test]
    fn runner_moves_player_toward_objective_when_present() {
        // ScriptedDriver reports no objective, so the runner patrols
        // +x: the last move must be ahead of the start.
        let cfg = both_on_cfg();
        let driver = ScriptedDriver::new(walking_script(10));
        let runner = PlaytestRunner::new(&cfg, &driver);
        let _ = runner.run(None).unwrap();
        let last = driver.last_move().expect("runner must move the player");
        assert!(last[0] > 0.0, "patrol must move +x: {last:?}");
        assert_eq!(driver.moves(), driver.steps());
    }
}
