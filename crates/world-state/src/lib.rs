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
//!
//! Versions: the current format is [`FORMAT_VERSION`] (1). Older saves
//! do not silently start fresh — [`migrate`] loads them with
//! version-branching: v1 loads as-is, and a v0 save (a pre-feature
//! plain-variables object, before world state existed) migrates its
//! mappable variables into a v1 delta set. Unknown versions are an
//! error, never a silent reset.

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
        let value: serde_json::Value = serde_json::from_str(text)?;
        Self::from_current_value(value)
    }

    fn from_current_value(value: serde_json::Value) -> Result<Self, WorldStateError> {
        if value.get("format_version").is_none() || value.get("deltas").is_none() {
            return Err(WorldStateError::BadSaveData(
                "current world-state JSON requires `format_version` and `deltas`; use `migrate` for legacy plain variables".to_string(),
            ));
        }
        let state: Self = serde_json::from_value(value)?;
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
                let state = Self::from_current_value(value.clone())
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

    /// Load the stored delta set, migrating supported older formats.
    /// A missing file is an empty world state (first playthrough),
    /// not an error; unknown versions are rejected.
    pub fn load(&self) -> Result<WorldState, WorldStateError> {
        self.load_migrated()
    }

    /// Load the stored delta set, migrating an older format when
    /// needed. A file with `format_version` 1 loads as-is; a file
    /// with no `format_version` (a pre-feature plain-variables save)
    /// migrates v0 -> v1 through [`migrate`]. A missing file is
    /// still an empty world state; an unknown version is an error,
    /// never a silent fresh start.
    pub fn load_migrated(&self) -> Result<WorldState, WorldStateError> {
        let path = self.path();
        if !path.exists() {
            return Ok(WorldState::new());
        }
        let text = fs::read_to_string(path)?;
        let value: serde_json::Value = serde_json::from_str(&text)?;
        let version = match value.get("format_version") {
            None => 0,
            Some(v) => v.as_u64().ok_or_else(|| {
                WorldStateError::BadSaveData(
                    "format_version must be a non-negative integer".to_string(),
                )
            })?,
        };
        let version = u32::try_from(version).map_err(|_| {
            WorldStateError::BadSaveData(format!("format_version {version} does not fit in u32"))
        })?;
        migrate(version, &text)
    }
}

/// Load a world state from JSON of a given format version, migrating
/// older formats forward. This is the version-branching loader:
///
/// * `old_version == FORMAT_VERSION` (1, the only version that has
///   shipped): plain [`WorldState::from_json`] — validated, no changes.
/// * `old_version == 0`: a pre-feature save — a plain JSON object of
///   the save's variables, from before world state existed. Variables
///   that map to world facts are carried over (the `kind:object_id`
///   key scheme documented on `migrate_v0` below); anything else is
///   dropped, never erroring the load. The result is a v1
///   [`WorldState`].
/// * Any other version: [`WorldStateError::UnsupportedFormatVersion`].
///   A future v2 ships a `2 => ...` arm here; an unknown version is
///   never silently treated as a fresh world.
///
/// Malformed JSON is a serde error, not a fresh start.
pub fn migrate(old_version: u32, json: &str) -> Result<WorldState, WorldStateError> {
    match old_version {
        FORMAT_VERSION => WorldState::from_json(json),
        0 => migrate_v0(json),
        other => Err(WorldStateError::UnsupportedFormatVersion(other)),
    }
}

