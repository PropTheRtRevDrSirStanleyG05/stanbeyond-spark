//! STANBEYOND Spark — asset-library crate (Phase 1, item 2)
//!
//! Built-in free asset library: one-click import from Kenney,
//! Quaternius and Poly Pizza. **CC0 only.** Every entry was verified
//! live on 2026-11-28 (page fetched, licence line read); see
//! `LICENSES.md` for the per-entry record. Anything not verified is
//! not in the catalogue — there is no "probably CC0" entry.
//!
//! Two download shapes exist, and the catalogue is honest about which
//! is which:
//! - [`DownloadKind::DirectFile`]: a stable direct file URL (Poly
//!   Pizza `static.poly.pizza` GLBs). [`download`] fetches it with the
//!   system `curl` and [`import`] hands the bytes to the
//!   [`importers`](importers) crate, which parses the GLB/OBJ.
//! - [`DownloadKind::PageOnly`]: Kenney and Quaternius packs are
//!   downloaded through a signed link / donation-gated button that
//!   cannot be fetched headlessly (Kenney's `/download-link/<hex>`
//!   endpoint returns 403 without a browser session; Quaternius pack
//!   pages likewise serve the zip from a button, not a stable URL).
//!   For those, [`download`] returns
//!   [`AssetError::NeedsBrowserDownload`] with the verified page URL
//!   instead of pretending a download happened. The editor should
//!   open that page for one-click download, then the user drops the
//!   zip into the project; the extracted GLB/OBJ/FBX then goes through
//!   the normal importers path. A future reqwest-based downloader
//!   (see README.md) does not change this: the signed link still
//!   needs a browser session.
//!
//! Licences: the catalogue itself is MIT OR Apache-2.0 (workspace
//! default); every *asset* in it is CC0 1.0 — public domain, no
//! attribution required. Poly Pizza is **per-model** CC0 or CC-BY:
//! only models whose own page says CC0 are listed here; CC-BY models
//! are excluded, not relabelled.

use importers::{import_bytes, ImportedModel};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// CC0 1.0 public-domain dedication (the licence every asset carries).
pub const CC0_LICENCE: &str = "CC0 1.0 Universal (Public Domain Dedication)";
/// The CC0 deed every entry points at.
pub const CC0_LICENCE_URL: &str = "https://creativecommons.org/publicdomain/zero/1.0/";
/// Date the catalogue entries were verified live (page fetched,
/// licence line read). Re-verify before a public release.
pub const CATALOGUE_VERIFIED_ON: &str = "2026-11-28";

/// Where an asset comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetSource {
    Kenney,
    Quaternius,
    PolyPizza,
}

impl AssetSource {
    pub fn as_str(self) -> &'static str {
        match self {
            AssetSource::Kenney => "kenney",
            AssetSource::Quaternius => "quaternius",
            AssetSource::PolyPizza => "poly_pizza",
        }
    }
    pub fn display_name(self) -> &'static str {
        match self {
            AssetSource::Kenney => "Kenney",
            AssetSource::Quaternius => "Quaternius",
            AssetSource::PolyPizza => "Poly Pizza",
        }
    }
    /// Home page of the source (for the editor's "browse more" link).
    pub fn home_url(self) -> &'static str {
        match self {
            AssetSource::Kenney => "https://kenney.nl/assets",
            AssetSource::Quaternius => "https://quaternius.com/",
            AssetSource::PolyPizza => "https://poly.pizza/",
        }
    }
}

/// What kind of asset this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetKind {
    Sprite,
    Model,
    Audio,
}

impl AssetKind {
    pub fn as_str(self) -> &'static str {
        match self {
            AssetKind::Sprite => "sprite",
            AssetKind::Model => "model",
            AssetKind::Audio => "audio",
        }
    }
}

/// How the asset can be downloaded (see module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadKind {
    /// A stable direct file URL — downloadable headlessly.
    DirectFile,
    /// Only a human-facing page; the file comes from a signed link
    /// or button that needs a browser session.
    PageOnly,
}

