//! NPC dialogue trees and quests — dropdown-style, headless-testable.
//!
//! The editor presents dialogue as dropdown rows: each node offers its
//! choices as a dropdown-friendly option list, conditions are flag
//! dropdowns, and effects are flag/reward rows. This crate is the model
//! + runtime only; it knows nothing about GPUI or wgpu.
//!
//! Text is stored twice on purpose: a literal `text` (always shown if
//! no translation exists) and a `text_key` (looked up in the
//! `localization` crate's strings table when a language is active).
//! An empty `text_key` means "no localisation key, use `text`".

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum DialogueError {
    #[error("dialogue tree '{0}' has no start node")]
    NoStartNode(String),
    #[error("duplicate node id '{0}' in tree '{1}'")]
    DuplicateNode(String, String),
    #[error("node '{0}' points at missing node '{1}'")]
    MissingTarget(String, String),
    #[error("node '{0}' not found in tree '{1}'")]
    NodeNotFound(String, String),
    #[error("choice '{0}' not available at node '{1}' (hidden by conditions or unknown id)")]
    ChoiceNotAvailable(String, String),
    #[error("dialogue tree '{0}' has no node '{1}'")]
    UnknownNode(String, String),
    #[error("quest '{0}' not found in quest log")]
    QuestNotFound(String),
    #[error("quest '{0}' is already completed")]
    QuestAlreadyCompleted(String),
    #[error("serde error: {0}")]
    Serde(#[from] serde_json::Error),
}

/// A condition on a flag. A choice (or quest objective) is visible /
/// satisfied only when every condition holds.
///
/// `value` is `None` for "flag is set to anything" and `Some(v)` for
/// "flag equals exactly v". Flags are plain strings so the editor can
/// offer them as a dropdown of known flag names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlagCondition {
    pub flag: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// If true, the condition holds when the flag is NOT set / not equal.
    #[serde(default)]
    pub negated: bool,
}

impl FlagCondition {
    pub fn is_set(flag: impl Into<String>) -> Self {
        Self { flag: flag.into(), value: None, negated: false }
    }
    pub fn equals(flag: impl Into<String>, value: impl Into<String>) -> Self {
        Self { flag: flag.into(), value: Some(value.into()), negated: false }
    }
    pub fn not_set(flag: impl Into<String>) -> Self {
        Self { flag: flag.into(), value: None, negated: true }
    }
    /// Evaluate against the live flag map.
    pub fn holds(&self, flags: &HashMap<String, String>) -> bool {
        let present = match &self.value {
            None => flags.contains_key(&self.flag),
            Some(v) => flags.get(&self.flag).map(|got| got == v).unwrap_or(false),
        };
        if self.negated { !present } else { present }
    }
}

/// One effect applied when a dialogue choice is picked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DialogueEffect {
    /// Set a flag to a value.
    SetFlag { flag: String, value: String },
    /// Clear a flag entirely.
    ClearFlag { flag: String },
    /// Grant a reward (item / currency / XP) to the player.
    GiveReward { reward_id: String, #[serde(default = "one")] amount: u32 },
    /// Set a named game variable (e.g. "reputation" -> "5").
    SetVariable { name: String, value: String },
}

fn one() -> u32 { 1 }

/// A reward granted by a choice or a quest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reward {
    pub reward_id: String,
    #[serde(default = "one")]
    pub amount: u32,
}

/// One selectable reply at a dialogue node. The editor renders these
/// as a dropdown list; `label` is the visible text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DialogueChoice {
    pub id: String,
    pub label: String,
    /// Localisation key for the label (empty = no key, use `label`).
    #[serde(default)]
    pub label_key: String,
    /// Node to jump to when picked; `None` ends the conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_node: Option<String>,
    /// All conditions must hold for the choice to be shown.
    #[serde(default)]
    pub conditions: Vec<FlagCondition>,
    /// Effects applied when the choice is picked.
    #[serde(default)]
    pub effects: Vec<DialogueEffect>,
}

