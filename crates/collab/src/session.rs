//! `CollabSession`: one 2-peer live-collaboration session.
//!
//! Wraps a [`CollabDoc`] with the UDP transport reused from the
//! netcode crate (`netcode::transport::UdpTransport` — connected
//! UDP, same sandbox story as item 10: `sendto` returns EPERM in
//! this VM, connected `send` works; the bytes on the wire are
//! identical).
//!
//! ## Join flow (host's project wins — but only with consent)
//!
//! 1. The joiner sends `Hello` (re-sent until acknowledged).
//! 2. The host replies `JoinAck` + a chunked `Snapshot` (its full
//!   project, split into small datagrams — the transport receives
//!   into a 1024-byte buffer, so a whole project can never travel
//!   as one datagram; see `wire::split_snapshot`).
//! 3. The joiner holds the snapshot as a **pending offer**:
//!    its local project is untouched. The panel shows the host's
//!    name, project name, and object count and asks.
//! 4. `accept_join()` replaces the local project with the snapshot
//!    and sends `Joined`; `decline_join()` discards the offer, sends
//!    `Bye`, and the local project is untouched.
//! 5. Only after `Joined` does the host accept the joiner's ops,
//!    and only after accepting does the joiner apply the host's
//!    ops (ops that arrive early are buffered and applied in order
//!    after the accept).
//!
//! Ops made while not connected (or before the join is accepted)
//! still apply locally — they are local edits first, networked
//! second. A joiner's pre-accept local edits are discarded with
//! the local project when it accepts the host snapshot; that is
//! the documented cost of joining, and the panel says so before
//! the user accepts.

use crate::doc::{CollabDoc, OpOutcome};
use crate::op::{validate_op, Op, OpKind};
use crate::presence::{PeerPresence, PresenceList};
use crate::wire::{split_snapshot, CollabMessage, MAX_SNAPSHOT_BYTES, OP_REDUNDANCY};
use engine_core::Project;
use netcode::transport::UdpTransport;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::Duration;

/// Which side of the handshake this session is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Host,
    Joiner,
}

/// The host's project, offered to the joiner and waiting on an
/// explicit accept. Nothing here has touched the local project.
#[derive(Debug, Clone)]
pub struct PendingJoin {
    pub host_name: String,
    pub project_name: String,
    pub object_count: usize,
    pub project: Project,
}

/// Counters for the session (displayed by the editor panel).
#[derive(Debug, Clone, Default)]
pub struct SessionStats {
    pub packets_sent: u64,
    pub packets_received: u64,
    pub messages_decoded: u64,
    pub messages_rejected: u64,
    pub ops_sent: u64,
    pub ops_received: u64,
    pub ops_applied: u64,
    pub ops_superseded: u64,
    pub ops_rejected: u64,
}

/// Bound pre-readiness buffering while avoiding silent document divergence.
const MAX_BUFFERED_OPS: usize = 1000;

/// Suggest a unique peer id for a display name: the name plus the
/// process id and a nanosecond timestamp, so two editors both
/// calling themselves "Stanley" still get distinct op origins
/// (the `(lamport, origin)` tie-break needs distinct origins to
/// be meaningful).
pub fn suggest_peer_id(name: &str) -> String {
    let clean: String = name
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    let clean = if clean.is_empty() { "peer" } else { &clean };
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{clean}-{}-{nanos}", std::process::id())
}

/// A snapshot transfer in progress on the joiner side.
struct IncomingSnapshot {
    transfer_id: u64,
    total: u32,
    total_bytes: usize,
    chunks: HashMap<u32, String>,
}

