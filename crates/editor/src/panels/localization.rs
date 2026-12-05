//! Localization panel (Round 2, item 17).
//!
//! One strings table, add a language from a dropdown, engine swaps
//! UI + dialogue text (see the `localization` crate). This panel is
//! the editor UI over a [`localization::StringsTable`]:
//!
//! - language dropdown (the active language — swapping it swaps
//!   every displayed string the panel renders, see below),
//! - "add a language" dropdown over [`localization::LANGUAGE_CATALOG`],
//! - strings-table view: every key, with its text in every
//!   registered language.
//!
//! ## Swapping actually swaps the editor's displayed strings
//!
//! The panel owns the project's `StringsTable` and every label it
//! renders goes through [`LocalizationPanelState::label`] —
//! `lookup_active(key)` with the English fallback. The panel seeds
//! its own UI keys in English (`panel.localization.title`, …) so a
//! swap is visible immediately: add French, fill in
//! `panel.localization.title` = "Localisation — …", swap to French,
//! and the panel header changes. The same table feeds the rest of
//! the editor: the shell renders its labels through
//! `localization_panel.label(key, fallback)` and dialogue trees
//! through [`LocalizationPanelState::localize_tree`]. (The
//! coordinator wires the shell's label calls to this panel; the
//! mechanism — one table, one active language — is what this panel
//! owns.)
//!
//! ## Shell insertion (coordinator)
//!
//! ```rust,ignore
//! // crates/editor/src/state.rs — field on EditorState:
//! pub localization_panel: crate::panels::localization::LocalizationPanelState,
//! // EditorState::new — init:
//! localization_panel: crate::panels::localization::LocalizationPanelState::default(),
//! // crates/editor/src/shell.rs — render_right, below the scripts
//! // panel:
//! .child(crate::panels::localization::render_localization_panel(cx, &self.editor.localization_panel))
//! // Shell label calls go through the panel, e.g. in render_*:
//! //   self.editor.localization_panel.label("menu.new_game", "New Game")
//! ```

use crate::panels::{Panel, PanelAction, PanelRow};
#[cfg(feature = "gpui")]
use crate::panels::render_panel;
use localization::{DialogueTree, StringsTable, LANGUAGE_CATALOG};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

#[cfg(feature = "gpui")]
use gpui::{Context, Div, Stateful};
#[cfg(feature = "gpui")]
use crate::shell::EditorView;

/// UI keys the panel itself renders, seeded in English so a
/// language swap is visible on the panel itself.
const UI_KEYS: &[(&str, &str)] = &[
    ("panel.localization.title", "Localization — strings table"),
    ("panel.localization.active_language", "Active language"),
    ("panel.localization.add_language", "Add language"),
    ("panel.localization.strings", "Strings"),
];

#[derive(Debug)]
struct Inner {
    table: StringsTable,
    /// Key selected in the strings-table view.
    selected_key: Option<String>,
    /// Index into the "add a language" dropdown: the next
    /// not-yet-registered catalog language, cycling.
    add_cursor: usize,
    status: String,
}

impl Inner {
    fn new() -> Self {
        let mut table = StringsTable::new();
        for (key, text) in UI_KEYS {
            let _ = table.set("en", key, text);
        }
        Self {
            table,
            selected_key: None,
            add_cursor: 0,
            status: "Active language: English (en).".into(),
        }
    }

    /// Catalog languages not yet registered, in catalog order.
    fn addable(&self) -> Vec<(&'static str, &'static str)> {
        LANGUAGE_CATALOG
            .iter()
            .filter(|(code, _)| !self.table.languages.contains_key(*code))
            .copied()
            .collect()
    }

    fn add_current(&self) -> Option<(&'static str, &'static str)> {
        let addable = self.addable();
        addable.get(self.add_cursor % addable.len().max(1)).copied()
    }
}

