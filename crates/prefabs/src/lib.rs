//! STANBEYOND Spark — prefabs (launch-competitiveness item 20)
//!
//! Save any object as a reusable template; edit once, every copy
//! everywhere updates. A [`PrefabTemplate`] is a serialised
//! [`GameObject`](engine_core::GameObject) plus an overrides schema
//! (the list of property paths the editor offers as overridable
//! dropdown rows). An instance is NOT a copy: it holds the template id
//! plus per-instance overrides, and [`PrefabStore::resolve`] rebuilds
//! the live object as template + overrides on demand, so a template
//! edit propagates to every instance while each instance's own
//! overrides survive.
//!
//! Deletion policy (chosen, documented): deleting a template is
//! REFUSED while instances exist (`PrefabError::TemplateInUse`).
//! Remove the instances first, then the template deletes. Instances
//! are never silently orphaned — an orphan would keep rendering a
//! template that no longer exists, which is worse than a clear refusal.
//!
//! Overrides are dotted JSON paths into the serialised `GameObject`,
//! e.g. `position.x`, `physics.mass_kg`, `material.base_colour.0`,
//! `visible`. A path is accepted only if it already exists in the
//! template object (unknown paths are rejected, never invented).

use engine_core::GameObject;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum PrefabError {
    #[error("template '{0}' already exists")]
    DuplicateTemplate(String),
    #[error("template '{0}' does not exist")]
    UnknownTemplate(String),
    #[error("instance '{0}' already exists")]
    DuplicateInstance(String),
    #[error("instance '{0}' does not exist")]
    UnknownInstance(String),
    #[error("cannot delete template '{0}': {1} instance(s) still exist; remove them first")]
    TemplateInUse(String, usize),
    #[error("override path '{0}' does not exist on the template object")]
    UnknownOverridePath(String),
    #[error("override path '{0}' is reserved for prefab instance identity")]
    ReservedOverridePath(String),
    #[error("override value for '{0}' has the wrong type: {1}")]
    BadOverrideValue(String, String),
}

/// A reusable template: one serialised `GameObject` plus the schema of
/// property paths the editor offers as per-instance overrides.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrefabTemplate {
    pub id: String,
    pub name: String,
    /// Free-text description shown in the prefab browser.
    #[serde(default)]
    pub description: String,
    /// The template object itself.
    pub template: GameObject,
    /// Override schema: dotted paths (e.g. `position.x`,
    /// `physics.mass_kg`) the editor lists as overridable per instance.
    /// Empty = every existing path is overridable.
    #[serde(default)]
    pub override_fields: Vec<String>,
}

impl PrefabTemplate {
    pub fn new(id: &str, name: &str, template: GameObject) -> Self {
        Self {
            id: id.to_string(),
            name: name.to_string(),
            description: String::new(),
            template,
            override_fields: Vec::new(),
        }
    }

    /// Is this path overridable for instances of this template?
    pub fn path_overridable(&self, path: &str) -> bool {
        if matches!(path, "id" | "name") {
            return false;
        }
        if self.override_fields.is_empty() {
            return true;
        }
        self.override_fields.iter().any(|p| p == path)
    }
}

/// One live instance: a reference to its template plus the overrides
/// that make this copy different. The resolved object is rebuilt from
/// template + overrides by [`PrefabStore::resolve`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrefabInstance {
    pub id: String,
    pub template_id: String,
    pub name: String,
    /// Per-instance overrides: dotted path -> JSON value.
    #[serde(default)]
    pub overrides: HashMap<String, Value>,
}

impl PrefabInstance {
    pub fn new(id: &str, template_id: &str, name: &str) -> Self {
        Self {
            id: id.to_string(),
            template_id: template_id.to_string(),
            name: name.to_string(),
            overrides: HashMap::new(),
        }
    }
}

