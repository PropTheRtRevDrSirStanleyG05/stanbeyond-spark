//! Enemy AI as dropdown rows — patrol / chase / attack / flee.
//!
//! Each enemy carries a list of state rows. A row is three dropdowns:
//! "when in state X, if [condition], go to state Y". There are no
//! behaviour trees and no node graph — the rows ARE the AI, evaluated in
//! order, first match wins. [`Enemy::step`] is headless: it evaluates the
//! rows, transitions state, and emits movement / attack intents as plain
//! data ([`AiIntent`]) that the game loop (physics / combat) consumes.
//!
//! Seeded variation (item 12): [`Enemy::apply_seed_variation`]
//! shuffles the patrol route and jitters speed by ±10% per run
//! seed, so N balance runs actually differ; the host play loop
//! calls it once per run, before stepping.
//!
//! # Row evaluation
//!
//! Rows are checked in list order, but only rows whose `state` equals the
//! enemy's current state are considered. The first row whose condition
//! holds triggers the transition to `next_state` and resets the
//! per-state timer. The enemy then acts in its (possibly new) state for
//! the rest of the step. Row order is therefore priority order: put the
//! most urgent transitions first.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum EnemyAiError {
    #[error("duplicate enemy id '{0}'")]
    DuplicateEnemy(String),
    #[error("serde error: {0}")]
    Serde(#[from] serde_json::Error),
}

/// Enemy states — one dropdown value in the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EnemyState {
    Patrol,
    Chase,
    Attack,
    Flee,
    Idle,
}

/// Transition conditions — one dropdown value in the editor, with a
/// number / flag parameter next to it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Condition {
    /// The player is within `range` world units of the enemy.
    PlayerInRange { range: f32 },
    /// The player's distance is greater than `range` (player escaped).
    PlayerOutOfRange { range: f32 },
    /// The enemy's health is below `fraction` of its max (0.0–1.0).
    HealthBelow { fraction: f32 },
    /// The enemy has been in its current state for at least `seconds`.
    TimerElapsed { seconds: f32 },
    /// A named game flag is set (to `value`, or to anything when `None`).
    FlagSet { flag: String, value: Option<String> },
}

impl Condition {
    fn holds(&self, enemy: &Enemy, ctx: &AiContext) -> bool {
        match self {
            Condition::PlayerInRange { range } => enemy.distance_to(ctx.player_pos) <= *range,
            Condition::PlayerOutOfRange { range } => enemy.distance_to(ctx.player_pos) > *range,
            Condition::HealthBelow { fraction } => {
                enemy.max_health > 0.0 && enemy.health / enemy.max_health < *fraction
            }
            Condition::TimerElapsed { seconds } => enemy.state_time >= *seconds,
            Condition::FlagSet { flag, value } => match ctx.flags.get(flag) {
                None => false,
                Some(v) => match value {
                    None => true,
                    Some(want) => v == want,
                },
            },
        }
    }
}

/// One dropdown row: "when in `state`, if `condition`, go to `next_state`".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AiRow {
    pub state: EnemyState,
    pub condition: Condition,
    pub next_state: EnemyState,
}

impl AiRow {
    pub fn new(state: EnemyState, condition: Condition, next_state: EnemyState) -> Self {
        Self {
            state,
            condition,
            next_state,
        }
    }
}

/// What the game loop sees each step: where to move, what to attack.
/// Plain data — this crate never moves a physics body itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AiIntent {
    /// Move toward (x, y) at `speed` world units per second.
    MoveTo { x: f32, y: f32, speed: f32 },
    /// Move away from (x, y) at `speed`.
    FleeFrom { x: f32, y: f32, speed: f32 },
    /// Attack the target object now.
    Attack { target_id: String, damage: f32 },
    /// Stand still this step.
    Wait,
}

/// Read-only world snapshot handed to [`Enemy::step`].
#[derive(Debug, Clone, Default)]
pub struct AiContext {
    pub player_pos: (f32, f32),
    /// Object id of the player, used in [`AiIntent::Attack`].
    pub player_id: String,
    /// Named game flags (quest flags, switches, …).
    pub flags: HashMap<String, String>,
}

impl AiContext {
    pub fn new(player_id: impl Into<String>, player_pos: (f32, f32)) -> Self {
        Self {
            player_pos,
            player_id: player_id.into(),
            flags: HashMap::new(),
        }
    }
}

