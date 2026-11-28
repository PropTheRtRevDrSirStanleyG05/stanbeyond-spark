//! Dropdown option catalogs for the editor.
//!
//! Every dropdown in the editor (event rows, inspector, object list)
//! draws its options from these lists. Option values are the exact
//! strings stored in [`engine_core::EventRow`] / [`engine_core::GameObject`]
//! fields; labels are the human-readable text shown in the UI.
//!
//! Rule: an event row is only valid if its `when`, `condition` and
//! `action` values each appear in the matching catalog. The editor
//! API rejects anything else, so a row can never hold a value the
//! dropdowns cannot show.

/// One dropdown entry: the stored value and its UI label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DropdownOption {
    pub value: &'static str,
    pub label: &'static str,
}

const fn opt(value: &'static str, label: &'static str) -> DropdownOption {
    DropdownOption { value, label }
}

/// When — the trigger of an event row.
pub const WHEN_OPTIONS: &[DropdownOption] = &[
    opt("on_start", "On start"),
    opt("every_frame", "Every frame"),
    opt("on_collision", "On collision"),
    opt("on_key_press", "On key press"),
    opt("on_key_release", "On key release"),
    opt("on_click", "On click"),
    opt("on_timer", "On timer"),
    opt("on_destroy", "On destroy"),
    opt("on_score_change", "On score change"),
];

/// If — the condition of an event row.
pub const CONDITION_OPTIONS: &[DropdownOption] = &[
    opt("always", "Always"),
    opt("is_visible", "Object is visible"),
    opt("is_not_visible", "Object is not visible"),
    opt("score_greater_than", "Score is greater than…"),
    opt("score_less_than", "Score is less than…"),
    opt("object_exists", "Object exists"),
    opt("key_is_down", "Key is down"),
    opt("object_is_moving", "Object is moving"),
    opt("object_is_touching", "Object is touching…"),
];

/// Do — the action of an event row.
pub const ACTION_OPTIONS: &[DropdownOption] = &[
    opt("add_score", "Add to score"),
    opt("play_sound", "Play sound"),
    opt("destroy_object", "Destroy object"),
    opt("move_to", "Move object to…"),
    opt("set_visible", "Set visible"),
    opt("set_hidden", "Set hidden"),
    opt("spawn_object", "Spawn object"),
    opt("change_scene", "Change scene"),
    opt("show_text", "Show text"),
    opt("pause_game", "Pause game"),
    opt("resume_game", "Resume game"),
];

/// Object kinds the inspector can switch an object between.
pub const KIND_OPTIONS: &[DropdownOption] = &[
    opt("sprite_2d", "2D Sprite"),
    opt("model_3d", "3D Model"),
    opt("box_3d", "3D Box"),
    opt("light", "Light"),
    opt("camera", "Camera"),
    opt("text", "Text"),
];

/// Physics collision shapes.
pub const SHAPE_OPTIONS: &[DropdownOption] = &[
    opt("sphere", "Sphere"),
    opt("box", "Box"),
    opt("capsule", "Capsule"),
    opt("mesh", "Mesh"),
    opt("plane", "Plane"),
];

/// Behaviour toggles (checkboxes) available on any object.
/// The `value` is the field name used by [`crate::state::EditorState::set_behaviour`].
pub const BEHAVIOUR_OPTIONS: &[DropdownOption] = &[
    opt("platformer", "Platformer movement"),
    opt("top_down_movement", "Top-down movement"),
    opt("draggable", "Draggable"),
    opt("physics", "Physics"),
    opt("tween", "Tween"),
    opt("pathfinding", "Pathfinding"),
];

/// Physics checkbox toggles.
/// The `value` is the field name used by [`crate::state::EditorState::set_physics_flag`].
pub const PHYSICS_FLAG_OPTIONS: &[DropdownOption] = &[
    opt("enabled", "Physics enabled"),
    opt("is_static", "Static (never moves)"),
    opt("ccd", "Continuous collision detection"),
];

/// Light types (automatic lighting). The engine owns shadows, falloff
/// and PBR response; the user only picks the type + intensity.
pub const LIGHT_TYPE_OPTIONS: &[DropdownOption] = &[
    opt("directional", "Directional (sun)"),
    opt("point", "Point (lamp)"),
    opt("spot", "Spot (cone)"),
    opt("ambient", "Ambient (wash)"),
    opt("hemisphere", "Hemisphere (sky/ground)"),
];

/// Material / surface kinds (lighting dispatch: light type × material).
pub const MATERIAL_KIND_OPTIONS: &[DropdownOption] = &[
    opt("pbr", "PBR (metallic-roughness)"),
    opt("unlit", "Unlit"),
    opt("emissive", "Emissive (glows)"),
];

/// Lighting quality mode (automatic lighting tiers). Values are the
/// `serde` names of [`engine_core::QualityMode`]. Auto picks the
/// highest tier the hardware supports; a forced mode falls back to
/// raster when the hardware cannot do ray tracing — never an error.
pub const QUALITY_MODE_OPTIONS: &[DropdownOption] = &[
    opt("auto", "Auto (highest supported)"),
    opt("raster", "Raster"),
    opt("ray_traced", "Ray-Traced"),
    opt("full_path_tracing", "Full Path Tracing"),
];

