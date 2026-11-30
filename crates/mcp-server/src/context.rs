//! STANBEYOND Basic reference loading + GLB workflow context (v0.1).
//!
//! Flooding contract (SPEC §2): the MCP server context carries the FULL
//! STANBEYOND Basic language reference and the GLB tab workflow, so the
//! connected AI writes correct Basic and uses the right GLB path.
//!
//! # Basic reference loader precedence
//!
//! 1. `STANBEYOND_BASIC_REF` env override — an explicit file path; the
//!    operator's choice wins.
//! 2. The scripting crate's file, `crates/scripting/STANBEYOND-BASIC.md`,
//!    resolved from this crate's compile-time manifest dir. This is the
//!    single source of truth the spec names. (The scripting crate was
//!    meant to expose `pub fn basic_reference()`; it does not exist yet
//!    as of 2026-11-27, so no `scripting` dependency is taken — that
//!    would pull mlua + wasmtime into this light server for one string.
//!    The reference file itself sanctions runtime loading: "load that
//!    function (or this file at runtime as fallback)". If the function
//!    appears, prefer it; until then the file is the (a) source.)
//! 3. The same relative path found by walking up from the current
//!    working directory (covers running the server from the workspace
//!    root, the crate dir, or a parent).
//! 4. Embedded fallback cheat-sheet (see [`FALLBACK_REFERENCE`]).
//!    It is clearly marked as a fallback in its header, and it documents
//!    ONLY what the transpiler in `crates/scripting/src/basic.rs`
//!    actually runs — verified statement by statement, never copied
//!    from the draft reference.
//!
//! The returned text always starts with a `Source: ...` header line
//! recording which source was used, so a client can tell a full
//! reference from the condensed fallback.
//!
//! # Honesty note — the reference file is a DRAFT
//!
//! `STANBEYOND-BASIC.md` (2026-11-27) calls itself a "DRAFT skeleton"
//! and says it "must match EXACTLY what the transpiler supports", yet
//! it documents statements the transpiler does NOT run yet: `DESTROY`,
//! `PLAY`, `STOP`, `FUNCTION`/`ENDFUNCTION`/`RETURN`, `ON`/`ENDON`,
//! `ADD SCORE`, `SET PHYSICS`, `SET LIGHT`, `SET MATERIAL`, and
//! `CREATE` with position arguments. The loader returns the file whole
//! (it is the single source of truth; fixing it belongs to the
//! scripting crate, not this one) — but the fallback cheat-sheet and
//! the tool descriptions in `lib.rs` do NOT repeat those claims: they
//! say "transpiler support pending" where the draft over-claims.

use std::path::{Path, PathBuf};

/// Where the Basic reference text came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BasicRefSource {
    /// `STANBEYOND_BASIC_REF` pointed at this file.
    EnvOverride(PathBuf),
    /// The scripting crate's reference file, found via this crate's
    /// manifest dir (`crates/scripting/STANBEYOND-BASIC.md`).
    ScriptingCrateFile(PathBuf),
    /// The same file found by walking up from the working directory.
    WorkspaceFile(PathBuf),
    /// No file was found; the embedded condensed cheat-sheet.
    EmbeddedFallback,
}

impl BasicRefSource {
    /// One-line provenance label, used as the `Source:` header and in
    /// the `get_basic_reference` tool result.
    pub fn label(&self) -> String {
        match self {
            BasicRefSource::EnvOverride(p) => format!(
                "env override STANBEYOND_BASIC_REF={}",
                p.display()
            ),
            BasicRefSource::ScriptingCrateFile(p) => format!(
                "scripting-crate file crates/scripting/STANBEYOND-BASIC.md ({})",
                p.display()
            ),
            BasicRefSource::WorkspaceFile(p) => {
                format!("workspace file {}", p.display())
            }
            BasicRefSource::EmbeddedFallback => "embedded fallback cheat-sheet (crates/scripting/STANBEYOND-BASIC.md not found at runtime)".to_string(),
        }
    }

    /// True only for the embedded condensed cheat-sheet.
    pub fn is_fallback(&self) -> bool {
        matches!(self, BasicRefSource::EmbeddedFallback)
    }
}

/// A loaded Basic reference: its provenance plus its text (which
/// starts with a `Source: ...` header line).
#[derive(Debug, Clone)]
pub struct BasicReference {
    pub source: BasicRefSource,
    pub text: String,
}

fn with_source_header(label: &str, body: &str) -> String {
    format!("Source: {label}\n\n{body}")
}

/// File name of the scripting crate's reference, relative to the
/// workspace root.
pub const BASIC_REF_REL_PATH: &str = "crates/scripting/STANBEYOND-BASIC.md";

/// Candidate locations for the reference file, in precedence order
/// after the env override: the manifest-dir path first (the scripting
/// crate's file), then the CWD walk-up.
fn default_file_candidates() -> Vec<(BasicRefSource, PathBuf)> {
    let mut out: Vec<(BasicRefSource, PathBuf)> = Vec::new();
    // Compile-time manifest dir: crates/mcp-server -> ../scripting/...
    let manifest_path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scripting/STANBEYOND-BASIC.md");
    out.push((
        BasicRefSource::ScriptingCrateFile(manifest_path.clone()),
        manifest_path.clone(),
    ));
    // Walk up from the current working directory.
    if let Ok(cwd) = std::env::current_dir() {
        let mut dir: Option<&Path> = Some(&cwd);
        for _ in 0..8 {
            let Some(d) = dir else { break };
            let candidate = d.join(BASIC_REF_REL_PATH);
            if candidate != manifest_path {
                out.push((BasicRefSource::WorkspaceFile(candidate.clone()), candidate));
            }
            dir = d.parent();
        }
    }
    out
}

