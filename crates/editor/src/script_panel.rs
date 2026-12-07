//! Script panel — code editor for Lua + STANBEYOND Basic (v0.1).
//!
//! Both languages are first-class: the engine runs Lua directly and
//! STANBEYOND Basic through the real transpiler, and the panel edits,
//! runs and debugs both the same way.
//!
//! Design:
//! * **Same detection the engine uses.** The list comes from
//!   [`scripting::ScriptLoader`]: a recursive scan of the project's
//!   `scripts/` folder for `.lua` / `.sb` / `.wasm` files (sorted by
//!   relative path = load order), with optional `<stem>.manifest.json`
//!   manifests, enable/disable toggles and hot-reload. The panel
//!   never invents a second script list.
//! * **Canonical Basic extension is `.sb`** (the scripting crate's
//!   [`BASIC_EXTENSION`](scripting::BASIC_EXTENSION)). A `.basic`
//!   file also opens, edits and runs as Basic in this panel, but the
//!   engine's auto-detect loader only picks up `.sb` — so the panel
//!   saves new Basic scripts as `.sb` and says so in the UI.
//! * **Edit / save.** One script is open at a time as a text buffer.
//!   Saving writes the buffer to disk and re-scans so the new file
//!   shows up in the list immediately.
//! * **Run.** Runs the open buffer (unsaved edits included) or a
//!   listed entry through a real [`scripting::ScriptEngine`] on the
//!   editor's scene: Lua runs as-is, Basic is transpiled first,
//!   Wasm runs in the sandboxed WASI runtime (listed, not editable).
//!   The scene effect is real — a script that creates an object
//!   leaves it in the editor scene — and `print` output is captured
//!   in [`ScriptRun::logs`] (print tracing is the v0.1 debug story).
//! * **Debug.** A real step-through debugger ([`scripting::debugger`]):
//!   breakpoints per file (toggle by clicking a line in the shell /
//!   Android Scripts panel, persisted in the project JSON as
//!   `script_breakpoints`), step into / over / out, continue, stop,
//!   watches, locals and the call stack — for Lua AND STANBEYOND
//!   Basic (the transpiler is line-preserving, so a Basic breakpoint
//!   stops on the right Basic line). The session runs on a scratch
//!   [`scripting::ScriptEngine`] over a cloned scene and commits
//!   the scene back only on a clean finish — a failed run or a Stop
//!   discards the partial run (same atomicity rule as
//!   [`ScriptPanelState::run_open`]). [`BREAKPOINTS_SUPPORTED`] is
//!   `true` once the breakpoint tests pass (it is flipped only on
//!   proof, never on intent). Readable errors with line numbers
//!   remain the fallback: Lua errors come from mlua and carry the
//!   failing line; Basic errors come from the transpiler.
//! * **Live updates.** [`ScriptPanelState::refresh`] re-scans and
//!   reports added / removed / modified scripts (polling-based, the
//!   same mechanism as the Mods panel's watcher); [`hot_reload`]
//!   re-runs added + changed scripts, like the engine's loader.
//! * **Context help.** [`ScriptPanelState::context_help_at_cursor`]
//!   / [`ScriptPanelState::context_help_for_token`] look the token
//!   under the cursor (or a selected token) up in the bundled
//!   offline docs via `panels::docs` — local only, no model call,
//!   and `None` (show nothing) when no doc covers the token, never
//!   invented help. The shell renders the returned section once it
//!   tracks the cursor; the panel side is wired now.
//! * **Chat handoff.** [`ScriptPanelState::open_generated`] opens a
//!   script the chat AI generated (a ```lua or ```basic block from
//!   [`crate::chat::extract_lua_blocks`] / `extract_basic_blocks`)
//!   as an unsaved buffer for the user to review, edit, run and
//!   save. The chat does not write files by itself; the panel is
//!   where generated code lands when the user accepts it. (Wiring
//!   the chat's Send path to call this lives in the app-wiring
//!   phase — the panel side is ready now.)
//!
//! What is NOT here yet (honest list): the `run_lua` /
//! `run_basic` / `create_script` MCP tools and the `LUA-API.md`
//! reference — both are being written by parallel agents
//! (2026-11-27) and are not in `mcp-server` / `scripting` yet, so
//! the panel does not depend on them. Breakpoints and the
//! step-through debugger ARE here now (see the Debug bullet).

use crate::state::EditorState;
use scripting::{
    BreakpointMap, DebugOutcome, PauseInfo, ScriptChanges, ScriptEngine, ScriptEntry,
    ScriptLanguage, ScriptLoader,
};
use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::path::{Path, PathBuf};
use thiserror::Error;

/// Breakpoints ARE supported in v0.1 (flipped 2026-11-28, once
/// the breakpoint tests passed — `debug_start_pauses_at_breakpoint_*`,
/// `debug_step_over_*`, `debug_basic_breakpoint_*`,
/// `debug_failed_run_is_atomic`, `debug_stop_discards_partial_run`):
/// per-file breakpoints, step into / over / out, continue, stop,
/// watches, locals and the call stack, for Lua and STANBEYOND Basic.
/// Debugging is the panel's `debug_*` API over
/// [`scripting::debugger`]; readable errors (with line numbers) +
/// print tracing via [`ScriptRun::logs`] remain the fallback.
pub const BREAKPOINTS_SUPPORTED: bool = true;

/// Errors from the script panel.
#[derive(Debug, Error)]
pub enum ScriptPanelError {
    #[error("cannot read script file `{path}`: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("no script named `{0}` in this scripts folder")]
    NotFound(String),
    #[error("script `{0}` is a compiled .wasm plugin and cannot be edited as text")]
    CannotEditBinary(String),
    #[error("no script is open")]
    NoOpenScript,
    #[error("invalid script name `{0}` (use letters, digits, `_` and `-` only)")]
    InvalidName(String),
    #[error("unsupported script extension `.{0}` (use .lua, .sb or .basic)")]
    UnsupportedExtension(String),
    #[error("script error: {0}")]
    Script(#[from] scripting::ScriptError),
}

/// One syntax-highlight span inside a line (byte offsets).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HighlightSpan {
    pub start: usize,
    pub end: usize,
    pub kind: TokenKind,
}

/// What a highlight span is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    Keyword,
    String,
    Comment,
    Number,
    Plain,
}

/// One highlighted source line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HighlightedLine {
    /// 1-based line number.
    pub line_no: usize,
    pub text: String,
    /// Non-plain spans, in order. Gaps between spans are plain text.
    pub spans: Vec<HighlightSpan>,
}

/// The result of running one script.
#[derive(Debug, Clone)]
pub struct ScriptRun {
    /// File stem (or generated name) of the script that ran.
    pub name: String,
    pub language: ScriptLanguage,
    /// True when the script ran to completion.
    pub ok: bool,
    /// `print` output captured during the run (partial output is
    /// kept even when the script fails afterwards).
    pub logs: Vec<String>,
    /// The error, if the run failed (readable, with a line number
    /// for Lua syntax/runtime errors).
    pub error: Option<String>,
    /// True when the editor scene differs from before the run.
    pub scene_changed: bool,
}

/// One script open in the editor buffer.
#[derive(Debug, Clone)]
pub struct OpenScript {
    /// Where the buffer saves to.
    pub path: PathBuf,
    /// File stem.
    pub name: String,
    pub language: ScriptLanguage,
    pub contents: String,
    /// Contents as last saved (or as loaded); `dirty` is
    /// `contents != saved_contents`.
    saved_contents: String,
}

impl OpenScript {
    /// True when the buffer differs from what is on disk (or from
    /// what was loaded / generated).
    pub fn is_dirty(&self) -> bool {
        self.contents != self.saved_contents
    }

    /// True when the buffer has never been saved to disk.
    pub fn is_new(&self) -> bool {
        !self.path.is_file()
    }
}

/// Lua keywords highlighted by [`highlight_source`].
pub const LUA_KEYWORDS: &[&str] = &[
    "and", "break", "do", "else", "elseif", "end", "false", "for", "function", "goto", "if", "in",
    "local", "nil", "not", "or", "repeat", "return", "then", "true", "until", "while", "print",
    "require", "pairs", "ipairs",
];

/// STANBEYOND Basic keywords highlighted by [`highlight_source`]
/// (case-insensitive; the reference is `STANBEYOND-BASIC.md`).
pub const BASIC_KEYWORDS: &[&str] = &[
    "LET",
    "PRINT",
    "REM",
    "IF",
    "THEN",
    "ELSE",
    "ENDIF",
    "FOR",
    "TO",
    "STEP",
    "NEXT",
    "WHILE",
    "WEND",
    "CREATE",
    "MOVE",
    "SET",
    "DESTROY",
    "FUNCTION",
    "RETURN",
    "ENDFUNCTION",
    "END",
    "AND",
    "OR",
    "NOT",
    "TRUE",
    "FALSE",
    "SPRITE",
    "MODEL",
    "BOX",
    "LIGHT",
    "CAMERA",
    "TEXT",
    "DRAW",
    "RECT",
    "CIRCLE",
    "LINE",
    "DIRECTIONAL",
    "POINT",
    "SPOT",
];

/// Language for a file extension. `.basic` maps to Basic at the
/// panel level (the engine loader's canonical Basic extension is
/// `.sb` — see the module docs).
pub fn language_for_path(path: &Path) -> Option<ScriptLanguage> {
    match path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .as_deref()
    {
        Some("lua") => Some(ScriptLanguage::Lua),
        Some("sb") | Some("basic") => Some(ScriptLanguage::Basic),
        Some("wasm") => Some(ScriptLanguage::Wasm),
        _ => None,
    }
}

/// Canonical file extension for a language (Basic saves as `.sb`).
pub fn extension_for(language: ScriptLanguage) -> &'static str {
    match language {
        ScriptLanguage::Lua => scripting::LUA_EXTENSION,
        ScriptLanguage::Basic => scripting::BASIC_EXTENSION,
        ScriptLanguage::Wasm => scripting::WASM_EXTENSION,
    }
}

/// Starter template for a new script.
pub fn new_script_template(name: &str, language: ScriptLanguage) -> String {
    match language {
        ScriptLanguage::Lua => format!(
            "-- {name}.lua — STANBEYOND Spark script\n\
             -- Runs on the mlua engine with the scene API:\n\
             --   create_object(\"Name\", \"sprite\", x, y, z)\n\
             --   move_object(id, x, y, z)\n\
             --   set_property(id, \"visible\", true)\n\
             --   print(\"...\")\n\
             \n\
             print(\"Hello from {name}\")\n"
        ),
        ScriptLanguage::Basic => format!(
            "REM {name}.sb — STANBEYOND Basic\n\
             REM CREATE SPRITE \"Hero\", 0, 0\n\
             REM MOVE \"Hero\", 10, 20\n\
             \n\
             PRINT \"Hello from {name}\"\n"
        ),
        ScriptLanguage::Wasm => String::new(),
    }
}

