//! STANBEYOND Spark — quest-runner crate (Phase 1, item 3)
//!
//! The Guided First-Game Quest: content + runner. The quest itself
//! lives in `quests/first-game.json` (loaded here via
//! [`Quest::first_game`]); the runner executes each step's MCP tool
//! calls against a live [`SharedState`](mcp_server::SharedState) and
//! verifies each step's check condition by reading the scene back
//! through the MCP tools (`read_scene`, `list_objects`,
//! `run_play_test`). A step only counts as done when the scene
//! proves it — the quest never advances on a claim.
//!
//! This crate does NOT touch the chat UI (`editor/src/chat.rs` is
//! another worker's). The seam is documented in `quests/README.md`:
//! the shell adds one accessor to `ChatSession` exposing its
//! in-process MCP state, and the chat calls
//! `QuestRunner::new(state).run(&quest)` while feeding each step's
//! `chat_prompt` to the BYOK LLM as the guiding message.

use mcp_server::{handle_request, tool_names, SharedState};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One MCP tool call in a quest step.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuestAction {
    pub tool: String,
    #[serde(default)]
    pub arguments: Value,
}

/// How a step proves itself against the live scene. Every variant is
/// evaluable from `read_scene` / `list_objects` / `run_play_test`
/// results alone — no new MCP tool is needed for any check.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum QuestCheck {
    /// An object with this name exists in the scene.
    ObjectExists { name: String },
    /// At least this many objects exist in the scene.
    ObjectCount { min: usize },
    /// An event row with this `when` (and, if given, `action`) exists.
    EventExists {
        when: String,
        action: Option<String>,
    },
    /// A dotted property path on the named object equals a value,
    /// e.g. `property: "physics.enabled"`, `value: true`.
    PropertyEquals {
        name: String,
        property: String,
        value: Value,
    },
    /// The scene tick advanced to at least this value (the
    /// `run_play_test` step advanced it).
    PlayTestRan { min_tick: u64 },
}

/// One step of a quest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuestStep {
    pub id: String,
    pub goal: String,
    /// What the AI chat says while guiding this step (fed to the BYOK
    /// LLM as the assistant message for the step; the LLM may
    /// rephrase it, but the actions + check are fixed).
    #[serde(default)]
    pub chat_prompt: String,
    #[serde(default)]
    pub actions: Vec<QuestAction>,
    pub check: QuestCheck,
    #[serde(default)]
    pub hint: String,
}

/// A whole quest: an id, a title, and ordered steps.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Quest {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub steps: Vec<QuestStep>,
}

impl Quest {
    /// Parse a quest from JSON text.
    pub fn from_json(text: &str) -> Result<Self, QuestError> {
        serde_json::from_str(text).map_err(|e| QuestError::InvalidQuest(e.to_string()))
    }

    /// Load a quest from a JSON file.
    pub fn load(path: &std::path::Path) -> Result<Self, QuestError> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| QuestError::Io(path.display().to_string(), e))?;
        Self::from_json(&text)
    }

    /// The bundled first-game quest (`quests/first-game.json`,
    /// embedded at compile time so the editor never needs the file
    /// on disk at runtime).
    pub fn first_game() -> Result<Self, QuestError> {
        Self::from_json(include_str!("../../../quests/first-game.json"))
    }

    /// Static validation: every step's check is evaluable and every
    /// action names a real MCP tool. Returns a list of problems
    /// (empty = valid). Parse errors are caught earlier, in
    /// [`Quest::from_json`]; this catches the semantic problems a
    /// parse cannot see (unknown tool, empty step, duplicate ids).
    pub fn validate(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if self.steps.is_empty() {
            problems.push("quest has no steps".to_string());
        }
        let known_tools = tool_names();
        let mut ids = std::collections::HashSet::new();
        for (i, step) in self.steps.iter().enumerate() {
            if step.id.is_empty() {
                problems.push(format!("step {i} has an empty id"));
            } else if !ids.insert(step.id.clone()) {
                problems.push(format!("duplicate step id '{}'", step.id));
            }
            if step.goal.is_empty() {
                problems.push(format!("step '{}' has an empty goal", step.id));
            }
            if step.actions.is_empty() {
                problems.push(format!("step '{}' has no actions", step.id));
            }
            for action in &step.actions {
                if !known_tools.contains(&action.tool.as_str()) {
                    problems.push(format!(
                        "step '{}' calls unknown MCP tool '{}'",
                        step.id, action.tool
                    ));
                }
            }
            match &step.check {
                QuestCheck::ObjectExists { name } | QuestCheck::PropertyEquals { name, .. }
                    if name.is_empty() =>
                {
                    problems.push(format!("step '{}' check has an empty object name", step.id))
                }
                QuestCheck::ObjectCount { min } if *min == 0 => {
                    problems.push(format!("step '{}' check has min 0 (vacuous)", step.id))
                }
                QuestCheck::EventExists { when, .. } if when.is_empty() => problems.push(format!(
                    "step '{}' event check has an empty 'when'",
                    step.id
                )),
                QuestCheck::PlayTestRan { min_tick } if *min_tick == 0 => problems.push(format!(
                    "step '{}' play-test check has min_tick 0 (vacuous)",
                    step.id
                )),
                _ => {}
            }
            if let QuestCheck::PropertyEquals { property, .. } = &step.check {
                if property.split('.').any(|part| part.is_empty()) {
                    problems.push(format!(
                        "step '{}' check has an empty property path segment",
                        step.id
                    ));
                }
            }
        }
        problems
    }
}

