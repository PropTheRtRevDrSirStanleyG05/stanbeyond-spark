# localization — Localization (Round 2, item 17)

One strings table; add a language from a dropdown; the engine swaps
UI + dialogue text. Model + lookup only — no UI here.

## Model (all `serde`, JSON in the project or a `strings.json`)

- `StringsTable { default_language, active_language, languages }` —
  `languages` is code → `Language { code, name, strings }`, where
  `strings` is key → translated text. The default language (`"en"`)
  is always present.
- `LANGUAGE_CATALOG` — the dropdown-friendly list of languages the
  editor offers in "add a language" (22 codes/names: en, fr, de, es,
  pt-br, it, nl, pl, ru, uk, ja, ko, zh-cn, zh-tw, ar, hi, tr, sv,
  da, fi, nb, id). Add entries here when a new language is supported.

## Lookup + fallback (the rule, in order)

1. The key in the requested language.
2. The key in the default language.
3. The key itself — a missing translation is always visible, never a
   blank string or a crash.

```rust
let mut table = StringsTable::new();
table.set("en", "menu.new_game", "New Game")?;
table.add_language("fr")?;                       // from the dropdown
table.set("fr", "menu.new_game", "Nouvelle partie")?;
assert_eq!(table.lookup("menu.new_game", "fr"), "Nouvelle partie");
assert_eq!(table.lookup("menu.quit", "fr"), "Quit"); // falls back to English
table.swap_language("fr")?;                      // the editor's language dropdown
assert_eq!(table.lookup_active("menu.new_game"), "Nouvelle partie");
```

## Swapping UI + dialogue text

```rust
// UI: pass the keys the screen renders; get key -> visible text.
let ui: HashMap<String, String> = table.localize_ui(&["menu.new_game", "menu.quit"]);
// Dialogue (READ-ONLY use of the dialogue crate): returns a clone of
// the tree with node text / choice labels replaced wherever a
// text_key / label_key resolves. The original tree is untouched;
// structure (ids, conditions, effects) is untouched.
let localized: DialogueTree = table.localize_tree(&tree);
let localized: DialogueTree = table.localize_tree_in(&tree, "fr"); // explicit language
```

## Editor-UI seam (for the shell/editor worker)

| UI element | Crate API |
|---|---|
| "Add a language" dropdown | `LANGUAGE_CATALOG` (code, name) → `add_language(code)` |
| Language picker (active) | `language_options()` → `(code, name)` → `swap_language(code)` |
| Strings table editor | `all_keys()` for the key list; `set(lang, key, text)` per cell; `lookup(key, lang)` shows the fallback actually in effect |
| UI text rendering | `localize_ui(&keys)` after every `swap_language` |
| Dialogue rendering | `localize_tree(&tree)` after every `swap_language` — re-localize on swap, do not cache the localized tree across swaps |
| Settings linkage | `save-system::Settings.language` holds the active code; on load, call `swap_language(&settings.language)` (falling back to default on `UnknownLanguage`) |

## What is NOT here (honest gaps)

- No UI (editor worker's job).
- No translation service / machine translation — strings are
  authored (or imported) by hand; `set()` is the only way text gets
  in. No `.po` / `.arb` / CSV import yet — that is a follow-up; the
  JSON table is the interchange format for now.
- No plural / gender / ICU formatting — values are plain strings;
  interpolation (`{name}`) is a follow-up, not implemented.
- No right-to-left layout handling — that lives in the UI layer.
- Dialogue integration is read-only by design: this crate depends on
  `dialogue` but never mutates it; `localize_tree` clones.

## Tests

`cargo test -p localization` — 6 tests: lookup in two languages,
missing-key fallback (to default, then to the key itself, plus
unknown-language fallback), adding a language (duplicate / invalid
codes rejected, default cannot be removed), swap changes the
returned strings (UI + back again), swap changes dialogue text with
the original tree untouched, serde round-trip.
