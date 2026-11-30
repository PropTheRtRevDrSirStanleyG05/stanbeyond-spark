//! Persistent world state — destroyed objects, looted chests, NPC
//! positions persist across sessions (open-world item 53).
//!
//! This crate extends the `save-system` crate (item 15) without
//! modifying it: world deltas ride inside a `GameSave`'s `variables`
//! map under the key `"world_state"` (read-only use of the public
//! `save-system` API — `SaveManager::save` / `load`, `GameSave`), so a
//! normal slot save/load carries the world with it. A standalone
//! `world_state.json` file store is also provided for games that want
//! the world separate from slots.
//!
//! The core operation is pure: [`apply_on_load`] takes a fresh scene
//! and a stored delta set and returns the scene with the deltas
//! applied. A delta for an object that no longer exists in the scene
//! is ignored cleanly (no error, no panic).

use save_system::GameSave;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use thiserror::Error;

/// Key under which world deltas are stored in a `GameSave`'s variables.
pub const SAVE_VARIABLE_KEY: &str = "world_state";
/// Standalone file name inside a saves directory.
pub const WORLD_STATE_FILE: &str = "world_state.json";
/// Current delta-format version.
pub const FORMAT_VERSION: u32 = 1;

#[derive(Debug, Error)]
pub enum WorldStateError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serde error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("unsupported world-state format version: {0}")]
    UnsupportedFormatVersion(u32),
    #[error("world state in save is not a valid delta set: {0}")]
    BadSaveData(String),
    #[error("position for object `{0}` contains a non-finite coordinate")]
    InvalidPosition(String),
    #[error("delta map key `{key}` does not match delta object id `{object_id}`")]
    DeltaKeyMismatch { key: String, object_id: String },
}

/// A 3D position. Local copy (not engine-core's Vec3) so this crate
/// only depends on `save-system`, not the whole engine.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }
}

fn validate_position(object_id: &str, position: Vec3) -> Result<(), WorldStateError> {
    if position.is_finite() {
        Ok(())
    } else {
        Err(WorldStateError::InvalidPosition(object_id.to_string()))
    }
}

/// Persistent delta for one world object, keyed by its stable object id.
/// Only the fields that changed need to be set; `None` / `false` means
/// "no change recorded".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObjectDelta {
    pub object_id: String,
    /// The object was destroyed (prop smashed, door broken down, ...).
    #[serde(default)]
    pub destroyed: bool,
    /// The object was looted (chest opened, cache emptied, ...).
    #[serde(default)]
    pub looted: bool,
    /// The object was moved to a new position (dragged, knocked over).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved_position: Option<Vec3>,
    /// Last-known position of an NPC (keyed by the NPC's id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub npc_position: Option<Vec3>,
}

impl ObjectDelta {
    pub fn new(object_id: impl Into<String>) -> Self {
        Self {
            object_id: object_id.into(),
            destroyed: false,
            looted: false,
            moved_position: None,
            npc_position: None,
        }
    }

    pub fn is_empty(&self) -> bool {
        !self.destroyed
            && !self.looted
            && self.moved_position.is_none()
            && self.npc_position.is_none()
    }
}

/// The whole persistent delta set for one world / save.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorldState {
    #[serde(default = "default_format_version")]
    pub format_version: u32,
    #[serde(default)]
    pub deltas: HashMap<String, ObjectDelta>,
}

fn default_format_version() -> u32 {
    FORMAT_VERSION
}

impl Default for WorldState {
    fn default() -> Self {
        Self {
            format_version: FORMAT_VERSION,
            deltas: HashMap::new(),
        }
    }
}

impl WorldState {
    pub fn new() -> Self {
        Self::default()
    }

    fn entry(&mut self, object_id: &str) -> &mut ObjectDelta {
        self.deltas
            .entry(object_id.to_string())
            .or_insert_with(|| ObjectDelta::new(object_id))
    }

    pub fn destroy(&mut self, object_id: &str) {
        self.entry(object_id).destroyed = true;
    }

    pub fn loot(&mut self, object_id: &str) {
        self.entry(object_id).looted = true;
    }

    pub fn move_object(&mut self, object_id: &str, position: Vec3) -> Result<(), WorldStateError> {
        validate_position(object_id, position)?;
        self.entry(object_id).moved_position = Some(position);
        Ok(())
    }

