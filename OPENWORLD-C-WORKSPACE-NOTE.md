# Open-world round C (items 52–54 + 57) — workspace-members note for the coordinator

The four new crates are built and tested but are NOT yet members of the
workspace — the worker was forbidden to edit the root Cargo.toml.
To wire them in, add these four lines to the `[workspace] members`
list in `~/workspace/stanbeyond-game-engine/Cargo.toml` (alphabetical
position, after `"crates/physics"` / before `"crates/renderer"` as fits
the existing ordering — `portals` / `population` / `traversal` sort
before `renderer`, `world-state` after it):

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
    "crates/population",
    "crates/portals",
    "crates/traversal",
    "crates/world-state",
    "app",
]
```

New crates (all `version` / `edition` / `license` inherited from
`[workspace.package]`, MIT OR Apache-2.0):

| Crate | Path | New dependencies (all permissive) |
|---|---|---|
| `population` | `crates/population/` | none beyond workspace `serde` / `serde_json` / `thiserror` |
| `world-state` | `crates/world-state/` | `save-system` (path, existing — read-only use of its public API) |
| `portals` | `crates/portals/` | none beyond workspace `serde` / `serde_json` / `thiserror` |
| `traversal` | `crates/traversal/` | none beyond workspace `serde` / `serde_json` / `thiserror` |

Verification note: the crates were verified by `cargo test` in a
scratch workspace (`/tmp/owc-verify`, removed after the run) containing
byte-identical copies of the four new crates plus their path dependency
(`save-system`). The real workspace `cargo test -p population
-p world-state -p portals -p traversal` could NOT be run here because
that requires this members edit. After applying the snippet above, the
coordinator should re-run that command in the real workspace and
confirm the same counts (see the worker's final report: population 10,
world-state 8, portals 8, traversal 8 = 34 tests, 0 failures).

Seams the coordinator / shell workers need (full detail in each
crate's README.md):
- `world-state` rides inside `save-system` slots via
  `GameSave.variables["world_state"]` — no save-system change needed.
- `portals` defines a `ChunkPrefetcher` trait for the world-streaming
  crate (not yet in the workspace) to implement.
- `traversal` names controller presets via
  `TraversalKind::controller_preset_name()`; the `controllers` crate
  is still an empty scaffold, so no dependency was taken.
