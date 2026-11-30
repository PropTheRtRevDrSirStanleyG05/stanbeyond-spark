//! Built-in save system: save slots, autosave, settings storage.
//!
//! One dropdown in the editor / exported game picks the slot (or the
//! autosave slot) and one dropdown picks the settings preset. Game
//! state is scene id + variables + flags, stored as JSON under a
//! `saves/` directory. A corrupted save file returns a clean
//! `SaveError` — loading never panics.
//!
//! Slot numbering: slot 0 is the autosave slot; slots 1..=MAX_SLOTS
//! are the numbered player slots. Slot ids are validated so a bad
//! slot number can never escape the `saves/` directory.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;

pub const AUTOSAVE_SLOT: u32 = 0;
pub const MAX_SLOTS: u32 = 9;
/// Maximum JSON size for one game save. Loading is bounded to avoid
/// allocating attacker-controlled or corrupted files without limit.
pub const MAX_SAVE_BYTES: usize = 64 * 1024 * 1024;
/// Maximum JSON size for user settings.
pub const MAX_SETTINGS_BYTES: usize = 1024 * 1024;

fn read_regular_file_without_following_symlinks(
    path: &std::path::Path,
    max_bytes: usize,
) -> std::io::Result<String> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(not(any(unix, windows)))]
    {
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.file_type().is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "save path is not a regular file",
            ));
        }
    }

    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "save path is not a regular file",
        ));
    }
    if metadata.len() > max_bytes as u64 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("file exceeds the {max_bytes}-byte size limit"),
        ));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "refusing to read a reparse-point save file",
            ));
        }
    }
    let mut text = String::new();
    file.take(max_bytes.saturating_add(1) as u64)
        .read_to_string(&mut text)?;
    if text.len() > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("file exceeds the {max_bytes}-byte size limit"),
        ));
    }
    Ok(text)
}

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

fn write_json_atomically(path: &std::path::Path, contents: &str) -> Result<(), SaveError> {
    let parent = path.parent().unwrap_or_else(|| std::path::Path::new("."));
    let file_name = path.file_name().unwrap_or_default().to_string_lossy();
    let (temp_path, mut temp_file) = loop {
        let id = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp_path = parent.join(format!(".{file_name}.{}.{}.tmp", std::process::id(), id));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&temp_path) {
            Ok(file) => break (temp_path, file),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    };

    let write_result = temp_file
        .write_all(contents.as_bytes())
        .and_then(|_| preserve_existing_permissions(&temp_path, path))
        .and_then(|_| temp_file.sync_all());
    drop(temp_file);
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp_path);
        return Err(error.into());
    }
    if let Err(error) = replace_file_atomically(&temp_path, path) {
        let _ = fs::remove_file(&temp_path);
        return Err(error.into());
    }
    // The replacement has already happened if this fails. Returning the
    // error is intentional: callers must not mistake an unsynced directory
    // entry for a fully durable save.
    sync_parent_directory(parent)?;
    Ok(())
}

#[cfg(unix)]
fn sync_parent_directory(parent: &std::path::Path) -> std::io::Result<()> {
    // Syncing the file contents does not make the rename durable; sync the
    // containing directory to persist the directory-entry update as well.
    fs::File::open(parent)?.sync_all()
}

#[cfg(not(unix))]
fn sync_parent_directory(_parent: &std::path::Path) -> std::io::Result<()> {
    // Portable std APIs do not expose a containing-directory sync on other
    // platforms. In particular, this cannot promise POSIX-style rename
    // durability there (Windows replacement uses its own platform behavior).
    Ok(())
}

