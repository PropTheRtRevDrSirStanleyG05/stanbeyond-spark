#!/usr/bin/env bash
# STANBEYOND Spark — Android .APK (engine itself running on Android).
#
# Usage:
#   packaging/android-apk.sh [--debug] [--preset-override <preset.json>]
#
# Produces:
#   target/android-artifacts/app/build/outputs/apk/debug/app-debug.apk
#     (cargo-apk's conventional output; also copied to
#      packaging/dist/android/stanbeyond-spark-debug.apk)
#   packaging/dist/android/preset.json   (resolved build preset)
#
# Tooling: cargo-apk + Android NDK 26.3.11579264
# ($HOME/Android/Sdk/ndk/26.3.11579264). Requires the NDK env vars
# below; the cross-check only passes with CC/AR/LINKER pointing at
# aarch64-linux-android21-clang / llvm-ar.
#
# Android UI is FULL WGPU — no GPUI on Android (GPUI does not target
# Android). The APK builds the app with --no-default-features plus
# the app's `android-ui` feature (which forwards to the editor's
# `android-ui` feature and enables the `android_main` frame render
# in app/src/android.rs), so GPUI is never pulled in.
#
# Renderer: wgpu, Vulkan preferred wherever available on the device
# (GLES fallback where the device has no Vulkan); no DirectX.
#
# Verification needs a real Android device: `adb` IS installed in this
# VM at ~/Android/Sdk/platform-tools/adb (not on PATH by default),
# but no emulator is present, so install + launch is done by
# packaging/phone-test.sh on Stanley's phone.

set -euo pipefail
source "$(dirname "$0")/common.sh"

PROFILE="debug"   # cargo-apk defaults to debug; --release for a signed release build
OVERRIDE=""
while [ $# -gt 0 ]; do
    case "$1" in
        --debug) PROFILE="debug"; shift ;;
        --release) PROFILE="release"; shift ;;
        --preset-override) OVERRIDE="$2"; shift 2 ;;
        *) echo "usage: $0 [--debug|--release] [--preset-override <preset.json>]" >&2; exit 2 ;;
    esac
done

OUT="$ROOT/packaging/dist/android"
mkdir -p "$OUT"

need_cmd cargo-apk "cargo install cargo-apk"
need_cmd cargo-ndk "cargo install cargo-ndk"

# --- Android NDK environment (binding: the cross-check only passes
# with these exact vars) ---
export ANDROID_HOME="${ANDROID_HOME:-$HOME/Android/Sdk}"
export ANDROID_SDK_ROOT="$ANDROID_HOME"
# cargo-apk signs the debug APK with keytool + apksigner, both of
# which need Java (Ubuntu: sudo apt-get install
# openjdk-21-jre-headless). ndk-build finds keytool via PATH or
# $JAVA_HOME/bin/keytool.
if [ -z "${JAVA_HOME:-}" ]; then
    for _jvm in /usr/lib/jvm/java-21-openjdk-amd64 /usr/lib/jvm/default-java; do
        [ -x "$_jvm/bin/keytool" ] && export JAVA_HOME="$_jvm" && break
    done
    unset _jvm
fi
[ -n "${JAVA_HOME:-}" ] && export PATH="$JAVA_HOME/bin:$PATH"
NDK="${ANDROID_NDK_HOME:-$HOME/Android/Sdk/ndk/26.3.11579264}"
export ANDROID_NDK_HOME="$NDK"
export ANDROID_NDK_ROOT="$NDK"
NDK_BIN="$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin"
export CC_aarch64_linux_android="$NDK_BIN/aarch64-linux-android21-clang"
export CXX_aarch64_linux_android="$NDK_BIN/aarch64-linux-android21-clang++"
export AR_aarch64_linux_android="$NDK_BIN/llvm-ar"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$NDK_BIN/aarch64-linux-android21-clang"
export TARGET_CC="$CC_aarch64_linux_android"
export TARGET_AR="$AR_aarch64_linux_android"
[ -x "$CC_aarch64_linux_android" ] || { echo "ERROR: NDK clang missing: $CC_aarch64_linux_android" >&2; exit 1; }
[ -x "$AR_aarch64_linux_android" ] || { echo "ERROR: NDK llvm-ar missing: $AR_aarch64_linux_android" >&2; exit 1; }