/// Migrate a v0 save: a plain JSON object of the old save's variables
/// (no `format_version`, no `deltas` wrapper — world state did not
/// exist yet, so world facts lived as ordinary variables). The key
/// scheme, `kind:object_id`:
///
/// * `"destroyed:<id>": true` → the object was destroyed.
/// * `"looted:<id>": true` → the object was looted.
/// * `"moved:<id>": [x, y, z]` (or `{"x","y","z"}`) → moved position.
/// * `"npc_position:<id>": [x, y, z]` → the NPC's last-known position.
///
/// `false` values record nothing (a `false` is "not destroyed", not a
/// fact worth keeping). Keys with no `:` or an empty id, values of the
/// wrong shape, and non-finite positions are unmappable and skipped:
/// a v0 variable was never validated, so a bad one is dropped rather
/// than failing the whole migration. Everything else (scores,
/// settings, ...) is not world state and is dropped too.
fn migrate_v0(json: &str) -> Result<WorldState, WorldStateError> {
    let value: serde_json::Value = serde_json::from_str(json)?;
    let vars = value.as_object().ok_or_else(|| {
        WorldStateError::BadSaveData(
            "v0 world state must be a JSON object of plain variables".to_string(),
        )
    })?;
    let mut state = WorldState::new();
    for (key, val) in vars {
        let Some((kind, id)) = key.split_once(':') else {
            continue;
        };
        if id.is_empty() {
            continue;
        }
        match kind {
            "destroyed" if val.as_bool() == Some(true) => state.destroy(id),
            "looted" if val.as_bool() == Some(true) => state.loot(id),
            "moved" => {
                if let Some(pos) = parse_v0_position(val) {
                    if pos.is_finite() {
                        let _ = state.move_object(id, pos);
                    }
                }
            }
            "npc_position" => {
                if let Some(pos) = parse_v0_position(val) {
                    if pos.is_finite() {
                        let _ = state.set_npc_position(id, pos);
                    }
                }
            }
            _ => {}
        }
    }
    state.prune_empty();
    Ok(state)
}

