//! Event-row evaluator (Phase 2b, item G5).
//!
//! The editor's event rows are linear When / If / Do rows (dropdowns +
//! checkboxes, no node graph); this module evaluates them at play time.
//! [`evaluate_event_rows`] reads a scene's rows against per-object
//! [`EventContext`] snapshots and returns the [`EventAction`]s to apply;
//! [`apply_actions`] applies them to the scene + score. The play loop
//! builds the contexts each tick with [`build_contexts`].
//!
//! Vocabulary (the editor dropdown catalogs in `editor::catalog` —
//! `WHEN_OPTIONS` / `CONDITION_OPTIONS` / `ACTION_OPTIONS`):
//!
//! * When: `on_start`, `every_frame` (alias `always`), `on_collision`,
//!   `on_key_press`, `on_key_release`, `on_click`, `on_timer`,
//!   `on_destroy`, `on_score_change`.
//! * If: `always`, `is_visible`, `is_not_visible`, `score_greater_than`,
//!   `score_less_than`, `object_exists`, `key_is_down`,
//!   `object_is_moving`, `object_is_touching` — plus the extension
//!   `health_below` (not in the editor catalog yet; reads the subject
//!   object's enemy-component health from the scene).
//! * Do: `add_score`, `play_sound`, `destroy_object`, `move_to`,
//!   `set_visible`, `set_hidden`, `spawn_object`, `change_scene`,
//!   `show_text`, `pause_game`, `resume_game`. (`set_hidden` maps to
//!   [`EventAction::SetVisible`] with `visible: false`; `set_property`
//!   and any other unknown action never fire.)
//!
//! Object references in row args match by object **id or name** — the
//! scripting/MCP examples use names (`"Player,Coin"`, `"Coin"`), the
//! scene stores ids (`"obj-coin"`); both work.
//!
//! ## Extensions to the Phase 2a types (documented here)
//!
//! * [`EventContext`] gained the fields the full trigger/condition set
//!   needs: `score`, `previous_score`, `keys_down`, `keys_pressed`,
//!   `keys_released`, `clicked_object`, `destroyed_since_last_tick`,
//!   `object_velocity`. All default to empty/zero, so
//!   `EventContext::default()` is unchanged in behaviour.
//! * [`EventAction`] gained the variants the remaining catalog actions
//!   need: `SpawnObject { template, position }`, `ChangeScene(String)`,
//!   `ShowText(String)`, `PauseGame`, `ResumeGame`. Old serialized
//!   rows still parse (additive variants only).
//!
//! ## Conventions for arg-less rows
//!
//! The example scene's row (`on_collision` / `is_visible` /
//! `add_score`, no args at all) must still fire, so missing args have
//! defaults: `on_collision` with no `when_arg` matches any collision
//! involving the subject object; `is_visible` with no
//! `condition_arg` checks the subject object itself; `add_score`
//! with no `action_arg` adds [`DEFAULT_ADD_SCORE_AMOUNT`] (10 — the
//! amount the MCP/scripting examples use); `move_to` with no target
//! moves the subject object; `destroy_object` / `set_visible` /
//! `set_hidden` with no target act on the subject object.
//!
//! A row fires at most once per matching trigger per tick: an
//! `on_collision` row fires once per distinct collision pair (not
//! once per object in the pair), and every other trigger fires once
//! per row per tick. Unknown `when` / `condition` / `action` values
//! never fire — a bad row is inert, never an error.

use crate::{EventRow, PlayStats, Scene};
use std::collections::{HashMap, HashSet};

/// Score added by an `add_score` row with no `action_arg`. Matches
/// the amount used in the MCP/scripting `add_event_row` examples.
pub const DEFAULT_ADD_SCORE_AMOUNT: u32 = 10;

/// Speed (world units / second) above which `object_is_moving` counts
/// an object as moving.
pub const MOVING_SPEED_THRESHOLD: f32 = 0.01;

/// One collision pair observed since the last tick, as reported by
/// the physics step. Either side may be the object the row is about.
#[derive(Debug, Clone, PartialEq)]
pub struct CollisionEvent {
    pub object_a: String,
    pub object_b: String,
}

impl CollisionEvent {
    pub fn new(a: impl Into<String>, b: impl Into<String>) -> Self {
        Self {
            object_a: a.into(),
            object_b: b.into(),
        }
    }

    /// True when `id` is one of the two colliding objects.
    pub fn involves(&self, id: &str) -> bool {
        self.object_a == id || self.object_b == id
    }
}

/// Read-only snapshot the event-row evaluator reads each tick, for
/// one object. The evaluator builds one of these per object (or one
/// per row, for the row's target object) from the live scene state.
/// Runtime-only: never serialized into the project/scene JSON.
#[derive(Debug, Clone, Default)]
pub struct EventContext {
    /// Id of the object the row is evaluated against.
    pub object_id: String,
    /// Display name of that object.
    pub object_name: String,
    /// Current visibility of that object.
    pub object_visible: bool,
    /// Current world position [x, y, z] of that object.
    pub object_position: [f32; 3],
    /// Collision pairs involving any object, since the last tick.
    pub collisions_since_last_tick: Vec<CollisionEvent>,
    /// Ticks elapsed since play started (fixed-timestep ticks).
    pub elapsed_ticks: u64,
    /// Live play counters (deaths / damage / kills / falls).
    pub play_stats: PlayStats,
    /// Current score. The play loop owns the score and fills this in
    /// when it builds the contexts; `score_greater_than` /
    /// `score_less_than` / `on_score_change` read it.
    pub score: u32,
    /// Score as of the previous tick (for `on_score_change`).
    pub previous_score: u32,
    /// Keys currently held down, by name (for `key_is_down`).
    pub keys_down: Vec<String>,
    /// Keys pressed this tick, by name (for `on_key_press`).
    pub keys_pressed: Vec<String>,
    /// Keys released this tick, by name (for `on_key_release`).
    pub keys_released: Vec<String>,
    /// Object clicked this tick, by id or name (for `on_click`).
    /// `None` when nothing was clicked.
    pub clicked_object: Option<String>,
    /// Ids (or names) of objects destroyed since the last tick
    /// (for `on_destroy`).
    pub destroyed_since_last_tick: Vec<String>,
    /// Current velocity of this object in world units / second
    /// (for `object_is_moving`). The play loop fills it from the
    /// physics world; defaults to still.
    pub object_velocity: [f32; 3],
}