/// One enemy: its state, its health, its patrol route, its rows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Enemy {
    pub id: String,
    pub state: EnemyState,
    pub health: f32,
    pub max_health: f32,
    /// Current world position.
    pub position: (f32, f32),
    /// Patrol waypoints, visited in order (loops back to the first).
    #[serde(default)]
    pub patrol_points: Vec<(f32, f32)>,
    /// Index of the waypoint currently being walked to.
    #[serde(default)]
    pub patrol_index: usize,
    /// Seconds spent in the current state (drives `TimerElapsed`).
    #[serde(default)]
    pub state_time: f32,
    /// Movement speed in world units per second.
    pub speed: f32,
    /// Attack range in world units; attacks only fire inside it.
    pub attack_range: f32,
    /// Damage dealt per attack intent.
    pub damage: f32,
    /// The enemy's state rows, in priority order.
    #[serde(default)]
    pub rows: Vec<AiRow>,
}

impl Enemy {
    pub fn new(id: impl Into<String>, position: (f32, f32)) -> Self {
        Self {
            id: id.into(),
            state: EnemyState::Patrol,
            health: 100.0,
            max_health: 100.0,
            position,
            patrol_points: Vec::new(),
            patrol_index: 0,
            state_time: 0.0,
            speed: 3.0,
            attack_range: 1.5,
            damage: 10.0,
            rows: Vec::new(),
        }
    }

    /// Seeded behaviour variation for one auto-play run (item 12):
    /// deterministically shuffles the patrol route (Fisher-Yates)
    /// and jitters `speed` by ±10%. Same seed → same route and
    /// speed, so a run is reproducible; different seeds → different
    /// behaviour, so N balance runs actually differ instead of
    /// replaying one playthrough N times. The host play loop calls
    /// this once per run, before stepping, with the run's seed.
    /// `health` / `damage` / `attack_range` are untouched — only
    /// movement varies, never lethality. Seed 0 is unseeded: the
    /// enemy is left exactly as-is (legacy behaviour).
    pub fn apply_seed_variation(&mut self, seed: u64) {
        if seed == 0 {
            return;
        }
        let mut rng = seed;
        let n = self.patrol_points.len();
        for i in (1..n).rev() {
            let j = (next_rand(&mut rng) % (i as u64 + 1)) as usize;
            self.patrol_points.swap(i, j);
        }
        let jitter = (next_rand(&mut rng) % 1000) as f32 / 1000.0; // [0, 1)
        self.speed *= 0.9 + 0.2 * jitter;
    }

    pub fn distance_to(&self, pos: (f32, f32)) -> f32 {
        let dx = pos.0 - self.position.0;
        let dy = pos.1 - self.position.1;
        dx.hypot(dy)
    }

    fn transition(&mut self, next: EnemyState) {
        self.state = next;
        self.state_time = 0.0;
    }

    /// One headless step: advance `dt` seconds, evaluate rows in order,
    /// transition if a row fires, then act in the (possibly new) state.
    ///
    /// Returns the intents for this step. The caller applies movement
    /// (via physics) and combat; this crate only decides.
    pub fn step(&mut self, dt: f32, ctx: &AiContext) -> Vec<AiIntent> {
        if dt > 0.0 {
            self.state_time += dt;
        }
        // Evaluate rows for the current state, in list order.
        for row in &self.rows {
            if row.state == self.state && row.condition.holds(self, ctx) {
                self.transition(row.next_state);
                break; // first match wins — row order is priority
            }
        }
        match self.state {
            EnemyState::Patrol => vec![self.patrol_intent(dt)],
            EnemyState::Chase => vec![AiIntent::MoveTo {
                x: ctx.player_pos.0,
                y: ctx.player_pos.1,
                speed: self.speed,
            }],
            EnemyState::Attack => {
                if self.distance_to(ctx.player_pos) <= self.attack_range {
                    vec![AiIntent::Attack {
                        target_id: ctx.player_id.clone(),
                        damage: self.damage,
                    }]
                } else {
                    // Out of reach: close the distance instead of swinging
                    // at thin air.
                    vec![AiIntent::MoveTo {
                        x: ctx.player_pos.0,
                        y: ctx.player_pos.1,
                        speed: self.speed,
                    }]
                }
            }
            EnemyState::Flee => vec![AiIntent::FleeFrom {
                x: ctx.player_pos.0,
                y: ctx.player_pos.1,
                speed: self.speed,
            }],
            EnemyState::Idle => vec![AiIntent::Wait],
        }
    }

