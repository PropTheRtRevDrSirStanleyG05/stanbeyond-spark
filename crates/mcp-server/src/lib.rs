//! STANBEYOND Spark — MCP server (v0.1)
//!
//! Model Context Protocol server (MCP, confirmed — not MTP) that lets a
//! connected AI, via the BYOK API, actually *use* the engine: create/move
//! objects, set properties and physics, add event rows, import models,
//! run play tests, and read the scene back.
//!
//! Transports:
//! * **stdio** — JSON-RPC 2.0, one request per line on stdin, one
//!   response per line on stdout (the standard MCP transport).
//! * **localhost HTTP** — `POST /mcp` with a JSON-RPC body, plus
//!   `GET /health`. Default `127.0.0.1:8765`.
//!
//! Implementation note: JSON-RPC is implemented manually on top of
//! `std` + `serde_json`. The `rmcp` crate was considered and rejected:
//! no `rmcp` version is in the local cargo cache, pulling it would
//! fetch a large dependency tree over the network under tight RAM with
//! other agents building in parallel, and the surface we need
//! (initialize / ping / tools/list / tools/call) is small enough to
//! implement correctly by hand. No tokio either: `std::net` threads
//! are enough for a localhost single-client server and keep the build
//! light.
//!
//! Honesty notes (v0.1):
//! * `snapshot` returns the **scene state**, not pixels. A real pixel
//!   screenshot is renderer work and is not available here.
//! * `run_play_test` is **simulated** in the standalone server: no
//!   physics stepper is attached, so a play test advances a tick
//!   counter and returns current positions unchanged. When the app
//!   hosts the server in-process it injects a real stepper (see
//!   [`PhysicsStepper`]), and then the same tool steps real physics
//!   and reports `live_physics: true`. It never fakes physics either
//!   way.
//! * `import_glb` / `import_model` validate the file header/format
//!   and then **parse the real meshes** via the `importers` crate
//!   (GLB/glTF/OBJ), reporting real vertex/triangle/mesh counts and
//!   picking the auto-collider from the mesh analysis. A file whose
//!   header is valid but whose meshes do not parse (e.g. a GLB with
//!   no `asset` block) is rejected with the parser's error.
//! * `run_lua` / `run_basic` genuinely execute, via the scripting
//!   crate's one Lua runtime (`scripting::ScriptEngine`, mlua 5.4)
//!   seeded with a clone of the live scene; on success the scene is
//!   written back, on error it is untouched. Two seams, stated in the
//!   README: the script engine restarts object ids at `obj-1`, so
//!   duplicates created by a script are renumbered on write-back;
//!   and control calls inside a script (`bind_control`, …) affect
//!   only that run's private bindings, never the server's — use
//!   `bind_action` for the server's bindings.
//! * `create_script` stores a named script in server memory for the
//!   session only. Nothing is written to disk; persisting a script
//!   to `scripts/` is an editor step, not an MCP action.

use engine_core::mods::{install_pack, ModPack, ModRegistry, ENGINE_VERSION as MOD_ENGINE_VERSION};
use engine_core::{
    AutoCollider, EnemyComponent, EventRow, GameObject, Material, ObjectKind, PhysicsProps,
    PlayStats, Scene, Shape, Vec3,
};
use input::{
    Binding, BindingProfile, BuiltinDetector, ControlDetector, DeviceInfo, InputCode, InputMap,
};
use scripting::{transpile, ScriptEngine};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;

pub mod context;
pub mod mods;

/// MCP server identity (also the `initialize` handshake values).
pub const SERVER_NAME: &str = "stanbeyond-engine";
pub const SERVER_VERSION: &str = "0.1.2";
/// Protocol version we claim in `initialize`.
pub const PROTOCOL_VERSION: &str = "2024-11-05";
/// Default localhost HTTP listen address.
pub const DEFAULT_HTTP_ADDR: &str = "127.0.0.1:8765";
/// Maximum accepted HTTP JSON-RPC body size (8 MiB).
const MAX_HTTP_BODY_BYTES: usize = 8 * 1024 * 1024;

/// A real-physics stepper injected by the host app.
///
/// Signature: `(&mut scene, steps) -> stepped`. The callback advances
/// the scene's physics by `steps` fixed ticks (1/60 s each) and syncs
/// the simulated positions back into the scene; it returns `true`
/// when it actually stepped, `false` when it could not (in which case
/// `run_play_test` falls back to the honest simulated behaviour and
/// still reports `live_physics: false`).
///
/// The MCP server itself never depends on the `physics` crate: the
/// app (which owns both) builds the closure — typically around
/// `physics::PhysicsWorld::from_scene_auto` + `step_tick` +
/// `sync_to_scene` — and injects it with
/// [`EngineState::set_physics_stepper`]. A standalone MCP server
/// (stdio / HTTP binary) has no stepper attached, so its play tests
/// stay simulated and say so. `Debug` prints only a placeholder:
/// the callback is opaque host code, never serialised.
#[derive(Clone)]
pub struct PhysicsStepper(pub Arc<dyn Fn(&mut Scene, u64) -> bool + Send + Sync>);

impl std::fmt::Debug for PhysicsStepper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PhysicsStepper(<host callback>)")
    }
}

/// In-memory engine state behind the MCP tools.
#[derive(Debug)]
pub struct EngineState {
    pub scene: Scene,
    /// Optional real-physics stepper injected by the host app (see
    /// [`PhysicsStepper`]). `None` in the standalone server, where
    /// `run_play_test` is simulated.
    pub physics_stepper: Option<PhysicsStepper>,
    /// AI-assist gates (Stanley 2026-11-27, binding — ALL AI is
    /// optional). The host editor pushes its `AiAssist` flags here
    /// with [`EngineState::set_ai_gates`]; the standalone server
    /// never sets them, so they stay OFF. The flags are plain
    /// bools on purpose: this crate cannot depend on `ai-playtest`
    /// (that crate depends on this one). Semantics are identical
    /// to `AiAssist`: gate 1 `ai_enabled` (general AI) AND gate 2
    /// per feature; either off means the feature is off.
    /// Gate 1 — the general AI master switch.
    pub ai_enabled: bool,
    /// Gate 2 for item 11 (AI playtester).
    pub ai_playtest_enabled: bool,
    /// Gate 2 for item 12 (AI difficulty balancing).
    pub ai_balance_enabled: bool,
    /// Tool-call failures, newest last. Each entry is
    /// `{ "seq": n, "tool": "...", "message": "..." }`.
    pub errors: Vec<Value>,
    /// Simulated play-test tick counter (see `run_play_test`).
    pub tick: u64,
    /// Runtime play counters (see `engine_core::PlayStats`): deaths,
    /// damage taken, kills, falls. Owned by the play loop — the host
    /// app records events here as the game runs (see the
    /// `ai-playtest` crate's `record_*` call-site spec: what counts
    /// as a death / damage / kill / fall, and the kill plane). The
    /// server never invents these values. `read_scene` reports them
    /// so `McpDriver::snapshot()` reads live counters instead of
    /// hardcoding 0. NOT scene data and never serialized into a
    /// project JSON (`PlayStats` has no serde impls by design).
    pub play_stats: PlayStats,
    /// Detected mods/addons/scripts (see `mods` module).
    pub mods: ModRegistry,
    /// Folders scanned for mods; remembered for `rescan`.
    pub mod_dirs: Vec<PathBuf>,
    /// Whether the mod folders have been scanned at least once.
    pub mods_scanned: bool,
    /// Problems found while scanning mod folders (bad manifests, …).
    pub scan_errors: Vec<String>,
    /// Control bindings (in-memory project bindings, `input::InputMap`,
    /// the same type stored as `Project.input_bindings` in the project
    /// JSON). Seeded from `BindingProfile::defaults()`. `bind_action`
    /// mutates this ONLY — nothing is written to disk; saving to the
    /// project JSON is a separate editor step, not an MCP action.
    pub input_bindings: InputMap,
    /// Detected input devices, seeded from the builtin desktop
    /// detector (keyboard + mouse). This is the hot-plug state the
    /// server holds; no OS plumbing feeds it in v0.1, so gamepads
    /// appear only if a platform backend reports them (none does in
    /// this server yet).
    pub devices: Vec<DeviceInfo>,
    /// Scripts stored by `create_script`, in server memory for the
    /// session only (see the `create_script` docs: nothing is
    /// written to disk).
    pub scripts: Vec<StoredScript>,
    next_id: u64,
    error_seq: u64,
}

/// The language of a script stored by `create_script`: the dropdown
/// the spec names (`"lua" | "basic"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScriptLanguage {
    Lua,
    Basic,
}

impl ScriptLanguage {
    pub fn as_str(&self) -> &'static str {
        match self {
            ScriptLanguage::Lua => "lua",
            ScriptLanguage::Basic => "basic",
        }
    }

    /// Parse the `create_script` language dropdown (case-insensitive).
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "lua" => Ok(ScriptLanguage::Lua),
            "basic" => Ok(ScriptLanguage::Basic),
            other => Err(format!(
                "Unknown script language \"{other}\" (expected \"lua\" or \"basic\")"
            )),
        }
    }
}

/// One script stored by `create_script`: its name, its language,
/// and its source. Stored in server memory only.
#[derive(Debug, Clone, Serialize)]
pub struct StoredScript {
    pub name: String,
    pub language: ScriptLanguage,
    pub source: String,
}

impl EngineState {
    pub fn new() -> Self {
        Self {
            scene: Scene {
                name: "Main".to_string(),
                objects: vec![],
                events: vec![],
                active_camera_id: None,
                background: [0.1, 0.12, 0.18],
                lighting_quality: engine_core::QualityMode::Auto,
                frame_gen: engine_core::FrameGenMode::Auto,
                respawn_point: None,
            },
            errors: vec![],
            tick: 0,
            play_stats: PlayStats::default(),
            physics_stepper: None,
            ai_enabled: false,
            ai_playtest_enabled: false,
            ai_balance_enabled: false,
            mods: ModRegistry::new(),
            mod_dirs: vec![],
            mods_scanned: false,
            scan_errors: vec![],
            input_bindings: InputMap::default(),
            devices: BuiltinDetector::desktop().devices(),
            scripts: vec![],
            next_id: 1,
            error_seq: 0,
        }
    }

    pub fn new_shared() -> SharedState {
        Arc::new(Mutex::new(Self::new()))
    }

    /// Attach a real-physics stepper (see [`PhysicsStepper`]). The
    /// app calls this when it hosts the MCP server in-process so
    /// `run_play_test` steps real physics; the standalone server
    /// never calls it and stays simulated.
    pub fn set_physics_stepper(&mut self, stepper: PhysicsStepper) {
        self.physics_stepper = Some(stepper);
    }

    /// True when a real-physics stepper is attached.
    pub fn has_physics_stepper(&self) -> bool {
        self.physics_stepper.is_some()
    }

    /// Attach a real-physics stepper to a shared state (convenience
    /// for the in-process host; same as locking and calling
    /// [`EngineState::set_physics_stepper`]).
    pub fn attach_physics_stepper(state: &SharedState, stepper: PhysicsStepper) {
        if let Ok(mut s) = state.lock() {
            s.set_physics_stepper(stepper);
        }
    }

    /// Push the editor's AI-assist gates into this session (see the
    /// field docs above). The host editor calls this whenever its
    /// AI toggles change, so the hosted MCP session always carries
    /// the user's current opt-in — never a stale copy. The crate-side
    /// refusal for the gated tools lives in `ai-playtest` /
    /// `ai-balance` (their dispatchers read the config the host
    /// hands them); these flags are the session's copy of that same
    /// state for any host-side gating that needs it.
    pub fn set_ai_gates(
        &mut self,
        ai_enabled: bool,
        playtest_enabled: bool,
        balance_enabled: bool,
    ) {
        self.ai_enabled = ai_enabled;
        self.ai_playtest_enabled = playtest_enabled;
        self.ai_balance_enabled = balance_enabled;
    }

    /// True only when gate 1 (general AI) AND gate 2 (playtester)
    /// are both on — same rule as `AiAssist::playtest_on`.
    pub fn ai_playtest_on(&self) -> bool {
        self.ai_enabled && self.ai_playtest_enabled
    }

    /// True only when gate 1 (general AI) AND gate 2 (balancer)
    /// are both on — same rule as `AiAssist::balance_on`.
    pub fn ai_balance_on(&self) -> bool {
        self.ai_enabled && self.ai_balance_enabled
    }

    /// Push the editor's AI-assist gates into a shared state
    /// (convenience for the in-process host; same as locking and
    /// calling [`EngineState::set_ai_gates`]).
    pub fn set_ai_gates_on(
        state: &SharedState,
        ai_enabled: bool,
        playtest_enabled: bool,
        balance_enabled: bool,
    ) {
        if let Ok(mut s) = state.lock() {
            s.set_ai_gates(ai_enabled, playtest_enabled, balance_enabled);
        }
    }

    fn fresh_id(&mut self) -> Result<String, String> {
        loop {
            let id = format!("obj-{}", self.next_id);
            if self.scene.objects.iter().any(|object| object.id == id) {
                self.next_id = self
                    .next_id
                    .checked_add(1)
                    .ok_or_else(|| "Generated object ID space exhausted".to_string())?;
                continue;
            }
            if let Some(next_id) = self.next_id.checked_add(1) {
                self.next_id = next_id;
            }
            return Ok(id);
        }
    }

    fn log_error(&mut self, tool: &str, message: &str) {
        self.error_seq += 1;
        self.errors.push(json!({
            "seq": self.error_seq,
            "tool": tool,
            "message": message,
        }));
        if self.errors.len() > 100 {
            self.errors.remove(0);
        }
    }

    /// Scan the default mod folders once, on first use.
    pub fn ensure_mod_scan(&mut self) {
        if self.mods_scanned {
            return;
        }
        self.mods_scanned = true;
        if self.mod_dirs.is_empty() {
            self.mod_dirs = mods::default_mod_dirs();
        }
        self.scan_errors = mods::rescan_preserving_enabled(&mut self.mods, &self.mod_dirs);
    }

    /// Re-scan the remembered mod folders, preserving enabled states
    /// the user toggled this session.
    pub fn rescan_mods(&mut self) {
        if self.mod_dirs.is_empty() {
            self.mod_dirs = mods::default_mod_dirs();
        }
        self.mods_scanned = true;
        self.scan_errors = mods::rescan_preserving_enabled(&mut self.mods, &self.mod_dirs);
    }
}

pub type SharedState = Arc<Mutex<EngineState>>;

// ---------------------------------------------------------------------------
// JSON-RPC 2.0 plumbing
// ---------------------------------------------------------------------------

fn rpc_ok(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn rpc_err(id: &Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// Handle one parsed JSON-RPC request object.
/// Returns `None` for notifications (requests without an `id`).
pub fn handle_request(state: &SharedState, req: &Value) -> Option<Value> {
    let request_id = req.get("id");
    let valid_id = request_id.is_none_or(|id| id.is_null() || id.is_string() || id.is_number());
    let valid_params = req
        .get("params")
        .is_none_or(|params| params.is_object() || params.is_array());
    let id = if valid_id {
        request_id.cloned().unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    let valid_request = req.is_object()
        && req.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
        && req.get("method").and_then(Value::as_str).is_some()
        && valid_id
        && valid_params;
    if !valid_request {
        return Some(rpc_err(&Value::Null, -32600, "Invalid Request"));
    }
    let is_notification = req.get("id").is_none();
    let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or(Value::Null);

    let response = match method {
        "initialize" => rpc_ok(&id, initialize_result()),
        "ping" => rpc_ok(&id, json!({})),
        "tools/list" => rpc_ok(&id, json!({ "tools": tool_definitions() })),
        "tools/call" => match call_tool(state, &params) {
            Ok(result) => rpc_ok(
                &id,
                json!({ "content": [{ "type": "text", "text": serde_json::to_string(&result).unwrap_or_default() }] }),
            ),
            Err(message) => {
                let tool = params
                    .get("name")
                    .and_then(|n| n.as_str())
                    .unwrap_or("tools/call");
                if let Ok(mut s) = state.lock() {
                    s.log_error(tool, &message);
                }
                rpc_err(&id, -32602, &message)
            }
        },
        "" => rpc_err(&id, -32600, "Invalid Request: missing \"method\""),
        _ => rpc_err(&id, -32601, &format!("Method not found: {method}")),
    };

    if is_notification {
        None
    } else {
        Some(response)
    }
}

/// Handle raw request text (one JSON-RPC request, or a batch array).
/// Returns `None` when there is nothing to reply to (notifications only).
pub fn handle_json_str(state: &SharedState, text: &str) -> Option<String> {
    let parsed: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(e) => {
            return Some(
                serde_json::to_string(&rpc_err(&Value::Null, -32700, &format!("Parse error: {e}")))
                    .unwrap(),
            );
        }
    };
    if let Some(batch) = parsed.as_array() {
        if batch.is_empty() {
            return Some(
                serde_json::to_string(&rpc_err(
                    &Value::Null,
                    -32600,
                    "Invalid Request: empty batch",
                ))
                .unwrap(),
            );
        }
        let mut out = Vec::new();
        for req in batch {
            if let Some(resp) = handle_request(state, req) {
                out.push(resp);
            }
        }
        if out.is_empty() {
            None
        } else {
            Some(serde_json::to_string(&Value::Array(out)).unwrap())
        }
    } else {
        handle_request(state, &parsed).map(|v| serde_json::to_string(&v).unwrap())
    }
}

fn initialize_result() -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": { "tools": {} },
        "serverInfo": { "name": SERVER_NAME, "version": SERVER_VERSION },
        "instructions": "This server speaks Lua AND STANBEYOND Basic — both first-class (SPEC §2). Call get_lua_reference for the full Lua engine API reference and get_basic_reference for the full STANBEYOND Basic language reference before writing any code in either language, and get_glb_workflow for the 3D-model (GLB) tab workflow (dataset 1 library search, dataset 2 RAG code-gen). Write Lua or STANBEYOND Basic as the user asks; run_lua executes Lua against the live scene, run_basic transpiles Basic to Lua and executes it the same way, create_script stores a named \"lua\" or \"basic\" script (validated first). Use list_controls / bind_action / get_bindings for input devices and action bindings. Visual scripting is linear When / If / Do event rows (add_event_row) — never a node graph.",
    })
}

// ---------------------------------------------------------------------------
// Tool definitions (MCP tools/list)
// ---------------------------------------------------------------------------

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": required,
        },
    })
}

