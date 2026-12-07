//! Sandboxed WASI plugins (wasmtime 51, Apache-2.0; WASI preview 1
//! via wasmtime-wasi 51, Apache-2.0).
//!
//! One `.wasm` binary runs on Windows and Linux as a sandboxed
//! plugin — NOT inside an HTML export: there the engine itself is
//! the wasm module, so there is no wasmtime host to run a plugin in
//! (see `crate::ScriptError::WasmUnavailable`). No trust warning
//! because a plugin can only do what the host explicitly offers:
//!
//! * the `env` host functions below (same engine API as Lua, where
//!   the Wasm boundary allows: object indices instead of string ids,
//!   typed property setters/getters instead of one dynamic call);
//! * WASI preview 1 (`wasi_snapshot_preview1`): stdio (inherited
//!   stdout/stderr) and clocks. **No filesystem, no network, no
//!   environment variables, no preopened directories** — the WASI
//!   context is built with nothing preopened, so `path_open` and
//!   friends fail inside the sandbox. That is the sandbox, not a
//!   bug.
//! * fuel metering: every plugin call gets a fixed fuel budget
//!   ([`DEFAULT_FUEL`]); an infinite loop traps with "all fuel
//!   consumed" instead of hanging the engine.
//!
//! What Wasm plugins CAN do in v0.1 (tested): create/move objects,
//! set/get properties, read the object count, log to the engine log,
//! use WASI `fd_write` to stdout/stderr, run `on_start` on load and
//! be re-instantiated on hot-reload.
//!
//! What they CANNOT do in v0.1 (not claimed, not tested): touch the
//! filesystem or network, read environment variables, access the
//! renderer/physics directly, register event rows, or call back into
//! Lua. WASI preview 2 (component model) is not wired up —
//! `wasmtime_wasi::p2` needs a component-model linker, while v0.1
//! uses the core linker; p2 is the planned upgrade path. There is
//! also no per-plugin permission system yet: every plugin gets the
//! same `env` API.
//!
//! Guest contract: a plugin must export a linear memory named
//! `"memory"`. It may export `on_start()` (no args, no results),
//! called on load and on every hot-reload. Any other exported
//! `() -> ()` function can be called with
//! [`ScriptEngine::call_wasm`](crate::ScriptEngine::call_wasm).
//!
//! Host (`env`) functions — strings are `(ptr, len)` into the
//! guest's memory; object handles are 0-based indices into the
//! scene's object list (`-1` = unknown object/kind). A bad string
//! pointer, an out-of-bounds read, or invalid UTF-8 returns the
//! call's failure sentinel (never a trap):
//! ```text
//! create_object(name_ptr, name_len, kind_ptr, kind_len, x, y, z) -> i32
//! move_object(index, x, y, z) -> i32                       (1 ok, 0 unknown)
//! set_property_number(index, key_ptr, key_len, value) -> i32
//! set_property_bool(index, key_ptr, key_len, value) -> i32
//! set_property_string(index, key_ptr, key_len, val_ptr, val_len) -> i32
//! get_property_number(index, key_ptr, key_len) -> f64      (NaN if missing)
//! get_property_bool(index, key_ptr, key_len) -> i32        (1/0, -1 if missing)
//! get_property_string(index, key_ptr, key_len, buf_ptr, buf_cap) -> i32
//!     (bytes written, -1 if missing/not text, -2 if buffer too small)
//! object_count() -> i32
//! log(ptr, len)
//! ```

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use wasmtime::{
    AsContext, AsContextMut, Caller, Config, Engine, Extern, Instance, Linker, Memory, Module,
    Store,
};
use wasmtime_wasi::p1::{self, WasiP1Ctx};
use wasmtime_wasi::WasiCtxBuilder;

use crate::engine::{
    apply_property_value, finite_vec3, parse_kind, read_property_value, PropValue, Shared,
};
use crate::ScriptError;
#[cfg(test)]
use engine_core::Vec3;
use engine_core::{GameObject, Light, ObjectKind};

