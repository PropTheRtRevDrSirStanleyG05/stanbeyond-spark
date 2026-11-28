# docs — Built-in Offline Docs for the STANBEYOND Spark

In-editor docs to teach devs, with three languages in the stack
(Rust + Lua + custom STANBEYOND Basic). Content is bundled with the
engine via `include_str!` — the docs panel works fully offline, no
internet needed.

## What lives here

- `content/*.md` — the bundled docs (9 pages):
  - `getting-started.md` — "first game in an hour", following the
    guided first-game quest step by step (`quests/first-game.json`,
    quest id `first-game`: `ground`, `hero`, `coin`,
    `score-event`, `play-test`).
  - `lua-guide.md` — Lua tour. The full API reference is NOT
    copied here: it is `crates/scripting/LUA-API.md`, re-exported
    as `docs::lua_reference()`.
  - `basic-guide.md` — STANBEYOND Basic tour. The full reference
    is NOT copied here: it is
    `crates/scripting/STANBEYOND-BASIC.md`, re-exported as
    `docs::basic_reference()`.
  - `rust-plugin-api.md` — the native `.DLL` / `.so` C ABI
    (`stanbeyond_register`), the manifest format, and the engine
    API surface, written from the real skeleton at
    `docs/examples/dll-plugin-skeleton/` and
    `crates/engine-core/src/mods.rs`.
  - `modding.md` — `.JSON` / `.WASM` / `.Lua` / `.sbmod` modding,
    written from the real `mods.rs` + the scripting loader.
  - `cookbook-platformer.md`, `cookbook-combat.md`,
    `cookbook-dialogue.md`, `cookbook-save.md` — worked examples
    that actually run, each as a runnable Lua AND Basic snippet.
- `src/lib.rs` — the content store, the search, the section model,
  and the doc-example test harness.

## The panel seam (for the GPUI / WGPU panel worker)

The panel does NOT parse Markdown and does NOT own the content.
It renders what this crate returns:

```rust
// The struct the panel renders:
pub struct DocSection {
    pub page_id: &'static str,   // e.g. "getting-started"
    pub page_title: &'static str,
    pub title: String,           // section heading (## / ###), or the page title for the intro
    pub body: String,            // section body Markdown (heading excluded)
    pub score: u32,              // search relevance; 0 outside search
}
```

- List all pages: `docs::all_pages()` → `Vec<DocPage>` (`id`,
  `title`, `content`).
- List all sections: `docs::all_sections()` → `Vec<DocSection>`.
- Search box: `docs::search_docs(query)` → ranked
  `Vec<DocSection>`, highest `score` first. Show
  `section.snippet(query)` as the preview line under the title.
- Open a page: find the `DocPage` by `id`, render its sections in
  order (sections of one page share `page_id`; `all_sections()`
  returns them in page order, then section order).
- The panel itself is NOT in this crate — it is wired by another
  worker. Do not add GPUI or wgpu code here; this crate stays
  framework-free so the same content serves the desktop GPUI panel
  and the Android WGPU panel.

## The chat seam (for the shell / chat worker)

```rust
let hits: Vec<DocSection> = docs::search_docs("how do I move the hero");
// Quote the top hit: hits[0].page_title + hits[0].title + hits[0].body
// (or hits[0].snippet(query) for a one-line quote).
```

`search_docs` is keyword search over titles + body (page-title
hits rank first, then section heading, then body occurrences). It
searches the bundled docs only, offline. Empty query → `[]`.

## The script-panel seam (for the shell / script-panel worker)

```rust
let help: Option<DocSection> = docs::help_for_api("create_object");
// Render help.body as context help for the API under the cursor.
// None means "no doc covers this name" — show that honestly,
// never invent help text.
```

`help_for_api` accepts a Lua global (`create_object`,
`add_event_row`, `import_glb`), a Basic statement (`SET PHYSICS`,
`ON COLLISION`), or a property key. Matching is heading-first,
then body mentions. It does NOT modify `editor/src/chat.rs` or
`script_panel.rs` — those files are owned by the shell worker,
which calls these two public functions.

