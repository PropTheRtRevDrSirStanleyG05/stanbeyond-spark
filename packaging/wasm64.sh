#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
TARGET="wasm64-unknown-unknown"

if ! rustup component list --installed | grep -qx 'rust-src'; then
    echo "wasm64 build requires the rust-src component (rustup component add rust-src)." >&2
    exit 1
fi

CFG="$(rustc --print cfg --target "$TARGET")"
if ! grep -Fqx 'target_arch="wasm64"' <<<"$CFG" || ! grep -Fqx 'target_pointer_width="64"' <<<"$CFG"; then
    echo "The active Rust toolchain does not recognize $TARGET as a 64-bit wasm target." >&2
    exit 1
fi

# This target currently has no prebuilt rust-std component. Build std from
# rust-src. RUSTC_BOOTSTRAP is used only to enable Cargo's -Z build-std path.
RUSTC_BOOTSTRAP="${RUSTC_BOOTSTRAP:-1}" \
    cargo -Z build-std=std,panic_abort build \
        --locked --release --no-default-features --lib \
        --package stanbeyond-engine --target "$TARGET"

ARTIFACT="$ROOT/target/$TARGET/release/stanbeyond_engine.wasm"
if [[ ! -s "$ARTIFACT" ]]; then
    echo "Build succeeded but expected raw module is missing: $ARTIFACT" >&2
    exit 1
fi
python3 - "$ARTIFACT" <<'PY'
from pathlib import Path
import sys

path = Path(sys.argv[1])
data = path.read_bytes()
if data[:8] != b"\0asm\x01\0\0\0":
    raise SystemExit("output is not a WebAssembly v1 module")

def uleb(buf, pos):
    value = shift = 0
    while True:
        byte = buf[pos]
        pos += 1
        value |= (byte & 0x7F) << shift
        if byte < 0x80:
            return value, pos
        shift += 7

sections = {}
pos = 8
while pos < len(data):
    section_id = data[pos]
    size, pos = uleb(data, pos + 1)
    sections[section_id] = data[pos : pos + size]
    pos += size

memories = []
section = sections.get(5, b"")
pos = 0
if section:
    count, pos = uleb(section, pos)
    for _ in range(count):
        flags, pos = uleb(section, pos)
        _, pos = uleb(section, pos)
        if flags & 1:
            _, pos = uleb(section, pos)
        memories.append(bool(flags & 4))

exports = set()
section = sections.get(7, b"")
pos = 0
if section:
    count, pos = uleb(section, pos)
    for _ in range(count):
        length, pos = uleb(section, pos)
        exports.add(section[pos : pos + length].decode("utf-8"))
        pos += length + 1  # name bytes + external kind
        _, pos = uleb(section, pos)  # export index

required = {
    "stanbeyond_mem64_abi_version",
    "stanbeyond_mem64_pointer_bits",
    "stanbeyond_mem64_alloc",
    "stanbeyond_mem64_free",
    "stanbeyond_mem64_step_scene_json",
}
if not memories or not all(memories):
    raise SystemExit("linked module does not declare memory64 memory")
missing = required - exports
if missing:
    raise SystemExit(f"linked module is missing wasm64 ABI exports: {sorted(missing)}")
print(f"verified memory64 module ({len(data)} bytes) and {len(required)} ABI exports")
PY
file "$ARTIFACT"
echo "wasm64 raw engine module: $ARTIFACT"
