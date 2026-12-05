//! Dialogue + quests panel (Round 2, item 13).
//!
//! Dialogue + quest system, dropdown-style (see the `dialogue`
//! crate): NPC dialogue trees, quests, flags, rewards as dropdown
//! rows. This panel is the editor UI over:
//!
//! - `dialogue::DialogueTree` + `DialogueSession` — the tree list,
//!   the current node (speaker + line), the available choices as a
//!   dropdown, "Say choice" advancing the session (conditions
//!   hide unavailable choices; effects set flags / grant rewards);
//! - `dialogue::QuestLog` + `QuestState` — the quest list with
//!   status, the objective checklist, rewards, start / turn-in;
//! - `quest_runner::Quest` (the guided first-game quest) — its
//!   steps + checks as rows, with a Run button.
//!
//! ## Guided-quest run needs a runner on the live scene
//!
//! Running a `quest-runner` quest needs a [`quest_runner::QuestRunner`]
//! whose `SharedState` mirrors the editor scene — the same scene
//! sync the chat's in-process MCP server already does. The panel
//! owns the quest data and the last [`quest_runner::QuestReport`];
//! its Run button records a request and
//! [`DialogueQuestsPanelState::run_guided_quest`] runs it when the
//! shell hands it a runner (one drain line, see below).
//!
//! ## Shell insertion (coordinator)
//!
//! ```rust,ignore
//! // crates/editor/src/state.rs — field on EditorState:
//! pub dialogue_panel: crate::panels::dialogue_quests::DialogueQuestsPanelState,
//! // EditorState::new — init (guided quest defaults to the
//! // bundled first-game quest when it loads):
//! dialogue_panel: crate::panels::dialogue_quests::DialogueQuestsPanelState::default(),
//! // crates/editor/src/shell.rs — render_right, below the scripts
//! // panel:
//! .child(crate::panels::dialogue_quests::render_dialogue_panel(cx, &self.editor.dialogue_panel))
//! // crates/editor/src/shell.rs — render_right prologue, so the
//! // guided-quest Run button runs against the live scene (the
//! // runner must share the editor scene — same sync as the chat's
//! // in-process MCP server):
//! if self.editor.dialogue_panel.take_guided_run_request() {
//!     let mut runner = quest_runner::QuestRunner::new(shared_state_cloned_from_chat_mcp);
//!     self.editor.dialogue_panel.run_guided_quest(&mut runner);
//! }
//! ```

use crate::panels::{Panel, PanelAction, PanelRow};
#[cfg(feature = "gpui")]
use crate::panels::render_panel;
use dialogue::{
    AdvanceOutcome, DialogueSession, DialogueTree, Quest, QuestLog, QuestState, QuestStatus,
    Reward,
};
use quest_runner::{Quest as RunnerQuest, QuestCheck, QuestReport, QuestRunner};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

#[cfg(feature = "gpui")]
use gpui::{Context, Div, Stateful};
#[cfg(feature = "gpui")]
use crate::shell::EditorView;

fn status_label(status: QuestStatus) -> &'static str {
    match status {
        QuestStatus::NotStarted => "Not started",
        QuestStatus::Active => "Active",
        QuestStatus::Completed => "Completed",
        QuestStatus::TurnedIn => "Turned in",
    }
}

fn reward_label(reward: &Reward) -> String {
    format!("{}× {}", reward.amount, reward.reward_id)
}

/// Human-readable label for a quest-runner step check.
pub fn check_label(check: &QuestCheck) -> String {
    match check {
        QuestCheck::ObjectExists { name } => format!("object '{name}' exists"),
        QuestCheck::ObjectCount { min } => format!("at least {min} object(s) in the scene"),
        QuestCheck::EventExists { when, action } => match action {
            Some(action) => format!("event '{when}' → '{action}' exists"),
            None => format!("event '{when}' exists"),
        },
        QuestCheck::PropertyEquals {
            name,
            property,
            value,
        } => format!("{name}.{property} == {value}"),
        QuestCheck::PlayTestRan { min_tick } => format!("play test ran to tick {min_tick}"),
    }
}

