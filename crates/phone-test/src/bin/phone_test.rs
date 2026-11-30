//! `phone-test` CLI — the one-click phone test, callable from the
//! editor and from `packaging/phone-test.sh`.
//!
//! Usage:
//!   phone-test status
//!   phone-test connect <phone-ip>            (e.g. 192.168.1.42)
//!   phone-test push <apk> <package> <activity> [--serial <serial>]
//!   phone-test full <package> <activity> [--serial <serial>] [--phone-ip <ip>]
//!       (build APK via packaging/android-apk.sh, then install + launch)
//!
//! Exit code 0 = success; 1 = failure (message on stderr, adb output
//! shown verbatim on stdout where available).

use phone_test::{PhoneStatus, PhoneTest};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

fn workspace_root() -> PathBuf {
    std::env::var("STANBEYOND_WORKSPACE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let pt = PhoneTest::new(workspace_root());
    let Some(cmd) = args.first() else {
        eprintln!("usage: phone-test status | connect <ip> | push <apk> <package> <activity> [--serial S] | full <package> <activity> [--serial S] [--phone-ip IP]");
        return ExitCode::from(1);
    };
    match cmd.as_str() {
        "status" => match pt.status() {
            PhoneStatus::AdbMissing => {
                println!("adb missing — install Android platform-tools and put `adb` on PATH");
                ExitCode::from(1)
            }
            PhoneStatus::NoDevice => {
                println!("adb found, no device connected — run `adb connect <phone-ip>:5555`");
                ExitCode::from(1)
            }
            PhoneStatus::AdbError { detail } => {
                eprintln!("adb device discovery failed: {detail}");
                ExitCode::from(1)
            }
            PhoneStatus::DevicesNotReady { devices } => {
                println!("devices found but none ready:");
                for d in devices {
                    println!("  {}  {}", d.serial, d.state);
                }
                ExitCode::from(1)
            }
            PhoneStatus::Connected { devices } => {
                println!("connected:");
                for d in devices {
                    println!("  {}  {}", d.serial, d.state);
                }
                ExitCode::SUCCESS
            }
        },
        "connect" => {
            let Some(ip) = args.get(1) else {
                eprintln!("usage: phone-test connect <phone-ip>");
                return ExitCode::from(1);
            };
            match pt.connect_wifi(ip) {
                Ok(out) => {
                    print!("{out}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("{e}");
                    ExitCode::from(1)
                }
            }
        }
        "push" => {
            let (Some(apk), Some(package), Some(activity)) =
                (args.get(1), args.get(2), args.get(3))
            else {
                eprintln!("usage: phone-test push <apk> <package> <activity> [--serial S]");
                return ExitCode::from(1);
            };
            let serial = flag_value(&args, "--serial");
            match pt.install_and_launch(Path::new(apk), package, activity, serial.as_deref()) {
                Ok(report) => {
                    for step in &report.steps {
                        println!(
                            "== {}: {} ==",
                            step.name,
                            if step.success { "ok" } else { "FAILED" }
                        );
                        println!("$ {}", step.command);
                        print!("{}", step.stdout);
                        eprint!("{}", step.stderr);
                    }
                    println!("{}", report.summary);
                    if report.success {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::from(1)
                    }
                }
                Err(e) => {
                    eprintln!("{e}");
                    ExitCode::from(1)
                }
            }
        }
        "full" => {
            let (Some(package), Some(activity)) = (args.get(1), args.get(2)) else {
                eprintln!(
                    "usage: phone-test full <package> <activity> [--serial S] [--phone-ip IP]"
                );
                return ExitCode::from(1);
            };
            let serial = flag_value(&args, "--serial");
            if let Some(ip) = flag_value(&args, "--phone-ip") {
                match pt.connect_wifi(&ip) {
                    Ok(out) => print!("{out}"),
                    Err(e) => {
                        eprintln!("{e}");
                        return ExitCode::from(1);
                    }
                }
            }
            let apk = match pt.build_apk() {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("{e}");
                    return ExitCode::from(1);
                }
            };
            println!("built APK: {}", apk.display());
            match pt.install_and_launch(&apk, package, activity, serial.as_deref()) {
                Ok(report) => {
                    for step in &report.steps {
                        println!(
                            "== {}: {} ==",
                            step.name,
                            if step.success { "ok" } else { "FAILED" }
                        );
                        print!("{}", step.stdout);
                        eprint!("{}", step.stderr);
                    }
                    println!("{}", report.summary);
                    if report.success {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::from(1)
                    }
                }
                Err(e) => {
                    eprintln!("{e}");
                    ExitCode::from(1)
                }
            }
        }
        other => {
            eprintln!("unknown command '{other}'");
            ExitCode::from(1)
        }
    }
}

fn flag_value(args: &[String], flag: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone())
}