/// One catalogue entry. Every field is data, not a claim: `source_url`
/// is the page that was fetched to verify the entry, `download_url`
/// is the URL [`download`] actually fetches (a direct file for
/// [`DownloadKind::DirectFile`], the page itself for `PageOnly`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssetEntry {
    pub id: String,
    pub name: String,
    pub source: AssetSource,
    /// Verified listing page (fetched 2026-11-28, licence line read).
    pub source_url: String,
    /// URL download() uses; see [`DownloadKind`].
    pub download_url: String,
    pub download_kind: DownloadKind,
    pub kind: AssetKind,
    /// Always [`CC0_LICENCE`] in v0.1 — the catalogue is CC0-only.
    pub licence: String,
    pub licence_url: String,
    /// Search keywords, e.g. ["platformer", "tiles", "2d"].
    pub tags: Vec<String>,
    /// Short human description (what the pack/model is).
    pub description: String,
}

impl AssetEntry {
    /// File extension of the downloadable file, when it is a direct
    /// file (`glb` for the Poly Pizza GLBs; `None` for page-only
    /// packs, whose zip contents vary).
    pub fn file_extension(&self) -> Option<&'static str> {
        match self.download_kind {
            DownloadKind::DirectFile => {
                let path = self
                    .download_url
                    .split(|c| c == '?' || c == '#')
                    .next()
                    .unwrap_or_default();
                if path.ends_with(".glb") {
                    Some("glb")
                } else if path.ends_with(".obj") {
                    Some("obj")
                } else if path.ends_with(".zip") {
                    Some("zip")
                } else {
                    None
                }
            }
            DownloadKind::PageOnly => None,
        }
    }

    /// Cache file name inside the cache dir (stable per entry id).
    pub fn cache_file_name(&self) -> String {
        match self.file_extension() {
            Some(ext) => format!("{}.{}", self.id, ext),
            None => self.id.clone(),
        }
    }
}

fn e(
    id: &str,
    name: &str,
    source: AssetSource,
    source_url: &str,
    download_url: &str,
    download_kind: DownloadKind,
    kind: AssetKind,
    tags: &[&str],
    description: &str,
) -> AssetEntry {
    AssetEntry {
        id: id.to_string(),
        name: name.to_string(),
        source,
        source_url: source_url.to_string(),
        download_url: download_url.to_string(),
        download_kind,
        kind,
        licence: CC0_LICENCE.to_string(),
        licence_url: CC0_LICENCE_URL.to_string(),
        tags: tags.iter().map(|t| t.to_string()).collect(),
        description: description.to_string(),
    }
}