/// What a fired event row does. The evaluator returns these; the
/// play loop applies them. Serializable so rows / actions can be
/// stored in the project JSON and sent over MCP.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventAction {
    AddScore(u32),
    DestroyObject(String),
    PlaySound(String),
    SetVisible { id: String, visible: bool },
    MoveObject { id: String, position: [f32; 3] },
    /// Spawn a copy of the scene object / prefab named `template`
    /// at `position`. Recorded only — the play loop creates the
    /// object (and its physics body); see [`AppliedActions::spawned`].
    SpawnObject { template: String, position: [f32; 3] },
    /// Switch to the named scene. Recorded only — the play loop
    /// owns scene switching; see [`AppliedActions::scene_change`].
    ChangeScene(String),
    /// Show a line of text (HUD / dialogue). Recorded only — the
    /// play loop / UI owns display; see [`AppliedActions::texts`].
    ShowText(String),
    /// Pause the game. Recorded only — the play loop owns the pause
    /// flag; see [`AppliedActions::pause`].
    PauseGame,
    /// Resume the game. Recorded only — see [`AppliedActions::resume`].
    ResumeGame,
}

/// Per-tick inputs the play loop feeds [`build_contexts`]. Everything
/// has a default (no collisions, no keys, score 0) so a headless
/// caller can fill in only what it has.
#[derive(Debug, Clone)]
pub struct TickInput<'a> {
    /// Collision pairs since the last tick (physics
    /// `CollisionEventInfo` mapped to [`CollisionEvent`] by id).
    pub collisions: &'a [CollisionEvent],
    /// Fixed ticks elapsed since play started.
    pub elapsed_ticks: u64,
    /// Live play counters.
    pub play_stats: PlayStats,
    /// Current score.
    pub score: u32,
    /// Score as of the previous tick.
    pub previous_score: u32,
    /// Keys currently held down, by name.
    pub keys_down: &'a [String],
    /// Keys pressed this tick, by name.
    pub keys_pressed: &'a [String],
    /// Keys released this tick, by name.
    pub keys_released: &'a [String],
    /// Object clicked this tick, by id or name.
    pub clicked_object: Option<String>,
    /// Ids (or names) destroyed since the last tick.
    pub destroyed_since_last_tick: &'a [String],
    /// Object id -> current velocity, for `object_is_moving`.
    pub velocities: &'a HashMap<String, [f32; 3]>,
}

impl Default for TickInput<'_> {
    fn default() -> Self {
        static EMPTY_COLLISIONS: &[CollisionEvent] = &[];
        static EMPTY_STRINGS: &[String] = &[];
        static EMPTY_VELOCITIES: std::sync::LazyLock<HashMap<String, [f32; 3]>> =
            std::sync::LazyLock::new(HashMap::new);
        Self {
            collisions: EMPTY_COLLISIONS,
            elapsed_ticks: 0,
            play_stats: PlayStats::default(),
            score: 0,
            previous_score: 0,
            keys_down: EMPTY_STRINGS,
            keys_pressed: EMPTY_STRINGS,
            keys_released: EMPTY_STRINGS,
            clicked_object: None,
            destroyed_since_last_tick: EMPTY_STRINGS,
            velocities: &EMPTY_VELOCITIES,
        }
    }
}

/// Build one [`EventContext`] per scene object from the tick inputs.
/// Every context carries the full collision list (the evaluator
/// de-duplicates pairs itself) and the shared tick state (score,
/// keys, clicks, destroys). When the scene has no objects, return one
/// object-less context so scene-level events still receive that state.
pub fn build_contexts(scene: &Scene, input: &TickInput<'_>) -> Vec<EventContext> {
    let mut contexts: Vec<EventContext> = scene
        .objects
        .iter()
        .map(|obj| EventContext {
            object_id: obj.id.clone(),
            object_name: obj.name.clone(),
            object_visible: obj.visible,
            object_position: [obj.position.x, obj.position.y, obj.position.z],
            collisions_since_last_tick: input.collisions.to_vec(),
            elapsed_ticks: input.elapsed_ticks,
            play_stats: input.play_stats,
            score: input.score,
            previous_score: input.previous_score,
            keys_down: input.keys_down.to_vec(),
            keys_pressed: input.keys_pressed.to_vec(),
            keys_released: input.keys_released.to_vec(),
            clicked_object: input.clicked_object.clone(),
            destroyed_since_last_tick: input.destroyed_since_last_tick.to_vec(),
            object_velocity: input
                .velocities
                .get(&obj.id)
                .copied()
                .unwrap_or([0.0, 0.0, 0.0]),
        })
        .collect();
    if contexts.is_empty() {
        contexts.push(EventContext {
            collisions_since_last_tick: input.collisions.to_vec(),
            elapsed_ticks: input.elapsed_ticks,
            play_stats: input.play_stats,
            score: input.score,
            previous_score: input.previous_score,
            keys_down: input.keys_down.to_vec(),
            keys_pressed: input.keys_pressed.to_vec(),
            keys_released: input.keys_released.to_vec(),
            clicked_object: input.clicked_object.clone(),
            destroyed_since_last_tick: input.destroyed_since_last_tick.to_vec(),
            ..EventContext::default()
        });
    }
    contexts
}

/// Everything [`apply_actions`] reports back that it cannot do itself
/// (it mutates the scene + score directly; sounds, spawns, scene
/// changes, text and pause/resume belong to the play loop / audio /
/// UI, which own those systems).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AppliedActions {
    /// Sound names / asset paths to play, in row order.
    pub sounds: Vec<String>,
    /// Ids of objects actually removed from the scene.
    pub destroyed: Vec<String>,
    /// Spawn requests (`template` object id/name + position).
    pub spawned: Vec<SpawnRequest>,
    /// Scene to switch to, if a `change_scene` action fired (last
    /// one wins when several fire in one tick).
    pub scene_change: Option<String>,
    /// Lines of text to show, in row order.
    pub texts: Vec<String>,
    /// True when a `pause_game` action fired this tick.
    pub pause: bool,
    /// True when a `resume_game` action fired this tick.
    pub resume: bool,
    /// Total score added by `add_score` actions this tick.
    pub score_delta: u32,
}

/// One spawn request from [`apply_actions`].
#[derive(Debug, Clone, PartialEq)]
pub struct SpawnRequest {
    pub template: String,
    pub position: [f32; 3],
}

