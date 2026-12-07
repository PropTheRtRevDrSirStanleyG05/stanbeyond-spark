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
//! 1. The joiner sends `Hello` (re-sent until acknowledged),
//!    carrying its session token (see [`SessionAuth`]). A host
//!    with a token configured answers a mismatched token with
//!    `AuthRejected` and never connects; with no token configured
//!    the host accepts any Hello (the v0.1 loopback/LAN-open
//!    behaviour). The token travels in cleartext — it is NOT
//!    encryption, and internet play must NOT be claimed secure on
//!    this handshake alone (full DTLS is the follow-up).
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
use crate::wire::{split_snapshot, CollabMessage, MAX_SNAPSHOT_BYTES, SNAPSHOT_CHUNK_CHARS};
use engine_core::Project;
use netcode::session::SessionAuth;
use netcode::transport::UdpTransport;
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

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
    /// Ops the peer acknowledged (`OpAck` received).
    pub ops_acked: u64,
    /// Retransmissions sent for unacknowledged ops.
    pub ops_retried: u64,
    /// Ops given up on after the retry cap (see
    /// [`OP_MAX_ATTEMPTS`]): the peer never acked them. The
    /// failure is also in [`CollabSession::last_error`].
    pub ops_unacked: u64,
    /// Hellos this host rejected for a token mismatch (host side
    /// only). Each rejection also sends an `AuthRejected` to the
    /// joiner so the failure is visible on both sides.
    pub auth_rejections: u64,
    /// `AuthRejected` messages this joiner received (joiner side
    /// only). The reason is in
    /// [`CollabSession::last_auth_error`].
    pub auth_rejections_received: u64,
    /// Snapshot chunks the joiner acknowledged (`ChunkAck`).
    pub snapshot_chunks_acked: u64,
    /// Snapshot-chunk retransmissions sent by the host.
    pub snapshot_chunks_retried: u64,
    /// Snapshot chunks given up on after the retry cap.
    pub snapshot_chunks_unacked: u64,
}

/// How long an unacknowledged op / snapshot chunk waits before
/// being retransmitted.
pub const OP_RETRY_INTERVAL: Duration = Duration::from_millis(50);
/// How long an unacknowledged snapshot chunk waits before being
/// retransmitted.
pub const CHUNK_RETRY_INTERVAL: Duration = Duration::from_millis(50);
/// Total sends per op (initial send + retries) before the sender
/// gives up and reports the op as unacknowledged.
pub const OP_MAX_ATTEMPTS: u32 = 5;
/// Total sends per snapshot chunk (initial send + retries) before
/// the host gives up and reports the chunk as unacknowledged.
pub const CHUNK_MAX_ATTEMPTS: u32 = 5;

/// One op this session sent and is waiting for an `OpAck` for.
struct PendingOp {
    op: Op,
    attempts: u32,
    last_sent: Instant,
}