/// The full verified catalogue (13 entries, 2026-11-28).
///
/// Verification method per entry: the `source_url` page was fetched
/// with curl (browser UA) and the licence line read on the live page.
/// Kenney pages state "Creative Commons CC0" + "Download this package
/// … for free, CC0 licensed!"; Quaternius pages state CC0;
/// Poly Pizza model pages state "Public Domain (CC0)" / Licence
/// "CC0 1.0" in the page data, and their direct GLB URLs were
/// extracted from the same page. One candidate was REJECTED during
/// verification and is deliberately absent: Quaternius Ultimate
/// Vehicles (`quaternius.com/packs/ultimatevehicles.html`) returned
/// HTTP 404 on 2026-11-28 — the pack page no longer exists under
/// that URL, so it is not listed. Poly Pizza models whose page says
/// CC-BY are likewise excluded (per-model licences).
pub fn catalogue() -> Vec<AssetEntry> {
    vec![
        // ---- Kenney (page-only: signed download link, browser needed)
        e("kenney-tiny-dungeon", "Tiny Dungeon", AssetSource::Kenney,
            "https://kenney.nl/assets/tiny-dungeon",
            "https://kenney.nl/assets/tiny-dungeon", DownloadKind::PageOnly,
            AssetKind::Sprite, &["dungeon", "rpg", "roguelike", "tiles", "pixel", "2d", "top-down"],
            "130 tiny 16x16 pixel tiles: heroes, monsters, walls, items. 2D top-down dungeon pack."),
        e("kenney-platformer-art-deluxe", "Platformer Art Deluxe", AssetSource::Kenney,
            "https://kenney.nl/assets/platformer-art-deluxe",
            "https://kenney.nl/assets/platformer-art-deluxe", DownloadKind::PageOnly,
            AssetKind::Sprite, &["platformer", "tiles", "2d", "side-scroller"],
            "Deluxe 2D platformer art: tiles, characters, items, backgrounds."),
        e("kenney-blaster-kit", "Blaster Kit", AssetSource::Kenney,
            "https://kenney.nl/assets/blaster-kit",
            "https://kenney.nl/assets/blaster-kit", DownloadKind::PageOnly,
            AssetKind::Model, &["blaster", "weapon", "gun", "sci-fi", "3d", "shooter"],
            "3D blaster / sci-fi weapon kit (GLTF/FBX/OBJ) for shooters."),
        e("kenney-tiny-town", "Tiny Town", AssetSource::Kenney,
            "https://kenney.nl/assets/tiny-town",
            "https://kenney.nl/assets/tiny-town", DownloadKind::PageOnly,
            AssetKind::Sprite, &["town", "rpg", "overworld", "map", "pixel", "2d"],
            "130 tiny 16x16 pixel tiles: town, overworld map, buildings."),
        e("kenney-scribble-dungeons", "Scribble Dungeons", AssetSource::Kenney,
            "https://kenney.nl/assets/scribble-dungeons",
            "https://kenney.nl/assets/scribble-dungeons", DownloadKind::PageOnly,
            AssetKind::Sprite, &["dungeon", "rpg", "top-down", "2d", "scribble"],
            "256 hand-drawn 64x64 dungeon tiles, top-down RPG."),
        // ---- Quaternius (page-only: pack zip behind a page button)
        e("quaternius-ultimate-nature", "Ultimate Nature Pack", AssetSource::Quaternius,
            "https://quaternius.com/packs/ultimatenature.html",
            "https://quaternius.com/packs/ultimatenature.html", DownloadKind::PageOnly,
            AssetKind::Model, &["nature", "trees", "plants", "rocks", "environment", "3d"],
            "150 low-poly nature models: trees, plants, rocks (FBX/OBJ/Blend)."),
        e("quaternius-rpg-characters", "RPG Character Pack", AssetSource::Quaternius,
            "https://quaternius.com/packs/rpgcharacters.html",
            "https://quaternius.com/packs/rpgcharacters.html", DownloadKind::PageOnly,
            AssetKind::Model, &["characters", "rpg", "wizard", "warrior", "rogue", "3d"],
            "6 low-poly RPG characters: wizard, warrior, rogue, monk, ranger and more (FBX/OBJ/Blend/glTF)."),
        e("quaternius-modular-sci-fi-megakit", "Modular Sci-Fi Megakit", AssetSource::Quaternius,
            "https://quaternius.com/packs/modularscifimegakit.html",
            "https://quaternius.com/packs/modularscifimegakit.html", DownloadKind::PageOnly,
            AssetKind::Model, &["sci-fi", "modular", "interior", "corridor", "rooms", "3d"],
            "270+ modular sci-fi interior pieces: corridors, rooms, doors, floors, props (FBX/OBJ/glTF). Free CC0 tier is 60-70% of the pack; the rest is a paid tier — only the free tier is covered by this entry."),
        e("quaternius-platformer-game-kit", "Platformer Game Kit", AssetSource::Quaternius,
            "https://quaternius.com/packs/ultimateplatformer.html",
            "https://quaternius.com/packs/ultimateplatformer.html", DownloadKind::PageOnly,
            AssetKind::Model, &["platformer", "character", "enemies", "platforms", "3d"],
            "100+ models for a 3D platformer: animated character, enemies, modular platforms, mechanics (FBX/OBJ/glTF/Blend)."),
        // ---- Poly Pizza (direct GLB files, verified CC0 on the page)
        e("polypizza-desk", "Desk", AssetSource::PolyPizza,
            "https://poly.pizza/m/V86Go2rlnq",
            "https://static.poly.pizza/91c2bf8d-0876-4801-abd3-8dd5d017ecbd.glb", DownloadKind::DirectFile,
            AssetKind::Model, &["desk", "furniture", "office", "prop", "3d"],
            "Low-poly desk by Quaternius. Direct GLB download, verified CC0 on the model page."),
        e("polypizza-computer", "Computer", AssetSource::PolyPizza,
            "https://poly.pizza/m/emxvTSMKnt",
            "https://static.poly.pizza/44246bf0-aec9-494c-b4b0-47da40dfc40d.glb", DownloadKind::DirectFile,
            AssetKind::Model, &["computer", "pc", "office", "prop", "3d"],
            "Low-poly computer by Quaternius. Direct GLB download, verified CC0 on the model page."),
        e("polypizza-book", "Book", AssetSource::PolyPizza,
            "https://poly.pizza/m/JjaLifEZON",
            "https://static.poly.pizza/d93ff668-d9a3-42f9-b4f9-8124641f9b98.glb", DownloadKind::DirectFile,
            AssetKind::Model, &["book", "library", "prop", "3d"],
            "Low-poly book by Alperen. Direct GLB download, verified CC0 on the model page."),
        e("polypizza-adventurer", "Adventurer", AssetSource::PolyPizza,
            "https://poly.pizza/m/5EGWBMpuXq",
            "https://static.poly.pizza/bbe369ee-a686-42c7-adad-14356f5f2f15.glb", DownloadKind::DirectFile,
            AssetKind::Model, &["adventurer", "character", "hero", "rpg", "3d"],
            "Low-poly adventurer character by Quaternius. Direct GLB download, verified CC0 on the model page."),
    ]
}