/// The Localization panel's state. The shell owns one of these
/// inside [`crate::state::EditorState`] (`localization_panel`).
#[derive(Debug, Clone)]
pub struct LocalizationPanelState {
    inner: Rc<RefCell<Inner>>,
}

impl Default for LocalizationPanelState {
    fn default() -> Self {
        Self {
            inner: Rc::new(RefCell::new(Inner::new())),
        }
    }
}

impl LocalizationPanelState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the table (e.g. when a project loads its
    /// `strings.json`); UI keys are re-seeded if missing.
    pub fn set_table(&self, table: StringsTable) {
        let mut inner = self.inner.borrow_mut();
        inner.table = table;
        for (key, text) in UI_KEYS {
            if inner.table.lookup(key, "en") == *key {
                let _ = inner.table.set("en", key, text);
            }
        }
        inner.selected_key = None;
        inner.status = format!("Active language: {}.", inner.table.active_language);
    }

    /// The whole strings table (for project save).
    pub fn table(&self) -> StringsTable {
        self.inner.borrow().table.clone()
    }

    /// Active language code (e.g. `"fr"`).
    pub fn active_language(&self) -> String {
        self.inner.borrow().table.active_language.clone()
    }

    /// Status line (last action / error).
    pub fn status_line(&self) -> String {
        self.inner.borrow().status.clone()
    }

    /// The editor-visible text for a UI key in the ACTIVE
    /// language, falling back to the default language, then to
    /// `fallback`. This is the call the shell's label rendering
    /// goes through — swapping the active language swaps every
    /// label that uses it.
    pub fn label(&self, key: &str, fallback: &str) -> String {
        let text = self.inner.borrow().table.lookup_active(key);
        if text == key {
            fallback.to_string()
        } else {
            text
        }
    }

    /// Apply the active language to a set of UI keys (menu labels,
    /// button text, …): key -> visible text.
    pub fn localize_ui(&self, keys: &[&str]) -> HashMap<String, String> {
        self.inner.borrow().table.localize_ui(keys)
    }

    /// Apply the active language to a dialogue tree (read-only on
    /// the dialogue crate): node text / choice labels whose
    /// `text_key` / `label_key` resolves are replaced.
    pub fn localize_tree(&self, tree: &DialogueTree) -> DialogueTree {
        self.inner.borrow().table.localize_tree(tree)
    }

    /// Swap the active language. Errors (unknown language) land
    /// in the status line.
    pub fn swap_language(&self, code: &str) -> Result<(), String> {
        let mut inner = self.inner.borrow_mut();
        match inner.table.swap_language(code) {
            Ok(()) => {
                inner.status = format!("Active language: {code}.");
                Ok(())
            }
            Err(e) => {
                inner.status = e.to_string();
                Err(e.to_string())
            }
        }
    }

    /// Add a language from the catalog (empty strings table for
    /// it; the editor fills its strings in).
    pub fn add_language(&self, code: &str) -> Result<(), String> {
        let mut inner = self.inner.borrow_mut();
        match inner.table.add_language(code) {
            Ok(()) => {
                inner.status = format!("Added language {code} — fill in its strings below.");
                Ok(())
            }
            Err(e) => {
                inner.status = e.to_string();
                Err(e.to_string())
            }
        }
    }

    /// Remove a language (never the default — the crate refuses).
    pub fn remove_language(&self, code: &str) -> Result<(), String> {
        let mut inner = self.inner.borrow_mut();
        match inner.table.remove_language(code) {
            Ok(()) => {
                inner.status = format!("Removed language {code}.");
                Ok(())
            }
            Err(e) => {
                inner.status = e.to_string();
                Err(e.to_string())
            }
        }
    }

    /// Set one string (language must be registered first).
    pub fn set_string(&self, language: &str, key: &str, text: &str) -> Result<(), String> {
        let mut inner = self.inner.borrow_mut();
        inner
            .table
            .set(language, key, text)
            .map_err(|e| e.to_string())
    }

    /// All registered languages for the dropdown: (code, name).
    pub fn language_options(&self) -> Vec<(String, String)> {
        self.inner.borrow().table.language_options()
    }

    /// All keys known in any language, sorted.
    pub fn all_keys(&self) -> Vec<String> {
        self.inner.borrow().table.all_keys()
    }
}