/// Full tool catalogue, in the order the spec lists them.
pub fn tool_definitions() -> Vec<Value> {
    vec![
        tool(
            "create_object",
            "Create a game object in the current scene. Lua: create_object(\"name\", \"sprite\", x, y, z) / create_object(\"name\", \"model\", x, y, z) — see get_lua_reference. Basic: CREATE SPRITE \"name\" / CREATE MODEL \"name\", \"asset.glb\" / CREATE BOX \"name\" (also CREATE LIGHT / CAMERA / TEXT) — see get_basic_reference.",
            json!({
                "id": { "type": "string", "description": "Optional explicit id; generated as obj-N when omitted." },
                "name": { "type": "string" },
                "kind": { "type": "string", "enum": ["sprite_2d", "model_3d", "box_3d", "light", "camera", "text"] },
                "asset": { "type": "string", "description": "Asset path, e.g. models/tree.glb or sprites/coin.png." },
                "position": { "type": "array", "items": { "type": "number" }, "description": "[x, y, z], default [0, 0, 0]." },
            }),
            &[],
        ),
        tool(
            "move_object",
            "Move an object to a new position.",
            json!({
                "id": { "type": "string" },
                "position": { "type": "array", "items": { "type": "number" }, "description": "[x, y, z]." },
                "x": { "type": "number" },
                "y": { "type": "number" },
                "z": { "type": "number" },
            }),
            &["id"],
        ),
        tool(
            "set_property",
            "Set one property of an object: name, visible, asset, position, rotation, or scale. Enemy tuning (item 12): enemy.health, enemy.max_health, enemy.speed, enemy.spawn_rate, enemy.damage — each creates the object's EnemyComponent (defaults health 100, max_health 100, speed 3, spawn_rate 1, damage 10) when it has none, and writes the real field (never physics mass). Lua: set_property(\"name\", \"visible\", true) / set_property(\"name\", \"x\", 5) — keys x/y/z, rotation_x/y/z, scale_x/y/z, visible, name, asset, plus physics/light/material keys; see get_lua_reference. Basic: SET \"name\", \"property\", value — e.g. SET \"Hero\", \"visible\", true. See get_basic_reference.",
            json!({
                "id": { "type": "string" },
                "property": { "type": "string", "enum": ["name", "visible", "asset", "position", "rotation", "scale", "enemy.health", "enemy.max_health", "enemy.speed", "enemy.spawn_rate", "enemy.damage"] },
                "value": { "description": "New value: string for name/asset, boolean for visible, [x, y, z] for position/rotation/scale, number >= 0 for the enemy.* keys." },
            }),
            &["id", "property", "value"],
        ),
        tool(
            "add_event_row",
            "Add a linear When / If / Do event row (dropdown values only, no node graph). Lua: add_event_row(\"on_collision\", \"is_visible\", \"add_score\", \"Player,Coin\", \"Coin\", nil, \"10\") — see get_lua_reference. Basic: ON COLLISION \"Player\", \"Coin\" ... IF VISIBLE \"Coin\" THEN ADD SCORE 10 ... ENDON (reference section 8; the v0.1 transpiler does not run ON/ENDON yet — this tool is the working form). See get_basic_reference.",
            json!({
                "when": { "type": "string", "description": "e.g. on_collision, on_key_press, on_start, every_frame." },
                "condition": { "type": "string", "description": "e.g. is_visible, score_greater_than, always." },
                "action": { "type": "string", "description": "e.g. play_sound, add_score, destroy_object, move_to." },
                "when_arg": { "type": "string" },
                "condition_arg": { "type": "string" },
                "action_target": { "type": "string" },
                "action_arg": { "type": "string" },
                "enabled": { "type": "boolean" },
            }),
            &["when", "condition", "action"],
        ),
        tool(
            "set_physics",
            "Set physics properties of an object (mass, friction, bounce, gravity, shape, CCD) and enemy tuning (enemy_health, enemy_max_health, enemy_speed, enemy_spawn_rate, enemy_damage — the real EnemyComponent fields, item 12; enemy_health has an optional expected_enemy_health compare-and-set guard, mirroring expected_mass_kg). Lua: set_property(\"Player\", \"mass\", 2.0) / set_property(\"Player\", \"bounce\", 0.2) — see get_lua_reference. Basic: SET PHYSICS \"Player\", \"mass\", 2.0 (reference section 6; the v0.1 transpiler does not run SET PHYSICS yet — use this tool). See get_basic_reference.",
            json!({
                "id": { "type": "string" },
                "enabled": { "type": "boolean" },
                "is_static": { "type": "boolean" },
                "mass_kg": { "type": "number" },
                "expected_mass_kg": { "type": "number", "description": "Optional compare-and-set guard: only update mass_kg if its current value exactly matches this captured value." },
                "friction": { "type": "number" },
                "restitution": { "type": "number" },
                "gravity_scale": { "type": "number" },
                "ccd": { "type": "boolean" },
                "shape": { "type": "string", "enum": ["sphere", "box", "capsule", "mesh", "plane"] },
                "enemy_health": { "type": "number", "description": "Enemy health (real field, >= 0). Creates the EnemyComponent with defaults when the object has none." },
                "enemy_max_health": { "type": "number" },
                "enemy_speed": { "type": "number" },
                "enemy_spawn_rate": { "type": "number" },
                "enemy_damage": { "type": "number" },
                "expected_enemy_health": { "type": "number", "description": "Optional compare-and-set guard: only update enemy_health if its current value exactly matches this captured value. Requires enemy_health." },
            }),
            &["id"],
        ),
        tool(
            "import_glb",
            "Parse a .glb file (real mesh parse via the importers crate) and add it to the scene as a Model3d object, reporting real geometry: mesh_count, vertex_count, triangle_count, material_count, mesh_info (extents / convexity). A file whose meshes do not parse is rejected. Lua: import_glb(\"models/dragon.glb\", \"Dragon Boss\") registers only — it does NOT validate the file; this tool does (see get_lua_reference). Basic: IMPORT GLB \"models/dragon.glb\", \"Dragon Boss\" then CREATE MODEL \"Dragon Boss\", \"models/dragon.glb\" (reference section 11; IMPORT GLB is a reference-level statement — this tool is the working form). See get_basic_reference and get_glb_workflow.",
            json!({
                "path": { "type": "string", "description": "Filesystem path to the .glb file." },
                "name": { "type": "string" },
            }),
            &["path"],
        ),
        tool(
            "import_model",
            "Parse a 3D model file (.glb, .gltf, or .obj) with the importers crate and add it to the scene as a Model3d object, reporting real geometry: mesh_count, vertex_count, triangle_count, material_count, mesh_info. A file whose meshes do not parse is rejected.",
            json!({
                "path": { "type": "string", "description": "Filesystem path to the model file." },
                "name": { "type": "string" },
            }),
            &["path"],
        ),
        tool(
            "run_play_test",
            "Step the scene for a play test. LIVE when the host app injected a real physics stepper (in-process editor hosting: live_physics true, positions integrated); SIMULATED in the standalone server (no stepper attached: advances a tick counter and returns current positions unchanged, live_physics false). It never fakes physics. Lua: there is no play-test global — use this tool (see get_lua_reference). Basic: PLAY (keyword listed in the reference section 2; the v0.1 transpiler does not run PLAY yet — use this tool).",
            json!({
                "steps": { "type": "integer", "description": "Fixed steps to advance (default 1, max 1000)." },
            }),
            &[],
        ),
        tool(
            "read_scene",
            "Return the full current scene as JSON.",
            json!({}),
            &[],
        ),
        tool(
            "list_objects",
            "List all objects in the current scene with id, name, kind, position and visibility.",
            json!({}),
            &[],
        ),
        tool(
            "get_errors",
            "Return the log of failed tool calls (tool + message).",
            json!({}),
            &[],
        ),
        tool(
            "snapshot",
            "Return a scene-state snapshot (scene JSON + object count + tick). This is scene state, NOT a pixel screenshot — a real screenshot is renderer work and is not available in v0.1.",
            json!({}),
            &[],
        ),
        tool(
            "delete_object",
            "DESTRUCTIVE: delete an object from the scene. Requires explicit \"confirm\": true in arguments; refused without it.",
            json!({
                "id": { "type": "string" },
                "confirm": { "type": "boolean", "description": "Must be true. The call is refused without it." },
            }),
            &["id"],
        ),
        tool(
            "list_mods",
            "List detected mods/addons/scripts from mods/, addons/, scripts/ with name, kind, source folder, enabled state, version, and engine-version compatibility.",
            json!({
                "rescan": { "type": "boolean", "description": "Re-scan the mod folders first (default false; the first call scans automatically)." },
            }),
            &[],
        ),
        tool(
            "enable_mod",
            "Enable a mod/addon/script by name. Enabling a NATIVE (.dll/.so) mod is trusted-code opt-in: it returns the trusted-code warning and requires explicit \"confirm\": true; refused without it.",
            json!({
                "name": { "type": "string" },
                "confirm": { "type": "boolean", "description": "Must be true to enable a native mod. JSON/script mods do not need it." },
            }),
            &["name"],
        ),
        tool(
            "disable_mod",
            "Disable a mod/addon/script by name. No confirmation needed (safe direction).",
            json!({
                "name": { "type": "string" },
            }),
            &["name"],
        ),
        tool(
            "load_json_mod",
            "Validate a JSON mod file against the schema (manifest + objects + events + materials) and load it into the scene. Returns what it added, or a readable validation error; nothing is applied on error.",
            json!({
                "path": { "type": "string", "description": "Filesystem path to the JSON mod file." },
            }),
            &["path"],
        ),
        tool(
            "install_mod_pack",
            "Install a mod pack (.zip / .sbmod single-file bundle: root manifest.json + mod files + assets). Takes a pack file path or base64-encoded pack bytes. Validates zip magic, root manifest, and engine-version compatibility, rejects path traversal, and installs into mods/. Refuses to overwrite an already-installed mod of the same name without explicit \"confirm\": true.",
            json!({
                "path": { "type": "string", "description": "Filesystem path to the .zip / .sbmod pack file." },
                "base64": { "type": "string", "description": "Base64-encoded pack bytes (alternative to path; exactly one of path/base64)." },
                "confirm": { "type": "boolean", "description": "Must be true to overwrite an already-installed mod of the same name." },
            }),
            &[],
        ),
        tool(
            "get_basic_reference",
            "Return the full STANBEYOND Basic language reference the connected AI must write: syntax, keywords, types, control flow, object/physics/lighting calls, one 2D + one 3D example, event-row equivalents. Loaded from crates/scripting/STANBEYOND-BASIC.md when available (env override STANBEYOND_BASIC_REF wins), else an embedded fallback cheat-sheet; the result says which source was used. Call this before writing any Basic code.",
            json!({}),
            &[],
        ),
        tool(
            "get_lua_reference",
            "Return the full Lua engine API reference the connected AI must write: Lua 5.4 syntax, the engine globals (objects, physics, lighting, input, events, GLB import), one 2D + one 3D example. Loaded from crates/scripting/LUA-API.md when available (env override LUA_API_REF wins), else an embedded fallback cheat-sheet verified against the engine; the result says which source was used. Call this before writing any Lua code.",
            json!({}),
            &[],
        ),
        tool(
            "run_lua",
            "Execute a Lua snippet against the live scene (genuine execution, not validation-only): the snippet runs on the scripting crate's Lua 5.4 engine seeded with the current scene, and the scene is written back on success. Lua: create_object / move_object / set_property / add_event_row / import_glb — see get_lua_reference before writing code. On a Lua error nothing is applied and the error is returned. Control calls inside the snippet (bind_control, ...) affect only that run's private bindings, never the server's bindings — use bind_action for those. Each Lua/Basic run is capped at 5,000,000 VM instructions and 64 MiB of Lua memory. The instruction cap is not a wall-clock deadline for an individual built-in C call; script-visible debug/package/coroutine libraries and dofile/loadfile are disabled, and io/os are not loaded.",
            json!({
                "code": { "type": "string", "description": "Lua source to execute." },
            }),
            &["code"],
        ),
        tool(
            "run_basic",
            "Execute a STANBEYOND Basic snippet against the live scene: it is transpiled to Lua and then executed exactly like run_lua (genuine execution, scene written back on success, nothing applied on error). Basic: CREATE / MOVE / SET / PRINT / IF / FOR / WHILE / ON ... ENDON — see get_basic_reference before writing code. A transpiler error (with line number) or a Lua error is returned and nothing is applied. Same 5,000,000 VM-instruction and 64 MiB memory caps as run_lua; not a wall-clock deadline for an individual built-in C call.",
            json!({
                "code": { "type": "string", "description": "STANBEYOND Basic source to execute." },
            }),
            &["code"],
        ),
        tool(
            "create_script",
            "Store a named script in server memory for the session (language dropdown: \"lua\" | \"basic\"). Lua must parse and run cleanly on a throwaway empty scene; Basic must transpile cleanly and its Lua must run cleanly the same way — otherwise the script is rejected with a readable error and nothing is stored. The stored script is NOT executed against the live scene and NOT written to disk: persisting it to scripts/ is an editor step, not an MCP action. A name already stored is rejected (no overwrite).",
            json!({
                "name": { "type": "string", "description": "Script name (unique among stored scripts)." },
                "language": { "type": "string", "enum": ["lua", "basic"], "description": "Script language." },
                "code": { "type": "string", "description": "Script source in the chosen language." },
            }),
            &["name", "language", "code"],
        ),
        tool(
            "get_glb_workflow",
            "Return the 3D Modeling Tab GLB workflow: Dataset 1 library search over 3,918 GLBs in 40 domains (ccore/ThreeJS-3D-GLB-Assets), Dataset 2 RAG code-gen (Three.js code -> GLB export -> validate -> import, ccore/ThreeJS-3D-Scenes 4,146 scenes), the 40-domain list with its verification split, and when to use import_glb vs create_object vs set_property.",
            json!({}),
            &[],
        ),
        tool(
            "list_controls",
            "List detected input devices (keyboard + mouse on desktop, from the builtin detector, plus any hot-plug state the server holds) and the current bindings per action for the active profile.",
            json!({}),
            &[],
        ),
        tool(
            "bind_action",
            "Bind a game action to an input. The action must be one of the known default actions (move_up, move_down, move_left, move_right, jump, interact, attack, pause). The input is an InputCode JSON object such as {\"key\": \"Space\"}, {\"mouse_button\": \"Left\"}, {\"gamepad_button\": \"A\"}, {\"gamepad_axis\": [\"LeftStickX\", 1]}, or {\"touch\": \"Tap\"} — or a plain key-name string such as \"Space\". Without \"replace\" the binding is added as an alternate (multiple bindings per action are allowed); with \"replace\": true all bindings for the action are replaced by this one. Mutates only the in-memory project bindings; nothing is written to disk.",
            json!({
                "action": { "type": "string", "description": "Game action, e.g. jump, move_up, pause." },
                "input": { "description": "InputCode JSON object, or a key-name string." },
                "device_id": { "type": "string", "description": "Optional device id the binding is tied to (must be a detected device; omit for \"any\")." },
                "replace": { "type": "boolean", "description": "True = replace ALL bindings for the action with this one (remap); false (default) = add as an alternate." },
            }),
            &["action", "input"],
        ),
        tool(
            "get_bindings",
            "Return the full active control profile (or a named profile) as JSON: profile name + its bindings (action -> input + device).",
            json!({
                "profile": { "type": "string", "description": "Profile name (default: the active profile)." },
            }),
            &[],
        ),
        tool(
            "set_frame_gen",
            "Set the scene's frame-generation mode: off, auto, fsr, or dlss (case-insensitive). DLSS is selectable: it activates renderer-side (NGX init + feature creation) when the scene runs, and on hardware without an RTX GPU activation fails with a clear error and frame generation falls back to Off (Auto falls back to FSR if proven, else Off) — selecting it here never claims it works. FSR is not integrated yet, so selecting fsr resolves to off.",
            json!({
                "mode": { "type": "string", "enum": ["off", "auto", "fsr", "dlss"], "description": "Frame-generation mode (case-insensitive)." },
            }),
            &["mode"],
        ),
        tool(
            "get_frame_gen_status",
            "Report the scene's frame-generation setting: the requested mode, the four modes with whether each is selectable, and the honest DLSS/FSR notes. Renderer-side activation state (whether DLSS actually activated, the last activation error) is NOT visible from the MCP server — the editor/renderer surface shows it. This tool never claims DLSS is running.",
            json!({}),
            &[],
        ),
    ]
}

/// Names of every tool, for tests and the README check.
pub fn tool_names() -> Vec<&'static str> {
    vec![
        "create_object",
        "move_object",
        "set_property",
        "add_event_row",
        "set_physics",
        "import_glb",
        "import_model",
        "run_play_test",
        "read_scene",
        "list_objects",
        "get_errors",
        "snapshot",
        "delete_object",
        "list_mods",
        "enable_mod",
        "disable_mod",
        "load_json_mod",
        "install_mod_pack",
        "get_basic_reference",
        "get_lua_reference",
        "run_lua",
        "run_basic",
        "create_script",
        "get_glb_workflow",
        "list_controls",
        "bind_action",
        "get_bindings",
        "set_frame_gen",
        "get_frame_gen_status",
    ]
}

// ---------------------------------------------------------------------------
// Tool dispatch + implementations
// ---------------------------------------------------------------------------

fn call_tool(state: &SharedState, params: &Value) -> Result<Value, String> {
    let name = params
        .get("name")
        .and_then(|n| n.as_str())
        .ok_or_else(|| "tools/call requires params.name (string)".to_string())?;
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    if !args.is_object() {
        return Err("tools/call params.arguments must be an object".to_string());
    }
    match name {
        "create_object" => tool_create_object(state, &args),
        "move_object" => tool_move_object(state, &args),
        "set_property" => tool_set_property(state, &args),
        "add_event_row" => tool_add_event_row(state, &args),
        "set_physics" => tool_set_physics(state, &args),
        "import_glb" => tool_import(state, &args, Some("glb")),
        "import_model" => tool_import(state, &args, None),
        "run_play_test" => tool_run_play_test(state, &args),
        "read_scene" => tool_read_scene(state),
        "list_objects" => tool_list_objects(state),
        "get_errors" => tool_get_errors(state),
        "snapshot" => tool_snapshot(state),
        "delete_object" => tool_delete_object(state, &args),
        "list_mods" => tool_list_mods(state, &args),
        "enable_mod" => tool_enable_mod(state, &args),
        "disable_mod" => tool_disable_mod(state, &args),
        "load_json_mod" => mods::apply_json_mod(state, &req_str(&args, "path")?),
        "install_mod_pack" => tool_install_mod_pack(state, &args),
        "get_basic_reference" => tool_get_basic_reference(),
        "get_lua_reference" => tool_get_lua_reference(),
        "run_lua" => tool_run_lua(state, &args),
        "run_basic" => tool_run_basic(state, &args),
        "create_script" => tool_create_script(state, &args),
        "get_glb_workflow" => tool_get_glb_workflow(),
        "list_controls" => tool_list_controls(state),
        "bind_action" => tool_bind_action(state, &args),
        "get_bindings" => tool_get_bindings(state, &args),
        "set_frame_gen" => tool_set_frame_gen(state, &args),
        "get_frame_gen_status" => tool_get_frame_gen_status(state),
        other => Err(format!("Unknown tool: {other}")),
    }
}

// --- argument helpers ---

fn req_str(args: &Value, key: &str) -> Result<String, String> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| format!("Missing or invalid required string argument: \"{key}\""))
}

fn opt_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

fn opt_bool(args: &Value, key: &str) -> Option<bool> {
    args.get(key).and_then(|v| v.as_bool())
}

fn checked_opt_str<'a>(args: &'a Value, key: &str) -> Result<Option<&'a str>, String> {
    match args.get(key) {
        None => Ok(None),
        Some(value) => value
            .as_str()
            .map(Some)
            .ok_or_else(|| format!("Argument '{key}' must be a string")),
    }
}

fn checked_opt_bool(args: &Value, key: &str) -> Result<Option<bool>, String> {
    match args.get(key) {
        None => Ok(None),
        Some(value) => value
            .as_bool()
            .map(Some)
            .ok_or_else(|| format!("Argument '{key}' must be a boolean")),
    }
}

fn checked_opt_f32(args: &Value, key: &str) -> Result<Option<f32>, String> {
    let Some(value) = args.get(key) else {
        return Ok(None);
    };
    let number = value
        .as_f64()
        .ok_or_else(|| format!("Argument '{key}' must be a number"))?;
    if !number.is_finite() || number < f32::MIN as f64 || number > f32::MAX as f64 {
        return Err(format!("Argument '{key}' must be a finite 32-bit number"));
    }
    Ok(Some(number as f32))
}

fn parse_vec3(v: &Value) -> Result<Vec3, String> {
    let arr = v
        .as_array()
        .ok_or_else(|| "Expected an array [x, y, z]".to_string())?;
    if arr.len() != 3 {
        return Err("Expected an array [x, y, z]".to_string());
    }
    let mut out = [0f32; 3];
    for (i, item) in arr.iter().enumerate() {
        let number = item
            .as_f64()
            .ok_or_else(|| "Position components must be numbers".to_string())?;
        if !number.is_finite() || number < f32::MIN as f64 || number > f32::MAX as f64 {
            return Err("Position components must be finite 32-bit numbers".to_string());
        }
        out[i] = number as f32;
    }
    Ok(Vec3::new(out[0], out[1], out[2]))
}

fn opt_vec3(args: &Value, key: &str) -> Result<Option<Vec3>, String> {
    match args.get(key) {
        Some(v) => parse_vec3(v).map(Some),
        None => Ok(None),
    }
}

fn parse_kind(s: &str) -> Result<ObjectKind, String> {
    match s.to_ascii_lowercase().as_str() {
        "sprite_2d" | "sprite2d" | "sprite" => Ok(ObjectKind::Sprite2d),
        "model_3d" | "model3d" | "model" => Ok(ObjectKind::Model3d),
        "box_3d" | "box3d" | "box" => Ok(ObjectKind::Box3d),
        "light" => Ok(ObjectKind::Light),
        "camera" => Ok(ObjectKind::Camera),
        "text" => Ok(ObjectKind::Text),
        other => Err(format!(
            "Unknown object kind: \"{other}\" (expected sprite_2d, model_3d, box_3d, light, camera, or text)"
        )),
    }
}

fn parse_shape(s: &str) -> Result<Shape, String> {
    match s.to_ascii_lowercase().as_str() {
        "sphere" => Ok(Shape::Sphere),
        "box" => Ok(Shape::Box),
        "capsule" => Ok(Shape::Capsule),
        "mesh" => Ok(Shape::Mesh),
        "plane" => Ok(Shape::Plane),
        other => Err(format!(
            "Unknown physics shape: \"{other}\" (expected sphere, box, capsule, mesh, or plane)"
        )),
    }
}

fn object_summary(o: &GameObject) -> Value {
    json!({
        "id": o.id,
        "name": o.name,
        "kind": o.kind,
        "asset": o.asset,
        "position": [o.position.x, o.position.y, o.position.z],
        "rotation": [o.rotation.x, o.rotation.y, o.rotation.z],
        "scale": [o.scale.x, o.scale.y, o.scale.z],
        "visible": o.visible,
    })
}

fn find_object_mut<'a>(scene: &'a mut Scene, id: &str) -> Result<&'a mut GameObject, String> {
    scene
        .objects
        .iter_mut()
        .find(|o| o.id == id)
        .ok_or_else(|| format!("No object with id \"{id}\" in the current scene"))
}

// --- tools ---

fn tool_create_object(state: &SharedState, args: &Value) -> Result<Value, String> {
    let name = checked_opt_str(args, "name")?
        .unwrap_or("Object")
        .to_string();
    let kind = checked_opt_str(args, "kind")?
        .map(parse_kind)
        .transpose()?
        .unwrap_or(ObjectKind::Sprite2d);
    let position = opt_vec3(args, "position")?.unwrap_or_else(Vec3::zero);
    let asset = checked_opt_str(args, "asset")?.map(str::to_owned);
    let requested_id = checked_opt_str(args, "id")?.map(str::to_owned);
    let mut s = state
        .lock()
        .map_err(|e| format!("State lock poisoned: {e}"))?;
    let id = match requested_id {
        Some(wanted) => {
            if s.scene.objects.iter().any(|o| o.id == wanted) {
                return Err(format!("An object with id \"{wanted}\" already exists"));
            }
            if let Some(n) = wanted
                .strip_prefix("obj-")
                .and_then(|n| n.parse::<u64>().ok())
            {
                s.next_id = s.next_id.max(n.saturating_add(1));
            }
            wanted
        }
        None => s.fresh_id()?,
    };
    let obj = GameObject {
        id: id.clone(),
        name,
        kind,
        asset,
        position,
        rotation: Vec3::zero(),
        scale: Vec3::new(1.0, 1.0, 1.0),
        visible: true,
        physics: PhysicsProps::default(),
        behaviours: Default::default(),
        light: None,
        camera_settings: (kind == ObjectKind::Camera).then_some(Default::default()),
        material: Material::default(),
        auto_collider: AutoCollider::default(),
        video: None,
        enemy: None,
        soft_body: None,
    };
    s.scene.objects.push(obj);
    let created = s.scene.objects.last().unwrap();
    Ok(json!({ "created": object_summary(created), "object_count": s.scene.objects.len() }))
}

fn tool_move_object(state: &SharedState, args: &Value) -> Result<Value, String> {
    let id = req_str(args, "id")?;
    let position = match opt_vec3(args, "position")? {
        Some(p) => p,
        None => {
            let x = checked_opt_f32(args, "x")?.ok_or_else(|| {
                "move_object needs \"position\": [x, y, z] or x/y/z fields".to_string()
            })?;
            let y = checked_opt_f32(args, "y")?.ok_or_else(|| {
                "move_object needs \"position\": [x, y, z] or x/y/z fields".to_string()
            })?;
            let z = checked_opt_f32(args, "z")?.ok_or_else(|| {
                "move_object needs \"position\": [x, y, z] or x/y/z fields".to_string()
            })?;
            Vec3::new(x, y, z)
        }
    };
    let mut s = state
        .lock()
        .map_err(|e| format!("State lock poisoned: {e}"))?;
    let obj = find_object_mut(&mut s.scene, &id)?;
    obj.position = position;
    Ok(json!({ "id": id, "position": [position.x, position.y, position.z] }))
}

fn tool_set_property(state: &SharedState, args: &Value) -> Result<Value, String> {
    let id = req_str(args, "id")?;
    let property = req_str(args, "property")?;
    let value = args
        .get("value")
        .cloned()
        .ok_or_else(|| "set_property requires a \"value\" argument".to_string())?;
    let mut s = state
        .lock()
        .map_err(|e| format!("State lock poisoned: {e}"))?;
    let obj = find_object_mut(&mut s.scene, &id)?;
    match property.as_str() {
        "name" => {
            obj.name = value
                .as_str()
                .ok_or_else(|| "Property \"name\" needs a string value".to_string())?
                .to_string();
        }
        "visible" => {
            obj.visible = value
                .as_bool()
                .ok_or_else(|| "Property \"visible\" needs a boolean value".to_string())?;
        }
        "asset" => {
            obj.asset = match &value {
                Value::Null => None,
                Value::String(text) => Some(text.clone()),
                _ => return Err("Property \"asset\" needs a string value or null".to_string()),
            };
        }
        "position" => obj.position = parse_vec3(&value)?,
        "rotation" => obj.rotation = parse_vec3(&value)?,
        "scale" => obj.scale = parse_vec3(&value)?,
        // Enemy tuning (item 12): the real EnemyComponent fields.
        // Setting one creates the component (with its defaults) when
        // the object has none. Health is health — never physics mass.
        "enemy.health" | "enemy.max_health" | "enemy.speed" | "enemy.spawn_rate"
        | "enemy.damage" => {
            let v = checked_enemy_value(&value, property.as_str())?;
            let enemy = obj.enemy.get_or_insert_with(EnemyComponent::default);
            match property.as_str() {
                "enemy.health" => enemy.health = v,
                "enemy.max_health" => enemy.max_health = v,
                "enemy.speed" => enemy.speed = v,
                "enemy.spawn_rate" => enemy.spawn_rate = v,
                _ => enemy.damage = v, // "enemy.damage"
            }
        }
        other => {
            return Err(format!(
                "Unknown property: \"{other}\" (expected name, visible, asset, position, rotation, scale, enemy.health, enemy.max_health, enemy.speed, enemy.spawn_rate, or enemy.damage)"
            ));
        }
    }
    let summary = object_summary(obj);
    Ok(json!({ "id": id, "property": property, "value": value, "object": summary }))
}

/// Validate one enemy-component value for `set_property`: a finite
/// 32-bit number, >= 0 (0 health = dead; a negative stat is never
/// meaningful).
fn checked_enemy_value(value: &Value, property: &str) -> Result<f32, String> {
    let number = value
        .as_f64()
        .ok_or_else(|| format!("Property \"{property}\" needs a number value"))?;
    if !number.is_finite() || number < f32::MIN as f64 || number > f32::MAX as f64 {
        return Err(format!(
            "Property \"{property}\" must be a finite 32-bit number"
        ));
    }
    let v = number as f32;
    if v < 0.0 {
        return Err(format!("Property \"{property}\" must be >= 0 (got {v})"));
    }
    Ok(v)
}

fn tool_add_event_row(state: &SharedState, args: &Value) -> Result<Value, String> {
    let mut row = EventRow::new(
        &req_str(args, "when")?,
        &req_str(args, "condition")?,
        &req_str(args, "action")?,
    );
    row.when_arg = opt_str(args, "when_arg");
    row.condition_arg = opt_str(args, "condition_arg");
    row.action_target = opt_str(args, "action_target");
    row.action_arg = opt_str(args, "action_arg");
    if let Some(enabled) = opt_bool(args, "enabled") {
        row.enabled = enabled;
    }
    let mut s = state
        .lock()
        .map_err(|e| format!("State lock poisoned: {e}"))?;
    s.scene.events.push(row);
    let index = s.scene.events.len() - 1;
    let added = s.scene.events[index].clone();
    Ok(json!({ "index": index, "event": added, "event_count": s.scene.events.len() }))
}

