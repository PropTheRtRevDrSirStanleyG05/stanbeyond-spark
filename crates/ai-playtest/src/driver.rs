//! The play driver: how the runner sees and moves the game.
//!
//! [`PlayDriver`] is the seam between the deterministic runner and
//! whatever is actually running the game. [`McpDriver`] implements it
//! over the existing MCP server as a library (`SharedState` /
//! `handle_request` — the `mcp-server` crate is not modified).
//! Tests use the scripted driver in [`crate::testing`].

use serde_json::{json, Value};

/// What one `run_play_test` step reports back.
#[derive(Debug, Clone, PartialEq)]
pub struct StepInfo {
    pub tick: u64,
    /// True only when the host app injected a real physics stepper.
    pub live_physics: bool,
}

/// One scene snapshot as the runner sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct DriverSnapshot {
    pub tick: u64,
    pub player_pos: Option<[f32; 3]>,
    /// Cumulative deaths so far in this session, when available.
    pub deaths: u32,
    /// Cumulative damage taken so far in this session, when available.
    pub damage_taken: f32,
    /// Position of the `Goal` / `Exit` object, when one exists.
    pub objective_pos: Option<[f32; 3]>,
    pub object_count: usize,
    pub live_physics: bool,
}

/// The minimal surface the runner needs. A driver never calls a
/// model; it only reads the scene, steps it, and moves the player.
pub trait PlayDriver {
    /// Read the current scene (player + objective positions).
    fn snapshot(&self) -> Result<DriverSnapshot, String>;
    /// Advance the game `steps` fixed ticks (`run_play_test`).
    fn step(&self, steps: u64) -> Result<StepInfo, String>;
    /// Move the player object to `target` (`move_object`).
    fn move_player(&self, target: [f32; 3]) -> Result<(), String>;
    /// The player object's id, when the scene has one.
    fn player_id(&self) -> Option<String>;
    /// Tool-call failures logged by the server (`get_errors`).
    fn errors(&self) -> Result<Vec<String>, String>;
}

/// Call one MCP tool on a shared state and return its parsed result
/// value. Public so `ai-balance`'s MCP applier can reuse it.
pub fn mcp_call(state: &mcp_server::SharedState, name: &str, args: Value) -> Result<Value, String> {
    let req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": name, "arguments": args },
    });
    let resp = mcp_server::handle_request(state, &req)
        .ok_or_else(|| "MCP server returned no response".to_string())?;
    if let Some(err) = resp.get("error") {
        return Err(err
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("MCP tool call failed")
            .to_string());
    }
    let text = resp
        .get("result")
        .and_then(|r| r.get("content"))
        .and_then(|c| c.as_array())
        .and_then(|a| a.first())
        .and_then(|c| c.get("text"))
        .and_then(|t| t.as_str())
        .ok_or_else(|| format!("MCP tool `{name}` returned an unexpected shape"))?;
    serde_json::from_str(text)
        .map_err(|e| format!("MCP tool `{name}` returned unparsable JSON: {e}"))
}

/// [`PlayDriver`] over a live [`mcp_server::SharedState`].
///
/// * Player = the object named `Player` (case-insensitive). None
///   when the scene has no such object; the runner then observes
///   without moving anything.
/// * Objective = the object named `Goal` or `Exit` (case-insensitive).
/// * `deaths` / `damage_taken` are always 0: the scene has no health
///   or death counters, and this driver never invents them (see the
///   crate docs). Difficulty verdicts from this driver therefore rest
///   on completion time + stalls + lost spots.
/// * `live_physics` comes from `run_play_test` and is `false` in the
///   standalone server (simulated play test) — reported honestly.
#[derive(Debug, Clone)]
pub struct McpDriver {
    state: mcp_server::SharedState,
}

impl McpDriver {
    pub fn new(state: mcp_server::SharedState) -> Self {
        Self { state }
    }

    pub fn state(&self) -> &mcp_server::SharedState {
        &self.state
    }

    fn find_named(&self, names: &[&str]) -> Result<Option<(String, [f32; 3])>, String> {
        let scene = mcp_call(&self.state, "read_scene", json!({}))?;
        let objects = scene
            .get("scene")
            .and_then(|s| s.get("objects"))
            .and_then(|o| o.as_array())
            .ok_or_else(|| "read_scene returned no scene.objects".to_string())?;
        for obj in objects {
            let name = obj.get("name").and_then(|n| n.as_str()).unwrap_or("");
            if names.iter().any(|n| n.eq_ignore_ascii_case(name)) {
                let id = obj
                    .get("id")
                    .and_then(|i| i.as_str())
                    .unwrap_or("")
                    .to_string();
                let pos = obj
                    .get("position")
                    .and_then(|p| p.as_object())
                    .map(|p| {
                        [
                            p.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
                            p.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
                            p.get("z").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
                        ]
                    })
                    .unwrap_or([0.0, 0.0, 0.0]);
                return Ok(Some((id, pos)));
            }
        }
        Ok(None)
    }
}

impl PlayDriver for McpDriver {
    fn snapshot(&self) -> Result<DriverSnapshot, String> {
        let scene = mcp_call(&self.state, "read_scene", json!({}))?;
        let tick = scene.get("tick").and_then(|t| t.as_u64()).unwrap_or(0);
        let objects = scene
            .get("scene")
            .and_then(|s| s.get("objects"))
            .and_then(|o| o.as_array())
            .ok_or_else(|| "read_scene returned no scene.objects".to_string())?;
        let mut player_pos = None;
        let mut saw_player = false;
        let mut objective_pos = None;
        for obj in objects {
            let name = obj.get("name").and_then(|n| n.as_str()).unwrap_or("");
            let pos = obj.get("position").and_then(|p| p.as_object()).map(|p| {
                [
                    p.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
                    p.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
                    p.get("z").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
                ]
            });
            if name.eq_ignore_ascii_case("player") {
                if !saw_player {
                    player_pos = Some(pos.unwrap_or([0.0, 0.0, 0.0]));
                    saw_player = true;
                }
            } else if name.eq_ignore_ascii_case("goal") || name.eq_ignore_ascii_case("exit") {
                objective_pos = pos;
            }
        }
        Ok(DriverSnapshot {
            tick,
            player_pos,
            deaths: 0,
            damage_taken: 0.0,
            objective_pos,
            object_count: objects.len(),
            live_physics: false, // read_scene says nothing; step() reports it.
        })
    }

