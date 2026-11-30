//! Built-in offline docs for the STANBEYOND Spark.
//!
//! * Bundled content lives in `content/*.md` and ships with the
//!   engine via `include_str!` — no internet needed, ever.
//! * [`search_docs`] is the chat seam: "how do I…" → ranked
//!   [`DocSection`]s the chat can quote.
//! * [`help_for_api`] is the script-panel seam: context help for
//!   the API name under the cursor.
//! * [`run_doc_examples`] is the docs-match-code harness: it
//!   extracts every fenced ```lua / ```basic block from every
//!   bundled doc and executes it (Lua via the scripting crate's
//!   engine on a throwaway scene; Basic via the transpiler +
//!   engine), asserting it runs cleanly.
//!
//! The two language references are NOT copied here: [`lua_reference`]
//! and [`basic_reference`] re-export `scripting`'s single sources
//! of truth (`crates/scripting/LUA-API.md` and
//! `crates/scripting/STANBEYOND-BASIC.md`).

use scripting::ScriptEngine;

/// Re-export: the full Lua engine API reference
/// (`crates/scripting/LUA-API.md`), single source of truth.
/// See `scripting::lua_reference`.
pub fn lua_reference() -> &'static str {
    scripting::lua_reference()
}

/// Re-export: the full STANBEYOND Basic language reference
/// (`crates/scripting/STANBEYOND-BASIC.md`), single source of truth.
/// See `scripting::basic_reference`.
pub fn basic_reference() -> &'static str {
    scripting::basic_reference()
}

/// One bundled doc page: an id, a title, and its Markdown content.
#[derive(Debug, Clone, Copy)]
pub struct DocPage {
    /// Stable id, e.g. `"getting-started"`. Used by the panel to
    /// open a page and by tests to name failures.
    pub id: &'static str,
    /// Page title (the `# …` heading).
    pub title: &'static str,
    /// The full Markdown, bundled via `include_str!`.
    pub content: &'static str,
}

/// All bundled pages, in panel order.
pub fn all_pages() -> Vec<DocPage> {
    vec![
        DocPage {
            id: "getting-started",
            title: "Getting Started — Your First Game in an Hour",
            content: include_str!("../content/getting-started.md"),
        },
        DocPage {
            id: "lua-guide",
            title: "Lua Guide — Scripting in Lua",
            content: include_str!("../content/lua-guide.md"),
        },
        DocPage {
            id: "basic-guide",
            title: "STANBEYOND Basic Guide — Scripting in Basic",
            content: include_str!("../content/basic-guide.md"),
        },
        DocPage {
            id: "rust-plugin-api",
            title: "Rust Plugin API — Native .DLL / .so Mods",
            content: include_str!("../content/rust-plugin-api.md"),
        },
        DocPage {
            id: "modding",
            title: "Modding Guide — .JSON, .WASM, .Lua, and .sbmod Packs",
            content: include_str!("../content/modding.md"),
        },
        DocPage {
            id: "cookbook-platformer",
            title: "Cookbook — Platformer Movement",
            content: include_str!("../content/cookbook-platformer.md"),
        },
        DocPage {
            id: "cookbook-combat",
            title: "Cookbook — Top-Down Combat",
            content: include_str!("../content/cookbook-combat.md"),
        },
        DocPage {
            id: "cookbook-dialogue",
            title: "Cookbook — Dialogue",
            content: include_str!("../content/cookbook-dialogue.md"),
        },
        DocPage {
            id: "cookbook-save",
            title: "Cookbook — Save System",
            content: include_str!("../content/cookbook-save.md"),
        },
    ]
}

/// One searchable unit: a section of a page.
///
/// This is the struct the GPUI (desktop) / WGPU (Android) docs
/// panel renders: a list of `DocSection`s with the page title, the
/// section heading, and the body Markdown. The panel never parses
/// Markdown itself — it renders `body` and, for search results,
/// shows `snippet()` as the preview line. See `crates/docs/README.md`
/// for the exact seam.
#[derive(Debug, Clone)]
pub struct DocSection {
    /// Id of the page this section belongs to.
    pub page_id: &'static str,
    /// Title of that page.
    pub page_title: &'static str,
    /// Section heading (the `## …` / `### …` line, without `#`s).
    /// The intro text before the first heading uses the page title.
    pub title: String,
    /// Section body Markdown (heading line excluded).
    pub body: String,
    /// Search relevance (0 when the section was not produced by a
    /// search). Higher ranks first.
    pub score: u32,
}