fn tool_set_physics(state: &SharedState, args: &Value) -> Result<Value, String> {
    let id = req_str(args, "id")?;
    let enabled = checked_opt_bool(args, "enabled")?;
    let is_static = checked_opt_bool(args, "is_static")?;
    let mass_kg = checked_opt_f32(args, "mass_kg")?;
    let expected_mass_kg = checked_opt_f32(args, "expected_mass_kg")?;
    if expected_mass_kg.is_some() && mass_kg.is_none() {
        return Err("expected_mass_kg requires mass_kg".to_string());
    }
    let friction = checked_opt_f32(args, "friction")?;
    let restitution = checked_opt_f32(args, "restitution")?;
    let gravity_scale = checked_opt_f32(args, "gravity_scale")?;
    let ccd = checked_opt_bool(args, "ccd")?;
    let shape = checked_opt_str(args, "shape")?
        .map(parse_shape)
        .transpose()?;
    // Enemy tuning (item 12): the real EnemyComponent fields, set
    // atomically alongside the physics fields. `expected_enemy_health`
    // is the compare-and-set guard for `enemy_health`, mirroring
    // `expected_mass_kg` — the AI balancer's stale-suggestion check
    // guards the real health value, never mass.
    let enemy_health = checked_opt_f32(args, "enemy_health")?;
    let enemy_max_health = checked_opt_f32(args, "enemy_max_health")?;
    let enemy_speed = checked_opt_f32(args, "enemy_speed")?;
    let enemy_spawn_rate = checked_opt_f32(args, "enemy_spawn_rate")?;
    let enemy_damage = checked_opt_f32(args, "enemy_damage")?;
    let expected_enemy_health = checked_opt_f32(args, "expected_enemy_health")?;
    if expected_enemy_health.is_some() && enemy_health.is_none() {
        return Err("expected_enemy_health requires enemy_health".to_string());
    }
    for (name, v) in [
        ("enemy_health", enemy_health),
        ("enemy_max_health", enemy_max_health),
        ("enemy_speed", enemy_speed),
        ("enemy_spawn_rate", enemy_spawn_rate),
        ("enemy_damage", enemy_damage),
    ] {
        if let Some(v) = v {
            if v < 0.0 {
                return Err(format!("Argument '{name}' must be >= 0 (got {v})"));
            }
        }
    }
    let mut s = state
        .lock()
        .map_err(|e| format!("State lock poisoned: {e}"))?;
    let obj = find_object_mut(&mut s.scene, &id)?;
    if let Some(expected) = expected_mass_kg {
        if obj.physics.mass_kg != expected {
            return Err(format!(
                "stale physics update for '{id}': expected mass_kg {expected}, found {}",
                obj.physics.mass_kg
            ));
        }
    }
    if let Some(expected) = expected_enemy_health {
        // No EnemyComponent yet reads as the component default
        // (health 100.0) — see GameObject::enemy_stats.
        let current = obj.enemy_stats().health;
        if current != expected {
            return Err(format!(
                "stale physics update for '{id}': expected enemy health {expected}, found {current}"
            ));
        }
    }
    if let Some(v) = enabled {
        obj.physics.enabled = v;
    }
    if let Some(v) = is_static {
        obj.physics.is_static = v;
    }
    if let Some(v) = mass_kg {
        obj.physics.mass_kg = v;
    }
    if let Some(v) = friction {
        obj.physics.friction = v;
    }
    if let Some(v) = restitution {
        obj.physics.restitution = v;
    }
    if let Some(v) = gravity_scale {
        obj.physics.gravity_scale = v;
    }
    if let Some(v) = ccd {
        obj.physics.ccd = v;
    }
    if let Some(shape) = shape {
        obj.physics.shape = shape;
    }
    if enemy_health.is_some()
        || enemy_max_health.is_some()
        || enemy_speed.is_some()
        || enemy_spawn_rate.is_some()
        || enemy_damage.is_some()
    {
        let enemy = obj.enemy.get_or_insert_with(EnemyComponent::default);
        if let Some(v) = enemy_health {
            enemy.health = v;
        }
        if let Some(v) = enemy_max_health {
            enemy.max_health = v;
        }
        if let Some(v) = enemy_speed {
            enemy.speed = v;
        }
        if let Some(v) = enemy_spawn_rate {
            enemy.spawn_rate = v;
        }
        if let Some(v) = enemy_damage {
            enemy.damage = v;
        }
    }
    Ok(json!({ "id": id, "physics": obj.physics.clone(), "enemy": obj.enemy.clone() }))
}
/// Validate a model file's header/format. This is the FORMAT GATE
/// only (bad magic, truncated file, missing `asset` block, no
/// geometry lines in an OBJ): [`tool_import`] then parses the real
/// meshes via the `importers` crate, which is what rejects files
/// whose geometry does not parse.
/// Returns the detected format ("glb" | "gltf" | "obj").
fn validate_model_file(path: &str) -> Result<&'static str, String> {
    let bytes =
        std::fs::read(path).map_err(|e| format!("Cannot read model file \"{path}\": {e}"))?;
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "glb" => {
            if bytes.len() < 12 {
                return Err(format!(
                    "Invalid GLB \"{path}\": file is {} bytes, shorter than the 12-byte glTF header",
                    bytes.len()
                ));
            }
            if &bytes[0..4] != b"glTF" {
                return Err(format!(
                    "Invalid GLB \"{path}\": missing glTF magic header (first 4 bytes are not 'glTF')"
                ));
            }
            let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
            if version != 2 {
                return Err(format!(
                    "Invalid GLB \"{path}\": unsupported glTF version {version} (expected 2)"
                ));
            }
            let declared_len =
                u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
            if declared_len != bytes.len() {
                return Err(format!(
                    "Invalid GLB \"{path}\": header length {declared_len} does not match file size {}",
                    bytes.len()
                ));
            }
            if bytes.len() < 20 {
                return Err(format!("Invalid GLB \"{path}\": missing JSON chunk"));
            }
            {
                let chunk_len =
                    u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) as usize;
                if &bytes[16..20] != b"JSON" {
                    return Err(format!(
                        "Invalid GLB \"{path}\": first chunk is not a JSON chunk"
                    ));
                }
                if 20 + chunk_len > bytes.len() {
                    return Err(format!(
                        "Invalid GLB \"{path}\": JSON chunk overruns the file"
                    ));
                }
                let chunk = &bytes[20..20 + chunk_len];
                if serde_json::from_slice::<Value>(chunk).is_err() {
                    return Err(format!(
                        "Invalid GLB \"{path}\": JSON chunk is not valid JSON"
                    ));
                }
            }
            Ok("glb")
        }
        "gltf" => {
            let text = std::str::from_utf8(&bytes)
                .map_err(|_| format!("Invalid glTF \"{path}\": file is not valid UTF-8 text"))?;
            let doc: Value = serde_json::from_str(text)
                .map_err(|e| format!("Invalid glTF \"{path}\": not valid JSON: {e}"))?;
            if !doc.is_object() || doc.get("asset").is_none() {
                return Err(format!(
                    "Invalid glTF \"{path}\": JSON must be an object with an \"asset\" member"
                ));
            }
            Ok("gltf")
        }
        "obj" => {
            let text = std::str::from_utf8(&bytes)
                .map_err(|_| format!("Invalid OBJ \"{path}\": file is not valid UTF-8 text"))?;
            let looks_obj = text.lines().any(|line| {
                let l = line.trim_start();
                l.starts_with("v ") || l.starts_with("vn ") || l.starts_with("vt ")
                    || l.starts_with("f ") || l.starts_with("o ") || l.starts_with("g ")
                    || l.starts_with("mtllib ")
            });
            if !looks_obj {
                return Err(format!(
                    "Invalid OBJ \"{path}\": no vertex (v), face (f), object (o), or group (g) lines found"
                ));
            }
            Ok("obj")
        }
        "" => Err(format!(
            "Cannot import \"{path}\": no file extension (expected .glb, .gltf, or .obj)"
        )),
        other => Err(format!(
            "Unsupported model format \".{other}\" for \"{path}\" (v0.1 supports .glb, .gltf, .obj only)"
        )),
    }
}

fn tool_import(
    state: &SharedState,
    args: &Value,
    force_format: Option<&str>,
) -> Result<Value, String> {
    let path = req_str(args, "path")?;
    if let Some("glb") = force_format {
        if !path.to_ascii_lowercase().ends_with(".glb") {
            return Err(format!(
                "import_glb requires a .glb file, got \"{path}\" (use import_model for .gltf/.obj)"
            ));
        }
    }
    let format = validate_model_file(&path)?;
    // Real mesh parse (item 7): the header check above is only the
    // format gate. The importers crate parses the actual geometry;
    // a file whose meshes do not parse (bad accessors, missing
    // `asset` block, corrupt buffers) is rejected here with the
    // parser's error, and nothing is added to the scene.
    let model = importers::import_file(std::path::Path::new(&path))
        .map_err(|e| format!("Cannot parse model \"{path}\": {e}"))?;
    let stem = std::path::Path::new(&path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Model")
        .to_string();
    let name = opt_str(args, "name").unwrap_or(stem);
    let mut s = state
        .lock()
        .map_err(|e| format!("State lock poisoned: {e}"))?;
    let id = s.fresh_id()?;
    let mut obj = GameObject::model_3d(&id, &name, &path);
    // Collider pick from the REAL mesh analysis, exactly as
    // ImportedModel::to_game_object does it (naming stays the tool
    // caller's: `name` arg or file stem, not the model's internal
    // name). Dynamic by default, so a concave mesh picks ConvexHull.
    let picked = engine_core::pick_collider(ObjectKind::Model3d, model.mesh_info.as_ref(), false);
    obj.auto_collider.picked = Some(picked);
    obj.physics.shape = picked.to_shape();
    s.scene.objects.push(obj);
    Ok(json!({
        "id": id,
        "name": name,
        "kind": "model_3d",
        "path": path,
        "format": format,
        "mesh_count": model.mesh_count,
        "vertex_count": model.vertex_count,
        "triangle_count": model.triangle_count,
        "material_count": model.material_count,
        "mesh_info": model.mesh_info,
        "object_count": s.scene.objects.len(),
    }))
}

fn tool_run_play_test(state: &SharedState, args: &Value) -> Result<Value, String> {
    let steps = args
        .get("steps")
        .and_then(|v| v.as_u64())
        .unwrap_or(1)
        .clamp(1, 1000);
    // A host-injected stepper runs first (see `PhysicsStepper`):
    // real physics, positions synced back into the scene.
    let stepper = state
        .lock()
        .map(|s| s.physics_stepper.clone())
        .unwrap_or(None);
    if let Some(stepper) = stepper {
        let mut s = state
            .lock()
            .map_err(|e| format!("State lock poisoned: {e}"))?;
        let next_tick = s
            .tick
            .checked_add(steps)
            .ok_or_else(|| "play-test tick counter overflow".to_string())?;
        let scene_before_step = s.scene.clone();
        if stepper.0(&mut s.scene, steps) {
            s.tick = next_tick;
            let positions: Vec<Value> = s
                .scene
                .objects
                .iter()
                .map(|o| {
                    json!({ "id": o.id, "position": [o.position.x, o.position.y, o.position.z] })
                })
                .collect();
            return Ok(json!({
                "physics": "live",
                "live_physics": true,
                "tick": s.tick,
                "steps": steps,
                "dt_seconds": 1.0 / 60.0,
                "note": "LIVE play test: the host app's real physics stepper advanced the scene by the given fixed steps and synced positions back. No results are faked.",
                "objects": positions,
            }));
        }
        // Stepper declined (returned false): fall through to the
        // honest simulated path below, still reporting live false. Undo
        // any partial mutation so the fallback really leaves positions
        // unchanged as its result describes.
        s.scene = scene_before_step;
    }
    let mut s = state
        .lock()
        .map_err(|e| format!("State lock poisoned: {e}"))?;
    s.tick = s
        .tick
        .checked_add(steps)
        .ok_or_else(|| "play-test tick counter overflow".to_string())?;
    let positions: Vec<Value> = s
        .scene
        .objects
        .iter()
        .map(|o| json!({ "id": o.id, "position": [o.position.x, o.position.y, o.position.z] }))
        .collect();
    Ok(json!({
        "physics": "simulated",
        "live_physics": false,
        "tick": s.tick,
        "steps": steps,
        "dt_seconds": 1.0 / 60.0,
        "note": "SIMULATED play test: the physics crate has no stepping API in v0.1, so the tick advanced and positions are returned unchanged. No physics was integrated and no physics results are faked.",
        "objects": positions,
    }))
}

fn tool_read_scene(state: &SharedState) -> Result<Value, String> {
    let s = state
        .lock()
        .map_err(|e| format!("State lock poisoned: {e}"))?;
    // `play_stats` is built by hand: PlayStats deliberately has no
    // serde impls (runtime only, never saved into project JSON).
    let ps = &s.play_stats;
    Ok(json!({
        "scene": s.scene,
        "tick": s.tick,
        "play_stats": {
            "deaths": ps.deaths,
            "damage_taken": ps.damage_taken,
            "kills": ps.kills,
            "falls": ps.falls,
        },
    }))
}

/// Parse a frame-gen mode name (case-insensitive): off, auto,
/// fsr, dlss. Anything else is an error, never a silent
/// fallback to Auto.
fn parse_frame_gen_mode(raw: &str) -> Result<engine_core::FrameGenMode, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "off" => Ok(engine_core::FrameGenMode::Off),
        "auto" => Ok(engine_core::FrameGenMode::Auto),
        "fsr" => Ok(engine_core::FrameGenMode::Fsr),
        "dlss" => Ok(engine_core::FrameGenMode::Dlss),
        other => Err(format!(
            "Unknown frame-gen mode: \"{other}\" (expected off, auto, fsr, or dlss)"
        )),
    }
}

/// The serde (snake_case) name of a frame-gen mode.
fn frame_gen_mode_name(mode: engine_core::FrameGenMode) -> &'static str {
    match mode {
        engine_core::FrameGenMode::Off => "off",
        engine_core::FrameGenMode::Auto => "auto",
        engine_core::FrameGenMode::Fsr => "fsr",
        engine_core::FrameGenMode::Dlss => "dlss",
    }
}

/// The honest note for a frame-gen mode: what selecting it
/// actually does, including the DLSS activation-time fallback.
fn frame_gen_mode_note(mode: engine_core::FrameGenMode) -> &'static str {
    match mode {
        engine_core::FrameGenMode::Off => "Plain rendering, no frame generation.",
        engine_core::FrameGenMode::Auto => {
            "Resolves to DLSS when DLSS activation succeeds, else FSR if proven, else Off."
        }
        engine_core::FrameGenMode::Fsr => {
            "FSR frame generation is not integrated yet, so this resolves to off."
        }
        engine_core::FrameGenMode::Dlss => {
            "DLSS is selectable and activates renderer-side when the scene runs (NGX init + feature creation); on hardware without an RTX GPU activation fails with a clear error and frame generation falls back to Off."
        }
    }
}

fn tool_set_frame_gen(state: &SharedState, args: &Value) -> Result<Value, String> {
    let mode = parse_frame_gen_mode(&req_str(args, "mode")?)?;
    let mut s = state
        .lock()
        .map_err(|e| format!("State lock poisoned: {e}"))?;
    s.scene.frame_gen = mode;
    Ok(json!({
        "mode": frame_gen_mode_name(mode),
        "note": frame_gen_mode_note(mode),
    }))
}

fn tool_get_frame_gen_status(state: &SharedState) -> Result<Value, String> {
    let s = state
        .lock()
        .map_err(|e| format!("State lock poisoned: {e}"))?;
    let requested = frame_gen_mode_name(s.scene.frame_gen);
    Ok(json!({
        "requested": requested,
        "modes": [
            { "mode": "off", "selectable": true, "note": frame_gen_mode_note(engine_core::FrameGenMode::Off) },
            { "mode": "auto", "selectable": true, "note": frame_gen_mode_note(engine_core::FrameGenMode::Auto) },
            { "mode": "fsr", "selectable": false, "note": frame_gen_mode_note(engine_core::FrameGenMode::Fsr) },
            { "mode": "dlss", "selectable": true, "note": frame_gen_mode_note(engine_core::FrameGenMode::Dlss) },
        ],
        "renderer_activation_state": "Not visible from the MCP server — the editor/renderer surface shows whether DLSS activated and the last activation error, if any.",
    }))
}

fn tool_list_objects(state: &SharedState) -> Result<Value, String> {
    let s = state
        .lock()
        .map_err(|e| format!("State lock poisoned: {e}"))?;
    let objects: Vec<Value> = s.scene.objects.iter().map(object_summary).collect();
    Ok(json!({ "count": objects.len(), "objects": objects }))
}

fn tool_get_errors(state: &SharedState) -> Result<Value, String> {
    let s = state
        .lock()
        .map_err(|e| format!("State lock poisoned: {e}"))?;
    Ok(json!({ "count": s.errors.len(), "errors": s.errors }))
}

fn tool_snapshot(state: &SharedState) -> Result<Value, String> {
    let s = state
        .lock()
        .map_err(|e| format!("State lock poisoned: {e}"))?;
    Ok(json!({
        "format": "scene-state",
        "object_count": s.scene.objects.len(),
        "event_count": s.scene.events.len(),
        "tick": s.tick,
        "note": "Scene-state snapshot only. A real pixel screenshot is renderer work and is not available from the MCP server in v0.1.",
        "scene": s.scene,
    }))
}

fn tool_delete_object(state: &SharedState, args: &Value) -> Result<Value, String> {
    let id = req_str(args, "id")?;
    // Confirmation gate: destructive actions refuse without explicit confirm: true.
    if args.get("confirm").and_then(|v| v.as_bool()) != Some(true) {
        return Err(
            "Confirmation required: delete_object is destructive. Re-run with \"confirm\": true in the arguments to delete the object."
                .to_string(),
        );
    }
    let mut s = state
        .lock()
        .map_err(|e| format!("State lock poisoned: {e}"))?;
    let pos = s
        .scene
        .objects
        .iter()
        .position(|o| o.id == id)
        .ok_or_else(|| format!("No object with id \"{id}\" in the current scene"))?;
    s.scene.objects.remove(pos);
    Ok(json!({ "deleted": id, "object_count": s.scene.objects.len() }))
}

fn tool_list_mods(state: &SharedState, args: &Value) -> Result<Value, String> {
    let mut s = state
        .lock()
        .map_err(|e| format!("State lock poisoned: {e}"))?;
    if args.get("rescan").and_then(|v| v.as_bool()) == Some(true) {
        s.rescan_mods();
    } else {
        s.ensure_mod_scan();
    }
    let entries: Vec<Value> = s.mods.entries.iter().map(mods::mod_entry_json).collect();
    let enabled_count = s.mods.enabled().len();
    Ok(json!({
        "count": entries.len(),
        "enabled_count": enabled_count,
        "engine_version": MOD_ENGINE_VERSION,
        "mod_dirs": s.mod_dirs.iter().map(|p| p.to_string_lossy().to_string()).collect::<Vec<_>>(),
        "scan_errors": s.scan_errors,
        "mods": entries,
    }))
}

fn tool_enable_mod(state: &SharedState, args: &Value) -> Result<Value, String> {
    let name = req_str(args, "name")?;
    let mut s = state
        .lock()
        .map_err(|e| format!("State lock poisoned: {e}"))?;
    s.ensure_mod_scan();
    let (requires_opt_in, already_enabled, kind, source) = match s
        .mods
        .entries
        .iter()
        .find(|e| e.manifest.name == name)
    {
        Some(e) => (
            e.manifest.requires_opt_in(),
            e.manifest.enabled,
            e.manifest.kind,
            e.manifest.source,
        ),
        None => {
            return Err(format!(
                "No mod named \"{name}\" was detected in mods/, addons/, or scripts/ (use list_mods to see detected mods)"
            ));
        }
    };
    if already_enabled {
        return Ok(json!({
            "name": name, "enabled": true, "already_enabled": true,
            "kind": kind, "source": source,
        }));
    }
    // Confirmation gate for native (trusted-code) mods.
    if requires_opt_in && args.get("confirm").and_then(|v| v.as_bool()) != Some(true) {
        return Err(format!(
            "Confirmation required: \"{name}\" is a native mod. {} Re-run enable_mod with \"confirm\": true to opt in.",
            mods::NATIVE_ENABLE_WARNING
        ));
    }
    s.mods.set_enabled(&name, true);
    let mut out = json!({
        "name": name, "enabled": true,
        "kind": kind, "source": source,
    });
    if requires_opt_in {
        out["warning"] = json!(mods::NATIVE_ENABLE_WARNING);
        out["note"] = json!(
            "Native code is NOT loaded by the MCP server in v0.1; enabling only records your opt-in."
        );
    }
    Ok(out)
}

fn tool_disable_mod(state: &SharedState, args: &Value) -> Result<Value, String> {
    let name = req_str(args, "name")?;
    let mut s = state
        .lock()
        .map_err(|e| format!("State lock poisoned: {e}"))?;
    s.ensure_mod_scan();
    let (already_disabled, kind, source) = match s
        .mods
        .entries
        .iter()
        .find(|e| e.manifest.name == name)
    {
        Some(e) => (!e.manifest.enabled, e.manifest.kind, e.manifest.source),
        None => {
            return Err(format!(
                "No mod named \"{name}\" was detected in mods/, addons/, or scripts/ (use list_mods to see detected mods)"
            ));
        }
    };
    if already_disabled {
        return Ok(json!({
            "name": name, "enabled": false, "already_disabled": true,
            "kind": kind, "source": source,
        }));
    }
    s.mods.set_enabled(&name, false);
    Ok(json!({
        "name": name, "enabled": false,
        "kind": kind, "source": source,
    }))
}

fn tool_install_mod_pack(state: &SharedState, args: &Value) -> Result<Value, String> {
    let bytes: Vec<u8> = match (opt_str(args, "path"), opt_str(args, "base64")) {
        (Some(path), None) => {
            std::fs::read(&path).map_err(|e| format!("Cannot read mod pack \"{path}\": {e}"))?
        }
        (None, Some(b64)) => mods::decode_base64(&b64)?,
        (Some(_), Some(_)) => {
            return Err("install_mod_pack takes exactly one of \"path\" or \"base64\"".to_string());
        }
        (None, None) => {
            return Err(
                "install_mod_pack requires \"path\" (pack file) or \"base64\" (pack bytes)"
                    .to_string(),
            );
        }
    };
    // Inspect first: clean validation error (zip magic, root manifest,
    // engine-version check) plus the file list for the result.
    let pack = ModPack::inspect(&bytes)?;
    let overwrite = args.get("confirm").and_then(|v| v.as_bool()) == Some(true);

    let mut s = state
        .lock()
        .map_err(|e| format!("State lock poisoned: {e}"))?;
    s.ensure_mod_scan();
    let mods_dir = s
        .mod_dirs
        .iter()
        .find(|d| d.file_name().is_some_and(|n| n == "mods"))
        .cloned()
        .unwrap_or_else(|| PathBuf::from("mods"));
    let already_installed = s
        .mods
        .entries
        .iter()
        .any(|e| e.manifest.name == pack.manifest.name);
    let mut entry = install_pack(&bytes, &mods_dir, overwrite).map_err(|e| {
        if e.contains("already installed") {
            format!("{e} — re-run install_mod_pack with \"confirm\": true to overwrite it.")
        } else {
            e
        }
    })?;
    // Never auto-enable a native mod on install: the opt-in gate
    // applies here too.
    if entry.manifest.requires_opt_in() {
        entry.manifest.enabled = false;
    }
    s.mods.add(entry.clone());
    Ok(json!({
        "installed": mods::mod_entry_json(&entry),
        "files": pack.files,
        "overwritten": already_installed && overwrite,
    }))
}

// ---------------------------------------------------------------------------
// STANBEYOND Basic + GLB workflow context tools (flooding, SPEC §2)
// ---------------------------------------------------------------------------

/// `get_basic_reference`: the full Basic reference, with its source
/// recorded. The loader prefers the scripting crate's file
/// (see `context::load_basic_reference`); the result says which
/// source was actually used, and `fallback: true` when the text is
/// the embedded condensed cheat-sheet, not the full reference.
fn tool_get_basic_reference() -> Result<Value, String> {
    let loaded = context::load_basic_reference();
    Ok(json!({
        "source": loaded.source.label(),
        "fallback": loaded.source.is_fallback(),
        "reference": loaded.text,
    }))
}

