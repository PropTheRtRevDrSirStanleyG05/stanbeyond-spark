//! Platform services panel (Round 5, item 45).
//!
//! Platform services + monetization as optional plugins —
//! Steam/itch achievements, leaderboards, cloud saves, ads/IAP
//! hooks; off by default (see the `platform-services` crate).
//! This panel is the editor UI over a
//! [`platform_services::ServiceRegistry`]: one enable checkbox +
//! one backend dropdown per service, plus test buttons that
//! exercise the backend (unlock an achievement, submit a score,
//! cloud-save a slot).
//!
//! ## HONEST LABEL: dev/mock backends only
//!
//! The crate has ONLY in-memory mock backends and NO real
//! Steam/itch/ads network code — that is honest v0.1 design, and
//! this panel labels them clearly as dev/mock backends in the UI
//! ("Mock Steam (dev only — no network)" / "Mock itch (dev only
//! — no network)"). Nothing here ever talks to a real store.
//!
//! ## What a real backend needs (per service)
//!
//! A real backend is a new implementation of the crate's traits
//! (`Achievements`, `Leaderboards`, `CloudSaves`, `Ads`, `Iap`)
//! plus the account + SDK + key for the provider — none of which
//! exists in v0.1:
//!
//! - Steam achievements / leaderboards / cloud saves: a Steamworks
//!   partner account + the game's Steam App ID + the Steamworks
//!   SDK (C API, bridged via the crate's FFI seam) + the game
//!   shipped through Steam. The mock stands in until then.
//! - itch.io: an itch.io account + the game page + the itch API
//!   key (server-side only — never shipped in the game) for
//!   leaderboards / cloud saves; achievements on itch are
//!   page-level, not an API.
//! - Ads: an ad-network account (e.g. AdMob / Unity Ads) + its SDK
//!   + placement ids + (on mobile) the store's ads policy
//!   disclosures. The `Ads` trait's `show_ad` is the seam.
//! - IAP: a store account (Steam / Google Play / Apple — no macOS
//!   target, so Steam / Google Play) + product ids configured in
//!   the store console + the store's purchase-verification flow.
//!   The `Iap` trait's `purchase` / `owns_product` is the seam;
//!   the mock always "succeeds" locally and must never be mistaken
//!   for a real purchase.
//!
//! ## Shell insertion (coordinator)
//!
//! ```rust,ignore
//! // crates/editor/src/state.rs — field on EditorState:
//! pub platform_panel: crate::panels::platform_services::PlatformServicesPanelState,
//! // EditorState::new — init (all services off, no backends):
//! platform_panel: crate::panels::platform_services::PlatformServicesPanelState::default(),
//! // crates/editor/src/shell.rs — render_right, below the scripts
//! // panel:
//! .child(crate::panels::platform_services::render_platform_panel(cx, &self.editor.platform_panel))
//! ```

use crate::panels::{Panel, PanelAction, PanelRow};
#[cfg(feature = "gpui")]
use crate::panels::render_panel;
use platform_services::{BackendKind, ServiceKind, ServiceRegistry};
use std::cell::RefCell;
use std::rc::Rc;

#[cfg(feature = "gpui")]
use gpui::{Context, Div, Stateful};
#[cfg(feature = "gpui")]
use crate::shell::EditorView;

fn backend_label(backend: &BackendKind) -> String {
    match backend {
        BackendKind::None => "Off — no backend".into(),
        BackendKind::MockSteam => "Mock Steam (dev only — no network)".into(),
        BackendKind::MockItch => "Mock itch (dev only — no network)".into(),
        BackendKind::Custom(name) => format!("Custom backend '{name}' (no network code in v0.1)"),
    }
}

fn cycle_backend(current: &BackendKind) -> BackendKind {
    match current {
        BackendKind::None => BackendKind::MockSteam,
        BackendKind::MockSteam => BackendKind::MockItch,
        BackendKind::MockItch => BackendKind::None,
        BackendKind::Custom(_) => BackendKind::None,
    }
}

/// Manual `Debug`: `ServiceRegistry` holds `Box<dyn …>` backends
/// and does not derive it.
impl std::fmt::Debug for Inner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let enabled: Vec<&str> = ServiceKind::all()
            .iter()
            .filter(|k| self.registry.is_enabled(**k))
            .map(|k| k.label())
            .collect();
        f.debug_struct("Inner")
            .field("enabled", &enabled)
            .field("status", &self.status)
            .finish()
    }
}

struct Inner {
    registry: ServiceRegistry,
    status: String,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            registry: ServiceRegistry::new(),
            status: "All services off. Backends are in-memory dev mocks — no real Steam/itch/ads network code in v0.1.".into(),
        }
    }
}

/// The Platform-services panel's state. The shell owns one of
/// these inside [`crate::state::EditorState`] (`platform_panel`).
#[derive(Debug, Clone, Default)]
pub struct PlatformServicesPanelState {
    inner: Rc<RefCell<Inner>>,
}

impl PlatformServicesPanelState {
    pub fn new() -> Self {
        Self::default()
    }