    pub fn set_npc_position(
        &mut self,
        npc_id: &str,
        position: Vec3,
    ) -> Result<(), WorldStateError> {
        validate_position(npc_id, position)?;
        self.entry(npc_id).npc_position = Some(position);
        Ok(())
    }

    pub fn delta(&self, object_id: &str) -> Option<&ObjectDelta> {
        self.deltas.get(object_id)
    }

    pub fn is_destroyed(&self, object_id: &str) -> bool {
        self.delta(object_id).map(|d| d.destroyed).unwrap_or(false)
    }

    pub fn is_looted(&self, object_id: &str) -> bool {
        self.delta(object_id).map(|d| d.looted).unwrap_or(false)
    }

    /// Drop deltas that record no change (keeps saves small).
    pub fn prune_empty(&mut self) {
        self.deltas.retain(|_, d| !d.is_empty());
    }

    pub fn to_json(&self) -> Result<String, WorldStateError> {
        self.validate_format_version()?;
        self.validate()?;
        Ok(serde_json::to_string_pretty(self)?)
    }

    pub fn from_json(text: &str) -> Result<Self, WorldStateError> {
        let state: Self = serde_json::from_str(text)?;
        state.validate_format_version()?;
        state.validate()?;
        Ok(state)
    }

    fn validate(&self) -> Result<(), WorldStateError> {
        for (key, delta) in &self.deltas {
            if key != &delta.object_id {
                return Err(WorldStateError::DeltaKeyMismatch {
                    key: key.clone(),
                    object_id: delta.object_id.clone(),
                });
            }
            if delta.moved_position.is_some_and(|p| !p.is_finite())
                || delta.npc_position.is_some_and(|p| !p.is_finite())
            {
                return Err(WorldStateError::InvalidPosition(key.clone()));
            }
        }
        Ok(())
    }

    fn validate_format_version(&self) -> Result<(), WorldStateError> {
        if self.format_version != FORMAT_VERSION {
            return Err(WorldStateError::UnsupportedFormatVersion(
                self.format_version,
            ));
        }
        Ok(())
    }

    // -- save-system integration (read-only use of its public API) -----

    /// Serialise this delta set as the JSON value stored in a
    /// `GameSave`'s `variables` map under [`SAVE_VARIABLE_KEY`].
    pub fn to_save_variable(&self) -> Result<serde_json::Value, WorldStateError> {
        self.validate_format_version()?;
        self.validate()?;
        Ok(serde_json::to_value(self)?)
    }

    /// Read a delta set back out of a `GameSave`'s variables.
    /// `Ok(None)` = the save carries no world state (e.g. an older
    /// save from before this feature); the game just starts fresh.
    pub fn from_save(save: &GameSave) -> Result<Option<Self>, WorldStateError> {
        match save.variables.get(SAVE_VARIABLE_KEY) {
            None => Ok(None),
            Some(value) => {
                let state: Self = serde_json::from_value(value.clone())
                    .map_err(|e| WorldStateError::BadSaveData(e.to_string()))?;
                state
                    .validate_format_version()
                    .map_err(|e| WorldStateError::BadSaveData(e.to_string()))?;
                state
                    .validate()
                    .map_err(|e| WorldStateError::BadSaveData(e.to_string()))?;
                Ok(Some(state))
            }
        }
    }

    /// Attach this delta set to a `GameSave` (mutates only the save's
    /// `variables` map — no `save-system` internals touched).
    pub fn attach_to_save(&self, save: &mut GameSave) -> Result<(), WorldStateError> {
        save.variables
            .insert(SAVE_VARIABLE_KEY.to_string(), self.to_save_variable()?);
        Ok(())
    }
}

/// Standalone file store: `world_state.json` next to the save slots.
/// Uses only the filesystem, not `SaveManager` internals (there is no
/// public accessor for the saves directory, so the caller passes the
/// directory explicitly — see README.md).
pub struct WorldStateStore {
    dir: PathBuf,
}