/// Highlight one source text line by line. Keywords, strings,
/// comments and numbers get spans; everything else is plain.
/// Lua: `--` starts a comment (outside a string). Basic: a line
/// starting with `REM`, or `;` outside a string, starts a comment.
pub fn highlight_source(source: &str, language: ScriptLanguage) -> Vec<HighlightedLine> {
    let keywords: &[&str] = match language {
        ScriptLanguage::Lua => LUA_KEYWORDS,
        ScriptLanguage::Basic => BASIC_KEYWORDS,
        ScriptLanguage::Wasm => &[],
    };
    source
        .lines()
        .enumerate()
        .map(|(i, line)| HighlightedLine {
            line_no: i + 1,
            spans: highlight_line(line, keywords, language),
            text: line.to_string(),
        })
        .collect()
}

fn highlight_line(line: &str, keywords: &[&str], language: ScriptLanguage) -> Vec<HighlightSpan> {
    let bytes = line.as_bytes();
    let mut spans: Vec<HighlightSpan> = Vec::new();
    let mut i = 0usize;
    // Basic: a line starting with REM (case-insensitive) is a
    // whole-line comment.
    if language == ScriptLanguage::Basic {
        let trimmed = line.trim_start();
        let is_rem = trimmed
            .get(..3)
            .map(|s| s.eq_ignore_ascii_case("rem"))
            .unwrap_or(false)
            && (trimmed.len() == 3 || !trimmed.as_bytes()[3].is_ascii_alphanumeric());
        if is_rem {
            spans.push(HighlightSpan {
                start: line.len() - trimmed.len(),
                end: line.len(),
                kind: TokenKind::Comment,
            });
            return spans;
        }
    }
    while i < bytes.len() {
        let c = bytes[i] as char;
        // Lua line comment.
        if language == ScriptLanguage::Lua
            && c == '-'
            && i + 1 < bytes.len()
            && bytes[i + 1] == b'-'
        {
            spans.push(HighlightSpan {
                start: i,
                end: bytes.len(),
                kind: TokenKind::Comment,
            });
            break;
        }
        // Basic `;` comment (outside a string; the transpiler
        // treats `;` the same way on non-PRINT lines).
        if language == ScriptLanguage::Basic && c == ';' {
            spans.push(HighlightSpan {
                start: i,
                end: bytes.len(),
                kind: TokenKind::Comment,
            });
            break;
        }
        // String literal.
        if c == '"' || c == '\'' {
            let quote = bytes[i];
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(bytes.len());
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            spans.push(HighlightSpan {
                start,
                end: i,
                kind: TokenKind::String,
            });
            continue;
        }
        // Number.
        if c.is_ascii_digit() {
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_digit() || bytes[i] == b'.' || bytes[i] == b'_')
            {
                i += 1;
            }
            spans.push(HighlightSpan {
                start,
                end: i,
                kind: TokenKind::Number,
            });
            continue;
        }
        // Word: keyword or plain.
        if c.is_ascii_alphabetic() || c == '_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &line[start..i];
            let is_keyword = if language == ScriptLanguage::Basic {
                keywords.iter().any(|k| k.eq_ignore_ascii_case(word))
            } else {
                keywords.contains(&word)
            };
            if is_keyword {
                spans.push(HighlightSpan {
                    start,
                    end: i,
                    kind: TokenKind::Keyword,
                });
            }
            continue;
        }
        i += 1;
    }
    spans
}

/// A live debug session: a scratch [`ScriptEngine`] over a cloned
/// scene (committed back to the editor only on a clean finish),
/// the script being debugged, and the last pause. The engine owns
/// the coroutine + hook, so the session must live as long as the
/// run is paused; dropping it (Stop / finish / failure) ends the
/// run and discards the partial scene.
pub struct DebugSession {
    engine: ScriptEngine,
    /// Project-relative script key (e.g. `"hero.lua"`).
    key: String,
    name: String,
    last_pause: Option<PauseInfo>,
}

impl fmt::Debug for DebugSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DebugSession")
            .field("key", &self.key)
            .field("name", &self.name)
            .field("paused", &self.last_pause.is_some())
            .finish()
    }
}

/// The script panel: the `scripts/` list (from the engine's own
/// [`ScriptLoader`]) plus one open editor buffer, the last run
/// results, the breakpoint store, and the live debug session.
pub struct ScriptPanelState {
    loader: ScriptLoader,
    open: Option<OpenScript>,
    last_run: Option<ScriptRun>,
    last_batch: Vec<ScriptRun>,
    /// Breakpoints per script, keyed by the project-relative path
    /// (e.g. `"hero.lua"`, `"levels/intro.lua"`). Persisted in the
    /// project JSON (`Project::script_breakpoints`); the shell
    /// writes this snapshot on Save and restores it on Load.
    breakpoints: BreakpointMap,
    /// Condition expression per breakpoint line, keyed the same
    /// way as `breakpoints` (absent = unconditional). A
    /// condition is evaluated in the debuggee in the paused
    /// frame's scope; a false / nil / erroring condition does
    /// not stop. In-memory only in v0.1 (the project JSON has no
    /// field for conditions — see `Project::script_breakpoints`).
    conditions: HashMap<String, HashMap<usize, String>>,
    /// Hit counts per breakpoint line, keyed like `breakpoints`,
    /// pulled from the debug engine after every pause / finish /
    /// failure and kept for display after the session ends.
    breakpoint_hits: HashMap<String, HashMap<usize, u64>>,
    /// The latest conditional-breakpoint evaluation error, if
    /// any (a condition that errors never pauses).
    last_condition_error: Option<String>,
    /// Live debug session, if a script is paused mid-run.
    debug: Option<DebugSession>,
    /// Watch expressions the user added (evaluated live against
    /// the paused frame; kept across sessions).
    watches: Vec<String>,
    /// `print` output of the last finished / failed debug run
    /// (the live session's logs while one is running; see
    /// [`debug_logs`](Self::debug_logs)).
    last_debug_logs: Vec<String>,
    /// One-line human status of the last debug action, for the UI
    /// ("Debug paused at line 4", "Debug failed: boom", ...).
    debug_message: Option<String>,
}

impl fmt::Debug for ScriptPanelState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScriptPanelState")
            .field("dir", &self.loader.dir())
            .field("entries", &self.loader.entries().len())
            .field("open", &self.open.as_ref().map(|o| o.name.clone()))
            .field("last_run_ok", &self.last_run.as_ref().map(|r| r.ok))
            .field("breakpoint_scripts", &self.breakpoints.len())
            .field("debug_active", &self.debug.is_some())
            .finish()
    }
}

impl Default for ScriptPanelState {
    fn default() -> Self {
        Self::new("scripts")
    }
}

impl ScriptPanelState {
    /// New panel state for a scripts folder. Scans it immediately;
    /// a missing folder is not an error (a fresh project has no
    /// `scripts/` yet) — the list is just empty.
    pub fn new(dir: impl AsRef<Path>) -> Self {
        let mut loader = ScriptLoader::new(dir);
        let _ = loader.discover();
        Self {
            loader,
            open: None,
            last_run: None,
            last_batch: Vec::new(),
            breakpoints: HashMap::new(),
            conditions: HashMap::new(),
            breakpoint_hits: HashMap::new(),
            last_condition_error: None,
            debug: None,
            watches: Vec::new(),
            last_debug_logs: Vec::new(),
            debug_message: None,
        }
    }

    /// The scripts folder this panel scans.
    pub fn scripts_dir(&self) -> &Path {
        self.loader.dir()
    }

    /// Re-scan the folder. Same list the engine sees.
    pub fn discover(&mut self) {
        let _ = self.loader.discover();
    }

    /// Re-scan and report what changed since the last scan
    /// (added / removed / modified, by relative path). Polling-based
    /// live detection for v0.1: the shell calls this on a timer or
    /// on focus — the same mechanism as the Mods panel watcher.
    pub fn refresh(&mut self) -> Result<ScriptChanges, ScriptPanelError> {
        Ok(self.loader.refresh()?)
    }

    /// Current detected scripts (sorted by relative path = load
    /// order). Empty until the first scan (done in [`new`](Self::new)).
    pub fn entries(&self) -> &[ScriptEntry] {
        self.loader.entries()
    }

    /// Enable / disable a script by file stem or relative path
    /// (e.g. `"hero"` or `"levels/intro.lua"`). Returns false when
    /// no entry matches. In-memory only in v0.1; persist by writing
    /// `"enabled": false` into the script's manifest (see
    /// [`scripting::ScriptLoader::set_enabled`]).
    pub fn set_enabled(&mut self, name_or_path: &str, enabled: bool) -> bool {
        self.loader.set_enabled(name_or_path, enabled)
    }

    /// The script currently open in the editor buffer, if any.
    pub fn open_script(&self) -> Option<&OpenScript> {
        self.open.as_ref()
    }

    /// Snapshot the open Lua or STANBEYOND Basic buffer for editor Play.
    /// Unsaved edits are intentional; Wasm plugins cannot be opened here.
    pub fn play_source(&self) -> Option<crate::PlayScriptSource> {
        let open = self.open.as_ref()?;
        match open.language {
            ScriptLanguage::Lua | ScriptLanguage::Basic => Some(crate::PlayScriptSource {
                language: open.language,
                source: open.contents.clone(),
            }),
            ScriptLanguage::Wasm => None,
        }
    }

    /// True when the open buffer has unsaved changes.
    pub fn is_dirty(&self) -> bool {
        self.open.as_ref().map(|o| o.is_dirty()).unwrap_or(false)
    }

    /// Result of the most recent single run (or `None`).
    pub fn last_run(&self) -> Option<&ScriptRun> {
        self.last_run.as_ref()
    }

    /// Results of the most recent batch run (`run_all_enabled` /
    /// `hot_reload`).
    pub fn last_batch(&self) -> &[ScriptRun] {
        &self.last_batch
    }

