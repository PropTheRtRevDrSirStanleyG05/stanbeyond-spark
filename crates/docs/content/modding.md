# Modding Guide — .JSON, .WASM, .Lua, and .sbmod Packs

Mods, addons, and scripts live in dedicated folders — `mods/`,
`addons/`, `scripts/` — in the engine install and per project.
Files are auto-detected on startup and live (a file watcher
rescans); the editor lists them with enable/disable checkboxes.

This page is written from the real code: the manifest, registry,
and pack installer in `crates/engine-core/src/mods.rs`, and the
script loader in `crates/scripting/src/loader.rs`. If this page and
that code disagree, the code wins.

## Which kind of mod? — the trade-off

| Kind | File | Sandboxed? | Needs user opt-in? | Hot-reloadable? |
| --- | --- | --- | --- | --- |
| JSON mod | `.json` (+ `manifest.json`) | yes | no | yes |
| Lua script mod | `.lua` | yes | no | yes |
| Basic script mod | `.sb` | yes | no | yes |
| WASM plugin | `.wasm` | yes (WASI) | no | yes |
| Native plugin | `.dll` / `.so` | **no — trusted code** | **yes, always** | no |

No C# assemblies, no Python mods, no macOS `.dylib`. One `.wasm`
binary runs on Windows, Linux, and HTML. Native is the only kind
that is not sandboxed — see the Rust plugin API page before
shipping one.

## JSON mods — data-driven, no code

A JSON mod is a manifest plus objects and event rows in JSON,
validated against the schema in `mods.rs`. No code runs. The
manifest must declare `"source": "json"`, and the engine version
must match major.minor (see the Rust plugin API page for the
manifest fields). This example is a complete, valid JSON mod — the
docs harness parses it and loads it through
`JsonMod::from_json`:

```json
{
  "manifest": {
    "name": "Golden Coin Pack",
    "version": "1.0.0",
    "engine_version": "0.1.0",
    "kind": "mod",
    "source": "json",
    "description": "Adds a golden coin object and a pickup event."
  },
  "objects": [
    {
      "id": "obj-golden-coin",
      "name": "Golden Coin",
      "kind": "sprite2d",
      "asset": "sprites/golden_coin.png",
      "position": {"x": 1.0, "y": 2.0, "z": 0.0},
      "rotation": {"x": 0.0, "y": 0.0, "z": 0.0},
      "scale": {"x": 1.0, "y": 1.0, "z": 1.0},
      "visible": true,
      "physics": {"enabled": true, "is_static": false, "mass_kg": 0.1, "friction": 0.5, "restitution": 0.0, "gravity_scale": 1.0, "ccd": true, "shape": "sphere"},
      "behaviours": {},
      "light": null,
      "material": {"kind": "pbr", "base_colour": [1.0, 0.84, 0.0], "metallic": 0.9, "roughness": 0.2, "emissive_strength": 0.0}
    }
  ],
  "events": [
    {
      "when": "on_collision", "when_arg": "Player",
      "condition": "is_visible", "condition_arg": null,
      "action": "add_score", "action_target": null,
      "action_arg": "10", "enabled": true
    }
  ]
}
```

Note the object kind spelling: JSON uses `"sprite2d"` (the serde
name). The MCP server normalizes `"sprite_2d"` to `"sprite2d"`
when it applies a JSON mod; a raw JSON mod file must use the
serde spelling. The example mod above ships in the repo at
`mods/golden-coin-pack/`.

## Lua script mods — .lua files in scripts/

The script loader (`ScriptLoader` in `crates/scripting/src/loader.rs`)
scans `scripts/` recursively for `.lua` files, lists them with
enable/disable, runs them through the same engine as the script
panel, and hot-reloads them when the file changes. Load order is
alphabetical by relative path. A script can have an optional
manifest (`<stem>.manifest.json`, same stem) carrying its name,
version, and engine version; a script whose manifest demands a
newer engine is refused, not run.

A Lua script mod is just a Lua script — anything in the Lua guide
works. Example: a coin-spawner mod.

```lua
local coin = create_object("Coin", "sprite", 3, 2, 0)
set_property(coin, "asset", "sprites/coin.png")
set_property(coin, "mass", 0.2)
add_event_row("on_collision", "is_visible", "add_score",
  "Player,Coin", "Coin", nil, "10")
print("coin mod loaded:", object_count(), "objects")
```

