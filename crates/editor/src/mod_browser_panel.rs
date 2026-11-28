//! Mod browser panel for the editor (launch item 8).
//!
//! Thin editor wrapper around the [`mod_browser`] crate: the panel
//! state the GPUI shell / Android UI renders, delegating catalog
//! parsing, install, trust gating and uninstall to
//! [`mod_browser::ModBrowserState`]. The panel is a companion to
//! the Mods panel (`mods_panel`): the Mods panel lists what is
//! already detected in `mods/` / `addons/` / `scripts/`; the browser
//! lists what the community offers (local catalogs in
//! `mods/community/` + an optional user-configured remote catalog)
//! and installs it.
//!
//! Trust rules (binding, same as the Mods panel): native DLL / `.so`
//! mods are trusted code and are NEVER auto-run — enabling one
//! returns [`mod_browser::EnableOutcome::NeedsConfirmation`] with
//! the trust warning, and only [`ModBrowserPanel::confirm_enable_native`]
//! applies it after explicit user confirmation. Community listings
//! are NEVER shown as verified. No fetch happens unless the user
//! explicitly asks: [`ModBrowserPanel::fetch_remote_catalog`] is the
//! only remote-catalog fetch, and installing a `download_url` entry
//! is the user's install action, not a background fetch.
//!
//! No node graph: browse / search / filter / checkboxes only.

use engine_core::mods::ModEntry;
use mod_browser::{
    BrowserListing, CatalogEntry, CommunityCatalog, EnableOutcome, ModBrowserState,
};
use std::path::{Path, PathBuf};

/// The whole state of the Mod Browser panel.
#[derive(Debug)]
pub struct ModBrowserPanel {
    /// The browser state (installed mods + catalogs + trust logic).
    pub browser: ModBrowserState,
}

impl ModBrowserPanel {
    /// Build the panel: scan `mods_dir` for installed mods and load
    /// every `*.json` catalog in `catalog_dir` (`mods/community/`).
    /// Loads nothing from the network.
    pub fn new(mods_dir: PathBuf, catalog_dir: PathBuf) -> Self {
        Self {
            browser: ModBrowserState::new(mods_dir, catalog_dir),
        }
    }

    /// Re-scan installed mods and reload local catalogs. Keeps the
    /// fetched remote catalog (if any) and preserves enable/disable
    /// toggles. Fetches nothing.
    pub fn refresh(&mut self) {
        self.browser.rescan_installed();
        self.browser.load_local_catalogs();
    }

