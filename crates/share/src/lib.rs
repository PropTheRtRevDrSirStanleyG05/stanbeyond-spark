//! STANBEYOND Spark — one-click share (Round 1, item 9).
//!
//! The one-click flow, in order:
//!
//! 1. **Export** — run the existing HTML/WASM export
//!    (`packaging/html-wasm.sh`, which builds
//!    `packaging/dist/html/pkg/stanbeyond_game_bg.wasm` + the loader
//!    page) and verify the bundle is complete (HTML + WASM present,
//!    non-empty). This crate does NOT reimplement the WASM build.
//! 2. **Package** — zip the exported folder (deflate, relative
//!    paths) into `<project>-web.zip`.
//! 3. **Publish to itch.io** — via the `butler` CLI
//!    (`butler push <zip> <user>/<project>:html`). The API key is
//!    passed to butler ONLY through the `BUTLER_API_KEY`
//!    environment variable — it never appears in argv (visible in
//!    `ps`), in logs, or in any error message.
//! 4. **Shareable play link fallback** — if itch.io is not
//!    configured, serve the exported folder on localhost and hand
//!    out a `http://127.0.0.1:<port>/stanbeyond-game.html` link
//!    (plus a best-effort LAN URL), or the itch.io project page URL
//!    once published.
//!
//! # Credential boundary (binding)
//!
//! The itch.io API key lives in a file OUTSIDE the repo:
//! `~/.config/stanbeyond-spark/itch.key`. It is NEVER committed,
//! NEVER logged, and NEVER printed — error messages name the file
//! path, never the key. The key slot is EMPTY by design until the
//! user fills it; with no key, [`publish`] fails with the exact
//! [`ShareError::KeyMissing`] message and NO network is attempted
//! (proven by test: the uploader is never called).
//!
//! What the user must supply (nothing else is needed):
//!
//! * an itch.io API key from <https://itch.io/user/settings/api-keys>,
//!   pasted into `~/.config/stanbeyond-spark/itch.key`;
//! * `butler` installed (<https://itch.io/docs/butler/installing.html>);
//! * an itch.io project (user + project slug) to push to.
//!
//! # No real itch.io calls in tests
//!
//! The publish path goes through the [`Uploader`] trait. The real
//! implementation ([`ButlerUploader`]) shells out to `butler`; the
//! test implementation ([`HttpUploader`]) POSTs the zip to any HTTP
//! endpoint — in tests that endpoint is a LOCAL mock server on
//! 127.0.0.1, never itch.io. Nothing in this crate ever contacts
//! itch.io directly: there is no itch API client here, only butler.
//!
//! # Platform notes
//!
//! No macOS target, no `.dylib`. No built-in AI, no bundled model.
//! The local play-link server binds 127.0.0.1 only (localhost); the
//! LAN URL is the same server reached via the machine's LAN address.

pub mod export;
pub mod package;
pub mod publish;
pub mod serve;

pub use export::{export_html, verify_bundle, wasm_module_header_valid, BundleInfo, ExportOutcome};
pub use package::{create_zip, list_zip, verify_zip_contains, ZipInfo};
pub use publish::{
    butler_available, butler_command, publish, publish_dry_run, ButlerCommand, ButlerUploader,
    HttpUploader, PublishOutcome, Uploader,
};
pub use serve::{itch_project_url, lan_address, LocalServer};

use std::path::PathBuf;

/// Where to get an itch.io API key (shown in every key error).
pub const ITCH_API_KEYS_URL: &str = "https://itch.io/user/settings/api-keys";
/// Where to get butler (shown in every butler error).
pub const BUTLER_INSTALL_URL: &str = "https://itch.io/docs/butler/installing.html";
/// Default butler channel for the HTML export.
pub const DEFAULT_CHANNEL: &str = "html";
/// Loader page name inside the exported bundle.
pub const LOADER_PAGE: &str = "stanbeyond-game.html";
/// WASM file name inside the exported bundle, relative to the bundle root.
pub const WASM_REL_PATH: &str = "pkg/stanbeyond_game_bg.wasm";

/// The exact message shown when the itch.io API key is missing.
/// Pinned by test (`missing_key_error_is_exact`) — keep the URL and
/// the key-slot path in it; never put the key itself in any message.
pub fn missing_key_message(key_path: &std::path::Path) -> String {
    format!(
        "itch.io publish needs an API key. Create one at {ITCH_API_KEYS_URL} \
and paste it into {} (a file outside the repo — never commit it, never share it). \
Butler must also be installed: {BUTLER_INSTALL_URL}",
        key_path.display()
    )
}

/// The exact message shown when `butler` is not installed.
pub fn butler_missing_message() -> String {
    format!(
        "butler is not installed. Install it from {BUTLER_INSTALL_URL} \
and make sure `butler` is on your PATH, then retry Publish."
    )
}