/// Read a `[x, y, z]` array or an `{"x","y","z"}` object as a
/// position. `None` when the shape is wrong.
fn parse_v0_position(value: &serde_json::Value) -> Option<Vec3> {
    if let Some(arr) = value.as_array() {
        if arr.len() == 3 {
            let x = arr[0].as_f64()? as f32;
            let y = arr[1].as_f64()? as f32;
            let z = arr[2].as_f64()? as f32;
            return Some(Vec3::new(x, y, z));
        }
        return None;
    }
    if let Some(obj) = value.as_object() {
        let x = obj.get("x")?.as_f64()? as f32;
        let y = obj.get("y")?.as_f64()? as f32;
        let z = obj.get("z")?.as_f64()? as f32;
        return Some(Vec3::new(x, y, z));
    }
    None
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
    fn migrate_v0_plain_variables_become_v1_world_state() {
        let v0 = serde_json::json!({
            "score": 12,
            "destroyed:barrel-1": true,
            "looted:chest-1": true,
            "destroyed:rock-1": false,
            "moved:rock-1": [21.0, 0.0, 19.0],
            "npc_position:npc-mara": {"x": 42.0, "y": 0.0, "z": 7.0},
            "unrelated-key": "whatever",
        })
        .to_string();
        let state = migrate(0, &v0).unwrap();
        assert_eq!(state.format_version, FORMAT_VERSION);
        assert!(state.is_destroyed("barrel-1"));
        assert!(state.is_looted("chest-1"));
        assert!(!state.is_destroyed("rock-1"), "false records nothing");
        assert_eq!(
            state.delta("rock-1").unwrap().moved_position,
            Some(Vec3::new(21.0, 0.0, 19.0))
        );
        assert_eq!(
            state.delta("npc-mara").unwrap().npc_position,
            Some(Vec3::new(42.0, 0.0, 7.0))
        );
        // The migrated state applies to a fresh scene like a native
        // v1 save — the old save does not silently start fresh.
        let scene = apply_on_load(&fresh_scene(), &state);
        assert!(scene.get("barrel-1").unwrap().destroyed);
        assert!(scene.get("chest-1").unwrap().looted);
        assert_eq!(
            scene.get("npc-mara").unwrap().position,
            Vec3::new(42.0, 0.0, 7.0)
        );
        // ...and it round-trips as v1 from here on.
        let back = WorldState::from_json(&state.to_json().unwrap()).unwrap();
        assert_eq!(state, back);
    }

    #[test]
    fn migrate_v1_is_just_loading_and_unknown_versions_error() {
        let mut state = WorldState::new();
        state.destroy("barrel-1");
        let json = state.to_json().unwrap();
        assert_eq!(migrate(1, &json).unwrap(), state);
        assert!(matches!(
            migrate(2, &json),
            Err(WorldStateError::UnsupportedFormatVersion(2))
        ));
        assert!(matches!(
            migrate(99, "{}"),
            Err(WorldStateError::UnsupportedFormatVersion(99))
        ));
        // Malformed JSON is a serde error, not a silent fresh start.
        assert!(migrate(0, "not json").is_err());
        assert!(migrate(1, "not json").is_err());
    }

    #[test]
    fn migrate_v0_skips_unmappable_entries() {
        // Note: a JSON number outside f64 range (e.g. 1e999) is not
        // "wrong-shaped" — serde_json rejects the whole document at
        // parse time, so the migration errors (see the test below),
        // it is not skipped. Non-finite positions cannot otherwise
        // arrive from JSON; `parse_v0_position` still guards them.
        let v0 = r#"{"moved:rock-1": "not-a-position", "moved:barrel-1": [1.0, 2.0], "moved:crate-1": [1.0, "two", 3.0], "destroyed:": true, "destroyed:chest-1": true}"#;
        let state = migrate(0, v0).unwrap();
        assert!(state.is_destroyed("chest-1"));
        assert!(state.delta("rock-1").is_none(), "wrong shape is dropped");
        assert!(
            state.delta("barrel-1").is_none(),
            "wrong-length position is dropped"
        );
        assert!(
            state.delta("crate-1").is_none(),
            "non-numeric component is dropped"
        );
        assert!(state.delta("").is_none(), "empty id is dropped");
    }

    #[test]
    fn migrate_v0_number_out_of_f64_range_is_a_parse_error() {
        // serde_json rejects a number outside f64 range while
        // parsing the document ("number out of range"), so the
        // migration fails loudly instead of silently starting fresh
        // — the save is corrupt, not merely unmappable.
        let v0 = r#"{"moved:barrel-1": [1e999, 0.0, 0.0]}"#;
        assert!(migrate(0, v0).is_err());
    }

    #[test]
    fn store_load_migrated_reads_a_v0_file() {
        let dir = temp_dir("migrate-v0");
        let store = WorldStateStore::new(&dir);
        let v0 = r#"{"destroyed:barrel-1": true, "looted:chest-1": true}"#;
        fs::write(store.path(), v0).unwrap();
        let state = store.load_migrated().unwrap();
        assert_eq!(state.format_version, FORMAT_VERSION);
        assert!(state.is_destroyed("barrel-1"));
        assert!(state.is_looted("chest-1"));
        // A v1 file loads the same way, and a missing file is empty.
        let dir2 = temp_dir("migrate-v1");
        let store2 = WorldStateStore::new(&dir2);
        let mut s = WorldState::new();
        s.destroy("rock-1");
        store2.save(&s).unwrap();
        assert!(store2.load_migrated().unwrap().is_destroyed("rock-1"));
        let store3 = WorldStateStore::new(temp_dir("migrate-missing"));
        assert!(store3.load_migrated().unwrap().deltas.is_empty());
    }

    #[test]
    fn ordinary_store_load_migrates_legacy_world_facts() {
        let dir = temp_dir("ordinary-load-migrate-v0");
        let store = WorldStateStore::new(&dir);
        fs::write(store.path(), r#"{"destroyed:barrel-1":true}"#).unwrap();

        let state = store.load().unwrap();
        assert!(state.is_destroyed("barrel-1"));
        assert_eq!(state.format_version, FORMAT_VERSION);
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
    fn legacy_plain_variables_are_not_parsed_as_an_empty_current_state() {
        let legacy = r#"{"destroyed:barrel-1":true}"#;
        assert!(matches!(
            WorldState::from_json(legacy),
            Err(WorldStateError::BadSaveData(_))
        ));

        let mut save = GameSave::new(1, "village");
        save.variables.insert(
            SAVE_VARIABLE_KEY.to_string(),
            serde_json::json!({"destroyed:barrel-1": true}),
        );
        assert!(matches!(
            WorldState::from_save(&save),
            Err(WorldStateError::BadSaveData(_))
        ));
        assert!(migrate(0, legacy).unwrap().is_destroyed("barrel-1"));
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