/// Look an entry up by id.
pub fn by_id(id: &str) -> Option<AssetEntry> {
    catalogue().into_iter().find(|a| a.id == id)
}

/// Keyword search over name, description and tags (case-insensitive,
/// substring match on any word). An empty query returns the whole
/// catalogue. `domain` filters by source ("kenney", "quaternius",
/// "poly_pizza") and `kind` by asset kind; either may be `None`.
pub fn search(
    query: &str,
    source: Option<AssetSource>,
    kind: Option<AssetKind>,
) -> Vec<AssetEntry> {
    let q = query.trim().to_ascii_lowercase();
    let words: Vec<&str> = q.split_whitespace().collect();
    catalogue()
        .into_iter()
        .filter(|a| source.map_or(true, |s| a.source == s))
        .filter(|a| kind.map_or(true, |k| a.kind == k))
        .filter(|a| {
            if words.is_empty() {
                return true;
            }
            let hay = format!(
                "{} {} {}",
                a.name.to_ascii_lowercase(),
                a.description.to_ascii_lowercase(),
                a.tags.join(" ")
            );
            words.iter().all(|w| hay.contains(w))
        })
        .collect()
}

/// Default cache directory for downloaded assets:
/// `$STANBEYOND_ASSET_CACHE`, else `$HOME/.cache/stanbeyond/assets`.
/// The editor may pass its own dir to [`download`] instead.
pub fn default_cache_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("STANBEYOND_ASSET_CACHE") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home)
        .join(".cache")
        .join("stanbeyond")
        .join("assets")
}

#[derive(Debug, thiserror::Error)]
pub enum AssetError {
    #[error("asset '{id}' is not a direct download: open {page_url} in a browser to download it (one click, no account), then import the extracted file")]
    NeedsBrowserDownload { id: String, page_url: String },
    #[error(
        "unsafe asset download URL '{0}': only absolute HTTPS URLs without user-info are supported"
    )]
    InvalidDownloadUrl(String),
    #[error("network download failed for {url}: {detail}")]
    NetworkBlocked { url: String, detail: String },
    #[error("no download tool available: {detail}")]
    DownloaderMissing { detail: String },
    #[error("cache io error at {path}: {source}")]
    CacheIo {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("import failed for asset '{id}': {source}")]
    ImportFailed {
        id: String,
        #[source]
        source: importers::ImportError,
    },
    #[error("unknown asset id '{0}'")]
    UnknownId(String),
    #[error("invalid asset id '{0}': expected a non-empty identifier containing only ASCII letters, digits, '-' or '_'")]
    InvalidId(String),
}

static DOWNLOAD_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn download_temp_path(cache_dir: &Path, cache_file_name: &str) -> PathBuf {
    let sequence = DOWNLOAD_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    cache_dir.join(format!(
        ".{cache_file_name}.{}.{}.tmp",
        std::process::id(),
        sequence
    ))
}

