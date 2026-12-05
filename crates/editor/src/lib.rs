//! STANBEYOND Spark — editor v0.1.
//!
//! The editor's data model and editing API: the state the UI edits,
//! the dropdown option catalogs the UI shows, and the functions that
//! mutate state. Every mutation goes through a validated function so
//! the UI (and the MCP server, and tests) cannot put the scene into
//! an inconsistent state.
//!
//! Visual scripting is dropdowns + checkboxes ONLY. There is no node
//! graph and no wires anywhere in this crate: an event is one linear
//! [`engine_core::EventRow`] (When / If / Do), and every field of a
//! row must be one of the values in the option catalogs below.
//!
//! Automatic lighting is edited the same way: light type, intensity,
//! colour, shadows and range/angle are inspector dropdowns/checkboxes
//! on the selected object (see `state`); the engine owns shadows,
//! falloff and PBR response.
//!
//! Mods are listed in the Mods panel (`mods_panel`): startup scan of
//! `mods/` / `addons/` / `scripts/` (JSON, native, WASM, Lua, Basic,
//! packs) with enable/disable checkboxes. Native mods need explicit
//! user confirmation after a trust warning — never auto-run.
//!
//! Community packs are browsed in the Mod Browser panel
//! (`mod_browser_panel`, launch item 8): local catalogs in
//! `mods/community/` plus an optional user-configured remote catalog
//! (fetched only when the user asks), install into `mods/`, same
//! native trust gate, community listings never shown as verified.
//!
//! GPUI shell: see `GPUI_STATUS.md` at the crate root for the honest
//! probe result of building Zed's GPUI framework with rustc 1.100.0
//! in this VM, and `examples/gpui_probe.rs` for the minimal GPUI app
//! used for the probe. The data model in this file is framework-free
//! on purpose: the GPUI shell (when it builds) renders this state,
//! and the same state is what the fallback / headless paths exercise.
//! That also keeps the editor portable: the same `EditorState`
//! drives the desktop shell and the touch-friendly Android shell
//! (44px minimum tap targets, same dropdowns/checkboxes, same
//! project format) — see `README.md` for the Android split.

//! Chat panel: see `chat` — the in-app AI interface (BYOK client
//! reused from the `byok` crate, MCP auto-started in-process, tool-call
//! loop with confirmation gates that are never auto-confirmed, system
//! prompt carrying the full STANBEYOND Basic reference + the 3D
//! Modeling Tab context).

pub mod android_ui;
pub mod bindings;
pub mod catalog;
pub mod chat;
pub mod collab_panel;
pub mod mod_browser_panel;
#[cfg(feature = "gpui")]
pub mod modeling;
pub mod mods_panel;
pub mod panels;
pub mod script_panel;
pub mod share_panel;
#[cfg(feature = "gpui")]
pub mod shell;
pub mod state;
pub mod tabs;
pub mod video_preview;
pub mod vr_panel;

pub use ai_playtest::AiAssist;
pub use android_ui::{AndroidLayout, AndroidPanel, AndroidUiState, TapOutcome};
pub use bindings::BindingsMenuState;
pub use catalog::{
    action_options, collider_kind_options, condition_options, frame_gen_mode_options,
    quality_mode_options, when_options, ACTION_OPTIONS, COLLIDER_KIND_OPTIONS, CONDITION_OPTIONS,
    FRAME_GEN_MODE_OPTIONS, QUALITY_MODE_OPTIONS, WHEN_OPTIONS,
};
pub use chat::{
    build_system_prompt, extract_basic_blocks, extract_lua_blocks, glb_tab_context,
    hand_off_generated_to_script_panel, is_confirmation_refusal, load_basic_reference,
    load_basic_reference_from, parse_tool_calls, BasicReferenceSource, BasicRun, ChatError,
    ChatMessage, ChatRole, ChatSession, ChatTurn, LuaRun, PendingConfirmation, ToolCall,
    BASIC_REFERENCE_FALLBACK, BASIC_REFERENCE_REL_PATH, LUA_FENCE,
};
pub use collab_panel::{CollabMode, CollabPanelState, JoinOffer};
pub use mod_browser_panel::ModBrowserPanel;
#[cfg(feature = "gpui")]
pub use modeling::ModelingBackend;
pub use mods_panel::{EnableOutcome, ModWatcher, ModsPanelState};
pub use script_panel::{
    highlight_source, language_for_path, new_script_template, HighlightSpan, HighlightedLine,
    OpenScript, ScriptPanelError, ScriptPanelState, ScriptRun, TokenKind, BASIC_KEYWORDS,
    BREAKPOINTS_SUPPORTED, LUA_KEYWORDS,
};
pub use share_panel::{ExportStage, PublishStage, SharePanelState};
pub use state::{EditorState, FocusedPanel};
pub use tabs::{
    EditorTab, EditorTabs, GlbSearchHit, GlbValidation, ModelingTabState, RagExampleSummary,
    Viewport2dState, Viewport3dState,
};
pub use video_preview::VideoPreviewController;
pub use vr_panel::{VrMode, VrPanelState};

/// Source selected in the script panel when the user starts editor Play.
/// The open buffer is used verbatim, including unsaved changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayScriptSource {
    pub language: scripting::ScriptLanguage,
    pub source: String,
}

/// Minimal app-owned gameplay session interface consumed by the desktop
/// editor Play loop. Keeping the interface here avoids an editor/app crate
/// dependency cycle while allowing the app's `PlaySession` to own runtime.
pub trait PlaySessionAdapter: 'static {
    fn scene(&self) -> &engine_core::Scene;
    fn body_count(&self) -> usize;
    fn step_ticks(&mut self, ticks: u64);

    /// Live play counters (deaths / damage / kills / falls) the
    /// session recorded while stepping. Physics-only adapters keep
    /// the default empty stats; the app's `PlaySession` returns its
    /// live counters, which the shell mirrors into the chat
    /// session's MCP `EngineState` (see
    /// `ChatSession::sync_play_stats`) so the AI playtester's
    /// `McpDriver` snapshots see the same numbers the Play loop
    /// recorded instead of a second, never-updated copy.
    fn play_stats(&self) -> engine_core::PlayStats {
        engine_core::PlayStats::default()
    }

    /// A terminal script fault is reported here; the session may continue
    /// advancing physics after the script runtime has been disabled.
    fn script_error(&self) -> Option<&str> {
        None
    }

    /// Take drawing output from startup or the latest successful script
    /// callback. Physics-only adapters keep the default empty result.
    fn take_script_draw_commands(&mut self) -> Vec<scripting::ScriptDrawCommand> {
        Vec::new()
    }
}

/// Factory injected by the app into the desktop editor's Play control.
pub type PlaySessionFactory = Box<
    dyn FnMut(
            engine_core::Scene,
            Option<PlayScriptSource>,
        ) -> Result<Box<dyn PlaySessionAdapter>, String>
        + 'static,
>;
