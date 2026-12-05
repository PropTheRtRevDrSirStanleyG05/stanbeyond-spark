//! Panel rendering for the mod browser (launch item 8) —
//! framework-free render model.
//!
//! The editor's GPUI shell (desktop) and wgpu UI (Android) render
//! panels; this crate must not depend on either framework. So this
//! module turns [`ModBrowserState`] into a plain [`PanelView`]
//! (title, search echo, catalog status, one [`PanelRow`] per
//! listing with its trust info and the actions the UI offers) plus
//! a plain-text rendering ([`render_panel_text`]) the shells can
//! reuse for logs, tests, and the Android text fallback. The shells
//! map `PanelView` onto their own widgets — they never re-derive
//! trust or installability from a catalog entry themselves.
//!
//! Trust rules, restated where the UI can see them: a community
//! listing is NEVER shown as verified ([`PanelRow::verified`] is
//! always `false`); native packs always need the explicit opt-in
//! confirmation ([`PanelAction::ConfirmEnableNative`] carries the
//! [`NATIVE_TRUST_WARNING`]); nothing here fetches anything —
//! [`PanelAction::FetchRemoteCatalog`] is the user's explicit
//! fetch, and the state only performs it when the shell calls
//! `ModBrowserState::fetch_remote_catalog`.
//!
//! # Insertion spec for the coordinator (shell wiring — NOT done here)
//!
//! This module is deliberately NOT wired into `crates/editor`:
//! the shell owns the wiring. The exact insertion (see also
//! [`PANEL_INSERTION_SPEC`]):
//!
//! 1. Desktop (GPUI shell, `crates/editor/src/shell.rs`): in the
//!    tab render for the Mod Browser tab, replace the
//!    `ModBrowserPanel` state-only usage with:
//!    ```rust,ignore
//!    let view = mod_browser::panel::render_panel(
//!        &panel.browser, &panel.search_query, panel.search_domain.as_deref(), &panel.search_tags,
//!    );
//!    // One row widget per view.rows entry: name + version +
//!    // trust line (see PanelRow::trust_line), Install/Uninstall
//!    // button (PanelAction::Install / ::Uninstall), enabled
//!    // checkbox (PanelAction::SetEnabled; native + unconfirmed
//!    // shows NATIVE_TRUST_WARNING and calls
//!    // PanelAction::ConfirmEnableNative instead).
//!    // Header: search box (PanelAction::Search), remote-URL box
//!    // (PanelAction::SetRemoteUrl), Fetch button
//!    // (PanelAction::FetchRemoteCatalog), view.last_fetch +
//!    // view.catalog_errors lines.
//!    ```
//!    The `panel` there is the editor's `ModBrowserPanel`
//!    (`crates/editor/src/mod_browser_panel.rs`); it needs three
//!    new state fields the shell owns — `search_query: String`,
//!    `search_domain: Option<String>`, `search_tags: Vec<String>`
//!    — defaulting to empty/`None`/empty.
//! 2. Android (wgpu UI, `crates/editor/src/android_ui.rs` or the
//!    Android tab render): same `render_panel` call; render the
//!    rows with the wgpu text/button widgets, or fall back to
//!    [`render_panel_text`] for the text-only view. Same actions,
//!    same trust line.
//! 3. Action dispatch (both shells): match on [`PanelAction`] and
//!    call the existing `ModBrowserPanel` methods — `install`,
//!    `uninstall`, `set_enabled`, `confirm_enable_native`,
//!    `fetch_remote_catalog`, `set_remote_url`, `refresh` — then
//!    re-render with `render_panel`. No new browser-crate API is
//!    needed for the wiring.

use crate::browser::{ModBrowserState, NATIVE_TRUST_WARNING};
use crate::catalog::CatalogEntry;

