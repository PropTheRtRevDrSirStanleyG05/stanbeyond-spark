#!/usr/bin/env bash
# STANBEYOND Spark — Linux .deb package (x86_64, Debian/Ubuntu).
#
# Usage:
#   packaging/debian.sh [--debug] [--preset-override <preset.json>]
#
# Produces:
#   packaging/dist/debian/stanbeyond-spark_0.1.1_amd64.deb
#   packaging/dist/debian/preset.json   (resolved build preset)
#
# Tooling: cargo-deb when available; otherwise a manual dpkg-deb
# package of the release binary (same contents, same control fields).
# dpkg-deb is only a packaging tool — it is not linked into, shipped
# in, or installed by the .deb, so no GPL code reaches the artifact.
# The .deb itself contains only the MIT-licensed engine binary, the
# MIT LICENSE file and a desktop entry.
#
# Renderer: wgpu, Vulkan preferred wherever available (mesa-vulkan
# drivers are a runtime dependency); no DirectX path on Linux.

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

OUT="$ROOT/packaging/dist/debian"
PKGNAME="stanbeyond-spark"
VERSION="0.1.1"
ARCH="amd64"
mkdir -p "$OUT"

echo "== STANBEYOND Spark — Linux .deb ($PROFILE) =="
note_renderer
resolve_preset deb "$OVERRIDE"

echo "building stanbeyond-engine for x86_64-unknown-linux-gnu ($PROFILE)..."
if [ "$PROFILE" = "release" ]; then
    CARGO_NET_OFFLINE="${CARGO_NET_OFFLINE:-true}" cargo build --release -p stanbeyond-engine
else
    CARGO_NET_OFFLINE="${CARGO_NET_OFFLINE:-true}" cargo build -p stanbeyond-engine
fi
BIN="$ROOT/target/$PROFILE/stanbeyond-engine"
[ -x "$BIN" ] || { echo "ERROR: binary missing: $BIN" >&2; exit 1; }

DEB="$OUT/${PKGNAME}_${VERSION}_${ARCH}.deb"

if command -v cargo-deb >/dev/null 2>&1; then
    echo "packaging with cargo-deb..."
    # cargo-deb reads [package.metadata.deb] from app/Cargo.toml when
    # present; without it, these flags set the package fields.
    CARGO_NET_OFFLINE="${CARGO_NET_OFFLINE:-true}" cargo deb \
        --manifest-path "$ROOT/app/Cargo.toml" \
        --profile "$PROFILE" \
        --output "$DEB" \
        2>&1 | tee "$OUT/cargo-deb.log" || true
    # cargo-deb older/newer flag drift is common; fall through to the
    # manual path if it did not produce the file.
fi

if [ ! -f "$DEB" ]; then
    echo "packaging with dpkg-deb (manual layout)..."
    STAGE="$OUT/stage"
    rm -rf "$STAGE"
    mkdir -p "$STAGE/DEBIAN" "$STAGE/usr/bin" "$STAGE/usr/share/doc/$PKGNAME" \
             "$STAGE/usr/share/applications"
    cp "$BIN" "$STAGE/usr/bin/stanbeyond-engine"
    chmod 755 "$STAGE/usr/bin/stanbeyond-engine"
    cp "$ROOT/LICENSE" "$STAGE/usr/share/doc/$PKGNAME/copyright"
    cat > "$STAGE/usr/share/applications/stanbeyond-spark.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=STANBEYOND Spark
Comment=STANBEYOND Spark game engine (Rust + Lua + GPUI)
Exec=/usr/bin/stanbeyond-engine
Icon=stanbeyond-spark
Terminal=false
Categories=Development;Game;
EOF
    INSTALLED_SIZE="$(du -sk "$STAGE/usr" | cut -f1)"
    cat > "$STAGE/DEBIAN/control" <<EOF
Package: $PKGNAME
Version: $VERSION
Section: devel
Priority: optional
Architecture: $ARCH
Maintainer: STANBEYOND <stanbeyond@example.invalid>
Depends: libxkbcommon-x11-0, mesa-vulkan-drivers, libgl1
Installed-Size: $INSTALLED_SIZE
Description: STANBEYOND Spark game engine
 STANBEYOND Spark is a Rust + Lua + GPUI 2D/3D game engine.
 This package installs the desktop editor (GPUI shell, wgpu
 renderer — Vulkan preferred, no DirectX on Linux).
License: MIT
EOF
    dpkg-deb --build "$STAGE" "$DEB"
    rm -rf "$STAGE"
fi

print_artifact "$DEB"
echo "package contents:"
dpkg-deb --contents "$DEB"
echo "done: $DEB"
