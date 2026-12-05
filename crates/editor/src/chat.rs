//! In-app chat panel — the editor's AI interface (desktop GPUI +
//! Android wgpu UI share this module; only the rendering differs).
//!
//! Design:
//! - **BYOK only, reused client.** The chat talks to the user's own
//!   endpoint through the [`byok`] crate's `ByokClient` (local Ollama /
//!   LM Studio + any OpenAI-compatible cloud endpoint, key stored
//!   locally only). No second client is built here, and no key is ever
//!   stored in code.
//! - **MCP auto-starts + auto-connects.** The MCP server runs
//!   in-process: [`ChatSession::new`] creates the MCP `SharedState`
//!   and immediately runs the `initialize` handshake + `tools/list`
//!   through `mcp_server::handle_request`. There is no config file
//!   for the user to wire and no separate MCP process to start. If
//!   the handshake fails, the session records it honestly
//!   (`mcp_connected() == false`) and plain chat still works.
//! - **Tool-call loop.** The system prompt tells the LLM to emit
//!   tool calls as fenced ```tool-call JSON blocks and STANBEYOND
//!   Basic code as fenced ```basic blocks. The loop is:
//!   user message -> BYOK LLM -> MCP tool calls and/or Basic runs ->
//!   results back into the chat -> final answer. The `byok` client
//!   has no native function-calling, so the fenced-JSON convention
//!   is the v0.1 tool-call protocol (documented in the prompt).
//! - **Confirmation gates are never auto-confirmed.** Destructive
//!   MCP tools (`delete_object`, native-mod enable, pack overwrite)
//!   refuse without `"confirm": true`, and the chat NEVER adds it
//!   on its own: a refused call becomes a `PendingConfirmation`
//!   that the UI surfaces to the user, and only an explicit user
//!   confirmation re-issues the call with `confirm: true`.
//! - **Scene sync is real.** The MCP server owns its own
//!   `EngineState.scene`, so before every tool call the editor's
//!   scene is copied in, and after the call the (possibly mutated)
//!   scene is copied back into the editor. A Basic run goes through
//!   the real scripting crate: `transpile` -> `ScriptEngine` ->
//!   the engine's scene back into the editor.
//! - **System prompt.** Built from the full STANBEYOND Basic
//!   reference (the scripting crate's public `basic_reference()`,
//!   via [`load_basic_reference`] — verified present 2026-11-27;
//!   `$STANBEYOND_BASIC_PATH` still overrides it with an explicit
//!   file load) plus the 3D Modeling Tab context (dataset 1 search
//!   + dataset 2 RAG, 40 domains, `import_glb` workflow) via
//!   [`glb_tab_context`], plus the MCP tool catalogue. One source
//!   of truth, never a paraphrase. (The `glb-tab` crate's own
//!   context builder is used by the 3D Modeling tab itself in
//!   `modeling.rs`; the chat keeps its local builder so the chat
//!   prompt never depends on the tab's RAG state.)
//! - **AI-assist gates (Stanley 2026-11-27, binding — ALL AI is
//!   optional).** The system prompt carries an
//!   [`ai_assist_section`] stating the live gate state
//!   (`AiAssist`: master `ai_enabled` + per-feature
//!   `playtest_enabled` / `balance_enabled`, all default OFF),
//!   and [`ChatSession::send`] refuses playtest / balance
//!   requests before any BYOK call while the matching gates are
//!   off. The `run_ai_playtest` MCP tool is listed in the prompt
//!   with its two-gate description; its crate-side refusal lives
//!   in `ai-playtest` and the chat routes calls to it through
//!   [`ChatSession::call_mcp_tool`]. The `run_ai_balance` MCP tool
//!   is listed the same way (its crate-side refusal lives in
//!   `ai-balance`, routed through the same `call_mcp_tool` path).
//!
//! The v0.1 proof tests (see `tests::proof_basic_snippet_*` and
//! `tests::proof_lua_snippet_*`) run a
//! mock BYOK endpoint (a local HTTP stub the test controls): the
//! mock "AI" generates a Basic / Lua snippet, the chat runs it through
//! the real transpiler + engine (Basic) or the real engine directly
//! (Lua), and the test asserts the expected scene effect. The mock is
//! the LLM only — the chat -> MCP -> scene and chat -> Basic/Lua ->
//! scene paths are real, not stubbed.

use crate::EditorState;
use ai_playtest::AiAssist;
use byok::{ByokClient, ByokConfig, ChatMessage as ByokMessage};
use engine_core::Scene;
use mcp_server::{handle_request, SharedState};
use serde_json::{json, Value};
use thiserror::Error;

/// Path to the STANBEYOND Basic spec, relative to this crate's
/// directory. The scripting crate owns that file
/// (`crates/scripting/STANBEYOND-BASIC.md`); this crate only READS
/// it, never writes it. `$STANBEYOND_BASIC_PATH` overrides it.
pub const BASIC_REFERENCE_REL_PATH: &str = "../scripting/STANBEYOND-BASIC.md";

/// Where the Basic reference text came from. Reported honestly so
/// the chat panel (and tests) can tell a full reference from the
/// fallback summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BasicReferenceSource {
    /// Embedded from the scripting crate's `basic_reference()`
    /// (single source of truth — the `STANBEYOND-BASIC.md` file
    /// compiled into the scripting crate). This is the v0.1 path.
    ScriptingCrateEmbedded,
    /// Read from the scripting crate's spec file (runtime file load;
    /// kept for `load_basic_reference_from` and the
    /// `$STANBEYOND_BASIC_PATH` override).
    ScriptingCrateFile(std::path::PathBuf),
    /// The spec file was not there yet; the built-in summary below.
    Fallback,
}

/// Short fallback summary of STANBEYOND Basic, used ONLY when the
/// scripting crate's `STANBEYOND-BASIC.md` does not exist yet. It is
/// a condensed restatement of the actually-implemented transpiler
/// surface (see `scripting/src/basic.rs` doc comment), NOT the full
/// spec, and the context says so wherever it appears. Never present
/// this as the full reference.
pub const BASIC_REFERENCE_FALLBACK: &str = "\
[NOTE: the full STANBEYOND Basic reference (crates/scripting/STANBEYOND-BASIC.md) \
was not found when this context was built, so the summary below is a FALLBACK \
condensed from the implemented transpiler surface in scripting/src/basic.rs. \
Replace it with the full reference as soon as the scripting crate ships it.]\n\
STANBEYOND Basic is a small BlitzBasic (Blitz3D-style) INSPIRED dialect — not a \
clone — that transpiles to Lua and runs on the mlua engine. Keywords are \
case-insensitive; identifiers and string literals keep their case.\n\
Statements: REM comment (or a line starting with `;`); PRINT \"text\" (items \
separated by `;`, BlitzBasic-style); LET x = 5 / x = 5; IF ... THEN ... ELSE ... \
ENDIF; FOR i = 1 TO 10 [STEP 2] ... NEXT; WHILE ... WEND; CREATE SPRITE \"name\"; \
CREATE MODEL \"name\", \"asset.glb\"; CREATE BOX \"name\"; MOVE hero, 10, 20 [, 5]; \
SET hero, \"visible\", true; END. Conditions translate Basic operators to Lua: \
`=` -> `==`, `<>` -> `~=`, AND/OR/NOT -> and/or/not. On any non-PRINT line, `;` \
outside a string starts a comment.";

/// Load the STANBEYOND Basic reference from one explicit path.
/// File present -> full text, source `ScriptingCrateFile`.
/// File absent -> [`BASIC_REFERENCE_FALLBACK`], source `Fallback`.
pub fn load_basic_reference_from(path: &std::path::Path) -> (BasicReferenceSource, String) {
    match std::fs::read_to_string(path) {
        Ok(text) => (
            BasicReferenceSource::ScriptingCrateFile(path.to_path_buf()),
            text,
        ),
        Err(_) => (
            BasicReferenceSource::Fallback,
            BASIC_REFERENCE_FALLBACK.to_string(),
        ),
    }
}

/// Load the STANBEYOND Basic reference from its canonical location:
/// the scripting crate's public `basic_reference()` (the
/// `STANBEYOND-BASIC.md` file compiled in — single source of truth
/// for the chat prompt, the MCP server context and the 3D Modeling
/// Tab). The runtime file load (`load_basic_reference_from`) stays
/// as the explicit-path / `$STANBEYOND_BASIC_PATH` override only.
/// (Verified 2026-11-27: `scripting::basic_reference()` exists now;
/// the earlier runtime-load-only path was written before the
/// scripting agent shipped it.)
pub fn load_basic_reference() -> (BasicReferenceSource, String) {
    // An explicit `$STANBEYOND_BASIC_PATH` override still wins
    // (explicit path load); otherwise the embedded reference.
    if let Ok(p) = std::env::var("STANBEYOND_BASIC_PATH") {
        if !p.is_empty() {
            return load_basic_reference_from(&std::path::PathBuf::from(p));
        }
    }
    (
        BasicReferenceSource::ScriptingCrateEmbedded,
        scripting::basic_reference().to_string(),
    )
}

/// Build the 3D Modeling Tab context: the full Basic reference plus
/// the GLB workflow (dataset 1 library search + dataset 2 RAG
/// code-gen, 40 domains, `import_glb` workflow). This mirrors the
/// glb-tab crate's tab context (`glb_tab_context_with_basic`);
///
/// NOTE: the editor does NOT depend on the `glb-tab` crate in v0.1
/// because `glb-tab` does not compile yet (2026-11-27): its
/// embedded data files `data/glb_assets_index.json` and
/// `data/rag_examples.json` are missing (`include_str!` fails) and
/// `build_few_shot_prompt` has three type errors. When the glb-tab
/// agent fixes those, switch this function to
/// `glb_tab::glb_tab_context_with_basic(&embedded_index()?,
/// &basic_reference)` so the context has a single source of truth.
/// Until then the domain list is referenced by count (40 domains)
/// rather than enumerated, because the asset index file is the
/// missing piece that would enumerate them.
pub fn glb_tab_context(basic_reference: &str) -> String {
    let mut out = String::new();
    out.push_str("STANBEYOND SPARK — 3D MODELING TAB CONTEXT\n");
    out.push_str("==================================================\n");
    out.push_str(
        "This context is loaded ONLY for the 3D Modeling Tab (chat panel + MCP server). \
        The tab has its own system prompt and its own RAG index and never touches the \
        main assistant unless the user is in this tab. Do not leak this context into \
        the main assistant, and do not answer general game questions from it: it is \
        about 3D models, the GLB workflow, and STANBEYOND Basic only.\n\n",
    );
    out.push_str("STANBEYOND BASIC REFERENCE\n");
    out.push_str("--------------------------\n");
    out.push_str(basic_reference.trim());
    out.push_str("\n\n");
    out.push_str("GLB WORKFLOW\n");
    out.push_str("------------\n");
    out.push_str(
        "Follow these steps in order whenever the user wants a 3D model in the scene. \
        Never skip validation, never claim a model exists before it is validated.\n\n",
    );
    out.push_str(
        "WORKFLOW STEP 1 — Dataset 1 library search: search the local asset-library index \
        (ccore/ThreeJS-3D-GLB-Assets, 3,918 GLBs, 40 domains) by title/domain keywords. \
        Ranking is plain keyword matching (substring + token match), never a vector score. \
        A hit returns the asset id, title, domain, and its GLB download URL. GLB URLs are \
        signed and expire: re-resolve a fresh URL before downloading. If the user names a \
        domain, filter to it.\n\n",
    );
    out.push_str(
        "WORKFLOW STEP 2 — Dataset 2 RAG code-gen: when no library asset fits, retrieve \
        2-3 similar Three.js examples (from the GLB-Assets conversations and \
        ccore/ThreeJS-3D-Scenes, 4,146 scenes) by keyword similarity to the user's prompt, \
        feed them as few-shot examples to the BYOK LLM (OpenAI-compatible chat messages), \
        and have the LLM write Three.js code. The code MUST be a JavaScript ES module \
        exporting `createScene(THREE)` returning a THREE.Scene, using only three core \
        classes, no external loaders, no network fetches, no URL textures.\n\n",
    );
    out.push_str(
        "WORKFLOW STEP 3 — Run headless: run the returned Three.js code headless with \
        Node + three (`node scripts/export_glb.mjs <code.mjs> <out.glb>`, three installed \
        via `npm install three`) and export a GLB. No browser, no GPU, no DOM needed.\n\n",
    );
    out.push_str(
        "WORKFLOW STEP 4 — Validate: validate the exported GLB bytes before anything else \
        (check the `glTF` magic, version 2, declared length == actual length, first chunk \
        is JSON and parses, asset version present). Reject garbage; never import an \
        unvalidated file.\n\n",
    );
    out.push_str(
        "WORKFLOW STEP 5 — Import: import the validated GLB into the scene with the \
        importers crate (GLB is canonical; it normalises to the internal glTF-like \
        format and becomes a Model3d GameObject with the asset path). Per the Basic \
        reference §11, a generated model enters the scene as: IMPORT GLB \
        \"models/dragon.glb\", \"Dragon Boss\" followed by CREATE MODEL \"Dragon Boss\", \
        \"models/dragon.glb\", 0, 0, 0. Then place it with the MCP tools below.\n\n",
    );
    out.push_str("MCP TOOLS — WHEN TO USE EACH\n");
    out.push_str("----------------------------\n");
    out.push_str(
        "- import_glb: use when you have a .glb FILE PATH and want it validated (glTF magic \
        header) and added to the scene as a Model3d object. This is the tool for the end of \
        the GLB workflow (after headless export + validation). It takes `path` (required) \
        and `name`. For .gltf/.obj files use import_model instead. The MCP tool validates \
        the header; the importers crate does the full mesh parse.\n\
        - create_object: use when creating a NEW scene object directly — kind model_3d \
        with an `asset` path (e.g. models/tree.glb), or sprite_2d / box_3d / light / camera \
        / text. Use it when the model is already an available asset path. Never use it to \
        change an existing object.\n\
        - set_property: use when changing ONE property of an EXISTING object — property \
        name, visible, asset, position, rotation, or scale (with `id`, `property`, `value`). \
        Never use it to create objects; create first with create_object, then adjust with \
        set_property.\n\n",
    );
    out.push_str(
        "RULES\n-----\n\
        - No bundled fine-tuned model: the tab never bundles Qwen3.5-4B-GLB-3D-Coder or any \
        other model. AI is BYOK only (local Ollama / LM Studio or cloud, user's own key).\n\
        - GLB is canonical: imports normalise to the internal glTF-like format.\n\
        - Never invent a vector/embedding score: search and retrieval rank by keyword match \
        only, and say so.\n\
        - Never claim a headless export or import worked unless the file was produced and \
        passed validation.\n",
    );
    out
}