## Docs-match-code rule (binding)

Where a doc shows an API call, a test proves that call exists and
works — no documented-but-broken APIs.

- **Lua / Basic:** `docs::run_doc_examples()` extracts every
  fenced ```lua and ```basic block from every bundled doc and
  executes each one on a fresh throwaway `ScriptEngine` (Lua via
  `run_lua`, Basic via the transpiler + `run_basic`). The test
  suite (`cargo test`) fails if any block errors. Fragments that
  assume surrounding context are fenced ```lua-frag and are
  intentionally NOT run — same convention as `LUA-API.md`. Never
  fence a complete program as `lua-frag` to dodge the harness.
- **Rust:** v0.1 check, honestly not a compile check. A test
  asserts every ```rust block names at least one item that
  actually exists in the referenced crate's public API, by
  grepping the real source (`stanbeyond_register` /
  `stanbeyond_plugin_name` in the DLL skeleton;
  `ModManifest`, `ModSource`, `ModRegistry`,
  `engine_version_compatible`, `JsonMod`, `ModPack`,
  `install_pack` in `crates/engine-core/src/mods.rs`). That
  catches a doc naming a function the engine removed. It does NOT
  prove the snippet compiles.
- **JSON:** every ```json block must parse, and the manifest
  example must validate as a real `ModManifest`; the full JSON mod
  in `modding.md` must load through `JsonMod::from_json`.
- **When an API changes, the doc is updated in the same change.**
  The harness is the enforcement: a changed API breaks the doc
  example first, and the suite goes red until the doc is fixed.

## Single-source-of-truth rules

- Lua reference: `crates/scripting/LUA-API.md` via
  `scripting::lua_reference()` — this crate re-exports it, never
  copies it. (Verified 2026-11-27: the upstream file already
  carries the new product title, `# Lua API — STANBEYOND Spark`.)
- Basic reference: `crates/scripting/STANBEYOND-BASIC.md` via
  `scripting::basic_reference()` — same rule. (That file's title
  carries no product name, so there is no stale title to note.)
- Quest: `quests/first-game.json` is read-only; the getting-started
  guide names its real step ids and a test proves they exist.
- DLL skeleton: `docs/examples/dll-plugin-skeleton/` is read-only;
  the Rust plugin page paraphrases it, the skeleton is the authority.

## Known gaps and honest limits (kept here, not hidden)

- **`.sb` vs `.basic`:** engine-core's `mods.rs` doc comment says
  script mods are `.basic`, but the loader that actually runs them
  accepts `.sb`. `.sb` is what works in v0.1; `modding.md` says so.
- **Dialogue / save in scripts:** there is no dialogue Lua global,
  no save/load Lua global, and no text-content `set_property` key
  in v0.1. The dialogue and save cookbooks show the scripted half
  that works today (lines in a table / checkpoint in variables)
  and say plainly what belongs to the dialogue / save-system crates
  instead. Do not document `show_dialogue(...)` or `save_game(...)`
  until a real global exists.
- **WASM examples are not executed** by the harness (only
  ```lua / ```basic blocks are). The WAT shape in `modding.md` is
  the scripting crate's own tested shape; a WASM doc example
  runner is a follow-up.
- **Rust check is name-existence, not compilation** (see above).
- **Play-test is simulated** in the MCP `run_play_test` tool unless
  the host app attached the real physics stepper — the
  getting-started guide says so.
- **No built-in AI, no macOS, no node graph** anywhere in these
  docs, per the binding scope.

## Tests

```sh
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_BUILD_JOBS=2
cargo test --manifest-path crates/docs/Cargo.toml
```

Unit tests in `src/lib.rs` (pages/sections/search/help/reference
parity/doc examples/Rust names/JSON/quest match) plus the
integration test in `tests/doc_examples.rs` (same harness from
outside the crate, with counts printed).