impl Panel for LocalizationPanelState {
    fn title(&self) -> String {
        // The panel's own title goes through the table: swapping
        // the active language visibly swaps this header.
        self.label(
            "panel.localization.title",
            "Localization — strings table",
        )
    }

    fn rows(&self) -> Vec<PanelRow> {
        let inner = self.inner.borrow();
        let mut rows = vec![PanelRow::Text(inner.status.clone())];
        rows.push(PanelRow::Dropdown {
            id: "active-language".into(),
            label: self.label("panel.localization.active_language", "Active language"),
            current: inner.table.active_language.clone(),
        });
        let add_current = match inner.add_current() {
            Some((code, name)) => format!("{name} ({code})"),
            None => "— all added —".into(),
        };
        rows.push(PanelRow::Dropdown {
            id: "add-language".into(),
            label: self.label("panel.localization.add_language", "Add language"),
            current: add_current,
        });
        rows.push(PanelRow::Button {
            id: "add-language-confirm".into(),
            label: "Add the selected language".into(),
        });
        rows.push(PanelRow::Button {
            id: "remove-language".into(),
            label: format!("Remove language {}", inner.table.active_language),
        });
        rows.push(PanelRow::Header(
            self.label("panel.localization.strings", "Strings"),
        ));
        let keys = inner.table.all_keys();
        if keys.is_empty() {
            rows.push(PanelRow::Text("No strings yet.".into()));
        }
        for key in keys {
            rows.push(PanelRow::Select {
                id: format!("key:{key}"),
                label: format!("{key} → {}", inner.table.lookup_active(&key)),
                selected: inner.selected_key.as_deref() == Some(key.as_str()),
            });
            if inner.selected_key.as_deref() == Some(key.as_str()) {
                for (code, name) in inner.table.language_options() {
                    rows.push(PanelRow::Text(format!(
                        "  [{code}] {name}: {}",
                        inner.table.lookup(&key, &code)
                    )));
                }
            }
        }
        rows
    }

    fn apply(&self, action: PanelAction) {
        match action {
            PanelAction::Select(id) => {
                if let Some(key) = id.strip_prefix("key:") {
                    self.inner.borrow_mut().selected_key = Some(key.to_string());
                }
            }
            PanelAction::Cycle(id) => match id.as_str() {
                "active-language" => {
                    let options = self.language_options();
                    if options.is_empty() {
                        return;
                    }
                    let active = self.active_language();
                    let pos = options
                        .iter()
                        .position(|(code, _)| *code == active)
                        .unwrap_or(0);
                    let next = options[(pos + 1) % options.len()].0.clone();
                    let _ = self.swap_language(&next);
                }
                "add-language" => {
                    let mut inner = self.inner.borrow_mut();
                    let addable_len = inner.addable().len();
                    if addable_len > 0 {
                        inner.add_cursor = (inner.add_cursor + 1) % addable_len;
                    }
                }
                _ => {}
            },
            PanelAction::Press(id) => match id.as_str() {
                "add-language-confirm" => {
                    let code = {
                        let inner = self.inner.borrow();
                        inner.add_current().map(|(code, _)| code.to_string())
                    };
                    match code {
                        Some(code) => {
                            let _ = self.add_language(&code);
                        }
                        None => {
                            self.inner.borrow_mut().status =
                                "All catalog languages are already added.".into();
                        }
                    }
                }
                "remove-language" => {
                    let code = self.active_language();
                    let _ = self.remove_language(&code);
                }
                _ => {}
            },
            _ => {}
        }
    }
}