impl DialogueChoice {
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            label_key: String::new(),
            next_node: None,
            conditions: Vec::new(),
            effects: Vec::new(),
        }
    }
    pub fn to(mut self, node: impl Into<String>) -> Self {
        self.next_node = Some(node.into());
        self
    }
    pub fn when(mut self, cond: FlagCondition) -> Self {
        self.conditions.push(cond);
        self
    }
    pub fn effect(mut self, effect: DialogueEffect) -> Self {
        self.effects.push(effect);
        self
    }
    pub fn available(&self, flags: &HashMap<String, String>) -> bool {
        self.conditions.iter().all(|c| c.holds(flags))
    }
}

/// One node of a dialogue tree: one NPC line + its reply options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DialogueNode {
    pub id: String,
    pub speaker: String,
    pub text: String,
    /// Localisation key for the line (empty = no key, use `text`).
    #[serde(default)]
    pub text_key: String,
    #[serde(default)]
    pub choices: Vec<DialogueChoice>,
}

impl DialogueNode {
    pub fn new(id: impl Into<String>, speaker: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            speaker: speaker.into(),
            text: text.into(),
            text_key: String::new(),
            choices: Vec::new(),
        }
    }
}

/// A whole NPC conversation. Serialised into the project JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DialogueTree {
    pub id: String,
    pub title: String,
    pub start_node: String,
    #[serde(default)]
    pub nodes: Vec<DialogueNode>,
}

impl DialogueTree {
    pub fn new(id: impl Into<String>, title: impl Into<String>, start_node: impl Into<String>) -> Self {
        Self { id: id.into(), title: title.into(), start_node: start_node.into(), nodes: Vec::new() }
    }
    pub fn node(&self, id: &str) -> Option<&DialogueNode> {
        self.nodes.iter().find(|n| n.id == id)
    }
    pub fn start(&self) -> Option<&DialogueNode> {
        self.node(&self.start_node)
    }
    /// Dropdown-friendly list of every node's id + speaker + first line,
    /// for the editor's node-picker dropdown.
    pub fn node_options(&self) -> Vec<(String, String)> {
        self.nodes.iter().map(|n| (n.id.clone(), format!("{}: {}", n.speaker, n.text))).collect()
    }
    /// Validate structure: start exists, no duplicate ids, every
    /// `next_node` target exists.
    pub fn validate(&self) -> Result<(), DialogueError> {
        if self.node(&self.start_node).is_none() {
            return Err(DialogueError::NoStartNode(self.id.clone()));
        }
        let mut seen = HashSet::new();
        for n in &self.nodes {
            if !seen.insert(n.id.clone()) {
                return Err(DialogueError::DuplicateNode(n.id.clone(), self.id.clone()));
            }
        }
        for n in &self.nodes {
            for c in &n.choices {
                if let Some(t) = &c.next_node {
                    if self.node(t).is_none() {
                        return Err(DialogueError::MissingTarget(n.id.clone(), t.clone()));
                    }
                }
            }
        }
        Ok(())
    }
}

/// What happened when a choice was picked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdvanceOutcome {
    /// Node now current, or `None` if the conversation ended.
    pub current_node: Option<String>,
    pub ended: bool,
    pub rewards_granted: Vec<Reward>,
    pub flags_set: Vec<(String, String)>,
}

/// A live run through one dialogue tree.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DialogueSession {
    pub tree_id: String,
    pub current_node: String,
    pub flags: HashMap<String, String>,
    pub variables: HashMap<String, String>,
    pub rewards_granted: Vec<Reward>,
    /// History of (node, choice) pairs, for the editor's conversation log.
    pub history: Vec<(String, String)>,
}