fn open_download_temp(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

fn create_download_temp(
    cache_dir: &Path,
    cache_file_name: &str,
) -> std::io::Result<(PathBuf, std::fs::File)> {
    let mut last_collision = None;
    for _ in 0..128 {
        let path = download_temp_path(cache_dir, cache_file_name);
        match open_download_temp(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                last_collision = Some(error);
            }
            Err(error) => return Err(error),
        }
    }
    Err(last_collision.unwrap_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "could not allocate a unique download temporary file",
        )
    }))
}

fn cached_file_exists(path: &Path) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(true),
        Ok(_) => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "cached destination is not a regular file",
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn https_authority(url: &str) -> Option<&str> {
    let scheme = url.get(..8)?;
    if !scheme.eq_ignore_ascii_case("https://") {
        return None;
    }
    url.get(8..)
        .and_then(|rest| rest.split(|c| c == '/' || c == '?' || c == '#').next())
}

/// Download one catalogue entry into `cache_dir` (created if needed)
/// and return the local path. A file already in the cache is reused
/// without re-downloading. Direct-file entries are fetched with the
/// system `curl` (`curl -fsSL --max-time 120`); page-only entries
/// return [`AssetError::NeedsBrowserDownload`] — never a fake file.
pub fn download(entry: &AssetEntry, cache_dir: &Path) -> Result<PathBuf, AssetError> {
    if entry.download_kind == DownloadKind::PageOnly {
        return Err(AssetError::NeedsBrowserDownload {
            id: entry.id.clone(),
            page_url: entry.source_url.clone(),
        });
    }
    let authority = https_authority(&entry.download_url).unwrap_or_default();
    if authority.is_empty()
        || authority.contains('@')
        || entry.download_url.chars().any(char::is_whitespace)
    {
        return Err(AssetError::InvalidDownloadUrl(entry.download_url.clone()));
    }
    if entry.id.is_empty()
        || !entry
            .id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err(AssetError::InvalidId(entry.id.clone()));
    }
    let cache_file_name = entry.cache_file_name();
    let dest = cache_dir.join(&cache_file_name);
    if dest.parent() != Some(cache_dir) {
        return Err(AssetError::InvalidId(entry.id.clone()));
    }
    std::fs::create_dir_all(cache_dir).map_err(|e| AssetError::CacheIo {
        path: cache_dir.display().to_string(),
        source: e,
    })?;
    match cached_file_exists(&dest) {
        Ok(true) => return Ok(dest),
        Ok(false) => {}
        Err(source) => {
            return Err(AssetError::CacheIo {
                path: dest.display().to_string(),
                source,
            });
        }
    }
    let (tmp, temp_file) = create_download_temp(cache_dir, &cache_file_name).map_err(|source| {
        AssetError::CacheIo {
            path: cache_dir.display().to_string(),
            source,
        }
    })?;
    let status = std::process::Command::new("curl")
        .args([
            "-fsSL",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--max-time",
            "120",
            "-A",
            "STANBEYOND-Spark asset-library/0.1",
        ])
        .arg(&entry.download_url)
        .stdout(std::process::Stdio::from(temp_file))
        .status();
    let status = match status {
        Ok(s) => s,
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            return Err(AssetError::DownloaderMissing {
                detail: format!(
                    "could not run `curl`: {e} (curl is required for downloads on this platform)"
                ),
            });
        }
    };
    if !status.success() {
        let _ = std::fs::remove_file(&tmp);
        return Err(AssetError::NetworkBlocked {
            url: entry.download_url.clone(),
            detail: format!("curl exited with status {status} (no bytes saved; check network access to the asset host)"),
        });
    }
    if let Err(e) = std::fs::rename(&tmp, &dest) {
        if matches!(cached_file_exists(&dest), Ok(true)) {
            let _ = std::fs::remove_file(&tmp);
            return Ok(dest);
        }
        let _ = std::fs::remove_file(&tmp);
        return Err(AssetError::CacheIo {
            path: dest.display().to_string(),
            source: e,
        });
    }
    Ok(dest)
}

/// Download an entry by id (see [`download`]).
pub fn download_by_id(id: &str, cache_dir: &Path) -> Result<PathBuf, AssetError> {
    let entry = by_id(id).ok_or_else(|| AssetError::UnknownId(id.to_string()))?;
    download(&entry, cache_dir)
}

