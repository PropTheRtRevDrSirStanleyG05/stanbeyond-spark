#!/usr/bin/env bash
# One-click phone test — push the game to the Android phone over local
# Wi-Fi and play it there.
#
# Usage:
#   packaging/phone-test.sh [PACKAGE] [ACTIVITY] [PHONE_IP]
#
# Defaults: PACKAGE=com.stanbeyond.engine
#            ACTIVITY=android.app.NativeActivity (the manifest
#            activity — there is no com.stanbeyond.engine.MainActivity)
#            PHONE_IP: if given, `adb connect <ip>:5555` first; if
#            omitted, the phone must already be connected (USB or an
#            earlier `adb connect`).
#
# One-time phone setup (do once, over USB):
#   adb tcpip 5555          # phone starts listening on Wi-Fi port 5555
#   adb connect <phone-ip>:5555
# After that the phone stays reachable over Wi-Fi until it reboots.
#
# What this script does:
#   1. Checks `adb` exists (else: install Android platform-tools).
#   2. Builds the phone-test CLI from the workspace (requires the
#      workspace-members snippet in ROUND2-CORE-WORKSPACE-NOTE.md to
#      have been applied to the root Cargo.toml first).
#   3. Runs `phone-test full`, which builds the APK via
#      packaging/android-apk.sh (existing Android packaging path —
#      this script does NOT build the APK itself), then installs +
#      launches it and reports success/failure with exact adb output.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PACKAGE="${1:-com.stanbeyond.engine}"
ACTIVITY="${2:-android.app.NativeActivity}"
PHONE_IP="${3:-}"

export PATH="$HOME/.cargo/bin:$PATH"

# `adb` lives in the Android SDK platform-tools dir, which is NOT on
# PATH in a fresh shell — add it before checking for adb, or step 1
# fails even though adb is installed. $ANDROID_HOME /
# $ANDROID_SDK_ROOT win when set; otherwise the default SDK location.
for _sdk in "${ANDROID_HOME:-$HOME/Android/Sdk}" "${ANDROID_SDK_ROOT:-$HOME/Android/Sdk}"; do
    if [ -n "$_sdk" ] && [ -d "$_sdk/platform-tools" ]; then
        case ":$PATH:" in
            *":$_sdk/platform-tools:"*) ;;
            *) PATH="$_sdk/platform-tools:$PATH" ;;
        esac
    fi
done
unset _sdk

if ! command -v adb >/dev/null 2>&1; then
    echo "adb not found — install Android platform-tools (https://developer.android.com/tools/adb) and put adb on PATH (or set ANDROID_HOME to your SDK)" >&2
    exit 1
fi

cargo build -q -p phone-test --manifest-path "$ROOT/Cargo.toml"

ARGS=(full "$PACKAGE" "$ACTIVITY")
[ -n "$PHONE_IP" ] && ARGS+=(--phone-ip "$PHONE_IP")

exec "$ROOT/target/debug/phone_test" "${ARGS[@]}"
