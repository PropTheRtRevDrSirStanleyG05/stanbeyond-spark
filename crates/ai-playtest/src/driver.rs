//! The play driver: how the runner sees and moves the game.
//!
//! [`PlayDriver`] is the seam between the deterministic runner and
//! whatever is actually running the game. [`McpDriver`] implements it
//! over the existing MCP server as a library (`SharedState` /
//! `handle_request` — the `mcp-server` crate is not modified).
//! Tests use the scripted driver in [`crate::testing`].
//!
//! # What counts as a death / damage (the play loop's contract)
//!
//! The scene has no health or death counters of its own; the play
//! loop owns one [`engine_core::PlayStats`] — in the MCP server,
//! `EngineState.play_stats` — and records events into it as the
//! game runs. [`McpDriver::snapshot`] reads those counters from
//! `read_scene`; it never invents them and never hardcodes 0.
//!
//! * **Death** — one of: the player falls out of the world (its `y`
//!   drops below [`KILL_PLANE_Y`]); an enemy attack reduces the
//    player's health to 0; collision damage reduces it to 0. One
//!    death per event: a fall is recorded once, on the crossing
//!    below the kill plane — the play loop must respawn the player
//!    (or end the run) before the crossing can fire again, so a
//!    player resting below the plane does not rack up a death per
//!    tick.
//! * **Damage** — the magnitude of one hit, in hit points: an enemy
//!   attack's `damage` value, or a collision impulse converted to
//!   hit points by the play loop. Cumulative (`damage_taken`).
//! * **Kill** — an enemy whose health reaches 0 (its
//!   `EnemyComponent` health in the scene, or the enemy-ai `Enemy`
//!   health in the host loop).
//! * **Fall** — the player crossing below the kill plane, counted
//!   alongside the death it causes, so falls and combat deaths can
//!   be told apart (`falls` vs `deaths - falls`).
//!
//! # `record_*` call-site spec (for the host play loop)
//!
//! After each physics tick the host loop locks the MCP state and
//! diffs the scene against the previous tick:
//!
//! ```ignore
//! let mut s = state.lock().unwrap();
//! // Player fell out of the world (record once, on the crossing):
//! if prev_player_y >= KILL_PLANE_Y && player.y < KILL_PLANE_Y {
//!     s.play_stats.record_fall();
//!     s.play_stats.record_death();
//!     // …then respawn the player (or end the run).
//! }
//! // An enemy attack landed this tick (damage = the attack's damage):
//! s.play_stats.record_damage(attack.damage);
//! if player_health <= 0.0 {
//!     s.play_stats.record_death();
//! }
//! // An enemy died this tick:
//! s.play_stats.record_kill();
//! ```
//!
//! The stepper callback itself (`PhysicsStepper`) cannot do this:
//! it runs while `run_play_test` holds the state lock, so recording
//! from inside it would deadlock — the host records after each
//! `run_play_test` call returns, from the synced scene.
//!
//! # Seeded runs (item 12)
//!
//! [`PlayDriver::begin_run`] resets the scene to a seed-derived
//! start before each auto-play run (varied start policy — see
//! [`McpDriver::begin_run`]). The default is a no-op for drivers
//! with no resettable state. Combined with the runner's seeded
//! movement policy ([`crate::runner::PlaytestRunner::run_for_balance_seeded`]),
//! N balance runs actually differ instead of replaying one
//! playthrough N times.

use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

/// The kill plane: a player whose `y` drops below this has fallen
/// out of the world. See the module docs for the death contract.
pub const KILL_PLANE_Y: f32 = -10.0;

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

/// Deterministic xorshift64* step — the crate's one seeded-RNG
/// primitive (no `rand` dependency). The runner and the driver both
/// derive their per-seed variation from it, with different salts.
pub(crate) fn xorshift64star(mut state: u64) -> u64 {
    // Zero is a fixed point of xorshift; map it to a nonzero seed so
    // seed 0 still varies (callers that want legacy behaviour check
    // for 0 themselves before calling this).
    if state == 0 {
        state = 0x9E37_79B9_7F4A_7C15;
    }
    state ^= state >> 12;
    state ^= state << 25;
    state ^= state >> 27;
    state.wrapping_mul(0x2545_F491_4F6C_DD1D)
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
    /// Begin one seeded auto-play run: reset the scene to a
    /// seed-derived start state so N runs actually differ (varied
    /// start policy). Default: no-op — drivers without resettable
    /// state (scripted drivers) just run the same script. Best
    /// effort: a failure to reset must not fail the run; the
    /// runner's seeded movement policy still varies the run.
    fn begin_run(&self, _seed: u64) {}
}