    /// Patrol movement for this step. Walks toward the current waypoint;
    /// when close enough (within one step's travel), advances to the next
    /// waypoint (wrapping) and heads there. No waypoints means Wait.
    fn patrol_intent(&mut self, dt: f32) -> AiIntent {
        if self.patrol_points.is_empty() {
            return AiIntent::Wait;
        }
        let target = self.patrol_points[self.patrol_index % self.patrol_points.len()];
        let dist = self.distance_to(target);
        if dist <= self.speed * dt.max(0.0) + 0.001 {
            // Reached this waypoint: advance and aim at the next one.
            self.patrol_index =
                (self.patrol_index % self.patrol_points.len() + 1) % self.patrol_points.len();
            let next = self.patrol_points[self.patrol_index];
            return AiIntent::MoveTo {
                x: next.0,
                y: next.1,
                speed: self.speed,
            };
        }
        AiIntent::MoveTo {
            x: target.0,
            y: target.1,
            speed: self.speed,
        }
    }

    pub fn to_json(&self) -> Result<String, EnemyAiError> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    pub fn from_json(json: &str) -> Result<Self, EnemyAiError> {
        Ok(serde_json::from_str(json)?)
    }
}

/// Deterministic xorshift64* step — the crate's one seeded-RNG
/// primitive (no `rand` dependency), shared with the playtester's
/// own xorshift (different salts, so the two jitters are
/// independent).
fn next_rand(state: &mut u64) -> u64 {
    let mut x = *state;
    if x == 0 {
        x = 0x9E37_79B9_7F4A_7C15;
    }
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    let out = x.wrapping_mul(0x2545_F491_4F6C_DD1D);
    *state = x;
    out
}

/// A small registry of enemies, for the game loop to step in bulk.
#[derive(Debug, Clone, Default, Serialize)]
pub struct EnemyRegistry {
    pub enemies: Vec<Enemy>,
}

impl<'de> Deserialize<'de> for EnemyRegistry {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct EnemyRegistryData {
            enemies: Vec<Enemy>,
        }

        let data = EnemyRegistryData::deserialize(deserializer)?;
        let mut ids = HashSet::with_capacity(data.enemies.len());
        for enemy in &data.enemies {
            if !ids.insert(enemy.id.as_str()) {
                return Err(serde::de::Error::custom(format!(
                    "duplicate enemy id '{}'",
                    enemy.id
                )));
            }
        }
        Ok(Self {
            enemies: data.enemies,
        })
    }
}