/// Fenced-block language tag the LLM uses for tool calls.
pub const TOOL_CALL_FENCE: &str = "tool-call";
/// Fenced-block language tag the LLM uses for STANBEYOND Basic code.
pub const BASIC_FENCE: &str = "basic";
/// Alternate tag accepted for Basic blocks.
pub const BASIC_FENCE_ALT: &str = "stanbeyond-basic";
/// Fenced-block language tag the LLM uses for Lua code. Lua is
/// first-class alongside Basic: a ```lua block is handed to the
/// script panel ([`crate::script_panel::ScriptPanelState::open_generated`])
/// the same way a ```basic block is.
pub const LUA_FENCE: &str = "lua";
/// Maximum tool-call rounds per user turn (prevents an LLM loop).
pub const MAX_TOOL_ROUNDS: usize = 5;

/// One message in the chat panel's message list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatRole {
    User,
    Assistant,
    /// A tool result (or a Basic run report) fed back into the chat.
    Tool,
}

impl ChatRole {
    pub fn as_str(self) -> &'static str {
        match self {
            ChatRole::User => "user",
            ChatRole::Assistant => "assistant",
            ChatRole::Tool => "tool",
        }
    }
}

/// One message in the chat panel's message list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub content: String,
}

impl ChatMessage {
    pub fn user(content: &str) -> Self {
        Self {
            role: ChatRole::User,
            content: content.to_string(),
        }
    }
    pub fn assistant(content: &str) -> Self {
        Self {
            role: ChatRole::Assistant,
            content: content.to_string(),
        }
    }
    pub fn tool(content: &str) -> Self {
        Self {
            role: ChatRole::Tool,
            content: content.to_string(),
        }
    }
}

/// One parsed tool call from an LLM reply.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub tool: String,
    pub args: Value,
}

/// A gated tool call waiting on the user. The chat never fills in
/// `confirm: true` by itself — the UI shows `warning` and the user
/// confirms (or declines) explicitly.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingConfirmation {
    pub tool: String,
    pub args: Value,
    pub warning: String,
}

/// The result of running one Basic block from an LLM reply.
#[derive(Debug, Clone)]
pub struct BasicRun {
    pub source: String,
    pub lua: String,
    pub logs: Vec<String>,
    pub scene_changed: bool,
}

/// The result of running one Lua block from an LLM reply.
/// Lua runs as-is on the same `ScriptEngine` — there is no
/// transpiled-`lua` field (that field on [`BasicRun`] is the
/// transpiler's output, which Lua does not need).
#[derive(Debug, Clone)]
pub struct LuaRun {
    pub source: String,
    pub logs: Vec<String>,
    pub scene_changed: bool,
}

/// What one `send` turn produced.
#[derive(Debug, Clone, Default)]
pub struct ChatTurn {
    /// The assistant's final reply text.
    pub reply: String,
    /// Every MCP tool call the turn executed (in order).
    pub tool_calls: Vec<ToolCall>,
    /// (tool name, result text or error text) per executed call.
    pub tool_results: Vec<(String, String)>,
    /// Every Basic block the turn ran.
    pub basic_runs: Vec<BasicRun>,
    /// Every Lua block the turn ran (same shape as `basic_runs`,
    /// minus the transpiled-Lua field — Lua runs as-is).
    pub lua_runs: Vec<LuaRun>,
    /// Set when a tool call hit a confirmation gate and is waiting
    /// on the user. `reply` is the assistant text up to that point.
    pub pending: Option<PendingConfirmation>,
    /// True when any tool call or Basic run changed the editor scene.
    pub scene_changed: bool,
}

/// One balance suggestion shown in the editor's review list. The
/// checkbox state lives on `suggestion.accepted`; `status` is filled
/// after an explicit Apply action and prevents accidental re-application.
#[derive(Debug, Clone, PartialEq)]
pub struct BalanceSuggestionReview {
    pub suggestion: ai_balance::BalancingSuggestion,
    pub status: Option<String>,
}

#[derive(Debug, Error)]
pub enum ChatError {
    #[error("no BYOK endpoint configured — set the BYOK endpoint (local Ollama / LM Studio or cloud) before chatting")]
    NoByok,
    #[error("BYOK error: {0}")]
    Byok(#[from] byok::ByokError),
    #[error("MCP error: {0}")]
    Mcp(String),
    #[error("script error: {0}")]
    Script(String),
    #[error("could not start the chat runtime: {0}")]
    Runtime(String),
    #[error("no confirmation is pending")]
    NoPendingConfirmation,
}

/// Build the chat system prompt. Returns the prompt plus where the
/// The system prompt WITHOUT the AI-assist gate section (see
/// [`ai_assist_section`]): identity + tool-call protocol, the MCP
/// tool catalogue, the 3D Modeling Tab context (which embeds the
/// full STANBEYOND Basic reference, loaded at runtime from the
/// scripting crate's `STANBEYOND-BASIC.md`).
///
/// Contents: identity + tool-call protocol, the MCP tool catalogue,
/// the 3D Modeling Tab context (which embeds the full STANBEYOND
/// Basic reference, loaded at runtime from the scripting crate's
/// `STANBEYOND-BASIC.md`).
fn build_system_prompt_base() -> (String, BasicReferenceSource) {
    let (source, basic_ref) = load_basic_reference();
    let glb_ctx = glb_tab_context(&basic_ref);
    let tools = mcp_server::tool_definitions();
    let mut tool_list = String::new();
    for t in &tools {
        let name = t.get("name").and_then(|v| v.as_str()).unwrap_or("?");
        let desc = t.get("description").and_then(|v| v.as_str()).unwrap_or("");
        tool_list.push_str(&format!("- {name}: {desc}\n"));
    }
    // The AI playtester tool lives in `ai-playtest` (its crate-side
    // gate refuses when either gate is off — see `ai_assist_section`
    // for the live state). It is listed here so the LLM knows it
    // exists, with the two gates stated in its own description.
    let playtest = ai_playtest::mcp::playtest_tool_definition();
    let name = playtest
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or(ai_playtest::mcp::TOOL_NAME);
    let desc = playtest
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    tool_list.push_str(&format!("- {name}: {desc}\n"));
    // The AI difficulty balancer tool lives in `ai-balance`, same
    // pattern as the playtester above: the host (this chat session)
    // routes calls to it, and its crate-side gate refuses when
    // either gate is off. Listed here so the LLM knows it exists.
    let balance = ai_balance::mcp::balance_tool_definition();
    let name = balance
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or(ai_balance::mcp::RUN_TOOL_NAME);
    let desc = balance
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    tool_list.push_str(&format!("- {name}: {desc}\n"));
    let prompt = format!(
        "You are the STANBEYOND Spark in-app AI assistant. You help the user build \
         their game: create and move objects, set properties, add event rows, set physics, \
         import GLB models, and write STANBEYOND Basic scripts. Answer briefly and concretely; \
         when the user asks for a change to the scene, do it with a tool call or a Basic block, \
         do not just describe it.\n\n\
         ## MCP TOOLS (call them with fenced ```tool-call JSON blocks)\n\
         {tool_list}\n\
         ## AI BALANCE REVIEW\n\
         `run_ai_balance` only generates suggestions for the editor's review list. Every suggestion starts unchecked. Never claim that a suggestion was applied, never choose or mark a suggestion accepted, and never try to call `apply_balance_suggestion`; only the user can check suggestions and click the editor's Apply button.\n\n\
         ## TOOL-CALL FORMAT\n\
         To call a tool, emit a fenced block like this (one call per block, several blocks allowed):\n\
         ```tool-call\n\
         {{\"tool\": \"create_object\", \"args\": {{\"name\": \"Coin\", \"kind\": \"sprite_2d\", \"position\": [1, 2, 0]}}}}\n\
         ```\n\
         NEVER put \"confirm\": true in a tool call unless the user has explicitly confirmed that \
         exact action in this conversation. Destructive tools (delete_object, enabling a native \
         mod, overwriting a mod pack) refuse without confirmation; if a tool refuses, tell the \
         user what it needs and wait for them to confirm — never re-issue it with confirm on \
         your own.\n\n\
         ## STANBEYOND BASIC\n\
         When you want to write game logic, emit it as a fenced ```basic block. The editor \
         transpiles it to Lua and runs it against the live scene, then shows you the result. \
         Write only statements the reference below supports.\n\n\
         {glb_ctx}\n"
    );
    (prompt, source)
}

/// The AI-assist gate section of the system prompt (Stanley
/// 2026-11-27, binding — ALL AI is optional). States the LIVE gate
/// state so the LLM never offers or attempts a disabled feature:
/// gate 1 `ai_enabled` (master switch) and gate 2 per feature
/// (`playtest_enabled` item 11, `balance_enabled` item 12). The
/// section is rebuilt from the current `AiAssist` whenever the
/// user flips a toggle (see `ChatSession::set_ai_assist`).
pub fn ai_assist_section(assist: &AiAssist) -> String {
    let master = if assist.ai_enabled { "ON" } else { "OFF" };
    let playtest = if assist.playtest_on() {
        "ENABLED"
    } else {
        "DISABLED"
    };
    let balance = if assist.balance_on() {
        "ENABLED"
    } else {
        "DISABLED"
    };
    format!(
        "\n## AI ASSIST (OPTIONAL — BOTH GATES DEFAULT OFF)\n\
         ALL AI is optional (BYOK only, no bundled model). Nothing AI runs unless enabled.\n\
         - AI master switch (AiAssist.ai_enabled): {master}\n\
         - AI playtester, item 11 (AiAssist.playtest_enabled): {playtest} — needs the master switch AND this checkbox.\n\
         - AI difficulty balancing, item 12 (AiAssist.balance_enabled): {balance} — needs the master switch AND this checkbox.\n\
         - The `run_ai_playtest` MCP tool refuses with a clear disabled error unless BOTH gates for it are on, and it never runs on its own — only when the user explicitly invokes it.\n\
         - The `run_ai_balance` MCP tool refuses with a clear disabled error unless BOTH gates for it are on, and it never runs on its own — only when the user explicitly invokes it.\n\
         When a feature is DISABLED, do not offer it, do not attempt it, and do not call BYOK for it. If the user asks for a disabled feature, tell them it is off and how to enable it (AI settings in the editor top bar: master switch + the per-feature checkbox, both default off). Never auto-enable anything.\n"
    )
}

/// Build the system prompt for the given AI-assist gates: the base
/// prompt plus the gate section stating the live state.
pub fn build_system_prompt_with_ai_assist(assist: &AiAssist) -> (String, BasicReferenceSource) {
    let (mut prompt, source) = build_system_prompt_base();
    prompt.push_str(&ai_assist_section(assist));
    (prompt, source)
}

/// Build the system prompt with all AI gates off (the default).
/// The gate section is always present — it states that everything
/// is off — so the LLM never offers a disabled feature.
pub fn build_system_prompt() -> (String, BasicReferenceSource) {
    build_system_prompt_with_ai_assist(&AiAssist::default())
}

/// Which AI-assist feature (if any) a user message asks for.
/// Used by [`ChatSession::send`] to refuse before any BYOK call
/// while the matching gates are off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiAssistRequest {
    /// Item 11 — "playtest (my game / the level)", "play-test", …
    Playtest,
    /// Item 12 — "balance the difficulty", "rebalance (the game)",
    /// "auto-balance", …
    Balance,
}