    // NOTE: there is deliberately no `registry()` accessor returning
    // the `ServiceRegistry` — it holds `Box<dyn …>` backends and is
    // not `Clone`, so the panel keeps the only copy. The game
    // runtime gets access through the shell, not through this panel.

    /// Status line (last action / error).
    pub fn status_line(&self) -> String {
        self.inner.borrow().status.clone()
    }

    /// Is this service enabled right now?
    pub fn is_enabled(&self, kind: ServiceKind) -> bool {
        self.inner.borrow().registry.is_enabled(kind)
    }

    /// Which backend serves this service right now?
    pub fn backend(&self, kind: ServiceKind) -> BackendKind {
        self.inner.borrow().registry.backend(kind).clone()
    }

    /// Set a service's backend (cycling None → Mock Steam → Mock
    /// itch). Enabling a mock is the explicit opt-in; disabling
    /// clears the backend.
    pub fn cycle_backend(&self, kind: ServiceKind) {
        let mut inner = self.inner.borrow_mut();
        let current = inner.registry.backend(kind).clone();
        match cycle_backend(&current) {
            BackendKind::None => {
                inner.registry.disable(kind);
                inner.status = format!("{} disabled.", kind.label());
            }
            BackendKind::MockSteam => {
                inner.registry.enable_mock_steam(kind);
                inner.status = format!(
                    "{} enabled on Mock Steam (dev only — no network).",
                    kind.label()
                );
            }
            BackendKind::MockItch => {
                inner.registry.enable_mock_itch(kind);
                inner.status = format!(
                    "{} enabled on Mock itch (dev only — no network).",
                    kind.label()
                );
            }
            BackendKind::Custom(_) => unreachable!(),
        }
    }

    /// Test button: unlock achievement `first-win` on the mock.
    pub fn test_unlock(&self) {
        let mut inner = self.inner.borrow_mut();
        match inner.registry.unlock_achievement("first-win") {
            Ok(true) => inner.status = "Mock: achievement 'first-win' unlocked.".into(),
            Ok(false) => {
                inner.status =
                    "Mock: unlock did nothing — enable Achievements on a mock backend first."
                        .into()
            }
            Err(e) => inner.status = format!("Mock unlock failed: {e}"),
        }
    }

    /// Test button: submit score 100 for player "tester" on board
    /// `main`, then read the top back.
    pub fn test_score(&self) {
        let mut inner = self.inner.borrow_mut();
        match inner.registry.submit_score("main", "tester", 100) {
            Ok(()) => {
                let top = inner.registry.top_scores("main", 3);
                inner.status = format!("Mock: score submitted. Top on 'main': {top:?}.");
            }
            Err(e) => inner.status = format!("Mock submit failed: {e}"),
        }
    }

    /// Test button: cloud-save a demo slot on the mock, then read
    /// it back.
    pub fn test_cloud_save(&self) {
        let mut inner = self.inner.borrow_mut();
        match inner.registry.cloud_save("save1", b"demo save bytes") {
            Ok(()) => match inner.registry.cloud_load("save1") {
                Ok(Some(bytes)) => {
                    inner.status = format!(
                        "Mock: cloud slot 'save1' saved and read back ({} bytes).",
                        bytes.len()
                    );
                }
                Ok(None) => inner.status = "Mock: cloud slot 'save1' saved but reads back empty.".into(),
                Err(e) => inner.status = format!("Mock cloud read failed: {e}"),
            },
            Err(e) => inner.status = format!("Mock cloud save failed: {e}"),
        }
    }
}

impl Panel for PlatformServicesPanelState {
    fn title(&self) -> String {
        "Platform services — optional plugins".into()
    }

    fn rows(&self) -> Vec<PanelRow> {
        let inner = self.inner.borrow();
        let mut rows = vec![
            PanelRow::Text(inner.status.clone()),
            PanelRow::Text(
                "Backends are in-memory dev mocks. A real backend needs a provider account + SDK + key — see the panel docs.".into(),
            ),
        ];
        for kind in ServiceKind::all() {
            rows.push(PanelRow::Header(kind.label().to_string()));
            rows.push(PanelRow::Checkbox {
                id: format!("enabled:{kind:?}"),
                label: format!("{} enabled", kind.label()),
                checked: inner.registry.is_enabled(*kind),
            });
            rows.push(PanelRow::Dropdown {
                id: format!("backend:{kind:?}"),
                label: "Backend".into(),
                current: backend_label(inner.registry.backend(*kind)),
            });
        }
        rows.push(PanelRow::Button {
            id: "test-unlock".into(),
            label: "Test: unlock achievement 'first-win'".into(),
        });
        rows.push(PanelRow::Button {
            id: "test-score".into(),
            label: "Test: submit score 100 to board 'main'".into(),
        });
        rows.push(PanelRow::Button {
            id: "test-cloud".into(),
            label: "Test: cloud-save slot 'save1'".into(),
        });
        rows
    }

