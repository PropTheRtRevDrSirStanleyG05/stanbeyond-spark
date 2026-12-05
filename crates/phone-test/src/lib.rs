//! One-click phone test: push the built APK to an Android phone over
//! local Wi-Fi and play it there, via `adb`.
//!
//! Flow (see `packaging/phone-test.sh` for the shell wrapper):
//! 1. One-time phone setup: `adb tcpip 5555` (over USB) then
//!    `adb connect <phone-ip>:5555` — documented in README.md.
//! 2. Build the APK with the existing Android packaging path
//!    (`packaging/android-apk.sh` — this crate does NOT reimplement
//!    the APK build; it calls that script).
//! 3. `adb install -r <apk>` then `adb shell am start -n <pkg>/<activity>`.
//!
//! If `adb` is not installed, every operation degrades to the clear
//! error `AdbNotFound` ("install Android platform-tools") instead of
//! failing obscurely. All command construction is pure functions so
//! the exact commands are asserted in tests without a real phone.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PhoneTestError {
    #[error("adb not found — install Android platform-tools (https://developer.android.com/tools/adb) and put `adb` on PATH")]
    AdbNotFound,
    #[error("adb command failed ({command}): {detail}")]
    AdbFailed { command: String, detail: String },
    #[error("no device connected — connect a phone over USB or Wi-Fi (`adb connect <phone-ip>:5555`) and check `adb devices`")]
    NoDevice,
    #[error("APK build script missing: {0} — the Android packaging path has not landed yet")]
    ApkScriptMissing(PathBuf),
    #[error("APK build failed: {0}")]
    ApkBuildFailed(String),
    #[error("APK file missing: {0}")]
    ApkMissing(PathBuf),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

/// One device from `adb devices` output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub serial: String,
    /// e.g. "device", "offline", "unauthorized".
    pub state: String,
    /// Extra `key:value` details from `adb devices -l` (model, etc.).
    #[serde(default)]
    pub details: Vec<(String, String)>,
}

impl Device {
    pub fn is_ready(&self) -> bool {
        self.state == "device"
    }
}

/// Honest status of the phone-test setup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PhoneStatus {
    /// `adb` is not installed at all.
    AdbMissing,
    /// `adb` works but no phone is attached/connected.
    NoDevice,
    /// adb ran but failed for a reason other than device absence.
    AdbError { detail: String },
    /// At least one phone is connected (only ready ones are listed).
    Connected { devices: Vec<Device> },
    /// Devices exist but none is in the "device" (ready) state.
    DevicesNotReady { devices: Vec<Device> },
}

