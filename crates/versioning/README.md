# versioning — Invisible Versioning (Round 2, item 14)

Every project save is a restore point; one click rolls back.
Git-backed underneath, with an honest copy fallback.

## How it works

- `VersionStore::open(project_dir, "project.json")` — tries git first:
  initialises a repo in the project directory (with a local
  `user.email`/`user.name` so commits never depend on global git
  config) if there isn't one. If `git` is absent or any git step
  fails, it falls back to timestamped copies in `.versions/` and
  reports `StoreMode::CopyFallback` via `mode()` and on every
  `RestorePoint.backend`.
- `save_snapshot("Save: added boss room") -> RestorePoint { id,
  timestamp, message, backend }` — call on every project save. In git
  mode the id is the commit hash; every save commits, even with no
  content change (`--allow-empty`), so every save is a distinct
  restore point and the pre-rollback snapshot is always distinct from
  HEAD. In fallback mode the id is `<unix-secs>-<nanos>` (nanosecond
  precision, so two saves in the same second never collide) and the
  copy is `.versions/<id>.json` (+ a `<id>.message` sidecar).
- `list_points() -> Vec<RestorePoint>` — newest first, each with time
  + message, for the editor's restore-point list.
- `restore(id) -> RestorePoint` — one call. **Rollback is itself
  undoable:** the current working-tree state is first saved as a fresh
  restore point ("Pre-rollback snapshot ...") and that point is
  returned, so rolling back the rollback restores the pre-rollback
  bytes. Restoring an unknown id is a clean `PointNotFound` error.

No git dependency is added: the system `git` binary is invoked via
`std::process::Command`. Only permissive-licence crates are used
(serde, serde_json, thiserror — MIT/Apache-2.0).

## Editor-UI seam (for the shell/editor worker)

```rust
let store = VersionStore::open(project_dir, "project.json");
// on every project save, after writing project.json:
let point = store.save_snapshot("Save: <what changed>")?;
// restore-point panel:
for p in store.list_points()? { /* show p.timestamp + p.message */ }
// one-click rollback button:
let pre_rollback = store.restore(&point.id)?; // undoable
```

- Show `store.mode()` in the panel so the user can see whether
  points are real git commits or `.versions/` copies.
- `RestorePoint` is `serde` — the list can be cached in the project
  JSON if wanted, but `list_points()` is the source of truth.
- Do NOT call `save_snapshot` before the project file exists — it
  returns a clean `ProjectMissing` error.

## What is NOT here (honest gaps)

- No UI panel (editor worker's job, using the seam above).
- No remote / push / branch support — local repo only, one linear
  history. Multi-device sync is out of scope.
- No per-object or diff view — restore points are whole-project
  snapshots (the whole `project.json` file).
- Fallback copies are never auto-migrated into git later; if git
  appears after fallback points exist, the old copies stay in
  `.versions/` and new points go to git.
- `git` identity is a fixed local identity (`stanbeyond@local` /
  "STANBEYOND Spark"); it is not the user's git identity.

## Tests

`cargo test -p versioning` — 6 tests: save creates a restore point
(git mode, since git is present in this VM), rollback restores the
earlier bytes and is itself a restore point (rollback-of-rollback
restores the newer bytes), unknown point is a clean error, missing
project file is a clean error, copy-fallback round-trip with git
forced off, `RestorePoint` serde round-trip.