/// Download an entry and hand its bytes to the importers crate
/// (GLB/OBJ via [`importers::import_bytes`]). Returns the parsed
/// [`ImportedModel`] — the editor then calls
/// `model.to_game_object(id)` to place it in the scene. A `.zip`
/// pack is NOT unpacked here: [`AssetError::ImportFailed`] is
/// returned for zips, and the editor must unzip first (page-only
/// packs arrive as zips by design).
pub fn import(entry: &AssetEntry, cache_dir: &Path) -> Result<ImportedModel, AssetError> {
    let path = download(entry, cache_dir)?;
    import_file(entry, &path)
}

/// Import bytes already on disk (used by [`import`] and by tests
/// with a fixture). The extension comes from the entry, so a `.glb`
/// direct file parses as GLB and a `.zip` fails honestly instead of
/// being mis-parsed.
pub fn import_file(entry: &AssetEntry, path: &Path) -> Result<ImportedModel, AssetError> {
    let bytes = std::fs::read(path).map_err(|e| AssetError::CacheIo {
        path: path.display().to_string(),
        source: e,
    })?;
    let ext = entry.file_extension().unwrap_or("");
    if ext == "zip" {
        return Err(AssetError::ImportFailed {
            id: entry.id.clone(),
            source: importers::ImportError::Unsupported(ext.to_string()),
        });
    }
    import_bytes(&bytes, ext, &entry.name).map_err(|e| AssetError::ImportFailed {
        id: entry.id.clone(),
        source: e,
    })
}

