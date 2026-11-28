# ROUND 3-A WORKSPACE NOTE — items 19–22 (sprite-editor, prefabs, controllers, hud)

Coordinator: add these four members to the root `Cargo.toml`
`[workspace] members` array (do NOT edit anything else for these crates):

```toml
members = [
    # ... existing members ...
    "crates/sprite-editor",
    "crates/prefabs",
    "crates/controllers",
    "crates/hud",
]
```

## Landing steps per crate (all four identical)

Each new crate's `Cargo.toml` currently carries literal package fields
(`version = "0.1.0"`, `edition = "2021"`, `license = "MIT OR Apache-2.0"`)
plus an empty `[workspace]` table, so `cargo test` could run standalone
before landing (same convention as `crates/asset-library` and
`crates/quest-runner`). When adding a crate to the root members:

1. Delete the empty `[workspace]` table (and its comment) from that
   crate's `Cargo.toml` — a workspace member must NOT define its own
   `[workspace]`, or cargo errors.
2. Optionally switch the literal package fields back to workspace
   inheritance (`version.workspace = true` / `edition.workspace = true`
   / `license.workspace = true`). Not required — literals work as a
   member too — but it matches the other crates.
3. Run `cargo test -p sprite-editor -p prefabs -p controllers -p hud`
   from the workspace root and confirm all four go green.

## Verified test counts (run by the round-3-A worker, standalone, offline)

| Crate | Tests | Result |
|---|---|---|
| `crates/sprite-editor` | 26 | PASS |
| `crates/prefabs` | 10 | PASS |
| `crates/controllers` | 13 | PASS (includes a real `PhysicsWorld` read-path test; Rapier compile is slow on this VM — allow several minutes on first build) |
| `crates/hud` | 11 | PASS |
| **Total** | **60** | **PASS** |

## Known seams / follow-ups for the shell/editor + app-wiring workers

1. **Controllers → physics setter (BLOCKER for live driving).**
   `crates/physics` exposes no public velocity/force setter
   (`position_of` / `velocity_of` are read-only). The controllers
   crate therefore applies output through its `PhysicsSink` trait
   (`apply_output`) with an `InMemorySink` for tests. The physics
   crate needs `PhysicsWorld::set_linear_velocity(id, Vec3)` and
   `apply_force(id, Vec3)` (coordinator-owned; this worker was barred
   from editing `crates/physics`). Until then, controller math is
   proven but no Rapier body is actually driven. Also missing in
   physics: a mass getter and a grounded query — the controller reads
   mass from the scene's `PhysicsProps` and takes `grounded` from the
   caller (app derives it from collision events).
2. **Sprite PNG export is uncompressed by design** (stored DEFLATE
   blocks, hand-written encoder, zero extra deps). Valid PNG, larger
   files. A compressed encoder can replace `zlib_stored` later
   without changing the API.
3. **HUD data bindings resolve through a `HashMap<String, f32>`**
   passed to `render_preview`; the runtime/variable store that fills
   that map is the app worker's job.
4. **Prefabs**: deletion is refused while instances exist (documented
   choice, `TemplateInUse`); the editor must remove instances first.
5. **No root files were touched by this worker** except this note:
   no edits to `Cargo.toml`, `GOAL.md`, the spec, the repo README, or
   any `editor/src/*`, `app/src/*`, or other crate's `src/*`.