#[derive(Debug, thiserror::Error)]
pub enum QuestError {
    #[error("invalid quest JSON: {0}")]
    InvalidQuest(String),
    #[error("cannot read quest file {0}: {1}")]
    Io(String, #[source] std::io::Error),
    #[error("MCP tool call failed: {0}")]
    ToolFailed(String),
    #[error("MCP state lock poisoned: {0}")]
    LockPoisoned(String),
}

/// What one action did.
#[derive(Debug, Clone, Serialize)]
pub struct ActionReport {
    pub tool: String,
    pub ok: bool,
    /// Tool result text (truncated) or the error message.
    pub detail: String,
}

/// What one step did.
#[derive(Debug, Clone, Serialize)]
pub struct StepReport {
    pub id: String,
    pub goal: String,
    pub actions: Vec<ActionReport>,
    pub check_ok: bool,
    pub check_detail: String,
    /// Set when the step's play test reported live physics (Some)
    /// vs simulated (Some(false)); None when the step ran no play test.
    pub live_physics: Option<bool>,
}

/// The outcome of a whole quest run.
#[derive(Debug, Clone, Serialize)]
pub struct QuestReport {
    pub quest_id: String,
    pub steps: Vec<StepReport>,
    pub completed: bool,
    /// The id of the step that failed, if the quest stopped early.
    pub failed_step: Option<String>,
    /// True when any play-test step in the run reported live physics.
    pub any_live_physics: bool,
}

/// Runs quests against a live MCP [`SharedState`].
pub struct QuestRunner {
    state: SharedState,
    rpc_id: i64,
}

impl QuestRunner {
    pub fn new(state: SharedState) -> Self {
        Self { state, rpc_id: 1 }
    }

    /// Call one MCP tool by name and return its parsed result JSON.
    /// Mirrors the `call` helper in the mcp-server tests (JSON-RPC
    /// `tools/call`, result text parsed back to JSON).
    pub fn call_tool(&mut self, tool: &str, args: Value) -> Result<Value, QuestError> {
        let id = self.rpc_id;
        self.rpc_id += 1;
        let req = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": tool, "arguments": args },
        });
        let resp = handle_request(&self.state, &req)
            .ok_or_else(|| QuestError::ToolFailed(format!("no response for tool '{tool}'")))?;
        if let Some(err) = resp.get("error") {
            return Err(QuestError::ToolFailed(format!(
                "tool '{tool}' failed: {}",
                err.get("message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("unknown error")
            )));
        }
        let text = resp["result"]["content"][0]["text"]
            .as_str()
            .ok_or_else(|| {
                QuestError::ToolFailed(format!("tool '{tool}' returned no text content"))
            })?;
        serde_json::from_str(text).map_err(|e| {
            QuestError::ToolFailed(format!("tool '{tool}' returned unparseable JSON: {e}"))
        })
    }

