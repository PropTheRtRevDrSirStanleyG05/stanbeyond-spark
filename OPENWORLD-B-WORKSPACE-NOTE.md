# OPENWORLD-B (open-world items 49, 50, 55) — workspace-members note for the coordinator

The three new crates are built and tested but are NOT yet members of
the workspace — the OpenWorld-B worker was forbidden to edit the root
Cargo.toml. To wire them in, add these three lines to the
`[workspace] members` list in
`~/workspace/stanbeyond-game-engine/Cargo.toml` (alphabetical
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
    "crates/hlod",
    "crates/foliage",
    "crates/asset-streaming",
    "app",
]
```

New crates (all `version 0.1.0` / `edition 2021` /
`license = "MIT OR Apache-2.0"`, no path dependencies):

| Crate | Path | New dependencies (all permissive) |
|---|---|---|
| `hlod` | `crates/hlod/` | `serde 1` (+ derive), `serde_json 1`, `thiserror 2` |
| `foliage` | `crates/foliage/` | `serde 1` (+ derive), `serde_json 1`, `thiserror 2` |
| `asset-streaming` | `crates/asset-streaming/` | `serde 1` (+ derive), `serde_json 1`, `thiserror 2` |

Verification note: the crates were verified by `cargo test` in a
scratch workspace (`/tmp/openworld-b-verify`, symlinks to the real
crate dirs, `CARGO_TARGET_DIR=/home/hatch/workspace/.openworld-b-target`
— /tmp is a 512 MB tmpfs and a build target dir does not fit there).
The real workspace `cargo test -p hlod -p foliage -p asset-streaming`
could NOT be run here because that requires this members edit. After
applying the snippet above, the coordinator should re-run
`cargo test -p hlod -p foliage -p asset-streaming` in the real
workspace and confirm the same counts: **hlod 11/11, foliage 10/10,
asset-streaming 10/10 (31 total, 0 failures)**. The scratch
workspace and its target dir can be deleted after that re-run
(`rm -rf /tmp/openworld-b-verify /home/hatch/workspace/.openworld-b-target`).
