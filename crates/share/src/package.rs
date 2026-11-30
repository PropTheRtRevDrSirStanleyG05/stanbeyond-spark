//! Step 2 of the share flow: package the exported bundle as a .zip.
//!
//! Deflate compression, relative paths only (the zip never carries
//! absolute paths or `..` entries), deterministic entry order
//! (sorted, so two runs over the same bundle produce the same entry
//! list). The zip is what `butler push` uploads and what a user
//! could also hand out directly.

use crate::{ShareError, ShareResult};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// Maximum uncompressed size returned for one ZIP entry.
pub const MAX_ZIP_ENTRY_BYTES: u64 = 256 * 1024 * 1024;

fn read_entry_with_limit(
    reader: impl Read,
    declared_size: u64,
    max_bytes: u64,
) -> ShareResult<Vec<u8>> {
    if declared_size > max_bytes {
        return Err(ShareError::ZipFailed(format!(
            "entry declares {declared_size} uncompressed bytes; limit is {max_bytes}"
        )));
    }
    // Do not reserve from archive-controlled metadata. The bounded reader
    // also protects against an entry that expands beyond its declaration.
    let mut bytes = Vec::new();
    reader
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max_bytes {
        return Err(ShareError::ZipFailed(format!(
            "entry expands beyond the {max_bytes}-byte limit"
        )));
    }
    Ok(bytes)
}

/// What [`create_zip`] produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZipInfo {
    pub path: PathBuf,
    /// Entry names, sorted, relative to the bundle root.
    pub entries: Vec<String>,
    pub bytes: u64,
}

/// Zip a whole directory (recursively) into `zip_path`.
/// The zip's parent directory is created if needed. Fails if the
/// source dir does not exist.
pub fn create_zip(bundle_dir: &Path, zip_path: &Path) -> ShareResult<ZipInfo> {
    if !bundle_dir.is_dir() {
        return Err(ShareError::ZipFailed(format!(
            "bundle directory does not exist: {}",
            bundle_dir.display()
        )));
    }
    if let Some(parent) = zip_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let mut files = Vec::new();
    collect_files(bundle_dir, bundle_dir, &mut files)?;
    if zip_path.exists() {
        let output_path = std::fs::canonicalize(zip_path)?;
        let mut sources = Vec::with_capacity(files.len());
        for rel in files {
            let source_path = bundle_dir.join(&rel);
            let canonical_source = std::fs::canonicalize(&source_path)?;
            if canonical_source == output_path {
                continue;
            }
            if same_file_identity(&source_path, zip_path)? {
                return Err(ShareError::ZipFailed(format!(
                    "zip destination aliases bundle file: {}",
                    source_path.display()
                )));
            }
            sources.push(rel);
        }
        files = sources;
    }
    files.sort();
    let out = File::create(zip_path)?;
    let mut zip = zip::ZipWriter::new(out);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for rel in &files {
        let full = bundle_dir.join(rel);
        let mut f = File::open(&full)?;
        zip.start_file(rel, options)
            .map_err(|e| ShareError::ZipFailed(e.to_string()))?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf)?;
        zip.write_all(&buf)?;
    }
    let mut zip = zip
        .finish()
        .map_err(|e| ShareError::ZipFailed(e.to_string()))?;
    zip.flush()?;
    let bytes = zip.metadata()?.len();
    Ok(ZipInfo {
        path: zip_path.to_path_buf(),
        entries: files,
        bytes,
    })
}

fn same_file_identity(source: &Path, output: &Path) -> ShareResult<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let source_meta = std::fs::metadata(source)?;
        let output_meta = std::fs::metadata(output)?;
        return Ok(source_meta.dev() == output_meta.dev() && source_meta.ino() == output_meta.ino());
    }
    #[cfg(not(unix))]
    {
        let _ = source;
        let _ = output;
        Ok(false)
    }
}

/// Collect relative file paths under `dir`, skipping directories
/// and symlinks (a bundle must be plain files).
fn collect_files(root: &Path, dir: &Path, out: &mut Vec<String>) -> ShareResult<()> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    entries.sort();
    for path in entries {
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            collect_files(root, &path, out)?;
        } else if meta.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| ShareError::ZipFailed(e.to_string()))?
                .to_string_lossy()
                .replace('\\', "/");
            out.push(rel);
        }
    }
    Ok(())
}

/// Entry names inside a zip, in archive order.
pub fn list_zip(zip_path: &Path) -> ShareResult<Vec<String>> {
    let f = File::open(zip_path)?;
    let mut archive = zip::ZipArchive::new(f).map_err(|e| ShareError::ZipFailed(e.to_string()))?;
    let mut names = Vec::with_capacity(archive.len());
    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .map_err(|e| ShareError::ZipFailed(e.to_string()))?;
        names.push(entry.name().to_string());
    }
    Ok(names)
}

/// Read one entry's bytes out of a zip, rejecting entries above
/// [`MAX_ZIP_ENTRY_BYTES`] before unbounded decompression or allocation.
pub fn read_zip_entry(zip_path: &Path, name: &str) -> ShareResult<Vec<u8>> {
    let f = File::open(zip_path)?;
    let mut archive = zip::ZipArchive::new(f).map_err(|e| ShareError::ZipFailed(e.to_string()))?;
    let entry = archive
        .by_name(name)
        .map_err(|e| ShareError::ZipFailed(format!("entry {name} not found: {e}")))?;
    let declared_size = entry.size();
    read_entry_with_limit(entry, declared_size, MAX_ZIP_ENTRY_BYTES)
}

