//! NVIDIA DLSS runtime — download it at runtime from NVIDIA's
//! official DLSS release.
//!
//! The repo does **not** ship the DLSS binaries: NVIDIA's RTX
//! SDKs Licence §4(b) forbids distributing them as a stand-alone
//! product, and a public repo exposes them as one-click
//! downloads. Instead the app fetches the runtime on demand,
//! once, from the official source below, verifies it, and stores
//! it in the app's per-user data directory — never in the repo
//! tree. See `vendor/dlss/README.md` for the licence picture.
//!
//! ## Official source (pinned)
//!
//! The DLSS-G frame-generation runtime for SDK **310.9.16**,
//! fetched as single files from the public NVIDIA DLSS repo at
//! the release tag `v310.9.16` (verified live 2026-12-05: both
//! URLs return 200, and the downloaded files hash exactly to
//! the pinned SHA-256 values below):
//!
//! * Linux x86_64:
//!   `https://raw.githubusercontent.com/NVIDIA/DLSS/v310.9.16/lib/Linux_x86_64/rel/libnvidia-ngx-dlssg.so.310.9.16`
//! * Windows x86_64:
//!   `https://raw.githubusercontent.com/NVIDIA/DLSS/v310.9.16/lib/Windows_x86_64/rel/nvngx_dlssg.dll`
//!
//! The URL, filename, expected size and SHA-256 are pinned in
//! code ([`dlss_runtime_download_url`],
//! [`dlss_runtime_filename`], [`dlss_runtime_sha256`],
//! [`dlss_runtime_expected_bytes`]) and asserted by tests, so
//! a drift in the release fails loudly instead of silently
//! downloading something else. A download that fails the size
//! or checksum check is refused and never installed.
//!
//! ## Consent
//!
//! Nothing downloads silently. The editor asks once — a prompt
//! naming the official source, the file size, and what it is
//! for ([`DlssDownloadPrompt`]) — and downloads only on an
//! explicit second click. Offline, a declined download, or a
//! bad checksum leaves DLSS off with a clear message, never a
//! crash and never a silent pretend. The download can also be
//! triggered later from the "DLSS runtime" row in the
//! frame-generation settings.
//!
//! ## Lookup order
//!
//! The loader ([`crate::dlss::DlssLoader::load_default`])
//! checks the downloaded location FIRST, then the vendored
//! `vendor/dlss/lib/…` copy (for developers who re-vendor
//! locally), then the system library path. Deleting the
//! download dir degrades gracefully to `LibraryNotFound`.
//!
//! ## FSR
//!
//! FSR stays vendored in-repo (`vendor/fidelityfx/`, MIT,
//! 698 KB) — it needs no downloader, and none is built for it.

use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};

/// HTTP timeout for the runtime download (7–8 MB files).
pub const DLSS_DOWNLOAD_TIMEOUT_SECS: u64 = 120;

/// Hard cap on the download body: the runtimes are ~7.4 MB;
/// anything over 16 MiB is refused before it is read.
pub const DLSS_DOWNLOAD_MAX_BYTES: u64 = 16 * 1024 * 1024;

/// User-Agent for the runtime download (identifies the engine,
/// nothing else).
pub fn dlss_download_user_agent() -> String {
    format!(
        "STANBEYOND-Spark/{} (DLSS runtime download)",
        env!("CARGO_PKG_VERSION")
    )
}

/// Official download URL for this platform's DLSS-G runtime,
/// pinned to the SDK 310.9.16 release tag. `None` on platforms
/// with no NGX runtime (anything but Windows/Linux x86_64).
pub fn dlss_runtime_download_url() -> Option<&'static str> {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        Some("https://raw.githubusercontent.com/NVIDIA/DLSS/v310.9.16/lib/Linux_x86_64/rel/libnvidia-ngx-dlssg.so.310.9.16")
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        Some("https://raw.githubusercontent.com/NVIDIA/DLSS/v310.9.16/lib/Windows_x86_64/rel/nvngx_dlssg.dll")
    }
    #[cfg(not(all(
        any(target_os = "linux", target_os = "windows"),
        target_arch = "x86_64"
    )))]
    {
        None
    }
}

/// The runtime filename for this platform (`None` where there
/// is no NGX runtime).
pub fn dlss_runtime_filename() -> Option<&'static str> {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        Some("libnvidia-ngx-dlssg.so.310.9.16")
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        Some("nvngx_dlssg.dll")
    }
    #[cfg(not(all(
        any(target_os = "linux", target_os = "windows"),
        target_arch = "x86_64"
    )))]
    {
        None
    }
}

