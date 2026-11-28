# live-reimport — Live Asset Reimport (Round 5, item 43)

Edit a PNG/GLB/OBJ outside the engine and the engine updates it
instantly — no restart, no manual re-import.

## Model

- `AssetWatcher::new(project_root)` + `poll() -> Vec<AssetChange>`:
  polling watcher (mtime + length, std-only — **no new watcher
  dependency**, no `notify`). Mirrors the editor's `ModWatcher`
  pattern (polling rescan; a `notify`-based push watcher is a
  later phase, same as ModWatcher) without touching it. Tracks
  `png` / `glb` / `gltf` / `obj` under the root, recursively;
  non-asset files are ignored. First poll reports existing files
  as `Created` (baseline); later polls report only `Created` /
  `Modified` / `Deleted`. Unchanged files produce no events.
  `status()` names the implementation honestly.
- `reimport_file(path) -> Result<ReimportedAsset, ReimportError>`:
  re-runs the `importers` crate's public API (`import_file`) on
  the changed file — read-only use. GLB/glTF/OBJ yield the
  normalised `ImportedModel` (mesh counts, `MeshInfo`, collider
  pick included). PNGs are validated by a small hand parser
  (signature + IHDR width/height).
- `AssetStore::apply(change)`: the editor-shell loop. Created /
  Modified → reimport and replace the stored asset on success.
  **On failure it returns the clean error AND keeps the old
  asset** — the game keeps rendering the last good version.
  Deleted → removes the stored asset.

## Tests (10)

mtime change detected (`Created` then `Modified`); unchanged
file produces no event (three consecutive polls, `.txt` ignored);
deletion reported; headless end-to-end — watcher → `apply` →
new PNG bytes/dimensions in the store; reimported GLB validates
via `importers` (mesh/vertex/triangle counts + `MeshInfo`);
reimported OBJ validates via `importers`; corrupt GLB
replacement → clean error naming the file, old asset kept;
corrupt PNG replacement → `InvalidPng`, old PNG kept;
unsupported extension (`.blend`) → clean `Unsupported` error;
`status()` names polling.

## Seam — editor / shell worker (NOT built here)

```rust
let mut watcher = AssetWatcher::new(project_root.join("assets"));
let mut store = AssetStore::new();
// Once per editor tick (or on focus, like the Mods panel watcher):
for change in watcher.poll() {
    match store.apply(&change) {
        Ok(Some(asset)) => { /* swap the live asset in the scene/renderer */ }
        Ok(None) => { /* deleted */ }
        Err(e) => { /* show "reimport failed: {e}" — old asset stays live */ }
    }
}
```

- Poll cadence is the shell's choice (per-tick is fine: the scan
  is mtime+length only, no file reads for unchanged files).
- The shell owns swapping the reimported asset into the live
  scene (and re-running `pick_collider` / physics rebuild from
  the new `ImportedModel.mesh_info` — `to_game_object` already
  does that mapping).

## Honest gaps

- Polling, not push: a change is seen on the next poll, not the
  instant the OS reports it. Same limitation as `ModWatcher`.
- PNG CRCs are NOT verified (documented in the code): a PNG
  with a corrupt CRC but intact IHDR still reimports.
- No `.fbx` watching: `importers` supports FBX, but the task
  scoped the watcher to PNG/GLB/OBJ (+ `.gltf` as a bonus).
  Adding `"fbx"` to `AssetKind::from_extension` is a one-line
  change when wanted.
- Coarse filesystems (1s mtime granularity): a same-second
  rewrite with identical length could be missed — the length
  check catches content changes of different size; same-size
  same-second rewrites are the residual gap.
- No debouncing: a file mid-write (editor saving in chunks)
  may be seen as a change and fail reimport once, then succeed
  on the next poll. The old asset is kept through the failure,
  so this is a transient error message, not data loss.
