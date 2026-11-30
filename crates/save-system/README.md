# save-system — Built-in Save System (Round 2, item 15)

Save slots, autosave, and settings storage as one dropdown. Model +
file I/O only — no UI here. The editor / exported game owns the
menus; this crate owns the files and the rules.

## Model (all `serde`, JSON under a `saves/` directory)

- `GameSave { slot, scene_id, variables, flags, playtime_secs,
  saved_at }` — scene + arbitrary variables (`HashMap<String,
  serde_json::Value>`: score, health, inventory counts...) + flags
  (`HashSet<String>`, the same plain-string flags the `dialogue`
  crate uses) + playtime.
- Slots: **0 = autosave slot**, **1..=9 = numbered player slots**
  (`AUTOSAVE_SLOT`, `MAX_SLOTS`). Out-of-range slots are a clean
  `SlotOutOfRange` error, and slot ids can never escape `saves/`
  (the filename is always `slot_<n>.json`).
- `Settings { master_volume, music_volume, sfx_volume,
  bindings_profile, quality_mode, language, fullscreen }` — one
  dropdown-friendly struct. Volumes are clamped to 0.0–1.0 on load;
  `bindings_profile` is a *reference* to a profile owned by the
  `input` crate (not the bindings themselves); `quality_mode`
  mirrors engine-core's `QualityMode` variants (`Auto / Raster /
  RayTraced / FullPathTracing`) — the editor maps between the two;
  `language` is a BCP 47-ish code (see `localization`).
- `AutosavePolicy { enabled, interval_secs, on_scene_change }` —
  default on, every 300 s, and on every scene change.

## API

```rust
let mut mgr = SaveManager::new(game_dir.join("saves"));
mgr.save(3, &save)?;                 // write slot 3
let save = mgr.load(3)?;             // SlotEmpty / Corrupt are clean errors, never panics
mgr.delete(3)?;
mgr.list_slots()?;                   // [0, 3, ...] in numeric order
mgr.slot_options();                  // (slot, "Slot 3 (saved)" / "Autosave") for the dropdown
// Autosave: call once per frame / on scene change with the clock.
if let Some(path) = mgr.maybe_autosave(&save, now_unix_secs, scene_changed)? { /* wrote */ }
mgr.save_settings(&settings)?;
let settings = mgr.load_settings()?; // missing file -> Settings::default()
```

Corrupted saves: a file that is not valid JSON, or valid JSON of the
wrong shape, loads as `SaveError::Corrupt(slot, detail)` — the game
shows "save is corrupted" instead of crashing. A corrupt settings
file is the same clean error (defaults are NOT silently substituted
for a corrupt file; only a *missing* file yields defaults).

For bounded loading, each save file is limited to 64 MiB and the
settings file to 1 MiB. Writes above those limits return
`SaveError::TooLarge`; oversized files on disk return a clean
`SaveError::Corrupt` without reading the entire file into memory.

## Editor-UI seam (for the shell/editor worker)

| UI element | Crate API |
|---|---|
| Save-slot dropdown | `slot_options()` — slot 0 labelled "Autosave" |
| Load menu | `list_slots()` + `load(slot)`; `Corrupt` → "corrupted save" message |
| Settings dropdown/panel | `Settings` struct + `save_settings` / `load_settings`; bind `language` to the `localization` active language, `quality_mode` to engine-core `QualityMode`, `bindings_profile` to the `input` crate's profile list |
| Autosave toggle + interval | `SaveManager::autosave: AutosavePolicy` (public field); call `maybe_autosave` with the real clock and a scene-change flag |
| Game-state source | The runtime builds `GameSave` from the live scene (scene id, variables, flags from `dialogue` sessions / quest log) — this crate never touches the scene itself |

## What is NOT here (honest gaps)

- No UI (editor worker's job).
- No cloud / cross-device saves — local `saves/` JSON only.
- No save-file encryption or compression — plain JSON, human-readable.
- No migration between save-format versions yet — a `GameSave` from
  a future schema change will load as `Corrupt` until a versioned
  loader is added (add a `format_version` field then, not now).
- Autosave has no "only when safe" gating (e.g. not mid-cutscene) —
  the caller decides when to call `maybe_autosave`.

## Tests

`cargo test -p save-system` — 6 tests: save-slot round-trip,
missing-slot / delete / out-of-range errors, autosave fires on first
call + on scene change and not otherwise (and never when disabled),
settings round-trip with volume clamping + empty-profile rejection,
corrupted save and corrupted settings return clean errors (never a
panic), settings serde round-trip.
