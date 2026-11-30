//! Community catalog: the JSON index of `.sbmod` packs the browser
//! lists.
//!
//! A catalog is one JSON file, dropped into `mods/community/` by the
//! user (offline-first) or fetched from a user-configured remote URL
//! (only when the user asks — see `browser.rs`). Schema (see also
//! `README.md`):
//!
//! ```json
//! {
//!   "catalog": "STANBEYOND Spark community mod catalog",
//!   "catalog_version": 1,
//!   "source": "https://example.com/catalog.json",
//!   "entries": [
//!     {
//!       "id": "golden-coin-pack",
//!       "name": "Golden Coin Pack",
//!       "version": "1.0.0",
//!       "engine_version": "0.1.0",
//!       "kind": "mod",
//!       "source": "json",
//!       "author": "Example Author",
//!       "description": "Adds a golden coin pickup.",
//!       "tags": ["coins", "pickup"],
//!       "domain": "gameplay",
//!       "license": "MIT",
//!       "homepage": "https://example.com/coin-pack",
//!       "file": "packs/golden-coin-pack.sbmod",
//!       "download_url": "https://example.com/packs/golden-coin-pack.sbmod",
//!       "sha256": "0123... (64 hex chars)"
//!     }
//!   ]
//! }
//! ```
//!
//! Rules enforced at parse time:
//! * `id`, `name`, `version` must be non-empty.
//! * `engine_version` must be compatible with the engine
//!   (major.minor must match — see
//!   [`engine_core::mods::engine_version_compatible`]); an entry
//!   that fails this is skipped and recorded in
//!   [`CommunityCatalog::entry_errors`], it does not poison the
//!   whole catalog.
//! * `sha256`, when present, must be 64 lowercase hex characters.
//! * `download_url`, when present, must be `http://` or `https://`.
//! * `file`, when present, must be a relative path with no `..`
//!   (it is resolved against the directory holding the catalog
//!   file; remote catalogs cannot use `file`).
//! * An entry needs at least one of `file` / `download_url` to be
//!   installable; entries with neither are listed as browse-only
//!   and installing one is a clear error, not a silent no-op.
//! * A `verified` field in catalog JSON is IGNORED — community
//!   listings are never shown as verified (see `browser::TrustInfo`).

use engine_core::mods::{engine_version_compatible, ModKind, ModSource, ENGINE_VERSION};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub(crate) fn has_http_scheme(url: &str) -> bool {
    url.split_once("://")
        .map(|(scheme, remainder)| {
            let host = remainder
                .split(|character| matches!(character, '/' | '?' | '#'))
                .next()
                .unwrap_or_default();
            !host.is_empty()
                && (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        })
        .unwrap_or(false)
}

/// Current catalog schema version. Catalogs declaring a newer
/// `catalog_version` are rejected outright (we do not guess at a
/// future schema); older versions are accepted.
pub const CATALOG_VERSION: u32 = 1;

/// Maximum bytes accepted for a fetched remote catalog document.
pub const MAX_REMOTE_CATALOG_BYTES: u64 = 4 * 1024 * 1024;

/// Maximum bytes accepted for a downloaded `.sbmod` pack.
pub const MAX_PACK_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;

/// Where a catalog came from. Shown on every listing so the user
/// always knows the provenance of what they are looking at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogSource {
    /// A JSON file on disk: `mods/community/<file>.json`.
    Local(PathBuf),
    /// A remote URL, fetched only when the user asked.
    Remote(String),
}

impl CatalogSource {
    /// Human-readable provenance label, e.g.
    /// `local catalog mods/community/mods.json` or
    /// `remote catalog https://example.com/catalog.json`.
    pub fn label(&self) -> String {
        match self {
            CatalogSource::Local(p) => format!("local catalog {}", p.display()),
            CatalogSource::Remote(u) => format!("remote catalog {u}"),
        }
    }
}

fn current_engine_version() -> String {
    ENGINE_VERSION.to_string()
}

fn default_kind() -> ModKind {
    ModKind::Mod
}