/// Apply evaluated actions to the scene and the play score.
/// `AddScore` mutates `score`; `DestroyObject`, `SetVisible` and
/// `MoveObject` mutate `scene.objects`; everything else is reported
/// in the returned [`AppliedActions`] for the play loop to carry out
/// (sounds, spawns, scene changes, text, pause/resume). Destroying
/// an object removes it from the scene; the play loop must also drop
/// its physics body (see [`AppliedActions::destroyed`]).
pub fn apply_actions(
    scene: &mut Scene,
    actions: &[EventAction],
    score: &mut u32,
) -> AppliedActions {
    let mut out = AppliedActions::default();
    for action in actions {
        match action {
            EventAction::AddScore(n) => {
                *score = score.saturating_add(*n);
                out.score_delta = out.score_delta.saturating_add(*n);
            }
            EventAction::DestroyObject(id) => {
                if let Some(index) = find_scene_object_index(scene, id) {
                    let object_id = scene.objects[index].id.clone();
                    scene.objects.retain(|obj| obj.id != object_id);
                    out.destroyed.push(object_id);
                }
            }
            EventAction::PlaySound(name) => out.sounds.push(name.clone()),
            EventAction::SetVisible { id, visible } => {
                if let Some(index) = find_scene_object_index(scene, id) {
                    scene.objects[index].visible = *visible;
                }
            }
            EventAction::MoveObject { id, position } => {
                if let Some(index) = find_scene_object_index(scene, id) {
                    scene.objects[index].position.x = position[0];
                    scene.objects[index].position.y = position[1];
                    scene.objects[index].position.z = position[2];
                }
            }
            EventAction::SpawnObject { template, position } => {
                out.spawned.push(SpawnRequest {
                    template: template.clone(),
                    position: *position,
                });
            }
            EventAction::ChangeScene(name) => out.scene_change = Some(name.clone()),
            EventAction::ShowText(text) => out.texts.push(text.clone()),
            EventAction::PauseGame => out.pause = true,
            EventAction::ResumeGame => out.resume = true,
        }
    }
    out
}

fn find_scene_object_index(scene: &Scene, reference: &str) -> Option<usize> {
    scene
        .objects
        .iter()
        .position(|obj| obj.id == reference)
        .or_else(|| scene.objects.iter().position(|obj| obj.name == reference))
}

/// Evaluate every enabled row in `scene` against `contexts` and
/// return the actions to apply, in row order. See the module docs
/// for the trigger / condition / action vocabulary and the arg-less
/// defaults. A row fires at most once per matching trigger per tick.
pub fn evaluate_event_rows(scene: &Scene, contexts: &[EventContext]) -> Vec<EventAction> {
    let eval = Evaluator::new(scene, contexts);
    let mut actions = Vec::new();
    for row in scene.events.iter().filter(|row| row.enabled) {
        eval.evaluate_row(row, &mut actions);
    }
    actions
}

// ---------------------------------------------------------------------------
// Internals
// ---------------------------------------------------------------------------

/// True when `reference` names `object` — by id or by display name.
fn names_object(reference: &str, object_id: &str, object_name: &str) -> bool {
    reference == object_id || reference == object_name
}

fn parse_f32(text: &str) -> Option<f32> {
    text.trim().parse::<f32>().ok().filter(|v| v.is_finite())
}

fn parse_u32(text: &str) -> Option<u32> {
    text.trim().parse::<u32>().ok()
}

fn parse_u64(text: &str) -> Option<u64> {
    text.trim().parse::<u64>().ok()
}

fn parse_bool(text: &str) -> Option<bool> {
    match text.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Some(true),
        "false" | "0" | "no" => Some(false),
        _ => None,
    }
}

/// Parse "x, y" or "x, y, z" (commas, optional spaces) into a
/// position. Two components mean z = 0.
fn parse_position(text: &str) -> Option<[f32; 3]> {
    let parts: Vec<&str> = text.split(',').collect();
    if parts.len() != 2 && parts.len() != 3 {
        return None;
    }
    let x = parse_f32(parts[0])?;
    let y = parse_f32(parts[1])?;
    let z = if parts.len() == 3 {
        parse_f32(parts[2])?
    } else {
        0.0
    };
    Some([x, y, z])
}

struct Evaluator<'a> {
    scene: &'a Scene,
    by_id: HashMap<&'a str, &'a EventContext>,
    by_name: HashMap<&'a str, &'a EventContext>,
    /// Distinct collision pairs (unordered, de-duplicated), as
    /// (a_id, a_name, b_id, b_name).
    pairs: Vec<(String, String, String, String)>,
    ticks: u64,
    score: u32,
    previous_score: u32,
    /// Shared tick state, taken from the first context (all contexts
    /// carry the same values — see [`build_contexts`]).
    shared: EventContext,
}

impl<'a> Evaluator<'a> {
    fn new(scene: &'a Scene, contexts: &'a [EventContext]) -> Self {
        let mut by_id: HashMap<&str, &EventContext> = HashMap::new();
        let mut by_name: HashMap<&str, &EventContext> = HashMap::new();
        for ctx in contexts {
            by_id.entry(ctx.object_id.as_str()).or_insert(ctx);
            by_name.entry(ctx.object_name.as_str()).or_insert(ctx);
        }
        // Union of all contexts' collisions, de-duplicated as
        // unordered pairs (every context carries the full list, so
        // without this one collision would fire once per object).
        // Pair names come from the scene (contexts may not cover
        // every object in a pair — e.g. a test passing one context).
        let name_of = |id: &str| -> String {
            scene
                .objects
                .iter()
                .find(|obj| obj.id == id)
                .map(|obj| obj.name.clone())
                .or_else(|| {
                    contexts
                        .iter()
                        .find(|ctx| ctx.object_id == id)
                        .map(|ctx| ctx.object_name.clone())
                })
                .unwrap_or_default()
        };
        let mut seen: HashSet<(String, String)> = HashSet::new();
        let mut pairs: Vec<(String, String, String, String)> = Vec::new();
        for ctx in contexts {
            for c in &ctx.collisions_since_last_tick {
                let key = if c.object_a <= c.object_b {
                    (c.object_a.clone(), c.object_b.clone())
                } else {
                    (c.object_b.clone(), c.object_a.clone())
                };
                if seen.insert(key) {
                    pairs.push((
                        c.object_a.clone(),
                        name_of(&c.object_a),
                        c.object_b.clone(),
                        name_of(&c.object_b),
                    ));
                }
            }
        }
        let (ticks, score, previous_score, shared) = match contexts.first() {
            Some(ctx) => (
                ctx.elapsed_ticks,
                ctx.score,
                ctx.previous_score,
                ctx.clone(),
            ),
            None => (0, 0, 0, EventContext::default()),
        };
        Self {
            scene,
            by_id,
            by_name,
            pairs,
            ticks,
            score,
            previous_score,
            shared,
        }
    }