#[derive(Debug)]
struct Inner {
    trees: Vec<DialogueTree>,
    selected_tree: usize,
    session: Option<DialogueSession>,
    /// Choice selected in the "Choice" dropdown.
    selected_choice: Option<String>,
    /// Flags shared by the dialogue session and the quest state.
    flags: HashMap<String, String>,
    quest_log: QuestLog,
    quest_state: QuestState,
    selected_quest: Option<String>,
    guided: Option<RunnerQuest>,
    last_report: Option<QuestReport>,
    guided_run_requested: bool,
    status: String,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            trees: Vec::new(),
            selected_tree: 0,
            session: None,
            selected_choice: None,
            flags: HashMap::new(),
            quest_log: QuestLog::new(),
            quest_state: QuestState::default(),
            selected_quest: None,
            guided: RunnerQuest::first_game().ok(),
            last_report: None,
            guided_run_requested: false,
            status: "No dialogue trees loaded yet.".into(),
        }
    }
}

/// The Dialogue + quests panel's state. The shell owns one of
/// these inside [`crate::state::EditorState`] (`dialogue_panel`).
#[derive(Debug, Clone, Default)]
pub struct DialogueQuestsPanelState {
    inner: Rc<RefCell<Inner>>,
}

impl DialogueQuestsPanelState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the project's dialogue trees (e.g. on project
    /// load). Restarts the session on the first tree.
    pub fn set_trees(&self, trees: Vec<DialogueTree>) {
        let mut inner = self.inner.borrow_mut();
        inner.trees = trees;
        inner.selected_tree = 0;
        inner.session = None;
        inner.selected_choice = None;
        inner.status = if inner.trees.is_empty() {
            "No dialogue trees loaded yet.".into()
        } else {
            format!("{} dialogue tree(s) loaded.", inner.trees.len())
        };
    }

    /// Add a quest to the log (project quests, `dialogue` crate).
    pub fn add_quest(&self, quest: Quest) {
        self.inner.borrow_mut().quest_log.add(quest);
    }

    /// Replace the guided quest (quest-runner data).
    pub fn set_guided_quest(&self, quest: RunnerQuest) {
        let mut inner = self.inner.borrow_mut();
        inner.guided = Some(quest);
        inner.last_report = None;
    }

    /// The last guided-quest run report, if any.
    pub fn last_report(&self) -> Option<QuestReport> {
        self.inner.borrow().last_report.clone()
    }

    /// Status line (last action / error).
    pub fn status_line(&self) -> String {
        self.inner.borrow().status.clone()
    }

    /// Live flags (dialogue session + quest state share these).
    pub fn flags(&self) -> HashMap<String, String> {
        self.inner.borrow().flags.clone()
    }

    /// Take a pending guided-quest run request (set by the Run
    /// button). The shell drains it with a runner on the live
    /// scene — see the module docs.
    pub fn take_guided_run_request(&self) -> bool {
        let mut inner = self.inner.borrow_mut();
        if inner.guided_run_requested {
            inner.guided_run_requested = false;
            true
        } else {
            false
        }
    }

    /// Run the guided quest with a runner and store the report.
    /// Returns false when no guided quest is loaded.
    pub fn run_guided_quest(&self, runner: &mut QuestRunner) -> bool {
        let quest = self.inner.borrow().guided.clone();
        let Some(quest) = quest else {
            self.inner.borrow_mut().status = "No guided quest loaded.".into();
            return false;
        };
        let report = runner.run(&quest);
        let mut inner = self.inner.borrow_mut();
        inner.status = if report.completed {
            format!("Guided quest '{}' complete.", quest.title)
        } else {
            format!(
                "Guided quest '{}' stopped at step '{}'.",
                quest.title,
                report.failed_step.as_deref().unwrap_or("?")
            )
        };
        inner.last_report = Some(report);
        true
    }

    fn selected_tree(&self) -> Option<DialogueTree> {
        let inner = self.inner.borrow();
        inner.trees.get(inner.selected_tree).cloned()
    }

    /// Start (or restart) a live session on the selected tree.
    pub fn start_session(&self) {
        let tree = self.selected_tree();
        let mut inner = self.inner.borrow_mut();
        let Some(tree) = tree else {
            inner.status = "No dialogue tree selected.".into();
            return;
        };
        match DialogueSession::new(&tree, inner.flags.clone()) {
            Ok(session) => {
                inner.status = format!("Talking to {} (tree '{}').", tree.title, tree.id);
                inner.session = Some(session);
                inner.selected_choice = None;
            }
            Err(e) => inner.status = format!("Could not start dialogue: {e}"),
        }
    }

    /// Say the selected choice (or the first available one).
    pub fn say_selected_choice(&self) -> Result<AdvanceOutcome, String> {
        let tree = self.selected_tree().ok_or_else(|| "No dialogue tree.".to_string())?;
        let choice_id = {
            let inner = self.inner.borrow();
            let Some(session) = inner.session.as_ref() else {
                return Err("Start the conversation first.".to_string());
            };
            match &inner.selected_choice {
                Some(id) => id.clone(),
                None => session
                    .available_choices(&tree)
                    .first()
                    .map(|c| c.id.clone())
                    .ok_or_else(|| "No choices available here.".to_string())?,
            }
        };
        let mut inner = self.inner.borrow_mut();
        // Advance inside a scope so the session borrow ends
        // before we write the synced flags back.
        let (outcome, flags) = {
            let session = inner.session.as_mut().unwrap();
            let outcome = session
                .advance(&tree, &choice_id)
                .map_err(|e| e.to_string())?;
            (outcome, session.flags.clone())
        };
        // Sync flags both ways: effects set session flags, and
        // the quest state reads the same map.
        inner.flags = flags.clone();
        inner.quest_state.flags = flags;
        if !outcome.rewards_granted.is_empty() {
            let rewards: Vec<String> =
                outcome.rewards_granted.iter().map(reward_label).collect();
            inner.status = format!("Granted: {}.", rewards.join(", "));
        } else if outcome.ended {
            inner.status = "Conversation ended.".into();
        } else {
            inner.status = format!(
                "Moved to node '{}'.",
                outcome.current_node.as_deref().unwrap_or("?")
            );
        }
        inner.selected_choice = None;
        Ok(outcome)
    }

    /// Start the selected project quest.
    pub fn start_selected_quest(&self) {
        let id = self.inner.borrow().selected_quest.clone();
        let Some(id) = id else {
            self.inner.borrow_mut().status = "Select a quest first.".into();
            return;
        };
        let mut inner = self.inner.borrow_mut();
        match inner.quest_log.start(&id) {
            Ok(()) => inner.status = format!("Quest '{id}' started."),
            Err(e) => inner.status = e.to_string(),
        }
    }

    /// Turn in the selected project quest (must be complete).
    pub fn turn_in_selected_quest(&self) {
        let id = self.inner.borrow().selected_quest.clone();
        let Some(id) = id else {
            self.inner.borrow_mut().status = "Select a quest first.".into();
            return;
        };
        let mut inner = self.inner.borrow_mut();
        match inner.quest_log.turn_in(&id) {
            Ok(rewards) => {
                let labels: Vec<String> = rewards.iter().map(reward_label).collect();
                inner.status = if labels.is_empty() {
                    format!("Quest '{id}' turned in.")
                } else {
                    format!("Quest '{id}' turned in — rewards: {}.", labels.join(", "))
                };
            }
            Err(e) => inner.status = e.to_string(),
        }
    }

    /// Re-check every project quest against the live quest state
    /// (completes quests whose objectives now hold).
    pub fn check_quests(&self) {
        let mut inner = self.inner.borrow_mut();
        let state = inner.quest_state.clone();
        let done = inner.quest_log.check_all(&state);
        if done.is_empty() {
            inner.status = "No quests completed by the current state.".into();
        } else {
            inner.status = format!("Quest(s) completed: {}.", done.join(", "));
        }
    }
}