/// Pinned SHA-256 of this platform's runtime (hex, lowercase),
/// verified against the v310.9.16 release 2026-12-05 and
/// against the previously vendored copies. `None` where there
/// is no NGX runtime.
pub fn dlss_runtime_sha256() -> Option<&'static str> {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        Some("574839cae01c835de4d5845c36ca9cf75361f8160bd52397142c36a24e29e6f7")
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        Some("8d59d49b36410dd6b62fef2503a5871d347415bd85d943fa0848563a95dd50c7")
    }
    #[cfg(not(all(
        any(target_os = "linux", target_os = "windows"),
        target_arch = "x86_64"
    )))]
    {
        None
    }
}

/// Pinned size in bytes of this platform's runtime (`None`
/// where there is no NGX runtime). Linux: 7,391,232 B;
/// Windows: 7,506,544 B (both measured from the v310.9.16
/// release files).
pub fn dlss_runtime_expected_bytes() -> Option<u64> {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        Some(7_391_232)
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        Some(7_506_544)
    }
    #[cfg(not(all(
        any(target_os = "linux", target_os = "windows"),
        target_arch = "x86_64"
    )))]
    {
        None
    }
}

/// Why a runtime download failed. Every variant names the
/// step and the reason in words the editor can show the user
/// verbatim; DLSS stays off on all of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DlssDownloadError {
    /// No NGX runtime exists for this platform (not
    /// Windows/Linux x86_64).
    UnsupportedPlatform,
    /// The HTTP request failed (offline, DNS, TLS, …).
    Network(String),
    /// The server answered with a non-2xx status.
    HttpStatus(u16),
    /// The response is over the byte cap; the value is its
    /// declared size or the number of bytes observed (a lower
    /// bound when the body read was capped).
    TooLarge(u64),
    /// The downloaded bytes are not the expected size.
    SizeMismatch { expected: u64, actual: u64 },
    /// The downloaded bytes do not hash to the pinned SHA-256.
    ChecksumMismatch,
    /// A filesystem step failed (create dir, write, rename).
    Io(String),
}

impl std::fmt::Display for DlssDownloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DlssDownloadError::UnsupportedPlatform => write!(
                f,
                "DLSS runtime download is not available on this platform (needs Windows or Linux x86_64)."
            ),
            DlssDownloadError::Network(e) => write!(
                f,
                "DLSS runtime download failed: could not reach NVIDIA's DLSS release ({e}). Check the network connection and try again."
            ),
            DlssDownloadError::HttpStatus(status) => write!(
                f,
                "DLSS runtime download failed: NVIDIA's DLSS release answered HTTP {status}."
            ),
            DlssDownloadError::TooLarge(size) => write!(
                f,
                "DLSS runtime download failed: the response exceeds the {DLSS_DOWNLOAD_MAX_BYTES}-byte cap ({size} bytes declared or observed) — refusing to read it."
            ),
            DlssDownloadError::SizeMismatch { expected, actual } => write!(
                f,
                "DLSS runtime download failed: the downloaded file is {actual} bytes, expected {expected} — refusing to install it."
            ),
            DlssDownloadError::ChecksumMismatch => write!(
                f,
                "DLSS runtime download failed: the downloaded file does not match the pinned SHA-256 for SDK 310.9.16 — refusing to install it."
            ),
            DlssDownloadError::Io(e) => write!(
                f,
                "DLSS runtime download failed: filesystem error: {e}."
            ),
        }
    }
}

impl std::error::Error for DlssDownloadError {}

/// Where a downloaded runtime is (or would be) installed:
/// the app's per-user data directory, never the repo tree.
///
/// `<data dir>/stanbeyond-spark/dlss/` —
/// `$XDG_DATA_HOME/stanbeyond-spark/dlss` (Linux),
/// `%APPDATA%\stanbeyond-spark\dlss` (Windows). Overridable
/// with `STANBEYOND_DLSS_RUNTIME_DIR` (tests / developers).
/// Falls back to `./dlss_runtime` when no data dir exists.
pub fn dlss_runtime_download_dir() -> PathBuf {
    if let Ok(overridden) = std::env::var("STANBEYOND_DLSS_RUNTIME_DIR") {
        if !overridden.trim().is_empty() {
            return PathBuf::from(overridden);
        }
    }
    if let Some(data) = dirs::data_dir() {
        return data.join("stanbeyond-spark").join("dlss");
    }
    PathBuf::from("dlss_runtime")
}

/// The downloaded runtime file, when it exists. `None` when
/// there is no runtime for this platform, or the file is not
/// there. Existence only — use [`dlss_runtime_status`] when
/// the answer must be verified (size + checksum).
pub fn downloaded_runtime_path() -> Option<PathBuf> {
    let file = dlss_runtime_filename()?;
    let path = dlss_runtime_download_dir().join(file);
    if path.exists() {
        Some(path)
    } else {
        None
    }
}