/// Frame generation mode. Values are the `serde` names of
/// [`engine_core::FrameGenMode`]. Auto prefers DLSS on NVIDIA RTX,
/// else FSR where supported, else off — never an error, never faked.
pub const FRAME_GEN_MODE_OPTIONS: &[DropdownOption] = &[
    opt("off", "Off"),
    opt("auto", "Auto"),
    opt("fsr", "AMD FSR Frame Gen"),
    opt("dlss", "NVIDIA DLSS Frame Gen"),
];

/// Collider kinds for the auto-collider inspector dropdown. Values
/// are the `serde` names of [`engine_core::ColliderKind`]. "auto"
/// means no manual override — the engine's pick stands.
pub const COLLIDER_KIND_OPTIONS: &[DropdownOption] = &[
    opt("auto", "Auto (engine picks)"),
    opt("box", "Box"),
    opt("sphere", "Sphere"),
    opt("capsule", "Capsule"),
    opt("convex_hull", "Convex Hull"),
    opt("trimesh", "Trimesh (static only)"),
    opt("heightfield", "Heightfield (terrain)"),
    opt("box2d", "Box 2D"),
    opt("circle2d", "Circle 2D"),
];

/// Lookup helper: the catalog entries as `(value, label)` pairs.
pub fn when_options() -> Vec<(&'static str, &'static str)> {
    WHEN_OPTIONS.iter().map(|o| (o.value, o.label)).collect()
}

/// Lookup helper: the catalog entries as `(value, label)` pairs.
pub fn condition_options() -> Vec<(&'static str, &'static str)> {
    CONDITION_OPTIONS
        .iter()
        .map(|o| (o.value, o.label))
        .collect()
}

/// Lookup helper: the catalog entries as `(value, label)` pairs.
pub fn action_options() -> Vec<(&'static str, &'static str)> {
    ACTION_OPTIONS.iter().map(|o| (o.value, o.label)).collect()
}

/// Lookup helper: the catalog entries as `(value, label)` pairs.
pub fn quality_mode_options() -> Vec<(&'static str, &'static str)> {
    QUALITY_MODE_OPTIONS
        .iter()
        .map(|o| (o.value, o.label))
        .collect()
}

/// Lookup helper: the catalog entries as `(value, label)` pairs.
pub fn frame_gen_mode_options() -> Vec<(&'static str, &'static str)> {
    FRAME_GEN_MODE_OPTIONS
        .iter()
        .map(|o| (o.value, o.label))
        .collect()
}

/// Lookup helper: the catalog entries as `(value, label)` pairs.
pub fn collider_kind_options() -> Vec<(&'static str, &'static str)> {
    COLLIDER_KIND_OPTIONS
        .iter()
        .map(|o| (o.value, o.label))
        .collect()
}

/// True if `value` is a valid option in `catalog`.
pub fn is_valid_option(catalog: &[DropdownOption], value: &str) -> bool {
    catalog.iter().any(|o| o.value == value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogs_are_non_empty_and_unique() {
        for (name, cat) in [
            ("when", WHEN_OPTIONS),
            ("condition", CONDITION_OPTIONS),
            ("action", ACTION_OPTIONS),
            ("kind", KIND_OPTIONS),
            ("shape", SHAPE_OPTIONS),
            ("behaviour", BEHAVIOUR_OPTIONS),
            ("physics flag", PHYSICS_FLAG_OPTIONS),
            ("light type", LIGHT_TYPE_OPTIONS),
            ("material kind", MATERIAL_KIND_OPTIONS),
            ("quality mode", QUALITY_MODE_OPTIONS),
            ("frame gen mode", FRAME_GEN_MODE_OPTIONS),
            ("collider kind", COLLIDER_KIND_OPTIONS),
        ] {
            assert!(!cat.is_empty(), "{name} catalog must not be empty");
            let mut seen = std::collections::HashSet::new();
            for o in cat {
                assert!(
                    seen.insert(o.value),
                    "{name} catalog has duplicate value {}",
                    o.value
                );
                assert!(
                    !o.label.is_empty(),
                    "{name} option {} needs a label",
                    o.value
                );
            }
        }
    }

    #[test]
    fn example_scene_event_values_are_in_catalogs() {
        let scene = engine_core::example_scene();
        for row in &scene.events {
            assert!(
                is_valid_option(WHEN_OPTIONS, &row.when),
                "when {}",
                row.when
            );
            assert!(
                is_valid_option(CONDITION_OPTIONS, &row.condition),
                "condition {}",
                row.condition
            );
            assert!(
                is_valid_option(ACTION_OPTIONS, &row.action),
                "action {}",
                row.action
            );
        }
    }

    #[test]
    fn option_lookups_reject_unknown_values() {
        assert!(!is_valid_option(WHEN_OPTIONS, "on_teleport"));
        assert!(!is_valid_option(ACTION_OPTIONS, "explode_everything"));
        assert!(is_valid_option(ACTION_OPTIONS, "add_score"));
    }
}
