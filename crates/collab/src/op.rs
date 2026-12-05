//! Project operations: the unit of live-collaboration sync.
//!
//! One op = one user edit (create object, move object, set a
//! property, delete object, add an event row). Ops are serialized
//! as JSON, sent to the peer, and applied in arrival order — but
//! convergence does NOT depend on arrival order: every op carries
//! a Lamport stamp `(lamport, origin)`, and per-field conflicts
//! resolve by that total order (see [`Op::stamp`]).
//!
//! Every op is validated before it is applied (see
//! [`validate_op`]): unknown kinds, unknown fields, bad value
//! types, out-of-range numbers, non-finite floats, duplicate
//! creates and deletes of missing objects are all rejected with an
//! error string — never a panic, never a half-applied op.

use engine_core::{EventRow, GameObject, Vec3};
use serde::{Deserialize, Serialize};

/// Field names a [`OpKind::SetProperty`] may touch, with the value
/// shape each one takes. The whitelist is deliberately narrow: it
/// mirrors the editor inspector's validated setters (see
/// `editor::state::EditorState`), so a remote op can never set a
/// value the local UI could not produce.
pub const SET_PROPERTY_FIELDS: &[&str] = &[
    "name",
    "position",
    "rotation",
    "scale",
    "visible",
    "asset",
    "kind",
    "physics.enabled",
    "physics.is_static",
    "physics.ccd",
    "physics.mass_kg",
    "physics.friction",
    "physics.restitution",
    "physics.gravity_scale",
    "physics.shape",
    "behaviours.platformer",
    "behaviours.top_down_movement",
    "behaviours.draggable",
    "behaviours.physics",
    "behaviours.tween",
    "behaviours.pathfinding",
    "material.kind",
    "material.base_colour",
    "material.metallic",
    "material.roughness",
    "material.emissive_strength",
    "light.type",
    "light.intensity",
    "light.colour",
    "light.shadows",
    "light.range",
    "light.angle_deg",
    "auto_collider.enabled",
];

/// The `when` values an event row may carry (editor catalog).
pub const WHEN_VALUES: &[&str] = &[
    "on_start",
    "every_frame",
    "on_collision",
    "on_key_press",
    "on_key_release",
    "on_click",
    "on_timer",
    "on_destroy",
    "on_score_change",
];

/// The `condition` values an event row may carry (editor catalog).
pub const CONDITION_VALUES: &[&str] = &[
    "always",
    "is_visible",
    "is_not_visible",
    "score_greater_than",
    "score_less_than",
    "object_exists",
    "key_is_down",
    "object_is_moving",
    "object_is_touching",
];

/// The `action` values an event row may carry (editor catalog).
pub const ACTION_VALUES: &[&str] = &[
    "add_score",
    "play_sound",
    "destroy_object",
    "move_to",
    "set_visible",
    "set_hidden",
    "spawn_object",
    "change_scene",
    "show_text",
    "pause_game",
    "resume_game",
];

/// Object kinds a `kind` set-property may use (editor catalog).
pub const KIND_VALUES: &[&str] = &["sprite_2d", "model_3d", "box_3d", "light", "camera", "text"];

/// Physics shapes a `physics.shape` set-property may use.
pub const SHAPE_VALUES: &[&str] = &["sphere", "box", "capsule", "mesh", "plane"];

/// What one op does. Serialized with an internal `type` tag, e.g.
/// `{"type":"set_property","id":"obj-coin","field":"position",
/// "value":[1.0,2.0,0.0]}`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OpKind {
    /// Add a whole object (full `GameObject` JSON).
    CreateObject { object: GameObject },
    /// Remove the object with this id.
    DeleteObject { id: String },
    /// Move the object (shorthand for setting `position`; it
    /// stamps the `position` field, so it conflicts exactly like
    /// a `set_property` on `position`).
    MoveObject { id: String, position: Vec3 },
    /// Set one whitelisted field on one object.
    SetProperty {
        id: String,
        field: String,
        value: serde_json::Value,
    },
    /// Append an event row (inserted in stamp order — see
    /// `CollabDoc` — so concurrent adds converge to one order).
    AddEventRow { row: EventRow },
}

