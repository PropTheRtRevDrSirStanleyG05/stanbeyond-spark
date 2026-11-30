//! Share panel state for the editor (Round 1, item 9).
//!
//! The Share panel is the editor UI for the one-click share flow
//! (see the `share` crate): export the game to HTML/WASM, zip it,
//! publish it to itch.io via butler, or hand out a shareable play
//! link. This module is framework-free state, like the rest of the
//! editor: the GPUI shell (desktop) and the wgpu UI (Android)
//! render it; the state machine here is what tests prove.
//!
//! The panel NEVER holds the itch.io API key. It only records
//! whether the key is present (`key_present`, from the share
//! crate's pre-flight check) and, when it is missing, the exact
//! guidance telling the user where the key goes. Publishing is
//! gated: [`SharePanelState::begin_publish`] refuses to start from
//! `NeedsKey` / `NeedsButler` and returns the guidance instead of
//! letting the flow run into a failure it could have predicted.
//!
//! Dropdowns/checkboxes only, like every other panel — no node
//! graph anywhere.

use share::{butler_missing_message, missing_key_message, BundleInfo, PublishOutcome, ShareError};
use std::path::PathBuf;

/// Where the export step is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportStage {
    /// Nothing exported yet this session.
    Idle,
    /// The export script is running (the shell reports progress).
    Exporting,
    /// Export finished; the bundle is verified complete.
    Exported {
        bundle_dir: PathBuf,
        html_bytes: u64,
        wasm_bytes: u64,
    },
    /// The export failed; the string is the error, verbatim.
    Failed(String),
}

/// Where the publish step is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublishStage {
    /// Nothing attempted yet.
    Idle,
    /// Key + butler both present; publish can start.
    Ready,
    /// `butler push` is running.
    Publishing,
    /// Published; the URL is the public itch.io project page.
    Published { url: String },
    /// No API key in the slot — publish is blocked. `guidance` is
    /// the exact message telling the user what to supply.
    NeedsKey { guidance: String },
    /// No `butler` installed — publish is blocked.
    NeedsButler { guidance: String },
    /// Publish failed for another reason; the string is the error.
    Failed(String),
}

/// The Share panel's state. The shell owns one of these inside
/// [`crate::state::EditorState`] (`share_panel`).
#[derive(Debug, Clone)]
pub struct SharePanelState {
    pub export: ExportStage,
    pub publish: PublishStage,
    /// itch.io username (`<user>` in `<user>/<project>`).
    pub itch_user: String,
    /// itch.io project slug (defaults to the project name when empty).
    pub itch_project: String,
    /// Local play link (`http://127.0.0.1:<port>/stanbeyond-game.html`).
    pub local_link: Option<String>,
    /// LAN play link (same server on the Wi-Fi address), if known.
    pub lan_link: Option<String>,
    /// itch.io project page URL, once published.
    pub itch_url: Option<String>,
    /// The dry-run rendering of the butler command (key redacted).
    pub dry_run_text: Option<String>,
    /// Key-slot path shown in the missing-key guidance.
    pub key_path: PathBuf,
}

impl Default for SharePanelState {
    fn default() -> Self {
        Self {
            export: ExportStage::Idle,
            publish: PublishStage::Idle,
            itch_user: String::new(),
            itch_project: String::new(),
            local_link: None,
            lan_link: None,
            itch_url: None,
            dry_run_text: None,
            key_path: share::default_key_path(),
        }
    }
}

impl SharePanelState {
    pub fn new() -> Self {
        Self::default()
    }

    /// The exact missing-key guidance for this panel's key slot.
    pub fn key_guidance(&self) -> String {
        missing_key_message(&self.key_path)
    }

    /// The exact missing-butler guidance.
    pub fn butler_guidance(&self) -> String {
        butler_missing_message()
    }

    /// Set the itch.io target from the panel's text fields
    /// (username + project slug). Empty strings are allowed here —
    /// the share crate refuses to publish without a user.
    pub fn set_itch_target(&mut self, user: impl Into<String>, project: impl Into<String>) {
        self.itch_user = user.into();
        self.itch_project = project.into();
    }

    /// Recompute the publish stage from the pre-flight checks.
    /// A finished publish stays published; everything else follows
    /// the checks: no key → [`PublishStage::NeedsKey`], no butler →
    /// [`PublishStage::NeedsButler`], both present →
    /// [`PublishStage::Ready`].
    pub fn refresh_preflight(&mut self, key_present: bool, butler_present: bool) {
        if matches!(
            self.publish,
            PublishStage::Published { .. } | PublishStage::Publishing
        ) {
            return;
        }
        self.publish = if !key_present {
            PublishStage::NeedsKey {
                guidance: self.key_guidance(),
            }
        } else if !butler_present {
            PublishStage::NeedsButler {
                guidance: self.butler_guidance(),
            }
        } else {
            PublishStage::Ready
        };
    }

    /// Start an export (Idle / Exported / Failed → Exporting).
    pub fn begin_export(&mut self) {
        self.export = ExportStage::Exporting;
    }

