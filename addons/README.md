# Addons folder

Drop addon folders here (each with a `manifest.json`). Addons are like
mods but smaller in scope — a behaviour pack, a material pack, a tool.
Same format, same rules as `mods/`: JSON addons are data only, native
addons (`.dll` / `.so`) need a manifest with entry point +
library, are opt-in per addon, and show a trusted-code warning on first
enable. Auto-detected on startup and live (file watcher). See the repo
README for the manifest format.