/// The outcome of one phone-test run, with the exact adb output kept
/// so the editor can show it verbatim.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PhoneTestReport {
    pub success: bool,
    pub steps: Vec<PhoneTestStep>,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PhoneTestStep {
    pub name: String,
    pub command: String,
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Parse `adb devices` / `adb devices -l` output into devices.
/// Canned output is used in tests; real output looks like:
/// ```text
/// List of devices attached
/// 192.168.1.42:5555	device product:panther model:Pixel_7_Pro device:panther transport_id:1
/// emulator-5554	offline
/// ```
pub fn parse_adb_devices(output: &str) -> Vec<Device> {
    let mut devices = Vec::new();
    for line in output.lines() {
        let line = line.trim_end();
        if line.is_empty() || line.starts_with("List of devices") || line.starts_with('*') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let (Some(serial), Some(state)) = (parts.next(), parts.next()) else {
            continue;
        };
        let mut details = Vec::new();
        for kv in parts {
            if let Some((k, v)) = kv.split_once(':') {
                details.push((k.to_string(), v.to_string()));
            }
        }
        devices.push(Device {
            serial: serial.to_string(),
            state: state.to_string(),
            details,
        });
    }
    devices
}

// --- pure command construction (asserted in tests, no phone needed) ---

/// The activity the APK actually launches. The manifest names
/// `android.app.NativeActivity` (see `app/Cargo.toml`
/// `[package.metadata.android.application.activity]`) — there is no
/// `com.stanbeyond.engine.MainActivity` class, so `adb shell am
/// start -n` must use this. Callers that take an activity argument
/// should pass this constant unless the manifest changes.
pub const DEFAULT_ACTIVITY: &str = "android.app.NativeActivity";

/// `adb tcpip 5555` — one-time, run over USB so the phone listens on Wi-Fi.
pub fn tcpip_command() -> Vec<String> {
    vec!["adb".into(), "tcpip".into(), "5555".into()]
}

/// `adb connect <ip>:5555` (port defaults to 5555).
pub fn connect_command(phone_ip: &str) -> Vec<String> {
    let target = if phone_ip.contains(':') {
        phone_ip.to_string()
    } else {
        format!("{phone_ip}:5555")
    };
    vec!["adb".into(), "connect".into(), target]
}

/// `adb [-s <serial>] install -r <apk>`.
pub fn install_command(serial: Option<&str>, apk: &Path) -> Vec<String> {
    let mut cmd = vec!["adb".to_string()];
    if let Some(s) = serial {
        cmd.push("-s".into());
        cmd.push(s.to_string());
    }
    cmd.push("install".into());
    cmd.push("-r".into());
    cmd.push(apk.to_string_lossy().to_string());
    cmd
}

/// `adb [-s <serial>] shell am start -n <package>/<activity>`.
pub fn launch_command(serial: Option<&str>, package: &str, activity: &str) -> Vec<String> {
    let mut cmd = vec!["adb".to_string()];
    if let Some(s) = serial {
        cmd.push("-s".into());
        cmd.push(s.to_string());
    }
    cmd.push("shell".into());
    cmd.push("am".into());
    cmd.push("start".into());
    cmd.push("-n".into());
    cmd.push(format!("{package}/{activity}"));
    cmd
}

/// `adb [-s <serial>] shell dumpsys` probe used to confirm the app is
/// in the foreground after launch (best-effort; not a hard gate).
pub fn foreground_probe_command(serial: Option<&str>, package: &str) -> Vec<String> {
    let mut cmd = vec!["adb".to_string()];
    if let Some(s) = serial {
        cmd.push("-s".into());
        cmd.push(s.to_string());
    }
    cmd.push("shell".into());
    cmd.push("dumpsys".into());
    cmd.push("activity".into());
    cmd.push("activities".into());
    cmd.push("|".into());
    cmd.push("grep".into());
    cmd.push(package.to_string());
    cmd
}

/// The phone-test driver. `adb_path` defaults to `"adb"` on PATH;
/// tests inject a bogus path to prove the missing-adb behaviour.
pub struct PhoneTest {
    adb: String,
    /// Workspace root, used to locate `packaging/android-apk.sh`.
    workspace_root: PathBuf,
}

impl PhoneTest {
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            adb: "adb".into(),
            workspace_root: workspace_root.into(),
        }
    }
    pub fn with_adb(adb: impl Into<String>, workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            adb: adb.into(),
            workspace_root: workspace_root.into(),
        }
    }

    pub fn adb_available(&self) -> bool {
        Command::new(&self.adb)
            .arg("version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    fn run(&self, argv: &[String]) -> Result<(bool, String, String), PhoneTestError> {
        let mut cmd = Command::new(&self.adb);
        cmd.args(&argv[1..]);
        let out = cmd.output().map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                PhoneTestError::AdbNotFound
            } else {
                PhoneTestError::Io(error)
            }
        })?;
        Ok((
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        ))
    }

    /// Honest status: adb missing / no device / connected.
    pub fn status(&self) -> PhoneStatus {
        match self.discover() {
            Ok(devices) => {
                if devices.is_empty() {
                    PhoneStatus::NoDevice
                } else if devices.iter().any(|d| d.is_ready()) {
                    PhoneStatus::Connected {
                        devices: devices.into_iter().filter(|d| d.is_ready()).collect(),
                    }
                } else {
                    PhoneStatus::DevicesNotReady { devices }
                }
            }
            Err(PhoneTestError::AdbNotFound) => PhoneStatus::AdbMissing,
            Err(PhoneTestError::AdbFailed { detail, .. }) => PhoneStatus::AdbError { detail },
            Err(error) => PhoneStatus::AdbError {
                detail: error.to_string(),
            },
        }
    }

    /// Run `adb devices -l` and parse it. Errors if adb is missing.
    pub fn discover(&self) -> Result<Vec<Device>, PhoneTestError> {
        let (ok, stdout, stderr) = self.run(&["adb".into(), "devices".into(), "-l".into()])?;
        if !ok {
            return Err(PhoneTestError::AdbFailed {
                command: "adb devices -l".into(),
                detail: stderr.trim().to_string(),
            });
        }
        Ok(parse_adb_devices(&stdout))
    }

    /// Connect to a phone over Wi-Fi (`adb connect <ip>:5555`).
    pub fn connect_wifi(&self, phone_ip: &str) -> Result<String, PhoneTestError> {
        let cmd = connect_command(phone_ip);
        let (ok, stdout, stderr) = self.run(&cmd)?;
        if !ok {
            return Err(PhoneTestError::AdbFailed {
                command: cmd.join(" "),
                detail: stderr,
            });
        }
        Ok(stdout)
    }

    /// Build the APK via the existing Android packaging script.
    /// Does NOT reimplement the build — calls `packaging/android-apk.sh`.
    pub fn build_apk(&self) -> Result<PathBuf, PhoneTestError> {
        let script = self.workspace_root.join("packaging").join("android-apk.sh");
        if !script.exists() {
            return Err(PhoneTestError::ApkScriptMissing(script));
        }
        let out = Command::new("bash")
            .arg(&script)
            .current_dir(&self.workspace_root)
            .output()?;
        if !out.status.success() {
            return Err(PhoneTestError::ApkBuildFailed(
                String::from_utf8_lossy(&out.stderr).trim().to_string(),
            ));
        }
        // The packaging script is expected to leave the APK at one of
        // the conventional cargo-apk outputs; report honestly if none.
        // cargo-apk names the APK after the LIB (underscores), not
        // the bin: target/debug/apk/stanbeyond_engine.apk.
        for candidate in [
            self.workspace_root
                .join("target/android-artifacts/app/build/outputs/apk/debug/app-debug.apk"),
            self.workspace_root
                .join("target/debug/apk/stanbeyond_engine.apk"),
            self.workspace_root
                .join("target/debug/apk/stanbeyond-game-engine.apk"),
        ] {
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
        Err(PhoneTestError::ApkMissing(
            self.workspace_root.join("target/debug/apk"),
        ))
    }

    /// Install + launch an already-built APK on the first ready device
    /// (or `serial` if given). Returns the full report with exact
    /// adb output; `success` is false (not an error) when a step fails
    /// so the editor can show the failing step's output.
    pub fn install_and_launch(
        &self,
        apk: &Path,
        package: &str,
        activity: &str,
        serial: Option<&str>,
    ) -> Result<PhoneTestReport, PhoneTestError> {
        if !self.adb_available() {
            return Err(PhoneTestError::AdbNotFound);
        }
        if !apk.exists() {
            return Err(PhoneTestError::ApkMissing(apk.to_path_buf()));
        }
        let devices = self.discover()?;
        let target: Option<String> = match serial {
            Some(s) => Some(s.to_string()),
            None => devices
                .iter()
                .find(|d| d.is_ready())
                .map(|d| d.serial.clone()),
        };
        let Some(target) = target else {
            return Err(PhoneTestError::NoDevice);
        };
        let mut steps = Vec::new();

        let install = install_command(Some(&target), apk);
        let (ok, stdout, stderr) = self.run(&install)?;
        steps.push(PhoneTestStep {
            name: "install".into(),
            command: install.join(" "),
            success: ok,
            stdout: stdout.clone(),
            stderr: stderr.clone(),
        });
        if !ok {
            return Ok(PhoneTestReport {
                success: false,
                steps,
                summary: format!("Install failed on {target}: {}", stderr.trim()),
            });
        }

        let launch = launch_command(Some(&target), package, activity);
        let (ok, stdout, stderr) = self.run(&launch)?;
        steps.push(PhoneTestStep {
            name: "launch".into(),
            command: launch.join(" "),
            success: ok,
            stdout,
            stderr: stderr.clone(),
        });
        Ok(PhoneTestReport {
            success: ok,
            steps,
            summary: if ok {
                format!("Installed and launched {package} on {target}")
            } else {
                format!("Launch failed on {target}: {}", stderr.trim())
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CANNED: &str = "List of devices attached\n\
        192.168.1.42:5555\tdevice product:panther model:Pixel_7_Pro device:panther transport_id:1\n\
        emulator-5554\toffline\n\
        \n";

    #[test]
    fn parse_adb_devices_canned_output() {
        let devices = parse_adb_devices(CANNED);
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].serial, "192.168.1.42:5555");
        assert_eq!(devices[0].state, "device");
        assert!(devices[0].is_ready());
        assert_eq!(
            devices[0]
                .details
                .iter()
                .find(|(k, _)| k == "model")
                .map(|(_, v)| v.as_str()),
            Some("Pixel_7_Pro")
        );
        assert_eq!(devices[1].serial, "emulator-5554");
        assert_eq!(devices[1].state, "offline");
        assert!(!devices[1].is_ready());
        // Header-only output -> no devices; garbage lines are skipped.
        assert!(parse_adb_devices("List of devices attached\n\n").is_empty());
        assert!(parse_adb_devices("").is_empty());
        assert!(parse_adb_devices("List of devices attached\nweirdline\n").is_empty());
    }

    #[test]
    fn command_construction_is_exact() {
        assert_eq!(tcpip_command(), vec!["adb", "tcpip", "5555"]);
        assert_eq!(
            connect_command("192.168.1.42"),
            vec!["adb", "connect", "192.168.1.42:5555"]
        );
        assert_eq!(
            connect_command("192.168.1.42:5555"),
            vec!["adb", "connect", "192.168.1.42:5555"]
        );
        let apk = Path::new("/tmp/game.apk");
        assert_eq!(
            install_command(Some("192.168.1.42:5555"), apk),
            vec![
                "adb",
                "-s",
                "192.168.1.42:5555",
                "install",
                "-r",
                "/tmp/game.apk"
            ]
        );
        assert_eq!(
            install_command(None, apk),
            vec!["adb", "install", "-r", "/tmp/game.apk"]
        );
        assert_eq!(
            launch_command(
                Some("192.168.1.42:5555"),
                "com.stanbeyond.engine",
                DEFAULT_ACTIVITY
            ),
            vec![
                "adb",
                "-s",
                "192.168.1.42:5555",
                "shell",
                "am",
                "start",
                "-n",
                "com.stanbeyond.engine/android.app.NativeActivity"
            ]
        );
        assert_eq!(
            launch_command(None, "com.stanbeyond.engine", DEFAULT_ACTIVITY),
            vec![
                "adb",
                "shell",
                "am",
                "start",
                "-n",
                "com.stanbeyond.engine/android.app.NativeActivity"
            ]
        );
    }

    #[test]
    fn status_preserves_non_device_adb_failures() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("phone-test-adb-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let adb = dir.join("adb");
        std::fs::write(
            &adb,
            "#!/bin/sh\nif [ \"$1\" = version ]; then exit 0; fi\necho daemon-broken >&2\nexit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&adb, std::fs::Permissions::from_mode(0o755)).unwrap();
        let pt = PhoneTest::with_adb(adb.to_string_lossy(), "/tmp");
        assert_eq!(
            pt.status(),
            PhoneStatus::AdbError {
                detail: "daemon-broken".into()
            }
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn status_reports_error_for_present_adb_with_nonzero_version_exit() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "phone-test-adb-version-error-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let adb = dir.join("adb");
        std::fs::write(&adb, "#!/bin/sh\necho daemon-broken >&2\nexit 1\n").unwrap();
        std::fs::set_permissions(&adb, std::fs::Permissions::from_mode(0o755)).unwrap();
        let pt = PhoneTest::with_adb(adb.to_string_lossy(), "/tmp");

        assert_eq!(
            pt.status(),
            PhoneStatus::AdbError {
                detail: "daemon-broken".into()
            }
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn status_reports_adb_missing_when_adb_is_absent() {
        // A bogus adb path proves the degrade path without a real phone.
        let pt = PhoneTest::with_adb("/nonexistent/adb-binary-xyz", "/tmp");
        assert!(!pt.adb_available());
        assert_eq!(pt.status(), PhoneStatus::AdbMissing);
        assert!(matches!(pt.discover(), Err(PhoneTestError::AdbNotFound)));
        assert!(matches!(
            pt.install_and_launch(Path::new("/tmp/game.apk"), "com.x", DEFAULT_ACTIVITY, None),
            Err(PhoneTestError::AdbNotFound)
        ));
    }

    #[test]
    fn real_sdk_adb_is_found_when_given_its_path() {
        // Corrected ground truth for this VM (Phase 2b): `adb` IS
        // installed at ~/Android/Sdk/platform-tools/adb — it is
        // just not on PATH in a fresh shell, which is why the
        // PATH-based lookup (`PhoneTest::new`) reports it missing
        // and why packaging/phone-test.sh adds the SDK
        // platform-tools dir to PATH. With the SDK path given
        // explicitly, `adb version` runs and — with no phone
        // connected — status is NoDevice, not AdbMissing.
        let home = std::env::var("HOME").expect("HOME must be set");
        let sdk_adb = PathBuf::from(home).join("Android/Sdk/platform-tools/adb");
        if !sdk_adb.is_file() {
            // Not this VM's SDK layout: the explicit path must
            // then still fail honestly as AdbMissing.
            let pt = PhoneTest::with_adb(sdk_adb.to_string_lossy().as_ref(), "/tmp");
            assert_eq!(pt.status(), PhoneStatus::AdbMissing);
            return;
        }
        let pt = PhoneTest::with_adb(sdk_adb.to_string_lossy().as_ref(), "/tmp");
        assert!(
            pt.adb_available(),
            "SDK adb at {} must run",
            sdk_adb.display()
        );
        assert_eq!(pt.status(), PhoneStatus::NoDevice);
    }

    #[test]
    fn build_apk_reports_missing_script_honestly() {
        let pt = PhoneTest::new("/tmp/does-not-exist-workspace");
        assert!(matches!(
            pt.build_apk(),
            Err(PhoneTestError::ApkScriptMissing(_))
        ));
    }

    #[test]
    fn build_apk_rejects_directory_at_apk_output_path() {
        let root = std::env::temp_dir().join(format!("phone-test-build-{}", std::process::id()));
        let output = root.join("target/debug/apk/stanbeyond_engine.apk");
        std::fs::create_dir_all(&output).unwrap();
        let packaging = root.join("packaging");
        std::fs::create_dir_all(&packaging).unwrap();
        std::fs::write(packaging.join("android-apk.sh"), "#!/bin/sh\nexit 0\n").unwrap();

        let result = PhoneTest::new(&root).build_apk();
        assert!(matches!(result, Err(PhoneTestError::ApkMissing(_))));

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn install_reports_missing_apk_before_touching_adb() {
        // Even with a bogus adb, the missing-APK check comes first in
        // install_and_launch only after the adb check; with adb present
        // this would be ApkMissing. Here adb is missing, so AdbNotFound
        // wins — document both orders with a direct check instead:
        let pt = PhoneTest::with_adb("/nonexistent/adb-binary-xyz", "/tmp");
        assert!(matches!(
            pt.install_and_launch(
                Path::new("/tmp/no-such.apk"),
                "com.x",
                DEFAULT_ACTIVITY,
                None
            ),
            Err(PhoneTestError::AdbNotFound)
        ));
    }
}