/// Set a dotted path (`a.b.0.c`) inside a JSON value. Array segments
/// are numeric indices. Returns false when any segment is missing.
fn set_path(root: &mut Value, path: &str, value: Value) -> bool {
    let segments: Vec<&str> = path.split('.').collect();
    let mut cur = root;
    for (i, seg) in segments.iter().enumerate() {
        let last = i == segments.len() - 1;
        if let Ok(idx) = seg.parse::<usize>() {
            match cur {
                Value::Array(arr) => {
                    if idx >= arr.len() {
                        return false;
                    }
                    if last {
                        arr[idx] = value;
                        return true;
                    }
                    cur = &mut arr[idx];
                }
                _ => return false,
            }
        } else {
            match cur {
                Value::Object(map) => {
                    if last {
                        if !map.contains_key(*seg) {
                            return false;
                        }
                        map.insert(seg.to_string(), value);
                        return true;
                    }
                    match map.get_mut(*seg) {
                        Some(next) => cur = next,
                        None => return false,
                    }
                }
                _ => return false,
            }
        }
    }
    false
}

/// Does this dotted path exist inside the JSON value?
fn path_exists(root: &Value, path: &str) -> bool {
    let mut cur = root;
    for seg in path.split('.') {
        if let Ok(idx) = seg.parse::<usize>() {
            match cur {
                Value::Array(arr) => {
                    if idx >= arr.len() {
                        return false;
                    }
                    cur = &arr[idx];
                }
                _ => return false,
            }
        } else {
            match cur {
                Value::Object(map) => match map.get(seg) {
                    Some(next) => cur = next,
                    None => return false,
                },
                _ => return false,
            }
        }
    }
    true
}

/// Apply an instance's overrides to a template object, producing the
/// live object. The result keeps the template's id/name unless the
/// overrides change them; the caller stamps the instance id/name on.
/// Paths are applied lexicographically, so parent paths precede their
/// descendants and a more-specific nested override wins consistently.
pub fn apply_overrides(template: &GameObject, overrides: &HashMap<String, Value>) -> GameObject {
    let mut value = serde_json::to_value(template).expect("GameObject serialises");
    let mut ordered_overrides: Vec<_> = overrides.iter().collect();
    ordered_overrides.sort_unstable_by(|left, right| left.0.cmp(right.0));
    for (path, v) in ordered_overrides {
        // Paths were validated at set time; a failure here is ignored
        // rather than panicking, so a stale override never breaks a load.
        let mut candidate = value.clone();
        if set_path(&mut candidate, path, v.clone())
            && serde_json::from_value::<GameObject>(candidate.clone()).is_ok()
        {
            value = candidate;
        }
    }
    serde_json::from_value(value).unwrap_or_else(|_| template.clone())
}

/// The prefab store: all templates and all instances in a project.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PrefabStore {
    pub templates: HashMap<String, PrefabTemplate>,
    pub instances: HashMap<String, PrefabInstance>,
}