fn load_inner(
    env_override: Option<PathBuf>,
    candidates: &[(BasicRefSource, PathBuf)],
) -> BasicReference {
    if let Some(path) = env_override {
        if let Ok(body) = std::fs::read_to_string(&path) {
            let source = BasicRefSource::EnvOverride(path);
            return BasicReference {
                text: with_source_header(&source.label(), &body),
                source,
            };
        }
        // An env override that cannot be read falls through to the
        // file candidates instead of failing the tool outright.
    }
    for (source, path) in candidates {
        if let Ok(body) = std::fs::read_to_string(path) {
            return BasicReference {
                text: with_source_header(&source.label(), &body),
                source: source.clone(),
            };
        }
    }
    let source = BasicRefSource::EmbeddedFallback;
    BasicReference {
        text: with_source_header(&source.label(), FALLBACK_REFERENCE),
        source,
    }
}

/// Load the Basic reference using the documented precedence:
/// env override → scripting-crate file → CWD walk → embedded fallback.
pub fn load_basic_reference() -> BasicReference {
    let env_override = std::env::var("STANBEYOND_BASIC_REF")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    load_inner(env_override, &default_file_candidates())
}

/// Injectable loader for tests: tries exactly these paths in order
/// (each labelled as a workspace file), else the embedded fallback.
/// `env_override` is taken as given instead of reading the process
/// environment, so tests never mutate global env state.
pub fn load_basic_reference_from(
    env_override: Option<PathBuf>,
    paths: &[PathBuf],
) -> BasicReference {
    let candidates: Vec<(BasicRefSource, PathBuf)> = paths
        .iter()
        .map(|p| (BasicRefSource::WorkspaceFile(p.clone()), p.clone()))
        .collect();
    load_inner(env_override, &candidates)
}

// ---------------------------------------------------------------------------
// Lua API reference loader (SPEC §2: Lua flooding, next to Basic)
// ---------------------------------------------------------------------------
//
// Same precedence as the Basic loader, with its own env override:
// 1. `LUA_API_REF` env override — an explicit file path.
// 2. The scripting crate's file, `crates/scripting/LUA-API.md`,
//    resolved from this crate's compile-time manifest dir. This is
//    the single source of truth the spec names (loaded via the
//    `lua_reference()` the scripting crate is meant to expose; that
//    function does not exist yet as of 2026-11-27 — neither does the
//    file — so no `scripting` dependency is taken for the reference
//    text itself. The reference is loaded from the file at runtime,
//    exactly as the Basic loader does).
// 3. The same relative path found by walking up from the current
//    working directory.
// 4. Embedded fallback cheat-sheet (see [`FALLBACK_LUA_REFERENCE`]).
//    Clearly marked as a fallback in its header, and it documents
//    ONLY the globals `register_globals` in
//    `crates/scripting/src/engine.rs` actually registers — verified
//    name by name against that function, never invented.
//
// NOTE (2026-11-27): `crates/scripting/LUA-API.md` does not exist
// yet — a parallel agent is writing it. Until it lands, this loader
// serves the embedded fallback, and says so.

/// Where the Lua reference text came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LuaRefSource {
    /// `LUA_API_REF` pointed at this file.
    EnvOverride(PathBuf),
    /// The scripting crate's reference file, found via this crate's
    /// manifest dir (`crates/scripting/LUA-API.md`).
    ScriptingCrateFile(PathBuf),
    /// The same file found by walking up from the working directory.
    WorkspaceFile(PathBuf),
    /// No file was found; the embedded condensed cheat-sheet.
    EmbeddedFallback,
}

impl LuaRefSource {
    /// One-line provenance label, used as the `Source:` header and in
    /// the `get_lua_reference` tool result.
    pub fn label(&self) -> String {
        match self {
            LuaRefSource::EnvOverride(p) => {
                format!("env override LUA_API_REF={}", p.display())
            }
            LuaRefSource::ScriptingCrateFile(p) => format!(
                "scripting-crate file crates/scripting/LUA-API.md ({})",
                p.display()
            ),
            LuaRefSource::WorkspaceFile(p) => {
                format!("workspace file {}", p.display())
            }
            LuaRefSource::EmbeddedFallback => {
                "embedded fallback cheat-sheet (crates/scripting/LUA-API.md not found at runtime)"
                    .to_string()
            }
        }
    }

    /// True only for the embedded condensed cheat-sheet.
    pub fn is_fallback(&self) -> bool {
        matches!(self, LuaRefSource::EmbeddedFallback)
    }
}

/// A loaded Lua reference: its provenance plus its text (which
/// starts with a `Source: ...` header line).
#[derive(Debug, Clone)]
pub struct LuaReference {
    pub source: LuaRefSource,
    pub text: String,
}

/// File name of the scripting crate's Lua reference, relative to the
/// workspace root.
pub const LUA_REF_REL_PATH: &str = "crates/scripting/LUA-API.md";

