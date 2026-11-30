//! Step-through debugger for Lua + STANBEYOND Basic (Stanley
//! 2026-11-27, binding — overrides the earlier v0.1 "no
//! breakpoints" plan).
//!
//! How it works (classic Lua debugger shape, built on the
//! [`ScriptEngine`]'s mlua state — not a second VM):
//! * The script runs in its **own coroutine** ([`mlua::Thread`])
//!   with a **per-thread line/call/return hook**. The hook returns
//!   [`mlua::VmState::Yield`] at breakpoints and step targets, which
//!   suspends the coroutine; the panel resumes it with Continue /
//!   Step Into / Step Over / Step Out. The main Lua state (and the
//!   engine's trace hook, if any) is untouched.
//! * **Breakpoints** are Lua line numbers. For Basic they are Basic
//!   line numbers, which are the same thing: the transpiler is
//!   line-preserving (one Lua line per Basic line — proven by the
//!   `transpile_preserves_line_numbers` test in `basic.rs`), so a
//!   breakpoint on Basic line N stops on Basic line N.
//! * **Locals + call stack** are read from the coroutine with
//!   Lua's `debug.getlocal` / `debug.getinfo` — mlua exposes no
//!   `get_local` API, so the debug library is the only route.
//!   They are read **inside the hook, while the coroutine is still
//!   running**, just before the hook yields — never after the yield
//!   returns to Rust. Measured in mlua 0.11.6 / Lua 5.4:
//!   `debug.getlocal` sweeps on a coroutine suspended at a
//!   hook-yield leave residue that accumulates across pauses —
//!   sweeps 1-3 read true values, the 4th reads shifted ones
//!   (`a` reads as `b`'s value, `c` as `4` — a value the script
//!   never computed), while a script that is never swept reads
//!   correctly at any pause and execution itself is unaffected.
//!   So the snapshot is taken in the hook (where the coroutine is
//!   running and the reads are well-defined), stored in the
//!   control, and watches read from that cache. The hook sets a
//!   `busy` flag while reading so the nested `debug.getlocal`
//!   calls (which fire the hook again) return immediately — and
//!   the lock is dropped across the read, so the re-entrant hook
//!   invocation cannot deadlock on it. mlua's Lua lock is
//!   re-entrant (`ReentrantMutexGuard` in `state.rs`), so calling
//!   mlua from inside the hook is safe. Never re-read a paused
//!   coroutine's locals after the yield.
//! * **Watches** are Lua expressions evaluated in the paused frame:
//!   the frame's locals, then the enclosing frames' locals (the
//!   scope chain — how an inner function sees the outer locals it
//!   captured), are bound as parameters of a wrapper function
//!   (`return function(<names...>) return (<expr>) end`), so a bare
//!   identifier in the expression resolves to the live local, and
//!   anything else falls back to globals — exactly Lua scoping.
//!   Approximation, stated honestly: an outer local the inner
//!   function did NOT capture still resolves in a watch (the inner
//!   function genuinely cannot see it).
//! * **Line events follow the VM, not the source text.** Step-into
//!   lands on the called function's first statement's line
//!   (measured — an earlier doc note claiming single-statement
//!   functions land on the `end` line was itself an artifact of a
//!   removed `getinfo "f"` read corrupting the introspection; the
//!   `debug_step_into_enters_function` test pins line 2).
//! * **Atomicity.** A debug run executes against the engine's
//!   scene, like [`ScriptEngine::load_source`]. The panel runs it on
//!   a scratch engine over a cloned scene and commits the scene
//!   back only on a clean finish — a failed run or a user Stop
//!   discards the partial run, the same rule as `run_open`.
//!
//! Honest limits (v0.1):
//! * A breakpoint on a blank line, a comment, or a line inside a
//!   function that never runs never fires — the line hook only
//!   fires for lines that execute. The breakpoint stays set; it
//!   simply never pauses (standard debugger behaviour for an
//!   unbound breakpoint).
//! * mlua only yields from a hook when the thread is yieldable at
//!   that point. Pure-Lua scripts are yieldable at every line. A
//!   breakpoint inside a Lua function that a C function calls back
//!   into (e.g. a `table.sort` comparator) may be skipped — the
//!   yield is silently ignored there and execution continues.
//! * Step depth is tracked by counting call/return hook events.
//!   Tail calls (`return f()`) count as a call, so a long tail-call
//!   chain can make the depth read high; step-over then waits for
//!   the whole chain to return. Basic scripts never emit tail
//!   calls.
//! * A watch expression runs Lua code on the main thread while the
//!   script is paused. It can read (and, if it assigns to a
//!   global, mutate) engine state — the same caveat every Lua
//!   debugger has. Watches are expressions, not statements:
//!   `x = 5` is a syntax error as a watch.

/// Native only: the debugger runs on the mlua VM, which does not
/// exist on wasm32 targets (no libc for vendored Lua). On wasm32
/// this module keeps only the plain data types (`PauseReason`,
/// `LocalVar`, `StackFrame`, `PauseInfo`, `DebugOutcome`,
/// `BreakpointMap`) and stub `ScriptEngine` debug methods that
/// return [`ScriptError::LuaUnavailable`].
#[cfg(not(target_family = "wasm"))]
use crate::engine::value_to_string;
#[cfg(not(target_family = "wasm"))]
use crate::engine::{DEBUG_LIBRARY_REGISTRY_KEY, LUA_HOOK_INTERVAL, LUA_INSTRUCTION_BUDGET};
use crate::{ScriptEngine, ScriptError, ScriptLanguage};
#[cfg(not(target_family = "wasm"))]
use mlua::{
    DebugEvent, Function, HookTriggers, Lua, MultiValue, Table, Thread, ThreadStatus, Value,
    VmState,
};
use std::collections::{BTreeSet, HashMap};
#[cfg(not(target_family = "wasm"))]
use std::sync::atomic::{AtomicUsize, Ordering};
#[cfg(not(target_family = "wasm"))]
use std::sync::{Arc, Mutex};