impl PrefabStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Save a `GameObject` as a new template.
    pub fn create_template(
        &mut self,
        template: PrefabTemplate,
    ) -> Result<&PrefabTemplate, PrefabError> {
        if self.templates.contains_key(&template.id) {
            return Err(PrefabError::DuplicateTemplate(template.id));
        }
        let id = template.id.clone();
        self.templates.insert(id.clone(), template);
        Ok(self.templates.get(&id).unwrap())
    }

    /// Instantiate a template: creates the instance record and returns
    /// the resolved live object (template + current overrides, none
    /// yet). The instance keeps referencing the template by id.
    pub fn instantiate(
        &mut self,
        template_id: &str,
        instance_id: &str,
        name: &str,
    ) -> Result<GameObject, PrefabError> {
        if !self.templates.contains_key(template_id) {
            return Err(PrefabError::UnknownTemplate(template_id.to_string()));
        }
        if self.instances.contains_key(instance_id) {
            return Err(PrefabError::DuplicateInstance(instance_id.to_string()));
        }
        let instance = PrefabInstance::new(instance_id, template_id, name);
        self.instances.insert(instance_id.to_string(), instance);
        self.resolve(instance_id)
    }

    /// Rebuild an instance's live object from its template + overrides.
    pub fn resolve(&self, instance_id: &str) -> Result<GameObject, PrefabError> {
        let instance = self
            .instances
            .get(instance_id)
            .ok_or_else(|| PrefabError::UnknownInstance(instance_id.to_string()))?;
        let template = self
            .templates
            .get(&instance.template_id)
            .ok_or_else(|| PrefabError::UnknownTemplate(instance.template_id.clone()))?;
        let mut obj = apply_overrides(&template.template, &instance.overrides);
        obj.id = instance.id.clone();
        obj.name = instance.name.clone();
        Ok(obj)
    }

    /// Set one per-instance override. The path must exist on the
    /// template object and be in the template's override schema (when
    /// the schema is non-empty). The value must JSON-decode to the
    /// existing field's type — checked by round-tripping the override
    /// through the template object.
    pub fn set_override(
        &mut self,
        instance_id: &str,
        path: &str,
        value: Value,
    ) -> Result<(), PrefabError> {
        let instance = self
            .instances
            .get(instance_id)
            .ok_or_else(|| PrefabError::UnknownInstance(instance_id.to_string()))?;
        let template = self
            .templates
            .get(&instance.template_id)
            .ok_or_else(|| PrefabError::UnknownTemplate(instance.template_id.clone()))?;
        if matches!(path, "id" | "name") {
            return Err(PrefabError::ReservedOverridePath(path.to_string()));
        }
        if !template.path_overridable(path) {
            return Err(PrefabError::UnknownOverridePath(path.to_string()));
        }
        let template_json =
            serde_json::to_value(&template.template).expect("GameObject serialises");
        if !path_exists(&template_json, path) {
            return Err(PrefabError::UnknownOverridePath(path.to_string()));
        }
        // Type check: applying the override must still deserialise as
        // a GameObject (e.g. a string into a float field fails here).
        let mut probe = template_json.clone();
        if !set_path(&mut probe, path, value.clone()) {
            return Err(PrefabError::UnknownOverridePath(path.to_string()));
        }
        if serde_json::from_value::<GameObject>(probe).is_err() {
            return Err(PrefabError::BadOverrideValue(
                path.to_string(),
                "value does not match the field's type".to_string(),
            ));
        }
        self.instances
            .get_mut(instance_id)
            .unwrap()
            .overrides
            .insert(path.to_string(), value);
        Ok(())
    }

    /// Remove one per-instance override (the instance then follows the
    /// template for that property again). Returns false if absent.
    pub fn clear_override(&mut self, instance_id: &str, path: &str) -> bool {
        match self.instances.get_mut(instance_id) {
            Some(inst) => inst.overrides.remove(path).is_some(),
            None => false,
        }
    }

    /// The overrides an instance currently holds, sorted by path —
    /// what the inspector lists as "this copy differs here".
    pub fn overrides_of(&self, instance_id: &str) -> Result<Vec<(String, Value)>, PrefabError> {
        let instance = self
            .instances
            .get(instance_id)
            .ok_or_else(|| PrefabError::UnknownInstance(instance_id.to_string()))?;
        let mut out: Vec<(String, Value)> = instance
            .overrides
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out)
    }

    /// Edit a template in place. Returns the freshly resolved live
    /// object of EVERY instance of that template — this is the
    /// propagation step: the editor calls it after an edit and writes
    /// the returned objects back into the scene. Per-instance
    /// overrides are re-applied on top, so they survive the edit.
    pub fn update_template(
        &mut self,
        template_id: &str,
        new_template: GameObject,
    ) -> Result<Vec<(String, GameObject)>, PrefabError> {
        let template = self
            .templates
            .get_mut(template_id)
            .ok_or_else(|| PrefabError::UnknownTemplate(template_id.to_string()))?;
        template.template = new_template;
        let ids: Vec<String> = self
            .instances
            .values()
            .filter(|i| i.template_id == template_id)
            .map(|i| i.id.clone())
            .collect();
        let mut out = Vec::new();
        for id in ids {
            out.push((id.clone(), self.resolve(&id)?));
        }
        Ok(out)
    }

    /// All instance ids of a template, sorted.
    pub fn instances_of(&self, template_id: &str) -> Vec<String> {
        let mut ids: Vec<String> = self
            .instances
            .values()
            .filter(|i| i.template_id == template_id)
            .map(|i| i.id.clone())
            .collect();
        ids.sort();
        ids
    }

    /// Remove one instance. The template is untouched.
    pub fn remove_instance(&mut self, instance_id: &str) -> Result<PrefabInstance, PrefabError> {
        self.instances
            .remove(instance_id)
            .ok_or_else(|| PrefabError::UnknownInstance(instance_id.to_string()))
    }

    /// Delete a template. REFUSED while any instance exists — see the
    /// module docs for why. Remove the instances first.
    pub fn delete_template(&mut self, template_id: &str) -> Result<PrefabTemplate, PrefabError> {
        let count = self.instances_of(template_id).len();
        if count > 0 {
            return Err(PrefabError::TemplateInUse(template_id.to_string(), count));
        }
        self.templates
            .remove(template_id)
            .ok_or_else(|| PrefabError::UnknownTemplate(template_id.to_string()))
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    pub fn from_json(s: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_core::Vec3;

    fn coin_template() -> PrefabTemplate {
        let mut obj = GameObject::sprite_2d("tmpl-coin", "Coin", "sprites/coin.png");
        obj.physics.mass_kg = 1.0;
        PrefabTemplate::new("prefab-coin", "Coin", obj)
    }

    #[test]
    fn instantiate_two_copies_reference_the_template() {
        let mut store = PrefabStore::new();
        store.create_template(coin_template()).unwrap();
        let a = store
            .instantiate("prefab-coin", "inst-a", "Coin A")
            .unwrap();
        let b = store
            .instantiate("prefab-coin", "inst-b", "Coin B")
            .unwrap();
        assert_eq!(a.asset.as_deref(), Some("sprites/coin.png"));
        assert_eq!(b.asset.as_deref(), Some("sprites/coin.png"));
        assert_eq!(a.id, "inst-a");
        assert_eq!(b.id, "inst-b");
        assert_eq!(store.instances_of("prefab-coin"), vec!["inst-a", "inst-b"]);
    }

    #[test]
    fn edit_template_updates_both_copies() {
        let mut store = PrefabStore::new();
        store.create_template(coin_template()).unwrap();
        store
            .instantiate("prefab-coin", "inst-a", "Coin A")
            .unwrap();
        store
            .instantiate("prefab-coin", "inst-b", "Coin B")
            .unwrap();
        let mut edited = GameObject::sprite_2d("tmpl-coin", "Coin", "sprites/coin.png");
        edited.physics.mass_kg = 5.0;
        edited.position = Vec3::new(9.0, 0.0, 0.0);
        let updated = store.update_template("prefab-coin", edited).unwrap();
        assert_eq!(updated.len(), 2);
        for (id, obj) in &updated {
            assert!((obj.physics.mass_kg - 5.0).abs() < f32::EPSILON, "{id}");
            assert!((obj.position.x - 9.0).abs() < f32::EPSILON, "{id}");
        }
        // Resolving later gives the same propagated values.
        assert!((store.resolve("inst-a").unwrap().physics.mass_kg - 5.0).abs() < f32::EPSILON);
        assert!((store.resolve("inst-b").unwrap().physics.mass_kg - 5.0).abs() < f32::EPSILON);
    }

    #[test]
    fn per_instance_override_survives_a_template_edit() {
        let mut store = PrefabStore::new();
        store.create_template(coin_template()).unwrap();
        store
            .instantiate("prefab-coin", "inst-a", "Coin A")
            .unwrap();
        store
            .instantiate("prefab-coin", "inst-b", "Coin B")
            .unwrap();
        // Instance A is heavier than the template.
        store
            .set_override("inst-a", "physics.mass_kg", serde_json::json!(2.5))
            .unwrap();
        assert!((store.resolve("inst-a").unwrap().physics.mass_kg - 2.5).abs() < f32::EPSILON);
        // Template edit: mass 1.0 -> 4.0, position changes.
        let mut edited = GameObject::sprite_2d("tmpl-coin", "Coin", "sprites/coin.png");
        edited.physics.mass_kg = 4.0;
        edited.position = Vec3::new(3.0, 0.0, 0.0);
        let updated = store.update_template("prefab-coin", edited).unwrap();
        let a = updated
            .iter()
            .find(|(id, _)| id == "inst-a")
            .unwrap()
            .1
            .clone();
        let b = updated
            .iter()
            .find(|(id, _)| id == "inst-b")
            .unwrap()
            .1
            .clone();
        assert!(
            (a.physics.mass_kg - 2.5).abs() < f32::EPSILON,
            "override survives"
        );
        assert!(
            (a.position.x - 3.0).abs() < f32::EPSILON,
            "non-overridden prop follows template"
        );
        assert!(
            (b.physics.mass_kg - 4.0).abs() < f32::EPSILON,
            "plain instance follows template"
        );
        // And the inspector can list exactly what differs on A.
        let overrides = store.overrides_of("inst-a").unwrap();
        assert_eq!(overrides.len(), 1);
        assert_eq!(overrides[0].0, "physics.mass_kg");
    }

    #[test]
    fn nested_override_wins_over_parent_override() {
        let mut store = PrefabStore::new();
        store.create_template(coin_template()).unwrap();
        store
            .instantiate("prefab-coin", "inst-a", "Coin A")
            .unwrap();
        store
            .instantiate("prefab-coin", "inst-b", "Coin B")
            .unwrap();

        let parent = serde_json::json!({"x": 10.0, "y": 20.0, "z": 30.0});
        store
            .set_override("inst-a", "position.x", serde_json::json!(5.0))
            .unwrap();
        store
            .set_override("inst-a", "position", parent.clone())
            .unwrap();
        store.set_override("inst-b", "position", parent).unwrap();
        store
            .set_override("inst-b", "position.x", serde_json::json!(5.0))
            .unwrap();

        let expected = Vec3::new(5.0, 20.0, 30.0);
        assert_eq!(store.resolve("inst-a").unwrap().position, expected);
        assert_eq!(store.resolve("inst-b").unwrap().position, expected);
    }

    #[test]
    fn clear_override_makes_instance_follow_template_again() {
        let mut store = PrefabStore::new();
        store.create_template(coin_template()).unwrap();
        store
            .instantiate("prefab-coin", "inst-a", "Coin A")
            .unwrap();
        store
            .set_override("inst-a", "position.x", serde_json::json!(7.0))
            .unwrap();
        assert!((store.resolve("inst-a").unwrap().position.x - 7.0).abs() < f32::EPSILON);
        assert!(store.clear_override("inst-a", "position.x"));
        assert!((store.resolve("inst-a").unwrap().position.x - 0.0).abs() < f32::EPSILON);
        assert!(!store.clear_override("inst-a", "position.x"));
    }

    #[test]
    fn delete_template_refused_while_instances_exist() {
        let mut store = PrefabStore::new();
        store.create_template(coin_template()).unwrap();
        store
            .instantiate("prefab-coin", "inst-a", "Coin A")
            .unwrap();
        assert!(matches!(
            store.delete_template("prefab-coin"),
            Err(PrefabError::TemplateInUse(ref id, 1)) if id == "prefab-coin"
        ));
        store.remove_instance("inst-a").unwrap();
        assert!(store.delete_template("prefab-coin").is_ok());
        assert!(
            store.delete_template("prefab-coin").is_err(),
            "second delete fails"
        );
    }

    #[test]
    fn unknown_override_path_and_wrong_type_are_rejected() {
        let mut store = PrefabStore::new();
        store.create_template(coin_template()).unwrap();
        store
            .instantiate("prefab-coin", "inst-a", "Coin A")
            .unwrap();
        for path in ["id", "name"] {
            assert_eq!(
                store.set_override("inst-a", path, serde_json::json!("changed")),
                Err(PrefabError::ReservedOverridePath(path.to_string()))
            );
        }
        assert_eq!(store.resolve("inst-a").unwrap().id, "inst-a");
        assert_eq!(store.resolve("inst-a").unwrap().name, "Coin A");
        assert!(!store.templates["prefab-coin"].path_overridable("id"));
        assert!(!store.templates["prefab-coin"].path_overridable("name"));
        assert_eq!(
            store.set_override("inst-a", "physics.nope", serde_json::json!(1.0)),
            Err(PrefabError::UnknownOverridePath("physics.nope".to_string()))
        );
        assert_eq!(
            store.set_override("inst-a", "physics.mass_kg", serde_json::json!("heavy")),
            Err(PrefabError::BadOverrideValue(
                "physics.mass_kg".to_string(),
                "value does not match the field's type".to_string()
            ))
        );
    }

    #[test]
    fn array_index_override_path_works() {
        let mut store = PrefabStore::new();
        store.create_template(coin_template()).unwrap();
        store
            .instantiate("prefab-coin", "inst-a", "Coin A")
            .unwrap();
        store
            .set_override("inst-a", "material.base_colour.0", serde_json::json!(0.5))
            .unwrap();
        let obj = store.resolve("inst-a").unwrap();
        assert!((obj.material.base_colour[0] - 0.5).abs() < f32::EPSILON);
        assert!((obj.material.base_colour[1] - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn duplicate_ids_and_unknown_templates_error() {
        let mut store = PrefabStore::new();
        store.create_template(coin_template()).unwrap();
        assert!(matches!(
            store.create_template(coin_template()),
            Err(PrefabError::DuplicateTemplate(_))
        ));
        assert!(matches!(
            store.instantiate("prefab-nope", "inst-a", "X"),
            Err(PrefabError::UnknownTemplate(_))
        ));
        store
            .instantiate("prefab-coin", "inst-a", "Coin A")
            .unwrap();
        assert!(matches!(
            store.instantiate("prefab-coin", "inst-a", "Coin A2"),
            Err(PrefabError::DuplicateInstance(_))
        ));
        assert!(store.resolve("inst-nope").is_err());
    }

    #[test]
    fn override_schema_restricts_paths_when_set() {
        let mut store = PrefabStore::new();
        let mut t = coin_template();
        t.override_fields = vec!["position.x".to_string()];
        store.create_template(t).unwrap();
        store
            .instantiate("prefab-coin", "inst-a", "Coin A")
            .unwrap();
        store
            .set_override("inst-a", "position.x", serde_json::json!(2.0))
            .unwrap();
        assert_eq!(
            store.set_override("inst-a", "physics.mass_kg", serde_json::json!(9.0)),
            Err(PrefabError::UnknownOverridePath(
                "physics.mass_kg".to_string()
            ))
        );
    }

    #[test]
    fn store_json_round_trips_with_overrides() {
        let mut store = PrefabStore::new();
        store.create_template(coin_template()).unwrap();
        store
            .instantiate("prefab-coin", "inst-a", "Coin A")
            .unwrap();
        store
            .set_override("inst-a", "physics.mass_kg", serde_json::json!(2.5))
            .unwrap();
        let back = PrefabStore::from_json(&store.to_json().unwrap()).unwrap();
        assert!((back.resolve("inst-a").unwrap().physics.mass_kg - 2.5).abs() < f32::EPSILON);
        assert_eq!(back.templates.len(), 1);
    }

    #[test]
    fn malformed_persisted_override_does_not_panic_or_change_the_template_value() {
        let mut store = PrefabStore::new();
        store.create_template(coin_template()).unwrap();
        store
            .instantiate("prefab-coin", "inst-a", "Coin A")
            .unwrap();
        let mut persisted = serde_json::to_value(&store).unwrap();
        persisted["instances"]["inst-a"]["overrides"]["physics.mass_kg"] =
            serde_json::json!("not-a-number");

        let loaded = PrefabStore::from_json(&persisted.to_string()).unwrap();
        let resolved = loaded.resolve("inst-a").unwrap();
        assert_eq!(resolved.physics.mass_kg, 1.0);
    }
}
