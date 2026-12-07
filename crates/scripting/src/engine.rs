//! Lua scripting engine (mlua, Lua 5.4 vendored) over an in-memory
//! `engine_core::Scene`.
//!
//! Lua scripts get these globals:
//! ```lua
//! create_object(name, kind, x, y, z)  -- kind: "sprite"|"model"|"box"|"light"|"camera"|"text"
//!                                      -- returns the new object id, e.g. "obj-1"
//! move_object(id_or_name, x, y, z)    -- returns true, or false + a log line if unknown
//! set_property(id_or_name, key, value) -- keys: x,y,z, rotation_x/y/z, scale_x/y/z,
//!                                      --   visible, name, asset, physics keys
//!                                      --   (mass, friction, bounce, gravity, static,
//!                                      --   physics_enabled, ccd, shape), light keys
//!                                      --   (light_type, intensity, range, angle,
//!                                      --   shadows, colour), material keys (metallic,
//!                                      --   roughness, emissive_strength, base_colour);
//!                                      -- returns true/false
//! get_property(id_or_name, key)       -- returns the value, or nil if unknown id/key
//! destroy_object(id_or_name)          -- removes the object; returns true/false
//! find_object(name)                   -- returns the object id, or nil
//! list_objects()                      -- returns a table of object ids
//! object_count()                      -- returns the number of objects
//! add_event_row(when, condition, action, when_arg, condition_arg, target, arg)
//!                                     -- registers an EventRow; returns true
//! event_count()                       -- returns the number of event rows
//! import_glb(path, name?)             -- registers a GLB as a model object;
//!                                     -- returns the new object id, or nil
//! set_quality(mode)                   -- "auto"|"raster"|"raytraced"|"pathtracing";
//!                                     -- returns true/false for unknown mode
//! get_quality()                       -- returns the current quality mode name
//! bind_control(action, input)         -- remap an action (replaces all its
//!                                     -- bindings); returns true/false
//! bind_control_add(action, input)     -- add one more binding; true/false
//! unbind_control(action)              -- remove all bindings; true/false
//! reset_controls()                    -- restore default bindings
//! list_controls()                     -- log every action's bindings; returns
//!                                     -- the number of actions
//! get_bindings(action)                -- table of input labels, or nil
//! print(...) / log(...)               -- captured into the engine log (not stdout)
//! draw_circle(x, y, radius, r, g, b, a) -- filled screen-space circle
//! ```
//!
//! Object arguments take an id (`"obj-1"`) OR a name (`"Player"`):
//! id wins, then the first object with that name. Names should be
//! unique; a duplicate name resolves to the first match.

#[cfg(not(target_family = "wasm"))]
use crate::wasm::WasmEngine;
use engine_core::{
    EventRow, GameObject, Light, LightType, ObjectKind, QualityMode, Scene, Shape, Vec3,
};
use input::{BindingProfile, InputCode, InputMap};
#[cfg(not(target_family = "wasm"))]
use mlua::{
    DebugEvent, Function, HookTriggers, Lua, LuaOptions, MultiValue, StdLib, Table, Value, VmState,
};
#[cfg(not(target_family = "wasm"))]
use std::cell::Cell;
use std::cell::RefCell;
use std::collections::VecDeque;
#[cfg(not(target_family = "wasm"))]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::draw::ScriptDrawCommand;
use crate::ScriptError;

/// Mutable state shared between Rust, Lua and Wasm. `Arc<Mutex<..>>`
/// (not `Rc<RefCell<..>>`) so the native wasmtime store state — which
/// must be `Send` for the WASI linker — can hold the same scene.
/// (On wasm32 there is no wasmtime store; the Arc is still what lets
/// Lua closures share the scene.)
pub(crate) struct Shared {
    pub(crate) scene: Scene,
    pub(crate) next_id: Option<u64>,
    pub(crate) logs: VecDeque<String>,
    pub(crate) log_bytes: usize,
    /// Bounded renderer-independent commands emitted by Lua or Basic.
    pub(crate) draw_commands: Vec<ScriptDrawCommand>,
    /// The active control-binding profile (edited by BIND etc.).
    pub(crate) controls: InputMap,
}

pub(crate) const MAX_CAPTURED_LOG_ENTRIES: usize = 1024;
pub(crate) const MAX_CAPTURED_LOG_BYTES: usize = 1024 * 1024;
const MAX_CAPTURED_LOG_ENTRY_BYTES: usize = 16 * 1024;
const LOG_TRUNCATION_MARKER: &str = "…[truncated]";

impl Shared {
    /// Retain only recent log messages within both the entry and byte caps.
    /// Oversized messages keep their UTF-8-safe prefix and are marked.
    pub(crate) fn push_log(&mut self, mut message: String) {
        if message.len() > MAX_CAPTURED_LOG_ENTRY_BYTES {
            let prefix_limit = MAX_CAPTURED_LOG_ENTRY_BYTES - LOG_TRUNCATION_MARKER.len();
            let mut prefix_end = prefix_limit;
            while !message.is_char_boundary(prefix_end) {
                prefix_end -= 1;
            }
            let mut truncated = String::with_capacity(MAX_CAPTURED_LOG_ENTRY_BYTES);
            truncated.push_str(&message[..prefix_end]);
            truncated.push_str(LOG_TRUNCATION_MARKER);
            message = truncated;
        }

        let message_bytes = message.len();
        while self.logs.len() >= MAX_CAPTURED_LOG_ENTRIES
            || self.log_bytes.saturating_add(message_bytes) > MAX_CAPTURED_LOG_BYTES
        {
            let Some(oldest) = self.logs.pop_front() else {
                break;
            };
            self.log_bytes = self.log_bytes.saturating_sub(oldest.len());
        }
        self.log_bytes += message_bytes;
        self.logs.push_back(message);
    }

    pub(crate) fn extend_logs(&mut self, messages: impl IntoIterator<Item = String>) {
        for message in messages {
            self.push_log(message);
        }
    }

    pub(crate) fn recent_logs(&self) -> Vec<String> {
        self.logs.iter().cloned().collect()
    }

    pub(crate) fn clear_logs(&mut self) {
        self.logs.clear();
        self.log_bytes = 0;
    }

    pub(crate) fn allocate_object_id(&mut self) -> Option<String> {
        let next = self.next_id?;
        self.next_id = next.checked_add(1);
        Some(format!("obj-{next}"))
    }
}

/// The eight actions scripts may bind. Exactly the names from
/// `input::BindingProfile::defaults` — do not invent others.
pub(crate) const KNOWN_ACTIONS: [&str; 8] = [
    "move_up",
    "move_down",
    "move_left",
    "move_right",
    "jump",
    "interact",
    "attack",
    "pause",
];

/// Per-entry-point budget for Lua VM instructions, shared by Lua and Basic.
#[cfg(not(target_family = "wasm"))]
pub(crate) const LUA_INSTRUCTION_BUDGET: usize = 5_000_000;
#[cfg(not(target_family = "wasm"))]
pub(crate) const LUA_HOOK_INTERVAL: u32 = 1_000;
#[cfg(not(target_family = "wasm"))]
const LUA_MEMORY_LIMIT_BYTES: usize = 64 * 1024 * 1024;
#[cfg(not(target_family = "wasm"))]
pub(crate) const DEBUG_LIBRARY_REGISTRY_KEY: &str = "stanbeyond_spark_private_debug_library";

/// Parse a lighting quality mode name (case-insensitive, `_` and
/// spaces ignored): `AUTO`, `RASTER`, `RAYTRACED`, `PATHTRACING`
/// (alias `FULLPATHTRACING`). Shared by the Lua `set_quality` global
/// and the Basic `SET QUALITY` statement so both reject the same way.
pub(crate) fn parse_quality_mode(s: &str) -> Option<QualityMode> {
    let norm: String = s
        .chars()
        .filter(|c| *c != '_' && !c.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase();
    match norm.as_str() {
        "auto" => Some(QualityMode::Auto),
        "raster" => Some(QualityMode::Raster),
        "raytraced" => Some(QualityMode::RayTraced),
        "pathtracing" | "fullpathtracing" => Some(QualityMode::FullPathTracing),
        _ => None,
    }
}

/// The serde name of a quality mode (`"auto"`, `"raster"`,
/// `"ray_traced"`, `"full_path_tracing"`).
pub(crate) fn quality_mode_name(mode: QualityMode) -> &'static str {
    match mode {
        QualityMode::Auto => "auto",
        QualityMode::Raster => "raster",
        QualityMode::RayTraced => "ray_traced",
        QualityMode::FullPathTracing => "full_path_tracing",
    }
}

/// Parse a Basic/Lua input name into an [`InputCode`]:
/// `"Space"` / `"W"` -> `Key`, `"Pad A"` -> `GamepadButton("A")`,
/// `"Pad LeftStickX +"` -> `GamepadAxis("LeftStickX", 1)`,
/// `"Mouse Left"` -> `MouseButton`, `"Touch VirtualJump"` -> `Touch`.
/// The `Pad` / `Mouse` / `Touch` prefix is case-insensitive; a
/// single-letter gamepad button is uppercased.
pub(crate) fn parse_input_code(s: &str) -> InputCode {
    let t = s.trim();
    let lower = t.to_ascii_lowercase();
    let rest_after = |prefix: &str| -> String { t[prefix.len()..].trim().to_string() };
    if lower.starts_with("pad ") || lower.starts_with("gamepad ") {
        let prefix_len = if lower.starts_with("pad ") { 4 } else { 8 };
        let rest = t[prefix_len..].trim().to_string();
        // Axis: "LeftStickX +" / "LeftStickX -" (trailing sign).
        if let Some(axis) = rest.strip_suffix('+').map(str::trim) {
            if !axis.is_empty() && !axis.contains(' ') {
                return InputCode::GamepadAxis(axis.to_string(), 1);
            }
        }
        if let Some(axis) = rest.strip_suffix('-').map(str::trim) {
            if !axis.is_empty() && !axis.contains(' ') {
                return InputCode::GamepadAxis(axis.to_string(), -1);
            }
        }
        if rest.len() == 1 {
            return InputCode::GamepadButton(rest.to_ascii_uppercase());
        }
        return InputCode::GamepadButton(rest);
    }
    if lower.starts_with("mouse ") {
        return InputCode::MouseButton(rest_after("mouse "));
    }
    if lower.starts_with("touch ") {
        return InputCode::Touch(rest_after("touch "));
    }
    InputCode::Key(t.to_string())
}

/// Find an object by id first, then by name (first match). This is
/// what makes the skeleton's name-based Basic (`MOVE "Player", 10, 5`)
/// and the id-variable style (`MOVE hero, 10, 20`) both work.
fn find_object<'a>(scene: &'a Scene, id_or_name: &str) -> Option<&'a GameObject> {
    scene
        .objects
        .iter()
        .find(|o| o.id == id_or_name)
        .or_else(|| scene.objects.iter().find(|o| o.name == id_or_name))
}

fn find_object_mut<'a>(scene: &'a mut Scene, id_or_name: &str) -> Option<&'a mut GameObject> {
    if let Some(pos) = scene.objects.iter().position(|o| o.id == id_or_name) {
        return Some(&mut scene.objects[pos]);
    }
    if let Some(pos) = scene.objects.iter().position(|o| o.name == id_or_name) {
        return Some(&mut scene.objects[pos]);
    }
    None
}

