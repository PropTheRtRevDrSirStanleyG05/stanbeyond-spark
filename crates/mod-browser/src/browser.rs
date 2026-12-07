//! Browser state: installed mods + community catalogs + install /
//! enable / uninstall, built on `engine_core::mods`.
//!
//! The browser never trusts a catalog: pack bytes are inspected and
//! validated by [`engine_core::mods::ModPack::inspect`] /
//! `install_pack` (traversal + overwrite guards live there), a
//! catalog entry's `sha256` is checked before install when present,
//! and a remote pack is NEVER shown as verified —
//! [`TrustInfo::verified`] is always `false`.
//!
//! Network discipline (binding): NOTHING in this module fetches
//! anything unless the user explicitly asked for that fetch in this
//! session — no fetch on construction, no fetch on refresh, no
//! background refresh, no telemetry. The two user-initiated fetches
//! are [`ModBrowserState::fetch_remote_catalog`] (catalog document)
//! and installing a catalog entry that only has a `download_url`
//! ([`ModBrowserState::install`]). Local catalogs and local pack
//! files are plain filesystem reads.

use crate::catalog::{
    has_http_scheme, CatalogEntry, CatalogSource, CommunityCatalog, MAX_PACK_DOWNLOAD_BYTES,
};
use engine_core::mods::{install_pack, ModEntry, ModManifest, ModPack, ModRegistry};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Trust warning shown before a native mod can be enabled. Same
/// rule as the editor's Mods panel: native DLL (Windows) / `.so`
/// (Linux) mods are trusted code and are NEVER auto-run.
pub const NATIVE_TRUST_WARNING: &str =
    "TRUSTED CODE WARNING: this is a native mod (Windows .DLL / Linux .so). \
Native mods run as full native code inside the engine process with the same \
permissions as the engine itself — they can read/write files, access the \
network, and run arbitrary code. Only enable native mods you obtained from a \
source you trust. Sandboxed mods (JSON, WASM, Lua, Basic) do not need this \
warning. This mod will NOT run until you explicitly confirm.";

fn trust_warning_for(entry: &ModEntry) -> String {
    format!(
        "{NATIVE_TRUST_WARNING}\n\nMod: {} (v{})\nLibrary: {}\nEntry point: {}\nPermissions requested: {}",
        entry.manifest.name,
        entry.manifest.version,
        entry.manifest.library.as_deref().unwrap_or("(none)"),
        entry.manifest.entry_point.as_deref().unwrap_or("(none)"),
        if entry.manifest.permissions.is_empty() {
            "(none)".to_string()
        } else {
            entry.manifest.permissions.join(", ")
        }
    )
}

/// Result of asking to enable/disable a mod (mirrors the editor's
/// Mods panel outcome so the UI handles both the same way).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnableOutcome {
    /// The toggle was applied.
    Applied,
    /// A native mod: the toggle was NOT applied. The caller must show
    /// `warning` to the user and call `confirm_enable_native` only
    /// after explicit confirmation.
    NeedsConfirmation { warning: String },
}

/// Trust information shown on every listing. `verified` is ALWAYS
/// false for community listings — the browser never claims a remote
/// (or local) pack is verified, whatever the catalog says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustInfo {
    pub source: engine_core::mods::ModSource,
    pub sandboxed: bool,
    pub requires_opt_in: bool,
    /// Always `false` for community listings. There is no
    /// verification pipeline in v0.1 and none is claimed.
    pub verified: bool,
    /// Provenance label, e.g. `local catalog mods/community/mods.json`
    /// or `remote catalog https://example.com/catalog.json` or
    /// `installed locally (not in any catalog)`.
    pub origin: String,
}

impl TrustInfo {
    /// Lowercase source label for the panel row, e.g. `"json"`,
    /// `"native"`, `"wasm"`, `"lua"`, `"basic"`.
    pub fn source_label(&self) -> String {
        match self.source {
            engine_core::mods::ModSource::Json => "json".to_string(),
            engine_core::mods::ModSource::Native => "native".to_string(),
            engine_core::mods::ModSource::Wasm => "wasm".to_string(),
            engine_core::mods::ModSource::Lua => "lua".to_string(),
            engine_core::mods::ModSource::Basic => "basic".to_string(),
        }
    }

    fn for_catalog_entry(entry: &CatalogEntry, origin: String) -> Self {
        Self {
            source: entry.source,
            sandboxed: entry.source.is_sandboxed(),
            requires_opt_in: entry.requires_opt_in(),
            verified: false,
            origin,
        }
    }

    fn for_installed(manifest: &ModManifest) -> Self {
        Self {
            source: manifest.source,
            sandboxed: manifest.source.is_sandboxed(),
            requires_opt_in: manifest.requires_opt_in(),
            verified: false,
            origin: "installed locally (not in any catalog)".to_string(),
        }
    }
}

/// One row the browser UI shows: a catalog entry (or an installed
/// mod with no catalog entry) plus its installed state and trust
/// information.
#[derive(Debug, Clone)]
pub struct BrowserListing {
    /// The catalog entry (synthesised from the installed manifest
    /// when the mod is not in any catalog).
    pub entry: CatalogEntry,
    /// False for installed mods that no loaded catalog lists.
    pub in_catalog: bool,
    /// Which catalog listed it (`None` when not in any catalog).
    pub catalog_source: Option<CatalogSource>,
    /// True when a mod with this entry's name is installed.
    pub installed: bool,
    /// Version of the installed mod, if installed.
    pub installed_version: Option<String>,
    /// Whether the installed copy is enabled, if installed.
    pub installed_enabled: Option<bool>,
    pub trust: TrustInfo,
}

/// Where the browser looks for local community catalogs, relative
/// to the project/engine root the caller passes in.
pub const COMMUNITY_CATALOG_DIR: &str = "community";

/// The whole state of the mod browser panel.
#[derive(Debug)]
pub struct ModBrowserState {
    /// Where packs are installed (`mods/`). Install target and the
    /// folder rescanned for installed mods.
    pub mods_dir: PathBuf,
    /// Where local catalog JSON files live (`mods/community/`).
    pub catalog_dir: PathBuf,
    /// Installed mods (single source of truth for enable/disable).
    pub registry: ModRegistry,
    /// Loaded catalogs: local files first, then the remote catalog
    /// (only after an explicit user fetch).
    pub catalogs: Vec<CommunityCatalog>,
    /// Non-fatal problems found while loading catalogs (bad files,
    /// bad entries are also in each catalog's `entry_errors`).
    pub catalog_errors: Vec<String>,
    /// User-configured remote catalog URL, if any. Setting it does
    /// NOT fetch anything.
    pub remote_url: Option<String>,
    /// What the last explicit remote fetch did (URL, entries, when).
    /// `None` until the user fetches once.
    pub last_fetch: Option<String>,
    /// Names of pack files (`.zip` / `.sbmod`) sitting in `mods_dir`
    /// but not yet installed as folders.
    pub pack_files: HashSet<String>,
    /// Name of a native mod awaiting explicit user confirmation.
    pub pending_native_confirm: Option<String>,
}