/// Cheap presence check for UI labels: true when a runtime
/// file exists in the download dir or at any default loader
/// candidate location. Existence only, no checksum — the
/// inspector row renders often, so it must not hash 7 MB per
/// render; [`dlss_runtime_status`] does the verified check on
/// the click paths.
pub fn dlss_runtime_file_present() -> bool {
    crate::dlss::default_candidates()
        .iter()
        .any(|p| p.exists())
}

/// Verified state of the DLSS runtime on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DlssRuntimeStatus {
    /// A runtime file exists and passes size + checksum
    /// verification (downloaded copy first, else a vendored /
    /// system copy). The path is the usable runtime.
    Ready(PathBuf),
    /// No runtime file exists anywhere the loader looks.
    Missing,
    /// A downloaded file exists but fails verification; no
    /// usable vendored / system copy exists. `reason` names
    /// the failure (size mismatch / checksum mismatch /
    /// unreadable) — the file is never loaded.
    Corrupt { path: PathBuf, reason: &'static str },
    /// No NGX runtime exists for this platform.
    UnsupportedPlatform,
}

impl DlssRuntimeStatus {
    /// One-line, honest human-readable state for the editor.
    pub fn describe(&self) -> String {
        match self {
            DlssRuntimeStatus::Ready(path) => {
                format!("DLSS runtime is available ({}).", path.display())
            }
            DlssRuntimeStatus::Missing => {
                "DLSS runtime is not downloaded yet.".to_string()
            }
            DlssRuntimeStatus::Corrupt { path, reason } => {
                format!(
                    "The downloaded DLSS runtime at {} failed verification ({reason}) and will not be loaded.",
                    path.display()
                )
            }
            DlssRuntimeStatus::UnsupportedPlatform => {
                "DLSS runtime download is not available on this platform (needs Windows or Linux x86_64)."
                    .to_string()
            }
        }
    }
}

/// The consent prompt the editor shows before any download:
/// the official source, the file size, and what it is for.
/// Built by [`dlss_download_prompt`] exactly when a download
/// would help (runtime missing or corrupt, platform
/// supported); `None` when the runtime is already available
/// or the platform has none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DlssDownloadPrompt {
    /// The pinned official URL the file comes from.
    pub url: &'static str,
    /// The runtime filename.
    pub file_name: &'static str,
    /// Pinned size in bytes.
    pub expected_bytes: u64,
    /// Pinned SHA-256 (hex).
    pub expected_sha256: &'static str,
    /// Where the verified file will be installed.
    pub dest_path: PathBuf,
    /// Why a download is needed: first install, or the
    /// downloaded copy failed verification.
    pub reason: DlssDownloadReason,
}

/// Why the prompt is being shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DlssDownloadReason {
    /// No runtime file exists anywhere.
    Missing,
    /// A downloaded file exists but failed verification.
    Corrupt,
}

impl DlssDownloadPrompt {
    /// The prompt text: official source, file size, and what
    /// it is for, plus the explicit ask. The editor shows this
    /// verbatim on the first click and downloads only on the
    /// confirming second click.
    pub fn describe(&self) -> String {
        let size_mb = self.expected_bytes as f64 / 1_000_000.0;
        let lead = match self.reason {
            DlssDownloadReason::Missing => format!(
                "DLSS runtime ({size_mb:.1} MB) not found. Download it from NVIDIA's official DLSS release to enable frame generation?"
            ),
            DlssDownloadReason::Corrupt => format!(
                "The downloaded DLSS runtime failed verification and will not be loaded. Download a fresh copy ({size_mb:.1} MB) from NVIDIA's official DLSS release?"
            ),
        };
        format!(
            "{lead} Source: {} (SDK 310.9.16, SHA-256 checked after download). It installs to {} — nothing is downloaded without your say-so; frame generation stays off until then. Click again to download.",
            self.url,
            self.dest_path.display()
        )
    }
}

/// The runtime file inside one directory (`None` where there
/// is no NGX runtime for this platform).
fn runtime_path_in(dir: &Path) -> Option<PathBuf> {
    dlss_runtime_filename().map(|file| dir.join(file))
}

/// Verify downloaded bytes: pinned size, then pinned
/// SHA-256. Pure — no I/O, no network, fully testable.
pub fn verify_runtime_bytes(bytes: &[u8]) -> Result<(), DlssDownloadError> {
    let (expected_bytes, expected_sha) = match (
        dlss_runtime_expected_bytes(),
        dlss_runtime_sha256(),
    ) {
        (Some(bytes), Some(sha)) => (bytes, sha),
        _ => return Err(DlssDownloadError::UnsupportedPlatform),
    };
    if bytes.len() as u64 != expected_bytes {
        return Err(DlssDownloadError::SizeMismatch {
            expected: expected_bytes,
            actual: bytes.len() as u64,
        });
    }
    let digest = Sha256::digest(bytes);
    if format!("{digest:x}") != expected_sha {
        return Err(DlssDownloadError::ChecksumMismatch);
    }
    Ok(())
}