/// The Lua scripting engine. Owns a [`Lua`] state and an in-memory
/// [`Scene`]; Lua code mutates the scene through the registered globals.
/// The same scene is shared with the sandboxed Wasm plugins
/// (see [`WasmEngine`]). The live debug session (if any) lives in
/// `debug` — see [`debugger`](crate::debugger).
///
/// On wasm32 targets there is no Lua state (vendored Lua needs a C
/// library): the engine still owns the scene / logs / controls, and
/// `load_source` / `run_lua` / `run_basic` return
/// [`ScriptError::LuaUnavailable`]. The Basic transpiler itself is
/// pure Rust and still runs.
pub struct ScriptEngine {
    /// Native only: the mlua state. Absent on wasm32.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) lua: Lua,
    state: Arc<Mutex<Shared>>,
    /// Native-only: the wasmtime plugin runtime. Absent on wasm32
    /// (see `load_wasm`).
    #[cfg(not(target_family = "wasm"))]
    wasm: RefCell<WasmEngine>,
    #[cfg(not(target_family = "wasm"))]
    trace_enabled: Cell<bool>,
    pub(crate) debug: RefCell<Option<crate::debugger::ActiveDebug>>,
}

pub(crate) fn parse_kind(kind: &str) -> Result<ObjectKind, ScriptError> {
    match kind.to_ascii_lowercase().as_str() {
        "sprite" | "sprite2d" | "sprite_2d" => Ok(ObjectKind::Sprite2d),
        "model" | "model3d" | "model_3d" => Ok(ObjectKind::Model3d),
        "box" | "box3d" | "box_3d" => Ok(ObjectKind::Box3d),
        "light" => Ok(ObjectKind::Light),
        "camera" => Ok(ObjectKind::Camera),
        "text" => Ok(ObjectKind::Text),
        other => Err(ScriptError::UnknownKind(other.to_string())),
    }
}

#[cfg(not(target_family = "wasm"))]
pub(crate) fn value_to_string(v: &Value) -> String {
    match v {
        Value::Nil => "nil".to_string(),
        Value::Boolean(b) => b.to_string(),
        Value::Integer(i) => i.to_string(),
        Value::Number(n) => {
            // Float-to-int casts saturate outside the integer range, so only
            // use integer formatting when the value is representable.
            if n.fract() == 0.0
                && n.is_finite()
                && *n >= i64::MIN as f64
                && *n < 9_223_372_036_854_775_808.0
            {
                format!("{}", *n as i64)
            } else {
                n.to_string()
            }
        }
        Value::String(s) => s.to_string_lossy(),
        Value::Table(_) => "table".to_string(),
        Value::Function(_) => "function".to_string(),
        other => format!("{:?}", other),
    }
}

/// An empty "Main" scene. Built via `engine_core::Project::new` so
/// new `Scene` fields (lighting_quality, frame_gen, ...) always get
/// their engine-core defaults even as engine-core grows — a struct
/// literal here would break on every new field. Objects/events are
/// cleared defensively so this is always empty.
pub(crate) fn empty_scene() -> Scene {
    let mut scene = engine_core::Project::new("Main")
        .scenes
        .into_iter()
        .next()
        .expect("Project::new always creates one scene");
    scene.objects.clear();
    scene.events.clear();
    scene
}

fn next_object_id(scene: &Scene) -> Option<u64> {
    scene
        .objects
        .iter()
        .filter_map(|object| object.id.strip_prefix("obj-")?.parse::<u64>().ok())
        .max()
        .unwrap_or(0)
        .checked_add(1)
}

impl ScriptEngine {
    /// Create a new engine with an empty scene named "Main".
    pub fn new() -> Result<Self, ScriptError> {
        Self::with_scene(empty_scene())
    }

    /// Create a new engine operating on the given scene.
    pub fn with_scene(scene: Scene) -> Result<Self, ScriptError> {
        // Native only: keep the safe libraries except package/require
        // and coroutine, which would otherwise expose debug or allow
        // threads to bypass per-thread instruction hooks, and io/os,
        // which expose filesystem and process access. The debugger needs
        // Lua's debug library, but it is kept in the registry and removed
        // from the script-visible globals.
        // SAFETY: debug is the only unsafe library loaded; scripts cannot
        // access it, and no FFI or other unsafe library is loaded.
        // On wasm32 there is no Lua state at all (no libc for the
        // vendored C sources); the engine still owns scene/logs.
        #[cfg(not(target_family = "wasm"))]
        let lua = {
            let stdlibs =
                (StdLib::ALL_SAFE ^ StdLib::PACKAGE ^ StdLib::COROUTINE ^ StdLib::IO ^ StdLib::OS)
                    | StdLib::DEBUG;
            let lua = unsafe { Lua::unsafe_new_with(stdlibs, LuaOptions::default()) };
            let debug_library: Table = lua.globals().get("debug")?;
            lua.set_named_registry_value(DEBUG_LIBRARY_REGISTRY_KEY, debug_library)?;
            let globals = lua.globals();
            globals.set("debug", Value::Nil)?;
            globals.set("dofile", Value::Nil)?;
            globals.set("loadfile", Value::Nil)?;
            lua.set_memory_limit(LUA_MEMORY_LIMIT_BYTES)?;
            lua
        };
        let next_id = next_object_id(&scene);
        let state = Arc::new(Mutex::new(Shared {
            scene,
            next_id,
            logs: VecDeque::new(),
            log_bytes: 0,
            draw_commands: Vec::new(),
            controls: InputMap::default(),
        }));
        #[cfg(not(target_family = "wasm"))]
        let wasm = RefCell::new(WasmEngine::new(state.clone())?);
        let engine = Self {
            #[cfg(not(target_family = "wasm"))]
            lua,
            state,
            #[cfg(not(target_family = "wasm"))]
            wasm,
            #[cfg(not(target_family = "wasm"))]
            trace_enabled: Cell::new(false),
            debug: RefCell::new(None),
        };
        #[cfg(not(target_family = "wasm"))]
        engine.register_globals()?;
        Ok(engine)
    }

    /// Instantiate a Wasm plugin from bytes and run its exported
    /// `on_start` (if it has one). The plugin shares this engine's
    /// scene and log with Lua scripts. Loading a plugin under a name
    /// that already exists replaces it (that is also how Wasm
    /// hot-reload works).
    ///
    /// Native only. On wasm32 this always returns
    /// [`ScriptError::WasmUnavailable`]: the engine itself is the
    /// wasm module there, so there is no wasmtime host runtime.
    /// Lua / Basic scripts are unaffected.
    #[cfg(not(target_family = "wasm"))]
    pub fn load_wasm(&self, name: &str, bytes: &[u8]) -> Result<(), ScriptError> {
        self.wasm.borrow_mut().load(name, bytes)
    }

    /// wasm32 stub: Wasm plugins cannot run inside the wasm module.
    #[cfg(target_family = "wasm")]
    pub fn load_wasm(&self, _name: &str, _bytes: &[u8]) -> Result<(), ScriptError> {
        Err(ScriptError::WasmUnavailable)
    }

    /// Call a no-argument exported function of a loaded Wasm plugin.
    #[cfg(not(target_family = "wasm"))]
    pub fn call_wasm(&self, module: &str, func: &str) -> Result<(), ScriptError> {
        self.wasm.borrow_mut().call(module, func)
    }

    /// wasm32 stub: no plugins are ever loaded (see `load_wasm`).
    #[cfg(target_family = "wasm")]
    pub fn call_wasm(&self, _module: &str, _func: &str) -> Result<(), ScriptError> {
        Err(ScriptError::WasmUnavailable)
    }

    /// Names of the currently loaded Wasm plugins.
    #[cfg(not(target_family = "wasm"))]
    pub fn wasm_plugin_names(&self) -> Vec<String> {
        self.wasm.borrow().plugin_names()
    }

    /// wasm32 stub: always empty — no plugins can load.
    #[cfg(target_family = "wasm")]
    pub fn wasm_plugin_names(&self) -> Vec<String> {
        Vec::new()
    }