/// Assert a zip contains exactly the expected entries (order-free).
/// Returns the sorted entry list on success.
pub fn verify_zip_contains(zip_path: &Path, expected: &[&str]) -> ShareResult<Vec<String>> {
    let mut got = list_zip(zip_path)?;
    got.sort();
    let mut want: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
    want.sort();
    if got != want {
        return Err(ShareError::ZipFailed(format!(
            "zip contents mismatch: got {got:?}, want {want:?}"
        )));
    }
    Ok(got)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::tests::Scratch;

    #[test]
    fn zip_round_trip_preserves_files_and_bytes() {
        let s = Scratch::new("zip-roundtrip");
        let bundle = s.bundle();
        // Add a nested file so the walk is exercised.
        std::fs::write(bundle.join("pkg").join("extra.txt"), "nested-data").unwrap();
        let zip_path = s.path.join("my-game-web.zip");
        let info = create_zip(&bundle, &zip_path).unwrap();
        assert_eq!(
            info.entries,
            vec![
                "pkg/extra.txt".to_string(),
                "pkg/stanbeyond_game_bg.wasm".to_string(),
                "stanbeyond-game.html".to_string(),
            ],
            "entries must be sorted relative paths"
        );
        assert!(info.bytes > 0);
        // Round-trip: every entry reads back byte-identical.
        assert_eq!(
            read_zip_entry(&zip_path, "stanbeyond-game.html").unwrap(),
            b"<html>fake game</html>"
        );
        assert_eq!(
            read_zip_entry(&zip_path, "pkg/extra.txt").unwrap(),
            b"nested-data"
        );
        assert_eq!(
            read_zip_entry(&zip_path, "pkg/stanbeyond_game_bg.wasm").unwrap(),
            b"\0asm\x01\0\0\0fake-wasm-bytes"
        );
        // The zip really is a zip: starts with the PK signature.
        let raw = std::fs::read(&zip_path).unwrap();
        assert_eq!(&raw[..4], b"PK\x03\x04");
        verify_zip_contains(
            &zip_path,
            &[
                "stanbeyond-game.html",
                "pkg/stanbeyond_game_bg.wasm",
                "pkg/extra.txt",
            ],
        )
        .unwrap();
    }

    #[test]
    fn zip_entry_reader_enforces_declared_and_actual_size_limits() {
        let declared_too_large = read_entry_with_limit(std::io::Cursor::new(b"ignored"), 9, 8);
        assert!(matches!(declared_too_large, Err(ShareError::ZipFailed(_))));

        // The declaration can be small while the decompressed stream is
        // larger; only limit + 1 bytes may be read before rejecting it.
        let actual_too_large = read_entry_with_limit(std::io::Cursor::new(b"123456789"), 1, 8);
        assert!(matches!(actual_too_large, Err(ShareError::ZipFailed(_))));
        assert_eq!(
            read_entry_with_limit(std::io::Cursor::new(b"safe"), 4, 8).unwrap(),
            b"safe"
        );
    }

    #[test]
    fn zip_does_not_include_existing_destination_inside_bundle() {
        let s = Scratch::new("zip-inside-bundle");
        let bundle = s.bundle();
        let archive = bundle.join("archive.zip");
        std::fs::write(&archive, b"old archive bytes").unwrap();

        let info = create_zip(&bundle, &archive).unwrap();
        assert!(!info.entries.iter().any(|entry| entry == "archive.zip"));
        verify_zip_contains(
            &archive,
            &["stanbeyond-game.html", "pkg/stanbeyond_game_bg.wasm"],
        )
        .unwrap();
    }

    #[test]
    fn zip_rejects_a_missing_bundle_dir() {
        let s = Scratch::new("zip-missing");
        let err = create_zip(&s.path.join("nope"), &s.path.join("x.zip")).unwrap_err();
        assert!(matches!(err, ShareError::ZipFailed(_)));
        assert!(err.to_string().contains("does not exist"));
    }

    #[test]
    fn zip_contents_mismatch_is_reported() {
        let s = Scratch::new("zip-mismatch");
        let bundle = s.bundle();
        let zip_path = s.path.join("g.zip");
        create_zip(&bundle, &zip_path).unwrap();
        let err =
            verify_zip_contains(&zip_path, &["stanbeyond-game.html", "nope.txt"]).unwrap_err();
        assert!(err.to_string().contains("zip contents mismatch"));
    }

    #[test]
    fn zip_of_empty_dir_produces_an_empty_valid_zip() {
        let s = Scratch::new("zip-empty");
        let empty = s.path.join("empty");
        std::fs::create_dir(&empty).unwrap();
        let zip_path = s.path.join("e.zip");
        let info = create_zip(&empty, &zip_path).unwrap();
        assert!(info.entries.is_empty());
        assert_eq!(list_zip(&zip_path).unwrap(), Vec::<String>::new());
    }
}