    fn find_object(&self, reference: &str) -> Option<&crate::GameObject> {
        self.scene
            .objects
            .iter()
            .find(|obj| names_object(reference, &obj.id, &obj.name))
    }

    fn find_context(&self, reference: &str) -> Option<&EventContext> {
        self.by_id
            .get(reference)
            .copied()
            .or_else(|| self.by_name.get(reference).copied())
    }

    /// The context a row's condition / action defaults resolve
    /// against: the context of the object named by `condition_arg`
    /// (or `action_target`), else the first context, else a default.
    fn subject_context(&self, row: &EventRow) -> EventContext {
        row.condition_arg
            .as_deref()
            .and_then(|arg| self.find_context(arg))
            .or_else(|| {
                row.action_target
                    .as_deref()
                    .and_then(|arg| self.find_context(arg))
            })
            .cloned()
            .unwrap_or_else(|| self.shared.clone())
    }

    /// Visibility of the object named by `reference` in the live
    /// scene; `None` when no such object exists.
    fn object_visible(&self, reference: &str) -> Option<bool> {
        self.find_object(reference).map(|obj| obj.visible)
    }

    fn evaluate_row(&self, row: &EventRow, actions: &mut Vec<EventAction>) {
        match row.when.as_str() {
            "on_collision" => {
                for (a_id, a_name, b_id, b_name) in self.pairs.clone() {
                    if !self.collision_matches(row, &a_id, &a_name, &b_id, &b_name) {
                        continue;
                    }
                    let subject = self
                        .find_context(&a_id)
                        .or_else(|| self.find_context(&b_id))
                        .cloned()
                        .unwrap_or_else(|| self.shared.clone());
                    if self.condition_holds(row, &subject) {
                        if let Some(action) = self.build_action(row, &subject) {
                            actions.push(action);
                        }
                    }
                }
            }
            "on_start" | "every_frame" | "always" | "on_key_press" | "on_key_release"
            | "on_click" | "on_timer" | "on_destroy" | "on_score_change" => {
                if !self.trigger_holds(row) {
                    return;
                }
                let subject = self.subject_context(row);
                if self.condition_holds(row, &subject) {
                    if let Some(action) = self.build_action(row, &subject) {
                        actions.push(action);
                    }
                }
            }
            // Unknown trigger: never fires.
            _ => {}
        }
    }

    /// `on_collision` pair filter. `when_arg` is "A,B" (both objects
    /// in the pair, either order), a single name (that object in the
    /// pair), or absent (any pair).
    fn collision_matches(
        &self,
        row: &EventRow,
        a_id: &str,
        a_name: &str,
        b_id: &str,
        b_name: &str,
    ) -> bool {
        let Some(arg) = row.when_arg.as_deref() else {
            return true;
        };
        let parts: Vec<&str> = arg.split(',').map(str::trim).collect();
        match parts.len() {
            1 => {
                names_object(parts[0], a_id, a_name) || names_object(parts[0], b_id, b_name)
            }
            2 => {
                (names_object(parts[0], a_id, a_name)
                    && names_object(parts[1], b_id, b_name))
                    || (names_object(parts[0], b_id, b_name)
                        && names_object(parts[1], a_id, a_name))
            }
            _ => false,
        }
    }

    /// Scene-level triggers (everything except `on_collision`, which
    /// is per-pair). Uses the shared tick state from the first
    /// context; unknown triggers never fire.
    fn trigger_holds(&self, row: &EventRow) -> bool {
        match row.when.as_str() {
            "on_start" => self.ticks == 0,
            "every_frame" | "always" => true,
            "on_key_press" => row
                .when_arg
                .as_deref()
                .is_some_and(|key| self.shared.keys_pressed.iter().any(|k| k == key)),
            "on_key_release" => row
                .when_arg
                .as_deref()
                .is_some_and(|key| self.shared.keys_released.iter().any(|k| k == key)),
            "on_click" => match (&row.when_arg, &self.shared.clicked_object) {
                (Some(want), Some(clicked)) => {
                    want == clicked
                        || self
                            .find_object(want)
                            .is_some_and(|obj| names_object(clicked, &obj.id, &obj.name))
                        || self
                            .find_object(clicked)
                            .is_some_and(|obj| names_object(want, &obj.id, &obj.name))
                }
                _ => false,
            },
            "on_timer" => row
                .when_arg
                .as_deref()
                .and_then(parse_u64)
                .is_some_and(|interval| {
                    interval > 0 && self.ticks > 0 && self.ticks % interval == 0
                }),
            "on_destroy" => row.when_arg.as_deref().is_some_and(|want| {
                self.shared
                    .destroyed_since_last_tick
                    .iter()
                    .any(|gone| {
                        gone == want
                            || self
                                .find_object(want)
                                .is_some_and(|obj| names_object(gone, &obj.id, &obj.name))
                    })
            }),
            "on_score_change" => self.score != self.previous_score,
            _ => false,
        }
    }