/// The whole rendered Mod Browser panel: everything a shell needs
/// to draw the tab, with no framework types in it.
#[derive(Debug, Clone)]
pub struct PanelView {
    /// Panel title, e.g. `"Mod Browser"`.
    pub title: String,
    /// The search query the view was rendered for (echoed so the
    /// shell can keep its search box in sync).
    pub query: String,
    /// Optional domain filter the view was rendered for.
    pub domain: Option<String>,
    /// Tags the view was rendered for.
    pub tags: Vec<String>,
    /// How many catalogs are loaded (local first, remote last).
    pub catalog_count: usize,
    /// Non-fatal problems found while loading catalogs.
    pub catalog_errors: Vec<String>,
    /// User-configured remote catalog URL, if any.
    pub remote_url: Option<String>,
    /// What the last explicit remote fetch did, if any.
    pub last_fetch: Option<String>,
    /// Name of a native mod awaiting explicit user confirmation,
    /// with the trust warning to show, if any.
    pub pending_native_confirm: Option<(String, String)>,
    /// One row per listing matching the query/filters.
    pub rows: Vec<PanelRow>,
    /// Shown when `rows` is empty (no listings, or no match).
    pub empty_state: String,
}

/// One listing row: a catalog entry (or an installed mod with no
/// catalog entry) plus installed state, trust info, and the actions
/// the UI offers for it.
#[derive(Debug, Clone)]
pub struct PanelRow {
    /// Catalog entry id (stable; use for install/select actions).
    pub id: String,
    /// Display name.
    pub name: String,
    /// Pack version from the catalog (or installed manifest).
    pub version: String,
    /// Author, when the catalog names one.
    pub author: String,
    /// Short description, when the catalog has one.
    pub description: String,
    /// Domain, when the catalog sets one.
    pub domain: Option<String>,
    /// Tags from the catalog.
    pub tags: Vec<String>,
    /// Pack licence, when the catalog sets one.
    pub license: Option<String>,
    /// True when a mod with this entry's name is installed.
    pub installed: bool,
    /// Version of the installed mod, if installed.
    pub installed_version: Option<String>,
    /// Whether the installed copy is enabled, if installed.
    pub installed_enabled: Option<bool>,
    /// Mod source (`json` / `native` / `wasm` / `lua` / `basic`).
    pub trust_source: String,
    /// True when the source is sandboxed (JSON/WASM/Lua/Basic).
    pub trust_sandboxed: bool,
    /// True when enabling needs explicit opt-in (native packs).
    pub trust_requires_opt_in: bool,
    /// ALWAYS false for community listings — there is no
    /// verification pipeline, and none is claimed.
    pub verified: bool,
    /// Provenance label, e.g. `local catalog mods/community/mods.json`
    /// or `remote catalog https://example.com/catalog.json`.
    pub trust_origin: String,
    /// One-line trust summary for the row, e.g.
    /// `"json · sandboxed · not verified · local catalog …"`.
    pub trust_line: String,
    /// True when the entry can actually be installed (a local file
    /// or a download URL is given). Browse-only entries show an
    /// install action that is disabled.
    pub installable: bool,
    /// Actions the UI offers for this row, in display order.
    pub actions: Vec<PanelAction>,
}

/// An action the shell performs when the user acts on the panel.
/// The shell dispatches each variant to the existing
/// `ModBrowserPanel` / `ModBrowserState` methods (see the module
/// docs) and then re-renders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PanelAction {
    /// Install the pack with this id (or display name).
    Install { id_or_name: String },
    /// Uninstall the installed mod with this name.
    Uninstall { name: String },
    /// Request to set the installed mod's enabled checkbox.
    /// Native mods without confirmation return NeedsConfirmation;
    /// the shell then shows the warning and dispatches
    /// `ConfirmEnableNative` instead.
    SetEnabled { name: String, enabled: bool },
    /// Apply the native enable after the user confirmed the trust
    /// warning. `warning` is the exact text that was shown.
    ConfirmEnableNative { name: String, warning: String },
    /// Fetch the configured remote catalog (explicit user action).
    FetchRemoteCatalog,
    /// Set (or clear with `None`) the remote catalog URL.
    SetRemoteUrl { url: Option<String> },
    /// Re-scan installed mods and reload local catalogs.
    Refresh,
    /// Update the search query (shell state; re-render).
    Search { query: String },
}