/// Import raw bytes directly (no download, no cache): the hand-off
/// to the importers crate, exposed so the editor can import a file
/// the user downloaded by hand from a page-only entry.
pub fn import_bytes_for(
    entry: &AssetEntry,
    bytes: &[u8],
    ext: &str,
) -> Result<ImportedModel, AssetError> {
    import_bytes(bytes, ext, &entry.name).map_err(|e| AssetError::ImportFailed {
        id: entry.id.clone(),
        source: e,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogue_has_at_least_ten_entries() {
        assert!(
            catalogue().len() >= 10,
            "catalogue has {} entries",
            catalogue().len()
        );
    }

    #[test]
    fn every_entry_is_cc0_with_licence_and_source_urls() {
        for a in catalogue() {
            assert_eq!(a.licence, CC0_LICENCE, "entry {} is not CC0", a.id);
            assert_eq!(a.licence_url, CC0_LICENCE_URL, "entry {}", a.id);
            assert!(
                a.source_url.starts_with("https://"),
                "entry {} source_url",
                a.id
            );
            assert!(
                !a.name.is_empty() && !a.description.is_empty(),
                "entry {}",
                a.id
            );
            assert!(!a.tags.is_empty(), "entry {} has no tags", a.id);
            // Direct-file entries must point at a real file URL.
            if a.download_kind == DownloadKind::DirectFile {
                assert!(
                    a.download_url.ends_with(".glb") || a.download_url.ends_with(".obj"),
                    "entry {} direct URL is not a file: {}",
                    a.id,
                    a.download_url
                );
            }
        }
    }

    #[test]
    fn entry_ids_are_unique() {
        let mut ids: Vec<String> = catalogue().iter().map(|a| a.id.clone()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), catalogue().len());
    }

    #[test]
    fn search_finds_by_keyword_tags_and_filters() {
        let hits = search("dungeon", None, None);
        assert_eq!(
            hits.len(),
            2,
            "expected Tiny Dungeon + Scribble Dungeons, got {:?}",
            hits.iter().map(|h| &h.id).collect::<Vec<_>>()
        );
        assert!(hits.iter().any(|h| h.id == "kenney-tiny-dungeon"));
        let models = search("", None, Some(AssetKind::Model));
        assert!(
            models.len() >= 8,
            "expected >=8 models, got {}",
            models.len()
        );
        assert!(models.iter().all(|m| m.kind == AssetKind::Model));
        let kenney = search("", Some(AssetSource::Kenney), None);
        assert_eq!(kenney.len(), 5);
        assert!(kenney.iter().all(|m| m.source == AssetSource::Kenney));
        let none = search("zzzz-no-such-asset", None, None);
        assert!(none.is_empty());
        // Case-insensitive, multi-word: all words must match.
        let desk = search("LOW POLY desk", None, None);
        assert_eq!(desk.len(), 1);
        assert_eq!(desk[0].id, "polypizza-desk");
        // Empty query returns the whole catalogue.
        assert_eq!(search("", None, None).len(), catalogue().len());
    }

    #[test]
    fn page_only_entries_report_browser_download_honestly() {
        let dir = tempfile::tempdir().unwrap();
        let entry = by_id("kenney-tiny-dungeon").unwrap();
        match download(&entry, dir.path()) {
            Err(AssetError::NeedsBrowserDownload { id, page_url }) => {
                assert_eq!(id, "kenney-tiny-dungeon");
                assert_eq!(page_url, "https://kenney.nl/assets/tiny-dungeon");
            }
            other => panic!("expected NeedsBrowserDownload, got {other:?}"),
        }
    }

    #[test]
    fn download_rejects_absolute_and_traversal_ids_without_touching_outside_cache() {
        let root = tempfile::tempdir().unwrap();
        let cache = root.path().join("cache");
        let outside = root.path().join("outside.glb");
        std::fs::write(&outside, b"untouched sentinel").unwrap();

        for id in ["/outside", "../outside"] {
            let mut entry = by_id("polypizza-desk").unwrap();
            entry.id = id.to_string();
            assert!(matches!(
                download(&entry, &cache),
                Err(AssetError::InvalidId(ref invalid)) if invalid == id
            ));
            assert_eq!(std::fs::read(&outside).unwrap(), b"untouched sentinel");
            assert!(
                !cache.exists(),
                "invalid IDs must be rejected before cache creation"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn cache_symlink_is_not_reused_as_a_downloaded_asset() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let cache = root.path().join("cache");
        std::fs::create_dir_all(&cache).unwrap();
        let outside = root.path().join("outside.glb");
        std::fs::write(&outside, b"untouched sentinel").unwrap();
        let entry = by_id("polypizza-desk").unwrap();
        symlink(&outside, cache.join(entry.cache_file_name())).unwrap();

        assert!(matches!(
            download(&entry, &cache),
            Err(AssetError::CacheIo { .. })
        ));
        assert_eq!(std::fs::read(outside).unwrap(), b"untouched sentinel");
    }

    #[cfg(unix)]
    #[test]
    fn exclusive_temp_creation_refuses_a_preexisting_symlink() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let outside = root.path().join("outside");
        let link = root.path().join("temp-link");
        std::fs::write(&outside, b"untouched sentinel").unwrap();
        symlink(&outside, &link).unwrap();

        let error = open_download_temp(&link).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(outside).unwrap(), b"untouched sentinel");
    }

    #[test]
    fn concurrent_downloads_get_unique_temporary_paths() {
        let dir = tempfile::tempdir().unwrap();
        let handles: Vec<_> = (0..32)
            .map(|_| {
                let cache_dir = dir.path().to_path_buf();
                std::thread::spawn(move || download_temp_path(&cache_dir, "asset.glb"))
            })
            .collect();
        let paths: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let mut unique = paths.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(
            unique.len(),
            paths.len(),
            "concurrent downloads must not share a temp file"
        );
    }

    #[test]
    fn import_of_real_glb_fixture_hands_bytes_to_importers() {
        // tests/fixtures/desk.glb is the real Poly Pizza Desk GLB
        // (CC0, downloaded live 2026-11-28 from
        // static.poly.pizza/91c2bf8d-...ecbd.glb, 135,916 bytes).
        // It proves the importers hand-off on genuine GLB bytes.
        let entry = by_id("polypizza-desk").unwrap();
        let bytes = include_bytes!("../tests/fixtures/desk.glb");
        assert_eq!(&bytes[0..4], b"glTF", "fixture is not a GLB file");
        let model = import_bytes_for(&entry, bytes, "glb").expect("real Desk GLB must parse");
        assert_eq!(model.format, importers::ModelFormat::Glb);
        assert!(model.vertex_count > 0, "Desk GLB parsed with 0 vertices");
        assert!(model.triangle_count > 0);
        assert!(
            model.mesh_info.is_some(),
            "Desk GLB should carry mesh analysis"
        );
        // The imported model converts to a placeable scene object.
        let obj = model.to_game_object("obj-desk");
        assert_eq!(obj.kind, engine_core::ObjectKind::Model3d);
    }

    #[test]
    fn zip_import_reports_unsupported_format_not_network_failure() {
        let mut entry = by_id("polypizza-desk").unwrap().clone();
        entry.download_kind = DownloadKind::DirectFile;
        entry.download_url = "https://example.test/pack.zip".to_string();

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pack.zip");
        std::fs::write(&path, b"zip pack is not unpacked here").unwrap();

        match import_file(&entry, &path) {
            Err(AssetError::ImportFailed {
                id,
                source: importers::ImportError::Unsupported(ext),
            }) => {
                assert_eq!(id, entry.id);
                assert_eq!(ext, "zip");
            }
            _ => panic!("ZIP import should report ImportFailed(Unsupported), not a network error"),
        }
    }

    #[test]
    fn live_download_of_small_real_asset_or_honest_network_error() {
        // Live check (needs network + curl): downloads the real
        // Poly Pizza Desk GLB (~136 KB). If the network blocks it,
        // the test still passes — but only if the failure is reported
        // as the honest NetworkBlocked/DownloaderMissing error with
        // the URL in it, never a panic or a fake success.
        let dir = tempfile::tempdir().unwrap();
        let entry = by_id("polypizza-desk").unwrap();
        match download(&entry, dir.path()) {
            Ok(path) => {
                let bytes = std::fs::read(&path).unwrap();
                assert_eq!(&bytes[0..4], b"glTF", "downloaded file is not a GLB");
                assert!(
                    bytes.len() > 10_000,
                    "downloaded GLB implausibly small: {}",
                    bytes.len()
                );
                // Second call reuses the cache (no re-download).
                let again = download(&entry, dir.path()).unwrap();
                assert_eq!(again, path);
                // And the full import path parses it.
                let model = import(&entry, dir.path()).expect("downloaded Desk GLB must import");
                assert!(model.vertex_count > 0);
                println!(
                    "live download OK: {} bytes -> {} vertices",
                    bytes.len(),
                    model.vertex_count
                );
            }
            Err(AssetError::NetworkBlocked { url, detail }) => {
                assert!(url.contains("static.poly.pizza"));
                assert!(!detail.is_empty());
                println!("live download network-blocked (honest): {url}: {detail}");
            }
            Err(AssetError::DownloaderMissing { detail }) => {
                assert!(!detail.is_empty());
                println!("live download unavailable (honest): {detail}");
            }
            Err(other) => panic!("download failed with an unhandled error kind: {other:?}"),
        }
    }

    #[test]
    fn unknown_id_is_an_error_not_a_panic() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            download_by_id("no-such-asset", dir.path()),
            Err(AssetError::UnknownId(_))
        ));
    }
}

