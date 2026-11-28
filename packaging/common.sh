#!/usr/bin/env bash
# STANBEYOND Spark — shared packaging helpers.
#
# Sourced (never executed) by the packaging/*.sh scripts:
#   source "$(dirname "$0")/common.sh"
#
# What it provides:
#   * ROOT / OUT — workspace root and the per-run output dir
#     (packaging/dist/<target>/, inside the workspace — never /tmp,
#     which is a 512 MB tmpfs in this VM).
#   * resolve_preset <target> [override.json] — resolves the build
#     preset for the target through the build-presets crate (the
#     single source of truth; values are never hard-coded here) and
#     writes it as preset.json next to the export config in OUT.
#     The caller then applies texture_budget_mb,
#     shadow_resolution_px, target_fps, lighting_tier and
#     frame_gen_mode from that file to the exported game config.
#   * check_cmd / need_cmd — fail loudly when a required tool is
#     missing, with the exact install step.
#   * note_renderer — prints the renderer policy line for logs.
#
# Renderer policy (binding): wgpu prefers the Vulkan backend wherever
# one is available; DirectX 12 is only a fallback (Windows). The
# Linux/AppImage/.deb builds ship no DX12 path at all; the Windows
# .EXE and the Android APK rely on wgpu's backend selection at run
# time (Vulkan first, DX12 fallback on Windows, GLES fallback on
# Android where Vulkan is unavailable).
#
# Licensing: only permissively licensed tooling may feed a shipped
# build (MIT/BSD/Apache/OFL/LGPL). No GPL tooling is installed into
# or linked into any artifact this packaging layer produces.

set -euo pipefail

# Rust toolchain lives outside the default PATH in this VM.
export PATH="$HOME/.cargo/bin:$PATH"
# Keep parallel builds inside this VM's 7.7 GB of RAM.
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# OUT is set by the caller after sourcing (per-target subdir).
OUT="${OUT:-$ROOT/packaging/dist}"

# need_cmd <cmd> <install-hint>
#   Abort with a clear message when a required tool is missing.
need_cmd() {
    local cmd="$1" hint="${2:-}"
    if ! command -v "$cmd" >/dev/null 2>&1; then
        echo "ERROR: required tool '$cmd' not found on PATH." >&2
        [ -n "$hint" ] && echo "  Install it with: $hint" >&2
        exit 1
    fi
}

# resolve_preset <target> [override.json]
#   Writes $OUT/preset.json via the build-presets crate and prints a
#   one-line summary. $OUT must already exist.
resolve_preset() {
    local target="$1" override="${2:-}"
    mkdir -p "$OUT"
    if [ -n "$override" ]; then
        cargo run -q -p build-presets --example preset_json -- \
            "$target" "$override" > "$OUT/preset.json"
    else
        cargo run -q -p build-presets --example preset_json -- \
            "$target" > "$OUT/preset.json"
    fi
    # Validate the JSON we just wrote (python3 is only a validator
    # here; it never touches the artifact).
    python3 -c 'import json,sys; json.load(open(sys.argv[1]))' "$OUT/preset.json"
    local name fps lighting
    name="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["name"])' "$OUT/preset.json")"
    fps="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["target_fps"])' "$OUT/preset.json")"
    lighting="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["lighting_tier"])' "$OUT/preset.json")"
    echo "preset: $name (target=$target, ${fps}fps, lighting=$lighting) -> $OUT/preset.json"
}

# note_renderer — one line for the build log.
note_renderer() {
    echo "renderer: wgpu, Vulkan preferred wherever available; DirectX 12 is fallback-only (Windows)."
}

# print_artifact <path>
#   Report a produced artifact with size and `file` output.
print_artifact() {
    local path="$1"
    if [ -f "$path" ]; then
        echo "ARTIFACT: $path"
        echo "  size: $(du -h "$path" | cut -f1) ($(stat -c%s "$path") bytes)"
        echo "  file: $(file -b "$path")"
        echo "  sha256: $(sha256sum "$path" | cut -d' ' -f1)"
    else
        echo "ERROR: expected artifact missing: $path" >&2
        exit 1
    fi
}