impl Panel for DialogueQuestsPanelState {
    fn title(&self) -> String {
        "Dialogue + quests".into()
    }

    fn rows(&self) -> Vec<PanelRow> {
        let inner = self.inner.borrow();
        let mut rows = vec![PanelRow::Text(inner.status.clone())];
        rows.push(PanelRow::Header("Dialogue".into()));
        if inner.trees.is_empty() {
            rows.push(PanelRow::Text("No dialogue trees in this project.".into()));
        }
        for (index, tree) in inner.trees.iter().enumerate() {
            rows.push(PanelRow::Select {
                id: format!("tree:{index}"),
                label: format!("{} — {} node(s)", tree.title, tree.nodes.len()),
                selected: inner.selected_tree == index,
            });
        }
        if let Some(tree) = inner.trees.get(inner.selected_tree) {
            if let Some(session) = &inner.session {
                if let Some(node) = tree.node(&session.current_node) {
                    rows.push(PanelRow::Text(format!("{}: {}", node.speaker, node.text)));
                    let available = session.available_choices(tree);
                    if available.is_empty() {
                        rows.push(PanelRow::Text(
                            "(no choices available — conditions hide them all)".into(),
                        ));
                    } else {
                        let current = inner
                            .selected_choice
                            .clone()
                            .unwrap_or_else(|| available[0].id.clone());
                        let label = available
                            .iter()
                            .find(|c| c.id == current)
                            .map(|c| c.label.clone())
                            .unwrap_or_else(|| available[0].label.clone());
                        rows.push(PanelRow::Dropdown {
                            id: "choice".into(),
                            label: "Choice".into(),
                            current: label,
                        });
                        rows.push(PanelRow::Button {
                            id: "say-choice".into(),
                            label: "Say choice".into(),
                        });
                    }
                    if session.ended {
                        rows.push(PanelRow::Text("Conversation ended.".into()));
                    }
                }
            } else {
                rows.push(PanelRow::Button {
                    id: "start-session".into(),
                    label: "Start conversation".into(),
                });
            }
        }
        if !inner.flags.is_empty() {
            let flags: Vec<String> = inner
                .flags
                .iter()
                .map(|(k, v)| format!("{k} = {v}"))
                .collect();
            rows.push(PanelRow::Text(format!("Flags: {}.", flags.join(", "))));
        }
        rows.push(PanelRow::Header("Quests".into()));
        if inner.quest_log.quests.is_empty() {
            rows.push(PanelRow::Text("No quests in this project.".into()));
        }
        for quest in &inner.quest_log.quests {
            rows.push(PanelRow::Select {
                id: format!("quest:{}", quest.id),
                label: format!("{} [{}]", quest.title, status_label(quest.status)),
                selected: inner.selected_quest.as_deref() == Some(quest.id.as_str()),
            });
            if inner.selected_quest.as_deref() == Some(quest.id.as_str()) {
                for (label, done) in quest.objective_checklist(&inner.quest_state) {
                    rows.push(PanelRow::Text(format!(
                        "  {} {label}",
                        if done { "[x]" } else { "[ ]" }
                    )));
                }
                if !quest.rewards.is_empty() {
                    let rewards: Vec<String> =
                        quest.rewards.iter().map(reward_label).collect();
                    rows.push(PanelRow::Text(format!("  Rewards: {}.", rewards.join(", "))));
                }
            }
        }
        rows.push(PanelRow::Button {
            id: "start-quest".into(),
            label: "Start selected quest".into(),
        });
        rows.push(PanelRow::Button {
            id: "turn-in-quest".into(),
            label: "Turn in selected quest".into(),
        });
        rows.push(PanelRow::Button {
            id: "check-quests".into(),
            label: "Re-check quest objectives".into(),
        });
        rows.push(PanelRow::Header("Guided quest — first game".into()));
        match &inner.guided {
            None => rows.push(PanelRow::Text("No guided quest loaded.".into())),
            Some(quest) => {
                rows.push(PanelRow::Text(format!("{} — {}", quest.title, quest.description)));
                for step in &quest.steps {
                    let state = match &inner.last_report {
                        Some(report) => report
                            .steps
                            .iter()
                            .find(|s| s.id == step.id)
                            .map(|s| {
                                if s.check_ok {
                                    "[x]".to_string()
                                } else {
                                    "[ ]".to_string()
                                }
                            })
                            .unwrap_or_else(|| "[ ]".to_string()),
                        None => "[ ]".to_string(),
                    };
                    rows.push(PanelRow::Text(format!(
                        "  {state} {} — check: {}",
                        step.goal,
                        check_label(&step.check)
                    )));
                }
                rows.push(PanelRow::Button {
                    id: "run-guided".into(),
                    label: "Run guided quest".into(),
                });
            }
        }
        rows
    }