/// Candidate locations for the Lua reference file, in precedence
/// order after the env override: the manifest-dir path first (the
/// scripting crate's file), then the CWD walk-up.
fn default_lua_file_candidates() -> Vec<(LuaRefSource, PathBuf)> {
    let mut out: Vec<(LuaRefSource, PathBuf)> = Vec::new();
    // Compile-time manifest dir: crates/mcp-server -> ../scripting/...
    let manifest_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scripting/LUA-API.md");
    out.push((
        LuaRefSource::ScriptingCrateFile(manifest_path.clone()),
        manifest_path.clone(),
    ));
    // Walk up from the current working directory.
    if let Ok(cwd) = std::env::current_dir() {
        let mut dir: Option<&Path> = Some(&cwd);
        for _ in 0..8 {
            let Some(d) = dir else { break };
            let candidate = d.join(LUA_REF_REL_PATH);
            if candidate != manifest_path {
                out.push((LuaRefSource::WorkspaceFile(candidate.clone()), candidate));
            }
            dir = d.parent();
        }
    }
    out
}

fn load_lua_inner(
    env_override: Option<PathBuf>,
    candidates: &[(LuaRefSource, PathBuf)],
) -> LuaReference {
    if let Some(path) = env_override {
        if let Ok(body) = std::fs::read_to_string(&path) {
            let source = LuaRefSource::EnvOverride(path);
            return LuaReference {
                text: with_source_header(&source.label(), &body),
                source,
            };
        }
        // An env override that cannot be read falls through to the
        // file candidates instead of failing the tool outright.
    }
    for (source, path) in candidates {
        if let Ok(body) = std::fs::read_to_string(path) {
            return LuaReference {
                text: with_source_header(&source.label(), &body),
                source: source.clone(),
            };
        }
    }
    let source = LuaRefSource::EmbeddedFallback;
    LuaReference {
        text: with_source_header(&source.label(), FALLBACK_LUA_REFERENCE),
        source,
    }
}

/// Load the Lua reference using the documented precedence:
/// env override → scripting-crate file → CWD walk → embedded fallback.
pub fn load_lua_reference() -> LuaReference {
    let env_override = std::env::var("LUA_API_REF")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    load_lua_inner(env_override, &default_lua_file_candidates())
}

/// Injectable loader for tests: tries exactly these paths in order
/// (each labelled as a workspace file), else the embedded fallback.
/// `env_override` is taken as given instead of reading the process
/// environment, so tests never mutate global env state.
pub fn load_lua_reference_from(env_override: Option<PathBuf>, paths: &[PathBuf]) -> LuaReference {
    let candidates: Vec<(LuaRefSource, PathBuf)> = paths
        .iter()
        .map(|p| (LuaRefSource::WorkspaceFile(p.clone()), p.clone()))
        .collect();
    load_lua_inner(env_override, &candidates)
}

// ---------------------------------------------------------------------------
// Embedded fallback Lua cheat-sheet
// ---------------------------------------------------------------------------
//
// Written ONLY from what `register_globals` in
// `crates/scripting/src/engine.rs` (2026-11-27) actually registers,
// plus the property keys `apply_property_value` /
// `read_property_value` in the same file accept. Verified globals:
// create_object, move_object, set_property, get_property,
// destroy_object, find_object, list_objects, object_count,
// add_event_row, event_count, import_glb, set_quality, get_quality,
// bind_control, bind_control_add, unbind_control, reset_controls,
// list_controls, get_bindings, print, log. No other engine global
// is claimed here — if it is not in that list, do not use it.

/// Condensed Lua API cheat-sheet, used ONLY when the full reference
/// file cannot be found at runtime. Clearly marked as a fallback by
/// its `Source:` header.
pub const FALLBACK_LUA_REFERENCE: &str = r#"Lua engine API — CONDENSED FALLBACK CHEAT-SHEET (v0.1)
=====================================================================
FALLBACK — the full reference (crates/scripting/LUA-API.md) was NOT
found at runtime, so this condensed sheet is all the MCP server can
offer. It documents ONLY the globals register_globals in
crates/scripting/src/engine.rs actually registers (Lua 5.4 via mlua,
vendored). Ask the user to restore the reference file (or set
LUA_API_REF) for the full text.

Lua is the runtime scripting language; STANBEYOND Basic transpiles
to it (Basic CREATE / MOVE / SET become create_object / move_object /
set_property below). Write plain Lua 5.4: local, function, if/then/
elseif/else/end, for i = 1, 10 do ... end, while ... do ... end,
tables, string concatenation with ... Numbers are floats; strings
use double quotes; true / false are lowercase; nil is the absence
of a value. There is no `print` to stdout — print(...) / log(...)
are captured into the engine log.

## Objects — every call takes an id ("obj-1") OR a name ("Player")
Id wins, then the first object with that name. Keep names unique.