impl WorldStateStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join(WORLD_STATE_FILE)
    }

    pub fn save(&self, state: &WorldState) -> Result<PathBuf, WorldStateError> {
        fs::create_dir_all(&self.dir)?;
        let path = self.path();
        fs::write(&path, state.to_json()?)?;
        Ok(path)
    }

    /// Load the stored delta set. A missing file is an empty world
    /// state (first playthrough), not an error.
    pub fn load(&self) -> Result<WorldState, WorldStateError> {
        let path = self.path();
        if !path.exists() {
            return Ok(WorldState::new());
        }
        WorldState::from_json(&fs::read_to_string(path)?)
    }
}

/// One object in a freshly loaded scene, before world deltas are
/// applied. Minimal on purpose: the runtime maps its own scene
/// objects into this shape, calls [`apply_on_load`], and maps back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SceneObject {
    pub id: String,
    /// e.g. "prop", "chest", "npc", "door". Deltas apply regardless
    /// of kind; the kind is carried so callers can filter.
    pub kind: String,
    pub position: Vec3,
    #[serde(default)]
    pub destroyed: bool,
    #[serde(default)]
    pub looted: bool,
}

impl SceneObject {
    pub fn new(id: impl Into<String>, kind: impl Into<String>, position: Vec3) -> Self {
        Self {
            id: id.into(),
            kind: kind.into(),
            position,
            destroyed: false,
            looted: false,
        }
    }
}

/// A freshly loaded scene (objects in their authored state).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Scene {
    pub objects: Vec<SceneObject>,
}

impl Scene {
    pub fn new(objects: Vec<SceneObject>) -> Self {
        Self { objects }
    }

    pub fn get(&self, id: &str) -> Option<&SceneObject> {
        self.objects.iter().find(|o| o.id == id)
    }
}