/// Verify a runtime file on disk: read it, then
/// [`verify_runtime_bytes`].
pub fn verify_runtime_file(path: &Path) -> Result<(), DlssDownloadError> {
    let bytes = std::fs::read(path)
        .map_err(|e| DlssDownloadError::Io(format!("could not read {}: {e}", path.display())))?;
    verify_runtime_bytes(&bytes)
}

/// Verified runtime state, computed for explicit locations
/// (the testable core — [`dlss_runtime_status`] resolves the
/// real locations and calls this). `download_dir` is the
/// per-user download directory; `vendored` is the vendored
/// runtime file when one exists (any candidate the loader
/// would find besides the download dir).
///
/// The order mirrors the loader (`DlssLoader::load_default`
/// tries every candidate and keeps the last real error, so a
/// corrupt first candidate never blocks a good later one):
/// a verified downloaded copy wins, then a verified vendored
/// copy, then — only when nothing usable exists — the first
/// corrupt file, so the prompt offers the right remedy
/// (re-download).
fn status_in(download_dir: &Path, vendored: Option<&Path>) -> DlssRuntimeStatus {
    if dlss_runtime_download_url().is_none() {
        return DlssRuntimeStatus::UnsupportedPlatform;
    }
    // Downloaded copy first: verified → Ready.
    let downloaded = runtime_path_in(download_dir);
    if let Some(path) = &downloaded {
        if path.exists() && verify_runtime_file(path).is_ok() {
            return DlssRuntimeStatus::Ready(path.clone());
        }
    }
    // No verified downloaded copy: a verified vendored copy
    // is just as usable — no download needed.
    if let Some(path) = vendored {
        if path.exists() && verify_runtime_file(path).is_ok() {
            return DlssRuntimeStatus::Ready(path.to_path_buf());
        }
    }
    // Nothing usable: report the first corrupt file so the
    // prompt can offer a re-download, downloaded first.
    for path in downloaded.iter().map(|p| p.as_path()).chain(vendored) {
        if path.exists() {
            return match verify_runtime_file(path) {
                Err(DlssDownloadError::SizeMismatch { .. }) => {
                    DlssRuntimeStatus::Corrupt {
                        path: path.to_path_buf(),
                        reason: "size mismatch",
                    }
                }
                Err(DlssDownloadError::ChecksumMismatch) => {
                    DlssRuntimeStatus::Corrupt {
                        path: path.to_path_buf(),
                        reason: "checksum mismatch",
                    }
                }
                _ => DlssRuntimeStatus::Corrupt {
                    path: path.to_path_buf(),
                    reason: "could not be read",
                },
            };
        }
    }
    DlssRuntimeStatus::Missing
}

/// A locally re-vendored runtime (the pinned 310.9.16 file),
/// when one exists: the first existing loader candidate whose
/// filename is the pinned runtime filename and which is not
/// the downloaded file itself. Bare system names are ignored
/// here: they may be a different version than 310.9.16, and
/// only the pinned file can be verified against the pinned
/// checksum. (The loader still tries the system names — this
/// is only about what the verified status may speak for.)
fn vendored_runtime() -> Option<PathBuf> {
    let file = dlss_runtime_filename()?;
    let downloaded = downloaded_runtime_path();
    crate::dlss::default_candidates().into_iter().find(|p| {
        p.exists()
            && p.file_name().is_some_and(|n| n.to_str() == Some(file))
            && Some(p) != downloaded.as_ref()
    })
}

/// Verified runtime state on this machine: downloaded copy
/// first, then any vendored / system copy the loader would
/// find. Never panics; never touches the network.
pub fn dlss_runtime_status() -> DlssRuntimeStatus {
    if dlss_runtime_download_url().is_none() {
        return DlssRuntimeStatus::UnsupportedPlatform;
    }
    let download_dir = dlss_runtime_download_dir();
    status_in(&download_dir, vendored_runtime().as_deref())
}

/// The download consent prompt for explicit locations (the
/// testable core — [`dlss_download_prompt`] resolves the real
/// locations and calls this).
fn prompt_in(download_dir: &Path, vendored: Option<&Path>) -> Option<DlssDownloadPrompt> {
    let (url, file_name, expected_bytes, expected_sha) = match (
        dlss_runtime_download_url(),
        dlss_runtime_filename(),
        dlss_runtime_expected_bytes(),
        dlss_runtime_sha256(),
    ) {
        (Some(url), Some(file), Some(bytes), Some(sha)) => (url, file, bytes, sha),
        _ => return None,
    };
    let reason = match status_in(download_dir, vendored) {
        DlssRuntimeStatus::Missing => DlssDownloadReason::Missing,
        DlssRuntimeStatus::Corrupt { .. } => DlssDownloadReason::Corrupt,
        DlssRuntimeStatus::Ready(_) | DlssRuntimeStatus::UnsupportedPlatform => {
            return None;
        }
    };
    Some(DlssDownloadPrompt {
        url,
        file_name,
        expected_bytes,
        expected_sha256: expected_sha,
        dest_path: runtime_path_in(download_dir).unwrap_or_else(|| download_dir.join(file_name)),
        reason,
    })
}