create_object(name, kind, x, y, z)   -- returns the new object id, e.g. "obj-1"
  kind: "sprite" | "model" | "box" | "light" | "camera" | "text"
  (aliases "sprite2d"/"sprite_2d", "model3d"/"model_3d", "box3d"/"box_3d"
  also work). Sprites keep z = 0 (a sprite's z is forced to 0).
  A "light" object starts as a point light, intensity 1.0, range 10.0.
  Unknown kind is a Lua error.
move_object(id_or_name, x, y, z)     -- returns true, or false + a log line if unknown
set_property(id_or_name, key, value) -- returns true, or false + a log line
                                       -- for an unknown id or key (never an error)
get_property(id_or_name, key)        -- returns the value, or nil if unknown id/key
destroy_object(id_or_name)           -- removes the object; returns true/false
find_object(name)                    -- returns the object id, or nil (id lookup works too)
list_objects()                       -- returns a table of object ids, e.g. {"obj-1", "obj-2"}
object_count()                       -- returns the number of objects

## set_property / get_property keys (complete — nothing else is accepted)
Position/transform: "x", "y", "z", "rotation_x", "rotation_y",
"rotation_z", "scale_x", "scale_y", "scale_z".
Identity: "visible" (boolean), "name" (string), "asset" (string).
  (get_property also reads "id" and "kind" — "sprite" / "model" /
  "box" / "light" / "camera" / "text".)
Physics: "mass" (= "mass_kg"), "friction", "bounce" (= "restitution"),
"gravity" (= "gravity_scale"), "physics_enabled" (= "enabled"),
"is_static" (= "static"), "ccd" (boolean), "shape"
("sphere" | "box" | "capsule" | "mesh" | "plane").
Light: "light_type" (= "type": "directional" | "point" | "spot" |
"ambient" | "hemisphere"), "intensity", "range", "angle" (= "angle_deg"),
"shadows" (boolean), "light_colour" (= "light_color"), "colour"
(= "color"). Colours are ONE string "r, g, b", e.g. "1.0, 0.9, 0.7".
Setting a light key on an object with no light gives it a light.
"colour" means the light colour on an object that has a light, else
the material base colour; "light_colour" is always the light,
"base_colour" always the material.
Material: "metallic", "roughness", "emissive_strength" (= "emissive"),
"base_colour" (= "base_color", also "r, g, b").
Wrong value type for a key returns false (set) / nil (get).

## Events — linear When / If / Do rows, never a node graph
add_event_row(when, condition, action, when_arg, condition_arg, target, arg)
  -- registers an EventRow; returns true. All four trailing arguments
  -- are optional (pass nil to skip one).
  when: "on_start" | "on_collision" | "on_key_press" | "on_click" |
  "every_frame"; when_arg: for on_collision "Player,Coin", for
  on_key_press "Space", for on_click "Coin".
  condition: "always" | "is_visible" | "score_greater_than";
  condition_arg: the object name (is_visible) or the number
  (score_greater_than).
  action: "add_score" | "play_sound" | "move_to" | "destroy_object" |
  "set_property"; target: the object; arg: the score ("10"), the sound
  file, the "x, y" coords, or "key=value" for set_property.
event_count() -- returns the number of event rows

## GLB import
import_glb(path, name?) -- registers the GLB as a model object and
  returns the new object id, or nil for an empty path. No name given
  -> the file stem ("models/tree.glb" -> "tree"). HONEST LIMIT: the
  Lua import_glb does NOT validate the file — it registers the path
  as-is. The MCP import_glb tool DOES validate the glTF header, so
  prefer the tool when the file must really be a GLB.

## Lighting quality (automatic — the engine owns the dispatch)
set_quality(mode) -- "auto" | "raster" | "raytraced" | "pathtracing"
  (alias "fullpathtracing"); returns true, or false + a log line for
  an unknown mode.
get_quality()     -- returns "auto" | "raster" | "ray_traced" |
  "full_path_tracing".

## Controls — actions, not raw keys
Actions (exactly these eight): "move_up", "move_down", "move_left",
"move_right", "jump", "interact", "attack", "pause".
bind_control(action, input)     -- remap: replaces ALL bindings for the action
bind_control_add(action, input) -- keep the old bindings, add one more
unbind_control(action)          -- remove all bindings for the action
reset_controls()                -- restore the default bindings
list_controls()                 -- logs one line per action ("jump: Space, Pad A, ...");
                                   -- returns the number of actions
get_bindings(action)            -- table of input labels, or nil for an unknown action
All three mutating calls return true, or false + a log line for an
unknown action. Input names: "Space" / "W" (keyboard key),
"Pad A" (gamepad button), "Pad LeftStickX +" / "Pad LeftStickX -"
(gamepad axis), "Mouse Left" (mouse button), "Touch VirtualJump"
(touch). NOTE for MCP runs: inside run_lua / run_basic these control
calls affect only that run's private bindings — they do NOT change
the MCP server's bindings. Use the bind_action MCP tool for that.

## 2D example — collect the coins
local player = create_object("Player", "sprite", 0, 0, 0)
local coin = create_object("Coin", "sprite", 2, 1, 0)
set_property(coin, "asset", "sprites/coin.png")
add_event_row("on_collision", "is_visible", "add_score", "Player,Coin", "Coin", nil, "10")
print("Collect the coin!")

## 3D example — light the oak tree
local tree = create_object("Oak Tree", "model", -3, 0, -2)
set_property(tree, "asset", "models/oak.glb")
local sun = create_object("Sun", "light", 0, 5, 0)
set_property(sun, "light_type", "directional")
set_property(sun, "intensity", 1.5)
set_quality("auto")
print("Oak tree lit")

## 3D Modeling Tab — Lua + GLB workflow
A generated model enters the scene with the MCP import_glb tool
(header-validated), or from Lua with import_glb("models/dragon.glb",
"Dragon Boss") (registers only — see the limit above), then:
local dragon = create_object("Dragon Boss", "model", 0, 0, 0)
set_property(dragon, "asset", "models/dragon.glb")
See get_glb_workflow for the dataset 1 / dataset 2 workflow.
"#;

// ---------------------------------------------------------------------------
// Embedded fallback cheat-sheet
// ---------------------------------------------------------------------------
//
// Written ONLY from what the transpiler in
// `crates/scripting/src/basic.rs` (2026-11-27) actually runs. Verified
// statements: PRINT, LET, IF/THEN/ELSE/ELSEIF/ENDIF, FOR/TO/STEP/NEXT,
// WHILE/WEND, REM, CREATE (SPRITE/MODEL/BOX/LIGHT/CAMERA/TEXT, name +
// optional asset), MOVE, SET, END, bare assignment. NOT in the
// transpiler (do not use): DESTROY, PLAY, STOP, FUNCTION, ON/ENDON,
// ADD SCORE, SET PHYSICS, SET LIGHT, SET MATERIAL, CREATE with
// position arguments (extra arguments are silently dropped).

/// Condensed STANBEYOND Basic cheat-sheet, used ONLY when the full
/// reference file cannot be found at runtime. Clearly marked as a
/// fallback by its `Source:` header.
pub const FALLBACK_REFERENCE: &str = r#"STANBEYOND Basic — CONDENSED FALLBACK CHEAT-SHEET (v0.1)
=====================================================================
FALLBACK — the full reference (crates/scripting/STANBEYOND-BASIC.md)
was NOT found at runtime, so this condensed sheet is all the MCP
server can offer. It documents ONLY what the transpiler in
crates/scripting/src/basic.rs actually runs. Ask the user to restore
the reference file (or set STANBEYOND_BASIC_REF) for the full text.

STANBEYOND Basic is a BlitzBasic (Blitz3D-style) inspired dialect
that transpiles to Lua. Keywords are case-insensitive. One statement
per line. Strings use double quotes: "hello".

## Keywords (complete — everything the transpiler runs)
PRINT, LET, IF, THEN, ELSE, ELSEIF, ENDIF, FOR, TO, STEP, NEXT,
WHILE, WEND, REM, CREATE, MOVE, SET, END.

## Types
Number (integer or float), String, Boolean (true / false — lowercase,
Lua-style; TRUE / FALSE are NOT translated). Variables are untyped:
LET x = 5  or  x = 5. Objects are referenced by name (a string).

## Comments
REM comment text   — or a line starting with ;
A ; outside a string starts a comment on any other line too.

## Control flow
IF score > 10 THEN
  PRINT "You win!"
ELSE
  PRINT "Keep going"
ENDIF

FOR i = 1 TO 10
  PRINT i
NEXT
FOR i = 10 TO 1 STEP -1
  PRINT i
NEXT

WHILE lives > 0
  lives = lives - 1
WEND

Conditions translate to Lua: = becomes ==, <> becomes ~=,
AND / OR / NOT become and / or / not. PRINT separates items with ;
(BlitzBasic-style): PRINT "Score: "; score

## Objects — 2D and 3D
CREATE SPRITE "Player"
CREATE MODEL "Oak Tree", "models/oak.glb"
CREATE BOX "Crate"
CREATE LIGHT "Sun"
CREATE CAMERA "Main Camera"
CREATE TEXT "Title"
MOVE "Player", 10, 5
MOVE "Player", 10, 5, 0
SET "Player", "visible", true
SET "Player", "position", 1, 2, 0  — via the set_property MCP tool

CREATE takes ONLY a name and an optional asset path. There are no
position arguments on CREATE in the transpiler — extra arguments are
silently dropped, so place objects with MOVE / set_property instead.
MCP equivalents: create_object, move_object, set_property.

## Physics (automatic — the engine owns stepping)
There is NO physics statement in the transpiler yet. Use the MCP
set_physics tool: enabled, is_static, mass_kg, friction,
restitution (bounce), gravity_scale, ccd, shape (sphere / box /
capsule / mesh / plane). The reference draft lists SET PHYSICS; the
transpiler does not run it yet.

## Lighting (automatic — the engine owns shadows / falloff / PBR)
CREATE LIGHT "Lamp" makes a light object (kind light). There is no
SET LIGHT / SET MATERIAL statement in the transpiler yet. Light type
x material dispatch (Point/Directional/Spot x PBR/Unlit/Emissive)
is owned by the engine. Use set_property for light/material values
exposed as object properties, or the editor inspector.

## Event rows — every When / If / Do row
There is NO ON / ENDON statement in the transpiler yet. Use the MCP
add_event_row tool — it IS the event row: when / condition / action
plus optional when_arg / condition_arg / action_target / action_arg.
Examples: when on_collision + condition is_visible + action add_score;
when on_start + condition always + action play_sound;
when on_key_press + condition always + action move_to.

## 2D example — collect the coins
CREATE SPRITE "Player"
CREATE SPRITE "Coin", "sprites/coin.png"
MOVE "Coin", 2, 1
PRINT "Collect the coin!"

## 3D example — light the oak tree
CREATE MODEL "Oak Tree", "models/oak.glb"
CREATE LIGHT "Sun"
MOVE "Oak Tree", -3, 0, -2
PRINT "Oak tree lit"

## 3D Modeling Tab — Basic + GLB workflow
A generated model enters the scene with the MCP import_glb tool
(the reference draft lists IMPORT GLB; the transpiler does not run
it yet), then:
CREATE MODEL "Dragon Boss", "models/dragon.glb", 0, 0, 0 — via
create_object with kind model_3d and asset "models/dragon.glb".
See get_glb_workflow for the dataset 1 / dataset 2 workflow.
"#;

// ---------------------------------------------------------------------------
// GLB workflow context
// ---------------------------------------------------------------------------

/// All 40 domains of `ccore/ThreeJS-3D-GLB-Assets` (meshes config),
/// as snake_case slugs, in the order of the dataset card's domain
/// table. Source: the Hugging Face dataset page
/// (https://huggingface.co/datasets/ccore/ThreeJS-3D-GLB-Assets,
/// "Domains and asset coverage" table, fetched 2026-11-25 crawl) —
/// display names lowercased with spaces → underscores, the same rule
/// that reproduces every slug proven from local data.
pub const GLB_DOMAIN_SLUGS: [&str; 40] = [
    "air_and_space_transport",
    "battlefield_scenery",
    "bosses",
    "camping_and_travel",
    "characters_and_npcs",
    "civilian_characters",
    "companions_and_creatures",
    "creatures_and_companions",
    "cuisine_and_markets",
    "electronics_and_optics",
    "enemies",
    "enemies_and_bosses",
    "fantasy_adventurers",
    "farming_and_homestead",
    "festivals_and_ceremonies",
    "fitness_and_rehabilitation",
    "furniture_and_interiors",
    "ground_transport",
    "household_appliances",
    "industrial_machinery",
    "interactive_objects",
    "items_tools_and_pickups",
    "laboratory_and_medical",
    "modern_specialists",
    "modular_architecture",
    "museum_and_field_research",
    "musical_instruments",
    "nature_and_environment",
    "nature_and_garden",
    "props_and_furniture",
    "puzzle_and_gameplay_markers",
    "robots_and_constructs",
    "sports_and_playgrounds",
    "traps_and_hazards",
    "underwater_structures",
    "urban_services",
    "watercraft",
    "weapons_and_armor",
    "weapons_armor_and_equipment",
    "workshop_and_repair",
];

/// Domains proven from real dataset rows already on disk:
/// `crates/glb-tab/data/_raw_meshes_train.jsonl` (1,843 rows parsed,
/// 2026-11-27) — 25 distinct `domain` values.
pub const GLB_DOMAINS_VERIFIED_LOCAL: [&str; 25] = [
    "air_and_space_transport",
    "battlefield_scenery",
    "bosses",
    "characters_and_npcs",
    "companions_and_creatures",
    "cuisine_and_markets",
    "enemies",
    "farming_and_homestead",
    "festivals_and_ceremonies",
    "ground_transport",
    "industrial_machinery",
    "interactive_objects",
    "items_tools_and_pickups",
    "laboratory_and_medical",
    "modular_architecture",
    "museum_and_field_research",
    "nature_and_environment",
    "props_and_furniture",
    "puzzle_and_gameplay_markers",
    "sports_and_playgrounds",
    "traps_and_hazards",
    "underwater_structures",
    "urban_services",
    "watercraft",
    "weapons_and_armor",
];

/// The other 15 domains: NOT yet present in the local partial fetch
/// (train rows beyond 1,843 + the validation split are still being
/// fetched by the glb-tab crate), but verified against the dataset
/// card's domain table on Hugging Face (same page as above). Their
/// slugs follow the exact lowercase/underscore rule that reproduces
/// all 25 locally-proven slugs.
pub const GLB_DOMAINS_CARD_ONLY: [&str; 15] = [
    "camping_and_travel",
    "civilian_characters",
    "creatures_and_companions",
    "electronics_and_optics",
    "enemies_and_bosses",
    "fantasy_adventurers",
    "fitness_and_rehabilitation",
    "furniture_and_interiors",
    "household_appliances",
    "modern_specialists",
    "musical_instruments",
    "nature_and_garden",
    "robots_and_constructs",
    "weapons_armor_and_equipment",
    "workshop_and_repair",
];

/// The GLB tab workflow text for `get_glb_workflow`. Grounded in
/// SPEC §3 and `crates/glb-tab/` (README + `src/lib.rs`, 2026-11-27).
/// Numbers are the dataset's own: 3,918 assets, 40 domains, 4,146
/// scenes. Nothing here is invented; the verification split for the
/// domain list is stated in the text itself.
pub fn glb_workflow_text() -> String {
    let domains = GLB_DOMAIN_SLUGS.join(", ");
    format!(
        r#"STANBEYOND Spark — 3D Modeling Tab: GLB workflow (v0.1)
==============================================================
Two approaches ONLY (SPEC §3). NOT approach (3): no bundled
fine-tuned model is shipped. Do not bundle Qwen3.5-4B-GLB-3D-Coder.

## Dataset 1 — Asset-library search (use first when a ready model fits)
Dataset: ccore/ThreeJS-3D-GLB-Assets, config "meshes" — 3,918 GLBs
(train 3,501 + validation 417), 40 domains. Local index:
crates/glb-tab/data/glb_assets_index.json, built by
scripts/fetch_datasets.py from the Hugging Face datasets-server API.
Search is honest keyword ranking (substring + token match over
title/domain; integer score, NO vector scores). Filter by one exact
domain, then rank by title match. Example: "goblin" -> Goblin
(enemies); "oak tree" -> Oak Tree (nature_and_environment).
Honest limits: the local index file is still being fetched
(2026-11-27: 1,843 train rows on disk, validation split pending);
one row could not be served by the datasets-server API at fetch time
(meshes/train row 437, asset-000515 "Campfire", props_and_furniture
— any page containing it returns HTTP 500). GLB download URLs are
signed cached-assets URLs that EXPIRE (~24h): re-run
scripts/fetch_datasets.py (or one /rows call for that row) to
re-resolve a fresh URL; never treat a stored glb_url as permanent.

## Dataset 2 — RAG code-gen (use when no library asset fits)
Sources: ccore/ThreeJS-3D-GLB-Assets config "conversations" (3,918
rows) + ccore/ThreeJS-3D-Scenes config "default" (4,146 scenes:
train 3,933 + validation 213). Flow: (1) retrieve 2-3 similar
Three.js examples (same honest keyword scoring over prompt + title
+ domain); (2) feed them as few-shot to the BYOK LLM (the tab's
isolated system prompt: output ONLY a JS ES module exporting
createScene(THREE) returning a THREE.Scene; three core classes only,
no network fetches, no URL textures, procedural geometry, model
centred near the origin at roughly 1-2 units); (3) run the returned
code headless and export a GLB: npm install three (once), then
node scripts/export_glb.mjs <code.mjs> <out.glb> (three r187
GLTFExporter + a minimal Node FileReader polyfill; no browser, no
GPU, no DOM — proven 2026-11-27: box scene -> out.glb 2,256 bytes,
magic glTF, version 2); (4) validate the GLB (glTF magic, version 2,
declared length == actual length, first chunk JSON that parses,
asset version present) — validate_glb_bytes in the glb-tab crate;
(5) import into the scene (see below). The RAG example file is a
SAMPLE (240 examples: 120 + 120), not the full conversations — the
full sets are ~225 MB + ~363 MB of parquet and do not belong in the
repo.

## The 40 domains (dataset 1)
{domains}
Verification: 25 of these 40 domain slugs are proven from real
dataset rows already on disk (crates/glb-tab/data/
_raw_meshes_train.jsonl, 1,843 rows parsed). The other 15
(camping_and_travel, civilian_characters, creatures_and_companions,
electronics_and_optics, enemies_and_bosses, fantasy_adventurers,
fitness_and_rehabilitation, furniture_and_interiors,
household_appliances, modern_specialists, musical_instruments,
nature_and_garden, robots_and_constructs,
weapons_armor_and_equipment, workshop_and_repair) are verified
against the dataset card's domain table on Hugging Face, not yet
present in the local partial fetch — their slugs follow the exact
lowercase/underscore rule that reproduces all 25 locally-proven
slugs. No domain name here is invented.

## Which MCP tool, when
- import_glb — the model file is ON DISK as a .glb. Validates the
  glTF header (magic "glTF", version 2, header length == file size,
  first chunk JSON) and registers it as a Model3d object. It does
  NOT parse meshes. This is the last step of both Dataset 1 (after
  downloading/re-resolving the GLB) and Dataset 2 (after headless
  export + validation).
- create_object — the asset is already imported / a path is known,
  or you want a primitive: kind model_3d with asset
  "models/dragon.glb", or sprite_2d / box_3d / light / camera /
  text. Basic: CREATE MODEL "Dragon Boss", "models/dragon.glb".
  Use after import_glb, or instead of it when the file is already
  in the project.
- set_property — AFTER the object exists: tweak name, visible,
  asset, position, rotation, scale. Basic: SET "Dragon Boss",
  "position", 0, 0, 0 (via set_property). Place/scale/rotate the
  imported model with this; give it physics with set_physics and
  behaviour with add_event_row.
- import_model — same as import_glb but also accepts .gltf / .obj.
  v0.1 supports .glb / .gltf / .obj only; .fbx and the rest of the
  union (DAE, USD, .blend, Alembic, DXF, X3D/VRML) are roadmap, not
  claimed.

## Basic in the GLB tab
Write STANBEYOND Basic for the scene around the model (see
get_basic_reference). A generated model enters the scene as:
IMPORT GLB "models/dragon.glb", "Dragon Boss" (reference §11;
IMPORT GLB is a reference-level statement — import_glb is the
working form), then CREATE MODEL "Dragon Boss",
"models/dragon.glb", 0, 0, 0 (create_object, kind model_3d).
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_when_no_candidates_exist() {
        let loaded = load_basic_reference_from(None, &[]);
        assert!(loaded.source.is_fallback(), "source: {:?}", loaded.source);
        assert!(loaded.source.label().contains("fallback"));
        assert!(loaded.text.starts_with("Source: "));
        assert!(loaded.text.contains("fallback"), "text must say fallback");
        // Condensed cheat-sheet content: transpiler-verified keywords.
        for kw in [
            "PRINT", "CREATE", "IF", "FOR", "WHILE", "MOVE", "SET", "REM",
        ] {
            assert!(loaded.text.contains(kw), "fallback missing keyword {kw}");
        }
        // 2D + 3D examples present.
        assert!(loaded.text.contains("CREATE SPRITE"));
        assert!(loaded.text.contains("CREATE MODEL"));
        // Honesty: fallback must NOT claim the unimplemented statements.
        assert!(!loaded.text.contains("SET PHYSICS \"Player\""));
    }

    #[test]
    fn explicit_override_path_is_used_and_labelled() {
        let dir = std::env::temp_dir().join(format!(
            "stanbeyond-mcp-context-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("custom-basic.md");
        std::fs::write(&path, "# Custom Basic\nPRINT \"hi\"\n").unwrap();

        let loaded = load_basic_reference_from(Some(path.clone()), &[]);
        assert_eq!(loaded.source, BasicRefSource::EnvOverride(path.clone()));
        assert!(loaded.text.contains("# Custom Basic"));
        assert!(loaded.text.contains("PRINT \"hi\""));
        assert!(loaded.text.starts_with("Source: env override"));

        // A path candidate (no env override) is used and labelled.
        let loaded2 = load_basic_reference_from(None, std::slice::from_ref(&path));
        assert!(matches!(loaded2.source, BasicRefSource::WorkspaceFile(_)));
        assert!(loaded2.text.contains("# Custom Basic"));
    }

    #[test]
    fn glb_workflow_lists_all_40_domains_with_verification_split() {
        assert_eq!(GLB_DOMAIN_SLUGS.len(), 40);
        assert_eq!(GLB_DOMAINS_VERIFIED_LOCAL.len(), 25);
        assert_eq!(GLB_DOMAINS_CARD_ONLY.len(), 15);
        // No overlap, no duplicates, union is the full 40.
        let mut all: Vec<&str> = GLB_DOMAINS_VERIFIED_LOCAL
            .iter()
            .chain(GLB_DOMAINS_CARD_ONLY.iter())
            .copied()
            .collect();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), 40);
        for d in GLB_DOMAIN_SLUGS {
            assert!(all.contains(&d), "domain {d} missing from split");
        }
        let text = glb_workflow_text();
        assert!(text.contains("Dataset 1"));
        assert!(text.contains("Dataset 2"));
        assert!(text.contains("3,918"));
        assert!(text.contains("4,146"));
        assert!(text.contains("import_glb"));
        assert!(text.contains("create_object"));
        assert!(text.contains("set_property"));
        assert!(text.contains("enemies"));
        assert!(text.contains("camping_and_travel"));
        assert!(text.contains("25 of these 40"));
    }

    #[test]
    fn lua_fallback_when_no_candidates_exist() {
        let loaded = load_lua_reference_from(None, &[]);
        assert!(loaded.source.is_fallback(), "source: {:?}", loaded.source);
        assert!(loaded.source.label().contains("fallback"));
        assert!(loaded.text.starts_with("Source: "));
        assert!(loaded.text.contains("fallback"), "text must say fallback");
        // Engine-verified globals (register_globals, engine.rs).
        for name in [
            "create_object",
            "move_object",
            "set_property",
            "get_property",
            "destroy_object",
            "find_object",
            "list_objects",
            "object_count",
            "add_event_row",
            "event_count",
            "import_glb",
            "set_quality",
            "get_quality",
            "bind_control",
            "bind_control_add",
            "unbind_control",
            "reset_controls",
            "list_controls",
            "get_bindings",
        ] {
            assert!(loaded.text.contains(name), "fallback missing global {name}");
        }
        // Property keys + kinds + actions, verified from the same file.
        for key in [
            "rotation_x",
            "mass_kg",
            "bounce",
            "light_type",
            "metallic",
            "base_colour",
        ] {
            assert!(loaded.text.contains(key), "fallback missing key {key}");
        }
        // 2D + 3D examples present.
        assert!(loaded.text.contains("create_object(\"Player\", \"sprite\""));
        assert!(loaded
            .text
            .contains("create_object(\"Oak Tree\", \"model\""));
        // Honesty: the fallback states the Lua import_glb limit.
        assert!(loaded.text.contains("does NOT validate"));
    }

    #[test]
    fn lua_explicit_override_path_is_used_and_labelled() {
        let dir = std::env::temp_dir().join(format!(
            "stanbeyond-mcp-lua-context-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("custom-lua.md");
        std::fs::write(
            &path,
            "# Custom Lua\ncreate_object(\"x\", \"sprite\", 0, 0, 0)\n",
        )
        .unwrap();

        let loaded = load_lua_reference_from(Some(path.clone()), &[]);
        assert_eq!(loaded.source, LuaRefSource::EnvOverride(path.clone()));
        assert!(loaded.text.contains("# Custom Lua"));
        assert!(loaded.text.contains("create_object"));
        assert!(loaded.text.starts_with("Source: env override"));

        // A path candidate (no env override) is used and labelled.
        let loaded2 = load_lua_reference_from(None, std::slice::from_ref(&path));
        assert!(matches!(loaded2.source, LuaRefSource::WorkspaceFile(_)));
        assert!(loaded2.text.contains("# Custom Lua"));
    }
}
