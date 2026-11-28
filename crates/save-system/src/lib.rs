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
use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;

pub const AUTOSAVE_SLOT: u32 = 0;
pub const MAX_SLOTS: u32 = 9;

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
    fn default() -> Self { QualityMode::Auto }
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

fn default_volume() -> f32 { 1.0 }
fn default_profile() -> String { "default".into() }
fn default_language() -> String { "en".into() }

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
        self.master_volume = self.master_volume.clamp(0.0, 1.0);
        self.music_volume = self.music_volume.clamp(0.0, 1.0);
        self.sfx_volume = self.sfx_volume.clamp(0.0, 1.0);
        if self.bindings_profile.trim().is_empty() {
            return Err(SaveError::InvalidSettings("bindings_profile must not be empty".into()));
        }
        if self.language.trim().is_empty() {
            return Err(SaveError::InvalidSettings("language must not be empty".into()));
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

fn default_true() -> bool { true }
fn default_interval() -> u64 { 300 }

impl Default for AutosavePolicy {
    fn default() -> Self {
        Self { enabled: true, interval_secs: 300, on_scene_change: true }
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
        Self { saves_dir: saves_dir.into(), autosave: AutosavePolicy::default(), last_autosave_at: None }
    }
    pub fn with_policy(saves_dir: impl Into<PathBuf>, autosave: AutosavePolicy) -> Self {
        Self { saves_dir: saves_dir.into(), autosave, last_autosave_at: None }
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
        let path = self.slot_path(slot);
        fs::write(&path, serde_json::to_string_pretty(&save)?)?;
        Ok(path)
    }

    /// Load a slot. A missing file is `SlotEmpty`; a file that is not
    /// valid JSON / not a `GameSave` is `Corrupt` — never a panic.
    pub fn load(&self, slot: u32) -> Result<GameSave, SaveError> {
        Self::check_slot(slot)?;
        let path = self.slot_path(slot);
        if !path.exists() {
            return Err(SaveError::SlotEmpty(slot));
        }
        let text = fs::read_to_string(&path)?;
        serde_json::from_str::<GameSave>(&text).map_err(|e| SaveError::Corrupt(slot, e.to_string()))
    }

    pub fn delete(&self, slot: u32) -> Result<(), SaveError> {
        Self::check_slot(slot)?;
        let path = self.slot_path(slot);
        if path.exists() {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    /// Slots that currently hold a save, in numeric order.
    pub fn list_slots(&self) -> Vec<u32> {
        let mut slots = Vec::new();
        for slot in 0..=MAX_SLOTS {
            if self.slot_path(slot).exists() {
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
                let label = if self.slot_path(s).exists() { format!("{label} (saved)") } else { label };
                (s, label)
            })
            .collect()
    }

    /// Run the autosave policy: writes `save` into the autosave slot
    /// when `due()` says so. Returns `Some(path)` when it wrote.
    /// `now` is unix seconds (injected so tests don't need to sleep);
    /// `scene_changed` is true on a scene transition.
    pub fn maybe_autosave(&mut self, save: &GameSave, now: u64, scene_changed: bool) -> Result<Option<PathBuf>, SaveError> {
        let since = self.last_autosave_at.map(|t| now.saturating_sub(t)).unwrap_or(u64::MAX);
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
        let path = self.settings_path();
        fs::write(&path, serde_json::to_string_pretty(&settings)?)?;
        Ok(path)
    }

    /// Load settings; missing file returns `Settings::default()`.
    /// A corrupt file is a clean `Corrupt`-style error, never a panic.
    pub fn load_settings(&self) -> Result<Settings, SaveError> {
        let path = self.settings_path();
        if !path.exists() {
            return Ok(Settings::default());
        }
        let text = fs::read_to_string(&path)?;
        let mut settings: Settings =
            serde_json::from_str(&text).map_err(|e| SaveError::Corrupt(u32::MAX, e.to_string()))?;
        settings.validate()?;
        Ok(settings)
    }
}

pub fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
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
        assert!(m.slot_options().iter().any(|(s, l)| *s == 3 && l.contains("saved")));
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
        assert!(matches!(m.save(99, &sample_save(99)), Err(SaveError::SlotOutOfRange(99))));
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
        // Empty profile is rejected, not silently stored.
        s.bindings_profile = String::new();
        assert!(m.save_settings(&s).is_err());
        let _ = fs::remove_dir_all(dir);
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
        fs::write(dir.join("saves").join("slot_1.json"), r#"{"totally":"different"}"#).unwrap();
        assert!(matches!(m.load(1), Err(SaveError::Corrupt(1, _))));
        // Corrupt settings file: same clean error, defaults NOT silently returned.
        fs::write(dir.join("saves").join("settings.json"), "garbage[").unwrap();
        assert!(matches!(m.load_settings(), Err(SaveError::Corrupt(_, _))));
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