/// Render the Localization panel (GPUI desktop shell). See the
/// module docs for the shell insertion lines.
#[cfg(feature = "gpui")]
pub fn render_localization_panel(
    cx: &mut Context<EditorView>,
    panel: &LocalizationPanelState,
) -> Stateful<Div> {
    render_panel(cx, "localization", panel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_dropdown_swaps_the_active_language() {
        let panel = LocalizationPanelState::new();
        panel.add_language("fr").unwrap();
        panel.set_string("fr", "menu.new_game", "Nouvelle partie").unwrap();
        panel.set_string("en", "menu.new_game", "New Game").unwrap();
        assert_eq!(panel.label("menu.new_game", "New Game"), "New Game");
        panel.apply(PanelAction::Cycle("active-language".into()));
        assert_eq!(panel.active_language(), "fr");
        assert_eq!(panel.label("menu.new_game", "New Game"), "Nouvelle partie");
    }

    #[test]
    fn add_language_dropdown_cycles_the_catalog() {
        let panel = LocalizationPanelState::new();
        // First addable after "en" is "fr"; cycle once -> "de".
        panel.apply(PanelAction::Cycle("add-language".into()));
        panel.apply(PanelAction::Press("add-language-confirm".into()));
        assert!(panel.language_options().iter().any(|(c, _)| c == "de"));
        assert!(panel.status_line().contains("Added language de"));
    }

    #[test]
    fn add_language_twice_is_a_clean_status() {
        let panel = LocalizationPanelState::new();
        assert!(panel.add_language("fr").is_ok());
        assert!(panel.add_language("fr").is_err());
        assert!(panel.status_line().contains("already registered"));
    }

    #[test]
    fn strings_table_view_shows_every_language() {
        let panel = LocalizationPanelState::new();
        panel.add_language("fr").unwrap();
        panel
            .set_string("en", "elder.greet", "Welcome, traveller.")
            .unwrap();
        panel
            .set_string("fr", "elder.greet", "Bienvenue, voyageur.")
            .unwrap();
        panel.apply(PanelAction::Select("key:elder.greet".into()));
        let rows = panel.rows();
        assert!(rows.iter().any(|r| matches!(r, PanelRow::Text(t) if t.contains("[en] English: Welcome, traveller."))));
        assert!(rows.iter().any(|r| matches!(r, PanelRow::Text(t) if t.contains("[fr] French: Bienvenue, voyageur."))));
    }

    #[test]
    fn removing_the_default_language_is_refused() {
        let panel = LocalizationPanelState::new();
        assert!(panel.remove_language("en").is_err());
        assert!(panel.status_line().contains("cannot remove the default"));
        assert_eq!(panel.active_language(), "en");
    }

    #[test]
    fn swapping_swaps_the_panels_own_title() {
        let panel = LocalizationPanelState::new();
        panel.add_language("fr").unwrap();
        panel
            .set_string("fr", "panel.localization.title", "Localisation — table des chaînes")
            .unwrap();
        assert_eq!(panel.title(), "Localization — strings table");
        panel.swap_language("fr").unwrap();
        assert_eq!(panel.title(), "Localisation — table des chaînes");
    }

    #[test]
    fn localize_tree_swaps_dialogue_text() {
        use dialogue::{DialogueNode, DialogueTree};
        let panel = LocalizationPanelState::new();
        panel.add_language("fr").unwrap();
        panel.set_string("en", "elder.greet", "Welcome, traveller.").unwrap();
        panel.set_string("fr", "elder.greet", "Bienvenue, voyageur.").unwrap();
        let mut tree = DialogueTree::new("elder", "Elder", "greet");
        let mut node = DialogueNode::new("greet", "Elder", "Welcome, traveller.");
        node.text_key = "elder.greet".into();
        tree.nodes.push(node);
        panel.swap_language("fr").unwrap();
        let localized = panel.localize_tree(&tree);
        assert_eq!(localized.nodes[0].text, "Bienvenue, voyageur.");
    }
}