    fn apply(&self, action: PanelAction) {
        match action {
            PanelAction::Select(id) => {
                if let Some(index) = id
                    .strip_prefix("tree:")
                    .and_then(|s| s.parse::<usize>().ok())
                {
                    let mut inner = self.inner.borrow_mut();
                    if index < inner.trees.len() {
                        inner.selected_tree = index;
                        inner.session = None;
                        inner.selected_choice = None;
                    }
                } else if let Some(quest_id) = id.strip_prefix("quest:") {
                    self.inner.borrow_mut().selected_quest = Some(quest_id.to_string());
                }
            }
            PanelAction::Cycle(id) => {
                if id == "choice" {
                    let tree = self.selected_tree();
                    let mut inner = self.inner.borrow_mut();
                    let (Some(tree), Some(session)) = (tree, inner.session.as_ref()) else {
                        return;
                    };
                    let available = session.available_choices(&tree);
                    if available.is_empty() {
                        return;
                    }
                    let pos = inner
                        .selected_choice
                        .as_ref()
                        .and_then(|id| available.iter().position(|c| &c.id == id))
                        .unwrap_or(0);
                    inner.selected_choice =
                        Some(available[(pos + 1) % available.len()].id.clone());
                }
            }
            PanelAction::Press(id) => match id.as_str() {
                "start-session" => self.start_session(),
                "say-choice" => {
                    if let Err(e) = self.say_selected_choice() {
                        self.inner.borrow_mut().status = e;
                    }
                }
                "start-quest" => self.start_selected_quest(),
                "turn-in-quest" => self.turn_in_selected_quest(),
                "check-quests" => self.check_quests(),
                "run-guided" => {
                    self.inner.borrow_mut().guided_run_requested = true;
                    self.inner.borrow_mut().status =
                        "Guided-quest run requested — the shell runs it on the live scene."
                            .into();
                }
                _ => {}
            },
            // No checkbox rows on this panel — toggles are ignored.
            PanelAction::Toggle(_) => {}
            PanelAction::SetText { .. } => {}
        }
    }
}

