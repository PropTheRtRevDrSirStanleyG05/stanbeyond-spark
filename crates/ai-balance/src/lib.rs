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
//! # What "apply" can and cannot do (honest v0.1 limits)
//!
//! `engine-core` has NO health, speed, or spawn-rate fields, so the
//! MCP server cannot set them directly. [`McpApplier`] maps:
//!
//! * Health → `set_physics` `mass_kg` (a durability proxy — heavier
//!   enemies take more to move/kill in the physics sense; it is NOT
//!   true health, and the suggestion says so in `mcp_mapping`).
//! * Speed → NOT addressable via MCP (`set_property` rejects unknown
//!   keys; there is no speed property). Applying returns
//!   [`ApplyOutcome::NotAddressable`] and mutates nothing.
//! * Spawn rate → NOT addressable via MCP (no spawner property in
//!   the scene). Same outcome.
//!
//! The seam the shell / engine-core owner must close is an enemy
//! component with real `health` / `speed` / `spawn_rate` fields
//! (see README). Until then, tests prove application against an
//! in-memory applier (all three kinds) and against the real MCP
//! server (health applies via `mass_kg`; speed/spawn refuse without
//! mutating).

pub mod applier;
pub mod mcp;
pub mod session;
pub mod suggest;
pub mod testing;

pub use ai_playtest::AiAssist;
pub use applier::{ApplyOutcome, InMemoryApplier, McpApplier, SuggestionApplier};
pub use mcp::{
    apply_tool_definition, balance_tool_definition, check_gate, BalanceTools,
    APPLY_TOOL_NAME, DISABLED_MESSAGE, RUN_TOOL_NAME,
};
pub use session::{
    BalanceError, BalanceReport, BalanceRunDriver, BalanceSession, PlaytestRunDriver,
};
pub use suggest::{
    BalanceConfig, BalancingSuggestion, EnemyStats, RunMetrics, TweakKind,
    suggest_from_runs,
};
