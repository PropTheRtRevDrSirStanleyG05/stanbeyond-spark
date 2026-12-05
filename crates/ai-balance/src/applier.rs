//! Applying suggestions: the applier seam.
//!
//! [`SuggestionApplier`] is the only thing that mutates the scene.
//! [`McpApplier`] implements it over the existing MCP server as a
//! library; [`InMemoryApplier`] is the test fake that proves all
//! three tweak kinds apply when the target is addressable.
//!
//! All three kinds write REAL `EnemyComponent` fields through
//! `set_physics` (health / speed / spawn rate) — there is no
//! `mass_kg` durability proxy anymore. Health is guarded by a
//! compare-and-set on the real health value: apply refuses as stale
//! when the scene's current `enemy.health` no longer matches the
//! baseline captured at run time (`expected_health`, falling back
//! to the suggestion's `before`, which IS the run-time scene
//! health).

use crate::suggest::{BalancingSuggestion, EnemyStats, TweakKind};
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
    /// The stat is not addressable through this applier's scene;
    /// nothing was mutated. `reason` names the missing seam.
    /// `McpApplier` never returns this anymore (all three kinds
    /// address real `EnemyComponent` fields); it is kept for
    /// appliers over scenes without enemy fields.
    NotAddressable { reason: String },
    /// The suggestion's checkbox was off; the applier was never
    /// asked. (The session produces this without calling `apply`.)
    SkippedRejected,
}

/// Mutates the scene for one accepted suggestion.
pub trait SuggestionApplier {
    fn apply(&self, suggestion: &BalancingSuggestion) -> Result<ApplyOutcome, String>;

    /// Capture the target's live enemy health (the CAS baseline for
    /// a Health suggestion), or `None` when the target does not
    /// exist. A target with no `EnemyComponent` reads as the
    /// component default (100.0) — see `GameObject::enemy_stats`.
    fn capture_expected_health(&self, _target_id: &str) -> Result<Option<f32>, String> {
        Ok(None)
    }

    /// Read the target's live enemy stats from the scene, or `None`
    /// when the applier has no scene-backed value (the in-memory
    /// applier) or the target does not exist. `BalanceTools::call_run`
    /// sources the suggestion `before` values from this, never from
    /// bare tool-call arguments. A target with no `EnemyComponent`
    /// reads as the component defaults (100.0 / 3.0 / 1.0).
    fn current_enemy_stats(&self, _target_id: &str) -> Result<Option<EnemyStats>, String> {
        Ok(None)
    }
}

/// [`SuggestionApplier`] over a live [`mcp_server::SharedState`].
///
/// * Health → `set_physics` `enemy_health`, guarded by
///   `expected_enemy_health` (compare-and-set on the REAL health
///   value — see [`SuggestionApplier::capture_expected_health`]).
/// * Speed → `set_physics` `enemy_speed`.
/// * Spawn rate → `set_physics` `enemy_spawn_rate`.
/// No kind is `NotAddressable` anymore, and physics `mass_kg` is
/// never touched: a health suggestion changes health, not weight.
#[derive(Debug, Clone)]
pub struct McpApplier {
    state: mcp_server::SharedState,
}

impl McpApplier {
    pub fn new(state: mcp_server::SharedState) -> Self {
        Self { state }
    }

    /// Read one target's live enemy stats from `read_scene`.
    /// `None` when the target does not exist; the component
    /// defaults when it has no `EnemyComponent`.
    fn read_enemy_stats(&self, target_id: &str) -> Result<Option<EnemyStats>, String> {
        let scene = mcp_call(&self.state, "read_scene", json!({}))?;
        let objects = scene
            .get("scene")
            .and_then(|scene| scene.get("objects"))
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| "read_scene response did not contain an objects array".to_string())?;
        let Some(object) = objects
            .iter()
            .find(|object| object.get("id").and_then(serde_json::Value::as_str) == Some(target_id))
        else {
            return Ok(None);
        };
        // engine-core defaults, mirroring GameObject::enemy_stats():
        // a missing component IS the defaults, not an error.
        let mut stats = EnemyStats {
            health: 100.0,
            speed: 3.0,
            spawn_rate: 1.0,
        };
        if let Some(enemy) = object.get("enemy").and_then(|e| e.as_object()) {
            for (key, slot) in [
                ("health", &mut stats.health),
                ("speed", &mut stats.speed),
                ("spawn_rate", &mut stats.spawn_rate),
            ] {
                if let Some(v) = enemy.get(key).and_then(|v| v.as_f64()) {
                    let v = v as f32;
                    if !v.is_finite() {
                        return Err(format!(
                            "target '{target_id}' has a non-finite enemy.{key} in the scene"
                        ));
                    }
                    *slot = v;
                }
            }
        }
        Ok(Some(stats))
    }
}

impl SuggestionApplier for McpApplier {
    fn capture_expected_health(&self, target_id: &str) -> Result<Option<f32>, String> {
        Ok(self.read_enemy_stats(target_id)?.map(|stats| stats.health))
    }

