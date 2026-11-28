# ROUND 5 — items 42–45: workspace-membership note

The coordinator owns the workspace root `Cargo.toml` — do NOT edit it
from this worker. Add the four new crates to the `members` list:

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
    "crates/touch-controls",
    "crates/live-reimport",
    "crates/editor-layouts",
    "crates/platform-services",
    "app",
]
```

Note: the `members` list above shows only the pre-existing members
plus the four new ones, in the order they appear in the root
`Cargo.toml` as of 2026-11-28. If other workers have added their own
crates since (rounds 1–4, round-5A, etc.), merge — do not overwrite
their entries. The four crates added by this worker are exactly:

- `crates/touch-controls/` — item 42, auto touch controls.
  Deps: `input` (read-only `BindingProfile` use), serde,
  serde_json, thiserror.
- `crates/live-reimport/` — item 43, live asset reimport.
  Deps: `importers` (read-only `import_file` use), serde,
  serde_json, thiserror.
- `crates/editor-layouts/` — item 44, editor layouts + live tweaking.
  Deps: serde, serde_json, thiserror.
- `crates/platform-services/` — item 45, platform services +
  monetization as optional plugins. Deps: serde, serde_json,
  thiserror.

## Verification (this worker, 2026-11-28)

The crates are NOT yet in the root `Cargo.toml`, so `cargo test -p`
from the workspace root cannot see them. They were verified in a
throwaway copy workspace (`~/workspace/r5test-tmp`, since deleted)
containing these four crates plus `input`, `importers` and
`engine-core`, with the same workspace package/deps sections:
`cargo test --offline --lib` — **41/41 passed, 0 failed**:
touch-controls 11/11, live-reimport 10/10, editor-layouts 10/10,
platform-services 10/10. Two real bugs were found and fixed during
that run (a wrong byte-length assertion in a live-reimport test;
`TouchState::action_values` leaking released buttons as 0.0).
Re-run `cargo test` for the four crates after adding them to the
real workspace to confirm in place. One environmental note: the
VM's `/tmp` (512 MB tmpfs) was 100% full during this work, which
broke rustdoc's doc-test phase; unit tests (`--lib`) are unaffected.

## No-touch compliance

No existing file was edited. Only new files were created: the four
crates above (Cargo.toml + src/lib.rs + README.md each) and this
note. No public API was needed from a crate this worker may not
touch — no seam requests are outstanding.