impl EnemyRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, enemy: Enemy) -> Result<(), EnemyAiError> {
        if self.enemies.iter().any(|e| e.id == enemy.id) {
            return Err(EnemyAiError::DuplicateEnemy(enemy.id));
        }
        self.enemies.push(enemy);
        Ok(())
    }

    /// Step every enemy and return `(enemy_id, intents)` pairs in
    /// registry order.
    pub fn step_all(&mut self, dt: f32, ctx: &AiContext) -> Vec<(String, Vec<AiIntent>)> {
        self.enemies
            .iter_mut()
            .map(|e| {
                let intents = e.step(dt, ctx);
                (e.id.clone(), intents)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A guard with the classic four rows: patrol→chase on sight,
    /// chase→attack in range, attack→chase when the player escapes,
    /// any-state flee handled per-state below.
    fn guard() -> Enemy {
        let mut e = Enemy::new("guard-1", (0.0, 0.0));
        e.patrol_points = vec![(0.0, 0.0), (10.0, 0.0)];
        e.rows = vec![
            AiRow::new(
                EnemyState::Patrol,
                Condition::PlayerInRange { range: 5.0 },
                EnemyState::Chase,
            ),
            AiRow::new(
                EnemyState::Chase,
                Condition::PlayerInRange { range: 1.5 },
                EnemyState::Attack,
            ),
            AiRow::new(
                EnemyState::Attack,
                Condition::PlayerOutOfRange { range: 1.5 },
                EnemyState::Chase,
            ),
            AiRow::new(
                EnemyState::Chase,
                Condition::HealthBelow { fraction: 0.25 },
                EnemyState::Flee,
            ),
            AiRow::new(
                EnemyState::Attack,
                Condition::HealthBelow { fraction: 0.25 },
                EnemyState::Flee,
            ),
        ];
        e
    }

    #[test]
    fn patrol_to_chase_on_player_in_range() {
        let mut e = guard();
        // Player far away: patrols toward the first waypoint.
        let far = AiContext::new("player", (100.0, 0.0));
        let intents = e.step(0.1, &far);
        assert_eq!(e.state, EnemyState::Patrol);
        assert!(matches!(intents[0], AiIntent::MoveTo { .. }));
        // Player steps inside 5 units: chase.
        let near = AiContext::new("player", (3.0, 0.0));
        let intents = e.step(0.1, &near);
        assert_eq!(e.state, EnemyState::Chase);
        assert_eq!(
            intents,
            vec![AiIntent::MoveTo {
                x: 3.0,
                y: 0.0,
                speed: 3.0
            }]
        );
    }

    #[test]
    fn large_finite_distance_satisfies_range_condition() {
        let mut e = Enemy::new("large-coordinates", (0.0, 0.0));
        e.state = EnemyState::Patrol;
        e.rows = vec![AiRow::new(
            EnemyState::Patrol,
            Condition::PlayerInRange { range: 3.0e20 },
            EnemyState::Chase,
        )];
        let ctx = AiContext::new("player", (2.0e20, 0.0));

        assert_eq!(e.distance_to(ctx.player_pos), 2.0e20);
        e.step(0.1, &ctx);
        assert_eq!(e.state, EnemyState::Chase);
    }

    #[test]
    fn chase_to_attack_in_range_then_back() {
        let mut e = guard();
        e.state = EnemyState::Chase;
        // Player at 1.0 units: inside attack range 1.5 -> Attack + intent.
        let ctx = AiContext::new("player", (1.0, 0.0));
        let intents = e.step(0.1, &ctx);
        assert_eq!(e.state, EnemyState::Attack);
        assert_eq!(
            intents,
            vec![AiIntent::Attack {
                target_id: "player".into(),
                damage: 10.0
            }]
        );
        // Player flees to 10 units: back to Chase, moving toward them.
        let ctx = AiContext::new("player", (10.0, 0.0));
        let intents = e.step(0.1, &ctx);
        assert_eq!(e.state, EnemyState::Chase);
        assert!(matches!(intents[0], AiIntent::MoveTo { .. }));
    }

    #[test]
    fn chase_to_flee_on_health_below() {
        let mut e = guard();
        e.state = EnemyState::Chase;
        e.health = 20.0; // 20% of 100, below the 0.25 threshold
        let ctx = AiContext::new("player", (3.0, 0.0));
        let intents = e.step(0.1, &ctx);
        assert_eq!(e.state, EnemyState::Flee);
        assert_eq!(
            intents,
            vec![AiIntent::FleeFrom {
                x: 3.0,
                y: 0.0,
                speed: 3.0
            }]
        );
        // Health exactly at the threshold does NOT flee (strictly below).
        let mut e2 = guard();
        e2.state = EnemyState::Chase;
        e2.health = 25.0;
        let intents = e2.step(0.1, &ctx);
        assert_eq!(e2.state, EnemyState::Chase);
        assert!(matches!(intents[0], AiIntent::MoveTo { .. }));
    }

    #[test]
    fn attack_emits_intents_only_in_range() {
        let mut e = guard();
        e.state = EnemyState::Attack;
        e.rows = vec![]; // no transitions: stay in Attack whatever happens
                         // Player 1.0 away (inside 1.5): attack fires.
        let close = AiContext::new("player", (1.0, 0.0));
        assert_eq!(
            e.step(0.1, &close),
            vec![AiIntent::Attack {
                target_id: "player".into(),
                damage: 10.0
            }]
        );
        // Player 5.0 away (outside 1.5): no attack, move toward them.
        let far = AiContext::new("player", (5.0, 0.0));
        let intents = e.step(0.1, &far);
        assert!(
            !intents.iter().any(|i| matches!(i, AiIntent::Attack { .. })),
            "no attack out of range: {intents:?}"
        );
        assert_eq!(
            intents,
            vec![AiIntent::MoveTo {
                x: 5.0,
                y: 0.0,
                speed: 3.0
            }]
        );
        // Exactly at the boundary counts as in range.
        let edge = AiContext::new("player", (1.5, 0.0));
        assert!(e
            .step(0.1, &edge)
            .iter()
            .any(|i| matches!(i, AiIntent::Attack { .. })));
    }

    #[test]
    fn row_order_decides_priority() {
        // Two rows both fire from Chase: flee (health) listed FIRST must
        // win over attack (in range), even though both conditions hold.
        let mut e = Enemy::new("g", (0.0, 0.0));
        e.state = EnemyState::Chase;
        e.health = 10.0;
        e.rows = vec![
            AiRow::new(
                EnemyState::Chase,
                Condition::HealthBelow { fraction: 0.25 },
                EnemyState::Flee,
            ),
            AiRow::new(
                EnemyState::Chase,
                Condition::PlayerInRange { range: 5.0 },
                EnemyState::Attack,
            ),
        ];
        let ctx = AiContext::new("player", (1.0, 0.0));
        e.step(0.1, &ctx);
        assert_eq!(e.state, EnemyState::Flee, "first matching row must win");

        // Same rows, reversed order: attack wins instead.
        let mut e2 = Enemy::new("g", (0.0, 0.0));
        e2.state = EnemyState::Chase;
        e2.health = 10.0;
        e2.rows = vec![
            AiRow::new(
                EnemyState::Chase,
                Condition::PlayerInRange { range: 5.0 },
                EnemyState::Attack,
            ),
            AiRow::new(
                EnemyState::Chase,
                Condition::HealthBelow { fraction: 0.25 },
                EnemyState::Flee,
            ),
        ];
        e2.step(0.1, &ctx);
        assert_eq!(
            e2.state,
            EnemyState::Attack,
            "reversed row order must reverse priority"
        );
    }

    #[test]
    fn timer_condition_fires_after_state_time() {
        let mut e = Enemy::new("sentry", (0.0, 0.0));
        e.state = EnemyState::Idle;
        e.rows = vec![AiRow::new(
            EnemyState::Idle,
            Condition::TimerElapsed { seconds: 2.0 },
            EnemyState::Patrol,
        )];
        let ctx = AiContext::new("player", (100.0, 0.0));
        e.step(1.0, &ctx);
        assert_eq!(e.state, EnemyState::Idle, "1s < 2s timer");
        e.step(1.0, &ctx);
        assert_eq!(e.state, EnemyState::Patrol, "2s elapsed");
        assert_eq!(e.state_time, 0.0, "transition resets the state timer");
    }

    #[test]
    fn timer_self_transition_resets_state_time() {
        let mut e = Enemy::new("sentry", (0.0, 0.0));
        e.state = EnemyState::Idle;
        e.state_time = 0.8;
        e.rows = vec![AiRow::new(
            EnemyState::Idle,
            Condition::TimerElapsed { seconds: 1.0 },
            EnemyState::Idle,
        )];
        let ctx = AiContext::new("player", (100.0, 0.0));

        e.step(0.3, &ctx);

        assert_eq!(e.state, EnemyState::Idle);
        assert_eq!(e.state_time, 0.0, "self-transition resets the timer");

        e.step(0.5, &ctx);

        assert_eq!(e.state, EnemyState::Idle);
        assert_eq!(e.state_time, 0.5, "timer accumulates after the reset");
    }

    #[test]
    fn flag_condition_gates_transition() {
        let mut e = Enemy::new("boss", (0.0, 0.0));
        e.state = EnemyState::Idle;
        e.rows = vec![AiRow::new(
            EnemyState::Idle,
            Condition::FlagSet {
                flag: "gate_open".into(),
                value: None,
            },
            EnemyState::Patrol,
        )];
        let mut ctx = AiContext::new("player", (100.0, 0.0));
        e.step(0.1, &ctx);
        assert_eq!(e.state, EnemyState::Idle, "flag not set");
        ctx.flags.insert("gate_open".into(), "yes".into());
        e.step(0.1, &ctx);
        assert_eq!(e.state, EnemyState::Patrol, "flag set");
    }

    #[test]
    fn patrol_advances_through_waypoints() {
        let mut e = Enemy::new("walker", (0.0, 0.0));
        e.patrol_points = vec![(0.0, 0.0), (6.0, 0.0), (6.0, 6.0)];
        e.speed = 3.0;
        let ctx = AiContext::new("player", (100.0, 0.0));
        // Starts ON waypoint 0: immediately advances to waypoint 1.
        let intents = e.step(0.1, &ctx);
        assert_eq!(e.patrol_index, 1);
        assert_eq!(
            intents,
            vec![AiIntent::MoveTo {
                x: 6.0,
                y: 0.0,
                speed: 3.0
            }]
        );
        // No waypoints at all: Wait.
        let mut e2 = Enemy::new("stuck", (0.0, 0.0));
        assert_eq!(e2.step(0.1, &ctx), vec![AiIntent::Wait]);
    }

    #[test]
    fn maximum_patrol_index_advances_without_overflow() {
        let json = format!(
            r#"{{"id":"walker","state":"Patrol","health":100.0,"max_health":100.0,"position":[4.0,0.0],"patrol_points":[[2.0,0.0],[4.0,0.0]],"patrol_index":{},"state_time":0.0,"speed":3.0,"attack_range":1.5,"damage":10.0,"rows":[]}}"#,
            usize::MAX
        );
        let mut e = Enemy::from_json(&json).unwrap();
        let ctx = AiContext::new("player", (100.0, 0.0));

        e.step(0.1, &ctx);

        assert_eq!(e.patrol_index, 0);
    }

    #[test]
    fn idle_waits_and_registry_steps_all() {
        let mut reg = EnemyRegistry::new();
        let mut a = Enemy::new("a", (0.0, 0.0));
        a.state = EnemyState::Idle;
        let mut b = Enemy::new("b", (5.0, 5.0));
        b.patrol_points = vec![(5.0, 5.0), (9.0, 9.0)];
        reg.add(a).unwrap();
        reg.add(b).unwrap();
        assert!(matches!(
            reg.add(Enemy::new("a", (0.0, 0.0))),
            Err(EnemyAiError::DuplicateEnemy(_))
        ));
        let ctx = AiContext::new("player", (100.0, 0.0));
        let out = reg.step_all(0.1, &ctx);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], ("a".to_string(), vec![AiIntent::Wait]));
        assert!(matches!(out[1].1[0], AiIntent::MoveTo { .. }));
    }

    #[test]
    fn serde_round_trip() {
        let e = guard();
        let back = Enemy::from_json(&e.to_json().unwrap()).unwrap();
        assert_eq!(e, back);
    }

    #[test]
    fn registry_deserialization_rejects_duplicate_enemy_ids() {
        let registry = EnemyRegistry {
            enemies: vec![
                Enemy::new("duplicate", (0.0, 0.0)),
                Enemy::new("duplicate", (1.0, 0.0)),
            ],
        };
        let serialized = serde_json::to_string(&registry).unwrap();
        assert!(serde_json::from_str::<EnemyRegistry>(&serialized).is_err());
    }

    #[test]
    fn seed_variation_shuffles_patrol_and_jitters_speed() {
        let base = || {
            let mut e = Enemy::new("walker", (0.0, 0.0));
            e.patrol_points = vec![(0.0, 0.0), (6.0, 0.0), (6.0, 6.0), (0.0, 6.0), (3.0, 3.0)];
            e
        };
        // Same seed → same route and speed (reproducible).
        let mut a = base();
        a.apply_seed_variation(7);
        let mut b = base();
        b.apply_seed_variation(7);
        assert_eq!(a.patrol_points, b.patrol_points);
        assert_eq!(a.speed, b.speed);
        // Speed stays within ±10% of 3.0, and health / damage /
        // attack range are untouched — only movement varies.
        assert!((2.7..=3.3).contains(&a.speed), "speed {}", a.speed);
        assert_eq!(a.health, 100.0);
        assert_eq!(a.damage, 10.0);
        assert_eq!(a.attack_range, 1.5);
        // Different seeds vary: across 10 seeds, neither the route
        // nor the speed is the same every time.
        let mut routes = std::collections::HashSet::new();
        let mut speeds = std::collections::HashSet::new();
        for seed in 1..=10u64 {
            let mut e = base();
            e.apply_seed_variation(seed);
            // f32 has no Hash: compare bit patterns instead.
            routes.insert(
                e.patrol_points
                    .iter()
                    .map(|p| (p.0.to_bits(), p.1.to_bits()))
                    .collect::<Vec<_>>(),
            );
            speeds.insert(e.speed.to_bits());
        }
        assert!(routes.len() >= 5, "10 seeds must vary the route");
        assert!(speeds.len() >= 5, "10 seeds must vary the speed");
    }

    #[test]
    fn seed_zero_leaves_the_enemy_untouched() {
        let mut e = Enemy::new("walker", (0.0, 0.0));
        e.patrol_points = vec![(0.0, 0.0), (6.0, 0.0)];
        e.apply_seed_variation(0);
        assert_eq!(e.patrol_points, vec![(0.0, 0.0), (6.0, 0.0)]);
        assert_eq!(e.speed, 3.0);
        // No patrol points at all: no panic, speed still jitters.
        let mut e2 = Enemy::new("sentry", (0.0, 0.0));
        e2.apply_seed_variation(3);
        assert!((2.7..=3.3).contains(&e2.speed));
    }
}