#[cfg(not(windows))]
fn preserve_existing_permissions(
    temp_path: &std::path::Path,
    destination: &std::path::Path,
) -> std::io::Result<()> {
    match fs::symlink_metadata(destination) {
        Ok(metadata) if metadata.file_type().is_file() => {
            // std exposes mode bits separately; Linux access ACLs are copied
            // after the mode so chmod cannot rewrite the ACL mask afterward.
            fs::set_permissions(temp_path, metadata.permissions())?;
            #[cfg(target_os = "linux")]
            preserve_posix_access_acl(temp_path, destination)?;
            Ok(())
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(target_os = "linux")]
fn preserve_posix_access_acl(
    temp_path: &std::path::Path,
    destination: &std::path::Path,
) -> std::io::Result<()> {
    const ACCESS_ACL_XATTR: &str = "system.posix_acl_access";
    if let Some(acl) = xattr::get(destination, ACCESS_ACL_XATTR)? {
        xattr::set(temp_path, ACCESS_ACL_XATTR, &acl)?;
    }
    Ok(())
}

#[cfg(windows)]
fn preserve_existing_permissions(
    _temp_path: &std::path::Path,
    _destination: &std::path::Path,
) -> std::io::Result<()> {
    // ReplaceFileW merges the destination's attributes and DACL atomically.
    Ok(())
}

#[cfg(not(windows))]
fn replace_file_atomically(
    source: &std::path::Path,
    destination: &std::path::Path,
) -> std::io::Result<()> {
    fs::rename(source, destination)
}

#[cfg(windows)]
fn replace_file_atomically(
    source: &std::path::Path,
    destination: &std::path::Path,
) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;

    #[link(name = "Kernel32")]
    extern "system" {
        fn ReplaceFileW(
            replaced: *const u16,
            replacement: *const u16,
            backup: *const u16,
            flags: u32,
            exclude: *mut std::ffi::c_void,
            reserved: *mut std::ffi::c_void,
        ) -> i32;
        fn MoveFileExW(existing: *const u16, replacement: *const u16, flags: u32) -> i32;
    }

    let source_wide: Vec<u16> = source
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let destination_wide: Vec<u16> = destination
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let destination_exists = match fs::symlink_metadata(destination) {
        Ok(metadata) if metadata.file_type().is_file() => true,
        Ok(_) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "save destination exists but is not a regular file",
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(error),
    };

    // ReplaceFileW preserves the replaced file's DACL and attributes. For a
    // new slot, MoveFileExW moves the same-directory temp file without a
    // replace flag, so a concurrently created destination is never clobbered.
    let succeeded = unsafe {
        if destination_exists {
            ReplaceFileW(
                destination_wide.as_ptr(),
                source_wide.as_ptr(),
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        } else {
            MoveFileExW(
                source_wide.as_ptr(),
                destination_wide.as_ptr(),
                MOVEFILE_WRITE_THROUGH,
            )
        }
    };
    if succeeded == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[derive(Debug, Error)]
pub enum SaveError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("save slot {0} is out of range (0 = autosave, 1..={MAX_SLOTS} = player slots)")]
    SlotOutOfRange(u32),
    #[error("no save in slot {0}")]
    SlotEmpty(u32),
    #[error("save file in slot {0} is corrupted: {1}")]
    Corrupt(u32, String),
    #[error("{kind} is {actual} bytes; maximum supported size is {limit} bytes")]
    TooLarge {
        kind: &'static str,
        actual: usize,
        limit: usize,
    },
    #[error("settings are invalid: {0}")]
    InvalidSettings(String),
    #[error("serde error: {0}")]
    Serde(#[from] serde_json::Error),
}

/// The quality dropdown, shared with engine-core's `QualityMode`
/// naming (this crate does not depend on engine-core; the editor maps
/// between the two — both use the same four variants).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QualityMode {
    Auto,
    Raster,
    RayTraced,
    FullPathTracing,
}

impl Default for QualityMode {
    fn default() -> Self {
        QualityMode::Auto
    }
}

/// One dropdown-friendly settings struct: volume, bindings profile
/// reference, quality mode, language, fullscreen. Stored as JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    /// Master volume, 0.0–1.0 (clamped on load).
    #[serde(default = "default_volume")]
    pub master_volume: f32,
    #[serde(default = "default_volume")]
    pub music_volume: f32,
    #[serde(default = "default_volume")]
    pub sfx_volume: f32,
    /// Name of the bindings profile (see the `input` crate); the
    /// settings file stores the reference, not the bindings themselves.
    #[serde(default = "default_profile")]
    pub bindings_profile: String,
    #[serde(default)]
    pub quality_mode: QualityMode,
    /// BCP 47-ish language code, e.g. "en", "fr" (see `localization`).
    #[serde(default = "default_language")]
    pub language: String,
    #[serde(default)]
    pub fullscreen: bool,
}

