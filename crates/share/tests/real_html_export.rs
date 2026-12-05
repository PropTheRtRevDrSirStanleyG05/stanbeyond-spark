//! End-to-end HTML/WASM export test (Phase 2b, item 6).
//!
//! Unlike the stub-script tests in `src/export.rs`, this test runs
//! the REAL `packaging/html-wasm.sh` (wasm-pack, release profile)
//! against the real workspace and validates the real output:
//! the loader page exists and references the JS entry point, and
//! the `.wasm` file exists, has the `\0asm` + version-1 header,
//! and — when `wasm-opt` is installed — parses as a whole module.
//!
//! It is `#[ignore]`d in the normal run: a release wasm-pack build
//! takes minutes and rewrites `packaging/dist/html/` (the shipped
//! bundle — rebuilding it is the point, but it is not a unit test).
//! Run it explicitly:
//!
//! ```sh
//! cargo test -p share --test real_html_export -- --ignored --nocapture
//! ```
//!
//! Proven live 2026-12-04 in this VM (see the run output in the
//! Phase 2b report). No itch.io publish runs here — there is no
//! key by design, and this test never touches `publish`.

use share::{export_html, wasm_module_header_valid, ShareConfig, LOADER_PAGE, WASM_REL_PATH};
use std::path::PathBuf;
use std::process::Command;

/// The workspace root (this file lives in `crates/share/tests/`).
fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}

#[test]
#[ignore]
fn real_html_wasm_export_produces_a_valid_bundle() {
    let root = workspace_root();
    assert!(
        root.join("packaging").join("html-wasm.sh").is_file(),
        "real export script missing at {}",
        root.join("packaging").join("html-wasm.sh").display()
    );
    let cfg = ShareConfig::new(root.clone(), "stanbeyond-spark-e2e");
    let outcome = export_html(&cfg)
        .unwrap_or_else(|e| panic!("real packaging/html-wasm.sh export failed: {e}"));
    println!("export stdout:\n{}", outcome.stdout);
    println!("export stderr:\n{}", outcome.stderr);

    // 1. Loader page present, non-empty, and references the JS
    //    entry point the HTML actually imports.
    assert!(outcome.bundle.html_bytes > 0, "loader page is empty");
    let html =
        std::fs::read_to_string(&outcome.bundle.html_path).expect("loader page must be readable");
    assert!(
        html.contains("pkg/stanbeyond_game.js"),
        "loader page must import the JS entry point, got:\n{html}"
    );
    assert_eq!(
        outcome.bundle.html_path,
        root.join("packaging/dist/html").join(LOADER_PAGE)
    );

    // 2. WASM present, non-empty, valid module header.
    assert!(outcome.bundle.wasm_bytes > 0, "WASM output is empty");
    let wasm = std::fs::read(&outcome.bundle.wasm_path).expect("WASM must be readable");
    assert!(
        wasm_module_header_valid(&wasm),
        "WASM output has a bad magic/version header"
    );
    assert_eq!(
        outcome.bundle.wasm_path,
        root.join("packaging/dist/html").join(WASM_REL_PATH)
    );
    println!(
        "bundle OK: html {} bytes, wasm {} bytes",
        outcome.bundle.html_bytes, outcome.bundle.wasm_bytes
    );

    // 3. Full-module validation with wasm-opt when installed: it
    //    parses the whole module (sections, types, code), which a
    //    header check cannot. Skipped honestly when absent.
    match Command::new("wasm-opt").arg("--version").output() {
        Ok(v) if v.status.success() => {
            let checked = std::env::temp_dir().join(format!(
                "stanbeyond-share-e2e-validated-{}.wasm",
                std::process::id()
            ));
            let status = Command::new("wasm-opt")
                .arg(&outcome.bundle.wasm_path)
                .arg("-o")
                .arg(&checked)
                .output()
                .expect("failed to run wasm-opt");
            assert!(
                status.status.success(),
                "wasm-opt rejected the exported module: {}",
                String::from_utf8_lossy(&status.stderr)
            );
            assert!(checked.is_file(), "wasm-opt must write its output");
            println!(
                "wasm-opt validated the full module ({} bytes in, {} bytes out)",
                outcome.bundle.wasm_bytes,
                checked.metadata().unwrap().len()
            );
            let _ = std::fs::remove_file(checked);
        }
        _ => {
            eprintln!(
                "wasm-opt not installed — full-module validation skipped (header check still ran)"
            );
        }
    }
}
