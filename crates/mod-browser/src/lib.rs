//! In-editor mod browser (launch item 8).
//!
//! Browse community `.sbmod` packs from inside the editor, install
//! them into `mods/`, and enable/disable them with checkboxes —
//! reusing the mod infrastructure instead of reinventing it:
//!
//! * Pack inspection + install (with traversal / overwrite guards)
//!   come from [`engine_core::mods`] (`ModPack::inspect`,
//!   `install_pack`, `ModManifest`, `ModRegistry`).
//! * The native-mod trust gate (opt-in per mod, never auto-run
//!   native code) mirrors the editor's Mods panel
//!   (`crates/editor/src/mods_panel.rs`): enabling a native mod
//!   returns [`EnableOutcome::NeedsConfirmation`] with the trust
//!   warning, and only [`ModBrowserState::confirm_enable_native`]
//!   applies it after explicit user confirmation.
//!
//! Sources — offline-first, no fetch on startup, no telemetry:
//! * **Local community catalogs**: JSON index files the user drops
//!   into `mods/community/` (see [`CommunityCatalog`] and the
//!   schema in `README.md`). Loaded on construction / refresh only.
//! * **Optional remote catalog**: a URL the user configures with
//!   [`ModBrowserState::set_remote_url`]. It is fetched ONLY when
//!   the user explicitly calls
//!   [`ModBrowserState::fetch_remote_catalog`] — never on startup,
//!   never in the background.
//!
//! Trust model (binding): a community listing is NEVER shown as
//! verified — [`TrustInfo::verified`] is always `false`, whatever
//! the catalog claims (a `verified` field in catalog JSON is
//! ignored). Every listing shows its source (`json` / `native` /
//! `wasm` / `lua` / `basic`), whether it is sandboxed, whether it
//! needs opt-in, and where it came from (local catalog file or
//! remote catalog URL). A catalog entry's `sha256`, when present,
//! is checked against the downloaded bytes before install.
//!
//! No node graph anywhere: browse / search / filter / checkboxes
//! only. No built-in AI, no bundled model, no macOS target.

pub mod browser;
pub mod catalog;
pub mod panel;

pub use browser::{
    BrowserListing, EnableOutcome, ModBrowserState, TrustInfo, NATIVE_TRUST_WARNING,
};
pub use catalog::{
    CatalogEntry, CatalogSource, CommunityCatalog, CATALOG_VERSION, MAX_PACK_DOWNLOAD_BYTES,
    MAX_REMOTE_CATALOG_BYTES,
};
pub use panel::{render_panel, render_panel_text, PanelAction, PanelRow, PanelView};