    /// The row's If condition, against the subject context.
    /// Unknown conditions never hold.
    fn condition_holds(&self, row: &EventRow, subject: &EventContext) -> bool {
        match row.condition.as_str() {
            "always" => true,
            "is_visible" => match row.condition_arg.as_deref() {
                Some(arg) => self.object_visible(arg).unwrap_or(false),
                None => subject.object_visible,
            },
            "is_not_visible" => match row.condition_arg.as_deref() {
                Some(arg) => !self.object_visible(arg).unwrap_or(false),
                // Missing object counts as not visible only when the
                // arg names something that does not exist; the
                // subject's own flag is authoritative for no-arg.
                None => !subject.object_visible,
            },
            "score_greater_than" => row
                .condition_arg
                .as_deref()
                .and_then(parse_f32)
                .is_some_and(|threshold| (self.score as f32) > threshold),
            "score_less_than" => row
                .condition_arg
                .as_deref()
                .and_then(parse_f32)
                .is_some_and(|threshold| (self.score as f32) < threshold),
            "object_exists" => match row.condition_arg.as_deref() {
                Some(arg) => self.find_object(arg).is_some(),
                None => self
                    .scene
                    .objects
                    .iter()
                    .any(|obj| obj.id == subject.object_id),
            },
            "key_is_down" => row.condition_arg.as_deref().is_some_and(|key| {
                self.shared.keys_down.iter().any(|k| k == key)
            }),
            "object_is_moving" => {
                let speed = match row.condition_arg.as_deref() {
                    Some(arg) => self
                        .find_context(arg)
                        .map(|ctx| ctx.object_velocity)
                        .unwrap_or([0.0, 0.0, 0.0]),
                    None => subject.object_velocity,
                };
                (speed[0] * speed[0] + speed[1] * speed[1] + speed[2] * speed[2]).sqrt()
                    > MOVING_SPEED_THRESHOLD
            }
            "object_is_touching" => match row.condition_arg.as_deref() {
                Some(other) => self.pairs.iter().any(|(a_id, a_name, b_id, b_name)| {
                    let subject_in = names_object(&subject.object_id, a_id, a_name)
                        || names_object(&subject.object_id, b_id, b_name)
                        || names_object(&subject.object_name, a_id, a_name)
                        || names_object(&subject.object_name, b_id, b_name);
                    let other_in =
                        names_object(other, a_id, a_name) || names_object(other, b_id, b_name);
                    subject_in && other_in
                }),
                None => false,
            },
            // Extension (not in the editor catalog): the subject
            // object's enemy-component health is below the threshold.
            // Objects without an enemy component never match.
            "health_below" => {
                let threshold = match row.condition_arg.as_deref().and_then(parse_f32) {
                    Some(t) => t,
                    None => return false,
                };
                let health = self
                    .find_object(&subject.object_id)
                    .and_then(|obj| obj.enemy.as_ref())
                    .map(|enemy| enemy.health);
                health.is_some_and(|h| h < threshold)
            }
            _ => false,
        }
    }

