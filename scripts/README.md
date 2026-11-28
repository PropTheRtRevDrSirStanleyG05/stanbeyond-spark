# Scripts folder

Drop script files here — `.lua` (Lua) or `.basic` (STANBEYOND Basic,
transpiled to Lua). Auto-detected on startup and live (file watcher),
listed in the editor with enable/disable checkboxes. A disabled script
is listed but never runs. An optional `manifest.json` next to a script
gives it a name, version and engine-version check. Scripts run through
the same sandboxed Lua API as the in-editor scripting — no separate
execution path. See the repo README for the manifest format.
