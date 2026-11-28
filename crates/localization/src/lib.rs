//! Localization: one strings table, add a language from a dropdown,
//! engine swaps UI + dialogue text.
//!
//! Model: a key (e.g. `"menu.new_game"` or `"elder.greet"`) maps to
//! one text per language. Lookup falls back to the default language
//! when a key is missing in the requested language, and to the key
//! itself when it is missing everywhere (so a missing translation is
//! always visible, never a blank string or a crash).
//!
//! Dialogue integration is read-only: `localize_tree` takes a
//! `dialogue::DialogueTree` and returns a clone whose `text` / `label`
//! fields are replaced by the translated strings wherever a
//! `text_key` / `label_key` resolves. The dialogue crate is never
//! modified. The same swap applies to UI strings via `localize_ui`.

pub use dialogue::{DialogueChoice, DialogueNode, DialogueTree};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum LocalizationError {
    #[error("language '{0}' is not in the registry — add it first (see LANGUAGE_CATALOG)")]
    UnknownLanguage(String),
    #[error("language '{0}' is already registered")]
    LanguageExists(String),
    #[error("invalid language code '{0}' (expected 2–5 lowercase letters, e.g. \"en\", \"pt-br\")")]
    InvalidCode(String),
    #[error("serde error: {0}")]
    Serde(#[from] serde_json::Error),
}

/// Dropdown-friendly catalogue of languages the editor offers in its
/// "add a language" dropdown. (code, display name). Add entries here
/// when the engine gains a new supported language.
pub const LANGUAGE_CATALOG: &[(&str, &str)] = &[
    ("en", "English"),
    ("fr", "French"),
    ("de", "German"),
    ("es", "Spanish"),
    ("pt-br", "Portuguese (Brazil)"),
    ("it", "Italian"),
    ("nl", "Dutch"),
    ("pl", "Polish"),
    ("ru", "Russian"),
    ("uk", "Ukrainian"),
    ("ja", "Japanese"),
    ("ko", "Korean"),
    ("zh-cn", "Chinese (Simplified)"),
    ("zh-tw", "Chinese (Traditional)"),
    ("ar", "Arabic"),
    ("hi", "Hindi"),
    ("tr", "Turkish"),
    ("sv", "Swedish"),
    ("da", "Danish"),
    ("fi", "Finnish"),
    ("nb", "Norwegian (Bokmål)"),
    ("id", "Indonesian"),
];

/// One language's strings: key -> translated text.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Language {
    pub code: String,
    pub name: String,
    #[serde(default)]
    pub strings: HashMap<String, String>,
}

/// The whole strings table for a project. Serialised to JSON
/// (typically inside the project JSON or a `strings.json` beside it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StringsTable {
    /// Language used when a key is missing in the requested language.
    #[serde(default = "default_lang")]
    pub default_language: String,
    /// Language currently active in the editor / game.
    #[serde(default = "default_lang")]
    pub active_language: String,
    /// code -> language. The default language is always present.
    #[serde(default)]
    pub languages: HashMap<String, Language>,
}

fn default_lang() -> String { "en".into() }

fn valid_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= 5
        && code.chars().all(|c| c.is_ascii_lowercase() || c == '-')
        && code.chars().next().map(|c| c.is_ascii_lowercase()).unwrap_or(false)
}

impl Default for StringsTable {
    fn default() -> Self {
        let mut languages = HashMap::new();
        languages.insert("en".into(), Language { code: "en".into(), name: "English".into(), strings: HashMap::new() });
        Self { default_language: "en".into(), active_language: "en".into(), languages }
    }
}

impl StringsTable {
    pub fn new() -> Self { Self::default() }

    /// Add a language from the dropdown catalogue (or any valid code).
    /// Starts empty; the editor then fills its strings in. Adding a
    /// language never disturbs existing languages.
    pub fn add_language(&mut self, code: &str) -> Result<(), LocalizationError> {
        if !valid_code(code) {
            return Err(LocalizationError::InvalidCode(code.to_string()));
        }
        if self.languages.contains_key(code) {
            return Err(LocalizationError::LanguageExists(code.to_string()));
        }
        let name = LANGUAGE_CATALOG
            .iter()
            .find(|(c, _)| *c == code)
            .map(|(_, n)| n.to_string())
            .unwrap_or_else(|| code.to_string());
        self.languages.insert(code.to_string(), Language { code: code.to_string(), name, strings: HashMap::new() });
        Ok(())
    }

    /// Remove a language (never the default — the default is the fallback).
    pub fn remove_language(&mut self, code: &str) -> Result<(), LocalizationError> {
        if code == self.default_language {
            return Err(LocalizationError::InvalidCode(format!("cannot remove the default language '{code}'")));
        }
        if self.languages.remove(code).is_none() {
            return Err(LocalizationError::UnknownLanguage(code.to_string()));
        }
        if self.active_language == code {
            self.active_language = self.default_language.clone();
        }
        Ok(())
    }