# --- Release signing keystore (release only) ---
# cargo-apk signs release builds with the keystore from
# CARGO_APK_RELEASE_KEYSTORE + CARGO_APK_RELEASE_KEYSTORE_PASSWORD
# (or [package.metadata.android.signing.release] in app/Cargo.toml).
# Default to the project's release-signing dir, which lives OUTSIDE
# the repo tree (~/workspace/spark-release-signing/) so it can never
# be swept into a snapshot push. A different keystore can be supplied
# through the same env vars. The password is read from the file at
# build time — it is NEVER written into this script or the repo.
if [ "$PROFILE" = "release" ]; then
    SIGNING_DIR="${SPARK_SIGNING_DIR:-$HOME/workspace/spark-release-signing}"
    if [ -z "${CARGO_APK_RELEASE_KEYSTORE:-}" ] && [ -f "$SIGNING_DIR/spark-release.keystore" ]; then
        export CARGO_APK_RELEASE_KEYSTORE="$SIGNING_DIR/spark-release.keystore"
    fi
    if [ -z "${CARGO_APK_RELEASE_KEYSTORE_PASSWORD:-}" ] && [ -f "$SIGNING_DIR/KEYSTORE-PASSWORDS.txt" ]; then
        export CARGO_APK_RELEASE_KEYSTORE_PASSWORD="$(sed -n 's/^store_password: //p' "$SIGNING_DIR/KEYSTORE-PASSWORDS.txt" | head -n 1)"
    fi
    if [ -z "${CARGO_APK_RELEASE_KEYSTORE:-}" ] || [ -z "${CARGO_APK_RELEASE_KEYSTORE_PASSWORD:-}" ]; then
        echo "ERROR: release build needs a keystore: set CARGO_APK_RELEASE_KEYSTORE + CARGO_APK_RELEASE_KEYSTORE_PASSWORD, or place spark-release.keystore + KEYSTORE-PASSWORDS.txt in \$SPARK_SIGNING_DIR (default ~/workspace/spark-release-signing/)" >&2
        exit 1
    fi
fi

echo "== STANBEYOND Spark — Android .APK ($PROFILE) =="
note_renderer
resolve_preset apk "$OVERRIDE"

echo "building APK for aarch64-linux-android ($PROFILE, no GPUI — full wgpu UI)..."
# --lib: build only the library artifact. Without it cargo-apk also
# builds the [[bin]] and then panics ("Bin is not compatible with
# Cdylib", cargo-apk 0.10.0) after the APK is already signed.
APK_ARGS=(apk build -p stanbeyond-engine --lib --target aarch64-linux-android \
    --no-default-features --features android-ui)
[ "$PROFILE" = "release" ] && APK_ARGS+=(--release)
# cargo-apk's conventional outputs (see crates/phone-test build_apk).
# The APK file is named after the LIB (underscores), not the bin:
# target/debug/apk/stanbeyond_engine.apk.
CANDIDATES=(
    "$ROOT/target/$PROFILE/apk/stanbeyond_engine.apk"
    "$ROOT/target/$PROFILE/apk/stanbeyond-game-engine.apk"
    "$ROOT/target/android-artifacts/app/build/outputs/apk/$PROFILE/app-$PROFILE.apk"
    "$ROOT/target/debug/apk/stanbeyond_engine.apk"
    "$ROOT/target/debug/apk/stanbeyond-game-engine.apk"
)
# Remove any stale APK first, so a failed build can never be
# mistaken for a fresh one by the candidate search below.
rm -f "${CANDIDATES[@]}"
# cargo-apk signs the APK in place; on this VM's btrfs volume that
# in-place rewrite of the ~500 MB APK fails with "No space left on
# device" even with 60 GB free (2026-11-28: fresh-file writes work
# fine in the same directory, and `apksigner sign --out` succeeds).
# Tolerate that failure: the aligned-but-unsigned APK is still
# produced, and the fallback below signs it via --out. A genuine
# build failure (no APK produced) still errors out via the
# candidate search.
set +e
CARGO_NET_OFFLINE="${CARGO_NET_OFFLINE:-true}" cargo "${APK_ARGS[@]}"
CARGO_APK_STATUS=$?
set -e
[ "$CARGO_APK_STATUS" -eq 0 ] || echo "warning: cargo-apk exited $CARGO_APK_STATUS (continuing: the APK may still have been produced unsigned — see the sign fallback below)" >&2