/// Why the debugger paused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PauseReason {
    /// Hit a breakpoint line.
    Breakpoint,
    /// Hit a step target (step into / over / out).
    Step,
}

/// One local variable in the paused frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalVar {
    pub name: String,
    /// Display string for the value (`nil`, `42`, `"text"`, `table`, ...).
    pub value: String,
}

/// One frame of the call stack at a pause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackFrame {
    /// Function name, when Lua knows one (`None` for the chunk / anonymous).
    pub name: Option<String>,
    /// Chunk name (`@file` stripped to the file name) or `"?"`.
    pub source: String,
    /// Current line in that frame, when known.
    pub line: Option<usize>,
}

/// Where the debugger paused, with the inspection snapshot.
#[derive(Debug, Clone)]
pub struct PauseInfo {
    pub reason: PauseReason,
    /// 1-based line in the script (Lua line == Basic line).
    pub line: usize,
    /// Call depth at the pause (1 = top-level chunk — resuming
    /// the coroutine fires a Call event for the chunk itself, so
    /// the chunk's own call counts; a function called from the
    /// top level pauses at depth 2).
    pub depth: usize,
    /// Locals (+ upvalues) of the top frame (temporaries filtered out).
    pub locals: Vec<LocalVar>,
    /// Call stack, top frame first.
    pub stack: Vec<StackFrame>,
}

/// What a debug start / resume returned.
#[derive(Debug, Clone)]
pub enum DebugOutcome {
    /// Paused at a breakpoint or step target.
    Paused(PauseInfo),
    /// Ran to completion with no error.
    Finished,
    /// The script errored. The session is over; the panel must
    /// discard the partial run (atomicity).
    Failed(String),
}

/// What the line/call/return hook does next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DebugMode {
    /// Run until a breakpoint.
    Run,
    /// Stop at the very next line event.
    StepInto,
    /// Stop at the next line at or above the pause depth.
    StepOver,
    /// Stop at the next line above the pause depth.
    StepOut,
}

/// State shared between the hook closure and the session.
/// The hook runs inside the VM; when it decides to pause it reads
/// the inspection snapshot there (running coroutine — see the
/// module docs) and stores it here, then yields. The session takes
/// the snapshot out after the yield; watches read from the cached
/// scope, never by re-reading the coroutine.
///
/// Native only: absent on wasm32.
#[cfg(not(target_family = "wasm"))]
struct DebugControl {
    breakpoints: BTreeSet<usize>,
    mode: DebugMode,
    pause_depth: usize,
    depth: usize,
    paused: Option<(PauseReason, usize, usize)>,
    /// True while the hook is reading the snapshot (nested debug
    /// calls fire the hook again — they must return at once).
    busy: bool,
    /// Snapshot read inside the hook at the pause.
    snapshot: Option<(PauseInfo, Vec<(String, Value)>)>,
}

#[cfg(not(target_family = "wasm"))]
impl DebugControl {
    fn new(breakpoints: BTreeSet<usize>) -> Self {
        Self {
            breakpoints,
            mode: DebugMode::Run,
            pause_depth: 0,
            depth: 0,
            paused: None,
            busy: false,
            snapshot: None,
        }
    }
}

/// A live debug session, owned by the engine (`ScriptEngine::debug`).
/// Native only: on wasm32 this is an empty stub (no session can start).
#[cfg(not(target_family = "wasm"))]
pub(crate) struct ActiveDebug {
    thread: Thread,
    control: Arc<Mutex<DebugControl>>,
    last_pause: Option<PauseInfo>,
    /// Locals of the paused frame (+ enclosing frames, for
    /// watches), read exactly once at the pause (see the module
    /// docs) and cached for watches. Empty while running / before
    /// the first pause.
    cached_scope: Vec<(String, Value)>,
}

/// wasm32 stub: no debug session can ever exist (no Lua VM).
#[cfg(target_family = "wasm")]
pub(crate) struct ActiveDebug;

