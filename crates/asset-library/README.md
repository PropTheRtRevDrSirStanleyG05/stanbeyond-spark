# asset-library

Built-in free asset library (Phase 1, item 2): a verified CC0-only
catalogue from Kenney, Quaternius and Poly Pizza, with keyword search
and one-click import into the engine via the `importers` crate.

## API (the shell needs)

```rust
use asset_library::{catalogue, search, by_id, download, import, default_cache_dir};

// List / search (pure, no I/O):
let all = catalogue();                       // 13 verified entries
let hits = search("dungeon", None, None);    // keyword (+source/kind filters)
let entry = by_id("polypizza-desk").unwrap();

// One-click import (downloads to cache dir, parses via importers):
let model = import(&entry, &default_cache_dir())?;
let object = model.to_game_object("obj-desk"); // place in the scene
```

## Download honesty

- Poly Pizza entries have stable direct `.glb` URLs: `download`
  fetches them with the system `curl` into the cache dir and reuses
  cached files on repeat calls.
- Kenney / Quaternius packs are `DownloadKind::PageOnly`: their files
  come from a signed link / page button that 403s headlessly
  (verified 2026-11-28), so `download` returns
  `AssetError::NeedsBrowserDownload { page_url }` and the editor
  should open that page for the user. The user then imports the
  extracted `.glb`/`.obj` by hand via `import_bytes_for`.
- No network tool at all → `AssetError::DownloaderMissing`; a failed
  fetch → `AssetError::NetworkBlocked { url, detail }`. Nothing is
  ever faked as downloaded.

## Future seam

A reqwest-based downloader (no curl subprocess) would replace the
`curl` call inside `download()` only; the `DownloadKind` distinction
and the `NeedsBrowserDownload` error stay, because the Kenney signed
link still needs a browser session.

## Verification

`cargo test -p asset-library` — 8 tests: catalogue ≥ 10 entries,
every entry CC0 with licence + source URLs, unique ids, search
(keyword/tags/filters), page-only honesty, real-GLB fixture import
through `importers` (Desk GLB parses, vertices > 0), live download
of the real Desk GLB (passes on success; passes on an honest
`NetworkBlocked`/`DownloaderMissing` error if the network blocks
it), unknown-id error.
