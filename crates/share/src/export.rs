//! Step 1 of the share flow: export the game to HTML/WASM.
//!
//! This module does NOT reimplement the WASM build. It invokes the
//! existing `packaging/html-wasm.sh` (wasm-pack or plain cargo +
//! wasm-bindgen) and then verifies the bundle is complete: the
//! loader page plus `pkg/stanbeyond_game_bg.wasm`, both non-empty.
//! The script path and output dir are configurable so tests can
//! point at a stub script instead of running a full WASM build.

use crate::{ShareConfig, ShareError, ShareResult, LOADER_PAGE, WASM_REL_PATH};
use std::path::{Path, PathBuf};
use std::process::Command;

/// What the export produced (paths + sizes, for the Share panel).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleInfo {
    pub dir: PathBuf,
    pub html_path: PathBuf,
    pub wasm_path: PathBuf,
    pub html_bytes: u64,
    pub wasm_bytes: u64,
}

/// Outcome of a full export run: the verified bundle plus the
/// script's captured output (kept verbatim for the panel/log).
#[derive(Debug, Clone)]
pub struct ExportOutcome {
    pub bundle: BundleInfo,
    pub stdout: String,
    pub stderr: String,
}

/// Verify a bundle directory is complete: loader page + WASM both
/// exist and are non-empty, and the WASM file is a real module
/// (magic `\0asm` + version 1 — see
/// [`wasm_module_header_valid`]). Returns their sizes.
pub fn verify_bundle(dir: &Path) -> ShareResult<BundleInfo> {
    let html_path = dir.join(LOADER_PAGE);
    let wasm_path = dir.join(WASM_REL_PATH);
    let html_bytes = file_bytes(&html_path, "loader page")?;
    let wasm_bytes = file_bytes(&wasm_path, "WASM output")?;
    let header = std::fs::read(&wasm_path).map_err(|e| {
        ShareError::ExportFailed(format!(
            "cannot read WASM output {}: {e}",
            wasm_path.display()
        ))
    })?;
    if !wasm_module_header_valid(&header) {
        return Err(ShareError::ExportFailed(format!(
            "WASM output is not a valid module (bad magic/version): {}",
            wasm_path.display()
        )));
    }
    Ok(BundleInfo {
        dir: dir.to_path_buf(),
        html_path,
        wasm_path,
        html_bytes,
        wasm_bytes,
    })
}

/// Header-level WASM module check: the first 8 bytes must be the
/// `\0asm` magic followed by the version-1 little-endian word.
/// This proves the file is a WASM module, not HTML, text, or a
/// truncated download — it is not a full module validation (that
/// needs a WASM parser; the end-to-end test additionally runs
/// `wasm-opt` when it is installed, which parses the whole module).
pub fn wasm_module_header_valid(bytes: &[u8]) -> bool {
    bytes.len() >= 8 && &bytes[0..4] == b"\0asm" && bytes[4..8] == [1, 0, 0, 0]
}

fn file_bytes(path: &Path, what: &str) -> ShareResult<u64> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => Err(ShareError::ExportFailed(format!(
            "{what} is a symlink: {}",
            path.display()
        ))),
        Ok(m) if m.is_file() && m.len() > 0 => Ok(m.len()),
        Ok(m) if m.is_file() => Err(ShareError::ExportFailed(format!(
            "{what} is empty: {}",
            path.display()
        ))),
        Ok(_) => Err(ShareError::ExportFailed(format!(
            "{what} is not a file: {}",
            path.display()
        ))),
        Err(_) => Err(ShareError::ExportFailed(format!(
            "{what} is missing: {} (run the HTML export first)",
            path.display()
        ))),
    }
}