/// Render the panel for `state` with the given search query,
/// optional domain filter, and required tags. Pure: reads the
/// state, fetches nothing, changes nothing.
pub fn render_panel(
    state: &ModBrowserState,
    query: &str,
    domain: Option<&str>,
    tags: &[&str],
) -> PanelView {
    let mut rows: Vec<PanelRow> = Vec::new();
    for listing in state.listings() {
        if !listing_matches(&listing.entry, query, domain, tags) {
            continue;
        }
        let trust_line = format!(
            "{} · {} · {} · {}",
            listing.trust.source_label(),
            if listing.trust.sandboxed {
                "sandboxed"
            } else {
                "native code"
            },
            "not verified",
            listing.trust.origin,
        );
        let mut actions = Vec::new();
        if listing.installed {
            actions.push(PanelAction::Uninstall {
                name: listing.entry.name.clone(),
            });
            actions.push(PanelAction::SetEnabled {
                name: listing.entry.name.clone(),
                enabled: !listing.installed_enabled.unwrap_or(false),
            });
        } else if listing.entry.is_installable() {
            actions.push(PanelAction::Install {
                id_or_name: listing.entry.id.clone(),
            });
        }
        rows.push(PanelRow {
            id: listing.entry.id.clone(),
            name: listing.entry.name.clone(),
            version: listing.entry.version.clone(),
            author: listing.entry.author.clone(),
            description: listing.entry.description.clone(),
            domain: listing.entry.domain.clone(),
            tags: listing.entry.tags.clone(),
            license: listing.entry.license.clone(),
            installed: listing.installed,
            installed_version: listing.installed_version.clone(),
            installed_enabled: listing.installed_enabled,
            trust_source: listing.trust.source_label(),
            trust_sandboxed: listing.trust.sandboxed,
            trust_requires_opt_in: listing.trust.requires_opt_in,
            verified: listing.trust.verified,
            trust_origin: listing.trust.origin.clone(),
            trust_line,
            installable: listing.entry.is_installable(),
            actions,
        });
    }
    let empty_state = if state.catalogs.is_empty() && state.listings().is_empty() {
        "No mods found. Drop a catalog JSON file into mods/community/ or set a remote catalog URL, then Fetch.".to_string()
    } else if rows.is_empty() {
        "No listings match this search.".to_string()
    } else {
        String::new()
    };
    PanelView {
        title: "Mod Browser".to_string(),
        query: query.to_string(),
        domain: domain.map(|d| d.to_string()),
        tags: tags.iter().map(|t| t.to_string()).collect(),
        catalog_count: state.catalogs.len(),
        catalog_errors: state.catalog_errors.clone(),
        remote_url: state.remote_url.clone(),
        last_fetch: state.last_fetch.clone(),
        pending_native_confirm: state
            .pending_native_confirm
            .clone()
            .map(|name| (name, NATIVE_TRUST_WARNING.to_string())),
        rows,
        empty_state,
    }
}

/// Does this catalog entry match the panel's query/filters? Same
/// matching as [`ModBrowserState::search`]: query substring over
/// id/name/author/description/tags, exact domain, all tags.
fn listing_matches(entry: &CatalogEntry, query: &str, domain: Option<&str>, tags: &[&str]) -> bool {
    entry.matches_query(query) && entry.matches_domain(domain) && entry.matches_tags(tags)
}

