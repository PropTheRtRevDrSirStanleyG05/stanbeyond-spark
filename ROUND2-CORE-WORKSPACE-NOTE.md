# ROUND 2 (items 13–17) — workspace-membership note

Date: 2026-11-27. Worker: round-2 core (items 13–17). The root
`Cargo.toml` was NOT edited (no-touch rule). The coordinator must add
these five crates to the workspace `members` list before building or
testing them in-tree:

```toml
[workspace]
members = [
    "crates/engine-core",
    "crates/input",
    "crates/physics",
    "crates/renderer",
    "crates/scripting",
    "crates/editor",
    "crates/byok",
    "crates/mcp-server",
    "crates/glb-tab",
    "crates/importers",
    "app",
    # --- Round 2, items 13-17 (NEW) ---
    "crates/dialogue",
    "crates/versioning",
    "crates/save-system",
    "crates/phone-test",
    "crates/localization",
]
```

## What was verified, and how

The crates were tested OUT of tree because the root `Cargo.toml`
could not be edited: the five crate directories were copied verbatim
to a throwaway workspace (`/tmp/round2-test`, same relative layout so
`localization`'s `path = "../dialogue"` dependency resolves) and
`cargo test --workspace` was run there with
`CARGO_BUILD_JOBS=2 CARGO_NET_OFFLINE=true`. The copy was verified
byte-identical to the delivered files with `diff -r` before the
final run.

Final result: **31/31 tests pass, 0 failures, 0 warnings from the
five crates** (the only warning in the throwaway workspace is
`unused field 'authors'` in its stub `Cargo.toml`, not in any crate):

| Crate | Tests |
|---|---|
| dialogue | 7 passed |
| versioning | 6 passed |
| save-system | 6 passed |
| phone-test | 6 passed (+ 0-test CLI binary compiles; `phone-test status` run live) |
| localization | 6 passed |

Note: one intermediate run showed a versioning failure
(`git checkout ... index.lock write error. Out of diskspace`) caused
by the test's temp dirs living on the VM's 512 MB `/tmp` tmpfs — an
environment limit, not a code bug. Re-run with `TMPDIR` on real disk:
versioning 6/6. If the coordinator re-runs in-tree and `/tmp` is
tight, set `TMPDIR` to a disk path for the versioning tests.

## Dependencies (all permissive: MIT / Apache-2.0)

- dialogue, versioning, save-system: serde + serde_json + thiserror.
- phone-test: serde + thiserror (no serde_json — removed as unused).
- localization: serde + serde_json + thiserror + `dialogue` (path dep,
  read-only use via `localize_tree`).
- No new git dependency (versioning invokes the system `git` binary).
- No GPL anywhere. No macOS / .dylib. No built-in AI.

## New files (nothing else was touched)

- `crates/dialogue/{Cargo.toml, README.md, src/lib.rs}`
- `crates/versioning/{Cargo.toml, README.md, src/lib.rs}`
- `crates/save-system/{Cargo.toml, README.md, src/lib.rs}`
- `crates/phone-test/{Cargo.toml, README.md, src/lib.rs, src/bin/phone_test.rs}`
- `crates/localization/{Cargo.toml, README.md, src/lib.rs}`
- `packaging/phone-test.sh` (executable; thin wrapper over the phone-test CLI)
- This file.

## Known gaps for the coordinator / shell worker (see per-crate READMEs)

- `packaging/android-apk.sh` does not exist yet — `phone-test`'s
  `build_apk()` returns an honest `ApkScriptMissing` until the
  packaging worker lands it; install/launch is fully built and tested
  against canned `adb devices` output. `adb` is NOT installed in this
  VM; no real phone push has been run anywhere yet.
- No editor UI panels exist yet for any of the five items — each
  crate's README documents the exact seam (functions, dropdown
  option lists, error types) for the shell/editor worker.
- `save-system::QualityMode` mirrors engine-core's variants by name
  (no dependency on engine-core); the editor maps between the two.
- `localization` depends on `dialogue` read-only; `dialogue` has no
  script-execution effect yet (`RunScript` is a documented follow-up).
