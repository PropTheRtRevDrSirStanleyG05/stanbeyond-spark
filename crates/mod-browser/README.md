# mod-browser

In-editor mod browser (launch item 8): browse community `.sbmod`
packs from inside the editor, install them into `mods/`, and
enable/disable them with checkboxes. Built on the existing mod
infrastructure — it does not reinvent it:

- Pack inspection + install (traversal / overwrite guards) come from
  `engine-core::mods` (`ModPack::inspect`, `install_pack`,
  `ModManifest`, `ModRegistry`).
- The native-mod trust gate mirrors the editor's Mods panel
  (`crates/editor/src/mods_panel.rs`): enabling a native mod returns
  `EnableOutcome::NeedsConfirmation` with the trust warning, and only
  `confirm_enable_native` applies it after explicit user confirmation.

## API (the editor needs)

```rust
use mod_browser::ModBrowserState;

// mods_dir = where packs install; catalog_dir = mods/community/.
let mut browser = ModBrowserState::new(mods_dir, catalog_dir);

// Browse / search / filter (pure, no I/O beyond the local catalogs
// loaded at construction):
let hits = browser.search("coin", Some("gameplay"), &["pickup"]);
let listings = browser.listings(); // catalog rows + installed-only rows

// Install a catalog pack (local `file` or user-initiated download):
let entry = browser.install("golden-coin-pack", /* overwrite */ false)?;

// Enable/disable with checkboxes; native mods need confirmation:
match browser.set_enabled("Cool DLL", true, /* confirmed */ false)? {
    mod_browser::EnableOutcome::Applied => {}
    mod_browser::EnableOutcome::NeedsConfirmation { warning } => {
        // show `warning`, then on explicit confirmation:
        browser.confirm_enable_native("Cool DLL");
    }
}

browser.uninstall("Golden Coin Pack")?;

// Remote catalog: configured, then fetched ONLY when the user asks:
browser.set_remote_url(Some("https://example.com/catalog.json"))?;
let n = browser.fetch_remote_catalog()?; // explicit user action
```

## Catalog JSON schema

A catalog is one JSON file dropped into `mods/community/`
(offline-first) or fetched from a user-configured remote URL (only
when the user asks — never on startup, never in the background, no
telemetry). Pack files a local catalog points at live with the
catalog, e.g. `mods/community/packs/golden-coin-pack.sbmod`, and are
referenced with a relative `file` path (no `..`, no absolute paths).

```json
{
  "catalog": "STANBEYOND Spark community mod catalog",
  "catalog_version": 1,
  "source": "https://example.com/catalog.json",
  "entries": [
    {
      "id": "golden-coin-pack",
      "name": "Golden Coin Pack",
      "version": "1.0.0",
      "engine_version": "0.1.0",
      "kind": "mod",
      "source": "json",
      "author": "Example Author",
      "description": "Adds a golden coin pickup.",
      "tags": ["coins", "pickup"],
      "domain": "gameplay",
      "license": "MIT",
      "homepage": "https://example.com/coin-pack",
      "file": "packs/golden-coin-pack.sbmod",
      "download_url": "https://example.com/packs/golden-coin-pack.sbmod",
      "sha256": "0123... (64 lowercase hex chars)"
    }
  ]
}
```

Field rules:

| Field | Required | Notes |
|---|---|---|
| `id`, `name`, `version` | yes | Non-empty. `id` is stable; `name` matches the installed manifest name. |
| `engine_version` | no (defaults to the running engine) | Must be major.minor-compatible or the entry is skipped with an error recorded. |
| `kind` | no (default `mod`) | `mod` / `addon` / `script`. |
| `source` | no (default `json`) | `json` / `native` / `wasm` / `lua` / `basic`. |
| `author`, `description` | no | Searchable text. |
| `tags` | no | Searchable + filterable. |
| `domain` | no | Free-form, e.g. `gameplay`, `visuals`, `audio`, `tools`. Filterable. |
| `license`, `homepage` | no | Informational. |
| `file` | no | Pack file relative to the catalog directory (local catalogs only). A `file` reference in a remote catalog is dropped. |
| `download_url` | no | Must be `http://` or `https://`. |
| `sha256` | no | 64 lowercase hex chars. Checked against the downloaded bytes before install; a mismatch refuses the install. |

