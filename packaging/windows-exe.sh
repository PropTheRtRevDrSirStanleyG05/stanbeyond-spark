#!/usr/bin/env bash
# STANBEYOND Spark — Windows .EXE build (x86_64-pc-windows-msvc).
#
# Usage:
#   packaging/windows-exe.sh [--debug] [--preset-override <preset.json>]
#
# Produces:
#   packaging/dist/windows/stanbeyond-engine.exe   (release by default)
#   packaging/dist/windows/preset.json              (resolved build preset)
#
# Tooling: cargo-xwin (already installed in this VM). Cross-builds the
# desktop GPUI editor binary for Windows from Linux; no real Windows
# machine is needed to build, only to run/verify the .EXE.
#
# Renderer: wgpu prefers Vulkan wherever available; DirectX 12 is a
# run-time fallback on Windows only.
#
# No macOS target exists for this engine — do not add one here.

set -euo pipefail
source "$(dirname "$0")/common.sh"

PROFILE="release"
OVERRIDE=""
while [ $# -gt 0 ]; do
    case "$1" in
        --debug) PROFILE="debug"; shift ;;
        --preset-override) OVERRIDE="$2"; shift 2 ;;
        *) echo "usage: $0 [--debug] [--preset-override <preset.json>]" >&2; exit 2 ;;
    esac
done

OUT="$ROOT/packaging/dist/windows"
mkdir -p "$OUT"

need_cmd cargo-xwin "cargo install cargo-xwin"

# ring's build script needs llvm-lib (the MSVC librarian); the clang
# cargo-xwin bundles does not ship it. Use the system LLVM when
# present (Ubuntu: sudo apt-get install llvm — Apache-licensed,
# toolchain only, never shipped in the .EXE).
for _llvm_bin in /usr/lib/llvm-*/bin; do
    [ -x "$_llvm_bin/llvm-lib" ] && export PATH="$_llvm_bin:$PATH"
done
unset _llvm_bin

# GPUI release builds precompile their HLSL shaders with fxc.exe
# (gpui 0.2.2 build.rs, `#[cfg(not(debug_assertions))]`) and panic
# ("Failed to find fxc.exe") without it. fxc.exe ships only with the
# Windows 10 SDK — there is no Linux fxc. The DirectXShaderCompiler
# (dxc) is NOT a substitute: dxc emits DXIL (SM 6.0) while gpui's
# renderer is D3D11, which only accepts DXBC, so a dxc-built release
# .EXE would link but fail to create shaders at run time on Windows.
# How release builds work in this VM (2026-11-28, proven):
#   * fxc.exe = the real Microsoft compiler from the June 2010 DirectX
#     SDK (DXSDK_Jun10.exe, Microsoft download), x64 build, run under
#     Wine 9 (wine64) with D3DCompiler_43.dll alongside it. Wrapper:
#     ~/workspace/spark-ship-tmp/fxc/fxc-wine.sh — set GPUI_FXC_PATH
#     to it (gpui's build.rs honours that env var). It compiles real
#     DXBC (vs_4_1/ps_4_1); dxc is never used.
#   * gpui 0.2.2 is vendored at vendor/gpui ([patch.crates-io]) with a
#     one-spot build.rs fix: upstream gates its whole `windows` module
#     on the HOST OS, so a release cross-build from Linux never ran
#     compile_shaders() and the lib failed on the missing
#     OUT_DIR/shaders_bytes.rs. The patch runs the shader step whenever
#     the TARGET is Windows. The .rc embedding stays host-gated and is
#     skipped on cross-builds (the .EXE links and runs without it,
#     same as the debug cross-build).
#   * clang-18 + lld-18 + llvm-18 must be installed (apt); Ubuntu's
#     clang package ships no `clang-cl` binary, so the script's PATH
#     loop only helps if /usr/lib/llvm-18/bin/clang-cl exists as a
#     symlink to clang (created 2026-11-28; re-create if the VM resets).
# A debug build skips precompilation entirely (shaders compile at
# run time via D3DCompileFromFile, present on real Windows), so
# --debug is the buildable target without GPUI_FXC_PATH; release needs
# GPUI_FXC_PATH set as above, or a real Windows machine / Windows CI
# runner with the Windows 10 SDK.
if [ "$PROFILE" = "release" ] && [ -z "${GPUI_FXC_PATH:-}" ]; then
    echo "ERROR: release Windows build needs fxc.exe (Windows 10 SDK)." >&2
    echo "  fxc.exe is not available on Linux, and dxc is not a substitute" >&2
    echo "  (dxc emits DXIL; gpui's D3D11 renderer needs DXBC)." >&2
    echo "  Build a debug .EXE instead: $0 --debug" >&2
    echo "  or run the release build on real Windows / Windows CI." >&2
    exit 1
fi

echo "== STANBEYOND Spark — Windows .EXE ($PROFILE) =="
note_renderer
resolve_preset exe "$OVERRIDE"

echo "building stanbeyond-engine for x86_64-pc-windows-msvc ($PROFILE)..."
if [ "$PROFILE" = "release" ]; then
    CARGO_NET_OFFLINE="${CARGO_NET_OFFLINE:-true}" cargo xwin build --release \
        -p stanbeyond-engine --target x86_64-pc-windows-msvc
else
    CARGO_NET_OFFLINE="${CARGO_NET_OFFLINE:-true}" cargo xwin build \
        -p stanbeyond-engine --target x86_64-pc-windows-msvc
fi

cp "$ROOT/target/x86_64-pc-windows-msvc/$PROFILE/stanbeyond-engine.exe" \
   "$OUT/stanbeyond-engine.exe"
cp "$ROOT/LICENSE" "$OUT/LICENSE.txt"
print_artifact "$OUT/stanbeyond-engine.exe"
echo "done: $OUT/stanbeyond-engine.exe (verify on real Windows — this VM has Wine 9 but only for the fxc build step, not for running the editor)"