/// Download bytes from `url` with a size cap. Native targets only;
/// on wasm32 this is a clear error. This is the single HTTP helper
/// for the crate — used ONLY from user-initiated fetches
/// (`fetch_remote_catalog`, installing a `download_url` entry).
#[cfg(not(target_family = "wasm"))]
pub fn download_bytes(url: &str, max_bytes: u64) -> Result<Vec<u8>, String> {
    if !has_http_scheme(url) {
        return Err(format!("refusing to fetch non-http(s) URL: {url}"));
    }
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(60))
        .user_agent("STANBEYOND-Spark-mod-browser/0.1")
        .build()
        .map_err(|e| format!("cannot build HTTP client: {e}"))?;
    let resp = client
        .get(url)
        .send()
        .map_err(|e| format!("cannot fetch {url}: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("fetch {url} failed: HTTP {status}"));
    }
    if let Some(len) = resp.content_length() {
        if len > max_bytes {
            return Err(format!(
                "fetch {url} refused: content-length {len} exceeds the {max_bytes}-byte limit"
            ));
        }
    }
    let mut bytes = Vec::new();
    resp.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read response from {url}: {e}"))?;
    if bytes.len() as u64 > max_bytes {
        return Err(format!(
            "fetch {url} refused: response of {} bytes exceeds the {max_bytes}-byte limit",
            bytes.len()
        ));
    }
    Ok(bytes)
}

/// Hex-encode bytes (lowercase). Used for SHA-256 comparison so the
/// crate needs no extra `hex` dependency.
pub fn to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// SHA-256 of `bytes`, lowercase hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    to_hex(&Sha256::digest(bytes))
}

impl ModBrowserState {
    /// Build browser state: scan `mods_dir` for installed mods and
    /// load every `*.json` catalog in `catalog_dir`. Loads nothing
    /// from the network.
    pub fn new(mods_dir: PathBuf, catalog_dir: PathBuf) -> Self {
        let mut state = Self {
            mods_dir,
            catalog_dir,
            registry: ModRegistry::new(),
            catalogs: Vec::new(),
            catalog_errors: Vec::new(),
            remote_url: None,
            last_fetch: None,
            pack_files: HashSet::new(),
            pending_native_confirm: None,
        };
        state.rescan_installed();
        state.load_local_catalogs();
        state
    }

    /// Re-scan `mods_dir` for installed mods. Preserves the
    /// enable/disable toggles the user already set in this session
    /// (by mod name); newly detected native mods start disabled
    /// (never auto-run).
    pub fn rescan_installed(&mut self) {
        let preserved: Vec<(String, bool)> = self
            .registry
            .entries
            .iter()
            .map(|e| (e.manifest.name.clone(), e.manifest.enabled))
            .collect();
        self.registry = ModRegistry::new();
        self.pack_files.clear();
        if !self.mods_dir.is_dir() {
            return;
        }
        let read = match std::fs::read_dir(&self.mods_dir) {
            Ok(r) => r,
            Err(_) => return,
        };
        for item in read.flatten() {
            let path = item.path();
            if path.is_dir() {
                let manifest_path = path.join("manifest.json");
                if manifest_path.is_file() {
                    self.add_installed_manifest(&manifest_path, &path);
                }
                continue;
            }
            let name = item.file_name().to_string_lossy().to_string();
            if name.ends_with(".zip") || name.ends_with(".sbmod") {
                self.add_pack_file(&path);
            }
        }
        for (name, enabled) in preserved {
            if self
                .registry
                .entries
                .iter()
                .any(|entry| entry.manifest.name == name && !entry.manifest.requires_opt_in())
            {
                self.registry.set_enabled(&name, enabled);
            }
        }
    }