/// Detect a playtest / difficulty-balance request in a user
/// message. Deliberately narrow: plain difficulty feedback ("this
/// level is too hard") is NOT a balancer request — the LLM may
/// answer that conversationally; only an explicit ask to run the
/// balancer counts.
pub fn detect_ai_assist_request(text: &str) -> Option<AiAssistRequest> {
    let lower = text.to_lowercase();
    if lower.contains("playtest") || lower.contains("play test") || lower.contains("play-test") {
        return Some(AiAssistRequest::Playtest);
    }
    if lower.contains("difficulty balanc")
        || lower.contains("balance the difficulty")
        || lower.contains("rebalance")
        || lower.contains("auto-balance")
        || lower.contains("autobalance")
        || (lower.contains("balance") && lower.contains("difficulty"))
    {
        return Some(AiAssistRequest::Balance);
    }
    None
}

/// The refusal a chat turn returns when the user asks for an
/// AI-assist feature whose gates are off. Names both gates and how
/// to enable them; no BYOK call happens for the refused request.
pub fn ai_assist_disabled_reply(req: AiAssistRequest) -> String {
    match req {
        AiAssistRequest::Playtest => "The AI playtester is disabled. It needs two switches on: the AI master switch AND the 'AI playtester' checkbox (AI settings in the editor top bar, both default off). Nothing AI runs until you enable them."
            .to_string(),
        AiAssistRequest::Balance => "AI difficulty balancing is disabled. It needs two switches on: the AI master switch AND the 'AI difficulty balancing' checkbox (AI settings in the editor top bar, both default off). Nothing AI runs until you enable them."
            .to_string(),
    }
}

/// Parse fenced ```tool-call JSON blocks out of an LLM reply.
/// Each block holds one call object `{"tool": ..., "args": ...}` or
/// an array of them. Malformed blocks are skipped (never a panic);
/// the caller reports an empty call list as "no tool calls".
pub fn parse_tool_calls(reply: &str) -> Vec<ToolCall> {
    let mut out = Vec::new();
    for block in fenced_blocks(reply, TOOL_CALL_FENCE) {
        let parsed: Result<Value, _> = serde_json::from_str(block.trim());
        let value = match parsed {
            Ok(v) => v,
            Err(_) => continue,
        };
        let calls = match value {
            Value::Array(items) => items,
            Value::Object(_) => vec![value],
            _ => continue,
        };
        for item in calls {
            let tool = match item.get("tool").and_then(|v| v.as_str()) {
                Some(t) if !t.is_empty() => t.to_string(),
                _ => continue,
            };
            let args = item.get("args").cloned().unwrap_or_else(|| json!({}));
            if !args.is_object() {
                continue;
            }
            out.push(ToolCall { tool, args });
        }
    }
    out
}

/// Extract fenced ```basic (or ```stanbeyond-basic) blocks out of an
/// LLM reply, in source order. Empty blocks are dropped.
pub fn extract_basic_blocks(reply: &str) -> Vec<String> {
    let mut out = Vec::new();
    // Single pass so blocks keep their source order even when the
    // reply mixes both tags.
    let mut rest = reply;
    loop {
        let next_basic = rest.find(&format!("```{BASIC_FENCE}"));
        let next_alt = rest.find(&format!("```{BASIC_FENCE_ALT}"));
        let (start, tag_len) = match (next_basic, next_alt) {
            (Some(a), Some(b)) if a < b => (a, BASIC_FENCE.len() + 3),
            (Some(_), Some(b)) => (b, BASIC_FENCE_ALT.len() + 3),
            (Some(a), None) => (a, BASIC_FENCE.len() + 3),
            (None, Some(b)) => (b, BASIC_FENCE_ALT.len() + 3),
            (None, None) => break,
        };
        let after_open = &rest[start + tag_len..];
        let body_start = after_open.strip_prefix('\n').unwrap_or(after_open);
        let body_start = body_start.strip_prefix("\r\n").unwrap_or(body_start);
        match body_start.find("\n```") {
            Some(close) => {
                let block = body_start[..close].trim();
                if !block.is_empty() {
                    out.push(block.to_string());
                }
                rest = &body_start[close + 4..];
            }
            None => match body_start.strip_suffix("```") {
                Some(stripped) => {
                    let block = stripped.trim();
                    if !block.is_empty() {
                        out.push(block.to_string());
                    }
                    break;
                }
                None => break,
            },
        }
    }
    out
}

/// Extract fenced ```lua blocks from an LLM reply, in order.
/// Same convention as [`extract_basic_blocks`]: the chat hands
/// these to the script panel (`open_generated`) for the user to
/// review, edit, run and save — Lua is first-class alongside Basic.
pub fn extract_lua_blocks(reply: &str) -> Vec<String> {
    fenced_blocks(reply, LUA_FENCE)
        .into_iter()
        .map(|b| b.trim().to_string())
        .filter(|b| !b.is_empty())
        .collect()
}

/// Chat -> script-panel handoff: feed the generated code blocks in
/// an LLM reply into the script panel as UNSAVED buffers, for the
/// user to review, edit, run and save. Basic blocks open as
/// `ai-generated.sb`, Lua blocks as `ai-generated-lua.lua`
/// (collision-suffixed `-2`, `-3`, … by `open_generated` when the
/// name is already taken). The chat NEVER writes files — only the
/// user saving from the script panel does. Returns the file names
/// opened, in source order (Basic blocks first, then Lua blocks,
/// each group in source order).
pub fn hand_off_generated_to_script_panel(editor: &mut EditorState, reply: &str) -> Vec<String> {
    use scripting::ScriptLanguage;
    let mut opened = Vec::new();
    for block in extract_basic_blocks(reply) {
        if let Ok(script) =
            editor
                .scripts_panel
                .open_generated("ai-generated", ScriptLanguage::Basic, &block)
        {
            opened.push(
                script
                    .path
                    .file_name()
                    .map(|f| f.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "ai-generated.sb".to_string()),
            );
        }
    }
    for block in extract_lua_blocks(reply) {
        if let Ok(script) =
            editor
                .scripts_panel
                .open_generated("ai-generated-lua", ScriptLanguage::Lua, &block)
        {
            opened.push(
                script
                    .path
                    .file_name()
                    .map(|f| f.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "ai-generated-lua.lua".to_string()),
            );
        }
    }
    opened
}

/// All fenced code blocks with the given language tag, in order.
/// The fence is ```<tag> ... ```; the closing fence must be on its
/// own line (or the end of the string).
fn fenced_blocks<'a>(text: &'a str, tag: &str) -> Vec<&'a str> {
    let open = format!("```{tag}");
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(&open) {
        let after_open = &rest[start + open.len()..];
        // The opening fence may be followed by a newline (usual) or
        // content on the same line; skip one leading newline.
        let body_start = after_open.strip_prefix('\n').unwrap_or(after_open);
        let body_start = body_start.strip_prefix("\r\n").unwrap_or(body_start);
        let close = match body_start.find("\n```") {
            Some(i) => i,
            None => match body_start.strip_suffix("```") {
                Some(stripped) => {
                    out.push(stripped);
                    break;
                }
                None => break,
            },
        };
        out.push(&body_start[..close]);
        rest = &body_start[close + 4..];
    }
    out
}

/// True when an MCP error message is a confirmation-gate refusal
/// (as opposed to a real failure). The gate message is stable:
/// "Confirmation required: ...".
pub fn is_confirmation_refusal(message: &str) -> bool {
    message.contains("Confirmation required")
}

fn scene_json(scene: &Scene) -> Value {
    serde_json::to_value(scene).unwrap_or(Value::Null)
}

/// The in-app chat session: message list + BYOK client + the
/// auto-started in-process MCP server + the pending confirmation.
///
/// Owned by the app shell (GPUI desktop / Android wgpu UI), NOT by
/// `EditorState` — it holds a tokio runtime and the MCP shared state,
/// neither of which is `Clone`. The shell passes `&mut EditorState`
/// into [`ChatSession::send`] / [`ChatSession::confirm_pending`] so
/// tool calls and Basic runs land in the editor's scene.
pub struct ChatSession {
    messages: Vec<ChatMessage>,
    byok: Option<ByokClient>,
    mcp: SharedState,
    mcp_connected: bool,
    mcp_tools: Vec<String>,
    system_prompt: String,
    /// The prompt without the AI-assist gate section; `set_ai_assist`
    /// rebuilds `system_prompt` from this + [`ai_assist_section`]
    /// so a toggle flip never re-reads the Basic reference file.
    system_prompt_base: String,
    /// This session's copy of the editor's AI-assist gates
    /// (all OFF at construction; the shell syncs it on every
    /// toggle via [`ChatSession::set_ai_assist`]).
    ai_assist: AiAssist,
    /// Latest balance run awaiting the user's per-suggestion checkbox
    /// choices in the editor.
    balance_suggestions: Vec<BalanceSuggestionReview>,
    basic_source: BasicReferenceSource,
    pending: Option<PendingConfirmation>,
    runtime: tokio::runtime::Runtime,
    max_tool_rounds: usize,
    rpc_id: u64,
}

/// Build a tokio runtime: multi-thread on native, current-thread
/// on WebAssembly. `Runtime::new` needs `rt-multi-thread`, which
/// tokio refuses on wasm targets — the current-thread builder is
/// the only runtime available there.
#[cfg(not(target_family = "wasm"))]
fn new_runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Runtime::new()
}
#[cfg(target_family = "wasm")]
fn new_runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
}

impl ChatSession {
    /// Create a session and auto-start the MCP server in-process.
    /// `byok_config` is `None` for a session without an LLM (plain
    /// chat is disabled until an endpoint is set; MCP tools can
    /// still be called directly via [`ChatSession::call_mcp_tool`]).
    /// The MCP handshake (`initialize` + `tools/list`) runs
    /// immediately — that is the auto-connect.
    pub fn new(byok_config: Option<ByokConfig>) -> Result<Self, ChatError> {
        let byok = match byok_config {
            Some(cfg) => Some(ByokClient::new(cfg)?),
            None => None,
        };
        let runtime = new_runtime().map_err(|e| ChatError::Runtime(e.to_string()))?;
        let (system_prompt_base, basic_source) = build_system_prompt_base();
        let ai_assist = AiAssist::default();
        let system_prompt = format!("{system_prompt_base}{}", ai_assist_section(&ai_assist));
        let mcp = mcp_server::EngineState::new_shared();
        let mut session = Self {
            messages: Vec::new(),
            byok,
            mcp,
            mcp_connected: false,
            mcp_tools: Vec::new(),
            system_prompt,
            system_prompt_base,
            ai_assist,
            balance_suggestions: Vec::new(),
            basic_source,
            pending: None,
            runtime,
            max_tool_rounds: MAX_TOOL_ROUNDS,
            rpc_id: 0,
        };
        session.mcp_handshake();
        Ok(session)
    }

    /// Session without a BYOK endpoint.
    pub fn new_without_byok() -> Result<Self, ChatError> {
        Self::new(None)
    }