/// One snapshot transfer this host is sending, waiting for per-chunk
/// `ChunkAck`s from the joiner.
struct PendingSnapshot {
    transfer_id: u64,
    total_bytes: usize,
    chunks: Vec<String>,
    acked: HashSet<u32>,
    attempts: u32,
    last_sent: Instant,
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
    buffered_bytes: usize,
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
    /// Last successfully assembled transfer, retained to ack duplicate
    /// chunks even after its offer has been created or accepted.
    completed_snapshot: Option<(u64, u32)>,
    /// Ops this session sent and is waiting for an `OpAck` for,
    /// keyed by `(origin, seq)`. Retried by [`pump`](Self::pump)
    /// until acked or the retry cap.
    pending_ops: HashMap<(String, u64), PendingOp>,
    /// Snapshot transfer this host is sending, waiting for per-chunk
    /// `ChunkAck`s. Retried by [`pump`](Self::pump) until every
    /// chunk is acked or the retry cap.
    pending_snapshot: Option<PendingSnapshot>,
    /// TEST/DEV ONLY: drop this many of the next `Op` datagrams
    /// instead of sending them, to prove ack/retry recovers a lost
    /// op. Never set in production: it simulates packet loss.
    test_drop_next_ops: usize,
    /// TEST/DEV ONLY: drop this many of the next `SnapshotChunk`
    /// datagrams instead of sending them, to prove chunk ack/retry
    /// recovers a lost chunk. Never set in production.
    test_drop_next_snapshot_chunks: usize,
    /// Session authentication (see [`SessionAuth`], re-exported
    /// from the netcode crate). Host: the token a Hello must carry
    /// (`None` = accept any). Joiner: the token sent in every Hello.
    auth: SessionAuth,
    /// The joiner's last auth failure, if any: the reason from the
    /// host's `AuthRejected`. While set, the joiner stops
    /// re-sending Hello; set a corrected token with
    /// [`set_join_token`](Self::set_join_token) to clear it and
    /// resume the handshake.
    auth_rejected: Option<String>,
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
            completed_snapshot: None,
            pending_ops: HashMap::new(),
            pending_snapshot: None,
            test_drop_next_ops: 0,
            test_drop_next_snapshot_chunks: 0,
            auth: SessionAuth::open(),
            auth_rejected: None,
        }
    }

    /// Host a session: bind `addr` (e.g. `"127.0.0.1:7778"` or
    /// `"0.0.0.0:7778"` for LAN) and wait for a joiner's `Hello`.
    /// The doc's peer id is the op origin; use
    /// [`suggest_peer_id`] when building it so origins are unique.
    /// No token is configured: any Hello is accepted (the v0.1
    /// loopback/LAN-open behaviour). For LAN play, use
    /// [`host_with_token`](Self::host_with_token) instead.
    pub fn host(doc: CollabDoc, name: impl Into<String>, addr: &str) -> std::io::Result<Self> {
        Ok(Self::new(
            doc,
            name.into(),
            Role::Host,
            UdpTransport::bind(addr)?,
        ))
    }

    /// Host a session that requires a token: only Hellos carrying
    /// exactly `token` are accepted; anything else is answered
    /// with `AuthRejected` and never connects (see
    /// [`SessionAuth`]). The token is host configuration, never a
    /// hardcoded secret — the operator sets it and shares it with
    /// the joiner out of band.
    pub fn host_with_token(
        doc: CollabDoc,
        name: impl Into<String>,
        addr: &str,
        token: impl Into<String>,
    ) -> std::io::Result<Self> {
        let auth = SessionAuth::with_token(token)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
        let mut session = Self::new(doc, name.into(), Role::Host, UdpTransport::bind(addr)?);
        session.auth = auth;
        Ok(session)
    }

    /// The session's auth configuration (host token requirement /
    /// joiner token). See [`SessionAuth`].
    pub fn auth(&self) -> &SessionAuth {
        &self.auth
    }

    /// The joiner's last auth failure, if the host rejected its
    /// Hello (`AuthRejected` reason). `None` when no rejection has
    /// been received. Cleared by [`set_join_token`](Self::set_join_token).
    pub fn last_auth_error(&self) -> Option<&str> {
        self.auth_rejected.as_deref()
    }

    /// Set (or replace) the token this joiner sends in every
    /// `Hello`, and clear any recorded auth failure so the
    /// handshake resumes. No-op for a host (hosts check tokens,
    /// they do not send them) — use
    /// [`host_with_token`](Self::host_with_token) to set a host token.
    pub fn set_join_token(&mut self, token: impl Into<String>) {
        self.auth.token = Some(token.into());
        self.auth_rejected = None;
    }

    /// Join a session at `host_addr`. Binds an ephemeral loopback
    /// port, sends the first `Hello` immediately, and re-sends it
    /// on every [`pump_handshake`](Self::pump_handshake) until the
    /// `JoinAck` arrives. Sends an empty token — use
    /// [`join_with_token`](Self::join_with_token) when the host
    /// requires one.
    pub fn join(
        doc: CollabDoc,
        name: impl Into<String>,
        host_addr: SocketAddr,
    ) -> std::io::Result<Self> {
        Self::join_with_token(doc, name, host_addr, "")
    }

    /// Join a session at `host_addr` with a token: the token is
    /// carried in every `Hello` until the `JoinAck` arrives. A host
    /// that requires a different token answers `AuthRejected`
    /// (see [`last_auth_error`](Self::last_auth_error)).
    pub fn join_with_token(
        doc: CollabDoc,
        name: impl Into<String>,
        host_addr: SocketAddr,
        token: impl Into<String>,
    ) -> std::io::Result<Self> {
        let mut session = Self::new(
            doc,
            name.into(),
            Role::Joiner,
            UdpTransport::bind_ephemeral()?,
        );
        session.peer = Some(host_addr);
        session.transport.connect_peer(host_addr)?;
        session.auth.token = Some(token.into());
        session.send_hello();
        Ok(session)
    }

    /// Send one `Hello` carrying this side's display name and join token.
    fn send_hello(&mut self) {
        let token = self.auth.join_token().to_string();
        self.send_message(&CollabMessage::Hello {
            name: self.name.clone(),
            token,
        });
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

    /// TEST/DEV ONLY: drop the next `n` `Op` datagrams instead of
    /// sending them, to prove ack/retry recovers a lost op.
    /// Simulates packet loss; never set in production.
    pub fn set_test_drop_next_ops(&mut self, n: usize) {
        self.test_drop_next_ops = n;
    }

    /// TEST/DEV ONLY: drop the next `n` `SnapshotChunk` datagrams
    /// instead of sending them, to prove chunk ack/retry recovers a
    /// lost chunk. Simulates packet loss; never set in production.
    pub fn set_test_drop_next_snapshot_chunks(&mut self, n: usize) {
        self.test_drop_next_snapshot_chunks = n;
    }

    /// Ops sent and still waiting for an `OpAck`.
    pub fn unacked_op_count(&self) -> usize {
        self.pending_ops.len()
    }

    /// Snapshot chunks sent and still waiting for a `ChunkAck`
    /// (0 when no transfer is in flight).
    pub fn unacked_snapshot_chunk_count(&self) -> usize {
        match &self.pending_snapshot {
            Some(p) => p.chunks.len() - p.acked.len(),
            None => 0,
        }
    }

    /// Pump the handshake without any other work: drain the socket
    /// (the host answers `Hello`s, the joiner learns the
    /// `JoinAck`) and, for the joiner, re-send `Hello`. Returns
    /// whether the session is connected now.
    pub fn pump_handshake(&mut self) -> bool {
        self.poll();
        self.retry_pending();
        if !self.connected
            && self.role == Role::Joiner
            && self.peer.is_some()
            && self.auth_rejected.is_none()
        {
            self.send_hello();
        }
        self.connected
    }

    /// Drain the socket and handle every message. Safe to call any
    /// time; never blocks. Also prunes stale presence entries and
    /// retries unacknowledged ops / snapshot chunks.
    pub fn pump(&mut self) {
        self.poll();
        self.retry_pending();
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

    /// Make a local edit in the main (first) scene and send it to
    /// the peer (when connected and eligible to receive it). See
    /// [`send_op_in_scene`](Self::send_op_in_scene) for other scenes.
    pub fn send_op(&mut self, kind: OpKind) -> Result<Op, String> {
        self.send_op_in_scene(kind, 0)
    }

    /// Make a local edit addressing scene `scene` and send it to
    /// the peer (when connected and eligible to receive it). A host
    /// may send while the joiner is deciding; the joiner buffers
    /// those ops until accepting the snapshot. The edit applies
    /// locally even when offline — a local edit is a local edit
    /// first. Returns the stamped op.
    ///
    /// Delivery is ack/retry, not fire-and-forget: the op is sent
    /// once, registered as pending, and retransmitted by
    /// [`pump`](Self::pump) until the peer's `OpAck` arrives or
    /// [`OP_MAX_ATTEMPTS`] sends have gone unanswered — then the
    /// op is reported in [`stats`](Self::stats) (`ops_unacked`)
    /// and [`last_error`](Self::last_error), never silently
    /// dropped. The receiver dedupes on `(origin, seq)`, so a
    /// retransmission never applies twice.
    pub fn send_op_in_scene(&mut self, kind: OpKind, scene: usize) -> Result<Op, String> {
        let op = self.doc.local_op_in_scene(kind, scene)?;
        if self.connected && (self.peer_ready || self.role == Role::Host) {
            self.stats.ops_sent += 1;
            self.pending_ops.insert(
                (op.origin.clone(), op.seq),
                PendingOp {
                    op: op.clone(),
                    attempts: 1,
                    last_sent: Instant::now(),
                },
            );
            self.send_message(&CollabMessage::Op { op: op.clone() });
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
        self.pending_ops.clear();
        self.pending_snapshot = None;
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
        self.completed_snapshot = None;
        self.buffered_ops.clear();
        self.pending_ops.clear();
        self.pending_snapshot = None;
    }

    /// Send the host's whole project to the joiner as a chunked
    /// snapshot (see `wire::split_snapshot`). Called on every
    /// `Hello` the host answers: the transfer id is fixed per
    /// session, so re-sends are idempotent — the joiner dedupes
    /// chunks by index and ignores re-sends once it has an offer.
    ///
    /// Delivery is ack/retry: the transfer is registered as
    /// pending and unacknowledged chunks are retransmitted by
    /// [`pump`](Self::pump) (re-sending `SnapshotStart` first, so
    /// a lost start cannot strand the transfer) until every chunk
    /// is acked or [`CHUNK_MAX_ATTEMPTS`] sends have gone
    /// unanswered — then the missing chunks are reported in
    /// [`stats`](Self::stats) (`snapshot_chunks_unacked`) and
    /// [`last_error`](Self::last_error).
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
        let total_bytes = project_json.len();
        self.pending_snapshot = Some(PendingSnapshot {
            transfer_id,
            total_bytes,
            chunks: chunks.clone(),
            acked: HashSet::new(),
            attempts: 1,
            last_sent: Instant::now(),
        });
        self.send_snapshot_start(transfer_id, total, total_bytes);
        for (i, chunk) in chunks.into_iter().enumerate() {
            self.send_message(&CollabMessage::SnapshotChunk {
                transfer_id,
                index: i as u32,
                total,
                chunk,
            });
        }
    }

    fn send_snapshot_start(&mut self, transfer_id: u64, total_chunks: u32, total_bytes: usize) {
        self.send_message(&CollabMessage::SnapshotStart {
            transfer_id,
            total_chunks,
            total_bytes,
        });
    }

    /// Retransmit unacknowledged ops and snapshot chunks whose
    /// retry interval has elapsed; give up (and report) once the
    /// attempt cap is hit. Called from [`pump`](Self::pump) and
    /// [`pump_handshake`](Self::pump_handshake).
    fn retry_pending(&mut self) {
        let now = Instant::now();
        // --- Ops: one retransmission per pending op per interval. ---
        let mut give_up: Vec<(String, u64)> = Vec::new();
        let mut resend: Vec<Op> = Vec::new();
        for (key, pending) in self.pending_ops.iter_mut() {
            if now.duration_since(pending.last_sent) < OP_RETRY_INTERVAL {
                continue;
            }
            if pending.attempts >= OP_MAX_ATTEMPTS {
                give_up.push(key.clone());
            } else {
                pending.attempts += 1;
                pending.last_sent = now;
                resend.push(pending.op.clone());
            }
        }
        for op in resend {
            self.stats.ops_retried += 1;
            self.send_message(&CollabMessage::Op { op });
        }
        for (origin, seq) in give_up {
            self.pending_ops.remove(&(origin.clone(), seq));
            self.stats.ops_unacked += 1;
            self.last_error = Some(format!(
                "op ({origin}, seq {seq}) unacknowledged after {OP_MAX_ATTEMPTS} sends — \
                the peer may be gone; reconnect to resynchronize"
            ));
        }
        // --- Snapshot chunks: re-send the start, then every chunk
        // still unacked, per interval. ---
        let mut snapshot_give_up = false;
        let mut snapshot_resend: Vec<(u64, u32, u32, String)> = Vec::new();
        if let Some(pending) = &mut self.pending_snapshot {
            if now.duration_since(pending.last_sent) >= CHUNK_RETRY_INTERVAL {
                if pending.attempts >= CHUNK_MAX_ATTEMPTS {
                    snapshot_give_up = true;
                } else {
                    pending.attempts += 1;
                    pending.last_sent = now;
                    let total = pending.chunks.len() as u32;
                    for (i, chunk) in pending.chunks.iter().enumerate() {
                        if !pending.acked.contains(&(i as u32)) {
                            snapshot_resend.push((
                                pending.transfer_id,
                                i as u32,
                                total,
                                chunk.clone(),
                            ));
                        }
                    }
                }
            }
        }
        if snapshot_give_up {
            if let Some(pending) = self.pending_snapshot.take() {
                let missing = pending.chunks.len() - pending.acked.len();
                self.stats.snapshot_chunks_unacked += missing as u64;
                self.last_error = Some(format!(
                    "snapshot transfer {} incomplete: {missing} chunk(s) unacknowledged after \
                    {CHUNK_MAX_ATTEMPTS} sends — the joiner may be gone; rejoin to resynchronize",
                    pending.transfer_id
                ));
            }
        } else if !snapshot_resend.is_empty() {
            let (transfer_id, total) = {
                let pending = self.pending_snapshot.as_ref().unwrap();
                (pending.transfer_id, pending.chunks.len() as u32)
            };
            self.send_snapshot_start(transfer_id, total, {
                self.pending_snapshot.as_ref().unwrap().total_bytes
            });
            for (tid, index, total, chunk) in snapshot_resend {
                self.stats.snapshot_chunks_retried += 1;
                self.send_message(&CollabMessage::SnapshotChunk {
                    transfer_id: tid,
                    index,
                    total,
                    chunk,
                });
            }
        }
    }

    fn send_message(&mut self, msg: &CollabMessage) {
        // TEST/DEV loss simulation (see set_test_drop_next_ops /
        // set_test_drop_next_snapshot_chunks): swallow the datagram
        // instead of sending it, so ack/retry has something to
        // recover from. The datagram is counted nowhere — as far
        // as the peer is concerned it never existed.
        match msg {
            CollabMessage::Op { .. } if self.test_drop_next_ops > 0 => {
                self.test_drop_next_ops -= 1;
                return;
            }
            CollabMessage::SnapshotChunk { .. } if self.test_drop_next_snapshot_chunks > 0 => {
                self.test_drop_next_snapshot_chunks -= 1;
                return;
            }
            _ => {}
        }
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
            CollabMessage::Hello { token, .. } => {
                if self.role != Role::Host {
                    return;
                }
                // Auth gate (Phase 2b): a host with a token
                // configured accepts only Hellos carrying exactly
                // that token. A mismatch is answered with
                // AuthRejected and never connects — the peer is not
                // recorded and no JoinAck or snapshot is sent.
                if let Some(expected) = self.auth.token.clone() {
                    if !netcode::transport::tokens_equal(&token, &expected) {
                        self.stats.auth_rejections += 1;
                        // The rejection must actually REACH the
                        // sender — but this socket only sends to its
                        // connected peer, and the rejected joiner is
                        // (deliberately) not it. So connect briefly
                        // to the sender, send, and restore: if a
                        // peer was already accepted, leave the
                        // connection to it alone; otherwise
                        // disconnect again so the host stays able to
                        // hear the next (good) Hello. (A Hello from
                        // a second joiner can only arrive while no
                        // peer is connected at all — once connected,
                        // the kernel drops other senders — so
                        // `had_peer` here means the rejection is for
                        // the peer itself.)
                        let had_peer = self.peer.is_some();
                        let _ = self.transport.connect_peer(from);
                        self.send_message(&CollabMessage::AuthRejected {
                            reason: "authentication failed: token mismatch — \
                                this session requires a token; check the host's \
                                session token and retry"
                                .to_string(),
                        });
                        if !had_peer {
                            let _ = self.transport.disconnect();
                        }
                        return;
                    }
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
            CollabMessage::AuthRejected { reason } => {
                if self.role == Role::Joiner {
                    // The host refused our token. Record the reason
                    // and stop re-sending Hello until the token is
                    // corrected with set_join_token.
                    self.stats.auth_rejections_received += 1;
                    self.auth_rejected = Some(reason);
                }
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
                // `split_snapshot` targets byte offsets and can back up
                // by up to three bytes to preserve a UTF-8 boundary. A
                // non-final chunk can therefore be as short as 697 bytes.
                let min_full_chunk_bytes = SNAPSHOT_CHUNK_CHARS - 3;
                let max_chunks_for_size =
                    (total_bytes + min_full_chunk_bytes - 1) / min_full_chunk_bytes;
                if total_bytes == 0 || total_chunks as usize > max_chunks_for_size {
                    self.stats.messages_rejected += 1;
                    self.last_error = Some(
                        "snapshot chunk count is inconsistent with its declared byte count"
                            .to_string(),
                    );
                    return;
                }
                let fresh = match &self.snapshot_incoming {
                    Some(incoming) => incoming.transfer_id != transfer_id,
                    None => true,
                };
                if fresh {
                    if self
                        .completed_snapshot
                        .is_some_and(|(completed_id, _)| completed_id != transfer_id)
                    {
                        self.completed_snapshot = None;
                    }
                    self.snapshot_incoming = Some(IncomingSnapshot {
                        transfer_id,
                        total: total_chunks,
                        total_bytes,
                        buffered_bytes: 0,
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
                    if self.completed_snapshot == Some((transfer_id, total)) && index < total {
                        self.send_message(&CollabMessage::ChunkAck { transfer_id, index });
                    }
                    return; // Already have an offer.
                }
                if self.completed_snapshot == Some((transfer_id, total)) && index < total {
                    self.send_message(&CollabMessage::ChunkAck { transfer_id, index });
                    return;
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
                if chunk.is_empty() {
                    self.stats.messages_rejected += 1;
                    self.last_error = Some("snapshot contains an empty chunk".to_string());
                    self.snapshot_incoming = None;
                    return;
                }
                let previous_chunk_bytes =
                    incoming.chunks.get(&index).map(String::len).unwrap_or(0);
                let buffered_bytes = incoming.buffered_bytes.saturating_sub(previous_chunk_bytes);
                let Some(next_buffered_bytes) = buffered_bytes.checked_add(chunk.len()) else {
                    self.stats.messages_rejected += 1;
                    self.last_error =
                        Some("snapshot chunks exceed declared byte count".to_string());
                    self.snapshot_incoming = None;
                    return;
                };
                if next_buffered_bytes > incoming.total_bytes {
                    self.stats.messages_rejected += 1;
                    self.last_error =
                        Some("snapshot chunks exceed declared byte count".to_string());
                    self.snapshot_incoming = None;
                    return;
                }
                incoming.buffered_bytes = next_buffered_bytes;
                incoming.chunks.insert(index, chunk);
                let complete = incoming.chunks.len() as u32 == incoming.total;
                if complete && incoming.buffered_bytes != incoming.total_bytes {
                    self.stats.messages_rejected += 1;
                    self.last_error =
                        Some("snapshot chunks do not match declared byte count".to_string());
                    self.snapshot_incoming = None;
                    return;
                }
                // The borrow of `incoming` ends here (its last use
                // is the line above), so sending the ack — which
                // needs `&mut self` — may follow.
                // Acknowledge every chunk receipt (duplicates
                // included — the ack is idempotent, and the host
                // needs it to stop retransmitting).
                self.send_message(&CollabMessage::ChunkAck { transfer_id, index });
                if complete {
                    let incoming = self.snapshot_incoming.take().unwrap();
                    let mut project_json = String::new();
                    for i in 0..incoming.total {
                        project_json.push_str(&incoming.chunks[&i]);
                    }
                    match Project::from_json(&project_json) {
                        Ok(project) => {
                            let object_count =
                                project.scenes.first().map(|s| s.objects.len()).unwrap_or(0);
                            self.completed_snapshot = Some((incoming.transfer_id, incoming.total));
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
                        // No ack: an invalid op is never acked, so
                        // the sender retries it to the cap and then
                        // reports it as unacknowledged.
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
                    } else {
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
                        self.buffered_ops.push(op.clone());
                    }
                    // A valid buffered op is acked now — the sender
                    // must not keep retransmitting an op that is
                    // safely queued for the accept.
                    self.send_message(&CollabMessage::OpAck {
                        origin: op.origin,
                        seq: op.seq,
                    });
                    return;
                }
                // The op is applied (or superseded/duplicated) and
                // then acked — except a rejected op, which is never
                // acked, so the sender retries it to the cap and
                // reports it.
                let outcome = self.note_received_op(op.clone());
                if outcome != OpOutcome::Rejected {
                    self.send_message(&CollabMessage::OpAck {
                        origin: op.origin,
                        seq: op.seq,
                    });
                }
            }
            CollabMessage::OpAck { origin, seq } => {
                if Some(from) != self.peer {
                    return;
                }
                if self.pending_ops.remove(&(origin, seq)).is_some() {
                    self.stats.ops_acked += 1;
                }
            }
            CollabMessage::ChunkAck { transfer_id, index } => {
                if Some(from) != self.peer {
                    return;
                }
                if let Some(pending) = &mut self.pending_snapshot {
                    if pending.transfer_id == transfer_id {
                        if index as usize >= pending.chunks.len() {
                            self.stats.messages_rejected += 1;
                            return;
                        }
                        if pending.acked.insert(index) {
                            self.stats.snapshot_chunks_acked += 1;
                            if pending.acked.len() == pending.chunks.len() {
                                self.pending_snapshot = None;
                            }
                        }
                    }
                }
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
                    self.pending_join = None;
                    self.pending_host_name = None;
                    self.buffered_ops.clear();
                    self.pending_ops.clear();
                    self.pending_snapshot = None;
                    self.snapshot_incoming = None;
                    self.completed_snapshot = None;
                    if self.role == Role::Host {
                        // A connected UDP socket filters out every sender
                        // except the departed peer. Rebind it before making
                        // this host available for another joiner.
                        match self.transport.disconnect() {
                            Ok(()) => self.peer = None,
                            Err(error) => {
                                self.last_error = Some(format!(
                                    "could not release collaboration peer after Bye: {error}"
                                ));
                            }
                        }
                    } else {
                        self.peer = None;
                    }
                }
            }
        }
    }

    fn note_received_op(&mut self, op: Op) -> OpOutcome {
        let outcome = self.doc.receive_op(op);
        match outcome {
            OpOutcome::Applied => self.stats.ops_applied += 1,
            OpOutcome::Superseded => self.stats.ops_superseded += 1,
            OpOutcome::Rejected => self.stats.ops_rejected += 1,
            OpOutcome::Pending | OpOutcome::Duplicate => {}
        }
        outcome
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
        // Let the snapshot land on the joiner. Both sides must keep
        // pumping while it transfers: the host only retries a
        // dropped chunk when IT pumps, so pumping the joiner alone
        // would starve the retry and the offer would never land
        // (real editors tick both sides concurrently).
        pump_both(host, join, Duration::from_millis(200));
        assert!(
            join.pending_join().is_some(),
            "joiner never received the snapshot offer"
        );
    }

    /// Pump both sessions interleaved, as two editors ticking
    /// concurrently would. Sequential pumping (one side alone for
    /// hundreds of ms) starves the other side's retries: a sender
    /// burns its whole retry budget before the receiver ever runs.
    fn pump_both(host: &mut CollabSession, join: &mut CollabSession, duration: Duration) {
        let deadline = std::time::Instant::now() + duration;
        loop {
            host.pump();
            join.pump();
            if std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn snapshot_receiver_rejects_impossible_chunk_counts_and_empty_chunks() {
        let host = CollabSession::host(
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

        join.handle_message(
            CollabMessage::SnapshotStart {
                transfer_id: 1,
                total_chunks: u32::MAX,
                total_bytes: 0,
            },
            host_addr,
        );
        assert!(join.snapshot_incoming.is_none());
        assert_eq!(join.stats().messages_rejected, 1);

        join.handle_message(
            CollabMessage::SnapshotStart {
                transfer_id: 2,
                total_chunks: 1,
                total_bytes: 1,
            },
            host_addr,
        );
        assert!(join.snapshot_incoming.is_some());
        join.handle_message(
            CollabMessage::SnapshotChunk {
                transfer_id: 2,
                index: 0,
                total: 1,
                chunk: String::new(),
            },
            host_addr,
        );
        assert!(join.snapshot_incoming.is_none());
        assert_eq!(join.stats().messages_rejected, 2);
    }

    #[test]
    fn snapshot_receiver_accepts_unicode_chunks_emitted_by_splitter() {
        let empty_project_json = Project::new("").to_json().unwrap();
        let name_value_start =
            empty_project_json.find("\"name\": \"\"").unwrap() + "\"name\": \"".len();
        let boundary = (name_value_start + 2 + SNAPSHOT_CHUNK_CHARS - 1) / SNAPSHOT_CHUNK_CHARS
            * SNAPSHOT_CHUNK_CHARS;
        let name_prefix_bytes = boundary - 2 - name_value_start;
        let minimum_json_bytes = empty_project_json.len() + 2 * (name_prefix_bytes + "😀".len());
        let target_chunks =
            (minimum_json_bytes + SNAPSHOT_CHUNK_CHARS - 1) / SNAPSHOT_CHUNK_CHARS + 1;
        let target_json_bytes = target_chunks * SNAPSHOT_CHUNK_CHARS - empty_project_json.len() % 2;
        let name_bytes = (target_json_bytes - empty_project_json.len()) / 2;
        assert!(name_bytes >= name_prefix_bytes + "😀".len());
        let name = format!(
            "{}😀{}",
            "a".repeat(name_prefix_bytes),
            "a".repeat(name_bytes - name_prefix_bytes - "😀".len())
        );
        let project = Project::new(&name);
        let project_json = project.to_json().unwrap();
        assert_eq!(project_json.len(), target_json_bytes);

        let chunks = split_snapshot(&project_json);
        let old_byte_ceiling =
            (project_json.len() + SNAPSHOT_CHUNK_CHARS - 1) / SNAPSHOT_CHUNK_CHARS;
        assert!(chunks.len() > old_byte_ceiling);

        let host = CollabSession::host(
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

        let total_chunks = chunks.len() as u32;
        join.handle_message(
            CollabMessage::SnapshotStart {
                transfer_id: 3,
                total_chunks,
                total_bytes: project_json.len(),
            },
            host_addr,
        );
        for (index, chunk) in chunks.into_iter().enumerate() {
            join.handle_message(
                CollabMessage::SnapshotChunk {
                    transfer_id: 3,
                    index: index as u32,
                    total: total_chunks,
                    chunk,
                },
                host_addr,
            );
        }
        let offer = join.pending_join().expect("valid snapshot was rejected");
        assert_eq!(offer.project.name, name);
    }

    #[test]
    fn auth_token_accepts_match_and_rejects_mismatch() {
        // Host requires a token; joiner with the right token connects.
        let mut host = CollabSession::host_with_token(
            CollabDoc::example(suggest_peer_id("alice")),
            "Alice",
            "127.0.0.1:0",
            "spark-7f3a",
        )
        .unwrap();
        let host_addr = host.local_addr().unwrap();
        let mut join = CollabSession::join_with_token(
            CollabDoc::new(Project::new("My Own Game"), suggest_peer_id("bob")),
            "Bob",
            host_addr,
            "spark-7f3a",
        )
        .unwrap();
        handshake(&mut host, &mut join);
        assert!(
            join.pending_join().is_some(),
            "right token must reach the snapshot offer"
        );
        assert_eq!(host.stats().auth_rejections, 0);

        // Same host token; joiner with the WRONG token is rejected:
        // neither side connects, the host counts the rejection, the
        // joiner records the reason, and no snapshot offer arrives.
        let mut host2 = CollabSession::host_with_token(
            CollabDoc::example(suggest_peer_id("alice")),
            "Alice",
            "127.0.0.1:0",
            "spark-7f3a",
        )
        .unwrap();
        let host2_addr = host2.local_addr().unwrap();
        let mut bad = CollabSession::join_with_token(
            CollabDoc::new(Project::new("My Own Game"), suggest_peer_id("bob")),
            "Bob",
            host2_addr,
            "wrong-token",
        )
        .unwrap();
        for _ in 0..500 {
            host2.pump_handshake();
            bad.pump_handshake();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            !host2.is_connected(),
            "wrong-token joiner must not connect the host"
        );
        assert!(!bad.is_connected(), "wrong-token joiner must not connect");
        assert!(
            host2.stats().auth_rejections >= 1,
            "host must count the rejection"
        );
        assert!(bad.stats().auth_rejections_received >= 1);
        let err = bad
            .last_auth_error()
            .expect("joiner must record the rejection reason");
        assert!(
            err.contains("token mismatch"),
            "reason must name the cause, got: {err}"
        );
        assert!(
            !err.contains("spark-7f3a"),
            "reason must never echo the token"
        );
        assert!(
            bad.pending_join().is_none(),
            "rejected joiner gets no snapshot"
        );
        assert!(
            host2.peer_addr().is_none(),
            "rejected joiner must not become the peer"
        );

        // Correct the token: the failure clears and the handshake resumes.
        bad.set_join_token("spark-7f3a");
        assert!(bad.last_auth_error().is_none());
        handshake(&mut host2, &mut bad);
        assert!(bad.pending_join().is_some());
    }

    #[test]
    fn auth_open_host_accepts_any_hello_and_token_config_is_validated() {
        // Default host (no token) still accepts an empty-token Hello.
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
        assert!(join.pending_join().is_some());
        // Token configuration refuses empty and over-long tokens.
        assert!(SessionAuth::with_token("").is_err());
        assert!(SessionAuth::with_token("t".repeat(129)).is_err());
        assert!(CollabSession::host_with_token(
            CollabDoc::example("alice"),
            "Alice",
            "127.0.0.1:0",
            ""
        )
        .is_err());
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
            scene: 0,
            kind: OpKind::MoveObject {
                id: "obj-coin".into(),
                position: Vec3::new(seq as f32, 0.0, 0.0),
            },
        };
        let first = make_op(1);
        for _ in 0..crate::wire::OP_REDUNDANCY {
            join.handle_message(CollabMessage::Op { op: first.clone() }, host_addr);
        }
        assert_eq!(join.buffered_ops.len(), 1);
        assert_eq!(
            join.stats().ops_superseded,
            (crate::wire::OP_REDUNDANCY - 1) as u64
        );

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
            scene: 0,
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
            scene: 0,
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
    fn op_ack_clears_pending_and_retry_recovers_a_dropped_op() {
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

        // Clean delivery: the op is acked, nothing stays pending.
        host.send_op(OpKind::MoveObject {
            id: "obj-coin".to_string(),
            position: Vec3::new(6.0, 1.0, 0.0),
        })
        .unwrap();
        assert_eq!(host.unacked_op_count(), 1, "op waits for its ack");
        pump_both(&mut host, &mut join, Duration::from_millis(400));
        assert_eq!(host.stats().ops_acked, 1);
        assert_eq!(host.unacked_op_count(), 0);
        assert_eq!(join.stats().ops_applied, 1);

        // The FIRST transmission is dropped (loss simulation): the
        // retry resends it and it still lands — exactly once.
        host.set_test_drop_next_ops(1);
        host.send_op(OpKind::MoveObject {
            id: "obj-coin".to_string(),
            position: Vec3::new(7.0, 1.0, 0.0),
        })
        .unwrap();
        // Pump both sides interleaved: the host's retry fires on
        // its pump, the joiner reads it and acks, the host reads
        // the ack. Pumping the host alone first would burn the
        // whole retry budget (5 × 50 ms) before the joiner ever
        // ran, and the op would be reported unacked instead.
        pump_both(&mut host, &mut join, Duration::from_millis(600));
        let coin = join
            .doc()
            .scene()
            .objects
            .iter()
            .find(|o| o.id == "obj-coin")
            .unwrap();
        assert_eq!(coin.position.x, 7.0, "dropped op must still be delivered");
        assert!(
            host.stats().ops_retried >= 1,
            "a retry must have been sent, got {}",
            host.stats().ops_retried
        );
        assert_eq!(host.stats().ops_acked, 2);
        assert_eq!(
            join.stats().ops_applied,
            2,
            "retransmission must not apply twice"
        );
    }

    #[test]
    fn op_retry_cap_reports_an_unacked_op_instead_of_dropping_silently() {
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

        // Drop EVERY transmission of this op: retries run to the
        // cap, then the session reports instead of forgetting it.
        host.set_test_drop_next_ops(100);
        host.send_op(OpKind::MoveObject {
            id: "obj-coin".to_string(),
            position: Vec3::new(8.0, 1.0, 0.0),
        })
        .unwrap();
        host.pump_for(Duration::from_millis(1000));
        assert_eq!(host.stats().ops_unacked, 1);
        assert_eq!(host.unacked_op_count(), 0);
        let err = host.last_error().expect("cap must leave a report");
        assert!(
            err.contains("unacknowledged"),
            "report must say unacknowledged: {err}"
        );
        assert_eq!(join.stats().ops_applied, 0, "the op never arrived");
    }

    #[test]
    fn snapshot_chunk_retry_recovers_a_dropped_chunk() {
        let mut host = CollabSession::host(
            CollabDoc::example(suggest_peer_id("alice")),
            "Alice",
            "127.0.0.1:0",
        )
        .unwrap();
        // Drop the first snapshot chunk the host sends: the
        // joiner must still receive the offer (after a retry).
        host.set_test_drop_next_snapshot_chunks(1);
        let host_addr = host.local_addr().unwrap();
        let mut join = CollabSession::join(
            CollabDoc::new(Project::new("My Own Game"), suggest_peer_id("bob")),
            "Bob",
            host_addr,
        )
        .unwrap();
        handshake(&mut host, &mut join);
        assert!(
            join.pending_join().is_some(),
            "dropped snapshot chunk must be retried until the offer lands"
        );
        assert!(
            host.stats().snapshot_chunks_retried >= 1,
            "a chunk retry must have been sent"
        );
        assert_eq!(host.unacked_snapshot_chunk_count(), 0);
    }

    #[test]
    fn out_of_range_chunk_ack_cannot_complete_snapshot_transfer() {
        let mut host = CollabSession::host(
            CollabDoc::example(suggest_peer_id("alice")),
            "Alice",
            "127.0.0.1:0",
        )
        .unwrap();
        let peer: std::net::SocketAddr = "127.0.0.1:54321".parse().unwrap();
        host.peer = Some(peer);
        host.pending_snapshot = Some(PendingSnapshot {
            transfer_id: 7,
            total_bytes: 2,
            chunks: vec!["a".into(), "b".into()],
            acked: HashSet::new(),
            attempts: 1,
            last_sent: Instant::now(),
        });

        host.handle_message(
            CollabMessage::ChunkAck {
                transfer_id: 7,
                index: 0,
            },
            peer,
        );
        host.handle_message(
            CollabMessage::ChunkAck {
                transfer_id: 7,
                index: 99,
            },
            peer,
        );

        assert_eq!(host.stats().snapshot_chunks_acked, 1);
        assert_eq!(host.unacked_snapshot_chunk_count(), 1);
        assert_eq!(host.stats().messages_rejected, 1);
    }

    #[test]
    fn duplicate_chunk_after_offer_completion_is_acknowledged() {
        let long_name = "A".repeat(SNAPSHOT_CHUNK_CHARS - 100);
        let mut host = CollabSession::host(
            CollabDoc::new(Project::new(&long_name), suggest_peer_id("alice")),
            "Alice",
            "127.0.0.1:0",
        )
        .unwrap();
        let project_json = host.doc.snapshot_json().unwrap();
        let chunks = split_snapshot(&project_json);
        assert!(chunks.len() > 1, "fixture must span multiple chunks");
        let transfer_id = host.snapshot_transfer_id;
        let total = chunks.len() as u32;
        let host_addr = host.local_addr().unwrap();
        let mut join = CollabSession::join(
            CollabDoc::new(Project::new("My Own Game"), suggest_peer_id("bob")),
            "Bob",
            host_addr,
        )
        .unwrap();
        handshake(&mut host, &mut join);
        assert!(join.pending_join().is_some());

        // Simulate a host retry after the original chunk ack was lost.
        host.pending_snapshot = Some(PendingSnapshot {
            transfer_id,
            total_bytes: project_json.len(),
            chunks: chunks.clone(),
            acked: HashSet::new(),
            attempts: 1,
            last_sent: Instant::now(),
        });
        join.handle_message(
            CollabMessage::SnapshotChunk {
                transfer_id,
                index: 0,
                total,
                chunk: chunks[0].clone(),
            },
            host_addr,
        );
        host.pump();

        assert_eq!(host.pending_snapshot.as_ref().unwrap().acked, HashSet::from([0]));
        assert_eq!(host.unacked_snapshot_chunk_count(), chunks.len() - 1);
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
    fn host_accepts_a_new_joiner_after_the_previous_peer_sends_bye() {
        let mut host = CollabSession::host(
            CollabDoc::example(suggest_peer_id("alice")),
            "Alice",
            "127.0.0.1:0",
        )
        .unwrap();
        let host_addr = host.local_addr().unwrap();
        let mut first = CollabSession::join(
            CollabDoc::new(Project::new("First project"), suggest_peer_id("bob")),
            "Bob",
            host_addr,
        )
        .unwrap();
        handshake(&mut host, &mut first);

        host.send_op(OpKind::MoveObject {
            id: "obj-coin".to_string(),
            position: Vec3::new(8.0, 8.0, 0.0),
        })
        .unwrap();
        assert_eq!(host.unacked_op_count(), 1);
        first.stop();
        host.pump_for(Duration::from_millis(100));
        assert!(!host.is_connected());
        assert!(host.peer_addr().is_none());
        assert_eq!(host.unacked_op_count(), 0);
        assert_eq!(host.local_addr().unwrap(), host_addr);

        let mut second = CollabSession::join(
            CollabDoc::new(Project::new("Second project"), suggest_peer_id("carol")),
            "Carol",
            host_addr,
        )
        .unwrap();
        handshake(&mut host, &mut second);

        assert_eq!(host.peer_addr(), Some(second.local_addr().unwrap()));
        assert!(host.is_connected());
        assert!(second.pending_join().is_some());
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
            scene: 0,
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
                total_bytes: 1399,
            },
            peer,
        );
        join.handle_message(
            CollabMessage::SnapshotChunk {
                transfer_id: 7,
                index: 0,
                total: 2,
                chunk: "a".repeat(700),
            },
            peer,
        );
        assert!(join.snapshot_incoming.is_some());
        join.handle_message(
            CollabMessage::SnapshotChunk {
                transfer_id: 7,
                index: 1,
                total: 2,
                chunk: "b".repeat(700),
            },
            peer,
        );
        assert!(join.snapshot_incoming.is_none());
        assert!(join.pending_join.is_none());
        assert_eq!(join.stats.messages_rejected, 1);
    }
}
