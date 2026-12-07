//! STANBEYOND Spark — AI playtester (launch-competitiveness item 11).
//!
//! A BYOK model plays the game through the MCP server and reports where it
//! gets stuck, where the game is too hard / too easy, and where the player
//! gets lost. **Optional, opt-in, OFF by default.**
//!
//! # Gating (binding — Stanley 2026-11-27: ALL AI is optional)
//!
//! Everything in this crate is gated on [`AiAssist`] by TWO gates,
//! both default OFF: (1) `ai_enabled`, the general AI master switch,
//! AND (2) `playtest_enabled`, this feature's own toggle. Every entry
//! point checks BOTH, in that order, FIRST:
//!
//! * [`PlaytestRunner::run`] returns [`PlaytestError::Disabled`] before it
//!   touches the driver or the model interpreter when either gate is
//!   off. With either off, no BYOK client is constructed (see
//!   [`interpreter_for`], which returns `None`), no MCP play session
//!   starts, and no network call happens. The tests prove the
//!   off-states with a counting mock interpreter and a counting driver.
//! * The MCP tool surface in [`mcp`] (`run_ai_playtest`) refuses with
//!   a clear `disabled — enable AI, then enable this feature` error
//!   when either gate is off — it never silently runs and never
//!   auto-enables. The host (editor / MCP server wiring) registers
//!   that tool; this crate only defines and gates it.
//! * Nothing runs without an explicit user ask: there is no auto-run
//!   path. A session starts only when the user invokes the tool /
//!   presses the playtest button with both gates on.
//! * The editor / chat shell must wire two checkboxes to this config
//!   (general `AI enabled` + `AI playtester`) and must only construct
//!   a [`ByokInterpreter`] when both are on. See the crate README for
//!   the exact seam.
//!
//! # What the model does — and does not do
//!
//! The observation and the stall / difficulty / lost-player detection are
//! **deterministic code** ([`observe`]), not the model. The BYOK model is
//! consulted only through the existing `byok` crate client, only when
//! enabled, and only to interpret the deterministic findings into
//! plain-language notes ([`ModelInterpreter`]). If the model call fails,
//! the report is still produced — `model_notes` is `None` and
//! `model_error` names the failure. A report never depends on the model.
//!
//! # Driving the game
//!
//! Play goes through the existing MCP server as a library
//! ([`McpDriver`], built on `mcp-server`'s `SharedState` /
//! `handle_request` — the crate is not modified). Tools used:
//! `read_scene`, `run_play_test`, `move_object`, `get_errors`
//! (plus `create_object` / `set_property` only by callers that set a
//! scene up first, never by the runner itself). The runner moves the
//! player with a fixed deterministic policy (toward the `Goal`/`Exit`
//! object when one exists, else a slow +x patrol); it never asks the
//! model where to move.
//!
//! Honest limits (v0.1):
//! * The standalone MCP server's `run_play_test` is SIMULATED unless
//!   the host app injected a real physics stepper, so `live_physics`
//!   is reported on every report and is `false` in the standalone
//!   server. Positions still change, because the runner moves the
//!   player with `move_object`.
//! * Deaths / damage are the play loop's [`engine_core::PlayStats`]
//!   counters, read live by [`McpDriver`] from `read_scene` (see
//!   the `driver` module docs for what counts as a death / damage
//!   and the `record_*` call-site spec for the host play loop).
//!   Reports subtract the first snapshot, so counters from earlier
//!   play in the same session are not attributed to this run.
//!   They are 0 only when the play loop recorded nothing — e.g. the
//!   standalone server's simulated play test, where nothing ever
//!   hits the player. Difficulty verdicts from a live session can
//!   therefore rest on real deaths, including the `TooHard` branch.
//! * Balance runs are SEEDED: each run resets the player to a
//!   seed-derived start ([`driver::PlayDriver::begin_run`]) and
//!   jitters the movement policy by the seed
//!   ([`runner::PlaytestRunner::run_for_balance_seeded`]), so N
//!   runs actually differ. Same seed → same run (reproducible).
//!   The single playtest session (`run`) stays unseeded legacy.
//! * The player is the object named `Player` (case-insensitive); if
//!   there is none, the runner observes without moving anything and
//!   the report notes that no player was found.

pub mod config;
pub mod driver;
pub mod interpreter;
pub mod mcp;
pub mod observe;
pub mod report;
pub mod runner;
pub mod testing;

pub use config::AiAssist;
pub use driver::{DriverSnapshot, McpDriver, PlayDriver, StepInfo, KILL_PLANE_Y};
pub use interpreter::{interpreter_for, ByokInterpreter, ModelInterpreter};
pub use mcp::{playtest_tool_definition, PlaytestTools, DISABLED_MESSAGE};
pub use observe::{
    DifficultyAssessor, DifficultyVerdict, LostDetector, LostSpot, RunSummary, StallDetector,
    StuckPoint, TickObservation,
};
pub use report::PlaytestReport;
pub use runner::{PlaytestError, PlaytestRunner};