Disabled scripts never run, and a failed run leaves the scene
untouched (the loader reports the error; it does not half-apply
the script).

## Basic script mods — .sb files in scripts/

Basic mods are `.sb` files — same folder, same loader, same
hot-reload. A Basic mod transpiles to Lua and then runs exactly
like a Lua mod.

```basic
CREATE SPRITE "Coin", "sprites/coin.png", 3, 2
SET PHYSICS "Coin", "mass", 0.2

ON COLLISION "Player", "Coin"
  IF VISIBLE "Coin" THEN
    ADD SCORE 10
    DESTROY "Coin"
  ENDIF
ENDON
PRINT "Coin mod loaded"
```

**Known naming divergence — read this:** the engine-core docs
comment in `mods.rs` says script mods are `.basic`, but the loader
that actually runs them accepts `.sb` (and documents `.sb`).
`.sb` is what works in v0.1. Do not ship a `.basic` file expecting
the loader to pick it up; if the loader ever accepts `.basic`,
this page will say so.

## WASM plugins — .wasm, sandboxed WASI

WASM plugins run under wasmtime (Apache-2.0) with WASI preview 1.
One binary for Windows/Linux/HTML, no trust warning, fuel-metered
(an infinite loop traps with "all fuel consumed" instead of hanging
the engine). A plugin must export a linear memory named
`"memory"` and may export `on_start()` (no args, no results),
called on load and on every hot-reload. Any other exported
`() -> ()` function can be called with
`ScriptEngine::call_wasm`.

The plugin can only do what the host explicitly offers: the `env`
host functions, plus WASI stdio and clocks. **No filesystem, no
network, no environment variables, no preopened directories** —
that is the sandbox, not a bug. What a plugin CAN do in v0.1:
create/move objects, set/get properties, read the object count,
log to the engine log. What it CANNOT do: touch the filesystem or
network, access the renderer/physics directly, register event
rows, or call back into Lua.

Host (`env`) functions — strings are `(ptr, len)` into guest
memory; object handles are 0-based indices (`-1` = unknown):

```text
create_object(name_ptr, name_len, kind_ptr, kind_len, x, y, z) -> i32
move_object(index, x, y, z) -> i32                       (1 ok, 0 unknown)
set_property_number(index, key_ptr, key_len, value) -> i32
set_property_bool(index, key_ptr, key_len, value) -> i32
set_property_string(index, key_ptr, key_len, val_ptr, val_len) -> i32
get_property_number(index, key_ptr, key_len) -> f64      (NaN if missing)
get_property_bool(index, key_ptr, key_len) -> i32        (1/0, -1 if missing)
get_property_string(index, key_ptr, key_len, buf_ptr, buf_cap) -> i32
object_count() -> i32
log(ptr, len)
```

A minimal plugin shape (WAT — not executed by the docs harness;
the scripting crate's own tests build real `.wasm` modules from
WAT like this and run them):

```wat
(module
  (import "env" "create_object"
    (func $create_object (param i32 i32 i32 i32 f64 f64 f64) (result i32)))
  (import "env" "log" (func $log (param i32 i32)))
  (memory (export "memory") 1)
  (data (i32.const 0) "hero")
  (data (i32.const 8) "sprite")
  (func (export "on_start")
    (drop (call $create_object (i32.const 0) (i32.const 4)
                                (i32.const 8) (i32.const 6)
                                (f64.const 0) (f64.const 0) (f64.const 0)))))
```

## Mod packs — .zip / .sbmod bundles

A mod pack is a single-file bundle: a `manifest.json` at the zip
root plus the mod's files (DLL/.so/.wasm/.lua + assets). Drop it
in `mods/` and it installs as one mod. `ModPack::inspect` checks
the zip magic, finds and validates the root manifest, and lists
the files — without installing. `install_pack` installs into
`mods/<sanitized mod name>/`, rejects path traversal (entries with
`..` or absolute paths), and refuses to overwrite an
already-installed mod of the same name unless `overwrite` is true.
A pack without a root `manifest.json` is rejected.