    fn apply(&self, action: PanelAction) {
        match action {
            PanelAction::Toggle(id) => {
                if let Some(kind_name) = id.strip_prefix("enabled:") {
                    if let Some(kind) = parse_kind(kind_name) {
                        // The checkbox mirrors the backend: ticking
                        // it on enables the mock Steam backend,
                        // ticking it off disables the service.
                        let enabled = self.is_enabled(kind);
                        if enabled {
                            self.inner.borrow_mut().registry.disable(kind);
                            self.inner.borrow_mut().status =
                                format!("{} disabled.", kind.label());
                        } else {
                            self.inner.borrow_mut().registry.enable_mock_steam(kind);
                            self.inner.borrow_mut().status = format!(
                                "{} enabled on Mock Steam (dev only — no network).",
                                kind.label()
                            );
                        }
                    }
                }
            }
            PanelAction::Cycle(id) => {
                if let Some(kind_name) = id.strip_prefix("backend:") {
                    if let Some(kind) = parse_kind(kind_name) {
                        self.cycle_backend(kind);
                    }
                }
            }
            PanelAction::Press(id) => match id.as_str() {
                "test-unlock" => self.test_unlock(),
                "test-score" => self.test_score(),
                "test-cloud" => self.test_cloud_save(),
                _ => {}
            },
            _ => {}
        }
    }
}

fn parse_kind(name: &str) -> Option<ServiceKind> {
    match name {
        "Achievements" => Some(ServiceKind::Achievements),
        "Leaderboards" => Some(ServiceKind::Leaderboards),
        "CloudSaves" => Some(ServiceKind::CloudSaves),
        "Ads" => Some(ServiceKind::Ads),
        "Iap" => Some(ServiceKind::Iap),
        _ => None,
    }
}

/// Render the Platform-services panel (GPUI desktop shell). See
/// the module docs for the shell insertion lines.
#[cfg(feature = "gpui")]
pub fn render_platform_panel(
    cx: &mut Context<EditorView>,
    panel: &PlatformServicesPanelState,
) -> Stateful<Div> {
    render_panel(cx, "platform-services", panel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_services_off_by_default() {
        let panel = PlatformServicesPanelState::new();
        for kind in ServiceKind::all() {
            assert!(!panel.is_enabled(*kind), "{kind:?} must default off");
            assert_eq!(panel.backend(*kind), BackendKind::None);
        }
        assert!(panel
            .status_line()
            .contains("dev mocks"));
    }

    #[test]
    fn backend_dropdown_cycles_mock_steam_then_itch_then_off() {
        let panel = PlatformServicesPanelState::new();
        panel.apply(PanelAction::Cycle("backend:Achievements".into()));
        assert!(panel.is_enabled(ServiceKind::Achievements));
        assert_eq!(panel.backend(ServiceKind::Achievements), BackendKind::MockSteam);
        panel.apply(PanelAction::Cycle("backend:Achievements".into()));
        assert_eq!(panel.backend(ServiceKind::Achievements), BackendKind::MockItch);
        panel.apply(PanelAction::Cycle("backend:Achievements".into()));
        assert!(!panel.is_enabled(ServiceKind::Achievements));
        assert_eq!(panel.backend(ServiceKind::Achievements), BackendKind::None);
    }

    #[test]
    fn enable_checkbox_is_per_service() {
        let panel = PlatformServicesPanelState::new();
        panel.apply(PanelAction::Toggle("enabled:Leaderboards".into()));
        assert!(panel.is_enabled(ServiceKind::Leaderboards));
        assert!(!panel.is_enabled(ServiceKind::Achievements), "other services stay off");
        panel.apply(PanelAction::Toggle("enabled:Leaderboards".into()));
        assert!(!panel.is_enabled(ServiceKind::Leaderboards));
    }

    #[test]
    fn mock_unlock_only_works_when_enabled() {
        let panel = PlatformServicesPanelState::new();
        panel.apply(PanelAction::Press("test-unlock".into()));
        assert!(panel.status_line().contains("enable Achievements"));
        panel.apply(PanelAction::Toggle("enabled:Achievements".into()));
        panel.apply(PanelAction::Press("test-unlock".into()));
        assert!(panel.status_line().contains("unlocked"));
    }

    #[test]
    fn mock_score_and_cloud_save_round_trip() {
        let panel = PlatformServicesPanelState::new();
        panel.apply(PanelAction::Toggle("enabled:Leaderboards".into()));
        panel.apply(PanelAction::Press("test-score".into()));
        assert!(panel.status_line().contains("tester"));
        panel.apply(PanelAction::Toggle("enabled:CloudSaves".into()));
        panel.apply(PanelAction::Press("test-cloud".into()));
        assert!(panel.status_line().contains("read back (15 bytes)"));
    }

    #[test]
    fn panel_labels_mocks_as_dev_only() {
        let panel = PlatformServicesPanelState::new();
        panel.apply(PanelAction::Toggle("enabled:Ads".into()));
        let rows = panel.rows();
        assert!(rows.iter().any(|r| matches!(r, PanelRow::Dropdown { current, .. } if current.contains("Mock Steam (dev only — no network)"))));
    }
}