    /// (Re)load every `*.json` file in `catalog_dir` as a local
    /// community catalog. Filesystem reads only — no network. Bad
    /// files are recorded in `catalog_errors` and skipped; the
    /// remote catalog (if fetched) is kept.
    pub fn load_local_catalogs(&mut self) {
        // Drop previously loaded local catalogs, keep the remote one.
        self.catalogs
            .retain(|c| matches!(c.source, CatalogSource::Remote(_)));
        self.catalog_errors.clear();
        if !self.catalog_dir.is_dir() {
            return;
        }
        let read = match std::fs::read_dir(&self.catalog_dir) {
            Ok(r) => r,
            Err(e) => {
                self.catalog_errors.push(format!(
                    "cannot read {}: {}",
                    self.catalog_dir.display(),
                    e
                ));
                return;
            }
        };
        let mut files: Vec<PathBuf> = read
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().map(|x| x == "json").unwrap_or(false))
            .collect();
        files.sort();
        for path in files {
            match CommunityCatalog::from_file(&path) {
                Ok(mut cat) => {
                    for err in cat.entry_errors.drain(..) {
                        self.catalog_errors
                            .push(format!("{}: {err}", path.display()));
                    }
                    self.catalogs.push(cat);
                }
                Err(e) => self.catalog_errors.push(format!("{}: {e}", path.display())),
            }
        }
    }

    /// Set the remote catalog URL. Validates the scheme only — it
    /// does NOT fetch anything. Pass `None` to clear it.
    pub fn set_remote_url(&mut self, url: Option<&str>) -> Result<(), String> {
        match url {
            None => {
                self.remote_url = None;
                Ok(())
            }
            Some(u) => {
                if !has_http_scheme(u) {
                    return Err(format!(
                        "remote catalog URL must be http:// or https://, got: {u}"
                    ));
                }
                self.remote_url = Some(u.to_string());
                Ok(())
            }
        }
    }

    /// Fetch the configured remote catalog — ONLY when the user
    /// explicitly calls this (never on startup, never in the
    /// background). Replaces any previously fetched remote catalog.
    /// Returns the number of entries loaded.
    pub fn fetch_remote_catalog(&mut self) -> Result<usize, String> {
        let url = self
            .remote_url
            .clone()
            .ok_or_else(|| "no remote catalog URL configured — set one first".to_string())?;
        let cat = CommunityCatalog::fetch(&url)?;
        let n = cat.entries.len();
        self.catalogs
            .retain(|c| !matches!(c.source, CatalogSource::Remote(_)));
        self.catalogs.push(cat);
        self.last_fetch = Some(format!("{url} ({n} entries; never claimed verified)"));
        Ok(n)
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
        let mut out = Vec::new();
        for cat in &self.catalogs {
            out.extend(cat.search(query, domain, tags));
        }
        out
    }

    /// Find a catalog entry by id or display name, with the index
    /// of the catalog that listed it.
    fn find_catalog_entry(&self, id_or_name: &str) -> Option<(usize, &CatalogEntry)> {
        for (i, cat) in self.catalogs.iter().enumerate() {
            if let Some(e) = cat.get(id_or_name) {
                return Some((i, e));
            }
        }
        None
    }

    /// Is a mod with this name installed?
    pub fn is_installed(&self, name: &str) -> bool {
        self.registry
            .entries
            .iter()
            .any(|e| e.manifest.name == name)
    }

    /// Every listing the UI shows: catalog entries first (with
    /// installed state), then installed mods that no catalog lists.
    pub fn listings(&self) -> Vec<BrowserListing> {
        let mut out: Vec<BrowserListing> = Vec::new();
        for cat in &self.catalogs {
            for entry in &cat.entries {
                let installed = self
                    .registry
                    .entries
                    .iter()
                    .find(|e| e.manifest.name == entry.name);
                out.push(BrowserListing {
                    trust: TrustInfo::for_catalog_entry(entry, cat.source.label()),
                    entry: entry.clone(),
                    in_catalog: true,
                    catalog_source: Some(cat.source.clone()),
                    installed: installed.is_some(),
                    installed_version: installed.map(|e| e.manifest.version.clone()),
                    installed_enabled: installed.map(|e| e.manifest.enabled),
                });
            }
        }
        for installed in &self.registry.entries {
            if out.iter().any(|l| l.entry.name == installed.manifest.name) {
                continue;
            }
            out.push(BrowserListing {
                trust: TrustInfo::for_installed(&installed.manifest),
                entry: catalog_entry_from_manifest(&installed.manifest),
                in_catalog: false,
                catalog_source: None,
                installed: true,
                installed_version: Some(installed.manifest.version.clone()),
                installed_enabled: Some(installed.manifest.enabled),
            });
        }
        out
    }

    /// Install a catalog pack by id or display name: resolve the
    /// pack bytes (local `file` first, else `download_url` — the
    /// download is this user-initiated install, not a background
    /// fetch), verify `sha256` when the entry declares one, then
    /// install via `engine_core::mods::install_pack` (traversal /
    /// overwrite guards) and rescan so the mod appears as installed.
    pub fn install(&mut self, id_or_name: &str, overwrite: bool) -> Result<ModEntry, String> {
        let (cat_idx, entry) = self
            .find_catalog_entry(id_or_name)
            .ok_or_else(|| format!("no catalog entry named '{id_or_name}'"))?;
        let entry = entry.clone();
        let bytes = self.pack_bytes_for(&self.catalogs[cat_idx], &entry)?;
        if let Some(sha) = &entry.sha256 {
            let actual = sha256_hex(&bytes);
            if actual != *sha {
                return Err(format!(
                    "pack '{}' failed SHA-256 verification: catalog says {sha}, downloaded bytes are {actual} — refusing to install",
                    entry.name
                ));
            }
        }
        let manifest = ModPack::inspect(&bytes)?.manifest;
        let mut mismatches = Vec::new();
        if entry.name != manifest.name {
            mismatches.push(format!(
                "name: catalog {:?}, pack {:?}",
                entry.name, manifest.name
            ));
        }
        if entry.version != manifest.version {
            mismatches.push(format!(
                "version: catalog {:?}, pack {:?}",
                entry.version, manifest.version
            ));
        }
        if entry.kind != manifest.kind {
            mismatches.push(format!(
                "kind: catalog {:?}, pack {:?}",
                entry.kind, manifest.kind
            ));
        }
        if entry.source != manifest.source {
            mismatches.push(format!(
                "source: catalog {:?}, pack {:?}",
                entry.source, manifest.source
            ));
        }
        if !mismatches.is_empty() {
            return Err(format!(
                "catalog entry '{}' does not match pack manifest ({}); refusing to install",
                entry.id,
                mismatches.join("; ")
            ));
        }
        self.install_pack_bytes(&bytes, overwrite)
    }

    /// Install a pack file from disk (e.g. a `.sbmod` the user
    /// downloaded themselves, or one sitting in `mods_dir`).
    pub fn install_local_pack_file(
        &mut self,
        pack_path: &Path,
        overwrite: bool,
    ) -> Result<ModEntry, String> {
        let bytes = std::fs::read(pack_path)
            .map_err(|e| format!("cannot read pack {}: {}", pack_path.display(), e))?;
        self.install_pack_bytes(&bytes, overwrite)
    }

    /// Install pack bytes via `engine_core::mods::install_pack`,
    /// then rescan installed mods. Guards (traversal, overwrite,
    /// manifest validation) live in engine-core, not here.
    pub fn install_pack_bytes(
        &mut self,
        bytes: &[u8],
        overwrite: bool,
    ) -> Result<ModEntry, String> {
        let entry = install_pack(bytes, &self.mods_dir, overwrite)?;
        self.rescan_installed();
        Ok(entry)
    }

    /// Uninstall an installed mod: delete its folder under
    /// `mods_dir` and drop it from the registry. Refuses to delete
    /// anything outside `mods_dir`, and refuses pack files (they are
    /// not installed mods — delete the file yourself).
    pub fn uninstall(&mut self, name: &str) -> Result<(), String> {
        let entry = self
            .registry
            .entries
            .iter()
            .find(|e| e.manifest.name == name)
            .ok_or_else(|| format!("no installed mod named '{name}'"))?;
        let path = std::fs::canonicalize(Path::new(&entry.path))
            .map_err(|e| format!("cannot resolve path for '{name}': {e}"))?;
        let mods = std::fs::canonicalize(&self.mods_dir)
            .map_err(|e| format!("cannot resolve mods dir: {e}"))?;
        if !path.starts_with(&mods) || path == mods {
            return Err(format!(
                "refusing to uninstall '{name}': its path {} is not inside the mods directory {}",
                path.display(),
                mods.display()
            ));
        }
        if path.is_dir() {
            std::fs::remove_dir_all(&path)
                .map_err(|e| format!("cannot remove {}: {}", path.display(), e))?;
        } else if path.is_file() {
            std::fs::remove_file(&path)
                .map_err(|e| format!("cannot remove {}: {}", path.display(), e))?;
        } else {
            return Err(format!(
                "cannot uninstall '{name}': {} does not exist",
                path.display()
            ));
        }
        self.registry.entries.retain(|e| e.manifest.name != name);
        if self.pending_native_confirm.as_deref() == Some(name) {
            self.pending_native_confirm = None;
        }
        Ok(())
    }

    /// Request to set an installed mod's enabled checkbox. Same
    /// gate as the editor's Mods panel: a native mod being enabled
    /// without `confirmed` returns `NeedsConfirmation` and changes
    /// nothing; everything else applies immediately.
    pub fn set_enabled(
        &mut self,
        name: &str,
        enabled: bool,
        confirmed: bool,
    ) -> Result<EnableOutcome, String> {
        let entry = self
            .registry
            .entries
            .iter()
            .find(|e| e.manifest.name == name)
            .ok_or_else(|| format!("no installed mod named '{name}'"))?;
        if enabled && entry.manifest.requires_opt_in() && !confirmed {
            self.pending_native_confirm = Some(name.to_string());
            return Ok(EnableOutcome::NeedsConfirmation {
                warning: trust_warning_for(entry),
            });
        }
        self.registry.set_enabled(name, enabled);
        if !enabled && self.pending_native_confirm.as_deref() == Some(name) {
            self.pending_native_confirm = None;
        }
        Ok(EnableOutcome::Applied)
    }

    /// Enable a native mod after the user explicitly confirmed the
    /// trust warning. Returns false if no matching confirmation is
    /// pending, or if the mod does not exist or is not native.
    pub fn confirm_enable_native(&mut self, name: &str) -> bool {
        if self.pending_native_confirm.as_deref() != Some(name) {
            return false;
        }
        let is_native = self
            .registry
            .entries
            .iter()
            .find(|e| e.manifest.name == name)
            .map(|e| e.manifest.requires_opt_in())
            .unwrap_or(false);
        if !is_native {
            return false;
        }
        self.registry.set_enabled(name, true);
        self.pending_native_confirm = None;
        true
    }

    /// The trust warning for a native mod, if `name` is one.
    pub fn warning_for(&self, name: &str) -> Option<String> {
        self.registry
            .entries
            .iter()
            .find(|e| e.manifest.name == name)
            .filter(|e| e.manifest.requires_opt_in())
            .map(trust_warning_for)
    }

    /// Resolve pack bytes for a catalog entry: a local `file`
    /// (relative to the catalog's directory) wins; otherwise the
    /// `download_url` is fetched — this is a user-initiated install,
    /// so the fetch is the user's action, not a background fetch.
    fn pack_bytes_for(
        &self,
        catalog: &CommunityCatalog,
        entry: &CatalogEntry,
    ) -> Result<Vec<u8>, String> {
        if let Some(file) = &entry.file {
            let path = catalog.base_dir.join(file);
            let base = std::fs::canonicalize(&catalog.base_dir).map_err(|e| {
                format!(
                    "cannot resolve catalog directory {}: {e}",
                    catalog.base_dir.display()
                )
            })?;
            let resolved = std::fs::canonicalize(&path)
                .map_err(|e| format!("cannot resolve pack file {}: {e}", path.display()))?;
            if !resolved.starts_with(&base) {
                return Err(format!(
                    "refusing pack file {} for '{}': resolved path is outside catalog directory {}",
                    path.display(),
                    entry.name,
                    catalog.base_dir.display()
                ));
            }
            return std::fs::read(&resolved).map_err(|e| {
                format!(
                    "cannot read pack file {} for '{}': {}",
                    path.display(),
                    entry.name,
                    e
                )
            });
        }
        if let Some(url) = &entry.download_url {
            #[cfg(not(target_family = "wasm"))]
            {
                return download_bytes(url, MAX_PACK_DOWNLOAD_BYTES);
            }
            #[cfg(target_family = "wasm")]
            {
                let _ = url;
                return Err(
                    "downloading a pack from a URL is not available on this WebAssembly target in v0.1; use a local catalog with a `file` entry"
                        .to_string(),
                );
            }
        }
        Err(format!(
            "catalog entry '{}' has no pack file or download URL — it is browse-only",
            entry.name
        ))
    }

    fn add_installed_manifest(&mut self, manifest_path: &Path, mod_path: &Path) {
        let text = match std::fs::read_to_string(manifest_path) {
            Ok(t) => t,
            Err(_) => return,
        };
        let mut manifest: ModManifest = match serde_json::from_str(&text) {
            Ok(m) => m,
            Err(_) => return,
        };
        if manifest.validate().is_err() {
            return;
        }
        // Native mods are NEVER auto-enabled on detection.
        if manifest.requires_opt_in() {
            manifest.enabled = false;
        }
        self.registry.add(ModEntry {
            manifest,
            folder: "mods".to_string(),
            path: mod_path.to_string_lossy().to_string(),
        });
    }

    fn add_pack_file(&mut self, path: &Path) {
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(_) => return,
        };
        if let Ok(pack) = ModPack::inspect(&bytes) {
            self.pack_files.insert(pack.manifest.name);
        }
    }
}