/// One operation, stamped for deterministic conflict resolution.
///
/// * `seq` — per-origin sequence number (1, 2, 3, …). The receiver
///   dedupes on `(origin, seq)`: the transport re-sends each op
///   three times (UDP redundancy, like netcode's input window), so
///   a duplicate delivery applies nothing twice.
/// * `lamport` — Lamport clock value. The receiver takes
///   `max(local, op.lamport)` on receipt, so stamps stay causal.
/// * `origin` — the peer id that created the op (the peer's display
///   name + a per-session suffix, unique per session).
/// * `scene` — the project scene this op addresses, by index into
///   `Project::scenes` (0 = the main scene). Ops route to the
///   addressed scene only — an edit to scene 1 never touches scene
///   0, and the same object id in two scenes is two independent
///   objects (see `CollabDoc`). Old op JSON without `scene` loads
///   as scene 0 (`#[serde(default)]`), so pre-Phase-2b op logs
///   still parse. An op whose scene does not exist in the
///   receiving project is rejected, never misrouted.
///
/// Conflict rule (last-writer-wins per object field): two ops that
/// touch the same `(object id, field)` compare stamps
/// `(lamport, origin)` lexicographically; the larger stamp wins.
/// Concurrent edits to *different* fields never conflict — both
/// survive. Concurrent edits to the *same* field converge to one
/// value on both sides deterministically, whatever the arrival
/// order, and the losing op stays in the op log (nothing is
/// silently lost).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Op {
    pub seq: u64,
    pub lamport: u64,
    pub origin: String,
    /// Scene index this op addresses (`Project::scenes[scene]`).
    #[serde(default)]
    pub scene: usize,
    #[serde(flatten)]
    pub kind: OpKind,
}

// Manual equality: `GameObject` / `EventRow` (engine-core) do not
// implement `PartialEq`, so ops compare by their canonical JSON
// (floats compare bit-for-bit through serde_json numbers here —
// round-trip values are exact, since JSON doubles hold f32s).
impl PartialEq for OpKind {
    fn eq(&self, other: &Self) -> bool {
        serde_json::to_value(self).ok() == serde_json::to_value(other).ok()
    }
}

impl PartialEq for Op {
    fn eq(&self, other: &Self) -> bool {
        self.seq == other.seq
            && self.lamport == other.lamport
            && self.origin == other.origin
            && self.scene == other.scene
            && self.kind == other.kind
    }
}

impl Op {
    /// The total-order stamp used for conflict resolution.
    pub fn stamp(&self) -> (u64, &str, u64) {
        (self.lamport, self.origin.as_str(), self.seq)
    }

    /// The `(object id, field)` this op writes, if it writes a
    /// single field (set-property / move). Create/delete/event-row
    /// ops have no single field and resolve by arrival + id rules
    /// instead (see `CollabDoc`).
    pub fn field_key(&self) -> Option<(String, String)> {
        match &self.kind {
            OpKind::SetProperty { id, field, .. } => Some((id.clone(), field.clone())),
            OpKind::MoveObject { id, .. } => Some((id.clone(), "position".to_string())),
            _ => None,
        }
    }

    /// Serialize to JSON bytes (the wire payload of an `Op`
    /// datagram — see `wire`).
    pub fn to_json(&self) -> Result<Vec<u8>, String> {
        serde_json::to_vec(self).map_err(|e| format!("op serialize failed: {e}"))
    }

    /// Deserialize from JSON bytes.
    pub fn from_json(bytes: &[u8]) -> Result<Op, String> {
        serde_json::from_slice(bytes).map_err(|e| format!("op parse failed: {e}"))
    }
}

fn finite(v: f32, what: &str) -> Result<(), String> {
    if v.is_finite() {
        Ok(())
    } else {
        Err(format!("{what} must be finite, got {v}"))
    }
}

fn vec3_value(v: &serde_json::Value, field: &str) -> Result<[f32; 3], String> {
    let arr = v
        .as_array()
        .ok_or_else(|| format!("{field} must be a [x, y, z] array"))?;
    if arr.len() != 3 {
        return Err(format!("{field} must have exactly 3 components"));
    }
    let mut out = [0.0f32; 3];
    for (i, c) in arr.iter().enumerate() {
        let n = c
            .as_f64()
            .ok_or_else(|| format!("{field}[{i}] must be a number"))? as f32;
        finite(n, field)?;
        out[i] = n;
    }
    Ok(out)
}

