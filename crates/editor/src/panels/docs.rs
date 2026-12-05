//! Docs panel (SPEC 3j — built-in docs to teach devs).
//!
//! An in-editor docs system — searchable, OFFLINE, bundled with
//! the engine, no internet needed (see the `docs` crate: 9 bundled
//! pages, `search_docs` + `help_for_api` + `run_doc_examples`).
//! This panel is the editor UI over that crate:
//!
//! - searchable offline bundled docs (search box over
//!   [`docs::search_docs`], ranked, snippet preview per hit),
//! - page list + section list + section body when no query,
//! - the body of the selected section as text rows.
//!
//! The panel never parses Markdown and never owns content: it
//! renders what `docs` returns (`DocSection { page_title, title,
//! body, score }`).
//!
//! ## Chat seam — "how do I…" quotes the relevant doc section
//!
//! [`docs_answer_for`] answers a chat message from the bundled
//! docs when it looks like a docs question (see the function docs
//! for the exact rule) and [`format_docs_quote`] formats the
//! quote. The coordinator wires ONE branch into
//! `ChatSession::send` in `chat.rs`, right after the AI-assist
//! gate and before the BYOK loop — the docs answer is a normal
//! turn (user message + assistant reply stay in history) and
//! costs no BYOK call:
//!
//! ```rust,ignore
//! // crates/editor/src/chat.rs — ChatSession::send, after the
//! // ai-assist gate block, before `let mut turn = ChatTurn::default();`
//! if let Some(quote) = crate::panels::docs::docs_answer_for(text) {
//!     self.messages.push(ChatMessage::assistant(&quote));
//!     let mut turn = ChatTurn::default();
//!     turn.reply = quote;
//!     return Ok(turn);
//! }
//! ```
//!
//! ## Script-panel seam — context help on the API under the cursor
//!
//! [`context_help_for_token`] is `docs::help_for_api` with a
//! friendlier input (a raw token), and [`word_at`] extracts the
//! identifier under a byte offset in the open buffer. The
//! coordinator wires one call into the script panel's render /
//! cursor handling in `script_panel.rs` (the script panel has no
//! cursor tracking yet — when it gains one, the call is):
//!
//! ```rust,ignore
//! // crates/editor/src/script_panel.rs — where the open buffer's
//! // cursor word is known (cursor tracking is shell follow-up):
//! if let Some(word) = crate::panels::docs::word_at(&open.contents, cursor_byte) {
//!     let help = crate::panels::docs::context_help_for_token(&word);
//!     // Render help.map(|s| s.body) as context help, or nothing
//!     // when None — never invent help text.
//! }
//! ```
//!
//! ## Shell insertion (coordinator)
//!
//! ```rust,ignore
//! // crates/editor/Cargo.toml — the editor has no docs dependency
//! // today; add:
//! //   [dependencies.docs]
//! //   path = "../docs"
//! // crates/editor/src/state.rs — field on EditorState:
//! pub docs_panel: crate::panels::docs::DocsPanelState,
//! // EditorState::new — init:
//! docs_panel: crate::panels::docs::DocsPanelState::default(),
//! // crates/editor/src/shell.rs — render_right, below the scripts
//! // panel:
//! .child(crate::panels::docs::render_docs_panel(cx, &self.editor.docs_panel))
//! ```

use crate::panels::{Panel, PanelAction, PanelRow};
#[cfg(feature = "gpui")]
use crate::panels::render_panel;
use docs::{DocPage, DocSection};
use std::cell::RefCell;
use std::rc::Rc;

#[cfg(feature = "gpui")]
use gpui::{Context, Div, FocusHandle, Stateful};
#[cfg(feature = "gpui")]
use crate::shell::EditorView;

/// Maximum search results shown in the panel.
pub const MAX_RESULTS: usize = 8;
/// Maximum body lines shown for the selected section.
pub const MAX_BODY_LINES: usize = 12;

/// Does this chat message look like a docs question? "how do I…",
/// "how to…", "how do you…", "what is…", "what does…", "why…",
/// "where…", or anything ending in `?`.
fn looks_like_docs_question(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    lower.starts_with("how do i")
        || lower.starts_with("how to")
        || lower.starts_with("how do you")
        || lower.starts_with("what is")
        || lower.starts_with("what does")
        || lower.starts_with("why ")
        || lower.starts_with("where ")
        || lower.starts_with("when ")
        || lower.ends_with('?')
}

