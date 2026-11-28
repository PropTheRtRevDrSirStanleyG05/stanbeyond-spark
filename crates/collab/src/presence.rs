//! Presence: who is in the session and what they are looking at.
//!
//! Each peer broadcasts its display name and the id of the object
//! it currently has selected (or `None`). Presence is advisory
//! only — it never edits the project — and entries go stale: the
//! session prunes peers it has not heard from within
//! [`STALE_AFTER`]. A peer that leaves sends `Bye` and is removed
//! immediately.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// A peer is stale (and pruned) after this long without a presence
/// update or any other message. Generous on purpose: presence is a
/// hint, not a heartbeat — a peer on a slow LAN should not flicker
/// in and out of the list.
pub const STALE_AFTER: Duration = Duration::from_secs(10);

/// One peer's presence, as the editor panel shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerPresence {
    /// The peer's session id (unique per session).
    pub peer_id: String,
    /// Display name the user typed in the panel.
    pub name: String,
    /// Id of the object the peer has selected, if any.
    pub selected_object: Option<String>,
}

/// The presence list, keyed by peer id. The local peer is never in
/// it — the panel shows the local user separately.
#[derive(Debug, Default)]
pub struct PresenceList {
    peers: HashMap<String, (PeerPresence, Instant)>,
}

impl PresenceList {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record (or refresh) a peer's presence.
    pub fn update(&mut self, presence: PeerPresence) {
        self.peers
            .insert(presence.peer_id.clone(), (presence, Instant::now()));
    }

    /// Remove a peer (it sent `Bye`, or the session ended).
    pub fn remove(&mut self, peer_id: &str) -> bool {
        self.peers.remove(peer_id).is_some()
    }

    /// Drop peers not heard from within `STALE_AFTER`. Returns the
    /// ids that were pruned.
    pub fn prune_stale(&mut self) -> Vec<String> {
        self.prune_older_than(STALE_AFTER)
    }

    /// Drop peers not heard from within `max_age`. (The testable
    /// form of [`prune_stale`](Self::prune_stale): tests pass a
    /// tiny duration instead of waiting 10 real seconds.)
    pub fn prune_older_than(&mut self, max_age: Duration) -> Vec<String> {
        let now = Instant::now();
        let stale: Vec<String> = self
            .peers
            .iter()
            .filter(|(_, (_, seen))| now.duration_since(*seen) > max_age)
            .map(|(id, _)| id.clone())
            .collect();
        for id in &stale {
            self.peers.remove(id);
        }
        stale
    }

    /// Current peers, sorted by name (stable panel order).
    pub fn peers(&self) -> Vec<PeerPresence> {
        let mut out: Vec<PeerPresence> =
            self.peers.values().map(|(p, _)| p.clone()).collect();
        out.sort_by(|a, b| a.name.cmp(&b.name).then(a.peer_id.cmp(&b.peer_id)));
        out
    }

    pub fn get(&self, peer_id: &str) -> Option<&PeerPresence> {
        self.peers.get(peer_id).map(|(p, _)| p)
    }

    pub fn len(&self) -> usize {
        self.peers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.peers.is_empty()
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
    fn presence_updates_refresh_and_list_sorted() {
        let mut list = PresenceList::new();
        assert!(list.is_empty());
        list.update(peer("bob-1", "Bob", Some("obj-coin")));
        list.update(peer("alice-1", "Alice", None));
        assert_eq!(list.len(), 2);
        let peers = list.peers();
        let names: Vec<&str> = peers.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["Alice", "Bob"]);
        // A refresh updates the selection in place, no duplicate.
        list.update(peer("bob-1", "Bob", Some("obj-tree")));
        assert_eq!(list.len(), 2);
        assert_eq!(
            list.get("bob-1").unwrap().selected_object.as_deref(),
            Some("obj-tree")
        );
    }

    #[test]
    fn presence_prunes_stale_and_removes_on_bye() {
        let mut list = PresenceList::new();
        list.update(peer("bob-1", "Bob", None));
        list.update(peer("carol-1", "Carol", None));
        assert!(list.remove("carol-1"));
        assert!(!list.remove("carol-1"));
        assert_eq!(list.len(), 1);
        // Everything is older than zero duration.
        let pruned = list.prune_older_than(Duration::from_millis(0));
        assert_eq!(pruned, vec!["bob-1".to_string()]);
        assert!(list.is_empty());
        // And nothing is older than the real 10 s threshold yet.
        list.update(peer("bob-1", "Bob", None));
        assert!(list.prune_stale().is_empty());
    }
}