fn num_value(v: &serde_json::Value, field: &str) -> Result<f32, String> {
    let n = v
        .as_f64()
        .ok_or_else(|| format!("{field} must be a number"))? as f32;
    finite(n, field)?;
    Ok(n)
}

fn bool_value(v: &serde_json::Value, field: &str) -> Result<bool, String> {
    v.as_bool()
        .ok_or_else(|| format!("{field} must be a boolean"))
}

fn str_value<'a>(v: &'a serde_json::Value, field: &str) -> Result<&'a str, String> {
    v.as_str()
        .ok_or_else(|| format!("{field} must be a string"))
}

fn check_id(id: &str, what: &str) -> Result<(), String> {
    if id.is_empty() {
        return Err(format!("{what} id must not be empty"));
    }
    if id.len() > 200 {
        return Err(format!("{what} id is too long ({} chars)", id.len()));
    }
    if id.chars().any(|c| c.is_control()) {
        return Err(format!("{what} id contains control characters"));
    }
    Ok(())
}

/// Validate a whole `GameObject` carried by a create op: ids and
/// names non-empty, all floats finite, scale components > 0,
/// physics mass > 0, restitution in 0..=1, colours in 0..=1.
pub fn validate_game_object(obj: &GameObject) -> Result<(), String> {
    check_id(&obj.id, "object")?;
    if obj.name.trim().is_empty() {
        return Err("object name must not be empty".to_string());
    }
    if obj.name.len() > 200 {
        return Err("object name is too long".to_string());
    }
    for (what, v) in [
        ("position.x", obj.position.x),
        ("position.y", obj.position.y),
        ("position.z", obj.position.z),
        ("rotation.x", obj.rotation.x),
        ("rotation.y", obj.rotation.y),
        ("rotation.z", obj.rotation.z),
        ("scale.x", obj.scale.x),
        ("scale.y", obj.scale.y),
        ("scale.z", obj.scale.z),
    ] {
        finite(v, what)?;
    }
    if obj.scale.x <= 0.0 || obj.scale.y <= 0.0 || obj.scale.z <= 0.0 {
        return Err("object scale components must be > 0".to_string());
    }
    if obj.physics.mass_kg <= 0.0 {
        return Err("physics mass_kg must be > 0".to_string());
    }
    finite(obj.physics.mass_kg, "physics mass_kg")?;
    finite(obj.physics.friction, "physics friction")?;
    if obj.physics.friction < 0.0 {
        return Err("physics friction must be >= 0".to_string());
    }
    finite(obj.physics.restitution, "physics restitution")?;
    if !(0.0..=1.0).contains(&obj.physics.restitution) {
        return Err("physics restitution must be between 0 and 1".to_string());
    }
    finite(obj.physics.gravity_scale, "physics gravity_scale")?;
    for (i, c) in obj.material.base_colour.iter().enumerate() {
        finite(*c, "material base_colour")?;
        if !(0.0..=1.0).contains(c) {
            return Err(format!("material base_colour[{i}] must be between 0 and 1"));
        }
    }
    finite(obj.material.metallic, "material metallic")?;
    finite(obj.material.roughness, "material roughness")?;
    if !(0.0..=1.0).contains(&obj.material.metallic)
        || !(0.0..=1.0).contains(&obj.material.roughness)
    {
        return Err("material metallic/roughness must be between 0 and 1".to_string());
    }
    finite(obj.material.emissive_strength, "material emissive_strength")?;
    if obj.material.emissive_strength < 0.0 {
        return Err("material emissive_strength must be >= 0".to_string());
    }
    if let Some(light) = &obj.light {
        finite(light.intensity, "light intensity")?;
        finite(light.range, "light range")?;
        finite(light.angle_deg, "light angle_deg")?;
        if light.intensity < 0.0 {
            return Err("light intensity must be >= 0".to_string());
        }
        if light.range < 0.0 {
            return Err("light range must be >= 0".to_string());
        }
        if !(0.0..=180.0).contains(&light.angle_deg) {
            return Err("light angle_deg must be between 0 and 180".to_string());
        }
        for (i, c) in light.colour.iter().enumerate() {
            finite(*c, "light colour")?;
            if !(0.0..=1.0).contains(c) {
                return Err(format!("light colour[{i}] must be between 0 and 1"));
            }
        }
    }
    Ok(())
}