    fn validate_name(name: &str) -> Result<(), ScriptPanelError> {
        if name.is_empty()
            || name == "."
            || name == ".."
            || name.contains('/')
            || name.contains('\\')
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Err(ScriptPanelError::InvalidName(name.to_string()));
        }
        Ok(())
    }

    /// Open a script file for editing. `path` may be absolute or
    /// relative to the scripts folder. `.lua` and `.sb` / `.basic`
    /// open as text; `.wasm` is rejected (binary plugin — listed,
    /// not editable).
    pub fn open(&mut self, path: impl AsRef<Path>) -> Result<(), ScriptPanelError> {
        let given = path.as_ref();
        let full = if given.is_absolute() {
            given.to_path_buf()
        } else {
            self.loader.dir().join(given)
        };
        let language = language_for_path(&full).ok_or_else(|| {
            ScriptPanelError::UnsupportedExtension(
                full.extension()
                    .map(|e| e.to_string_lossy().to_string())
                    .unwrap_or_default(),
            )
        })?;
        if language == ScriptLanguage::Wasm {
            return Err(ScriptPanelError::CannotEditBinary(
                full.display().to_string(),
            ));
        }
        let contents = std::fs::read_to_string(&full).map_err(|e| ScriptPanelError::Io {
            path: full.display().to_string(),
            source: e,
        })?;
        let name = full
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        self.open = Some(OpenScript {
            path: full,
            name,
            language,
            saved_contents: contents.clone(),
            contents,
        });
        Ok(())
    }

    /// Open a script the chat AI generated as an unsaved buffer for
    /// the user to review, edit, run and save. This is the chat ->
    /// script handoff: the chat hands the panel a (name, language,
    /// source) triple from a fenced ```lua / ```basic block; the
    /// panel does NOT write any file until the user saves. When a
    /// file with the name already exists, a `-2`, `-3`, … suffix is
    /// picked so nothing is silently overwritten.
    pub fn open_generated(
        &mut self,
        name: &str,
        language: ScriptLanguage,
        source: &str,
    ) -> Result<&OpenScript, ScriptPanelError> {
        Self::validate_name(name)?;
        if language == ScriptLanguage::Wasm {
            return Err(ScriptPanelError::CannotEditBinary(name.to_string()));
        }
        let ext = extension_for(language);
        let mut candidate = format!("{name}.{ext}");
        let mut n = 2;
        loop {
            let on_disk = self.loader.dir().join(&candidate).exists();
            let open_matches = self
                .open
                .as_ref()
                .and_then(|o| o.path.file_name())
                .map(|f| f.to_string_lossy().into_owned() == candidate)
                .unwrap_or(false);
            if !on_disk && !open_matches {
                break;
            }
            candidate = format!("{name}-{n}.{ext}");
            n += 1;
        }
        let path = self.loader.dir().join(candidate);
        self.open = Some(OpenScript {
            path,
            name: name.to_string(),
            language,
            saved_contents: String::new(),
            contents: source.to_string(),
        });
        Ok(self.open.as_ref().unwrap())
    }

    /// Start a new empty script with the starter template, as an
    /// unsaved buffer (same collision rule as [`open_generated`](Self::open_generated)).
    pub fn new_script(
        &mut self,
        name: &str,
        language: ScriptLanguage,
    ) -> Result<&OpenScript, ScriptPanelError> {
        let template = new_script_template(name, language);
        self.open_generated(name, language, &template)
    }

    /// Replace the open buffer's text. Marks it dirty when it
    /// differs from the last saved contents.
    pub fn set_contents(&mut self, contents: &str) -> Result<(), ScriptPanelError> {
        let open = self.open.as_mut().ok_or(ScriptPanelError::NoOpenScript)?;
        open.contents = contents.to_string();
        Ok(())
    }

    /// Save the open buffer to disk (creating parent folders) and
    /// re-scan so the file shows up in the list immediately.
    /// Returns the path written.
    pub fn save(&mut self) -> Result<PathBuf, ScriptPanelError> {
        let (path, contents) = match &self.open {
            Some(o) => (o.path.clone(), o.contents.clone()),
            None => return Err(ScriptPanelError::NoOpenScript),
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| ScriptPanelError::Io {
                path: parent.display().to_string(),
                source: e,
            })?;
        }
        std::fs::write(&path, &contents).map_err(|e| ScriptPanelError::Io {
            path: path.display().to_string(),
            source: e,
        })?;
        if let Some(o) = self.open.as_mut() {
            o.saved_contents = contents;
        }
        self.discover();
        Ok(path)
    }

    /// Save the open buffer under a new name in the scripts folder
    /// (same language, same extension).
    pub fn save_as(&mut self, name: &str) -> Result<PathBuf, ScriptPanelError> {
        Self::validate_name(name)?;
        let language = self
            .open
            .as_ref()
            .ok_or(ScriptPanelError::NoOpenScript)?
            .language;
        let path = self
            .loader
            .dir()
            .join(format!("{name}.{}", extension_for(language)));
        if let Some(o) = self.open.as_mut() {
            o.path = path;
            o.name = name.to_string();
        }
        self.save()
    }

    /// Close the open buffer. Unsaved changes are DISCARDED — the
    /// shell must check [`is_dirty`](Self::is_dirty) first and ask
    /// the user when it matters.
    pub fn close(&mut self) {
        self.open = None;
    }

    /// Highlight the open buffer's contents (empty when nothing is
    /// open). The shell renders spans over plain text.
    pub fn highlighted_open(&self) -> Vec<HighlightedLine> {
        match &self.open {
            Some(o) => highlight_source(&o.contents, o.language),
            None => Vec::new(),
        }
    }

    /// Context help for the token under a byte offset in the open
    /// buffer: the identifier at / just before the offset (see
    /// [`crate::panels::docs::word_at`]) looked up in the bundled
    /// offline docs ([`crate::panels::docs::context_help_for_token`]).
    /// Local only — no model call, no network. Returns `None`
    /// when nothing is open, when the offset is not on an
    /// identifier, or when no bundled doc covers the token: the
    /// shell shows nothing in those cases, never invented help.
    /// The shell calls this once it tracks the cursor (cursor
    /// tracking is shell follow-up; this is the panel-side seam).
    pub fn context_help_at_cursor(&self, cursor_byte: usize) -> Option<docs::DocSection> {
        let open = self.open.as_ref()?;
        let word = crate::panels::docs::word_at(&open.contents, cursor_byte)?;
        crate::panels::docs::context_help_for_token(&word)
    }

    /// Context help for a selected token (e.g. a word the user
    /// highlighted / clicked in the open buffer): the bundled
    /// offline doc section for a Lua global (`create_object`), a
    /// Basic statement (`SET PHYSICS`) or a property key (`mass`),
    /// or `None` when no doc covers it. Local only — no model
    /// call, no network.
    pub fn context_help_for_token(&self, token: &str) -> Option<docs::DocSection> {
        crate::panels::docs::context_help_for_token(token)
    }

    /// Run the open buffer's contents (unsaved edits included)
    /// against the editor scene. A successful run writes the
    /// engine's scene back into the editor; a FAILED run leaves the
    /// editor scene untouched (atomic single run) but keeps any
    /// `print` output captured before the failure.
    pub fn run_open(&mut self, editor: &mut EditorState) -> Result<ScriptRun, ScriptPanelError> {
        let (name, language, source) = match &self.open {
            Some(o) => (o.name.clone(), o.language, o.contents.clone()),
            None => return Err(ScriptPanelError::NoOpenScript),
        };
        let run = run_source(editor, &name, language, &source);
        self.last_run = Some(run.clone());
        Ok(run)
    }

    /// Run one listed entry from disk (by file stem or relative
    /// path), through the loader — so disabled / incompatible /
    /// bad-manifest scripts fail cleanly and never execute, and
    /// Wasm entries run in the sandboxed WASI runtime. Same atomic
    /// scene rule as [`run_open`](Self::run_open).
    pub fn run_entry(
        &mut self,
        editor: &mut EditorState,
        name_or_path: &str,
    ) -> Result<ScriptRun, ScriptPanelError> {
        let entry = self
            .loader
            .entries()
            .iter()
            .find(|e| e.name == name_or_path || e.relative_path.to_string_lossy() == name_or_path)
            .cloned()
            .ok_or_else(|| ScriptPanelError::NotFound(name_or_path.to_string()))?;
        let run = run_entry_via_loader(editor, &self.loader, &entry);
        self.last_run = Some(run.clone());
        Ok(run)
    }

    /// Run every enabled entry in load order through ONE shared
    /// engine (the engine's real behaviour: scripts share state,
    /// one failing script never stops the rest, and a failed
    /// script's partial effects stay in the shared engine — unlike
    /// the atomic single runs above). The final scene is written
    /// back once at the end. Returns one [`ScriptRun`] per entry
    /// that was attempted (disabled / incompatible entries are
    /// reported as failed runs with the reason, not skipped
    /// silently).
    pub fn run_all_enabled(&mut self, editor: &mut EditorState) -> Vec<ScriptRun> {
        let runs = run_entries_shared(editor, &self.loader, self.loader.entries());
        self.last_batch = runs.clone();
        self.last_run = runs.last().cloned();
        runs
    }

    /// Hot-reload: re-scan, then re-run scripts that were ADDED or
    /// whose bytes changed since they last ran (same rule as the
    /// engine loader's `reload_changed`). Unchanged scripts are left
    /// alone. Returns one [`ScriptRun`] per re-run script (empty
    /// when nothing changed). Runs share one engine, like
    /// [`run_all_enabled`](Self::run_all_enabled).
    pub fn hot_reload(
        &mut self,
        editor: &mut EditorState,
    ) -> Result<Vec<ScriptRun>, ScriptPanelError> {
        let changes = self.loader.refresh()?;
        let mut wanted: Vec<ScriptEntry> = Vec::new();
        for entry in self.loader.entries() {
            if changes.added.contains(&entry.relative_path)
                || changes.modified.contains(&entry.relative_path)
            {
                wanted.push(entry.clone());
            }
        }
        let runs = run_entries_shared(editor, &self.loader, &wanted);
        self.last_batch = runs.clone();
        self.last_run = runs.last().cloned();
        Ok(runs)
    }

    // ---- Breakpoints + step-through debugger ---------------------

    /// Project-relative key for a script path (relative to the
    /// scripts folder when possible, else the file name). This is
    /// the key breakpoints are stored under, in the panel and in
    /// the project JSON.
    pub fn script_key_for_path(&self, path: &Path) -> String {
        if let Ok(rel) = path.strip_prefix(self.loader.dir()) {
            if !rel.as_os_str().is_empty() {
                return rel.to_string_lossy().to_string();
            }
        }
        // `open()` accepts absolute paths even when the loader was
        // configured with a relative scripts directory. Compare their
        // resolved forms so nested entries keep the same project key.
        if let (Ok(root), Ok(absolute_path)) = (
            std::fs::canonicalize(self.loader.dir()),
            std::fs::canonicalize(path),
        ) {
            if let Ok(rel) = absolute_path.strip_prefix(root) {
                if !rel.as_os_str().is_empty() {
                    return rel.to_string_lossy().to_string();
                }
            }
        }
        path.file_name()
            .map(|f| f.to_string_lossy().to_string())
            .unwrap_or_default()
    }

    /// Key of the open buffer, if a script is open.
    pub fn open_script_key(&self) -> Option<String> {
        self.open
            .as_ref()
            .map(|o| self.script_key_for_path(&o.path))
    }

    /// Toggle the breakpoint on `line` (1-based) of the script
    /// `key`. Returns true when the breakpoint is now SET, false
    /// when it was removed. An empty set is dropped from the map
    /// so the project JSON stays small.
    pub fn toggle_breakpoint(&mut self, key: &str, line: usize) -> bool {
        if line == 0 {
            return false;
        }
        let set = self.breakpoints.entry(key.to_string()).or_default();
        let now_set = if set.contains(&line) {
            set.remove(&line);
            false
        } else {
            set.insert(line);
            true
        };
        if self
            .breakpoints
            .get(key)
            .map(|b| b.is_empty())
            .unwrap_or(false)
        {
            self.breakpoints.remove(key);
        }
        now_set
    }

    /// Toggle the breakpoint on `line` of the OPEN script.
    /// Returns `None` when no script is open.
    pub fn toggle_breakpoint_for_open(&mut self, line: usize) -> Option<bool> {
        let key = self.open_script_key()?;
        Some(self.toggle_breakpoint(&key, line))
    }

    /// Breakpoints set on script `key` (empty when none).
    pub fn breakpoints_for(&self, key: &str) -> &BTreeSet<usize> {
        static EMPTY: BTreeSet<usize> = BTreeSet::new();
        self.breakpoints.get(key).unwrap_or(&EMPTY)
    }

    /// True when `line` of script `key` has a breakpoint.
    pub fn has_breakpoint(&self, key: &str, line: usize) -> bool {
        self.breakpoints
            .get(key)
            .map(|b| b.contains(&line))
            .unwrap_or(false)
    }

    /// The whole breakpoint store (for the shell to write into the
    /// project JSON on Save).
    pub fn breakpoints_snapshot(&self) -> BreakpointMap {
        self.breakpoints.clone()
    }

    /// Replace the breakpoint store (for the shell to restore from
    /// the project JSON on Load).
    pub fn restore_breakpoints(&mut self, map: BreakpointMap) {
        self.breakpoints = map;
    }

    /// True while a debug session is paused mid-run.
    pub fn debug_active(&self) -> bool {
        self.debug.is_some()
    }

    /// The current pause, if a session is paused.
    pub fn debug_pause(&self) -> Option<&PauseInfo> {
        self.debug.as_ref().and_then(|d| d.last_pause.as_ref())
    }

    /// `print` output captured by the live debug session so far,
    /// or by the last finished / failed run once the session has
    /// ended (a finished run's output must stay visible — dropping
    /// it with the session would lose the script's prints).
    pub fn debug_logs(&self) -> Vec<String> {
        match &self.debug {
            Some(d) => d.engine.logs(),
            None => self.last_debug_logs.clone(),
        }
    }

    /// One-line status of the last debug action, for the UI.
    pub fn debug_message(&self) -> Option<&str> {
        self.debug_message.as_deref()
    }

    /// Add a watch expression (evaluated live against the paused
    /// frame; duplicates ignored).
    pub fn add_watch(&mut self, expr: &str) {
        let expr = expr.trim().to_string();
        if !expr.is_empty() && !self.watches.contains(&expr) {
            self.watches.push(expr);
        }
    }

    /// Remove a watch by index. Returns false when out of range.
    pub fn remove_watch(&mut self, index: usize) -> bool {
        if index < self.watches.len() {
            self.watches.remove(index);
            true
        } else {
            false
        }
    }

    /// Watch expressions the user added.
    pub fn watches(&self) -> &[String] {
        &self.watches
    }

    /// Snapshot the watches (for the shell to write into
    /// `Project::script_watches` on Save).
    pub fn watches_snapshot(&self) -> Vec<String> {
        self.watches.clone()
    }

    /// Replace the watches (for the shell to restore from
    /// `Project::script_watches` on Load).
    pub fn restore_watches(&mut self, watches: Vec<String>) {
        self.watches = watches
            .into_iter()
            .map(|w| w.trim().to_string())
            .filter(|w| !w.is_empty())
            .collect::<Vec<_>>();
        self.watches.dedup();
    }

    /// Set (or clear, with `None`) the condition expression for
    /// the breakpoint on `line` of script `key`. Returns false
    /// when there is no breakpoint on that line — a condition
    /// without a breakpoint is meaningless.
    pub fn set_breakpoint_condition(
        &mut self,
        key: &str,
        line: usize,
        condition: Option<String>,
    ) -> bool {
        if !self.has_breakpoint(key, line) {
            return false;
        }
        match condition {
            Some(expr) if !expr.trim().is_empty() => {
                self.conditions
                    .entry(key.to_string())
                    .or_default()
                    .insert(line, expr.trim().to_string());
            }
            _ => {
                if let Some(per_script) = self.conditions.get_mut(key) {
                    per_script.remove(&line);
                    if per_script.is_empty() {
                        self.conditions.remove(key);
                    }
                }
            }
        }
        true
    }

    /// The condition expression for the breakpoint on `line` of
    /// script `key`, if one is set.
    pub fn breakpoint_condition(&self, key: &str, line: usize) -> Option<&str> {
        self.conditions
            .get(key)
            .and_then(|m| m.get(&line))
            .map(String::as_str)
    }

    /// Breakpoint lines of script `key` with their conditions,
    /// for the debug engine (`None` = unconditional).
    pub fn conditions_for(&self, key: &str) -> HashMap<usize, Option<String>> {
        self.breakpoints_for(key)
            .iter()
            .map(|line| {
                (
                    *line,
                    self.conditions
                        .get(key)
                        .and_then(|m| m.get(line))
                        .cloned(),
                )
            })
            .collect()
    }

    /// Hit count for the breakpoint on `line` of script `key`
    /// (0 when it has never been hit this session).
    pub fn hit_count(&self, key: &str, line: usize) -> u64 {
        self.breakpoint_hits
            .get(key)
            .and_then(|m| m.get(&line))
            .copied()
            .unwrap_or(0)
    }

    /// The latest conditional-breakpoint evaluation error, if
    /// any (a condition that errors never pauses).
    pub fn last_condition_error(&self) -> Option<&str> {
        self.last_condition_error.as_deref()
    }

    /// Current watch values: (expression, value or `"error: ..."`).
    /// Only live while a session is paused; otherwise each value
    /// is `"(not paused)"`.
    pub fn watch_values(&self) -> Vec<(String, String)> {
        match &self.debug {
            Some(d) if d.last_pause.is_some() => self
                .watches
                .iter()
                .map(|expr| {
                    let value = d
                        .engine
                        .debug_eval_watch(expr)
                        .unwrap_or_else(|e| format!("error: {e}"));
                    (expr.clone(), value)
                })
                .collect(),
            _ => self
                .watches
                .iter()
                .map(|expr| (expr.clone(), "(not paused)".to_string()))
                .collect(),
        }
    }

    /// Start debugging the OPEN buffer (unsaved edits included) on
    /// a scratch engine over a cloned scene. Runs until the first
    /// breakpoint, completion, or an error. Returns the outcome;
    /// a session is kept only while paused. A run that finishes
    /// immediately commits its scene to the editor; a failed run
    /// leaves the editor scene untouched (atomicity).
    pub fn debug_start_open(
        &mut self,
        editor: &mut EditorState,
    ) -> Result<DebugOutcome, ScriptPanelError> {
        let (key, name, language, source) = match &self.open {
            Some(o) => (
                self.script_key_for_path(&o.path),
                o.name.clone(),
                o.language,
                o.contents.clone(),
            ),
            None => return Err(ScriptPanelError::NoOpenScript),
        };
        self.debug_start_named(editor, &key, &name, language, &source)
    }

    /// Start debugging one listed entry from disk (by file stem or
    /// relative path). Same rules as [`debug_start_open`](Self::debug_start_open);
    /// a `.wasm` entry is rejected (it cannot be debugged as text).
    pub fn debug_start_entry(
        &mut self,
        editor: &mut EditorState,
        name_or_path: &str,
    ) -> Result<DebugOutcome, ScriptPanelError> {
        let entry = self
            .loader
            .entries()
            .iter()
            .find(|e| e.name == name_or_path || e.relative_path.to_string_lossy() == name_or_path)
            .cloned()
            .ok_or_else(|| ScriptPanelError::NotFound(name_or_path.to_string()))?;
        if entry.language == ScriptLanguage::Wasm {
            return Err(ScriptPanelError::CannotEditBinary(
                entry.relative_path.to_string_lossy().to_string(),
            ));
        }
        let path = self.loader.dir().join(&entry.relative_path);
        let source = std::fs::read_to_string(&path).map_err(|e| ScriptPanelError::Io {
            path: path.display().to_string(),
            source: e,
        })?;
        let key = entry.relative_path.to_string_lossy().to_string();
        self.debug_start_named(editor, &key, &entry.name, entry.language, &source)
    }

    fn debug_start_named(
        &mut self,
        editor: &mut EditorState,
        key: &str,
        name: &str,
        language: ScriptLanguage,
        source: &str,
    ) -> Result<DebugOutcome, ScriptPanelError> {
        if self.debug.is_some() {
            return Err(ScriptPanelError::Script(scripting::ScriptError::Debug(
                "a debug session is already running — stop it first".to_string(),
            )));
        }
        let breakpoints = self.conditions_for(key);
        let engine = ScriptEngine::with_scene(editor.scene.clone())?;
        let session = DebugSession {
            engine,
            key: key.to_string(),
            name: name.to_string(),
            last_pause: None,
        };
        let outcome = session
            .engine
            .debug_start_with_conditions(name, language, source, &breakpoints)?;
        Ok(self.settle_debug(editor, session, outcome))
    }

    /// Continue until the next breakpoint (or completion / error).
    pub fn debug_continue(
        &mut self,
        editor: &mut EditorState,
    ) -> Result<DebugOutcome, ScriptPanelError> {
        self.debug_resume(editor, |engine| engine.debug_continue())
    }

    /// Run until the next line executes (enters a called function).
    pub fn debug_step_into(
        &mut self,
        editor: &mut EditorState,
    ) -> Result<DebugOutcome, ScriptPanelError> {
        self.debug_resume(editor, |engine| engine.debug_step_into())
    }

    /// Run until the next line at or above the pause depth (steps
    /// over a called function).
    pub fn debug_step_over(
        &mut self,
        editor: &mut EditorState,
    ) -> Result<DebugOutcome, ScriptPanelError> {
        self.debug_resume(editor, |engine| engine.debug_step_over())
    }

    /// Run until the next line above the pause depth (returns to
    /// the caller, then stops).
    pub fn debug_step_out(
        &mut self,
        editor: &mut EditorState,
    ) -> Result<DebugOutcome, ScriptPanelError> {
        self.debug_resume(editor, |engine| engine.debug_step_out())
    }

    fn debug_resume(
        &mut self,
        editor: &mut EditorState,
        resume: impl FnOnce(&ScriptEngine) -> Result<DebugOutcome, scripting::ScriptError>,
    ) -> Result<DebugOutcome, ScriptPanelError> {
        let session = match self.debug.take() {
            Some(s) => s,
            None => {
                return Err(ScriptPanelError::Script(scripting::ScriptError::Debug(
                    "no debug session is paused — start one first".to_string(),
                )));
            }
        };
        let outcome = resume(&session.engine)?;
        Ok(self.settle_debug(editor, session, outcome))
    }

    /// Stop the session and drop the coroutine. The partial run is
    /// discarded — the editor scene is untouched (atomicity).
    pub fn debug_stop(&mut self) {
        if let Some(session) = self.debug.take() {
            session.engine.debug_stop();
        }
        self.debug_message = Some("Debug stopped — partial run discarded".to_string());
    }

    /// Settle a debug outcome: keep the session while paused,
    /// commit the scene on a clean finish, discard on failure.
    /// Hit counts and the latest condition error are pulled from
    /// the engine here — after the session drops they would be
    /// gone, but the panel keeps them for display.
    fn settle_debug(
        &mut self,
        editor: &mut EditorState,
        mut session: DebugSession,
        outcome: DebugOutcome,
    ) -> DebugOutcome {
        let hits = session.engine.debug_hit_counts();
        if !hits.is_empty() {
            self.breakpoint_hits
                .insert(session.key.clone(), hits);
        }
        if let Some(error) = session.engine.debug_last_condition_error() {
            self.last_condition_error = Some(error);
        }
        match &outcome {
            DebugOutcome::Paused(pause) => {
                self.debug_message = Some(if pause.deferred {
                    format!(
                        "Debug paused at line {} ({:?}, deferred breakpoint — landed at the next yieldable line)",
                        pause.line, pause.reason
                    )
                } else {
                    format!(
                        "Debug paused at line {} ({:?})",
                        pause.line, pause.reason
                    )
                });
                session.last_pause = Some(pause.clone());
                self.debug = Some(session);
            }
            DebugOutcome::Finished => {
                editor.scene = session.engine.scene();
                editor.script_draw_commands = session.engine.take_draw_commands();
                self.last_debug_logs = session.engine.logs();
                self.debug_message = Some(format!("Debug finished — {} committed", session.name));
                // Session drops here: the run is over.
            }
            DebugOutcome::Failed(msg) => {
                self.last_debug_logs = session.engine.logs();
                self.debug_message = Some(format!("Debug failed: {msg}"));
                // Session drops here: the partial run is discarded.
            }
        }
        outcome
    }
}