    /// Record a successful export (only meaningful from Exporting,
    /// but accepted from any stage so a re-export after a failure
    /// still lands).
    pub fn finish_export(&mut self, bundle: &BundleInfo) {
        self.export = ExportStage::Exported {
            bundle_dir: bundle.dir.clone(),
            html_bytes: bundle.html_bytes,
            wasm_bytes: bundle.wasm_bytes,
        };
    }

    /// Record a failed export.
    pub fn fail_export(&mut self, message: impl Into<String>) {
        self.export = ExportStage::Failed(message.into());
    }

    /// The exported bundle dir, if the export succeeded.
    pub fn exported_bundle_dir(&self) -> Option<&PathBuf> {
        match &self.export {
            ExportStage::Exported { bundle_dir, .. } => Some(bundle_dir),
            _ => None,
        }
    }

    /// Start a publish. Only [`PublishStage::Ready`] (or `Idle`,
    /// treated as "not yet pre-flighted, try anyway") may start;
    /// `NeedsKey` / `NeedsButler` / `Failed` refuse and return the
    /// guidance / error the panel must show instead.
    pub fn begin_publish(&mut self) -> Result<(), String> {
        match &self.publish {
            PublishStage::Ready | PublishStage::Idle => {
                self.publish = PublishStage::Publishing;
                Ok(())
            }
            PublishStage::NeedsKey { guidance } => Err(guidance.clone()),
            PublishStage::NeedsButler { guidance } => Err(guidance.clone()),
            PublishStage::Publishing => Err("publish is already running".to_string()),
            PublishStage::Published { .. } => {
                Err("already published — re-export and publish again to update".to_string())
            }
            PublishStage::Failed(msg) => Err(msg.clone()),
        }
    }

    /// Record a successful publish (from Publishing).
    pub fn finish_publish(&mut self, outcome: &PublishOutcome) {
        if let Some(url) = &outcome.url {
            self.itch_url = Some(url.clone());
            self.publish = PublishStage::Published { url: url.clone() };
        } else {
            // Published without a public URL (mock uploader): the
            // publish still happened; keep the target as the link.
            self.publish = PublishStage::Published {
                url: outcome.target.clone(),
            };
        }
    }

    /// Record a failed publish, mapping the share errors onto the
    /// panel stages: a missing key or missing butler becomes the
    /// corresponding guidance stage; anything else is `Failed`.
    pub fn fail_publish(&mut self, err: &ShareError) {
        self.publish = match err {
            ShareError::KeyMissing(msg) => PublishStage::NeedsKey {
                guidance: msg.clone(),
            },
            ShareError::ButlerMissing(msg) => PublishStage::NeedsButler {
                guidance: msg.clone(),
            },
            other => PublishStage::Failed(other.to_string()),
        };
    }

    /// Record the local play link (localhost + LAN) the server is
    /// serving the export on.
    pub fn set_local_link(&mut self, local: impl Into<String>, lan: Option<String>) {
        self.local_link = Some(local.into());
        self.lan_link = lan;
    }

    /// The link to show the user, best first: the itch.io project
    /// page once published, else the LAN link (shareable with
    /// anyone on the same Wi-Fi), else the localhost link.
    pub fn share_link(&self) -> Option<&str> {
        if let Some(url) = &self.itch_url {
            return Some(url);
        }
        if let Some(lan) = &self.lan_link {
            return Some(lan);
        }
        self.local_link.as_deref()
    }

