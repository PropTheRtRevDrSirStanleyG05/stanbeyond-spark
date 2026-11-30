# Scripts folder

Drop script files here — `.lua` (Lua) or `.basic` (STANBEYOND Basic,
transpiled to Lua). Auto-detected on startup and live (file watcher),
listed in the editor with enable/disable checkboxes. A disabled script
is listed but never runs. An optional `manifest.json` next to a script
gives it a name, version and engine-version check. Scripts run through
the same sandboxed Lua API as the in-editor scripting — no separate
execution path. See the repo README for the manifest format.

## Native-first engine smoke checks

Run `bash scripts/native-first-smoke.sh` from the repository root for bounded
formatting and native test coverage of the core, physics, import, soft-body,
renderer, SFX, and app-library paths. It uses up to two Cargo build jobs by
default and continues through the listed checks to report all failures. The
opt-in audio checks validate compilation and software tests only; they do not
prove physical-device playback. Android/browser target validation and release
packaging are intentionally not part of this script.