/// Run Lua/Basic source against the editor scene. Atomic: on
/// failure the editor scene is left untouched.
fn run_source(
    editor: &mut EditorState,
    name: &str,
    language: ScriptLanguage,
    source: &str,
) -> ScriptRun {
    let before = serde_json::to_string(&editor.scene).unwrap_or_default();
    let engine = match ScriptEngine::with_scene(editor.scene.clone()) {
        Ok(e) => e,
        Err(e) => {
            return ScriptRun {
                name: name.to_string(),
                language,
                ok: false,
                logs: Vec::new(),
                error: Some(e.to_string()),
                scene_changed: false,
            };
        }
    };
    let result = match language {
        ScriptLanguage::Lua => engine.load_source(source),
        ScriptLanguage::Basic => match scripting::transpile(source) {
            Ok(lua) => engine.load_source(&lua),
            Err(e) => Err(scripting::ScriptError::Basic(e)),
        },
        ScriptLanguage::Wasm => Err(scripting::ScriptError::WasmPluginNotFound(
            "a .wasm plugin cannot run from source text".to_string(),
        )),
    };
    match result {
        Ok(()) => {
            let logs = engine.logs();
            editor.script_draw_commands = engine.take_draw_commands();
            let after_scene = engine.scene();
            let after = serde_json::to_string(&after_scene).unwrap_or_default();
            let changed = after != before;
            editor.scene = after_scene;
            ScriptRun {
                name: name.to_string(),
                language,
                ok: true,
                logs,
                error: None,
                scene_changed: changed,
            }
        }
        Err(e) => ScriptRun {
            name: name.to_string(),
            language,
            ok: false,
            logs: engine.logs(),
            error: Some(e.to_string()),
            scene_changed: false,
        },
    }
}