fn default_volume() -> f32 {
    1.0
}
fn default_profile() -> String {
    "default".into()
}
fn default_language() -> String {
    "en".into()
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            master_volume: 1.0,
            music_volume: 1.0,
            sfx_volume: 1.0,
            bindings_profile: "default".into(),
            quality_mode: QualityMode::Auto,
            language: "en".into(),
            fullscreen: false,
        }
    }
}

impl Settings {
    /// Clamp volumes into range; reject empty profile / language.
    pub fn validate(&mut self) -> Result<(), SaveError> {
        for (name, volume) in [
            ("master_volume", &mut self.master_volume),
            ("music_volume", &mut self.music_volume),
            ("sfx_volume", &mut self.sfx_volume),
        ] {
            if !volume.is_finite() {
                return Err(SaveError::InvalidSettings(format!("{name} must be finite")));
            }
            *volume = (*volume).clamp(0.0, 1.0);
        }
        if self.bindings_profile.trim().is_empty() {
            return Err(SaveError::InvalidSettings(
                "bindings_profile must not be empty".into(),
            ));
        }
        if self.language.trim().is_empty() {
            return Err(SaveError::InvalidSettings(
                "language must not be empty".into(),
            ));
        }
        Ok(())
    }
}

/// One saved game: scene + variables + flags (+ playtime).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GameSave {
    pub slot: u32,
    pub scene_id: String,
    /// Arbitrary game variables (score, health, inventory counts...).
    #[serde(default)]
    pub variables: HashMap<String, Value>,
    /// Dialogue / quest flags, as plain strings.
    #[serde(default)]
    pub flags: HashSet<String>,
    /// Seconds of playtime at save time.
    #[serde(default)]
    pub playtime_secs: u64,
    /// Unix seconds when the save was written.
    #[serde(default)]
    pub saved_at: u64,
}

impl GameSave {
    pub fn new(slot: u32, scene_id: impl Into<String>) -> Self {
        Self {
            slot,
            scene_id: scene_id.into(),
            variables: HashMap::new(),
            flags: HashSet::new(),
            playtime_secs: 0,
            saved_at: now_secs(),
        }
    }
}

/// When the autosave fires.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutosavePolicy {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Fire every N seconds of play (checked by `due()`).
    #[serde(default = "default_interval")]
    pub interval_secs: u64,
    /// Also fire on every scene change.
    #[serde(default = "default_true")]
    pub on_scene_change: bool,
}

fn default_true() -> bool {
    true
}
fn default_interval() -> u64 {
    300
}

impl Default for AutosavePolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_secs: 300,
            on_scene_change: true,
        }
    }
}

impl AutosavePolicy {
    /// Should an autosave fire now? `secs_since_last` is the time
    /// since the last autosave; `scene_changed` is true if the player
    /// just entered a new scene.
    pub fn due(&self, secs_since_last: u64, scene_changed: bool) -> bool {
        if !self.enabled {
            return false;
        }
        if scene_changed && self.on_scene_change {
            return true;
        }
        secs_since_last >= self.interval_secs
    }
}

/// Manages `saves/` under a game directory: slots, autosave, settings.
pub struct SaveManager {
    saves_dir: PathBuf,
    pub autosave: AutosavePolicy,
    last_autosave_at: Option<u64>,
}

impl SaveManager {
    pub fn new(saves_dir: impl Into<PathBuf>) -> Self {
        Self {
            saves_dir: saves_dir.into(),
            autosave: AutosavePolicy::default(),
            last_autosave_at: None,
        }
    }
    pub fn with_policy(saves_dir: impl Into<PathBuf>, autosave: AutosavePolicy) -> Self {
        Self {
            saves_dir: saves_dir.into(),
            autosave,
            last_autosave_at: None,
        }
    }

    fn check_slot(slot: u32) -> Result<(), SaveError> {
        if slot > MAX_SLOTS {
            return Err(SaveError::SlotOutOfRange(slot));
        }
        Ok(())
    }

