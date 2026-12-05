//! Enemy AI panel (Round 3, item 25).
//!
//! Enemy AI as dropdown rows — patrol, chase, attack, flee;
//! states + conditions as rows, no behavior trees, no node graph
//! (see the `enemy-ai` crate). This panel is the editor UI over
//! an [`enemy_ai::EnemyRegistry`]:
//!
//! - enemy rows (id, current state, health),
//! - state dropdown for the selected enemy (Patrol / Chase /
//!   Attack / Flee / Idle),
//! - AI rows per enemy: "when in `state`, if `condition`, go to
//!   `next_state`" — condition dropdown + next-state dropdown +
//!   add / remove row,
//! - a demo step button that runs the registry one step against a
//!   player at the origin and reports the intents (the game loop
//!   applies movement / combat from intents via physics — this
//!   crate only decides, and so does this panel).
//!
//! ## Shell insertion (coordinator)
//!
//! ```rust,ignore
//! // crates/editor/src/state.rs — field on EditorState:
//! pub enemy_ai_panel: crate::panels::enemy_ai::EnemyAiPanelState,
//! // EditorState::new — init:
//! enemy_ai_panel: crate::panels::enemy_ai::EnemyAiPanelState::default(),
//! // crates/editor/src/shell.rs — render_right, below the scripts
//! // panel:
//! .child(crate::panels::enemy_ai::render_enemy_ai_panel(cx, &self.editor.enemy_ai_panel))
//! // Game loop (app): step the registry with the real player
//! // position — the panel's registry is the same one:
//! //   let ctx = enemy_ai::AiContext::new("player", (x, y));
//! //   let intents = self.editor.enemy_ai_panel.step_all(0.016, &ctx);
//! ```

use crate::panels::{Panel, PanelAction, PanelRow};
#[cfg(feature = "gpui")]
use crate::panels::render_panel;
use enemy_ai::{AiContext, AiIntent, AiRow, Condition, Enemy, EnemyRegistry, EnemyState};
use std::cell::RefCell;
use std::rc::Rc;

#[cfg(feature = "gpui")]
use gpui::{Context, Div, Stateful};
#[cfg(feature = "gpui")]
use crate::shell::EditorView;

fn state_label(state: EnemyState) -> &'static str {
    match state {
        EnemyState::Patrol => "Patrol",
        EnemyState::Chase => "Chase",
        EnemyState::Attack => "Attack",
        EnemyState::Flee => "Flee",
        EnemyState::Idle => "Idle",
    }
}

fn cycle_state(state: EnemyState) -> EnemyState {
    match state {
        EnemyState::Patrol => EnemyState::Chase,
        EnemyState::Chase => EnemyState::Attack,
        EnemyState::Attack => EnemyState::Flee,
        EnemyState::Flee => EnemyState::Idle,
        EnemyState::Idle => EnemyState::Patrol,
    }
}

/// Human-readable label for a transition condition.
pub fn condition_label(condition: &Condition) -> String {
    match condition {
        Condition::PlayerInRange { range } => format!("player within {range}"),
        Condition::PlayerOutOfRange { range } => format!("player beyond {range}"),
        Condition::HealthBelow { fraction } => {
            format!("health below {}%", (fraction * 100.0) as u32)
        }
        Condition::TimerElapsed { seconds } => format!("{seconds}s in this state"),
        Condition::FlagSet { flag, value } => match value {
            Some(v) => format!("flag {flag} = {v}"),
            None => format!("flag {flag} is set"),
        },
    }
}

/// The condition templates the "new row" dropdown cycles through.
pub fn condition_templates() -> Vec<Condition> {
    vec![
        Condition::PlayerInRange { range: 8.0 },
        Condition::PlayerOutOfRange { range: 12.0 },
        Condition::HealthBelow { fraction: 0.3 },
        Condition::TimerElapsed { seconds: 3.0 },
        Condition::FlagSet {
            flag: String::new(),
            value: None,
        },
    ]
}

fn intent_label(intent: &AiIntent) -> String {
    match intent {
        AiIntent::MoveTo { x, y, speed } => format!("move to ({x:.1}, {y:.1}) at {speed}"),
        AiIntent::FleeFrom { x, y, speed } => format!("flee from ({x:.1}, {y:.1}) at {speed}"),
        AiIntent::Attack { target_id, damage } => format!("attack {target_id} for {damage}"),
        AiIntent::Wait => "wait".into(),
    }
}

