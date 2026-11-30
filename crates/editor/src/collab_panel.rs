//! Collaboration panel state for the editor (Round 2, item 18).
//!
//! The Collaboration panel is the editor UI for live collaboration
//! (see the `collab` crate): two people editing the same project at
//! once over loopback / LAN. This module is framework-free state,
//! like the rest of the editor: the GPUI shell (desktop) and the
//! wgpu UI (Android) render it; the state machine here is what
//! tests prove.
//!
//! The panel owns no socket and no document: `start_host` /
//! `start_join` validate the fields and record the intent; the
//! shell constructs the real [`collab::CollabSession`] from the
//! validated values and reports back through `set_live_status` /
//! `note_peer` / `note_join_offer`. Joining never overwrites the
//! local project without an explicit accept: the host's snapshot
//! arrives as a [`JoinOffer`], and only [`CollabPanelState::accept_join`]
//! (the user pressing Accept in the panel) lets the shell apply it.
//!
//! Dropdowns/checkboxes only, like every other panel — no node
//! graph anywhere.

use collab::PeerPresence;

/// The panel's mode dropdown value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CollabMode {
    /// Collaboration off (default). Single-player editing is
    /// untouched in this mode.
    #[default]
    Off,
    /// Host a session on this machine.
    Host,
    /// Join a session at `join_address`.
    Join,
}

/// The host's project, offered to the joiner and waiting on an
/// explicit accept. Mirrors `collab::PendingJoin` without holding
/// the project itself (the session owns that).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinOffer {
    pub host_name: String,
    pub project_name: String,
    pub object_count: usize,
}

impl JoinOffer {
    /// The confirmation line the panel shows before Accept: the
    /// user must see what accepting replaces.
    pub fn confirm_line(&self) -> String {
        format!(
            "Join {}'s project \"{}\" ({} objects)? Accepting replaces \
             your current project — unsaved local edits will be lost.",
            self.host_name, self.project_name, self.object_count
        )
    }
}

/// The Collaboration panel's state. The shell owns one of these
/// inside [`crate::state::EditorState`] (`collab_panel`).
#[derive(Debug, Clone)]
pub struct CollabPanelState {
    pub mode: CollabMode,
    /// Port the host binds (default 7778 — netcode multiplayer
    /// uses 7777, so the two never collide).
    pub host_port: u16,
    /// Address the joiner connects to, e.g. `"127.0.0.1:7778"`.
    pub join_address: String,
    /// Display name shown to the peer.
    pub display_name: String,
    /// Last validation / lifecycle message for the status line.
    pub status: String,
    /// True once the shell reports a live session behind this panel.
    pub live: bool,
    /// Peers currently in the session (name + selection), as the
    /// panel lists them. Sorted by name.
    pub peers: Vec<PeerPresence>,
    /// The pending join offer, if the host's snapshot arrived and
    /// the user has not accepted or declined it yet.
    pub pending_join: Option<JoinOffer>,
    /// True once the user accepted the join offer (the shell
    /// applied the host snapshot after this).
    pub join_accepted: bool,
    /// Ops sent / applied in this session, for the status line.
    pub ops_sent: u64,
    pub ops_applied: u64,
}

impl Default for CollabPanelState {
    fn default() -> Self {
        Self {
            mode: CollabMode::Off,
            host_port: 7778,
            join_address: "127.0.0.1:7778".to_string(),
            display_name: String::new(),
            status: "Collaboration off.".to_string(),
            live: false,
            peers: Vec::new(),
            pending_join: None,
            join_accepted: false,
            ops_sent: 0,
            ops_applied: 0,
        }
    }
}