/// `get_lua_reference`: the full Lua API reference, with its source
/// recorded. Same loader contract as `get_basic_reference` (see
/// `context::load_lua_reference`): env override `LUA_API_REF` →
/// scripting-crate file `crates/scripting/LUA-API.md` → CWD walk →
/// embedded fallback cheat-sheet, verified against the engine's
/// `register_globals`. As of 2026-11-27 the file does not exist yet,
/// so the fallback is what serves — and says so.
fn tool_get_lua_reference() -> Result<Value, String> {
    let loaded = context::load_lua_reference();
    Ok(json!({
        "source": loaded.source.label(),
        "fallback": loaded.source.is_fallback(),
        "reference": loaded.text,
    }))
}

// ---------------------------------------------------------------------------
// Lua / Basic execution (run_lua, run_basic, create_script validation)
// ---------------------------------------------------------------------------
//
// All three tools run on the scripting crate's one Lua runtime
// (`scripting::ScriptEngine`, mlua 5.4) — never a second runtime, so
// the Lua a script sees here is exactly the Lua the editor runs.
// Execution is genuine: the script mutates a real engine scene and
// the result is written back into the MCP server's live scene.

/// Numeric suffix of an `obj-N` id, if the id has that shape.
fn obj_id_number(id: &str) -> Option<u64> {
    id.strip_prefix("obj-")?.parse().ok()
}

/// The script engine restarts object ids at `obj-1` for every
/// `with_scene` (its `next_id` always starts at 1), so a script
/// that creates objects while the MCP scene already holds `obj-1…`
/// would produce duplicate ids. Renumber the duplicates: in scene
/// order the later occurrence is the script's (created objects are
/// appended), so it gets a fresh `obj-N` past `first_free`. Exact id
/// references in event rows are rewritten to match. Returns the
/// next free number after the renumbering.
fn renumber_duplicate_object_ids(
    scene: &mut Scene,
    mut first_free: u64,
    original_event_count: usize,
) -> Result<u64, String> {
    let mut seen: Vec<String> = Vec::new();
    let mut renames: Vec<(String, String)> = Vec::new();
    for obj in scene.objects.iter_mut() {
        if seen.contains(&obj.id) {
            let new_id = format!("obj-{first_free}");
            first_free = first_free
                .checked_add(1)
                .ok_or_else(|| "Generated object ID space exhausted".to_string())?;
            renames.push((obj.id.clone(), new_id.clone()));
            obj.id = new_id;
        } else {
            seen.push(obj.id.clone());
        }
    }
    for (old, new) in &renames {
        for row in scene.events.iter_mut().skip(original_event_count) {
            for field in [
                &mut row.when_arg,
                &mut row.condition_arg,
                &mut row.action_target,
            ] {
                if let Some(v) = field.as_mut() {
                    if v == old {
                        *v = new.clone();
                    }
                }
            }
        }
    }
    Ok(first_free)
}

/// Execute Lua source against the live scene and write the result
/// back. Atomic: the scene is cloned out, run through a fresh
/// `ScriptEngine`, and only written back on success — a Lua error
/// leaves the live scene untouched. The whole operation holds the
/// state lock, so no concurrent tool call can slip in between the
/// clone and the write-back. Lua/Basic execution has a 5,000,000 VM-
/// instruction budget and a 64 MiB Lua-state memory cap. The
/// instruction budget is not a wall-clock timeout for a single C call.
///
/// Two seams, both stated in the tool descriptions and the README:
/// * Duplicate object ids from the engine's `obj-1` restart are
///   renumbered (see `renumber_duplicate_object_ids`); an id freed
///   by a scripted `destroy_object` may be reused by a later
///   scripted `create_object`, unlike the MCP server's monotonic
///   `fresh_id`.
/// * Control calls inside the script (`bind_control`, …) run
///   against the script engine's own default bindings and are NOT
///   merged back: the engine has no API to seed its bindings from
///   the server's, and merging back would clobber bindings the user
///   set with `bind_action`. Use `bind_action` for the server's
///   bindings.
fn execute_lua_source(
    state: &SharedState,
    lua_source: &str,
    language: &str,
) -> Result<Value, String> {
    let mut s = state
        .lock()
        .map_err(|e| format!("State lock poisoned: {e}"))?;
    let scene_before = s.scene.clone();
    let engine = ScriptEngine::with_scene(scene_before.clone())
        .map_err(|e| format!("Cannot start Lua engine: {e}"))?;
    if let Err(e) = engine.load_source(lua_source) {
        return Err(format!("Lua error: {e}"));
    }
    let mut new_scene = engine.scene();
    let logs = engine.logs();
    // Renumber any duplicate ids the engine's obj-1 restart caused.
    let pre_max = scene_before
        .objects
        .iter()
        .filter_map(|o| obj_id_number(&o.id))
        .max()
        .unwrap_or(0);
    let first_free = s.next_id.max(
        pre_max
            .checked_add(1)
            .ok_or_else(|| "Generated object ID space exhausted".to_string())?,
    );
    let after_free =
        renumber_duplicate_object_ids(&mut new_scene, first_free, scene_before.events.len())?;
    // Keep the MCP id counter past every obj-N in the merged scene.
    let merged_max = new_scene
        .objects
        .iter()
        .filter_map(|o| obj_id_number(&o.id))
        .max()
        .unwrap_or(0);
    let merged_next = merged_max
        .checked_add(1)
        .ok_or_else(|| "Generated object ID space exhausted".to_string())?;
    s.next_id = s.next_id.max(after_free).max(merged_next);
    s.scene = new_scene;
    Ok(json!({
        "language": language,
        "executed": true,
        "logs": logs,
        "object_count": s.scene.objects.len(),
        "event_count": s.scene.events.len(),
    }))
}

/// `run_lua`: execute Lua against the live scene.
fn tool_run_lua(state: &SharedState, args: &Value) -> Result<Value, String> {
    let code = req_str(args, "code")?;
    if code.trim().is_empty() {
        return Err("run_lua requires non-empty Lua code in \"code\"".to_string());
    }
    execute_lua_source(state, &code, "lua")
}

/// `run_basic`: transpile Basic to Lua, then execute it exactly
/// like `run_lua`. The transpiled Lua is returned in the result so
/// the caller can see what ran.
fn tool_run_basic(state: &SharedState, args: &Value) -> Result<Value, String> {
    let code = req_str(args, "code")?;
    if code.trim().is_empty() {
        return Err("run_basic requires non-empty STANBEYOND Basic code in \"code\"".to_string());
    }
    let lua = transpile(&code).map_err(|e| format!("Basic error: {e}"))?;
    let mut result = execute_lua_source(state, &lua, "basic")?;
    result["transpiled_lua"] = json!(lua);
    Ok(result)
}

/// Validate script source without touching the live scene: Lua must
/// parse and run cleanly, Basic must transpile cleanly and its Lua
/// must run cleanly — each on a throwaway empty engine, so a bad
/// script is rejected with its real error and a good one is proven
/// runnable. Returns the Lua the script compiles to (the source
/// itself for Lua, the transpiled output for Basic). A script that
/// references objects that do not exist yet is NOT rejected:
/// `move_object` / `set_property` on an unknown object return false
/// instead of erroring, so scene-dependent scripts validate fine.
fn validate_script_source(language: ScriptLanguage, code: &str) -> Result<String, String> {
    let lua = match language {
        ScriptLanguage::Lua => code.to_string(),
        ScriptLanguage::Basic => transpile(code).map_err(|e| format!("Basic error: {e}"))?,
    };
    let engine = ScriptEngine::new().map_err(|e| format!("Cannot start Lua engine: {e}"))?;
    engine.load_source(&lua).map_err(|e| match language {
        ScriptLanguage::Lua => format!("Lua error: {e}"),
        ScriptLanguage::Basic => format!("Basic transpiled to Lua, then Lua error: {e}"),
    })?;
    Ok(lua)
}

/// `create_script`: validate a named script and store it in server
/// memory for the session. Nothing is executed against the live
/// scene and nothing is written to disk. A duplicate name is
/// rejected — names are the lookup key and there is no overwrite.
fn tool_create_script(state: &SharedState, args: &Value) -> Result<Value, String> {
    let name = req_str(args, "name")?;
    if name.trim().is_empty() {
        return Err("create_script requires a non-empty script \"name\"".to_string());
    }
    let language = ScriptLanguage::parse(&req_str(args, "language")?)?;
    let code = req_str(args, "code")?;
    if code.trim().is_empty() {
        return Err("create_script requires non-empty script source in \"code\"".to_string());
    }
    let _lua = validate_script_source(language, &code)?;
    let mut s = state
        .lock()
        .map_err(|e| format!("State lock poisoned: {e}"))?;
    if s.scripts.iter().any(|sc| sc.name == name) {
        return Err(format!(
            "A script named \"{name}\" is already stored ({} stored). Pick a different name — create_script never overwrites.",
            s.scripts.len()
        ));
    }
    let lines = code.lines().count();
    s.scripts.push(StoredScript {
        name: name.clone(),
        language,
        source: code,
    });
    Ok(json!({
        "stored": { "name": name, "language": language.as_str(), "lines": lines },
        "script_count": s.scripts.len(),
    }))
}

/// `get_glb_workflow`: the GLB tab workflow text plus the structured
/// facts behind it (dataset counts, the 40 domains, the verification
/// split: 25 proven from local rows, 15 from the dataset card).
fn tool_get_glb_workflow() -> Result<Value, String> {
    Ok(json!({
        "workflow": context::glb_workflow_text(),
        "dataset_1": {
            "dataset": "ccore/ThreeJS-3D-GLB-Assets",
            "config": "meshes",
            "assets": 3918,
            "train": 3501,
            "validation": 417,
            "domains_total_advertised": 40,
        },
        "dataset_2": {
            "datasets": ["ccore/ThreeJS-3D-GLB-Assets (conversations)", "ccore/ThreeJS-3D-Scenes (default)"],
            "scenes": 4146,
            "rag_sample_examples": 240,
        },
        "domains": context::GLB_DOMAIN_SLUGS.as_slice(),
        "domains_verified_from_local_index": context::GLB_DOMAINS_VERIFIED_LOCAL.len(),
        "domains_verified_from_dataset_card_only": context::GLB_DOMAINS_CARD_ONLY.len(),
        "domains_unverified": 0,
    }))
}

// ---------------------------------------------------------------------------
// Control tools (input crate: actions, not raw keys)
// ---------------------------------------------------------------------------

/// `list_controls`: detected devices (builtin detector + held
/// hot-plug state) and the current bindings per action for the
/// active profile. Read-only.
fn tool_list_controls(state: &SharedState) -> Result<Value, String> {
    let s = state
        .lock()
        .map_err(|e| format!("State lock poisoned: {e}"))?;
    let devices: Vec<Value> = s.devices.iter().map(|d| json!(d)).collect();
    let profile = s.input_bindings.active();
    let mut bindings_by_action = serde_json::Map::new();
    for action in profile.actions() {
        let bindings: Vec<Value> = profile
            .bindings_for(&action)
            .iter()
            .map(|b| json!(b))
            .collect();
        bindings_by_action.insert(action, Value::Array(bindings));
    }
    Ok(json!({
        "devices": devices,
        "device_count": s.devices.len(),
        "active_profile": s.input_bindings.active_profile,
        "profiles": s.input_bindings.profiles.iter().map(|p| p.name.clone()).collect::<Vec<_>>(),
        "bindings_by_action": bindings_by_action,
        "note": "Devices come from the builtin desktop detector (keyboard + mouse). No OS plumbing feeds hot-plug events in v0.1, so gamepads appear only if a platform backend reports them.",
    }))
}