#[derive(Debug)]
struct Inner {
    registry: EnemyRegistry,
    selected: Option<String>,
    /// Condition template for the "new row" dropdown.
    new_condition: usize,
    /// Next state for the "new row" dropdown.
    new_next_state: EnemyState,
    next_enemy: u32,
    status: String,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            registry: EnemyRegistry::new(),
            selected: None,
            new_condition: 0,
            new_next_state: EnemyState::Chase,
            next_enemy: 1,
            status: "No enemies yet — add one below.".into(),
        }
    }
}

/// The Enemy AI panel's state. The shell owns one of these inside
/// [`crate::state::EditorState`] (`enemy_ai_panel`).
#[derive(Debug, Clone, Default)]
pub struct EnemyAiPanelState {
    inner: Rc<RefCell<Inner>>,
}

impl EnemyAiPanelState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the registry (e.g. on project load).
    pub fn set_registry(&self, registry: EnemyRegistry) {
        let mut inner = self.inner.borrow_mut();
        inner.registry = registry;
        inner.selected = None;
        inner.status = format!("{} enem(ies) loaded.", inner.registry.enemies.len());
    }

    /// The registry (for project save / the game loop).
    pub fn registry(&self) -> EnemyRegistry {
        self.inner.borrow().registry.clone()
    }

    /// Status line (last action / error).
    pub fn status_line(&self) -> String {
        self.inner.borrow().status.clone()
    }

    /// Add an enemy at a position (default state Patrol, 100 HP).
    pub fn add_enemy(&self, position: (f32, f32)) -> String {
        let mut inner = self.inner.borrow_mut();
        let id = format!("enemy-{}", inner.next_enemy);
        inner.next_enemy += 1;
        let mut enemy = Enemy::new(&id, position);
        // Starter rows: patrol until the player comes close, then
        // chase; flee when badly hurt.
        enemy.rows.push(AiRow::new(
            EnemyState::Patrol,
            Condition::PlayerInRange { range: 8.0 },
            EnemyState::Chase,
        ));
        enemy.rows.push(AiRow::new(
            EnemyState::Chase,
            Condition::PlayerOutOfRange { range: 12.0 },
            EnemyState::Patrol,
        ));
        enemy.rows.push(AiRow::new(
            EnemyState::Chase,
            Condition::HealthBelow { fraction: 0.3 },
            EnemyState::Flee,
        ));
        match inner.registry.add(enemy) {
            Ok(()) => {
                inner.selected = Some(id.clone());
                inner.status = format!("Added {id} (Patrol, 100 HP, 3 starter rows).");
            }
            Err(e) => inner.status = format!("Could not add enemy: {e}"),
        }
        id
    }

    /// Step every enemy once (the game loop calls this with the
    /// real player context; the panel's demo button uses the
    /// player at the origin). Returns `(enemy_id, intents)` pairs.
    pub fn step_all(&self, dt: f32, ctx: &AiContext) -> Vec<(String, Vec<AiIntent>)> {
        self.inner.borrow_mut().registry.step_all(dt, ctx)
    }

    /// Add an AI row to the selected enemy (state = its current
    /// state, condition + next state from the panel's dropdowns).
    pub fn add_row_to_selected(&self) {
        // Read the dropdown values first — the enemy borrow below
        // holds `&mut inner.registry`.
        let Some((id, condition, next_state)) = ({
            let inner = self.inner.borrow();
            inner.selected.clone().map(|id| {
                let condition = condition_templates()
                    [inner.new_condition % condition_templates().len()]
                .clone();
                (id, condition, inner.new_next_state)
            })
        }) else {
            self.inner.borrow_mut().status = "Select an enemy first.".into();
            return;
        };
        let mut inner = self.inner.borrow_mut();
        let Some(enemy) = inner.registry.enemies.iter_mut().find(|e| e.id == id) else {
            inner.status = format!("Enemy '{id}' is gone.");
            return;
        };
        let row = AiRow::new(enemy.state, condition, next_state);
        enemy.rows.push(row);
        inner.status = format!("Added a row to {id} ({} row(s) now).", enemy.rows.len());
    }

    /// Remove the last AI row from the selected enemy.
    pub fn remove_last_row(&self) {
        let mut inner = self.inner.borrow_mut();
        let Some(id) = inner.selected.clone() else {
            inner.status = "Select an enemy first.".into();
            return;
        };
        let Some(enemy) = inner.registry.enemies.iter_mut().find(|e| e.id == id) else {
            inner.status = format!("Enemy '{id}' is gone.");
            return;
        };
        match enemy.rows.pop() {
            Some(_) => {
                inner.status = format!("Removed a row from {id} ({} left).", enemy.rows.len())
            }
            None => inner.status = format!("{id} has no rows to remove."),
        }
    }
}

