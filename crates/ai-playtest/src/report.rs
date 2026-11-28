//! The structured playtest report (item 11 output).

use crate::observe::{DifficultyVerdict, LostSpot, StuckPoint};
use serde::{Deserialize, Serialize};

/// Everything one playtest session found, in plain data.
///
/// * `difficulty` + `difficulty_evidence` are deterministic
///   (see [`crate::observe::DifficultyAssessor`]).
/// * `model_notes` is present only when a BYOK model was consulted
///   and answered; `model_error` names the failure when it was
///   consulted and failed. Both are `None` when no model was used —
///   the report never depends on the model.
/// * `live_physics` is `false` when the MCP server ran the simulated
///   play test (no real physics stepper injected); `deaths` is 0 in
///   that case too unless the driver supplied real counters.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaytestReport {
    pub ticks_run: u64,
    pub completed: bool,
    pub ticks_to_complete: Option<u64>,
    pub live_physics: bool,
    pub stuck_points: Vec<StuckPoint>,
    pub difficulty: DifficultyVerdict,
    pub difficulty_evidence: Vec<String>,
    pub lost_spots: Vec<LostSpot>,
    pub deaths: u32,
    pub damage_taken: f32,
    pub model_notes: Option<String>,
    pub model_error: Option<String>,
    pub summary: String,
    /// Tool-call failures the MCP server logged during the session.
    pub mcp_errors: Vec<String>,
}

impl PlaytestReport {
    /// Plain-language summary, built from the deterministic findings
    /// (never from the model). The shell shows this in the editor.
    pub fn build_summary(
        completed: bool,
        ticks_to_complete: Option<u64>,
        stuck_points: &[StuckPoint],
        difficulty: &DifficultyVerdict,
        lost_spots: &[LostSpot],
        deaths: u32,
        live_physics: bool,
    ) -> String {
        let mut out = String::new();
        if completed {
            out.push_str(&format!(
                "The playtester finished the level in {} tick(s) ({} s at 60 ticks/s). ",
                ticks_to_complete.unwrap_or(0),
                ticks_to_complete.unwrap_or(0) as f64 / 60.0
            ));
        } else {
            out.push_str("The playtester did not finish the level. ");
        }
        out.push_str(&format!("Difficulty looks {}. ", difficulty.as_str()));
        if deaths > 0 {
            out.push_str(&format!("It died {deaths} time(s). "));
        }
        match stuck_points.len() {
            0 => out.push_str("It never got stuck. "),
            1 => out.push_str(&format!(
                "It got stuck once, at position {:?} (area {}). ",
                stuck_points[0].position, stuck_points[0].area
            )),
            n => out.push_str(&format!("It got stuck {n} times. ")),
        }
        match lost_spots.len() {
            0 => out.push_str("It never seemed lost. "),
            1 => out.push_str(&format!(
                "It kept coming back to area {} without making progress — the player may get lost there. ",
                lost_spots[0].area
            )),
            n => out.push_str(&format!(
                "It kept revisiting {n} areas without making progress — the player may get lost there. "
            )),
        }
        if !live_physics {
            out.push_str("Note: this run used the MCP server's simulated play test, not live physics, so movement came from the playtester's own moves.");
        }
        out.trim_end().to_string()
    }
}
