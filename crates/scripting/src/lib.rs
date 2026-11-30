//! STANBEYOND Spark — scripting crate (v0.1)
//!
//! * [`ScriptEngine`]: Lua 5.4 (mlua, vendored) over an in-memory
//!   `engine_core::Scene`, with `create_object` / `move_object` /
//!   `set_property` / `get_property` / `print` exposed to scripts.
//! * [`basic::transpile`]: STANBEYOND Basic -> Lua transpiler
//!   (pure string -> string).
//! * [`loader::ScriptLoader`]: auto-detects scripts in a `scripts/`
//!   folder (`.lua` + `.sb` + `.wasm`), lists them with enable/disable
//!   and optional `ModManifest` manifests, runs them through the
//!   same engine, and hot-reloads Lua/Basic/Wasm when files change.
//! * [`wasm::WasmEngine`]: sandboxed WASI plugins (wasmtime,
//!   Apache-2.0) exposing the same engine API as Lua scripts.

pub mod basic;
pub mod debugger;
pub mod draw;
pub mod engine;
pub mod loader;
/// Sandboxed WASI plugins (wasmtime). NATIVE ONLY — see
/// `Cargo.toml`: wasmtime cannot compile for wasm32 targets, and on
/// wasm32 the engine itself is the wasm module, so there is no host
/// runtime for plugins. On wasm32 this module does not exist;
/// [`ScriptEngine::load_wasm`] returns
/// [`ScriptError::WasmUnavailable`] instead.
#[cfg(not(target_family = "wasm"))]
pub mod wasm;

pub use basic::{transpile, BasicError};
pub use debugger::{BreakpointMap, DebugOutcome, LocalVar, PauseInfo, PauseReason, StackFrame};
pub use draw::{ScriptDrawCommand, MAX_SCRIPT_DRAW_COMMANDS};
pub use engine::ScriptEngine;

/// The whole STANBEYOND Basic language reference
/// (`crates/scripting/STANBEYOND-BASIC.md`), as one string.
///
/// Single source of truth for the flooding contract: the in-app chat
/// system prompt, the MCP server context (`get_basic_reference` tool)
/// and the 3D Modeling Tab context all load THIS function — never a
/// paraphrase and never a second copy of the file. The reference is
/// guaranteed to match what [`basic::transpile`] supports; every
/// `basic`-fenced example in the file is tested end-to-end (transpile +
/// run through [`ScriptEngine`]).
pub fn basic_reference() -> &'static str {
    include_str!("../STANBEYOND-BASIC.md")
}

/// The whole Lua engine API reference (`crates/scripting/LUA-API.md`),
/// as one string.
///
/// The mirror of [`basic_reference`] for Lua: the single source of
/// truth for the Lua engine API — Lua syntax essentials, every Lua
/// global in [`ScriptEngine::register_globals`](engine::ScriptEngine)
/// (objects, physics/light/material property keys, lighting quality,
/// controls, event rows, GLB import, MCP mapping), the 2D + 3D
/// examples, and the v0.1 debugging story (readable errors + print
/// tracing + opt-in line trace + the step-through debugger).
/// Lua and Basic are
/// both first-class: Basic transpiles to Lua and both run on the same
/// engine. The reference is guaranteed to match the engine; a parity
/// test extracts the API list from this file and asserts every name
/// is a non-nil Lua global at runtime, and the two ```lua examples
/// are run end-to-end (see `engine::tests`).
pub fn lua_reference() -> &'static str {
    include_str!("../LUA-API.md")
}

pub use loader::{
    ScriptChanges, ScriptEntry, ScriptLanguage, ScriptLoader, ScriptOutcome, ScriptRunResult,
    BASIC_EXTENSION, LUA_EXTENSION, MANIFEST_SUFFIX, WASM_EXTENSION,
};
use thiserror::Error;
/// Native-only re-export: on wasm32 there is no `wasm` module.
#[cfg(not(target_family = "wasm"))]
pub use wasm::WasmEngine;

/// Errors from the scripting crate.
#[derive(Debug, Error)]
pub enum ScriptError {
    /// Native only: mlua is not compiled on wasm32 (no libc for
    /// the vendored Lua C sources); see `LuaUnavailable`.
    #[cfg(not(target_family = "wasm"))]
    #[error("lua error: {0}")]
    Lua(#[from] mlua::Error),
    /// Lua execution is unavailable on wasm32 targets: the vendored
    /// Lua C sources need a C library, and wasm32-unknown-unknown
    /// has none. The Basic transpiler still runs (it is pure Rust),
    /// but running the resulting Lua needs a native build.
    #[error("lua is not available on wasm32 targets (vendored Lua needs a C library, which wasm32-unknown-unknown has none of)")]
    #[cfg(target_family = "wasm")]
    LuaUnavailable,
    #[error("unknown object id: {0}")]
    UnknownObject(String),
    #[error("unknown object kind: {0}")]
    UnknownKind(String),
    #[error("basic transpiler error: {0}")]
    Basic(#[from] BasicError),
    #[error("script `{0}` is disabled")]
    ScriptDisabled(String),
    #[error("script `{name}` is incompatible with this engine: {reason}")]
    Incompatible { name: String, reason: String },
    #[error("wasm error: {0}")]
    #[cfg(not(target_family = "wasm"))]
    Wasm(#[from] wasmtime::Error),
    /// Wasm plugins are unavailable on wasm32 targets: the engine
    /// itself is the wasm module there, so there is no wasmtime host
    /// runtime to load a plugin into. Lua / Basic scripts still work.
    #[error(
        "wasm plugins are not available on wasm32 targets (the engine itself is the wasm module)"
    )]
    #[cfg(target_family = "wasm")]
    WasmUnavailable,
    #[error("unknown wasm plugin: {0}")]
    WasmPluginNotFound(String),
    #[error("debug error: {0}")]
    Debug(String),
    #[error("cannot read script file `{path}`: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
}