impl Panel for EnemyAiPanelState {
    fn title(&self) -> String {
        "Enemy AI — patrol / chase / attack / flee".into()
    }

    fn rows(&self) -> Vec<PanelRow> {
        let inner = self.inner.borrow();
        let mut rows = vec![PanelRow::Text(inner.status.clone())];
        if inner.registry.enemies.is_empty() {
            rows.push(PanelRow::Text("No enemies yet — add one below.".into()));
        }
        for enemy in &inner.registry.enemies {
            rows.push(PanelRow::Select {
                id: format!("enemy:{}", enemy.id),
                label: format!(
                    "{} · {} · HP {:.0}/{:.0} · speed {:.1} · attack {:.0} within {:.1}",
                    enemy.id,
                    state_label(enemy.state),
                    enemy.health,
                    enemy.max_health,
                    enemy.speed,
                    enemy.damage,
                    enemy.attack_range
                ),
                selected: inner.selected.as_deref() == Some(enemy.id.as_str()),
            });
            if inner.selected.as_deref() == Some(enemy.id.as_str()) {
                for (index, row) in enemy.rows.iter().enumerate() {
                    rows.push(PanelRow::Text(format!(
                        "  Row {}: when {}, if {}, → {}",
                        index + 1,
                        state_label(row.state),
                        condition_label(&row.condition),
                        state_label(row.next_state)
                    )));
                }
                if enemy.rows.is_empty() {
                    rows.push(PanelRow::Text("  (no AI rows — this enemy never changes state)".into()));
                }
            }
        }
        if let Some(enemy) = inner
            .selected
            .as_ref()
            .and_then(|id| inner.registry.enemies.iter().find(|e| &e.id == id))
        {
            rows.push(PanelRow::Dropdown {
                id: "state".into(),
                label: format!("{} state", enemy.id),
                current: state_label(enemy.state).into(),
            });
            rows.push(PanelRow::Dropdown {
                id: "new-condition".into(),
                label: "New row: if".into(),
                current: condition_label(
                    &condition_templates()[inner.new_condition % condition_templates().len()],
                ),
            });
            rows.push(PanelRow::Dropdown {
                id: "new-next-state".into(),
                label: "New row: then go to".into(),
                current: state_label(inner.new_next_state).into(),
            });
            rows.push(PanelRow::Button {
                id: "add-row".into(),
                label: "Add AI row".into(),
            });
            rows.push(PanelRow::Button {
                id: "remove-row".into(),
                label: "Remove last AI row".into(),
            });
        }
        rows.push(PanelRow::Button {
            id: "add-enemy".into(),
            label: "Add enemy".into(),
        });
        rows.push(PanelRow::Button {
            id: "step-demo".into(),
            label: "Step AI once (demo: player at origin)".into(),
        });
        rows
    }

    fn apply(&self, action: PanelAction) {
        match action {
            PanelAction::Select(id) => {
                if let Some(enemy_id) = id.strip_prefix("enemy:") {
                    self.inner.borrow_mut().selected = Some(enemy_id.to_string());
                }
            }
            PanelAction::Cycle(id) => match id.as_str() {
                "state" => {
                    let mut inner = self.inner.borrow_mut();
                    if let Some(selected) = inner.selected.clone() {
                        if let Some(enemy) =
                            inner.registry.enemies.iter_mut().find(|e| e.id == selected)
                        {
                            enemy.state = cycle_state(enemy.state);
                            enemy.state_time = 0.0;
                        }
                    }
                }
                "new-condition" => {
                    let mut inner = self.inner.borrow_mut();
                    inner.new_condition =
                        (inner.new_condition + 1) % condition_templates().len();
                }
                "new-next-state" => {
                    let mut inner = self.inner.borrow_mut();
                    inner.new_next_state = cycle_state(inner.new_next_state);
                }
                _ => {}
            },
            PanelAction::Press(id) => match id.as_str() {
                "add-enemy" => {
                    self.add_enemy((0.0, 0.0));
                }
                "add-row" => self.add_row_to_selected(),
                "remove-row" => self.remove_last_row(),
                "step-demo" => {
                    let ctx = AiContext::new("player", (0.0, 0.0));
                    let outcomes = self.step_all(0.5, &ctx);
                    let mut inner = self.inner.borrow_mut();
                    if outcomes.is_empty() {
                        inner.status = "No enemies to step.".into();
                    } else {
                        let parts: Vec<String> = outcomes
                            .iter()
                            .map(|(id, intents)| {
                                let labels: Vec<String> =
                                    intents.iter().map(intent_label).collect();
                                format!("{id}: {}", labels.join(", "))
                            })
                            .collect();
                        inner.status = format!("Stepped 0.5s — {}.", parts.join(" · "));
                    }
                }
                _ => {}
            },
            // No checkbox rows on this panel — toggles are ignored.
            PanelAction::Toggle(_) => {}
            PanelAction::SetText { .. } => {}
        }
    }
}