#[cfg(test)]
mod audit_regressions {
    use super::*;

    #[test]
    fn https_scheme_is_ascii_case_insensitive_and_other_schemes_are_rejected() {
        for url in [
            "https://example.test/asset.glb",
            "HTTPS://example.test/asset.glb",
            "HtTpS://example.test/asset.glb",
        ] {
            assert_eq!(https_authority(url), Some("example.test"), "{url}");
        }
        for url in [
            "http://example.test/asset.glb",
            "ftp://example.test/asset.glb",
            "file:///tmp/asset.glb",
        ] {
            assert!(https_authority(url).is_none(), "{url}");
        }
        assert_eq!(https_authority("https:///asset.glb"), Some(""));
        assert!(https_authority("https://user@example.test/asset.glb")
            .unwrap()
            .contains('@'));
    }

    #[test]
    fn direct_download_rejects_file_urls() {
        let root = tempfile::tempdir().unwrap();
        let local_file = root.path().join("local-data.txt");
        std::fs::write(&local_file, b"local-only sentinel").unwrap();
        let mut entry = by_id("polypizza-desk").unwrap().clone();
        entry.download_kind = DownloadKind::DirectFile;
        entry.download_url = format!("file://{}", local_file.display());

        let cache = root.path().join("cache");
        assert!(
            download(&entry, &cache).is_err(),
            "download must reject non-network schemes"
        );
        assert!(
            !cache.join(entry.cache_file_name()).exists(),
            "local file content must not be copied into the asset cache"
        );
    }
}