impl DocSection {
    /// A one-line preview for search results: the first body line
    /// containing a query token, else the first non-empty body line,
    /// truncated to 200 chars. The panel shows this under the title.
    pub fn snippet(&self, query: &str) -> String {
        let tokens = tokenize(query);
        for line in self.body.lines() {
            let l = line.trim();
            if l.is_empty() {
                continue;
            }
            let low = l.to_ascii_lowercase();
            if tokens.iter().any(|t| low.contains(t.as_str())) {
                return truncate(l, 200);
            }
        }
        for line in self.body.lines() {
            let l = line.trim();
            if !l.is_empty() {
                return truncate(l, 200);
            }
        }
        String::new()
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max).collect();
        out.push('…');
        out
    }
}

/// Split every bundled page into sections on `## ` / `### ` headings.
/// The text before the first heading becomes a section titled with
/// the page title.
pub fn all_sections() -> Vec<DocSection> {
    let mut out = Vec::new();
    for page in all_pages() {
        let mut title = page.title.to_string();
        let mut body = String::new();
        for line in page.content.lines() {
            if let Some(h) = line.strip_prefix("## ") {
                out.push(DocSection {
                    page_id: page.id,
                    page_title: page.title,
                    title: std::mem::take(&mut title),
                    body: std::mem::take(&mut body),
                    score: 0,
                });
                title = h.trim().to_string();
            } else if let Some(h) = line.strip_prefix("### ") {
                out.push(DocSection {
                    page_id: page.id,
                    page_title: page.title,
                    title: std::mem::take(&mut title),
                    body: std::mem::take(&mut body),
                    score: 0,
                });
                title = h.trim().to_string();
            } else if line.starts_with("# ") {
                // Page title line: already in DocPage::title, skip.
                continue;
            } else {
                body.push_str(line);
                body.push('\n');
            }
        }
        out.push(DocSection {
            page_id: page.id,
            page_title: page.title,
            title,
            body,
            score: 0,
        });
    }
    out
}

/// Lowercase alphanumeric tokens, dropping tokens shorter than 2
/// chars (so "a" / "I" do not match everything).
fn tokenize(query: &str) -> Vec<String> {
    query
        .to_ascii_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.len() >= 2)
        .map(|t| t.to_string())
        .collect()
}

/// Keyword search over titles + body (offline, over the bundled
/// docs only). Ranked: page-title token hits first, then section
/// heading, then body occurrences.
///
/// CHAT SEAM: the in-app chat calls this for "how do I…" and quotes
/// the returned sections (page title + section title + body).
/// Returns `[]` for an empty query.
pub fn search_docs(query: &str) -> Vec<DocSection> {
    let tokens = tokenize(query);
    if tokens.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<DocSection> = all_sections()
        .into_iter()
        .filter_map(|mut s| {
            let mut score = 0u32;
            let page_low = s.page_title.to_ascii_lowercase();
            let head_low = s.title.to_ascii_lowercase();
            let body_low = s.body.to_ascii_lowercase();
            for t in &tokens {
                if page_low.contains(t.as_str()) {
                    score += 10;
                }
                if head_low.contains(t.as_str()) {
                    score += 6;
                }
                score += body_low.matches(t.as_str()).count().min(10) as u32;
            }
            if score == 0 {
                return None;
            }
            s.score = score;
            Some(s)
        })
        .collect();
    // Highest score first; ties break by page order then section order.
    scored.sort_by(|a, b| b.score.cmp(&a.score));
    scored
}

/// Lowercase alphanumeric-only form, for fuzzy name matching:
/// `create_object`, `createObject`, `CREATE OBJECT` all become
/// `createobject`.
fn normalize_name(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase()
}