/// Render the Enemy AI panel (GPUI desktop shell). See the module
/// docs for the shell insertion lines.
#[cfg(feature = "gpui")]
pub fn render_enemy_ai_panel(cx: &mut Context<EditorView>, panel: &EnemyAiPanelState) -> Stateful<Div> {
    render_panel(cx, "enemy-ai", panel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enemy_rows_list_states_and_health() {
        let panel = EnemyAiPanelState::new();
        panel.add_enemy((10.0, 5.0));
        let rows = panel.rows();
        assert!(rows.iter().any(|r| matches!(r, PanelRow::Select { label, .. } if label.contains("enemy-1 · Patrol · HP 100/100"))));
        assert!(rows.iter().any(|r| matches!(r, PanelRow::Text(t) if t.contains("when Patrol, if player within 8, → Chase"))));
    }

    #[test]
    fn state_dropdown_cycles_the_selected_enemy() {
        let panel = EnemyAiPanelState::new();
        panel.add_enemy((0.0, 0.0));
        panel.apply(PanelAction::Cycle("state".into()));
        assert_eq!(panel.registry().enemies[0].state, EnemyState::Chase);
        panel.apply(PanelAction::Cycle("state".into()));
        assert_eq!(panel.registry().enemies[0].state, EnemyState::Attack);
    }

    #[test]
    fn add_and_remove_rows() {
        let panel = EnemyAiPanelState::new();
        panel.add_enemy((0.0, 0.0));
        assert_eq!(panel.registry().enemies[0].rows.len(), 3);
        panel.apply(PanelAction::Press("add-row".into()));
        assert_eq!(panel.registry().enemies[0].rows.len(), 4);
        panel.apply(PanelAction::Press("remove-row".into()));
        assert_eq!(panel.registry().enemies[0].rows.len(), 3);
    }

    #[test]
    fn demo_step_moves_a_patrolling_enemy_toward_the_player() {
        let panel = EnemyAiPanelState::new();
        panel.add_enemy((10.0, 0.0));
        // Player at origin is 10 away — out of the 8-unit chase
        // range, so the enemy patrols (no patrol points: waits).
        panel.apply(PanelAction::Press("step-demo".into()));
        assert!(panel.status_line().contains("wait") || panel.status_line().contains("move"));
        // Move the enemy next to the player: the chase row fires.
        {
            let mut inner = panel.inner.borrow_mut();
            inner.registry.enemies[0].position = (2.0, 0.0);
        }
        panel.apply(PanelAction::Press("step-demo".into()));
        assert_eq!(panel.registry().enemies[0].state, EnemyState::Chase);
        assert!(panel.status_line().contains("move to"));
    }

    #[test]
    fn flee_row_fires_at_low_health() {
        let panel = EnemyAiPanelState::new();
        panel.add_enemy((2.0, 0.0));
        {
            let mut inner = panel.inner.borrow_mut();
            let enemy = &mut inner.registry.enemies[0];
            enemy.state = EnemyState::Chase;
            enemy.health = 20.0;
        }
        panel.apply(PanelAction::Press("step-demo".into()));
        assert_eq!(panel.registry().enemies[0].state, EnemyState::Flee);
    }

    #[test]
    fn condition_labels_cover_every_condition() {
        assert!(condition_label(&Condition::PlayerInRange { range: 8.0 }).contains("within 8"));
        assert!(condition_label(&Condition::HealthBelow { fraction: 0.25 }).contains("25%"));
        assert!(condition_label(&Condition::TimerElapsed { seconds: 3.0 }).contains("3s"));
        assert!(condition_label(&Condition::FlagSet { flag: "door".into(), value: None }).contains("door"));
    }
}