fn default_source() -> ModSource {
    ModSource::Json
}

/// One pack listed in a community catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogEntry {
    /// Stable id, e.g. `"golden-coin-pack"`. Unique within a catalog.
    pub id: String,
    /// Display name — matched against the installed mod's manifest
    /// name to show installed-vs-available state.
    pub name: String,
    pub version: String,
    /// Engine version the pack was built for. Defaults to the
    /// running engine version when omitted.
    #[serde(default = "current_engine_version")]
    pub engine_version: String,
    #[serde(default = "default_kind")]
    pub kind: ModKind,
    #[serde(default = "default_source")]
    pub source: ModSource,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub description: String,
    /// Free-form tags, e.g. `["coins", "pickup"]`. Searchable and
    /// filterable.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Domain the pack belongs to, e.g. `"gameplay"`, `"visuals"`,
    /// `"audio"`, `"tools"`. Filterable; free-form (no closed list).
    #[serde(default)]
    pub domain: Option<String>,
    /// The pack's own licence, e.g. `"MIT"`. Informational only.
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub homepage: Option<String>,
    /// Pack file relative to the directory holding the catalog file
    /// (local catalogs only). E.g. `"packs/golden-coin-pack.sbmod"`.
    #[serde(default)]
    pub file: Option<String>,
    /// URL to download the `.sbmod` pack from.
    #[serde(default)]
    pub download_url: Option<String>,
    /// Expected SHA-256 of the pack bytes (64 hex chars). Checked
    /// before install when present; a mismatch refuses the install.
    #[serde(default)]
    pub sha256: Option<String>,
}

impl CatalogEntry {
    /// Validate one entry. Returns a human-readable error on failure.
    pub fn validate(&self) -> Result<(), String> {
        if self.id.trim().is_empty() {
            return Err("catalog entry: id is empty".to_string());
        }
        if self.name.trim().is_empty() {
            return Err(format!("catalog entry '{}': name is empty", self.id));
        }
        if self.version.trim().is_empty() {
            return Err(format!("catalog entry '{}': version is empty", self.id));
        }
        if !engine_version_compatible(&self.engine_version) {
            return Err(format!(
                "catalog entry '{}': engine version {} is not compatible with engine {} (major.minor must match)",
                self.id, self.engine_version, ENGINE_VERSION
            ));
        }
        if let Some(sha) = &self.sha256 {
            let ok = sha.len() == 64
                && sha
                    .chars()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase());
            if !ok {
                return Err(format!(
                    "catalog entry '{}': sha256 must be 64 lowercase hex characters",
                    self.id
                ));
            }
        }
        if let Some(url) = &self.download_url {
            if !has_http_scheme(url) {
                return Err(format!(
                    "catalog entry '{}': download_url must be http:// or https://",
                    self.id
                ));
            }
        }
        if let Some(f) = &self.file {
            let p = Path::new(f);
            if p.is_absolute() || f.contains("..") || f.starts_with('/') || f.starts_with('\\') {
                return Err(format!(
                    "catalog entry '{}': file must be a relative path with no '..'",
                    self.id
                ));
            }
        }
        Ok(())
    }

    /// True when the pack can actually be installed (a local file or
    /// a download URL is given). Entries without either are listed
    /// as browse-only.
    pub fn is_installable(&self) -> bool {
        self.file.is_some() || self.download_url.is_some()
    }

    /// Native packs run as full native code: they need the same
    /// explicit opt-in as any native mod. Derived from `source`,
    /// never from a catalog claim — a catalog cannot waive it.
    pub fn requires_opt_in(&self) -> bool {
        self.source == ModSource::Native
    }

    /// Case-insensitive substring match of `query` against the
    /// searchable text of this entry (id, name, author, description,
    /// tags). An empty query matches everything.
    pub fn matches_query(&self, query: &str) -> bool {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return true;
        }
        let haystack = format!(
            "{} {} {} {} {}",
            self.id,
            self.name,
            self.author,
            self.description,
            self.tags.join(" ")
        )
        .to_lowercase();
        haystack.contains(&q)
    }

    /// Case-insensitive domain match (`None` filter matches all).
    pub fn matches_domain(&self, domain: Option<&str>) -> bool {
        match (domain, &self.domain) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(want), Some(have)) => want.eq_ignore_ascii_case(have),
        }
    }

    /// True when the entry carries every requested tag
    /// (case-insensitive). No requested tags matches everything.
    pub fn matches_tags(&self, tags: &[&str]) -> bool {
        tags.iter()
            .all(|want| self.tags.iter().any(|have| have.eq_ignore_ascii_case(want)))
    }
}