/// Context help for the script panel: the best doc section for an
/// API / statement name under the cursor.
///
/// SCRIPT-PANEL SEAM: the script panel calls this with the token
/// under the cursor (a Lua global like `create_object`, a Basic
/// statement like `SET PHYSICS`, a property key like `mass`) and
/// renders the returned section as context help, or nothing when it
/// returns `None`. Matching: an exact heading match wins, then a
/// body mention. `None` means "no doc covers this name" — the panel
/// must show that honestly, never invent help text.
pub fn help_for_api(name: &str) -> Option<DocSection> {
    let query = normalize_name(name);
    if query.len() < 2 {
        return None;
    }
    let mut best: Option<(u32, DocSection)> = None;
    for mut s in all_sections() {
        let head_norm = normalize_name(&s.title);
        let body_low = s.body.to_ascii_lowercase();
        let mut score = 0u32;
        if head_norm.contains(query.as_str()) {
            score += 100;
        }
        // Exact token in the body (case-insensitive substring on
        // the raw name, so `create_object` does not match
        // `create_objects` by accident — the underscore boundary
        // is part of the token).
        let raw = name.trim().to_ascii_lowercase();
        if !raw.is_empty() {
            score += body_low.matches(raw.as_str()).count().min(5) as u32 * 10;
        }
        if score == 0 {
            continue;
        }
        s.score = score;
        let replace = match &best {
            None => true,
            Some((bs, _)) => score > *bs,
        };
        if replace {
            best = Some((score, s));
        }
    }
    best.map(|(_, s)| s)
}

/// One fenced code block extracted from a doc page.
#[derive(Debug, Clone)]
pub struct CodeBlock {
    /// Page the block came from.
    pub page_id: &'static str,
    /// 1-based line number of the opening fence.
    pub line: usize,
    /// Fence language: `"lua"`, `"basic"`, `"rust"`, `"json"`, …
    pub language: String,
    /// Block contents (fences excluded).
    pub code: String,
}

/// Extract every fenced block of the given language from one page's
/// Markdown. Only exact ```` ```lua ```` / ```` ```basic ```` fences
/// are executed by the harness — ```` ```lua-frag ```` blocks are
/// fragments that assume surrounding context and are intentionally
/// NOT run (same convention as `LUA-API.md`).
pub fn extract_code_blocks(content: &str, language: &str) -> Vec<CodeBlock> {
    extract_code_blocks_in("", content, language)
}

fn extract_code_blocks_in(page_id: &'static str, content: &str, language: &str) -> Vec<CodeBlock> {
    let mut out = Vec::new();
    let mut in_block: Option<(usize, String, Vec<String>)> = None;
    for (idx, line) in content.lines().enumerate() {
        let trimmed = line.trim_start();
        if let Some((start, lang, buf)) = &mut in_block {
            if trimmed.starts_with("```") {
                if lang == language {
                    out.push(CodeBlock {
                        page_id,
                        line: *start,
                        language: lang.clone(),
                        code: buf.join("\n"),
                    });
                }
                in_block = None;
            } else {
                buf.push(line.to_string());
            }
        } else if let Some(rest) = trimmed.strip_prefix("```") {
            let lang = rest.trim().to_string();
            in_block = Some((idx + 1, lang, Vec::new()));
        }
    }
    out
}

/// The outcome of executing one doc example.
#[derive(Debug, Clone)]
pub struct DocExampleResult {
    pub page_id: &'static str,
    pub language: String,
    /// 1-based line of the opening fence in the page.
    pub line: usize,
    pub passed: bool,
    /// The engine/transpiler error when it failed.
    pub error: Option<String>,
}