/// Run one loader entry through the loader (respects disabled /
/// incompatible / Wasm). Atomic scene rule, like [`run_source`].
fn run_entry_via_loader(
    editor: &mut EditorState,
    loader: &ScriptLoader,
    entry: &ScriptEntry,
) -> ScriptRun {
    let before = serde_json::to_string(&editor.scene).unwrap_or_default();
    let engine = match ScriptEngine::with_scene(editor.scene.clone()) {
        Ok(e) => e,
        Err(e) => {
            return ScriptRun {
                name: entry.display_name().to_string(),
                language: entry.language,
                ok: false,
                logs: Vec::new(),
                error: Some(e.to_string()),
                scene_changed: false,
            };
        }
    };
    match loader.run(&engine, entry) {
        Ok(()) => {
            let logs = engine.logs();
            editor.script_draw_commands = engine.take_draw_commands();
            let after_scene = engine.scene();
            let after = serde_json::to_string(&after_scene).unwrap_or_default();
            let changed = after != before;
            editor.scene = after_scene;
            ScriptRun {
                name: entry.display_name().to_string(),
                language: entry.language,
                ok: true,
                logs,
                error: None,
                scene_changed: changed,
            }
        }
        Err(e) => ScriptRun {
            name: entry.display_name().to_string(),
            language: entry.language,
            ok: false,
            logs: engine.logs(),
            error: Some(e.to_string()),
            scene_changed: false,
        },
    }
}

