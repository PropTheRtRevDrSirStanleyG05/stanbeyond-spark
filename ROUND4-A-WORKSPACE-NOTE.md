# ROUND 4-A WORKSPACE NOTE (items 27–31)

**For the coordinator — root `Cargo.toml` is no-touch for this worker,
so add these five members to the workspace `members` list:**

```toml
[workspace]
members = [
    # ... existing members ...
    "crates/navmesh",
    "crates/postfx",
    "crates/lod",
    "crates/environment",
    "crates/spatial-audio",
]
```

Exact snippet to append inside the existing `members = [ ... ]` array
(after the existing entries, order does not matter):

```toml
    "crates/navmesh",
    "crates/postfx",
    "crates/lod",
    "crates/environment",
    "crates/spatial-audio",
```

## Verification status

All five crates were verified with `cargo test` run by this worker,
but **in standalone `/tmp`-style copies under `~/r4-test/`**, not via
`cargo test -p <crate>` in the workspace — because the crates are not
workspace members yet and the root `Cargo.toml` was off-limits.
Results (each run fresh, `CARGO_BUILD_JOBS=2`, rustc 1.100.0):

| crate | tests | result |
|---|---|---|
| navmesh | 16 | ok |
| postfx | 8 | ok |
| lod | 8 | ok |
| environment | 6 | ok |
| spatial-audio | 5 | ok (after fixing one compile error: `SpatialMix` wrongly derived `Copy` while holding `Option<String>`) |
| **total** | **43** | **0 failures** |

After adding the members, the coordinator should re-run
`cargo test -p navmesh -p postfx -p lod -p environment -p spatial-audio`
in the workspace to confirm the same counts there. The crates use
self-contained `Cargo.toml` files (literal version/edition/license,
like `crates/camera`), so they slot into the workspace without
needing `[workspace.package]` changes. Dependencies are only
`serde` + `serde_json` (+ `thiserror` in navmesh/postfx only) — all
MIT/Apache, already in the workspace lockfile's orbit.

## Notes for the coordinator

- No files outside `crates/{navmesh,postfx,lod,environment,
  spatial-audio}/` and this note were touched. No `editor/src`,
  `app/src`, renderer, physics, or root `Cargo.toml` edits.
- `/tmp` on this VM is a 512 MB tmpfs and was 100% full, which broke
  the first test attempt ("No space left on device"); testing used
  `~/r4-test/` instead. That scratch dir can be deleted.
- Each crate's `README.md` documents its editor/renderer seams and
  honest gaps; see the worker's final report for the full list.