/// A live 2-peer collaboration session over UDP.
pub struct CollabSession {
    doc: CollabDoc,
    transport: UdpTransport,
    role: Role,
    /// Display name shown to the peer.
    name: String,
    peer: Option<SocketAddr>,
    connected: bool,
    /// Host: the joiner sent `Joined`. Joiner: the user accepted
    /// the snapshot. Ops flow only when this is true.
    peer_ready: bool,
    pending_join: Option<PendingJoin>,
    /// Host display name from JoinAck, which may arrive before or after
    /// the chunked snapshot is assembled.
    pending_host_name: Option<String>,
    buffered_ops: Vec<Op>,
    presence: PresenceList,
    stats: SessionStats,
    /// Last non-fatal error (e.g. a snapshot too large to send).
    last_error: Option<String>,
    /// Id stamped on every snapshot transfer this session sends
    /// (host) — re-sends are idempotent, so the id is fixed per
    /// session, not per send.
    snapshot_transfer_id: u64,
    /// Snapshot chunks received so far (joiner only).
    snapshot_incoming: Option<IncomingSnapshot>,
}

impl CollabSession {
    fn new(doc: CollabDoc, name: String, role: Role, transport: UdpTransport) -> Self {
        let snapshot_transfer_id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(1)
            .max(1);
        Self {
            doc,
            transport,
            role,
            name,
            peer: None,
            connected: false,
            peer_ready: false,
            pending_join: None,
            pending_host_name: None,
            buffered_ops: Vec::new(),
            presence: PresenceList::new(),
            stats: SessionStats::default(),
            last_error: None,
            snapshot_transfer_id,
            snapshot_incoming: None,
        }
    }

    /// Host a session: bind `addr` (e.g. `"127.0.0.1:7778"` or
    /// `"0.0.0.0:7778"` for LAN) and wait for a joiner's `Hello`.
    /// The doc's peer id is the op origin; use
    /// [`suggest_peer_id`] when building it so origins are unique.
    pub fn host(doc: CollabDoc, name: impl Into<String>, addr: &str) -> std::io::Result<Self> {
        Ok(Self::new(
            doc,
            name.into(),
            Role::Host,
            UdpTransport::bind(addr)?,
        ))
    }