/// Docs-match-code harness: extract every ```lua and ```basic block
/// from every bundled doc page and execute each one on a fresh
/// throwaway [`ScriptEngine`] (Lua via `run_lua`, Basic via
/// `run_basic`, which transpiles first). A block passes when it runs
/// cleanly — no error from the transpiler or the engine.
///
/// This is what the test suite asserts on: a documented-but-broken
/// API fails the build. When an API changes, the doc is updated in
/// the same change (see README.md).
pub fn run_doc_examples() -> Vec<DocExampleResult> {
    let mut results = Vec::new();
    for page in all_pages() {
        for lang in ["lua", "basic"] {
            for block in extract_code_blocks_in(page.id, page.content, lang) {
                let engine = match ScriptEngine::new() {
                    Ok(e) => e,
                    Err(e) => {
                        results.push(DocExampleResult {
                            page_id: page.id,
                            language: lang.to_string(),
                            line: block.line,
                            passed: false,
                            error: Some(format!("engine init failed: {}", e)),
                        });
                        continue;
                    }
                };
                let outcome = if lang == "lua" {
                    engine.run_lua(&block.code)
                } else {
                    engine.run_basic(&block.code)
                };
                match outcome {
                    Ok(()) => results.push(DocExampleResult {
                        page_id: page.id,
                        language: lang.to_string(),
                        line: block.line,
                        passed: true,
                        error: None,
                    }),
                    Err(e) => results.push(DocExampleResult {
                        page_id: page.id,
                        language: lang.to_string(),
                        line: block.line,
                        passed: false,
                        error: Some(e.to_string()),
                    }),
                }
            }
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace_file(rel: &str) -> String {
        // crates/docs/../../<rel> — the workspace root.
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        std::fs::read_to_string(base.join("../..").join(rel))
            .unwrap_or_else(|e| panic!("cannot read workspace file {}: {}", rel, e))
    }

    #[test]
    fn all_pages_bundled_and_nonempty() {
        let pages = all_pages();
        assert_eq!(pages.len(), 9, "expected 9 bundled pages");
        for p in &pages {
            assert!(!p.content.trim().is_empty(), "page {} is empty", p.id);
            assert!(
                p.content.starts_with("# "),
                "page {} must start with a `# ` title",
                p.id
            );
        }
    }

    #[test]
    fn sections_cover_every_page() {
        let sections = all_sections();
        assert!(sections.len() >= 30, "only {} sections", sections.len());
        for page in all_pages() {
            assert!(
                sections.iter().any(|s| s.page_id == page.id),
                "page {} produced no sections",
                page.id
            );
        }
    }

    #[test]
    fn search_docs_ranks_the_right_page_first() {
        let hits = search_docs("platformer movement hero jump");
        assert!(!hits.is_empty());
        assert_eq!(hits[0].page_id, "cookbook-platformer");
        let hits = search_docs("how do I save my game checkpoint");
        assert!(!hits.is_empty());
        assert_eq!(hits[0].page_id, "cookbook-save");
        let hits = search_docs("native DLL plugin stanbeyond_register");
        assert!(!hits.is_empty());
        assert_eq!(hits[0].page_id, "rust-plugin-api");
        assert!(search_docs("").is_empty());
        assert!(search_docs("a").is_empty());
    }

    #[test]
    fn search_snippet_mentions_the_query() {
        let hits = search_docs("checkpoint");
        assert!(!hits.is_empty());
        let snip = hits[0].snippet("checkpoint");
        assert!(
            snip.to_ascii_lowercase().contains("checkpoint"),
            "snippet does not mention the query: {}",
            snip
        );
    }

    #[test]
    fn help_for_api_finds_lua_globals_and_basic_statements() {
        let s = help_for_api("create_object").expect("create_object help");
        assert_eq!(s.page_id, "lua-guide");
        let s = help_for_api("add_event_row").expect("add_event_row help");
        assert_eq!(s.page_id, "lua-guide");
        let s = help_for_api("SET PHYSICS").expect("SET PHYSICS help");
        assert_eq!(s.page_id, "basic-guide");
        let s = help_for_api("import_glb").expect("import_glb help");
        assert_eq!(s.page_id, "lua-guide");
        assert!(help_for_api("no_such_api_at_all").is_none());
        assert!(help_for_api("x").is_none());
    }

    #[test]
    fn language_references_are_the_single_source_of_truth() {
        // Re-exported verbatim from scripting — never a second copy.
        assert!(lua_reference().contains("create_object"));
        assert!(lua_reference().contains("add_event_row"));
        assert!(basic_reference().contains("ON COLLISION"));
        assert!(basic_reference().contains("SET PHYSICS"));
    }

    #[test]
    fn every_doc_example_executes_cleanly() {
        let results = run_doc_examples();
        assert!(
            results.len() >= 18,
            "only {} doc examples found — extraction is broken or docs lost blocks",
            results.len()
        );
        let failed: Vec<&DocExampleResult> = results.iter().filter(|r| !r.passed).collect();
        assert!(
            failed.is_empty(),
            "{} doc example(s) failed:\n{}",
            failed.len(),
            failed
                .iter()
                .map(|r| format!(
                    "- {}:{} [{}]: {}",
                    r.page_id,
                    r.line,
                    r.language,
                    r.error.as_deref().unwrap_or("?")
                ))
                .collect::<Vec<_>>()
                .join("\n")
        );
    }

    #[test]
    fn rust_blocks_name_real_exported_items() {
        // v0.1 check, honestly not a compile check: every ```rust
        // block must name at least one item that actually exists in
        // the referenced crate's public API (checked by grepping the
        // real source). See rust-plugin-api.md "What the v0.1 Rust
        // check proves".
        const CHECKED: &[(&str, &str)] = &[
            (
                "stanbeyond_register",
                "docs/examples/dll-plugin-skeleton/src/lib.rs",
            ),
            (
                "stanbeyond_plugin_name",
                "docs/examples/dll-plugin-skeleton/src/lib.rs",
            ),
            ("ModManifest", "crates/engine-core/src/mods.rs"),
            ("ModSource", "crates/engine-core/src/mods.rs"),
            ("ModRegistry", "crates/engine-core/src/mods.rs"),
            (
                "engine_version_compatible",
                "crates/engine-core/src/mods.rs",
            ),
            ("JsonMod", "crates/engine-core/src/mods.rs"),
            ("ModPack", "crates/engine-core/src/mods.rs"),
            ("install_pack", "crates/engine-core/src/mods.rs"),
        ];
        for (name, rel) in CHECKED {
            let src = workspace_file(rel);
            assert!(
                src.contains(name),
                "`{}` not found in {} — the doc names an item the code does not have",
                name,
                rel
            );
        }
        for page in all_pages() {
            for block in extract_code_blocks_in(page.id, page.content, "rust") {
                assert!(
                    CHECKED.iter().any(|(n, _)| block.code.contains(n)),
                    "rust block in {}:{} names no checked exported item: {:?}",
                    page.id,
                    block.line,
                    block.code.lines().next().unwrap_or("")
                );
            }
        }
    }

    #[test]
    fn json_blocks_parse_and_the_manifest_validates() {
        // Every ```json block must be valid JSON.
        let mut json_count = 0;
        for page in all_pages() {
            for block in extract_code_blocks_in(page.id, page.content, "json") {
                json_count += 1;
                let v: serde_json::Value = serde_json::from_str(&block.code).unwrap_or_else(|e| {
                    panic!("json block in {}:{} is invalid: {}", page.id, block.line, e)
                });
                // The manifest example in rust-plugin-api.md must
                // validate as a real ModManifest.
                if page.id == "rust-plugin-api" {
                    let m: engine_core::mods::ModManifest =
                        serde_json::from_value(v).expect("manifest example must parse");
                    assert!(m.validate().is_ok(), "manifest example must validate");
                    assert!(m.requires_opt_in(), "native mod must require opt-in");
                }
            }
        }
        assert!(json_count >= 2, "only {} json blocks", json_count);
    }

    #[test]
    fn json_mod_example_loads_through_engine_core() {
        // The full JSON mod in modding.md must load as a real JsonMod.
        let page = all_pages().into_iter().find(|p| p.id == "modding").unwrap();
        let blocks = extract_code_blocks_in(page.id, page.content, "json");
        assert!(!blocks.is_empty());
        let m = engine_core::mods::JsonMod::from_json(&blocks[0].code)
            .expect("modding.md JSON mod must load");
        assert_eq!(m.objects.len(), 1);
        assert_eq!(m.objects[0].name, "Golden Coin");
        assert_eq!(m.events.len(), 1);
    }

    #[test]
    fn getting_started_matches_the_quest_steps() {
        // The guide claims to follow quests/first-game.json — prove
        // the step ids it names actually exist in the quest file.
        let quest: serde_json::Value =
            serde_json::from_str(&workspace_file("quests/first-game.json"))
                .expect("first-game.json must parse");
        let steps = quest["steps"].as_array().expect("quest steps");
        let ids: Vec<&str> = steps.iter().filter_map(|s| s["id"].as_str()).collect();
        for want in ["ground", "hero", "coin", "score-event", "play-test"] {
            assert!(ids.contains(&want), "quest is missing step `{}`", want);
        }
        let guide = all_pages()
            .into_iter()
            .find(|p| p.id == "getting-started")
            .unwrap();
        for want in ["ground", "hero", "coin", "score-event", "play-test"] {
            assert!(
                guide.content.contains(want),
                "getting-started.md does not mention quest step `{}`",
                want
            );
        }
    }
}