/// Fuel budget per plugin call (load/`on_start`/each `call_wasm`).
/// Generous for a mod's startup code; an infinite loop still traps
/// instead of hanging the engine.
pub const DEFAULT_FUEL: u64 = 200_000_000;
/// Maximum guest-provided string accepted by a host function.
const MAX_GUEST_STRING_BYTES: usize = 64 * 1024;

/// Per-plugin store state: the shared scene (same `Arc` the Lua
/// engine holds) plus the plugin's own WASI preview-1 context.
pub struct WasmHost {
    scene: Arc<Mutex<Shared>>,
    wasi: WasiP1Ctx,
}

/// One loaded plugin: its store (with its own WASI context) and its
/// instance. The store must stay with the instance.
struct WasmPlugin {
    store: Store<WasmHost>,
    instance: Instance,
}

/// The Wasm runtime: one wasmtime engine + linker (with the `env`
/// host functions and WASI preview 1), plus the loaded plugins by
/// name. Built once per [`ScriptEngine`](crate::ScriptEngine);
/// plugins share that engine's scene.
pub struct WasmEngine {
    engine: Engine,
    linker: Linker<WasmHost>,
    plugins: HashMap<String, WasmPlugin>,
    fuel: u64,
    /// The shared scene Arc (same one the Lua engine holds), so
    /// `load()` can mint a new store per plugin.
    scene: Arc<Mutex<Shared>>,
}

impl WasmEngine {
    /// Build the runtime for the given shared scene state.
    /// (Crate-internal: users get a `WasmEngine` via `ScriptEngine`.)
    pub(crate) fn new(scene: Arc<Mutex<Shared>>) -> Result<Self, ScriptError> {
        Self::with_fuel(scene, DEFAULT_FUEL)
    }

    /// Like [`new`](Self::new) with an explicit per-call fuel budget
    /// (tests use a small budget so a runaway loop traps fast).
    pub(crate) fn with_fuel(scene: Arc<Mutex<Shared>>, fuel: u64) -> Result<Self, ScriptError> {
        let mut config = Config::new();
        config.consume_fuel(true);
        let engine = Engine::new(&config)?;
        let mut linker: Linker<WasmHost> = Linker::new(&engine);
        p1::add_to_linker_sync(&mut linker, |host: &mut WasmHost| &mut host.wasi)?;
        register_env_functions(&mut linker)?;
        Ok(Self {
            engine,
            linker,
            plugins: HashMap::new(),
            fuel,
            scene,
        })
    }

    /// Names of the loaded plugins.
    pub fn plugin_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.plugins.keys().cloned().collect();
        names.sort();
        names
    }

    /// Instantiate a plugin from bytes under `name` (replacing any
    /// plugin of the same name) and run its exported `on_start` if
    /// it has one. The module must export a memory named `"memory"`.
    pub fn load(&mut self, name: &str, bytes: &[u8]) -> Result<(), ScriptError> {
        let module = Module::new(&self.engine, bytes)?;
        let wasi = WasiCtxBuilder::new()
            .inherit_stdout()
            .inherit_stderr()
            .build_p1();
        let mut store = Store::new(
            &self.engine,
            WasmHost {
                scene: self.scene_handle(),
                wasi,
            },
        );
        store.set_fuel(self.fuel)?;
        let instance = self.linker.instantiate(&mut store, &module)?;
        // Call on_start if the module exports it as () -> ().
        if instance.get_export(&mut store, "on_start").is_some() {
            store.set_fuel(self.fuel)?;
            let func = instance.get_typed_func::<(), ()>(&mut store, "on_start")?;
            func.call(&mut store, ())?;
        }
        self.plugins
            .insert(name.to_string(), WasmPlugin { store, instance });
        Ok(())
    }

    /// Call a no-argument exported function of a loaded plugin.
    pub fn call(&mut self, module: &str, func: &str) -> Result<(), ScriptError> {
        let plugin = self
            .plugins
            .get_mut(module)
            .ok_or_else(|| ScriptError::WasmPluginNotFound(module.to_string()))?;
        plugin.store.set_fuel(self.fuel)?;
        let f = plugin
            .instance
            .get_typed_func::<(), ()>(&mut plugin.store, func)?;
        f.call(&mut plugin.store, ())?;
        Ok(())
    }

    fn scene_handle(&self) -> Arc<Mutex<Shared>> {
        self.scene.clone()
    }
}