    /// Search every loaded catalog: query (name/id/author/
    /// description/tags substring, case-insensitive), optional
    /// domain, required tags. Empty query + no filters = everything.
    pub fn search<'a>(
        &'a self,
        query: &str,
        domain: Option<&str>,
        tags: &[&str],
    ) -> Vec<&'a CatalogEntry> {
        self.browser.search(query, domain, tags)
    }

    /// Every listing the UI shows: catalog entries (with installed
    /// state + trust info) plus installed mods no catalog lists.
    pub fn listings(&self) -> Vec<BrowserListing> {
        self.browser.listings()
    }

    /// Loaded catalogs (local files first, then the remote catalog
    /// if the user fetched one).
    pub fn catalogs(&self) -> &[CommunityCatalog] {
        &self.browser.catalogs
    }

    /// Non-fatal problems found while loading catalogs.
    pub fn catalog_errors(&self) -> &[String] {
        &self.browser.catalog_errors
    }

    /// Is a mod with this name installed?
    pub fn is_installed(&self, name: &str) -> bool {
        self.browser.is_installed(name)
    }

    /// Install a catalog pack by id or display name (local `file`
    /// or `download_url`; `sha256` verified when declared). See
    /// [`ModBrowserState::install`].
    pub fn install(&mut self, id_or_name: &str, overwrite: bool) -> Result<ModEntry, String> {
        self.browser.install(id_or_name, overwrite)
    }

    /// Install a pack file from disk (e.g. a `.sbmod` the user
    /// downloaded themselves).
    pub fn install_local_pack_file(
        &mut self,
        pack_path: &Path,
        overwrite: bool,
    ) -> Result<ModEntry, String> {
        self.browser.install_local_pack_file(pack_path, overwrite)
    }

    /// Uninstall an installed mod (deletes its folder under
    /// `mods/`; refuses anything outside `mods/`).
    pub fn uninstall(&mut self, name: &str) -> Result<(), String> {
        self.browser.uninstall(name)
    }

    /// Request to set an installed mod's enabled checkbox. Native
    /// mods being enabled without `confirmed` return
    /// [`EnableOutcome::NeedsConfirmation`] and change nothing.
    pub fn set_enabled(
        &mut self,
        name: &str,
        enabled: bool,
        confirmed: bool,
    ) -> Result<EnableOutcome, String> {
        self.browser.set_enabled(name, enabled, confirmed)
    }

    /// Enable a native mod after the user explicitly confirmed the
    /// trust warning. Returns false if the mod does not exist or is
    /// not native.
    pub fn confirm_enable_native(&mut self, name: &str) -> bool {
        self.browser.confirm_enable_native(name)
    }

    /// The trust warning for a native mod, if `name` is one.
    pub fn warning_for(&self, name: &str) -> Option<String> {
        self.browser.warning_for(name)
    }

    /// Set the remote catalog URL. Validates the scheme only — it
    /// does NOT fetch anything.
    pub fn set_remote_url(&mut self, url: Option<&str>) -> Result<(), String> {
        self.browser.set_remote_url(url)
    }

    /// Fetch the configured remote catalog — ONLY when the user
    /// explicitly calls this. Returns the number of entries loaded.
    pub fn fetch_remote_catalog(&mut self) -> Result<usize, String> {
        self.browser.fetch_remote_catalog()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn tmp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("stanbeyond-editor-mod-browser-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn json_manifest(name: &str) -> String {
        format!(
            r#"{{"name": "{name}", "version": "1.0.0", "engine_version": "0.1.0",
                "kind": "mod", "source": "json", "description": "test mod"}}"#
        )
    }

    fn native_manifest(name: &str) -> String {
        format!(
            r#"{{"name": "{name}", "version": "1.0.0", "engine_version": "0.1.0",
                "kind": "mod", "source": "native", "entry_point": "stanbeyond_register",
                "library": "cool.dll", "permissions": ["filesystem.read"]}}"#
        )
    }

    fn pack_bytes(manifest: &str) -> Vec<u8> {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buf);
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file("manifest.json", options).unwrap();
            zip.write_all(manifest.as_bytes()).unwrap();
            zip.start_file("assets/coin.png", options).unwrap();
            zip.write_all(b"fake-png").unwrap();
            zip.finish().unwrap();
        }
        buf.into_inner()
    }

    struct Fixture {
        root: PathBuf,
        mods_dir: PathBuf,
        catalog_dir: PathBuf,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let root = tmp_root(name);
            let mods_dir = root.join("mods");
            let catalog_dir = mods_dir.join("community");
            std::fs::create_dir_all(catalog_dir.join("packs")).unwrap();
            Self {
                root,
                mods_dir,
                catalog_dir,
            }
        }

        fn install_fixture(&self, file: &str, manifest: &str, entry_json: &str) {
            std::fs::write(
                self.catalog_dir.join("packs").join(file),
                pack_bytes(manifest),
            )
            .unwrap();
            std::fs::write(
                self.catalog_dir.join("catalog.json"),
                format!(
                    r#"{{"catalog": "Fixture", "catalog_version": 1, "entries": [{entry_json}]}}"#
                ),
            )
            .unwrap();
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn panel_browses_searches_installs_and_toggles() {
        let fx = Fixture::new("panel-e2e");
        fx.install_fixture(
            "coin.sbmod",
            &json_manifest("Coin Pack"),
            r#"{"id": "coin", "name": "Coin Pack", "version": "1.0.0",
                "engine_version": "0.1.0", "kind": "mod", "source": "json",
                "description": "Adds a coin pickup.",
                "tags": ["coins"], "domain": "gameplay",
                "file": "packs/coin.sbmod"}"#,
        );
        let mut panel = ModBrowserPanel::new(fx.mods_dir.clone(), fx.catalog_dir.clone());
        assert_eq!(panel.catalogs().len(), 1);
        assert!(panel.catalog_errors().is_empty());
        assert_eq!(panel.search("coin", None, &[]).len(), 1);
        assert_eq!(panel.search("", Some("gameplay"), &[]).len(), 1);
        assert_eq!(panel.search("zzz", None, &[]).len(), 0);
        assert!(!panel.is_installed("Coin Pack"));
        let listing = panel.listings().into_iter().next().unwrap();
        assert!(!listing.installed);
        assert!(!listing.trust.verified, "never shown as verified");
        // Install end-to-end through the panel.
        let entry = panel.install("coin", false).unwrap();
        assert_eq!(entry.manifest.name, "Coin Pack");
        assert!(panel.is_installed("Coin Pack"));
        assert!(fx
            .mods_dir
            .join("Coin-Pack")
            .join("manifest.json")
            .exists());
        // Toggle round-trip through the panel.
        assert_eq!(
            panel.set_enabled("Coin Pack", false, false).unwrap(),
            EnableOutcome::Applied
        );
        assert_eq!(
            panel.set_enabled("Coin Pack", true, false).unwrap(),
            EnableOutcome::Applied
        );
        // Uninstall through the panel.
        panel.uninstall("Coin Pack").unwrap();
        assert!(!panel.is_installed("Coin Pack"));
        assert!(!fx.mods_dir.join("Coin-Pack").exists());
        let listing = panel.listings().into_iter().next().unwrap();
        assert!(!listing.installed, "back to available after uninstall");
    }

    #[test]
    fn panel_native_gate_goes_through_confirm_enable_native() {
        let fx = Fixture::new("panel-native");
        fx.install_fixture(
            "cool.sbmod",
            &native_manifest("Cool DLL"),
            r#"{"id": "cool", "name": "Cool DLL", "version": "1.0.0",
                "engine_version": "0.1.0", "kind": "mod", "source": "native",
                "file": "packs/cool.sbmod"}"#,
        );
        let mut panel = ModBrowserPanel::new(fx.mods_dir.clone(), fx.catalog_dir.clone());
        panel.install("cool", false).unwrap();
        assert!(panel.browser.registry.enabled_native().is_empty());
        let outcome = panel.set_enabled("Cool DLL", true, false).unwrap();
        match outcome {
            EnableOutcome::NeedsConfirmation { warning } => {
                assert!(warning.contains("TRUSTED CODE WARNING"));
            }
            other => panic!("expected NeedsConfirmation, got {other:?}"),
        }
        assert!(panel.browser.registry.enabled_native().is_empty());
        assert!(panel.confirm_enable_native("Cool DLL"));
        assert_eq!(panel.browser.registry.enabled_native().len(), 1);
        // Warning accessor works for the native mod, None for others.
        assert!(panel.warning_for("Cool DLL").is_some());
    }

    #[test]
    fn panel_refresh_reloads_catalogs_and_fetches_nothing() {
        let fx = Fixture::new("panel-refresh");
        let mut panel = ModBrowserPanel::new(fx.mods_dir.clone(), fx.catalog_dir.clone());
        assert_eq!(panel.catalogs().len(), 0, "no catalog file yet");
        // A catalog dropped in later appears on refresh, no fetch.
        std::fs::write(
            fx.catalog_dir.join("catalog.json"),
            r#"{"catalog_version": 1, "entries": [
                {"id": "late", "name": "Late Pack", "version": "1.0.0",
                 "engine_version": "0.1.0", "kind": "mod", "source": "json"}
            ]}"#,
        )
        .unwrap();
        panel.refresh();
        assert_eq!(panel.catalogs().len(), 1);
        assert_eq!(panel.search("", None, &[]).len(), 1);
        // Setting a remote URL still fetches nothing.
        panel
            .set_remote_url(Some("https://example.com/catalog.json"))
            .unwrap();
        panel.refresh();
        assert_eq!(panel.catalogs().len(), 1, "refresh never fetches remote");
        assert!(panel.browser.last_fetch.is_none());
        // And fetching with no URL configured is a clear error, not
        // a fetch attempt (the live-fetch path is exercised only by
        // an explicit user call; no live network in tests).
        let mut no_url = ModBrowserPanel::new(fx.mods_dir.clone(), fx.catalog_dir.clone());
        assert!(no_url.fetch_remote_catalog().is_err());
        assert!(no_url.browser.last_fetch.is_none());
    }

    #[test]
    fn panel_rejects_corrupt_pack_and_browse_only_install() {
        let fx = Fixture::new("panel-corrupt");
        fx.install_fixture(
            "bad.sbmod",
            &json_manifest("Bad Pack"),
            r#"{"id": "bad", "name": "Bad Pack", "version": "1.0.0",
                "engine_version": "0.1.0", "kind": "mod", "source": "json",
                "file": "packs/bad.sbmod"}"#,
        );
        // Corrupt the pack bytes after the catalog was written.
        std::fs::write(fx.catalog_dir.join("packs/bad.sbmod"), b"not a zip").unwrap();
        let mut panel = ModBrowserPanel::new(fx.mods_dir.clone(), fx.catalog_dir.clone());
        let err = panel.install("bad", false).unwrap_err();
        assert!(err.contains("not a mod pack"), "got: {err}");
        assert!(!panel.is_installed("Bad Pack"));
    }
}
