//! The MCP tool surface for the AI playtester (item 11).
//!
//! This crate cannot register tools in the `mcp-server` crate (not
//! editable by this worker), so it defines the tool and its gating
//! here; the host (editor / MCP server wiring) registers
//! [`TOOL_NAME`] with [`playtest_tool_definition`] and dispatches
//! calls to [`PlaytestTools::call`].
//!
//! Gating is the whole point of this module: [`PlaytestTools::call`]
//! checks BOTH gates first — gate 1 `ai_enabled` (general AI) AND
//! gate 2 `playtest_enabled` (this feature) — and refuses with
//! [`DISABLED_MESSAGE`] when either is off. It never silently runs
//! and never auto-enables. A session starts only when the user
//! explicitly invokes the tool with both gates on — there is no
//! auto-run path anywhere in this crate.

use crate::config::AiAssist;
use crate::driver::PlayDriver;
use crate::interpreter::ModelInterpreter;
use crate::report::PlaytestReport;
use crate::runner::{PlaytestError, PlaytestRunner};
use serde_json::{json, Value};

/// MCP tool name for the AI playtester.
pub const TOOL_NAME: &str = "run_ai_playtest";

/// The refusal every gated entry point returns when either gate is
/// off. The wording is fixed so the editor can match on it.
pub const DISABLED_MESSAGE: &str = "AI playtester is disabled — enable AI, then enable this feature (AiAssist.ai_enabled + playtest_enabled must both be on)";

/// Check both gates, in order. `Ok` only when gate 1 AND gate 2
/// are on; `Err(DISABLED_MESSAGE)` otherwise.
pub fn check_gate(assist: &AiAssist) -> Result<(), String> {
    if assist.playtest_on() {
        Ok(())
    } else {
        Err(DISABLED_MESSAGE.to_string())
    }
}

/// The MCP tool definition for `run_ai_playtest`, for the host to
/// return from `tools/list`. The description states the two gates.
pub fn playtest_tool_definition() -> Value {
    json!({
        "name": TOOL_NAME,
        "description": "Run the opt-in AI playtester: a BYOK model plays the current scene through the MCP tools and reports stuck points, difficulty (too hard / too easy) and lost spots. DOUBLY OPTIONAL: refuses with a disabled error unless BOTH AiAssist.ai_enabled (general AI) AND AiAssist.playtest_enabled (this feature) are on. Never runs on its own — only when the user explicitly invokes this tool. Deterministic stall / difficulty / lost-player detection; the model only interprets the findings into plain language.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "use_model": { "type": "boolean", "description": "True (default) = consult the BYOK model once, after the run, to interpret the findings. False = deterministic report only, no model call." }
            },
            "required": []
        }
    })
}

/// Gated dispatcher for the playtester MCP tool. Holds the config
/// and the driver; the interpreter is supplied per call (the host
/// builds it with `interpreter_for`, which itself returns `None`
/// when the gates are off).
pub struct PlaytestTools<'a, D: PlayDriver> {
    config: &'a AiAssist,
    driver: &'a D,
}

impl<'a, D: PlayDriver> PlaytestTools<'a, D> {
    pub fn new(config: &'a AiAssist, driver: &'a D) -> Self {
        Self { config, driver }
    }