APK=""
for c in "${CANDIDATES[@]}"; do
    if [ -f "$c" ]; then APK="$c"; break; fi
done
[ -n "$APK" ] || { echo "ERROR: no APK produced at any conventional path (cargo-apk status $CARGO_APK_STATUS)" >&2; exit 1; }

# In-place-sign fallback: if the APK does not verify, sign it to a
# fresh file and move it into place. cargo-apk's in-place apksigner
# call fails on this VM's btrfs volume ("No space left on device"
# on a ~500 MB rewrite even with free space); --out writes succeed.
# Debug uses the debug keystore; release uses the release keystore
# (CARGO_APK_RELEASE_KEYSTORE[_PASSWORD], defaulted above) and a
# failed release sign is a hard error.
APKSIGNER="$(ls -d "$ANDROID_HOME"/build-tools/*/apksigner 2>/dev/null | sort -V | tail -n 1 || true)"
if [ -z "${APKSIGNER:-}" ] || [ ! -x "$APKSIGNER" ]; then
    echo "warning: apksigner not found under \$ANDROID_HOME/build-tools — cannot verify/sign the APK" >&2
elif ! "$APKSIGNER" verify "$APK" >/dev/null 2>&1; then
    echo "APK did not verify (cargo-apk's in-place sign failed) — signing via apksigner --out..."
    SIGNED_TMP="${APK%.apk}-signed.apk"
    if [ "$PROFILE" = "debug" ]; then
        "$APKSIGNER" sign --ks "$HOME/.android/debug.keystore" --ks-pass pass:android --out "$SIGNED_TMP" "$APK"
    else
        "$APKSIGNER" sign --ks "$CARGO_APK_RELEASE_KEYSTORE" --ks-pass "pass:$CARGO_APK_RELEASE_KEYSTORE_PASSWORD" --out "$SIGNED_TMP" "$APK"
    fi
    mv "$SIGNED_TMP" "$APK"
    "$APKSIGNER" verify "$APK" || { echo "ERROR: APK still does not verify after --out signing" >&2; exit 1; }
    echo "signed via --out fallback (cargo-apk status was $CARGO_APK_STATUS)"
fi
cp "$APK" "$OUT/stanbeyond-spark-$PROFILE.apk"
# Final verification of the shipped file (both profiles): it must
# verify, and a release APK must not be debuggable.
if [ -z "${APKSIGNER:-}" ] || [ ! -x "$APKSIGNER" ]; then
    echo "ERROR: apksigner not found — cannot verify the shipped APK, refusing to ship it unverified" >&2; exit 1
fi
"$APKSIGNER" verify "$OUT/stanbeyond-spark-$PROFILE.apk" || { echo "ERROR: shipped APK does not verify: $OUT/stanbeyond-spark-$PROFILE.apk" >&2; exit 1; }
if [ "$PROFILE" = "release" ]; then
    AAPT2="$(ls -d "$ANDROID_HOME"/build-tools/*/aapt2 2>/dev/null | sort -V | tail -n 1 || true)"
    if [ -n "${AAPT2:-}" ] && [ -x "$AAPT2" ]; then
        "$AAPT2" dump badging "$OUT/stanbeyond-spark-$PROFILE.apk" | grep -q "application-debuggable" && { echo "ERROR: release APK is debuggable" >&2; exit 1; }
        echo "verified: release APK is not debuggable"
    else
        echo "warning: aapt2 not found — debuggable check skipped (verify on device)" >&2
    fi
fi
print_artifact "$OUT/stanbeyond-spark-$PROFILE.apk"
echo "done: $OUT/stanbeyond-spark-$PROFILE.apk"
echo "install/launch needs a real device: packaging/phone-test.sh"
echo "(adb ships in the SDK at \$ANDROID_HOME/platform-tools/adb but is not on PATH in this VM)"
