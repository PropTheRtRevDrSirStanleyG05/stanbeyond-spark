//! Deterministic observation: stall / difficulty / lost-player detection.
//!
//! None of this calls a model. A [`TickObservation`] is one tick of
//! play; the detectors below turn a stream of observations into
//! findings, and [`DifficultyAssessor`] turns a [`RunSummary`] into a
//! verdict with evidence strings. The BYOK model only ever sees the
//! findings, never raw control of the game.

use serde::{Deserialize, Serialize};

/// One tick of observed play.
///
/// `deaths` / `damage_taken` are cumulative within the current playtest
/// session. The runner baselines live play-session counters at the first
/// snapshot so earlier gameplay is not attributed to this run. The MCP
/// driver reports 0 for both when the scene has no such counters; scripted
/// / game drivers supply real values.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TickObservation {
    pub tick: u64,
    /// Player position; `None` when the scene has no `Player` object.
    pub player_pos: Option<[f32; 3]>,
    /// Cumulative deaths so far in this playtest session.
    pub deaths: u32,
    /// Cumulative damage taken so far in this playtest session.
    pub damage_taken: f32,
    /// Objective progress 0.0–1.0 (1.0 = reached the goal). Derived
    /// from distance to the goal object when one exists, else 0.0.
    pub objective_progress: f32,
    /// Quantised area the player is in (`"x,y"` grid cell, 2-unit
    /// cells), for lost-player detection.
    pub area: String,
}

impl TickObservation {
    pub fn area_for(pos: [f32; 3]) -> String {
        format!(
            "{},{}",
            (pos[0] / 2.0).floor() as i32,
            (pos[1] / 2.0).floor() as i32
        )
    }
}

/// One recorded stall: the player made no forward progress for
/// `ticks_stalled` ticks at this spot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StuckPoint {
    pub tick: u64,
    pub position: [f32; 3],
    pub area: String,
    pub ticks_stalled: u64,
}

/// Deterministic stall detector: displacement below `epsilon` (or no
/// displacement when epsilon is zero) and no objective progress for
/// `stall_ticks` consecutive ticks is a stall. Emits one [`StuckPoint`]
/// per stall episode and re-arms after nonzero movement reaches the threshold.
#[derive(Debug)]
pub struct StallDetector {
    stall_ticks: u64,
    epsilon: f32,
    quiet_ticks: u64,
    last_pos: Option<[f32; 3]>,
    last_progress: f32,
    in_stall: bool,
    stall_start_tick: u64,
    stall_pos: [f32; 3],
}

impl StallDetector {
    pub fn new(stall_ticks: u64, epsilon: f32) -> Self {
        Self {
            stall_ticks,
            epsilon,
            quiet_ticks: 0,
            last_pos: None,
            last_progress: 0.0,
            in_stall: false,
            stall_start_tick: 0,
            stall_pos: [0.0; 3],
        }
    }

    /// Feed one observation; returns a [`StuckPoint`] the moment a
    /// stall is confirmed (once per episode), else `None`.
    pub fn observe(&mut self, obs: &TickObservation) -> Option<StuckPoint> {
        let Some(pos) = obs.player_pos else {
            return None;
        };
        let moved = match self.last_pos {
            Some(last) => {
                let distance = dist(last, pos);
                distance > 0.0 && distance >= self.epsilon
            }
            None => true, // First sighting is not a stall.
        };
        let progressed = (obs.objective_progress - self.last_progress).abs() >= 1e-6
            && obs.objective_progress > self.last_progress;
        if moved || progressed {
            self.quiet_ticks = 0;
            self.in_stall = false;
        } else {
            self.quiet_ticks += 1;
        }
        self.last_pos = Some(pos);
        self.last_progress = obs.objective_progress;
        if !self.in_stall && self.quiet_ticks >= self.stall_ticks {
            self.in_stall = true;
            self.stall_start_tick = obs.tick;
            self.stall_pos = pos;
            return Some(StuckPoint {
                tick: obs.tick,
                position: pos,
                area: obs.area.clone(),
                ticks_stalled: self.quiet_ticks,
            });
        }
        None
    }
}

/// One spot where the player kept coming back without making
/// objective progress — the "where the player gets lost" signal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LostSpot {
    pub area: String,
    pub visits: u32,
    pub first_tick: u64,
    pub last_tick: u64,
}