    /// Run the MCP `initialize` handshake + `tools/list` and record
    /// the result. This is the auto-connect: no config file, no
    /// separate process, no user setup.
    fn mcp_handshake(&mut self) {
        let init = json!({
            "jsonrpc": "2.0", "id": 0, "method": "initialize",
            "params": { "protocolVersion": mcp_server::PROTOCOL_VERSION,
                        "capabilities": {}, "clientInfo": { "name": "stanbeyond-editor-chat", "version": "0.1.0" } }
        });
        let listed = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} });
        let ok_init = handle_request(&self.mcp, &init)
            .and_then(|r| r.get("result").cloned())
            .is_some();
        let tools = handle_request(&self.mcp, &listed)
            .and_then(|r| {
                r.get("result")?.get("tools")?.as_array().map(|arr| {
                    arr.iter()
                        .filter_map(|t| t.get("name")?.as_str().map(|s| s.to_string()))
                        .collect::<Vec<_>>()
                })
            })
            .unwrap_or_default();
        self.mcp_connected = ok_init && !tools.is_empty();
        self.mcp_tools = tools;
    }

    /// The message list shown in the chat panel.
    pub fn messages(&self) -> &[ChatMessage] {
        &self.messages
    }

    /// The system prompt this session sends to the LLM.
    pub fn system_prompt(&self) -> &str {
        &self.system_prompt
    }

    /// Where the Basic reference in the prompt came from.
    pub fn basic_source(&self) -> &BasicReferenceSource {
        &self.basic_source
    }

    /// Whether the in-process MCP server answered the handshake.
    pub fn mcp_connected(&self) -> bool {
        self.mcp_connected
    }

    /// Attach a real-physics stepper to the session's in-process MCP
    /// server (see `mcp_server::PhysicsStepper`): from then on the
    /// chat's `run_play_test` tool calls step REAL physics instead
    /// of the simulated tick counter. The shell calls this at
    /// startup with a stepper built on the `physics` crate; a
    /// session without one keeps the honest simulated behaviour.
    pub fn attach_physics_stepper(&mut self, stepper: mcp_server::PhysicsStepper) {
        mcp_server::EngineState::attach_physics_stepper(&self.mcp, stepper);
    }

    /// Mirror the editor Play loop's live play counters into this
    /// session's in-process MCP server: from then on the AI
    /// playtester's `McpDriver` snapshots (`EngineState.play_stats`)
    /// report the same deaths / damage / kills / falls the running
    /// `PlaySession` recorded, instead of the never-updated default
    /// the MCP state was born with. The shell calls this on every
    /// Play tick (see `EditorView::play_tick_elapsed`); a poisoned
    /// lock is a silent no-op, never a panic.
    pub fn sync_play_stats(&mut self, stats: engine_core::PlayStats) {
        if let Ok(mut engine) = self.mcp.lock() {
            engine.play_stats = stats;
        }
    }

    /// Push the editor's current AI-assist gates into this session:
    /// rebuilds the system prompt's gate section from them and
    /// pushes the same three flags into the hosted MCP session's
    /// gate state, so the chat prompt, the MCP session and the
    /// editor toggles always agree. The shell calls this on every
    /// toggle flip; the `send` pre-check reads the editor's live
    /// gates directly, so a missed sync can only stale the prompt
    /// text, never the enforcement.
    pub fn set_ai_assist(&mut self, assist: &AiAssist) {
        self.ai_assist = assist.clone();
        self.system_prompt = format!("{}{}", self.system_prompt_base, ai_assist_section(assist));
        mcp_server::EngineState::set_ai_gates_on(
            &self.mcp,
            assist.ai_enabled,
            assist.playtest_enabled,
            assist.balance_enabled,
        );
    }

    /// This session's copy of the AI-assist gates.
    pub fn ai_assist(&self) -> &AiAssist {
        &self.ai_assist
    }

    /// Suggestions from the most recent balance pass, with their
    /// user-controlled checkbox state and any apply outcome.
    pub fn balance_suggestions(&self) -> &[BalanceSuggestionReview] {
        &self.balance_suggestions
    }

    /// Set one suggestion's checkbox. Returns false for an invalid
    /// index or a suggestion that has already been applied/attempted.
    pub fn set_balance_suggestion_accepted(&mut self, index: usize, accepted: bool) -> bool {
        let Some(review) = self.balance_suggestions.get_mut(index) else {
            return false;
        };
        if review.status.is_some() {
            return false;
        }
        review.suggestion.accepted = accepted;
        true
    }

    /// Apply only checked suggestions through the balancer's gated
    /// `apply_balance_suggestion` dispatcher. The live editor scene is
    /// synchronized into the MCP state before applying and copied back
    /// afterward. Each checked suggestion is consumed once, including
    /// honest `not_addressable` outcomes.
    pub fn apply_accepted_balance_suggestions(
        &mut self,
        editor: &mut EditorState,
    ) -> Result<String, String> {
        // Read the current editor gates at the action boundary; a
        // stale report or stale chat-session copy cannot bypass them.
        self.set_ai_assist(&editor.ai_assist);
        ai_balance::mcp::check_gate(&self.ai_assist)?;

        let selected = self
            .balance_suggestions
            .iter()
            .enumerate()
            .filter_map(|(index, review)| {
                (review.suggestion.accepted && review.status.is_none()).then_some(index)
            })
            .collect::<Vec<_>>();
        if selected.is_empty() {
            return Err("Select at least one balance suggestion before applying.".to_string());
        }

        {
            let mut state = self
                .mcp
                .lock()
                .map_err(|e| format!("MCP state lock poisoned: {e}"))?;
            state.scene = editor.scene.clone();
        }

        // The run driver is required by the common dispatcher but is
        // never invoked for APPLY_TOOL_NAME.
        let results = {
            let driver = ai_playtest::McpDriver::new(self.mcp.clone());
            let run_driver = ai_balance::PlaytestRunDriver::new(&self.ai_assist, &driver);
            let applier = ai_balance::McpApplier::new(self.mcp.clone());
            let tools = ai_balance::BalanceTools::new(
                &self.ai_assist,
                ai_balance::BalanceConfig::default(),
                &run_driver,
                &applier,
            );
            selected
                .iter()
                .map(|index| {
                    let suggestion = &self.balance_suggestions[*index].suggestion;
                    let args = json!({
                        "target_id": suggestion.target_id,
                        "target_name": suggestion.target_name,
                        "kind": suggestion.kind.as_str(),
                        "before": suggestion.before,
                        "after": suggestion.after,
                        // The compare-and-set baseline for a Health
                        // suggestion: the live enemy.health captured
                        // at run time (`expected_health`); the
                        // applier falls back to `before` when it is
                        // absent. `expected_mass_kg` is the removed
                        // mass proxy — still sent, ignored by the
                        // dispatcher (see ai-balance mcp.rs).
                        "expected_health": suggestion.expected_health,
                        "expected_mass_kg": suggestion.expected_mass_kg,
                        "rationale": suggestion.rationale,
                        "accepted": true,
                    });
                    tools.call(ai_balance::mcp::APPLY_TOOL_NAME, &args)
                })
                .collect::<Vec<_>>()
        };

        {
            let state = self
                .mcp
                .lock()
                .map_err(|e| format!("MCP state lock poisoned: {e}"))?;
            editor.scene = state.scene.clone();
        }

        let mut applied = 0usize;
        let mut not_addressable = 0usize;
        let mut failed = 0usize;
        for (index, result) in selected.into_iter().zip(results) {
            let review = &mut self.balance_suggestions[index];
            let status = match result {
                Err(error) => {
                    failed += 1;
                    format!("Apply failed: {error}")
                }
                Ok(value) => match value.get("outcome").and_then(Value::as_str) {
                    Some("applied") => {
                        applied += 1;
                        let property = value
                            .get("property")
                            .and_then(Value::as_str)
                            .unwrap_or("property");
                        let after = value
                            .get("after")
                            .and_then(Value::as_f64)
                            .unwrap_or(review.suggestion.after as f64);
                        format!("Applied: {property} → {after:.2}")
                    }
                    Some("not_addressable") => {
                        not_addressable += 1;
                        let reason = value
                            .get("reason")
                            .and_then(Value::as_str)
                            .unwrap_or("this stat cannot be changed through the current scene API");
                        format!("Not applied: {reason}")
                    }
                    Some("skipped_rejected") => {
                        failed += 1;
                        "Not applied: the suggestion was not accepted.".to_string()
                    }
                    _ => {
                        failed += 1;
                        format!("Apply failed: unexpected dispatcher result {value}")
                    }
                },
            };
            review.suggestion.accepted = false;
            review.status = Some(status);
        }

        Ok(format!(
            "Applied {applied} selected tweak(s); {not_addressable} not addressable; {failed} failed."
        ))
    }

    /// Tool names the MCP server listed at connect time.
    pub fn mcp_tools(&self) -> &[String] {
        &self.mcp_tools
    }

    /// The confirmation currently waiting on the user, if any.
    pub fn pending(&self) -> Option<&PendingConfirmation> {
        self.pending.as_ref()
    }

    /// Whether a BYOK endpoint is configured.
    pub fn has_byok(&self) -> bool {
        self.byok.is_some()
    }

    /// The BYOK messages for the next LLM call: system prompt first,
    /// then the history (tool results go in as user messages, since
    /// the BYOK client has no tool role).
    fn byok_messages(&self) -> Vec<ByokMessage> {
        let mut out = vec![ByokMessage::system(&self.system_prompt)];
        for m in &self.messages {
            match m.role {
                ChatRole::User => out.push(ByokMessage::user(&m.content)),
                ChatRole::Assistant => out.push(ByokMessage::assistant(&m.content)),
                ChatRole::Tool => {
                    out.push(ByokMessage::user(&format!("Tool result: {}", m.content)))
                }
            }
        }
        out
    }

    fn ask_llm(&self) -> Result<String, ChatError> {
        let client = self.byok.as_ref().ok_or(ChatError::NoByok)?;
        let messages = self.byok_messages();
        Ok(self.runtime.block_on(client.chat(&messages))?)
    }

    /// Call one MCP tool by name, with the editor's scene synced in
    /// before the call and back out after it. Returns the tool's
    /// result text, or the MCP error message on failure.
    pub fn call_mcp_tool(
        &mut self,
        editor: &mut EditorState,
        tool: &str,
        args: &Value,
    ) -> Result<String, String> {
        {
            let mut s = self
                .mcp
                .lock()
                .map_err(|e| format!("MCP state lock poisoned: {e}"))?;
            s.scene = editor.scene.clone();
        }
        let result = self.call_mcp_tool_inner(tool, args);
        if let Ok(s) = self.mcp.lock() {
            editor.scene = s.scene.clone();
        }
        result
    }

    fn call_mcp_tool_inner(&mut self, tool: &str, args: &Value) -> Result<String, String> {
        // The AI playtester tool is NOT registered in `mcp-server`
        // (that crate cannot depend on `ai-playtest` — the reverse
        // dependency — so the host routes it here). The gate check
        // lives in the AI worker's `PlaytestTools::call`: either
        // gate off refuses with DISABLED_MESSAGE before any driver
        // or model touch. The interpreter is built with
        // `interpreter_for`, which itself returns `None` when the
        // gates are off — so a refused run constructs no BYOK
        // client at all.
        if tool == ai_playtest::mcp::TOOL_NAME {
            return self.call_ai_playtest(args);
        }
        // The AI difficulty balancer tool is NOT registered in
        // `mcp-server` either (same reason: `ai-balance` depends
        // on `mcp-server`, so the host routes it here, exactly
        // like the playtester above). The gate check lives in the
        // balancer's `BalanceTools::call`: either gate off refuses
        // with DISABLED_MESSAGE before any run, applier touch, or
        // model traffic. The balancer never consults a model at
        // all, so a refused run constructs no BYOK client either.
        if tool == ai_balance::mcp::RUN_TOOL_NAME {
            return self.call_ai_balance(args);
        }
        self.rpc_id += 1;
        let req = json!({
            "jsonrpc": "2.0", "id": self.rpc_id, "method": "tools/call",
            "params": { "name": tool, "arguments": args }
        });
        let resp = handle_request(&self.mcp, &req)
            .ok_or_else(|| "MCP server returned no response".to_string())?;
        if let Some(err) = resp.get("error") {
            let msg = err
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("MCP tool call failed")
                .to_string();
            return Err(msg);
        }
        let text = resp
            .get("result")
            .and_then(|r| r.get("content"))
            .and_then(|c| c.as_array())
            .and_then(|arr| arr.first())
            .and_then(|c| c.get("text"))
            .and_then(|t| t.as_str())
            .unwrap_or("")
            .to_string();
        Ok(text)
    }

    /// Run the `run_ai_playtest` MCP tool through the AI worker's
    /// gated dispatcher, driving the game through this session's
    /// own in-process MCP state (`McpDriver`). The dispatcher
    /// refuses with [`ai_playtest::mcp::DISABLED_MESSAGE`] while
    /// either gate is off; with both on it runs the deterministic
    /// session and consults the BYOK model at most once, after the
    /// run, to interpret the findings (only when this session has
    /// a BYOK client at all).
    fn call_ai_playtest(&mut self, args: &Value) -> Result<String, String> {
        let driver = ai_playtest::McpDriver::new(self.mcp.clone());
        let tools = ai_playtest::mcp::PlaytestTools::new(&self.ai_assist, &driver);
        let interpreter = match &self.byok {
            Some(client) => match ai_playtest::interpreter_for(&self.ai_assist, client.config()) {
                Some(Ok(interp)) => Some(interp),
                Some(Err(e)) => return Err(format!("BYOK interpreter failed: {e}")),
                None => None,
            },
            None => None,
        };
        let interp_ref = interpreter
            .as_ref()
            .map(|i| i as &dyn ai_playtest::ModelInterpreter);
        let report = tools.call(ai_playtest::mcp::TOOL_NAME, args, interp_ref)?;
        serde_json::to_string(&report).map_err(|e| e.to_string())
    }

    /// Run the `run_ai_balance` MCP tool through the balancer's
    /// gated dispatcher, driving the game through this session's
    /// own in-process MCP state. Same shape as
    /// [`ChatSession::call_ai_playtest`]: the run driver is the
    /// playtester's [`ai_playtest::McpDriver`] wrapped in the
    /// balancer's [`ai_balance::PlaytestRunDriver`] (deterministic
    /// auto-play runs, no model), and the applier is the
    /// balancer's [`ai_balance::McpApplier`] over the same MCP
    /// state (a run never applies anything — applying is the
    /// separate `apply_balance_suggestion` tool). The dispatcher
    /// refuses with [`ai_balance::mcp::DISABLED_MESSAGE`] while
    /// either gate is off; with both on it runs the balance pass
    /// and returns the report (runs + deterministic suggestions,
    /// all starting unaccepted). No BYOK client is involved at
    /// any point: the balancer makes no model calls.
    fn call_ai_balance(&mut self, args: &Value) -> Result<String, String> {
        let driver = ai_playtest::McpDriver::new(self.mcp.clone());
        let run_driver = ai_balance::PlaytestRunDriver::new(&self.ai_assist, &driver);
        let applier = ai_balance::McpApplier::new(self.mcp.clone());
        let tools = ai_balance::BalanceTools::new(
            &self.ai_assist,
            ai_balance::BalanceConfig::default(),
            &run_driver,
            &applier,
        );
        let report = tools.call(ai_balance::mcp::RUN_TOOL_NAME, args)?;
        let parsed: ai_balance::BalanceReport = serde_json::from_value(report.clone())
            .map_err(|e| format!("could not read AI balance report: {e}"))?;
        self.balance_suggestions = parsed
            .suggestions
            .into_iter()
            .map(|mut suggestion| {
                suggestion.accepted = false;
                BalanceSuggestionReview {
                    suggestion,
                    status: None,
                }
            })
            .collect();
        serde_json::to_string(&report).map_err(|e| e.to_string())
    }

    /// Run one STANBEYOND Basic snippet against the editor's scene:
    /// transpile to Lua, execute on a real `ScriptEngine`, copy the
    /// scene back. Returns the run report (logs + whether the scene
    /// changed).
    pub fn run_basic(&self, editor: &mut EditorState, source: &str) -> Result<BasicRun, ChatError> {
        let lua = scripting::transpile(source).map_err(|e| ChatError::Script(e.to_string()))?;
        let before = scene_json(&editor.scene);
        let engine = scripting::ScriptEngine::with_scene(editor.scene.clone())
            .map_err(|e| ChatError::Script(e.to_string()))?;
        engine
            .load_source(&lua)
            .map_err(|e| ChatError::Script(e.to_string()))?;
        let logs = engine.logs();
        let new_scene = engine.scene();
        let scene_changed = scene_json(&new_scene) != before;
        editor.scene = new_scene;
        Ok(BasicRun {
            source: source.to_string(),
            lua,
            logs,
            scene_changed,
        })
    }

    /// Run one Lua snippet against the editor's scene: execute
    /// as-is on a real `ScriptEngine`, copy the scene back.
    /// The mirror of [`ChatSession::run_basic`] without the
    /// transpile step — Lua is the runtime language. Returns the
    /// run report (logs + whether the scene changed).
    pub fn run_lua(&self, editor: &mut EditorState, source: &str) -> Result<LuaRun, ChatError> {
        let before = scene_json(&editor.scene);
        let engine = scripting::ScriptEngine::with_scene(editor.scene.clone())
            .map_err(|e| ChatError::Script(e.to_string()))?;
        engine
            .run_lua(source)
            .map_err(|e| ChatError::Script(e.to_string()))?;
        let logs = engine.logs();
        let new_scene = engine.scene();
        let scene_changed = scene_json(&new_scene) != before;
        editor.scene = new_scene;
        Ok(LuaRun {
            source: source.to_string(),
            logs,
            scene_changed,
        })
    }

    /// Send a user message: the tool-call loop. Appends the user
    /// message, asks the LLM, executes any tool calls / Basic blocks
    /// / Lua blocks it emitted, feeds the results back, and loops
    /// until the LLM answers without further calls (or the round cap
    /// is hit). A confirmation-gated call stops the turn immediately
    /// with `pending` set — the chat never confirms on its own.
    pub fn send(&mut self, editor: &mut EditorState, text: &str) -> Result<ChatTurn, ChatError> {
        let text = text.trim();
        if text.is_empty() {
            return Ok(ChatTurn::default());
        }
        self.messages.push(ChatMessage::user(text));
        // AI-assist gate FIRST: a playtest / balance request with
        // its gates off is refused here, before any BYOK call and
        // before any tool runs. The refusal is a normal turn (the
        // user message + this reply stay in history). With both
        // gates on the request passes through to the LLM flow.
        if let Some(req) = detect_ai_assist_request(text) {
            let on = match req {
                AiAssistRequest::Playtest => editor.ai_assist.playtest_on(),
                AiAssistRequest::Balance => editor.ai_assist.balance_on(),
            };
            if !on {
                let reply = ai_assist_disabled_reply(req);
                self.messages.push(ChatMessage::assistant(&reply));
                let mut turn = ChatTurn::default();
                turn.reply = reply;
                return Ok(turn);
            }
        }
        // Docs lookup (local, no model call — see panels/docs.rs):
        // a "how do I…" question answered from the bundled offline
        // docs costs no BYOK call and needs no AI gate. The docs
        // answer is a normal turn (the user message + this reply
        // stay in history). Bare statements always fall through to
        // the LLM flow below.
        if let Some(quote) = crate::panels::docs::docs_answer_for(text) {
            self.messages.push(ChatMessage::assistant(&quote));
            let mut turn = ChatTurn::default();
            turn.reply = quote;
            return Ok(turn);
        }
        let mut turn = ChatTurn::default();
        let mut last_reply = String::new();
        for _ in 0..self.max_tool_rounds {
            let reply = self.ask_llm()?;
            last_reply = reply.clone();
            self.messages.push(ChatMessage::assistant(&reply));
            let tool_calls = parse_tool_calls(&reply);
            let basic_blocks = extract_basic_blocks(&reply);
            let lua_blocks = extract_lua_blocks(&reply);
            let mut fed_back = false;
            for call in &tool_calls {
                turn.tool_calls.push(call.clone());
                let before = scene_json(&editor.scene);
                match self.call_mcp_tool(editor, &call.tool, &call.args) {
                    Ok(result) => {
                        turn.tool_results.push((call.tool.clone(), result.clone()));
                        self.messages.push(ChatMessage::tool(&format!(
                            "Tool result ({}): {}",
                            call.tool, result
                        )));
                        fed_back = true;
                    }
                    Err(message) if is_confirmation_refusal(&message) => {
                        let pending = PendingConfirmation {
                            tool: call.tool.clone(),
                            args: call.args.clone(),
                            warning: message.clone(),
                        };
                        self.messages.push(ChatMessage::tool(&format!(
                            "Tool {} needs confirmation: {}",
                            call.tool, message
                        )));
                        turn.pending = Some(pending.clone());
                        self.pending = Some(pending);
                        turn.reply = reply.clone();
                        return Ok(turn);
                    }
                    Err(message) => {
                        turn.tool_results
                            .push((call.tool.clone(), format!("Error: {message}")));
                        self.messages.push(ChatMessage::tool(&format!(
                            "Tool error ({}): {}",
                            call.tool, message
                        )));
                        fed_back = true;
                    }
                }
                if scene_json(&editor.scene) != before {
                    turn.scene_changed = true;
                }
            }
            for block in &basic_blocks {
                match self.run_basic(editor, block) {
                    Ok(run) => {
                        let summary = if run.logs.is_empty() {
                            format!("Basic ran (scene changed: {})", run.scene_changed)
                        } else {
                            format!(
                                "Basic ran (scene changed: {}); output: {}",
                                run.scene_changed,
                                run.logs.join(" | ")
                            )
                        };
                        self.messages.push(ChatMessage::tool(&summary));
                        if run.scene_changed {
                            turn.scene_changed = true;
                        }
                        turn.basic_runs.push(run);
                        fed_back = true;
                    }
                    Err(e) => {
                        self.messages
                            .push(ChatMessage::tool(&format!("Basic error: {e}")));
                        fed_back = true;
                    }
                }
            }
            // Lua blocks run in the same turn, through the same
            // real ScriptEngine, mirroring Basic above. The
            // script-panel handoff (shell: `hand_off_generated_-
            // to_script_panel`) still runs after `send` returns,
            // so a Lua block is BOTH run now AND opened as an
            // unsaved buffer for review/edit/save.
            for block in &lua_blocks {
                match self.run_lua(editor, block) {
                    Ok(run) => {
                        let summary = if run.logs.is_empty() {
                            format!("Lua ran (scene changed: {})", run.scene_changed)
                        } else {
                            format!(
                                "Lua ran (scene changed: {}); output: {}",
                                run.scene_changed,
                                run.logs.join(" | ")
                            )
                        };
                        self.messages.push(ChatMessage::tool(&summary));
                        if run.scene_changed {
                            turn.scene_changed = true;
                        }
                        turn.lua_runs.push(run);
                        fed_back = true;
                    }
                    Err(e) => {
                        self.messages
                            .push(ChatMessage::tool(&format!("Lua error: {e}")));
                        fed_back = true;
                    }
                }
            }
            if !fed_back {
                turn.reply = reply;
                return Ok(turn);
            }
        }
        turn.reply =
            format!("(stopped after {MAX_TOOL_ROUNDS} tool rounds; last reply: {last_reply})");
        Ok(turn)
    }

    /// The user confirmed the pending gated call: re-issue it with
    /// `"confirm": true`, sync the scene, and ask the LLM for a
    /// final answer with the result in context.
    pub fn confirm_pending(&mut self, editor: &mut EditorState) -> Result<ChatTurn, ChatError> {
        let pending = self
            .pending
            .take()
            .ok_or(ChatError::NoPendingConfirmation)?;
        let mut args = pending.args.clone();
        args["confirm"] = json!(true);
        let mut turn = ChatTurn::default();
        turn.tool_calls.push(ToolCall {
            tool: pending.tool.clone(),
            args: args.clone(),
        });
        let before = scene_json(&editor.scene);
        match self.call_mcp_tool(editor, &pending.tool, &args) {
            Ok(result) => {
                turn.tool_results
                    .push((pending.tool.clone(), result.clone()));
                self.messages.push(ChatMessage::tool(&format!(
                    "Tool result ({}): {}",
                    pending.tool, result
                )));
            }
            Err(message) => {
                turn.tool_results
                    .push((pending.tool.clone(), format!("Error: {message}")));
                self.messages.push(ChatMessage::tool(&format!(
                    "Tool error ({}): {}",
                    pending.tool, message
                )));
            }
        }
        if scene_json(&editor.scene) != before {
            turn.scene_changed = true;
        }
        let reply = self.ask_llm()?;
        self.messages.push(ChatMessage::assistant(&reply));
        turn.reply = reply;
        Ok(turn)
    }

    /// The user declined the pending gated call: drop it and record
    /// the refusal in the chat. No tool runs, no LLM call.
    pub fn decline_pending(&mut self) -> Option<PendingConfirmation> {
        let pending = self.pending.take()?;
        self.messages.push(ChatMessage::tool(&format!(
            "User declined {} (confirmation not given).",
            pending.tool
        )));
        Some(pending)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use byok::ByokConfig;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{mpsc, Arc};
    use std::thread;

    /// A mock BYOK endpoint the test controls: serves the given
    /// canned OpenAI-compatible responses in order, one per
    /// connection, and records the raw requests it received. The
    /// mock is the LLM only — everything downstream (chat loop,
    /// MCP, scripting, scene) is real.
    struct MockByok {
        port: u16,
        requests: Arc<std::sync::Mutex<Vec<String>>>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl MockByok {
        fn new(responses: Vec<String>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
            let requests_clone = Arc::clone(&requests);
            let handle = thread::spawn(move || {
                for body in responses {
                    let (mut stream, _) = match listener.accept() {
                        Ok(s) => s,
                        Err(_) => return,
                    };
                    let mut raw: Vec<u8> = Vec::new();
                    let mut buf = [0u8; 4096];
                    loop {
                        let n = match stream.read(&mut buf) {
                            Ok(n) => n,
                            Err(_) => return,
                        };
                        if n == 0 {
                            break;
                        }
                        raw.extend_from_slice(&buf[..n]);
                        if let Some(pos) = find_subslice(&raw, b"\r\n\r\n") {
                            let headers = String::from_utf8_lossy(&raw[..pos]).to_string();
                            let len = headers
                                .lines()
                                .find_map(|l| {
                                    l.to_ascii_lowercase()
                                        .strip_prefix("content-length:")
                                        .and_then(|v| v.trim().parse::<usize>().ok())
                                })
                                .unwrap_or(0);
                            if raw.len() >= pos + 4 + len {
                                break;
                            }
                        }
                    }
                    requests_clone
                        .lock()
                        .unwrap()
                        .push(String::from_utf8_lossy(&raw).to_string());
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                }
            });
            Self {
                port,
                requests,
                handle: Some(handle),
            }
        }

        fn config(&self) -> ByokConfig {
            ByokConfig {
                base_url: format!("http://127.0.0.1:{}", self.port),
                api_key: None,
                model: "mock-model".to_string(),
            }
        }

        fn requests(&self) -> Vec<String> {
            self.requests.lock().unwrap().clone()
        }

        fn finish(mut self) {
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }

    fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack.windows(needle.len()).position(|w| w == needle)
    }

    fn chat_response(content: &str) -> String {
        serde_json::to_string(&json!({
            "choices": [{ "message": { "role": "assistant", "content": content } }]
        }))
        .unwrap()
    }

    fn session_with_mock(mock: &MockByok) -> ChatSession {
        ChatSession::new(Some(mock.config())).expect("mock session must start")
    }

    fn balance_reviews() -> Vec<BalanceSuggestionReview> {
        [
            (
                ai_balance::TweakKind::Health,
                100.0,
                80.0,
                Some("set_physics enemy_health (real EnemyComponent field)".to_string()),
            ),
            (ai_balance::TweakKind::Speed, 5.0, 4.5, None),
            (ai_balance::TweakKind::SpawnRate, 1.0, 0.8, None),
        ]
        .into_iter()
        .map(
            |(kind, before, after, mcp_mapping)| BalanceSuggestionReview {
                suggestion: ai_balance::BalancingSuggestion {
                    target_id: "obj-goblin".to_string(),
                    target_name: "Goblin".to_string(),
                    kind,
                    before,
                    after,
                    // Health carries the live enemy.health baseline
                    // (`before` IS the run-time scene health); the
                    // removed mass_kg durability proxy is deprecated
                    // and always None in reports this crate produces.
                    expected_health: (kind == ai_balance::TweakKind::Health).then_some(before),
                    expected_mass_kg: None,
                    rationale: "too hard".to_string(),
                    accepted: false,
                    mcp_mapping,
                },
                status: None,
            },
        )
        .collect()
    }

    fn balance_editor() -> EditorState {
        let mut editor = EditorState::new_empty("Balance review");
        editor.set_ai_enabled(true);
        editor.set_ai_balance_enabled(true);
        editor
            .add_object(engine_core::GameObject::sprite_2d(
                "obj-goblin",
                "Goblin",
                "goblin.png",
            ))
            .expect("balance target must be added");
        editor
    }

    fn target_mass_kg(editor: &EditorState) -> f64 {
        serde_json::to_value(&editor.scene).unwrap()["objects"][0]["physics"]["mass_kg"]
            .as_f64()
            .unwrap()
    }

    fn target_enemy_health(editor: &EditorState) -> f32 {
        editor.scene.objects[0].enemy_stats().health
    }

    #[test]
    fn sync_play_stats_mirrors_live_counters_into_mcp_engine_state() {
        let mut session = ChatSession::new_without_byok().expect("session must start");
        // The MCP state starts with zeroed counters …
        let before = session.mcp.lock().expect("mcp lock").play_stats;
        assert_eq!(before, engine_core::PlayStats::default());
        // … and carries whatever the Play loop hands it, verbatim.
        let mut stats = engine_core::PlayStats::default();
        stats.record_death();
        stats.record_fall();
        stats.record_damage(12.5);
        stats.record_kill();
        session.sync_play_stats(stats);
        let synced = session.mcp.lock().expect("mcp lock").play_stats;
        assert_eq!(synced.deaths, 1);
        assert_eq!(synced.falls, 1);
        assert_eq!(synced.damage_taken, 12.5);
        assert_eq!(synced.kills, 1);
        // A later sync replaces, never accumulates on top.
        session.sync_play_stats(engine_core::PlayStats::default());
        assert_eq!(
            session.mcp.lock().expect("mcp lock").play_stats,
            engine_core::PlayStats::default()
        );
    }

    #[test]
    fn explicit_balance_run_populates_unchecked_review_rows() {
        let mut session = ChatSession::new_without_byok().expect("session must start");
        let mut editor = balance_editor();
        let mut assist = editor.ai_assist.clone();
        assist.max_ticks = 1;
        session.set_ai_assist(&assist);

        let result = session
            .call_mcp_tool(
                &mut editor,
                ai_balance::mcp::RUN_TOOL_NAME,
                &json!({"target_id": "obj-goblin", "target_name": "Goblin", "runs": 1}),
            )
            .expect("explicit balance run should return a report");
        let report: ai_balance::BalanceReport =
            serde_json::from_str(&result).expect("balance report should deserialize");

        assert_eq!(report.runs.len(), 1);
        assert_eq!(report.suggestions.len(), 3);
        // The run captures the live enemy.health (100.0, the
        // EnemyComponent default — the goblin has no component yet)
        // as the health suggestion's compare-and-set baseline; the
        // removed mass_kg proxy is never set in a report anymore.
        assert_eq!(report.suggestions[0].expected_health, Some(100.0));
        assert_eq!(report.suggestions[0].expected_mass_kg, None);
        assert_eq!(
            session.balance_suggestions().len(),
            report.suggestions.len(),
            "the editor review list must retain each report suggestion"
        );
        assert!(session
            .balance_suggestions()
            .iter()
            .all(|review| !review.suggestion.accepted && review.status.is_none()));
    }

    #[test]
    fn balance_suggestions_are_unchecked_and_do_not_mutate_without_selection() {
        let mut session = ChatSession::new_without_byok().expect("session must start");
        let mut editor = balance_editor();
        session.balance_suggestions = balance_reviews();

        assert!(session
            .balance_suggestions()
            .iter()
            .all(|review| !review.suggestion.accepted));
        let error = session
            .apply_accepted_balance_suggestions(&mut editor)
            .expect_err("unchecked suggestions must not be applied");
        assert!(error.contains("Select at least one"), "got: {error}");
        assert_eq!(target_mass_kg(&editor), 1.0, "scene must remain unchanged");
        assert!(session
            .balance_suggestions()
            .iter()
            .all(|review| review.status.is_none()));
    }

    #[test]
    fn selected_balance_suggestions_apply_all_three_enemy_stats() {
        let mut session = ChatSession::new_without_byok().expect("session must start");
        let mut editor = balance_editor();
        session.balance_suggestions = balance_reviews();
        for index in 0..3 {
            assert!(session.set_balance_suggestion_accepted(index, true));
        }

        let summary = session
            .apply_accepted_balance_suggestions(&mut editor)
            .expect("both gates are on and all three suggestions were checked");
        assert!(summary.contains("Applied 3 selected tweak(s)"), "{summary}");
        assert!(summary.contains("0 not addressable"), "{summary}");
        assert!(summary.contains("0 failed"), "{summary}");
        // Health writes the real enemy.health field now — the
        // removed mass_kg durability proxy is untouched (stays 1.0).
        assert_eq!(target_enemy_health(&editor), 80.0);
        assert_eq!(target_mass_kg(&editor), 1.0, "mass proxy untouched");

        let scene = serde_json::to_value(&editor.scene).unwrap();
        let enemy = &scene["objects"][0]["enemy"];
        assert!(
            (enemy["speed"].as_f64().unwrap() - 4.5).abs() < 1e-6,
            "speed must land on the enemy component, not physics"
        );
        assert!(
            (enemy["spawn_rate"].as_f64().unwrap() - 0.8).abs() < 1e-6,
            "spawn rate must land on the enemy component, not physics"
        );
        assert_eq!(
            session.balance_suggestions()[0].status.as_deref(),
            Some("Applied: enemy.health → 80.00")
        );
        assert_eq!(
            session.balance_suggestions()[1].status.as_deref(),
            Some("Applied: enemy.speed → 4.50")
        );
        assert_eq!(
            session.balance_suggestions()[2].status.as_deref(),
            Some("Applied: enemy.spawn_rate → 0.80")
        );
        assert!(session
            .balance_suggestions()
            .iter()
            .all(|review| !review.suggestion.accepted));
        assert!(
            session
                .apply_accepted_balance_suggestions(&mut editor)
                .unwrap_err()
                .contains("Select at least one"),
            "applied suggestions are one-shot"
        );
    }

    #[test]
    fn stale_balance_suggestion_does_not_overwrite_newer_health() {
        let mut session = ChatSession::new_without_byok().expect("session must start");
        let mut editor = balance_editor();
        let mut assist = editor.ai_assist.clone();
        assist.max_ticks = 1;
        session.set_ai_assist(&assist);
        session
            .call_mcp_tool(
                &mut editor,
                ai_balance::mcp::RUN_TOOL_NAME,
                &json!({"target_id": "obj-goblin", "target_name": "Goblin", "runs": 1}),
            )
            .expect("explicit balance run should return a report");
        assert!(session.set_balance_suggestion_accepted(0, true));

        // The scene's enemy.health moved since the run captured
        // its baseline (100.0) — the compare-and-set guard must
        // refuse rather than overwrite the newer value. (The old
        // mass_kg proxy no longer guards anything.)
        editor.scene.objects[0].enemy = Some(engine_core::EnemyComponent {
            health: 5.0,
            ..Default::default()
        });
        let summary = session
            .apply_accepted_balance_suggestions(&mut editor)
            .expect("a stale apply is reported as a failed suggestion");
        assert!(summary.contains("1 failed"), "{summary}");
        assert_eq!(
            target_enemy_health(&editor),
            5.0,
            "newer health must be preserved"
        );
        assert!(session.balance_suggestions()[0]
            .status
            .as_deref()
            .unwrap()
            .contains("stale"));
    }

    #[test]
    fn docs_question_is_answered_from_bundled_docs_without_a_model_call() {
        let mut session = ChatSession::new_without_byok().expect("session must start");
        let mut editor = EditorState::new_empty("Docs chat");
        let turn = session
            .send(&mut editor, "how do I save my game checkpoint?")
            .expect("a docs question must answer without a model");
        assert!(
            turn.reply.contains("From the bundled docs"),
            "docs quote expected, got: {}",
            turn.reply
        );
        assert!(
            turn.tool_calls.is_empty(),
            "docs answers make no tool calls"
        );
        // No BYOK is configured, so a model call would have failed
        // — reaching here proves the docs path never asked the LLM.
        assert!(
            session
                .messages()
                .iter()
                .any(|m| m.content.contains("From the bundled docs")),
            "docs reply must stay in history"
        );
    }

    #[test]
    fn balance_application_rechecks_both_live_ai_gates() {
        for (ai_enabled, balance_enabled) in [(false, true), (true, false)] {
            let mut session = ChatSession::new_without_byok().expect("session must start");
            let mut editor = balance_editor();
            editor.set_ai_enabled(ai_enabled);
            editor.set_ai_balance_enabled(balance_enabled);
            session.balance_suggestions = balance_reviews();
            assert!(session.set_balance_suggestion_accepted(0, true));

            let error = session
                .apply_accepted_balance_suggestions(&mut editor)
                .expect_err("either disabled gate must block application");
            assert!(
                error.contains("AI difficulty balancing is disabled"),
                "{error}"
            );
            assert_eq!(
                target_mass_kg(&editor),
                1.0,
                "disabled gate must not mutate"
            );
            assert!(session.balance_suggestions()[0].status.is_none());
        }
    }

    #[test]
    fn system_prompt_includes_full_basic_reference_and_glb_context() {
        let (prompt, source) = build_system_prompt();
        // The reference must be the real scripting-crate reference
        // (embedded via scripting::basic_reference()), not the
        // fallback summary.
        match &source {
            BasicReferenceSource::ScriptingCrateEmbedded => {}
            BasicReferenceSource::ScriptingCrateFile(path) => {
                assert!(
                    path.ends_with("STANBEYOND-BASIC.md"),
                    "unexpected reference path: {}",
                    path.display()
                );
            }
            BasicReferenceSource::Fallback => {
                panic!("expected the real STANBEYOND-BASIC.md, got the fallback summary")
            }
        }
        // The full reference text is in the prompt, verbatim.
        assert!(
            prompt.contains("# STANBEYOND Basic"),
            "prompt lacks the reference title"
        );
        assert!(
            prompt.contains("STANBEYOND BASIC REFERENCE"),
            "prompt lacks the Basic reference marker"
        );
        assert!(
            prompt.contains("CREATE SPRITE"),
            "prompt lacks Basic statements from the reference"
        );
        // The GLB tab context is in the prompt too.
        assert!(
            prompt.contains("3D MODELING TAB CONTEXT"),
            "prompt lacks the GLB tab context"
        );
        assert!(
            prompt.contains("ccore/ThreeJS-3D-GLB-Assets"),
            "prompt lacks dataset 1"
        );
        assert!(
            prompt.contains("import_glb"),
            "prompt lacks the import_glb workflow"
        );
        // The MCP tool catalogue + the tool-call protocol.
        assert!(prompt.contains("create_object"), "prompt lacks MCP tools");
        assert!(
            prompt.contains("tool-call"),
            "prompt lacks the tool-call format"
        );
        assert!(
            prompt.contains("NEVER put \"confirm\": true"),
            "prompt lacks the no-auto-confirm rule"
        );
        assert!(
            prompt.contains("never choose or mark a suggestion accepted"),
            "prompt must keep suggestion acceptance under user control"
        );
        assert!(
            prompt.contains(
                "only the user can check suggestions and click the editor's Apply button"
            ),
            "prompt must reserve application for the user's editor action"
        );
    }

    #[test]
    fn mcp_auto_connect_lists_tools_at_session_start() {
        let session = ChatSession::new_without_byok().expect("session must start");
        assert!(
            session.mcp_connected(),
            "in-process MCP must answer the handshake"
        );
        assert!(!session.has_byok(), "no endpoint configured");
        for tool in [
            "create_object",
            "delete_object",
            "list_objects",
            "import_glb",
        ] {
            assert!(
                session.mcp_tools().iter().any(|t| t == tool),
                "MCP tools must include {tool}; got: {:?}",
                session.mcp_tools()
            );
        }
    }

    #[test]
    fn tool_call_parsing_accepts_single_array_and_multiple_blocks() {
        let single = "Here:\n```tool-call\n{\"tool\": \"create_object\", \"args\": {\"name\": \"Coin\"}}\n```\n";
        let calls = parse_tool_calls(single);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].tool, "create_object");
        assert_eq!(calls[0].args["name"], "Coin");

        let array = "```tool-call\n[{\"tool\": \"a\", \"args\": {}}, {\"tool\": \"b\", \"args\": {\"x\": 1}}]\n```";
        let calls = parse_tool_calls(array);
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1].tool, "b");

        let two = "```tool-call\n{\"tool\": \"a\", \"args\": {}}\n```\ntext\n```tool-call\n{\"tool\": \"b\", \"args\": {}}\n```";
        assert_eq!(parse_tool_calls(two).len(), 2);

        assert!(parse_tool_calls("no calls here").is_empty());
        assert!(parse_tool_calls("```tool-call\nnot json\n```").is_empty());
        assert!(parse_tool_calls("```tool-call\n{\"args\": {}}\n```").is_empty());
    }

    #[test]
    fn basic_block_extraction_keeps_source_order() {
        let reply = "Intro\n```basic\nCREATE SPRITE \"A\"\n```\nmid\n```stanbeyond-basic\nCREATE BOX \"B\"\n```\n```basic\nPRINT \"done\"\n```";
        let blocks = extract_basic_blocks(reply);
        assert_eq!(blocks.len(), 3);
        assert!(
            blocks[0].contains("\"A\""),
            "first block wrong: {}",
            blocks[0]
        );
        assert!(
            blocks[1].contains("\"B\""),
            "second block wrong: {}",
            blocks[1]
        );
        assert!(
            blocks[2].contains("PRINT"),
            "third block wrong: {}",
            blocks[2]
        );
        assert!(extract_basic_blocks("no code").is_empty());
    }

    #[test]
    fn lua_block_extraction_for_script_panel_handoff() {
        // Lua is first-class alongside Basic: the chat hands ```lua
        // blocks to the script panel (open_generated) the same way.
        let reply = "Here is the script:\n```lua\ncreate_object(\"Hero\", \"sprite\", 10, 20, 0)\nprint(\"done\")\n```\nAnd a Basic one:\n```basic\nPRINT \"hi\"\n```";
        let blocks = extract_lua_blocks(reply);
        assert_eq!(blocks.len(), 1);
        assert!(
            blocks[0].contains("create_object"),
            "block wrong: {}",
            blocks[0]
        );
        assert!(extract_lua_blocks("no code").is_empty());
        assert!(extract_lua_blocks("```basic\nPRINT \"hi\"\n```").is_empty());
    }

    #[test]
    fn chat_handoff_opens_generated_code_as_unsaved_buffer() {
        // Chat -> script-panel handoff: generated blocks land in the
        // panel as unsaved buffers; the chat writes no file.
        let mut editor = EditorState::new_empty("Handoff");
        let reply = "Here:\n```basic\nPRINT \"hi\"\n```\n```lua\nprint(\"yo\")\n```";
        let opened = hand_off_generated_to_script_panel(&mut editor, reply);
        assert_eq!(opened.len(), 2, "both blocks must open: {opened:?}");
        assert_eq!(opened[0], "ai-generated.sb");
        assert_eq!(opened[1], "ai-generated-lua.lua");
        // The last opened buffer is the Lua one; it is unsaved.
        let open = editor.scripts_panel.open_script().unwrap();
        assert_eq!(open.name, "ai-generated-lua");
        assert!(open.contents.contains("print(\"yo\")"));
        assert!(open.is_dirty(), "generated buffer must be unsaved");
        assert!(open.is_new(), "generated buffer must not exist on disk");
        // Nothing was written to the scripts dir.
        assert!(!editor
            .scripts_panel
            .scripts_dir()
            .join("ai-generated.sb")
            .exists());
        assert!(!editor
            .scripts_panel
            .scripts_dir()
            .join("ai-generated-lua.lua")
            .exists());
        // A reply with no code opens nothing.
        let mut editor2 = EditorState::new_empty("Handoff2");
        assert!(hand_off_generated_to_script_panel(&mut editor2, "plain text").is_empty());
        assert!(editor2.scripts_panel.open_script().is_none());
    }

    #[test]
    fn proof_basic_snippet_creates_and_moves_object() {
        // REQUIRED v0.1 PROOF TEST: the mock "AI" generates a
        // STANBEYOND Basic snippet; the chat runs it through the
        // REAL transpiler + ScriptEngine; the scene must show the
        // effect. The mock is the LLM only.
        let first = "I will create the hero and move it:\n```basic\nLET hero = CREATE SPRITE \"Hero\"\nMOVE hero, 10, 20\nPRINT \"Hero placed\"\n```";
        let second = "Done — Hero is at (10, 20).";
        let mock = MockByok::new(vec![chat_response(first), chat_response(second)]);
        let mut session = session_with_mock(&mock);
        let mut editor = EditorState::new_empty("Proof");
        let turn = session
            .send(&mut editor, "Add a hero sprite at 10, 20")
            .expect("chat turn must succeed");
        assert_eq!(turn.basic_runs.len(), 1, "one Basic block must run");
        assert!(
            turn.basic_runs[0]
                .logs
                .iter()
                .any(|l| l.contains("Hero placed")),
            "script PRINT output must be captured: {:?}",
            turn.basic_runs[0].logs
        );
        assert!(turn.scene_changed, "the run must change the scene");
        let hero = editor
            .scene
            .objects
            .iter()
            .find(|o| o.name == "Hero")
            .expect("the Basic snippet must create the Hero object");
        assert_eq!((hero.position.x, hero.position.y), (10.0, 20.0));
        assert_eq!(turn.reply, second);
        assert!(turn.pending.is_none());
        // The LLM saw a real chat-completions request.
        let reqs = mock.requests();
        assert_eq!(reqs.len(), 2, "two LLM calls: snippet, then final answer");
        assert!(reqs[0].contains("POST /chat/completions"));
        assert!(reqs[0].contains("Add a hero sprite"));
        mock.finish();
    }

    #[test]
    fn proof_lua_snippet_creates_and_moves_object() {
        // REQUIRED v0.1 PROOF TEST (Lua mirror of
        // `proof_basic_snippet_creates_and_moves_object`): the mock
        // "AI" generates a Lua snippet; the chat runs it through
        // the REAL ScriptEngine (no transpile — Lua is the runtime
        // language); the scene must show the effect. The mock is
        // the LLM only.
        let first = "I will create the hero and move it:\n```lua\nlocal hero = create_object(\"Hero\", \"sprite\", 0, 0, 0)\nmove_object(hero, 10, 20, 0)\nprint(\"Hero placed\")\n```";
        let second = "Done — Hero is at (10, 20).";
        let mock = MockByok::new(vec![chat_response(first), chat_response(second)]);
        let mut session = session_with_mock(&mock);
        let mut editor = EditorState::new_empty("Proof");
        let turn = session
            .send(&mut editor, "Add a hero sprite at 10, 20")
            .expect("chat turn must succeed");
        assert_eq!(turn.lua_runs.len(), 1, "one Lua block must run");
        assert!(
            turn.lua_runs[0]
                .logs
                .iter()
                .any(|l| l.contains("Hero placed")),
            "script PRINT output must be captured: {:?}",
            turn.lua_runs[0].logs
        );
        assert!(turn.scene_changed, "the run must change the scene");
        let hero = editor
            .scene
            .objects
            .iter()
            .find(|o| o.name == "Hero")
            .expect("the Lua snippet must create the Hero object");
        assert_eq!((hero.position.x, hero.position.y), (10.0, 20.0));
        assert_eq!(turn.reply, second);
        assert!(turn.pending.is_none());
        // The LLM saw a real chat-completions request.
        let reqs = mock.requests();
        assert_eq!(reqs.len(), 2, "two LLM calls: snippet, then final answer");
        assert!(reqs[0].contains("POST /chat/completions"));
        assert!(reqs[0].contains("Add a hero sprite"));
        mock.finish();
    }

    #[test]
    fn proof_mcp_tool_call_creates_object() {
        // Chat -> MCP -> scene path, also real end to end.
        let first = "Creating it now:\n```tool-call\n{\"tool\": \"create_object\", \"args\": {\"name\": \"Coin\", \"kind\": \"sprite_2d\", \"position\": [1, 2, 0]}}\n```";
        let second = "Coin added at (1, 2).";
        let mock = MockByok::new(vec![chat_response(first), chat_response(second)]);
        let mut session = session_with_mock(&mock);
        let mut editor = EditorState::new_empty("Proof");
        let turn = session
            .send(&mut editor, "Add a coin at 1, 2")
            .expect("chat turn must succeed");
        assert_eq!(turn.tool_calls.len(), 1);
        assert_eq!(turn.tool_calls[0].tool, "create_object");
        assert!(turn.scene_changed);
        let coin = editor
            .scene
            .objects
            .iter()
            .find(|o| o.name == "Coin")
            .expect("the MCP tool must create the Coin object");
        assert_eq!((coin.position.x, coin.position.y), (1.0, 2.0));
        assert_eq!(turn.reply, second);
        mock.finish();
    }

    #[test]
    fn confirmation_gate_is_surfaced_not_auto_confirmed() {
        // Seed the scene with one object, then ask the mock "AI" to
        // delete it WITHOUT confirm. The turn must stop with a
        // pending confirmation and the object must survive.
        let mut editor = EditorState::new_empty("Proof");
        editor
            .add_object(engine_core::GameObject::sprite_2d(
                "victim", "Victim", "coin.png",
            ))
            .unwrap();
        let victim_id = editor.scene.objects[0].id.clone();
        let first = format!(
            "Deleting it:\n```tool-call\n{{\"tool\": \"delete_object\", \"args\": {{\"id\": \"{victim_id}\"}}}}\n```"
        );
        let after_confirm = "Deleted.";
        let mock = MockByok::new(vec![chat_response(&first), chat_response(after_confirm)]);
        let mut session = session_with_mock(&mock);
        let turn = session
            .send(&mut editor, "Delete the victim")
            .expect("chat turn must succeed");
        assert!(
            turn.pending.is_some(),
            "the gate must produce a pending confirmation"
        );
        let pending = turn.pending.clone().unwrap();
        assert_eq!(pending.tool, "delete_object");
        assert!(
            pending.warning.contains("Confirmation required"),
            "warning must explain the gate: {}",
            pending.warning
        );
        assert_eq!(
            editor.scene.objects.len(),
            1,
            "the object must survive until the user confirms"
        );
        assert!(session.pending().is_some());
        // The user confirms: the call re-issues with confirm: true.
        let confirmed = session
            .confirm_pending(&mut editor)
            .expect("confirm must succeed");
        assert!(confirmed.scene_changed);
        assert!(
            editor.scene.objects.is_empty(),
            "confirmed delete must remove it"
        );
        assert_eq!(confirmed.reply, after_confirm);
        assert!(session.pending().is_none());
        mock.finish();
    }

    #[test]
    fn decline_pending_drops_the_call_without_running_it() {
        let mut editor = EditorState::new_empty("Proof");
        editor
            .add_object(engine_core::GameObject::sprite_2d(
                "victim", "Victim", "coin.png",
            ))
            .unwrap();
        let victim_id = editor.scene.objects[0].id.clone();
        let first = format!(
            "```tool-call\n{{\"tool\": \"delete_object\", \"args\": {{\"id\": \"{victim_id}\"}}}}\n```"
        );
        let mock = MockByok::new(vec![chat_response(&first)]);
        let mut session = session_with_mock(&mock);
        let turn = session
            .send(&mut editor, "Delete it")
            .expect("turn must succeed");
        assert!(turn.pending.is_some());
        let declined = session
            .decline_pending()
            .expect("a pending call must exist");
        assert_eq!(declined.tool, "delete_object");
        assert_eq!(
            editor.scene.objects.len(),
            1,
            "declined delete must not run"
        );
        assert!(session.pending().is_none());
        mock.finish();
    }

    #[test]
    fn send_without_byok_reports_no_endpoint() {
        let mut session = ChatSession::new_without_byok().expect("session must start");
        let mut editor = EditorState::new_empty("Proof");
        let err = session.send(&mut editor, "hello").unwrap_err();
        assert!(matches!(err, ChatError::NoByok), "got: {err}");
        // The user message is still in the list (the panel shows it).
        assert_eq!(session.messages().len(), 1);
    }

    #[test]
    fn system_prompt_gate_section_reflects_gates() {
        // Default (all off): the section states every feature is
        // DISABLED and names both gates.
        let (prompt, _) = build_system_prompt();
        assert!(prompt.contains("AI ASSIST (OPTIONAL"), "got: {prompt}");
        assert!(prompt.contains("AI master switch (AiAssist.ai_enabled): OFF"));
        assert!(prompt.contains("AI playtester, item 11 (AiAssist.playtest_enabled): DISABLED"));
        assert!(prompt
            .contains("AI difficulty balancing, item 12 (AiAssist.balance_enabled): DISABLED"));
        assert!(prompt.contains("run_ai_playtest"));
        assert!(prompt.contains("run_ai_balance"));
        assert!(
            !prompt.contains("no balance tool exists"),
            "the stale no-tool note must be gone now run_ai_balance is wired: {prompt}"
        );
        // Both gates on for the playtester: the section says so.
        let on = AiAssist {
            ai_enabled: true,
            playtest_enabled: true,
            ..AiAssist::default()
        };
        let (prompt_on, _) = build_system_prompt_with_ai_assist(&on);
        assert!(prompt_on.contains("AI master switch (AiAssist.ai_enabled): ON"));
        assert!(prompt_on.contains("AI playtester, item 11 (AiAssist.playtest_enabled): ENABLED"));
        assert!(prompt_on
            .contains("AI difficulty balancing, item 12 (AiAssist.balance_enabled): DISABLED"));
        // set_ai_assist rebuilds the session prompt + pushes the
        // gates into the hosted MCP session.
        let mut session = ChatSession::new_without_byok().expect("session must start");
        assert!(session.system_prompt().contains("ai_enabled): OFF"));
        session.set_ai_assist(&on);
        assert!(session.system_prompt().contains("ai_enabled): ON"));
        assert!(session.ai_assist().playtest_on());
        let mcp = session.mcp.lock().unwrap();
        assert!(mcp.ai_enabled);
        assert!(mcp.ai_playtest_enabled);
        assert!(!mcp.ai_balance_enabled);
        assert!(mcp.ai_playtest_on());
        assert!(!mcp.ai_balance_on());
    }

    #[test]
    fn detect_ai_assist_request_matches_only_explicit_asks() {
        assert_eq!(
            detect_ai_assist_request("please playtest my game"),
            Some(AiAssistRequest::Playtest)
        );
        assert_eq!(
            detect_ai_assist_request("Play-test the level for me"),
            Some(AiAssistRequest::Playtest)
        );
        assert_eq!(
            detect_ai_assist_request("can you balance the difficulty?"),
            Some(AiAssistRequest::Balance)
        );
        assert_eq!(
            detect_ai_assist_request("rebalance the game"),
            Some(AiAssistRequest::Balance)
        );
        assert_eq!(detect_ai_assist_request("add a coin"), None);
        // Difficulty feedback is not a balancer request.
        assert_eq!(detect_ai_assist_request("this level is too hard"), None);
        assert_eq!(detect_ai_assist_request("make the jump higher"), None);
    }

    #[test]
    fn send_refuses_playtest_and_balance_without_byok_call() {
        // Gates off: the request is refused BEFORE any BYOK call —
        // the mock records zero requests — and no tool runs.
        let mock = MockByok::new(vec![chat_response("should never be used")]);
        let mut session = session_with_mock(&mock);
        let mut editor = EditorState::new_empty("GateProof");
        let turn = session
            .send(&mut editor, "please playtest my game")
            .expect("refusal is a turn, not an error");
        assert!(turn.reply.contains("disabled"), "got: {}", turn.reply);
        assert!(turn.reply.contains("AI master switch"));
        assert!(turn.tool_calls.is_empty());
        assert!(!turn.scene_changed);
        assert!(
            mock.requests().is_empty(),
            "refused request must not call BYOK"
        );
        // Do NOT mock.finish(): its accept thread blocks forever
        // when zero requests arrive, and joining it would hang the
        // run. Dropping the mock is safe — the detached thread dies
        // with the test process, and the assertion above is the proof.
        drop(mock);

        let mock = MockByok::new(vec![chat_response("should never be used")]);
        let mut session = session_with_mock(&mock);
        let mut editor = EditorState::new_empty("GateProof");
        let turn = session
            .send(&mut editor, "balance the difficulty for me")
            .expect("refusal is a turn, not an error");
        assert!(turn.reply.contains("disabled"), "got: {}", turn.reply);
        assert!(mock.requests().is_empty());
        drop(mock); // see above — finish() would hang on zero requests
    }

    #[test]
    fn send_refuses_when_master_on_alone() {
        // Gate 1 on, gate 2 off: still refused, still zero BYOK calls.
        let mock = MockByok::new(vec![chat_response("should never be used")]);
        let mut session = session_with_mock(&mock);
        let mut editor = EditorState::new_empty("GateProof");
        editor.set_ai_enabled(true);
        session.set_ai_assist(&editor.ai_assist);
        let turn = session
            .send(&mut editor, "please playtest my game")
            .expect("refusal is a turn, not an error");
        assert!(turn.reply.contains("disabled"), "got: {}", turn.reply);
        assert!(mock.requests().is_empty());
        drop(mock); // see above — finish() would hang on zero requests
    }

    #[test]
    fn send_passes_gate_when_both_on() {
        // Both gates on: the request reaches the LLM (one mock
        // request) and the plain reply comes back.
        let mock = MockByok::new(vec![chat_response("Sure — I can discuss the playtest.")]);
        let mut session = session_with_mock(&mock);
        let mut editor = EditorState::new_empty("GateProof");
        editor.set_ai_enabled(true);
        editor.set_ai_playtest_enabled(true);
        session.set_ai_assist(&editor.ai_assist);
        let turn = session
            .send(&mut editor, "please playtest my game")
            .expect("gated-on request must flow to the LLM");
        assert!(
            turn.reply.contains("discuss the playtest"),
            "got: {}",
            turn.reply
        );
        assert_eq!(mock.requests().len(), 1, "exactly one LLM call");
        // The LLM call's system prompt states the playtester is on.
        assert!(
            mock.requests()[0].contains("ENABLED"),
            "system prompt must state the gate"
        );
        mock.finish();
    }

    #[test]
    fn call_run_ai_playtest_refuses_when_gates_off() {
        // No BYOK at all: the dispatcher refuses before any driver
        // or model touch, with the AI worker's fixed message.
        let mut session = ChatSession::new_without_byok().expect("session must start");
        let mut editor = EditorState::new_empty("PlaytestTool");
        let err = session
            .call_mcp_tool(&mut editor, "run_ai_playtest", &json!({}))
            .unwrap_err();
        assert!(err.contains("disabled"), "got: {err}");
        assert!(err.contains("ai_enabled"), "got: {err}");
        assert!(err.contains("playtest_enabled"), "got: {err}");
    }

    #[test]
    fn call_run_ai_playtest_runs_when_both_gates_on() {
        // Both gates on, no BYOK client: the real runner runs
        // deterministically through the real McpDriver over this
        // session's MCP state (short session: 30 ticks, no Player
        // so it observes without moving). The report is real JSON
        // with no model notes — no BYOK call happens anywhere.
        let mut session = ChatSession::new_without_byok().expect("session must start");
        let mut editor = EditorState::new_empty("PlaytestTool");
        editor.set_ai_enabled(true);
        editor.set_ai_playtest_enabled(true);
        editor.ai_assist.max_ticks = 30;
        session.set_ai_assist(&editor.ai_assist);
        let out = session
            .call_mcp_tool(&mut editor, "run_ai_playtest", &json!({}))
            .expect("both gates on must run");
        let report: Value = serde_json::from_str(&out).expect("report must be JSON");
        assert_eq!(report["ticks_run"], 30);
        assert_eq!(report["live_physics"], false);
        assert!(report["model_notes"].is_null());
    }

    #[test]
    fn call_run_ai_balance_refuses_when_master_off() {
        // (a) Gate 1 off, gate 2 on: the dispatcher refuses before
        // any run or model touch, with the balancer's fixed message.
        // No BYOK at all in this session, so no BYOK call is even
        // possible — and the balancer makes no model calls anyway.
        let mut session = ChatSession::new_without_byok().expect("session must start");
        let mut editor = EditorState::new_empty("BalanceTool");
        editor.set_ai_balance_enabled(true);
        session.set_ai_assist(&editor.ai_assist);
        let err = session
            .call_mcp_tool(
                &mut editor,
                "run_ai_balance",
                &json!({"target_id": "obj-goblin"}),
            )
            .unwrap_err();
        assert!(err.contains("disabled"), "got: {err}");
        assert!(err.contains("ai_enabled"), "got: {err}");
        assert!(err.contains("balance_enabled"), "got: {err}");
    }

    #[test]
    fn call_run_ai_balance_refuses_when_balance_off_but_master_on() {
        // (b) Gate 1 on, gate 2 off: still refused, still before
        // any run.
        let mut session = ChatSession::new_without_byok().expect("session must start");
        let mut editor = EditorState::new_empty("BalanceTool");
        editor.set_ai_enabled(true);
        session.set_ai_assist(&editor.ai_assist);
        let err = session
            .call_mcp_tool(
                &mut editor,
                "run_ai_balance",
                &json!({"target_id": "obj-goblin"}),
            )
            .unwrap_err();
        assert!(err.contains("disabled"), "got: {err}");
        assert!(err.contains("ai_enabled"), "got: {err}");
        assert!(err.contains("balance_enabled"), "got: {err}");
    }

    #[test]
    fn call_run_ai_balance_runs_when_both_gates_on() {
        // (c) Both gates on, no BYOK client: the real balance pass
        // runs deterministically through the real McpDriver over
        // this session's MCP state (short sessions: 30 ticks, no
        // Player so every run observes without moving and completes
        // 0/5 — "too hard" — hence 3 suggestions). The report is
        // real JSON with every suggestion starting unaccepted, and
        // a run applies nothing by itself. No BYOK call happens
        // anywhere: the session has no BYOK client and the balancer
        // never consults a model.
        let mut session = ChatSession::new_without_byok().expect("session must start");
        let mut editor = EditorState::new_empty("BalanceTool");
        editor
            .add_object(engine_core::GameObject::sprite_2d(
                "obj-goblin",
                "Goblin",
                "goblin.png",
            ))
            .unwrap();
        editor.set_ai_enabled(true);
        editor.set_ai_balance_enabled(true);
        editor.ai_assist.max_ticks = 30;
        session.set_ai_assist(&editor.ai_assist);
        let out = session
            .call_mcp_tool(
                &mut editor,
                "run_ai_balance",
                &json!({"target_id": "obj-goblin", "target_name": "Goblin"}),
            )
            .expect("both gates on must run");
        let report: Value = serde_json::from_str(&out).expect("report must be JSON");
        assert_eq!(report["runs"].as_array().map(|a| a.len()), Some(5));
        assert_eq!(report["suggestions"].as_array().map(|a| a.len()), Some(3));
        assert!(report["suggestions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["accepted"].as_bool() == Some(false)));
        assert!(report["summary"]
            .as_str()
            .unwrap()
            .contains("Played the level 5 time(s)"));
        // A run must not apply anything: the scene is untouched
        // (the goblin is still the only object, unmodified).
        assert_eq!(editor.scene.objects.len(), 1);
    }

    #[test]
    fn basic_transpile_error_is_reported_and_scene_is_unchanged() {
        let first = "```basic\nMOVE hero\n```"; // MOVE needs x, y
        let second = "That snippet was invalid.";
        let mock = MockByok::new(vec![chat_response(first), chat_response(second)]);
        let mut session = session_with_mock(&mock);
        let mut editor = EditorState::new_empty("Proof");
        let turn = session
            .send(&mut editor, "Move the hero")
            .expect("turn must succeed even with a bad snippet");
        assert!(
            turn.basic_runs.is_empty(),
            "an invalid snippet must not run"
        );
        assert!(!turn.scene_changed);
        assert!(editor.scene.objects.is_empty());
        assert!(
            session
                .messages()
                .iter()
                .any(|m| m.role == ChatRole::Tool && m.content.contains("Basic error")),
            "the error must be reported in the chat: {:?}",
            session.messages()
        );
        mock.finish();
    }
}