/// Native only: the debug session runs on the mlua VM.
#[cfg(not(target_family = "wasm"))]
impl ScriptEngine {
    /// Start a debug run of `source` (Lua as-is, Basic transpiled
    /// first — line numbers are preserved) with `breakpoints` set.
    /// Runs until the first breakpoint, a step target, completion,
    /// or an error. The engine keeps the session (coroutine +
    /// hook) until it finishes, fails, or [`debug_stop`](Self::debug_stop)
    /// is called.
    pub fn debug_start(
        &self,
        name: &str,
        language: ScriptLanguage,
        source: &str,
        breakpoints: &BTreeSet<usize>,
    ) -> Result<DebugOutcome, ScriptError> {
        if self.debug.borrow().is_some() {
            return Err(ScriptError::Debug(
                "a debug session is already running — stop it first".to_string(),
            ));
        }
        let lua_source = match language {
            ScriptLanguage::Lua => source.to_string(),
            ScriptLanguage::Basic => crate::basic::transpile(source)?,
            ScriptLanguage::Wasm => {
                return Err(ScriptError::Debug(
                    "cannot debug a .wasm plugin as text".to_string(),
                ));
            }
        };
        let func: Function = self.lua.load(&lua_source).set_name(name).into_function()?;
        let thread = self.lua.create_thread(func)?;
        let control = Arc::new(Mutex::new(DebugControl::new(breakpoints.clone())));
        let ctrl = control.clone();
        let hook_budget = Arc::new(AtomicUsize::new(LUA_INSTRUCTION_BUDGET));
        // Clone for the hook: the snapshot read inside the hook
        // needs the thread handle for `debug.getlocal` / `getinfo`.
        let thread_for_hook = thread.clone();
        thread.set_hook(
            HookTriggers::new()
                .every_line()
                .on_calls()
                .on_returns()
                .every_nth_instruction(LUA_HOOK_INTERVAL),
            move |lua, debug| {
                // Re-entrancy guard: the snapshot read below calls
                // `debug.getlocal` / `debug.getinfo` on the running
                // coroutine, which fires this hook again for those
                // nested calls — they must return at once, without
                // touching the depth or the pause state.
                if ctrl.lock().unwrap().busy {
                    return Ok(VmState::Continue);
                }
                if debug.event() == DebugEvent::Count {
                    if hook_budget.fetch_sub(LUA_HOOK_INTERVAL as usize, Ordering::Relaxed)
                        <= LUA_HOOK_INTERVAL as usize
                    {
                        return Err(mlua::Error::RuntimeError(format!(
                            "script instruction budget exceeded ({LUA_INSTRUCTION_BUDGET} VM instructions)"
                        )));
                    }
                    return Ok(VmState::Continue);
                }
                match debug.event() {
                    DebugEvent::Call | DebugEvent::TailCall => {
                        // Tail calls replace the frame, but counting
                        // them as +1 keeps the depth from ever
                        // reading too LOW (which would make step-out
                        // pause early); see the module docs.
                        ctrl.lock().unwrap().depth += 1;
                        Ok(VmState::Continue)
                    }
                    DebugEvent::Ret => {
                        let mut c = ctrl.lock().unwrap();
                        c.depth = c.depth.saturating_sub(1);
                        Ok(VmState::Continue)
                    }
                    DebugEvent::Line => {
                        let Some(line) = debug.current_line() else {
                            return Ok(VmState::Continue);
                        };
                        let (mode, pause_depth, depth, hit) = {
                            let c = ctrl.lock().unwrap();
                            (
                                c.mode,
                                c.pause_depth,
                                c.depth,
                                c.breakpoints.contains(&line),
                            )
                        };
                        let should_pause = match mode {
                            DebugMode::Run => hit,
                            DebugMode::StepInto => true,
                            DebugMode::StepOver => depth <= pause_depth,
                            DebugMode::StepOut => depth < pause_depth,
                        };
                        if !should_pause {
                            return Ok(VmState::Continue);
                        }
                        let reason = if mode == DebugMode::Run {
                            PauseReason::Breakpoint
                        } else {
                            PauseReason::Step
                        };
                        // Read the snapshot NOW, while the
                        // coroutine is running (see the module
                        // docs — a post-yield read corrupts after
                        // a few pauses). The lock is dropped
                        // across the read: the nested debug calls
                        // re-enter this hook, and they must be
                        // able to take the lock to see `busy`.
                        ctrl.lock().unwrap().busy = true;
                        let snapshot =
                            read_pause_snapshot(lua, &thread_for_hook, reason, line, depth, 1);
                        let mut c = ctrl.lock().unwrap();
                        c.busy = false;
                        // Pause even if the snapshot read failed —
                        // the breakpoint must stop execution; the
                        // panel then shows an empty inspection.
                        c.snapshot = Some(match snapshot {
                            Ok(s) => s,
                            Err(_) => (
                                PauseInfo {
                                    reason,
                                    line,
                                    depth,
                                    locals: Vec::new(),
                                    stack: Vec::new(),
                                },
                                Vec::new(),
                            ),
                        });
                        c.paused = Some((reason, line, depth));
                        Ok(VmState::Yield)
                    }
                    _ => Ok(VmState::Continue),
                }
            },
        )?;
        let mut active = ActiveDebug {
            thread,
            control,
            last_pause: None,
            cached_scope: Vec::new(),
        };
        let outcome = self.debug_resume_inner(&mut active, DebugMode::Run)?;
        // Keep the session alive while paused; a finished / failed
        // run has no coroutine left to resume.
        if matches!(outcome, DebugOutcome::Paused(_)) {
            *self.debug.borrow_mut() = Some(active);
        }
        Ok(outcome)
    }

    /// True while a debug session is paused (a coroutine waiting
    /// to be resumed).
    pub fn debug_active(&self) -> bool {
        self.debug.borrow().is_some()
    }

    /// The current pause, if the session is paused.
    pub fn debug_pause(&self) -> Option<PauseInfo> {
        self.debug
            .borrow()
            .as_ref()
            .and_then(|a| a.last_pause.clone())
    }

    /// Continue until the next breakpoint (or completion / error).
    pub fn debug_continue(&self) -> Result<DebugOutcome, ScriptError> {
        self.debug_step(DebugMode::Run)
    }