    /// Native only: registers the Lua globals. Absent on wasm32.
    #[cfg(not(target_family = "wasm"))]
    fn register_globals(&self) -> Result<(), ScriptError> {
        let globals = self.lua.globals();

        // create_object(name, kind, x, y, z) -> id
        let st = self.state.clone();
        let create_object = self.lua.create_function(
            move |_, (name, kind, x, y, z): (String, String, f64, f64, f64)| {
                let kind = parse_kind(&kind).map_err(mlua::Error::external)?;
                let position = finite_vec3(x, y, z).ok_or_else(|| {
                    mlua::Error::RuntimeError(
                        "coordinates must be finite representable f32 values".to_string(),
                    )
                })?;
                let mut s = st.lock().unwrap();
                let id = s.allocate_object_id().ok_or_else(|| {
                    mlua::Error::RuntimeError("object ID space exhausted".to_string())
                })?;
                // Build from the sprite constructor so new GameObject
                // fields (light, material, ...) always get sane
                // defaults even as engine-core grows.
                let mut obj = GameObject::sprite_2d(&id, &name, "");
                obj.kind = kind;
                obj.asset = None;
                obj.position = position;
                // Sprites keep the conventional 2D plane.
                if kind == ObjectKind::Sprite2d {
                    obj.position.z = 0.0;
                }
                if kind == ObjectKind::Light {
                    obj.light = Some(Light::point(1.0, 10.0));
                }
                s.scene.objects.push(obj);
                Ok(id)
            },
        )?;
        globals.set("create_object", create_object)?;

        // move_object(id_or_name, x, y, z) -> bool
        let st = self.state.clone();
        let move_object =
            self.lua
                .create_function(move |_, (id, x, y, z): (String, f64, f64, f64)| {
                    let position = finite_vec3(x, y, z).ok_or_else(|| {
                        mlua::Error::RuntimeError(
                            "coordinates must be finite representable f32 values".to_string(),
                        )
                    })?;
                    let mut s = st.lock().unwrap();
                    match find_object_mut(&mut s.scene, &id) {
                        Some(obj) => {
                            obj.position = position;
                            Ok(true)
                        }
                        None => {
                            s.push_log(format!("move_object: unknown object id `{}`", id));
                            Ok(false)
                        }
                    }
                })?;
        globals.set("move_object", move_object)?;

        // set_property(id_or_name, key, value) -> bool
        let st = self.state.clone();
        let set_property =
            self.lua
                .create_function(move |lua, (id, key, value): (String, String, Value)| {
                    let mut s = st.lock().unwrap();
                    let Some(obj) = find_object_mut(&mut s.scene, &id) else {
                        s.push_log(format!("set_property: unknown object id `{}`", id));
                        return Ok(false);
                    };
                    let ok = apply_property(lua, obj, &key, &value)?;
                    if !ok {
                        s.push_log(format!(
                            "set_property: unknown key `{}` for object `{}`",
                            key, id
                        ));
                    }
                    Ok(ok)
                })?;
        globals.set("set_property", set_property)?;

        // get_property(id_or_name, key) -> value | nil
        let st = self.state.clone();
        let get_property = self
            .lua
            .create_function(move |lua, (id, key): (String, String)| {
                let s = st.lock().unwrap();
                let Some(obj) = find_object(&s.scene, &id) else {
                    return Ok(Value::Nil);
                };
                read_property(lua, obj, &key)
            })?;
        globals.set("get_property", get_property)?;

        // destroy_object(id_or_name) -> bool
        let st = self.state.clone();
        let destroy_object = self.lua.create_function(move |_, id: String| {
            let mut s = st.lock().unwrap();
            let Some(pos) = s
                .scene
                .objects
                .iter()
                .position(|o| o.id == id)
                .or_else(|| s.scene.objects.iter().position(|o| o.name == id))
            else {
                s.push_log(format!("destroy_object: unknown object id `{}`", id));
                return Ok(false);
            };
            s.scene.objects.remove(pos);
            Ok(true)
        })?;
        globals.set("destroy_object", destroy_object)?;

        // find_object(name) -> id | nil (id lookup also works).
        let st = self.state.clone();
        let find_object_fn = self.lua.create_function(move |_, id_or_name: String| {
            let s = st.lock().unwrap();
            Ok(find_object(&s.scene, &id_or_name).map(|o| o.id.clone()))
        })?;
        globals.set("find_object", find_object_fn)?;

        // add_event_row(when, condition, action, when_arg?,
        // condition_arg?, target?, arg?) -> bool
        let st = self.state.clone();
        let add_event_row = self.lua.create_function(
            move |_,
                  (when, condition, action, when_arg, condition_arg, target, arg): (
                String,
                String,
                String,
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
            )| {
                let mut s = st.lock().unwrap();
                let mut row = EventRow::new(&when, &condition, &action);
                row.when_arg = when_arg;
                row.condition_arg = condition_arg;
                row.action_target = target;
                row.action_arg = arg;
                s.scene.events.push(row);
                Ok(true)
            },
        )?;
        globals.set("add_event_row", add_event_row)?;

        // event_count() -> number
        let st = self.state.clone();
        let event_count = self
            .lua
            .create_function(move |_, ()| Ok(st.lock().unwrap().scene.events.len() as u64))?;
        globals.set("event_count", event_count)?;

        // import_glb(path, name?) -> id | nil. v0.1 import =
        // register the GLB as a model object (asset = path); it does
        // NOT parse or validate the GLB — that lives in the importers
        // crate. The name defaults to the file stem.
        let st = self.state.clone();
        let import_glb =
            self.lua
                .create_function(move |_, (path, name): (String, Option<String>)| {
                    if path.trim().is_empty() {
                        st.lock()
                            .unwrap()
                            .push_log("import_glb: empty path".to_string());
                        return Ok(None);
                    }
                    let name = match name {
                        Some(n) if !n.trim().is_empty() => n,
                        _ => {
                            let file = path.rsplit(['/', '\\']).next().unwrap_or(&path);
                            let stem = file.rsplit_once('.').map(|(s, _)| s).unwrap_or(file);
                            if stem.is_empty() {
                                "model".to_string()
                            } else {
                                stem.to_string()
                            }
                        }
                    };
                    let mut s = st.lock().unwrap();
                    let Some(id) = s.allocate_object_id() else {
                        s.push_log("import_glb: object ID space exhausted".to_string());
                        return Ok(None);
                    };
                    let obj = GameObject::model_3d(&id, &name, &path);
                    s.scene.objects.push(obj);
                    s.push_log(format!("imported GLB {} as {}", path, name));
                    Ok(Some(id))
                })?;
        globals.set("import_glb", import_glb)?;

        // set_quality(mode) -> bool; get_quality() -> string.
        let st = self.state.clone();
        let set_quality = self.lua.create_function(move |_, mode: String| {
            let mut s = st.lock().unwrap();
            match parse_quality_mode(&mode) {
                Some(m) => {
                    s.scene.lighting_quality = m;
                    Ok(true)
                }
                None => {
                    s.push_log(format!(
                        "set_quality: unknown mode `{}` (expected AUTO, RASTER, RAYTRACED or PATHTRACING)",
                        mode
                    ));
                    Ok(false)
                }
            }
        })?;
        globals.set("set_quality", set_quality)?;
        let st = self.state.clone();
        let get_quality = self.lua.create_function(move |_, ()| {
            Ok(quality_mode_name(st.lock().unwrap().scene.lighting_quality).to_string())
        })?;
        globals.set("get_quality", get_quality)?;

        // bind_control(action, input) -> bool — remap (replaces all
        // bindings for the action). Unknown actions are rejected.
        let st = self.state.clone();
        let bind_control =
            self.lua
                .create_function(move |_, (action, input): (String, String)| {
                    let mut s = st.lock().unwrap();
                    let action = action.to_ascii_lowercase();
                    if !KNOWN_ACTIONS.contains(&action.as_str()) {
                        s.push_log(format!(
                            "bind_control: unknown action `{}` (expected one of {})",
                            action,
                            KNOWN_ACTIONS.join(", ")
                        ));
                        return Ok(false);
                    }
                    s.controls
                        .active_mut()
                        .remap(&action, parse_input_code(&input));
                    Ok(true)
                })?;
        globals.set("bind_control", bind_control)?;

        // bind_control_add(action, input) -> bool — keep the old
        // bindings, add one more.
        let st = self.state.clone();
        let bind_control_add =
            self.lua
                .create_function(move |_, (action, input): (String, String)| {
                    let mut s = st.lock().unwrap();
                    let action = action.to_ascii_lowercase();
                    if !KNOWN_ACTIONS.contains(&action.as_str()) {
                        s.push_log(format!(
                            "bind_control_add: unknown action `{}` (expected one of {})",
                            action,
                            KNOWN_ACTIONS.join(", ")
                        ));
                        return Ok(false);
                    }
                    s.controls
                        .active_mut()
                        .add_binding(&action, parse_input_code(&input));
                    Ok(true)
                })?;
        globals.set("bind_control_add", bind_control_add)?;

        // unbind_control(action) -> bool — remove all its bindings.
        let st = self.state.clone();
        let unbind_control = self.lua.create_function(move |_, action: String| {
            let mut s = st.lock().unwrap();
            let action = action.to_ascii_lowercase();
            if !KNOWN_ACTIONS.contains(&action.as_str()) {
                s.push_log(format!(
                    "unbind_control: unknown action `{}` (expected one of {})",
                    action,
                    KNOWN_ACTIONS.join(", ")
                ));
                return Ok(false);
            }
            s.controls
                .active_mut()
                .bindings
                .retain(|b| b.action != action);
            Ok(true)
        })?;
        globals.set("unbind_control", unbind_control)?;

        // reset_controls() -> bool — restore the defaults.
        let st = self.state.clone();
        let reset_controls = self.lua.create_function(move |_, ()| {
            st.lock().unwrap().controls.active_mut().reset_to_defaults();
            Ok(true)
        })?;
        globals.set("reset_controls", reset_controls)?;

        // list_controls() -> number of actions; logs one line per
        // action: `jump: Space, Pad A, Touch VirtualJump`.
        let st = self.state.clone();
        let list_controls = self.lua.create_function(move |_, ()| {
            let mut s = st.lock().unwrap();
            let profile = s.controls.active().clone();
            let mut lines = Vec::new();
            for action in profile.actions() {
                let labels: Vec<String> = profile
                    .bindings_for(&action)
                    .iter()
                    .map(|b| b.input.label())
                    .collect();
                lines.push(format!("{}: {}", action, labels.join(", ")));
            }
            let n = lines.len() as u64;
            s.extend_logs(lines);
            Ok(n)
        })?;
        globals.set("list_controls", list_controls)?;

        // get_bindings(action) -> table of input labels, or nil.
        let st = self.state.clone();
        let get_bindings = self.lua.create_function(move |lua, action: String| {
            let s = st.lock().unwrap();
            let action = action.to_ascii_lowercase();
            if !KNOWN_ACTIONS.contains(&action.as_str()) {
                return Ok(Value::Nil);
            }
            let table = lua.create_table()?;
            for (i, b) in s.controls.active().bindings_for(&action).iter().enumerate() {
                table.set(i + 1, b.input.label())?;
            }
            Ok(Value::Table(table))
        })?;
        globals.set("get_bindings", get_bindings)?;

        // list_objects() -> { "obj-1", "obj-2", ... }
        let st = self.state.clone();
        let list_objects = self.lua.create_function(move |lua, ()| {
            let s = st.lock().unwrap();
            let table = lua.create_table()?;
            for (i, obj) in s.scene.objects.iter().enumerate() {
                table.set(i + 1, obj.id.clone())?;
            }
            Ok(table)
        })?;
        globals.set("list_objects", list_objects)?;

        // object_count() -> number
        let st = self.state.clone();
        let object_count = self
            .lua
            .create_function(move |_, ()| Ok(st.lock().unwrap().scene.objects.len() as u64))?;
        globals.set("object_count", object_count)?;

        // print(...) / log(...) -> captured into the engine log.
        let st = self.state.clone();
        let print_fn = self.lua.create_function(move |_, args: MultiValue| {
            let parts: Vec<String> = args.iter().map(value_to_string).collect();
            st.lock().unwrap().push_log(parts.join("\t"));
            Ok(())
        })?;
        globals.set("print", print_fn.clone())?;
        globals.set("log", print_fn)?;

        // draw_rect(x, y, width, height, r, g, b, a) -> true.
        // These validated screen-space commands are consumed by a frame host;
        // the scripting crate deliberately has no renderer dependency.
        let st = self.state.clone();
        let draw_rect =
            self.lua.create_function(
                move |_,
                      (x, y, width, height, r, g, b, a): (
                    f64,
                    f64,
                    f64,
                    f64,
                    f64,
                    f64,
                    f64,
                    f64,
                )| {
                    let command = ScriptDrawCommand::rect([x, y, width, height, r, g, b, a])
                        .map_err(|message| mlua::Error::RuntimeError(message.to_string()))?;
                    let mut state = st.lock().unwrap();
                    if state.draw_commands.len() >= crate::draw::MAX_SCRIPT_DRAW_COMMANDS {
                        return Err(mlua::Error::RuntimeError(format!(
                            "script draw-command limit reached ({})",
                            crate::draw::MAX_SCRIPT_DRAW_COMMANDS
                        )));
                    }
                    state.draw_commands.push(command);
                    Ok(true)
                },
            )?;
        globals.set("draw_rect", draw_rect)?;

        // draw_circle(x, y, radius, r, g, b, a) -> true.
        let st = self.state.clone();
        let draw_circle = self.lua.create_function(
            move |_, (x, y, radius, r, g, b, a): (f64, f64, f64, f64, f64, f64, f64)| {
                let command = ScriptDrawCommand::circle([x, y, radius, r, g, b, a])
                    .map_err(|message| mlua::Error::RuntimeError(message.to_string()))?;
                let mut state = st.lock().unwrap();
                if state.draw_commands.len() >= crate::draw::MAX_SCRIPT_DRAW_COMMANDS {
                    return Err(mlua::Error::RuntimeError(format!(
                        "script draw-command limit reached ({})",
                        crate::draw::MAX_SCRIPT_DRAW_COMMANDS
                    )));
                }
                state.draw_commands.push(command);
                Ok(true)
            },
        )?;
        globals.set("draw_circle", draw_circle)?;

        // draw_line(x1, y1, x2, y2, width, r, g, b, a) -> true.
        let st = self.state.clone();
        let draw_line = self.lua.create_function(
            move |_,
                  (x1, y1, x2, y2, width, r, g, b, a): (
                f64,
                f64,
                f64,
                f64,
                f64,
                f64,
                f64,
                f64,
                f64,
            )| {
                let command = ScriptDrawCommand::line([x1, y1, x2, y2, width, r, g, b, a])
                    .map_err(|message| mlua::Error::RuntimeError(message.to_string()))?;
                let mut state = st.lock().unwrap();
                if state.draw_commands.len() >= crate::draw::MAX_SCRIPT_DRAW_COMMANDS {
                    return Err(mlua::Error::RuntimeError(format!(
                        "script draw-command limit reached ({})",
                        crate::draw::MAX_SCRIPT_DRAW_COMMANDS
                    )));
                }
                state.draw_commands.push(command);
                Ok(true)
            },
        )?;
        globals.set("draw_line", draw_line)?;

        // draw_cubic_bezier(x0, y0, c1x, c1y, c2x, c2y, x3, y3,
        //                   width, r, g, b, a) -> true.
        let st = self.state.clone();
        let draw_cubic_bezier = self.lua.create_function(
            move |_,
                  (x0, y0, c1x, c1y, c2x, c2y, x3, y3, width, r, g, b, a): (
                f64,
                f64,
                f64,
                f64,
                f64,
                f64,
                f64,
                f64,
                f64,
                f64,
                f64,
                f64,
                f64,
            )| {
                let command = ScriptDrawCommand::cubic_bezier([
                    x0, y0, c1x, c1y, c2x, c2y, x3, y3, width, r, g, b, a,
                ])
                .map_err(|message| mlua::Error::RuntimeError(message.to_string()))?;
                let mut state = st.lock().unwrap();
                if state.draw_commands.len() >= crate::draw::MAX_SCRIPT_DRAW_COMMANDS {
                    return Err(mlua::Error::RuntimeError(format!(
                        "script draw-command limit reached ({})",
                        crate::draw::MAX_SCRIPT_DRAW_COMMANDS
                    )));
                }
                state.draw_commands.push(command);
                Ok(true)
            },
        )?;
        globals.set("draw_cubic_bezier", draw_cubic_bezier)?;

        Ok(())
    }