/// Render the Dialogue + quests panel (GPUI desktop shell). See
/// the module docs for the shell insertion lines.
#[cfg(feature = "gpui")]
pub fn render_dialogue_panel(
    cx: &mut Context<EditorView>,
    panel: &DialogueQuestsPanelState,
) -> Stateful<Div> {
    render_panel(cx, "dialogue-quests", panel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dialogue::{DialogueChoice, DialogueEffect, DialogueNode, FlagCondition, QuestObjective};
    use mcp_server::EngineState;
    use quest_runner::QuestStep;

    fn elder_tree() -> DialogueTree {
        let mut tree = DialogueTree::new("elder", "Elder", "greet");
        let mut greet = DialogueNode::new("greet", "Elder", "Welcome, traveller.");
        greet.choices.push(
            DialogueChoice::new("help", "How can I help?")
                .to("ask")
                .effect(DialogueEffect::SetFlag {
                    flag: "met_elder".into(),
                    value: "yes".into(),
                }),
        );
        greet.choices.push(DialogueChoice::new("bye", "Goodbye."));
        let mut ask = DialogueNode::new("ask", "Elder", "The road north is dangerous.");
        ask.choices.push(
            DialogueChoice::new("accept", "I will take the road.")
                .when(FlagCondition::is_set("met_elder"))
                .effect(DialogueEffect::GiveReward {
                    reward_id: "map".into(),
                    amount: 1,
                }),
        );
        tree.nodes.push(greet);
        tree.nodes.push(ask);
        tree
    }

    fn coin_quest() -> Quest {
        let mut quest = Quest::new("coins", "Collect coins");
        quest.objectives.push(QuestObjective::Collect {
            counter: "coins".into(),
            count: 3,
        });
        quest.rewards.push(Reward {
            reward_id: "gold".into(),
            amount: 50,
        });
        quest
    }

    #[test]
    fn dialogue_tree_rows_and_choice_dropdown() {
        let panel = DialogueQuestsPanelState::new();
        panel.set_trees(vec![elder_tree()]);
        panel.apply(PanelAction::Press("start-session".into()));
        let rows = panel.rows();
        assert!(rows.iter().any(|r| matches!(r, PanelRow::Text(t) if t.contains("Welcome, traveller"))));
        assert!(rows.iter().any(|r| matches!(r, PanelRow::Dropdown { current, .. } if current == "How can I help?")));
        // Cycle to the second choice, say it, conversation ends.
        panel.apply(PanelAction::Cycle("choice".into()));
        panel.apply(PanelAction::Press("say-choice".into()));
        assert!(panel.status_line().contains("Conversation ended"));
    }

    #[test]
    fn choice_effects_set_flags_and_grant_rewards() {
        let panel = DialogueQuestsPanelState::new();
        panel.set_trees(vec![elder_tree()]);
        panel.apply(PanelAction::Press("start-session".into()));
        panel.apply(PanelAction::Press("say-choice".into())); // "How can I help?"
        assert_eq!(panel.flags().get("met_elder").map(String::as_str), Some("yes"));
        // Now the gated choice is available in the next node.
        panel.apply(PanelAction::Press("say-choice".into())); // "I will take the road."
        assert!(panel.status_line().contains("Granted: 1× map"));
    }

    #[test]
    fn quest_checklist_start_and_turn_in() {
        let panel = DialogueQuestsPanelState::new();
        panel.add_quest(coin_quest());
        panel.apply(PanelAction::Select("quest:coins".into()));
        let rows = panel.rows();
        assert!(rows.iter().any(|r| matches!(r, PanelRow::Text(t) if t.contains("[ ] Collect 3 × coins"))));
        panel.apply(PanelAction::Press("start-quest".into()));
        assert!(panel.status_line().contains("started"));
        // Turning in an incomplete quest is a clean error.
        panel.apply(PanelAction::Press("turn-in-quest".into()));
        assert!(panel.status_line().contains("not completed yet"));
        // Collect the coins in the quest state, re-check, turn in.
        {
            let mut inner = panel.inner.borrow_mut();
            inner.quest_state.counters.insert("coins".into(), 3);
        }
        panel.apply(PanelAction::Press("check-quests".into()));
        assert!(panel.status_line().contains("completed"));
        panel.apply(PanelAction::Press("turn-in-quest".into()));
        assert!(panel.status_line().contains("rewards: 50× gold"));
    }

    #[test]
    fn guided_quest_runs_and_reports_steps() {
        let panel = DialogueQuestsPanelState::new();
        let quest = RunnerQuest {
            id: "demo".into(),
            title: "Demo".into(),
            description: "demo quest".into(),
            steps: vec![QuestStep {
                id: "count".into(),
                goal: "Have at least zero objects".into(),
                chat_prompt: "".into(),
                actions: vec![],
                check: QuestCheck::ObjectCount { min: 0 },
                hint: "".into(),
            }],
        };
        panel.set_guided_quest(quest);
        let state = EngineState::new_shared();
        let mut runner = QuestRunner::new(state);
        assert!(panel.run_guided_quest(&mut runner));
        let report = panel.last_report().expect("report stored");
        assert!(report.completed, "a min-0 count check passes on an empty scene");
        assert!(panel.status_line().contains("complete"));
        assert!(panel.rows().iter().any(|r| matches!(r, PanelRow::Text(t) if t.contains("[x] Have at least zero objects"))));
    }

    #[test]
    fn guided_run_button_records_a_request_for_the_shell() {
        let panel = DialogueQuestsPanelState::new();
        panel.apply(PanelAction::Press("run-guided".into()));
        assert!(panel.take_guided_run_request());
        assert!(!panel.take_guided_run_request(), "request drains exactly once");
    }

    #[test]
    fn check_labels_cover_every_check_kind() {
        assert!(check_label(&QuestCheck::ObjectExists { name: "hero".into() }).contains("hero"));
        assert!(check_label(&QuestCheck::EventExists { when: "on start".into(), action: None }).contains("on start"));
        assert!(check_label(&QuestCheck::PlayTestRan { min_tick: 60 }).contains("60"));
    }
}