    /// Run until the next line executes (enters a called function).
    pub fn debug_step_into(&self) -> Result<DebugOutcome, ScriptError> {
        self.debug_step(DebugMode::StepInto)
    }

    /// Run until the next line at or above the pause depth
    /// (steps over a called function).
    pub fn debug_step_over(&self) -> Result<DebugOutcome, ScriptError> {
        self.debug_step(DebugMode::StepOver)
    }

    /// Run until the next line above the pause depth (returns to
    /// the caller, then stops).
    pub fn debug_step_out(&self) -> Result<DebugOutcome, ScriptError> {
        self.debug_step(DebugMode::StepOut)
    }

    /// Stop the session and drop the coroutine. The partial run is
    /// discarded by the caller (the panel commits the scene only
    /// on a clean finish).
    pub fn debug_stop(&self) {
        if let Some(active) = self.debug.borrow_mut().take() {
            active.thread.remove_hook();
        }
    }

    /// Evaluate a watch expression in the paused frame (see the
    /// module docs for how locals are bound). Only valid while
    /// paused; returns the value's display string, or an error
    /// string starting with `"error: "` when the expression does
    /// not evaluate.
    pub fn debug_eval_watch(&self, expr: &str) -> Result<String, ScriptError> {
        let slot = self.debug.borrow();
        let Some(active) = slot.as_ref() else {
            return Err(ScriptError::Debug(
                "no debug session is paused — start one first".to_string(),
            ));
        };
        if active.last_pause.is_none() {
            return Err(ScriptError::Debug(
                "the debug session is not paused".to_string(),
            ));
        }
        // Watches read the cached scope from the pause snapshot —
        // never re-read the coroutine (see the module docs).
        let scope = active.cached_scope.clone();
        drop(slot);
        self.eval_watch_in_scope(&scope, expr)
    }

    fn debug_step(&self, mode: DebugMode) -> Result<DebugOutcome, ScriptError> {
        let mut active = match self.debug.borrow_mut().take() {
            Some(a) => a,
            None => {
                return Err(ScriptError::Debug(
                    "no debug session is paused — start one first".to_string(),
                ));
            }
        };
        let outcome = self.debug_resume_inner(&mut active, mode)?;
        if matches!(outcome, DebugOutcome::Paused(_)) {
            *self.debug.borrow_mut() = Some(active);
        }
        Ok(outcome)
    }

    /// Resume the coroutine with `mode` set, then translate the
    /// thread status into an outcome (taking the snapshot while
    /// the coroutine is suspended, if it yielded).
    fn debug_resume_inner(
        &self,
        active: &mut ActiveDebug,
        mode: DebugMode,
    ) -> Result<DebugOutcome, ScriptError> {
        {
            let mut c = active.control.lock().unwrap();
            c.mode = mode;
            c.pause_depth = active.last_pause.as_ref().map(|p| p.depth).unwrap_or(0);
            c.paused = None;
        }
        match active.thread.resume::<MultiValue>(()) {
            Ok(_) => {
                if active.thread.status() == ThreadStatus::Finished {
                    active.thread.remove_hook();
                    Ok(DebugOutcome::Finished)
                } else {
                    // Yielded: the hook recorded where and why, and
                    // read the snapshot inside the hook.
                    let (reason, line, depth, snapshot) = {
                        let mut c = active.control.lock().unwrap();
                        let paused = match c.paused.take() {
                            Some(p) => p,
                            // A yield with no recorded pause means
                            // the script itself yielded (coroutine
                            // `yield()` in user code) — treat it as
                            // a step pause at the current line.
                            None => (
                                PauseReason::Step,
                                self.debug_current_line(&active.thread).unwrap_or(0),
                                active.last_pause.as_ref().map(|p| p.depth).unwrap_or(0),
                            ),
                        };
                        (paused.0, paused.1, paused.2, c.snapshot.take())
                    };
                    let (pause, scope) = match snapshot {
                        Some(s) => s,
                        // Script-yield fallback: no hook snapshot
                        // exists, so take a best-effort post-yield
                        // one (a single sweep reads true — the
                        // corruption only accumulates across
                        // repeated sweeps, and a script yield is a
                        // one-off; see the module docs).
                        None => self.debug_snapshot(&active.thread, reason, line, depth)?,
                    };
                    active.cached_scope = scope;
                    active.last_pause = Some(pause.clone());
                    Ok(DebugOutcome::Paused(pause))
                }
            }
            Err(e) => {
                active.thread.remove_hook();
                Ok(DebugOutcome::Failed(e.to_string()))
            }
        }
    }

    /// Current line of the suspended thread's top frame (best
    /// effort — `None` when the debug library cannot tell).
    fn debug_current_line(&self, thread: &Thread) -> Option<usize> {
        let debug_tbl: Table = private_debug_library(&self.lua).ok()?;
        let getinfo: Function = debug_tbl.get("getinfo").ok()?;
        let info: Value = getinfo.call((thread.clone(), 0u64, "l")).ok()?;
        if let Value::Table(t) = info {
            t.get("currentline").ok()
        } else {
            None
        }
    }