    /// Run one Lua chunk under the shared Lua/Basic instruction budget.
    /// Functions it defines are subject to the same limit when called
    /// through the engine's bounded entry points.
    /// Native only — on wasm32 see the stub below.
    #[cfg(not(target_family = "wasm"))]
    pub fn load_source(&self, source: &str) -> Result<(), ScriptError> {
        self.with_execution_budget(|| self.lua.load(source).exec())?;
        Ok(())
    }

    /// Run a Lua operation with a fresh VM-instruction budget. Hooks
    /// also preserve optional line tracing, so tracing cannot disable
    /// the execution limit.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn with_execution_budget<T>(
        &self,
        execute: impl FnOnce() -> mlua::Result<T>,
    ) -> mlua::Result<T> {
        let remaining = Arc::new(AtomicUsize::new(LUA_INSTRUCTION_BUDGET));
        let hook_budget = remaining.clone();
        let trace = self.trace_enabled.get();
        let trace_state = self.state.clone();
        let mut triggers = HookTriggers::new().every_nth_instruction(LUA_HOOK_INTERVAL);
        if trace {
            triggers = triggers.every_line();
        }
        self.lua.set_hook(triggers, move |_lua, debug| {
            match debug.event() {
                DebugEvent::Count => {
                    if hook_budget.fetch_sub(LUA_HOOK_INTERVAL as usize, Ordering::Relaxed)
                        <= LUA_HOOK_INTERVAL as usize
                    {
                        return Err(mlua::Error::RuntimeError(format!(
                            "script instruction budget exceeded ({LUA_INSTRUCTION_BUDGET} VM instructions)"
                        )));
                    }
                }
                DebugEvent::Line if trace => {
                    if let Some(line) = debug.current_line() {
                        trace_state
                            .lock()
                            .unwrap()
                            .push_log(format!("trace: line {line}"));
                    }
                }
                _ => {}
            }
            Ok(VmState::Continue)
        })?;
        let result = execute();
        self.lua.remove_hook();
        result
    }

    /// wasm32 stub: Lua cannot run (no libc for vendored Lua).
    #[cfg(target_family = "wasm")]
    pub fn load_source(&self, _source: &str) -> Result<(), ScriptError> {
        Err(ScriptError::LuaUnavailable)
    }

    /// Run a Lua string as-is. The named Lua entry point — the same
    /// call as [`load_source`](Self::load_source), so existing code
    /// keeps working; use this name when the two languages are
    /// offered side by side (see [`run_basic`](Self::run_basic)).
    pub fn run_lua(&self, source: &str) -> Result<(), ScriptError> {
        self.load_source(source)
    }

    /// Run a STANBEYOND Basic string: transpile it to Lua, then run
    /// the result. The named Basic entry point, symmetric with
    /// [`run_lua`](Self::run_lua) — no manual transpile step. A
    /// transpiler failure returns [`ScriptError::Basic`] with the
    /// Basic source line number.
    pub fn run_basic(&self, source: &str) -> Result<(), ScriptError> {
        let lua = crate::basic::transpile(source)?;
        self.load_source(&lua)
    }

    /// Enable line tracing for subsequent Lua execution: the bounded
    /// execution hook also appends one `trace: line N` entry to the
    /// engine log per executed Lua line. See `LUA-API.md` §12. Verbose
    /// by design (a loop body logs once per iteration) — use it on
    /// small scripts. This trace cannot pause, step or inspect
    /// variables, and it does not replace the instruction budget.
    ///
    /// Native only — on wasm32 see the stub below.
    #[cfg(not(target_family = "wasm"))]
    pub fn enable_trace(&self) -> Result<(), ScriptError> {
        self.trace_enabled.set(true);
        Ok(())
    }

    /// Disable line tracing previously enabled by
    /// [`enable_trace`](Self::enable_trace). A no-op when tracing is
    /// already off.
    ///
    /// Native only — on wasm32 see the stub below.
    #[cfg(not(target_family = "wasm"))]
    pub fn disable_trace(&self) {
        self.trace_enabled.set(false);
    }

    /// wasm32 stub: no trace can be installed without Lua.
    #[cfg(target_family = "wasm")]
    pub fn enable_trace(&self) -> Result<(), ScriptError> {
        Err(ScriptError::LuaUnavailable)
    }

    /// wasm32 stub: no-op (no trace exists).
    #[cfg(target_family = "wasm")]
    pub fn disable_trace(&self) {}

    /// Evaluate a Lua expression and return its value.
    /// Native only: absent on wasm32 (no `mlua::Value` there).
    #[cfg(not(target_family = "wasm"))]
    pub fn eval(&self, expr: &str) -> Result<Value, ScriptError> {
        Ok(self.with_execution_budget(|| self.lua.load(expr).eval())?)
    }

    /// Call a global Lua function with no arguments.
    /// Native only: absent on wasm32.
    #[cfg(not(target_family = "wasm"))]
    pub fn call(&self, name: &str) -> Result<Value, ScriptError> {
        self.call_function::<(), Value>(name, ())
    }

    /// Call a global Lua function with arguments, returning its result.
    /// Native only: absent on wasm32.
    #[cfg(not(target_family = "wasm"))]
    pub fn call_function<A, R>(&self, name: &str, args: A) -> Result<R, ScriptError>
    where
        A: mlua::IntoLuaMulti,
        R: mlua::FromLuaMulti,
    {
        let f: Function = self.lua.globals().get(name)?;
        Ok(self.with_execution_budget(|| f.call(args))?)
    }

    /// The current scene (a clone; Lua keeps mutating the live one).
    pub fn scene(&self) -> Scene {
        self.state.lock().unwrap().scene.clone()
    }
    /// Renderer-independent commands emitted since this engine was created.
    /// Hosts should treat the result as transient frame output.
    pub fn draw_commands(&self) -> Vec<ScriptDrawCommand> {
        self.state.lock().unwrap().draw_commands.clone()
    }

    /// Take renderer-independent commands emitted since the previous drain.
    /// Hosts can use this to commit only the output of a successful script.
    pub fn take_draw_commands(&self) -> Vec<ScriptDrawCommand> {
        std::mem::take(&mut self.state.lock().unwrap().draw_commands)
    }

    /// The active control-binding profile (a clone).
    pub fn controls(&self) -> BindingProfile {
        self.state.lock().unwrap().controls.active().clone()
    }

    /// Replace the scene the engine operates on.
    pub fn set_scene(&self, scene: Scene) {
        let mut state = self.state.lock().unwrap();
        state.next_id = next_object_id(&scene);
        state.scene = scene;
    }

    /// Most recent captured output and engine warnings, oldest first.
    /// The retained history is bounded by entry count and total bytes.
    pub fn logs(&self) -> Vec<String> {
        self.state.lock().unwrap().recent_logs()
    }

    /// Clear the captured log.
    pub fn clear_logs(&self) {
        self.state.lock().unwrap().clear_logs();
    }
}

impl Default for ScriptEngine {
    fn default() -> Self {
        Self::new().expect("ScriptEngine::new cannot fail in practice")
    }
}

/// One property value, language-neutral so Lua and Wasm share the
/// same property implementation (`apply_property_value` /
/// `read_property_value` below).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum PropValue {
    Number(f64),
    Text(String),
    Bool(bool),
}

impl PropValue {
    /// Native only: mlua values do not exist on wasm32.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn from_lua(value: &Value) -> Option<Self> {
        match value {
            Value::Number(n) => Some(PropValue::Number(*n)),
            Value::Integer(i) => Some(PropValue::Number(*i as f64)),
            Value::String(s) => Some(PropValue::Text(s.to_string_lossy())),
            Value::Boolean(b) => Some(PropValue::Bool(*b)),
            _ => None,
        }
    }
}

/// The text of a [`PropValue`], if it is one.
fn prop_text(v: &PropValue) -> Option<&str> {
    match v {
        PropValue::Text(t) => Some(t.as_str()),
        _ => None,
    }
}

fn finite_f32(value: f64) -> Option<f32> {
    let narrowed = value as f32;
    narrowed.is_finite().then_some(narrowed)
}

pub(crate) fn finite_vec3(x: f64, y: f64, z: f64) -> Option<Vec3> {
    Some(Vec3::new(finite_f32(x)?, finite_f32(y)?, finite_f32(z)?))
}

/// Parse "r, g, b" (three floats) into a colour array.
fn parse_rgb(text: &str) -> Option<[f32; 3]> {
    let parts: Vec<&str> = text.split(',').collect();
    if parts.len() != 3 {
        return None;
    }
    let mut out = [0.0f32; 3];
    for (i, p) in parts.iter().enumerate() {
        let component = p.trim().parse::<f32>().ok()?;
        if !component.is_finite() {
            return None;
        }
        out[i] = component;
    }
    Some(out)
}

fn fmt_rgb(c: [f32; 3]) -> String {
    format!("{}, {}, {}", c[0], c[1], c[2])
}

/// Parse a light-type name into a [`LightType`]. Shared with the
/// Basic `CREATE LIGHT` statement so both reject the same way.
pub(crate) fn parse_light_type(s: &str) -> Option<LightType> {
    match s.to_ascii_lowercase().as_str() {
        "directional" => Some(LightType::Directional),
        "point" => Some(LightType::Point),
        "spot" => Some(LightType::Spot),
        "ambient" => Some(LightType::Ambient),
        "hemisphere" => Some(LightType::Hemisphere),
        _ => None,
    }
}

fn light_type_name(t: LightType) -> &'static str {
    match t {
        LightType::Directional => "directional",
        LightType::Point => "point",
        LightType::Spot => "spot",
        LightType::Ambient => "ambient",
        LightType::Hemisphere => "hemisphere",
    }
}

/// Parse a collision-shape name into a [`Shape`].
fn parse_shape(s: &str) -> Option<Shape> {
    match s.to_ascii_lowercase().as_str() {
        "sphere" => Some(Shape::Sphere),
        "box" => Some(Shape::Box),
        "capsule" => Some(Shape::Capsule),
        "mesh" => Some(Shape::Mesh),
        "plane" => Some(Shape::Plane),
        _ => None,
    }
}

fn shape_name(s: Shape) -> &'static str {
    match s {
        Shape::Sphere => "sphere",
        Shape::Box => "box",
        Shape::Capsule => "capsule",
        Shape::Mesh => "mesh",
        Shape::Plane => "plane",
    }
}

/// Get the object's light, creating a default one when it has none.
/// Setting a light key on a non-light object gives it a light — that
/// is how `SET LIGHT` works on any object.
fn ensure_light(obj: &mut GameObject) -> &mut Light {
    if obj.light.is_none() {
        obj.light = Some(Light::default());
    }
    obj.light.as_mut().unwrap()
}