// ---------------------------------------------------------------------
// Host (`env`) functions
// ---------------------------------------------------------------------

fn guest_memory(caller: &mut Caller<'_, WasmHost>) -> Option<Memory> {
    match caller.get_export("memory") {
        Some(Extern::Memory(m)) => Some(m),
        _ => None,
    }
}

/// Read a `(ptr, len)` UTF-8 string from guest memory.
/// `None` on a bad pointer, out-of-bounds read, or invalid UTF-8 —
/// host functions turn that into their failure sentinel, never a trap.
fn read_guest_str(caller: &mut Caller<'_, WasmHost>, ptr: i32, len: i32) -> Option<String> {
    if ptr < 0 || len < 0 {
        return None;
    }
    let memory = guest_memory(caller)?;
    let ptr = ptr as usize;
    let len = len as usize;
    let end = ptr.checked_add(len)?;
    if len > MAX_GUEST_STRING_BYTES || end > memory.data_size(caller.as_context()) {
        return None;
    }
    let mut buf = vec![0u8; len];
    memory.read(caller.as_context(), ptr, &mut buf).ok()?;
    String::from_utf8(buf).ok()
}

fn write_guest_bytes(caller: &mut Caller<'_, WasmHost>, ptr: i32, bytes: &[u8]) -> bool {
    if ptr < 0 {
        return false;
    }
    let Some(memory) = guest_memory(caller) else {
        return false;
    };
    memory
        .write(caller.as_context_mut(), ptr as usize, bytes)
        .is_ok()
}

/// Create an object the same way Lua's `create_object` does.
/// Returns the 0-based object index, or -1 for an unknown kind, invalid coordinates, or exhausted IDs.
fn host_create_object(
    shared: &Arc<Mutex<Shared>>,
    name: &str,
    kind: &str,
    x: f64,
    y: f64,
    z: f64,
) -> i32 {
    let kind = match parse_kind(kind) {
        Ok(k) => k,
        Err(_) => return -1,
    };
    let Some(position) = finite_vec3(x, y, z) else {
        return -1;
    };
    let mut s = shared.lock().unwrap();
    let Some(id) = s.allocate_object_id() else {
        return -1;
    };
    let mut obj = GameObject::sprite_2d(&id, name, "");
    obj.kind = kind;
    obj.asset = None;
    obj.position = position;
    if kind == ObjectKind::Sprite2d {
        obj.position.z = 0.0;
    }
    if kind == ObjectKind::Light {
        obj.light = Some(Light::point(1.0, 10.0));
    }
    s.scene.objects.push(obj);
    (s.scene.objects.len() - 1) as i32
}

fn host_move_object(shared: &Arc<Mutex<Shared>>, index: i32, x: f64, y: f64, z: f64) -> i32 {
    let Some(position) = finite_vec3(x, y, z) else {
        return 0;
    };
    let mut s = shared.lock().unwrap();
    match s.scene.objects.get_mut(index as usize) {
        Some(obj) => {
            obj.position = position;
            1
        }
        None => 0,
    }
}