    /// Build the pause snapshot (locals + stack) from the
    /// coroutine, and return the raw scope values (locals +
    /// enclosing frames' locals) for the session to cache: watches
    /// read from that cache, never by re-reading the coroutine (see
    /// the module docs). Used only for the script-yield fallback
    /// (no hook snapshot exists there); the normal path reads the
    /// snapshot inside the hook via [`read_pause_snapshot`].
    fn debug_snapshot(
        &self,
        thread: &Thread,
        reason: PauseReason,
        line: usize,
        depth: usize,
    ) -> Result<(PauseInfo, Vec<(String, Value)>), ScriptError> {
        read_pause_snapshot(&self.lua, thread, reason, line, depth, 0).map_err(ScriptError::from)
    }

    /// Evaluate `expr` in the paused frame, given the scope
    /// cached at the pause (frame locals first, then upvalues):
    /// the scope names become parameters of a wrapper function, so
    /// bare identifiers resolve to the live paused values and
    /// anything else falls back to globals.
    fn eval_watch_in_scope(
        &self,
        scope: &[(String, Value)],
        expr: &str,
    ) -> Result<String, ScriptError> {
        let params = scope
            .iter()
            .map(|(n, _)| n.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let chunk = format!("return function({params}) return ({expr}) end");
        match self.with_execution_budget(|| {
            let func: Function = self.lua.load(&chunk).eval()?;
            let args: Vec<Value> = scope.iter().map(|(_, v)| v.clone()).collect();
            func.call::<Value>(MultiValue::from_vec(args))
        }) {
            Ok(value) => Ok(value_to_string(&value)),
            Err(e) => Ok(format!("error: {e}")),
        }
    }
}

#[cfg(not(target_family = "wasm"))]
fn private_debug_library(lua: &Lua) -> Result<Table, mlua::Error> {
    lua.named_registry_value(DEBUG_LIBRARY_REGISTRY_KEY)
}

/// wasm32 stubs: no Lua VM, so no debug session can start or be
/// active. Same method names/signatures as the native impl so
/// callers (e.g. the editor script panel) compile unchanged and get
/// a clean [`ScriptError::LuaUnavailable`] instead of a link error.
#[cfg(target_family = "wasm")]
impl ScriptEngine {
    pub fn debug_start(
        &self,
        _name: &str,
        _language: ScriptLanguage,
        _source: &str,
        _breakpoints: &BTreeSet<usize>,
    ) -> Result<DebugOutcome, ScriptError> {
        Err(ScriptError::LuaUnavailable)
    }

    pub fn debug_active(&self) -> bool {
        false
    }

    pub fn debug_pause(&self) -> Option<PauseInfo> {
        None
    }

    pub fn debug_continue(&self) -> Result<DebugOutcome, ScriptError> {
        Err(ScriptError::LuaUnavailable)
    }

    pub fn debug_step_into(&self) -> Result<DebugOutcome, ScriptError> {
        Err(ScriptError::LuaUnavailable)
    }

    pub fn debug_step_over(&self) -> Result<DebugOutcome, ScriptError> {
        Err(ScriptError::LuaUnavailable)
    }

    pub fn debug_step_out(&self) -> Result<DebugOutcome, ScriptError> {
        Err(ScriptError::LuaUnavailable)
    }

    pub fn debug_stop(&self) {}