impl DialogueSession {
    pub fn new(tree: &DialogueTree, flags: HashMap<String, String>) -> Result<Self, DialogueError> {
        tree.validate()?;
        Ok(Self {
            tree_id: tree.id.clone(),
            current_node: tree.start_node.clone(),
            flags,
            variables: HashMap::new(),
            rewards_granted: Vec::new(),
            history: Vec::new(),
        })
    }
    /// Choices the player can actually see right now (conditions applied).
    pub fn available_choices<'a>(&self, tree: &'a DialogueTree) -> Vec<&'a DialogueChoice> {
        match tree.node(&self.current_node) {
            Some(n) => n.choices.iter().filter(|c| c.available(&self.flags)).collect(),
            None => Vec::new(),
        }
    }
    /// Dropdown-friendly option list for the current node:
    /// (choice id, label). Only available choices are listed.
    pub fn choice_options(&self, tree: &DialogueTree) -> Vec<(String, String)> {
        self.available_choices(tree)
            .iter()
            .map(|c| (c.id.clone(), c.label.clone()))
            .collect()
    }
    /// Pick a choice by id. Applies its effects, then moves on.
    pub fn advance(&mut self, tree: &DialogueTree, choice_id: &str) -> Result<AdvanceOutcome, DialogueError> {
        let node = tree
            .node(&self.current_node)
            .ok_or_else(|| DialogueError::NodeNotFound(self.current_node.clone(), tree.id.clone()))?;
        let choice = node
            .choices
            .iter()
            .find(|c| c.id == choice_id && c.available(&self.flags))
            .ok_or_else(|| DialogueError::ChoiceNotAvailable(choice_id.to_string(), node.id.clone()))?
            .clone();
        let mut outcome = AdvanceOutcome { current_node: None, ended: false, rewards_granted: Vec::new(), flags_set: Vec::new() };
        for effect in &choice.effects {
            match effect {
                DialogueEffect::SetFlag { flag, value } => {
                    self.flags.insert(flag.clone(), value.clone());
                    outcome.flags_set.push((flag.clone(), value.clone()));
                }
                DialogueEffect::ClearFlag { flag } => {
                    self.flags.remove(flag);
                }
                DialogueEffect::GiveReward { reward_id, amount } => {
                    let r = Reward { reward_id: reward_id.clone(), amount: *amount };
                    self.rewards_granted.push(r.clone());
                    outcome.rewards_granted.push(r);
                }
                DialogueEffect::SetVariable { name, value } => {
                    self.variables.insert(name.clone(), value.clone());
                }
            }
        }
        self.history.push((self.current_node.clone(), choice.id.clone()));
        match &choice.next_node {
            Some(next) => {
                if tree.node(next).is_none() {
                    return Err(DialogueError::UnknownNode(tree.id.clone(), next.clone()));
                }
                self.current_node = next.clone();
                outcome.current_node = Some(next.clone());
            }
            None => {
                outcome.ended = true;
            }
        }
        Ok(outcome)
    }
}

// ---------------------------------------------------------------- quests

/// What a quest objective checks against live game state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum QuestObjective {
    /// Complete when a flag is set (to `value`, if given).
    FlagSet { flag: String, #[serde(default, skip_serializing_if = "Option::is_none")] value: Option<String> },
    /// Complete when the player has talked to an NPC (dialogue tree id).
    TalkTo { npc: String },
    /// Complete when the player is in a given scene.
    ReachScene { scene_id: String },
    /// Complete when a named counter reaches `count` (e.g. coins collected).
    Collect { counter: String, count: u32 },
}

impl QuestObjective {
    /// Human-readable dropdown label for the editor's objective list.
    pub fn label(&self) -> String {
        match self {
            QuestObjective::FlagSet { flag, value } => match value {
                Some(v) => format!("Flag {flag} = {v}"),
                None => format!("Flag {flag} is set"),
            },
            QuestObjective::TalkTo { npc } => format!("Talk to {npc}"),
            QuestObjective::ReachScene { scene_id } => format!("Reach scene {scene_id}"),
            QuestObjective::Collect { counter, count } => format!("Collect {count} × {counter}"),
        }
    }
    pub fn is_complete(&self, state: &QuestState) -> bool {
        match self {
            QuestObjective::FlagSet { flag, value } => match value {
                Some(v) => state.flags.get(flag).map(|got| got == v).unwrap_or(false),
                None => state.flags.contains_key(flag),
            },
            QuestObjective::TalkTo { npc } => state.talked_to.contains(npc),
            QuestObjective::ReachScene { scene_id } => state.current_scene.as_deref() == Some(scene_id.as_str()),
            QuestObjective::Collect { counter, count } => state.counters.get(counter).copied().unwrap_or(0) >= *count,
        }
    }
}