/// The download consent prompt, or `None` when the runtime
/// is already available (downloaded or vendored) or the
/// platform has none. The editor shows the prompt on the
/// first click and downloads only on the confirming second
/// click — never silently.
pub fn dlss_download_prompt() -> Option<DlssDownloadPrompt> {
    if dlss_runtime_download_url().is_none() {
        return None;
    }
    let download_dir = dlss_runtime_download_dir();
    prompt_in(&download_dir, vendored_runtime().as_deref())
}

/// How a runtime is fetched: one HTTPS GET, capped, with the
/// caller choosing the transport. Tests use a stub; production
/// uses [`ReqwestFetcher`]. The trait exists so no test ever
/// touches the network.
pub trait DlssFetcher {
    /// GET `url`, returning the body (at most `max_bytes`).
    fn fetch(&self, url: &str, max_bytes: u64) -> Result<Vec<u8>, DlssDownloadError>;
}

/// The production fetcher: a `reqwest` blocking client with a
/// timeout, the engine user-agent, a non-2xx check, and a
/// bounded body read. Content-Length is checked early when
/// available, but is not trusted as the only size limit.
#[cfg(not(target_family = "wasm"))]
pub struct ReqwestFetcher;

/// Read at most `max_bytes + 1`: the extra byte distinguishes a
/// body exactly at the limit from one that exceeds it, while
/// keeping chunked or dishonest-length responses bounded too.
fn read_bounded_body<R: Read>(reader: R, max_bytes: u64) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(not(target_family = "wasm"))]
impl DlssFetcher for ReqwestFetcher {
    fn fetch(&self, url: &str, max_bytes: u64) -> Result<Vec<u8>, DlssDownloadError> {
        let client = reqwest::blocking::Client::builder()
            .user_agent(dlss_download_user_agent())
            .timeout(std::time::Duration::from_secs(DLSS_DOWNLOAD_TIMEOUT_SECS))
            .build()
            .map_err(|e| DlssDownloadError::Network(e.to_string()))?;
        let resp = client
            .get(url)
            .send()
            .map_err(|e| DlssDownloadError::Network(e.to_string()))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(DlssDownloadError::HttpStatus(status.as_u16()));
        }
        if let Some(len) = resp.content_length() {
            if len > max_bytes {
                return Err(DlssDownloadError::TooLarge(len));
            }
        }
        let bytes = read_bounded_body(resp, max_bytes)
            .map_err(|e| DlssDownloadError::Network(e.to_string()))?;
        if bytes.len() as u64 > max_bytes {
            return Err(DlssDownloadError::TooLarge(bytes.len() as u64));
        }
        Ok(bytes)
    }
}