    fn step(&self, steps: u64) -> Result<StepInfo, String> {
        let out = mcp_call(&self.state, "run_play_test", json!({ "steps": steps }))?;
        Ok(StepInfo {
            tick: out.get("tick").and_then(|t| t.as_u64()).unwrap_or(0),
            live_physics: out
                .get("live_physics")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        })
    }

    fn move_player(&self, target: [f32; 3]) -> Result<(), String> {
        let Some((id, _)) = self.find_named(&["Player"])? else {
            return Err("no object named \"Player\" in the scene".to_string());
        };
        mcp_call(
            &self.state,
            "move_object",
            json!({ "id": id, "position": target }),
        )?;
        Ok(())
    }

    fn player_id(&self) -> Option<String> {
        self.find_named(&["Player"])
            .ok()
            .flatten()
            .map(|(id, _)| id)
    }

    fn errors(&self) -> Result<Vec<String>, String> {
        let out = mcp_call(&self.state, "get_errors", json!({}))?;
        let errors = out
            .get("errors")
            .and_then(|e| e.as_array())
            .cloned()
            .unwrap_or_default();
        Ok(errors
            .iter()
            .filter_map(|e| {
                let tool = e.get("tool").and_then(|t| t.as_str()).unwrap_or("?");
                let msg = e.get("message").and_then(|m| m.as_str()).unwrap_or("");
                Some(format!("{tool}: {msg}"))
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn state_with_player_and_goal() -> mcp_server::SharedState {
        let state = mcp_server::EngineState::new_shared();
        mcp_call(
            &state,
            "create_object",
            json!({"id": "obj-player", "name": "Player", "kind": "sprite_2d", "position": [0, 0, 0]}),
        )
        .unwrap();
        mcp_call(
            &state,
            "create_object",
            json!({"id": "obj-goal", "name": "Goal", "kind": "sprite_2d", "position": [10, 0, 0]}),
        )
        .unwrap();
        state
    }

    #[test]
    fn mcp_driver_reads_scene_and_steps() {
        let driver = McpDriver::new(state_with_player_and_goal());
        let snap = driver.snapshot().unwrap();
        assert_eq!(snap.object_count, 2);
        assert_eq!(snap.player_pos, Some([0.0, 0.0, 0.0]));
        assert_eq!(snap.objective_pos, Some([10.0, 0.0, 0.0]));
        // Standalone server: simulated play test, live_physics false.
        let step = driver.step(5).unwrap();
        assert!(!step.live_physics, "standalone MCP has no real stepper");
        assert_eq!(step.tick, 5);
    }

    #[test]
    fn mcp_driver_moves_player_via_move_object() {
        let driver = McpDriver::new(state_with_player_and_goal());
        driver.move_player([3.0, 4.0, 0.0]).unwrap();
        let snap = driver.snapshot().unwrap();
        assert_eq!(snap.player_pos, Some([3.0, 4.0, 0.0]));
    }

    #[test]
    fn duplicate_player_names_use_the_same_first_object_for_snapshot_and_movement() {
        let state = mcp_server::EngineState::new_shared();
        mcp_call(
            &state,
            "create_object",
            json!({"id": "obj-player-first", "name": "Player", "kind": "sprite_2d", "position": [1, 0, 0]}),
        )
        .unwrap();
        mcp_call(
            &state,
            "create_object",
            json!({"id": "obj-player-second", "name": "Player", "kind": "sprite_2d", "position": [10, 0, 0]}),
        )
        .unwrap();
        let driver = McpDriver::new(state);

        assert_eq!(driver.player_id().as_deref(), Some("obj-player-first"));
        assert_eq!(driver.snapshot().unwrap().player_pos, Some([1.0, 0.0, 0.0]));

        driver.move_player([3.0, 0.0, 0.0]).unwrap();
        assert_eq!(driver.snapshot().unwrap().player_pos, Some([3.0, 0.0, 0.0]));
    }

    #[test]
    fn mcp_driver_without_player_reports_none() {
        let state = mcp_server::EngineState::new_shared();
        let driver = McpDriver::new(state);
        let snap = driver.snapshot().unwrap();
        assert_eq!(snap.player_pos, None);
        assert_eq!(snap.objective_pos, None);
        assert_eq!(snap.object_count, 0);
        assert!(driver.player_id().is_none());
        assert!(driver.move_player([1.0, 0.0, 0.0]).is_err());
    }

    #[test]
    fn mcp_driver_reports_tool_errors() {
        let state = mcp_server::EngineState::new_shared();
        // A failed tool call is logged by the server…
        let req = json!({"jsonrpc": "2.0", "id": 9, "method": "tools/call",
            "params": {"name": "move_object", "arguments": {"id": "nope", "position": [0, 0, 0]}}});
        let resp = mcp_server::handle_request(&state, &req).unwrap();
        assert!(resp.get("error").is_some(), "bad move must fail: {resp}");
        let driver = McpDriver::new(state);
        let errors = driver.errors().unwrap();
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("move_object"), "got: {:?}", errors);
    }
}