/// Run the HTML export script and verify the bundle it produced.
///
/// The script is invoked as `bash <script>` with the workspace
/// root as the working directory — the same way a user runs
/// `packaging/html-wasm.sh` by hand. A non-zero exit, or a bundle
/// that fails [`verify_bundle`], is an [`ShareError::ExportFailed`]
/// carrying the script's stderr verbatim.
pub fn export_html(config: &ShareConfig) -> ShareResult<ExportOutcome> {
    let script = config.html_script();
    if !script.is_file() {
        return Err(ShareError::ExportFailed(format!(
            "HTML export script not found: {}",
            script.display()
        )));
    }
    let output = Command::new("bash")
        .arg(&script)
        .current_dir(&config.workspace_root)
        .output()
        .map_err(|e| ShareError::ExportFailed(format!("could not run {script:?}: {e}")))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if !output.status.success() {
        return Err(ShareError::ExportFailed(format!(
            "packaging/html-wasm.sh exited {}: {}",
            output.status,
            stderr.trim()
        )));
    }
    let bundle = verify_bundle(&config.export_dir())?;
    Ok(ExportOutcome {
        bundle,
        stdout,
        stderr,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;

    /// A unique scratch dir under the OS temp area (removed on drop).
    pub struct Scratch {
        pub path: PathBuf,
    }
    impl Scratch {
        pub fn new(tag: &str) -> Self {
            let base = std::env::temp_dir().join("stanbeyond-share-tests");
            let _ = std::fs::create_dir_all(&base);
            for i in 0..1000 {
                let p = base.join(format!("{tag}-{}-{i}", std::process::id()));
                if std::fs::create_dir(&p).is_ok() {
                    return Scratch { path: p };
                }
            }
            panic!("could not create scratch dir");
        }
        /// A bundle dir containing a loader page + a fake WASM file.
        pub fn bundle(&self) -> PathBuf {
            let dir = self.path.join("html");
            std::fs::create_dir_all(dir.join("pkg")).unwrap();
            std::fs::write(dir.join(LOADER_PAGE), "<html>fake game</html>").unwrap();
            let mut wasm = std::fs::File::create(dir.join(WASM_REL_PATH)).unwrap();
            wasm.write_all(b"\0asm\x01\0\0\0fake-wasm-bytes").unwrap();
            dir
        }
        /// A stub export script that writes a bundle into $1's
        /// sibling `html/` dir, or fails when told to.
        pub fn stub_script(&self, fail: bool) -> PathBuf {
            let script = self.path.join("fake-html-wasm.sh");
            let body = if fail {
                "#!/usr/bin/env bash\necho 'boom: wasm-pack missing' >&2\nexit 3\n".to_string()
            } else {
                format!(
                    "#!/usr/bin/env bash\nset -e\nOUT=\"{}/html\"\nmkdir -p \"$OUT/pkg\"\necho '<html>fake game</html>' > \"$OUT/{LOADER_PAGE}\"\nprintf '\\0asm\\x01\\0\\0\\0fake-wasm-bytes' > \"$OUT/{WASM_REL_PATH}\"\necho done\n",
                    self.path.display()
                )
            };
            std::fs::write(&script, body).unwrap();
            script
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn verify_bundle_accepts_a_complete_fixture_bundle() {
        let s = Scratch::new("bundle-ok");
        let dir = s.bundle();
        let info = verify_bundle(&dir).unwrap();
        assert_eq!(info.html_path, dir.join(LOADER_PAGE));
        assert_eq!(info.wasm_path, dir.join(WASM_REL_PATH));
        assert!(info.html_bytes > 0 && info.wasm_bytes > 0);
    }

    #[test]
    fn verify_bundle_rejects_missing_and_empty_parts() {
        let s = Scratch::new("bundle-bad");
        let dir = s.path.join("html");
        std::fs::create_dir_all(dir.join("pkg")).unwrap();
        // Neither file present.
        assert!(matches!(
            verify_bundle(&dir),
            Err(ShareError::ExportFailed(_))
        ));
        // Only the loader page.
        std::fs::write(dir.join(LOADER_PAGE), "<html/>").unwrap();
        let err = verify_bundle(&dir).unwrap_err().to_string();
        assert!(
            err.contains(WASM_REL_PATH),
            "error must name the missing WASM"
        );
        // Empty WASM.
        std::fs::write(dir.join(WASM_REL_PATH), b"").unwrap();
        assert!(matches!(
            verify_bundle(&dir),
            Err(ShareError::ExportFailed(_))
        ));
        // Missing dir entirely.
        assert!(matches!(
            verify_bundle(&s.path.join("nope")),
            Err(ShareError::ExportFailed(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn export_rejects_symlinked_required_files_that_zip_would_skip() {
        use std::os::unix::fs::symlink;

        let s = Scratch::new("bundle-symlink");
        let dir = s.path.join("html");
        std::fs::create_dir_all(dir.join("pkg")).unwrap();
        let outside_html = s.path.join("outside.html");
        let outside_wasm = s.path.join("outside.wasm");
        std::fs::write(&outside_html, "<html>external</html>").unwrap();
        std::fs::write(&outside_wasm, b"external wasm").unwrap();
        symlink(&outside_html, dir.join(LOADER_PAGE)).unwrap();
        symlink(&outside_wasm, dir.join(WASM_REL_PATH)).unwrap();

        let err = verify_bundle(&dir).unwrap_err().to_string();
        assert!(
            err.contains("symlink"),
            "unexpected verification error: {err}"
        );

        let zip_path = s.path.join("symlinked-bundle.zip");
        let zip = crate::package::create_zip(&dir, &zip_path).unwrap();
        assert!(!zip.entries.contains(&LOADER_PAGE.to_string()));
        assert!(!zip.entries.contains(&WASM_REL_PATH.to_string()));
    }

    #[test]
    fn export_runs_the_script_and_verifies_the_bundle() {
        let s = Scratch::new("export-stub");
        let mut cfg = ShareConfig::new(s.path.clone(), "my-game");
        cfg.html_script = Some(s.stub_script(false));
        cfg.export_dir = Some(s.path.join("html"));
        let outcome = export_html(&cfg).unwrap();
        assert!(outcome.bundle.html_bytes > 0);
        assert!(outcome.bundle.wasm_bytes > 0);
        assert!(outcome.stdout.contains("done"));
    }

    #[test]
    fn export_reports_script_failure_with_stderr() {
        let s = Scratch::new("export-fail");
        let mut cfg = ShareConfig::new(s.path.clone(), "my-game");
        cfg.html_script = Some(s.stub_script(true));
        let err = export_html(&cfg).unwrap_err().to_string();
        assert!(err.contains("boom: wasm-pack missing"));
    }

    #[test]
    fn export_reports_a_missing_script() {
        let s = Scratch::new("export-noscript");
        let mut cfg = ShareConfig::new(s.path.clone(), "my-game");
        cfg.html_script = Some(s.path.join("does-not-exist.sh"));
        assert!(matches!(
            export_html(&cfg),
            Err(ShareError::ExportFailed(_))
        ));
    }

    #[test]
    fn real_dist_bundle_verifies_when_present() {
        // The repo ships a real exported bundle at
        // packaging/dist/html/ (html + wasm). If it is present it
        // must verify; if a checkout lacks it, the missing-file
        // error is the honest result and still asserted.
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let dir = root.join("packaging").join("dist").join("html");
        if dir.join(LOADER_PAGE).is_file() && dir.join(WASM_REL_PATH).is_file() {
            let info = verify_bundle(&dir).unwrap();
            assert!(info.html_bytes > 0, "real loader page must be non-empty");
            assert!(info.wasm_bytes > 0, "real WASM must be non-empty");
        } else {
            assert!(matches!(
                verify_bundle(&dir),
                Err(ShareError::ExportFailed(_))
            ));
        }
    }
}