/// Download the runtime into `download_dir` with `fetcher`:
/// fetch → size + checksum verify → atomic install (temp
/// file in the same directory, verified on disk, then
/// renamed). An already-verified copy is returned as-is
/// (idempotent). On ANY failure nothing is installed and the
/// temp file is removed; DLSS stays off.
fn download_runtime_in(
    download_dir: &Path,
    fetcher: &dyn DlssFetcher,
) -> Result<PathBuf, DlssDownloadError> {
    let (url, file_name) = match (
        dlss_runtime_download_url(),
        dlss_runtime_filename(),
    ) {
        (Some(url), Some(file)) => (url, file),
        _ => return Err(DlssDownloadError::UnsupportedPlatform),
    };
    let dest = download_dir.join(file_name);
    // Idempotent: a verified copy is already the answer.
    if dest.exists() {
        if verify_runtime_file(&dest).is_ok() {
            return Ok(dest);
        }
        // A corrupt copy must not survive: the new download
        // replaces it, and a failed download must not leave a
        // corrupt file that the loader would try first.
        let _ = std::fs::remove_file(&dest);
    }
    let bytes = fetcher.fetch(url, DLSS_DOWNLOAD_MAX_BYTES)?;
    verify_runtime_bytes(&bytes)?;
    std::fs::create_dir_all(download_dir).map_err(|e| {
        DlssDownloadError::Io(format!(
            "could not create {}: {e}",
            download_dir.display()
        ))
    })?;
    let tmp = download_dir.join(format!("{file_name}.part-{}", std::process::id()));
    let write_result = (|| -> Result<(), DlssDownloadError> {
        std::fs::write(&tmp, &bytes).map_err(|e| {
            DlssDownloadError::Io(format!("could not write {}: {e}", tmp.display()))
        })?;
        // Verify what actually landed on disk before the
        // rename — a partial write must never become the
        // installed runtime.
        verify_runtime_file(&tmp)?;
        // Windows rename fails when the destination exists;
        // it was removed above when corrupt, and the
        // idempotent early return covers the verified case —
        // but remove defensively so the rename cannot fail
        // on a stale file.
        let _ = std::fs::remove_file(&dest);
        std::fs::rename(&tmp, &dest).map_err(|e| {
            DlssDownloadError::Io(format!(
                "could not install {}: {e}",
                dest.display()
            ))
        })?;
        Ok(())
    })();
    if let Err(e) = write_result {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(dest)
}

/// Download the runtime into the per-user data directory
/// ([`dlss_runtime_download_dir`]) with `fetcher`. See
/// [`download_runtime_in`] for the install guarantees.
pub fn download_runtime(fetcher: &dyn DlssFetcher) -> Result<PathBuf, DlssDownloadError> {
    download_runtime_in(&dlss_runtime_download_dir(), fetcher)
}

/// Download the runtime with the production fetcher
/// ([`ReqwestFetcher`]): the call the editor makes after the
/// user confirms the prompt. Blocking — run it off the UI
/// thread (the editor spawns it on the background executor).
/// Wasm has no blocking HTTP client, so this always fails
/// there with `UnsupportedPlatform`.
#[cfg(not(target_family = "wasm"))]
pub fn download_runtime_default() -> Result<PathBuf, DlssDownloadError> {
    download_runtime(&ReqwestFetcher)
}

/// Wasm stub: no blocking HTTP client exists on wasm32, so a
/// runtime download is never possible there.
#[cfg(target_family = "wasm")]
pub fn download_runtime_default() -> Result<PathBuf, DlssDownloadError> {
    Err(DlssDownloadError::UnsupportedPlatform)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn bounded_body_read_stops_after_one_byte_over_limit() {
        let body = std::io::Cursor::new(b"abcdef");
        let bytes = read_bounded_body(body, 4).expect("read bounded body");
        assert_eq!(bytes, b"abcde");

        let body = std::io::Cursor::new(b"abcd");
        let bytes = read_bounded_body(body, 4).expect("read body at limit");
        assert_eq!(bytes, b"abcd");
    }

    /// Unique scratch dir per test (no `tempfile` in
    /// dev-dependencies; the counter keeps parallel tests
    /// apart, the process id keeps runs apart).
    fn scratch(name: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "spark-dlss-download-test-{}-{name}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    fn remove_scratch(dir: &Path) {
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A stub fetcher: returns canned bytes, a canned error,
    /// or records that it was (not) called.
    struct StubFetcher {
        result: Result<Vec<u8>, DlssDownloadError>,
    }

    impl DlssFetcher for StubFetcher {
        fn fetch(&self, _url: &str, _max_bytes: u64) -> Result<Vec<u8>, DlssDownloadError> {
            match &self.result {
                Ok(bytes) => Ok(bytes.clone()),
                Err(e) => Err(e.clone()),
            }
        }
    }

    fn stub_ok(bytes: Vec<u8>) -> StubFetcher {
        StubFetcher { result: Ok(bytes) }
    }

    fn stub_err(e: DlssDownloadError) -> StubFetcher {
        StubFetcher { result: Err(e) }
    }

    /// The real vendored runtime bytes for this platform, when
    /// the vendor dir is present (it is in the dev tree; a
    /// fresh clone without the SDK skips instead of failing —
    /// the build must not depend on the SDK being present).
    fn real_runtime_bytes() -> Option<Vec<u8>> {
        let path = crate::dlss::vendored_runtime_path()?;
        if !path.exists() {
            eprintln!("SKIP: vendored DLSS runtime absent at {}", path.display());
            return None;
        }
        Some(std::fs::read(&path).expect("vendored runtime must be readable"))
    }

    #[test]
    fn constants_pin_the_official_release() {
        // The URL must be the official NVIDIA repo, the release
        // tag, and the exact rel/ path — no other host, no
        // floating branch.
        let url = dlss_runtime_download_url().expect("this platform has an NGX runtime");
        assert!(
            url.starts_with("https://raw.githubusercontent.com/NVIDIA/DLSS/v310.9.16/"),
            "download URL must be pinned to the v310.9.16 tag: {url}"
        );
        assert!(url.contains("/rel/"), "URL must point at the rel/ runtime, got {url}");
        // The filename must be the versioned runtime name.
        let file = dlss_runtime_filename().expect("filename");
        assert!(file.contains("310.9.16") || file == "nvngx_dlssg.dll", "filename: {file}");
        // SHA-256: 64 lowercase hex chars, and exactly the
        // values verified against the release 2026-12-05.
        let sha = dlss_runtime_sha256().expect("sha");
        assert_eq!(sha.len(), 64, "SHA-256 must be 64 hex chars");
        assert!(
            sha.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
            "SHA-256 must be lowercase hex: {sha}"
        );
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            assert_eq!(
                sha,
                "574839cae01c835de4d5845c36ca9cf75361f8160bd52397142c36a24e29e6f7"
            );
            assert_eq!(dlss_runtime_expected_bytes(), Some(7_391_232));
        }
        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        {
            assert_eq!(
                sha,
                "8d59d49b36410dd6b62fef2503a5871d347415bd85d943fa0848563a95dd50c7"
            );
            assert_eq!(dlss_runtime_expected_bytes(), Some(7_506_544));
        }
        // The pinned size must match the real file when the
        // vendor dir is present.
        if let Some(bytes) = real_runtime_bytes() {
            assert_eq!(
                bytes.len() as u64,
                dlss_runtime_expected_bytes().unwrap(),
                "pinned size must match the real runtime"
            );
        }
    }

    #[test]
    fn prompt_names_source_size_and_purpose() {
        let dir = scratch("prompt");
        let prompt = prompt_in(&dir, None).expect("empty dir must prompt");
        assert!(
            prompt.url.contains("raw.githubusercontent.com/NVIDIA/DLSS/v310.9.16"),
            "prompt must name the official source: {}",
            prompt.url
        );
        assert_eq!(
            prompt.expected_bytes,
            dlss_runtime_expected_bytes().unwrap(),
            "prompt must carry the pinned size"
        );
        assert_eq!(prompt.expected_sha256, dlss_runtime_sha256().unwrap());
        assert_eq!(prompt.dest_path, dir.join(dlss_runtime_filename().unwrap()));
        assert_eq!(prompt.reason, DlssDownloadReason::Missing);
        let text = prompt.describe();
        assert!(text.contains("NVIDIA"), "prompt must name NVIDIA: {text}");
        assert!(
            text.contains("7.4 MB") || text.contains("7.5 MB"),
            "prompt must state the file size: {text}"
        );
        assert!(
            text.contains("frame generation"),
            "prompt must say what it is for: {text}"
        );
        assert!(
            text.contains("Click again to download"),
            "prompt must state the confirm step: {text}"
        );
        remove_scratch(&dir);
    }

    #[test]
    fn prompt_is_none_when_runtime_is_available() {
        // A verified vendored copy means no download is needed.
        let dir = scratch("prompt-none");
        let vendored = real_runtime_bytes().map(|bytes| {
            let path = dir.join("vendored-copy.so");
            std::fs::write(&path, &bytes).expect("write vendored stand-in");
            path
        });
        let prompt = prompt_in(&dir, vendored.as_deref());
        if vendored.is_some() {
            assert!(prompt.is_none(), "a verified runtime must not prompt");
        } else {
            assert!(prompt.is_some(), "without a runtime the prompt must appear");
        }
        remove_scratch(&dir);
    }

    #[test]
    fn status_reports_missing_for_an_empty_dir() {
        let dir = scratch("status-missing");
        assert_eq!(status_in(&dir, None), DlssRuntimeStatus::Missing);
        remove_scratch(&dir);
    }

    #[test]
    fn status_reports_corrupt_for_a_bad_file() {
        let dir = scratch("status-corrupt");
        let file = dlss_runtime_filename().unwrap();
        std::fs::write(dir.join(file), b"this is not an NGX runtime").unwrap();
        assert!(
            matches!(
                status_in(&dir, None),
                DlssRuntimeStatus::Corrupt { reason: "size mismatch", .. }
            ),
            "junk bytes must report Corrupt (size mismatch), got {:?}",
            status_in(&dir, None)
        );
        remove_scratch(&dir);
    }

    #[test]
    fn status_prefers_a_good_vendored_copy_over_a_corrupt_download() {
        let Some(bytes) = real_runtime_bytes() else {
            return;
        };
        let dir = scratch("status-rescue");
        let file = dlss_runtime_filename().unwrap();
        // Corrupt downloaded copy…
        std::fs::write(dir.join(file), b"junk, wrong size").unwrap();
        // …but a good vendored copy: the loader tries every
        // candidate, so it falls through to the vendored one —
        // the honest state is Ready, not Corrupt.
        let vendored = dir.join("vendored-copy.so");
        std::fs::write(&vendored, &bytes).unwrap();
        assert!(
            matches!(
                status_in(&dir, Some(vendored.as_path())),
                DlssRuntimeStatus::Ready(_)
            ),
            "a good vendored copy must rescue a corrupt download"
        );
        remove_scratch(&dir);
    }

    #[test]
    fn status_reports_ready_for_verified_bytes() {
        let Some(bytes) = real_runtime_bytes() else {
            return;
        };
        let dir = scratch("status-ready");
        let file = dlss_runtime_filename().unwrap();
        std::fs::write(dir.join(file), &bytes).unwrap();
        assert!(
            matches!(status_in(&dir, None), DlssRuntimeStatus::Ready(_)),
            "real runtime bytes must report Ready"
        );
        remove_scratch(&dir);
    }

    #[test]
    fn download_installs_verified_bytes() {
        let Some(bytes) = real_runtime_bytes() else {
            return;
        };
        let dir = scratch("download-ok");
        let installed = download_runtime_in(&dir, &stub_ok(bytes.clone()))
            .expect("real runtime bytes must install");
        assert_eq!(installed, dir.join(dlss_runtime_filename().unwrap()));
        assert!(installed.exists(), "installed file must exist");
        assert_eq!(
            std::fs::read(&installed).unwrap(),
            bytes,
            "installed bytes must equal the fetched bytes"
        );
        // Idempotent: a second download returns the verified
        // copy without fetching again (the fetcher would fail
        // if called — prove it is not called).
        let failing = stub_err(DlssDownloadError::Network("must not be called".into()));
        let again = download_runtime_in(&dir, &failing).expect("idempotent re-download");
        assert_eq!(again, installed);
        // And the installed file loads as a real NGX runtime.
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            let loader = unsafe { crate::dlss::DlssLoader::load_from_path(&installed) };
            assert!(loader.is_ok(), "installed runtime must load: {loader:?}");
        }
        remove_scratch(&dir);
    }

    #[test]
    fn download_refuses_a_checksum_mismatch() {
        let Some(mut bytes) = real_runtime_bytes() else {
            return;
        };
        // Same size, one flipped byte: size passes, checksum
        // must fail — and nothing may be installed.
        bytes[100] ^= 0xFF;
        let dir = scratch("download-badsum");
        let err = download_runtime_in(&dir, &stub_ok(bytes)).unwrap_err();
        assert_eq!(err, DlssDownloadError::ChecksumMismatch, "{err:?}");
        assert!(
            !dir.join(dlss_runtime_filename().unwrap()).exists(),
            "a failed download must not leave a file behind"
        );
        assert!(
            std::fs::read_dir(&dir).unwrap().next().is_none(),
            "a failed download must not leave temp files behind"
        );
        remove_scratch(&dir);
    }

    #[test]
    fn download_refuses_a_size_mismatch() {
        let dir = scratch("download-badsize");
        let err = download_runtime_in(&dir, &stub_ok(vec![0u8; 16])).unwrap_err();
        assert!(
            matches!(err, DlssDownloadError::SizeMismatch { .. }),
            "truncated bytes must fail with SizeMismatch, got {err:?}"
        );
        assert!(
            !dir.join(dlss_runtime_filename().unwrap()).exists(),
            "a failed download must not leave a file behind"
        );
        remove_scratch(&dir);
    }

    #[test]
    fn download_propagates_a_network_failure() {
        let dir = scratch("download-offline");
        let err = download_runtime_in(
            &dir,
            &stub_err(DlssDownloadError::Network("offline".into())),
        )
        .unwrap_err();
        assert_eq!(
            err,
            DlssDownloadError::Network("offline".into()),
            "offline must surface as a Network error, got {err:?}"
        );
        assert!(
            !dir.join(dlss_runtime_filename().unwrap()).exists(),
            "a failed download must not leave a file behind"
        );
        remove_scratch(&dir);
    }

    #[test]
    fn download_rejects_an_oversize_body() {
        // The fetcher itself enforces the cap; a stub that
        // returns more than the cap must be refused by the
        // verify step (size mismatch) — the cap is enforced
        // twice, here and in the HTTP layer.
        let dir = scratch("download-huge");
        let err = download_runtime_in(
            &dir,
            &stub_ok(vec![0u8; (DLSS_DOWNLOAD_MAX_BYTES + 1) as usize]),
        )
        .unwrap_err();
        assert!(
            matches!(err, DlssDownloadError::SizeMismatch { .. }),
            "oversize body must fail, got {err:?}"
        );
        remove_scratch(&dir);
    }

    #[test]
    fn loader_prefers_the_downloaded_runtime() {
        // The loader candidate list must put the downloaded
        // location first, ahead of the vendored copy.
        let dir = scratch("loader-order");
        let downloaded = dir.join(dlss_runtime_filename().unwrap());
        let candidates =
            crate::dlss::default_candidates_with_downloaded(Some(downloaded.clone()));
        assert_eq!(
            candidates.first(),
            Some(&downloaded),
            "downloaded runtime must be the first loader candidate"
        );
        let without = crate::dlss::default_candidates_with_downloaded(None);
        assert!(
            !without.is_empty(),
            "candidate list must not be empty without a download"
        );
        remove_scratch(&dir);
    }
}