/// Answer a chat message from the bundled offline docs, or `None`
/// when the message is not a docs question or nothing matches well
/// enough to quote.
///
/// Rule: the message must look like a question ("how do I…",
/// "what is…", "…?") AND the top `search_docs` hit must score
/// >= 6 (one heading hit, or several body hits). Bare statements
/// ("make the hero jump higher") always go to the LLM instead:
/// `search_docs` scores stopwords like "the" too, so a score-only
/// rule would quote docs for ordinary chat. The quote is
/// [`format_docs_quote`] of the top hit — one section only, so the
/// chat never pastes a whole page.
pub fn docs_answer_for(text: &str) -> Option<String> {
    if !looks_like_docs_question(text) {
        return None;
    }
    let hits = docs::search_docs(text);
    let top = hits.into_iter().next()?;
    if top.score < 6 {
        return None;
    }
    Some(format_docs_quote(&top))
}

/// Format one doc section as a chat quote: page + section + body
/// (body capped so the chat never pastes a whole page).
pub fn format_docs_quote(section: &DocSection) -> String {
    let body: String = section
        .body
        .lines()
        .filter(|line| !line.trim().is_empty())
        .take(20)
        .collect::<Vec<_>>()
        .join("\n");
    let body = if body.chars().count() > 1200 {
        let mut short: String = body.chars().take(1200).collect();
        short.push_str("\n…");
        short
    } else {
        body
    };
    format!(
        "From the bundled docs — {} › {}:\n{body}",
        section.page_title, section.title
    )
}

/// Context help for an API / statement name: the best doc section
/// for a Lua global (`create_object`), a Basic statement
/// (`SET PHYSICS`) or a property key (`mass`), or `None` when no
/// doc covers the name — the panel must show that honestly, never
/// invent help text.
pub fn context_help_for_token(token: &str) -> Option<DocSection> {
    let token = token.trim();
    if token.is_empty() {
        return None;
    }
    docs::help_for_api(token)
}

/// The identifier under a byte offset in source text: the maximal
/// run of `[A-Za-z0-9_]` around the offset, or `None` when the
/// offset is not on / next to an identifier character. (Basic
/// multi-word statements like `SET PHYSICS` are passed to
/// [`context_help_for_token`] whole by the shell once it tracks
/// them; this helper covers the single-word case.)
/// The identifier at the cursor: the maximal `[A-Za-z0-9_]`
/// run containing `byte_offset`, or — when the cursor sits just
/// past an identifier (on `(`, whitespace, `=` …) — the identifier
/// immediately to its left, so `help` on `move_hero()` with the
/// cursor on `(` still finds `move_hero`. The leftward scan never
/// crosses a newline, so a cursor at a line start finds nothing
/// rather than the previous line's last word. Returns `None`
/// when there is no identifier at or immediately before the
/// cursor.
pub fn word_at(source: &str, byte_offset: usize) -> Option<String> {
    if source.is_empty() {
        return None;
    }
    let offset = byte_offset.min(source.len());
    let is_ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let bytes = source.as_bytes();
    // End of the word: if the cursor is on an identifier, expand
    // right to its end; otherwise step left over non-identifier
    // chars (but never across a newline) to the end of the
    // identifier just before the cursor.
    let mut end = offset;
    if end < bytes.len() && is_ident(bytes[end] as char) {
        while end < bytes.len() && is_ident(bytes[end] as char) {
            end += 1;
        }
    } else {
        while end > 0 && !is_ident(bytes[end - 1] as char) && bytes[end - 1] != b'\n' {
            end -= 1;
        }
    }
    // Step back over the identifier itself.
    let mut start = end;
    while start > 0 && is_ident(bytes[start - 1] as char) {
        start -= 1;
    }
    if start == end {
        return None;
    }
    Some(source[start..end].to_string())
}

#[derive(Debug)]
struct Inner {
    query: String,
    /// Selected page id, when browsing (no query).
    page: Option<&'static str>,
    /// Selected section (page id, section title).
    section: Option<(String, String)>,
    status: String,
    #[cfg(feature = "gpui")]
    search_focus: Option<FocusHandle>,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            query: String::new(),
            page: None,
            section: None,
            status: format!("{} bundled pages · offline — no internet needed.", docs::all_pages().len()),
            #[cfg(feature = "gpui")]
            search_focus: None,
        }
    }
}

/// The Docs panel's state. The shell owns one of these inside
/// [`crate::state::EditorState`] (`docs_panel`).
#[derive(Debug, Clone, Default)]
pub struct DocsPanelState {
    inner: Rc<RefCell<Inner>>,
}

