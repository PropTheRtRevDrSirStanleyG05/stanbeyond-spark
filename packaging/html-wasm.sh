#!/usr/bin/env bash
# STANBEYOND Spark — HTML / WASM game export.
#
# Usage:
#   packaging/html-wasm.sh [--preset-override <preset.json>]
#
# Produces (in packaging/dist/html/):
#   stanbeyond-game.html        — loader page (WebGPU canvas + loader)
#   stanbeyond_game.js/.wasm    — wasm-pack output (or cargo-built .wasm)
#   preset.json                  — resolved build preset
#
# Tooling: wasm-pack when available; otherwise plain
# `cargo build --target wasm32-unknown-unknown` + a hand-written
# loader. The WASM build compiles the engine with
# --no-default-features (headless: no GPUI, no native windowing —
# the browser is the window) and the `wasm32-unknown-unknown`
# target, which `rustup target add` installs.
#
# The exported game runs in the browser via WebGPU; the renderer
# still prefers Vulkan wherever the browser exposes it through
# WebGPU (wgpu's web backend). No frame generation in v0.1 web
# exports (see the Web Balanced preset).
#
# Verify by serving packaging/dist/html/ over HTTP and loading it
# in a browser with WebGPU enabled.

set -euo pipefail
source "$(dirname "$0")/common.sh"

OVERRIDE=""
while [ $# -gt 0 ]; do
    case "$1" in
        --preset-override) OVERRIDE="$2"; shift 2 ;;
        *) echo "usage: $0 [--preset-override <preset.json>]" >&2; exit 2 ;;
    esac
done

OUT="$ROOT/packaging/dist/html"
mkdir -p "$OUT"

echo "== STANBEYOND Spark — HTML/WASM export =="
note_renderer
resolve_preset html "$OVERRIDE"

# The wasm32 target must be installed (rustup target add
# wasm32-unknown-unknown); cargo will fail loudly if it is not.
if command -v wasm-pack >/dev/null 2>&1; then
    echo "building with wasm-pack (web target)..."
    # NOTE: wasm-pack 0.15.1 passes --release to cargo itself, so
    # passing --release here duplicates it ("cannot be used multiple
    # times") — use --profile release instead. And cargo flags such
    # as --no-default-features must go after `--`: anything unknown
    # before it is swallowed into wasm-pack's EXTRA_OPTIONS and
    # forwarded to cargo (which then chokes on --out-dir).
    CARGO_NET_OFFLINE="${CARGO_NET_OFFLINE:-true}" wasm-pack build app \
        --target web --profile release \
        --out-dir "$OUT/pkg" --out-name stanbeyond_game \
        -- --no-default-features
    WASM="$OUT/pkg/stanbeyond_game_bg.wasm"
else
    echo "wasm-pack not found — falling back to plain cargo wasm build..."
    need_cmd wasm-bindgen "cargo install wasm-bindgen-cli (needed to bind the raw .wasm)"
    CARGO_NET_OFFLINE="${CARGO_NET_OFFLINE:-true}" cargo build --release \
        -p stanbeyond-engine --target wasm32-unknown-unknown --no-default-features
    RAW="$ROOT/target/wasm32-unknown-unknown/release/stanbeyond-engine.wasm"
    mkdir -p "$OUT/pkg"
    wasm-bindgen --target web --out-dir "$OUT/pkg" --out-name stanbeyond_game "$RAW"
    WASM="$OUT/pkg/stanbeyond_game_bg.wasm"
fi
[ -f "$WASM" ] || { echo "ERROR: wasm output missing: $WASM" >&2; exit 1; }

# Manual wasm-opt (2026-12-05): app/Cargo.toml disables wasm-pack's
# own wasm-opt step (binaryen 130 validates with bulk-memory /
# nontrapping-fptoint / sign-ext / mutable-globals / multivalue /
# reference-types / SIMD all disabled, but Rust 1.100 emits those
# instructions, so plain `wasm-opt -O` fails with "Fatal: error
# validating input" — and wasm-pack 0.15.1 ignores a wasm-opt arg
# list in Cargo.toml metadata). These exact flags were verified to
# produce a valid optimized wasm (4,778,565 B -> 4,078,332 B on the
# 2026-12-05 build). If wasm-opt is absent, keep the unoptimized
# wasm and warn instead of failing the export.
if command -v wasm-opt >/dev/null 2>&1; then
    echo "optimizing wasm with wasm-opt (bulk-memory + nontrapping-fptoint + sign-ext + mutable-globals + multivalue + reference-types + simd)..."
    wasm-opt -O --enable-bulk-memory --enable-nontrapping-float-to-int --enable-sign-ext --enable-mutable-globals --enable-multivalue --enable-reference-types --enable-simd \
        "$WASM" -o "$WASM.opt.wasm"
    mv "$WASM.opt.wasm" "$WASM"
    echo "optimized wasm: $(stat -c%s "$WASM") bytes"
else
    echo "WARNING: wasm-opt not found — shipping unoptimized wasm ($(stat -c%s "$WASM") bytes)" >&2
fi

cat > "$OUT/stanbeyond-game.html" <<'EOF'
<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>STANBEYOND Spark — Web Export</title>
<meta name="viewport" content="width=device-width, initial-scale=1">
<style>
  html,body{margin:0;height:100%;background:#111;color:#eee;font-family:sans-serif}
  #app{width:100vw;height:100vh;display:block}
  #status{position:fixed;left:8px;top:8px;font-size:13px;opacity:.8}
</style>
</head>
<body>
<canvas id="app"></canvas>
<div id="status">STANBEYOND Spark — loading…</div>
<script type="module">
  import init, { WebGame } from "./pkg/stanbeyond_game.js";
  const status = document.getElementById("status");
  const canvas = document.getElementById("app");
  try {
    await init();
    const game = new WebGame();
    status.textContent = "STANBEYOND Spark " + WebGame.version() + " — WebGPU canvas ready.";
    // Size the canvas to the window; a resize re-initialises the
    // WebGPU surface (init_render reads the canvas size).
    const sizeCanvas = () => {
      canvas.width = window.innerWidth;
      canvas.height = window.innerHeight;
    };
    sizeCanvas();
    window.addEventListener("resize", () => {
      sizeCanvas();
      game.init_render("app").catch((e) => {
        status.textContent = "WebGPU failed: " + e;
        console.error(e);
      });
    });
    await game.init_render("app");
    // Game loop: step real physics, present one frame. step_seconds
    // accumulates the fixed 1/60 s ticks; render_frame clears to
    // the scene background (object drawing is not wired yet — see
    // app/src/web.rs).
    let last = performance.now();
    const frame = (now) => {
      const dt = Math.min((now - last) / 1000, 0.1);
      last = now;
      game.step_seconds(dt);
      try {
        game.render_frame();
      } catch (e) {
        // Surface lost (e.g. resize mid-frame): re-init next frame.
        game.init_render("app").catch(() => {});
      }
      requestAnimationFrame(frame);
    };
    requestAnimationFrame(frame);
  } catch (e) {
    status.textContent = "Failed to load: " + e;
    console.error(e);
  }
</script>
</body>
</html>
EOF

print_artifact "$WASM"
echo "loader: $OUT/stanbeyond-game.html"
echo "serve with: python3 -m http.server --directory $OUT 8000"
echo "then open http://localhost:8000/stanbeyond-game.html in a WebGPU browser"
echo "done: $OUT"