/// Validate an event row carried by an add op: `when` /
/// `condition` / `action` must be in the editor catalogs.
pub fn validate_event_row(row: &EventRow) -> Result<(), String> {
    if !WHEN_VALUES.contains(&row.when.as_str()) {
        return Err(format!("unknown 'when' value '{}'", row.when));
    }
    if !CONDITION_VALUES.contains(&row.condition.as_str()) {
        return Err(format!("unknown 'condition' value '{}'", row.condition));
    }
    if !ACTION_VALUES.contains(&row.action.as_str()) {
        return Err(format!("unknown 'action' value '{}'", row.action));
    }
    Ok(())
}

/// Validate one set-property value against its field's shape and
/// range, and return the value normalized for storage (e.g. a
/// `position` array becomes the canonical `[f32; 3]` JSON form).
/// Unknown fields and out-of-range values are rejected.
pub fn validate_set_property(field: &str, value: &serde_json::Value) -> Result<(), String> {
    if !SET_PROPERTY_FIELDS.contains(&field) {
        return Err(format!("unknown property field '{field}'"));
    }
    match field {
        "name" => {
            let s = str_value(value, field)?;
            if s.trim().is_empty() {
                return Err("object name must not be empty".to_string());
            }
            if s.len() > 200 {
                return Err("object name is too long".to_string());
            }
        }
        "position" | "rotation" => {
            vec3_value(value, field)?;
        }
        "scale" => {
            let v = vec3_value(value, field)?;
            if v.iter().any(|c| *c <= 0.0) {
                return Err("scale components must be > 0".to_string());
            }
        }
        "visible" => {
            bool_value(value, field)?;
        }
        "asset" => {
            if !value.is_null() {
                str_value(value, field)?;
            }
        }
        "kind" => {
            let s = str_value(value, field)?;
            if !KIND_VALUES.contains(&s) {
                return Err(format!("unknown object kind '{s}'"));
            }
        }
        "physics.enabled"
        | "physics.is_static"
        | "physics.ccd"
        | "behaviours.platformer"
        | "behaviours.top_down_movement"
        | "behaviours.draggable"
        | "behaviours.physics"
        | "behaviours.tween"
        | "behaviours.pathfinding"
        | "light.shadows"
        | "auto_collider.enabled" => {
            bool_value(value, field)?;
        }
        "physics.mass_kg" => {
            if num_value(value, field)? <= 0.0 {
                return Err("physics mass_kg must be > 0".to_string());
            }
        }
        "physics.friction" => {
            if num_value(value, field)? < 0.0 {
                return Err("physics friction must be >= 0".to_string());
            }
        }
        "physics.restitution" => {
            if !(0.0..=1.0).contains(&num_value(value, field)?) {
                return Err("physics restitution must be between 0 and 1".to_string());
            }
        }
        "physics.gravity_scale" => {
            num_value(value, field)?;
        }
        "physics.shape" => {
            let s = str_value(value, field)?;
            if !SHAPE_VALUES.contains(&s) {
                return Err(format!("unknown physics shape '{s}'"));
            }
        }
        "material.kind" => {
            let s = str_value(value, field)?;
            if !["pbr", "unlit", "emissive"].contains(&s) {
                return Err(format!("unknown material kind '{s}'"));
            }
        }
        "material.base_colour" | "light.colour" => {
            let v = vec3_value(value, field)?;
            if v.iter().any(|c| !(0.0..=1.0).contains(c)) {
                return Err(format!("{field} components must be between 0 and 1"));
            }
        }
        "material.metallic" | "material.roughness" => {
            if !(0.0..=1.0).contains(&num_value(value, field)?) {
                return Err(format!("{field} must be between 0 and 1"));
            }
        }
        "material.emissive_strength" => {
            if num_value(value, field)? < 0.0 {
                return Err("material emissive_strength must be >= 0".to_string());
            }
        }
        "light.type" => {
            let s = str_value(value, field)?;
            if !["directional", "point", "spot", "ambient", "hemisphere"].contains(&s) {
                return Err(format!("unknown light type '{s}'"));
            }
        }
        "light.intensity" => {
            if num_value(value, field)? < 0.0 {
                return Err("light intensity must be >= 0".to_string());
            }
        }
        "light.range" => {
            if num_value(value, field)? <= 0.0 {
                return Err("light range must be > 0".to_string());
            }
        }
        "light.angle_deg" => {
            if !(0.0..=180.0).contains(&num_value(value, field)?) {
                return Err("light angle_deg must be between 0 and 180".to_string());
            }
        }
        _ => unreachable!("field passed the whitelist above"),
    }
    Ok(())
}