#[derive(Debug, thiserror::Error)]
pub enum ShareError {
    /// No API key in the key slot. No network was attempted.
    #[error("{0}")]
    KeyMissing(String),
    /// `butler` is not installed / not on PATH.
    #[error("{0}")]
    ButlerMissing(String),
    /// The HTML export script failed or the bundle is incomplete.
    #[error("HTML export failed: {0}")]
    ExportFailed(String),
    /// Zip creation / reading failed.
    #[error("zip failed: {0}")]
    ZipFailed(String),
    /// The publish step failed after the key + butler checks passed.
    #[error("publish failed: {0}")]
    PublishFailed(String),
    /// The local play-link server failed.
    #[error("local server failed: {0}")]
    ServeFailed(String),
    /// Bad configuration (missing user/project slug, bad path, ...).
    #[error("invalid share configuration: {0}")]
    InvalidConfig(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

pub type ShareResult<T> = Result<T, ShareError>;

/// Configuration for the whole share flow. Everything the editor
/// needs to fill in is here; the API key is NOT a field — it is
/// read from the key slot at publish time only.
#[derive(Debug, Clone)]
pub struct ShareConfig {
    /// Workspace root (contains `packaging/html-wasm.sh`).
    pub workspace_root: PathBuf,
    /// Project name: zip file base name + default itch project slug.
    pub project_name: String,
    /// itch.io account name (the `<user>` in `<user>/<project>`).
    /// `None` until the user supplies it — publish refuses without it.
    pub itch_user: Option<String>,
    /// itch.io project slug. Defaults to `project_name` when `None`.
    pub itch_project: Option<String>,
    /// Override for the key slot (tests only). Default:
    /// `~/.config/stanbeyond-spark/itch.key`.
    pub key_path: Option<PathBuf>,
    /// Override for the butler binary (tests only). Default:
    /// `butler` resolved from PATH.
    pub butler_path: Option<PathBuf>,
    /// Where the HTML export lands. Default:
    /// `<workspace_root>/packaging/dist/html`.
    pub export_dir: Option<PathBuf>,
    /// The export script to run. Default:
    /// `<workspace_root>/packaging/html-wasm.sh`.
    pub html_script: Option<PathBuf>,
}

impl ShareConfig {
    pub fn new(workspace_root: impl Into<PathBuf>, project_name: impl Into<String>) -> Self {
        Self {
            workspace_root: workspace_root.into(),
            project_name: project_name.into(),
            itch_user: None,
            itch_project: None,
            key_path: None,
            butler_path: None,
            export_dir: None,
            html_script: None,
        }
    }

    pub fn with_itch(mut self, user: impl Into<String>, project: impl Into<String>) -> Self {
        self.itch_user = Some(user.into());
        self.itch_project = Some(project.into());
        self
    }

    /// The key slot: `~/.config/stanbeyond-spark/itch.key`, or the
    /// test override. The file is OUTSIDE the repo by construction.
    pub fn key_path(&self) -> PathBuf {
        match &self.key_path {
            Some(p) => p.clone(),
            None => default_key_path(),
        }
    }

    /// The butler binary to invoke: override, or `butler` on PATH.
    pub fn butler_program(&self) -> String {
        match &self.butler_path {
            Some(p) => p.to_string_lossy().into_owned(),
            None => "butler".to_string(),
        }
    }

    pub fn export_dir(&self) -> PathBuf {
        match &self.export_dir {
            Some(d) => d.clone(),
            None => self
                .workspace_root
                .join("packaging")
                .join("dist")
                .join("html"),
        }
    }

    pub fn html_script(&self) -> PathBuf {
        match &self.html_script {
            Some(s) => s.clone(),
            None => self.workspace_root.join("packaging").join("html-wasm.sh"),
        }
    }

    /// The itch project slug: explicit non-empty value, else the
    /// project name.
    pub fn itch_project_slug(&self) -> String {
        match &self.itch_project {
            Some(p) if !p.trim().is_empty() => p.trim().to_string(),
            _ => self.project_name.clone(),
        }
    }

    /// `user/project` target for `butler push`, or an error naming
    /// exactly what is missing.
    pub fn itch_target(&self) -> ShareResult<String> {
        match &self.itch_user {
            Some(user) if !user.trim().is_empty() => {
                Ok(format!("{}/{}", user.trim(), self.itch_project_slug()))
            }
            _ => Err(ShareError::InvalidConfig(
                "no itch.io user set: enter your itch.io username (the <user> in <user>/<project>) \
in the Share panel before publishing"
                    .to_string(),
            )),
        }
    }
}

/// Default key slot: `$HOME/.config/stanbeyond-spark/itch.key`.
/// Falls back to a relative path if `$HOME` is unset (still outside
/// the repo — it resolves against the working directory, never the
/// workspace root).
pub fn default_key_path() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".config")
        .join("stanbeyond-spark")
        .join("itch.key")
}

/// Is there a (non-empty) API key in the slot? Never returns the key.
pub fn key_present(config: &ShareConfig) -> bool {
    read_api_key(config).is_ok()
}

/// Read the API key from the key slot, trimmed. Missing file,
/// unreadable file, or empty/whitespace-only file all yield the
/// exact [`ShareError::KeyMissing`] message. The key value is never
/// included in any error, log, or return value other than this one.
pub fn read_api_key(config: &ShareConfig) -> ShareResult<String> {
    let path = config.key_path();
    match std::fs::read_to_string(&path) {
        Ok(contents) => {
            let key = contents.trim().to_string();
            if key.is_empty() {
                Err(ShareError::KeyMissing(missing_key_message(&path)))
            } else {
                Ok(key)
            }
        }
        Err(_) => Err(ShareError::KeyMissing(missing_key_message(&path))),
    }
}