    fn slot_path(&self, slot: u32) -> PathBuf {
        self.saves_dir.join(format!("slot_{slot}.json"))
    }
    fn slot_file_exists(&self, slot: u32) -> bool {
        fs::symlink_metadata(self.slot_path(slot))
            .is_ok_and(|metadata| metadata.file_type().is_file())
    }
    fn settings_path(&self) -> PathBuf {
        self.saves_dir.join("settings.json")
    }

    /// Write a game save into a slot (0 = autosave slot).
    pub fn save(&self, slot: u32, save: &GameSave) -> Result<PathBuf, SaveError> {
        Self::check_slot(slot)?;
        fs::create_dir_all(&self.saves_dir)?;
        let mut save = save.clone();
        save.slot = slot;
        save.saved_at = now_secs();
        let contents = serde_json::to_string_pretty(&save)?;
        ensure_within_size("save file", contents.len(), MAX_SAVE_BYTES)?;
        let path = self.slot_path(slot);
        write_json_atomically(&path, &contents)?;
        Ok(path)
    }

    /// Load a slot. A missing file is `SlotEmpty`; a file that is not
    /// valid JSON / not a `GameSave` is `Corrupt` — never a panic.
    pub fn load(&self, slot: u32) -> Result<GameSave, SaveError> {
        Self::check_slot(slot)?;
        let path = self.slot_path(slot);
        let text = match read_regular_file_without_following_symlinks(&path, MAX_SAVE_BYTES) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(SaveError::SlotEmpty(slot));
            }
            Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
                return Err(SaveError::Corrupt(slot, error.to_string()));
            }
            Err(error) => return Err(error.into()),
        };
        let save = serde_json::from_str::<GameSave>(&text)
            .map_err(|e| SaveError::Corrupt(slot, e.to_string()))?;
        if save.slot != slot {
            return Err(SaveError::Corrupt(
                slot,
                format!("embedded slot {} does not match requested slot", save.slot),
            ));
        }
        Ok(save)
    }

    pub fn delete(&self, slot: u32) -> Result<(), SaveError> {
        Self::check_slot(slot)?;
        let path = self.slot_path(slot);
        match fs::symlink_metadata(&path) {
            Ok(_) => fs::remove_file(path)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    /// Slots that currently hold a save, in numeric order.
    pub fn list_slots(&self) -> Vec<u32> {
        let mut slots = Vec::new();
        for slot in 0..=MAX_SLOTS {
            if self.slot_file_exists(slot) {
                slots.push(slot);
            }
        }
        slots
    }

    /// Dropdown-friendly slot list for the editor / load menu:
    /// (slot, label) — slot 0 is labelled "Autosave".
    pub fn slot_options(&self) -> Vec<(u32, String)> {
        (0..=MAX_SLOTS)
            .map(|s| {
                let label = if s == AUTOSAVE_SLOT {
                    "Autosave".to_string()
                } else {
                    format!("Slot {s}")
                };
                let label = if self.slot_file_exists(s) {
                    format!("{label} (saved)")
                } else {
                    label
                };
                (s, label)
            })
            .collect()
    }

    /// Run the autosave policy: writes `save` into the autosave slot
    /// when `due()` says so. Returns `Some(path)` when it wrote.
    /// `now` is unix seconds (injected so tests don't need to sleep);
    /// `scene_changed` is true on a scene transition.
    pub fn maybe_autosave(
        &mut self,
        save: &GameSave,
        now: u64,
        scene_changed: bool,
    ) -> Result<Option<PathBuf>, SaveError> {
        let since = self
            .last_autosave_at
            .map(|t| now.saturating_sub(t))
            .unwrap_or(u64::MAX);
        if !self.autosave.due(since, scene_changed) {
            return Ok(None);
        }
        let path = self.save(AUTOSAVE_SLOT, save)?;
        self.last_autosave_at = Some(now);
        Ok(Some(path))
    }

    /// Store settings (validated + clamped first).
    pub fn save_settings(&self, settings: &Settings) -> Result<PathBuf, SaveError> {
        let mut settings = settings.clone();
        settings.validate()?;
        fs::create_dir_all(&self.saves_dir)?;
        let contents = serde_json::to_string_pretty(&settings)?;
        ensure_within_size("settings file", contents.len(), MAX_SETTINGS_BYTES)?;
        let path = self.settings_path();
        write_json_atomically(&path, &contents)?;
        Ok(path)
    }

    /// Load settings; missing file returns `Settings::default()`.
    /// A corrupt file is a clean `Corrupt`-style error, never a panic.
    pub fn load_settings(&self) -> Result<Settings, SaveError> {
        let path = self.settings_path();
        let text = match read_regular_file_without_following_symlinks(&path, MAX_SETTINGS_BYTES) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Settings::default());
            }
            Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
                return Err(SaveError::Corrupt(u32::MAX, error.to_string()));
            }
            Err(error) => return Err(error.into()),
        };
        let mut settings: Settings =
            serde_json::from_str(&text).map_err(|e| SaveError::Corrupt(u32::MAX, e.to_string()))?;
        settings.validate()?;
        Ok(settings)
    }
}