    pub fn debug_eval_watch(&self, _expr: &str) -> Result<String, ScriptError> {
        Err(ScriptError::LuaUnavailable)
    }
}

/// Read the pause snapshot from a coroutine: frame locals,
/// enclosing-frame locals (the watch scope), and the call stack.
/// Called with `lua` being the Lua handle whose current state is
/// the coroutine itself — inside the hook, mlua swaps the state
/// pointer to the hook's thread, so `debug.getlocal` / `getinfo`
/// calls here inspect the RUNNING coroutine, where the reads are
/// well-defined (see the module docs).
///
/// `level_offset` is 1 when called from inside the hook: the
/// nested `debug.getlocal` / `debug.getinfo` call itself pushes a
/// C frame at level 0, so the paused frame is level 1, its caller
/// level 2, and so on (measured: level 0 reads back as a `=[C]`
/// frame named `?`). It is 0 for the post-yield script-yield
/// fallback, where no nested call sits on the stack.
///
/// Native only: absent on wasm32.
#[cfg(not(target_family = "wasm"))]
fn read_pause_snapshot(
    lua: &mlua::Lua,
    thread: &Thread,
    reason: PauseReason,
    line: usize,
    depth: usize,
    level_offset: usize,
) -> Result<(PauseInfo, Vec<(String, Value)>), mlua::Error> {
    let mut values = frame_local_values(lua, thread, level_offset)?;
    let locals = values
        .iter()
        .map(|(name, value)| LocalVar {
            name: name.clone(),
            value: value_to_string(value),
        })
        .collect();
    let stack = call_stack(lua, thread, level_offset)?;
    // The watch scope is the paused frame's locals plus the
    // enclosing frames' locals (outer scope first wins after the
    // frame's own names — see `outer_scope`).
    for (name, value) in outer_scope(
        lua,
        thread,
        level_offset + 1,
        level_offset + stack.len().saturating_sub(1),
    )? {
        if !values.iter().any(|(n, _)| *n == name) {
            values.push((name, value));
        }
    }
    Ok((
        PauseInfo {
            reason,
            line,
            depth,
            locals,
            stack,
        },
        values,
    ))
}

/// Locals of frame `level` (0 = top) of the coroutine, as (name,
/// value) pairs. Temporaries (`(for index)` etc.) are filtered
/// out; shadowed names keep the innermost value (first returned
/// by `debug.getlocal`).
#[cfg(not(target_family = "wasm"))]
fn frame_local_values(
    lua: &mlua::Lua,
    thread: &Thread,
    level: usize,
) -> Result<Vec<(String, Value)>, mlua::Error> {
    let debug_tbl = private_debug_library(lua)?;
    let getlocal: Function = debug_tbl.get("getlocal")?;
    let mut out: Vec<(String, Value)> = Vec::new();
    let mut i: i64 = 1;
    loop {
        let res: MultiValue = getlocal.call((thread.clone(), level as u64, i))?;
        let mut it = res.into_iter();
        match it.next() {
            None | Some(Value::Nil) => break,
            Some(Value::String(name)) => {
                let name = name.to_string_lossy().to_string();
                let value = it.next().unwrap_or(Value::Nil);
                if !name.starts_with('(') && !out.iter().any(|(n, _)| *n == name) {
                    out.push((name, value));
                }
                i += 1;
            }
            Some(_) => break,
        }
        if i > 512 {
            break;
        }
    }
    Ok(out)
}

/// Locals of the frames ABOVE the paused frame (level 1, 2, ...),
/// for watch resolution: a bare identifier in a watch resolves by
/// walking outward through the enclosing scopes, which is how Lua
/// lexical scoping reads from inside a nested function (an outer
/// local the inner function captured is an upvalue of the inner
/// function). This uses `debug.getlocal` per level — never
/// `debug.getinfo` with `"f"`: fetching the frame function that
/// way pushes it onto the yielded coroutine's stack and corrupts
/// later `getlocal` reads (measured: a local then reads as
/// `function`). `max_level` bounds the walk (the call-stack
/// depth). Approximation, documented honestly: a same-named outer
/// local the inner function did NOT capture still resolves (the
/// inner function genuinely cannot see it).
#[cfg(not(target_family = "wasm"))]
fn outer_scope(
    lua: &mlua::Lua,
    thread: &Thread,
    first_level: usize,
    max_level: usize,
) -> Result<Vec<(String, Value)>, mlua::Error> {
    let mut out: Vec<(String, Value)> = Vec::new();
    for level in first_level..=max_level {
        for (name, value) in frame_local_values(lua, thread, level)? {
            if !out.iter().any(|(n, _)| *n == name) {
                out.push((name, value));
            }
        }
    }
    Ok(out)
}

/// Call stack of the coroutine, top frame first (max 64 frames),
/// starting at `first_level` (see `read_pause_snapshot`).
#[cfg(not(target_family = "wasm"))]
fn call_stack(
    lua: &mlua::Lua,
    thread: &Thread,
    first_level: usize,
) -> Result<Vec<StackFrame>, mlua::Error> {
    let debug_tbl = private_debug_library(lua)?;
    let getinfo: Function = debug_tbl.get("getinfo")?;
    let mut frames = Vec::new();
    for level in first_level..first_level + 64 {
        let res: Value = getinfo.call((thread.clone(), level as u64, "nSl"))?;
        let Value::Table(t) = res else {
            break;
        };
        let name: Option<String> = t.get("name").unwrap_or(None);
        let source: String = t
            .get::<String>("source")
            .unwrap_or_else(|_| "?".to_string());
        let line: Option<usize> = t.get("currentline").unwrap_or(None);
        frames.push(StackFrame {
            name,
            source: source.trim_start_matches('@').to_string(),
            line,
        });
    }
    Ok(frames)
}

/// Breakpoint sets keyed by script path (as stored in the
/// project JSON). A thin alias so the panel and engine-core
/// agree on the shape.
pub type BreakpointMap = HashMap<String, BTreeSet<usize>>;

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;
    use crate::ScriptEngine;

    fn engine() -> ScriptEngine {
        ScriptEngine::new().expect("engine builds")
    }

    fn no_bp() -> BTreeSet<usize> {
        BTreeSet::new()
    }

    fn bp(lines: &[usize]) -> BTreeSet<usize> {
        lines.iter().copied().collect()
    }

    #[test]
    fn debug_breakpoint_stops_execution() {
        // The breakpoint test that gates BREAKPOINTS_SUPPORTED:
        // line 2 must pause BEFORE it runs (x is still 1, the
        // print after it has not run), and Continue must finish.
        let eng = engine();
        let src = "local x = 1\nx = 2\nprint(\"after\")\n";
        let outcome = eng
            .debug_start("bp.lua", ScriptLanguage::Lua, src, &bp(&[2]))
            .expect("start");
        let DebugOutcome::Paused(pause) = outcome else {
            panic!("expected a pause, got {outcome:?}");
        };
        assert_eq!(pause.reason, PauseReason::Breakpoint);
        assert_eq!(pause.line, 2);
        assert_eq!(pause.depth, 1);
        assert!(!eng.logs().iter().any(|l| l.contains("after")));
        // x is still 1 at the pause: the line has not executed.
        assert_eq!(eng.debug_eval_watch("x").unwrap(), "1");
        let outcome = eng.debug_continue().expect("continue");
        assert!(matches!(outcome, DebugOutcome::Finished));
        assert!(eng.logs().iter().any(|l| l.contains("after")));
        assert!(eng
            .debug_eval_watch("x")
            .unwrap_err()
            .to_string()
            .contains("no debug session is paused"));
        assert!(!eng.debug_active());
    }

