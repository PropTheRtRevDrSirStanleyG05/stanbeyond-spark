#!/usr/bin/env bash
# STANBEYOND Spark — Linux AppImage (x86_64).
#
# Usage:
#   packaging/appimage.sh [--debug] [--preset-override <preset.json>]
#
# Produces:
#   packaging/dist/appimage/STANBEYOND-Spark-0.1.2-x86_64.AppImage
#   packaging/dist/appimage/preset.json   (resolved build preset)
#
# Tooling: appimagetool (downloaded once into
# packaging/tools/appimagetool-x86_64.AppImage if missing; the
# download is a build tool only and is never shipped inside the
# AppImage). The AppDir is assembled from the release binary, the
# MIT LICENSE, a desktop entry and an icon placeholder; appimagetool
# then packs it. No GPL tooling is linked into the artifact.
#
# Renderer: wgpu, Vulkan preferred wherever available (the host's
# mesa-vulkan drivers are used at run time); no DirectX on Linux.
#
# AppImage is a single self-contained file — no install step, no
# root needed to run it. Verify by running it under xvfb in this VM.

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

OUT="$ROOT/packaging/dist/appimage"
VERSION="0.1.2"
APPNAME="STANBEYOND-Spark"
mkdir -p "$OUT"

echo "== STANBEYOND Spark — AppImage ($PROFILE) =="
note_renderer
resolve_preset appimage "$OVERRIDE"

echo "building stanbeyond-engine for x86_64-unknown-linux-gnu ($PROFILE)..."
if [ "$PROFILE" = "release" ]; then
    CARGO_NET_OFFLINE="${CARGO_NET_OFFLINE:-true}" cargo build --release -p stanbeyond-engine
else
    CARGO_NET_OFFLINE="${CARGO_NET_OFFLINE:-true}" cargo build -p stanbeyond-engine
fi
BIN="$ROOT/target/$PROFILE/stanbeyond-engine"
[ -x "$BIN" ] || { echo "ERROR: binary missing: $BIN" >&2; exit 1; }

# --- appimagetool (build tool only, never shipped) ---
# This VM has no FUSE, so the appimagetool AppImage cannot mount
# itself; extract it once with --appimage-extract and run the
# extracted binary instead (standard no-FUSE workaround).
TOOLS_DIR="$ROOT/packaging/tools"
APPIMAGETOOL="$TOOLS_DIR/appimagetool-x86_64.AppImage"
APPIMAGETOOL_EXTRACTED="$TOOLS_DIR/appimagetool-squashfs-root"
if ! command -v appimagetool >/dev/null 2>&1 && [ ! -x "$APPIMAGETOOL_EXTRACTED/AppRun" ]; then
    if [ ! -x "$APPIMAGETOOL" ]; then
        echo "appimagetool not found — downloading the official release..."
        mkdir -p "$TOOLS_DIR"
        curl -fL -o "$APPIMAGETOOL" \
            "https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage"
        chmod +x "$APPIMAGETOOL"
    fi
    echo "extracting appimagetool (no FUSE in this VM)..."
    (cd "$TOOLS_DIR" && rm -rf squashfs-root && "$APPIMAGETOOL" --appimage-extract >/dev/null \
        && mv squashfs-root "$APPIMAGETOOL_EXTRACTED")
fi
if command -v appimagetool >/dev/null 2>&1; then
    APPIMAGETOOL_BIN="$(command -v appimagetool)"
else
    APPIMAGETOOL_BIN="$APPIMAGETOOL_EXTRACTED/AppRun"
fi
[ -x "$APPIMAGETOOL_BIN" ] || { echo "ERROR: appimagetool not usable: $APPIMAGETOOL_BIN" >&2; exit 1; }

# --- assemble the AppDir ---
APPDIR="$OUT/AppDir"
rm -rf "$APPDIR"
mkdir -p "$APPDIR/usr/bin" "$APPDIR/usr/share/doc/stanbeyond-spark"
cp "$BIN" "$APPDIR/usr/bin/stanbeyond-engine"
chmod 755 "$APPDIR/usr/bin/stanbeyond-engine"
cp "$ROOT/LICENSE" "$APPDIR/usr/share/doc/stanbeyond-spark/LICENSE"
cp "$OUT/preset.json" "$APPDIR/usr/share/doc/stanbeyond-spark/preset.json"
cat > "$APPDIR/stanbeyond-spark.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=STANBEYOND Spark
Comment=STANBEYOND Spark game engine (Rust + Lua + GPUI)
Exec=stanbeyond-engine
Icon=stanbeyond-spark
Terminal=false
Categories=Development;Game;
EOF
# Minimal 256x256 placeholder icon (solid square) — replaced by the
# real engine icon when one ships; AppImage requires an icon file.
python3 - "$APPDIR/stanbeyond-spark.png" <<'EOF'
import struct, sys, zlib
def chunk(t, data):
    c = t + data
    return struct.pack(">I", len(data)) + c + struct.pack(">I", zlib.crc32(c) & 0xffffffff)
w = h = 256
raw = b"".join(b"\x00" + b"\x1a\x2e\x4a" * w for _ in range(h))
png = b"\x89PNG\r\n\x1a\n"
png += chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
png += chunk(b"IDAT", zlib.compress(raw))
png += chunk(b"IEND", b"")
open(sys.argv[1], "wb").write(png)
EOF
ln -sf "usr/bin/stanbeyond-engine" "$APPDIR/AppRun"
# This VM runs with umask 0007, which leaves AppDir files at 0660
# and appimagetool refuses to pack those (other users could not read
# the AppImage). Make everything world-readable/executable first.
chmod -R a+rX "$APPDIR"
chmod a+rx "$APPDIR/AppRun"

# --- pack ---
APPIMAGE="$OUT/${APPNAME}-${VERSION}-x86_64.AppImage"
ARCH=x86_64 "$APPIMAGETOOL_BIN" "$APPDIR" "$APPIMAGE"

print_artifact "$APPIMAGE"
echo "done: $APPIMAGE"
echo "verify with: xvfb-run -a $APPIMAGE --help   (or just launch it)"
