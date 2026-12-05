//! STANBEYOND Spark — AI difficulty balancing (launch item 12).
//!
//! The AI plays a level repeatedly and suggests enemy health / speed /
//! spawn-rate tweaks. **Doubly optional, OFF by default.**
//!
//! # Gating (binding — Stanley 2026-11-27: ALL AI is optional)
//!
//! TWO gates, both default OFF, shared with `ai-playtest` via
//! [`ai_playtest::AiAssist`]: (1) `ai_enabled`, the general AI master
//! switch, AND (2) `balance_enabled`, this feature's own toggle.
//! [`BalanceSession::run_balance`] and the MCP tools in [`mcp`]
//! check BOTH, in that order, FIRST: either gate off means no runs,
//! no suggestions, no scene mutation, no BYOK call. The tools refuse
//! with a clear `disabled — enable AI, then enable this feature`
//! error — never silently run, never auto-enable. Nothing runs
//! without an explicit user ask: a balance pass starts only when the
//! user invokes the tool / presses the balance button with both gates
//! on. The editor / chat shell must wire two checkboxes (general
//! `AI enabled` + `AI difficulty balancing`); see the crate README
//! for the exact seam.
//!
//! # Deterministic suggestions, checkbox acceptance
//!
//! Suggestions are produced by deterministic code
//! ([`suggest_from_runs`]) from per-run metrics — never by a model.
//! The balancer does not consult the BYOK model at all in v0.1 (there
//! is no interpreter parameter anywhere in this crate). Each
//! [`BalancingSuggestion`] carries `accepted: bool`, default `false`;
//! [`BalanceSession::apply_accepted`] applies only accepted
//! suggestions and leaves rejected ones untouched (proven by test).
//!
//! # What "apply" does (real fields, no proxy)
//!
//! `engine-core` has real enemy fields now (`GameObject.enemy:
//! EnemyComponent` — health / max_health / speed / spawn_rate /
//! damage), and [`McpApplier`] writes them through `set_physics`:
//!
//! * Health → `set_physics` `enemy_health`, guarded by
//!   `expected_enemy_health` (compare-and-set on the REAL health
//!   value, captured at run time; a suggestion whose `before` no
//!   longer matches the scene is refused as stale).
//! * Speed → `set_physics` `enemy_speed`.
//! * Spawn rate → `set_physics` `enemy_spawn_rate`.
//!
//! Physics `mass_kg` is never touched: a health suggestion changes
//! health, not weight. The before-values come from the target's
//! actual `EnemyComponent` in the scene (see [`mcp`]); a supplied
//! health/speed/spawn_rate that disagrees with the scene is refused
//! as a stale call.
//!
//! # Seeded runs
//!
//! Each run of a balance pass is SEEDED: the driver resets the
//! player to a seed-derived start and the runner's movement policy
//! is jittered by the seed (see [`session::PlaytestRunDriver`]), so
//! N runs actually differ. Same seed → same run (reproducible).

pub mod applier;
pub mod mcp;
pub mod session;
pub mod suggest;
pub mod testing;

pub use ai_playtest::AiAssist;
pub use applier::{ApplyOutcome, InMemoryApplier, McpApplier, SuggestionApplier};
pub use mcp::{
    apply_tool_definition, balance_tool_definition, check_gate, BalanceTools, APPLY_TOOL_NAME,
    DISABLED_MESSAGE, RUN_TOOL_NAME,
};
pub use session::{
    BalanceError, BalanceReport, BalanceRunDriver, BalanceSession, PlaytestRunDriver,
};
pub use suggest::{
    suggest_from_runs, BalanceConfig, BalancingSuggestion, EnemyStats, RunMetrics, TweakKind,
};