    fn current_enemy_stats(&self, target_id: &str) -> Result<Option<EnemyStats>, String> {
        self.read_enemy_stats(target_id)
    }

    fn apply(&self, suggestion: &BalancingSuggestion) -> Result<ApplyOutcome, String> {
        crate::suggest::validate_suggestion_values(suggestion)?;
        match suggestion.kind {
            TweakKind::Health => {
                // The CAS baseline is the run-time scene health
                // (`expected_health`); when a suggestion was built
                // without one (hand-built, or an older report),
                // `before` IS the run-time scene health, so it is
                // the correct fallback — a suggestion whose `before`
                // no longer matches the scene is stale either way.
                let expected = suggestion.expected_health.unwrap_or(suggestion.before);
                if !expected.is_finite() {
                    return Err("health suggestion baseline must be finite".to_string());
                }
                mcp_call(
                    &self.state,
                    "set_physics",
                    json!({
                        "id": suggestion.target_id,
                        "enemy_health": suggestion.after,
                        "expected_enemy_health": expected,
                    }),
                )?;
                Ok(ApplyOutcome::Applied {
                    tool: "set_physics".to_string(),
                    property: "enemy.health".to_string(),
                    before: expected,
                    after: suggestion.after,
                })
            }
            TweakKind::Speed => {
                mcp_call(
                    &self.state,
                    "set_physics",
                    json!({
                        "id": suggestion.target_id,
                        "enemy_speed": suggestion.after,
                    }),
                )?;
                Ok(ApplyOutcome::Applied {
                    tool: "set_physics".to_string(),
                    property: "enemy.speed".to_string(),
                    before: suggestion.before,
                    after: suggestion.after,
                })
            }
            TweakKind::SpawnRate => {
                mcp_call(
                    &self.state,
                    "set_physics",
                    json!({
                        "id": suggestion.target_id,
                        "enemy_spawn_rate": suggestion.after,
                    }),
                )?;
                Ok(ApplyOutcome::Applied {
                    tool: "set_physics".to_string(),
                    property: "enemy.spawn_rate".to_string(),
                    before: suggestion.before,
                    after: suggestion.after,
                })
            }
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
        self.calls.load(std::sync::atomic::Ordering::SeqCst)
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
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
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
    use serde_json::Value;

    fn health_suggestion(after: f32) -> BalancingSuggestion {
        BalancingSuggestion {
            target_id: "obj-goblin".to_string(),
            target_name: "Goblin".to_string(),
            kind: TweakKind::Health,
            before: 100.0,
            after,
            expected_health: Some(100.0),
            expected_mass_kg: None,
            rationale: "too hard".to_string(),
            accepted: true,
            mcp_mapping: Some("set_physics enemy_health".to_string()),
        }
    }

    fn create_goblin(state: &mcp_server::SharedState) {
        mcp_call(
            state,
            "create_object",
            json!({"id": "obj-goblin", "name": "Goblin", "kind": "sprite_2d", "position": [0, 0, 0]}),
        )
        .unwrap();
    }

    fn scene_object(state: &mcp_server::SharedState) -> Value {
        mcp_call(state, "read_scene", json!({})).unwrap()["scene"]["objects"][0].clone()
    }

    #[test]
    fn mcp_applier_health_changes_enemy_health_not_mass() {
        // THE audit fix: a "health 100 -> 80" suggestion must change
        // enemy.health and leave physics.mass_kg exactly alone (the
        // old proxy made the enemy 80x heavier).
        let state = mcp_server::EngineState::new_shared();
        create_goblin(&state);
        let applier = McpApplier::new(state.clone());
        let out = applier.apply(&health_suggestion(80.0)).unwrap();
        assert_eq!(
            out,
            ApplyOutcome::Applied {
                tool: "set_physics".to_string(),
                property: "enemy.health".to_string(),
                before: 100.0,
                after: 80.0,
            }
        );
        let obj = scene_object(&state);
        assert_eq!(
            obj["enemy"]["health"].as_f64(),
            Some(80.0),
            "the real health field changed: {obj}"
        );
        assert_eq!(
            obj["physics"]["mass_kg"].as_f64(),
            Some(1.0),
            "mass must not move for a health change: {obj}"
        );
    }

    #[test]
    fn mcp_applier_speed_changes_enemy_speed_not_mass() {
        let state = mcp_server::EngineState::new_shared();
        create_goblin(&state);
        let applier = McpApplier::new(state.clone());
        let mut s = health_suggestion(4.5);
        s.kind = TweakKind::Speed;
        s.before = 3.0; // scene default speed
        let out = applier.apply(&s).unwrap();
        assert_eq!(
            out,
            ApplyOutcome::Applied {
                tool: "set_physics".to_string(),
                property: "enemy.speed".to_string(),
                before: 3.0,
                after: 4.5,
            }
        );
        let obj = scene_object(&state);
        assert_eq!(obj["enemy"]["speed"].as_f64(), Some(4.5), "{obj}");
        assert_eq!(obj["physics"]["mass_kg"].as_f64(), Some(1.0), "{obj}");
    }

    #[test]
    fn mcp_applier_spawn_rate_changes_enemy_spawn_rate() {
        let state = mcp_server::EngineState::new_shared();
        create_goblin(&state);
        let applier = McpApplier::new(state.clone());
        let mut s = health_suggestion(0.8);
        s.kind = TweakKind::SpawnRate;
        s.before = 1.0; // scene default spawn rate
        let out = applier.apply(&s).unwrap();
        assert!(matches!(out, ApplyOutcome::Applied { .. }), "{out:?}");
        let obj = scene_object(&state);
        assert_eq!(
            obj["enemy"]["spawn_rate"].as_f64().map(|v| v as f32),
            Some(0.8f32),
            "{obj}"
        );
        assert_eq!(obj["physics"]["mass_kg"].as_f64(), Some(1.0), "{obj}");
    }

    #[test]
    fn mcp_applier_reads_live_enemy_stats_from_the_scene() {
        let state = mcp_server::EngineState::new_shared();
        create_goblin(&state);
        // A target with no EnemyComponent reads as the defaults…
        let applier = McpApplier::new(state.clone());
        assert_eq!(
            applier.current_enemy_stats("obj-goblin").unwrap(),
            Some(EnemyStats {
                health: 100.0,
                speed: 3.0,
                spawn_rate: 1.0,
            })
        );
        assert_eq!(
            applier.capture_expected_health("obj-goblin").unwrap(),
            Some(100.0)
        );
        // …and with a real component, the real values.
        mcp_call(
            &state,
            "set_property",
            json!({"id": "obj-goblin", "property": "enemy.health", "value": 40.0}),
        )
        .unwrap();
        mcp_call(
            &state,
            "set_property",
            json!({"id": "obj-goblin", "property": "enemy.speed", "value": 4.0}),
        )
        .unwrap();
        assert_eq!(
            applier.current_enemy_stats("obj-goblin").unwrap(),
            Some(EnemyStats {
                health: 40.0,
                speed: 4.0,
                spawn_rate: 1.0,
            })
        );
        assert_eq!(
            applier.capture_expected_health("obj-goblin").unwrap(),
            Some(40.0)
        );
        // A missing target reads as None, not defaults.
        assert_eq!(applier.current_enemy_stats("obj-nope").unwrap(), None);
        assert_eq!(applier.capture_expected_health("obj-nope").unwrap(), None);
    }

    #[test]
    fn mcp_applier_rejects_invalid_health_without_mutating() {
        let state = mcp_server::EngineState::new_shared();
        create_goblin(&state);
        let applier = McpApplier::new(state.clone());

        for after in [0.0, -5.0, 10_001.0] {
            let err = applier.apply(&health_suggestion(after)).unwrap_err();
            assert!(err.contains("health after value"), "got: {err}");
        }

        let obj = scene_object(&state);
        assert!(
            obj["enemy"].is_null(),
            "an invalid suggestion must not create a component: {obj}"
        );
        assert_eq!(obj["physics"]["mass_kg"].as_f64(), Some(1.0));
    }

    #[test]
    fn mcp_applier_refuses_stale_health_without_mutating_current_value() {
        let state = mcp_server::EngineState::new_shared();
        create_goblin(&state);
        // The scene moved on: health is now 50, not the 100.0 the
        // suggestion was built from.
        mcp_call(
            &state,
            "set_property",
            json!({"id": "obj-goblin", "property": "enemy.health", "value": 50.0}),
        )
        .unwrap();

        let applier = McpApplier::new(state.clone());
        let error = applier.apply(&health_suggestion(80.0)).unwrap_err();
        assert!(error.contains("stale"), "got: {error}");
        let obj = scene_object(&state);
        assert_eq!(
            obj["enemy"]["health"].as_f64(),
            Some(50.0),
            "stale suggestions must preserve the newer health"
        );
        assert_eq!(obj["physics"]["mass_kg"].as_f64(), Some(1.0));
    }

    #[test]
    fn mcp_applier_health_falls_back_to_before_as_cas_baseline() {
        // A suggestion built without a captured baseline (hand-built,
        // or an older report — including the editor's Apply path,
        // which sends no expected_health) still guards on `before`:
        // `before` IS the run-time scene health.
        let state = mcp_server::EngineState::new_shared();
        create_goblin(&state);
        let applier = McpApplier::new(state.clone());
        let mut s = health_suggestion(80.0);
        s.expected_health = None;
        let out = applier.apply(&s).unwrap();
        assert!(matches!(out, ApplyOutcome::Applied { .. }), "{out:?}");
        assert_eq!(scene_object(&state)["enemy"]["health"].as_f64(), Some(80.0));

        // …and the same fallback refuses when the scene moved on.
        mcp_call(
            &state,
            "set_property",
            json!({"id": "obj-goblin", "property": "enemy.health", "value": 60.0}),
        )
        .unwrap();
        let mut stale = health_suggestion(40.0);
        stale.expected_health = None;
        stale.before = 80.0;
        let err = applier.apply(&stale).unwrap_err();
        assert!(err.contains("stale"), "got: {err}");
        assert_eq!(scene_object(&state)["enemy"]["health"].as_f64(), Some(60.0));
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
