# OPEN-WORLD FOUNDATION (items 46–48, 51) — workspace-members note for the coordinator

The four new crates are built and tested but are NOT yet members of the
workspace — the open-world worker was forbidden to edit the root Cargo.toml.
To wire them in, add these four lines to the `[workspace] members` list in
`~/workspace/stanbeyond-game-engine/Cargo.toml`:

```toml
[workspace]
members = [
    "crates/engine-core",
    "crates/input",
    "crates/physics",
    "crates/renderer",
    "crates/scripting",
    "crates/editor",
    "crates/byok",
    "crates/mcp-server",
    "crates/glb-tab",
    "crates/importers",
    "crates/world-streaming",
    "crates/origin",
    "crates/terrain-stream",
    "crates/regions",
    "app",
]
```

New crates (all `version` / `edition` / `license` inherited from
`[workspace.package]`, MIT OR Apache-2.0):

| Crate | Path | Dependencies (all permissive) |
|---|---|---|
| `world-streaming` (46) | `crates/world-streaming/` | workspace `serde`, `thiserror 2` |
| `origin` (47) | `crates/origin/` | workspace `serde` |
| `terrain-stream` (48) | `crates/terrain-stream/` | workspace `serde`, `world-streaming` (path) |
| `regions` (51) | `crates/regions/` | workspace `serde`, `thiserror 2`, `world-streaming` (path) |

Verification note: the crates were verified by `cargo test` in a scratch
workspace (`/tmp/openworld-verify`, containing byte-identical copies of
the four new crates in the same `crates/` layout so the relative path
dependencies resolve). The real workspace `cargo test -p world-streaming
-p origin -p terrain-stream -p regions` could NOT be run here because
that requires this members edit. After applying the snippet above, the
coordinator should re-run that command in the real workspace and confirm
the same counts (see the worker's final report: world-streaming 10,
origin 7, terrain-stream 8, regions 7 — 32 tests total, 0 failures).