/// `get_bindings`: the full active profile (or a named profile).
/// Read-only.
fn tool_get_bindings(state: &SharedState, args: &Value) -> Result<Value, String> {
    let s = state
        .lock()
        .map_err(|e| format!("State lock poisoned: {e}"))?;
    let profile = match opt_str(args, "profile") {
        Some(name) => s
            .input_bindings
            .profiles
            .iter()
            .find(|p| p.name == name)
            .ok_or_else(|| {
                format!(
                    "Unknown profile \"{name}\" (available: {})",
                    s.input_bindings
                        .profiles
                        .iter()
                        .map(|p| p.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })?,
        None => s.input_bindings.active(),
    };
    Ok(json!({
        "profile": profile,
        "active_profile": s.input_bindings.active_profile,
        "profiles": s.input_bindings.profiles.iter().map(|p| p.name.clone()).collect::<Vec<_>>(),
    }))
}

/// Parse a `bind_action` "input" argument into an `input::InputCode`.
///
/// Accepted forms:
/// * a plain string — a keyboard key name, e.g. `"Space"`, `"W"`;
/// * an InputCode JSON object, e.g. `{"key": "Space"}`,
///   `{"mouse_button": "Left"}`, `{"gamepad_button": "A"}`,
///   `{"gamepad_axis": ["LeftStickX", 1]}`, `{"touch": "Tap"}`.
///
/// Validated: non-empty names; a gamepad axis direction must be -1
/// or +1 (0 is meaningless). Anything else is a readable error.
fn parse_input_code(v: &Value) -> Result<InputCode, String> {
    let hint = "Expected an InputCode object such as {\"key\": \"Space\"}, {\"mouse_button\": \"Left\"}, {\"gamepad_button\": \"A\"}, {\"gamepad_axis\": [\"LeftStickX\", 1]}, or {\"touch\": \"Tap\"}, or a key-name string such as \"Space\".";
    match v {
        Value::String(s) => {
            let key = s.trim();
            if key.is_empty() {
                return Err("Invalid input code: empty key name. ".to_string() + hint);
            }
            Ok(InputCode::Key(key.to_string()))
        }
        Value::Object(_) => {
            let code: InputCode = serde_json::from_value(v.clone())
                .map_err(|e| format!("Invalid input code {v}: {e}. {hint}"))?;
            match &code {
                InputCode::Key(k)
                | InputCode::MouseButton(k)
                | InputCode::GamepadButton(k)
                | InputCode::Touch(k)
                    if k.trim().is_empty() =>
                {
                    return Err(format!(
                        "Invalid input code {v}: the input name is empty. {hint}"
                    ));
                }
                InputCode::GamepadAxis(axis, dir) => {
                    if axis.trim().is_empty() {
                        return Err(format!(
                            "Invalid input code {v}: the axis name is empty. {hint}"
                        ));
                    }
                    if *dir != -1 && *dir != 1 {
                        return Err(format!(
                            "Invalid input code {v}: gamepad axis direction must be -1 or 1, got {dir}. {hint}"
                        ));
                    }
                }
                _ => {}
            }
            Ok(code)
        }
        _ => Err(format!(
            "Invalid input code {v}: not a string or an object. {hint}"
        )),
    }
}

/// `bind_action`: bind an action to an input on the active profile.
/// Validates the action against the known default actions (from
/// `BindingProfile::defaults()`, the single source of truth) and the
/// input code format; an optional `device_id` must be a detected
/// device whose type matches the input. Without `replace` the binding
/// is added as an alternate; with `"replace": true` all bindings for
/// the action are replaced by this one (remap semantics, keeping the
/// passed `device_id` — the crate's `remap()` drops it, this tool
/// preserves it). Mutates ONLY the in-memory project bindings
/// (`EngineState.input_bindings`); nothing is written to disk.
fn tool_bind_action(state: &SharedState, args: &Value) -> Result<Value, String> {
    let action = req_str(args, "action")?;
    let known = BindingProfile::defaults().actions();
    if !known.contains(&action) {
        return Err(format!(
            "Unknown action \"{action}\" (known actions: {}). Actions are game actions, not raw keys — bind an action, not a key.",
            known.join(", ")
        ));
    }
    let input_value = args
        .get("input")
        .ok_or_else(|| "bind_action requires an \"input\" argument".to_string())?;
    let input = parse_input_code(input_value)?;
    let device_id = checked_opt_str(args, "device_id")?.map(str::to_owned);
    let replace = checked_opt_bool(args, "replace")?.unwrap_or(false);

    let mut s = state
        .lock()
        .map_err(|e| format!("State lock poisoned: {e}"))?;
    if let Some(did) = &device_id {
        match s.devices.iter().find(|d| &d.id == did) {
            Some(device) => {
                if device.input_type != input.input_type() {
                    return Err(format!(
                        "Device \"{did}\" is a {:?} device, but the input is a {:?} input — a binding's device must match its input type.",
                        device.input_type,
                        input.input_type()
                    ));
                }
            }
            None => {
                return Err(format!(
                    "Unknown device \"{did}\" (detected devices: {}). Omit \"device_id\" for an any-device binding.",
                    s.devices
                        .iter()
                        .map(|d| d.id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        }
    }

    let profile = s.input_bindings.active_mut();
    if replace {
        // Remap semantics: drop every binding for this action, then
        // add exactly the new one (with its device_id, if given).
        profile.bindings.retain(|b| b.action != action);
        profile.bindings.push(Binding {
            action: action.clone(),
            input,
            device_id: device_id.clone(),
        });
    } else {
        // Add as an alternate; the crate's add_binding dedups on
        // (action, input) — also respect device_id here.
        if !profile
            .bindings
            .iter()
            .any(|b| b.action == action && b.input == input && b.device_id == device_id)
        {
            profile.bindings.push(Binding {
                action: action.clone(),
                input,
                device_id: device_id.clone(),
            });
        }
    }
    let bindings: Vec<Value> = profile
        .bindings_for(&action)
        .iter()
        .map(|b| json!(b))
        .collect();
    Ok(json!({
        "action": action,
        "replaced": replace,
        "profile": profile.name,
        "bindings": bindings,
    }))
}

// ---------------------------------------------------------------------------
// Transports
// ---------------------------------------------------------------------------

/// Serve JSON-RPC 2.0 over stdio: one request per line on stdin, one
/// response per line on stdout. Returns when stdin reaches EOF.
pub fn serve_stdio(state: &SharedState) {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        if line.trim().is_empty() {
            continue;
        }
        if let Some(resp) = handle_json_str(state, &line) {
            if writeln!(out, "{resp}").is_err() {
                break;
            }
            if out.flush().is_err() {
                break;
            }
        }
    }
}

/// Serve the HTTP transport on an already-bound listener.
/// `POST /mcp` handles JSON-RPC; `GET /health` reports liveness.
/// Each connection is handled on its own thread; the server runs until
/// the listener errors or the process exits.
pub fn serve_http(state: &SharedState, listener: TcpListener) -> std::io::Result<()> {
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let state = Arc::clone(state);
                thread::spawn(move || {
                    let _ = handle_http_connection(&state, stream);
                });
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Bind `addr` (e.g. `127.0.0.1:8765`) and serve HTTP. Convenience
/// wrapper around [`serve_http`].
pub fn serve_http_on(state: &SharedState, addr: &str) -> std::io::Result<()> {
    let listener = TcpListener::bind(addr)?;
    serve_http(state, listener)
}

fn handle_http_connection(state: &SharedState, mut stream: TcpStream) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    // Read request line + headers.
    let mut request_line = String::new();
    if reader.read_line(&mut request_line)? == 0 {
        return Ok(());
    }
    let mut content_length: usize = 0;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some(value) = line.split(':').nth(1) {
            if line.to_ascii_lowercase().starts_with("content-length:") {
                content_length = value.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();

    let (status, body): (u16, String) = match (method.as_str(), path.as_str()) {
        ("GET", "/health") => (
            200,
            serde_json::to_string(&json!({
                "status": "ok", "server": SERVER_NAME, "version": SERVER_VERSION,
            }))
            .unwrap(),
        ),
        ("POST", "/mcp") => {
            if content_length > MAX_HTTP_BODY_BYTES {
                (
                    413,
                    serde_json::to_string(&json!({ "error": "Request body too large" })).unwrap(),
                )
            } else {
                let mut buf = vec![0u8; content_length];
                if content_length > 0 {
                    reader.read_exact(&mut buf)?;
                }
                let text = String::from_utf8_lossy(&buf);
                match handle_json_str(state, &text) {
                    Some(resp) => (200, resp),
                    None => (202, String::new()),
                }
            }
        }
        _ => (
            404,
            serde_json::to_string(
                &json!({ "error": "Not found: only POST /mcp and GET /health exist" }),
            )
            .unwrap(),
        ),
    };

    let reason = match status {
        200 => "OK",
        202 => "Accepted",
        413 => "Payload Too Large",
        404 => "Not Found",
        _ => "OK",
    };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes())?;
    stream.flush()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Tests — real end-to-end assertions against the in-process server logic
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh() -> SharedState {
        EngineState::new_shared()
    }

    /// Send one JSON-RPC request through the in-process dispatcher.
    fn rpc(state: &SharedState, method: &str, params: Value, id: i64) -> Value {
        let req = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let text = serde_json::to_string(&req).unwrap();
        let resp = handle_json_str(state, &text).expect("expected a response");
        serde_json::from_str(&resp).unwrap()
    }

    fn call(state: &SharedState, name: &str, args: Value, id: i64) -> Value {
        rpc(
            state,
            "tools/call",
            json!({ "name": name, "arguments": args }),
            id,
        )
    }

    /// Extract the parsed tool-result JSON from a tools/call response.
    fn tool_result(resp: &Value) -> Value {
        let text = resp["result"]["content"][0]["text"]
            .as_str()
            .expect("tools/call result should carry content[0].text");
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn malformed_no_id_is_invalid_request_but_valid_notification_is_suppressed() {
        let state = fresh();
        let malformed = handle_json_str(&state, r#"{"jsonrpc":"2.0","params":{}}"#).unwrap();
        let response: Value = serde_json::from_str(&malformed).unwrap();
        assert_eq!(response["error"]["code"], -32600);
        assert!(response["id"].is_null());
        assert!(handle_json_str(&state, r#"{"jsonrpc":"2.0","method":"ping"}"#).is_none());
    }

    #[test]
    fn invalid_json_rpc_id_is_rejected_before_tool_dispatch() {
        let state = fresh();
        let response = handle_json_str(
            &state,
            r#"{"jsonrpc":"2.0","id":true,"method":"tools/call","params":{"name":"create_object","arguments":{"name":"Must Not Be Created"}}}"#,
        )
        .unwrap();
        let response: Value = serde_json::from_str(&response).unwrap();

        assert_eq!(response["error"]["code"], -32600);
        assert!(response["id"].is_null());
        assert!(state.lock().unwrap().scene.objects.is_empty());
    }

    #[test]
    fn scalar_json_rpc_params_are_invalid_request() {
        let state = fresh();
        let response = handle_json_str(
            &state,
            r#"{"jsonrpc":"2.0","id":1,"method":"ping","params":"not structured"}"#,
        )
        .unwrap();
        let response: Value = serde_json::from_str(&response).unwrap();

        assert_eq!(response["error"]["code"], -32600);
        assert!(response["id"].is_null());
    }

    #[test]
    fn empty_batch_returns_one_invalid_request_response() {
        let state = fresh();
        let response = handle_json_str(&state, "[]").expect("empty batch is invalid");
        let response: Value = serde_json::from_str(&response).unwrap();
        assert!(
            response.is_object(),
            "invalid batch response must be a single object"
        );
        assert_eq!(response["jsonrpc"], "2.0");
        assert!(response["id"].is_null());
        assert_eq!(response["error"]["code"], -32600);
    }

    #[test]
    fn header_only_glb_is_rejected_without_scene_mutation() {
        let state = fresh();
        let path = std::env::temp_dir().join(format!("header-only-{}.glb", std::process::id()));
        std::fs::write(
            &path,
            [
                b"glTF".as_slice(),
                &2u32.to_le_bytes(),
                &12u32.to_le_bytes(),
            ]
            .concat(),
        )
        .unwrap();
        let before = state.lock().unwrap().scene.objects.len();
        let result = tool_import(
            &state,
            &json!({"path": path.to_string_lossy()}),
            Some("glb"),
        );
        let _ = std::fs::remove_file(&path);
        assert!(result.is_err());
        assert_eq!(state.lock().unwrap().scene.objects.len(), before);
    }

    #[test]
    fn initialize_handshake_returns_server_info() {
        let state = fresh();
        let resp = rpc(
            &state,
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "test-client", "version": "0.0.1" },
            }),
            1,
        );
        assert!(resp.get("error").is_none(), "initialize errored: {resp}");
        assert_eq!(resp["result"]["serverInfo"]["name"], SERVER_NAME);
        assert_eq!(resp["result"]["serverInfo"]["version"], SERVER_VERSION);
        assert_eq!(resp["result"]["protocolVersion"], PROTOCOL_VERSION);
        assert!(resp["result"]["capabilities"]["tools"].is_object());

        let ping = rpc(&state, "ping", json!({}), 2);
        assert!(ping.get("error").is_none(), "ping errored: {ping}");
        assert_eq!(ping["result"], json!({}));

        let unknown = rpc(&state, "nope/method", json!({}), 3);
        assert_eq!(unknown["error"]["code"], -32601);
    }

    #[test]
    fn tools_list_contains_all_required_tools() {
        let state = fresh();
        let resp = rpc(&state, "tools/list", json!({}), 1);
        let tools = resp["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        for required in tool_names() {
            assert!(
                names.contains(&required),
                "tools/list is missing required tool \"{required}\"; got {names:?}"
            );
        }
        // Every tool carries a JSON-Schema inputSchema.
        for t in tools {
            assert_eq!(
                t["inputSchema"]["type"], "object",
                "tool {} lacks inputSchema",
                t["name"]
            );
            assert!(t["description"].as_str().is_some_and(|d| !d.is_empty()));
        }
        assert_eq!(names.len(), tool_names().len(), "unexpected extra tools");
    }

    #[test]
    fn set_frame_gen_accepts_all_modes_and_rejects_unknown() {
        let state = fresh();
        // Case-insensitive: "DLSS" sets dlss, "Off" sets off.
        let set = call(&state, "set_frame_gen", json!({ "mode": "DLSS" }), 1);
        assert!(set.get("error").is_none(), "set DLSS failed: {set}");
        assert_eq!(tool_result(&set)["mode"], "dlss");
        assert!(
            tool_result(&set)["note"]
                .as_str()
                .is_some_and(|n| n.contains("activates renderer-side")),
            "DLSS note must say activation happens renderer-side"
        );
        let status = call(&state, "get_frame_gen_status", json!({}), 2);
        assert!(status.get("error").is_none(), "status failed: {status}");
        assert_eq!(tool_result(&status)["requested"], "dlss");
        for mode in ["off", "auto", "fsr"] {
            let set = call(&state, "set_frame_gen", json!({ "mode": mode }), 3);
            assert!(set.get("error").is_none(), "set {mode} failed: {set}");
            assert_eq!(tool_result(&set)["mode"], mode);
        }
        // Unknown mode: an error, never a silent fallback.
        let bad = call(&state, "set_frame_gen", json!({ "mode": "ultra" }), 4);
        assert!(bad.get("error").is_some(), "unknown mode must error: {bad}");
        // The failed call must not have changed the mode (still fsr).
        let status = call(&state, "get_frame_gen_status", json!({}), 5);
        assert_eq!(tool_result(&status)["requested"], "fsr");
        // Missing mode: an error too.
        let missing = call(&state, "set_frame_gen", json!({}), 6);
        assert!(missing.get("error").is_some());
    }

    #[test]
    fn get_frame_gen_status_reports_dlss_selectable_and_fsr_not() {
        let state = fresh();
        // Fresh state defaults to Auto (see new_shared).
        let status = call(&state, "get_frame_gen_status", json!({}), 1);
        assert!(status.get("error").is_none(), "status failed: {status}");
        let result = tool_result(&status);
        assert_eq!(result["requested"], "auto");
        let modes = result["modes"].as_array().expect("modes is an array");
        assert_eq!(modes.len(), 4, "one entry per FrameGenMode");
        let by_mode = |m: &str| {
            modes
                .iter()
                .find(|o| o["mode"] == m)
                .unwrap_or_else(|| panic!("mode {m} missing"))
        };
        assert!(by_mode("off")["selectable"].as_bool().unwrap());
        assert!(by_mode("auto")["selectable"].as_bool().unwrap());
        assert!(!by_mode("fsr")["selectable"].as_bool().unwrap());
        assert!(
            by_mode("dlss")["selectable"].as_bool().unwrap(),
            "DLSS must be selectable — hardware absence is an activation-time failure, not a gate"
        );
        assert!(
            by_mode("dlss")["note"]
                .as_str()
                .is_some_and(|n| n.contains("falls back to Off")),
            "DLSS note must name the fallback"
        );
        assert!(
            result["renderer_activation_state"]
                .as_str()
                .is_some_and(|n| n.contains("Not visible from the MCP server")),
            "status must be honest that renderer activation state is not visible here"
        );
    }

    #[test]
    fn create_then_list_then_set_property() {
        let state = fresh();
        let created = call(
            &state,
            "create_object",
            json!({ "name": "Hero", "kind": "sprite_2d", "asset": "sprites/hero.png", "position": [1.0, 2.0, 0.0] }),
            1,
        );
        assert!(
            created.get("error").is_none(),
            "create_object failed: {created}"
        );
        let result = tool_result(&created);
        let id = result["created"]["id"].as_str().unwrap().to_string();
        assert_eq!(result["created"]["name"], "Hero");
        // NB: engine-core serializes ObjectKind::Sprite2d as "sprite2d"
        // (serde snake_case); the tool input vocabulary is "sprite_2d".
        assert_eq!(result["created"]["kind"], "sprite2d");
        assert_eq!(result["created"]["position"], json!([1.0, 2.0, 0.0]));

        let listed = tool_result(&call(&state, "list_objects", json!({}), 2));
        assert_eq!(listed["count"], 1);
        assert_eq!(listed["objects"][0]["id"], id);
        assert_eq!(listed["objects"][0]["name"], "Hero");

        let set = call(
            &state,
            "set_property",
            json!({ "id": id, "property": "name", "value": "Super Hero" }),
            3,
        );
        assert!(set.get("error").is_none(), "set_property failed: {set}");
        assert_eq!(tool_result(&set)["object"]["name"], "Super Hero");

        let hidden = call(
            &state,
            "set_property",
            json!({ "id": id, "property": "visible", "value": false }),
            4,
        );
        assert!(hidden.get("error").is_none());
        assert_eq!(tool_result(&hidden)["object"]["visible"], false);

        // read_scene reflects the change.
        let scene = tool_result(&call(&state, "read_scene", json!({}), 5));
        assert_eq!(scene["scene"]["objects"][0]["name"], "Super Hero");
        assert_eq!(scene["scene"]["objects"][0]["visible"], false);

        // Unknown property and unknown object are errors.
        let bad_prop = call(
            &state,
            "set_property",
            json!({ "id": id, "property": "nope", "value": 1 }),
            6,
        );
        assert!(bad_prop.get("error").is_some());
        let bad_id = call(
            &state,
            "set_property",
            json!({ "id": "obj-999", "property": "name", "value": "x" }),
            7,
        );
        assert!(bad_id.get("error").is_some());
    }

    #[test]
    fn vector_parser_rejects_values_outside_f32_range() {
        assert!(parse_vec3(&json!([3.5e38, 0.0, 0.0])).is_err());
        assert!(parse_vec3(&json!([-3.5e38, 0.0, 0.0])).is_err());
    }
    #[test]
    fn generated_id_skips_explicit_object_ids() {
        let state = fresh();
        let explicit = call(
            &state,
            "create_object",
            json!({"id":"obj-1", "name":"Explicit"}),
            1,
        );
        assert!(explicit.get("error").is_none());
        let generated = call(&state, "create_object", json!({"name":"Generated"}), 2);
        assert_eq!(tool_result(&generated)["created"]["id"], "obj-2");
    }
    #[test]
    fn explicit_object_id_collision_is_rejected_without_duplicate() {
        let state = fresh();
        let first = call(&state, "create_object", json!({"id":"custom-id"}), 1);
        assert!(first.get("error").is_none());
        let duplicate = call(&state, "create_object", json!({"id":"custom-id"}), 2);
        assert!(duplicate.get("error").is_some());
        let listed = tool_result(&call(&state, "list_objects", json!({}), 3));
        assert_eq!(listed["count"], 1);
        assert_eq!(listed["objects"][0]["id"], "custom-id");
    }

    #[test]
    fn create_object_rejects_wrong_types_for_optional_strings() {
        let state = fresh();
        for (seq, args) in [
            (1, json!({"id": 17})),
            (2, json!({"name": 17})),
            (3, json!({"kind": 17})),
            (4, json!({"asset": 17})),
        ] {
            let response = call(&state, "create_object", args, seq);
            assert!(
                response.get("error").is_some(),
                "expected validation error: {response}"
            );
        }
        let listed = tool_result(&call(&state, "list_objects", json!({}), 5));
        assert_eq!(
            listed["count"], 0,
            "invalid arguments must not mutate the scene"
        );
    }

    #[test]
    fn max_explicit_object_id_exhaustion_returns_error_without_panic() {
        let state = fresh();
        let explicit = call(
            &state,
            "create_object",
            json!({"id":"obj-18446744073709551615"}),
            1,
        );
        assert!(
            explicit.get("error").is_none(),
            "explicit ID failed: {explicit}"
        );
        let generated = call(&state, "create_object", json!({"name":"Generated"}), 2);
        assert_eq!(
            generated["error"]["message"],
            "Generated object ID space exhausted"
        );
        let listed = tool_result(&call(&state, "list_objects", json!({}), 3));
        assert_eq!(listed["count"], 1);
    }
    #[test]
    fn run_lua_reports_max_object_id_exhaustion_without_panicking() {
        let state = fresh();
        let explicit = call(
            &state,
            "create_object",
            json!({"id":"obj-18446744073709551615"}),
            1,
        );
        assert!(explicit.get("error").is_none());
        let ran = call(
            &state,
            "run_lua",
            json!({"code":"create_object(\"Scripted\", \"sprite\", 0, 0, 0)"}),
            2,
        );
        assert!(
            ran.get("error").is_some(),
            "ID exhaustion must fail cleanly: {ran}"
        );
    }
    #[test]
    fn move_object_and_set_physics() {
        let state = fresh();
        let created = tool_result(&call(
            &state,
            "create_object",
            json!({ "name": "Ball", "kind": "box_3d" }),
            1,
        ));
        let id = created["created"]["id"].as_str().unwrap().to_string();

        let moved = call(
            &state,
            "move_object",
            json!({ "id": id, "position": [5.0, 1.5, -2.0] }),
            2,
        );
        assert!(moved.get("error").is_none(), "move_object failed: {moved}");
        assert_eq!(tool_result(&moved)["position"], json!([5.0, 1.5, -2.0]));

        let phys = call(
            &state,
            "set_physics",
            json!({ "id": id, "enabled": true, "mass_kg": 2.5, "friction": 0.3, "shape": "sphere" }),
            3,
        );
        assert!(phys.get("error").is_none(), "set_physics failed: {phys}");
        let p = tool_result(&phys)["physics"].clone();
        assert_eq!(p["enabled"], true);
        assert_eq!(p["mass_kg"], 2.5);
        // f32 0.3 round-trips as 0.3000000119… through JSON; compare loosely.
        assert!((p["friction"].as_f64().unwrap() - 0.3).abs() < 1e-6);
        assert_eq!(p["shape"], "sphere");

        let bad_shape = call(
            &state,
            "set_physics",
            json!({ "id": id, "enabled": false, "shape": "torus" }),
            4,
        );
        assert!(bad_shape.get("error").is_some());
        let scene = tool_result(&call(&state, "read_scene", json!({}), 5));
        let unchanged = &scene["scene"]["objects"][0]["physics"];
        assert_eq!(unchanged["enabled"], true);
        assert_eq!(unchanged["shape"], "sphere");
    }

    #[test]
    fn move_object_scalar_coordinates_check_f32_range_atomically() {
        let state = fresh();
        let created = tool_result(&call(
            &state,
            "create_object",
            json!({ "name": "Scalar", "position": [1.0, 2.0, 3.0] }),
            1,
        ));
        let id = created["created"]["id"].as_str().unwrap().to_string();

        let out_of_range = call(
            &state,
            "move_object",
            json!({ "id": id, "x": 3.5e38, "y": 4.0, "z": 5.0 }),
            2,
        );
        assert!(out_of_range.get("error").is_some());
        let unchanged = tool_result(&call(&state, "read_scene", json!({}), 3));
        assert_eq!(
            unchanged["scene"]["objects"][0]["position"],
            json!({ "x": 1.0, "y": 2.0, "z": 3.0 })
        );

        let moved = call(
            &state,
            "move_object",
            json!({ "id": id, "x": 6.0, "y": -7.5, "z": 8.0 }),
            4,
        );
        assert!(moved.get("error").is_none(), "move_object failed: {moved}");
        assert_eq!(tool_result(&moved)["position"], json!([6.0, -7.5, 8.0]));
    }

    #[test]
    fn set_physics_rejects_malformed_optional_field_atomically() {
        let state = fresh();
        let created = tool_result(&call(
            &state,
            "create_object",
            json!({ "name": "Ball", "kind": "box_3d" }),
            1,
        ));
        let id = created["created"]["id"].as_str().unwrap().to_string();
        let initial = call(
            &state,
            "set_physics",
            json!({ "id": id, "enabled": true, "mass_kg": 2.5 }),
            2,
        );
        assert!(initial.get("error").is_none());

        let malformed = call(
            &state,
            "set_physics",
            json!({ "id": id, "enabled": false, "mass_kg": "heavy" }),
            3,
        );
        assert!(malformed.get("error").is_some());

        let scene = tool_result(&call(&state, "read_scene", json!({}), 4));
        let physics = &scene["scene"]["objects"][0]["physics"];
        assert_eq!(physics["enabled"], true);
        assert_eq!(physics["mass_kg"], 2.5);
    }

    #[test]
    fn set_physics_expected_mass_guard_is_atomic() {
        let state = fresh();
        let created = tool_result(&call(
            &state,
            "create_object",
            json!({ "name": "Ball", "kind": "box_3d" }),
            1,
        ));
        let id = created["created"]["id"].as_str().unwrap().to_string();
        let initial = call(
            &state,
            "set_physics",
            json!({ "id": id, "enabled": true, "mass_kg": 2.5 }),
            2,
        );
        assert!(initial.get("error").is_none());

        let stale = call(
            &state,
            "set_physics",
            json!({ "id": id, "enabled": false, "mass_kg": 9.0, "expected_mass_kg": 1.0 }),
            3,
        );
        assert!(stale["error"]["message"]
            .as_str()
            .unwrap()
            .contains("stale"));
        let unchanged = tool_result(&call(&state, "read_scene", json!({}), 4));
        let physics = &unchanged["scene"]["objects"][0]["physics"];
        assert_eq!(physics["enabled"], true);
        assert_eq!(physics["mass_kg"], 2.5);

        let current = call(
            &state,
            "set_physics",
            json!({ "id": id, "mass_kg": 3.0, "expected_mass_kg": 2.5 }),
            5,
        );
        assert!(current.get("error").is_none(), "{current}");
        assert_eq!(tool_result(&current)["physics"]["mass_kg"], 3.0);
    }

    #[test]
    fn add_event_row_appears_in_scene() {
        let state = fresh();
        let added = call(
            &state,
            "add_event_row",
            json!({
                "when": "on_collision", "when_arg": "obj-1",
                "condition": "is_visible",
                "action": "add_score", "action_arg": "10",
            }),
            1,
        );
        assert!(
            added.get("error").is_none(),
            "add_event_row failed: {added}"
        );
        let result = tool_result(&added);
        assert_eq!(result["index"], 0);
        assert_eq!(result["event"]["when"], "on_collision");
        assert_eq!(result["event"]["condition"], "is_visible");
        assert_eq!(result["event"]["action"], "add_score");
        assert_eq!(result["event"]["enabled"], true);

        let scene = tool_result(&call(&state, "read_scene", json!({}), 2));
        assert_eq!(scene["scene"]["events"].as_array().unwrap().len(), 1);
        assert_eq!(scene["scene"]["events"][0]["action"], "add_score");
    }

    #[test]
    fn delete_object_requires_confirmation_gate() {
        let state = fresh();
        let created = tool_result(&call(
            &state,
            "create_object",
            json!({ "name": "Doomed", "kind": "text" }),
            1,
        ));
        let id = created["created"]["id"].as_str().unwrap().to_string();

        // No confirm -> refused with a JSON-RPC error explaining the gate.
        let refused = call(&state, "delete_object", json!({ "id": id }), 2);
        assert!(
            refused.get("error").is_some(),
            "delete without confirm must be refused, got: {refused}"
        );
        assert_eq!(refused["error"]["code"], -32602);
        assert!(
            refused["error"]["message"]
                .as_str()
                .unwrap()
                .contains("Confirmation required"),
            "refusal must explain confirmation: {refused}"
        );
        // confirm: false is also refused.
        let refused2 = call(
            &state,
            "delete_object",
            json!({ "id": id, "confirm": false }),
            3,
        );
        assert!(refused2.get("error").is_some());

        // Object still there.
        let listed = tool_result(&call(&state, "list_objects", json!({}), 4));
        assert_eq!(listed["count"], 1);

        // With confirm: true -> succeeds.
        let deleted = call(
            &state,
            "delete_object",
            json!({ "id": id, "confirm": true }),
            5,
        );
        assert!(
            deleted.get("error").is_none(),
            "confirmed delete failed: {deleted}"
        );
        assert_eq!(tool_result(&deleted)["deleted"], id);
        let listed = tool_result(&call(&state, "list_objects", json!({}), 6));
        assert_eq!(listed["count"], 0);

        // The refusal was logged in get_errors.
        let errors = tool_result(&call(&state, "get_errors", json!({}), 7));
        assert!(errors["count"].as_u64().unwrap() >= 2);
        assert!(errors["errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["tool"] == "delete_object"));
    }

    #[test]
    fn run_play_test_is_marked_simulated() {
        let state = fresh();
        let created = tool_result(&call(
            &state,
            "create_object",
            json!({ "name": "Ball", "kind": "box_3d", "position": [0.0, 10.0, 0.0] }),
            1,
        ));
        let id = created["created"]["id"].as_str().unwrap().to_string();
        // Give it dynamic physics so a real stepper would move it.
        let _ = call(
            &state,
            "set_physics",
            json!({ "id": id, "enabled": true, "is_static": false }),
            2,
        );

        let play = tool_result(&call(&state, "run_play_test", json!({ "steps": 3 }), 3));
        assert_eq!(play["physics"], "simulated");
        assert_eq!(play["live_physics"], false);
        assert_eq!(play["tick"], 3);
        // Positions are returned unchanged — nothing is faked.
        assert_eq!(play["objects"][0]["position"], json!([0.0, 10.0, 0.0]));

        let play2 = tool_result(&call(&state, "run_play_test", json!({}), 4));
        assert_eq!(play2["tick"], 4, "default step is 1");
    }

    #[test]
    fn run_play_test_returns_error_on_tick_overflow_without_mutating_scene() {
        let state = fresh();
        state.lock().unwrap().tick = u64::MAX;

        let simulated = call(&state, "run_play_test", json!({ "steps": 1 }), 1);
        assert!(
            simulated.get("error").is_some(),
            "overflow must be returned as a tool error, got {simulated}"
        );
        assert!(simulated["error"]["message"]
            .as_str()
            .unwrap()
            .to_ascii_lowercase()
            .contains("overflow"));
        assert_eq!(state.lock().unwrap().tick, u64::MAX);

        let created = tool_result(&call(
            &state,
            "create_object",
            json!({ "name": "Ball", "kind": "box_3d", "position": [0.0, 10.0, 0.0] }),
            2,
        ));
        let id = created["created"]["id"].as_str().unwrap().to_string();
        EngineState::attach_physics_stepper(
            &state,
            PhysicsStepper(Arc::new(|scene: &mut Scene, _steps: u64| -> bool {
                scene.objects[0].position.y -= 1.0;
                true
            })),
        );

        let live = call(&state, "run_play_test", json!({ "steps": 1 }), 3);
        assert!(
            live.get("error").is_some(),
            "live overflow must be returned as a tool error, got {live}"
        );
        let scene = tool_result(&call(&state, "read_scene", json!({}), 4));
        let object = scene["scene"]["objects"]
            .as_array()
            .unwrap()
            .iter()
            .find(|object| object["id"] == id)
            .unwrap();
        assert_eq!(object["position"]["y"], json!(10.0));
        assert_eq!(state.lock().unwrap().tick, u64::MAX);
    }

    #[test]
    fn run_play_test_with_injected_stepper_is_live_and_moves_a_body() {
        // The host app injects a real stepper: here a small stand-in
        // that drops every dynamic object by 1 unit per step (the
        // app's real stepper does the same thing through Rapier —
        // see the app crate's `real_physics_stepper` test, which
        // proves the same hook moves a body under gravity).
        let state = fresh();
        let created = tool_result(&call(
            &state,
            "create_object",
            json!({ "name": "Ball", "kind": "box_3d", "position": [0.0, 10.0, 0.0] }),
            1,
        ));
        let id = created["created"]["id"].as_str().unwrap().to_string();
        let _ = call(
            &state,
            "set_physics",
            json!({ "id": id, "enabled": true, "is_static": false }),
            2,
        );
        assert!(!state.lock().unwrap().has_physics_stepper());
        EngineState::attach_physics_stepper(
            &state,
            PhysicsStepper(Arc::new(|scene: &mut Scene, steps: u64| -> bool {
                for obj in scene.objects.iter_mut() {
                    if obj.physics.enabled && !obj.physics.is_static {
                        obj.position.y -= steps as f32;
                    }
                }
                true
            })),
        );
        assert!(state.lock().unwrap().has_physics_stepper());

        let play = tool_result(&call(&state, "run_play_test", json!({ "steps": 3 }), 3));
        assert_eq!(play["physics"], "live");
        assert_eq!(play["live_physics"], true);
        assert_eq!(play["tick"], 3);
        assert_eq!(play["objects"][0]["position"], json!([0.0, 7.0, 0.0]));
        // The stepped position is written back into the live scene.
        // (Scene JSON serialises Vec3 as {"x","y","z"}; the play-test
        // `objects` list uses [x, y, z] arrays.)
        let scene = tool_result(&call(&state, "read_scene", json!({}), 4));
        assert_eq!(scene["scene"]["objects"][0]["position"]["y"], json!(7.0));
    }

    #[test]
    fn run_play_test_stepper_returning_false_falls_back_to_simulated() {
        let state = fresh();
        let created = tool_result(&call(
            &state,
            "create_object",
            json!({ "name": "Ball", "kind": "box_3d", "position": [0.0, 10.0, 0.0] }),
            1,
        ));
        let id = created["created"]["id"].as_str().unwrap().to_string();
        let stepper_id = id.clone();
        EngineState::attach_physics_stepper(
            &state,
            PhysicsStepper(Arc::new(move |scene: &mut Scene, _steps: u64| -> bool {
                let ball = scene
                    .objects
                    .iter_mut()
                    .find(|object| object.id == stepper_id)
                    .unwrap();
                ball.position.y = -1000.0;
                false
            })),
        );
        let play = tool_result(&call(&state, "run_play_test", json!({ "steps": 2 }), 2));
        assert_eq!(play["live_physics"], false);
        assert_eq!(play["physics"], "simulated");
        assert_eq!(play["tick"], 2);
        let returned_ball = play["objects"]
            .as_array()
            .unwrap()
            .iter()
            .find(|object| object["id"] == id)
            .unwrap();
        assert_eq!(returned_ball["position"], json!([0.0, 10.0, 0.0]));
        let scene = tool_result(&call(&state, "read_scene", json!({}), 3));
        let live_ball = scene["scene"]["objects"]
            .as_array()
            .unwrap()
            .iter()
            .find(|object| object["id"] == id)
            .unwrap();
        assert_eq!(live_ball["position"]["y"], json!(10.0));
    }

    #[test]
    fn ai_gates_default_off_and_need_both_gates() {
        // Stanley 2026-11-27, binding: ALL AI optional, both gates
        // default OFF. A fresh session (incl. the standalone
        // server, which never pushes gates) enables nothing.
        let state = fresh();
        let s = state.lock().unwrap();
        assert!(!s.ai_enabled);
        assert!(!s.ai_playtest_enabled);
        assert!(!s.ai_balance_enabled);
        assert!(!s.ai_playtest_on());
        assert!(!s.ai_balance_on());
        drop(s);
        // Master on alone: neither feature is on.
        EngineState::set_ai_gates_on(&state, true, false, false);
        let s = state.lock().unwrap();
        assert!(!s.ai_playtest_on());
        assert!(!s.ai_balance_on());
        drop(s);
        // Sub-flags on with the master off: still off.
        EngineState::set_ai_gates_on(&state, false, true, true);
        let s = state.lock().unwrap();
        assert!(!s.ai_playtest_on());
        assert!(!s.ai_balance_on());
        drop(s);
        // Both gates on: each feature on independently.
        EngineState::set_ai_gates_on(&state, true, true, false);
        let s = state.lock().unwrap();
        assert!(s.ai_playtest_on());
        assert!(!s.ai_balance_on());
    }

    #[test]
    fn snapshot_is_scene_state_not_pixels() {
        let state = fresh();
        let _ = call(
            &state,
            "create_object",
            json!({ "name": "A", "kind": "sprite_2d" }),
            1,
        );
        let snap = tool_result(&call(&state, "snapshot", json!({}), 2));
        assert_eq!(snap["format"], "scene-state");
        assert_eq!(snap["object_count"], 1);
        assert!(snap["scene"]["objects"].is_array());
        assert!(
            snap["note"]
                .as_str()
                .unwrap()
                .contains("not a pixel screenshot")
                || snap["note"]
                    .as_str()
                    .unwrap()
                    .contains("NOT a pixel screenshot")
                || snap["note"]
                    .as_str()
                    .unwrap()
                    .to_lowercase()
                    .contains("screenshot")
        );
    }

    // --- import fixtures ---

    fn tmp_dir(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("stanbeyond-mcp-test-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The real Poly Pizza Desk GLB (CC0, 135,916 bytes) that ships
    /// as the asset-library fixture: 5 meshes, 4,595 vertices,
    /// 2,640 triangles (counts verified against the `gltf` crate
    /// directly). `import_glb` must report these real numbers, not
    /// header-only claims.
    fn desk_glb_fixture() -> std::path::PathBuf {
        std::path::PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../asset-library/tests/fixtures/desk.glb"
        ))
    }

    /// A GLB whose header is valid but whose JSON chunk is `{}` — no
    /// `asset` block. Header validation alone would accept it; the
    /// real mesh parser must reject it.
    fn write_assetless_glb(dir: &std::path::Path) -> std::path::PathBuf {
        let path = dir.join("assetless.glb");
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"glTF");
        bytes.extend_from_slice(&2u32.to_le_bytes()); // version 2
        bytes.extend_from_slice(&22u32.to_le_bytes()); // total length
        bytes.extend_from_slice(&2u32.to_le_bytes()); // JSON chunk length
        bytes.extend_from_slice(b"JSON");
        bytes.extend_from_slice(b"{}");
        assert_eq!(bytes.len(), 22);
        std::fs::write(&path, &bytes).unwrap();
        path
    }

    #[test]
    fn import_glb_parses_real_mesh_geometry() {
        let state = fresh();
        let dir = tmp_dir("glb");
        let good = desk_glb_fixture();

        let ok = call(
            &state,
            "import_glb",
            json!({ "path": good.to_str().unwrap() }),
            1,
        );
        assert!(ok.get("error").is_none(), "real Desk GLB rejected: {ok}");
        let result = tool_result(&ok);
        assert_eq!(result["format"], "glb");
        assert!(result["id"].as_str().is_some_and(|s| !s.is_empty()));
        // Real geometry from the parser — not header claims.
        assert_eq!(result["mesh_count"], 5, "Desk GLB mesh count: {result}");
        assert_eq!(
            result["vertex_count"], 4595,
            "Desk GLB vertex count: {result}"
        );
        assert_eq!(
            result["triangle_count"], 2640,
            "Desk GLB triangle count: {result}"
        );
        assert!(
            result["mesh_info"]["extents"].is_array(),
            "mesh analysis must carry extents: {result}"
        );
        let new_id = result["id"].as_str().unwrap().to_string();

        let listed = tool_result(&call(&state, "list_objects", json!({}), 2));
        assert_eq!(listed["count"], 1);
        assert_eq!(listed["objects"][0]["id"], new_id);
        // engine-core serializes ObjectKind::Model3d as "model3d".
        assert_eq!(listed["objects"][0]["kind"], "model3d");
        // The imported object carries the collider pick from the real
        // mesh analysis (not a default Box).
        let scene = tool_result(&call(&state, "read_scene", json!({}), 3));
        let picked = scene["scene"]["objects"][0]["auto_collider"]["picked"]
            .as_str()
            .unwrap();
        assert!(
            !picked.is_empty(),
            "import must pick a collider from the mesh: {scene}"
        );

        // Valid header, no `asset` block: the real parser rejects it.
        let assetless = write_assetless_glb(&dir);
        let rejected = call(
            &state,
            "import_glb",
            json!({ "path": assetless.to_str().unwrap() }),
            4,
        );
        assert!(
            rejected.get("error").is_some(),
            "asset-less GLB was accepted"
        );
        assert!(rejected["error"]["message"]
            .as_str()
            .unwrap()
            .contains("asset"));

        // Bad magic.
        let bad = dir.join("bad.glb");
        std::fs::write(&bad, b"NOPE-not-a-glb-file-at-all").unwrap();
        let rejected = call(
            &state,
            "import_glb",
            json!({ "path": bad.to_str().unwrap() }),
            5,
        );
        assert!(
            rejected.get("error").is_some(),
            "bad-magic GLB was accepted"
        );
        assert!(rejected["error"]["message"]
            .as_str()
            .unwrap()
            .contains("glTF"));

        // Truncated file.
        let short = dir.join("short.glb");
        std::fs::write(&short, b"glTF").unwrap();
        let rejected = call(
            &state,
            "import_glb",
            json!({ "path": short.to_str().unwrap() }),
            6,
        );
        assert!(
            rejected.get("error").is_some(),
            "truncated GLB was accepted"
        );

        // Missing file.
        let missing = call(
            &state,
            "import_glb",
            json!({ "path": dir.join("nope.glb").to_str().unwrap() }),
            7,
        );
        assert!(missing.get("error").is_some(), "missing GLB was accepted");

        // Wrong extension for import_glb.
        let obj_path = dir.join("cube.obj");
        std::fs::write(&obj_path, "o Cube\nv 0 0 0\nv 1 0 0\nf 1 2 1\n").unwrap();
        let wrong_ext = call(
            &state,
            "import_glb",
            json!({ "path": obj_path.to_str().unwrap() }),
            8,
        );
        assert!(
            wrong_ext.get("error").is_some(),
            ".obj passed to import_glb was accepted"
        );

        // Still exactly one object: all rejections added nothing.
        let listed = tool_result(&call(&state, "list_objects", json!({}), 9));
        assert_eq!(listed["count"], 1);
    }

    #[test]
    fn import_model_obj_reports_real_geometry() {
        let state = fresh();
        let dir = tmp_dir("obj-geom");
        let obj = dir.join("tri.obj");
        std::fs::write(&obj, "o Tri\nv 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n").unwrap();
        let ok = call(
            &state,
            "import_model",
            json!({ "path": obj.to_str().unwrap() }),
            1,
        );
        assert!(ok.get("error").is_none(), "valid OBJ rejected: {ok}");
        let result = tool_result(&ok);
        assert_eq!(result["format"], "obj");
        assert_eq!(result["vertex_count"], 3, "one triangle = 3 vertices");
        assert_eq!(result["triangle_count"], 1);
        assert_eq!(result["mesh_count"], 1);
    }

    // --- enemy tuning keys (item 12) ---

    fn goblin_state() -> SharedState {
        let state = fresh();
        let created = call(
            &state,
            "create_object",
            json!({"id": "obj-goblin", "name": "Goblin", "kind": "sprite_2d", "position": [0, 0, 0]}),
            1,
        );
        assert!(created.get("error").is_none(), "setup failed: {created}");
        state
    }

    fn scene_object(state: &SharedState, id: i64) -> Value {
        tool_result(&call(state, "read_scene", json!({}), id))["scene"]["objects"][0].clone()
    }

    #[test]
    fn set_property_enemy_keys_write_real_fields_not_mass() {
        let state = goblin_state();
        // Health first: the old mass_kg proxy is gone — a health
        // suggestion must change enemy.health and leave mass alone.
        let set = call(
            &state,
            "set_property",
            json!({"id": "obj-goblin", "property": "enemy.health", "value": 80.0}),
            2,
        );
        assert!(set.get("error").is_none(), "enemy.health rejected: {set}");
        let obj = scene_object(&state, 3);
        assert_eq!(obj["enemy"]["health"].as_f64(), Some(80.0), "{obj}");
        assert_eq!(
            obj["physics"]["mass_kg"].as_f64(),
            Some(1.0),
            "mass must not move for a health change: {obj}"
        );
        // The other four keys, including max_health on the same
        // component (defaults fill the rest: speed 3.0, spawn 1.0,
        // damage 10.0 until set).
        for (property, value, field) in [
            ("enemy.max_health", 90.0, "max_health"),
            ("enemy.speed", 4.5, "speed"),
            ("enemy.spawn_rate", 0.8, "spawn_rate"),
            ("enemy.damage", 15.0, "damage"),
        ] {
            let set = call(
                &state,
                "set_property",
                json!({"id": "obj-goblin", "property": property, "value": value}),
                4,
            );
            assert!(set.get("error").is_none(), "{property} rejected: {set}");
            let obj = scene_object(&state, 5);
            assert_eq!(
                obj["enemy"][field].as_f64().map(|v| v as f32),
                Some(value as f32),
                "{obj}"
            );
        }
        let obj = scene_object(&state, 6);
        assert_eq!(obj["enemy"]["health"].as_f64(), Some(80.0));
        assert_eq!(obj["physics"]["mass_kg"].as_f64(), Some(1.0));

        // Unknown enemy key, non-number, and negative are all refused
        // without mutating anything.
        for (property, value) in [
            ("enemy.foo", json!(1.0)),
            ("enemy.health", json!("eighty")),
            ("enemy.health", json!(-5.0)),
            ("enemy.speed", json!(-1.0)),
        ] {
            let rejected = call(
                &state,
                "set_property",
                json!({"id": "obj-goblin", "property": property, "value": value}),
                7,
            );
            assert!(
                rejected.get("error").is_some(),
                "{property} = {value} was accepted"
            );
        }
        let obj = scene_object(&state, 8);
        assert_eq!(obj["enemy"]["health"].as_f64(), Some(80.0));
        assert_eq!(obj["enemy"]["speed"].as_f64(), Some(4.5));
    }

    #[test]
    fn set_physics_enemy_fields_and_health_cas_guard() {
        let state = goblin_state();
        // Health via set_physics with the matching CAS baseline
        // (no component yet reads as the default 100.0).
        let ok = call(
            &state,
            "set_physics",
            json!({"id": "obj-goblin", "enemy_health": 80.0, "expected_enemy_health": 100.0}),
            2,
        );
        assert!(ok.get("error").is_none(), "guarded health set failed: {ok}");
        assert_eq!(tool_result(&ok)["enemy"]["health"].as_f64(), Some(80.0));
        let obj = scene_object(&state, 3);
        assert_eq!(obj["enemy"]["health"].as_f64(), Some(80.0), "{obj}");
        assert_eq!(
            obj["physics"]["mass_kg"].as_f64(),
            Some(1.0),
            "mass must not move for a health change: {obj}"
        );

        // Stale baseline refuses and mutates nothing.
        let stale = call(
            &state,
            "set_physics",
            json!({"id": "obj-goblin", "enemy_health": 60.0, "expected_enemy_health": 100.0}),
            4,
        );
        assert!(stale.get("error").is_some(), "stale health set accepted");
        assert!(stale["error"]["message"]
            .as_str()
            .unwrap()
            .contains("stale"));
        let obj = scene_object(&state, 5);
        assert_eq!(obj["enemy"]["health"].as_f64(), Some(80.0));

        // Guard without the value it guards is a caller error.
        let missing = call(
            &state,
            "set_physics",
            json!({"id": "obj-goblin", "expected_enemy_health": 80.0}),
            6,
        );
        assert!(missing.get("error").is_some());
        assert!(missing["error"]["message"]
            .as_str()
            .unwrap()
            .contains("requires enemy_health"));

        // Speed / spawn rate / damage / max_health apply in one call.
        let ok = call(
            &state,
            "set_physics",
            json!({"id": "obj-goblin", "enemy_speed": 4.5, "enemy_spawn_rate": 0.8, "enemy_damage": 15.0, "enemy_max_health": 90.0}),
            7,
        );
        assert!(ok.get("error").is_none(), "enemy fields failed: {ok}");
        let obj = scene_object(&state, 8);
        assert_eq!(obj["enemy"]["speed"].as_f64(), Some(4.5));
        assert_eq!(
            obj["enemy"]["spawn_rate"].as_f64().map(|v| v as f32),
            Some(0.8f32)
        );
        assert_eq!(obj["enemy"]["damage"].as_f64(), Some(15.0));
        assert_eq!(obj["enemy"]["max_health"].as_f64(), Some(90.0));
        assert_eq!(obj["enemy"]["health"].as_f64(), Some(80.0));
        assert_eq!(obj["physics"]["mass_kg"].as_f64(), Some(1.0));
    }

    #[test]
    fn read_scene_reports_live_play_stats() {
        let state = fresh();
        {
            let mut s = state.lock().unwrap();
            s.play_stats.record_death();
            s.play_stats.record_death();
            s.play_stats.record_damage(12.5);
            s.play_stats.record_damage(7.5);
            s.play_stats.record_kill();
            s.play_stats.record_fall();
        }
        let scene = tool_result(&call(&state, "read_scene", json!({}), 1));
        assert_eq!(scene["play_stats"]["deaths"], 2);
        assert_eq!(scene["play_stats"]["damage_taken"].as_f64(), Some(20.0));
        assert_eq!(scene["play_stats"]["kills"], 1);
        assert_eq!(scene["play_stats"]["falls"], 1);
        // A fresh state reports zeros, never invented values.
        let fresh_scene = tool_result(&call(&fresh(), "read_scene", json!({}), 1));
        assert_eq!(fresh_scene["play_stats"]["deaths"], 0);
        assert_eq!(
            fresh_scene["play_stats"]["damage_taken"].as_f64(),
            Some(0.0)
        );
    }

    #[test]
    fn import_model_handles_gltf_and_obj() {
        let state = fresh();
        let dir = tmp_dir("model");

        // Valid .gltf JSON.
        let gltf = dir.join("scene.gltf");
        std::fs::write(&gltf, r#"{"asset": {"version": "2.0"}, "scenes": []}"#).unwrap();
        let ok = call(
            &state,
            "import_model",
            json!({ "path": gltf.to_str().unwrap() }),
            1,
        );
        assert!(ok.get("error").is_none(), "valid glTF rejected: {ok}");
        assert_eq!(tool_result(&ok)["format"], "gltf");

        // glTF JSON without "asset" is rejected.
        let bad_gltf = dir.join("bad.gltf");
        std::fs::write(&bad_gltf, r#"{"scenes": []}"#).unwrap();
        let rejected = call(
            &state,
            "import_model",
            json!({ "path": bad_gltf.to_str().unwrap() }),
            2,
        );
        assert!(
            rejected.get("error").is_some(),
            "asset-less glTF was accepted"
        );

        // Valid .obj text.
        let obj = dir.join("cube.obj");
        std::fs::write(&obj, "o Cube\nv 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n").unwrap();
        let ok = call(
            &state,
            "import_model",
            json!({ "path": obj.to_str().unwrap() }),
            3,
        );
        assert!(ok.get("error").is_none(), "valid OBJ rejected: {ok}");
        assert_eq!(tool_result(&ok)["format"], "obj");

        // OBJ with no geometry lines is rejected.
        let bad_obj = dir.join("empty.obj");
        std::fs::write(&bad_obj, "# just a comment\n").unwrap();
        let rejected = call(
            &state,
            "import_model",
            json!({ "path": bad_obj.to_str().unwrap() }),
            4,
        );
        assert!(
            rejected.get("error").is_some(),
            "geometry-less OBJ was accepted"
        );

        // Unsupported extension.
        let fbx = dir.join("model.fbx");
        std::fs::write(&fbx, b"Kaydara FBX Binary").unwrap();
        let rejected = call(
            &state,
            "import_model",
            json!({ "path": fbx.to_str().unwrap() }),
            5,
        );
        assert!(rejected.get("error").is_some(), ".fbx was accepted in v0.1");

        let listed = tool_result(&call(&state, "list_objects", json!({}), 6));
        assert_eq!(
            listed["count"], 2,
            "only the 2 valid imports should be present"
        );
    }

    #[test]
    fn http_smoke_test_on_ephemeral_port() {
        let state = fresh();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            let _ = serve_http(&state, listener);
        });

        // Retry the connect briefly: the server thread may need a moment.
        let mut stream = None;
        for _ in 0..50 {
            match TcpStream::connect(("127.0.0.1", port)) {
                Ok(s) => {
                    stream = Some(s);
                    break;
                }
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(20)),
            }
        }
        let mut stream = stream.expect("could not connect to ephemeral HTTP server");

        let body = serde_json::to_string(&json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": { "name": "http-test", "version": "0" } },
        }))
        .unwrap();
        let req = format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(req.as_bytes()).unwrap();
        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap();
        assert!(raw.starts_with("HTTP/1.1 200"), "HTTP status line: {raw}");
        let json_body = raw.split("\r\n\r\n").nth(1).expect("HTTP body missing");
        let resp: Value = serde_json::from_str(json_body).unwrap();
        assert_eq!(resp["result"]["serverInfo"]["name"], SERVER_NAME);
        assert_eq!(resp["result"]["serverInfo"]["version"], SERVER_VERSION);

        // tools/list over the same HTTP transport.
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let body = serde_json::to_string(&json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {},
        }))
        .unwrap();
        let req = format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(req.as_bytes()).unwrap();
        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap();
        let json_body = raw.split("\r\n\r\n").nth(1).expect("HTTP body missing");
        let resp: Value = serde_json::from_str(json_body).unwrap();
        let names: Vec<&str> = resp["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        for required in tool_names() {
            assert!(
                names.contains(&required),
                "HTTP tools/list missing {required}"
            );
        }

        // GET /health.
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .write_all(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap();
        assert!(raw.starts_with("HTTP/1.1 200"), "health status: {raw}");
        assert!(raw.contains("\"status\":\"ok\""), "health body: {raw}");
    }

    #[test]
    fn http_notifications_return_empty_accepted_responses() {
        let state = fresh();
        let notifications = [
            serde_json::to_string(&json!({ "jsonrpc": "2.0", "method": "ping" })).unwrap(),
            serde_json::to_string(&json!([
                { "jsonrpc": "2.0", "method": "ping" }
            ]))
            .unwrap(),
        ];

        for body in notifications {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let state = Arc::clone(&state);
            let server = thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                handle_http_connection(&state, stream).unwrap();
            });

            let mut stream = TcpStream::connect(addr).unwrap();
            let request = format!(
                "POST /mcp HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(request.as_bytes()).unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).unwrap();
            server.join().unwrap();

            let (headers, response_body) = response.split_once("\r\n\r\n").unwrap();
            assert!(headers.starts_with("HTTP/1.1 202 Accepted"), "{headers}");
            assert!(
                response_body.is_empty(),
                "notification got a body: {response_body}"
            );
        }
    }

    #[test]
    fn http_rejects_oversized_content_length_before_reading_body() {
        let state = fresh();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            handle_http_connection(&state, stream).unwrap();
        });
        let mut stream = TcpStream::connect(addr).unwrap();
        write!(
            stream,
            "POST /mcp HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n",
            MAX_HTTP_BODY_BYTES + 1
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        server.join().unwrap();
        assert!(response.starts_with("HTTP/1.1 413 Payload Too Large"));
        assert!(response.contains("Request body too large"));
    }

    // --- mod / addon / script tests ---

    /// Point a fresh state's mod scanner at temp folders.
    fn state_with_mod_dirs(state: &SharedState, dirs: Vec<std::path::PathBuf>) {
        let mut s = state.lock().unwrap();
        s.mod_dirs = dirs;
        s.rescan_mods();
    }

    fn write_manifest(dir: &std::path::Path, name: &str, json_body: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("manifest.json"), json_body).unwrap();
        let _ = name;
    }

    fn mod_fixture_root(tag: &str) -> std::path::PathBuf {
        let root = tmp_dir(tag);
        // JSON mod pack.
        write_manifest(
            &root.join("mods").join("coin-pack"),
            "Golden Coin Pack",
            r#"{
                "name": "Golden Coin Pack", "version": "1.0.0",
                "engine_version": "0.1.0", "kind": "mod", "source": "json",
                "description": "Adds a golden coin."
            }"#,
        );
        // Native mod pack (never auto-enabled).
        write_manifest(
            &root.join("mods").join("native-pack"),
            "Native FX Pack",
            r#"{
                "name": "Native FX Pack", "version": "0.3.0",
                "engine_version": "0.1.0", "kind": "mod", "source": "native",
                "entry_point": "stanbeyond_register", "library": "fx_pack.so",
                "permissions": ["filesystem.read"],
                "description": "Native effects plugin."
            }"#,
        );
        // Broken manifest: incompatible engine version.
        write_manifest(
            &root.join("mods").join("broken-pack"),
            "Broken Pack",
            r#"{
                "name": "Broken Pack", "version": "1.0.0",
                "engine_version": "0.2.0", "kind": "mod", "source": "json",
                "description": "Built for a newer engine."
            }"#,
        );
        // Sandboxed WASM mod pack (no opt-in, hot-reloadable).
        write_manifest(
            &root.join("mods").join("wasm-pack"),
            "WASM FX Pack",
            r#"{
                "name": "WASM FX Pack", "version": "0.1.0",
                "engine_version": "0.1.0", "kind": "mod", "source": "wasm",
                "library": "fx_pack.wasm",
                "description": "Sandboxed WASM effects plugin."
            }"#,
        );
        // Loose scripts in scripts/.
        let scripts = root.join("scripts");
        std::fs::create_dir_all(&scripts).unwrap();
        std::fs::write(scripts.join("hello.lua"), "-- hello script\n").unwrap();
        std::fs::write(scripts.join("notes.basic"), "PRINT \"hello\"\n").unwrap();
        root
    }

    fn list_mods(state: &SharedState, id: i64) -> Value {
        tool_result(&call(state, "list_mods", json!({}), id))
    }

    #[test]
    fn mod_scan_recognizes_uppercase_windows_dll_extension() {
        let root = tmp_dir("native-uppercase-dll");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("fx_pack.DLL"), b"native plugin placeholder").unwrap();
        std::fs::write(
            root.join("fx_pack.manifest.json"),
            r#"{
                "name": "Native FX Pack", "version": "0.3.0",
                "engine_version": "0.1.0", "kind": "mod", "source": "native",
                "entry_point": "stanbeyond_register", "library": "fx_pack.DLL",
                "permissions": ["filesystem.read"],
                "description": "Native effects plugin."
            }"#,
        )
        .unwrap();

        let (entries, errors) = crate::mods::scan_mod_dirs(&[root]);
        assert!(errors.is_empty(), "scan errors: {errors:?}");
        assert_eq!(entries.len(), 1, "entries: {entries:?}");
        let native = entries
            .iter()
            .find(|entry| entry.path.ends_with("fx_pack.DLL"))
            .expect("uppercase Windows DLL should be detected as a native plugin");
        assert_eq!(native.manifest.name, "Native FX Pack");
        assert!(native.manifest.requires_opt_in());
        assert!(!native.manifest.enabled);
    }

    #[test]
    fn mods_list_detects_mods_and_reports_native_disabled() {
        let state = fresh();
        let root = mod_fixture_root("list");
        state_with_mod_dirs(
            &state,
            vec![root.join("mods"), root.join("addons"), root.join("scripts")],
        );

        let listed = list_mods(&state, 1);
        assert_eq!(listed["count"], 5, "listed: {listed}");
        assert_eq!(listed["enabled_count"], 4);
        let names: Vec<&str> = listed["mods"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|m| m["name"].as_str())
            .collect();
        assert!(names.contains(&"Golden Coin Pack"), "{names:?}");
        assert!(names.contains(&"Native FX Pack"), "{names:?}");
        assert!(names.contains(&"WASM FX Pack"), "{names:?}");
        assert!(names.contains(&"hello"), "{names:?}");
        assert!(names.contains(&"notes"), "{names:?}");

        let by_name = |n: &str| {
            listed["mods"]
                .as_array()
                .unwrap()
                .iter()
                .find(|m| m["name"] == n)
                .unwrap()
                .clone()
        };
        let coin = by_name("Golden Coin Pack");
        assert_eq!(coin["source"], "json");
        assert_eq!(coin["kind"], "mod");
        assert_eq!(coin["folder"], "mods");
        assert_eq!(coin["enabled"], true);
        assert_eq!(coin["compatible"], true);
        assert_eq!(coin["requires_opt_in"], false);
        assert_eq!(coin["version"], "1.0.0");

        let native = by_name("Native FX Pack");
        assert_eq!(native["source"], "native");
        assert_eq!(
            native["enabled"], false,
            "native mods are never auto-enabled"
        );
        assert_eq!(native["requires_opt_in"], true);
        assert_eq!(native["sandboxed"], false);
        assert_eq!(native["hot_reloadable"], false);
        assert_eq!(native["entry_point"], "stanbeyond_register");
        assert_eq!(native["library"], "fx_pack.so");

        // Sandboxed WASM mod: enabled by default, no opt-in, hot-reloadable.
        let wasm = by_name("WASM FX Pack");
        assert_eq!(wasm["source"], "wasm");
        assert_eq!(wasm["enabled"], true);
        assert_eq!(wasm["requires_opt_in"], false);
        assert_eq!(wasm["sandboxed"], true);
        assert_eq!(wasm["hot_reloadable"], true);
        assert_eq!(wasm["library"], "fx_pack.wasm");

        let script = by_name("hello");
        assert_eq!(script["source"], "lua");
        assert_eq!(script["kind"], "script");
        assert_eq!(script["folder"], "scripts");
        assert_eq!(script["enabled"], true);
        assert_eq!(script["sandboxed"], true);
        assert_eq!(script["hot_reloadable"], true);

        let basic = by_name("notes");
        assert_eq!(basic["source"], "basic");
        assert_eq!(basic["kind"], "script");
        assert_eq!(basic["sandboxed"], true);

        // The broken manifest is reported, not silently dropped.
        assert_eq!(listed["scan_errors"].as_array().unwrap().len(), 1);
        assert!(listed["scan_errors"][0]
            .as_str()
            .unwrap()
            .contains("Broken Pack"));
    }

    #[test]
    fn mods_enable_native_requires_confirm_and_warns() {
        let state = fresh();
        let root = mod_fixture_root("enable");
        state_with_mod_dirs(&state, vec![root.join("mods"), root.join("scripts")]);

        // Native without confirm -> refused with JSON-RPC error + warning.
        let refused = call(&state, "enable_mod", json!({ "name": "Native FX Pack" }), 1);
        assert!(
            refused.get("error").is_some(),
            "native enable w/o confirm must be refused"
        );
        assert_eq!(refused["error"]["code"], -32602);
        let msg = refused["error"]["message"].as_str().unwrap();
        assert!(msg.contains("Confirmation required"), "{msg}");
        assert!(msg.contains("TRUSTED NATIVE CODE"), "{msg}");

        // Native with confirm: false -> also refused.
        let refused2 = call(
            &state,
            "enable_mod",
            json!({ "name": "Native FX Pack", "confirm": false }),
            2,
        );
        assert!(refused2.get("error").is_some());

        // Still disabled.
        assert_eq!(
            list_mods(&state, 3)["mods"]
                .as_array()
                .unwrap()
                .iter()
                .find(|m| m["name"] == "Native FX Pack")
                .unwrap()["enabled"],
            false
        );

        // Native with confirm: true -> enabled, warning in the result.
        let enabled = call(
            &state,
            "enable_mod",
            json!({ "name": "Native FX Pack", "confirm": true }),
            4,
        );
        assert!(
            enabled.get("error").is_none(),
            "confirmed native enable failed: {enabled}"
        );
        let result = tool_result(&enabled);
        assert_eq!(result["enabled"], true);
        assert!(result["warning"]
            .as_str()
            .unwrap()
            .contains("TRUSTED NATIVE CODE"));
        assert!(result["note"].as_str().unwrap().contains("NOT loaded"));

        // JSON mod needs no confirm.
        let enabled_json = call(
            &state,
            "disable_mod",
            json!({ "name": "Golden Coin Pack" }),
            5,
        );
        assert!(enabled_json.get("error").is_none());
        let re_enabled = call(
            &state,
            "enable_mod",
            json!({ "name": "Golden Coin Pack" }),
            6,
        );
        assert!(
            re_enabled.get("error").is_none(),
            "JSON enable failed: {re_enabled}"
        );
        assert_eq!(tool_result(&re_enabled)["enabled"], true);
        assert!(tool_result(&re_enabled).get("warning").is_none());

        // Unknown mod -> error.
        let unknown = call(&state, "enable_mod", json!({ "name": "No Such Mod" }), 7);
        assert!(unknown.get("error").is_some());
    }

    #[test]
    fn mods_disable_round_trip() {
        let state = fresh();
        let root = mod_fixture_root("disable");
        state_with_mod_dirs(&state, vec![root.join("mods"), root.join("scripts")]);

        let disabled = call(
            &state,
            "disable_mod",
            json!({ "name": "Golden Coin Pack" }),
            1,
        );
        assert!(
            disabled.get("error").is_none(),
            "disable failed: {disabled}"
        );
        assert_eq!(tool_result(&disabled)["enabled"], false);

        let listed = list_mods(&state, 2);
        assert_eq!(
            listed["enabled_count"], 3,
            "wasm + lua + basic should stay enabled"
        );

        // Disabling again reports already_disabled, still fine.
        let again = call(
            &state,
            "disable_mod",
            json!({ "name": "Golden Coin Pack" }),
            3,
        );
        assert!(again.get("error").is_none());
        assert_eq!(tool_result(&again)["already_disabled"], true);

        // Unknown mod -> error.
        let unknown = call(&state, "disable_mod", json!({ "name": "No Such Mod" }), 4);
        assert!(unknown.get("error").is_some());
    }

    fn write_json_mod_file(dir: &std::path::Path) -> std::path::PathBuf {
        let path = dir.join("coin-mod.json");
        std::fs::write(
            &path,
            r#"{
                "manifest": {
                    "name": "Golden Coin Pack", "version": "1.0.0",
                    "engine_version": "0.1.0", "kind": "mod", "source": "json",
                    "description": "Adds a golden coin object and a pickup event."
                },
                "objects": [{
                    "id": "obj-golden-coin", "name": "Golden Coin",
                    "kind": "sprite_2d", "asset": "sprites/golden_coin.png",
                    "position": {"x": 1.0, "y": 2.0, "z": 0.0},
                    "rotation": {"x": 0.0, "y": 0.0, "z": 0.0},
                    "scale": {"x": 1.0, "y": 1.0, "z": 1.0},
                    "visible": true,
                    "physics": {"enabled": true, "is_static": false, "mass_kg": 0.1,
                        "friction": 0.5, "restitution": 0.0, "gravity_scale": 1.0,
                        "ccd": true, "shape": "sphere"},
                    "behaviours": {"platformer": true},
                    "material": {"kind": "pbr", "base_colour": [1.0, 0.84, 0.0],
                        "metallic": 0.9, "roughness": 0.2}
                }],
                "events": [{
                    "when": "on_collision", "when_arg": "Player",
                    "condition": "is_visible", "condition_arg": null,
                    "action": "add_score", "action_target": null,
                    "action_arg": "10", "enabled": true
                }]
            }"#,
        )
        .unwrap();
        path
    }

    #[test]
    fn mods_load_json_mod_applies_objects_events_materials() {
        let state = fresh();
        let dir = tmp_dir("load");
        let path = write_json_mod_file(&dir);

        let loaded = call(
            &state,
            "load_json_mod",
            json!({ "path": path.to_str().unwrap() }),
            1,
        );
        assert!(
            loaded.get("error").is_none(),
            "valid JSON mod rejected: {loaded}"
        );
        let result = tool_result(&loaded);
        assert_eq!(result["mod"], "Golden Coin Pack");
        assert_eq!(result["loaded"]["objects"], 1);
        assert_eq!(result["loaded"]["events"], 1);
        assert_eq!(result["loaded"]["behaviours_applied"], 1);
        assert_eq!(result["loaded"]["materials"], 1);
        assert_eq!(result["object_ids"], json!(["obj-golden-coin"]));

        let listed = tool_result(&call(&state, "list_objects", json!({}), 2));
        assert_eq!(listed["count"], 1);
        assert_eq!(listed["objects"][0]["id"], "obj-golden-coin");
        assert_eq!(listed["objects"][0]["name"], "Golden Coin");
        // The fixture writes "sprite_2d"; it normalizes to serde's "sprite2d".
        assert_eq!(listed["objects"][0]["kind"], "sprite2d");

        let scene = tool_result(&call(&state, "read_scene", json!({}), 3));
        assert_eq!(scene["scene"]["events"].as_array().unwrap().len(), 1);
        assert_eq!(scene["scene"]["events"][0]["action"], "add_score");

        // The loaded mod is now registered and enabled.
        let mods = list_mods(&state, 4);
        assert!(mods["mods"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["name"] == "Golden Coin Pack" && m["enabled"] == true));

        // Loading the same file again collides on the object id: refused,
        // scene unchanged.
        let again = call(
            &state,
            "load_json_mod",
            json!({ "path": path.to_str().unwrap() }),
            5,
        );
        assert!(
            again.get("error").is_some(),
            "duplicate-id reload was accepted"
        );
        assert!(again["error"]["message"]
            .as_str()
            .unwrap()
            .contains("already exists"));
        let listed = tool_result(&call(&state, "list_objects", json!({}), 6));
        assert_eq!(listed["count"], 1);
    }

    #[test]
    fn mods_load_json_mod_rejects_invalid() {
        let state = fresh();
        let dir = tmp_dir("loadbad");

        // Incompatible engine version.
        let bad_version = dir.join("bad-version.json");
        std::fs::write(
            &bad_version,
            r#"{"manifest": {"name": "Future Pack", "version": "1.0.0",
                "engine_version": "0.2.0", "kind": "mod", "source": "json"},
                "objects": [], "events": []}"#,
        )
        .unwrap();
        let rejected = call(
            &state,
            "load_json_mod",
            json!({ "path": bad_version.to_str().unwrap() }),
            1,
        );
        assert!(
            rejected.get("error").is_some(),
            "incompatible engine version accepted"
        );
        assert!(rejected["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not compatible"));

        // JSON mod whose manifest declares source "native".
        let native_src = dir.join("native-src.json");
        std::fs::write(
            &native_src,
            r#"{"manifest": {"name": "Sneaky Pack", "version": "1.0.0",
                "engine_version": "0.1.0", "kind": "mod", "source": "native",
                "entry_point": "x", "library": "x.dll"},
                "objects": [], "events": []}"#,
        )
        .unwrap();
        let rejected = call(
            &state,
            "load_json_mod",
            json!({ "path": native_src.to_str().unwrap() }),
            2,
        );
        assert!(
            rejected.get("error").is_some(),
            "native-source JSON mod accepted"
        );
        assert!(rejected["error"]["message"]
            .as_str()
            .unwrap()
            .contains("source \"json\""));

        // Malformed JSON.
        let malformed = dir.join("malformed.json");
        std::fs::write(&malformed, "{ this is not json").unwrap();
        let rejected = call(
            &state,
            "load_json_mod",
            json!({ "path": malformed.to_str().unwrap() }),
            3,
        );
        assert!(rejected.get("error").is_some(), "malformed JSON accepted");

        // Missing file.
        let missing = call(
            &state,
            "load_json_mod",
            json!({ "path": dir.join("nope.json").to_str().unwrap() }),
            4,
        );
        assert!(missing.get("error").is_some(), "missing file accepted");

        // Material member that is not an object.
        let bad_material = dir.join("bad-material.json");
        std::fs::write(
            &bad_material,
            r#"{"manifest": {"name": "Bad Mat", "version": "1.0.0",
                "engine_version": "0.1.0", "kind": "mod", "source": "json"},
                "objects": [{"id": "obj-1", "name": "X", "kind": "sprite_2d",
                    "asset": null, "position": {"x": 0, "y": 0, "z": 0},
                    "rotation": {"x": 0, "y": 0, "z": 0},
                    "scale": {"x": 1, "y": 1, "z": 1}, "visible": true,
                    "physics": {"enabled": false, "is_static": false, "mass_kg": 1,
                        "friction": 0.5, "restitution": 0, "gravity_scale": 1,
                        "ccd": true, "shape": "box"},
                    "behaviours": {}, "material": "shiny"}],
                "events": []}"#,
        )
        .unwrap();
        let rejected = call(
            &state,
            "load_json_mod",
            json!({ "path": bad_material.to_str().unwrap() }),
            5,
        );
        assert!(
            rejected.get("error").is_some(),
            "non-object material accepted"
        );
        assert!(rejected["error"]["message"]
            .as_str()
            .unwrap()
            .contains("material"));

        // Nothing was applied by any rejection.
        let listed = tool_result(&call(&state, "list_objects", json!({}), 6));
        assert_eq!(listed["count"], 0);
    }

    #[test]
    fn mods_list_rescan_picks_up_new_mod() {
        let state = fresh();
        let root = mod_fixture_root("rescan");
        state_with_mod_dirs(&state, vec![root.join("mods"), root.join("scripts")]);
        assert_eq!(list_mods(&state, 1)["count"], 5);

        // Add a new pack after the first scan.
        write_manifest(
            &root.join("mods").join("late-pack"),
            "Late Pack",
            r#"{
                "name": "Late Pack", "version": "1.0.0",
                "engine_version": "0.1.0", "kind": "addon", "source": "json",
                "description": "Arrived after startup."
            }"#,
        );
        // Plain list does not rescan: still 5.
        assert_eq!(list_mods(&state, 2)["count"], 5);
        // Explicit rescan picks it up.
        let rescanned = tool_result(&call(&state, "list_mods", json!({ "rescan": true }), 3));
        assert_eq!(rescanned["count"], 6, "rescanned: {rescanned}");
        assert!(rescanned["mods"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["name"] == "Late Pack" && m["kind"] == "addon"));
    }

    // --- install_mod_pack tests ---

    /// Build a real .zip pack in memory: root manifest.json + extra files.
    fn pack_bytes(manifest: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
        use zip::write::SimpleFileOptions;
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buf);
            let options = SimpleFileOptions::default();
            zip.start_file("manifest.json", options).unwrap();
            std::io::Write::write_all(&mut zip, manifest.as_bytes()).unwrap();
            for (name, data) in files {
                zip.start_file(*name, options).unwrap();
                std::io::Write::write_all(&mut zip, data).unwrap();
            }
            zip.finish().unwrap();
        }
        buf.into_inner()
    }

    fn coin_pack_manifest() -> &'static str {
        r#"{
            "name": "Golden Coin Pack", "version": "1.0.0",
            "engine_version": "0.1.0", "kind": "mod", "source": "json",
            "description": "Adds a golden coin."
        }"#
    }

    #[test]
    fn mods_install_pack_from_path_installs_and_registers() {
        let state = fresh();
        let root = tmp_dir("pack-path");
        state_with_mod_dirs(&state, vec![root.join("mods"), root.join("scripts")]);

        let bytes = pack_bytes(coin_pack_manifest(), &[("assets/coin.png", b"fake-png")]);
        let pack_path = root.join("coin-pack.zip");
        std::fs::write(&pack_path, &bytes).unwrap();

        let installed = call(
            &state,
            "install_mod_pack",
            json!({ "path": pack_path.to_str().unwrap() }),
            1,
        );
        assert!(
            installed.get("error").is_none(),
            "install failed: {installed}"
        );
        let result = tool_result(&installed);
        assert_eq!(result["installed"]["name"], "Golden Coin Pack");
        assert_eq!(result["installed"]["source"], "json");
        assert_eq!(result["installed"]["enabled"], true);
        assert_eq!(result["installed"]["folder"], "mods");
        assert_eq!(result["files"], json!(["assets/coin.png"]));
        assert_eq!(result["overwritten"], false);

        // Files really landed on disk under mods/<sanitized name>/.
        let install_dir = std::path::PathBuf::from(result["installed"]["path"].as_str().unwrap());
        assert!(
            install_dir.join("manifest.json").exists(),
            "{install_dir:?}"
        );
        assert!(install_dir.join("assets/coin.png").exists());

        // list_mods sees the installed pack.
        let listed = list_mods(&state, 2);
        assert!(listed["mods"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["name"] == "Golden Coin Pack"));

        // Second install without confirm is refused (no overwrite).
        let refused = call(
            &state,
            "install_mod_pack",
            json!({ "path": pack_path.to_str().unwrap() }),
            3,
        );
        assert!(
            refused.get("error").is_some(),
            "overwrite without confirm was allowed"
        );
        assert!(refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("confirm"));

        // With confirm: true it overwrites.
        let again = call(
            &state,
            "install_mod_pack",
            json!({ "path": pack_path.to_str().unwrap(), "confirm": true }),
            4,
        );
        assert!(
            again.get("error").is_none(),
            "confirmed overwrite failed: {again}"
        );
        assert_eq!(tool_result(&again)["overwritten"], true);
    }

    #[test]
    fn mods_install_pack_from_base64() {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let state = fresh();
        let root = tmp_dir("pack-b64");
        state_with_mod_dirs(&state, vec![root.join("mods")]);

        let bytes = pack_bytes(coin_pack_manifest(), &[("readme.txt", b"hi")]);
        let b64 = STANDARD.encode(&bytes);
        let installed = call(&state, "install_mod_pack", json!({ "base64": b64 }), 1);
        assert!(
            installed.get("error").is_none(),
            "base64 install failed: {installed}"
        );
        assert_eq!(
            tool_result(&installed)["installed"]["name"],
            "Golden Coin Pack"
        );

        // Invalid base64 is rejected.
        let bad = call(
            &state,
            "install_mod_pack",
            json!({ "base64": "!!!not-base64!!!" }),
            2,
        );
        assert!(bad.get("error").is_some());

        // Exactly one of path/base64.
        let both = call(
            &state,
            "install_mod_pack",
            json!({ "path": "/tmp/x.zip", "base64": b64 }),
            3,
        );
        assert!(both.get("error").is_some());
        let neither = call(&state, "install_mod_pack", json!({}), 4);
        assert!(neither.get("error").is_some());
    }

    #[test]
    fn mods_install_pack_rejects_bad_packs() {
        let state = fresh();
        let root = tmp_dir("pack-bad");
        state_with_mod_dirs(&state, vec![root.join("mods")]);

        // Not a zip at all (no PK magic).
        let not_zip = call(
            &state,
            "install_mod_pack",
            json!({ "base64": "aGVsbG8gd29ybGQ=" }),
            1,
        );
        assert!(not_zip.get("error").is_some(), "non-zip bytes accepted");
        assert!(not_zip["error"]["message"]
            .as_str()
            .unwrap()
            .contains("zip magic"));

        // Zip with no root manifest.
        let no_manifest = pack_bytes(
            r#"{"name": "x", "version": "1", "engine_version": "0.1.0", "kind": "mod", "source": "json"}"#,
            &[],
        );
        // pack_bytes always writes manifest.json; build a manifest-less zip directly.
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buf);
            zip.start_file("mod.json", zip::write::SimpleFileOptions::default())
                .unwrap();
            std::io::Write::write_all(&mut zip, b"{}").unwrap();
            zip.finish().unwrap();
        }
        let _ = no_manifest;
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let rejected = call(
            &state,
            "install_mod_pack",
            json!({ "base64": STANDARD.encode(buf.into_inner()) }),
            2,
        );
        assert!(
            rejected.get("error").is_some(),
            "manifest-less pack accepted"
        );
        assert!(rejected["error"]["message"]
            .as_str()
            .unwrap()
            .contains("manifest.json"));

        // Incompatible engine version in the pack manifest.
        let bad_version = pack_bytes(
            r#"{"name": "Future Pack", "version": "1.0.0",
                "engine_version": "0.2.0", "kind": "mod", "source": "json"}"#,
            &[],
        );
        let rejected = call(
            &state,
            "install_mod_pack",
            json!({ "base64": STANDARD.encode(&bad_version) }),
            3,
        );
        assert!(
            rejected.get("error").is_some(),
            "incompatible pack accepted"
        );
        assert!(rejected["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not compatible"));

        // Path traversal entry is rejected.
        let traversal = pack_bytes(coin_pack_manifest(), &[("../evil.txt", b"evil")]);
        let rejected = call(
            &state,
            "install_mod_pack",
            json!({ "base64": STANDARD.encode(&traversal) }),
            4,
        );
        assert!(rejected.get("error").is_some(), "traversal pack accepted");
        assert!(rejected["error"]["message"]
            .as_str()
            .unwrap()
            .contains("traversal"));
        assert!(
            !root.join("evil.txt").exists(),
            "traversal file escaped the install dir"
        );

        // Missing pack file.
        let missing = call(
            &state,
            "install_mod_pack",
            json!({ "path": root.join("nope.zip").to_str().unwrap() }),
            5,
        );
        assert!(missing.get("error").is_some(), "missing pack file accepted");
    }

    #[test]
    fn mods_install_pack_native_is_not_auto_enabled() {
        let state = fresh();
        let root = tmp_dir("pack-native");
        state_with_mod_dirs(&state, vec![root.join("mods")]);

        let bytes = pack_bytes(
            r#"{
                "name": "Native FX Pack", "version": "0.3.0",
                "engine_version": "0.1.0", "kind": "mod", "source": "native",
                "entry_point": "stanbeyond_register", "library": "fx_pack.so",
                "description": "Native effects plugin."
            }"#,
            &[("fx_pack.so", b"fake-so")],
        );
        let pack_path = root.join("native-pack.zip");
        std::fs::write(&pack_path, &bytes).unwrap();

        let installed = call(
            &state,
            "install_mod_pack",
            json!({ "path": pack_path.to_str().unwrap() }),
            1,
        );
        assert!(
            installed.get("error").is_none(),
            "native pack install failed: {installed}"
        );
        let result = tool_result(&installed);
        assert_eq!(result["installed"]["source"], "native");
        assert_eq!(
            result["installed"]["enabled"], false,
            "installed native mod must not be auto-enabled"
        );

        // The opt-in gate still applies after install.
        let refused = call(&state, "enable_mod", json!({ "name": "Native FX Pack" }), 2);
        assert!(refused.get("error").is_some());
        let enabled = call(
            &state,
            "enable_mod",
            json!({ "name": "Native FX Pack", "confirm": true }),
            3,
        );
        assert!(enabled.get("error").is_none());
        assert!(tool_result(&enabled)["warning"]
            .as_str()
            .unwrap()
            .contains("TRUSTED NATIVE CODE"));
    }

    // --- STANBEYOND Basic flooding + GLB workflow tests ---

    #[test]
    fn context_and_control_tools_are_listed() {
        let state = fresh();
        let resp = rpc(&state, "tools/list", json!({}), 1);
        let tools = resp["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        for required in [
            "get_basic_reference",
            "get_lua_reference",
            "run_lua",
            "run_basic",
            "create_script",
            "get_glb_workflow",
            "list_controls",
            "bind_action",
            "get_bindings",
        ] {
            assert!(names.contains(&required), "tools/list missing {required}");
        }
        assert_eq!(names.len(), tool_names().len());
    }

    #[test]
    fn get_basic_reference_returns_reference_with_source_header() {
        let state = fresh();
        let resp = call(&state, "get_basic_reference", json!({}), 1);
        assert!(
            resp.get("error").is_none(),
            "get_basic_reference failed: {resp}"
        );
        let result = tool_result(&resp);
        assert!(result["source"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(result["fallback"].is_boolean());
        let reference = result["reference"].as_str().unwrap();
        assert!(!reference.is_empty());
        assert!(
            reference.starts_with("Source: "),
            "reference must start with the Source header, got: {}",
            &reference[..reference.len().min(200)]
        );
        // Basic keywords, whichever source served the text.
        for kw in ["PRINT", "CREATE", "IF", "FOR", "WHILE"] {
            assert!(reference.contains(kw), "reference missing keyword {kw}");
        }
        // In this workspace the scripting crate's file exists, so the
        // tool must NOT be serving the fallback.
        assert_eq!(result["fallback"], false, "source: {}", result["source"]);
        assert!(result["source"].as_str().unwrap().contains("scripting"));
    }

    #[test]
    fn get_glb_workflow_mentions_datasets_and_tools() {
        let state = fresh();
        let resp = call(&state, "get_glb_workflow", json!({}), 1);
        assert!(
            resp.get("error").is_none(),
            "get_glb_workflow failed: {resp}"
        );
        let result = tool_result(&resp);
        let workflow = result["workflow"].as_str().unwrap();
        for needle in [
            "Dataset 1",
            "Dataset 2",
            "3,918",
            "4,146",
            "import_glb",
            "create_object",
            "set_property",
        ] {
            assert!(workflow.contains(needle), "workflow missing {needle}");
        }
        // The 40 domains, with the verification split adding up.
        let domains = result["domains"].as_array().unwrap();
        assert_eq!(domains.len(), 40, "domains: {domains:?}");
        assert_eq!(result["domains_verified_from_local_index"], 25);
        assert_eq!(result["domains_verified_from_dataset_card_only"], 15);
        assert_eq!(result["domains_unverified"], 0);
        assert!(domains.iter().any(|d| d == "enemies"));
        assert!(domains.iter().any(|d| d == "camping_and_travel"));
    }

    #[test]
    fn tool_descriptions_mention_basic() {
        let state = fresh();
        let resp = rpc(&state, "tools/list", json!({}), 1);
        let tools = resp["result"]["tools"].as_array().unwrap();
        let desc = |name: &str| {
            tools.iter().find(|t| t["name"] == name).unwrap()["description"]
                .as_str()
                .unwrap()
                .to_string()
        };
        for name in [
            "create_object",
            "add_event_row",
            "set_property",
            "set_physics",
            "import_glb",
            "run_play_test",
        ] {
            assert!(
                desc(name).contains("Basic"),
                "{name} description does not mention Basic: {}",
                desc(name)
            );
        }
        // The initialize handshake points at the reference tool.
        let init = rpc(&state, "initialize", json!({}), 2);
        let instructions = init["result"]["instructions"].as_str().unwrap();
        assert!(instructions.contains("STANBEYOND Basic"));
        assert!(instructions.contains("get_basic_reference"));
    }

    // --- Lua flooding + run_lua / run_basic / create_script tests ---

    #[test]
    fn get_lua_reference_returns_reference_with_source_header() {
        let state = fresh();
        let resp = call(&state, "get_lua_reference", json!({}), 1);
        assert!(
            resp.get("error").is_none(),
            "get_lua_reference failed: {resp}"
        );
        let result = tool_result(&resp);
        assert!(result["source"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(result["fallback"].is_boolean());
        let reference = result["reference"].as_str().unwrap();
        assert!(!reference.is_empty());
        assert!(
            reference.starts_with("Source: "),
            "reference must start with the Source header, got: {}",
            &reference[..reference.len().min(200)]
        );
        // Engine globals, whichever source served the text.
        for name in [
            "create_object",
            "move_object",
            "set_property",
            "get_property",
            "destroy_object",
            "find_object",
            "list_objects",
            "add_event_row",
            "import_glb",
            "set_quality",
            "bind_control",
        ] {
            assert!(reference.contains(name), "reference missing global {name}");
        }
        if result["fallback"] == true {
            // LUA-API.md has not landed yet: the marked fallback serves.
            assert!(
                result["source"].as_str().unwrap().contains("fallback"),
                "source: {}",
                result["source"]
            );
            assert!(reference.contains("FALLBACK"));
        } else {
            // The real file landed: it must come from the scripting crate.
            assert!(result["source"].as_str().unwrap().contains("scripting"));
        }
    }

    #[test]
    fn instructions_mention_lua_and_basic_and_descriptions_mention_lua() {
        let state = fresh();
        let init = rpc(&state, "initialize", json!({}), 1);
        let instructions = init["result"]["instructions"].as_str().unwrap();
        assert!(instructions.contains("Lua"), "instructions: {instructions}");
        assert!(instructions.contains("STANBEYOND Basic"));
        assert!(instructions.contains("get_lua_reference"));
        assert!(instructions.contains("get_basic_reference"));
        assert!(instructions.contains("run_lua"));
        assert!(instructions.contains("run_basic"));

        let resp = rpc(&state, "tools/list", json!({}), 2);
        let tools = resp["result"]["tools"].as_array().unwrap();
        let desc = |name: &str| {
            tools.iter().find(|t| t["name"] == name).unwrap()["description"]
                .as_str()
                .unwrap()
                .to_string()
        };
        for name in [
            "create_object",
            "add_event_row",
            "set_property",
            "set_physics",
            "import_glb",
            "run_play_test",
            "create_script",
        ] {
            assert!(
                desc(name).contains("Lua"),
                "{name} description does not mention Lua: {}",
                desc(name)
            );
        }
        for name in ["run_lua", "run_basic"] {
            let description = desc(name);
            assert!(
                description.contains("5,000,000 VM"),
                "{name} description omits the instruction budget: {description}"
            );
            assert!(
                description.contains("64 MiB"),
                "{name} description omits the memory cap: {description}"
            );
        }
    }

    #[test]
    fn run_lua_creates_and_moves_object() {
        let state = fresh();
        let ran = call(
            &state,
            "run_lua",
            json!({ "code": "local hero = create_object(\"Hero\", \"sprite\", 1, 2, 0)\nmove_object(hero, 10, 20, 0)\nprint(\"Hero ready\")" }),
            1,
        );
        assert!(ran.get("error").is_none(), "run_lua failed: {ran}");
        let result = tool_result(&ran);
        assert_eq!(result["language"], "lua");
        assert_eq!(result["executed"], true);
        assert_eq!(result["object_count"], 1);
        assert_eq!(result["event_count"], 0);
        assert_eq!(result["logs"], json!(["Hero ready"]));

        // The scene really changed: the object is there, moved.
        let listed = tool_result(&call(&state, "list_objects", json!({}), 2));
        assert_eq!(listed["count"], 1);
        assert_eq!(listed["objects"][0]["name"], "Hero");
        assert_eq!(listed["objects"][0]["position"], json!([10.0, 20.0, 0.0]));

        // A second run sees the first run's scene (state persists).
        let ran2 = call(
            &state,
            "run_lua",
            json!({ "code": "set_property(\"Hero\", \"visible\", false)\nreturn object_count()" }),
            3,
        );
        assert!(ran2.get("error").is_none(), "second run_lua failed: {ran2}");
        assert_eq!(tool_result(&ran2)["object_count"], 1);
        let scene = tool_result(&call(&state, "read_scene", json!({}), 4));
        assert_eq!(scene["scene"]["objects"][0]["visible"], false);
    }

    #[test]
    fn run_lua_rejects_bad_syntax_and_leaves_scene_unchanged() {
        let state = fresh();
        // Seed one object so "unchanged" is observable.
        let _ = call(
            &state,
            "create_object",
            json!({ "name": "Kept", "kind": "sprite_2d" }),
            1,
        );

        // Not Lua at all.
        let bad = call(
            &state,
            "run_lua",
            json!({ "code": "this is not lua !!!" }),
            2,
        );
        assert!(bad.get("error").is_some(), "bad Lua was accepted");
        assert!(
            bad["error"]["message"]
                .as_str()
                .unwrap()
                .contains("Lua error"),
            "message: {}",
            bad["error"]["message"]
        );
        // Unknown object kind is a Lua error too.
        let bad_kind = call(
            &state,
            "run_lua",
            json!({ "code": "create_object(\"x\", \"widget\", 0, 0, 0)" }),
            3,
        );
        assert!(bad_kind.get("error").is_some(), "unknown kind accepted");
        // Empty code is rejected outright.
        let empty = call(&state, "run_lua", json!({ "code": "   " }), 4);
        assert!(empty.get("error").is_some(), "empty code accepted");

        // Nothing was applied by any rejection.
        let listed = tool_result(&call(&state, "list_objects", json!({}), 5));
        assert_eq!(listed["count"], 1);
        assert_eq!(listed["objects"][0]["name"], "Kept");
    }

    #[test]
    fn run_lua_renumbers_duplicate_ids_on_nonempty_scene() {
        let state = fresh();
        let created = tool_result(&call(
            &state,
            "create_object",
            json!({ "name": "First", "kind": "sprite_2d" }),
            1,
        ));
        assert_eq!(created["created"]["id"], "obj-1");

        // The script engine restarts ids at obj-1: without the
        // write-back fix-up the script's object would also be obj-1.
        let ran = call(
            &state,
            "run_lua",
            json!({ "code": "create_object(\"Second\", \"sprite\", 0, 0, 0)" }),
            2,
        );
        assert!(ran.get("error").is_none(), "run_lua failed: {ran}");
        let listed = tool_result(&call(&state, "list_objects", json!({}), 3));
        assert_eq!(listed["count"], 2);
        let ids: Vec<&str> = listed["objects"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|o| o["id"].as_str())
            .collect();
        assert!(ids.contains(&"obj-1"), "ids: {ids:?}");
        assert!(ids.contains(&"obj-2"), "ids: {ids:?}");

        // The MCP id counter moved past both: the next MCP object is obj-3.
        let third = tool_result(&call(
            &state,
            "create_object",
            json!({ "name": "Third", "kind": "sprite_2d" }),
            4,
        ));
        assert_eq!(third["created"]["id"], "obj-3");
    }

    #[test]
    fn run_lua_duplicate_id_repair_preserves_existing_event_targets() {
        let state = fresh();
        let created = tool_result(&call(
            &state,
            "create_object",
            json!({ "name": "Original", "kind": "sprite_2d" }),
            1,
        ));
        assert_eq!(created["created"]["id"], "obj-1");
        let mut event = EventRow::new("on_collision", "always", "destroy_object");
        event.action_target = Some("obj-1".to_string());
        state.lock().unwrap().scene.events.push(event);

        let ran = call(
            &state,
            "run_lua",
            json!({ "code": "create_object(\"Scripted\", \"sprite\", 0, 0, 0)" }),
            2,
        );
        assert!(ran.get("error").is_none(), "run_lua failed: {ran}");
        let state = state.lock().unwrap();
        assert_eq!(state.scene.objects[0].id, "obj-1");
        assert_eq!(state.scene.objects[1].id, "obj-2");
        assert_eq!(
            state.scene.events[0].action_target.as_deref(),
            Some("obj-1"),
            "the pre-existing row must still target the original object"
        );
    }

    #[test]
    fn run_basic_executes_end_to_end() {
        let state = fresh();
        let ran = call(
            &state,
            "run_basic",
            json!({ "code": "REM Basic demo\nLET hero = CREATE SPRITE \"hero\"\nMOVE hero, 10, 20\nPRINT \"Hero ready\"\nFOR i = 1 TO 3\n  PRINT i\nNEXT" }),
            1,
        );
        assert!(ran.get("error").is_none(), "run_basic failed: {ran}");
        let result = tool_result(&ran);
        assert_eq!(result["language"], "basic");
        assert_eq!(result["executed"], true);
        assert_eq!(result["object_count"], 1);
        assert_eq!(result["logs"], json!(["Hero ready", "1", "2", "3"]));
        // The transpiled Lua is returned, so the caller can see what ran.
        assert!(
            result["transpiled_lua"]
                .as_str()
                .unwrap()
                .contains("create_object"),
            "transpiled: {}",
            result["transpiled_lua"]
        );

        let listed = tool_result(&call(&state, "list_objects", json!({}), 2));
        assert_eq!(listed["objects"][0]["name"], "hero");
        assert_eq!(listed["objects"][0]["position"], json!([10.0, 20.0, 0.0]));
    }

    #[test]
    fn run_basic_rejects_bad_basic_and_leaves_scene_unchanged() {
        let state = fresh();
        // Unclosed IF: the transpiler reports the line.
        let bad = call(
            &state,
            "run_basic",
            json!({ "code": "IF 1 = 1 THEN\n  PRINT \"never closed\"" }),
            1,
        );
        assert!(bad.get("error").is_some(), "unclosed IF accepted");
        assert!(
            bad["error"]["message"]
                .as_str()
                .unwrap()
                .contains("Basic error"),
            "message: {}",
            bad["error"]["message"]
        );
        // A bad statement inside an otherwise good program also fails whole.
        let bad2 = call(
            &state,
            "run_basic",
            json!({ "code": "CREATE SPRITE \"Hero\"\nCREATE WIDGET \"Nope\"" }),
            2,
        );
        assert!(bad2.get("error").is_some(), "unknown CREATE kind accepted");

        let listed = tool_result(&call(&state, "list_objects", json!({}), 3));
        assert_eq!(listed["count"], 0, "failed Basic applied objects");
    }

    #[test]
    fn create_script_validates_both_languages_and_rejects_bad() {
        let state = fresh();

        // Good Lua.
        let stored = call(
            &state,
            "create_script",
            json!({ "name": "coin-spawner", "language": "lua", "code": "create_object(\"Coin\", \"sprite\", 2, 1, 0)" }),
            1,
        );
        assert!(stored.get("error").is_none(), "good Lua rejected: {stored}");
        assert_eq!(tool_result(&stored)["stored"]["language"], "lua");
        assert_eq!(tool_result(&stored)["stored"]["name"], "coin-spawner");
        assert_eq!(tool_result(&stored)["script_count"], 1);

        // Good Basic.
        let stored2 = call(
            &state,
            "create_script",
            json!({ "name": "hero-spawner", "language": "basic", "code": "CREATE SPRITE \"Hero\"\nMOVE \"Hero\", 1, 2" }),
            2,
        );
        assert!(
            stored2.get("error").is_none(),
            "good Basic rejected: {stored2}"
        );
        assert_eq!(tool_result(&stored2)["script_count"], 2);

        // Stored scripts are NOT executed against the live scene.
        let listed = tool_result(&call(&state, "list_objects", json!({}), 3));
        assert_eq!(listed["count"], 0);

        // Bad Lua: syntax error rejected with a Lua error.
        let bad_lua = call(
            &state,
            "create_script",
            json!({ "name": "broken-lua", "language": "lua", "code": "this is not lua !!!" }),
            4,
        );
        assert!(bad_lua.get("error").is_some(), "bad Lua accepted");
        assert!(
            bad_lua["error"]["message"]
                .as_str()
                .unwrap()
                .contains("Lua error"),
            "message: {}",
            bad_lua["error"]["message"]
        );

        // Bad Basic: unclosed IF rejected with a Basic error.
        let bad_basic = call(
            &state,
            "create_script",
            json!({ "name": "broken-basic", "language": "basic", "code": "IF 1 = 1 THEN\n  PRINT \"x\"" }),
            5,
        );
        assert!(bad_basic.get("error").is_some(), "bad Basic accepted");
        assert!(
            bad_basic["error"]["message"]
                .as_str()
                .unwrap()
                .contains("Basic error"),
            "message: {}",
            bad_basic["error"]["message"]
        );

        // Bad language rejected.
        let bad_lang = call(
            &state,
            "create_script",
            json!({ "name": "x", "language": "python", "code": "print(1)" }),
            6,
        );
        assert!(
            bad_lang.get("error").is_some(),
            "python accepted as a language"
        );

        // Duplicate name rejected (no overwrite).
        let dup = call(
            &state,
            "create_script",
            json!({ "name": "coin-spawner", "language": "lua", "code": "print(1)" }),
            7,
        );
        assert!(dup.get("error").is_some(), "duplicate name accepted");
        assert!(
            dup["error"]["message"]
                .as_str()
                .unwrap()
                .contains("already stored"),
            "message: {}",
            dup["error"]["message"]
        );

        // Empty name / empty code rejected.
        let empty_name = call(
            &state,
            "create_script",
            json!({ "name": "  ", "language": "lua", "code": "print(1)" }),
            8,
        );
        assert!(empty_name.get("error").is_some(), "empty name accepted");
        let empty_code = call(
            &state,
            "create_script",
            json!({ "name": "empty", "language": "lua", "code": "  " }),
            9,
        );
        assert!(empty_code.get("error").is_some(), "empty code accepted");

        // A capitalised language value is accepted (case-insensitive).
        let upper = call(
            &state,
            "create_script",
            json!({ "name": "upper", "language": "Lua", "code": "print(1)" }),
            10,
        );
        assert!(
            upper.get("error").is_none(),
            "capitalised Lua rejected: {upper}"
        );
        assert_eq!(tool_result(&upper)["script_count"], 3);
    }

    // --- control tools tests ---

    /// Bindings for one action, as (input-json, device_id) pairs.
    fn bindings_of(result: &Value) -> Vec<(Value, Option<String>)> {
        result["bindings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| {
                (
                    b["input"].clone(),
                    b["device_id"].as_str().map(|s| s.to_string()),
                )
            })
            .collect()
    }

    #[test]
    fn list_controls_returns_keyboard_and_mouse() {
        let state = fresh();
        let resp = call(&state, "list_controls", json!({}), 1);
        assert!(resp.get("error").is_none(), "list_controls failed: {resp}");
        let result = tool_result(&resp);
        assert_eq!(result["device_count"], 2);
        let ids: Vec<&str> = result["devices"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|d| d["id"].as_str())
            .collect();
        assert!(ids.contains(&"keyboard-0"), "{ids:?}");
        assert!(ids.contains(&"mouse-0"), "{ids:?}");
        let types: Vec<&str> = result["devices"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|d| d["input_type"].as_str())
            .collect();
        assert!(types.contains(&"keyboard"));
        assert!(types.contains(&"mouse"));
        assert_eq!(result["active_profile"], "Default");
        // Bindings per action for the active profile: jump has Space.
        let jump = &result["bindings_by_action"]["jump"];
        assert!(jump
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["input"] == json!({"key": "Space"})));
    }

    #[test]
    fn bind_action_adds_binding_and_get_bindings_reflects_it() {
        let state = fresh();
        // Object form: {"key": "K"}.
        let bound = call(
            &state,
            "bind_action",
            json!({ "action": "jump", "input": { "key": "K" } }),
            1,
        );
        assert!(bound.get("error").is_none(), "bind failed: {bound}");
        let result = tool_result(&bound);
        assert_eq!(result["action"], "jump");
        assert_eq!(result["replaced"], false);
        let bindings = bindings_of(&result);
        assert_eq!(bindings.len(), 4, "3 defaults + K, got {bindings:?}");
        assert!(bindings.iter().any(|(i, _)| *i == json!({"key": "K"})));
        // Defaults are still there (add, not replace).
        assert!(bindings.iter().any(|(i, _)| *i == json!({"key": "Space"})));

        // String form: a bare key name means a keyboard key.
        let bound2 = call(
            &state,
            "bind_action",
            json!({ "action": "interact", "input": "Q" }),
            2,
        );
        assert!(
            bound2.get("error").is_none(),
            "string-form bind failed: {bound2}"
        );
        assert!(bindings_of(&tool_result(&bound2))
            .iter()
            .any(|(i, _)| *i == json!({"key": "Q"})));

        // get_bindings reflects both additions on the active profile.
        let got = tool_result(&call(&state, "get_bindings", json!({}), 3));
        assert_eq!(got["active_profile"], "Default");
        assert_eq!(got["profile"]["name"], "Default");
        let jump_bindings: Vec<Value> = got["profile"]["bindings"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|b| b["action"] == "jump")
            .map(|b| b["input"].clone())
            .collect();
        assert_eq!(jump_bindings.len(), 4);
        assert!(jump_bindings.contains(&json!({"key": "K"})));

        // Adding the exact same binding again does not duplicate it.
        let again = call(
            &state,
            "bind_action",
            json!({ "action": "jump", "input": { "key": "K" } }),
            4,
        );
        assert!(again.get("error").is_none());
        assert_eq!(bindings_of(&tool_result(&again)).len(), 4);
    }

    #[test]
    fn bind_action_rejects_invalid_action_and_input() {
        let state = fresh();

        // Unknown action.
        let bad_action = call(
            &state,
            "bind_action",
            json!({ "action": "fly", "input": { "key": "F" } }),
            1,
        );
        assert!(bad_action.get("error").is_some(), "unknown action accepted");
        assert!(bad_action["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Unknown action"));

        // Empty key name.
        let empty = call(
            &state,
            "bind_action",
            json!({ "action": "jump", "input": "   " }),
            2,
        );
        assert!(empty.get("error").is_some(), "empty key accepted");

        // Wrong JSON type for input.
        let wrong_type = call(
            &state,
            "bind_action",
            json!({ "action": "jump", "input": 42 }),
            3,
        );
        assert!(wrong_type.get("error").is_some(), "numeric input accepted");

        // Unknown input-code shape.
        let bad_shape = call(
            &state,
            "bind_action",
            json!({ "action": "jump", "input": { "button": "A" } }),
            4,
        );
        assert!(bad_shape.get("error").is_some(), "bad input shape accepted");

        // Gamepad axis direction must be -1 or 1.
        let bad_dir = call(
            &state,
            "bind_action",
            json!({ "action": "jump", "input": { "gamepad_axis": ["LeftStickX", 0] } }),
            5,
        );
        assert!(bad_dir.get("error").is_some(), "axis direction 0 accepted");

        // Unknown device_id.
        let bad_device = call(
            &state,
            "bind_action",
            json!({ "action": "jump", "input": { "key": "K" }, "device_id": "nope-9" }),
            6,
        );
        assert!(bad_device.get("error").is_some(), "unknown device accepted");
        assert!(bad_device["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Unknown device"));

        // Device/input type mismatch: a key bound to the mouse.
        let mismatch = call(
            &state,
            "bind_action",
            json!({ "action": "jump", "input": { "key": "K" }, "device_id": "mouse-0" }),
            7,
        );
        assert!(
            mismatch.get("error").is_some(),
            "device/input mismatch accepted"
        );

        // Present optional values must have their declared JSON types.
        let malformed_device = call(
            &state,
            "bind_action",
            json!({ "action": "jump", "input": { "key": "K" }, "device_id": 17 }),
            10,
        );
        assert!(malformed_device.get("error").is_some());
        assert!(malformed_device["error"]["message"]
            .as_str()
            .unwrap()
            .contains("device_id"));

        let malformed_replace = call(
            &state,
            "bind_action",
            json!({ "action": "jump", "input": { "key": "K" }, "replace": "true" }),
            11,
        );
        assert!(malformed_replace.get("error").is_some());
        assert!(malformed_replace["error"]["message"]
            .as_str()
            .unwrap()
            .contains("replace"));

        // Missing input entirely.
        let missing = call(&state, "bind_action", json!({ "action": "jump" }), 8);
        assert!(missing.get("error").is_some(), "missing input accepted");

        // Nothing was applied by any rejection: jump still has exactly
        // its 3 default bindings.
        let got = tool_result(&call(&state, "get_bindings", json!({}), 12));
        let jump_count = got["profile"]["bindings"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|b| b["action"] == "jump")
            .count();
        assert_eq!(jump_count, 3);
    }

    #[test]
    fn bind_action_replace_semantics() {
        let state = fresh();
        // Remap: replace ALL jump bindings with one key.
        let remapped = call(
            &state,
            "bind_action",
            json!({ "action": "jump", "input": { "key": "J" }, "replace": true }),
            1,
        );
        assert!(
            remapped.get("error").is_none(),
            "replace failed: {remapped}"
        );
        let result = tool_result(&remapped);
        assert_eq!(result["replaced"], true);
        assert_eq!(
            bindings_of(&result),
            vec![(json!({"key": "J"}), None)],
            "replace must leave exactly the one new binding"
        );

        // A later add (no replace) keeps the remapped binding and adds
        // an alternate.
        let added = call(
            &state,
            "bind_action",
            json!({ "action": "jump", "input": { "gamepad_button": "A" } }),
            2,
        );
        assert!(added.get("error").is_none());
        assert_eq!(bindings_of(&tool_result(&added)).len(), 2);

        // Replace with a device_id keeps the device on the new binding.
        let remapped2 = call(
            &state,
            "bind_action",
            json!({ "action": "pause", "input": { "key": "Escape" }, "device_id": "keyboard-0", "replace": true }),
            3,
        );
        assert!(
            remapped2.get("error").is_none(),
            "device replace failed: {remapped2}"
        );
        assert_eq!(
            bindings_of(&tool_result(&remapped2)),
            vec![(json!({"key": "Escape"}), Some("keyboard-0".to_string()))]
        );

        // Other actions are untouched by the replaces.
        let got = tool_result(&call(&state, "get_bindings", json!({}), 4));
        let interact_count = got["profile"]["bindings"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|b| b["action"] == "interact")
            .count();
        assert_eq!(interact_count, 3, "untouched actions must keep defaults");
    }

    #[test]
    fn get_bindings_rejects_unknown_profile() {
        let state = fresh();
        let unknown = call(
            &state,
            "get_bindings",
            json!({ "profile": "No Such Profile" }),
            1,
        );
        assert!(unknown.get("error").is_some(), "unknown profile accepted");
        assert!(unknown["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Unknown profile"));
    }
}