/// The live game state a quest checks against: flags, the current
/// scene, who the player has talked to, and named counters. The game
/// runtime / editor builds this from scene state; the quest crate
/// never touches the scene itself.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QuestState {
    #[serde(default)]
    pub flags: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_scene: Option<String>,
    #[serde(default)]
    pub talked_to: HashSet<String>,
    #[serde(default)]
    pub counters: HashMap<String, u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestStatus {
    NotStarted,
    Active,
    Completed,
    TurnedIn,
}

/// A quest: objectives + rewards, serialised into the project JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quest {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub title_key: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub description_key: String,
    #[serde(default)]
    pub objectives: Vec<QuestObjective>,
    #[serde(default)]
    pub rewards: Vec<Reward>,
    #[serde(default)]
    pub status: QuestStatus,
}

impl Default for QuestStatus {
    fn default() -> Self { QuestStatus::NotStarted }
}

impl Quest {
    pub fn new(id: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            title_key: String::new(),
            description: String::new(),
            description_key: String::new(),
            objectives: Vec::new(),
            rewards: Vec::new(),
            status: QuestStatus::NotStarted,
        }
    }
    pub fn objectives_complete(&self, state: &QuestState) -> bool {
        !self.objectives.is_empty() && self.objectives.iter().all(|o| o.is_complete(state))
    }
    /// Objective checklist for the editor: (label, done?).
    pub fn objective_checklist(&self, state: &QuestState) -> Vec<(String, bool)> {
        self.objectives.iter().map(|o| (o.label(), o.is_complete(state))).collect()
    }
}

/// All quests in a project, plus runtime completion checking.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QuestLog {
    #[serde(default)]
    pub quests: Vec<Quest>,
}

