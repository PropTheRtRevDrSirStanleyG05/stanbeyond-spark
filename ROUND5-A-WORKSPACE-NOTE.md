# ROUND 5-A WORKSPACE NOTE — items 37–41 (anim-state, lightmap, destructible, softbody, adaptive-music)

Coordinator: add these five members to the workspace root `Cargo.toml`
`[workspace] members` list (append to the existing list; do not remove
anything). The crates were built and `cargo test`ed standalone in
`~/workspace/round5-test/` (copies with concrete version/edition/
license, since the real crates inherit those from the workspace) —
see the worker's final report for exact test counts.

```toml
members = [
    # ... existing members ...
    "crates/anim-state",
    "crates/lightmap",
    "crates/destructible",
    "crates/softbody",
    "crates/adaptive-music",
]
```

No other root `Cargo.toml` change is needed: all five crates depend
only on `serde` (derive), `serde_json`, and `thiserror`, all already
in `[workspace.dependencies]` except that the crates pin them directly
(`serde = "1"`, `serde_json = "1"`, `thiserror = "2"`), matching the
existing round crates' convention. No new licences beyond
MIT OR Apache-2.0. Nothing in `editor/src`, `app/src`, or any
existing crate was touched; UI wiring is a later worker's job (seams
are documented in each crate's README.md).
