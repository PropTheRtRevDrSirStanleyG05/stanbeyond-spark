# world-state — Persistent World State (Open-world item 53)

Destroyed objects, looted chests, moved objects and NPC positions
persist across sessions. Extends the save system (round 2, item 15)
without modifying it.

## Model (all `serde`, JSON)

- `ObjectDelta { object_id, destroyed, looted, moved_position,
  npc_position }` — per-object persistent delta, keyed by the object's
  stable id. Only changed fields need setting.
- `WorldState { format_version, deltas: HashMap<String, ObjectDelta> }`
  — `destroy(id)` / `loot(id)` / `move_object(id, pos)` /
  `set_npc_position(npc_id, pos)` / `delta(id)` / `is_destroyed` /
  `is_looted` / `prune_empty()` / `to_json` / `from_json`.
- `SceneObject { id, kind, position, destroyed, looted }` and `Scene {
  objects }` — the minimal fresh-scene shape the runtime maps its own
  scene into before applying deltas (kind `"npc"` gets the
  last-known-position treatment).
- `apply_on_load(scene, state) -> Scene` — **pure function**: destroyed
  stays destroyed, looted stays looted, moved objects sit at their
  moved position, NPCs at their last-known position. A delta for an
  object that is not in the scene is ignored cleanly (no error, no panic).

## Save-system integration (read-only use of the public API)

This crate depends on `save-system` (path dependency) but never edits
it and never touches its internals — `SaveManager`'s saves directory
is private and there is no public accessor, so integration goes
through the public `GameSave` type:

```rust
let mut state = WorldState::new();
state.destroy("barrel-1");
let mut save = GameSave::new(3, "village");
state.attach_to_save(&mut save);          // writes variables["world_state"]
mgr.save(3, &save)?;                       // SaveManager::save (public API)

// Next session:
let loaded = mgr.load(3)?;                 // SaveManager::load (public API)
let restored = WorldState::from_save(&loaded)?.unwrap_or_default();
let scene = apply_on_load(&fresh_scene, &restored);
```

`from_save` returns `Ok(None)` for saves with no world state (e.g.
older saves) — the game just starts fresh. A malformed world-state
value is a clean `WorldStateError::BadSaveData`, never a panic.

Standalone store: `WorldStateStore::new(dir)` reads/writes
`world_state.json` in a directory the caller passes explicitly
(again because the saves directory is not exposed by `save-system`).
A missing file loads as an empty world state. An unversioned legacy
plain-variable file is migrated to v1 automatically by `load`
(`load_migrated` remains available for callers preferring an explicit
migration call). Unknown format versions are rejected.

## Editor-UI seam (for the shell/editor worker)

| UI element | Crate API |
|---|---|
| Save / load flow | unchanged — world state rides inside the normal slot save via `attach_to_save` / `from_save`; call `attach_to_save` when building the `GameSave`, `from_save` + `apply_on_load` after `load` |
| "Reset world" button | `WorldState::new()` (empty deltas) |
| Debug: what's persisted | `WorldState.deltas` (id → destroyed/looted/moved/NPC position) |
| Autosave | same as slots — autosave writes the `GameSave`, world included |

## Seam note for the save-system owner (documented, not edited)

If `save-system` ever gains a public `saves_dir()` accessor or a
first-class world-state slot, `WorldStateStore` can be pointed at it
and the `dir` parameter dropped. Until then the caller passes the
directory explicitly. No `save-system` API was missing for the slot
path — `GameSave.variables` (public field) + `SaveManager::save/load`
were sufficient.

## What is NOT here (honest gaps)

- No UI, no cloud saves — local JSON only, same as `save-system`.
- No per-object undo — deltas accumulate; "reset world" is all-or-nothing.
- NPC positions are last-known snapshots, not live tracking — the
  runtime must call `set_npc_position` (e.g. from
  `population::Population::positions()`) before saving.

## Tests

`cargo test -p world-state` — 8 tests: destroy → save → reload stays
destroyed; loot → reload stays looted; NPC + moved-object positions
restore; delta for a missing object is ignored cleanly; missing file
loads as empty; world state rides inside a real `save-system` slot
(`SaveManager::save`/`load` round-trip, incl. `None` for a plain
save); corrupt world state in a save is a clean error; JSON round-trip
+ `prune_empty`.