/// Run several entries through one shared engine, capturing per
/// entry logs and scene changes. One failing entry never stops the
/// rest; the final scene is written back once.
fn run_entries_shared(
    editor: &mut EditorState,
    loader: &ScriptLoader,
    entries: &[ScriptEntry],
) -> Vec<ScriptRun> {
    let engine = match ScriptEngine::with_scene(editor.scene.clone()) {
        Ok(e) => e,
        Err(e) => {
            return entries
                .iter()
                .map(|entry| ScriptRun {
                    name: entry.display_name().to_string(),
                    language: entry.language,
                    ok: false,
                    logs: Vec::new(),
                    error: Some(e.to_string()),
                    scene_changed: false,
                })
                .collect();
        }
    };
    let mut runs = Vec::new();
    let mut successful_draw_commands = Vec::new();
    let mut had_success = false;
    for entry in entries {
        let before = serde_json::to_string(&engine.scene()).unwrap_or_default();
        // Each ScriptRun owns its own bounded log capture. The shared
        // engine history may otherwise be full and evict this entry's
        // messages before a length-based cursor can identify them.
        engine.clear_logs();
        let result = loader.run(&engine, entry);
        let entry_draw_commands = engine.take_draw_commands();
        let succeeded = result.is_ok();
        if succeeded {
            had_success = true;
            let remaining =
                scripting::MAX_SCRIPT_DRAW_COMMANDS.saturating_sub(successful_draw_commands.len());
            successful_draw_commands.extend(entry_draw_commands.into_iter().take(remaining));
        }
        let new_logs = engine.logs();
        let after = serde_json::to_string(&engine.scene()).unwrap_or_default();
        runs.push(ScriptRun {
            name: entry.display_name().to_string(),
            language: entry.language,
            ok: succeeded,
            logs: new_logs,
            error: result.err().map(|e| e.to_string()),
            scene_changed: after != before,
        });
    }
    if had_success {
        editor.script_draw_commands = successful_draw_commands;
    }
    editor.scene = engine.scene();
    runs
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_core::example_scene;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn tmp_scripts_dir() -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "stanbeyond-script-panel-test-{}-{}",
            std::process::id(),
            n
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn tmp_relative_scripts_dir() -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = PathBuf::from(format!(
            ".stanbeyond-script-panel-relative-test-{}-{}",
            std::process::id(),
            n
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(dir: &Path, rel: &str, contents: &str) -> PathBuf {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&path, contents).unwrap();
        path
    }

    fn editor() -> EditorState {
        EditorState::new(example_scene())
    }

    #[test]
    fn scan_lists_lua_basic_and_wasm_recursively() {
        let dir = tmp_scripts_dir();
        write(&dir, "hero.lua", "print(\"hero\")\n");
        write(&dir, "enemy.sb", "PRINT \"enemy\"\n");
        write(&dir, "notes.txt", "not a script\n");
        write(&dir, "levels/intro.lua", "print(\"intro\")\n");
        // A .wasm file is listed (not runnable as text, but detected).
        write(&dir, "plug.wasm", "\0asm\x01\0\0\0");
        let panel = ScriptPanelState::new(&dir);
        let names: Vec<&str> = panel.entries().iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&"hero"), "{names:?}");
        assert!(names.contains(&"enemy"), "{names:?}");
        assert!(names.contains(&"intro"), "{names:?}");
        assert!(names.contains(&"plug"), "{names:?}");
        assert!(!names.contains(&"notes"), "{names:?}");
        // Load order is relative-path sorted.
        let rels: Vec<String> = panel
            .entries()
            .iter()
            .map(|e| e.relative_path.to_string_lossy().to_string())
            .collect();
        let mut sorted = rels.clone();
        sorted.sort();
        assert_eq!(rels, sorted);
    }

    #[test]
    fn missing_scripts_dir_is_empty_not_error() {
        let dir = std::env::temp_dir().join(format!(
            "stanbeyond-script-panel-missing-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let panel = ScriptPanelState::new(&dir);
        assert!(panel.entries().is_empty());
    }

    #[test]
    fn enable_toggle_and_disabled_run_fails() {
        let dir = tmp_scripts_dir();
        write(&dir, "hero.lua", "print(\"hero\")\n");
        let mut panel = ScriptPanelState::new(&dir);
        assert!(panel.entries()[0].enabled);
        assert!(panel.set_enabled("hero", false));
        assert!(!panel.entries()[0].enabled);
        assert!(!panel.set_enabled("nope", true));
        let mut ed = editor();
        let run = panel.run_entry(&mut ed, "hero").unwrap();
        assert!(!run.ok);
        assert!(run.error.as_ref().unwrap().contains("disabled"));
        assert!(!run.scene_changed);
    }

    #[test]
    fn successful_entry_run_publishes_draw_commands() {
        let dir = tmp_scripts_dir();
        write(
            &dir,
            "entry.lua",
            "draw_rect(3, 4, 5, 6, 0.2, 0.4, 0.6, 1)\ndraw_circle(20, 30, 4, 1, 0, 0, 1)\n",
        );
        let mut panel = ScriptPanelState::new(&dir);
        let mut ed = editor();
        let run = panel.run_entry(&mut ed, "entry").unwrap();
        assert!(run.ok, "error: {:?}", run.error);
        assert!(matches!(
            ed.script_draw_commands.as_slice(),
            [
                scripting::ScriptDrawCommand::Rect { x: 3.0, .. },
                scripting::ScriptDrawCommand::Circle {
                    x: 20.0,
                    radius: 4.0,
                    ..
                }
            ]
        ));
    }

    #[test]
    fn open_edit_save_round_trip() {
        let dir = tmp_scripts_dir();
        write(&dir, "hero.lua", "print(\"one\")\n");
        let mut panel = ScriptPanelState::new(&dir);
        panel.open("hero.lua").unwrap();
        assert!(!panel.is_dirty());
        panel.set_contents("print(\"two\")\n").unwrap();
        assert!(panel.is_dirty());
        let saved = panel.save().unwrap();
        assert_eq!(saved, dir.join("hero.lua"));
        assert!(!panel.is_dirty());
        assert_eq!(std::fs::read_to_string(saved).unwrap(), "print(\"two\")\n");
    }

    #[test]
    fn play_source_uses_the_open_unsaved_lua_or_basic_buffer() {
        let dir = tmp_scripts_dir();
        let mut panel = ScriptPanelState::new(&dir);
        assert!(
            panel.play_source().is_none(),
            "no open script means physics-only Play"
        );

        let cases = [
            (
                ScriptLanguage::Lua,
                "function on_start() end\nfunction on_update(dt) end",
            ),
            (
                ScriptLanguage::Basic,
                "FUNCTION on_start()\nENDFUNCTION\nFUNCTION on_update(dt)\nENDFUNCTION",
            ),
        ];
        for (language, source) in cases {
            panel
                .open_generated("selected", language, "PRINT \"saved\"\n")
                .unwrap();
            panel.set_contents(source).unwrap();
            let selected = panel.play_source().expect("Lua and Basic are Play sources");
            assert_eq!(selected.language, language);
            assert_eq!(selected.source, source, "Play uses the unsaved open buffer");
        }
    }

    #[test]
    fn save_new_script_appears_in_list() {
        let dir = tmp_scripts_dir();
        let mut panel = ScriptPanelState::new(&dir);
        panel.new_script("fresh", ScriptLanguage::Lua).unwrap();
        assert!(panel.open_script().unwrap().is_new());
        panel.save().unwrap();
        assert!(panel.entries().iter().any(|e| e.name == "fresh"));
        assert!(panel
            .entries()
            .iter()
            .any(|e| e.language == ScriptLanguage::Lua));
    }

    #[test]
    fn run_lua_buffer_creates_object_and_logs() {
        let dir = tmp_scripts_dir();
        let mut panel = ScriptPanelState::new(&dir);
        panel.new_script("spawn", ScriptLanguage::Lua).unwrap();
        panel
            .set_contents(
                "local id = create_object(\"Hero\", \"sprite\", 10, 20, 0)\nprint(\"spawned \" .. id)\n",
            )
            .unwrap();
        let mut ed = editor();
        let before = ed.scene.objects.len();
        let run = panel.run_open(&mut ed).unwrap();
        assert!(run.ok, "error: {:?}", run.error);
        assert!(run.scene_changed);
        assert_eq!(ed.scene.objects.len(), before + 1);
        let hero = ed.scene.objects.iter().find(|o| o.name == "Hero").unwrap();
        assert_eq!(
            (hero.position.x, hero.position.y, hero.position.z),
            (10.0, 20.0, 0.0)
        );
        assert!(run.logs.iter().any(|l| l.contains("spawned")));
    }

    #[test]
    fn run_basic_buffer_creates_and_moves_object() {
        let dir = tmp_scripts_dir();
        let mut panel = ScriptPanelState::new(&dir);
        panel.new_script("hero", ScriptLanguage::Basic).unwrap();
        panel
            .set_contents(
                "LET hero = CREATE SPRITE \"Hero\"\nMOVE hero, 10, 20\nPRINT \"Hero placed\"\n",
            )
            .unwrap();
        let mut ed = editor();
        let run = panel.run_open(&mut ed).unwrap();
        assert!(run.ok, "error: {:?}", run.error);
        assert!(run.scene_changed);
        let hero = ed.scene.objects.iter().find(|o| o.name == "Hero").unwrap();
        assert_eq!(
            (hero.position.x, hero.position.y, hero.position.z),
            (10.0, 20.0, 0.0)
        );
        assert!(run.logs.iter().any(|l| l.contains("Hero placed")));
    }

    #[test]
    fn lua_and_basic_runs_publish_equal_draw_output_only_on_success() {
        let dir = tmp_scripts_dir();
        let mut panel = ScriptPanelState::new(&dir);
        panel.new_script("draw-lua", ScriptLanguage::Lua).unwrap();
        panel
            .set_contents(
                "draw_rect(10, 20, 30, 40, 1, 0.5, 0, 1)\ndraw_circle(50, 60, 8, 0.2, 0.4, 0.8, 1)\ndraw_line(1, 2, 3, 4, 2, 0, 1, 0, 1)\ndraw_cubic_bezier(0, 0, 10, 0, 10, 10, 20, 10, 2, 0.5, 0.25, 1, 1)\n",
            )
            .unwrap();
        let mut ed = editor();
        let run = panel.run_open(&mut ed).unwrap();
        assert!(run.ok, "error: {:?}", run.error);
        let lua_output = ed.script_draw_commands.clone();
        assert_eq!(lua_output.len(), 4);

        panel
            .new_script("draw-basic", ScriptLanguage::Basic)
            .unwrap();
        panel
            .set_contents(
                "DRAW RECT 10, 20, 30, 40, 1, 0.5, 0, 1\nDRAW CIRCLE 50, 60, 8, 0.2, 0.4, 0.8, 1\nDRAW LINE 1, 2, 3, 4, 2, 0, 1, 0, 1\nDRAW BEZIER 0, 0, 10, 0, 10, 10, 20, 10, 2, 0.5, 0.25, 1, 1\n",
            )
            .unwrap();
        let run = panel.run_open(&mut ed).unwrap();
        assert!(run.ok, "error: {:?}", run.error);
        assert_eq!(ed.script_draw_commands, lua_output);

        let committed = ed.script_draw_commands.clone();
        panel
            .set_contents("draw_circle(12, 12, 5, 1, 0, 0, 1)\nerror('fail after drawing')\n")
            .unwrap();
        let run = panel.run_open(&mut ed).unwrap();
        assert!(!run.ok);
        assert_eq!(ed.script_draw_commands, committed);
    }

    #[test]
    fn run_lua_syntax_error_carries_line_number() {
        let dir = tmp_scripts_dir();
        let mut panel = ScriptPanelState::new(&dir);
        panel.new_script("bad", ScriptLanguage::Lua).unwrap();
        panel
            .set_contents("print(\"line one\")\nlocal x = @\nprint(\"never\")\n")
            .unwrap();
        let mut ed = editor();
        let before = ed.scene.objects.len();
        let run = panel.run_open(&mut ed).unwrap();
        assert!(!run.ok);
        let err = run.error.clone().unwrap();
        // The error must name the failing line (2) so the user can
        // find it — the exact mlua wording is pinned by the message.
        assert!(
            err.contains(":2:") || err.contains("line 2"),
            "Lua error should carry line 2, got: {err}"
        );
        // A failed run leaves the scene untouched and keeps no
        // partial effects (the print on line 1 ran before the
        // syntax error, so there is nothing to keep — syntax errors
        // fail before any execution).
        assert_eq!(ed.scene.objects.len(), before);
        assert!(!run.scene_changed);
    }

    #[test]
    fn run_lua_runtime_error_is_readable_and_atomic() {
        let dir = tmp_scripts_dir();
        let mut panel = ScriptPanelState::new(&dir);
        panel.new_script("bad", ScriptLanguage::Lua).unwrap();
        panel
            .set_contents(
                "local id = create_object(\"Ghost\", \"sprite\", 1, 2, 0)\nerror(\"boom on purpose\")\n",
            )
            .unwrap();
        let mut ed = editor();
        let before = ed.scene.objects.len();
        let run = panel.run_open(&mut ed).unwrap();
        assert!(!run.ok);
        let err = run.error.clone().unwrap();
        assert!(err.contains("boom on purpose"), "got: {err}");
        // Atomic: the object created before the error does NOT land.
        assert_eq!(ed.scene.objects.len(), before);
        assert!(!run.scene_changed);
    }

    #[test]
    fn run_basic_error_is_readable() {
        let dir = tmp_scripts_dir();
        let mut panel = ScriptPanelState::new(&dir);
        panel.new_script("bad", ScriptLanguage::Basic).unwrap();
        panel.set_contents("CREATE SPRITE\n").unwrap();
        let mut ed = editor();
        let run = panel.run_open(&mut ed).unwrap();
        assert!(!run.ok);
        let err = run.error.clone().unwrap();
        assert!(!err.is_empty(), "Basic error must not be empty");
        assert!(!run.scene_changed);
    }

    #[test]
    fn open_generated_chat_handoff_is_unsaved_and_non_colliding() {
        let dir = tmp_scripts_dir();
        write(&dir, "ai-hero.sb", "PRINT \"old\"\n");
        let mut panel = ScriptPanelState::new(&dir);
        // The chat hands the panel generated code; nothing is
        // written until the user saves.
        let open = panel
            .open_generated("ai-hero", ScriptLanguage::Basic, "PRINT \"new\"\n")
            .unwrap();
        assert_eq!(open.name, "ai-hero");
        assert!(open.path.ends_with("ai-hero-2.sb"));
        assert!(open.is_dirty());
        assert!(open.is_new());
        assert_eq!(
            std::fs::read_to_string(dir.join("ai-hero.sb")).unwrap(),
            "PRINT \"old\"\n"
        );
        let saved = panel.save().unwrap();
        assert_eq!(saved, dir.join("ai-hero-2.sb"));
        assert_eq!(std::fs::read_to_string(saved).unwrap(), "PRINT \"new\"\n");
    }

    #[test]
    fn dot_basic_opens_as_basic_and_runs() {
        let dir = tmp_scripts_dir();
        write(&dir, "legacy.basic", "PRINT \"legacy\"\n");
        let mut panel = ScriptPanelState::new(&dir);
        // .basic is NOT in the engine loader's list (canonical is
        // .sb) — but the panel opens/edits/runs it as Basic.
        assert!(panel.entries().is_empty());
        panel.open("legacy.basic").unwrap();
        assert_eq!(panel.open_script().unwrap().language, ScriptLanguage::Basic);
        let mut ed = editor();
        let run = panel.run_open(&mut ed).unwrap();
        assert!(run.ok, "error: {:?}", run.error);
        assert!(run.logs.iter().any(|l| l.contains("legacy")));
    }

    #[test]
    fn open_wasm_is_rejected() {
        let dir = tmp_scripts_dir();
        write(&dir, "plug.wasm", "\0asm\x01\0\0\0");
        let mut panel = ScriptPanelState::new(&dir);
        assert!(matches!(
            panel.open("plug.wasm"),
            Err(ScriptPanelError::CannotEditBinary(_))
        ));
    }

    #[test]
    fn highlight_lua_marks_keywords_strings_comments_numbers() {
        let lines = highlight_source(
            "local x = 42 -- set x\nprint(\"hello\")\n",
            ScriptLanguage::Lua,
        );
        assert_eq!(lines.len(), 2);
        let kinds: Vec<TokenKind> = lines[0].spans.iter().map(|s| s.kind).collect();
        assert!(kinds.contains(&TokenKind::Keyword), "{kinds:?}");
        assert!(kinds.contains(&TokenKind::Number), "{kinds:?}");
        assert!(kinds.contains(&TokenKind::Comment), "{kinds:?}");
        // `local` is the keyword at 0..5.
        assert!(lines[0]
            .spans
            .iter()
            .any(|s| s.start == 0 && s.end == 5 && s.kind == TokenKind::Keyword));
        // The comment runs to end of line.
        let comment = lines[0]
            .spans
            .iter()
            .find(|s| s.kind == TokenKind::Comment)
            .unwrap();
        assert_eq!(comment.end, lines[0].text.len());
        // The string on line 2 covers the quotes.
        assert!(lines[1]
            .spans
            .iter()
            .any(|s| s.kind == TokenKind::String && &lines[1].text[s.start..s.end] == "\"hello\""));
    }

    #[test]
    fn highlight_trailing_escape_keeps_span_within_line() {
        let lines = highlight_source("print(\"unfinished\\", ScriptLanguage::Lua);
        assert!(lines[0]
            .spans
            .iter()
            .all(|span| span.start <= span.end && span.end <= lines[0].text.len()));
    }

    #[test]
    fn highlight_basic_marks_keywords_and_rem_comment() {
        let lines = highlight_source(
            "REM a comment\nLET score = 15 ; trailing\nPRINT \"You win!\"\n",
            ScriptLanguage::Basic,
        );
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].spans.len(), 1);
        assert_eq!(lines[0].spans[0].kind, TokenKind::Comment);
        assert_eq!(lines[0].spans[0].end, lines[0].text.len());
        let kinds: Vec<TokenKind> = lines[1].spans.iter().map(|s| s.kind).collect();
        assert!(kinds.contains(&TokenKind::Keyword), "{kinds:?}");
        assert!(kinds.contains(&TokenKind::Number), "{kinds:?}");
        assert!(kinds.contains(&TokenKind::Comment), "{kinds:?}");
        assert!(lines[2]
            .spans
            .iter()
            .any(|s| s.kind == TokenKind::Keyword && &lines[2].text[s.start..s.end] == "PRINT"));
        assert!(lines[2].spans.iter().any(|s| s.kind == TokenKind::String));
    }

    #[test]
    fn run_all_enabled_runs_in_order_and_reports_disabled() {
        let dir = tmp_scripts_dir();
        write(
            &dir,
            "a_first.lua",
            "create_object(\"A\", \"sprite\", 1, 0, 0)\n",
        );
        write(
            &dir,
            "b_second.lua",
            "create_object(\"B\", \"sprite\", 2, 0, 0)\n",
        );
        write(
            &dir,
            "c_off.lua",
            "create_object(\"C\", \"sprite\", 3, 0, 0)\n",
        );
        let mut panel = ScriptPanelState::new(&dir);
        panel.set_enabled("c_off", false);
        let mut ed = editor();
        let runs = panel.run_all_enabled(&mut ed);
        assert_eq!(runs.len(), 3);
        assert_eq!(runs[0].name, "a_first");
        assert!(runs[0].ok);
        assert!(runs[1].ok);
        assert!(!runs[2].ok);
        assert!(runs[2].error.as_ref().unwrap().contains("disabled"));
        let names: Vec<&str> = ed.scene.objects.iter().map(|o| o.name.as_str()).collect();
        assert!(names.contains(&"A") && names.contains(&"B"), "{names:?}");
        assert!(!names.contains(&"C"), "{names:?}");
    }

    #[test]
    fn batch_draw_output_keeps_only_successful_entry_commands() {
        let dir = tmp_scripts_dir();
        write(&dir, "a_good.lua", "draw_rect(1, 2, 3, 4, 1, 0, 0, 1)\n");
        write(
            &dir,
            "b_bad.lua",
            "draw_line(1, 2, 3, 4, 2, 0, 1, 0, 1)\nerror('expected')\n",
        );
        write(&dir, "c_good.sb", "DRAW RECT 5, 6, 7, 8, 0, 1, 0, 1\n");
        let mut panel = ScriptPanelState::new(&dir);
        let mut ed = editor();
        let runs = panel.run_all_enabled(&mut ed);
        assert_eq!(runs.len(), 3);
        assert!(runs[0].ok);
        assert!(!runs[1].ok);
        assert!(runs[2].ok);
        assert_eq!(ed.script_draw_commands.len(), 2);
        assert!(matches!(
            ed.script_draw_commands[0],
            scripting::ScriptDrawCommand::Rect { x: 1.0, .. }
        ));
        assert!(matches!(
            ed.script_draw_commands[1],
            scripting::ScriptDrawCommand::Rect { x: 5.0, .. }
        ));
    }

    #[test]
    fn batch_log_capture_survives_the_bounded_history_cap() {
        let dir = tmp_scripts_dir();
        write(
            &dir,
            "a_flood.lua",
            "for i = 1, 1024 do print('flood-' .. i) end\n",
        );
        write(&dir, "b_marker.lua", "print('second-entry-marker')\n");
        let mut panel = ScriptPanelState::new(&dir);
        let mut ed = editor();

        let runs = panel.run_all_enabled(&mut ed);

        assert_eq!(runs.len(), 2);
        assert!(runs[0].ok, "error: {:?}", runs[0].error);
        assert_eq!(runs[0].logs.len(), 1024);
        assert!(runs[0].logs.last().unwrap().contains("flood-1024"));
        assert!(runs[1].ok, "error: {:?}", runs[1].error);
        assert!(
            runs[1]
                .logs
                .iter()
                .any(|line| line.contains("second-entry-marker")),
            "second script's logs: {:?}",
            runs[1].logs
        );
    }

    #[test]
    fn hot_reload_runs_only_changed_scripts() {
        let dir = tmp_scripts_dir();
        write(
            &dir,
            "hero.lua",
            "create_object(\"Hero\", \"sprite\", 1, 0, 0)\n",
        );
        let mut panel = ScriptPanelState::new(&dir);
        let mut ed = editor();
        // First run-all records the bytes as run.
        let runs = panel.run_all_enabled(&mut ed);
        assert_eq!(runs.len(), 1);
        assert!(runs[0].ok);
        // Nothing changed: hot reload is a no-op.
        let runs = panel.hot_reload(&mut ed).unwrap();
        assert!(runs.is_empty());
        // Edit the file on disk: hot reload re-runs it.
        write(
            &dir,
            "hero.lua",
            "create_object(\"Hero2\", \"sprite\", 2, 0, 0)\n",
        );
        let runs = panel.hot_reload(&mut ed).unwrap();
        assert_eq!(runs.len(), 1);
        assert!(runs[0].ok);
        assert!(ed.scene.objects.iter().any(|o| o.name == "Hero2"));
        // Add a new file: hot reload runs the new one too.
        write(&dir, "extra.lua", "print(\"extra\")\n");
        let runs = panel.hot_reload(&mut ed).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].name, "extra");
        assert!(runs[0].logs.iter().any(|l| l.contains("extra")));
    }

    #[test]
    fn breakpoint_toggle_adds_removes_and_snapshot_round_trips() {
        let dir = tmp_scripts_dir();
        write(&dir, "hero.lua", "print(\"hero\")\n");
        let mut panel = ScriptPanelState::new(&dir);
        assert!(panel.toggle_breakpoint("hero.lua", 2));
        assert!(panel.has_breakpoint("hero.lua", 2));
        assert!(panel.toggle_breakpoint("hero.lua", 5));
        assert_eq!(panel.breakpoints_for("hero.lua").len(), 2);
        // Toggling again removes it; an emptied set drops out.
        assert!(!panel.toggle_breakpoint("hero.lua", 2));
        assert!(!panel.has_breakpoint("hero.lua", 2));
        assert!(!panel.toggle_breakpoint("hero.lua", 5));
        assert!(panel.breakpoints_snapshot().is_empty());
        // Line 0 is never a breakpoint.
        assert!(!panel.toggle_breakpoint("hero.lua", 0));
        // Snapshot / restore round-trip (what the shell does on
        // Save / Load via Project::script_breakpoints).
        panel.toggle_breakpoint("hero.lua", 3);
        panel.toggle_breakpoint("levels/intro.lua", 7);
        let snap = panel.breakpoints_snapshot();
        let mut panel2 = ScriptPanelState::new(&dir);
        panel2.restore_breakpoints(snap);
        assert!(panel2.has_breakpoint("hero.lua", 3));
        assert!(panel2.has_breakpoint("levels/intro.lua", 7));
        assert!(!panel2.has_breakpoint("hero.lua", 2));
        // The open-buffer helper keys by relative path.
        panel2.open("hero.lua").unwrap();
        assert_eq!(panel2.open_script_key().as_deref(), Some("hero.lua"));
        assert!(panel2.toggle_breakpoint_for_open(4).unwrap());
        assert!(panel2.has_breakpoint("hero.lua", 4));
        assert!(panel.toggle_breakpoint_for_open(1).is_none());
    }

    #[test]
    fn absolute_nested_open_uses_loader_relative_breakpoint_key() {
        let dir = tmp_relative_scripts_dir();
        let script_path = write(&dir, "levels/intro.lua", "local x = 1\nprint(x)\n");
        let absolute_path = std::fs::canonicalize(&script_path).unwrap();
        let mut panel = ScriptPanelState::new(&dir);
        panel.open(&absolute_path).unwrap();

        assert_eq!(panel.open_script_key().as_deref(), Some("levels/intro.lua"));
        panel.toggle_breakpoint_for_open(2).unwrap();
        let mut ed = editor();
        let outcome = panel
            .debug_start_entry(&mut ed, "levels/intro.lua")
            .unwrap();
        let DebugOutcome::Paused(pause) = outcome else {
            panic!(
                "expected the entry debugger to honor the open-buffer breakpoint, got {outcome:?}"
            );
        };
        assert_eq!(pause.line, 2);
        panel.debug_stop();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn watches_snapshot_and_restore_round_trip() {
        let dir = tmp_scripts_dir();
        let mut panel = ScriptPanelState::new(&dir);
        panel.add_watch("player.health");
        panel.add_watch("score");
        panel.add_watch("score");
        panel.add_watch("  ");
        assert_eq!(panel.watches(), ["player.health", "score"]);
        // What the shell does on Save / Load via
        // Project::script_watches.
        let snap = panel.watches_snapshot();
        let mut panel2 = ScriptPanelState::new(&dir);
        panel2.restore_watches(snap);
        assert_eq!(panel2.watches(), ["player.health", "score"]);
        // Restore trims, drops empties and dedups.
        panel2.restore_watches(vec![
            "  x  ".to_string(),
            "".to_string(),
            "x".to_string(),
        ]);
        assert_eq!(panel2.watches(), ["x"]);
    }

    #[test]
    fn conditional_breakpoint_via_panel_false_skips_true_stops() {
        let dir = tmp_scripts_dir();
        let mut panel = ScriptPanelState::new(&dir);
        panel.new_script("cond", ScriptLanguage::Lua).unwrap();
        panel
            .set_contents("local x = 1\nx = 2\nprint(x)\n")
            .unwrap();
        panel.toggle_breakpoint_for_open(2).unwrap();
        let key = panel.open_script_key().unwrap();
        // False condition: the run finishes without pausing.
        assert!(panel.set_breakpoint_condition(&key, 2, Some("x > 5".to_string())));
        assert_eq!(panel.breakpoint_condition(&key, 2), Some("x > 5"));
        let mut ed = editor();
        let outcome = panel.debug_start_open(&mut ed).unwrap();
        assert!(matches!(outcome, DebugOutcome::Finished));
        assert!(!panel.debug_active());
        // True condition: the same breakpoint stops, and the
        // hit count is recorded on the panel.
        assert!(panel.set_breakpoint_condition(&key, 2, Some("x == 1".to_string())));
        let outcome = panel.debug_start_open(&mut ed).unwrap();
        let DebugOutcome::Paused(p) = outcome else {
            panic!("expected pause with a true condition, got {outcome:?}");
        };
        assert_eq!(p.line, 2);
        assert_eq!(panel.hit_count(&key, 2), 1);
        // Clearing the condition makes it unconditional again.
        assert!(panel.set_breakpoint_condition(&key, 2, None));
        assert_eq!(panel.breakpoint_condition(&key, 2), None);
        // A condition needs a breakpoint to attach to.
        assert!(!panel.set_breakpoint_condition(&key, 9, Some("true".to_string())));
        assert_eq!(panel.conditions_for(&key).get(&2), Some(&None));
        panel.debug_stop();
    }

    #[test]
    fn debug_start_pauses_at_breakpoint_and_continue_finishes_and_commits() {
        let dir = tmp_scripts_dir();
        let mut panel = ScriptPanelState::new(&dir);
        panel.new_script("spawn", ScriptLanguage::Lua).unwrap();
        panel
            .set_contents(
                "local id = create_object(\"Hero\", \"sprite\", 10, 20, 0)\ndraw_rect(1, 2, 3, 4, 1, 0, 0, 1)\nprint(\"spawned \" .. id)\n",
            )
            .unwrap();
        panel.toggle_breakpoint_for_open(3).unwrap();
        let mut ed = editor();
        let before = ed.scene.objects.len();
        let outcome = panel.debug_start_open(&mut ed).unwrap();
        let DebugOutcome::Paused(p) = outcome else {
            panic!("expected pause at line 3, got {outcome:?}");
        };
        assert_eq!(p.line, 3);
        assert_eq!(p.reason, scripting::PauseReason::Breakpoint);
        assert!(panel.debug_active());
        // Paused, not committed: the object exists only in the
        // scratch engine so far.
        assert_eq!(ed.scene.objects.len(), before);
        assert!(ed.script_draw_commands.is_empty());
        assert!(panel.debug_message().unwrap().contains("paused at line 3"));
        let outcome = panel.debug_continue(&mut ed).unwrap();
        assert!(matches!(outcome, DebugOutcome::Finished));
        assert!(!panel.debug_active());
        // Finished: the scene is committed back.
        assert_eq!(ed.scene.objects.len(), before + 1);
        assert_eq!(ed.script_draw_commands.len(), 1);
        let hero = ed.scene.objects.iter().find(|o| o.name == "Hero").unwrap();
        assert_eq!((hero.position.x, hero.position.y), (10.0, 20.0));
        assert!(panel.debug_logs().iter().any(|l| l.contains("spawned")));
    }

    #[test]
    fn debug_step_over_advances_and_watches_read_live_values() {
        let dir = tmp_scripts_dir();
        let mut panel = ScriptPanelState::new(&dir);
        panel.new_script("steps", ScriptLanguage::Lua).unwrap();
        panel
            .set_contents("local a = 1\nlocal b = 2\nlocal c = a + b\nprint(c)\n")
            .unwrap();
        panel.toggle_breakpoint_for_open(1).unwrap();
        panel.add_watch("c");
        let mut ed = editor();
        let outcome = panel.debug_start_open(&mut ed).unwrap();
        assert!(matches!(outcome, DebugOutcome::Paused(_)));
        // Pause 1 (line 1, before `local a = 1`): `c` is not a
        // local yet, so it reads as a global (nil).
        assert_eq!(
            panel.watch_values(),
            vec![("c".to_string(), "nil".to_string())]
        );
        let outcome = panel.debug_step_over(&mut ed).unwrap();
        let DebugOutcome::Paused(p) = outcome else {
            panic!("expected pause at line 2, got {outcome:?}");
        };
        assert_eq!(p.line, 2);
        assert!(p.locals.iter().any(|l| l.name == "a" && l.value == "1"));
        let outcome = panel.debug_step_over(&mut ed).unwrap();
        let DebugOutcome::Paused(p) = outcome else {
            panic!("expected pause at line 3, got {outcome:?}");
        };
        assert_eq!(p.line, 3);
        let outcome = panel.debug_step_over(&mut ed).unwrap();
        let DebugOutcome::Paused(p) = outcome else {
            panic!("expected pause at line 4, got {outcome:?}");
        };
        assert_eq!(p.line, 4);
        // The 4th pause is the one the old post-yield read
        // corrupted (`c` read as `4`); the in-hook snapshot must
        // read the true `3`.
        assert!(p.locals.iter().any(|l| l.name == "c" && l.value == "3"));
        assert_eq!(
            panel.watch_values(),
            vec![("c".to_string(), "3".to_string())]
        );
        let outcome = panel.debug_continue(&mut ed).unwrap();
        assert!(matches!(outcome, DebugOutcome::Finished));
        assert!(panel.debug_logs().iter().any(|l| l.contains('3')));
    }

    #[test]
    fn debug_basic_breakpoint_maps_to_basic_line() {
        let dir = tmp_scripts_dir();
        let mut panel = ScriptPanelState::new(&dir);
        panel.new_script("hero", ScriptLanguage::Basic).unwrap();
        panel
            .set_contents("LET x = 40\nLET y = 2\nPRINT x + y\n")
            .unwrap();
        panel.toggle_breakpoint_for_open(3).unwrap();
        let mut ed = editor();
        let outcome = panel.debug_start_open(&mut ed).unwrap();
        let DebugOutcome::Paused(p) = outcome else {
            panic!("expected pause at Basic line 3, got {outcome:?}");
        };
        // The transpiler is line-preserving: Basic line 3 IS Lua
        // line 3, so the breakpoint stops on the PRINT line.
        assert_eq!(p.line, 3);
        let outcome = panel.debug_continue(&mut ed).unwrap();
        assert!(matches!(outcome, DebugOutcome::Finished));
        assert!(panel.debug_logs().iter().any(|l| l.contains("42")));
    }

    #[test]
    fn debug_failed_run_is_atomic() {
        let dir = tmp_scripts_dir();
        let mut panel = ScriptPanelState::new(&dir);
        panel.new_script("bad", ScriptLanguage::Lua).unwrap();
        panel
            .set_contents(
                "local id = create_object(\"Ghost\", \"sprite\", 1, 2, 0)\nerror(\"boom on purpose\")\n",
            )
            .unwrap();
        panel.toggle_breakpoint_for_open(1).unwrap();
        let mut ed = editor();
        let before = ed.scene.objects.len();
        let outcome = panel.debug_start_open(&mut ed).unwrap();
        assert!(matches!(outcome, DebugOutcome::Paused(_)));
        // The object exists only in the scratch engine.
        assert_eq!(ed.scene.objects.len(), before);
        let outcome = panel.debug_continue(&mut ed).unwrap();
        let DebugOutcome::Failed(msg) = outcome else {
            panic!("expected failure, got {outcome:?}");
        };
        assert!(msg.contains("boom on purpose"), "{msg}");
        assert!(!panel.debug_active());
        // Failed: the partial run is discarded, scene untouched.
        assert_eq!(ed.scene.objects.len(), before);
        assert!(!ed.scene.objects.iter().any(|o| o.name == "Ghost"));
    }

    #[test]
    fn debug_stop_discards_partial_run() {
        let dir = tmp_scripts_dir();
        let mut panel = ScriptPanelState::new(&dir);
        panel.new_script("spawn", ScriptLanguage::Lua).unwrap();
        panel
            .set_contents(
                "local id = create_object(\"Hero\", \"sprite\", 10, 20, 0)\nprint(\"hello\")\n",
            )
            .unwrap();
        panel.toggle_breakpoint_for_open(2).unwrap();
        let mut ed = editor();
        let before = ed.scene.objects.len();
        let outcome = panel.debug_start_open(&mut ed).unwrap();
        assert!(matches!(outcome, DebugOutcome::Paused(_)));
        panel.debug_stop();
        assert!(!panel.debug_active());
        // Stopped: the partial run is discarded, scene untouched.
        assert_eq!(ed.scene.objects.len(), before);
        assert!(!ed.scene.objects.iter().any(|o| o.name == "Hero"));
        assert!(panel.debug_message().unwrap().contains("discarded"));
    }

    #[test]
    fn debug_start_entry_rejects_wasm() {
        let dir = tmp_scripts_dir();
        write(&dir, "plug.wasm", "\0asm\x01\0\0\0");
        write(&dir, "hero.lua", "print(\"hero\")\n");
        let mut panel = ScriptPanelState::new(&dir);
        let mut ed = editor();
        assert!(matches!(
            panel.debug_start_entry(&mut ed, "plug"),
            Err(ScriptPanelError::CannotEditBinary(_))
        ));
        // A Lua entry debugs fine (no breakpoints: runs to finish).
        let outcome = panel.debug_start_entry(&mut ed, "hero").unwrap();
        assert!(matches!(outcome, DebugOutcome::Finished));
    }

    #[test]
    fn context_help_at_cursor_finds_documented_api() {
        let dir = tmp_scripts_dir();
        let mut panel = ScriptPanelState::new(&dir);
        // Nothing open: no help, never an error.
        assert!(panel.context_help_at_cursor(0).is_none());
        panel.new_script("help", ScriptLanguage::Lua).unwrap();
        panel
            .set_contents("local id = create_object(\"Hero\", \"sprite\", 0, 0, 0)\n")
            .unwrap();
        // `create_object` spans bytes 11..24; cursor inside it.
        let help = panel
            .context_help_at_cursor(15)
            .expect("create_object is a documented Lua global");
        assert!(!help.body.is_empty());
        // Cursor just past the identifier (on `(`) still finds it.
        let help_on_paren = panel
            .context_help_at_cursor(24)
            .expect("cursor on ( after create_object still finds it");
        assert_eq!(help_on_paren.title, help.title);
        // An undocumented token: honest None, never invented help.
        panel
            .set_contents("local x = definitely_not_an_api_xyz()\n")
            .unwrap();
        assert!(panel.context_help_at_cursor(12).is_none());
        // Cursor on blank space: no identifier, no help.
        panel.set_contents("   \n").unwrap();
        assert!(panel.context_help_at_cursor(1).is_none());
    }

    #[test]
    fn context_help_for_token_looks_up_a_selected_token() {
        let dir = tmp_scripts_dir();
        let panel = ScriptPanelState::new(&dir);
        let help = panel
            .context_help_for_token("create_object")
            .expect("create_object is a documented Lua global");
        assert!(!help.body.is_empty());
        assert!(panel.context_help_for_token("definitely_not_an_api_xyz").is_none());
        assert!(panel.context_help_for_token("").is_none());
        assert!(panel.context_help_for_token("   ").is_none());
    }

    #[test]
    fn refresh_reports_added_removed_modified() {
        let dir = tmp_scripts_dir();
        write(&dir, "a.lua", "print(\"a\")\n");
        let mut panel = ScriptPanelState::new(&dir);
        write(&dir, "b.lua", "print(\"b\")\n");
        write(&dir, "a.lua", "print(\"a2\")\n");
        let changes = panel.refresh().unwrap();
        assert_eq!(changes.added.len(), 1);
        assert_eq!(changes.modified.len(), 1);
        assert!(changes.removed.is_empty());
        std::fs::remove_file(dir.join("b.lua")).unwrap();
        let changes = panel.refresh().unwrap();
        assert_eq!(changes.removed.len(), 1);
    }
}