/// Redact a secret from captured output (stdout/stderr) before it is
/// stored in an error or shown to the user. The key must never leak
/// through a butler error message that echoes its environment.
pub fn redact_secret(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        text.to_string()
    } else {
        text.replace(secret, "[REDACTED]")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_config() -> (TempDir, ShareConfig) {
        let dir = tempfile_dir();
        let cfg = ShareConfig::new(dir.path(), "my-game");
        (dir, cfg)
    }

    /// Minimal tempdir without a new dependency: a unique dir under
    /// the workspace scratch area, removed on drop.
    struct TempDir {
        path: PathBuf,
    }
    impl TempDir {
        fn path(&self) -> &PathBuf {
            &self.path
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
    fn tempfile_dir() -> TempDir {
        let base = std::env::temp_dir().join("stanbeyond-share-tests");
        let _ = std::fs::create_dir_all(&base);
        for i in 0..1000 {
            let p = base.join(format!("t{}-{}", std::process::id(), i));
            if std::fs::create_dir(&p).is_ok() {
                return TempDir { path: p };
            }
        }
        panic!("could not create a temp dir under {}", base.display());
    }

    #[test]
    fn missing_key_error_is_exact_and_names_url_and_slot() {
        let (_d, cfg) = tmp_config();
        let err = read_api_key(&cfg).unwrap_err();
        let msg = err.to_string();
        let expected = missing_key_message(&cfg.key_path());
        assert_eq!(msg, expected, "missing-key message must be exact");
        assert!(
            msg.contains(ITCH_API_KEYS_URL),
            "must name the API-keys page"
        );
        assert!(
            msg.contains(&cfg.key_path().display().to_string()),
            "must name the key-slot path"
        );
        assert!(
            msg.contains(BUTLER_INSTALL_URL),
            "must also name the butler install"
        );
    }

    #[test]
    fn empty_and_whitespace_key_files_count_as_missing() {
        let (d, mut cfg) = tmp_config();
        let slot = d.path().join("itch.key");
        cfg.key_path = Some(slot.clone());
        std::fs::write(&slot, "").unwrap();
        assert!(matches!(read_api_key(&cfg), Err(ShareError::KeyMissing(_))));
        std::fs::write(&slot, "  \n\t \n").unwrap();
        assert!(matches!(read_api_key(&cfg), Err(ShareError::KeyMissing(_))));
        assert!(!key_present(&cfg));
    }

    #[test]
    fn key_file_is_trimmed_and_never_echoed_in_errors() {
        let (d, mut cfg) = tmp_config();
        let slot = d.path().join("itch.key");
        cfg.key_path = Some(slot.clone());
        std::fs::write(&slot, "  test-key-abc-123 \n").unwrap();
        assert_eq!(read_api_key(&cfg).unwrap(), "test-key-abc-123");
        assert!(key_present(&cfg));
        // No error path in this crate ever contains the key value.
        let redacted = redact_secret(
            "butler failed: key test-key-abc-123 rejected",
            "test-key-abc-123",
        );
        assert!(!redacted.contains("test-key-abc-123"));
        assert!(redacted.contains("[REDACTED]"));
    }

    #[test]
    fn default_key_path_is_outside_any_repo() {
        let p = default_key_path();
        assert!(p.ends_with(".config/stanbeyond-spark/itch.key"));
        assert!(!p.to_string_lossy().contains("stanbeyond-game-engine"));
    }

    #[test]
    fn itch_target_needs_a_user_and_defaults_project_to_name() {
        let (_d, cfg) = tmp_config();
        assert!(matches!(
            cfg.itch_target(),
            Err(ShareError::InvalidConfig(_))
        ));
        let cfg = cfg.with_itch("stanley", "");
        // Empty explicit project falls back to the project name.
        assert_eq!(cfg.itch_target().unwrap(), "stanley/my-game");
        let (_d2, cfg2) = tmp_config();
        let cfg2 = cfg2.with_itch("stanley", "my-game");
        assert_eq!(cfg2.itch_target().unwrap(), "stanley/my-game");
        let cfg3 = ShareConfig::new("ws", "coin-rush").with_itch("stanley", "coin-rush");
        assert_eq!(cfg3.itch_project_slug(), "coin-rush");
        let cfg4 = ShareConfig::new("ws", "coin-rush");
        cfg4.itch_project_slug();
        assert_eq!(cfg4.itch_project_slug(), "coin-rush");
    }

    #[test]
    fn export_dir_and_script_default_under_workspace_root() {
        let cfg = ShareConfig::new("/some/ws", "g");
        assert_eq!(
            cfg.export_dir(),
            PathBuf::from("/some/ws/packaging/dist/html")
        );
        assert_eq!(
            cfg.html_script(),
            PathBuf::from("/some/ws/packaging/html-wasm.sh")
        );
    }
}
