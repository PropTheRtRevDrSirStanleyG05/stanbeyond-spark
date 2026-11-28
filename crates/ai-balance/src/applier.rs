//! Applying suggestions: the applier seam.
//!
//! [`SuggestionApplier`] is the only thing that mutates the scene.
//! [`McpApplier`] implements it over the existing MCP server as a
//! library; [`InMemoryApplier`] is the test fake that proves all
//! three tweak kinds apply when the target is addressable.

use crate::suggest::{BalancingSuggestion, TweakKind};
use ai_playtest::driver::mcp_call;
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// What applying one suggestion did.
#[derive(Debug, Clone, PartialEq)]
pub enum ApplyOutcome {
    /// The scene changed through this MCP tool/property.
    Applied {
        tool: String,
        property: String,
        before: f32,
        after: f32,
    },
    /// The stat is not addressable through the MCP server in v0.1;
    /// nothing was mutated. `reason` names the missing seam.
    NotAddressable { reason: String },
    /// The suggestion's checkbox was off; the applier was never
    /// asked. (The session produces this without calling `apply`.)
    SkippedRejected,
}

/// Mutates the scene for one accepted suggestion.
pub trait SuggestionApplier {
    fn apply(&self, suggestion: &BalancingSuggestion) -> Result<ApplyOutcome, String>;
}

/// [`SuggestionApplier`] over a live [`mcp_server::SharedState`].
///
/// * Health → `set_physics` `mass_kg` (durability proxy — see the
///   crate docs; it is NOT true health).
/// * Speed / spawn rate → [`ApplyOutcome::NotAddressable`], with no
///   MCP call and no mutation: there is no speed or spawn-rate
///   property in `engine-core` v0.1 for `set_property` to set.
#[derive(Debug, Clone)]
pub struct McpApplier {
    state: mcp_server::SharedState,
}

impl McpApplier {
    pub fn new(state: mcp_server::SharedState) -> Self {
        Self { state }
    }
}

impl SuggestionApplier for McpApplier {
    fn apply(&self, suggestion: &BalancingSuggestion) -> Result<ApplyOutcome, String> {
        match suggestion.kind {
            TweakKind::Health => {
                mcp_call(
                    &self.state,
                    "set_physics",
                    json!({ "id": suggestion.target_id, "mass_kg": suggestion.after }),
                )?;
                Ok(ApplyOutcome::Applied {
                    tool: "set_physics".to_string(),
                    property: "mass_kg".to_string(),
                    before: suggestion.before,
                    after: suggestion.after,
                })
            }
            TweakKind::Speed => Ok(ApplyOutcome::NotAddressable {
                reason: "no speed property exists in engine-core v0.1 — set_property rejects unknown keys; an enemy speed field is needed (see ai-balance README seam)".to_string(),
            }),
            TweakKind::SpawnRate => Ok(ApplyOutcome::NotAddressable {
                reason: "no spawn-rate property exists in the scene — a spawner component is needed (see ai-balance README seam)".to_string(),
            }),
        }
    }
}

/// In-memory [`SuggestionApplier`] for tests: every kind applies to
/// a `(target_id, kind) -> value` map, and every call is counted.
#[derive(Debug, Default)]
pub struct InMemoryApplier {
    values: Mutex<HashMap<(String, TweakKind), f32>>,
    calls: Arc<std::sync::atomic::AtomicUsize>,
}

impl InMemoryApplier {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn calls(&self) -> usize {
        self.calls
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn get(&self, target_id: &str, kind: TweakKind) -> Option<f32> {
        self.values
            .lock()
            .unwrap()
            .get(&(target_id.to_string(), kind))
            .copied()
    }