impl QuestLog {
    pub fn new() -> Self { Self::default() }
    pub fn add(&mut self, quest: Quest) { self.quests.push(quest); }
    pub fn get(&self, id: &str) -> Option<&Quest> { self.quests.iter().find(|q| q.id == id) }
    pub fn get_mut(&mut self, id: &str) -> Option<&mut Quest> { self.quests.iter_mut().find(|q| q.id == id) }
    pub fn start(&mut self, id: &str) -> Result<(), DialogueError> {
        let q = self.get_mut(id).ok_or_else(|| DialogueError::QuestNotFound(id.to_string()))?;
        if q.status == QuestStatus::NotStarted {
            q.status = QuestStatus::Active;
        }
        Ok(())
    }
    /// Check every active quest against live state. Returns the ids of
    /// quests that just completed (and marks them Completed). Rewards
    /// are returned alongside so the caller can grant them once.
    pub fn check_all(&mut self, state: &QuestState) -> Vec<(String, Vec<Reward>)> {
        let mut done = Vec::new();
        for q in self.quests.iter_mut() {
            if q.status == QuestStatus::Active && q.objectives_complete(state) {
                q.status = QuestStatus::Completed;
                done.push((q.id.clone(), q.rewards.clone()));
            }
        }
        done
    }
    /// Claim a completed quest's rewards; marks it TurnedIn.
    pub fn turn_in(&mut self, id: &str) -> Result<Vec<Reward>, DialogueError> {
        let q = self.get_mut(id).ok_or_else(|| DialogueError::QuestNotFound(id.to_string()))?;
        if q.status == QuestStatus::TurnedIn {
            return Err(DialogueError::QuestAlreadyCompleted(id.to_string()));
        }
        if q.status != QuestStatus::Completed {
            return Err(DialogueError::QuestAlreadyCompleted(id.to_string()));
        }
        q.status = QuestStatus::TurnedIn;
        Ok(q.rewards.clone())
    }
    /// Dropdown-friendly quest list for the editor: (id, title, status).
    pub fn quest_options(&self) -> Vec<(String, String, QuestStatus)> {
        self.quests.iter().map(|q| (q.id.clone(), q.title.clone(), q.status)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_tree() -> DialogueTree {
        let mut tree = DialogueTree::new("elder", "The Village Elder", "greet");
        let greet = DialogueNode {
            id: "greet".into(),
            speaker: "Elder".into(),
            text: "Welcome, traveller. The bridge is broken.".into(),
            text_key: "elder.greet".into(),
            choices: vec![
                DialogueChoice::new("ask_help", "How can I help?")
                    .to("quest_offer")
                    .effect(DialogueEffect::SetFlag { flag: "met_elder".into(), value: "true".into() }),
                DialogueChoice::new("secret", "Tell me the secret.")
                    .to("secret")
                    .when(FlagCondition::equals("has_key", "true")),
                DialogueChoice::new("bye", "Goodbye.").to("farewell"),
            ],
        };
        let mut offer = DialogueNode::new("quest_offer", "Elder", "Fetch 3 planks and the bridge can be mended.");
        offer.choices.push(
            DialogueChoice::new("accept", "I'll fetch the planks.")
                .to("farewell")
                .effect(DialogueEffect::SetFlag { flag: "quest_planks".into(), value: "accepted".into() })
                .effect(DialogueEffect::GiveReward { reward_id: "map".into(), amount: 1 }),
        );
        let secret = DialogueNode::new("secret", "Elder", "The key opens the old cellar.");
        let farewell = DialogueNode::new("farewell", "Elder", "Safe travels.");
        tree.nodes = vec![greet, offer, secret, farewell];
        tree
    }

    #[test]
    fn tree_validates_and_sample_dialogue_runs() {
        let tree = sample_tree();
        assert!(tree.validate().is_ok());
        assert_eq!(tree.start().unwrap().id, "greet");
        // Flag-gated choice is hidden until the flag is set.
        let mut s = DialogueSession::new(&tree, HashMap::new()).unwrap();
        let binding = s.choice_options(&tree);
        let opts: Vec<&str> = binding.iter().map(|(id, _)| id.as_str()).collect();
        assert!(opts.contains(&"ask_help") && opts.contains(&"bye"));
        assert!(!opts.contains(&"secret"), "secret choice must be hidden without has_key=true");
        // Picking a hidden choice is an error, not a panic.
        assert!(s.advance(&tree, "secret").is_err());
        // With the flag set, the gated choice appears.
        let mut flags = HashMap::new();
        flags.insert("has_key".into(), "true".into());
        let mut s2 = DialogueSession::new(&tree, flags).unwrap();
        assert!(s2.choice_options(&tree).iter().any(|(id, _)| id == "secret"));
        let out = s2.advance(&tree, "secret").unwrap();
        assert_eq!(out.current_node.as_deref(), Some("secret"));
        assert!(!out.ended);
    }

    #[test]
    fn effects_set_flags_and_grant_rewards() {
        let tree = sample_tree();
        let mut s = DialogueSession::new(&tree, HashMap::new()).unwrap();
        let out = s.advance(&tree, "ask_help").unwrap();
        assert_eq!(out.current_node.as_deref(), Some("quest_offer"));
        assert_eq!(s.flags.get("met_elder").map(String::as_str), Some("true"));
        let out = s.advance(&tree, "accept").unwrap();
        assert_eq!(out.current_node.as_deref(), Some("farewell"));
        assert!(!out.ended, "accept leads to the farewell node, which ends the talk by having no choices");
        assert_eq!(s.flags.get("quest_planks").map(String::as_str), Some("accepted"));
        assert_eq!(s.rewards_granted, vec![Reward { reward_id: "map".into(), amount: 1 }]);
        assert_eq!(s.history.len(), 2);
    }

    #[test]
    fn validation_catches_bad_trees() {
        let mut bad = DialogueTree::new("bad", "Bad", "missing");
        bad.nodes.push(DialogueNode::new("only", "X", "hi"));
        assert!(matches!(bad.validate(), Err(DialogueError::NoStartNode(_))));
        let mut bad2 = DialogueTree::new("bad2", "Bad2", "a");
        bad2.nodes.push(DialogueNode {
            id: "a".into(), speaker: "X".into(), text: "hi".into(), text_key: String::new(),
            choices: vec![DialogueChoice::new("go", "Go").to("nowhere")],
        });
        assert!(matches!(bad2.validate(), Err(DialogueError::MissingTarget(_, _))));
    }

    #[test]
    fn serde_round_trip_tree_and_session() {
        let tree = sample_tree();
        let json = serde_json::to_string_pretty(&tree).unwrap();
        let back: DialogueTree = serde_json::from_str(&json).unwrap();
        assert_eq!(tree, back);
        let mut s = DialogueSession::new(&tree, HashMap::new()).unwrap();
        s.advance(&tree, "ask_help").unwrap();
        let json = serde_json::to_string(&s).unwrap();
        let back: DialogueSession = serde_json::from_str(&json).unwrap();
        assert_eq!(back.current_node, "quest_offer");
        assert_eq!(back.flags.get("met_elder").map(String::as_str), Some("true"));
    }

    #[test]
    fn quest_completes_when_its_flag_is_set() {
        let mut quest = Quest::new("planks", "Mend the Bridge");
        quest.objectives.push(QuestObjective::FlagSet { flag: "planks_done".into(), value: None });
        quest.objectives.push(QuestObjective::Collect { counter: "planks".into(), count: 3 });
        quest.rewards.push(Reward { reward_id: "gold".into(), amount: 50 });
        let mut log = QuestLog::new();
        log.add(quest);
        log.start("planks").unwrap();
        // Not complete yet: flag missing, counter short.
        let mut state = QuestState::default();
        state.counters.insert("planks".into(), 2);
        assert!(log.check_all(&state).is_empty());
        // Flag set + counter reached -> completes, rewards returned once.
        state.flags.insert("planks_done".into(), "true".into());
        state.counters.insert("planks".into(), 3);
        let done = log.check_all(&state);
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].0, "planks");
        assert_eq!(done[0].1, vec![Reward { reward_id: "gold".into(), amount: 50 }]);
        assert!(log.check_all(&state).is_empty(), "already completed: must not re-fire");
        assert_eq!(log.get("planks").unwrap().status, QuestStatus::Completed);
        assert_eq!(log.turn_in("planks").unwrap().len(), 1);
        assert_eq!(log.get("planks").unwrap().status, QuestStatus::TurnedIn);
        assert!(log.turn_in("planks").is_err(), "double turn-in rejected");
    }