/// Pure function: apply a stored delta set to a fresh scene and return
/// the scene as the player should find it. Destroyed stays destroyed,
/// looted stays looted, moved objects sit at their moved position,
/// NPCs at their last-known position. A delta whose object id is not
/// in the scene is ignored cleanly.
pub fn apply_on_load(scene: &Scene, state: &WorldState) -> Scene {
    // The fields are public, so callers can construct invalid states without
    // going through from_json/from_save. Never apply a mismatched or invalid
    // delta set to a scene through this infallible API.
    if state.validate_format_version().is_err() || state.validate().is_err() {
        return scene.clone();
    }
    let mut out = scene.clone();
    for obj in &mut out.objects {
        if let Some(delta) = state.delta(&obj.id) {
            if delta.destroyed {
                obj.destroyed = true;
            }
            if delta.looted {
                obj.looted = true;
            }
            if let Some(pos) = delta.moved_position {
                obj.position = pos;
            }
            // NPCs: last-known position wins over the authored spawn.
            if obj.kind == "npc" {
                if let Some(pos) = delta.npc_position {
                    obj.position = pos;
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use save_system::{GameSave, SaveManager};

    fn fresh_scene() -> Scene {
        Scene::new(vec![
            SceneObject::new("barrel-1", "prop", Vec3::new(1.0, 0.0, 1.0)),
            SceneObject::new("chest-1", "chest", Vec3::new(5.0, 0.0, 5.0)),
            SceneObject::new("npc-mara", "npc", Vec3::new(10.0, 0.0, 10.0)),
            SceneObject::new("rock-1", "prop", Vec3::new(20.0, 0.0, 20.0)),
        ])
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("world-state-test-{name}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn destroy_save_reload_stays_destroyed() {
        let dir = temp_dir("destroy");
        let store = WorldStateStore::new(&dir);
        let mut state = WorldState::new();
        state.destroy("barrel-1");
        store.save(&state).unwrap();

        // A fresh session loads the stored deltas and applies them.
        let loaded = store.load().unwrap();
        let scene = apply_on_load(&fresh_scene(), &loaded);
        assert!(scene.get("barrel-1").unwrap().destroyed);
        assert!(
            !scene.get("rock-1").unwrap().destroyed,
            "untouched objects stay intact"
        );
    }

    #[test]
    fn loot_chest_reload_stays_looted() {
        let dir = temp_dir("loot");
        let store = WorldStateStore::new(&dir);
        let mut state = WorldState::new();
        state.loot("chest-1");
        store.save(&state).unwrap();

        let loaded = store.load().unwrap();
        let scene = apply_on_load(&fresh_scene(), &loaded);
        assert!(scene.get("chest-1").unwrap().looted);
        assert!(
            !scene.get("chest-1").unwrap().destroyed,
            "looting is not destroying"
        );
    }

    #[test]
    fn npc_positions_restore_and_moved_objects_restore() {
        let dir = temp_dir("npc");
        let store = WorldStateStore::new(&dir);
        let mut state = WorldState::new();
        state
            .set_npc_position("npc-mara", Vec3::new(42.0, 0.0, 7.0))
            .unwrap();
        state
            .move_object("rock-1", Vec3::new(21.0, 0.0, 19.0))
            .unwrap();
        store.save(&state).unwrap();

        let loaded = store.load().unwrap();
        let scene = apply_on_load(&fresh_scene(), &loaded);
        assert_eq!(
            scene.get("npc-mara").unwrap().position,
            Vec3::new(42.0, 0.0, 7.0)
        );
        assert_eq!(
            scene.get("rock-1").unwrap().position,
            Vec3::new(21.0, 0.0, 19.0)
        );
    }

    #[test]
    fn delta_for_missing_object_is_ignored_cleanly() {
        let mut state = WorldState::new();
        state.destroy("ghost-object-that-was-removed-in-an-update");
        state.loot("another-gone-chest");
        // Must not error, must not touch any real object.
        let scene = apply_on_load(&fresh_scene(), &state);
        assert_eq!(scene, fresh_scene());
    }

    #[test]
    fn missing_world_state_file_loads_as_empty() {
        let dir = temp_dir("missing");
        let store = WorldStateStore::new(&dir);
        let state = store.load().unwrap();
        assert!(state.deltas.is_empty());
        assert_eq!(apply_on_load(&fresh_scene(), &state), fresh_scene());
    }

    #[test]
    fn world_state_rides_inside_a_save_system_slot() {
        // Read-only use of the save-system public API: the world deltas
        // travel in GameSave.variables through SaveManager::save/load.
        let dir = temp_dir("slot");
        let saves = dir.join("saves");
        let mgr = SaveManager::new(&saves);

        let mut state = WorldState::new();
        state.destroy("barrel-1");
        state.loot("chest-1");
        state
            .set_npc_position("npc-mara", Vec3::new(42.0, 0.0, 7.0))
            .unwrap();

        let mut save = GameSave::new(3, "village");
        state.attach_to_save(&mut save).unwrap();
        mgr.save(3, &save).unwrap();

        // New session: load the slot, extract the world, apply it.
        let loaded_save = mgr.load(3).unwrap();
        let restored = WorldState::from_save(&loaded_save)
            .unwrap()
            .expect("world state in save");
        let scene = apply_on_load(&fresh_scene(), &restored);
        assert!(
            scene.get("barrel-1").unwrap().destroyed,
            "destroyed stays destroyed via slot"
        );
        assert!(
            scene.get("chest-1").unwrap().looted,
            "looted stays looted via slot"
        );
        assert_eq!(
            scene.get("npc-mara").unwrap().position,
            Vec3::new(42.0, 0.0, 7.0)
        );

        // A save with no world state reads back as None, not an error.
        let plain = GameSave::new(1, "village");
        assert!(WorldState::from_save(&plain).unwrap().is_none());
    }

    #[test]
    fn corrupt_world_state_in_save_is_a_clean_error() {
        let mut save = GameSave::new(1, "village");
        save.variables.insert(
            SAVE_VARIABLE_KEY.to_string(),
            serde_json::json!({"format_version": "not-a-number", "deltas": []}),
        );
        assert!(matches!(
            WorldState::from_save(&save),
            Err(WorldStateError::BadSaveData(_))
        ));
    }

    #[test]
    fn unsupported_format_version_is_rejected_before_use() {
        let json = serde_json::json!({
            "format_version": FORMAT_VERSION + 1,
            "deltas": {}
        })
        .to_string();
        assert!(matches!(
            WorldState::from_json(&json),
            Err(WorldStateError::UnsupportedFormatVersion(version)) if version == FORMAT_VERSION + 1
        ));

        let mut save = GameSave::new(1, "village");
        save.variables.insert(
            SAVE_VARIABLE_KEY.to_string(),
            serde_json::json!({"format_version": FORMAT_VERSION + 1, "deltas": {}}),
        );
        assert!(matches!(
            WorldState::from_save(&save),
            Err(WorldStateError::BadSaveData(_))
        ));
    }

    #[test]
    fn json_round_trip_and_prune() {
        let mut state = WorldState::new();
        state.destroy("barrel-1");
        state
            .deltas
            .insert("empty".to_string(), ObjectDelta::new("empty"));
        state.prune_empty();
        assert!(!state.deltas.contains_key("empty"));
        let json = state.to_json().unwrap();
        let back = WorldState::from_json(&json).unwrap();
        assert_eq!(state, back);
        assert!(state.is_destroyed("barrel-1"));
        assert!(!state.is_looted("barrel-1"));
    }

    #[test]
    fn default_world_state_uses_the_current_format_version() {
        let state = WorldState::default();
        assert_eq!(state.format_version, FORMAT_VERSION);
        assert!(state.deltas.is_empty());

        let save = GameSave::new(1, "village");
        let restored = WorldState::from_save(&save).unwrap().unwrap_or_default();
        assert_eq!(restored.format_version, FORMAT_VERSION);
        assert!(restored.deltas.is_empty());
    }

    #[test]
    fn non_finite_positions_are_rejected_and_never_persisted() {
        let dir = temp_dir("non-finite");
        let store = WorldStateStore::new(&dir);
        let mut state = WorldState::new();
        assert!(matches!(
            state.move_object("rock-1", Vec3::new(f32::NAN, 0.0, 0.0)),
            Err(WorldStateError::InvalidPosition(id)) if id == "rock-1"
        ));
        assert!(matches!(
            state.set_npc_position("npc-mara", Vec3::new(0.0, f32::INFINITY, 0.0)),
            Err(WorldStateError::InvalidPosition(id)) if id == "npc-mara"
        ));
        assert!(
            state.deltas.is_empty(),
            "rejected mutations are not recorded"
        );

        state.deltas.insert(
            "rock-1".to_string(),
            ObjectDelta {
                moved_position: Some(Vec3::new(0.0, 0.0, f32::NEG_INFINITY)),
                ..ObjectDelta::new("rock-1")
            },
        );
        assert!(matches!(
            store.save(&state),
            Err(WorldStateError::InvalidPosition(_))
        ));
        assert!(
            !store.path().exists(),
            "invalid coordinates cannot be persisted"
        );
    }

    #[test]
    fn mismatched_delta_key_is_rejected_before_it_can_destroy_another_object() {
        let json = serde_json::json!({
            "format_version": FORMAT_VERSION,
            "deltas": {
                "barrel-1": {"object_id": "ghost-object", "destroyed": true}
            }
        })
        .to_string();
        assert!(matches!(
            WorldState::from_json(&json),
            Err(WorldStateError::DeltaKeyMismatch { key, object_id })
                if key == "barrel-1" && object_id == "ghost-object"
        ));
        assert!(!fresh_scene().get("barrel-1").unwrap().destroyed);
    }

    #[test]
    fn apply_on_load_fails_closed_for_directly_constructed_mismatched_state() {
        let mut state = WorldState::new();
        state.deltas.insert(
            "barrel-1".to_string(),
            ObjectDelta {
                object_id: "ghost-object".to_string(),
                destroyed: true,
                ..ObjectDelta::new("ghost-object")
            },
        );

        assert_eq!(apply_on_load(&fresh_scene(), &state), fresh_scene());
    }
}

#[cfg(test)]
mod audit_regressions {
    use super::*;
    use save_system::GameSave;

    #[test]
    fn unsupported_versions_are_rejected_by_all_write_paths() {
        let mut state = WorldState::new();
        state.format_version = FORMAT_VERSION + 1;
        assert!(state.to_json().is_err());
        assert!(state.to_save_variable().is_err());

        let mut save = GameSave::new(1, "village");
        assert!(state.attach_to_save(&mut save).is_err());

        let dir =
            std::env::temp_dir().join(format!("world-state-bad-version-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = WorldStateStore::new(&dir);
        assert!(store.save(&state).is_err());
        assert!(!store.path().exists());
        let _ = fs::remove_dir_all(dir);
    }
}
