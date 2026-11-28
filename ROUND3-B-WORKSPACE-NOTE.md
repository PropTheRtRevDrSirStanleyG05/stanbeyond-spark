# ROUND3-B workspace note (items 23–26)

The root `Cargo.toml` was NOT edited (no-touch rule). The coordinator
adds these four members to `[workspace] members`:

```toml
members = [
    # ... existing members ...
    "crates/timeline",
    "crates/camera",
    "crates/enemy-ai",
    "crates/viewport-tools",
]
```

Exact snippet to insert into the existing `members = [...]` list in
`~/workspace/stanbeyond-game-engine/Cargo.toml` (four lines, order
unimportant):

```toml
    "crates/timeline",
    "crates/camera",
    "crates/enemy-ai",
    "crates/viewport-tools",
```

New crates (all `MIT OR Apache-2.0`, edition 2021, deps only
`serde` + `serde_json` + `thiserror` — same as the round-2 crates):

- `crates/timeline/` — item 23, cutscene/timeline editor model + player
- `crates/camera/` — item 24, camera system + split-screen
- `crates/enemy-ai/` — item 25, enemy AI as dropdown rows
- `crates/viewport-tools/` — item 26, palette / snap / align / layers

## Verification (run by the round-3 worker, 2026-11-28)

The crates could not be tested in place because the root workspace
does not list them yet and cargo anchors them to the parent workspace.
They were verified on byte-identical copies in a throwaway workspace
(`~/round3-test-ws`, since removed) — `diff -r` confirmed the copies
matched the repo files before every test run.

Final run: `cargo test` in the throwaway workspace — **40/40 tests
pass, 0 failures, 0 doc tests, `cargo clippy --all-targets` clean
(0 warnings)**:

- `timeline`: 9 passed
- `camera`: 12 passed
- `enemy-ai`: 10 passed
- `viewport-tools`: 9 passed

The coordinator should re-run `cargo test -p timeline -p camera
-p enemy-ai -p viewport-tools` in the real workspace after adding the
four members above; the crates use explicit `version` / `edition` /
`license` fields (not `workspace = true` inheritance), so they join
the workspace without any other change.

Note: `/tmp` on this VM is a 512 MB tmpfs and filled up during the
first test run ("No space left on device"); the throwaway workspace
lived under `~` instead. Nothing else in the repo was touched.