/// A parsed community catalog: its entries plus the per-entry
/// problems found while parsing (bad entries are skipped, never
/// fatal to the whole catalog).
#[derive(Debug, Clone)]
pub struct CommunityCatalog {
    /// Title from the catalog's `"catalog"` field, or the file name
    /// / URL when absent.
    pub title: String,
    pub source: CatalogSource,
    /// Directory the catalog file lives in. Local `file` references
    /// resolve against this; empty for remote catalogs.
    pub base_dir: PathBuf,
    pub entries: Vec<CatalogEntry>,
    /// Entries that failed validation, with reasons. They are not
    /// listed and cannot be installed.
    pub entry_errors: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct RawCatalog {
    #[serde(default)]
    catalog: Option<String>,
    #[serde(default)]
    catalog_version: Option<u32>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    entries: Vec<serde_json::Value>,
}

impl CommunityCatalog {
    /// Parse catalog JSON. `source` records where the text came
    /// from (shown on every listing). A structurally invalid
    /// document (bad JSON, wrong top-level shape, newer
    /// `catalog_version`) is a hard error; individual bad entries
    /// are skipped into `entry_errors`.
    pub fn from_json(text: &str, source: CatalogSource) -> Result<Self, String> {
        let raw: RawCatalog =
            serde_json::from_str(text).map_err(|e| format!("invalid catalog JSON: {e}"))?;
        if let Some(v) = raw.catalog_version {
            if v > CATALOG_VERSION {
                return Err(format!(
                    "catalog version {v} is newer than supported version {CATALOG_VERSION}; refusing to guess at a future schema"
                ));
            }
        }
        let base_dir = match &source {
            CatalogSource::Local(p) => p.parent().map(|d| d.to_path_buf()).unwrap_or_default(),
            CatalogSource::Remote(_) => PathBuf::new(),
        };
        let title = raw.catalog.clone().unwrap_or_else(|| match &source {
            CatalogSource::Local(p) => p
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "local catalog".to_string()),
            CatalogSource::Remote(u) => u.clone(),
        });
        let mut entries = Vec::new();
        let mut entry_errors = Vec::new();
        for (i, value) in raw.entries.iter().enumerate() {
            let entry: CatalogEntry = match serde_json::from_value(value.clone()) {
                Ok(e) => e,
                Err(e) => {
                    entry_errors.push(format!("entry {i}: invalid entry JSON: {e}"));
                    continue;
                }
            };
            // A `file` reference in a remote catalog cannot resolve
            // to anything on disk — drop it (download_url may still
            // make the entry installable).
            if matches!(source, CatalogSource::Remote(_)) && entry.file.is_some() {
                let mut e = entry;
                e.file = None;
                match e.validate() {
                    Ok(()) => entries.push(e),
                    Err(err) => entry_errors.push(format!("entry {i} ('{}'): {err}", e.id)),
                }
                continue;
            }
            match entry.validate() {
                Ok(()) => entries.push(entry),
                Err(e) => entry_errors.push(format!("entry {i}: {e}")),
            }
        }
        let _ = raw.source; // informational only; `source` param is authoritative
        Ok(Self {
            title,
            source,
            base_dir,
            entries,
            entry_errors,
        })
    }

    /// Load a catalog from a JSON file on disk.
    pub fn from_file(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read catalog {}: {}", path.display(), e))?;
        Self::from_json(&text, CatalogSource::Local(path.to_path_buf()))
    }