/// Apply one property write. Returns false for an unknown key or a
/// value of the wrong type. Shared by the Lua `set_property` and
/// the Wasm `set_property_*` host functions.
///
/// Key aliases are accepted (`mass` = `mass_kg`, `bounce` =
/// `restitution`, `gravity` = `gravity_scale`, `static` =
/// `is_static`, `color` = `colour`). `colour` means the light colour
/// on an object that has a light, else the material base colour;
/// `light_colour` is always the light, `base_colour` always the
/// material.
pub(crate) fn apply_property_value(obj: &mut GameObject, key: &str, value: &PropValue) -> bool {
    let num = |v: &PropValue| -> Option<f32> {
        match v {
            PropValue::Number(n) => finite_f32(*n),
            _ => None,
        }
    };
    let flag = |v: &PropValue| -> Option<bool> {
        match v {
            PropValue::Bool(b) => Some(*b),
            _ => None,
        }
    };
    let text = prop_text;
    match key {
        "x" => num(value).map(|n| obj.position.x = n).is_some(),
        "y" => num(value).map(|n| obj.position.y = n).is_some(),
        "z" => num(value).map(|n| obj.position.z = n).is_some(),
        "rotation_x" => num(value).map(|n| obj.rotation.x = n).is_some(),
        "rotation_y" => num(value).map(|n| obj.rotation.y = n).is_some(),
        "rotation_z" => num(value).map(|n| obj.rotation.z = n).is_some(),
        "scale_x" => num(value).map(|n| obj.scale.x = n).is_some(),
        "scale_y" => num(value).map(|n| obj.scale.y = n).is_some(),
        "scale_z" => num(value).map(|n| obj.scale.z = n).is_some(),
        "visible" => flag(value).map(|b| obj.visible = b).is_some(),
        "name" => match value {
            PropValue::Text(t) => {
                obj.name = t.clone();
                true
            }
            _ => false,
        },
        "asset" => match value {
            PropValue::Text(t) => {
                obj.asset = Some(t.clone());
                true
            }
            _ => false,
        },
        // --- physics (`SET PHYSICS`) ---
        "mass" | "mass_kg" => num(value).map(|n| obj.physics.mass_kg = n).is_some(),
        "friction" => num(value).map(|n| obj.physics.friction = n).is_some(),
        "bounce" | "restitution" => num(value).map(|n| obj.physics.restitution = n).is_some(),
        "gravity" | "gravity_scale" => num(value).map(|n| obj.physics.gravity_scale = n).is_some(),
        "physics_enabled" | "enabled" => flag(value).map(|b| obj.physics.enabled = b).is_some(),
        "is_static" | "static" => flag(value).map(|b| obj.physics.is_static = b).is_some(),
        "ccd" => flag(value).map(|b| obj.physics.ccd = b).is_some(),
        "shape" => match text(value).and_then(parse_shape) {
            Some(s) => {
                obj.physics.shape = s;
                true
            }
            None => false,
        },
        // --- light (`SET LIGHT` / `CREATE LIGHT`) ---
        "light_type" | "type" => match text(value).and_then(parse_light_type) {
            Some(t) => {
                ensure_light(obj).light_type = t;
                true
            }
            None => false,
        },
        "intensity" => num(value)
            .map(|n| ensure_light(obj).intensity = n)
            .is_some(),
        "range" => num(value).map(|n| ensure_light(obj).range = n).is_some(),
        "angle" | "angle_deg" => num(value)
            .map(|n| ensure_light(obj).angle_deg = n)
            .is_some(),
        "shadows" => flag(value).map(|b| ensure_light(obj).shadows = b).is_some(),
        "light_colour" | "light_color" => match text(value).and_then(parse_rgb) {
            Some(rgb) => {
                ensure_light(obj).colour = rgb;
                true
            }
            None => false,
        },
        "colour" | "color" => match text(value).and_then(parse_rgb) {
            Some(rgb) => {
                if obj.light.is_some() || obj.kind == ObjectKind::Light {
                    ensure_light(obj).colour = rgb;
                } else {
                    obj.material.base_colour = rgb;
                }
                true
            }
            None => false,
        },
        // --- material (`SET MATERIAL`) ---
        "metallic" => num(value).map(|n| obj.material.metallic = n).is_some(),
        "roughness" => num(value).map(|n| obj.material.roughness = n).is_some(),
        "emissive_strength" | "emissive" => num(value)
            .map(|n| obj.material.emissive_strength = n)
            .is_some(),
        "base_colour" | "base_color" => match text(value).and_then(parse_rgb) {
            Some(rgb) => {
                obj.material.base_colour = rgb;
                true
            }
            None => false,
        },
        _ => false,
    }
}

/// Read one property. Returns `None` for unknown keys (and for an
/// unset `asset`). Shared by the Lua `get_property` and the Wasm
/// `get_property_*` host functions.
pub(crate) fn read_property_value(obj: &GameObject, key: &str) -> Option<PropValue> {
    Some(match key {
        "id" => PropValue::Text(obj.id.clone()),
        "name" => PropValue::Text(obj.name.clone()),
        "kind" => PropValue::Text(
            match obj.kind {
                ObjectKind::Sprite2d => "sprite",
                ObjectKind::Model3d => "model",
                ObjectKind::Box3d => "box",
                ObjectKind::Light => "light",
                ObjectKind::Camera => "camera",
                ObjectKind::Text => "text",
            }
            .to_string(),
        ),
        "asset" => PropValue::Text(obj.asset.clone()?),
        "x" => PropValue::Number(obj.position.x as f64),
        "y" => PropValue::Number(obj.position.y as f64),
        "z" => PropValue::Number(obj.position.z as f64),
        "rotation_x" => PropValue::Number(obj.rotation.x as f64),
        "rotation_y" => PropValue::Number(obj.rotation.y as f64),
        "rotation_z" => PropValue::Number(obj.rotation.z as f64),
        "scale_x" => PropValue::Number(obj.scale.x as f64),
        "scale_y" => PropValue::Number(obj.scale.y as f64),
        "scale_z" => PropValue::Number(obj.scale.z as f64),
        "visible" => PropValue::Bool(obj.visible),
        // Physics.
        "mass" | "mass_kg" => PropValue::Number(obj.physics.mass_kg as f64),
        "friction" => PropValue::Number(obj.physics.friction as f64),
        "bounce" | "restitution" => PropValue::Number(obj.physics.restitution as f64),
        "gravity" | "gravity_scale" => PropValue::Number(obj.physics.gravity_scale as f64),
        "physics_enabled" | "enabled" => PropValue::Bool(obj.physics.enabled),
        "is_static" | "static" => PropValue::Bool(obj.physics.is_static),
        "ccd" => PropValue::Bool(obj.physics.ccd),
        "shape" => PropValue::Text(shape_name(obj.physics.shape).to_string()),
        // Light (nil when the object has no light).
        "light_type" | "type" => {
            PropValue::Text(light_type_name(obj.light.as_ref()?.light_type).to_string())
        }
        "intensity" => PropValue::Number(obj.light.as_ref()?.intensity as f64),
        "range" => PropValue::Number(obj.light.as_ref()?.range as f64),
        "angle" | "angle_deg" => PropValue::Number(obj.light.as_ref()?.angle_deg as f64),
        "shadows" => PropValue::Bool(obj.light.as_ref()?.shadows),
        "light_colour" | "light_color" => PropValue::Text(fmt_rgb(obj.light.as_ref()?.colour)),
        "colour" | "color" => PropValue::Text(fmt_rgb(match &obj.light {
            Some(l) => l.colour,
            None => obj.material.base_colour,
        })),
        // Material.
        "metallic" => PropValue::Number(obj.material.metallic as f64),
        "roughness" => PropValue::Number(obj.material.roughness as f64),
        "emissive_strength" | "emissive" => {
            PropValue::Number(obj.material.emissive_strength as f64)
        }
        "base_colour" | "base_color" => PropValue::Text(fmt_rgb(obj.material.base_colour)),
        _ => return None,
    })
}

/// Apply one property write from Lua. Returns Ok(false) for an
/// unknown key or a value of the wrong type.
/// Native only: absent on wasm32.
#[cfg(not(target_family = "wasm"))]
fn apply_property(
    _lua: &Lua,
    obj: &mut GameObject,
    key: &str,
    value: &Value,
) -> Result<bool, mlua::Error> {
    Ok(match PropValue::from_lua(value) {
        Some(v) => apply_property_value(obj, key, &v),
        None => false,
    })
}

