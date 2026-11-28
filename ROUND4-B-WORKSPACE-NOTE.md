# ROUND 4-B workspace note (items 32–35)

Four NEW crates, built and tested by the Round 4-B worker (2026-11-28).
The root `Cargo.toml` was NOT edited (no-touch rule). To join them to
the workspace, the coordinator adds these four members:

```toml
[workspace]
members = [
    # ... existing members ...
    "crates/spine",
    "crates/rich-text",
    "crates/build-presets",
    "crates/video",
]
```

Full replacement members list (existing 11 + these 4):

```toml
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
    "crates/spine",
    "crates/rich-text",
    "crates/build-presets",
    "crates/video",
]
```

## Verification (how the 29 tests were run)

The crates could not be tested in place before joining the workspace,
so they were verified in a scratch mirror workspace (`~/r4test`,
since deleted) containing exact copies of these four crates plus
`particles`, `importers`, `engine-core`, `input` (spine's dependency
chain) and a standalone workspace root. Command:

```
export PATH="$HOME/.cargo/bin:$PATH"; export CARGO_BUILD_JOBS=2
cargo test -p spine -p rich-text -p build-presets -p video
```

Result: **29 passed, 0 failed** — spine 8, rich-text 8,
build-presets 5, video 8 (plus 0 doc tests each). After the members
above are added, the coordinator should re-run the same command in
the real workspace to confirm.

Note: during verification the `particles` crate (owned by the
round-1/phase-2 worker) briefly failed to compile with E0499
(`particle.rs:195`, double mutable borrow) in the first scratch copy;
the phase-2 worker fixed it concurrently in the real tree and the
re-synced copy compiled clean. If the real workspace build ever
fails in `particles`, that is not a Round 4-B defect — spine only
depends on its `SkeletalClip`/`Channel`/`Keyframe` types.

## Crates

- `crates/spine/` — Spine JSON import into the particles skeletal
  clip model. See `crates/spine/README.md`.
- `crates/rich-text/` — styled text + font registry + headless
  layout. See `crates/rich-text/README.md`.
- `crates/build-presets/` — Mobile Low / Desktop Ultra / Web
  Balanced, auto-applied per export target. See
  `crates/build-presets/README.md`.
- `crates/video/` — video playback model + `VideoDecoder` trait +
  mock decoder. **No real decoder in v0.1.** See
  `crates/video/README.md`.