    /// Dispatch one MCP tool call. The explicit invocation IS the
    /// user's ask: nothing runs unless this is called.
    pub fn call(
        &self,
        name: &str,
        args: &Value,
        interpreter: Option<&dyn ModelInterpreter>,
    ) -> Result<Value, String> {
        // ---- GATE FIRST: either gate off refuses, before any driver
        // or model touch, and before even naming the tool.
        check_gate(self.config)?;
        if name != TOOL_NAME {
            return Err(format!("Unknown AI playtest tool: {name}"));
        }
        let use_model = args
            .get("use_model")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let interp = if use_model { interpreter } else { None };
        let runner = PlaytestRunner::new(self.config, self.driver);
        let report: PlaytestReport = runner.run(interp).map_err(|e| match e {
            PlaytestError::Disabled => DISABLED_MESSAGE.to_string(),
            PlaytestError::Driver(msg) => msg,
        })?;
        serde_json::to_value(&report).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AiAssist;
    use crate::testing::{frozen_script, MockInterpreter, ScriptedDriver};

    fn tools_for<'a>(
        cfg: &'a AiAssist,
        driver: &'a ScriptedDriver,
    ) -> PlaytestTools<'a, ScriptedDriver> {
        PlaytestTools::new(cfg, driver)
    }

    #[test]
    fn tool_gate1_off_gate2_on_refuses_with_zero_calls() {
        let cfg = AiAssist {
            ai_enabled: false,
            playtest_enabled: true,
            ..AiAssist::default()
        };
        let driver = ScriptedDriver::new(frozen_script(10, [1.0, 0.0, 0.0]));
        let mock = MockInterpreter::new("notes");
        let err = tools_for(&cfg, &driver)
            .call(TOOL_NAME, &json!({}), Some(&mock))
            .unwrap_err();
        assert!(
            err.contains("disabled — enable AI, then enable this feature"),
            "got: {err}"
        );
        assert_eq!(mock.calls(), 0, "gate 1 off must mean zero BYOK calls");
        assert_eq!(
            driver.steps(),
            0,
            "gate 1 off must mean no MCP play session"
        );
        assert_eq!(driver.moves(), 0);
    }

    #[test]
    fn tool_gate1_on_gate2_off_refuses_with_zero_calls() {
        let cfg = AiAssist {
            ai_enabled: true,
            playtest_enabled: false,
            ..AiAssist::default()
        };
        let driver = ScriptedDriver::new(frozen_script(10, [1.0, 0.0, 0.0]));
        let mock = MockInterpreter::new("notes");
        let err = tools_for(&cfg, &driver)
            .call(TOOL_NAME, &json!({}), Some(&mock))
            .unwrap_err();
        assert!(
            err.contains("disabled — enable AI, then enable this feature"),
            "got: {err}"
        );
        assert_eq!(mock.calls(), 0, "gate 2 off must mean zero BYOK calls");
        assert_eq!(
            driver.steps(),
            0,
            "gate 2 off must mean no MCP play session"
        );
    }

    #[test]
    fn tool_both_on_plus_explicit_call_runs_the_session() {
        let cfg = AiAssist {
            ai_enabled: true,
            playtest_enabled: true,
            stall_ticks: 5,
            max_ticks: 30,
            ..AiAssist::default()
        };
        let driver = ScriptedDriver::new(frozen_script(30, [1.0, 0.0, 0.0]));
        let mock = MockInterpreter::new("Fix the jump first.");
        let out = tools_for(&cfg, &driver)
            .call(TOOL_NAME, &json!({}), Some(&mock))
            .expect("both gates on + explicit call must run");
        assert_eq!(mock.calls(), 1, "model consulted exactly once");
        assert!(driver.steps() > 0, "session must step the game");
        assert_eq!(out["stuck_points"].as_array().map(|a| a.len()), Some(1));
        assert_eq!(out["model_notes"].as_str(), Some("Fix the jump first."));
    }

    #[test]
    fn tool_both_on_but_no_call_runs_nothing() {
        // Both gates on, but the user never asked: constructing the
        // dispatcher must not start anything on its own.
        let cfg = AiAssist {
            ai_enabled: true,
            playtest_enabled: true,
            ..AiAssist::default()
        };
        let driver = ScriptedDriver::new(frozen_script(10, [1.0, 0.0, 0.0]));
        let mock = MockInterpreter::new("notes");
        let _tools = tools_for(&cfg, &driver);
        assert_eq!(mock.calls(), 0, "no ask means no BYOK call");
        assert_eq!(driver.steps(), 0, "no ask means no MCP play session");
        assert_eq!(driver.moves(), 0);
    }

    #[test]
    fn tool_use_model_false_skips_the_model() {
        let cfg = AiAssist {
            ai_enabled: true,
            playtest_enabled: true,
            stall_ticks: 5,
            max_ticks: 30,
            ..AiAssist::default()
        };
        let driver = ScriptedDriver::new(frozen_script(30, [1.0, 0.0, 0.0]));
        let mock = MockInterpreter::new("notes");
        let out = tools_for(&cfg, &driver)
            .call(TOOL_NAME, &json!({ "use_model": false }), Some(&mock))
            .expect("use_model:false must still run deterministically");
        assert_eq!(mock.calls(), 0, "use_model:false must not call the model");
        assert!(out["model_notes"].is_null());
        assert_eq!(out["stuck_points"].as_array().map(|a| a.len()), Some(1));
    }

    #[test]
    fn tool_unknown_name_is_an_error_not_a_run() {
        let cfg = AiAssist {
            ai_enabled: true,
            playtest_enabled: true,
            ..AiAssist::default()
        };
        let driver = ScriptedDriver::new(frozen_script(10, [1.0, 0.0, 0.0]));
        let mock = MockInterpreter::new("notes");
        let err = tools_for(&cfg, &driver)
            .call("run_ai_playtest_typo", &json!({}), Some(&mock))
            .unwrap_err();
        assert!(err.contains("Unknown AI playtest tool"), "got: {err}");
        assert_eq!(mock.calls(), 0);
        assert_eq!(driver.steps(), 0);
    }

    #[test]
    fn tool_definition_names_both_gates() {
        let def = playtest_tool_definition();
        assert_eq!(def["name"].as_str(), Some(TOOL_NAME));
        let desc = def["description"].as_str().unwrap();
        assert!(desc.contains("ai_enabled"), "got: {desc}");
        assert!(desc.contains("playtest_enabled"), "got: {desc}");
    }
}