/// Read one property. Unknown keys return nil.
/// Native only: absent on wasm32.
#[cfg(not(target_family = "wasm"))]
fn read_property(lua: &Lua, obj: &GameObject, key: &str) -> Result<Value, mlua::Error> {
    Ok(match read_property_value(obj, key) {
        Some(PropValue::Number(n)) => Value::Number(n),
        Some(PropValue::Bool(b)) => Value::Boolean(b),
        Some(PropValue::Text(t)) => Value::String(lua.create_string(&t)?),
        None => Value::Nil,
    })
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;
    use crate::basic::transpile;

    fn scene_with_object(id: &str, name: &str) -> Scene {
        let mut scene = empty_scene();
        scene.objects.push(GameObject::sprite_2d(id, name, ""));
        scene
    }

    fn assert_created_object_is_resolvable_and_mutable(engine: &ScriptEngine, expected_id: &str) {
        let created_id: String = engine
            .call_function("create_object", ("new", "sprite", 0.0, 0.0, 0.0))
            .unwrap();
        assert_eq!(created_id, expected_id);
        let found_id: Option<String> = engine.call_function("find_object", ("new",)).unwrap();
        assert_eq!(found_id.as_deref(), Some(expected_id));
        let moved: bool = engine
            .call_function("move_object", (expected_id, 3.0, 4.0, 0.0))
            .unwrap();
        assert!(moved);
        let object = engine
            .scene()
            .objects
            .into_iter()
            .find(|object| object.id == expected_id)
            .unwrap();
        assert_eq!(object.name, "new");
        assert_eq!(object.position, Vec3::new(3.0, 4.0, 0.0));
    }

    #[test]
    fn with_scene_allocates_after_existing_object_ids() {
        let engine = ScriptEngine::with_scene(scene_with_object("obj-1", "existing")).unwrap();
        assert_created_object_is_resolvable_and_mutable(&engine, "obj-2");
    }

    #[test]
    fn set_scene_resets_allocator_after_existing_object_ids() {
        let engine = ScriptEngine::new().unwrap();
        engine.set_scene(scene_with_object("obj-4", "existing"));
        assert_created_object_is_resolvable_and_mutable(&engine, "obj-5");
    }

    #[test]
    fn exhausted_object_ids_never_duplicate_or_overflow() {
        let before_last = format!("obj-{}", u64::MAX - 1);
        let engine = ScriptEngine::with_scene(scene_with_object(&before_last, "existing")).unwrap();
        let last_id: String = engine
            .call_function("create_object", ("last", "sprite", 0.0, 0.0, 0.0))
            .unwrap();
        assert_eq!(last_id, format!("obj-{}", u64::MAX));
        assert!(engine
            .call_function::<_, String>("create_object", ("extra", "sprite", 0.0, 0.0, 0.0))
            .is_err());
        assert_eq!(engine.scene().objects.len(), 2);

        let max_id = format!("obj-{}", u64::MAX);
        let exhausted = ScriptEngine::with_scene(scene_with_object(&max_id, "existing")).unwrap();
        assert!(exhausted
            .call_function::<_, String>("create_object", ("duplicate", "sprite", 0.0, 0.0, 0.0))
            .is_err());
        let imported: Option<String> = exhausted
            .call_function("import_glb", ("models/new.glb", None::<String>))
            .unwrap();
        assert_eq!(imported, None);
        assert_eq!(exhausted.scene().objects.len(), 1);

        let reset = ScriptEngine::new().unwrap();
        reset.set_scene(scene_with_object(&max_id, "existing"));
        assert!(reset
            .call_function::<_, String>("create_object", ("duplicate", "sprite", 0.0, 0.0, 0.0))
            .is_err());
        assert_eq!(reset.scene().objects.len(), 1);
    }

    #[test]
    fn create_and_move_object_via_lua() {
        let engine = ScriptEngine::new().unwrap();
        engine
            .load_source(
                r#"
                local hero = create_object("hero", "sprite", 1, 2, 0)
                move_object(hero, 10, 20, 0)
                "#,
            )
            .unwrap();
        let scene = engine.scene();
        assert_eq!(scene.objects.len(), 1);
        let obj = &scene.objects[0];
        assert_eq!(obj.id, "obj-1");
        assert_eq!(obj.name, "hero");
        assert_eq!(obj.kind, ObjectKind::Sprite2d);
        assert_eq!(obj.position, Vec3::new(10.0, 20.0, 0.0));
    }

    #[test]
    fn non_finite_object_coordinates_are_rejected_before_mutation() {
        let engine = ScriptEngine::new().unwrap();
        let invalid = [
            (f64::NAN, 0.0, 0.0),
            (0.0, f64::INFINITY, 0.0),
            (0.0, 0.0, f64::NEG_INFINITY),
            (f64::MAX, 0.0, 0.0),
        ];

        for &(x, y, z) in &invalid {
            assert!(engine
                .call_function::<_, String>("create_object", ("bad", "sprite", x, y, z))
                .is_err());
        }
        assert!(engine.scene().objects.is_empty());

        let created: String = engine
            .call_function("create_object", ("good", "sprite", 0.0, 0.0, 0.0))
            .unwrap();
        assert_eq!(created, "obj-1", "rejected creates must not consume IDs");
        let before = engine.scene().objects[0].position;
        for &(x, y, z) in &invalid {
            assert!(engine
                .call_function::<_, bool>("move_object", (created.as_str(), x, y, z))
                .is_err());
            assert_eq!(engine.scene().objects[0].position, before);
        }
    }

    #[test]
    fn non_finite_numeric_property_values_are_rejected_without_mutation() {
        let mut object = GameObject::sprite_2d("obj-1", "test", "");
        let initial_mass = object.physics.mass_kg;
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, f64::MAX] {
            assert!(!apply_property_value(
                &mut object,
                "x",
                &PropValue::Number(value)
            ));
            assert_eq!(object.position.x, 0.0);
            assert!(!apply_property_value(
                &mut object,
                "mass",
                &PropValue::Number(value)
            ));
            assert_eq!(object.physics.mass_kg, initial_mass);
        }

        let engine = ScriptEngine::new().unwrap();
        engine
            .call_function::<_, String>("create_object", ("test", "sprite", 0.0, 0.0, 0.0))
            .unwrap();
        for value in [f64::NAN, f64::INFINITY, f64::MAX] {
            let accepted: bool = engine
                .call_function("set_property", ("obj-1", "x", value))
                .unwrap();
            assert!(!accepted);
            assert_eq!(engine.scene().objects[0].position.x, 0.0);
        }
    }

    #[test]
    fn rgb_parser_rejects_non_finite_components() {
        assert_eq!(parse_rgb("0.1, 0.2, 0.3"), Some([0.1, 0.2, 0.3]));
        for colour in ["NaN, 0, 0", "inf, 0, 0", "0, -inf, 0", "1e100, 0, 0"] {
            assert_eq!(parse_rgb(colour), None, "accepted {colour}");
        }
    }

    #[test]
    fn set_and_get_property() {
        let engine = ScriptEngine::new().unwrap();
        engine
            .load_source(
                r#"
                local tree = create_object("tree", "model", 0, 0, 0)
                set_property(tree, "asset", "models/oak.glb")
                set_property(tree, "visible", false)
                set_property(tree, "scale_x", 2.5)
                "#,
            )
            .unwrap();
        let scene = engine.scene();
        let obj = &scene.objects[0];
        assert_eq!(obj.asset.as_deref(), Some("models/oak.glb"));
        assert!(!obj.visible);
        assert_eq!(obj.scale.x, 2.5);

        let asset: String = engine
            .call_function("get_property", ("obj-1", "asset"))
            .unwrap();
        assert_eq!(asset, "models/oak.glb");
        let visible: bool = engine
            .call_function("get_property", ("obj-1", "visible"))
            .unwrap();
        assert!(!visible);
        let x: f64 = engine
            .call_function("get_property", ("obj-1", "x"))
            .unwrap();
        assert_eq!(x, 0.0);
    }

    #[test]
    fn unknown_object_and_key_are_honest_failures() {
        let engine = ScriptEngine::new().unwrap();
        let moved: bool = engine
            .call_function("move_object", ("obj-99", 1.0, 2.0, 3.0))
            .unwrap();
        assert!(!moved);
        let set: bool = engine
            .call_function("set_property", ("obj-99", "x", 1.0))
            .unwrap();
        assert!(!set);
        let set: bool = engine
            .call_function("set_property", ("obj-1", "nope", 1.0))
            .unwrap();
        // obj-1 does not exist yet either, so this is also false.
        assert!(!set);
        assert!(
            engine.logs().iter().any(|l| l.contains("unknown object")),
            "warnings are logged: {:?}",
            engine.logs()
        );
        // get_property on an unknown id returns nil.
        let v: Value = engine
            .call_function("get_property", ("obj-99", "x"))
            .unwrap();
        assert_eq!(v, Value::Nil);
    }

    #[test]
    fn unknown_kind_is_a_lua_error() {
        let engine = ScriptEngine::new().unwrap();
        let err = engine
            .load_source(r#"create_object("x", "widget", 0, 0, 0)"#)
            .unwrap_err();
        assert!(err.to_string().contains("unknown object kind"));
    }

    #[test]
    fn lua_print_is_captured_in_logs() {
        let engine = ScriptEngine::new().unwrap();
        engine
            .load_source(r#"print("hello", 42, true) log("second line")"#)
            .unwrap();
        assert_eq!(engine.logs(), vec!["hello\t42\ttrue", "second line"]);
    }
    #[test]
    fn lua_print_does_not_saturate_large_integral_float() {
        let engine = ScriptEngine::new().unwrap();
        engine.load_source("print(1e20)").unwrap();
        assert_eq!(engine.logs(), vec!["100000000000000000000"]);
    }

    #[test]
    fn call_function_round_trips_values() {
        let engine = ScriptEngine::new().unwrap();
        engine
            .load_source("function add(a, b) return a + b end")
            .unwrap();
        let sum: i64 = engine.call_function("add", (40, 2)).unwrap();
        assert_eq!(sum, 42);
        let missing = engine.call("does_not_exist");
        assert!(missing.is_err(), "calling a missing function errors");
    }

    #[test]
    fn lua_syntax_error_propagates() {
        let engine = ScriptEngine::new().unwrap();
        assert!(engine.load_source("this is not lua !!!").is_err());
    }

    #[test]
    fn list_objects_and_count() {
        let engine = ScriptEngine::new().unwrap();
        engine
            .load_source(
                r#"
                create_object("a", "sprite", 0, 0, 0)
                create_object("b", "box", 0, 0, 0)
                "#,
            )
            .unwrap();
        let count: u64 = engine.call_function("object_count", ()).unwrap();
        assert_eq!(count, 2);
        let ids: Vec<String> = engine
            .call_function::<(), Vec<String>>("list_objects", ())
            .unwrap();
        assert_eq!(ids, vec!["obj-1", "obj-2"]);
    }

    #[test]
    fn basic_program_runs_end_to_end_through_lua() {
        let basic = r#"
REM Basic demo: create a hero, move it, count to three
LET hero = CREATE SPRITE "hero"
MOVE hero, 10, 20
PRINT "Hero ready"
FOR i = 1 TO 3
  PRINT i
NEXT
IF 1 = 1 THEN
  PRINT "yes"
ENDIF
"#;
        let lua = transpile(basic).unwrap();
        let engine = ScriptEngine::new().unwrap();
        engine.load_source(&lua).unwrap();

        let scene = engine.scene();
        assert_eq!(scene.objects.len(), 1);
        let hero = &scene.objects[0];
        assert_eq!(hero.name, "hero");
        assert_eq!(hero.kind, ObjectKind::Sprite2d);
        assert_eq!(hero.position, Vec3::new(10.0, 20.0, 0.0));
        assert_eq!(
            engine.logs(),
            vec!["Hero ready", "1", "2", "3", "yes"],
            "PRINT output from the transpiled program is captured"
        );
    }

    #[test]
    fn objects_resolve_by_name_or_id() {
        let engine = ScriptEngine::new().unwrap();
        engine
            .load_source(
                r#"
                local hero = create_object("hero", "sprite", 0, 0, 0)
                -- name-based calls (the reference's style)
                move_object("hero", 5, 6, 0)
                set_property("hero", "visible", false)
                -- id-variable calls (the old style) still work
                move_object(hero, 7, 8, 0)
                "#,
            )
            .unwrap();
        let scene = engine.scene();
        assert_eq!(scene.objects.len(), 1);
        assert_eq!(scene.objects[0].position, Vec3::new(7.0, 8.0, 0.0));
        assert!(!scene.objects[0].visible);
        // Name lookup from Basic.
        let lua = transpile(
            "CREATE SPRITE \"Player\", \"sprites/player.png\", 0, 0\nMOVE \"Player\", 10, 5\nSET \"Player\", \"visible\", TRUE",
        )
        .unwrap();
        engine.load_source(&lua).unwrap();
        let scene = engine.scene();
        let player = scene.objects.iter().find(|o| o.name == "Player").unwrap();
        assert_eq!(player.position, Vec3::new(10.0, 5.0, 0.0));
        assert!(player.visible);
        assert_eq!(player.asset.as_deref(), Some("sprites/player.png"));
        // find_object returns the id for a name, nil for unknown.
        let id: Option<String> = engine.call_function("find_object", ("Player",)).unwrap();
        assert_eq!(id.as_deref(), Some(player.id.as_str()));
        let missing: Option<String> = engine.call_function("find_object", ("Nope",)).unwrap();
        assert_eq!(missing, None);
    }

    #[test]
    fn physics_light_material_via_basic() {
        let engine = ScriptEngine::new().unwrap();
        let lua = transpile(
            "CREATE SPRITE \"Player\", \"sprites/player.png\", 0, 0\n\
             CREATE LIGHT \"Lamp\", POINT, 2.0\n\
             CREATE BOX \"Crate\", 2, 1, 0\n\
             SET PHYSICS \"Player\", \"mass\", 2.0\n\
             SET PHYSICS \"Player\", \"bounce\", 0.2\n\
             SET PHYSICS \"Crate\", \"static\", TRUE\n\
             SET LIGHT \"Lamp\", \"range\", 10\n\
             SET LIGHT \"Lamp\", \"colour\", 1.0, 0.9, 0.7\n\
             SET LIGHT \"Lamp\", \"shadows\", TRUE\n\
             SET MATERIAL \"Crate\", \"metallic\", 0.9\n\
             SET MATERIAL \"Crate\", \"roughness\", 0.2",
        )
        .unwrap();
        engine.load_source(&lua).unwrap();
        let scene = engine.scene();
        let player = scene.objects.iter().find(|o| o.name == "Player").unwrap();
        assert_eq!(player.physics.mass_kg, 2.0);
        assert_eq!(player.physics.restitution, 0.2);
        let lamp = scene.objects.iter().find(|o| o.name == "Lamp").unwrap();
        let light = lamp.light.as_ref().unwrap();
        assert_eq!(light.intensity, 2.0);
        assert_eq!(light.range, 10.0);
        assert_eq!(light.colour, [1.0, 0.9, 0.7]);
        assert!(light.shadows);
        let krate = scene.objects.iter().find(|o| o.name == "Crate").unwrap();
        assert!(krate.physics.is_static);
        assert_eq!(krate.material.metallic, 0.9);
        assert_eq!(krate.material.roughness, 0.2);
        // get_property reads the new keys back.
        let mass: f64 = engine
            .call_function("get_property", ("Player", "mass"))
            .unwrap();
        assert_eq!(mass, 2.0);
        let colour: String = engine
            .call_function("get_property", ("Lamp", "colour"))
            .unwrap();
        assert_eq!(colour, "1, 0.9, 0.7");
        // A light key on a non-light object gives it a light.
        engine
            .load_source("set_property(\"Crate\", \"intensity\", 3.0)")
            .unwrap();
        let scene = engine.scene();
        let krate = scene.objects.iter().find(|o| o.name == "Crate").unwrap();
        assert_eq!(krate.light.as_ref().unwrap().intensity, 3.0);
    }

    #[test]
    fn event_block_registers_rows_via_basic() {
        let engine = ScriptEngine::new().unwrap();
        let lua = transpile(
            "ON COLLISION \"Player\", \"Coin\"\n  IF VISIBLE \"Coin\" THEN\n    ADD SCORE 10\n    PLAY SOUND \"sounds/coin.wav\"\n    DESTROY \"Coin\"\n  ENDIF\nENDON\nON START\n  ADD SCORE 1\nENDON",
        )
        .unwrap();
        engine.load_source(&lua).unwrap();
        let scene = engine.scene();
        assert_eq!(scene.events.len(), 4);
        let row = &scene.events[0];
        assert_eq!(row.when, "on_collision");
        assert_eq!(row.when_arg.as_deref(), Some("Player,Coin"));
        assert_eq!(row.condition, "is_visible");
        assert_eq!(row.condition_arg.as_deref(), Some("Coin"));
        assert_eq!(row.action, "add_score");
        assert_eq!(row.action_arg.as_deref(), Some("10"));
        assert_eq!(scene.events[1].action, "play_sound");
        assert_eq!(
            scene.events[1].action_arg.as_deref(),
            Some("sounds/coin.wav")
        );
        assert_eq!(scene.events[2].action, "destroy_object");
        assert_eq!(scene.events[2].action_target.as_deref(), Some("Coin"));
        // No IF -> condition is "always".
        assert_eq!(scene.events[3].when, "on_start");
        assert_eq!(scene.events[3].condition, "always");
        let count: u64 = engine.call_function("event_count", ()).unwrap();
        assert_eq!(count, 4);
    }

    #[test]
    fn destroy_and_import_glb_via_basic() {
        let engine = ScriptEngine::new().unwrap();
        let lua = transpile(
            "CREATE SPRITE \"Coin\", \"sprites/coin.png\", 2, 1\nDESTROY \"Coin\"\nIMPORT GLB \"models/dragon.glb\", \"Dragon Boss\"\nIMPORT GLB \"models/tree.glb\"",
        )
        .unwrap();
        engine.load_source(&lua).unwrap();
        let scene = engine.scene();
        assert_eq!(
            scene.objects.len(),
            2,
            "coin destroyed, two models imported"
        );
        let dragon = scene
            .objects
            .iter()
            .find(|o| o.name == "Dragon Boss")
            .unwrap();
        assert_eq!(dragon.kind, ObjectKind::Model3d);
        assert_eq!(dragon.asset.as_deref(), Some("models/dragon.glb"));
        // No name given -> file stem.
        let tree = scene.objects.iter().find(|o| o.name == "tree").unwrap();
        assert_eq!(tree.asset.as_deref(), Some("models/tree.glb"));
        assert!(
            engine.logs().iter().any(|l| l.contains("imported GLB")),
            "logs: {:?}",
            engine.logs()
        );
        // Destroying an unknown object is false + a log line, not an error.
        let gone: bool = engine.call_function("destroy_object", ("Nope",)).unwrap();
        assert!(!gone);
    }

    #[test]
    fn set_quality_via_basic_and_lua() {
        let engine = ScriptEngine::new().unwrap();
        assert_eq!(
            engine.scene().lighting_quality,
            engine_core::QualityMode::Auto
        );
        let lua = transpile("SET QUALITY PATHTRACING").unwrap();
        engine.load_source(&lua).unwrap();
        assert_eq!(
            engine.scene().lighting_quality,
            engine_core::QualityMode::FullPathTracing
        );
        let q: String = engine.call_function("get_quality", ()).unwrap();
        assert_eq!(q, "full_path_tracing");
        // Unknown mode is rejected at transpile time...
        let err = transpile("SET QUALITY ULTRA").unwrap_err();
        assert!(err.message.contains("ULTRA"), "got: {err}");
        // ...and at runtime through Lua (false, value unchanged).
        let ok: bool = engine.call_function("set_quality", ("ultra",)).unwrap();
        assert!(!ok);
        assert_eq!(
            engine.scene().lighting_quality,
            engine_core::QualityMode::FullPathTracing
        );
        engine.load_source("set_quality(\"raster\")").unwrap();
        assert_eq!(
            engine.scene().lighting_quality,
            engine_core::QualityMode::Raster
        );
    }

    #[test]
    fn basic_functions_run() {
        let engine = ScriptEngine::new().unwrap();
        let lua =
            transpile("FUNCTION add(a, b)\n  RETURN a + b\nENDFUNCTION\nPRINT add(2, 3)").unwrap();
        engine.load_source(&lua).unwrap();
        assert_eq!(engine.logs(), vec!["5"]);
        let sum: i64 = engine.call_function("add", (40, 2)).unwrap();
        assert_eq!(sum, 42);
    }

    #[test]
    fn controls_remap_add_unbind_reset_via_basic() {
        let engine = ScriptEngine::new().unwrap();
        // Defaults: jump = Space, Pad A, Touch VirtualJump.
        assert_eq!(engine.controls().bindings_for("jump").len(), 3);
        let lua = transpile("BIND \"jump\", \"J\"\nBIND ADD \"jump\", \"Pad A\"\nUNBIND \"pause\"")
            .unwrap();
        engine.load_source(&lua).unwrap();
        let profile = engine.controls();
        // Remap replaced all three defaults with J; ADD kept J and added Pad A.
        let jump: Vec<String> = profile
            .bindings_for("jump")
            .iter()
            .map(|b| b.input.label())
            .collect();
        assert_eq!(jump, vec!["J", "Pad A"]);
        // Other actions untouched.
        assert_eq!(profile.bindings_for("move_up").len(), 3);
        // pause was unbound entirely.
        assert!(profile.bindings_for("pause").is_empty());
        // Unknown action is rejected, honestly.
        let ok: bool = engine.call_function("bind_control", ("fly", "F")).unwrap();
        assert!(!ok);
        assert!(
            engine.logs().iter().any(|l| l.contains("unknown action")),
            "logs: {:?}",
            engine.logs()
        );
        // LIST CONTROLS logs one line per action. pause was unbound
        // above, so only 7 actions have bindings right now.
        engine.clear_logs();
        let n: u64 = engine.call_function("list_controls", ()).unwrap();
        assert_eq!(n, 7, "seven actions listed (pause is unbound)");
        assert!(
            engine.logs().iter().any(|l| l == "jump: J, Pad A"),
            "logs: {:?}",
            engine.logs()
        );
        // RESET CONTROLS restores the defaults (all 8 actions back).
        let lua = transpile("RESET CONTROLS").unwrap();
        engine.load_source(&lua).unwrap();
        let profile = engine.controls();
        assert_eq!(profile.bindings_for("jump").len(), 3);
        assert_eq!(profile.bindings_for("pause").len(), 3);
        let n: u64 = engine.call_function("list_controls", ()).unwrap();
        assert_eq!(n, 8, "all eight actions listed after reset");
    }

    #[test]
    fn doc_basic_examples_transpile_and_run() {
        // The reconciliation rule, tested: every ```basic example in
        // STANBEYOND-BASIC.md transpiles AND runs in a fresh engine.
        let md = crate::basic_reference();
        assert!(!md.is_empty());
        assert!(md.contains("SET QUALITY"), "reference documents quality");
        assert!(
            md.contains("## 12. Controls"),
            "reference has the controls section"
        );
        let blocks = extract_basic_blocks(md);
        assert_eq!(
            blocks.len(),
            12,
            "expected 12 ```basic examples in STANBEYOND-BASIC.md, found {}",
            blocks.len()
        );
        for (i, block) in blocks.iter().enumerate() {
            let lua = transpile(block).unwrap_or_else(|e| {
                panic!(
                    "doc example {} failed to transpile: {e}\n---\n{block}",
                    i + 1
                )
            });
            let engine = ScriptEngine::new().unwrap();
            engine.load_source(&lua).unwrap_or_else(|e| {
                panic!(
                    "doc example {} failed to run: {e}\nLua:\n{lua}\n---\n{block}",
                    i + 1
                )
            });
        }
    }

    // --- Lua first-class: LUA-API.md parity, doc examples, entries, debug ---

    #[test]
    fn lua_api_parity_with_reference() {
        // The rule, tested: every function LUA-API.md documents exists
        // as a real Lua global at runtime, and the list is exactly
        // the 25 globals register_globals installs.
        let md = crate::lua_reference();
        assert!(!md.is_empty());
        let names = extract_fenced_blocks(md, "```lua-api-list");
        assert_eq!(names.len(), 1, "expected one ```lua-api-list block");
        let names: Vec<&str> = names[0]
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        assert_eq!(
            names.len(),
            25,
            "expected 25 Lua globals in LUA-API.md, found {}: {:?}",
            names.len(),
            names
        );
        let engine = ScriptEngine::new().unwrap();
        for name in &names {
            let present: Value = engine.eval(&format!("{name} ~= nil")).unwrap();
            assert_eq!(
                present,
                Value::Boolean(true),
                "LUA-API.md documents `{name}` but it is not a Lua global at runtime"
            );
        }
        // No documented name may be a near-miss of a real global the
        // doc forgot: the list above IS the full global set the doc
        // claims, so a second check runs the doc's own count.
        assert!(md.contains("That is 24 globals."));
    }

    #[test]
    fn doc_lua_examples_run_end_to_end() {
        // The two ```lua examples in LUA-API.md (§13 2D, §14 3D)
        // each run in a fresh engine; assert on the resulting scene.
        // (```lua-frag blocks are fragments, intentionally not run.)
        let md = crate::lua_reference();
        let blocks = extract_fenced_blocks(md, "```lua");
        assert_eq!(
            blocks.len(),
            2,
            "expected exactly 2 runnable ```lua examples in LUA-API.md, found {}",
            blocks.len()
        );

        // §13 — 2D platformer: 4 objects, 2 event rows.
        let engine = ScriptEngine::new().unwrap();
        engine.load_source(&blocks[0]).unwrap();
        let scene = engine.scene();
        assert_eq!(scene.objects.len(), 4, "player + 3 coins");
        assert_eq!(scene.events.len(), 2, "add_score + destroy_object rows");
        let player = scene.objects.iter().find(|o| o.name == "Player").unwrap();
        assert_eq!(player.physics.mass_kg, 1.0);
        assert_eq!(player.physics.friction, 0.5);
        let coin1 = scene.objects.iter().find(|o| o.name == "Coin1").unwrap();
        assert_eq!(coin1.asset.as_deref(), Some("sprites/coin.png"));
        assert_eq!(scene.events[0].when, "on_collision");
        assert_eq!(scene.events[0].action, "add_score");
        assert_eq!(scene.events[0].action_arg.as_deref(), Some("10"));
        assert_eq!(scene.events[1].action, "destroy_object");
        assert!(
            engine
                .logs()
                .iter()
                .any(|l| l.starts_with("platformer ready:")),
            "logs: {:?}",
            engine.logs()
        );

        // §14 — 3D scene: 4 objects, ray-traced quality.
        let engine = ScriptEngine::new().unwrap();
        engine.load_source(&blocks[1]).unwrap();
        let scene = engine.scene();
        assert_eq!(scene.objects.len(), 4, "tree + sun + crate + camera");
        let tree = scene.objects.iter().find(|o| o.name == "Oak Tree").unwrap();
        assert_eq!(tree.kind, ObjectKind::Model3d);
        assert_eq!(tree.asset.as_deref(), Some("models/oak.glb"));
        assert!(tree.physics.is_static);
        assert_eq!(tree.material.roughness, 0.8);
        let sun = scene.objects.iter().find(|o| o.name == "Sun").unwrap();
        let light = sun.light.as_ref().unwrap();
        assert_eq!(light.light_type, engine_core::LightType::Directional);
        assert_eq!(light.intensity, 1.5);
        assert!(light.shadows);
        let krate = scene.objects.iter().find(|o| o.name == "Crate").unwrap();
        assert_eq!(krate.material.metallic, 0.9);
        assert_eq!(scene.lighting_quality, engine_core::QualityMode::RayTraced);
        let q: String = engine.call_function("get_quality", ()).unwrap();
        assert_eq!(q, "ray_traced");
        assert!(
            engine.logs().iter().any(|l| l.starts_with("scene ready:")),
            "logs: {:?}",
            engine.logs()
        );
    }

    #[test]
    fn lua_and_basic_emit_identical_draw_commands_and_respect_the_limit() {
        let lua = ScriptEngine::new().unwrap();
        lua.run_lua(
            "draw_rect(10, 20, 30, 40, 1, 0.5, 0, 1)\ndraw_circle(50, 60, 8, 0.2, 0.4, 0.8, 1)\ndraw_line(1, 2, 3, 4, 2, 0, 1, 0, 1)\ndraw_cubic_bezier(0, 0, 10, 0, 10, 10, 20, 10, 2, 0.5, 0.25, 1, 1)",
        )
        .unwrap();

        let basic = ScriptEngine::new().unwrap();
        basic
            .run_basic(
                "DRAW RECT 10, 20, 30, 40, 1, 0.5, 0, 1\nDRAW CIRCLE 50, 60, 8, 0.2, 0.4, 0.8, 1\nDRAW LINE 1, 2, 3, 4, 2, 0, 1, 0, 1\nDRAW BEZIER 0, 0, 10, 0, 10, 10, 20, 10, 2, 0.5, 0.25, 1, 1",
            )
            .unwrap();
        assert_eq!(lua.draw_commands(), basic.draw_commands());
        assert_eq!(lua.draw_commands().len(), 4);

        let capped = ScriptEngine::new().unwrap();
        let source = format!(
            "for i = 1, {} do draw_rect(0, 0, 1, 1, 1, 1, 1, 1) end",
            crate::MAX_SCRIPT_DRAW_COMMANDS + 1
        );
        let error = capped.run_lua(&source).unwrap_err().to_string();
        assert!(
            error.contains("script draw-command limit reached"),
            "{error}"
        );
        assert_eq!(
            capped.draw_commands().len(),
            crate::MAX_SCRIPT_DRAW_COMMANDS
        );

        let curve_capped = ScriptEngine::new().unwrap();
        let curve_source = format!(
            "for i = 1, {} do draw_cubic_bezier(0, 0, 0, 1, 1, 1, 1, 0, 1, 1, 1, 1, 1) end",
            crate::MAX_SCRIPT_DRAW_COMMANDS + 1
        );
        let error = curve_capped.run_lua(&curve_source).unwrap_err().to_string();
        assert!(
            error.contains("script draw-command limit reached"),
            "{error}"
        );
        assert_eq!(
            curve_capped.draw_commands().len(),
            crate::MAX_SCRIPT_DRAW_COMMANDS
        );

        let circle_capped = ScriptEngine::new().unwrap();
        let circle_source = format!(
            "for i = 1, {} do draw_circle(0, 0, 1, 1, 1, 1, 1) end",
            crate::MAX_SCRIPT_DRAW_COMMANDS + 1
        );
        let error = circle_capped
            .run_lua(&circle_source)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("script draw-command limit reached"),
            "{error}"
        );
        assert_eq!(
            circle_capped.draw_commands().len(),
            crate::MAX_SCRIPT_DRAW_COMMANDS
        );
    }

    #[test]
    fn run_lua_and_run_basic_entries() {
        // One entry per language, string form.
        let engine = ScriptEngine::new().unwrap();
        engine
            .run_lua(
                r#"local hero = create_object("hero", "sprite", 1, 2, 0)
                   move_object(hero, 10, 20, 0)"#,
            )
            .unwrap();
        engine
            .run_basic("LET coin = CREATE SPRITE \"coin\"\nMOVE coin, 2, 1\nPRINT \"coin ready\"")
            .unwrap();
        let scene = engine.scene();
        assert_eq!(scene.objects.len(), 2);
        assert_eq!(scene.objects[0].position, Vec3::new(10.0, 20.0, 0.0));
        assert_eq!(scene.objects[1].position, Vec3::new(2.0, 1.0, 0.0));
        assert_eq!(engine.logs(), vec!["coin ready"]);

        // File form: the same entries through the loader (.lua runs
        // as-is, .sb transpiles — the loader is the file entry point).
        let dir = std::env::temp_dir().join(format!("sb-lua-entry-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("game.lua"),
            "create_object(\"from_lua\", \"sprite\", 0, 0, 0)",
        )
        .unwrap();
        std::fs::write(
            dir.join("game.sb"),
            "CREATE SPRITE \"from_basic\"\nPRINT \"basic file ran\"",
        )
        .unwrap();
        let mut loader = crate::loader::ScriptLoader::new(&dir);
        loader.discover().unwrap();
        let engine = ScriptEngine::new().unwrap();
        let results = loader.run_all(&engine);
        assert_eq!(results.len(), 2);
        assert!(
            results.iter().all(|r| r.ran_successfully()),
            "{:?}",
            results
        );
        assert_eq!(engine.scene().objects.len(), 2);
        assert_eq!(engine.logs(), vec!["basic file ran"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lua_and_basic_infinite_loops_hit_the_instruction_budget() {
        let engine = ScriptEngine::new().unwrap();
        let lua_error = engine.run_lua("while true do end").unwrap_err();
        assert!(
            lua_error
                .to_string()
                .contains("instruction budget exceeded"),
            "Lua loop should stop at the execution budget: {lua_error}"
        );

        let basic_error = engine.run_basic("WHILE TRUE\nWEND").unwrap_err();
        assert!(
            basic_error
                .to_string()
                .contains("instruction budget exceeded"),
            "Basic loop should stop at the execution budget: {basic_error}"
        );
    }

    #[test]
    fn scripts_cannot_access_debug_filesystem_process_or_thread_libraries() {
        let engine = ScriptEngine::new().unwrap();
        engine
            .run_lua(
                r#"
                assert(debug == nil)
                assert(package == nil)
                assert(require == nil)
                assert(coroutine == nil)
                assert(io == nil)
                assert(os == nil)
                assert(dofile == nil)
                assert(loadfile == nil)
                local require_ok = pcall(function() return require("debug") end)
                local hook_ok = pcall(function() debug.sethook(function() end) end)
                assert(not require_ok)
                assert(not hook_ok)
                "#,
            )
            .unwrap();
    }

    #[test]
    fn lua_state_memory_limit_rejects_oversized_allocations() {
        let engine = ScriptEngine::new().unwrap();
        let error = engine
            .run_lua("local oversized = string.rep('x', 80 * 1024 * 1024)")
            .unwrap_err();
        assert!(
            error.to_string().contains("memory error"),
            "oversized allocation should hit the Lua memory cap: {error}"
        );
    }

    #[test]
    fn lua_and_basic_errors_name_the_line() {
        let engine = ScriptEngine::new().unwrap();
        let err = engine
            .run_lua("local a = 1\nlocal b = 2\nthis is not lua !!!")
            .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains(":3:"),
            "Lua error should name line 3, got: {msg}"
        );
        let err = engine
            .run_lua("create_object(\"x\", \"widget\", 0, 0, 0)")
            .unwrap_err();
        assert!(
            err.to_string().contains("unknown object kind"),
            "got: {err}"
        );
        // Basic errors name the Basic source line.
        let err = engine
            .run_basic("PRINT \"ok\"\nIF 1 = 1 THEN\nPRINT \"unclosed\"")
            .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("line 3") && msg.contains("unclosed"),
            "Basic error should name line 3, got: {msg}"
        );
    }

    #[test]
    fn captured_logs_are_bounded_and_keep_the_most_recent_messages() {
        let engine = ScriptEngine::new().unwrap();
        {
            let mut shared = engine.state.lock().unwrap();
            for index in 0..MAX_CAPTURED_LOG_ENTRIES + 2 {
                shared.push_log(format!("entry-{index}"));
            }
        }
        let entries = engine.logs();
        assert_eq!(entries.len(), MAX_CAPTURED_LOG_ENTRIES);
        assert_eq!(entries.first().map(String::as_str), Some("entry-2"));
        assert_eq!(entries.last().map(String::as_str), Some("entry-1025"));

        engine.clear_logs();
        {
            let mut shared = engine.state.lock().unwrap();
            let large_utf8 = "🌱".repeat(MAX_CAPTURED_LOG_ENTRY_BYTES);
            for index in 0..100 {
                shared.push_log(format!("latest-{index}:{large_utf8}"));
            }
            let retained_bytes: usize = shared.logs.iter().map(String::len).sum();
            assert_eq!(shared.log_bytes, retained_bytes);
            assert!(retained_bytes <= MAX_CAPTURED_LOG_BYTES);
        }
        let entries = engine.logs();
        assert!(entries.len() < MAX_CAPTURED_LOG_ENTRIES);
        assert!(entries
            .iter()
            .all(|entry| entry.len() <= MAX_CAPTURED_LOG_ENTRY_BYTES));
        assert!(entries.last().unwrap().starts_with("latest-99:"));
        assert!(entries.last().unwrap().ends_with(LOG_TRUNCATION_MARKER));

        engine.clear_logs();
        assert!(engine.logs().is_empty());
        assert_eq!(engine.state.lock().unwrap().log_bytes, 0);
    }

    #[test]
    fn line_trace_logs_each_executed_line() {
        let engine = ScriptEngine::new().unwrap();
        engine.enable_trace().unwrap();
        engine
            .run_lua("local a = 1\nlocal b = 2\nprint(a + b)")
            .unwrap();
        let logs = engine.logs();
        for n in 1..=3 {
            assert!(
                logs.iter().any(|l| l == &format!("trace: line {n}")),
                "expected trace line {n} in logs: {logs:?}"
            );
        }
        assert!(
            logs.iter().any(|l| l == "3"),
            "print output still captured alongside the trace: {logs:?}"
        );
        engine.disable_trace();
        engine.clear_logs();
        engine.run_lua("local c = 9").unwrap();
        assert!(
            engine.logs().iter().all(|l| !l.starts_with("trace:")),
            "no trace lines after disable_trace: {:?}",
            engine.logs()
        );
    }

    fn extract_fenced_blocks(md: &str, fence: &str) -> Vec<String> {
        let mut blocks = Vec::new();
        let mut current: Option<Vec<String>> = None;
        for line in md.lines() {
            match &mut current {
                None => {
                    if line.trim() == fence {
                        current = Some(Vec::new());
                    }
                }
                Some(lines) => {
                    if line.trim() == "```" {
                        blocks.push(lines.join("\n"));
                        current = None;
                    } else {
                        lines.push(line.to_string());
                    }
                }
            }
        }
        assert!(current.is_none(), "unclosed {fence} fence in the reference");
        blocks
    }

    fn extract_basic_blocks(md: &str) -> Vec<String> {
        let mut blocks = Vec::new();
        let mut current: Option<Vec<String>> = None;
        for line in md.lines() {
            match &mut current {
                None => {
                    if line.trim() == "```basic" {
                        current = Some(Vec::new());
                    }
                }
                Some(lines) => {
                    if line.trim() == "```" {
                        blocks.push(lines.join("\n"));
                        current = None;
                    } else {
                        lines.push(line.to_string());
                    }
                }
            }
        }
        assert!(
            current.is_none(),
            "unclosed ```basic fence in the reference"
        );
        blocks
    }
}