/// Synthesise a catalog entry for an installed mod that no catalog
/// lists, so `listings()` can show it with the same shape as
/// catalog rows. It is browse-only (no file / download URL) and
/// its trust info is computed from the manifest.
fn catalog_entry_from_manifest(manifest: &ModManifest) -> CatalogEntry {
    CatalogEntry {
        id: manifest
            .name
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || c == '-' || c == '_' {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect(),
        name: manifest.name.clone(),
        version: manifest.version.clone(),
        engine_version: manifest.engine_version.clone(),
        kind: manifest.kind,
        source: manifest.source,
        author: String::new(),
        description: manifest.description.clone(),
        tags: Vec::new(),
        domain: None,
        license: None,
        homepage: None,
        file: None,
        download_url: None,
        sha256: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn chunked_download_enforces_limit_while_streaming() {
        use std::net::TcpListener;
        use std::thread;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 1024];
            let _ = stream.read(&mut request);
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
            for _ in 0..8 {
                if stream.write_all(b"1000\r\n").is_err()
                    || stream.write_all(&vec![b'x'; 4096]).is_err()
                    || stream.write_all(b"\r\n").is_err()
                {
                    return;
                }
            }
            let _ = stream.write_all(b"0\r\n\r\n");
        });

        let error = download_bytes(&format!("http://{address}/large"), 1024).unwrap_err();
        assert!(error.contains("exceeds the 1024-byte limit"), "{error}");
        server.join().unwrap();
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn download_bytes_accepts_uppercase_http_scheme() {
        use std::net::TcpListener;
        use std::thread;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 1024];
            let _ = stream.read(&mut request);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .unwrap();
        });
        assert_eq!(
            download_bytes(&format!("HTTP://{address}/ok"), 8).unwrap(),
            b"ok"
        );
        server.join().unwrap();
    }

    fn tmp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("stanbeyond-mod-browser-{name}"));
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

    fn pack_bytes_with_extra(manifest: &str, extra_name: &str, extra: &[u8]) -> Vec<u8> {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buf);
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file("manifest.json", options).unwrap();
            zip.write_all(manifest.as_bytes()).unwrap();
            zip.start_file(extra_name, options).unwrap();
            zip.write_all(extra).unwrap();
            zip.finish().unwrap();
        }
        buf.into_inner()
    }

    /// Root layout: mods/ (install target) + mods/community/ (catalogs)
    /// + mods/community/packs/ (pack files the local catalog points
    /// at — catalog `file` refs stay under the catalog directory,
    /// so no `..` escapes are allowed).
    struct Fixture {
        root: PathBuf,
        mods_dir: PathBuf,
        catalog_dir: PathBuf,
        packs_dir: PathBuf,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let root = tmp_root(name);
            let mods_dir = root.join("mods");
            let catalog_dir = mods_dir.join("community");
            let packs_dir = catalog_dir.join("packs");
            std::fs::create_dir_all(&packs_dir).unwrap();
            Self {
                root,
                mods_dir,
                catalog_dir,
                packs_dir,
            }
        }

        fn write_pack(&self, file: &str, manifest: &str) -> Vec<u8> {
            let bytes = pack_bytes(manifest);
            std::fs::write(self.packs_dir.join(file), &bytes).unwrap();
            bytes
        }

        fn write_catalog(&self, json: &str) {
            std::fs::write(self.catalog_dir.join("catalog.json"), json).unwrap();
        }

        fn catalog_for(&self, entries_json: &str) -> String {
            format!(
                r#"{{"catalog": "Fixture Catalog", "catalog_version": 1,
                    "entries": [{entries_json}]}}"#
            )
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn local_catalog_loads_and_search_works() {
        let fx = Fixture::new("local-catalog");
        fx.write_catalog(&fx.catalog_for(
            r#"{"id": "golden-coin-pack", "name": "Golden Coin Pack",
                    "version": "1.0.0", "engine_version": "0.1.0",
                    "kind": "mod", "source": "json",
                    "description": "Adds a golden coin pickup.",
                    "tags": ["coins", "pickup"], "domain": "gameplay",
                    "file": "packs/golden-coin-pack.sbmod"},
                   {"id": "neon-sky", "name": "Neon Sky",
                    "version": "2.1.0", "engine_version": "0.1.0",
                    "kind": "mod", "source": "lua",
                    "description": "Neon skybox.",
                    "tags": ["sky"], "domain": "visuals",
                    "download_url": "https://example.com/packs/neon-sky.sbmod"}"#,
        ));
        let browser = ModBrowserState::new(fx.mods_dir.clone(), fx.catalog_dir.clone());
        assert_eq!(browser.catalogs.len(), 1);
        assert!(
            browser.catalog_errors.is_empty(),
            "{:?}",
            browser.catalog_errors
        );
        assert_eq!(browser.search("", None, &[]).len(), 2);
        assert_eq!(browser.search("coin", None, &[]).len(), 1);
        assert_eq!(browser.search("", Some("visuals"), &[]).len(), 1);
        assert_eq!(browser.search("", None, &["sky"]).len(), 1);
        // Nothing installed yet: all listings available, none verified.
        let listings = browser.listings();
        assert_eq!(listings.len(), 2);
        assert!(listings.iter().all(|l| !l.installed));
        assert!(listings.iter().all(|l| !l.trust.verified));
        assert!(listings.iter().all(|l| l.in_catalog));
        assert!(listings[0].trust.origin.starts_with("local catalog"));
    }

    #[test]
    fn malformed_local_catalog_is_recorded_not_fatal() {
        let fx = Fixture::new("bad-catalog");
        std::fs::write(fx.catalog_dir.join("bad.json"), "{not json").unwrap();
        fx.write_catalog(&fx.catalog_for(
            r#"{"id": "good", "name": "Good", "version": "1.0.0",
                "engine_version": "0.1.0", "kind": "mod", "source": "json"}"#,
        ));
        let browser = ModBrowserState::new(fx.mods_dir.clone(), fx.catalog_dir.clone());
        assert_eq!(browser.catalogs.len(), 1, "good catalog still loads");
        assert_eq!(browser.catalog_errors.len(), 1);
        assert!(browser.catalog_errors[0].contains("bad.json"));
        assert_eq!(browser.search("", None, &[]).len(), 1);
    }

    #[test]
    fn install_from_local_catalog_end_to_end() {
        let fx = Fixture::new("install-e2e");
        let bytes = fx.write_pack("golden-coin-pack.sbmod", &json_manifest("Golden Coin Pack"));
        let sha = sha256_hex(&bytes);
        fx.write_catalog(&fx.catalog_for(&format!(
            r#"{{"id": "golden-coin-pack", "name": "Golden Coin Pack",
                "version": "1.0.0", "engine_version": "0.1.0",
                "kind": "mod", "source": "json",
                "description": "Adds a golden coin pickup.",
                "tags": ["coins"], "domain": "gameplay",
                "file": "packs/golden-coin-pack.sbmod",
                "sha256": "{sha}"}}"#
        )));
        let mut browser = ModBrowserState::new(fx.mods_dir.clone(), fx.catalog_dir.clone());
        assert!(!browser.is_installed("Golden Coin Pack"));
        let entry = browser.install("golden-coin-pack", false).unwrap();
        assert_eq!(entry.manifest.name, "Golden Coin Pack");
        assert!(fx
            .mods_dir
            .join("Golden-Coin-Pack")
            .join("manifest.json")
            .exists());
        assert!(fx
            .mods_dir
            .join("Golden-Coin-Pack")
            .join("assets/coin.png")
            .exists());
        assert!(browser.is_installed("Golden Coin Pack"));
        // Listing now shows installed + installed version, still unverified.
        let listing = browser
            .listings()
            .into_iter()
            .find(|l| l.entry.id == "golden-coin-pack")
            .unwrap();
        assert!(listing.installed);
        assert_eq!(listing.installed_version.as_deref(), Some("1.0.0"));
        assert!(!listing.trust.verified);
        // Second install without overwrite is refused.
        assert!(browser.install("golden-coin-pack", false).is_err());
        assert!(browser.install("golden-coin-pack", true).is_ok());
    }

    #[test]
    fn catalog_install_refuses_manifest_identity_and_source_mismatches() {
        let fx = Fixture::new("catalog-identity-mismatch");
        let bytes = fx.write_pack("actual-pack.sbmod", &json_manifest("Actual Pack"));
        let cases = [
            ("Other Pack", "1.0.0", "mod", "json", "name:"),
            ("Actual Pack", "2.0.0", "mod", "json", "version:"),
            ("Actual Pack", "1.0.0", "addon", "json", "kind:"),
            ("Actual Pack", "1.0.0", "mod", "native", "source:"),
        ];

        for (name, version, kind, source, mismatch) in cases {
            let sha = sha256_hex(&bytes);
            fx.write_catalog(&fx.catalog_for(&format!(
                r#"{{"id":"actual-pack","name":"{name}","version":"{version}",
                    "engine_version":"0.1.0","kind":"{kind}","source":"{source}",
                    "file":"packs/actual-pack.sbmod","sha256":"{sha}"}}"#
            )));
            let mut browser = ModBrowserState::new(fx.mods_dir.clone(), fx.catalog_dir.clone());
            let error = browser.install("actual-pack", false).unwrap_err();
            assert!(error.contains(mismatch), "expected {mismatch} in {error}");
            assert!(
                !browser.is_installed("Actual Pack"),
                "mismatched pack must not be installed"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn local_catalog_pack_symlink_cannot_escape_catalog_directory() {
        let fx = Fixture::new("symlink-outside");
        let outside = fx.root.join("outside.sbmod");
        std::fs::write(&outside, pack_bytes(&json_manifest("Outside Pack"))).unwrap();
        std::os::unix::fs::symlink(&outside, fx.packs_dir.join("outside.sbmod")).unwrap();
        fx.write_catalog(&fx.catalog_for(
            r#"{"id":"outside","name":"Outside Pack","version":"1.0.0",
                "engine_version":"0.1.0","kind":"mod","source":"json",
                "file":"packs/outside.sbmod"}"#,
        ));
        let mut browser = ModBrowserState::new(fx.mods_dir.clone(), fx.catalog_dir.clone());
        let error = browser.install("outside", false).unwrap_err();
        assert!(error.contains("outside catalog directory"), "{error}");
        assert!(!browser.is_installed("Outside Pack"));
    }

    #[test]
    fn sha256_mismatch_refuses_install() {
        let fx = Fixture::new("sha-mismatch");
        fx.write_pack("golden-coin-pack.sbmod", &json_manifest("Golden Coin Pack"));
        fx.write_catalog(&fx.catalog_for(
            r#"{"id": "golden-coin-pack", "name": "Golden Coin Pack",
                "version": "1.0.0", "engine_version": "0.1.0",
                "kind": "mod", "source": "json",
                "file": "packs/golden-coin-pack.sbmod",
                "sha256": "0000000000000000000000000000000000000000000000000000000000000000"}"#,
        ));
        let mut browser = ModBrowserState::new(fx.mods_dir.clone(), fx.catalog_dir.clone());
        let err = browser.install("golden-coin-pack", false).unwrap_err();
        assert!(err.contains("SHA-256 verification"), "got: {err}");
        assert!(!browser.is_installed("Golden Coin Pack"));
        assert!(!fx.mods_dir.join("Golden-Coin-Pack").exists());
    }

    #[test]
    fn enable_disable_round_trips() {
        let fx = Fixture::new("toggle");
        fx.write_pack("coin.sbmod", &json_manifest("Coin Pack"));
        fx.write_catalog(&fx.catalog_for(
            r#"{"id": "coin", "name": "Coin Pack", "version": "1.0.0",
                "engine_version": "0.1.0", "kind": "mod", "source": "json",
                "file": "packs/coin.sbmod"}"#,
        ));
        let mut browser = ModBrowserState::new(fx.mods_dir.clone(), fx.catalog_dir.clone());
        browser.install("coin", false).unwrap();
        assert_eq!(
            browser.set_enabled("Coin Pack", false, false).unwrap(),
            EnableOutcome::Applied
        );
        assert!(browser.registry.enabled().is_empty());
        assert_eq!(
            browser.set_enabled("Coin Pack", true, false).unwrap(),
            EnableOutcome::Applied
        );
        assert_eq!(browser.registry.enabled().len(), 1);
        assert!(browser.set_enabled("No Such Mod", true, false).is_err());
    }

    #[test]
    fn native_pack_requires_explicit_confirmation() {
        let fx = Fixture::new("native-gate");
        fx.write_pack("cool.sbmod", &native_manifest("Cool DLL"));
        fx.write_catalog(&fx.catalog_for(
            r#"{"id": "cool", "name": "Cool DLL", "version": "1.0.0",
                "engine_version": "0.1.0", "kind": "mod", "source": "native",
                "file": "packs/cool.sbmod"}"#,
        ));
        let mut browser = ModBrowserState::new(fx.mods_dir.clone(), fx.catalog_dir.clone());
        browser.install("cool", false).unwrap();
        // Installed native mods start DISABLED (never auto-run).
        assert!(browser.registry.enabled_native().is_empty());
        assert!(
            !browser.confirm_enable_native("Cool DLL"),
            "a native mod cannot be confirmed before its warning was requested"
        );
        assert!(browser.registry.enabled_native().is_empty());
        assert!(browser.pending_native_confirm.is_none());
        let listing = browser
            .listings()
            .into_iter()
            .find(|l| l.entry.id == "cool")
            .unwrap();
        assert!(listing.trust.requires_opt_in);
        assert!(!listing.trust.sandboxed);
        assert!(!listing.trust.verified);
        // Unconfirmed enable: refused with the warning, still disabled.
        let outcome = browser.set_enabled("Cool DLL", true, false).unwrap();
        match outcome {
            EnableOutcome::NeedsConfirmation { warning } => {
                assert!(warning.contains("TRUSTED CODE WARNING"));
                assert!(warning.contains("Cool DLL"));
                assert!(warning.contains("cool.dll"));
                assert!(warning.contains("stanbeyond_register"));
            }
            other => panic!("expected NeedsConfirmation, got {other:?}"),
        }
        assert_eq!(browser.pending_native_confirm.as_deref(), Some("Cool DLL"));
        assert!(browser.registry.enabled_native().is_empty());
        // Explicit confirmation enables it.
        assert!(browser.confirm_enable_native("Cool DLL"));
        assert_eq!(browser.registry.enabled_native().len(), 1);
        assert!(browser.pending_native_confirm.is_none());
        // Disabling needs no confirmation.
        assert_eq!(
            browser.set_enabled("Cool DLL", false, false).unwrap(),
            EnableOutcome::Applied
        );
        assert!(browser.registry.enabled_native().is_empty());
        // Confirming a non-native / unknown mod is a no-op false.
        assert!(!browser.confirm_enable_native("Nope"));
    }

    #[test]
    fn rescan_never_restores_native_enabled_state_but_preserves_sandboxed_state() {
        let fx = Fixture::new("rescan-enabled");
        let native_dir = fx.mods_dir.join("native");
        let json_dir = fx.mods_dir.join("json");
        std::fs::create_dir_all(&native_dir).unwrap();
        std::fs::create_dir_all(&json_dir).unwrap();
        let mut native: ModManifest = serde_json::from_str(&native_manifest("Native")).unwrap();
        native.enabled = true;
        std::fs::write(
            native_dir.join("manifest.json"),
            serde_json::to_vec(&native).unwrap(),
        )
        .unwrap();
        let mut sandboxed: ModManifest = serde_json::from_str(&json_manifest("Sandboxed")).unwrap();
        sandboxed.enabled = true;
        std::fs::write(
            json_dir.join("manifest.json"),
            serde_json::to_vec(&sandboxed).unwrap(),
        )
        .unwrap();
        let mut browser = ModBrowserState::new(fx.mods_dir.clone(), fx.catalog_dir.clone());
        browser.set_enabled("Native", true, true).unwrap();
        browser.set_enabled("Sandboxed", false, false).unwrap();
        // Simulate on-disk manifests retaining the native user's prior true value.
        browser.rescan_installed();
        assert!(
            !browser
                .registry
                .entries
                .iter()
                .find(|e| e.manifest.name == "Native")
                .unwrap()
                .manifest
                .enabled
        );
        assert!(
            !browser
                .registry
                .entries
                .iter()
                .find(|e| e.manifest.name == "Sandboxed")
                .unwrap()
                .manifest
                .enabled
        );
    }

    #[test]
    fn invalid_and_corrupt_packs_are_rejected() {
        let fx = Fixture::new("corrupt");
        // A catalog entry pointing at a non-zip file.
        std::fs::write(fx.packs_dir.join("not-a-pack.sbmod"), b"this is not a zip").unwrap();
        fx.write_catalog(&fx.catalog_for(
            r#"{"id": "bad", "name": "Bad Pack", "version": "1.0.0",
                "engine_version": "0.1.0", "kind": "mod", "source": "json",
                "file": "packs/not-a-pack.sbmod"}"#,
        ));
        let mut browser = ModBrowserState::new(fx.mods_dir.clone(), fx.catalog_dir.clone());
        let err = browser.install("bad", false).unwrap_err();
        assert!(err.contains("not a mod pack"), "got: {err}");
        assert!(!browser.is_installed("Bad Pack"));
        // A zip with no manifest.json at the root.
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buf);
            zip.start_file("mod.json", zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"{}").unwrap();
            zip.finish().unwrap();
        }
        let err = browser
            .install_pack_bytes(&buf.into_inner(), false)
            .unwrap_err();
        assert!(err.contains("no manifest.json"), "got: {err}");
        // A browse-only entry (no file, no URL) cannot be installed.
        fx.write_catalog(&fx.catalog_for(
            r#"{"id": "browse-only", "name": "Browse Only", "version": "0.5.0",
                "engine_version": "0.1.0", "kind": "mod", "source": "json"}"#,
        ));
        browser.load_local_catalogs();
        let err = browser.install("browse-only", false).unwrap_err();
        assert!(err.contains("browse-only"), "got: {err}");
    }

    #[test]
    fn traversal_and_overwrite_guards_hold() {
        let fx = Fixture::new("guards");
        // Pack with a traversal entry: engine-core's install_pack
        // must refuse it, and nothing may escape mods_dir.
        let evil = pack_bytes_with_extra(&json_manifest("Evil Pack"), "../evil.txt", b"escaped");
        let err = ModBrowserState::new(fx.mods_dir.clone(), fx.catalog_dir.clone())
            .install_pack_bytes(&evil, false)
            .unwrap_err();
        assert!(err.contains("traversal"), "got: {err}");
        assert!(!fx.root.join("evil.txt").exists());
        assert!(!fx.mods_dir.join("evil.txt").exists());
        // Overwrite guard: install once, then again without overwrite.
        let mut browser = ModBrowserState::new(fx.mods_dir.clone(), fx.catalog_dir.clone());
        let good = pack_bytes(&json_manifest("Good Pack"));
        browser.install_pack_bytes(&good, false).unwrap();
        let err = browser.install_pack_bytes(&good, false).unwrap_err();
        assert!(err.contains("already installed"), "got: {err}");
        assert!(browser.install_pack_bytes(&good, true).is_ok());
    }

    #[test]
    fn uninstall_removes_folder_and_registry_entry() {
        let fx = Fixture::new("uninstall");
        fx.write_pack("coin.sbmod", &json_manifest("Coin Pack"));
        fx.write_catalog(&fx.catalog_for(
            r#"{"id": "coin", "name": "Coin Pack", "version": "1.0.0",
                "engine_version": "0.1.0", "kind": "mod", "source": "json",
                "file": "packs/coin.sbmod"}"#,
        ));
        let mut browser = ModBrowserState::new(fx.mods_dir.clone(), fx.catalog_dir.clone());
        browser.install("coin", false).unwrap();
        assert!(browser.is_installed("Coin Pack"));
        browser.uninstall("Coin Pack").unwrap();
        assert!(!browser.is_installed("Coin Pack"));
        assert!(!fx.mods_dir.join("Coin-Pack").exists());
        // Listing still shows the catalog entry, now as available.
        let listing = browser
            .listings()
            .into_iter()
            .find(|l| l.entry.id == "coin")
            .unwrap();
        assert!(!listing.installed);
        assert!(listing.installed_version.is_none());
        // Unknown mod: error.
        assert!(browser.uninstall("No Such Mod").is_err());
    }

    #[test]
    fn uninstall_refuses_paths_outside_mods_dir() {
        let fx = Fixture::new("uninstall-guard");
        let mut browser = ModBrowserState::new(fx.mods_dir.clone(), fx.catalog_dir.clone());
        // Hand-craft a registry entry whose path lives outside mods/.
        let outside = fx.root.join("elsewhere");
        std::fs::create_dir_all(&outside).unwrap();
        let mut manifest: ModManifest =
            serde_json::from_str(&json_manifest("Outside Mod")).unwrap();
        manifest.enabled = true;
        browser.registry.add(ModEntry {
            manifest,
            folder: "mods".to_string(),
            path: outside.to_string_lossy().to_string(),
        });
        let err = browser.uninstall("Outside Mod").unwrap_err();
        assert!(err.contains("not inside the mods directory"), "got: {err}");
        assert!(outside.exists(), "outside dir must NOT have been deleted");
    }

    #[test]
    fn uninstall_refuses_parent_traversal_path() {
        let fx = Fixture::new("uninstall-traversal");
        let mut browser = ModBrowserState::new(fx.mods_dir.clone(), fx.catalog_dir.clone());
        let outside = fx.root.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let mut manifest: ModManifest =
            serde_json::from_str(&json_manifest("Traversal Mod")).unwrap();
        manifest.enabled = true;
        browser.registry.add(ModEntry {
            manifest,
            folder: "mods".to_string(),
            path: fx.mods_dir.join("../outside").to_string_lossy().to_string(),
        });
        let result = browser.uninstall("Traversal Mod");
        assert!(result.is_err(), "must reject a path escaping mods_dir");
        assert!(outside.exists(), "outside dir must NOT have been deleted");
    }

    #[test]
    fn pack_files_in_mods_dir_are_noted_not_installed() {
        let fx = Fixture::new("pack-files");
        std::fs::write(
            fx.mods_dir.join("dropped.sbmod"),
            pack_bytes(&json_manifest("Dropped Pack")),
        )
        .unwrap();
        std::fs::write(fx.mods_dir.join("broken.zip"), b"not a zip").unwrap();
        let browser = ModBrowserState::new(fx.mods_dir.clone(), fx.catalog_dir.clone());
        assert!(browser.pack_files.contains("Dropped Pack"));
        assert!(!browser.pack_files.contains("broken.zip"));
        assert!(!browser.is_installed("Dropped Pack"));
        // The dropped pack installs from its file path.
        let mut browser = browser;
        browser
            .install_local_pack_file(&fx.mods_dir.join("dropped.sbmod"), false)
            .unwrap();
        assert!(browser.is_installed("Dropped Pack"));
    }

    #[test]
    fn installed_mod_without_catalog_entry_still_lists() {
        let fx = Fixture::new("installed-only");
        fx.write_pack("coin.sbmod", &json_manifest("Coin Pack"));
        let mut browser = ModBrowserState::new(fx.mods_dir.clone(), fx.catalog_dir.clone());
        browser
            .install_local_pack_file(&fx.packs_dir.join("coin.sbmod"), false)
            .unwrap();
        let listings = browser.listings();
        assert_eq!(listings.len(), 1);
        assert!(!listings[0].in_catalog);
        assert!(listings[0].catalog_source.is_none());
        assert!(listings[0].installed);
        assert_eq!(listings[0].entry.name, "Coin Pack");
        assert!(!listings[0].trust.verified);
        assert!(listings[0].trust.origin.contains("not in any catalog"));
    }

    #[test]
    fn remote_url_must_be_http_and_fetch_needs_a_url() {
        let fx = Fixture::new("remote-config");
        let mut browser = ModBrowserState::new(fx.mods_dir.clone(), fx.catalog_dir.clone());
        // No URL configured: fetching is a clear error, not a fetch.
        assert!(browser.fetch_remote_catalog().is_err());
        assert!(browser.last_fetch.is_none());
        // Bad schemes rejected; http/https accepted — and setting one
        // still fetches nothing (catalogs unchanged).
        assert!(browser
            .set_remote_url(Some("ftp://example.com/c.json"))
            .is_err());
        assert!(browser
            .set_remote_url(Some("file:///etc/catalog.json"))
            .is_err());
        assert!(browser
            .set_remote_url(Some("https://example.com/catalog.json"))
            .is_ok());
        assert_eq!(browser.catalogs.len(), 0, "setting a URL fetches nothing");
        assert!(browser.set_remote_url(None).is_ok());
        assert!(browser.remote_url.is_none());
    }

    #[test]
    fn remote_url_accepts_uppercase_http_scheme() {
        let fx = Fixture::new("remote-uppercase-scheme");
        let mut browser = ModBrowserState::new(fx.mods_dir.clone(), fx.catalog_dir.clone());
        assert!(browser
            .set_remote_url(Some("HTTP://example.com/catalog.json"))
            .is_ok());
        assert!(browser
            .set_remote_url(Some("HTTPS://example.com/catalog.json"))
            .is_ok());
        assert!(browser
            .set_remote_url(Some("HTTPS:example.com/catalog.json"))
            .is_err());
    }

    #[test]
    fn sha256_hex_is_stable_lowercase() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(to_hex(&[0xab, 0x00, 0xff]), "ab00ff");
    }

    // --- Live-network tests (Phase 2b) ---
    //
    // These need the internet, so they are #[ignore]d in the normal
    // run. Run them explicitly:
    //   cargo test -p mod-browser --lib -- --ignored live_
    // Proven live 2026-12-04 in this VM: the gitignore fetch
    // returns 200 with real content; the repo-catalog fetch
    // returns HTTP 404 because the stanbeyond-spark repo is not
    // published yet (it ships after v0.1.0) — see the second test.

    /// Diagnostic for the live-fetch path: prints the FULL reqwest
    /// error chain for an HTTPS fetch (and a plain-HTTP fetch) so a
    /// failure says whether it is DNS, proxy, or TLS. Run with:
    ///   cargo test -p mod-browser --lib -- --ignored live_diagnose --nocapture
    /// Keep this test: it is the tool for the next time the VM's
    /// egress proxy changes.
    #[test]
    #[ignore]
    fn live_diagnose_reqwest_error_chain() {
        use std::error::Error as _;
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(60))
            .user_agent("STANBEYOND-Spark-mod-browser/0.1")
            .build()
            .unwrap();
        for url in [
            "https://raw.githubusercontent.com/github/gitignore/main/Rust.gitignore",
            "http://example.com/",
        ] {
            match client.get(url).send() {
                Ok(resp) => {
                    println!("DIAG {url} -> HTTP {}", resp.status());
                }
                Err(e) => {
                    println!("DIAG {url} -> error: {e}");
                    let mut src = e.source();
                    let mut depth = 0;
                    while let Some(s) = src {
                        depth += 1;
                        println!("DIAG   cause[{depth}]: {s}");
                        src = s.source();
                    }
                    println!(
                        "DIAG   is_timeout={} is_connect={} is_request={}",
                        e.is_timeout(),
                        e.is_connect(),
                        e.is_request()
                    );
                }
            }
        }
        println!(
            "DIAG env: https_proxy set={} http_proxy set={}",
            std::env::var("https_proxy").is_ok(),
            std::env::var("http_proxy").is_ok()
        );
    }

    /// A real public file over HTTPS through the real code path
    /// (`download_bytes` — the same helper `fetch_remote_catalog`
    /// and pack installs use). The URL is the Rust `.gitignore`
    /// from github/gitignore: small, stable, and unmistakable
    /// content (`target/`, `**/*.rs.bk`, `# Generated by Cargo`).
    #[test]
    #[ignore]
    fn live_download_bytes_fetches_a_real_public_file() {
        let url = "https://raw.githubusercontent.com/github/gitignore/main/Rust.gitignore";
        let bytes = download_bytes(url, 1_000_000)
            .unwrap_or_else(|e| panic!("live fetch of {url} must succeed, got: {e}"));
        assert!(!bytes.is_empty(), "live fetch returned no bytes");
        let text = String::from_utf8(bytes).expect("gitignore must be UTF-8");
        assert!(text.contains("target"), "unexpected live content: {text:?}");
        assert!(
            text.contains("**/*.rs.bk"),
            "unexpected live content: {text:?}"
        );
        assert!(
            text.starts_with("# Generated by Cargo"),
            "unexpected live content: {text:?}"
        );
    }

    /// The repo's own community catalog over HTTPS through the
    /// real code path (`ModBrowserState::fetch_remote_catalog`).
    /// The stanbeyond-spark repo is NOT published yet, so the live
    /// result today is HTTP 404 — and the test pins that the
    /// failure is a clear, named 404 (not a hang, not a panic, not
    /// a misparse). Once the repo ships with a catalog at this
    /// path, the same test passes via the Ok branch with the real
    /// entry count. Either way it proves the live fetch ran.
    #[test]
    #[ignore]
    fn live_remote_catalog_fetch_reports_the_repo_catalog_status() {
        let fx = Fixture::new("live-remote-catalog");
        let mut browser = ModBrowserState::new(fx.mods_dir.clone(), fx.catalog_dir.clone());
        browser
            .set_remote_url(Some(
                "https://raw.githubusercontent.com/PropTheRtRevDrSirStanleyG05/stanbeyond-spark/main/mods/community/catalog.json",
            ))
            .unwrap();
        match browser.fetch_remote_catalog() {
            Ok(n) => {
                assert!(
                    browser
                        .catalogs
                        .iter()
                        .any(|c| matches!(c.source, CatalogSource::Remote(_))),
                    "a successful live fetch must register a remote catalog ({n} entries)"
                );
            }
            Err(e) => {
                assert!(
                    e.contains("404"),
                    "live catalog fetch must fail with a clear HTTP 404 until the repo ships, got: {e}"
                );
            }
        }
    }
}
