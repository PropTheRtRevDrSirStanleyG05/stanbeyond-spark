# DOCS — workspace membership note

The `docs` crate is NOT yet a member of the workspace root
`Cargo.toml` (this crate's author was forbidden to edit it).
Add it like this:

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
    "crates/docs",
    "app",
]
```

One line: `"crates/docs",` in the existing `members` list.

When the coordinator adds that line, also remove the standalone
`[workspace]` table from `crates/docs/Cargo.toml` and switch its
package fields back to workspace inheritance, i.e. replace

```toml
version = "0.1.0"
edition = "2021"
license = "MIT OR Apache-2.0"
```

with

```toml
version.workspace = true
edition.workspace = true
license.workspace = true
```

(Same pattern as `crates/quest-runner`, see
`PHASE1-WORKSPACE-NOTE.md`.)

Until then the crate builds and tests standalone:

```sh
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_BUILD_JOBS=2
cargo test --manifest-path crates/docs/Cargo.toml
```
