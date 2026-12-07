//! The MCP tool surface for AI difficulty balancing (item 12).
//!
//! Same pattern as `ai-playtest`'s `mcp` module: this crate cannot
//! register tools in the `mcp-server` crate, so it defines the tools
//! and their gating here; the host registers them and dispatches to
//! [`BalanceTools::call`].
//!
//! Both tools check BOTH gates first — gate 1 `ai_enabled` (general
//! AI) AND gate 2 `balance_enabled` (this feature) — and refuse with
//! [`DISABLED_MESSAGE`] when either is off. They never silently run
//! and never auto-enable. A balance pass starts only when the user
//! explicitly invokes `run_ai_balance` with both gates on, and a
//! suggestion is applied only when the user explicitly invokes
//! `apply_balance_suggestion` with `accepted: true`.

use crate::applier::{ApplyOutcome, SuggestionApplier};
use crate::session::{BalanceError, BalanceRunDriver, BalanceSession};
use crate::suggest::{BalanceConfig, BalancingSuggestion, EnemyStats, TweakKind};
use ai_playtest::AiAssist;
use serde_json::{json, Value};

/// MCP tool name: run a balance pass.
pub const RUN_TOOL_NAME: &str = "run_ai_balance";
/// MCP tool name: apply one (accepted) suggestion.
pub const APPLY_TOOL_NAME: &str = "apply_balance_suggestion";

/// The refusal every gated entry point returns when either gate is
/// off. The wording is fixed so the editor can match on it.
pub const DISABLED_MESSAGE: &str = "AI difficulty balancing is disabled — enable AI, then enable this feature (AiAssist.ai_enabled + balance_enabled must both be on)";

/// Check both gates, in order. `Ok` only when gate 1 AND gate 2
/// are on; `Err(DISABLED_MESSAGE)` otherwise.
pub fn check_gate(assist: &AiAssist) -> Result<(), String> {
    if assist.balance_on() {
        Ok(())
    } else {
        Err(DISABLED_MESSAGE.to_string())
    }
}

/// MCP tool definition for `run_ai_balance`, for the host to return
/// from `tools/list`.
pub fn balance_tool_definition() -> Value {
    json!({
        "name": RUN_TOOL_NAME,
        "description": "Run the opt-in AI difficulty balancer: auto-plays the current level N times (default 5) and suggests enemy health / speed / spawn-rate tweaks with before/after values. DOUBLY OPTIONAL: refuses with a disabled error unless BOTH AiAssist.ai_enabled (general AI) AND AiAssist.balance_enabled (this feature) are on. Never runs on its own — only when the user explicitly invokes this tool. Suggestions are deterministic from run metrics (no model call) and start unaccepted; nothing is applied by this tool. The before values come from the target's live EnemyComponent in the scene (defaults health 100, speed 3, spawn_rate 1 when it has none); health/speed/spawn_rate arguments are optional overrides that are validated against the scene and refused when they disagree with it.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "target_id": { "type": "string", "description": "Enemy object id, e.g. obj-goblin." },
                "target_name": { "type": "string", "description": "Enemy display name." },
                "health": { "type": "number", "description": "Optional override for the current enemy health. Must match the scene's live enemy.health when given; omit to use the scene value (default 100 when the target has no EnemyComponent)." },
                "speed": { "type": "number", "description": "Optional override for the current enemy speed. Must match the scene's live enemy.speed when given; omit to use the scene value (default 3)." },
                "spawn_rate": { "type": "number", "description": "Optional override for the current spawn rate. Must match the scene's live enemy.spawn_rate when given; omit to use the scene value (default 1)." },
                "runs": { "type": "integer", "description": "Auto-play runs for this pass (default 5)." }
            },
            "required": ["target_id"]
        }
    })
}