    pub fn seed(&self, target_id: &str, kind: TweakKind, value: f32) {
        self.values
            .lock()
            .unwrap()
            .insert((target_id.to_string(), kind), value);
    }
}

impl SuggestionApplier for InMemoryApplier {
    fn apply(&self, suggestion: &BalancingSuggestion) -> Result<ApplyOutcome, String> {
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.values.lock().unwrap().insert(
            (suggestion.target_id.clone(), suggestion.kind),
            suggestion.after,
        );
        Ok(ApplyOutcome::Applied {
            tool: "in-memory".to_string(),
            property: suggestion.kind.as_str().to_string(),
            before: suggestion.before,
            after: suggestion.after,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::suggest::EnemyStats;

    fn health_suggestion(after: f32) -> BalancingSuggestion {
        BalancingSuggestion {
            target_id: "obj-goblin".to_string(),
            target_name: "Goblin".to_string(),
            kind: TweakKind::Health,
            before: 100.0,
            after,
            rationale: "too hard".to_string(),
            accepted: true,
            mcp_mapping: Some("set_physics mass_kg".to_string()),
        }
    }

    #[test]
    fn mcp_applier_health_changes_mass_kg() {
        let state = mcp_server::EngineState::new_shared();
        mcp_call(
            &state,
            "create_object",
            json!({"id": "obj-goblin", "name": "Goblin", "kind": "sprite_2d", "position": [0, 0, 0]}),
        )
        .unwrap();
        let applier = McpApplier::new(state.clone());
        let out = applier.apply(&health_suggestion(80.0)).unwrap();
        assert_eq!(
            out,
            ApplyOutcome::Applied {
                tool: "set_physics".to_string(),
                property: "mass_kg".to_string(),
                before: 100.0,
                after: 80.0,
            }
        );
        let scene = mcp_call(&state, "read_scene", json!({})).unwrap();
        let obj = &scene["scene"]["objects"][0];
        assert_eq!(
            obj["physics"]["mass_kg"].as_f64(),
            Some(80.0),
            "the right property changed in the real scene: {obj}"
        );
    }

    #[test]
    fn mcp_applier_speed_is_not_addressable_and_mutates_nothing() {
        let state = mcp_server::EngineState::new_shared();
        mcp_call(
            &state,
            "create_object",
            json!({"id": "obj-goblin", "name": "Goblin", "kind": "sprite_2d", "position": [0, 0, 0]}),
        )
        .unwrap();
        let applier = McpApplier::new(state.clone());
        let mut s = health_suggestion(4.5);
        s.kind = TweakKind::Speed;
        let out = applier.apply(&s).unwrap();
        assert!(
            matches!(out, ApplyOutcome::NotAddressable { .. }),
            "speed must refuse, not fake-apply: {out:?}"
        );
        let scene = mcp_call(&state, "read_scene", json!({})).unwrap();
        let obj = &scene["scene"]["objects"][0];
        assert_eq!(obj["physics"]["mass_kg"].as_f64(), Some(1.0), "mass untouched: {obj}");
        assert!(obj["physics"].get("speed").is_none(), "no speed field invented: {obj}");
    }

    #[test]
    fn mcp_applier_spawn_rate_is_not_addressable() {
        let state = mcp_server::EngineState::new_shared();
        let applier = McpApplier::new(state);
        let mut s = health_suggestion(0.8);
        s.kind = TweakKind::SpawnRate;
        let out = applier.apply(&s).unwrap();
        assert!(matches!(out, ApplyOutcome::NotAddressable { .. }), "{out:?}");
    }

    #[test]
    fn mcp_applier_unknown_object_errors_honestly() {
        let state = mcp_server::EngineState::new_shared();
        let applier = McpApplier::new(state);
        let err = applier.apply(&health_suggestion(80.0)).unwrap_err();
        assert!(err.contains("obj-goblin"), "got: {err}");
    }

    #[test]
    fn in_memory_applier_applies_all_kinds() {
        let applier = InMemoryApplier::new();
        applier.seed("obj-goblin", TweakKind::Health, 100.0);
        for (kind, after) in [
            (TweakKind::Health, 80.0),
            (TweakKind::Speed, 4.5),
            (TweakKind::SpawnRate, 0.8),
        ] {
            let mut s = health_suggestion(after);
            s.kind = kind;
            let out = applier.apply(&s).unwrap();
            assert!(matches!(out, ApplyOutcome::Applied { .. }), "{out:?}");
            assert_eq!(applier.get("obj-goblin", kind), Some(after));
        }
        assert_eq!(applier.calls(), 3);
        let _ = EnemyStats::default();
    }
}
