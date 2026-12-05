# phone-test — One-Click Phone Test (Round 2, item 16)

Push the game to the Android phone over local Wi-Fi and play it
there, via `adb`. This crate is the driver + command construction;
`packaging/phone-test.sh` is the one-click shell wrapper and
`crates/phone-test/src/bin/phone_test.rs` is the CLI.

## One-time phone setup (do once, over USB)

```sh
adb tcpip 5555                 # phone starts listening on Wi-Fi :5555
adb connect <phone-ip>:5555    # e.g. adb connect 192.168.1.42:5555
```

After that the phone stays reachable over Wi-Fi until it reboots.
Find the phone's IP in Android Settings → About phone → Status, or
in the Wi-Fi network details.

## Flow

1. Build the APK with the **existing** Android packaging path —
   `packaging/android-apk.sh`. This crate does NOT reimplement the
   APK build; `PhoneTest::build_apk()` calls that script and reports
   `ApkScriptMissing` honestly if it has not landed yet.
2. `adb install -r <apk>` on the first ready device (or `--serial`).
3. `adb shell am start -n <package>/<activity>`.
4. Report success/failure with the exact adb output kept per step.

## API

```rust
let pt = PhoneTest::new(workspace_root);
match pt.status() {
    PhoneStatus::AdbMissing => /* "install Android platform-tools" */,
    PhoneStatus::NoDevice => /* "adb connect <phone-ip>:5555" */,
    PhoneStatus::Connected { devices } => /* ready to push */,
    PhoneStatus::DevicesNotReady { devices } => /* offline/unauthorized */,
}
let devices = pt.discover()?;                    // parses `adb devices -l`
pt.connect_wifi("192.168.1.42")?;               // adb connect <ip>:5555
let apk = pt.build_apk()?;                      // calls packaging/android-apk.sh
let report: PhoneTestReport = pt.install_and_launch(&apk, "com.stanbeyond.engine", phone_test::DEFAULT_ACTIVITY, None)?;
// report.success + report.steps[] (name, exact command, stdout, stderr) + report.summary
```

Pure command construction (no phone needed, asserted in tests):
`tcpip_command()`, `connect_command(ip)`, `install_command(serial,
apk)`, `launch_command(serial, package, activity)`, plus
`parse_adb_devices(output)`.

CLI:

```sh
cargo run -p phone-test -- status
cargo run -p phone-test -- connect 192.168.1.42
cargo run -p phone-test -- push game.apk com.stanbeyond.engine android.app.NativeActivity
cargo run -p phone-test -- full com.stanbeyond.engine android.app.NativeActivity --phone-ip 192.168.1.42
packaging/phone-test.sh [PACKAGE] [ACTIVITY] [PHONE_IP]
```

## Editor-UI seam (for the shell/editor worker)

- "Test on Phone" button → run `phone-test full` (or the script) and
  show `PhoneTestReport.summary` + per-step stdout/stderr verbatim.
- Phone picker dropdown → `PhoneTest::discover()` serials; pass the
  chosen serial as `--serial`.
- Pre-flight check → `PhoneTest::status()`; the three non-ready
  states each carry their own plain-language fix (install adb /
  connect the phone / authorise the phone).
- Package/activity defaults: `com.stanbeyond.engine` /
  `android.app.NativeActivity` (the manifest activity — see
  `phone_test::DEFAULT_ACTIVITY`; there is no
  `com.stanbeyond.engine.MainActivity` class).

## What is NOT here / honest status (2026-12-04, this VM)

- **`adb` IS installed in this VM** at `~/Android/Sdk/platform-tools/adb`
  (Android Debug Bridge 1.0.41 / 37.0.3-16887417, verified 2026-12-04)
  — it is just not on `PATH` in a fresh shell (`which adb` → not
  found). `packaging/phone-test.sh` adds the SDK platform-tools dir
  to `PATH` before checking for adb, so the scripted path works; the
  crate's PATH-based lookup still degrades to a clear `AdbNotFound`
  error ("install Android platform-tools") and `status()` returns
  `PhoneStatus::AdbMissing` in a fresh shell, while the explicit SDK
  path runs `adb version` and reports `NoDevice` with no phone
  connected (proven by test `real_sdk_adb_is_found_when_given_its_path`,
  not assumed). No real phone push has been run anywhere yet — that
  needs a real phone + adb + the APK build.
- `packaging/android-apk.sh` exists (9,853 bytes, landed after this
  crate was written): `build_apk()` calls it with `bash` and reports
  `ApkBuildFailed` with the script's stderr when it fails, or the
  APK path when it succeeds. `ApkScriptMissing` remains only as the
  honest error when the script is absent (covered by test
  `build_apk_reports_missing_script_honestly`); the install/launch
  path is fully built and tested against canned adb output.
- No USB path in this crate — Wi-Fi only, per the item spec (USB is
  only for the one-time `adb tcpip 5555` setup).
- Launch success = `am start` exited 0; the crate does not yet
  verify the app is actually in the foreground (the
  `foreground_probe_command` helper exists for that follow-up).

## Tests

`cargo test -p phone-test` — 6 tests: `adb devices` parsing against
canned output (Wi-Fi device + offline emulator, header-only, garbage
lines), exact install/launch/connect/tcpip command construction,
`status()` reports `AdbMissing` with a bogus adb path and in this VM,
`build_apk()` reports the missing script honestly, missing-APK
ordering. No real phone is needed for any test.