/// Seed-derived start offset for one auto-play run: ±2 world units
/// on x and z, deterministic per seed, so each run starts somewhere
/// slightly different (but still in the same level).
pub(crate) fn seeded_start_offset(seed: u64) -> (f32, f32) {
    let mut rng = seed ^ 0x51ED_5EED_0000_0001;
    let x = (xorshift64star(rng) % 4001) as f32 / 1000.0 - 2.0;
    rng = xorshift64star(rng);
    let z = (xorshift64star(rng) % 4001) as f32 / 1000.0 - 2.0;
    (x, z)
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
/// * `deaths` / `damage_taken` are read LIVE from the play loop's
///   `PlayStats` (`EngineState.play_stats`, reported by
///   `read_scene`) — see the module docs for what counts as a death
///   / damage and the `record_*` call-site spec. They are 0 only
///   when the play loop has recorded nothing (e.g. the standalone
///   server's simulated play test, where nothing ever hits the
///   player). Difficulty verdicts from a live MCP session can
///   therefore rest on real deaths, including the `TooHard` branch
///   (`deaths_per_minute >= 3.0 || deaths >= 10`).
/// * `live_physics` comes from `run_play_test` and is `false` in the
///   standalone server (simulated play test) — reported honestly.
#[derive(Debug, Clone)]
pub struct McpDriver {
    state: mcp_server::SharedState,
    /// The player's position when this driver first saw it: the
    /// canonical start for [`PlayDriver::begin_run`] resets. The
    /// host constructs a fresh driver per balance pass (see
    /// `ChatSession::call_ai_balance`), so a stale start from an
    /// earlier pass can never leak into a later one.
    start_pos: Arc<Mutex<Option<[f32; 3]>>>,
}

impl McpDriver {
    pub fn new(state: mcp_server::SharedState) -> Self {
        Self {
            state,
            start_pos: Arc::new(Mutex::new(None)),
        }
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
            // Live counters from the play loop's PlayStats (reported
            // by read_scene). Absent (older server) reads as zero —
            // never invented, never hardcoded.
            deaths: scene
                .get("play_stats")
                .and_then(|ps| ps.get("deaths"))
                .and_then(|d| d.as_u64())
                .unwrap_or(0) as u32,
            damage_taken: scene
                .get("play_stats")
                .and_then(|ps| ps.get("damage_taken"))
                .and_then(|d| d.as_f64())
                .unwrap_or(0.0) as f32,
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

    fn begin_run(&self, seed: u64) {
        // Varied start policy: record the player's position on
        // first sight (the canonical start), then reset the player
        // to start + a small seed-derived offset before each run.
        // Best effort throughout: no player, or a failed move,
        // leaves the scene as-is and the run still proceeds — the
        // runner's seeded movement policy varies the run anyway.
        let Ok(Some((_, pos))) = self.find_named(&["Player"]) else {
            return;
        };
        let base = match self.start_pos.lock() {
            Ok(mut slot) => *slot.get_or_insert(pos),
            Err(poisoned) => *poisoned.into_inner().get_or_insert(pos),
        };
        let (ox, oz) = seeded_start_offset(seed);
        let _ = self.move_player([base[0] + ox, base[1], base[2] + oz]);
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
    fn mcp_driver_snapshot_reads_live_play_stats() {
        // The play loop's counters (scripted here by writing them
        // straight into EngineState.play_stats, exactly as the host
        // loop does after each tick) must reach the snapshot — never
        // hardcoded 0.
        let state = state_with_player_and_goal();
        {
            let mut s = state.lock().unwrap();
            s.play_stats.record_death();
            s.play_stats.record_death();
            s.play_stats.record_damage(12.5);
            s.play_stats.record_damage(7.5);
            s.play_stats.record_kill();
            s.play_stats.record_fall();
        }
        let driver = McpDriver::new(state);
        let snap = driver.snapshot().unwrap();
        assert_eq!(snap.deaths, 2, "live deaths must reach the snapshot");
        assert!((snap.damage_taken - 20.0).abs() < f32::EPSILON);
        // And a fresh state reports zeros, never invented values.
        let fresh = McpDriver::new(state_with_player_and_goal());
        let snap = fresh.snapshot().unwrap();
        assert_eq!(snap.deaths, 0);
        assert_eq!(snap.damage_taken, 0.0);
    }

    #[test]
    fn mcp_driver_begin_run_resets_to_a_seeded_start() {
        let driver = McpDriver::new(state_with_player_and_goal());
        // First sight records (0,0,0) as the canonical start.
        driver.begin_run(1);
        let first = driver.snapshot().unwrap().player_pos.unwrap();
        assert!(
            (first[0].abs() <= 2.0) && (first[2].abs() <= 2.0),
            "seeded start must stay near the level start: {first:?}"
        );
        // Same seed, same start (reproducible); another seed, a
        // different start (varied); and a reset after the player
        // walked to the goal puts it back near the start.
        driver.move_player([10.0, 0.0, 0.0]).unwrap();
        driver.begin_run(1);
        let again = driver.snapshot().unwrap().player_pos.unwrap();
        assert_eq!(first, again, "same seed must reset to the same start");
        driver.move_player([10.0, 0.0, 0.0]).unwrap();
        driver.begin_run(2);
        let other = driver.snapshot().unwrap().player_pos.unwrap();
        assert_ne!(first, other, "another seed must start somewhere else");
        // No player at all: best effort, no panic, no error.
        let no_player = McpDriver::new(mcp_server::EngineState::new_shared());
        no_player.begin_run(1);
        assert!(no_player.snapshot().unwrap().player_pos.is_none());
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