/// Validate an op's payload (shape + ranges), before it is applied
/// to any document. Structural checks only — existence checks
/// (duplicate create, delete of a missing object, set on a missing
/// object) happen in `CollabDoc::apply_validated`, which needs the
/// document. `seq`/`lamport` must be non-zero... except `lamport`
/// 0 is allowed for the very first op of a session that has made no
/// local edit yet? No — `local_op` always stamps lamport >= 1, so
/// a received lamport of 0 is malformed and rejected here.
pub fn validate_op(op: &Op) -> Result<(), String> {
    if op.seq == 0 {
        return Err("op seq must be >= 1".to_string());
    }
    if op.lamport == 0 {
        return Err("op lamport must be >= 1".to_string());
    }
    if op.origin.trim().is_empty() {
        return Err("op origin must not be empty".to_string());
    }
    match &op.kind {
        OpKind::CreateObject { object } => validate_game_object(object),
        OpKind::DeleteObject { id } => check_id(id, "delete"),
        OpKind::MoveObject { id, position } => {
            check_id(id, "move")?;
            finite(position.x, "position.x")?;
            finite(position.y, "position.y")?;
            finite(position.z, "position.z")?;
            Ok(())
        }
        OpKind::SetProperty { id, field, value } => {
            check_id(id, "set_property")?;
            validate_set_property(field, value)
        }
        OpKind::AddEventRow { row } => validate_event_row(row),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_core::GameObject;
    use serde_json::json;

    fn set_prop(field: &str, value: serde_json::Value) -> Op {
        Op {
            seq: 1,
            lamport: 1,
            origin: "alice".to_string(),
            scene: 0,
            kind: OpKind::SetProperty {
                id: "obj-coin".to_string(),
                field: field.to_string(),
                value,
            },
        }
    }

    #[test]
    fn op_json_without_scene_defaults_to_scene_zero() {
        // Pre-Phase-2b op JSON has no "scene" key: it must still
        // parse, addressing the main scene.
        let bytes =
            br#"{"seq":1,"lamport":1,"origin":"alice","type":"set_property","id":"obj-coin","field":"name","value":"Gold"}"#;
        let op = Op::from_json(bytes).unwrap();
        assert_eq!(op.scene, 0);
        assert_eq!(op.seq, 1);
        // And a scene-carrying op round-trips with its scene.
        let mut op = set_prop("name", json!("Gold"));
        op.scene = 2;
        let back = Op::from_json(&op.to_json().unwrap()).unwrap();
        assert_eq!(back, op);
        assert_eq!(back.scene, 2);
    }

    #[test]
    fn op_json_round_trips_for_every_kind() {
        let ops = vec![
            Op {
                seq: 1,
                lamport: 1,
                origin: "alice".to_string(),
                scene: 0,
                kind: OpKind::CreateObject {
                    object: GameObject::sprite_2d("obj-a", "A", "a.png"),
                },
            },
            Op {
                seq: 2,
                lamport: 2,
                origin: "alice".to_string(),
                scene: 0,
                kind: OpKind::MoveObject {
                    id: "obj-a".to_string(),
                    position: Vec3::new(1.0, 2.0, 3.0),
                },
            },
            set_prop("position", json!([4.0, 5.0, 6.0])),
            set_prop("name", json!("Gold Coin")),
            set_prop("physics.mass_kg", json!(2.5)),
            set_prop("visible", json!(false)),
            Op {
                seq: 3,
                lamport: 3,
                origin: "bob".to_string(),
                scene: 0,
                kind: OpKind::DeleteObject {
                    id: "obj-a".to_string(),
                },
            },
            Op {
                seq: 4,
                lamport: 4,
                origin: "bob".to_string(),
                scene: 0,
                kind: OpKind::AddEventRow {
                    row: EventRow::new("on_start", "always", "add_score"),
                },
            },
        ];
        for op in ops {
            let bytes = op.to_json().unwrap();
            let back = Op::from_json(&bytes).unwrap();
            assert_eq!(back, op, "round-trip must be exact");
        }
    }

    #[test]
    fn op_json_rejects_garbage_without_panicking() {
        assert!(Op::from_json(b"").is_err());
        assert!(Op::from_json(b"not json").is_err());
        assert!(Op::from_json(b"{}").is_err());
        // Unknown op kind.
        assert!(Op::from_json(br#"{"seq":1,"lamport":1,"origin":"a","type":"teleport"}"#).is_err());
        // Truncated valid JSON.
        let good = set_prop("name", json!("X")).to_json().unwrap();
        assert!(Op::from_json(&good[..good.len() / 2]).is_err());
    }

    #[test]
    fn validation_accepts_every_whitelisted_field() {
        let cases: &[(&str, serde_json::Value)] = &[
            ("name", json!("Hero")),
            ("position", json!([1.0, 2.0, 3.0])),
            ("rotation", json!([0.0, 0.0, 0.0])),
            ("scale", json!([2.0, 2.0, 2.0])),
            ("visible", json!(true)),
            ("asset", json!("sprites/hero.png")),
            ("asset", json!(null)),
            ("kind", json!("box_3d")),
            ("physics.enabled", json!(true)),
            ("physics.is_static", json!(false)),
            ("physics.ccd", json!(true)),
            ("physics.mass_kg", json!(2.5)),
            ("physics.friction", json!(0.0)),
            ("physics.restitution", json!(1.0)),
            ("physics.gravity_scale", json!(-1.0)),
            ("physics.shape", json!("capsule")),
            ("behaviours.platformer", json!(true)),
            ("behaviours.draggable", json!(false)),
            ("material.kind", json!("emissive")),
            ("material.base_colour", json!([0.2, 0.4, 0.6])),
            ("material.metallic", json!(0.9)),
            ("material.roughness", json!(0.2)),
            ("material.emissive_strength", json!(2.0)),
            ("light.type", json!("point")),
            ("light.intensity", json!(2.5)),
            ("light.colour", json!([1.0, 0.5, 0.0])),
            ("light.shadows", json!(true)),
            ("light.range", json!(8.0)),
            ("light.angle_deg", json!(60.0)),
            ("auto_collider.enabled", json!(false)),
        ];
        for (field, value) in cases {
            validate_op(&set_prop(field, value.clone()))
                .unwrap_or_else(|e| panic!("field {field} should validate: {e}"));
        }
    }

    #[test]
    fn validation_rejects_bad_fields_values_and_shapes() {
        // Unknown field.
        assert!(validate_op(&set_prop("teleport", json!(true))).is_err());
        // Wrong value type.
        assert!(validate_op(&set_prop("name", json!(42))).is_err());
        assert!(validate_op(&set_prop("visible", json!("yes"))).is_err());
        assert!(validate_op(&set_prop("position", json!([1.0, 2.0]))).is_err());
        assert!(validate_op(&set_prop("position", json!("here"))).is_err());
        // Out-of-range numbers (same bounds as the editor).
        assert!(validate_op(&set_prop("scale", json!([0.0, 1.0, 1.0]))).is_err());
        assert!(validate_op(&set_prop("physics.mass_kg", json!(0.0))).is_err());
        assert!(validate_op(&set_prop("physics.restitution", json!(1.5))).is_err());
        assert!(validate_op(&set_prop("physics.friction", json!(-1.0))).is_err());
        assert!(validate_op(&set_prop("material.metallic", json!(1.5))).is_err());
        assert!(validate_op(&set_prop("light.intensity", json!(-1.0))).is_err());
        assert!(validate_op(&set_prop("light.range", json!(0.0))).is_err());
        assert!(validate_op(&set_prop("light.angle_deg", json!(200.0))).is_err());
        assert!(validate_op(&set_prop("material.base_colour", json!([2.0, 0.0, 0.0]))).is_err());
        // Unknown dropdown values.
        assert!(validate_op(&set_prop("kind", json!("portal"))).is_err());
        assert!(validate_op(&set_prop("physics.shape", json!("torus"))).is_err());
        assert!(validate_op(&set_prop("light.type", json!("laser"))).is_err());
        // Empty name / empty id.
        assert!(validate_op(&set_prop("name", json!("   "))).is_err());
        let mut bad_id = set_prop("name", json!("X"));
        if let OpKind::SetProperty { id, .. } = &mut bad_id.kind {
            *id = String::new();
        }
        assert!(validate_op(&bad_id).is_err());
        // seq / lamport / origin malformed.
        let mut bad = set_prop("name", json!("X"));
        bad.seq = 0;
        assert!(validate_op(&bad).is_err());
        let mut bad = set_prop("name", json!("X"));
        bad.lamport = 0;
        assert!(validate_op(&bad).is_err());
        let mut bad = set_prop("name", json!("X"));
        bad.origin = "  ".to_string();
        assert!(validate_op(&bad).is_err());
        // Bad event rows.
        let bad_row = Op {
            seq: 1,
            lamport: 1,
            origin: "a".to_string(),
            scene: 0,
            kind: OpKind::AddEventRow {
                row: EventRow::new("on_teleport", "always", "play_sound"),
            },
        };
        assert!(validate_op(&bad_row).is_err());
        let bad_row = Op {
            seq: 1,
            lamport: 1,
            origin: "a".to_string(),
            scene: 0,
            kind: OpKind::AddEventRow {
                row: EventRow::new("on_start", "always", "explode"),
            },
        };
        assert!(validate_op(&bad_row).is_err());
        // Bad created object: empty name, zero scale, bad mass.
        let mut obj = GameObject::sprite_2d("obj-x", "", "x.png");
        assert!(validate_op(&Op {
            seq: 1,
            lamport: 1,
            origin: "a".to_string(),
            scene: 0,
            kind: OpKind::CreateObject {
                object: obj.clone()
            },
        })
        .is_err());
        obj.name = "X".to_string();
        obj.scale = Vec3::new(0.0, 1.0, 1.0);
        assert!(validate_op(&Op {
            seq: 1,
            lamport: 1,
            origin: "a".to_string(),
            scene: 0,
            kind: OpKind::CreateObject {
                object: obj.clone()
            },
        })
        .is_err());
        obj.scale = Vec3::new(1.0, 1.0, 1.0);
        obj.physics.mass_kg = 0.0;
        assert!(validate_op(&Op {
            seq: 1,
            lamport: 1,
            origin: "a".to_string(),
            scene: 0,
            kind: OpKind::CreateObject { object: obj },
        })
        .is_err());
    }

    #[test]
    fn create_validation_rejects_non_finite_physics_material_and_light_fields() {
        let mut obj = GameObject::sprite_2d("obj-x", "X", "x.png");
        let mut cases = Vec::new();
        obj.physics.mass_kg = f32::NAN;
        cases.push(obj.clone());
        obj.physics.mass_kg = 1.0;
        obj.physics.friction = f32::INFINITY;
        cases.push(obj.clone());
        obj.physics.friction = 0.5;
        obj.physics.restitution = f32::NAN;
        cases.push(obj.clone());
        obj.physics.restitution = 0.5;
        obj.material.metallic = f32::NAN;
        cases.push(obj.clone());
        obj.material.metallic = 0.5;
        obj.material.roughness = f32::INFINITY;
        cases.push(obj.clone());
        obj.material.roughness = 0.5;
        obj.material.emissive_strength = f32::NAN;
        cases.push(obj.clone());
        obj.material.emissive_strength = 0.0;
        let mut light = engine_core::Light::default();
        light.intensity = f32::NAN;
        obj.light = Some(light.clone());
        cases.push(obj.clone());
        light.intensity = 1.0;
        light.range = f32::INFINITY;
        obj.light = Some(light.clone());
        cases.push(obj.clone());
        light.range = 1.0;
        light.angle_deg = f32::NAN;
        obj.light = Some(light.clone());
        cases.push(obj.clone());
        light.angle_deg = 45.0;
        light.colour[0] = f32::INFINITY;
        obj.light = Some(light);
        cases.push(obj);

        for object in cases {
            let op = Op {
                seq: 1,
                lamport: 1,
                origin: "alice".to_string(),
                scene: 0,
                kind: OpKind::CreateObject { object },
            };
            assert!(validate_op(&op).is_err());
        }
    }
}