    /// Build the row's Do action. Returns `None` when the action
    /// cannot be built (missing target / unparseable arg) — the row
    /// then does nothing this tick.
    fn build_action(&self, row: &EventRow, subject: &EventContext) -> Option<EventAction> {
        let target = row
            .action_target
            .clone()
            .unwrap_or_else(|| subject.object_id.clone());
        match row.action.as_str() {
            "add_score" => Some(EventAction::AddScore(
                row.action_arg
                    .as_deref()
                    .and_then(parse_u32)
                    .unwrap_or(DEFAULT_ADD_SCORE_AMOUNT),
            )),
            "play_sound" => {
                let name = row
                    .action_arg
                    .clone()
                    .or_else(|| row.action_target.clone())?;
                let name = name.trim().to_string();
                if name.is_empty() {
                    None
                } else {
                    Some(EventAction::PlaySound(name))
                }
            }
            "destroy_object" => {
                if target.is_empty() {
                    None
                } else {
                    Some(EventAction::DestroyObject(target))
                }
            }
            "move_to" => {
                let position = row.action_arg.as_deref().and_then(parse_position)?;
                if target.is_empty() {
                    None
                } else {
                    Some(EventAction::MoveObject {
                        id: target,
                        position,
                    })
                }
            }
            "set_visible" => {
                let visible = row
                    .action_arg
                    .as_deref()
                    .and_then(parse_bool)
                    .unwrap_or(true);
                if target.is_empty() {
                    None
                } else {
                    Some(EventAction::SetVisible {
                        id: target,
                        visible,
                    })
                }
            }
            "set_hidden" => {
                if target.is_empty() {
                    None
                } else {
                    Some(EventAction::SetVisible {
                        id: target,
                        visible: false,
                    })
                }
            }
            "spawn_object" => {
                let template = row.action_target.clone()?;
                let template = template.trim().to_string();
                if template.is_empty() {
                    return None;
                }
                let position = row
                    .action_arg
                    .as_deref()
                    .and_then(parse_position)
                    .unwrap_or([0.0, 0.0, 0.0]);
                Some(EventAction::SpawnObject { template, position })
            }
            "change_scene" => {
                let name = row
                    .action_target
                    .clone()
                    .or_else(|| row.action_arg.clone())?;
                let name = name.trim().to_string();
                if name.is_empty() {
                    None
                } else {
                    Some(EventAction::ChangeScene(name))
                }
            }
            "show_text" => {
                let text = row
                    .action_arg
                    .clone()
                    .or_else(|| row.action_target.clone())?;
                let text = text.trim().to_string();
                if text.is_empty() {
                    None
                } else {
                    Some(EventAction::ShowText(text))
                }
            }
            "pause_game" => Some(EventAction::PauseGame),
            "resume_game" => Some(EventAction::ResumeGame),
            // Unknown action (incl. `set_property`, which the editor
            // catalog does not list): never fires.
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{example_scene, EventRow, GameObject, Vec3};

    fn row(
        when: &str,
        when_arg: Option<&str>,
        condition: &str,
        condition_arg: Option<&str>,
        action: &str,
        target: Option<&str>,
        arg: Option<&str>,
    ) -> EventRow {
        let mut r = EventRow::new(when, condition, action);
        r.when_arg = when_arg.map(str::to_string);
        r.condition_arg = condition_arg.map(str::to_string);
        r.action_target = target.map(str::to_string);
        r.action_arg = arg.map(str::to_string);
        r
    }

    fn ctx_for(scene: &Scene, id: &str) -> EventContext {
        let obj = scene.objects.iter().find(|o| o.id == id).unwrap();
        EventContext {
            object_id: obj.id.clone(),
            object_name: obj.name.clone(),
            object_visible: obj.visible,
            object_position: [obj.position.x, obj.position.y, obj.position.z],
            ..EventContext::default()
        }
    }

    #[test]
    fn collision_event_involves_either_side() {
        let c = CollisionEvent::new("obj-player", "obj-coin");
        assert!(c.involves("obj-player"));
        assert!(c.involves("obj-coin"));
        assert!(!c.involves("obj-tree"));
    }

    #[test]
    fn event_context_defaults_are_empty() {
        let ctx = EventContext::default();
        assert_eq!(ctx.object_id, "");
        assert!(!ctx.object_visible);
        assert_eq!(ctx.object_position, [0.0, 0.0, 0.0]);
        assert!(ctx.collisions_since_last_tick.is_empty());
        assert_eq!(ctx.elapsed_ticks, 0);
        assert_eq!(ctx.play_stats, PlayStats::default());
        assert_eq!(ctx.score, 0);
        assert_eq!(ctx.previous_score, 0);
        assert!(ctx.keys_down.is_empty());
        assert!(ctx.clicked_object.is_none());
        assert!(ctx.destroyed_since_last_tick.is_empty());
        assert_eq!(ctx.object_velocity, [0.0, 0.0, 0.0]);
    }

    #[test]
    fn event_action_variants_round_trip() {
        let actions = vec![
            EventAction::AddScore(100),
            EventAction::DestroyObject("obj-coin".to_string()),
            EventAction::PlaySound("sfx/coin.wav".to_string()),
            EventAction::SetVisible {
                id: "obj-door".to_string(),
                visible: false,
            },
            EventAction::MoveObject {
                id: "obj-player".to_string(),
                position: [1.0, 2.0, 3.0],
            },
            EventAction::SpawnObject {
                template: "obj-coin".to_string(),
                position: [0.0, 0.0, 0.0],
            },
            EventAction::ChangeScene("Level2".to_string()),
            EventAction::ShowText("Hello".to_string()),
            EventAction::PauseGame,
            EventAction::ResumeGame,
        ];
        let json = serde_json::to_string(&actions).unwrap();
        let back: Vec<EventAction> = serde_json::from_str(&json).unwrap();
        assert_eq!(actions, back);
    }

    #[test]
    fn example_row_fires_add_score_on_collision() {
        let scene = example_scene();
        let collision = CollisionEvent::new("obj-coin", "obj-tree");
        let mut coin = ctx_for(&scene, "obj-coin");
        coin.collisions_since_last_tick = vec![collision.clone()];
        let mut tree = ctx_for(&scene, "obj-tree");
        tree.collisions_since_last_tick = vec![collision];
        let actions = evaluate_event_rows(&scene, &[coin, tree]);
        // Once per pair, not once per object in the pair.
        assert_eq!(actions, vec![EventAction::AddScore(10)]);
    }

    #[test]
    fn example_row_does_not_fire_without_collision() {
        let scene = example_scene();
        let coin = ctx_for(&scene, "obj-coin");
        let tree = ctx_for(&scene, "obj-tree");
        assert!(evaluate_event_rows(&scene, &[coin, tree]).is_empty());
    }

    #[test]
    fn example_row_does_not_fire_when_subject_invisible() {
        let mut scene = example_scene();
        scene.objects[0].visible = false; // the coin
        let collision = CollisionEvent::new("obj-coin", "obj-tree");
        let mut coin = ctx_for(&scene, "obj-coin");
        coin.collisions_since_last_tick = vec![collision.clone()];
        coin.object_visible = false;
        let mut tree = ctx_for(&scene, "obj-tree");
        tree.collisions_since_last_tick = vec![collision];
        assert!(evaluate_event_rows(&scene, &[coin, tree]).is_empty());
    }

    #[test]
    fn named_collision_pair_matches_by_name_or_id() {
        let mut scene = example_scene();
        scene.events = vec![row(
            "on_collision",
            Some("Coin, Oak Tree"),
            "always",
            None,
            "add_score",
            None,
            Some("25"),
        )];
        let collision = CollisionEvent::new("obj-tree", "obj-coin");
        let mut coin = ctx_for(&scene, "obj-coin");
        coin.collisions_since_last_tick = vec![collision.clone()];
        let mut tree = ctx_for(&scene, "obj-tree");
        tree.collisions_since_last_tick = vec![collision];
        assert_eq!(
            evaluate_event_rows(&scene, &[coin, tree]),
            vec![EventAction::AddScore(25)]
        );
    }

    #[test]
    fn named_collision_pair_does_not_match_other_pairs() {
        let mut scene = example_scene();
        scene.events = vec![row(
            "on_collision",
            Some("Player,Coin"),
            "always",
            None,
            "add_score",
            None,
            Some("25"),
        )];
        let collision = CollisionEvent::new("obj-coin", "obj-tree");
        let mut coin = ctx_for(&scene, "obj-coin");
        coin.collisions_since_last_tick = vec![collision.clone()];
        let mut tree = ctx_for(&scene, "obj-tree");
        tree.collisions_since_last_tick = vec![collision];
        assert!(evaluate_event_rows(&scene, &[coin, tree]).is_empty());
    }

    #[test]
    fn on_start_fires_only_at_tick_zero() {
        let mut scene = example_scene();
        scene.events = vec![row(
            "on_start",
            None,
            "always",
            None,
            "add_score",
            None,
            Some("1"),
        )];
        let mut coin = ctx_for(&scene, "obj-coin");
        coin.elapsed_ticks = 0;
        assert_eq!(
            evaluate_event_rows(&scene, &[coin.clone()]),
            vec![EventAction::AddScore(1)]
        );
        coin.elapsed_ticks = 1;
        assert!(evaluate_event_rows(&scene, &[coin]).is_empty());
    }

    #[test]
    fn every_frame_and_always_trigger_fire_each_tick() {
        let mut scene = example_scene();
        scene.events = vec![
            row("every_frame", None, "always", None, "add_score", None, Some("1")),
            row("always", None, "always", None, "add_score", None, Some("2")),
        ];
        let mut coin = ctx_for(&scene, "obj-coin");
        coin.elapsed_ticks = 7;
        assert_eq!(
            evaluate_event_rows(&scene, &[coin]),
            vec![EventAction::AddScore(1), EventAction::AddScore(2)]
        );
    }

    #[test]
    fn score_conditions_gate_on_current_score() {
        let mut scene = example_scene();
        scene.events = vec![
            row(
                "every_frame",
                None,
                "score_greater_than",
                Some("5"),
                "add_score",
                None,
                Some("1"),
            ),
            row(
                "every_frame",
                None,
                "score_less_than",
                Some("5"),
                "add_score",
                None,
                Some("100"),
            ),
        ];
        let mut coin = ctx_for(&scene, "obj-coin");
        coin.score = 10;
        assert_eq!(
            evaluate_event_rows(&scene, &[coin.clone()]),
            vec![EventAction::AddScore(1)]
        );
        coin.score = 0;
        assert_eq!(
            evaluate_event_rows(&scene, &[coin]),
            vec![EventAction::AddScore(100)]
        );
    }

    #[test]
    fn visibility_conditions_read_the_named_object() {
        let mut scene = example_scene();
        scene.events = vec![
            row(
                "every_frame",
                None,
                "is_visible",
                Some("Coin"),
                "add_score",
                None,
                Some("1"),
            ),
            row(
                "every_frame",
                None,
                "is_not_visible",
                Some("Oak Tree"),
                "add_score",
                None,
                Some("2"),
            ),
        ];
        let coin = ctx_for(&scene, "obj-coin");
        assert_eq!(
            evaluate_event_rows(&scene, &[coin]),
            vec![EventAction::AddScore(1)]
        );
        scene.objects[1].visible = false; // the tree
        let coin = ctx_for(&scene, "obj-coin");
        assert_eq!(
            evaluate_event_rows(&scene, &[coin]),
            vec![
                EventAction::AddScore(1),
                EventAction::AddScore(2),
            ]
        );
    }

    #[test]
    fn health_below_reads_the_enemy_component() {
        let mut scene = example_scene();
        let mut enemy = GameObject::sprite_2d("obj-goblin", "Goblin", "sprites/goblin.png");
        enemy.enemy = Some(crate::EnemyComponent {
            health: 20.0,
            ..crate::EnemyComponent::default()
        });
        scene.objects.push(enemy);
        scene.events = vec![row(
            "every_frame",
            None,
            "health_below",
            Some("30"),
            "play_sound",
            None,
            Some("sfx/low-health.wav"),
        )];
        // Subject is the first context (the coin, no enemy) — no fire.
        let coin = ctx_for(&scene, "obj-coin");
        assert!(evaluate_event_rows(&scene, &[coin]).is_empty());
        // Subject the goblin via condition_arg naming it through the
        // action target: use a row whose target is the goblin.
        scene.events = vec![row(
            "every_frame",
            None,
            "health_below",
            Some("30"),
            "play_sound",
            Some("obj-goblin"),
            Some("sfx/low-health.wav"),
        )];
        let goblin = ctx_for(&scene, "obj-goblin");
        assert_eq!(
            evaluate_event_rows(&scene, &[goblin]),
            vec![EventAction::PlaySound("sfx/low-health.wav".to_string())]
        );
    }

    #[test]
    fn on_timer_fires_on_interval_ticks_only() {
        let mut scene = example_scene();
        scene.events = vec![row(
            "on_timer",
            Some("60"),
            "always",
            None,
            "add_score",
            None,
            Some("5"),
        )];
        let mut coin = ctx_for(&scene, "obj-coin");
        coin.elapsed_ticks = 60;
        assert_eq!(
            evaluate_event_rows(&scene, &[coin.clone()]),
            vec![EventAction::AddScore(5)]
        );
        coin.elapsed_ticks = 61;
        assert!(evaluate_event_rows(&scene, &[coin]).is_empty());
    }

    #[test]
    fn key_press_and_click_triggers() {
        let mut scene = example_scene();
        scene.events = vec![
            row(
                "on_key_press",
                Some("Space"),
                "always",
                None,
                "play_sound",
                None,
                Some("sfx/jump.wav"),
            ),
            row(
                "on_click",
                Some("Coin"),
                "always",
                None,
                "add_score",
                None,
                Some("3"),
            ),
        ];
        let mut coin = ctx_for(&scene, "obj-coin");
        coin.keys_pressed = vec!["Space".to_string()];
        coin.clicked_object = Some("obj-coin".to_string());
        assert_eq!(
            evaluate_event_rows(&scene, &[coin]),
            vec![
                EventAction::PlaySound("sfx/jump.wav".to_string()),
                EventAction::AddScore(3),
            ]
        );
    }

    #[test]
    fn on_destroy_and_on_score_change_triggers() {
        let mut scene = example_scene();
        scene.events = vec![
            row(
                "on_destroy",
                Some("obj-coin"),
                "always",
                None,
                "add_score",
                None,
                Some("50"),
            ),
            row(
                "on_score_change",
                None,
                "always",
                None,
                "play_sound",
                None,
                Some("sfx/score.wav"),
            ),
        ];
        let mut coin = ctx_for(&scene, "obj-coin");
        coin.destroyed_since_last_tick = vec!["obj-coin".to_string()];
        coin.score = 10;
        coin.previous_score = 0;
        assert_eq!(
            evaluate_event_rows(&scene, &[coin]),
            vec![
                EventAction::AddScore(50),
                EventAction::PlaySound("sfx/score.wav".to_string()),
            ]
        );
    }

    #[test]
    fn build_contexts_preserves_shared_state_for_empty_scene() {
        let mut scene = example_scene();
        scene.objects.clear();
        scene.events = vec![row(
            "on_destroy",
            Some("Vase"),
            "always",
            None,
            "add_score",
            None,
            Some("7"),
        )];
        let destroyed = ["Vase".to_string()];
        let velocities = HashMap::new();
        let input = TickInput {
            collisions: &[],
            elapsed_ticks: 2,
            play_stats: PlayStats::default(),
            score: 0,
            previous_score: 0,
            keys_down: &[],
            keys_pressed: &[],
            keys_released: &[],
            clicked_object: None,
            destroyed_since_last_tick: &destroyed,
            velocities: &velocities,
        };

        let contexts = build_contexts(&scene, &input);
        assert_eq!(contexts.len(), 1);
        assert!(contexts[0].object_id.is_empty());
        assert_eq!(contexts[0].destroyed_since_last_tick, destroyed);
        assert_eq!(
            evaluate_event_rows(&scene, &contexts),
            vec![EventAction::AddScore(7)]
        );
    }

    #[test]
    fn object_is_moving_and_touching_conditions() {
        let mut scene = example_scene();
        scene.events = vec![
            row(
                "every_frame",
                None,
                "object_is_moving",
                Some("Coin"),
                "add_score",
                None,
                Some("1"),
            ),
            row(
                "every_frame",
                None,
                "object_is_touching",
                Some("Oak Tree"),
                "add_score",
                None,
                Some("2"),
            ),
        ];
        let mut coin = ctx_for(&scene, "obj-coin");
        coin.object_velocity = [2.0, 0.0, 0.0];
        coin.collisions_since_last_tick = vec![CollisionEvent::new("obj-coin", "obj-tree")];
        assert_eq!(
            evaluate_event_rows(&scene, &[coin.clone()]),
            vec![EventAction::AddScore(1), EventAction::AddScore(2)]
        );
        coin.object_velocity = [0.0, 0.0, 0.0];
        coin.collisions_since_last_tick = vec![];
        assert!(evaluate_event_rows(&scene, &[coin]).is_empty());
    }

    #[test]
    fn destroy_move_and_set_visible_actions() {
        let mut scene = example_scene();
        scene.events = vec![
            row(
                "on_start",
                None,
                "always",
                None,
                "destroy_object",
                Some("obj-coin"),
                None,
            ),
            row(
                "on_start",
                None,
                "always",
                None,
                "move_to",
                Some("obj-tree"),
                Some("5, 6, 7"),
            ),
            row(
                "on_start",
                None,
                "always",
                None,
                "set_visible",
                Some("obj-tree"),
                Some("false"),
            ),
        ];
        let coin = ctx_for(&scene, "obj-coin");
        let actions = evaluate_event_rows(&scene, &[coin]);
        assert_eq!(
            actions,
            vec![
                EventAction::DestroyObject("obj-coin".to_string()),
                EventAction::MoveObject {
                    id: "obj-tree".to_string(),
                    position: [5.0, 6.0, 7.0],
                },
                EventAction::SetVisible {
                    id: "obj-tree".to_string(),
                    visible: false,
                },
            ]
        );
        let mut score = 0u32;
        let applied = apply_actions(&mut scene, &actions, &mut score);
        assert_eq!(applied.destroyed, vec!["obj-coin".to_string()]);
        assert_eq!(scene.objects.len(), 1);
        assert_eq!(scene.objects[0].id, "obj-tree");
        assert_eq!(
            scene.objects[0].position,
            Vec3::new(5.0, 6.0, 7.0)
        );
        assert!(!scene.objects[0].visible);
    }

    #[test]
    fn event_actions_target_objects_by_display_name() {
        let mut scene = example_scene();
        scene.events = vec![
            row(
                "on_start",
                None,
                "always",
                None,
                "destroy_object",
                Some("Coin"),
                None,
            ),
            row(
                "on_start",
                None,
                "always",
                None,
                "move_to",
                Some("Oak Tree"),
                Some("5, 6, 7"),
            ),
            row(
                "on_start",
                None,
                "always",
                None,
                "set_visible",
                Some("Oak Tree"),
                Some("false"),
            ),
        ];
        let coin = ctx_for(&scene, "obj-coin");
        let actions = evaluate_event_rows(&scene, &[coin]);
        assert_eq!(
            actions,
            vec![
                EventAction::DestroyObject("Coin".to_string()),
                EventAction::MoveObject {
                    id: "Oak Tree".to_string(),
                    position: [5.0, 6.0, 7.0],
                },
                EventAction::SetVisible {
                    id: "Oak Tree".to_string(),
                    visible: false,
                },
            ]
        );

        let mut score = 0;
        let applied = apply_actions(&mut scene, &actions, &mut score);
        assert_eq!(applied.destroyed, vec!["obj-coin".to_string()]);
        assert_eq!(scene.objects.len(), 1);
        assert_eq!(scene.objects[0].id, "obj-tree");
        assert_eq!(scene.objects[0].position, Vec3::new(5.0, 6.0, 7.0));
        assert!(!scene.objects[0].visible);
    }

    #[test]
    fn apply_actions_adds_score_and_reports_side_effects() {
        let mut scene = example_scene();
        let mut score = 5u32;
        let applied = apply_actions(
            &mut scene,
            &[
                EventAction::AddScore(10),
                EventAction::PlaySound("sfx/coin.wav".to_string()),
                EventAction::SpawnObject {
                    template: "obj-coin".to_string(),
                    position: [1.0, 2.0, 3.0],
                },
                EventAction::ChangeScene("Level2".to_string()),
                EventAction::ShowText("Hello".to_string()),
                EventAction::PauseGame,
            ],
            &mut score,
        );
        assert_eq!(score, 15);
        assert_eq!(applied.score_delta, 10);
        assert_eq!(applied.sounds, vec!["sfx/coin.wav".to_string()]);
        assert_eq!(applied.spawned.len(), 1);
        assert_eq!(applied.spawned[0].template, "obj-coin");
        assert_eq!(applied.scene_change, Some("Level2".to_string()));
        assert_eq!(applied.texts, vec!["Hello".to_string()]);
        assert!(applied.pause);
        assert!(!applied.resume);
        // Side-effect actions never mutate the scene themselves.
        assert_eq!(scene.objects.len(), 2);
    }

    #[test]
    fn disabled_rows_and_unknown_values_never_fire() {
        let mut scene = example_scene();
        let mut disabled = row("on_start", None, "always", None, "add_score", None, Some("1"));
        disabled.enabled = false;
        scene.events = vec![
            disabled,
            row("on_teleport", None, "always", None, "add_score", None, Some("1")),
            row("on_start", None, "sometimes", None, "add_score", None, Some("1")),
            row("on_start", None, "always", None, "explode_everything", None, None),
            row("on_start", None, "always", None, "move_to", Some("obj-tree"), Some("bogus")),
        ];
        let coin = ctx_for(&scene, "obj-coin");
        assert!(evaluate_event_rows(&scene, &[coin]).is_empty());
    }

    #[test]
    fn build_contexts_covers_every_object() {
        let scene = example_scene();
        let collisions = vec![CollisionEvent::new("obj-coin", "obj-tree")];
        let mut velocities = HashMap::new();
        velocities.insert("obj-coin".to_string(), [1.0, 0.0, 0.0]);
        let input = TickInput {
            collisions: &collisions,
            elapsed_ticks: 3,
            play_stats: PlayStats::default(),
            score: 42,
            previous_score: 32,
            keys_down: &[],
            keys_pressed: &[],
            keys_released: &[],
            clicked_object: None,
            destroyed_since_last_tick: &[],
            velocities: &velocities,
        };
        let contexts = build_contexts(&scene, &input);
        assert_eq!(contexts.len(), 2);
        assert_eq!(contexts[0].object_id, "obj-coin");
        assert_eq!(contexts[0].score, 42);
        assert_eq!(contexts[0].previous_score, 32);
        assert_eq!(contexts[0].elapsed_ticks, 3);
        assert_eq!(contexts[0].object_velocity, [1.0, 0.0, 0.0]);
        assert_eq!(contexts[0].collisions_since_last_tick.len(), 1);
        assert_eq!(contexts[1].object_velocity, [0.0, 0.0, 0.0]);
        // And the built contexts drive the example row end to end.
        let actions = evaluate_event_rows(&scene, &contexts);
        assert_eq!(actions, vec![EventAction::AddScore(10)]);
    }
}