An entry needs at least one of `file` / `download_url` to be
installable; entries with neither are listed as browse-only.
`catalog_version` newer than 1 is rejected outright. A structurally
invalid catalog file is rejected; individual bad entries are skipped
and recorded in `CommunityCatalog::entry_errors` (and in the
browser's `catalog_errors`) without poisoning the rest of the
catalog.

## Trust model

- **Nothing community is ever shown as verified.**
  `TrustInfo::verified` is always `false`. A `verified` field in
  catalog JSON is ignored — there is no verification pipeline in
  v0.1 and none is claimed.
- Every listing shows its source (`json` / `native` / `wasm` /
  `lua` / `basic`), whether it is sandboxed, whether it needs
  opt-in, and its provenance (`local catalog <path>` or `remote
  catalog <url>`).
- **Native mods are trusted code and are NEVER auto-run.** They
  install disabled, and enabling one requires the explicit
  confirmation flow (`NeedsConfirmation` + `confirm_enable_native`)
  after the trust warning. A catalog cannot waive this: opt-in is
  derived from the mod's `source`, never from a catalog claim.
- Pack bytes are validated by `engine-core` (`ModPack::inspect` /
  `install_pack`): zip magic, root `manifest.json`, manifest
  validation, path-traversal rejection, and refusal to overwrite an
  already-installed mod unless `overwrite` is passed.
- `sha256`, when a catalog entry declares one, is checked before
  install; a mismatch refuses the install.
- Uninstall only deletes folders under `mods/`; anything outside
  that directory is refused.
- Network: nothing fetches unless the user explicitly asked for
  that fetch in this session. No fetch on startup, no background
  refresh, no telemetry. Downloads are size-capped (4 MiB catalog
  documents, 512 MiB packs) and only over `http://`/`https://`.

## Dependencies and their licences

All most-permissive only (MIT / Apache-2.0 / BSD-style). No GPL
anywhere in the shipped build.

| Dependency | Version | Licence | Used for |
|---|---|---|---|
| `engine-core` | workspace (path) | MIT OR Apache-2.0 | Mod types, pack inspect/install, registry |
| `serde` | 1 | MIT OR Apache-2.0 | Catalog / manifest (de)serialisation |
| `serde_json` | 1 | MIT OR Apache-2.0 | Catalog / manifest JSON parsing |
| `sha2` | 0.10 | MIT OR Apache-2.0 | SHA-256 verification of downloaded packs |
| `reqwest` | 0.12 (native targets only; `blocking` + `rustls-tls`, no OpenSSL) | MIT OR Apache-2.0 | User-initiated remote catalog fetch + pack download |
| `tokio` | 1 (native targets only; `rt-multi-thread`) | MIT | Runtime required by reqwest's blocking client |
| `zip` | 2 (dev-dependency only) | MIT | Building real `.sbmod` fixture packs in tests |

On `wasm32` the remote-fetch functions return a clear error
instead of pulling in a second HTTP stack; local catalogs and
local pack installs work there unchanged.

## Verification

`cargo test -p mod-browser` — catalog parse (valid, malformed,
newer version, per-entry errors), search/filter (query, domain,
tags, case-insensitivity), local-catalog install end-to-end (real
`.sbmod` fixture built in the test, SHA-256 verified), SHA-256
mismatch refusal, enable/disable round-trip, native-pack
confirmation gate, corrupt / manifest-less pack rejection,
traversal + overwrite guards, uninstall (including the
outside-`mods/` refusal), pack files sitting in `mods/`,
installed-only listings, and remote-URL configuration (no fetch
without an explicit call).