    /// Set one string. Errors on an unknown language (add it first).
    pub fn set(&mut self, language: &str, key: &str, text: &str) -> Result<(), LocalizationError> {
        let lang = self.languages.get_mut(language).ok_or_else(|| LocalizationError::UnknownLanguage(language.to_string()))?;
        lang.strings.insert(key.to_string(), text.to_string());
        Ok(())
    }

    /// Look a key up in a language, falling back to the default
    /// language, then to the key itself.
    pub fn lookup(&self, key: &str, language: &str) -> String {
        if let Some(lang) = self.languages.get(language) {
            if let Some(text) = lang.strings.get(key) {
                return text.clone();
            }
        }
        if language != self.default_language {
            if let Some(lang) = self.languages.get(&self.default_language) {
                if let Some(text) = lang.strings.get(key) {
                    return text.clone();
                }
            }
        }
        key.to_string()
    }

    /// Lookup in the currently active language.
    pub fn lookup_active(&self, key: &str) -> String {
        let lang = self.active_language.clone();
        self.lookup(key, &lang)
    }

    /// Swap the active language. The editor calls this from its
    /// language dropdown; afterwards every `lookup_active` / UI /
    /// dialogue swap returns the new language's strings.
    pub fn swap_language(&mut self, code: &str) -> Result<(), LocalizationError> {
        if !self.languages.contains_key(code) {
            return Err(LocalizationError::UnknownLanguage(code.to_string()));
        }
        self.active_language = code.to_string();
        Ok(())
    }

    /// All registered languages for the editor dropdown: (code, name).
    pub fn language_options(&self) -> Vec<(String, String)> {
        let mut opts: Vec<(String, String)> =
            self.languages.values().map(|l| (l.code.clone(), l.name.clone())).collect();
        opts.sort();
        opts
    }

    /// Apply the active language to a set of UI strings: each key is
    /// resolved (with fallback) and returned as key -> visible text.
    /// The caller passes the UI keys it renders (menu labels, button
    /// text, tooltips...).
    pub fn localize_ui(&self, keys: &[&str]) -> HashMap<String, String> {
        keys.iter().map(|k| (k.to_string(), self.lookup_active(k))).collect()
    }

    /// Apply the active language to a dialogue tree (read-only use of
    /// the dialogue crate): returns a clone of `tree` whose node text
    /// and choice labels are replaced by the translated strings
    /// wherever a `text_key` / `label_key` resolves. Nodes and choices
    /// without a key keep their literal text. Structure (ids,
    /// conditions, effects) is untouched.
    pub fn localize_tree(&self, tree: &DialogueTree) -> DialogueTree {
        let mut out = tree.clone();
        for node in out.nodes.iter_mut() {
            if !node.text_key.is_empty() {
                node.text = self.lookup_active(&node.text_key);
            }
            for choice in node.choices.iter_mut() {
                if !choice.label_key.is_empty() {
                    choice.label = self.lookup_active(&choice.label_key);
                }
            }
        }
        out
    }

    /// Same as `localize_tree`, but for an explicit language instead
    /// of the active one.
    pub fn localize_tree_in(&self, tree: &DialogueTree, language: &str) -> DialogueTree {
        let mut out = tree.clone();
        for node in out.nodes.iter_mut() {
            if !node.text_key.is_empty() {
                node.text = self.lookup(&node.text_key, language);
            }
            for choice in node.choices.iter_mut() {
                if !choice.label_key.is_empty() {
                    choice.label = self.lookup(&choice.label_key, language);
                }
            }
        }
        out
    }

    /// All keys known in any language, for the editor's strings table.
    pub fn all_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self
            .languages
            .values()
            .flat_map(|l| l.strings.keys().cloned())
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .collect();
        keys.sort();
        keys
    }
}

// The dialogue types the seam touches are re-exported at the top of
// this file (pub use dialogue::{...}), so the editor only needs this
// crate + `dialogue` for the two together.

#[cfg(test)]
mod tests {
    use super::*;
    use dialogue::{DialogueChoice, DialogueNode, DialogueTree};

    fn sample_table() -> StringsTable {
        let mut t = StringsTable::new();
        t.set("en", "menu.new_game", "New Game").unwrap();
        t.set("en", "menu.quit", "Quit").unwrap();
        t.set("en", "elder.greet", "Welcome, traveller.").unwrap();
        t.set("en", "elder.ask_help", "How can I help?").unwrap();
        t.add_language("fr").unwrap();
        t.set("fr", "menu.new_game", "Nouvelle partie").unwrap();
        t.set("fr", "elder.greet", "Bienvenue, voyageur.").unwrap();
        // "menu.quit" and "elder.ask_help" deliberately have no French
        // text, to prove fallback.
        t
    }