fn register_env_functions(linker: &mut Linker<WasmHost>) -> Result<(), ScriptError> {
    linker.func_wrap(
        "env",
        "create_object",
        |mut caller: Caller<'_, WasmHost>,
         name_ptr: i32,
         name_len: i32,
         kind_ptr: i32,
         kind_len: i32,
         x: f64,
         y: f64,
         z: f64|
         -> i32 {
            let Some(name) = read_guest_str(&mut caller, name_ptr, name_len) else {
                return -1;
            };
            let Some(kind) = read_guest_str(&mut caller, kind_ptr, kind_len) else {
                return -1;
            };
            let scene = caller.data().scene.clone();
            host_create_object(&scene, &name, &kind, x, y, z)
        },
    )?;

    linker.func_wrap(
        "env",
        "move_object",
        |caller: Caller<'_, WasmHost>, index: i32, x: f64, y: f64, z: f64| -> i32 {
            host_move_object(&caller.data().scene, index, x, y, z)
        },
    )?;

    linker.func_wrap(
        "env",
        "set_property_number",
        |mut caller: Caller<'_, WasmHost>,
         index: i32,
         key_ptr: i32,
         key_len: i32,
         value: f64|
         -> i32 {
            let Some(key) = read_guest_str(&mut caller, key_ptr, key_len) else {
                return 0;
            };
            let mut s = caller.data().scene.lock().unwrap();
            match s.scene.objects.get_mut(index as usize) {
                Some(obj) => apply_property_value(obj, &key, &PropValue::Number(value)) as i32,
                None => 0,
            }
        },
    )?;

    linker.func_wrap(
        "env",
        "set_property_bool",
        |mut caller: Caller<'_, WasmHost>,
         index: i32,
         key_ptr: i32,
         key_len: i32,
         value: i32|
         -> i32 {
            let Some(key) = read_guest_str(&mut caller, key_ptr, key_len) else {
                return 0;
            };
            let mut s = caller.data().scene.lock().unwrap();
            match s.scene.objects.get_mut(index as usize) {
                Some(obj) => apply_property_value(obj, &key, &PropValue::Bool(value != 0)) as i32,
                None => 0,
            }
        },
    )?;

    linker.func_wrap(
        "env",
        "set_property_string",
        |mut caller: Caller<'_, WasmHost>,
         index: i32,
         key_ptr: i32,
         key_len: i32,
         val_ptr: i32,
         val_len: i32|
         -> i32 {
            let Some(key) = read_guest_str(&mut caller, key_ptr, key_len) else {
                return 0;
            };
            let Some(value) = read_guest_str(&mut caller, val_ptr, val_len) else {
                return 0;
            };
            let mut s = caller.data().scene.lock().unwrap();
            match s.scene.objects.get_mut(index as usize) {
                Some(obj) => apply_property_value(obj, &key, &PropValue::Text(value)) as i32,
                None => 0,
            }
        },
    )?;

    linker.func_wrap(
        "env",
        "get_property_number",
        |mut caller: Caller<'_, WasmHost>, index: i32, key_ptr: i32, key_len: i32| -> f64 {
            let Some(key) = read_guest_str(&mut caller, key_ptr, key_len) else {
                return f64::NAN;
            };
            let s = caller.data().scene.lock().unwrap();
            match s.scene.objects.get(index as usize) {
                Some(obj) => match read_property_value(obj, &key) {
                    Some(PropValue::Number(n)) => n,
                    _ => f64::NAN,
                },
                None => f64::NAN,
            }
        },
    )?;

    linker.func_wrap(
        "env",
        "get_property_bool",
        |mut caller: Caller<'_, WasmHost>, index: i32, key_ptr: i32, key_len: i32| -> i32 {
            let Some(key) = read_guest_str(&mut caller, key_ptr, key_len) else {
                return -1;
            };
            let s = caller.data().scene.lock().unwrap();
            match s.scene.objects.get(index as usize) {
                Some(obj) => match read_property_value(obj, &key) {
                    Some(PropValue::Bool(b)) => b as i32,
                    _ => -1,
                },
                None => -1,
            }
        },
    )?;

    linker.func_wrap(
        "env",
        "get_property_string",
        |mut caller: Caller<'_, WasmHost>,
         index: i32,
         key_ptr: i32,
         key_len: i32,
         buf_ptr: i32,
         buf_cap: i32|
         -> i32 {
            let Some(key) = read_guest_str(&mut caller, key_ptr, key_len) else {
                return -1;
            };
            let text = {
                let s = caller.data().scene.lock().unwrap();
                match s.scene.objects.get(index as usize) {
                    Some(obj) => match read_property_value(obj, &key) {
                        Some(PropValue::Text(t)) => Some(t),
                        _ => None,
                    },
                    None => None,
                }
            };
            let Some(text) = text else {
                return -1;
            };
            if (text.len() as i32) > buf_cap {
                return -2;
            }
            let bytes = text.as_bytes().to_vec();
            if !write_guest_bytes(&mut caller, buf_ptr, &bytes) {
                return -1;
            }
            bytes.len() as i32
        },
    )?;

    linker.func_wrap(
        "env",
        "object_count",
        |caller: Caller<'_, WasmHost>| -> i32 {
            caller.data().scene.lock().unwrap().scene.objects.len() as i32
        },
    )?;

    linker.func_wrap(
        "env",
        "log",
        |mut caller: Caller<'_, WasmHost>, ptr: i32, len: i32| {
            if let Some(msg) = read_guest_str(&mut caller, ptr, len) {
                caller.data().scene.lock().unwrap().push_log(msg);
            }
        },
    )?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Shared;
    use crate::ScriptEngine;

    fn wasm_bytes(wat: &str) -> Vec<u8> {
        wat::parse_str(wat).expect("test WAT must parse")
    }

    fn test_engine() -> ScriptEngine {
        ScriptEngine::new().unwrap()
    }

    const DEMO_WAT: &str = r#"
