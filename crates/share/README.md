# share — One-Click Share (Round 1, item 9)

Export the game to HTML/WASM, zip it, publish it to itch.io via
`butler`, or hand out a shareable play link — all from the editor's
Share panel (see `crates/editor/src/share_panel.rs`) or the `share`
CLI.

## The flow

1. **Export** — runs the existing `packaging/html-wasm.sh`
   (wasm-pack or plain cargo + wasm-bindgen) and verifies the bundle
   is complete: `stanbeyond-game.html` + `pkg/stanbeyond_game_bg.wasm`,
   both non-empty. This crate does NOT reimplement the WASM build.
2. **Package** — zips the exported folder (deflate, relative paths)
   into `<project>-web.zip`.
3. **Publish** — `butler push <zip> <user>/<project>:html`. The API
   key reaches butler ONLY through the `BUTLER_API_KEY` environment
   variable — never argv (visible in `ps`), never logs, never error
   messages.
4. **Shareable play link** — if itch.io is not configured, the
   editor serves the exported folder on localhost and shows
   `http://127.0.0.1:<port>/stanbeyond-game.html` (plus a best-effort
   LAN URL for the same server). Once published, the link is the
   itch.io project page: `https://<user>.itch.io/<project>`.

Reading an existing archive is bounded to 256 MiB per entry; oversized
declared or decompressed entries return a clean ZIP error instead of
allocating without limit.

## What the user must supply (exactly this, nothing else)

| Need | Where to get it | Where it goes |
| --- | --- | --- |
| itch.io API key | <https://itch.io/user/settings/api-keys> (log in → "Generate new API key") | pasted into `~/.config/stanbeyond-spark/itch.key` — a file **outside the repo**, never committed, never shared |
| `butler` installed | <https://itch.io/docs/butler/installing.html> | on the `PATH` (`butler --version` must work) |
| itch.io project | create the project on itch.io first (any visibility) | username + project slug in the Share panel (`--itch-user` / `--itch-project` on the CLI) |

With no key, publish fails with this exact message and **no
network is attempted** (proven by test — the uploader is never
called):

> itch.io publish needs an API key. Create one at
> https://itch.io/user/settings/api-keys and paste it into
> /home/stanley/.config/stanbeyond-spark/itch.key (a file outside
> the repo — never commit it, never share it). Butler must also be
> installed: https://itch.io/docs/butler/installing.html

With no `butler`, publish fails with:

> butler is not installed. Install it from
> https://itch.io/docs/butler/installing.html and make sure
> `butler` is on your PATH, then retry Publish.

## API

```rust
use share::{ShareConfig, ButlerUploader, HttpUploader, publish, export_html, create_zip, LocalServer};

// 1. Export (runs packaging/html-wasm.sh, verifies html + wasm).
let cfg = ShareConfig::new("/path/to/stanbeyond-game-engine", "my-game")
    .with_itch("stanley", "my-game");
let bundle = export_html(&cfg)?.bundle;

// 2. Zip.
let zip = share::create_zip(&bundle.dir, &cfg.workspace_root.join("my-game-web.zip"))?;

// 3. Publish (key check first — KeyMissing, no network — then butler).
let outcome = publish(&cfg, &zip.path, &ButlerUploader::from_config(&cfg))?;
println!("live at {}", outcome.url.unwrap());

// 4. Or a local play link instead of publishing.
let mut server = LocalServer::serve_dir(&bundle.dir, share::LOADER_PAGE)?;
println!("play link: {}", server.url());          // http://127.0.0.1:<port>/stanbeyond-game.html
println!("LAN link: {:?}", server.lan_url());     // same server on the Wi-Fi address
server.stop();
```

Pure command construction (no key, no butler needed — asserted in
tests): `share::butler_command(program, zip, target, key)` builds
the exact `butler push …` argv + `BUTLER_API_KEY` env pair, and
`share::publish_dry_run(&cfg, &zip)` renders it with the key
redacted. `share::key_present(&cfg)` is the panel's pre-flight
check; `share::read_api_key(&cfg)` is the only place the key is
ever read.

## CLI

```sh
cargo run -p share -- status                 # key? butler? (never prints the key)
cargo run -p share -- export                 # run the HTML export, verify the bundle
cargo run -p share -- zip                    # export + zip
cargo run -p share -- serve                  # serve the export on localhost, print the link
cargo run -p share -- publish --dry-run      # show the exact butler command (key redacted)
cargo run -p share -- publish --itch-user stanley --itch-project my-game
```

`STANBEYOND_WORKSPACE` overrides the workspace root (default: the
repo root this crate lives in).

## What is NOT here / honest status

- **No real itch.io call has ever been made from this crate.**
  The only real transport is `butler` (invoked as a subprocess);
  there is no itch API client here. Tests publish against a LOCAL
  mock HTTP server on 127.0.0.1 (`HttpUploader` + a one-shot mock
  in `publish.rs` tests) — the zip bytes are asserted byte-for-byte
  at the mock, and the endpoint is asserted to be localhost.
- **The key slot is EMPTY by design.** Nothing in this repo creates
  it, fills it, or searches the machine for keys. Until Stanley
  pastes his key into `~/.config/stanbeyond-spark/itch.key` and
  installs butler, publish stops at step 3 with the message above.
- The local play-link server binds **127.0.0.1 only**, serves GETs
  only, and refuses path traversal (`..` never escapes the served
  folder — proven by test). The LAN URL is the same server reached
  via the machine's LAN address; it is best-effort (returns `None`
  offline) and the server itself never binds 0.0.0.0.
- Export still shells out to `packaging/html-wasm.sh`, so a real
  export needs the wasm32 target + wasm-pack (or wasm-bindgen) —
  the same requirement as the packaging script itself. Tests use a
  stub script for the run path and verify the real
  `packaging/dist/html/` bundle when it is present.
- No macOS target, no `.dylib`. No built-in AI, no bundled model.

## Dependencies and licences

| Crate | Version | Licence |
| --- | --- | --- |
| thiserror | 2 | MIT OR Apache-2.0 |
| zip (deflate only) | 2.6.1 | MIT OR Apache-2.0 |
| flate2 (via zip) | 1 | MIT OR Apache-2.0 |
| crc32fast (via zip) | 1 | MIT OR Apache-2.0 |

All MIT/Apache-2.0 — no GPL anywhere in this crate's tree. No
HTTP client dependency: the local server and the mock uploader are
plain `std::net::TcpStream`/`TcpListener`.

## Tests

`cargo test -p share` — export (stub script run + bundle
verification, missing/empty bundle rejection, real
`packaging/dist/html/` verification when present), zip round-trip
(byte-identical entries, sorted relative paths, empty-dir zip,
contents mismatch), key slot (missing/empty/whitespace → exact
missing-key message; key trimmed; key never echoed), publish
(key-missing → uploader never called, no network; target
resolution; butler argv construction with key out of argv; stub
butler records env key + succeeds; failing butler redacts the key
from stderr; full publish flow against a local mock HTTP server
with byte-for-byte zip assertion; mock 500 → PublishFailed;
dry-run redaction), local server (serves loader page + WASM,
404s, traversal blocked, missing dir refused, LAN URL
consistency). No real itch.io call in any test.