/// MCP tool definition for `apply_balance_suggestion`.
pub fn apply_tool_definition() -> Value {
    json!({
        "name": APPLY_TOOL_NAME,
        "description": "Apply one balancing suggestion — only when its checkbox is on (\"accepted\": true). Rejected suggestions (accepted false) change nothing. Health applies via set_physics enemy_health (real EnemyComponent field, compare-and-set guarded by expected_enemy_health — or by \"before\" when that is absent); speed and spawn rate apply via set_physics enemy_speed / enemy_spawn_rate. Physics mass is never touched. DOUBLY OPTIONAL: refuses with a disabled error unless BOTH AiAssist.ai_enabled AND AiAssist.balance_enabled are on. This tool is NOT callable by the model: only the user's Apply button calls it (the chat shell forbids the model from calling it).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "target_id": { "type": "string" },
                "target_name": { "type": "string" },
                "kind": { "type": "string", "enum": ["health", "speed", "spawn_rate"] },
                "before": { "type": "number" },
                "after": { "type": "number" },
                "expected_health": { "type": "number", "description": "Live enemy.health captured by run_ai_balance for the Health compare-and-set guard; apply refuses if the current value changed. When absent, \"before\" is the guard value." },
                "rationale": { "type": "string" },
                "accepted": { "type": "boolean", "description": "The suggestion checkbox. Must be true or nothing is applied." }
            },
            "required": ["target_id", "kind", "before", "after", "accepted"]
        }
    })
}

/// Gated dispatcher for the balancer MCP tools.
pub struct BalanceTools<'a, R: BalanceRunDriver, A: SuggestionApplier> {
    config: &'a AiAssist,
    balance: BalanceConfig,
    runs: &'a R,
    applier: &'a A,
}

impl<'a, R: BalanceRunDriver, A: SuggestionApplier> BalanceTools<'a, R, A> {
    pub fn new(config: &'a AiAssist, balance: BalanceConfig, runs: &'a R, applier: &'a A) -> Self {
        Self {
            config,
            balance,
            runs,
            applier,
        }
    }

    /// Dispatch one MCP tool call. The explicit invocation IS the
    /// user's ask: nothing runs unless this is called.
    pub fn call(&self, name: &str, args: &Value) -> Result<Value, String> {
        // ---- GATE FIRST: either gate off refuses, before any run,
        // applier touch, or model traffic, and before naming the tool.
        check_gate(self.config)?;
        match name {
            RUN_TOOL_NAME => self.call_run(args),
            APPLY_TOOL_NAME => self.call_apply(args),
            other => Err(format!("Unknown AI balance tool: {other}")),
        }
    }

    fn call_run(&self, args: &Value) -> Result<Value, String> {
        let target_id = args
            .get("target_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "run_ai_balance requires \"target_id\"".to_string())?
            .to_string();
        let target_name = args
            .get("target_name")
            .and_then(|v| v.as_str())
            .unwrap_or(&target_id)
            .to_string();
        // Before-values come from the target's ACTUAL EnemyComponent
        // in the scene (via the applier), never from bare tool-call
        // arguments. A supplied health/speed/spawn_rate is an
        // override that must agree with the scene — a disagreeing
        // value is a stale call, refused before any run starts.
        // When the applier has no scene-backed value (in-memory
        // applier, or a target that does not exist yet), the legacy
        // argument-or-default values apply (100 / 5 / 1).
        let current = match self.applier.current_enemy_stats(&target_id)? {
            Some(scene_stats) => {
                let mut current = scene_stats;
                for (key, slot) in [
                    ("health", &mut current.health),
                    ("speed", &mut current.speed),
                    ("spawn_rate", &mut current.spawn_rate),
                ] {
                    if let Some(supplied) = args.get(key).and_then(|v| v.as_f64()) {
                        let supplied = supplied as f32;
                        if supplied != *slot {
                            return Err(format!(
                                "run_ai_balance: supplied {key} {supplied} does not match the scene's live enemy.{key} {} for '{target_id}' — omit {key} to use the scene value, or re-run with the current value",
                                *slot
                            ));
                        }
                        *slot = supplied;
                    }
                }
                current
            }
            None => EnemyStats {
                health: args.get("health").and_then(|v| v.as_f64()).unwrap_or(100.0) as f32,
                speed: args.get("speed").and_then(|v| v.as_f64()).unwrap_or(5.0) as f32,
                spawn_rate: args
                    .get("spawn_rate")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(1.0) as f32,
            },
        };
        if [current.health, current.speed, current.spawn_rate]
            .iter()
            .any(|value| !value.is_finite())
        {
            return Err(
                "health, speed, and spawn_rate must be representable as finite f32 values"
                    .to_string(),
            );
        }
        let mut balance = self.balance.clone();
        if let Some(runs) = args.get("runs").and_then(|v| v.as_u64()) {
            balance.runs = usize::try_from(runs)
                .map_err(|_| "run count exceeds this platform's supported range".to_string())?;
        }
        let session = BalanceSession::new(self.config, balance, self.runs, self.applier);
        let mut report = session
            .run_balance(&target_id, &target_name, current)
            .map_err(|e| match e {
                BalanceError::Disabled => DISABLED_MESSAGE.to_string(),
                BalanceError::Run(msg) => msg,
                invalid @ BalanceError::InvalidRunCount { .. } => invalid.to_string(),
            })?;
        for suggestion in &mut report.suggestions {
            if suggestion.kind == TweakKind::Health {
                // Use the health captured before playtesting as the
                // compare-and-set baseline. Re-reading here would let
                // a concurrent run-time health change be overwritten.
                suggestion.expected_health = Some(current.health);
            }
        }
        serde_json::to_value(&report).map_err(|e| e.to_string())
    }