    fn sample_tree() -> DialogueTree {
        let mut tree = DialogueTree::new("elder", "The Village Elder", "greet");
        let greet = DialogueNode {
            id: "greet".into(),
            speaker: "Elder".into(),
            text: "Welcome, traveller.".into(),
            text_key: "elder.greet".into(),
            choices: vec![DialogueChoice {
                id: "ask_help".into(),
                label: "How can I help?".into(),
                label_key: "elder.ask_help".into(),
                next_node: None,
                conditions: vec![],
                effects: vec![],
            }],
        };
        tree.nodes = vec![greet];
        tree
    }

    #[test]
    fn lookup_in_two_languages() {
        let t = sample_table();
        assert_eq!(t.lookup("menu.new_game", "en"), "New Game");
        assert_eq!(t.lookup("menu.new_game", "fr"), "Nouvelle partie");
        assert_eq!(t.lookup("elder.greet", "fr"), "Bienvenue, voyageur.");
    }

    #[test]
    fn missing_key_falls_back_to_default_then_to_key() {
        let t = sample_table();
        // French missing -> English fallback.
        assert_eq!(t.lookup("menu.quit", "fr"), "Quit");
        assert_eq!(t.lookup("elder.ask_help", "fr"), "How can I help?");
        // Missing everywhere -> the key itself, never blank.
        assert_eq!(t.lookup("no.such.key", "fr"), "no.such.key");
        assert_eq!(t.lookup("no.such.key", "en"), "no.such.key");
        // Unknown language -> default-language fallback.
        assert_eq!(t.lookup("menu.new_game", "de"), "New Game");
    }

    #[test]
    fn adding_a_language() {
        let mut t = StringsTable::new();
        assert_eq!(t.language_options(), vec![("en".to_string(), "English".to_string())]);
        t.add_language("ja").unwrap();
        assert!(t.language_options().iter().any(|(c, n)| c == "ja" && n == "Japanese"));
        // Duplicate and invalid codes are clean errors.
        assert!(matches!(t.add_language("ja"), Err(LocalizationError::LanguageExists(_))));
        assert!(matches!(t.add_language("EN"), Err(LocalizationError::InvalidCode(_))));
        assert!(matches!(t.add_language(""), Err(LocalizationError::InvalidCode(_))));
        // Setting a string in an unknown language errors; removing the
        // default is refused; removing a real one works and resets the
        // active language if it was active.
        assert!(matches!(t.set("xx", "k", "v"), Err(LocalizationError::UnknownLanguage(_))));
        assert!(t.remove_language("en").is_err());
        t.swap_language("ja").unwrap();
        t.remove_language("ja").unwrap();
        assert_eq!(t.active_language, "en");
    }

    #[test]
    fn swap_changes_the_returned_strings() {
        let mut t = sample_table();
        assert_eq!(t.lookup_active("menu.new_game"), "New Game");
        t.swap_language("fr").unwrap();
        assert_eq!(t.lookup_active("menu.new_game"), "Nouvelle partie");
        // UI swap: the same keys now resolve in French, with fallback
        // for the untranslated one.
        let ui = t.localize_ui(&["menu.new_game", "menu.quit"]);
        assert_eq!(ui["menu.new_game"], "Nouvelle partie");
        assert_eq!(ui["menu.quit"], "Quit");
        // Swap back restores English.
        t.swap_language("en").unwrap();
        assert_eq!(t.lookup_active("menu.new_game"), "New Game");
        // Swapping to an unknown language is a clean error.
        assert!(matches!(t.swap_language("xx"), Err(LocalizationError::UnknownLanguage(_))));
    }

    #[test]
    fn swap_changes_dialogue_text_read_only() {
        let mut t = sample_table();
        let tree = sample_tree();
        // English: literal text unchanged.
        let en = t.localize_tree(&tree);
        assert_eq!(en.nodes[0].text, "Welcome, traveller.");
        assert_eq!(en.nodes[0].choices[0].label, "How can I help?");
        // French: node text swaps, untranslated choice falls back to English.
        t.swap_language("fr").unwrap();
        let fr = t.localize_tree(&tree);
        assert_eq!(fr.nodes[0].text, "Bienvenue, voyageur.");
        assert_eq!(fr.nodes[0].choices[0].label, "How can I help?");
        // The original tree is untouched (read-only integration).
        assert_eq!(tree.nodes[0].text, "Welcome, traveller.");
        assert_eq!(tree.nodes[0].choices[0].label, "How can I help?");
        // Structure is untouched: ids, conditions, effects survive.
        assert_eq!(fr.nodes[0].id, "greet");
        assert_eq!(fr.nodes[0].choices[0].id, "ask_help");
    }

    #[test]
    fn serde_round_trip() {
        let t = sample_table();
        let json = serde_json::to_string_pretty(&t).unwrap();
        let back: StringsTable = serde_json::from_str(&json).unwrap();
        assert_eq!(t, back);
        assert_eq!(back.lookup("menu.new_game", "fr"), "Nouvelle partie");
        assert_eq!(back.all_keys().len(), 4);
    }
}
