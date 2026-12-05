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
//!   returns to Rust. Measured in mlua 0.11.6 / Lua 5.4 (6
//!   consecutive yields of `local a = 1 local b = 2 local c = 3
//!   for i = 1, 6 do local _ = i * 2 end print(a, b, c)`):
//!   post-yield `debug.getlocal` sweeps corrupt the suspended
//!   coroutine itself, not just the reads — the FIRST sweep reads
//!   true and leaves the running values intact, but a SECOND
//!   sweep shifts the first local by +1 (`a` reads 2, then 3,
//!   4, 5 on later sweeps; the running code finally prints
//!   `6 2 3` instead of `1 2 3`), and each further sweep shifts
//!   it by another +1. A script that is never swept reads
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
//! * **Conditional breakpoints.** A breakpoint may carry a
//!   condition expression, evaluated in the debuggee in the paused
//!   frame's scope (the same wrapper-function mechanism as a
//!   watch, with the same execution budget). A false / nil /
//!   erroring condition does NOT pause: the hook still yields at
//!   the line, the session evaluates the condition against the
//!   snapshot scope and immediately resumes, so the script keeps
//!   running. Every encounter still counts as a hit (see below).
//! * **Hit counts.** The hook counts every encounter of a
//!   breakpoint line, condition or not. [`ScriptEngine::debug_hit_counts`]
//!   reports the per-line counts; the panel displays them next to
//!   the breakpoint gutter.
//! * **Deferred pauses.** mlua only yields from a hook when the
//!   thread is yieldable at that point, and silently ignores the
//!   yield otherwise (mlua 0.11.6 `state.rs`: `lua_isyieldable`
//!   check, "We can yield only at yieldable points, otherwise
//!   ignore and continue"). A breakpoint inside a Lua function a
//!   C function calls back into (e.g. a `table.sort` comparator)
//!   therefore does not stop at its own line. The hook records
//!   the pause it tried to take (`pending_pause`); the next hook
//!   invocation proves the yield was ignored (a suspended
//!   coroutine fires no more hooks), so the hook retries the
//!   pause at that next line event — the first yieldable point
//!   after the breakpoint line, still inside the same logical
//!   step. The resulting pause is marked `deferred` in
//!   [`PauseInfo`]: its line is the line where the pause finally
//!   landed, not the breakpoint line. If the script finishes
//!   before any later hook event, the deferred pause never lands
//!   (the run simply finishes) — that is the honest limit of the
//!   mechanism, and it is why the panel shows the deferred line.
//! * **Pre-yield snapshots.** A script that yields by itself
//!   (`coroutine.yield` in user code) pauses with no hook
//!   snapshot — the fallback used to sweep the suspended
//!   coroutine's locals, which reads true once or twice but
//!   corrupts across repeated sweeps (see the module docs). The
//!   hook now snapshots at the `coroutine.yield` *call* (a C
//!   function named `yield`, detected in the Call event) —
//!   before the yield happens, while the coroutine is running —
//!   and the fallback uses that snapshot. As a backstop the
//!   fallback is allowed exactly one post-yield sweep per
//!   session (measured safe — a second sweep corrupts); after
//!   that it reuses the last cached scope rather than sweeping
//!   again, so repeated yields can never accumulate corruption. Honest scope note: the sandbox
//!   deliberately excludes the coroutine library (engine.rs),
//!   so user code cannot self-yield today — this whole path is
//!   defense-in-depth for a yield with no hook pause, and the
//!   repeated-yield test drives it with a synthetic yielding
//!   hook rather than `coroutine.yield`.
//! * **Tail calls are frame replacements.** A tail call
//!   (`return f()`) does NOT count as `depth += 1`: the caller's
//!   frame is replaced, so the single Ret event for the
//!   tail-called function balances the original Call's `+1`.
//!   Counting tail calls as calls made the depth read high on
//!   long tail-call chains and made step-over wait past the
//!   caller's next line (it never saw a line at or below the
//!   pause depth until the whole chain returned). Step-out is
//!   unaffected: the Ret still drops the depth by one, landing
//!   the caller at the depth it had before the call.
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
//! * A breakpoint inside a Lua function that a C function calls
//!   back into (e.g. a `table.sort` comparator) is DEFERRED, not
//!   skipped: the pause lands at the next yieldable line event
//!   after the breakpoint line (see "Deferred pauses" above) and
//!   is marked `deferred` in [`PauseInfo`]. If the script ends
//!   first, the pause never lands.
//! * A condition expression that errors never pauses (the error
//!   is kept in [`ScriptEngine::debug_last_condition_error`]);
//!   a condition may not assign to locals (it is evaluated as an
//!   expression in the paused scope, like a watch).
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
    /// True when the pause was deferred: the hook's yield at the
    /// breakpoint line was ignored (non-yieldable point, e.g.
    /// inside a C-called-back Lua function) and the pause landed
    /// at the next yieldable line event instead, so `line` is
    /// that later line, not the breakpoint line.
    pub deferred: bool,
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
    /// Breakpoint lines -> condition expression (`None` =
    /// unconditional). Evaluated in the debuggee after the pause
    /// (see `debug_resume_checked`); a false condition resumes.
    breakpoints: HashMap<usize, Option<String>>,
    mode: DebugMode,
    pause_depth: usize,
    depth: usize,
    paused: Option<(PauseReason, usize, usize)>,
    /// A pause the hook tried to take whose yield was ignored
    /// (non-yieldable point): (reason, breakpoint line, depth).
    /// The next hook invocation proves the yield failed, so the
    /// hook retries the pause there. Cleared when a resume starts
    /// (the pause was consumed) and when the retry lands.
    pending_pause: Option<(PauseReason, usize, usize)>,
    /// Snapshot taken at a `coroutine.yield` call, before the
    /// yield — the script-yield fallback uses this instead of
    /// sweeping the suspended coroutine. Taken and consumed per
    /// resume (cleared when a resume starts).
    pre_yield_snapshot: Option<(PauseInfo, Vec<(String, Value)>)>,
    /// Encounters per breakpoint line (condition or not).
    hits: HashMap<usize, u64>,
    /// The latest condition-evaluation error, if any (a
    /// condition that errors never pauses).
    last_condition_error: Option<String>,
    /// True while the hook is reading the snapshot (nested debug
    /// calls fire the hook again — they must return at once).
    busy: bool,
    /// Snapshot read inside the hook at the pause.
    snapshot: Option<(PauseInfo, Vec<(String, Value)>)>,
}