impl DocsPanelState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Status line.
    pub fn status_line(&self) -> String {
        self.inner.borrow().status.clone()
    }

    /// Current search query.
    pub fn query(&self) -> String {
        self.inner.borrow().query.clone()
    }

    /// Search results for the current query (ranked, top hit
    /// first). Empty when the query is empty.
    pub fn results(&self) -> Vec<DocSection> {
        let query = self.inner.borrow().query.clone();
        docs::search_docs(&query)
            .into_iter()
            .take(MAX_RESULTS)
            .collect()
    }

    /// All bundled pages, in panel order.
    pub fn pages(&self) -> Vec<DocPage> {
        docs::all_pages()
    }

    /// The selected section, if any.
    pub fn selected_section(&self) -> Option<DocSection> {
        let inner = self.inner.borrow();
        let (page_id, title) = inner.section.clone()?;
        docs::all_sections()
            .into_iter()
            .find(|s| s.page_id == page_id && s.title == title)
    }

    fn select_section(&self, page_id: &str, title: &str) {
        let mut inner = self.inner.borrow_mut();
        inner.section = Some((page_id.to_string(), title.to_string()));
        inner.page = Some(
            docs::all_pages()
                .iter()
                .find(|p| p.id == page_id)
                .map(|p| p.id)
                .unwrap_or("getting-started"),
        );
    }
}

impl Panel for DocsPanelState {
    fn title(&self) -> String {
        "Docs — offline, bundled".into()
    }

    fn rows(&self) -> Vec<PanelRow> {
        let inner = self.inner.borrow();
        let mut rows = vec![
            PanelRow::Text(inner.status.clone()),
            PanelRow::Input {
                id: "docs-query".into(),
                label: "Search docs".into(),
                value: inner.query.clone(),
                placeholder: "how do I save my game…".into(),
            },
        ];
        if !inner.query.trim().is_empty() {
            let results: Vec<DocSection> =
                docs::search_docs(&inner.query).into_iter().take(MAX_RESULTS).collect();
            if results.is_empty() {
                rows.push(PanelRow::Text(
                    "No bundled doc covers that — try different words.".into(),
                ));
            }
            for section in results {
                let snippet = section.snippet(&inner.query);
                rows.push(PanelRow::Select {
                    id: format!("result:{}:{}", section.page_id, section.title),
                    label: format!("{} — {}", section.title, snippet),
                    selected: inner.section.as_ref().map(|(p, t)| p == section.page_id && t == &section.title).unwrap_or(false),
                });
            }
        } else {
            for page in docs::all_pages() {
                rows.push(PanelRow::Select {
                    id: format!("page:{}", page.id),
                    label: page.title.to_string(),
                    selected: inner.page == Some(page.id),
                });
                if inner.page == Some(page.id) {
                    for section in docs::all_sections()
                        .into_iter()
                        .filter(|s| s.page_id == page.id)
                    {
                        rows.push(PanelRow::Select {
                            id: format!("result:{}:{}", section.page_id, section.title),
                            label: format!("  {}", section.title),
                            selected: inner
                                .section
                                .as_ref()
                                .map(|(p, t)| p == section.page_id && t == &section.title)
                                .unwrap_or(false),
                        });
                    }
                }
            }
        }
        if let Some((page_id, title)) = &inner.section {
            if let Some(section) = docs::all_sections()
                .into_iter()
                .find(|s| &s.page_id == page_id && &s.title == title)
            {
                rows.push(PanelRow::Header(format!(
                    "{} › {}",
                    section.page_title, section.title
                )));
                let mut shown = 0;
                for line in section.body.lines() {
                    let line = line.trim();
                    if line.is_empty() {
                        continue;
                    }
                    rows.push(PanelRow::Text(line.chars().take(120).collect()));
                    shown += 1;
                    if shown >= MAX_BODY_LINES {
                        rows.push(PanelRow::Text("… (open the page for the rest)".into()));
                        break;
                    }
                }
            }
        }
        rows
    }

    fn apply(&self, action: PanelAction) {
        match action {
            PanelAction::Select(id) => {
                if let Some(page_id) = id.strip_prefix("page:") {
                    let mut inner = self.inner.borrow_mut();
                    inner.page = docs::all_pages()
                        .iter()
                        .find(|p| p.id == page_id)
                        .map(|p| p.id);
                    inner.section = None;
                } else if let Some(rest) = id.strip_prefix("result:") {
                    if let Some((page_id, title)) = rest.split_once(':') {
                        self.select_section(page_id, title);
                    }
                }
            }
            PanelAction::SetText { id, value } => {
                if id == "docs-query" {
                    let mut inner = self.inner.borrow_mut();
                    inner.query = value;
                    inner.section = None;
                }
            }
            _ => {}
        }
    }