    fn call_apply(&self, args: &Value) -> Result<Value, String> {
        let suggestion = BalancingSuggestion {
            target_id: args
                .get("target_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "apply_balance_suggestion requires \"target_id\"".to_string())?
                .to_string(),
            target_name: args
                .get("target_name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            kind: TweakKind::parse(
                args.get("kind")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "apply_balance_suggestion requires \"kind\"".to_string())?,
            )?,
            before: args
                .get("before")
                .and_then(|v| v.as_f64())
                .ok_or_else(|| "apply_balance_suggestion requires \"before\"".to_string())?
                as f32,
            after: args
                .get("after")
                .and_then(|v| v.as_f64())
                .ok_or_else(|| "apply_balance_suggestion requires \"after\"".to_string())?
                as f32,
            expected_health: args
                .get("expected_health")
                .and_then(Value::as_f64)
                .map(|value| value as f32),
            // The removed mass_kg proxy's field: never read here.
            // The editor's Apply path still sends `expected_mass_kg`
            // (it reads the deprecated struct field); it is ignored
            // — the CAS baseline is `expected_health`, or `before`
            // when that is absent (see McpApplier: `before` IS the
            // run-time scene health).
            expected_mass_kg: None,
            rationale: args
                .get("rationale")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            accepted: args
                .get("accepted")
                .and_then(|v| v.as_bool())
                .ok_or_else(|| "apply_balance_suggestion requires \"accepted\"".to_string())?,
            mcp_mapping: None,
        };
        if !suggestion.accepted {
            // The checkbox is off: report skipped, never call the applier.
            return Ok(json!({ "outcome": "skipped_rejected", "suggestion": suggestion }));
        }
        crate::suggest::validate_suggestion_values(&suggestion)?;
        // THE production apply path runs through the session method:
        // there is exactly one apply path, so the session and the
        // tool cannot drift apart. The session re-checks both gates
        // (already checked by `call` above) and skips rejected
        // suggestions; the applier does the mutation.
        let report = crate::session::BalanceReport {
            target_id: suggestion.target_id.clone(),
            target_name: suggestion.target_name.clone(),
            runs: Vec::new(),
            suggestions: vec![suggestion],
            summary: String::new(),
        };
        let session =
            BalanceSession::new(self.config, self.balance.clone(), self.runs, self.applier);
        let outcomes = session.apply_accepted(&report);
        let (suggestion, outcome) = outcomes.into_iter().next().unwrap();
        match outcome {
            Ok(ApplyOutcome::Applied {
                tool,
                property,
                before,
                after,
            }) => Ok(json!({
                "outcome": "applied",
                "tool": tool,
                "property": property,
                "before": before,
                "after": after,
                "suggestion": suggestion,
            })),
            Ok(ApplyOutcome::NotAddressable { reason }) => Ok(json!({
                "outcome": "not_addressable",
                "reason": reason,
                "suggestion": suggestion,
            })),
            Ok(ApplyOutcome::SkippedRejected) => Ok(json!({
                "outcome": "skipped_rejected",
                "suggestion": suggestion,
            })),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::applier::{InMemoryApplier, McpApplier};
    use crate::testing::{CountingApplier, ScriptedRunDriver};
    use ai_playtest::driver::mcp_call;
    use ai_playtest::AiAssist;

    fn tools_for<'a>(
        cfg: &'a AiAssist,
        runs: &'a ScriptedRunDriver,
        applier: &'a CountingApplier<InMemoryApplier>,
    ) -> BalanceTools<'a, ScriptedRunDriver, CountingApplier<InMemoryApplier>> {
        BalanceTools::new(cfg, BalanceConfig::default(), runs, applier)
    }

    /// A real MCP state with a Goblin whose enemy stats differ from
    /// every default, so a test can tell scene values apart from
    /// tool-call defaults.
    fn goblin_state() -> mcp_server::SharedState {
        let state = mcp_server::EngineState::new_shared();
        mcp_call(
            &state,
            "create_object",
            json!({"id": "obj-goblin", "name": "Goblin", "kind": "sprite_2d", "position": [0, 0, 0]}),
        )
        .unwrap();
        for (property, value) in [
            ("enemy.health", 40.0),
            ("enemy.speed", 4.0),
            ("enemy.spawn_rate", 2.0),
        ] {
            mcp_call(
                &state,
                "set_property",
                json!({"id": "obj-goblin", "property": property, "value": value}),
            )
            .unwrap();
        }
        state
    }

    fn both_on_cfg() -> AiAssist {
        AiAssist {
            ai_enabled: true,
            balance_enabled: true,
            ..AiAssist::default()
        }
    }

    #[test]
    fn run_tool_sources_before_values_from_the_scene() {
        // THE audit fix: before-values come from the target's actual
        // EnemyComponent, not from tool-call arguments (which used
        // to default to 100 / 5 / 1 when omitted).
        let cfg = both_on_cfg();
        let state = goblin_state();
        let runs = ScriptedRunDriver::hard();
        let applier = McpApplier::new(state);
        let tools = BalanceTools::new(&cfg, BalanceConfig::default(), &runs, &applier);
        let out = tools
            .call(
                RUN_TOOL_NAME,
                &json!({"target_id": "obj-goblin", "target_name": "Goblin"}),
            )
            .expect("scene-sourced run must succeed");
        let suggestions = out["suggestions"].as_array().unwrap();
        assert_eq!(suggestions.len(), 3);
        // Too-hard factors (0.8 / 0.9 / 0.8) applied to the SCENE
        // values 40 / 4 / 2 — not to the old defaults 100 / 5 / 1.
        assert_eq!(suggestions[0]["before"].as_f64(), Some(40.0));
        assert_eq!(suggestions[0]["after"].as_f64(), Some(32.0));
        assert_eq!(suggestions[1]["before"].as_f64(), Some(4.0));
        assert_eq!(
            suggestions[1]["after"].as_f64().map(|v| v as f32),
            Some(3.6f32)
        );
        assert_eq!(suggestions[2]["before"].as_f64(), Some(2.0));
        assert_eq!(
            suggestions[2]["after"].as_f64().map(|v| v as f32),
            Some(1.6f32)
        );
        // The CAS baseline guards the real health value.
        assert_eq!(
            suggestions[0]["expected_health"].as_f64(),
            Some(40.0),
            "health baseline must be the scene health"
        );
        assert!(suggestions[0]["expected_mass_kg"].is_null());
    }

    struct MutatingRunDriver {
        state: mcp_server::SharedState,
        inner: ScriptedRunDriver,
    }

    impl BalanceRunDriver for MutatingRunDriver {
        fn run_once(&self, seed: u64) -> Result<crate::suggest::RunMetrics, String> {
            if seed == 1 {
                mcp_call(
                    &self.state,
                    "set_property",
                    json!({"id": "obj-goblin", "property": "enemy.health", "value": 50.0}),
                )
                .map_err(|error| error.to_string())?;
            }
            self.inner.run_once(seed)
        }
    }

    #[test]
    fn health_change_during_run_makes_suggestion_stale_and_preserves_it() {
        let cfg = both_on_cfg();
        let state = goblin_state();
        let runs = MutatingRunDriver {
            state: state.clone(),
            inner: ScriptedRunDriver::hard(),
        };
        let applier = McpApplier::new(state.clone());
        let tools = BalanceTools::new(&cfg, BalanceConfig::default(), &runs, &applier);

        let out = tools
            .call(RUN_TOOL_NAME, &json!({"target_id": "obj-goblin"}))
            .expect("balance pass must complete");
        let health = &out["suggestions"][0];
        assert_eq!(health["kind"].as_str(), Some("health"));
        assert_eq!(health["expected_health"].as_f64(), Some(40.0));

        let err = tools
            .call(
                APPLY_TOOL_NAME,
                &json!({
                    "target_id": "obj-goblin",
                    "kind": "health",
                    "before": health["before"],
                    "after": health["after"],
                    "expected_health": health["expected_health"],
                    "accepted": true
                }),
            )
            .unwrap_err();
        assert!(err.contains("stale"), "got: {err}");
        let scene = mcp_call(&state, "read_scene", json!({})).unwrap();
        assert_eq!(
            scene["scene"]["objects"][0]["enemy"]["health"].as_f64(),
            Some(50.0)
        );
    }

    #[test]
    fn run_tool_rejects_stats_that_disagree_with_the_scene() {
        let cfg = both_on_cfg();
        let state = goblin_state();
        let runs = ScriptedRunDriver::hard();
        let applier = McpApplier::new(state);
        let tools = BalanceTools::new(&cfg, BalanceConfig::default(), &runs, &applier);
        let err = tools
            .call(
                RUN_TOOL_NAME,
                &json!({"target_id": "obj-goblin", "health": 999.0}),
            )
            .unwrap_err();
        assert!(err.contains("does not match"), "got: {err}");
        assert!(err.contains("40"), "got: {err}");
        assert_eq!(runs.runs(), 0, "a stale call must start no runs");
    }

    #[test]
    fn run_tool_matching_override_is_accepted() {
        // An override that AGREES with the scene is fine (it is just
        // the scene value spelled out).
        let cfg = both_on_cfg();
        let state = goblin_state();
        let runs = ScriptedRunDriver::hard();
        let applier = McpApplier::new(state);
        let tools = BalanceTools::new(&cfg, BalanceConfig::default(), &runs, &applier);
        let out = tools
            .call(
                RUN_TOOL_NAME,
                &json!({"target_id": "obj-goblin", "health": 40.0, "speed": 4.0, "spawn_rate": 2.0}),
            )
            .expect("matching overrides must run");
        assert_eq!(out["suggestions"][0]["before"].as_f64(), Some(40.0));
    }

    #[test]
    fn run_tool_missing_target_uses_legacy_defaults() {
        // No such object in the scene: the applier has nothing to
        // read, so the legacy argument-or-default values apply
        // (100 / 5 / 1) instead of erroring.
        let cfg = both_on_cfg();
        let state = mcp_server::EngineState::new_shared();
        let runs = ScriptedRunDriver::hard();
        let applier = McpApplier::new(state);
        let tools = BalanceTools::new(&cfg, BalanceConfig::default(), &runs, &applier);
        let out = tools
            .call(RUN_TOOL_NAME, &json!({"target_id": "obj-ghost"}))
            .expect("missing target must fall back, not fail");
        assert_eq!(out["suggestions"][0]["before"].as_f64(), Some(100.0));
        assert_eq!(out["suggestions"][0]["after"].as_f64(), Some(80.0));
        assert_eq!(out["suggestions"][1]["before"].as_f64(), Some(5.0));
        assert_eq!(out["suggestions"][1]["after"].as_f64(), Some(4.5));
    }

    #[test]
    fn apply_tool_applies_real_fields_through_the_session_path() {
        // Item 5: the production apply path IS BalanceSession::
        // apply_accepted now (single apply path), and it writes real
        // fields — health changes enemy.health, never mass.
        let cfg = both_on_cfg();
        let state = mcp_server::EngineState::new_shared();
        mcp_call(
            &state,
            "create_object",
            json!({"id": "obj-goblin", "name": "Goblin", "kind": "sprite_2d", "position": [0, 0, 0]}),
        )
        .unwrap();
        let runs = ScriptedRunDriver::hard();
        let applier = McpApplier::new(state.clone());
        let tools = BalanceTools::new(&cfg, BalanceConfig::default(), &runs, &applier);
        let out = tools
            .call(
                APPLY_TOOL_NAME,
                &json!({"target_id": "obj-goblin", "kind": "health", "before": 100.0, "after": 80.0, "expected_health": 100.0, "accepted": true}),
            )
            .expect("accepted apply must run");
        assert_eq!(out["outcome"].as_str(), Some("applied"));
        assert_eq!(out["property"].as_str(), Some("enemy.health"));
        let scene = mcp_call(&state, "read_scene", json!({})).unwrap();
        let obj = &scene["scene"]["objects"][0];
        assert_eq!(obj["enemy"]["health"].as_f64(), Some(80.0), "{obj}");
        assert_eq!(obj["physics"]["mass_kg"].as_f64(), Some(1.0), "{obj}");

        // Speed through the same path.
        let out = tools
            .call(
                APPLY_TOOL_NAME,
                &json!({"target_id": "obj-goblin", "kind": "speed", "before": 3.0, "after": 4.5, "accepted": true}),
            )
            .expect("speed apply must run");
        assert_eq!(out["outcome"].as_str(), Some("applied"));
        assert_eq!(out["property"].as_str(), Some("enemy.speed"));
        let scene = mcp_call(&state, "read_scene", json!({})).unwrap();
        assert_eq!(
            scene["scene"]["objects"][0]["enemy"]["speed"].as_f64(),
            Some(4.5)
        );

        // Stale: the scene health moved on since `before`.
        mcp_call(
            &state,
            "set_property",
            json!({"id": "obj-goblin", "property": "enemy.health", "value": 50.0}),
        )
        .unwrap();
        let err = tools
            .call(
                APPLY_TOOL_NAME,
                &json!({"target_id": "obj-goblin", "kind": "health", "before": 80.0, "after": 60.0, "expected_health": 80.0, "accepted": true}),
            )
            .unwrap_err();
        assert!(err.contains("stale"), "got: {err}");
        let scene = mcp_call(&state, "read_scene", json!({})).unwrap();
        assert_eq!(
            scene["scene"]["objects"][0]["enemy"]["health"].as_f64(),
            Some(50.0),
            "stale apply must preserve the newer health"
        );
    }

    #[test]
    fn tool_gate1_off_gate2_on_refuses_with_zero_runs() {
        let cfg = AiAssist {
            ai_enabled: false,
            balance_enabled: true,
            ..AiAssist::default()
        };
        let runs = ScriptedRunDriver::hard();
        let applier = CountingApplier::new(InMemoryApplier::new());
        let err = tools_for(&cfg, &runs, &applier)
            .call(RUN_TOOL_NAME, &json!({"target_id": "obj-goblin"}))
            .unwrap_err();
        assert!(
            err.contains("disabled — enable AI, then enable this feature"),
            "got: {err}"
        );
        assert_eq!(runs.runs(), 0, "gate 1 off must mean zero auto-play runs");
        assert_eq!(applier.calls(), 0);
    }

    #[test]
    fn tool_gate1_on_gate2_off_refuses_with_zero_runs() {
        let cfg = AiAssist {
            ai_enabled: true,
            balance_enabled: false,
            ..AiAssist::default()
        };
        let runs = ScriptedRunDriver::hard();
        let applier = CountingApplier::new(InMemoryApplier::new());
        let err = tools_for(&cfg, &runs, &applier)
            .call(RUN_TOOL_NAME, &json!({"target_id": "obj-goblin"}))
            .unwrap_err();
        assert!(
            err.contains("disabled — enable AI, then enable this feature"),
            "got: {err}"
        );
        assert_eq!(runs.runs(), 0, "gate 2 off must mean zero auto-play runs");
    }

    #[test]
    fn tool_both_on_plus_explicit_call_runs_the_pass() {
        let cfg = AiAssist {
            ai_enabled: true,
            balance_enabled: true,
            ..AiAssist::default()
        };
        let runs = ScriptedRunDriver::hard();
        let applier = CountingApplier::new(InMemoryApplier::new());
        let out = tools_for(&cfg, &runs, &applier)
            .call(
                RUN_TOOL_NAME,
                &json!({"target_id": "obj-goblin", "target_name": "Goblin"}),
            )
            .expect("both gates on + explicit call must run");
        assert_eq!(runs.runs(), 5);
        assert_eq!(out["suggestions"].as_array().map(|a| a.len()), Some(3));
        assert!(out["suggestions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["accepted"].as_bool() == Some(false)));
        assert_eq!(
            applier.calls(),
            0,
            "a run must not apply anything by itself"
        );
    }

    #[test]
    fn run_tool_rejects_stat_that_overflows_f32_before_running() {
        let cfg = AiAssist {
            ai_enabled: true,
            balance_enabled: true,
            ..AiAssist::default()
        };
        let runs = ScriptedRunDriver::hard();
        let applier = CountingApplier::new(InMemoryApplier::new());
        let err = tools_for(&cfg, &runs, &applier)
            .call(
                RUN_TOOL_NAME,
                &json!({"target_id": "obj-goblin", "health": 1.0e300}),
            )
            .unwrap_err();

        assert!(err.contains("finite f32"), "got: {err}");
        assert_eq!(
            runs.runs(),
            0,
            "invalid stats must be rejected before a run"
        );
        assert_eq!(applier.calls(), 0);
    }

    #[test]
    fn tool_both_on_but_no_call_runs_nothing() {
        // Both gates on, but the user never asked: constructing the
        // dispatcher must not start anything on its own.
        let cfg = AiAssist {
            ai_enabled: true,
            balance_enabled: true,
            ..AiAssist::default()
        };
        let runs = ScriptedRunDriver::hard();
        let applier = CountingApplier::new(InMemoryApplier::new());
        let _tools = tools_for(&cfg, &runs, &applier);
        assert_eq!(runs.runs(), 0, "no ask means no auto-play runs");
        assert_eq!(applier.calls(), 0, "no ask means no application");
    }

    #[test]
    fn tool_apply_rejected_changes_nothing() {
        let cfg = AiAssist {
            ai_enabled: true,
            balance_enabled: true,
            ..AiAssist::default()
        };
        let runs = ScriptedRunDriver::hard();
        let inner = InMemoryApplier::new();
        inner.seed("obj-goblin", TweakKind::Health, 100.0);
        let applier = CountingApplier::new(inner);
        let tools = tools_for(&cfg, &runs, &applier);
        let out = tools
            .call(
                APPLY_TOOL_NAME,
                &json!({"target_id": "obj-goblin", "kind": "health", "before": 100.0, "after": 80.0, "accepted": false}),
            )
            .expect("rejected apply must answer, not error");
        assert_eq!(out["outcome"].as_str(), Some("skipped_rejected"));
        assert_eq!(
            applier.calls(),
            0,
            "rejected apply never reaches the applier"
        );
    }

    #[test]
    fn tool_apply_accepted_changes_the_value() {
        let cfg = AiAssist {
            ai_enabled: true,
            balance_enabled: true,
            ..AiAssist::default()
        };
        let runs = ScriptedRunDriver::hard();
        let inner = InMemoryApplier::new();
        inner.seed("obj-goblin", TweakKind::Health, 100.0);
        let applier = CountingApplier::new(inner);
        let tools = tools_for(&cfg, &runs, &applier);
        let out = tools
            .call(
                APPLY_TOOL_NAME,
                &json!({"target_id": "obj-goblin", "kind": "health", "before": 100.0, "after": 80.0, "accepted": true}),
            )
            .expect("accepted apply must run");
        assert_eq!(out["outcome"].as_str(), Some("applied"));
        assert_eq!(out["after"].as_f64(), Some(80.0));
        assert_eq!(applier.calls(), 1);
    }

    #[test]
    fn tool_apply_rejects_out_of_range_health_without_calling_applier() {
        let cfg = AiAssist {
            ai_enabled: true,
            balance_enabled: true,
            ..AiAssist::default()
        };
        let runs = ScriptedRunDriver::hard();
        let applier = CountingApplier::new(InMemoryApplier::new());
        let tools = tools_for(&cfg, &runs, &applier);

        for after in [0.0, -5.0, 10_001.0, 1.0e100] {
            let err = tools
                .call(
                    APPLY_TOOL_NAME,
                    &json!({"target_id": "obj-goblin", "kind": "health", "before": 100.0, "after": after, "accepted": true}),
                )
                .unwrap_err();
            assert!(err.contains("after value"), "got: {err}");
        }
        assert_eq!(
            applier.calls(),
            0,
            "invalid suggestions must not be applied"
        );
    }

    #[test]
    fn tool_apply_is_gated_too() {
        let cfg = AiAssist {
            ai_enabled: true,
            balance_enabled: false,
            ..AiAssist::default()
        };
        let runs = ScriptedRunDriver::hard();
        let applier = CountingApplier::new(InMemoryApplier::new());
        let err = tools_for(&cfg, &runs, &applier)
            .call(
                APPLY_TOOL_NAME,
                &json!({"target_id": "obj-goblin", "kind": "health", "before": 100.0, "after": 80.0, "accepted": true}),
            )
            .unwrap_err();
        assert!(
            err.contains("disabled — enable AI, then enable this feature"),
            "got: {err}"
        );
        assert_eq!(applier.calls(), 0);
    }

    #[test]
    fn tool_definitions_name_both_gates() {
        for def in [balance_tool_definition(), apply_tool_definition()] {
            let desc = def["description"].as_str().unwrap();
            assert!(desc.contains("ai_enabled"), "got: {desc}");
            assert!(desc.contains("balance_enabled"), "got: {desc}");
        }
    }
}