fn ensure_within_size(kind: &'static str, actual: usize, limit: usize) -> Result<(), SaveError> {
    if actual > limit {
        return Err(SaveError::TooLarge {
            kind,
            actual,
            limit,
        });
    }
    Ok(())
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_manager() -> (PathBuf, SaveManager) {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("save-system-test-{n}-{}", std::process::id()));
        let m = SaveManager::new(dir.join("saves"));
        (dir, m)
    }

    fn sample_save(slot: u32) -> GameSave {
        let mut s = GameSave::new(slot, "village");
        s.variables.insert("score".into(), Value::from(42));
        s.variables.insert("health".into(), Value::from(87));
        s.flags.insert("met_elder".into());
        s.playtime_secs = 3600;
        s
    }

    #[test]
    fn save_slot_round_trip() {
        let (dir, m) = temp_manager();
        let save = sample_save(3);
        let path = m.save(3, &save).unwrap();
        assert!(path.exists());
        let back = m.load(3).unwrap();
        assert_eq!(back.scene_id, "village");
        assert_eq!(back.variables.get("score"), Some(&Value::from(42)));
        assert!(back.flags.contains("met_elder"));
        assert_eq!(back.playtime_secs, 3600);
        assert_eq!(m.list_slots(), vec![3]);
        assert!(m
            .slot_options()
            .iter()
            .any(|(s, l)| *s == 3 && l.contains("saved")));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn repeated_save_replaces_existing_slot() {
        let (dir, manager) = temp_manager();
        let first = sample_save(3);
        manager.save(3, &first).unwrap();

        let mut replacement = sample_save(3);
        replacement.scene_id = "castle".to_string();
        replacement
            .variables
            .insert("score".into(), Value::from(99));
        manager.save(3, &replacement).unwrap();

        let loaded = manager.load(3).unwrap();
        assert_eq!(loaded.scene_id, "castle");
        assert_eq!(loaded.variables.get("score"), Some(&Value::from(99)));
        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn new_save_is_private_and_overwrite_preserves_file_mode() {
        use std::os::unix::fs::PermissionsExt;

        let (dir, manager) = temp_manager();
        let path = manager.save(4, &sample_save(4)).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);

        // An execute bit cannot arise from the usual 0666 creation mode, so
        // this also verifies exact mode preservation independent of umask.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        manager.save(4, &sample_save(4)).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn overwrite_preserves_named_posix_access_acl() {
        let (dir, manager) = temp_manager();
        let path = manager.save(5, &sample_save(5)).unwrap();
        const ACCESS_ACL_XATTR: &str = "system.posix_acl_access";

        // Linux POSIX ACL xattr v2: owner, named user, group, mask, other.
        let entries = [
            (0x01u16, 0x07u16, u32::MAX),
            (0x02, 0x04, 12_345),
            (0x04, 0x05, u32::MAX),
            (0x10, 0x05, u32::MAX),
            (0x20, 0x00, u32::MAX),
        ];
        let mut acl = 2u32.to_le_bytes().to_vec();
        for (tag, permissions, id) in entries {
            acl.extend_from_slice(&tag.to_le_bytes());
            acl.extend_from_slice(&permissions.to_le_bytes());
            acl.extend_from_slice(&id.to_le_bytes());
        }
        if let Err(error) = xattr::set(&path, ACCESS_ACL_XATTR, &acl) {
            if matches!(
                error.kind(),
                std::io::ErrorKind::Unsupported | std::io::ErrorKind::PermissionDenied
            ) {
                let _ = fs::remove_dir_all(dir);
                return;
            }
            panic!("could not set test POSIX ACL: {error}");
        }
        let original_acl = xattr::get(&path, ACCESS_ACL_XATTR)
            .unwrap()
            .expect("test ACL should be present");

        manager.save(5, &sample_save(5)).unwrap();

        assert_eq!(
            xattr::get(&path, ACCESS_ACL_XATTR).unwrap(),
            Some(original_acl),
            "atomic replacement must retain named ACL entries"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn failed_atomic_replace_preserves_destination_and_cleans_temp_file() {
        let (dir, manager) = temp_manager();
        fs::create_dir_all(&manager.saves_dir).unwrap();
        let destination = manager.slot_path(1);
        // A directory at the destination forces rename to fail.
        fs::create_dir(&destination).unwrap();
        assert!(manager.save(1, &sample_save(1)).is_err());
        assert!(destination.is_dir());
        let leftovers: Vec<_> = fs::read_dir(&manager.saves_dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn load_missing_slot_is_clean_error_and_delete_works() {
        let (dir, m) = temp_manager();
        assert!(matches!(m.load(2), Err(SaveError::SlotEmpty(2))));
        m.save(2, &sample_save(2)).unwrap();
        m.delete(2).unwrap();
        assert!(matches!(m.load(2), Err(SaveError::SlotEmpty(2))));
        assert!(matches!(m.load(99), Err(SaveError::SlotOutOfRange(99))));
        assert!(matches!(
            m.save(99, &sample_save(99)),
            Err(SaveError::SlotOutOfRange(99))
        ));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn autosave_writes_on_trigger_and_not_otherwise() {
        let (dir, mut m) = temp_manager();
        // Default policy: on, 300s interval, on scene change.
        // First call with no scene change and no prior autosave: due
        // (never autosaved before counts as overdue).
        let save = sample_save(0);
        assert!(m.maybe_autosave(&save, 1_000, false).unwrap().is_some());
        assert!(m.load(AUTOSAVE_SLOT).is_ok());
        // 10s later, no scene change: not due.
        assert!(m.maybe_autosave(&save, 1_010, false).unwrap().is_none());
        // Scene change: due immediately.
        assert!(m.maybe_autosave(&save, 1_020, true).unwrap().is_some());
        // Disabled policy: never fires.
        m.autosave.enabled = false;
        assert!(m.maybe_autosave(&save, 1_000_000, true).unwrap().is_none());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn settings_round_trip_with_clamping() {
        let (dir, m) = temp_manager();
        // No file yet -> defaults.
        assert_eq!(m.load_settings().unwrap(), Settings::default());
        let mut s = Settings {
            master_volume: 1.5, // out of range: must clamp, not reject
            music_volume: 0.5,
            sfx_volume: 0.8,
            bindings_profile: "gamepad".into(),
            quality_mode: QualityMode::RayTraced,
            language: "fr".into(),
            fullscreen: true,
        };
        m.save_settings(&s).unwrap();
        let back = m.load_settings().unwrap();
        assert_eq!(back.master_volume, 1.0);
        assert_eq!(back.music_volume, 0.5);
        assert_eq!(back.bindings_profile, "gamepad");
        assert_eq!(back.quality_mode, QualityMode::RayTraced);
        assert_eq!(back.language, "fr");
        assert!(back.fullscreen);
        s.music_volume = 0.2;
        m.save_settings(&s).unwrap();
        assert_eq!(m.load_settings().unwrap().music_volume, 0.2);
        // Empty profile is rejected, not silently stored.
        s.bindings_profile = String::new();
        assert!(m.save_settings(&s).is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn settings_reject_non_finite_volumes() {
        let (_dir, m) = temp_manager();
        let mut settings = Settings::default();
        settings.master_volume = f32::NAN;
        assert!(matches!(
            m.save_settings(&settings),
            Err(SaveError::InvalidSettings(_))
        ));
    }

    #[test]
    fn corrupted_save_returns_clean_error_never_panics() {
        let (dir, m) = temp_manager();
        fs::create_dir_all(dir.join("saves")).unwrap();
        fs::write(dir.join("saves").join("slot_1.json"), "{not json at all").unwrap();
        match m.load(1) {
            Err(SaveError::Corrupt(1, _)) => {}
            other => panic!("expected Corrupt(1, _), got {other:?}"),
        }
        // Valid JSON but the wrong shape is also Corrupt, not a panic.
        fs::write(
            dir.join("saves").join("slot_1.json"),
            r#"{"totally":"different"}"#,
        )
        .unwrap();
        assert!(matches!(m.load(1), Err(SaveError::Corrupt(1, _))));
        // Corrupt settings file: same clean error, defaults NOT silently returned.
        fs::write(dir.join("saves").join("settings.json"), "garbage[").unwrap();
        assert!(matches!(m.load_settings(), Err(SaveError::Corrupt(_, _))));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn oversized_save_and_settings_files_return_corrupt_errors() {
        let (dir, manager) = temp_manager();
        fs::create_dir_all(&manager.saves_dir).unwrap();
        fs::File::create(manager.slot_path(1))
            .unwrap()
            .set_len(MAX_SAVE_BYTES as u64 + 1)
            .unwrap();
        assert!(matches!(
            manager.load(1),
            Err(SaveError::Corrupt(1, message)) if message.contains("size limit")
        ));

        fs::File::create(manager.settings_path())
            .unwrap()
            .set_len(MAX_SETTINGS_BYTES as u64 + 1)
            .unwrap();
        assert!(matches!(
            manager.load_settings(),
            Err(SaveError::Corrupt(u32::MAX, message)) if message.contains("size limit")
        ));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn serialized_size_limits_are_enforced() {
        assert!(matches!(
            ensure_within_size("save file", 9, 8),
            Err(SaveError::TooLarge {
                kind: "save file",
                actual: 9,
                limit: 8
            })
        ));
        assert!(ensure_within_size("settings file", 8, 8).is_ok());
    }

    #[test]
    fn load_rejects_save_with_a_different_embedded_slot() {
        let (dir, manager) = temp_manager();
        fs::create_dir_all(&manager.saves_dir).unwrap();
        let misplaced = serde_json::to_string(&sample_save(2)).unwrap();
        fs::write(manager.slot_path(1), misplaced).unwrap();

        assert!(matches!(
            manager.load(1),
            Err(SaveError::Corrupt(1, message)) if message.contains("embedded slot 2")
        ));
        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn load_rejects_symlinked_save_and_settings_files() {
        use std::os::unix::fs::symlink;

        let (dir, manager) = temp_manager();
        fs::create_dir_all(&manager.saves_dir).unwrap();
        let outside_save = dir.join("outside-save.json");
        fs::write(
            &outside_save,
            serde_json::to_string(&sample_save(1)).unwrap(),
        )
        .unwrap();
        let slot_link = manager.slot_path(1);
        symlink(&outside_save, &slot_link).unwrap();

        assert!(manager.load(1).is_err());
        assert!(manager.list_slots().is_empty());

        let outside_settings = dir.join("outside-settings.json");
        fs::write(
            &outside_settings,
            serde_json::to_string(&Settings::default()).unwrap(),
        )
        .unwrap();
        symlink(&outside_settings, manager.settings_path()).unwrap();
        assert!(manager.load_settings().is_err());

        manager.delete(1).unwrap();
        assert!(outside_save.exists());
        let dangling_link = manager.slot_path(2);
        symlink(dir.join("missing-save.json"), &dangling_link).unwrap();
        manager.delete(2).unwrap();
        assert!(fs::symlink_metadata(dangling_link).is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn settings_serde_round_trip() {
        let s = Settings::default();
        let json = serde_json::to_string(&s).unwrap();
        let back: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(s, back);
    }
}