impl CollabPanelState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Start hosting on `host_port`. Validates the port (0 is
    /// refused: the editor always shows an explicit port) and the
    /// display name (empty is refused: the peer needs a name to
    /// show, and op origins need distinct names to be meaningful).
    pub fn start_host(&mut self) -> Result<(), String> {
        if self.host_port == 0 {
            return Err("host port must not be 0".to_string());
        }
        if self.display_name.trim().is_empty() {
            return Err("display name must not be empty".to_string());
        }
        self.mode = CollabMode::Host;
        self.live = false;
        self.pending_join = None;
        self.join_accepted = false;
        self.status = format!(
            "Hosting on 0.0.0.0:{} as {} — waiting for a joiner.",
            self.host_port, self.display_name
        );
        Ok(())
    }

    /// Start joining `join_address` (`"host:port"`). Validates the
    /// address shape and the display name; the shell opens the real
    /// session from it.
    pub fn start_join(&mut self) -> Result<(), String> {
        let addr = self.join_address.trim();
        if addr.is_empty() {
            return Err("join address is empty".to_string());
        }
        let parsed: Result<std::net::SocketAddr, _> = addr.parse();
        if let Err(e) = parsed {
            return Err(format!(
                "join address {addr:?} is not a valid host:port ({e})"
            ));
        }
        if self.display_name.trim().is_empty() {
            return Err("display name must not be empty".to_string());
        }
        self.mode = CollabMode::Join;
        self.live = false;
        self.pending_join = None;
        self.join_accepted = false;
        self.status = format!("Joining {addr} as {}…", self.display_name);
        Ok(())
    }

    /// Stop the session (from any mode) and return to Off.
    pub fn stop(&mut self) {
        self.mode = CollabMode::Off;
        self.live = false;
        self.peers.clear();
        self.pending_join = None;
        self.join_accepted = false;
        self.ops_sent = 0;
        self.ops_applied = 0;
        self.status = "Collaboration off.".to_string();
    }

    /// The shell calls this once the session reports live, with the
    /// session's op counters, so the panel can show them.
    pub fn set_live_status(&mut self, ops_sent: u64, ops_applied: u64) {
        self.live = true;
        self.ops_sent = ops_sent;
        self.ops_applied = ops_applied;
        let role = match self.mode {
            CollabMode::Host => "Hosting",
            CollabMode::Join => "Joined",
            CollabMode::Off => "Off",
        };
        self.status = format!(
            "{role} — {ops_sent} ops sent, {ops_applied} ops applied, {} peer(s)",
            self.peers.len()
        );
    }

    /// Record a peer's presence (called by the shell when the
    /// session reports one). Keeps the list sorted by name.
    pub fn note_peer(&mut self, peer: PeerPresence) {
        if let Some(existing) = self.peers.iter_mut().find(|p| p.peer_id == peer.peer_id) {
            *existing = peer;
        } else {
            self.peers.push(peer);
        }
        self.peers
            .sort_by(|a, b| a.name.cmp(&b.name).then(a.peer_id.cmp(&b.peer_id)));
    }

    /// Remove a peer (it left). Returns true if it was listed.
    pub fn remove_peer(&mut self, peer_id: &str) -> bool {
        let before = self.peers.len();
        self.peers.retain(|p| p.peer_id != peer_id);
        self.peers.len() != before
    }

    /// The shell calls this when the host's snapshot arrives: the
    /// panel now shows the offer and waits on the user. The local
    /// project is untouched until `accept_join`.
    pub fn note_join_offer(&mut self, offer: JoinOffer) {
        self.pending_join = Some(offer);
        self.join_accepted = false;
        let offer = self.pending_join.as_ref().unwrap();
        self.status = offer.confirm_line();
    }

    /// Accept the pending join offer. Only after this may the shell
    /// apply the host snapshot to the local project. Returns the
    /// offer (so the shell can apply it) or an error when there is
    /// no pending offer.
    pub fn accept_join(&mut self) -> Result<JoinOffer, String> {
        let offer = self
            .pending_join
            .take()
            .ok_or_else(|| "no pending join offer to accept".to_string())?;
        self.join_accepted = true;
        self.status = format!(
            "Joined \"{}\" — your project was replaced with the host's.",
            offer.project_name
        );
        Ok(offer)
    }

    /// Decline the pending join offer. The snapshot is discarded;
    /// the local project is untouched.
    pub fn decline_join(&mut self) -> Result<(), String> {
        if self.pending_join.take().is_none() {
            return Err("no pending join offer to decline".to_string());
        }
        self.join_accepted = false;
        self.status = "Join declined — your project is unchanged.".to_string();
        Ok(())
    }

    /// One-line status for the panel's status row.
    pub fn status_line(&self) -> &str {
        &self.status
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(id: &str, name: &str, selected: Option<&str>) -> PeerPresence {
        PeerPresence {
            peer_id: id.to_string(),
            name: name.to_string(),
            selected_object: selected.map(|s| s.to_string()),
        }
    }

    #[test]
    fn default_is_off_with_sane_defaults() {
        let panel = CollabPanelState::new();
        assert_eq!(panel.mode, CollabMode::Off);
        assert_eq!(panel.host_port, 7778);
        assert_eq!(panel.join_address, "127.0.0.1:7778");
        assert!(!panel.live);
        assert!(panel.peers.is_empty());
        assert!(panel.pending_join.is_none());
        assert!(!panel.join_accepted);
        assert_eq!(panel.status_line(), "Collaboration off.");
    }

    #[test]
    fn host_join_stop_transitions_and_validation() {
        let mut panel = CollabPanelState::new();
        // Empty display name is refused for both roles.
        assert!(panel.start_host().is_err());
        assert_eq!(panel.mode, CollabMode::Off);
        panel.display_name = "Alice".to_string();
        panel.host_port = 0;
        assert!(panel.start_host().is_err());
        assert_eq!(panel.mode, CollabMode::Off);
        panel.host_port = 7778;
        assert!(panel.start_host().is_ok());
        assert_eq!(panel.mode, CollabMode::Host);
        assert!(panel.status_line().contains("Hosting"));

        panel.set_live_status(4, 3);
        assert!(panel.live);
        assert!(panel.status_line().contains("4 ops sent"));
        assert!(panel.status_line().contains("3 ops applied"));

        panel.stop();
        assert_eq!(panel.mode, CollabMode::Off);
        assert!(!panel.live);
        assert_eq!(panel.status_line(), "Collaboration off.");

        panel.display_name.clear();
        assert!(panel.start_join().is_err());
        panel.display_name = "Bob".to_string();
        panel.join_address = "not an address".to_string();
        assert!(panel.start_join().is_err());
        assert_eq!(panel.mode, CollabMode::Off);
        panel.join_address = "192.168.1.5:7778".to_string();
        assert!(panel.start_join().is_ok());
        assert_eq!(panel.mode, CollabMode::Join);
    }

    #[test]
    fn join_offer_accept_and_decline_flow() {
        let mut panel = CollabPanelState::new();
        // No offer yet: accept and decline both refuse.
        assert!(panel.accept_join().is_err());
        assert!(panel.decline_join().is_err());

        panel.display_name = "Bob".to_string();
        panel.start_join().unwrap();
        panel.note_join_offer(JoinOffer {
            host_name: "Alice".to_string(),
            project_name: "Collab Game".to_string(),
            object_count: 2,
        });
        assert!(panel.pending_join.is_some());
        // The panel shows the confirmation line before any accept.
        assert!(panel
            .status_line()
            .contains("replaces your current project"));
        assert!(!panel.join_accepted);

        // Decline: offer gone, local project untouched (the panel
        // says so), mode still Join so the user can retry.
        panel.note_join_offer(JoinOffer {
            host_name: "Alice".to_string(),
            project_name: "Collab Game".to_string(),
            object_count: 2,
        });
        panel.decline_join().unwrap();
        assert!(panel.pending_join.is_none());
        assert!(!panel.join_accepted);
        assert!(panel.status_line().contains("unchanged"));

        // Accept: returns the offer for the shell to apply.
        panel.note_join_offer(JoinOffer {
            host_name: "Alice".to_string(),
            project_name: "Collab Game".to_string(),
            object_count: 2,
        });
        let offer = panel.accept_join().unwrap();
        assert_eq!(offer.project_name, "Collab Game");
        assert!(panel.pending_join.is_none());
        assert!(panel.join_accepted);
        // Accepting twice refuses: the offer is spent.
        assert!(panel.accept_join().is_err());
    }

    #[test]
    fn presence_list_sorted_and_removed() {
        let mut panel = CollabPanelState::new();
        panel.note_peer(peer("bob-1", "Bob", Some("obj-coin")));
        panel.note_peer(peer("alice-1", "Alice", None));
        assert_eq!(panel.peers.len(), 2);
        assert_eq!(panel.peers[0].name, "Alice");
        // Refresh in place, no duplicate.
        panel.note_peer(peer("bob-1", "Bob", Some("obj-tree")));
        assert_eq!(panel.peers.len(), 2);
        assert_eq!(panel.peers[1].selected_object.as_deref(), Some("obj-tree"));
        assert!(panel.remove_peer("bob-1"));
        assert!(!panel.remove_peer("bob-1"));
        assert_eq!(panel.peers.len(), 1);
        panel.set_live_status(0, 0);
        assert!(panel.status_line().contains("1 peer(s)"));
    }
}