    /// Has the game been published this session?
    pub fn is_published(&self) -> bool {
        matches!(self.publish, PublishStage::Published { .. })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn panel() -> SharePanelState {
        SharePanelState::new()
    }

    #[test]
    fn defaults_are_idle_with_no_links() {
        let p = panel();
        assert_eq!(p.export, ExportStage::Idle);
        assert_eq!(p.publish, PublishStage::Idle);
        assert_eq!(p.share_link(), None);
        assert!(!p.is_published());
        assert!(p.key_path.ends_with(".config/stanbeyond-spark/itch.key"));
    }

    #[test]
    fn preflight_matrix_maps_to_the_right_stage() {
        let mut p = panel();
        p.refresh_preflight(false, false);
        assert!(matches!(p.publish, PublishStage::NeedsKey { .. }));
        if let PublishStage::NeedsKey { guidance } = &p.publish {
            assert!(guidance.contains(share::ITCH_API_KEYS_URL));
            assert!(guidance.contains(&p.key_path.display().to_string()));
        }
        p.refresh_preflight(true, false);
        assert!(matches!(p.publish, PublishStage::NeedsButler { .. }));
        if let PublishStage::NeedsButler { guidance } = &p.publish {
            assert!(guidance.contains(share::BUTLER_INSTALL_URL));
        }
        p.refresh_preflight(true, true);
        assert_eq!(p.publish, PublishStage::Ready);
        // A finished publish is never clobbered by a refresh.
        p.publish = PublishStage::Published {
            url: "https://stanley.itch.io/my-game".to_string(),
        };
        p.refresh_preflight(false, false);
        assert!(matches!(p.publish, PublishStage::Published { .. }));
    }

    #[test]
    fn begin_publish_is_blocked_without_key_or_butler() {
        let mut p = panel();
        p.refresh_preflight(false, true);
        let err = p.begin_publish().unwrap_err();
        assert!(
            err.contains(share::ITCH_API_KEYS_URL),
            "must show the key guidance"
        );
        assert_eq!(p.publish, PublishStage::NeedsKey { guidance: err });
        p.refresh_preflight(true, false);
        let err = p.begin_publish().unwrap_err();
        assert!(err.contains(share::BUTLER_INSTALL_URL));
    }

    #[test]
    fn export_transitions_and_bundle_dir() {
        let mut p = panel();
        p.begin_export();
        assert_eq!(p.export, ExportStage::Exporting);
        let bundle = BundleInfo {
            dir: PathBuf::from("/tmp/html"),
            html_path: PathBuf::from("/tmp/html/stanbeyond-game.html"),
            wasm_path: PathBuf::from("/tmp/html/pkg/stanbeyond_game_bg.wasm"),
            html_bytes: 1234,
            wasm_bytes: 5678,
        };
        p.finish_export(&bundle);
        assert_eq!(
            p.export,
            ExportStage::Exported {
                bundle_dir: PathBuf::from("/tmp/html"),
                html_bytes: 1234,
                wasm_bytes: 5678,
            }
        );
        assert_eq!(p.exported_bundle_dir(), Some(&PathBuf::from("/tmp/html")));
        p.fail_export("wasm-pack exploded");
        assert_eq!(
            p.export,
            ExportStage::Failed("wasm-pack exploded".to_string())
        );
        assert_eq!(p.exported_bundle_dir(), None);
    }

    #[test]
    fn publish_flow_happy_path() {
        let mut p = panel();
        p.refresh_preflight(true, true);
        assert!(p.begin_publish().is_ok());
        assert_eq!(p.publish, PublishStage::Publishing);
        // A second start while publishing is refused.
        assert!(p.begin_publish().is_err());
        p.finish_publish(&PublishOutcome {
            target: "stanley/my-game:html".to_string(),
            url: Some("https://stanley.itch.io/my-game".to_string()),
            detail: "ok".to_string(),
        });
        assert!(p.is_published());
        assert_eq!(p.share_link(), Some("https://stanley.itch.io/my-game"));
        assert_eq!(
            p.itch_url.as_deref(),
            Some("https://stanley.itch.io/my-game")
        );
        // Re-publish after publishing is refused (re-export first).
        assert!(p.begin_publish().is_err());
    }

    #[test]
    fn fail_publish_maps_key_and_butler_errors_to_guidance() {
        let mut p = panel();
        p.refresh_preflight(true, true);
        p.begin_publish().unwrap();
        p.fail_publish(&ShareError::KeyMissing("KEYMSG".to_string()));
        assert_eq!(
            p.publish,
            PublishStage::NeedsKey {
                guidance: "KEYMSG".to_string()
            }
        );
        p.refresh_preflight(true, true);
        p.begin_publish().unwrap();
        p.fail_publish(&ShareError::ButlerMissing("BUTLERMSG".to_string()));
        assert_eq!(
            p.publish,
            PublishStage::NeedsButler {
                guidance: "BUTLERMSG".to_string()
            }
        );
        p.refresh_preflight(true, true);
        p.begin_publish().unwrap();
        p.fail_publish(&ShareError::PublishFailed("butler: 404".to_string()));
        assert_eq!(
            p.publish,
            PublishStage::Failed("publish failed: butler: 404".to_string())
        );
    }

    #[test]
    fn share_link_prefers_itch_then_lan_then_localhost() {
        let mut p = panel();
        p.set_local_link("http://127.0.0.1:8123/stanbeyond-game.html", None);
        assert_eq!(
            p.share_link(),
            Some("http://127.0.0.1:8123/stanbeyond-game.html")
        );
        p.set_local_link(
            "http://127.0.0.1:8123/stanbeyond-game.html",
            Some("http://192.168.1.42:8123/stanbeyond-game.html".to_string()),
        );
        assert_eq!(
            p.share_link(),
            Some("http://192.168.1.42:8123/stanbeyond-game.html")
        );
        p.finish_publish(&PublishOutcome {
            target: "stanley/my-game:html".to_string(),
            url: Some("https://stanley.itch.io/my-game".to_string()),
            detail: "ok".to_string(),
        });
        assert_eq!(p.share_link(), Some("https://stanley.itch.io/my-game"));
    }

    #[test]
    fn itch_target_fields_are_plain_text_fields() {
        let mut p = panel();
        p.set_itch_target("stanley", "my-game");
        assert_eq!(p.itch_user, "stanley");
        assert_eq!(p.itch_project, "my-game");
    }
}