    #[cfg(feature = "gpui")]
    fn input_focus(
        &self,
        id: &str,
        cx: &mut Context<EditorView>,
    ) -> Option<FocusHandle> {
        if id != "docs-query" {
            return None;
        }
        let mut inner = self.inner.borrow_mut();
        if inner.search_focus.is_none() {
            inner.search_focus = Some(cx.focus_handle());
        }
        inner.search_focus.clone()
    }
}

/// Render the Docs panel (GPUI desktop shell). See the module docs
/// for the shell insertion lines.
#[cfg(feature = "gpui")]
pub fn render_docs_panel(cx: &mut Context<EditorView>, panel: &DocsPanelState) -> Stateful<Div> {
    render_panel(cx, "docs", panel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_list_has_all_nine_bundled_pages() {
        let panel = DocsPanelState::new();
        assert_eq!(panel.pages().len(), 9);
        let rows = panel.rows();
        assert!(rows.iter().any(|r| matches!(r, PanelRow::Select { label, .. } if label.contains("Getting Started"))));
        assert!(rows.iter().any(|r| matches!(r, PanelRow::Select { label, .. } if label.contains("Cookbook — Save System"))));
    }

    #[test]
    fn search_returns_ranked_hits_with_snippets() {
        let panel = DocsPanelState::new();
        panel.apply(PanelAction::SetText {
            id: "docs-query".into(),
            value: "save my game".into(),
        });
        let results = panel.results();
        assert!(!results.is_empty(), "save query must hit the cookbook");
        assert_eq!(results[0].page_id, "cookbook-save");
        assert!(panel.rows().iter().any(|r| matches!(r, PanelRow::Select { label, .. } if label.contains("Save System") || label.contains("save"))));
    }

    #[test]
    fn selecting_a_result_shows_its_body() {
        let panel = DocsPanelState::new();
        panel.apply(PanelAction::SetText {
            id: "docs-query".into(),
            value: "save my game".into(),
        });
        let top = panel.results()[0].clone();
        panel.apply(PanelAction::Select(format!(
            "result:{}:{}",
            top.page_id, top.title
        )));
        let selected = panel.selected_section().expect("section selected");
        assert_eq!(selected.page_id, "cookbook-save");
        assert!(!selected.body.trim().is_empty());
        assert!(panel.rows().iter().any(|r| matches!(r, PanelRow::Header(_))));
    }

    #[test]
    fn browsing_a_page_lists_its_sections() {
        let panel = DocsPanelState::new();
        panel.apply(PanelAction::Select("page:lua-guide".into()));
        let rows = panel.rows();
        assert!(rows.iter().any(|r| matches!(r, PanelRow::Select { label, .. } if label.trim_start().starts_with("Lua"))));
    }

    #[test]
    fn chat_answers_a_how_do_i_question_from_the_docs() {
        let answer = docs_answer_for("how do I save my game").expect("quoted from the docs");
        assert!(answer.contains("cookbook-save") || answer.contains("Save System"), "quote names its page: {answer}");
        assert!(answer.contains("From the bundled docs"), "quote is labelled as docs");
    }

    #[test]
    fn chat_does_not_answer_small_talk() {
        assert!(docs_answer_for("hello there").is_none());
        assert!(docs_answer_for("thanks!").is_none());
        assert!(docs_answer_for("make the hero jump higher").is_none(), "not a docs question and no strong match");
    }

    #[test]
    fn chat_quotes_the_top_hit_only() {
        let answer = docs_answer_for("how do I move the hero").expect("movement is documented");
        assert!(answer.starts_with("From the bundled docs — "));
        assert!(answer.matches("›").count() == 1, "exactly one section quoted");
    }

    #[test]
    fn context_help_finds_a_lua_global() {
        let help = context_help_for_token("create_object").expect("documented Lua global");
        assert!(!help.body.is_empty());
        assert!(context_help_for_token("definitely_not_an_api_xyz").is_none());
        assert!(context_help_for_token("").is_none());
    }

    #[test]
    fn word_at_extracts_the_identifier_under_the_cursor() {
        assert_eq!(word_at("create_object(hero)", 4).as_deref(), Some("create_object"));
        assert_eq!(word_at("create_object(hero)", 13).as_deref(), Some("create_object"));
        assert_eq!(word_at("local x = move_hero()", 18).as_deref(), Some("move_hero"));
        assert_eq!(word_at("local x = 5", 9).as_deref(), Some("x"));
        assert_eq!(word_at("   ", 1), None);
        assert_eq!(word_at("", 0), None);
    }

    #[test]
    fn quote_body_is_capped() {
        let section = docs::all_sections()
            .into_iter()
            .max_by_key(|s| s.body.len())
            .expect("sections exist");
        let quote = format_docs_quote(&section);
        assert!(quote.chars().count() <= 1400, "quote stays short");
    }
}