    #[test]
    fn debug_step_over_advances_one_line() {
        let eng = engine();
        let src = "local a = 1\nlocal b = 2\nlocal c = a + b\nprint(c)\n";
        let outcome = eng
            .debug_start("step.lua", ScriptLanguage::Lua, src, &bp(&[1]))
            .expect("start");
        let DebugOutcome::Paused(p) = outcome else {
            panic!("expected pause at line 1, got {outcome:?}");
        };
        assert_eq!(p.line, 1);
        let outcome = eng.debug_step_over().expect("step");
        let DebugOutcome::Paused(p) = outcome else {
            panic!("expected pause at line 2, got {outcome:?}");
        };
        assert_eq!(p.reason, PauseReason::Step);
        assert_eq!(p.line, 2);
        assert_eq!(eng.debug_eval_watch("a").unwrap(), "1");
        let outcome = eng.debug_step_over().expect("step");
        let DebugOutcome::Paused(p) = outcome else {
            panic!("expected pause at line 3, got {outcome:?}");
        };
        assert_eq!(p.line, 3);

        // c is not assigned yet at the line-3 pause.
        assert_eq!(eng.debug_eval_watch("c").unwrap(), "nil");
        assert_eq!(eng.debug_eval_watch("a + b").unwrap(), "3");
        let outcome = eng.debug_step_over().expect("step");
        let DebugOutcome::Paused(p) = outcome else {
            panic!("expected pause at line 4, got {outcome:?}");
        };
        assert_eq!(p.line, 4);
        assert_eq!(eng.debug_eval_watch("c").unwrap(), "3");
        assert!(matches!(
            eng.debug_step_over().expect("step"),
            DebugOutcome::Finished
        ));
    }

    #[test]
    fn debug_step_into_enters_function() {
        let eng = engine();
        let src = "local function double(n)\n  return n * 2\nend\nlocal r = double(21)\nprint(r)\n";
        let outcome = eng
            .debug_start("into.lua", ScriptLanguage::Lua, src, &bp(&[4]))
            .expect("start");
        let DebugOutcome::Paused(p) = outcome else {
            panic!("expected pause at line 4, got {outcome:?}");
        };
        assert_eq!(p.line, 4);
        let outcome = eng.debug_step_into().expect("step into");
        let DebugOutcome::Paused(p) = outcome else {
            panic!("expected pause inside double, got {outcome:?}");
        };
        // Step-into lands on the function's first statement
        // (line 2, `return n * 2`) — the earlier expectation of
        // line 3 (the `end` line) was an artifact of a removed
        // `getinfo "f"` read corrupting the introspection.
        assert_eq!(p.line, 2);
        assert_eq!(p.depth, 2);
        // The parameter n is a live local in the paused frame.
        assert_eq!(eng.debug_eval_watch("n").unwrap(), "21");
        assert!(p.locals.iter().any(|l| l.name == "n" && l.value == "21"));
        assert!(p.stack.len() >= 2, "stack: {:?}", p.stack);
    }

    #[test]
    fn debug_step_out_returns_to_caller() {
        let eng = engine();
        let src =
            "local function inner()\n  local y = 5\n  return y\nend\nlocal r = inner()\nprint(r)\n";
        let outcome = eng
            .debug_start("out.lua", ScriptLanguage::Lua, src, &bp(&[2]))
            .expect("start");
        let DebugOutcome::Paused(p) = outcome else {
            panic!("expected pause at line 2, got {outcome:?}");
        };
        assert_eq!(p.line, 2);
        assert_eq!(p.depth, 2);
        let outcome = eng.debug_step_out().expect("step out");
        let DebugOutcome::Paused(p) = outcome else {
            panic!("expected pause back in the caller, got {outcome:?}");
        };
        assert_eq!(p.line, 6);
        assert_eq!(p.depth, 1);
        // Line 5 (`local r = inner()`) has run by the time the
        // step-out pauses at line 6, so r is already 5.
        assert_eq!(eng.debug_eval_watch("r").unwrap(), "5");
        assert!(matches!(
            eng.debug_continue().expect("continue"),
            DebugOutcome::Finished
        ));
        // Chunk locals are not globals: `r` is not visible to
        // `eval` after the run, but the script printed it.
        assert!(eng.logs().iter().any(|l| l.contains("5")));
        assert_eq!(eng.eval("r").unwrap(), Value::Nil);
    }

    #[test]
    fn debug_watches_read_live_values() {
        let eng = engine();
        let src = "local total = 10\nlocal function add(n)\n  local doubled = n * 2\n  return total + doubled\nend\nlocal r = add(3)\nprint(r)\n";
        let outcome = eng
            .debug_start("watch.lua", ScriptLanguage::Lua, src, &bp(&[4]))
            .expect("start");
        let DebugOutcome::Paused(p) = outcome else {
            panic!("expected pause, got {outcome:?}");
        };
        assert_eq!(p.line, 4);
        // Locals of the paused frame, by name.
        assert!(p.locals.iter().any(|l| l.name == "n" && l.value == "3"));
        assert!(p
            .locals
            .iter()
            .any(|l| l.name == "doubled" && l.value == "6"));
        // Watches: a local, an expression over locals, a global,
        // and a broken expression (honest error, not a panic).
        assert_eq!(eng.debug_eval_watch("doubled").unwrap(), "6");
        assert_eq!(eng.debug_eval_watch("total + doubled").unwrap(), "16");
        assert_eq!(eng.debug_eval_watch("total").unwrap(), "10");
        assert!(eng.debug_eval_watch("1 +").unwrap().starts_with("error:"));
        // The stack names the function we are inside.
        assert!(p.stack[0].name.as_deref() == Some("add"));
        assert!(matches!(
            eng.debug_continue().expect("continue"),
            DebugOutcome::Finished
        ));
        // Chunk locals are not globals: `r` is not visible to
        // `eval` after the run, but the script printed it.
        assert!(eng.logs().iter().any(|l| l.contains("16")));
        assert_eq!(eng.eval("r").unwrap(), Value::Nil);
    }

