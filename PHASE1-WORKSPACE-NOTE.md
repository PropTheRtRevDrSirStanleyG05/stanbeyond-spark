# Phase 1 (items 1–4) — workspace-members note for the coordinator

The Phase-1 worker was forbidden from editing the workspace root
`Cargo.toml`. Three new crates were created as standalone crates
(each carries a temporary `[workspace]` table + literal
`version`/`edition`/`license` so `cargo test` could run before
landing). To land them, the coordinator must:

1. Add to the root `Cargo.toml` `[workspace] members` list:
   ```toml
   members = [
       # ... existing members ...
       "crates/asset-library",
       "crates/quest-runner",
       "crates/profiler",
   ]
   ```
   (Exact snippet to add — three lines, in the existing members array.)
2. In each new crate's `Cargo.toml` (`crates/asset-library`,
   `crates/quest-runner`, `crates/profiler`): delete the temporary
   `[workspace]` table and its comment, and switch the package fields
   back to workspace inheritance:
   ```toml
   version.workspace = true
   edition.workspace = true
   license.workspace = true
   ```
3. Re-run `cargo test -p asset-library -p quest-runner -p profiler`
   from the workspace root (all three were green standalone; see the
   Phase-1 final report for exact counts).
   (The per-crate standalone `target/` dirs and `Cargo.lock` files
   were already deleted by the Phase-1 worker after its final green
   run, so there is nothing to clean up.)
4. Also run `cargo test -p engine-core -p physics -p mcp-server -p importers`
   to confirm no existing crate regressed (none were modified by this
   phase — verified by the no-touch rule; only new files were added).

## New files (nothing existing was edited)

- `samples/coin-rush/`, `samples/grove-explorer/`,
  `samples/asteroid-alley/` — one `project.json` + `README.md` each.
- `crates/asset-library/` — `src/lib.rs`, `README.md`,
  `LICENSES.md`, `tests/fixtures/desk.glb` (real CC0 Poly Pizza GLB).
- `crates/quest-runner/` — `src/lib.rs`, `tests/samples.rs`.
- `quests/first-game.json`, `quests/README.md`.
- `crates/profiler/` — `src/lib.rs`, `README.md`.
- This file (`PHASE1-WORKSPACE-NOTE.md`).

## Seams the shell worker needs (full detail in the final report)

- Quest/chat: add `ChatSession::quest_state(&self) -> SharedState`
  to `crates/editor/src/chat.rs` (one method; see `quests/README.md`).
- Profiler: shell displays `profiler::FrameReport`; renderer seam
  is a real draw-call counter + device-limits accessor (see
  `crates/profiler/README.md`).
- Asset library: `asset_library::import(&entry, &cache_dir)` hands
  bytes to `importers`; Kenney/Quaternius entries are page-only by
  design (see `crates/asset-library/README.md`).