/// Deterministic lost-player detector: an area visited 3+ times
/// while objective progress stays flat since the first visit is a
/// lost spot. A visit counts when the area changes into this cell.
#[derive(Debug, Default)]
pub struct LostDetector {
    /// area -> (visits, first_tick, last_tick, initial_progress, progress_changed)
    seen: std::collections::HashMap<String, (u32, u64, u64, f32, bool)>,
    last_area: Option<String>,
    reported: std::collections::HashSet<String>,
}

impl LostDetector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one observation; returns a [`LostSpot`] the moment an
    /// area hits its 3rd visit with no objective progress, once per area.
    pub fn observe(&mut self, obs: &TickObservation) -> Option<LostSpot> {
        let is_new_visit = self.last_area.as_deref() != Some(obs.area.as_str());
        self.last_area = Some(obs.area.clone());
        let entry = self.seen.entry(obs.area.clone()).or_insert((
            0,
            obs.tick,
            obs.tick,
            obs.objective_progress,
            false,
        ));
        if !obs.objective_progress.is_finite() || (obs.objective_progress - entry.3).abs() >= 1e-6 {
            entry.4 = true;
        }
        if !is_new_visit {
            return None; // Still in the same area: not a new visit.
        }
        entry.0 += 1;
        entry.2 = obs.tick;
        if entry.0 >= 3 && !self.reported.contains(&obs.area) && !entry.4 {
            self.reported.insert(obs.area.clone());
            return Some(LostSpot {
                area: obs.area.clone(),
                visits: entry.0,
                first_tick: entry.1,
                last_tick: entry.2,
            });
        }
        None
    }
}

/// Summary of one play session, for difficulty assessment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunSummary {
    pub ticks: u64,
    /// Seconds of play (ticks at the 1/60 s fixed timestep).
    pub seconds: f64,
    pub deaths: u32,
    pub damage_taken: f32,
    pub completed: bool,
    pub ticks_to_complete: Option<u64>,
    pub stuck_points: usize,
    pub lost_spots: usize,
}

/// Difficulty verdict with the evidence behind it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DifficultyVerdict {
    TooHard,
    JustRight,
    TooEasy,
}

impl DifficultyVerdict {
    pub fn as_str(&self) -> &'static str {
        match self {
            DifficultyVerdict::TooHard => "too hard",
            DifficultyVerdict::JustRight => "about right",
            DifficultyVerdict::TooEasy => "too easy",
        }
    }
}

/// Deterministic difficulty assessment from a [`RunSummary`].
///
/// Thresholds (documented, tunable by the caller through the
/// summary, not hidden in the model):
/// * **Too hard** — 3+ deaths per minute of play, or 10+ deaths in
///   the session, or never completed after stalling 3+ times.
/// * **Too easy** — completed with 0 deaths, 0 damage, no stalls and
///   no lost spots, in under 30 s.
/// * Otherwise **just right**.
pub struct DifficultyAssessor;

impl DifficultyAssessor {
    pub fn assess(summary: &RunSummary) -> (DifficultyVerdict, Vec<String>) {
        let mut evidence = Vec::new();
        let minutes = (summary.seconds / 60.0).max(1.0 / 60.0);
        let deaths_per_minute = summary.deaths as f64 / minutes;
        evidence.push(format!(
            "{} death(s) in {:.1} s ({:.1} per minute)",
            summary.deaths, summary.seconds, deaths_per_minute
        ));
        if summary.completed {
            evidence.push(format!(
                "level completed in {} tick(s)",
                summary.ticks_to_complete.unwrap_or(summary.ticks)
            ));
        } else {
            evidence.push("level was not completed".to_string());
        }
        evidence.push(format!(
            "{} stuck point(s), {} lost spot(s)",
            summary.stuck_points, summary.lost_spots
        ));

        if deaths_per_minute >= 3.0 || summary.deaths >= 10 {
            return (DifficultyVerdict::TooHard, evidence);
        }
        if !summary.completed && summary.stuck_points >= 3 {
            return (DifficultyVerdict::TooHard, evidence);
        }
        if summary.completed
            && summary.deaths == 0
            && summary.damage_taken <= 0.0
            && summary.stuck_points == 0
            && summary.lost_spots == 0
            && summary.seconds < 30.0
        {
            return (DifficultyVerdict::TooEasy, evidence);
        }
        (DifficultyVerdict::JustRight, evidence)
    }
}

fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obs(tick: u64, x: f32, progress: f32) -> TickObservation {
        TickObservation {
            tick,
            player_pos: Some([x, 0.0, 0.0]),
            deaths: 0,
            damage_taken: 0.0,
            objective_progress: progress,
            area: TickObservation::area_for([x, 0.0, 0.0]),
        }
    }

    #[test]
    fn stall_detector_flags_no_progress() {
        let mut d = StallDetector::new(5, 0.05);
        let mut found = None;
        for t in 0..10 {
            // Player frozen at x=1.0, no objective progress.
            if let Some(p) = d.observe(&obs(t, 1.0, 0.0)) {
                found = Some(p);
            }
        }
        let p = found.expect("a frozen player must stall");
        assert_eq!(p.position, [1.0, 0.0, 0.0]);
        assert!(p.ticks_stalled >= 5);
    }

    #[test]
    fn stall_detector_zero_epsilon_counts_repeated_stationary_observations() {
        let mut d = StallDetector::new(3, 0.0);
        assert!(d.observe(&obs(0, 1.0, 0.0)).is_none());
        assert!(d.observe(&obs(1, 1.0, 0.0)).is_none());
        assert!(d.observe(&obs(2, 1.0, 0.0)).is_none());
        let stuck = d
            .observe(&obs(3, 1.0, 0.0))
            .expect("repeated stationary observations must stall at zero epsilon");
        assert_eq!(stuck.position, [1.0, 0.0, 0.0]);
        assert_eq!(stuck.ticks_stalled, 3);
    }

    #[test]
    fn stall_detector_counts_exact_epsilon_movement_as_progress() {
        let mut d = StallDetector::new(1, 0.05);
        assert!(d.observe(&obs(0, 0.0, 0.0)).is_none());
        assert!(d.observe(&obs(1, 0.05, 0.0)).is_none());
        let stuck = d
            .observe(&obs(2, 0.05, 0.0))
            .expect("the stationary tick after threshold movement must stall");
        assert_eq!(stuck.tick, 2);
        assert_eq!(stuck.ticks_stalled, 1);
    }

    #[test]
    fn stall_detector_ignores_a_moving_player() {
        let mut d = StallDetector::new(5, 0.05);
        for t in 0..20 {
            assert!(
                d.observe(&obs(t, t as f32 * 0.5, t as f32 * 0.01))
                    .is_none(),
                "a moving player must never stall"
            );
        }
    }

    #[test]
    fn stall_detector_rearms_after_movement() {
        let mut d = StallDetector::new(3, 0.05);
        let mut count = 0;
        for t in 0..5 {
            if d.observe(&obs(t, 1.0, 0.0)).is_some() {
                count += 1;
            }
        }
        assert_eq!(count, 1, "first stall fires once");
        // Player moves away, then freezes somewhere else.
        for t in 5..8 {
            assert!(d.observe(&obs(t, 5.0 + t as f32, 0.1)).is_none());
        }
        for t in 8..13 {
            if d.observe(&obs(t, 9.0, 0.1)).is_some() {
                count += 1;
            }
        }
        assert_eq!(count, 2, "a second freeze is a second stall");
    }

    #[test]
    fn stall_detector_needs_objective_progress_to_count_as_moving() {
        // Player position frozen but objective progress advancing
        // (e.g. a timer / escort) is NOT a stall.
        let mut d = StallDetector::new(3, 0.05);
        for t in 0..10 {
            assert!(
                d.observe(&obs(t, 1.0, t as f32 * 0.05)).is_none(),
                "advancing objective progress is progress"
            );
        }
    }

    #[test]
    fn stall_detector_ignores_missing_player() {
        let mut d = StallDetector::new(3, 0.05);
        let o = TickObservation {
            tick: 0,
            player_pos: None,
            deaths: 0,
            damage_taken: 0.0,
            objective_progress: 0.0,
            area: "0,0".to_string(),
        };
        for _ in 0..10 {
            assert!(d.observe(&o).is_none());
        }
    }

    #[test]
    fn lost_detector_flags_a_revisited_area() {
        let mut d = LostDetector::new();
        // Walk A -> B -> A -> B -> A with no objective progress.
        let areas = ["0,0", "1,0", "0,0", "1,0", "0,0"];
        let mut found = None;
        for (t, area) in areas.iter().enumerate() {
            let o = TickObservation {
                tick: t as u64,
                player_pos: Some([0.0, 0.0, 0.0]),
                deaths: 0,
                damage_taken: 0.0,
                objective_progress: 0.0,
                area: area.to_string(),
            };
            if let Some(spot) = d.observe(&o) {
                found = Some(spot);
            }
        }
        let spot = found.expect("3rd visit to 0,0 must flag lost");
        assert_eq!(spot.area, "0,0");
        assert_eq!(spot.visits, 3);
    }

    #[test]
    fn lost_detector_ignores_single_visits_and_progress() {
        let mut d = LostDetector::new();
        // Revisit an area, but objective progress advanced: not lost.
        let seq = [
            ("0,0", 0.0),
            ("1,0", 0.0),
            ("0,0", 0.5),
            ("1,0", 0.6),
            ("0,0", 0.9),
        ];
        for (t, (area, prog)) in seq.iter().enumerate() {
            let o = TickObservation {
                tick: t as u64,
                player_pos: Some([0.0, 0.0, 0.0]),
                deaths: 0,
                damage_taken: 0.0,
                objective_progress: *prog,
                area: area.to_string(),
            };
            assert!(d.observe(&o).is_none(), "progress means not lost");
        }
    }

    #[test]
    fn lost_detector_does_not_report_after_progress_advances_then_regresses() {
        let mut d = LostDetector::new();
        let seq = [
            ("A", 0.0),
            ("A", 0.5), // Progress within one area must still disqualify it.
            ("B", 0.5),
            ("A", 0.0),
            ("B", 0.5),
            ("A", 0.0),
        ];
        for (tick, (area, progress)) in seq.into_iter().enumerate() {
            let observation = TickObservation {
                tick: tick as u64,
                player_pos: None,
                deaths: 0,
                damage_taken: 0.0,
                objective_progress: progress,
                area: area.to_string(),
            };
            assert!(
                d.observe(&observation).is_none(),
                "a spot must not be reported after objective progress changed"
            );
        }
    }

    #[test]
    fn difficulty_too_hard_from_death_rate() {
        let (v, ev) = DifficultyAssessor::assess(&RunSummary {
            ticks: 600,
            seconds: 10.0,
            deaths: 6,
            damage_taken: 50.0,
            completed: false,
            ticks_to_complete: None,
            stuck_points: 1,
            lost_spots: 0,
        });
        assert_eq!(v, DifficultyVerdict::TooHard);
        assert!(ev.iter().any(|e| e.contains("6 death")));
    }

    #[test]
    fn difficulty_too_hard_from_repeated_stalls_without_completion() {
        let (v, _) = DifficultyAssessor::assess(&RunSummary {
            ticks: 3600,
            seconds: 60.0,
            deaths: 0,
            damage_taken: 0.0,
            completed: false,
            ticks_to_complete: None,
            stuck_points: 4,
            lost_spots: 2,
        });
        assert_eq!(v, DifficultyVerdict::TooHard);
    }

    #[test]
    fn difficulty_too_easy_from_clean_fast_completion() {
        let (v, _) = DifficultyAssessor::assess(&RunSummary {
            ticks: 900,
            seconds: 15.0,
            deaths: 0,
            damage_taken: 0.0,
            completed: true,
            ticks_to_complete: Some(900),
            stuck_points: 0,
            lost_spots: 0,
        });
        assert_eq!(v, DifficultyVerdict::TooEasy);
    }

    #[test]
    fn difficulty_just_right_in_the_middle() {
        let (v, _) = DifficultyAssessor::assess(&RunSummary {
            ticks: 2400,
            seconds: 40.0,
            deaths: 1,
            damage_taken: 20.0,
            completed: true,
            ticks_to_complete: Some(2400),
            stuck_points: 1,
            lost_spots: 0,
        });
        assert_eq!(v, DifficultyVerdict::JustRight);
    }
}