    /// Fetch a catalog from a remote URL. Native targets only; on
    /// wasm32 this returns an error (no blocking HTTP client there).
    /// Called ONLY when the user explicitly asks for a remote fetch —
    /// never on startup, never in the background.
    pub fn fetch(url: &str) -> Result<Self, String> {
        #[cfg(not(target_family = "wasm"))]
        {
            let bytes = crate::browser::download_bytes(url, MAX_REMOTE_CATALOG_BYTES)?;
            let text = String::from_utf8(bytes)
                .map_err(|e| format!("remote catalog {url} is not valid UTF-8: {e}"))?;
            Self::from_json(&text, CatalogSource::Remote(url.to_string()))
        }
        #[cfg(target_family = "wasm")]
        {
            let _ = url;
            Err("remote catalog fetch is not available on this WebAssembly target in v0.1; use a local catalog file in mods/community/".to_string())
        }
    }

    /// Search this catalog: query (name/id/author/description/tags
    /// substring, case-insensitive), optional domain, required tags.
    /// Empty query + no filters returns every entry.
    pub fn search<'a>(
        &'a self,
        query: &str,
        domain: Option<&str>,
        tags: &[&str],
    ) -> Vec<&'a CatalogEntry> {
        self.entries
            .iter()
            .filter(|e| e.matches_query(query) && e.matches_domain(domain) && e.matches_tags(tags))
            .collect()
    }

    /// Find an entry by id or by display name.
    pub fn get(&self, id_or_name: &str) -> Option<&CatalogEntry> {
        self.entries
            .iter()
            .find(|e| e.id == id_or_name || e.name == id_or_name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog_json() -> String {
        r#"{
            "catalog": "Test Community Catalog",
            "catalog_version": 1,
            "entries": [
                {
                    "id": "golden-coin-pack", "name": "Golden Coin Pack",
                    "version": "1.0.0", "engine_version": "0.1.0",
                    "kind": "mod", "source": "json",
                    "author": "Example Author",
                    "description": "Adds a golden coin pickup.",
                    "tags": ["coins", "pickup"], "domain": "gameplay",
                    "license": "MIT",
                    "homepage": "https://example.com/coin-pack",
                    "file": "packs/golden-coin-pack.sbmod",
                    "download_url": "https://example.com/packs/golden-coin-pack.sbmod",
                    "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
                },
                {
                    "id": "neon-sky", "name": "Neon Sky",
                    "version": "2.1.0", "engine_version": "0.1.0",
                    "kind": "mod", "source": "lua",
                    "author": "Sky Team",
                    "description": "Neon skybox and lighting presets.",
                    "tags": ["sky", "visuals"], "domain": "visuals",
                    "download_url": "https://example.com/packs/neon-sky.sbmod"
                },
                {
                    "id": "browse-only", "name": "Browse Only Pack",
                    "version": "0.5.0", "engine_version": "0.1.0",
                    "kind": "mod", "source": "json",
                    "description": "Listed but with no file or URL."
                }
            ]
        }"#
        .to_string()
    }

    fn parse() -> CommunityCatalog {
        CommunityCatalog::from_json(
            &catalog_json(),
            CatalogSource::Local(PathBuf::from("mods/community/test.json")),
        )
        .unwrap()
    }

    #[test]
    fn valid_catalog_parses_with_all_entries() {
        let cat = parse();
        assert_eq!(cat.title, "Test Community Catalog");
        assert_eq!(cat.entries.len(), 3);
        assert!(cat.entry_errors.is_empty());
        assert_eq!(cat.entries[0].id, "golden-coin-pack");
        assert_eq!(cat.entries[0].tags, vec!["coins", "pickup"]);
        assert_eq!(cat.entries[0].domain.as_deref(), Some("gameplay"));
        assert!(cat.entries[0].is_installable());
        assert!(
            !cat.entries[2].is_installable(),
            "no file/URL = browse-only"
        );
        assert_eq!(
            cat.base_dir,
            PathBuf::from("mods/community"),
            "file refs resolve against the catalog dir"
        );
    }

    #[test]
    fn malformed_catalog_json_is_rejected() {
        let err = CommunityCatalog::from_json(
            "{not json",
            CatalogSource::Local(PathBuf::from("mods/community/bad.json")),
        )
        .unwrap_err();
        assert!(err.contains("invalid catalog JSON"), "got: {err}");
    }

    #[test]
    fn newer_catalog_version_is_rejected() {
        let json = r#"{"catalog_version": 99, "entries": []}"#;
        let err = CommunityCatalog::from_json(
            json,
            CatalogSource::Local(PathBuf::from("mods/community/future.json")),
        )
        .unwrap_err();
        assert!(err.contains("newer than supported"), "got: {err}");
    }

    #[test]
    fn bad_entry_is_skipped_not_fatal() {
        // One entry with an incompatible engine version + one with a
        // bad sha256 + one good entry: the catalog still loads with
        // only the good entry, and both problems are recorded.
        let json = r#"{
            "catalog_version": 1,
            "entries": [
                {"id": "good", "name": "Good", "version": "1.0.0",
                 "engine_version": "0.1.0", "kind": "mod", "source": "json"},
                {"id": "old-engine", "name": "Old Engine", "version": "1.0.0",
                 "engine_version": "9.9.0", "kind": "mod", "source": "json"},
                {"id": "bad-sha", "name": "Bad Sha", "version": "1.0.0",
                 "engine_version": "0.1.0", "kind": "mod", "source": "json",
                 "sha256": "not-a-sha"},
                {"id": "", "name": "No Id", "version": "1.0.0",
                 "engine_version": "0.1.0", "kind": "mod", "source": "json"}
            ]
        }"#;
        let cat = CommunityCatalog::from_json(
            json,
            CatalogSource::Local(PathBuf::from("mods/community/mixed.json")),
        )
        .unwrap();
        assert_eq!(cat.entries.len(), 1);
        assert_eq!(cat.entries[0].id, "good");
        assert_eq!(cat.entry_errors.len(), 3);
        assert!(cat.entry_errors.iter().any(|e| e.contains("old-engine")));
        assert!(cat.entry_errors.iter().any(|e| e.contains("bad-sha")));
    }

    #[test]
    fn entry_validation_rejects_bad_fields() {
        let mut entry: CatalogEntry = serde_json::from_str(
            r#"{"id": "x", "name": "X", "version": "1.0.0",
                "engine_version": "0.1.0", "kind": "mod", "source": "json"}"#,
        )
        .unwrap();
        assert!(entry.validate().is_ok());
        entry.download_url = Some("ftp://example.com/x.sbmod".to_string());
        assert!(entry.validate().is_err());
        entry.download_url = Some("https://example.com/x.sbmod".to_string());
        assert!(entry.validate().is_ok());
        entry.download_url = Some("HTTPS://example.com/x.sbmod".to_string());
        assert!(entry.validate().is_ok(), "HTTP scheme is case-insensitive");
        entry.download_url = Some("HTTP://example.com/x.sbmod".to_string());
        assert!(entry.validate().is_ok(), "HTTP scheme is case-insensitive");
        entry.file = Some("../escape.sbmod".to_string());
        assert!(entry.validate().is_err());
        entry.file = Some("/abs/path.sbmod".to_string());
        assert!(entry.validate().is_err());
        entry.file = Some("packs/x.sbmod".to_string());
        assert!(entry.validate().is_ok());
        entry.sha256 = Some("ABCDEF".to_string());
        assert!(entry.validate().is_err(), "uppercase / short sha rejected");
        entry.sha256 = Some("a".repeat(64));
        assert!(entry.validate().is_ok());
    }

    #[test]
    fn search_matches_query_domain_and_tags() {
        let cat = parse();
        // Query: substring across name/description/tags, case-insensitive.
        assert_eq!(cat.search("coin", None, &[]).len(), 1);
        assert_eq!(cat.search("COIN", None, &[]).len(), 1);
        assert_eq!(cat.search("neon", None, &[]).len(), 1);
        assert_eq!(cat.search("skybox", None, &[]).len(), 1);
        assert_eq!(cat.search("pickup", None, &[]).len(), 1, "tag text matches");
        assert_eq!(
            cat.search("author", None, &[]).len(),
            1,
            "author text matches"
        );
        assert_eq!(cat.search("zzz-no-match", None, &[]).len(), 0);
        assert_eq!(cat.search("", None, &[]).len(), 3, "empty query = all");
        // Domain filter.
        assert_eq!(cat.search("", Some("gameplay"), &[]).len(), 1);
        assert_eq!(
            cat.search("", Some("VISUALS"), &[]).len(),
            1,
            "domain is case-insensitive"
        );
        assert_eq!(cat.search("", Some("audio"), &[]).len(), 0);
        assert_eq!(cat.search("", Some("gameplay"), &["coins"]).len(), 1);
        // Tag filter: every requested tag must be present.
        assert_eq!(cat.search("", None, &["coins"]).len(), 1);
        assert_eq!(cat.search("", None, &["coins", "pickup"]).len(), 1);
        assert_eq!(cat.search("", None, &["coins", "sky"]).len(), 0);
        assert_eq!(
            cat.search("", None, &["VISUALS"]).len(),
            1,
            "tags case-insensitive"
        );
        // Combined.
        assert_eq!(cat.search("pack", Some("gameplay"), &[]).len(), 1);
        assert_eq!(cat.search("pack", Some("visuals"), &[]).len(), 0);
    }

    #[test]
    fn get_finds_by_id_or_name() {
        let cat = parse();
        assert_eq!(
            cat.get("golden-coin-pack").unwrap().name,
            "Golden Coin Pack"
        );
        assert_eq!(cat.get("Neon Sky").unwrap().id, "neon-sky");
        assert!(cat.get("nope").is_none());
    }

    #[test]
    fn native_entry_requires_opt_in_from_source_not_catalog() {
        let entry: CatalogEntry = serde_json::from_str(
            r#"{"id": "n", "name": "N", "version": "1.0.0",
                "engine_version": "0.1.0", "kind": "mod", "source": "native",
                "entry_point": "stanbeyond_register", "library": "n.dll"}"#,
        )
        .unwrap();
        assert!(entry.requires_opt_in());
        let json: CatalogEntry = serde_json::from_str(
            r#"{"id": "j", "name": "J", "version": "1.0.0",
                "engine_version": "0.1.0", "kind": "mod", "source": "json"}"#,
        )
        .unwrap();
        assert!(!json.requires_opt_in());
    }

    #[test]
    fn verified_field_in_catalog_json_is_ignored() {
        // A catalog that claims "verified": true must not change
        // anything — CatalogEntry has no such field, and trust is
        // computed in browser.rs (always false for community).
        let json = r#"{"catalog_version": 1, "entries": [
            {"id": "v", "name": "V", "version": "1.0.0",
             "engine_version": "0.1.0", "kind": "mod", "source": "json",
             "verified": true, "trust": "verified"}
        ]}"#;
        let cat = CommunityCatalog::from_json(
            json,
            CatalogSource::Local(PathBuf::from("mods/community/v.json")),
        )
        .unwrap();
        assert_eq!(cat.entries.len(), 1);
        // Unknown fields are ignored by serde: no verified state
        // survives into the entry.
        let round = serde_json::to_string(&cat.entries[0]).unwrap();
        assert!(!round.contains("verified"), "got: {round}");
    }

    #[test]
    fn remote_catalog_drops_local_file_refs() {
        let cat = CommunityCatalog::from_json(
            &catalog_json(),
            CatalogSource::Remote("https://example.com/catalog.json".to_string()),
        )
        .unwrap();
        let coin = cat.get("golden-coin-pack").unwrap();
        assert!(
            coin.file.is_none(),
            "remote catalogs cannot use local file refs"
        );
        assert!(coin.download_url.is_some(), "download URL survives");
        assert!(cat.base_dir.as_os_str().is_empty());
    }
}