    #[test]
    fn debug_basic_breakpoint_maps_to_basic_line() {
        // Basic line 3 is the PRINT; the transpiler is
        // line-preserving, so the breakpoint stops on Basic line 3
        // and the locals show the Basic variable.
        let eng = engine();
        let src = "LET x = 40\nLET y = 2\nPRINT x + y\n";
        let outcome = eng
            .debug_start("basic.sb", ScriptLanguage::Basic, src, &bp(&[3]))
            .expect("start");
        let DebugOutcome::Paused(p) = outcome else {
            panic!("expected pause at Basic line 3, got {outcome:?}");
        };
        assert_eq!(p.line, 3);
        assert_eq!(eng.debug_eval_watch("x + y").unwrap(), "42");
        assert!(matches!(
            eng.debug_continue().expect("continue"),
            DebugOutcome::Finished
        ));
        assert!(eng.logs().iter().any(|l| l.contains("42")));
    }

    #[test]
    fn debug_basic_event_action_breakpoint_maps_to_basic_line() {
        let eng = engine();
        let src = "ON START\nADD SCORE 5\nENDON\n";
        let outcome = eng
            .debug_start("event.sb", ScriptLanguage::Basic, src, &bp(&[2]))
            .expect("start");
        let DebugOutcome::Paused(p) = outcome else {
            panic!("expected pause on the event action line, got {outcome:?}");
        };
        assert_eq!(p.line, 2);
        assert!(matches!(
            eng.debug_continue().expect("continue"),
            DebugOutcome::Finished
        ));
    }

    #[test]
    fn debug_failed_run_reports_error() {
        let eng = engine();
        let src = "local x = 1\nerror(\"boom\")\n";
        let outcome = eng
            .debug_start("fail.lua", ScriptLanguage::Lua, src, &no_bp())
            .expect("start");
        let DebugOutcome::Failed(msg) = outcome else {
            panic!("expected failure, got {outcome:?}");
        };
        assert!(msg.contains("boom"), "got: {msg}");
        assert!(!eng.debug_active());
    }

    #[test]
    fn debug_lua_and_basic_infinite_loops_hit_the_instruction_budget() {
        let eng = engine();
        let lua = eng
            .debug_start(
                "loop.lua",
                ScriptLanguage::Lua,
                "while true do end",
                &no_bp(),
            )
            .unwrap();
        let DebugOutcome::Failed(lua_error) = lua else {
            panic!("Lua loop should be stopped by the instruction budget, got {lua:?}");
        };
        assert!(
            lua_error.contains("instruction budget exceeded"),
            "{lua_error}"
        );

        let basic = eng
            .debug_start(
                "loop.basic",
                ScriptLanguage::Basic,
                "WHILE TRUE\nWEND",
                &no_bp(),
            )
            .unwrap();
        let DebugOutcome::Failed(basic_error) = basic else {
            panic!("Basic loop should be stopped by the instruction budget, got {basic:?}");
        };
        assert!(
            basic_error.contains("instruction budget exceeded"),
            "{basic_error}"
        );
    }

    #[test]
    fn infinite_watch_expression_hits_the_instruction_budget() {
        let eng = engine();
        let outcome = eng
            .debug_start(
                "watch-loop.lua",
                ScriptLanguage::Lua,
                "local x = 1\nlocal y = 2\n",
                &bp(&[1]),
            )
            .unwrap();
        assert!(matches!(outcome, DebugOutcome::Paused(_)));

        let result = eng
            .debug_eval_watch("(function() while true do end end)()")
            .unwrap();
        assert!(
            result.contains("instruction budget exceeded"),
            "watch should stop at the execution budget: {result}"
        );
        assert!(
            eng.debug_active(),
            "watch failure must not discard the pause"
        );
        eng.debug_stop();
    }

    #[test]
    fn debug_stop_abandons_a_paused_run() {
        let eng = engine();
        let src = "local x = 1\nlocal y = 2\n";
        let outcome = eng
            .debug_start("stop.lua", ScriptLanguage::Lua, src, &bp(&[1]))
            .expect("start");
        assert!(matches!(outcome, DebugOutcome::Paused(_)));
        assert!(eng.debug_active());
        eng.debug_stop();
        assert!(!eng.debug_active());
        assert!(eng.debug_pause().is_none());
        assert!(eng
            .debug_continue()
            .unwrap_err()
            .to_string()
            .contains("no debug session"));
    }

    #[test]
    fn debug_second_start_while_running_is_an_error() {
        let eng = engine();
        let src = "local x = 1\nlocal y = 2\n";
        let outcome = eng
            .debug_start("a.lua", ScriptLanguage::Lua, src, &bp(&[1]))
            .expect("start");
        assert!(matches!(outcome, DebugOutcome::Paused(_)));
        let err = eng
            .debug_start("b.lua", ScriptLanguage::Lua, src, &no_bp())
            .unwrap_err();
        assert!(err.to_string().contains("already running"));
        eng.debug_stop();
    }
}