/// Plain-text rendering of a [`PanelView`]: one line per row plus
/// header/status lines. Used by tests, logs, and the Android
/// text-only fallback — never as a substitute for the widget UI
/// on desktop.
pub fn render_panel_text(view: &PanelView) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "{} ({} catalog(s))\n",
        view.title, view.catalog_count
    ));
    if let Some(url) = &view.remote_url {
        out.push_str(&format!("Remote catalog: {url}\n"));
    }
    if let Some(fetch) = &view.last_fetch {
        out.push_str(&format!("Last fetch: {fetch}\n"));
    }
    for err in &view.catalog_errors {
        out.push_str(&format!("Catalog error: {err}\n"));
    }
    if let Some((name, warning)) = &view.pending_native_confirm {
        out.push_str(&format!(
            "Awaiting native confirmation for: {name}\n{warning}\n"
        ));
    }
    if view.rows.is_empty() {
        out.push_str(&format!("{}\n", view.empty_state));
        return out;
    }
    for row in &view.rows {
        let state = if row.installed {
            match row.installed_enabled {
                Some(true) => "installed, enabled",
                Some(false) => "installed, disabled",
                None => "installed",
            }
        } else if row.installable {
            "available"
        } else {
            "browse-only"
        };
        out.push_str(&format!(
            "- {} v{} by {} [{state}] ({})\n  {}\n",
            row.name,
            row.version,
            if row.author.is_empty() {
                "(unknown author)"
            } else {
                &row.author
            },
            row.trust_line,
            if row.description.is_empty() {
                "(no description)"
            } else {
                &row.description
            },
        ));
    }
    out
}