    #[test]
    fn quest_objective_kinds_check_against_scene_state() {
        let state = QuestState {
            flags: HashMap::new(),
            current_scene: Some("village".into()),
            talked_to: ["elder".into()].into_iter().collect(),
            counters: [("coins".into(), 5)].into_iter().collect(),
        };
        assert!(QuestObjective::TalkTo { npc: "elder".into() }.is_complete(&state));
        assert!(!QuestObjective::TalkTo { npc: "smith".into() }.is_complete(&state));
        assert!(QuestObjective::ReachScene { scene_id: "village".into() }.is_complete(&state));
        assert!(QuestObjective::Collect { counter: "coins".into(), count: 5 }.is_complete(&state));
        assert!(!QuestObjective::Collect { counter: "coins".into(), count: 6 }.is_complete(&state));
        assert!(!QuestObjective::FlagSet { flag: "x".into(), value: None }.is_complete(&state));
    }

    #[test]
    fn quest_serde_round_trip() {
        let mut log = QuestLog::new();
        let mut q = Quest::new("q1", "First Quest");
        q.objectives.push(QuestObjective::ReachScene { scene_id: "cave".into() });
        q.rewards.push(Reward { reward_id: "sword".into(), amount: 1 });
        log.add(q);
        let json = serde_json::to_string(&log).unwrap();
        let back: QuestLog = serde_json::from_str(&json).unwrap();
        assert_eq!(back.quests.len(), 1);
        assert_eq!(back.quests[0].objectives[0].label(), "Reach scene cave");
    }
}