    /// Join a session at `host_addr`. Binds an ephemeral loopback
    /// port, sends the first `Hello` immediately, and re-sends it
    /// on every [`pump_handshake`](Self::pump_handshake) until the
    /// `JoinAck` arrives.
    pub fn join(
        doc: CollabDoc,
        name: impl Into<String>,
        host_addr: SocketAddr,
    ) -> std::io::Result<Self> {
        let mut session = Self::new(
            doc,
            name.into(),
            Role::Joiner,
            UdpTransport::bind_ephemeral()?,
        );
        session.peer = Some(host_addr);
        session.transport.connect_peer(host_addr)?;
        session.send_message(&CollabMessage::Hello {
            name: session.name.clone(),
        });
        Ok(session)
    }

    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.transport.local_addr()
    }

    pub fn role(&self) -> Role {
        self.role
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn is_connected(&self) -> bool {
        self.connected
    }

    /// True once ops flow both ways (host: `Joined` received;
    /// joiner: snapshot accepted).
    pub fn is_peer_ready(&self) -> bool {
        self.peer_ready
    }

    pub fn peer_addr(&self) -> Option<SocketAddr> {
        self.peer
    }

    pub fn doc(&self) -> &CollabDoc {
        &self.doc
    }

    pub fn doc_mut(&mut self) -> &mut CollabDoc {
        &mut self.doc
    }

    pub fn presence(&self) -> &PresenceList {
        &self.presence
    }

    pub fn pending_join(&self) -> Option<&PendingJoin> {
        self.pending_join.as_ref()
    }

    pub fn stats(&self) -> &SessionStats {
        &self.stats
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Pump the handshake without any other work: drain the socket
    /// (the host answers `Hello`s, the joiner learns the
    /// `JoinAck`) and, for the joiner, re-send `Hello`. Returns
    /// whether the session is connected now.
    pub fn pump_handshake(&mut self) -> bool {
        self.poll();
        if !self.connected && self.role == Role::Joiner && self.peer.is_some() {
            self.send_message(&CollabMessage::Hello {
                name: self.name.clone(),
            });
        }
        self.connected
    }

    /// Drain the socket and handle every message. Safe to call any
    /// time; never blocks. Also prunes stale presence entries.
    pub fn pump(&mut self) {
        self.poll();
        self.presence.prune_stale();
    }

    /// Pump for `duration`, sleeping 1 ms between pumps. (A
    /// test/dev helper — a real editor pumps on its own tick.)
    pub fn pump_for(&mut self, duration: Duration) {
        let deadline = std::time::Instant::now() + duration;
        loop {
            self.pump();
            if std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Make a local edit and send it to the peer (when connected
    /// and eligible to receive it). A host may send while the joiner
    /// is deciding; the joiner buffers those ops until accepting the
    /// snapshot. The edit applies locally even when offline — a local
    /// edit is a local edit first. Returns the stamped op.
    pub fn send_op(&mut self, kind: OpKind) -> Result<Op, String> {
        let op = self.doc.local_op(kind)?;
        if self.connected && (self.peer_ready || self.role == Role::Host) {
            self.stats.ops_sent += 1;
            let msg = CollabMessage::Op { op: op.clone() };
            for _ in 0..OP_REDUNDANCY {
                self.send_message(&msg);
            }
        }
        Ok(op)
    }

    /// Broadcast presence (display name + selected object id).
    /// No-op when not connected.
    pub fn send_presence(&mut self, selected_object: Option<String>) {
        if !self.connected {
            return;
        }
        self.send_message(&CollabMessage::Presence {
            peer_id: self.doc.peer_id().to_string(),
            name: self.name.clone(),
            selected_object,
        });
    }

    /// Accept the pending join offer: replace the local project
    /// with the host's snapshot, send `Joined`, and apply any ops
    /// buffered while waiting (in arrival order). The pre-accept
    /// local project is discarded — the panel must say so before
    /// the user accepts.
    pub fn accept_join(&mut self) -> Result<(), String> {
        let offer = self
            .pending_join
            .take()
            .ok_or_else(|| "no pending join offer to accept".to_string())?;
        self.doc.replace_project(offer.project)?;
        self.peer_ready = true;
        self.send_message(&CollabMessage::Joined {
            peer_id: self.doc.peer_id().to_string(),
            name: self.name.clone(),
        });
        let buffered = std::mem::take(&mut self.buffered_ops);
        for op in buffered {
            self.note_received_op(op);
        }
        Ok(())
    }

    /// Decline the pending join offer: discard the snapshot, send
    /// `Bye`, disconnect. The local project is untouched.
    pub fn decline_join(&mut self) {
        self.pending_join = None;
        self.pending_host_name = None;
        self.buffered_ops.clear();
        self.send_message(&CollabMessage::Bye {
            peer_id: self.doc.peer_id().to_string(),
        });
        self.connected = false;
        self.peer_ready = false;
    }

    /// Leave the session: tell the peer, drop presence, disconnect.
    pub fn stop(&mut self) {
        if self.connected {
            self.send_message(&CollabMessage::Bye {
                peer_id: self.doc.peer_id().to_string(),
            });
        }
        self.connected = false;
        self.peer_ready = false;
        self.peer = None;
        self.pending_join = None;
        self.pending_host_name = None;
        self.buffered_ops.clear();
    }

    /// Send the host's whole project to the joiner as a chunked
    /// snapshot (see `wire::split_snapshot`). Called on every
    /// `Hello` the host answers: the transfer id is fixed per
    /// session, so re-sends are idempotent — the joiner dedupes
    /// chunks by index and ignores re-sends once it has an offer.
    fn send_snapshot(&mut self) {
        let project_json = match self.doc.snapshot_json() {
            Ok(json) => json,
            Err(e) => {
                // The ack went out but the snapshot cannot: the
                // joiner waits on an offer that never comes, and
                // the panel shows this error.
                self.last_error = Some(e);
                return;
            }
        };
        let chunks = split_snapshot(&project_json);
        let transfer_id = self.snapshot_transfer_id;
        let total = chunks.len() as u32;
        self.send_message(&CollabMessage::SnapshotStart {
            transfer_id,
            total_chunks: total,
            total_bytes: project_json.len(),
        });
        for (i, chunk) in chunks.into_iter().enumerate() {
            self.send_message(&CollabMessage::SnapshotChunk {
                transfer_id,
                index: i as u32,
                total,
                chunk,
            });
        }
    }

    fn send_message(&mut self, msg: &CollabMessage) {
        match msg.encode() {
            Ok(bytes) => match self.transport.send(&bytes) {
                Ok(n) => {
                    self.stats.packets_sent += 1;
                    let _ = n;
                }
                Err(_) => {
                    // UDP send failure (peer gone, buffer full):
                    // the session keeps going; the peer simply
                    // never sees this datagram.
                }
            },
            Err(e) => {
                self.last_error = Some(e);
            }
        }
    }

    fn poll(&mut self) {
        for (bytes, from) in self.transport.recv_all() {
            self.stats.packets_received += 1;
            match CollabMessage::decode(&bytes) {
                Ok(msg) => {
                    self.stats.messages_decoded += 1;
                    self.handle_message(msg, from);
                }
                Err(_) => {
                    self.stats.messages_rejected += 1;
                }
            }
        }
    }

    fn handle_message(&mut self, msg: CollabMessage, from: SocketAddr) {
        match msg {
            CollabMessage::Hello { .. } => {
                if self.role != Role::Host {
                    return;
                }
                if self.peer.is_none() {
                    self.peer = Some(from);
                    let _ = self.transport.connect_peer(from);
                }
                if self.peer != Some(from) {
                    return;
                }
                // (Re-)acknowledge + (re-)send the snapshot: the
                // joiner re-sends Hello until the snapshot lands.
                // (No presence entry here: presence comes only from
                // Presence / Joined messages, so one peer is one
                // entry — a Hello-time placeholder would double it.)
                self.connected = true;
                self.send_message(&CollabMessage::JoinAck {
                    host_name: self.name.clone(),
                    project_name: self.doc.project().name.clone(),
                    object_count: self.doc.scene().objects.len(),
                });
                self.send_snapshot();
            }
            CollabMessage::JoinAck { host_name, .. } => {
                if self.role == Role::Joiner && Some(from) == self.peer {
                    self.connected = true;
                    if let Some(offer) = &mut self.pending_join {
                        offer.host_name = host_name;
                    } else if !self.peer_ready {
                        self.pending_host_name = Some(host_name);
                    }
                }
            }
            CollabMessage::SnapshotStart {
                transfer_id,
                total_chunks,
                total_bytes,
            } => {
                if self.role != Role::Joiner || Some(from) != self.peer {
                    return;
                }
                if self.pending_join.is_some() {
                    return; // Already have an offer.
                }
                if total_bytes > MAX_SNAPSHOT_BYTES {
                    self.stats.messages_rejected += 1;
                    self.last_error = Some(format!(
                        "snapshot too large: {total_bytes} bytes (max {MAX_SNAPSHOT_BYTES})"
                    ));
                    return;
                }
                if total_chunks == 0 {
                    self.stats.messages_rejected += 1;
                    return;
                }
                let fresh = match &self.snapshot_incoming {
                    Some(incoming) => incoming.transfer_id != transfer_id,
                    None => true,
                };
                if fresh {
                    self.snapshot_incoming = Some(IncomingSnapshot {
                        transfer_id,
                        total: total_chunks,
                        total_bytes,
                        chunks: HashMap::new(),
                    });
                }
            }
            CollabMessage::SnapshotChunk {
                transfer_id,
                index,
                total,
                chunk,
            } => {
                if self.role != Role::Joiner || Some(from) != self.peer {
                    return;
                }
                if self.pending_join.is_some() {
                    return; // Already have an offer.
                }
                let Some(incoming) = &mut self.snapshot_incoming else {
                    return; // Chunk without a start: ignore.
                };
                if incoming.transfer_id != transfer_id || incoming.total != total {
                    return; // Stale transfer: ignore.
                }
                if index >= total {
                    self.stats.messages_rejected += 1;
                    return;
                }
                let buffered_bytes: usize = incoming
                    .chunks
                    .iter()
                    .filter(|(chunk_index, _)| **chunk_index != index)
                    .map(|(_, chunk)| chunk.len())
                    .sum();
                if chunk.len() > incoming.total_bytes.saturating_sub(buffered_bytes) {
                    self.stats.messages_rejected += 1;
                    self.last_error =
                        Some("snapshot chunks exceed declared byte count".to_string());
                    self.snapshot_incoming = None;
                    return;
                }
                incoming.chunks.insert(index, chunk);
                if incoming.chunks.len() as u32 == incoming.total {
                    let incoming = self.snapshot_incoming.take().unwrap();
                    let mut project_json = String::new();
                    for i in 0..incoming.total {
                        project_json.push_str(&incoming.chunks[&i]);
                    }
                    match Project::from_json(&project_json) {
                        Ok(project) => {
                            let object_count =
                                project.scenes.first().map(|s| s.objects.len()).unwrap_or(0);
                            self.pending_join = Some(PendingJoin {
                                host_name: self.pending_host_name.take().unwrap_or_default(),
                                project_name: project.name.clone(),
                                object_count,
                                project,
                            });
                        }
                        Err(e) => {
                            self.stats.messages_rejected += 1;
                            self.last_error = Some(format!("snapshot parse failed: {e}"));
                        }
                    }
                }
            }
            CollabMessage::Op { op } => {
                if Some(from) != self.peer {
                    return;
                }
                self.stats.ops_received += 1;
                if !self.peer_ready {
                    if let Err(error) = validate_op(&op) {
                        self.stats.ops_rejected += 1;
                        self.last_error = Some(format!(
                            "invalid operation received before the peer was ready: {error}"
                        ));
                        return;
                    }
                    // Retransmitted UDP copies must not consume the
                    // bounded queue more than once.
                    if self
                        .buffered_ops
                        .iter()
                        .any(|buffered| buffered.origin == op.origin && buffered.seq == op.seq)
                    {
                        self.stats.ops_superseded += 1;
                        return;
                    }
                    // Never silently discard an accepted edit: if the
                    // bounded queue fills, stop this session and
                    // surface the need to reconnect/resynchronize.
                    if self.buffered_ops.len() >= MAX_BUFFERED_OPS {
                        self.stats.ops_rejected += 1;
                        self.last_error = Some(format!(
                            "too many operations arrived before the peer was ready (limit {MAX_BUFFERED_OPS}); session stopped to prevent divergent documents"
                        ));
                        self.stop();
                        return;
                    }
                    self.buffered_ops.push(op);
                    return;
                }
                self.note_received_op(op);
            }
            CollabMessage::Presence {
                peer_id,
                name,
                selected_object,
            } => {
                if Some(from) != self.peer {
                    return;
                }
                self.presence.update(PeerPresence {
                    peer_id,
                    name,
                    selected_object,
                });
            }
            CollabMessage::Joined { peer_id, name } => {
                if self.role == Role::Host && Some(from) == self.peer {
                    self.peer_ready = true;
                    self.presence.update(PeerPresence {
                        peer_id,
                        name,
                        selected_object: None,
                    });
                    // Any ops the joiner sent before Joined were
                    // buffered; apply them now, in order.
                    let buffered = std::mem::take(&mut self.buffered_ops);
                    for op in buffered {
                        self.note_received_op(op);
                    }
                }
            }
            CollabMessage::Bye { peer_id } => {
                if Some(from) == self.peer {
                    self.presence.remove(&peer_id);
                    // Also drop the Hello-time placeholder entry
                    // keyed by socket address, if present.
                    self.presence.remove(&format!("{from}"));
                    self.peer_ready = false;
                    self.connected = false;
                    self.peer = None;
                }
            }
        }
    }

    fn note_received_op(&mut self, op: Op) {
        match self.doc.receive_op(op) {
            OpOutcome::Applied => self.stats.ops_applied += 1,
            OpOutcome::Superseded => self.stats.ops_superseded += 1,
            OpOutcome::Rejected => self.stats.ops_rejected += 1,
            OpOutcome::Pending | OpOutcome::Duplicate => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::op::OpKind;
    use engine_core::Vec3;
    use serde_json::json;
    use std::time::Duration;

    fn handshake(host: &mut CollabSession, join: &mut CollabSession) {
        for _ in 0..2000 {
            let hc = host.pump_handshake();
            let jc = join.pump_handshake();
            if hc && jc {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(host.is_connected(), "host never connected");
        assert!(join.is_connected(), "joiner never connected");
        // Let the snapshot land on the joiner.
        join.pump_for(Duration::from_millis(200));
        assert!(
            join.pending_join().is_some(),
            "joiner never received the snapshot offer"
        );
    }

    #[test]
    fn host_join_handshake_offers_snapshot_without_touching_local() {
        let host_doc = CollabDoc::example(suggest_peer_id("alice"));
        let mut host = CollabSession::host(host_doc, "Alice", "127.0.0.1:0").unwrap();
        let host_addr = host.local_addr().unwrap();
        let join_doc = CollabDoc::new(Project::new("My Own Game"), suggest_peer_id("bob"));
        let mut join = CollabSession::join(join_doc, "Bob", host_addr).unwrap();
        handshake(&mut host, &mut join);
        // The offer describes the host project; the local project
        // is still the joiner's own.
        let offer = join.pending_join().unwrap();
        assert_eq!(offer.host_name, "Alice");
        assert_eq!(offer.project_name, "Collab Game");
        assert_eq!(offer.object_count, 2);
        assert_eq!(join.doc().project().name, "My Own Game");
        assert!(!join.is_peer_ready());
        assert!(!host.is_peer_ready());
    }

    #[test]
    fn pre_ready_ops_dedupe_and_stop_on_overflow() {
        let host_addr = "127.0.0.1:9".parse().unwrap();
        let mut join = CollabSession::join(
            CollabDoc::new(Project::new("Local"), "joiner"),
            "Joiner",
            host_addr,
        )
        .unwrap();
        join.handle_message(
            CollabMessage::JoinAck {
                host_name: "Host".into(),
                project_name: "Remote".into(),
                object_count: 0,
            },
            host_addr,
        );
        assert!(join.is_connected());

        let make_op = |seq: u64| Op {
            seq,
            lamport: seq,
            origin: "host".into(),
            kind: OpKind::MoveObject {
                id: "obj-coin".into(),
                position: Vec3::new(seq as f32, 0.0, 0.0),
            },
        };
        let first = make_op(1);
        for _ in 0..OP_REDUNDANCY {
            join.handle_message(CollabMessage::Op { op: first.clone() }, host_addr);
        }
        assert_eq!(join.buffered_ops.len(), 1);
        assert_eq!(join.stats().ops_superseded, (OP_REDUNDANCY - 1) as u64);

        for seq in 2..=MAX_BUFFERED_OPS as u64 {
            join.handle_message(CollabMessage::Op { op: make_op(seq) }, host_addr);
        }
        assert_eq!(join.buffered_ops.len(), MAX_BUFFERED_OPS);
        join.handle_message(
            CollabMessage::Op {
                op: make_op(MAX_BUFFERED_OPS as u64 + 1),
            },
            host_addr,
        );

        assert!(!join.is_connected());
        assert!(join.buffered_ops.is_empty());
        assert!(join
            .last_error()
            .is_some_and(|error| error.contains("session stopped")));
        assert_eq!(join.stats().ops_rejected, 1);
    }

    #[test]
    fn invalid_pre_ready_op_does_not_suppress_valid_retransmission() {
        let host_addr = "127.0.0.1:9".parse().unwrap();
        let mut join = CollabSession::join(
            CollabDoc::new(Project::new("Local"), "joiner"),
            "Joiner",
            host_addr,
        )
        .unwrap();
        join.handle_message(
            CollabMessage::JoinAck {
                host_name: "Host".into(),
                project_name: "Remote".into(),
                object_count: 0,
            },
            host_addr,
        );
        let project = CollabDoc::example("host").project().clone();
        let object_count = project.scenes[0].objects.len();
        join.pending_join = Some(PendingJoin {
            host_name: "Host".into(),
            project_name: project.name.clone(),
            object_count,
            project,
        });

        let invalid = Op {
            seq: 1,
            lamport: 1,
            origin: "host".into(),
            kind: OpKind::SetProperty {
                id: "obj-coin".into(),
                field: "not-a-field".into(),
                value: json!(true),
            },
        };
        let valid = Op {
            seq: 1,
            lamport: 1,
            origin: "host".into(),
            kind: OpKind::MoveObject {
                id: "obj-coin".into(),
                position: Vec3::new(9.0, 0.0, 0.0),
            },
        };
        join.handle_message(CollabMessage::Op { op: invalid }, host_addr);
        join.handle_message(CollabMessage::Op { op: valid }, host_addr);
        join.accept_join().unwrap();

        let coin = join
            .doc()
            .scene()
            .objects
            .iter()
            .find(|object| object.id == "obj-coin")
            .unwrap();
        assert_eq!(coin.position.x, 9.0);
        assert_eq!(join.stats().ops_applied, 1);
        assert_eq!(join.stats().ops_rejected, 1);
    }

    #[test]
    fn accept_join_replaces_project_and_ops_flow() {
        let mut host = CollabSession::host(
            CollabDoc::example(suggest_peer_id("alice")),
            "Alice",
            "127.0.0.1:0",
        )
        .unwrap();
        let host_addr = host.local_addr().unwrap();
        let mut join = CollabSession::join(
            CollabDoc::new(Project::new("My Own Game"), suggest_peer_id("bob")),
            "Bob",
            host_addr,
        )
        .unwrap();
        handshake(&mut host, &mut join);

        // Host edits after the snapshot offer reaches the joiner but
        // before acceptance must be buffered and applied after it.
        host.send_op(OpKind::MoveObject {
            id: "obj-coin".to_string(),
            position: Vec3::new(4.0, 1.0, 0.0),
        })
        .unwrap();
        join.pump_for(Duration::from_millis(100));
        assert_eq!(
            join.stats().ops_applied,
            0,
            "pre-accept edits stay buffered"
        );
        join.accept_join().unwrap();
        assert!(join.is_peer_ready());
        assert_eq!(join.doc().project().name, "Collab Game");
        let coin = join
            .doc()
            .scene()
            .objects
            .iter()
            .find(|o| o.id == "obj-coin")
            .unwrap();
        assert_eq!(
            coin.position.x, 4.0,
            "the buffered host edit must follow the snapshot"
        );
        // The host learns the joiner is ready.
        host.pump_for(Duration::from_millis(200));
        assert!(host.is_peer_ready());
        // An edit on the host now appears on the joiner.
        host.send_op(OpKind::MoveObject {
            id: "obj-coin".to_string(),
            position: Vec3::new(5.0, 1.0, 0.0),
        })
        .unwrap();
        join.pump_for(Duration::from_millis(300));
        let coin = join
            .doc()
            .scene()
            .objects
            .iter()
            .find(|o| o.id == "obj-coin")
            .unwrap();
        assert_eq!(coin.position.x, 5.0);
        assert_eq!(join.stats().ops_applied, 2);
    }

    #[test]
    fn decline_join_keeps_the_local_project() {
        let mut host = CollabSession::host(
            CollabDoc::example(suggest_peer_id("alice")),
            "Alice",
            "127.0.0.1:0",
        )
        .unwrap();
        let host_addr = host.local_addr().unwrap();
        let mut join = CollabSession::join(
            CollabDoc::new(Project::new("My Own Game"), suggest_peer_id("bob")),
            "Bob",
            host_addr,
        )
        .unwrap();
        handshake(&mut host, &mut join);
        join.decline_join();
        assert!(join.pending_join().is_none());
        assert!(!join.is_peer_ready());
        assert_eq!(join.doc().project().name, "My Own Game");
        assert_eq!(join.doc().scene().objects.len(), 0);
        // Nothing the host does afterwards touches the joiner.
        host.send_op(OpKind::MoveObject {
            id: "obj-coin".to_string(),
            position: Vec3::new(9.0, 9.0, 0.0),
        })
        .unwrap();
        join.pump_for(Duration::from_millis(200));
        assert_eq!(join.stats().ops_applied, 0);
    }

    #[test]
    fn presence_flows_and_bye_removes_the_peer() {
        let mut host = CollabSession::host(
            CollabDoc::example(suggest_peer_id("alice")),
            "Alice",
            "127.0.0.1:0",
        )
        .unwrap();
        let host_addr = host.local_addr().unwrap();
        let mut join = CollabSession::join(
            CollabDoc::new(Project::new("My Own Game"), suggest_peer_id("bob")),
            "Bob",
            host_addr,
        )
        .unwrap();
        handshake(&mut host, &mut join);
        join.accept_join().unwrap();
        host.pump_for(Duration::from_millis(100));
        // The joiner selects the coin; the host sees it.
        join.send_presence(Some("obj-coin".to_string()));
        host.pump_for(Duration::from_millis(200));
        let peers = host.presence().peers();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].name, "Bob");
        assert_eq!(peers[0].selected_object.as_deref(), Some("obj-coin"));
        // The joiner leaves; the host's presence list empties.
        join.stop();
        host.pump_for(Duration::from_millis(200));
        assert!(host.presence().is_empty());
        assert!(!host.is_connected());
    }

    #[test]
    fn invalid_op_on_the_wire_is_rejected_not_applied() {
        let mut host = CollabSession::host(
            CollabDoc::example(suggest_peer_id("alice")),
            "Alice",
            "127.0.0.1:0",
        )
        .unwrap();
        let host_addr = host.local_addr().unwrap();
        let mut join = CollabSession::join(
            CollabDoc::new(Project::new("My Own Game"), suggest_peer_id("bob")),
            "Bob",
            host_addr,
        )
        .unwrap();
        handshake(&mut host, &mut join);
        join.accept_join().unwrap();
        host.pump_for(Duration::from_millis(100));
        let before = join.doc().project_checksum();
        // A structurally valid op with an unknown field is
        // rejected by the doc, not applied.
        let op = Op {
            seq: 1,
            lamport: 1,
            origin: "mallory".to_string(),
            kind: OpKind::SetProperty {
                id: "obj-coin".to_string(),
                field: "teleport".to_string(),
                value: json!(true),
            },
        };
        assert_eq!(join.doc_mut().receive_op(op), OpOutcome::Rejected);
        assert_eq!(join.doc().project_checksum(), before);
        // The session still works afterwards: a good op from the
        // host still applies.
        host.send_op(OpKind::MoveObject {
            id: "obj-coin".to_string(),
            position: Vec3::new(3.0, 1.0, 0.0),
        })
        .unwrap();
        join.pump_for(Duration::from_millis(300));
        assert_eq!(join.stats().ops_applied, 1);
    }

    #[test]
    fn snapshot_reassembly_rejects_chunks_exceeding_declared_size() {
        let mut join = CollabSession::join(
            CollabDoc::new(Project::new("Local"), "bob"),
            "Bob",
            "127.0.0.1:9".parse().unwrap(),
        )
        .unwrap();
        let peer = join.peer.unwrap();
        join.handle_message(
            CollabMessage::SnapshotStart {
                transfer_id: 7,
                total_chunks: 2,
                total_bytes: 1,
            },
            peer,
        );
        join.handle_message(
            CollabMessage::SnapshotChunk {
                transfer_id: 7,
                index: 0,
                total: 2,
                chunk: "a".to_string(),
            },
            peer,
        );
        assert!(join.snapshot_incoming.is_some());
        join.handle_message(
            CollabMessage::SnapshotChunk {
                transfer_id: 7,
                index: 1,
                total: 2,
                chunk: "b".to_string(),
            },
            peer,
        );
        assert!(join.snapshot_incoming.is_none());
        assert!(join.pending_join.is_none());
        assert_eq!(join.stats.messages_rejected, 1);
    }
}