/// Exact insertion spec for the coordinator (shell wiring). Same
/// text as the module docs — kept as a constant so the shell
/// worker can read it from code, not just from the docs.
pub const PANEL_INSERTION_SPEC: &str = "\
Mod Browser panel wiring (coordinator-owned, shell.rs / android_ui.rs):\n\
1. Desktop GPUI shell: in the Mod Browser tab render, call\n\
   mod_browser::panel::render_panel(&panel.browser, &panel.search_query,\n\
   panel.search_domain.as_deref(), &panel.search_tags) and draw one row\n\
   widget per view.rows (name + version + trust_line; Install/Uninstall\n\
   button; enabled checkbox). Header: search box, remote-URL box, Fetch\n\
   button, last_fetch + catalog_errors lines. Native enable without\n\
   confirmation shows NATIVE_TRUST_WARNING and dispatches\n\
   PanelAction::ConfirmEnableNative.\n\
2. Android wgpu UI: same render_panel call; rows with wgpu text/button\n\
   widgets, or render_panel_text for the text-only fallback.\n\
3. Dispatch PanelAction to the existing ModBrowserPanel methods\n\
   (install / uninstall / set_enabled / confirm_enable_native /\n\
   fetch_remote_catalog / set_remote_url / refresh), then re-render.\n\
The editor's ModBrowserPanel needs three new shell-owned state fields:\n\
search_query: String, search_domain: Option<String>,\n\
search_tags: Vec<String> (defaults empty / None / empty).";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::ModBrowserState;
    use std::path::PathBuf;

    fn fixture_dirs(tag: &str) -> (PathBuf, PathBuf, PathBuf) {
        let root =
            std::env::temp_dir().join(format!("stanbeyond-mod-panel-{tag}-{}", std::process::id()));
        let mods_dir = root.join("mods");
        let catalog_dir = mods_dir.join("community");
        std::fs::create_dir_all(&catalog_dir).unwrap();
        (root, mods_dir, catalog_dir)
    }

    fn write_catalog(catalog_dir: &std::path::Path) {
        let catalog = r#"{
            "catalog": "STANBEYOND Spark community mod catalog",
            "catalog_version": 1,
            "entries": [
                {"id": "golden-coin-pack", "name": "Golden Coin Pack",
                 "version": "1.0.0", "engine_version": "0.1.0",
                 "kind": "mod", "source": "json", "author": "Example Author",
                 "description": "Adds a golden coin pickup.",
                 "tags": ["coins", "pickup"], "domain": "gameplay",
                 "license": "MIT",
                 "file": "packs/golden-coin-pack.sbmod"},
                {"id": "native-pack", "name": "Native Pack",
                 "version": "2.0.0", "engine_version": "0.1.0",
                 "kind": "mod", "source": "native", "author": "Native Author",
                 "description": "A native-code pack.",
                 "tags": ["native"], "domain": "tools",
                 "license": "MIT",
                 "download_url": "https://example.com/packs/native-pack.sbmod"}
            ]
        }"#;
        std::fs::write(catalog_dir.join("mods.json"), catalog).unwrap();
    }

    #[test]
    fn panel_renders_rows_with_trust_lines_and_no_verified_claim() {
        let (root, mods_dir, catalog_dir) = fixture_dirs("rows");
        write_catalog(&catalog_dir);
        let state = ModBrowserState::new(mods_dir, catalog_dir);
        let view = render_panel(&state, "", None, &[]);
        assert_eq!(view.title, "Mod Browser");
        assert_eq!(view.rows.len(), 2, "both catalog entries must render");
        for row in &view.rows {
            assert!(!row.verified, "no listing is ever shown as verified");
            assert!(
                row.trust_line.contains("not verified"),
                "trust line must say not verified"
            );
            assert!(row.trust_line.contains(&row.trust_origin));
        }
        let coin = view
            .rows
            .iter()
            .find(|r| r.id == "golden-coin-pack")
            .unwrap();
        assert_eq!(coin.name, "Golden Coin Pack");
        assert!(coin.installable);
        assert!(coin.trust_sandboxed);
        assert!(!coin.trust_requires_opt_in);
        assert_eq!(
            coin.actions,
            vec![PanelAction::Install {
                id_or_name: "golden-coin-pack".to_string()
            }]
        );
        let native = view.rows.iter().find(|r| r.id == "native-pack").unwrap();
        assert!(!native.trust_sandboxed);
        assert!(native.trust_requires_opt_in);
        assert!(native.trust_line.contains("native code"));
        let text = render_panel_text(&view);
        assert!(text.contains("Golden Coin Pack"));
        assert!(text.contains("not verified"));
        assert!(text.contains("available"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn panel_search_and_domain_filters_match_browser_search() {
        let (root, mods_dir, catalog_dir) = fixture_dirs("filter");
        write_catalog(&catalog_dir);
        let state = ModBrowserState::new(mods_dir, catalog_dir);
        let view = render_panel(&state, "coin", None, &[]);
        assert_eq!(view.rows.len(), 1);
        assert_eq!(view.rows[0].id, "golden-coin-pack");
        let view = render_panel(&state, "", Some("tools"), &[]);
        assert_eq!(view.rows.len(), 1);
        assert_eq!(view.rows[0].id, "native-pack");
        let view = render_panel(&state, "zzz-no-match", None, &[]);
        assert!(view.rows.is_empty());
        assert_eq!(view.empty_state, "No listings match this search.");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn panel_empty_state_names_the_catalog_folder() {
        let (root, mods_dir, catalog_dir) = fixture_dirs("empty");
        let state = ModBrowserState::new(mods_dir, catalog_dir);
        let view = render_panel(&state, "", None, &[]);
        assert!(view.rows.is_empty());
        assert!(view.empty_state.contains("mods/community/"));
        assert!(render_panel_text(&view).contains("mods/community/"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn panel_insertion_spec_names_the_shell_wiring() {
        assert!(PANEL_INSERTION_SPEC.contains("shell.rs"));
        assert!(PANEL_INSERTION_SPEC.contains("render_panel"));
        assert!(PANEL_INSERTION_SPEC.contains("search_query"));
        assert!(PANEL_INSERTION_SPEC.contains("ConfirmEnableNative"));
    }
}