(module
  (import "env" "create_object" (func $create_object (param i32 i32 i32 i32 f64 f64 f64) (result i32)))
  (import "env" "move_object" (func $move_object (param i32 f64 f64 f64) (result i32)))
  (import "env" "set_property_number" (func $set_property_number (param i32 i32 i32 f64) (result i32)))
  (import "env" "get_property_number" (func $get_property_number (param i32 i32 i32) (result f64)))
  (import "env" "log" (func $log (param i32 i32)))
  (memory (export "memory") 1)
  (data (i32.const 0) "hero")
  (data (i32.const 8) "sprite")
  (data (i32.const 16) "wasm created hero")
  (data (i32.const 40) "scale_x")
  (data (i32.const 48) "scale ok")
  (func (export "on_start")
    (local $hero i32)
    (local.set $hero (call $create_object (i32.const 0) (i32.const 4) (i32.const 8) (i32.const 6)
      (f64.const 1) (f64.const 2) (f64.const 0)))
    (drop (call $move_object (local.get $hero) (f64.const 10) (f64.const 20) (f64.const 0)))
    (call $log (i32.const 16) (i32.const 17))
    (drop (call $set_property_number (local.get $hero) (i32.const 40) (i32.const 7) (f64.const 2.5)))
    (if (f64.eq (call $get_property_number (local.get $hero) (i32.const 40) (i32.const 7)) (f64.const 2.5))
      (then (call $log (i32.const 48) (i32.const 8))))
  )
)
"#;

    #[test]
    fn wasm_plugin_creates_and_moves_object_on_shared_scene() {
        let engine = test_engine();
        // A Lua-created object first: Wasm must see the same scene.
        engine
            .load_source(r#"create_object("coin", "sprite", 2, 1, 0)"#)
            .unwrap();
        engine.load_wasm("demo", &wasm_bytes(DEMO_WAT)).unwrap();

        let scene = engine.scene();
        assert_eq!(
            scene.objects.len(),
            2,
            "lua coin + wasm hero share one scene"
        );
        assert_eq!(scene.objects[0].name, "coin");
        let hero = &scene.objects[1];
        assert_eq!(hero.name, "hero");
        assert_eq!(hero.position, Vec3::new(10.0, 20.0, 0.0));
        assert_eq!(hero.scale.x, 2.5, "set_property_number round-tripped");
        assert_eq!(
            engine.logs(),
            vec!["wasm created hero", "scale ok"],
            "env.log + get_property_number round-trip both proved"
        );
        assert_eq!(engine.wasm_plugin_names(), vec!["demo"]);
    }

    #[test]
    fn wasm_plugin_can_call_exported_functions() {
        let wat = r#"
(module
  (import "env" "log" (func $log (param i32 i32)))
  (memory (export "memory") 1)
  (data (i32.const 0) "update ran")
  (func (export "on_start"))
  (func (export "update") (call $log (i32.const 0) (i32.const 10)))
)
"#;
        let engine = test_engine();
        engine.load_wasm("ticker", &wasm_bytes(wat)).unwrap();
        assert!(engine.logs().is_empty());
        engine.call_wasm("ticker", "update").unwrap();
        assert_eq!(engine.logs(), vec!["update ran"]);
        assert!(engine.call_wasm("ticker", "no_such_fn").is_err());
        assert!(engine.call_wasm("no_such_plugin", "update").is_err());
    }

    #[test]
    fn wasm_guest_cannot_claim_an_unbounded_string_length() {
        let wat = r#"
(module
  (import "env" "log" (func $log (param i32 i32)))
  (memory (export "memory") 1)
  (func (export "on_start")
    (call $log (i32.const 0) (i32.const 2147483647)))
)
        "#;
        let engine = test_engine();
        engine
            .load_wasm("oversized-string", &wasm_bytes(wat))
            .unwrap();
        assert!(engine.logs().is_empty());
    }

    #[test]
    fn wasm_reload_replaces_plugin_and_reruns_on_start() {
        let engine = test_engine();
        engine.load_wasm("demo", &wasm_bytes(DEMO_WAT)).unwrap();
        assert_eq!(engine.scene().objects.len(), 1);
        // Reload the same name: a second hero is created (on_start
        // re-executes; reload is re-execution, not undo — same as Lua).
        engine.load_wasm("demo", &wasm_bytes(DEMO_WAT)).unwrap();
        assert_eq!(engine.scene().objects.len(), 2);
        assert_eq!(engine.logs().len(), 4);
    }

    #[test]
    fn wasm_wasi_fd_write_works() {
        // WASI preview 1: fd_write to stdout (fd 1) must succeed
        // (errno 0); the guest logs "wasi ok" only on success.
        let wat = r#"
(module
  (import "wasi_snapshot_preview1" "fd_write" (func $fd_write (param i32 i32 i32 i32) (result i32)))
  (import "env" "log" (func $log (param i32 i32)))
  (memory (export "memory") 1)
  (data (i32.const 64) "wasi hello\n")
  (data (i32.const 200) "wasi ok")
  (func (export "on_start")
    (i32.store (i32.const 128) (i32.const 64))
    (i32.store (i32.const 132) (i32.const 11))
    (if (i32.eqz (call $fd_write (i32.const 1) (i32.const 128) (i32.const 1) (i32.const 136)))
      (then (call $log (i32.const 200) (i32.const 7))))
  )
)
"#;
        let engine = test_engine();
        engine.load_wasm("wasi-demo", &wasm_bytes(wat)).unwrap();
        assert_eq!(engine.logs(), vec!["wasi ok"]);
    }

    #[test]
    fn wasm_cannot_open_files() {
        // The WASI context has no preopened directories, so path_open
        // must fail — this is the sandbox boundary, tested.
        let wat = r#"
(module
  (import "wasi_snapshot_preview1" "path_open" (func $path_open (param i32 i32 i32 i32 i32 i64 i64 i32 i32) (result i32)))
  (import "env" "log" (func $log (param i32 i32)))
  (memory (export "memory") 1)
  (data (i32.const 0) "secret.txt")
  (data (i32.const 200) "path_open failed as expected")
  (func (export "on_start")
    ;; dirfd 3 (first preopen, which does not exist), path "secret.txt"
    (if (i32.ne (call $path_open (i32.const 3) (i32.const 0) (i32.const 0) (i32.const 10)
                    (i32.const 0) (i64.const 0) (i64.const 0) (i32.const 0) (i32.const 128)) (i32.const 0))
      (then (call $log (i32.const 200) (i32.const 28))))
  )
)
"#;
        let engine = test_engine();
        engine.load_wasm("no-fs", &wasm_bytes(wat)).unwrap();
        assert_eq!(engine.logs(), vec!["path_open failed as expected"]);
    }

    #[test]
    fn wasm_host_create_object_handles_exhausted_ids() {
        let mut scene = crate::engine::empty_scene();
        scene.objects.push(GameObject::sprite_2d(
            &format!("obj-{}", u64::MAX),
            "existing",
            "",
        ));
        let shared = Arc::new(Mutex::new(Shared {
            scene,
            next_id: None,
            logs: Default::default(),
            log_bytes: 0,
            draw_commands: Vec::new(),
            controls: input::InputMap::default(),
        }));

        assert_eq!(
            host_create_object(&shared, "duplicate", "sprite", 0.0, 0.0, 0.0),
            -1
        );
        let shared = shared.lock().unwrap();
        assert_eq!(shared.scene.objects.len(), 1);
        assert_eq!(shared.scene.objects[0].id, format!("obj-{}", u64::MAX));
    }

    #[test]
    fn wasm_host_rejects_non_finite_or_unrepresentable_coordinates() {
        let shared = Arc::new(Mutex::new(Shared {
            scene: crate::engine::empty_scene(),
            next_id: Some(1),
            logs: Default::default(),
            log_bytes: 0,
            draw_commands: Vec::new(),
            controls: input::InputMap::default(),
        }));

        assert_eq!(
            host_create_object(&shared, "bad-nan", "box", f64::NAN, 0.0, 0.0),
            -1
        );
        assert_eq!(
            host_create_object(&shared, "bad-infinity", "box", 0.0, f64::INFINITY, 0.0),
            -1
        );
        assert_eq!(
            host_create_object(&shared, "bad-range", "box", f64::MAX, 0.0, 0.0),
            -1
        );
        assert!(shared.lock().unwrap().scene.objects.is_empty());

        assert_eq!(
            host_create_object(&shared, "valid", "box", 1.0, 2.0, 3.0),
            0
        );
        let original = Vec3::new(1.0, 2.0, 3.0);
        assert_eq!(
            host_move_object(&shared, 0, f64::NAN, 0.0, 0.0),
            0,
            "invalid move returns the documented failure sentinel"
        );
        assert_eq!(host_move_object(&shared, 0, 0.0, f64::INFINITY, 0.0), 0);
        assert_eq!(
            shared.lock().unwrap().scene.objects[0].position,
            original,
            "failed moves leave the object unchanged"
        );
        assert_eq!(host_move_object(&shared, 0, 4.0, 5.0, 6.0), 1);
        assert_eq!(
            shared.lock().unwrap().scene.objects[0].position,
            Vec3::new(4.0, 5.0, 6.0)
        );
    }

    #[test]
    fn wasm_infinite_loop_traps_on_fuel() {
        let wat = r#"(module (memory (export "memory") 1)
          (func (export "on_start") (loop $l (br $l))))"#;
        let shared = Arc::new(Mutex::new(Shared {
            scene: crate::engine::empty_scene(),
            next_id: Some(1),
            logs: Default::default(),
            log_bytes: 0,
            draw_commands: Vec::new(),
            controls: input::InputMap::default(),
        }));
        let mut wasm = WasmEngine::with_fuel(shared, 10_000).unwrap();
        let err = wasm.load("loopy", &wasm_bytes(wat)).unwrap_err();
        // wasmtime's Display for the trap is only "error while
        // executing at wasm backtrace: ..."; the fuel cause lives
        // further down the error chain, so walk it.
        let mut chain = String::new();
        let mut src: Option<&(dyn std::error::Error + 'static)> = Some(&err);
        while let Some(e) = src {
            chain.push_str(&e.to_string());
            chain.push('\n');
            src = e.source();
        }
        assert!(
            chain.contains("fuel"),
            "runaway loop must trap on fuel, got chain:\n{chain}"
        );
    }

    #[test]
    fn wasm_missing_import_fails_to_load() {
        let wat = r#"(module
          (import "env" "no_such_host_fn" (func (param i32)))
          (memory (export "memory") 1)
          (func (export "on_start")))"#;
        let engine = test_engine();
        let err = engine.load_wasm("bad", &wasm_bytes(wat)).unwrap_err();
        assert!(matches!(err, ScriptError::Wasm(_)), "got: {err}");
    }

    #[test]
    fn wasm_without_exported_memory_gets_sentinels_not_traps() {
        let wat = r#"(module
          (import "env" "create_object" (func $create_object (param i32 i32 i32 i32 f64 f64 f64) (result i32)))
          (memory 1)
          (func (export "on_start")
            (drop (call $create_object (i32.const 0) (i32.const 0) (i32.const 0) (i32.const 0)
              (f64.const 0) (f64.const 0) (f64.const 0)))))"#;
        let engine = test_engine();
        // Loads fine: the missing memory export only matters when a
        // host function needs to read a guest string, and then it
        // fails soft (create_object returns -1), never a trap.
        engine.load_wasm("no-mem-export", &wasm_bytes(wat)).unwrap();
        assert!(engine.scene().objects.is_empty());
    }

    #[test]
    fn wasm_out_of_bounds_string_returns_sentinel() {
        let wat = r#"(module
          (import "env" "create_object" (func $create_object (param i32 i32 i32 i32 f64 f64 f64) (result i32)))
          (memory (export "memory") 1)
          (func (export "on_start")
            (drop (call $create_object (i32.const 999999) (i32.const 4) (i32.const 0) (i32.const 6)
              (f64.const 0) (f64.const 0) (f64.const 0)))))"#;
        let engine = test_engine();
        engine.load_wasm("oob", &wasm_bytes(wat)).unwrap();
        assert!(engine.scene().objects.is_empty());
    }

    #[test]
    fn wasm_unknown_kind_returns_minus_one() {
        let wat = r#"(module
          (import "env" "create_object" (func $create_object (param i32 i32 i32 i32 f64 f64 f64) (result i32)))
          (import "env" "log" (func $log (param i32 i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "x")
          (data (i32.const 8) "widget")
          (data (i32.const 200) "bad kind -> -1")
          (func (export "on_start")
            (if (i32.eq (call $create_object (i32.const 0) (i32.const 1) (i32.const 8) (i32.const 6)
                    (f64.const 0) (f64.const 0) (f64.const 0)) (i32.const -1))
              (then (call $log (i32.const 200) (i32.const 14))))
          )
        )"#;
        let engine = test_engine();
        engine.load_wasm("bad-kind", &wasm_bytes(wat)).unwrap();
        assert_eq!(engine.logs(), vec!["bad kind -> -1"]);
        assert!(engine.scene().objects.is_empty());
    }

    #[test]
    fn wasm_log_output_uses_the_shared_entry_cap() {
        let wat = r#"(module
          (import "env" "log" (func $log (param i32 i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "wasm log")
          (func (export "on_start")
            (local $i i32)
            (loop $again
              (call $log (i32.const 0) (i32.const 8))
              (local.set $i (i32.add (local.get $i) (i32.const 1)))
              (br_if $again (i32.lt_u (local.get $i) (i32.const 1030)))))
        )"#;
        let engine = test_engine();
        engine.load_wasm("log-flood", &wasm_bytes(wat)).unwrap();

        let logs = engine.logs();
        assert_eq!(logs.len(), crate::engine::MAX_CAPTURED_LOG_ENTRIES);
        assert!(logs.iter().all(|line| line == "wasm log"));
        let bytes: usize = logs.iter().map(String::len).sum();
        assert!(bytes <= crate::engine::MAX_CAPTURED_LOG_BYTES);
    }
}