    /// The current scene + tick, via the `read_scene` tool.
    pub fn read_scene(&mut self) -> Result<Value, QuestError> {
        self.call_tool("read_scene", serde_json::json!({}))
    }

    /// Evaluate one check against the current scene. `play_test`
    /// carries the latest `run_play_test` result for the step. Its
    /// reported tick is required for `PlayTestRan`, so an old scene
    /// tick cannot satisfy a step that ran no play test. The
    /// `live_physics` flag is reported, not used to pass the check: a
    /// simulated play test still advances the tick.
    pub fn evaluate_check(
        &mut self,
        check: &QuestCheck,
        play_test: Option<&Value>,
    ) -> Result<(bool, String), QuestError> {
        let scene = self.read_scene()?;
        let objects = scene["scene"]["objects"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let events = scene["scene"]["events"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        Ok(match check {
            QuestCheck::ObjectExists { name } => {
                let found = objects
                    .iter()
                    .any(|o| o["name"].as_str() == Some(name.as_str()));
                (
                    found,
                    format!(
                        "object '{name}' exists: {found} ({} objects in scene)",
                        objects.len()
                    ),
                )
            }
            QuestCheck::ObjectCount { min } => (
                objects.len() >= *min,
                format!(
                    "object count {} >= {min}: {}",
                    objects.len(),
                    objects.len() >= *min
                ),
            ),
            QuestCheck::EventExists { when, action } => {
                let found = events.iter().any(|e| {
                    e["when"].as_str() == Some(when.as_str())
                        && action
                            .as_ref()
                            .map_or(true, |a| e["action"].as_str() == Some(a.as_str()))
                });
                (
                    found,
                    format!(
                        "event when='{when}' action={action:?} exists: {found} ({} events)",
                        events.len()
                    ),
                )
            }
            QuestCheck::PropertyEquals {
                name,
                property,
                value,
            } => {
                if property.split('.').any(|part| part.is_empty()) {
                    (
                        false,
                        format!("'{name}' has an empty or malformed property path '{property}'"),
                    )
                } else {
                    let obj = objects
                        .iter()
                        .find(|o| o["name"].as_str() == Some(name.as_str()));
                    match obj {
                        None => (false, format!("object '{name}' not found in scene")),
                        Some(obj) => {
                            let resolved = property
                                .split('.')
                                .try_fold(obj, |current, part| current.get(part));
                            match resolved {
                                None => (
                                    false,
                                    format!("property '{name}.{property}' not found in scene"),
                                ),
                                Some(actual) => {
                                    let ok = actual == value;
                                    (
                                        ok,
                                        format!("'{name}'.{property} = {actual} (expected {value}): {ok}"),
                                    )
                                }
                            }
                        }
                    }
                }
            }
            QuestCheck::PlayTestRan { min_tick } => {
                let live = play_test
                    .and_then(|p| p.get("live_physics"))
                    .and_then(|v| v.as_bool());
                let test_tick = play_test
                    .and_then(|p| p.get("tick"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let passed = play_test.is_some() && test_tick >= *min_tick;
                (
                    passed,
                    format!(
                        "play-test tick {test_tick} >= {min_tick}: {passed} (play test was {})",
                        match live {
                            Some(true) => "LIVE physics",
                            Some(false) => "SIMULATED (no physics stepper attached)",
                            None => "not run",
                        }
                    ),
                )
            }
        })
    }

    /// Run a whole quest, step by step, stopping at the first step
    /// whose action fails or whose check fails. Returns the report
    /// (never panics on a quest failure — the failure is data).
    pub fn run(&mut self, quest: &Quest) -> QuestReport {
        let mut steps = Vec::new();
        let mut any_live = false;
        let mut failed_step = None;
        for step in &quest.steps {
            let mut action_reports = Vec::new();
            let mut step_failed = false;
            let mut play_test_result: Option<Value> = None;
            for action in &step.actions {
                match self.call_tool(&action.tool, action.arguments.clone()) {
                    Ok(result) => {
                        if action.tool == "run_play_test" {
                            if result.get("live_physics").and_then(|v| v.as_bool()) == Some(true) {
                                any_live = true;
                            }
                            play_test_result = Some(result.clone());
                        }
                        let detail = serde_json::to_string(&result).unwrap_or_default();
                        action_reports.push(ActionReport {
                            tool: action.tool.clone(),
                            ok: true,
                            detail: detail.chars().take(300).collect(),
                        });
                    }
                    Err(e) => {
                        action_reports.push(ActionReport {
                            tool: action.tool.clone(),
                            ok: false,
                            detail: e.to_string(),
                        });
                        step_failed = true;
                        break;
                    }
                }
            }
            let live = play_test_result
                .as_ref()
                .and_then(|play_test| play_test.get("live_physics"))
                .and_then(Value::as_bool);
            let (check_ok, check_detail, live) = if step_failed {
                (
                    false,
                    "step stopped: an action failed (see above)".to_string(),
                    live,
                )
            } else {
                match self.evaluate_check(&step.check, play_test_result.as_ref()) {
                    Ok((ok, detail)) => (ok, detail, live),
                    Err(e) => (false, format!("check could not be evaluated: {e}"), live),
                }
            };
            steps.push(StepReport {
                id: step.id.clone(),
                goal: step.goal.clone(),
                actions: action_reports,
                check_ok,
                check_detail,
                live_physics: live,
            });
            if !check_ok {
                failed_step = Some(step.id.clone());
                break;
            }
        }
        let completed =
            !quest.steps.is_empty() && failed_step.is_none() && steps.len() == quest.steps.len();
        QuestReport {
            quest_id: quest.id.clone(),
            steps,
            completed,
            failed_step,
            any_live_physics: any_live,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mcp_server::EngineState;

    fn fresh_runner() -> QuestRunner {
        QuestRunner::new(EngineState::new_shared())
    }

    #[test]
    fn first_game_quest_parses_and_validates() {
        let quest = Quest::first_game().expect("quests/first-game.json must parse");
        assert_eq!(quest.id, "first-game");
        assert_eq!(quest.steps.len(), 5);
        assert_eq!(quest.steps[0].id, "ground");
        assert_eq!(quest.steps[4].id, "play-test");
        let problems = quest.validate();
        assert!(
            problems.is_empty(),
            "quest validation problems: {problems:?}"
        );
    }

    #[test]
    fn every_check_kind_is_parseable_and_evaluable() {
        // All five check kinds, parsed from JSON exactly as a quest
        // file would carry them, then evaluated against a live state.
        let quest = Quest::from_json(
            r#"{
                "id": "checks", "title": "Check kinds",
                "steps": [
                    {"id": "s1", "goal": "g", "actions": [{"tool": "create_object", "arguments": {"id": "obj-a", "name": "Alpha", "kind": "sprite_2d", "position": [0,0,0]}}], "check": {"kind": "object_exists", "name": "Alpha"}},
                    {"id": "s2", "goal": "g", "actions": [{"tool": "list_objects", "arguments": {}}], "check": {"kind": "object_count", "min": 1}},
                    {"id": "s3", "goal": "g", "actions": [{"tool": "add_event_row", "arguments": {"when": "on_start", "condition": "always", "action": "play_sound"}}], "check": {"kind": "event_exists", "when": "on_start", "action": "play_sound"}},
                    {"id": "s4", "goal": "g", "actions": [{"tool": "set_property", "arguments": {"id": "obj-a", "property": "visible", "value": false}}], "check": {"kind": "property_equals", "name": "Alpha", "property": "visible", "value": false}},
                    {"id": "s5", "goal": "g", "actions": [{"tool": "run_play_test", "arguments": {"steps": 5}}], "check": {"kind": "play_test_ran", "min_tick": 5}}
                ]
            }"#,
        )
        .unwrap();
        assert!(quest.validate().is_empty());
        let mut runner = fresh_runner();
        let report = runner.run(&quest);
        assert!(report.completed, "check-kinds quest failed: {report:?}");
        assert_eq!(report.steps.len(), 5);
        assert!(report.steps.iter().all(|s| s.check_ok));
    }

    #[test]
    fn play_test_check_rejects_a_stale_tick_without_a_test_in_this_step() {
        let quest = Quest::from_json(
            r#"{"id":"stale-tick","title":"Stale tick","steps":[
                {"id":"ran","goal":"run a test","actions":[{"tool":"run_play_test","arguments":{"steps":1}}],"check":{"kind":"play_test_ran","min_tick":1}},
                {"id":"stale","goal":"must run another test","actions":[{"tool":"list_objects","arguments":{}}],"check":{"kind":"play_test_ran","min_tick":1}}
            ]}"#,
        )
        .unwrap();
        let mut runner = fresh_runner();
        let report = runner.run(&quest);
        assert!(!report.completed);
        assert_eq!(report.failed_step.as_deref(), Some("stale"));
        assert!(report.steps[0].check_ok);
        assert!(!report.steps[1].check_ok);
        assert!(report.steps[1]
            .check_detail
            .contains("play test was not run"));
    }

    #[test]
    fn validation_catches_unknown_tool_and_empty_steps() {
        let bad = Quest::from_json(
            r#"{"id": "bad", "title": "Bad", "steps": [
                {"id": "x", "goal": "g", "actions": [{"tool": "explode_scene", "arguments": {}}], "check": {"kind": "object_count", "min": 1}},
                {"id": "x", "goal": "g", "actions": [], "check": {"kind": "object_count", "min": 0}}
            ]}"#,
        )
        .unwrap();
        let problems = bad.validate();
        assert!(
            problems.iter().any(|p| p.contains("explode_scene")),
            "{problems:?}"
        );
        assert!(
            problems.iter().any(|p| p.contains("duplicate")),
            "{problems:?}"
        );
        assert!(
            problems.iter().any(|p| p.contains("no actions")),
            "{problems:?}"
        );
        let empty = Quest::from_json(r#"{"id": "e", "title": "E", "steps": []}"#).unwrap();
        assert!(empty.validate().iter().any(|p| p.contains("no steps")));
    }

    #[test]
    fn empty_quest_is_not_reported_completed() {
        let empty = Quest::from_json(r#"{"id":"empty","title":"Empty","steps":[]}"#).unwrap();
        assert!(empty.validate().iter().any(|p| p.contains("no steps")));

        let mut runner = fresh_runner();
        let report = runner.run(&empty);

        assert!(!report.completed);
        assert!(report.steps.is_empty());
        assert!(report.failed_step.is_none());
    }

    #[test]
    fn headless_run_of_first_game_completes_all_steps() {
        let quest = Quest::first_game().unwrap();
        let mut runner = fresh_runner();
        let report = runner.run(&quest);
        assert!(
            report.completed,
            "first-game quest failed at {:?}: {report:?}",
            report.failed_step
        );
        assert_eq!(report.steps.len(), 5);
        for step in &report.steps {
            assert!(
                step.check_ok,
                "step '{}' check failed: {}",
                step.id, step.check_detail
            );
            assert!(
                step.actions.iter().all(|a| a.ok),
                "step '{}' action failed",
                step.id
            );
        }
        // The built game is really there: hero + coin + ground + event.
        let scene = runner.read_scene().unwrap();
        let names: Vec<&str> = scene["scene"]["objects"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|o| o["name"].as_str())
            .collect();
        assert!(
            names.contains(&"Ground") && names.contains(&"Hero") && names.contains(&"Coin 1"),
            "objects: {names:?}"
        );
        assert_eq!(scene["scene"]["events"].as_array().unwrap().len(), 1);
        assert_eq!(scene["scene"]["events"][0]["action"], "add_score");
        assert_eq!(scene["tick"], 60);
        // No physics stepper attached in this headless run, so the
        // play test is honestly reported as simulated.
        assert!(!report.any_live_physics);
        assert_eq!(report.steps[4].live_physics, Some(false));
    }

    #[test]
    fn headless_run_with_real_physics_stepper_is_live_and_hero_falls() {
        use mcp_server::PhysicsStepper;
        use physics::PhysicsWorld;
        use std::sync::Arc;
        let state = EngineState::new_shared();
        let stepper = PhysicsStepper(Arc::new(|scene: &mut engine_core::Scene, steps: u64| {
            let mut world = PhysicsWorld::from_scene_auto(scene);
            for _ in 0..steps {
                world.step_tick();
            }
            world.sync_to_scene(scene);
            true
        }));
        EngineState::attach_physics_stepper(&state, stepper);
        let quest = Quest::first_game().unwrap();
        let mut runner = QuestRunner::new(state);
        let report = runner.run(&quest);
        assert!(
            report.completed,
            "quest failed with live stepper: {report:?}"
        );
        assert!(
            report.any_live_physics,
            "play test should have been LIVE with a stepper attached"
        );
        assert_eq!(report.steps[4].live_physics, Some(true));
        // Live proof: the hero actually fell. It starts at y=0 and
        // the ground top is y=-2, so after 1s of real gravity it must
        // be well below its start (rest is y=-1.5).
        let scene = runner.read_scene().unwrap();
        let hero = scene["scene"]["objects"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["name"] == "Hero")
            .expect("Hero in scene");
        let y = hero["position"]["y"].as_f64().unwrap();
        assert!(y < -0.5, "hero did not fall under live physics: y={y}");
        assert!(
            (y - (-1.5)).abs() < 0.15,
            "hero rest y={y} (expected ~-1.5)"
        );
    }

    #[test]
    fn failed_action_keeps_prior_play_test_physics_status() {
        let quest = Quest::from_json(
            r#"{"id":"telemetry","title":"Telemetry","steps":[{"id":"step","goal":"run then fail","actions":[{"tool":"create_object","arguments":{"id":"obj-a","name":"Alpha","kind":"sprite_2d"}},{"tool":"run_play_test","arguments":{"steps":1}},{"tool":"create_object","arguments":{"id":"obj-a","name":"Duplicate","kind":"sprite_2d"}}],"check":{"kind":"play_test_ran","min_tick":1}}]}"#,
        )
        .unwrap();
        let mut runner = fresh_runner();

        let report = runner.run(&quest);
        assert!(!report.completed);
        assert!(!report.steps[0].check_ok);
        assert!(!report.steps[0].actions.last().unwrap().ok);
        assert_eq!(report.steps[0].live_physics, Some(false));
        assert!(!report.any_live_physics);
    }

    #[test]
    fn run_stops_at_first_failing_step_and_reports_it() {
        let quest = Quest::from_json(
            r#"{"id": "fail", "title": "Fail", "steps": [
                {"id": "ok", "goal": "g", "actions": [{"tool": "create_object", "arguments": {"id": "obj-a", "name": "Alpha", "kind": "sprite_2d"}}], "check": {"kind": "object_exists", "name": "Alpha"}},
                {"id": "bad", "goal": "g", "actions": [{"tool": "create_object", "arguments": {"id": "obj-a", "name": "Dupe", "kind": "sprite_2d"}}], "check": {"kind": "object_exists", "name": "Dupe"}}
            ]}"#,
        )
        .unwrap();
        let mut runner = fresh_runner();
        let report = runner.run(&quest);
        assert!(!report.completed);
        assert_eq!(report.failed_step.as_deref(), Some("bad"));
        assert_eq!(report.steps.len(), 2);
        assert!(!report.steps[1].actions[0].ok);
    }

    #[test]
    fn property_equals_rejects_empty_and_missing_paths_even_when_expected_null() {
        let quest = Quest::from_json(
            r#"{"id":"empty-property","title":"Empty property","steps":[{"id":"check","goal":"inspect property","actions":[{"tool":"list_objects","arguments":{}}],"check":{"kind":"property_equals","name":"Alpha","property":"","value":null}}]}"#,
        )
        .unwrap();
        assert!(quest
            .validate()
            .iter()
            .any(|problem| problem.contains("empty property path")));

        let mut runner = fresh_runner();
        runner
            .call_tool(
                "create_object",
                serde_json::json!({
                    "id": "obj-a",
                    "name": "Alpha",
                    "kind": "sprite_2d",
                    "position": [0.0, 0.0, 0.0]
                }),
            )
            .unwrap();
        for property in ["", "position..x", "missing"] {
            let check = QuestCheck::PropertyEquals {
                name: "Alpha".to_string(),
                property: property.to_string(),
                value: Value::Null,
            };
            let (ok, detail) = runner.evaluate_check(&check, None).unwrap();
            assert!(!ok, "invalid or missing path {property:?} passed: {detail}");
        }
    }
}