#[cfg(not(target_family = "wasm"))]
impl DebugControl {
    fn new(breakpoints: HashMap<usize, Option<String>>) -> Self {
        Self {
            breakpoints,
            mode: DebugMode::Run,
            pause_depth: 0,
            depth: 0,
            paused: None,
            pending_pause: None,
            pre_yield_snapshot: None,
            hits: HashMap::new(),
            last_condition_error: None,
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
    /// Post-yield snapshot sweeps taken so far this session
    /// (the script-yield fallback). Capped — after the cap the
    /// fallback reuses the cached scope instead of sweeping
    /// again, so repeated yields cannot accumulate corruption.
    yield_sweeps: usize,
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
        let conditional: HashMap<usize, Option<String>> =
            breakpoints.iter().map(|line| (*line, None)).collect();
        self.debug_start_with_conditions(name, language, source, &conditional)
    }

    /// Like [`debug_start`](Self::debug_start), but each
    /// breakpoint line may carry a condition expression
    /// (`None` = unconditional). A condition is evaluated in the
    /// debuggee in the paused frame's scope after the hook
    /// pauses; a false / nil / erroring condition resumes
    /// immediately, so the script does not stop there — but the
    /// encounter still counts as a hit.
    pub fn debug_start_with_conditions(
        &self,
        name: &str,
        language: ScriptLanguage,
        source: &str,
        breakpoints: &HashMap<usize, Option<String>>,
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
                // Deferred pause retry: a pending pause means the
                // hook tried to yield at an earlier event and the
                // yield was silently ignored (non-yieldable point)
                // — otherwise this hook would not be firing at all.
                // Retry the pause at this event (Line / Count
                // only, so the depth accounting below stays clean).
                // If the yield is ignored again, the pending pause
                // stays set and the next event retries once more.
                if matches!(debug.event(), DebugEvent::Line | DebugEvent::Count) {
                    let pending = ctrl.lock().unwrap().pending_pause;
                    if let Some((reason, bp_line, _bp_depth)) = pending {
                        let line = debug.current_line().unwrap_or(bp_line);
                        // The pause lands at this line, at the
                        // depth the coroutine is at NOW (the
                        // breakpoint's depth is stale — the
                        // comparator frame is gone by the time a
                        // yieldable point arrives).
                        let depth = ctrl.lock().unwrap().depth;
                        return take_pause(
                            lua,
                            &thread_for_hook,
                            &ctrl,
                            reason,
                            line,
                            depth,
                            true,
                        );
                    }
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
                    DebugEvent::Call => {
                        // A `coroutine.yield` call in user code:
                        // snapshot NOW, before the yield, while
                        // the coroutine is running — the resume
                        // fallback uses this instead of sweeping
                        // the suspended coroutine (see the module
                        // docs). The called function is a C
                        // function named `yield`; a Lua function
                        // the user happened to name `yield` is
                        // not one. At a Call event the callee's
                        // frame is on top, so the caller's frame
                        // is level 2 (the nested debug call
                        // itself is level 0, the callee level 1).
                        let is_yield = debug.names().name.as_deref() == Some("yield")
                            && debug.source().what == "C";
                        let depth = ctrl.lock().unwrap().depth;
                        if is_yield {
                            let line = debug.current_line().unwrap_or(0);
                            ctrl.lock().unwrap().busy = true;
                            let snapshot = read_pause_snapshot(
                                lua,
                                &thread_for_hook,
                                PauseReason::Step,
                                line,
                                depth,
                                2,
                            );
                            let mut c = ctrl.lock().unwrap();
                            c.busy = false;
                            if let Ok(s) = snapshot {
                                c.pre_yield_snapshot = Some(s);
                            }
                        }
                        ctrl.lock().unwrap().depth += 1;
                        Ok(VmState::Continue)
                    }
                    DebugEvent::TailCall => {
                        // A tail call REPLACES the caller's frame:
                        // the one Ret event for the tail-called
                        // function balances the original Call's
                        // +1, so the depth must not move here.
                        // Counting it (+1) made long tail-call
                        // chains read high and broke step-over
                        // across them; see the module docs.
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
                        let (mode, pause_depth, depth, is_bp) = {
                            let mut c = ctrl.lock().unwrap();
                            let is_bp = c.breakpoints.contains_key(&line);
                            if is_bp {
                                // Every encounter counts as a hit,
                                // condition or not.
                                *c.hits.entry(line).or_insert(0) += 1;
                            }
                            (c.mode, c.pause_depth, c.depth, is_bp)
                        };
                        let should_pause = match mode {
                            DebugMode::Run => is_bp,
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
                        take_pause(lua, &thread_for_hook, &ctrl, reason, line, depth, false)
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
            yield_sweeps: 0,
        };
        let outcome = self.debug_resume_checked(&mut active, DebugMode::Run)?;
        // Keep the session alive while paused; a finished / failed
        // run has no coroutine left to resume.
        if matches!(outcome, DebugOutcome::Paused(_)) {
            *self.debug.borrow_mut() = Some(active);
        }
        Ok(outcome)
    }

    /// Per-line breakpoint hit counts for the live session
    /// (empty when no session is running).
    pub fn debug_hit_counts(&self) -> HashMap<usize, u64> {
        self.debug
            .borrow()
            .as_ref()
            .map(|a| a.control.lock().unwrap().hits.clone())
            .unwrap_or_default()
    }

    /// The latest conditional-breakpoint evaluation error, if
    /// any (a condition that errors never pauses).
    pub fn debug_last_condition_error(&self) -> Option<String> {
        self.debug
            .borrow()
            .as_ref()
            .and_then(|a| a.control.lock().unwrap().last_condition_error.clone())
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
        let outcome = self.debug_resume_checked(&mut active, mode)?;
        if matches!(outcome, DebugOutcome::Paused(_)) {
            *self.debug.borrow_mut() = Some(active);
        }
        Ok(outcome)
    }

    /// Resume, then apply conditional breakpoints: a pause at a
    /// breakpoint line whose condition evaluates false in the
    /// paused scope is NOT a stop — resume again (in Run mode)
    /// until a pause with a true / unconditional breakpoint, a
    /// step pause, completion, or an error. The hook already
    /// counted the encounter as a hit. Evaluation runs on the
    /// snapshot scope with the watch execution budget, never by
    /// re-reading the coroutine.
    fn debug_resume_checked(
        &self,
        active: &mut ActiveDebug,
        mode: DebugMode,
    ) -> Result<DebugOutcome, ScriptError> {
        let mut outcome = self.debug_resume_inner(active, mode)?;
        loop {
            let DebugOutcome::Paused(pause) = &outcome else {
                return Ok(outcome);
            };
            if pause.reason != PauseReason::Breakpoint {
                return Ok(outcome);
            }
            let condition = {
                let c = active.control.lock().unwrap();
                c.breakpoints.get(&pause.line).cloned().flatten()
            };
            let Some(expr) = condition else {
                return Ok(outcome);
            };
            // Evaluate in the paused frame's scope (the snapshot
            // the hook took). `eval_in_scope` returns the raw
            // value so Lua truthiness is exact (only nil/false
            // are false — the number 0 and the string "false"
            // are true).
            let scope = active.cached_scope.clone();
            match self.eval_in_scope(&scope, &expr) {
                Ok(Value::Nil) | Ok(Value::Boolean(false)) => {
                    // Condition false: keep running.
                }
                Ok(_) => return Ok(outcome),
                Err(e) => {
                    active.control.lock().unwrap().last_condition_error =
                        Some(e.to_string());
                    // An erroring condition never pauses.
                }
            }
            outcome = self.debug_resume_inner(active, DebugMode::Run)?;
        }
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
            // A pause recorded before this resume was consumed
            // (or never landed); a snapshot taken at a yield call
            // in an earlier resume belongs to that resume, not
            // this one.
            c.pending_pause = None;
            c.pre_yield_snapshot = None;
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
                        None => {
                            // Script-yield fallback, in preference
                            // order (see the module docs):
                            // 1. the snapshot the hook took at the
                            //    `coroutine.yield` call, before
                            //    the yield — running-coroutine
                            //    reads, always true;
                            // 2. one post-yield sweep, while the
                            //    session is still under the sweep
                            //    cap (a single sweep reads true);
                            // 3. the last cached scope, refreshed
                            //    with the current line/depth —
                            //    stale, but never corrupt, and it
                            //    keeps repeated yields from
                            //    accumulating bad reads.
                            if let Some(s) = {
                                let mut c = active.control.lock().unwrap();
                                c.pre_yield_snapshot.take()
                            } {
                                s
                            } else if active.yield_sweeps < MAX_POST_YIELD_SWEEPS {
                                active.yield_sweeps += 1;
                                self.debug_snapshot(&active.thread, reason, line, depth)?
                            } else {
                                let locals = active
                                    .cached_scope
                                    .iter()
                                    .map(|(name, value)| LocalVar {
                                        name: name.clone(),
                                        value: value_to_string(value),
                                    })
                                    .collect();
                                let stack = active
                                    .last_pause
                                    .as_ref()
                                    .map(|p| p.stack.clone())
                                    .unwrap_or_default();
                                (
                                    PauseInfo {
                                        reason,
                                        line,
                                        depth,
                                        deferred: false,
                                        locals,
                                        stack,
                                    },
                                    active.cached_scope.clone(),
                                )
                            }
                        }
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
        match self.eval_in_scope(scope, expr) {
            Ok(value) => Ok(value_to_string(&value)),
            Err(e) => Ok(format!("error: {e}")),
        }
    }

    /// The raw-value form of [`eval_watch_in_scope`](Self::eval_watch_in_scope):
    /// returns the Lua value itself (so callers can test Lua
    /// truthiness exactly) and the error as an `Err` instead of
    /// an `"error: ..."` string. Same scope binding, same
    /// execution budget.
    fn eval_in_scope(
        &self,
        scope: &[(String, Value)],
        expr: &str,
    ) -> Result<Value, ScriptError> {
        let params = scope
            .iter()
            .map(|(n, _)| n.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let chunk = format!("return function({params}) return ({expr}) end");
        self.with_execution_budget(|| {
            let func: Function = self.lua.load(&chunk).eval()?;
            let args: Vec<Value> = scope.iter().map(|(_, v)| v.clone()).collect();
            func.call::<Value>(MultiValue::from_vec(args))
        })
        .map_err(ScriptError::from)
    }
}

/// Post-yield snapshot sweeps allowed per debug session before
/// the script-yield fallback stops sweeping the suspended
/// coroutine and reuses the last cached scope instead. Measured
/// (see the module docs): exactly ONE sweep reads true and
/// leaves the running values intact; a second sweep shifts the
/// first local by +1, and each further sweep by another +1.
/// The cap is 1, not 0, so the first fallback yield still gets
/// a true snapshot (the aliased-yield case, where the Call-event
/// detector misses `coroutine.yield` and no pre-yield snapshot
/// exists); later yields reuse the cached scope, so repeated
/// yields can never accumulate corruption.
#[cfg(not(target_family = "wasm"))]
const MAX_POST_YIELD_SWEEPS: usize = 1;

/// Take a pause from inside the hook: read the snapshot NOW,
/// while the coroutine is running (see the module docs — a
/// post-yield read corrupts after a few pauses), record where the
/// pause was taken, mark the pause as pending (the yield below
/// may be silently ignored at a non-yieldable point, in which
/// case the next hook invocation retries it), and return
/// [`VmState::Yield`]. The lock is dropped across the snapshot
/// read: the nested debug calls re-enter the hook, and they must
/// be able to take the lock to see `busy`.
/// Pause even if the snapshot read failed — the breakpoint must
/// stop execution; the panel then shows an empty inspection.
#[cfg(not(target_family = "wasm"))]
fn take_pause(
    lua: &mlua::Lua,
    thread: &Thread,
    ctrl: &Arc<Mutex<DebugControl>>,
    reason: PauseReason,
    line: usize,
    depth: usize,
    deferred: bool,
) -> mlua::Result<VmState> {
    ctrl.lock().unwrap().busy = true;
    let snapshot = read_pause_snapshot(lua, thread, reason, line, depth, 1);
    let mut c = ctrl.lock().unwrap();
    c.busy = false;
    c.snapshot = Some(match snapshot {
        Ok((mut pause, scope)) => {
            pause.deferred = deferred;
            (pause, scope)
        }
        Err(_) => (
            PauseInfo {
                reason,
                line,
                depth,
                deferred,
                locals: Vec::new(),
                stack: Vec::new(),
            },
            Vec::new(),
        ),
    });
    c.paused = Some((reason, line, depth));
    c.pending_pause = Some((reason, line, depth));
    Ok(VmState::Yield)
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

    pub fn debug_start_with_conditions(
        &self,
        _name: &str,
        _language: ScriptLanguage,
        _source: &str,
        _breakpoints: &HashMap<usize, Option<String>>,
    ) -> Result<DebugOutcome, ScriptError> {
        Err(ScriptError::LuaUnavailable)
    }

    pub fn debug_hit_counts(&self) -> HashMap<usize, u64> {
        HashMap::new()
    }

    pub fn debug_last_condition_error(&self) -> Option<String> {
        None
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
            deferred: false,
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
    fn debug_conditional_breakpoint_false_never_stops() {
        let eng = engine();
        let src = "local x = 1\nx = 2\nprint(x)\n";
        let mut cond = HashMap::new();
        cond.insert(2usize, Some("x > 5".to_string()));
        let outcome = eng
            .debug_start_with_conditions("cond-false.lua", ScriptLanguage::Lua, src, &cond)
            .expect("start");
        assert!(
            matches!(outcome, DebugOutcome::Finished),
            "false condition must not stop: {outcome:?}"
        );
        assert!(eng.logs().iter().any(|l| l.contains('2')));
        assert!(!eng.debug_active());
    }

    #[test]
    fn debug_conditional_breakpoint_true_stops_and_counts_hits() {
        let eng = engine();
        let src = "local x = 0\nfor i = 1, 3 do\n  x = x + i\nend\nprint(x)\n";
        let mut cond = HashMap::new();
        cond.insert(3usize, Some("x >= 3".to_string()));
        let outcome = eng
            .debug_start_with_conditions("cond-true.lua", ScriptLanguage::Lua, src, &cond)
            .expect("start");
        // Iterations 1-2 hit line 3 with x == 0, 1 (condition
        // false, no stop); iteration 3 hits it with x == 3.
        let DebugOutcome::Paused(pause) = outcome else {
            panic!("expected a pause once x >= 3, got {outcome:?}");
        };
        assert_eq!(pause.reason, PauseReason::Breakpoint);
        assert_eq!(pause.line, 3);
        assert!(!pause.deferred);
        assert_eq!(eng.debug_eval_watch("x").unwrap(), "3");
        assert_eq!(eng.debug_hit_counts().get(&3), Some(&3));
        assert!(matches!(
            eng.debug_continue().expect("continue"),
            DebugOutcome::Finished
        ));
        assert!(eng.logs().iter().any(|l| l.contains('6')));
    }

    #[test]
    fn debug_conditional_breakpoint_hit_counts_grow_across_pauses() {
        let eng = engine();
        let src = "local total = 0\nfor i = 1, 3 do\n  total = total + i\nend\nprint(total)\n";
        let mut outcome = eng
            .debug_start("hits.lua", ScriptLanguage::Lua, src, &bp(&[3]))
            .expect("start");
        for expected_hits in [1u64, 2, 3] {
            let DebugOutcome::Paused(pause) = outcome else {
                panic!("expected pause #{expected_hits}, got {outcome:?}");
            };
            assert_eq!(pause.line, 3);
            assert_eq!(eng.debug_hit_counts().get(&3), Some(&expected_hits));
            outcome = eng.debug_continue().expect("continue");
        }
        assert!(matches!(outcome, DebugOutcome::Finished));
        assert!(eng.logs().iter().any(|l| l.contains('6')));
    }

    #[test]
    fn debug_erroring_condition_never_pauses_and_reports_the_error() {
        let eng = engine();
        let src = "local x = 1\nx = 2\nx = 3\n";
        let mut cond = HashMap::new();
        cond.insert(2usize, Some("1 +".to_string()));
        cond.insert(3usize, None);
        let outcome = eng
            .debug_start_with_conditions("cond-err.lua", ScriptLanguage::Lua, src, &cond)
            .expect("start");
        // Line 2's condition errors (no stop); line 3's plain
        // breakpoint stops, and the error is still recorded.
        let DebugOutcome::Paused(pause) = outcome else {
            panic!("expected a pause at line 3, got {outcome:?}");
        };
        assert_eq!(pause.line, 3);
        assert!(
            eng.debug_last_condition_error()
                .is_some_and(|e| !e.is_empty()),
            "the condition error must be recorded"
        );
        assert!(matches!(
            eng.debug_continue().expect("continue"),
            DebugOutcome::Finished
        ));
    }

    #[test]
    fn debug_tail_call_chain_keeps_depth_flat_and_step_over_works() {
        let eng = engine();
        let src = "local function count(n)\n  if n == 0 then return 0 end\n  return count(n - 1)\nend\nlocal r = count(50)\nprint(r)\n";
        let outcome = eng
            .debug_start("tail.lua", ScriptLanguage::Lua, src, &bp(&[2]))
            .expect("start");
        let DebugOutcome::Paused(p) = outcome else {
            panic!("expected pause at line 2, got {outcome:?}");
        };
        // First entry: chunk (1) + count (1) = depth 2.
        assert_eq!(p.line, 2);
        assert_eq!(p.depth, 2);
        // Step over the `if` line: lands on the tail-call line,
        // still depth 2.
        let outcome = eng.debug_step_over().expect("step over");
        let DebugOutcome::Paused(p) = outcome else {
            panic!("expected pause at line 3, got {outcome:?}");
        };
        assert_eq!(p.line, 3);
        assert_eq!(p.depth, 2);
        // Step over the tail call itself: the next line event is
        // the next iteration's line 2 — depth must STILL be 2
        // (old code read 3 here and step-over waited for the
        // whole 50-deep chain to return).
        let outcome = eng.debug_step_over().expect("step over tail call");
        let DebugOutcome::Paused(p) = outcome else {
            panic!("expected pause at the next iteration, got {outcome:?}");
        };
        assert_eq!(p.line, 2);
        assert_eq!(p.depth, 2, "tail calls must not inflate depth");
        eng.debug_stop();
    }

    #[test]
    fn debug_repeated_script_yields_keep_true_locals() {
        // The sandbox deliberately excludes the coroutine library
        // (engine.rs: scripts cannot yield by themselves — the
        // library would let threads bypass the per-thread
        // instruction hooks), so a self-yield cannot come from
        // user code today. The script-yield fallback in
        // `debug_resume_inner` is defense-in-depth for a yield
        // with no hook pause, and this test drives it directly:
        // a synthetic hook yields at line 5 WITHOUT recording a
        // pause — exactly what a `coroutine.yield()` in user code
        // would look like to the resume layer — six times in a
        // row. Every pause must read the true locals (a=1, b=2,
        // c=3): the first resume may sweep the suspended
        // coroutine once (cap 1 — measured safe), later ones
        // must reuse the cached scope instead of sweeping again,
        // so the reads cannot accumulate the shift the old
        // unbounded sweep showed (second sweep onward). The
        // final print proves the running values stayed true.
        let eng = engine();
        let src = "local a = 1\nlocal b = 2\nlocal c = 3\nfor i = 1, 6 do\n  local _ = i * 2\nend\nprint(a, b, c)\n";
        let func: mlua::Function = eng.lua.load(src).set_name("yield.lua").into_function().unwrap();
        let thread = eng.lua.create_thread(func).unwrap();
        thread
            .set_hook(
                mlua::HookTriggers::new().every_line(),
                |_, debug| {
                    if debug.current_line() == Some(5) {
                        Ok(mlua::VmState::Yield)
                    } else {
                        Ok(mlua::VmState::Continue)
                    }
                },
            )
            .unwrap();
        let mut active = ActiveDebug {
            thread,
            control: Arc::new(Mutex::new(DebugControl::new(HashMap::new()))),
            last_pause: None,
            cached_scope: Vec::new(),
            yield_sweeps: 0,
        };
        for yield_no in 1..=6 {
            let outcome = eng
                .debug_resume_inner(&mut active, DebugMode::Run)
                .expect("resume");
            let DebugOutcome::Paused(pause) = outcome else {
                panic!("expected yield pause #{yield_no}, got {outcome:?}");
            };
            assert_eq!(pause.line, 5, "yield pause #{yield_no} line");
            assert!(pause
                .locals
                .iter()
                .any(|l| l.name == "a" && l.value == "1"));
            assert!(pause
                .locals
                .iter()
                .any(|l| l.name == "b" && l.value == "2"));
            assert!(pause
                .locals
                .iter()
                .any(|l| l.name == "c" && l.value == "3"));
        }
        assert_eq!(active.yield_sweeps, 1, "the sweep cap must bind");
        let outcome = eng
            .debug_resume_inner(&mut active, DebugMode::Run)
            .expect("resume");
        assert!(matches!(outcome, DebugOutcome::Finished));
        assert!(eng.logs().iter().any(|l| l.contains("1\t2\t3")));
    }










    #[test]
    fn debug_breakpoint_inside_sort_comparator_is_deferred_not_skipped() {
        let eng = engine();
        let src = "local t = {3, 1, 2}\nlocal function cmp(a, b)\n  return a < b\nend\ntable.sort(t, cmp)\nprint(t[1], t[2], t[3])\n";
        let outcome = eng
            .debug_start("sort.lua", ScriptLanguage::Lua, src, &bp(&[3]))
            .expect("start");
        // Either the hook yields directly inside the comparator
        // (line 3, not deferred) or the yield is ignored there
        // and the pause is deferred to the next yieldable line
        // (line 6, deferred). What must NOT happen is the
        // breakpoint being silently skipped: the run must pause.
        let DebugOutcome::Paused(pause) = outcome else {
            panic!("comparator breakpoint must pause (directly or deferred), got {outcome:?}");
        };
        assert!(
            (pause.line == 3 && !pause.deferred) || (pause.line == 6 && pause.deferred),
            "unexpected deferred pause: line {} deferred {}",
            pause.line,
            pause.deferred
        );
        assert!(matches!(
            eng.debug_continue().expect("continue"),
            DebugOutcome::Finished
        ));
        // `print` joins its args with tabs (engine.rs).
        assert!(eng.logs().iter().any(|l| l.contains("1\t2\t3")));
    }

    #[test]
    fn debug_start_while_a_session_runs_is_an_error() {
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
