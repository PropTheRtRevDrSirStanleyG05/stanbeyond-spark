# PHASE 2 (items 5–7) — workspace-members note for the coordinator

The three new crates are built and tested but are NOT yet members of the
workspace — the Phase 2 worker was forbidden to edit the root Cargo.toml.
To wire them in, add these three lines to the `[workspace] members`
list in `~/workspace/stanbeyond-game-engine/Cargo.toml` (alphabetical
position, after `"crates/mcp-server"` / before `"crates/physics"` as
fits the existing ordering):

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
    "crates/particles",
    "crates/level-edit",
    "crates/sfx",
    "app",
]
```

New crates (all `version` / `edition` / `license` inherited from
`[workspace.package]`, MIT OR Apache-2.0):

| Crate | Path | New dependencies (all permissive) |
|---|---|---|
| `particles` | `crates/particles/` | `gltf 1.4.1` (MIT OR Apache-2.0), `importers` (path, existing) |
| `level-edit` | `crates/level-edit/` | none beyond workspace `serde` / `serde_json` |
| `sfx` | `crates/sfx/` | none beyond workspace `serde` / `serde_json` |

Verification note: the crates were verified by `cargo test` in a
scratch workspace (`~/workspace/phase2-verify-scratch`, since removed
after the run) containing byte-identical copies of the three new crates
plus their path dependencies (`importers`, `engine-core`, `input`).
The real workspace `cargo test -p particles -p level-edit -p sfx`
could NOT be run here because that requires this members edit. After
applying the snippet above, the coordinator should re-run
`cargo test -p particles -p level-edit -p sfx` in the real workspace
and confirm the same counts (see the worker's final report).
