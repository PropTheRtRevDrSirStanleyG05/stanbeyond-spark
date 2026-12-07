//! `NetSession`: one 2-player networked session.
//!
//! Wraps a [`RollbackSession`](crate::rollback::RollbackSession) with
//! the UDP transport: handshake (host / join), per-tick input
//! exchange with redundancy, per-tick checksum exchange, and the
//! settle phase that drains late packets after the last tick.
//!
//! Interest management (item 56) is wired into the live path here:
//! when an entity provider is set (see
//! [`NetSession::set_entity_provider`]), each tick — after the sim
//! advances — the session runs the provider's entities through its
//! per-remote-player [`InterestFilter`](crate::interest::InterestFilter)
//! and sends the resulting Snapshot / Delta / Despawn packets as
//! `Entity` messages (protocol v4). Inputs and checksums never pass
//! through the filter: they travel on their own message types, so
//! filtering can only ever suppress auxiliary entity updates.
//! Incoming `Entity` messages are applied to the session's
//! [`RemoteEntityView`](crate::interest::RemoteEntityView) (see
//! [`NetSession::remote_entity_view`]).
//!
//! Authentication (Phase 2b): the host may set a session token
//! (see [`SessionAuth`]). The joiner's `Hello` carries its token;
//! the host checks it before sending any `JoinAck` and answers a
//! mismatch with `AuthRejected` (see [`Message::AuthRejected`](crate::transport::Message::AuthRejected)).
//! With no token configured the host accepts any Hello (the v0.1
//! loopback/LAN-open behaviour). The token is a shared secret sent
//! in cleartext over UDP — it stops casual joiners on a LAN, it is
//! NOT encryption, and internet play must NOT be claimed secure on
//! this handshake alone: full DTLS is the follow-up.
//!
//! Roles: the **host** binds a port and waits for a `Hello`; the
//! **joiner** binds an ephemeral port and sends `Hello` (re-sent every
//! tick until the `JoinAck` arrives). Both sides are slot-fixed —
//! host is player 0, joiner is player 1 — and both start simulating
//! from tick 0; the host may start a few ticks before the joiner's
//! `JoinAck` lands, which is exactly what input prediction is for.
//!
//! `set_outgoing_delay_ticks` is the local latency simulator: outgoing
//! datagrams are held for that many sim ticks before being sent. It
//! exists so the two-instance proof (and a developer) can force
//! late-packet rollbacks on loopback, where real latency is ~0. It
//! defaults to 0 and is a test/dev feature, not gameplay.

use crate::input::PlayerInput;
use crate::interest::{
    BandwidthStats, InterestConfig, InterestFilter, RemoteEntityView, ReplicationChannel,
    TrackedEntity,
};
use crate::rollback::RollbackSession;
use crate::sim::{RollbackSim, MAX_PLAYERS};
use crate::transport::{
    is_version_mismatch_error, tokens_equal, Message, UdpTransport, INPUT_REDUNDANCY,
    MAX_AUTH_TOKEN_LEN,
};
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

/// Which side of the handshake this session is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Host,
    Joiner,
}

/// Session authentication: a host-set shared token, carried in the
/// joiner's `Hello` and checked by the host before any `JoinAck`.
///
/// * Host side: `Some(token)` means the host accepts only Hellos
///   carrying exactly that token; `None` (the default) accepts any
///   Hello, preserving the v0.1 loopback/LAN-open behaviour.
/// * Joiner side: the token sent in every `Hello` (empty by
///   default — use [`NetSession::join_with_token`] or
///   [`NetSession::set_join_token`] to set one).
///
/// The token is configuration, never a hardcoded secret: the host
/// operator types/pastes it (e.g. from the editor's multiplayer
/// panel) and shares it with the joiner out of band. It travels in
/// cleartext inside the UDP datagram — there is no encryption here.
/// It stops a casual joiner on a LAN who does not know the token;
/// it does NOT make internet play secure. Full DTLS is the
/// follow-up; until then, do not expose a session to the internet
/// and do not claim internet play is secure.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionAuth {
    /// Host: the token a Hello must carry (`None` = accept any).
    /// Joiner: the token sent in every Hello.
    pub token: Option<String>,
}

impl SessionAuth {
    /// No token: host accepts any Hello, joiner sends an empty token.
    pub fn open() -> Self {
        Self { token: None }
    }

    /// Host requires / joiner sends this token. Empty and
    /// over-long tokens are refused: an empty token is the same as
    /// no token, and a token longer than
    /// [`MAX_AUTH_TOKEN_LEN`](crate::transport::MAX_AUTH_TOKEN_LEN)
    /// cannot travel in a `Hello` datagram.
    pub fn with_token(token: impl Into<String>) -> Result<Self, String> {
        let token = token.into();
        if token.is_empty() {
            return Err(
                "session token must not be empty (use SessionAuth::open() for no token)"
                    .to_string(),
            );
        }
        if token.len() > MAX_AUTH_TOKEN_LEN {
            return Err(format!(
                "session token is {} bytes; maximum is {MAX_AUTH_TOKEN_LEN}",
                token.len()
            ));
        }
        Ok(Self { token: Some(token) })
    }

    /// The token the joiner sends (empty when none is configured).
    pub fn join_token(&self) -> &str {
        self.token.as_deref().unwrap_or("")
    }
}

/// One tick's entity-replication input: what the interest filter
/// runs for the remote player. Built by the caller-supplied entity
/// provider (see [`NetSession::set_entity_provider`]) from the
/// post-step sim state — the provider owns the mapping from sim
/// state to tracked entities, so the session never assumes what an
/// entity is.
#[derive(Debug, Clone)]
pub struct EntityReplicationFrame {
    /// This tick's tracked entities (players, NPCs, props, ...).
    pub entities: Vec<TrackedEntity>,
    /// Player positions by slot, (x, z) in metres — the filter
    /// reads `player_positions[remote_slot]` for the receiving
    /// player. Both slots are supplied because either side can be
    /// the sender.
    pub player_positions: [(f64, f64); MAX_PLAYERS],
}

impl EntityReplicationFrame {
    pub fn new(entities: Vec<TrackedEntity>, player_positions: [(f64, f64); MAX_PLAYERS]) -> Self {
        Self {
            entities,
            player_positions,
        }
    }
}

/// Counters for the session (displayed by the editor hook / proof).
#[derive(Debug, Clone, Default)]
pub struct SessionStats {
    pub packets_sent: u64,
    pub packets_received: u64,
    pub bytes_sent: u64,
    pub bytes_received: u64,
    pub messages_decoded: u64,
    pub messages_rejected: u64,
    pub inputs_received: u64,
    pub checksums_received: u64,
    /// Entity (`Message::Entity`) packets sent / received on the
    /// interest-filtered channel. A far entity contributes 0 here —
    /// see [`InterestFilter`](crate::interest::InterestFilter).
    pub entity_packets_sent: u64,
    pub entity_packets_received: u64,
    /// Entity packets that decoded but could not be applied to the
    /// remote view (e.g. a delta for an entity with no snapshot):
    /// counted, never a panic, never a session error.
    pub entity_packets_rejected: u64,
    /// Outgoing entity packets rejected by the wire-size/encoding limits.
    /// The entity is removed from the local interest set so a later tick
    /// can retry with a fresh snapshot.
    pub entity_packets_encode_rejected: u64,
    /// Datagrams rejected specifically for a protocol-version
    /// mismatch (an old peer). Distinct from other garbage so a v1
    /// peer is visible, not silent.
    pub version_mismatches: u64,
    /// Hellos this host rejected for a token mismatch (host side
    /// only). Each rejection also sends an `AuthRejected` to the
    /// joiner so the failure is visible on both sides.
    pub auth_rejections: u64,
    /// `AuthRejected` messages this joiner received (joiner side
    /// only). The reason is in
    /// [`NetSession::last_auth_error`](NetSession::last_auth_error).
    pub auth_rejections_received: u64,
}

/// A live 2-player session over UDP.
pub struct NetSession<S: RollbackSim> {
    rollback: RollbackSession<S>,
    transport: UdpTransport,
    role: Role,
    peer: Option<SocketAddr>,
    connected: bool,
    outgoing_delay_ticks: u32,
    delayed_outgoing: VecDeque<(u64, Vec<u8>)>,
    stats: SessionStats,
    /// Local inputs already sampled, keyed by the tick they apply to.
    /// (The rollback session holds them too once queued; this map is
    /// the send window: what this side has told the peer about.)
    sent_through_tick: Option<u64>,
    /// Next tick whose checksum has not been sent yet. Checksums are
    /// sent in tick order, and only once the confirmed prefix covers
    /// them (see [`RollbackSession::confirmed_prefix`]): a checksum
    /// sent from a predicted state goes stale when its sender rolls
    /// back, so sending it early would report a false desync.
    next_checksum_tick: u64,
    /// Interest filter for the remote player (item 56). Evaluated
    /// once per tick, after the sim advances, when an entity
    /// provider is set. One filter per session: the session has one
    /// remote player, so one set.
    interest_filter: InterestFilter,
    /// Interest filtering on/off (default ON). Turning it off sends
    /// no entity packets at all — it never falls back to sending
    /// everything unfiltered, and it never touches inputs or
    /// checksums either way.
    interest_enabled: bool,
    /// Builds this tick's [`EntityReplicationFrame`] from the
    /// post-step sim state. Called with the tick that just
    /// simulated (0 for the first tick) and `&sim`. `None` means no
    /// entity replication: the session sends no `Entity` messages.
    entity_provider: Option<Box<dyn Fn(u64, &S) -> EntityReplicationFrame + Send>>,
    /// This side's view of the entities the peer replicates to it.
    remote_view: RemoteEntityView,
    /// Session authentication (see [`SessionAuth`]). Host: the
    /// token a Hello must carry (`None` = accept any). Joiner: the
    /// token sent in every Hello.
    auth: SessionAuth,
    /// The joiner's last auth failure, if any: the reason from the
    /// host's `AuthRejected`. While set, the joiner stops
    /// re-sending Hello (it would only be rejected again); set a
    /// corrected token with [`set_join_token`](Self::set_join_token)
    /// to clear it and resume the handshake.
    last_auth_error: Option<String>,
}

impl<S: RollbackSim> NetSession<S> {
    fn new(sim: S, local_player: usize, role: Role, transport: UdpTransport) -> Self {
        Self {
            rollback: RollbackSession::new(sim, local_player),
            transport,
            role,
            peer: None,
            connected: false,
            outgoing_delay_ticks: 0,
            delayed_outgoing: VecDeque::new(),
            stats: SessionStats::default(),
            sent_through_tick: None,
            next_checksum_tick: 0,
            interest_filter: InterestFilter::with_default_config(),
            interest_enabled: true,
            entity_provider: None,
            remote_view: RemoteEntityView::new(),
            auth: SessionAuth::open(),
            last_auth_error: None,
        }
    }

    /// Host a session: bind `addr` (e.g. `"127.0.0.1:7777"` or
    /// `"0.0.0.0:7777"` for LAN) and wait for a joiner's `Hello`.
    /// This side is player 0. No token is configured: any Hello is
    /// accepted (the v0.1 loopback/LAN-open behaviour). For LAN
    /// play with strangers on the network, use
    /// [`host_with_token`](Self::host_with_token) instead.
    pub fn host(sim: S, addr: &str) -> std::io::Result<Self> {
        Ok(Self::new(sim, 0, Role::Host, UdpTransport::bind(addr)?))
    }

    /// Host a session that requires a token: only Hellos carrying
    /// exactly `token` are accepted; anything else is answered
    /// with `AuthRejected` and never connects (see
    /// [`SessionAuth`]). The token is host configuration, never a
    /// hardcoded secret — the operator sets it and shares it with
    /// the joiner out of band.
    pub fn host_with_token(sim: S, addr: &str, token: impl Into<String>) -> std::io::Result<Self> {
        let auth = SessionAuth::with_token(token)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
        let mut session = Self::new(sim, 0, Role::Host, UdpTransport::bind(addr)?);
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
        self.last_auth_error.as_deref()
    }

    /// Set (or replace) the token this joiner sends in every
    /// `Hello`, and clear any recorded auth failure so the
    /// handshake resumes. Empty clears the join token; overlong tokens
    /// return an error and leave the previous token unchanged. No-op for
    /// a host (hosts check tokens, they do not send them) — use
    /// [`host_with_token`](Self::host_with_token) to set a host token.
    pub fn set_join_token(&mut self, token: impl Into<String>) -> Result<(), String> {
        if self.role == Role::Host {
            return Ok(());
        }
        let token = token.into();
        self.auth = if token.is_empty() {
            SessionAuth::open()
        } else {
            SessionAuth::with_token(token)?
        };
        self.last_auth_error = None;
        Ok(())
    }

    /// Join a session at `host_addr`. Binds an ephemeral loopback
    /// port, sends the first `Hello` immediately, and re-sends it on
    /// every [`tick`](Self::tick) until the `JoinAck` arrives.
    /// This side is player 1. Sends an empty token — use
    /// [`join_with_token`](Self::join_with_token) when the host
    /// requires one.
    pub fn join(sim: S, host_addr: SocketAddr) -> std::io::Result<Self> {
        Self::join_with_token(sim, host_addr, "")
    }

    /// Join a session at `host_addr` with a token: the token is
    /// carried in every `Hello` until the `JoinAck` arrives. A host
    /// that requires a different token answers `AuthRejected`
    /// (see [`last_auth_error`](Self::last_auth_error)). Overlong
    /// tokens return an `InvalidInput` error before the first `Hello`.
    pub fn join_with_token(
        sim: S,
        host_addr: SocketAddr,
        token: impl Into<String>,
    ) -> std::io::Result<Self> {
        let token = token.into();
        let auth = if token.is_empty() {
            SessionAuth::open()
        } else {
            SessionAuth::with_token(token)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?
        };
        let mut session = Self::new(sim, 1, Role::Joiner, UdpTransport::bind_ephemeral()?);
        session.peer = Some(host_addr);
        session.transport.connect_peer(host_addr)?;
        session.auth = auth;
        session.send_hello();
        Ok(session)
    }

    /// Send one `Hello` carrying this side's join token.
    fn send_hello(&mut self) {
        let token = self.auth.join_token().to_string();
        self.send_now(&Message::Hello { token }.encode());
    }

    /// The address this session is bound to (share the host's with the
    /// joiner).
    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.transport.local_addr()
    }

    pub fn role(&self) -> Role {
        self.role
    }

    pub fn is_connected(&self) -> bool {
        self.connected
    }

    pub fn peer_addr(&self) -> Option<SocketAddr> {
        self.peer
    }

    pub fn rollback(&self) -> &RollbackSession<S> {
        &self.rollback
    }

    pub fn rollback_mut(&mut self) -> &mut RollbackSession<S> {
        &mut self.rollback
    }

    pub fn stats(&self) -> &SessionStats {
        &self.stats
    }

    /// Current sim tick (next tick to simulate).
    pub fn current_tick(&self) -> u64 {
        self.rollback.current_tick()
    }

    /// Hold outgoing datagrams for `ticks` sim ticks before sending
    /// (local latency simulation; 0 = send immediately). Used by the
    /// two-instance proof to force late packets on loopback.
    /// Applies to gameplay packets (inputs + checksums) only: the
    /// handshake (`Hello` / `JoinAck`) is never delayed, because the
    /// delay is counted in sim ticks and the sim does not tick before
    /// the handshake completes — a delayed `JoinAck` could never be
    /// delivered.
    pub fn set_outgoing_delay_ticks(&mut self, ticks: u32) {
        self.outgoing_delay_ticks = ticks;
    }

    pub fn outgoing_delay_ticks(&self) -> u32 {
        self.outgoing_delay_ticks
    }

    /// Set the entity provider: the closure that builds each tick's
    /// [`EntityReplicationFrame`] from the post-step sim state.
    /// Called with the tick that just simulated (0 for the first
    /// tick) and `&sim`. Setting a provider turns entity
    /// replication on: every tick after the sim advances, the
    /// session filters the frame for the remote player and sends
    /// the resulting packets as `Entity` messages. With no provider
    /// set, the session sends no entity traffic at all.
    ///
    /// The provider must be deterministic in the sim state (same
    /// state -> same frame): the filter's snapshot/delta/despawn
    /// decisions are a pure function of the frame, and both sides
    /// converge on the same sim state, so both sides agree on what
    /// was sent. The provider runs after the sim advances, so a
    /// rollback + resimulation re-runs it on the corrected state.
    pub fn set_entity_provider<F>(&mut self, provider: F)
    where
        F: Fn(u64, &S) -> EntityReplicationFrame + Send + 'static,
    {
        self.entity_provider = Some(Box::new(provider));
    }

    /// Replace the interest filter's config (radius / exit margin).
    /// Applies to the remote player's set from the next tick.
    pub fn set_interest_config(&mut self, config: InterestConfig) {
        self.interest_filter.set_config(config);
    }

    pub fn interest_config(&self) -> InterestConfig {
        self.interest_filter.config()
    }

    /// Turn interest filtering on/off (default ON). Off sends no
    /// entity packets; inputs and checksums are unaffected either
    /// way — they never pass through the filter (see
    /// [`ReplicationChannel::may_filter`]).
    pub fn set_interest_enabled(&mut self, enabled: bool) {
        self.interest_enabled = enabled;
    }

    pub fn interest_enabled(&self) -> bool {
        self.interest_enabled
    }

    /// This side's view of the entities the peer replicates to it:
    /// snapshots fully replace, deltas patch on top, despawns
    /// remove (see [`RemoteEntityView`]).
    pub fn remote_entity_view(&self) -> &RemoteEntityView {
        &self.remote_view
    }

    /// Bandwidth accounting for the entity channel to the remote
    /// player (bytes / snapshots / deltas / despawns / suppressions
    /// sent this session). Zeroed when no provider is set.
    pub fn interest_bandwidth(&self) -> BandwidthStats {
        self.interest_filter
            .bandwidth(self.rollback.remote_player())
    }

    /// Send raw datagram bytes to the connected peer immediately,
    /// bypassing the outgoing delay. A diagnostic / test hook: it
    /// is how a test injects a stale-version or garbage datagram
    /// from the legitimate peer to prove the session rejects it
    /// cleanly. Not part of gameplay — gameplay always goes through
    /// the typed `Message` constructors.
    pub fn send_raw_datagram(&mut self, bytes: &[u8]) {
        self.send_now(bytes);
    }

    /// Send (or queue, when an outgoing delay is set) one datagram
    /// to the connected peer.
    fn send(&mut self, bytes: &[u8]) {
        if self.outgoing_delay_ticks == 0 {
            self.send_now(bytes);
        } else {
            let deliver_at = self
                .current_tick()
                .saturating_add(u64::from(self.outgoing_delay_ticks));
            self.delayed_outgoing
                .push_back((deliver_at, bytes.to_vec()));
        }
    }

    fn send_now(&mut self, bytes: &[u8]) {
        match self.transport.send(bytes) {
            Ok(n) => {
                self.stats.packets_sent += 1;
                self.stats.bytes_sent += n as u64;
            }
            Err(_) => {
                // UDP send failure (peer gone, buffer full): the
                // session keeps simulating on predictions. Counted
                // nowhere in v0.1 beyond the missing packets the peer
                // sees; a send error is not a session error.
            }
        }
    }

    /// Flush delayed outgoing datagrams whose delivery tick has come.
    fn flush_delayed(&mut self) {
        let now = self.current_tick();
        while let Some((deliver_at, _)) = self.delayed_outgoing.front() {
            if *deliver_at > now {
                break;
            }
            let (_, bytes) = self.delayed_outgoing.pop_front().unwrap();
            self.send_now(&bytes);
        }
    }

    /// Flush every delayed outgoing datagram immediately, regardless
    /// of its delivery tick. Used by [`settle`](Self::settle): after
    /// the last tick the sim tick is frozen, so packets queued with a
    /// delivery tick past the end would otherwise never flush — the
    /// peer would wait forever for the final inputs. The latency
    /// simulation already did its job during the game; holding the
    /// tail past the end serves nothing.
    fn flush_delayed_all(&mut self) {
        while let Some((_, bytes)) = self.delayed_outgoing.pop_front() {
            self.send_now(&bytes);
        }
    }

    /// Pump the handshake without advancing the sim: drain the socket
    /// (the host answers `Hello`s, the joiner learns the `JoinAck`)
    /// and, for the joiner, re-send `Hello`. Returns whether the
    /// session is connected now. Use this in a loop before the first
    /// [`tick`](Self::tick) so both sides start simulating from tick 0
    /// (a handshake `tick()` would advance one tick on the side that
    /// connects first and skew the tick counts).
    pub fn pump_handshake(&mut self) -> bool {
        self.poll();
        if !self.connected
            && self.role == Role::Joiner
            && self.peer.is_some()
            && self.last_auth_error.is_none()
        {
            self.send_hello();
        }
        self.connected
    }

    /// Drain the socket and apply every message. Safe to call any
    /// time; never blocks.
    pub fn poll(&mut self) {
        for (bytes, from) in self.transport.recv_all() {
            self.stats.packets_received += 1;
            self.stats.bytes_received += bytes.len() as u64;
            match Message::decode(&bytes) {
                Ok(msg) => {
                    self.stats.messages_decoded += 1;
                    self.handle_message(msg, from);
                }
                Err(e) => {
                    self.stats.messages_rejected += 1;
                    if is_version_mismatch_error(&e) {
                        // An old peer: visible in the stats, never a
                        // silent misparse, never a panic. The session
                        // keeps running on the current protocol.
                        self.stats.version_mismatches += 1;
                    }
                }
            }
        }
    }

    fn handle_message(&mut self, msg: Message, from: SocketAddr) {
        match msg {
            Message::Hello { token } => {
                if self.role == Role::Host {
                    // Auth gate (Phase 2b): a host with a token
                    // configured accepts only Hellos carrying
                    // exactly that token. A mismatch is answered
                    // with AuthRejected and never connects — the
                    // peer is not recorded and no JoinAck is sent.
                    if let Some(expected) = self.auth.token.clone() {
                        if !tokens_equal(&token, &expected) {
                            self.stats.auth_rejections += 1;
                            // The rejection must actually REACH the
                            // sender — but this socket only sends to
                            // its connected peer, and the rejected
                            // joiner is (deliberately) not it. So
                            // connect briefly to the sender, send,
                            // and restore: if a peer was already
                            // accepted, leave the connection to it
                            // alone; otherwise disconnect again so
                            // the host stays able to hear the next
                            // (good) Hello. A Hello from a second
                            // joiner can only arrive while no peer
                            // is connected at all — once connected,
                            // the kernel drops other senders — so
                            // `had_peer` here means the rejection
                            // is for the peer itself.
                            let had_peer = self.peer.is_some();
                            let _ = self.transport.connect_peer(from);
                            self.send_now(
                                &Message::AuthRejected {
                                    reason: "authentication failed: token mismatch — \
                                        this session requires a token; check the host's \
                                        session token and retry"
                                        .to_string(),
                                }
                                .encode(),
                            );
                            if !had_peer {
                                let _ = self.transport.disconnect();
                            }
                            return;
                        }
                    }
                    if self.peer.is_none() {
                        self.peer = Some(from);
                        // Connect the socket to the joiner first: the
                        // transport sends on a connected socket.
                        let _ = self.transport.connect_peer(from);
                    }
                    if self.peer == Some(from) {
                        // (Re-)acknowledge: the joiner may have missed
                        // the first JoinAck and be re-sending Hello.
                        // Sent immediately, never through the outgoing
                        // delay: the handshake is not gameplay, and a
                        // delayed JoinAck could never flush before the
                        // sim starts ticking.
                        self.send_now(
                            &Message::JoinAck {
                                slot: 1,
                                start_tick: 0,
                            }
                            .encode(),
                        );
                        self.connected = true;
                    }
                }
            }
            Message::AuthRejected { reason } => {
                if self.role == Role::Joiner {
                    // The host refused our token. Record the reason
                    // and stop re-sending Hello until the token is
                    // corrected with set_join_token.
                    self.stats.auth_rejections_received += 1;
                    self.last_auth_error = Some(reason);
                }
            }
            Message::JoinAck {
                slot,
                start_tick: _,
            } => {
                if self.role == Role::Joiner && slot == 1 {
                    self.connected = true;
                }
            }
            Message::Input {
                slot,
                base_tick,
                inputs,
            } => {
                if Some(from) != self.peer {
                    return;
                }
                let remote = self.rollback.remote_player();
                if slot as usize != remote {
                    return;
                }
                let last_tick = if inputs.is_empty() {
                    None
                } else {
                    match base_tick.checked_add((inputs.len() - 1) as u64) {
                        Some(tick) => Some(tick),
                        None => {
                            self.stats.messages_rejected += 1;
                            return;
                        }
                    }
                };
                if last_tick.is_some_and(|tick| {
                    tick > self.rollback.max_acceptable_future_tick()
                }) {
                    self.stats.messages_rejected += 1;
                    return;
                }
                for (i, input) in inputs.into_iter().enumerate() {
                    let Some(tick) = base_tick.checked_add(i as u64) else {
                        self.stats.messages_rejected += 1;
                        return;
                    };
                    self.stats.inputs_received += 1;
                    self.rollback.queue_remote_input(tick, input);
                }
            }
            Message::Checksum { tick, sum } => {
                if Some(from) != self.peer {
                    return;
                }
                if self.rollback.note_remote_checksum(tick, sum) {
                    self.stats.checksums_received += 1;
                } else {
                    self.stats.messages_rejected += 1;
                }
            }
            Message::Entity { packet } => {
                if Some(from) != self.peer {
                    return;
                }
                self.stats.entity_packets_received += 1;
                // A packet that decoded but cannot be applied (a
                // delta for an entity with no snapshot) is counted
                // and dropped — never a panic, never a session error.
                if self.remote_view.apply(&packet).is_err() {
                    self.stats.entity_packets_rejected += 1;
                } else if let crate::interest::OutgoingPacket::Snapshot { entity_id, .. } = packet {
                    // ACK the newest snapshot we have applied, not blindly
                    // the arriving token: a delayed snapshot can be stale.
                    if let Some(sequence) = self.remote_view.snapshot_sequence(entity_id) {
                        self.send_now(
                            &Message::SnapshotAck {
                                entity_id,
                                sequence,
                            }
                            .encode(),
                        );
                    }
                }
            }
            Message::SnapshotAck {
                entity_id,
                sequence,
            } => {
                if Some(from) != self.peer {
                    return;
                }
                let remote = self.rollback.remote_player();
                self.interest_filter
                    .acknowledge_snapshot(remote, entity_id, sequence);
            }
        }
    }

    /// Run one tick:
    /// 1. Sample the local input for `current_tick + input_delay`
    ///    (the caller supplies it as a function of the tick it
    ///    applies to) and queue it.
    /// 2. Flush delayed outgoing datagrams, then drain the socket.
    /// 3. Advance the simulation one tick.
    /// 4. Send this side's recent inputs (redundancy window) and the
    ///    checksums of any ticks that have newly become confirmed
    ///    (below the confirmed prefix — never a predicted checksum).
    ///
    /// Before the handshake completes, this only polls and (for the
    /// joiner) re-sends `Hello`; the sim does not advance.
    pub fn tick<F: Fn(u64) -> PlayerInput>(&mut self, sample_local: F) {
        self.poll();
        if !self.connected {
            if self.role == Role::Joiner {
                if self.peer.is_some() && self.last_auth_error.is_none() {
                    self.send_hello();
                }
            }
            return;
        }
        let now = self.current_tick();
        let delay = self.rollback.input_delay();
        let apply_tick = now + u64::from(delay);
        let input = sample_local(apply_tick);
        self.rollback.queue_local_input(apply_tick, input);
        self.flush_delayed();
        self.poll();
        self.rollback.advance();
        // Send the redundancy window: local inputs for the last
        // INPUT_REDUNDANCY ticks up to apply_tick, so a dropped packet
        // does not stall the peer.
        if self.peer.is_some() {
            let window_start = apply_tick.saturating_sub(INPUT_REDUNDANCY as u64 - 1);
            let mut inputs = Vec::new();
            for t in window_start..=apply_tick {
                // Reconstruct what was queued for tick t: the rollback
                // session is the source of truth for simulated ticks;
                // for future ticks the sampled input just queued.
                if t == apply_tick {
                    inputs.push(input);
                } else if let Some(used) = self.rollback_inputs_used(t) {
                    inputs.push(used);
                } else {
                    // Gap (should not happen in a steady run): pad
                    // with NONE rather than shortening the window.
                    inputs.push(PlayerInput::NONE);
                }
            }
            // Only send ticks the peer may still need: trim the window
            // to what has not been fully sent before... simpler and
            // correct: send the whole window every tick (8 inputs =
            // 32 bytes + header; trivial on loopback/LAN).
            let _ = self.sent_through_tick.insert(apply_tick);
            self.send(
                &Message::Input {
                    slot: self.rollback.local_player() as u8,
                    base_tick: window_start,
                    inputs,
                }
                .encode(),
            );
        }
        // Send checksums for newly confirmed ticks (in order, only
        // below the confirmed prefix — never a predicted checksum).
        self.send_pending_checksums();
        // Interest-filtered entity replication (item 56, live path):
        // the provider's frame for the tick that just simulated,
        // filtered for the remote player. Inputs and checksums above
        // never pass through the filter — only entity updates do
        // (ReplicationChannel::EntityUpdate is the only channel
        // whose may_filter() is true).
        self.send_filtered_entities();
    }

    /// Filter this tick's entities for the remote player and send
    /// the resulting packets as `Entity` messages. No-op when no
    /// provider is set, filtering is off, or no peer is connected.
    /// Entity packets go through the normal (possibly delayed) send
    /// path, like inputs and checksums — the outgoing-delay latency
    /// simulation applies to them too, and `settle` flushes the
    /// tail, so no entity packet is lost to the delay at the end of
    /// a session.
    fn send_filtered_entities(&mut self) {
        if !self.interest_enabled || self.entity_provider.is_none() || self.peer.is_none() {
            return;
        }
        // The bypass, stated in code as well as in the docs: only
        // the entity-update channel may be filtered. If this ever
        // stops being true, the debug build fails loudly instead of
        // silently dropping rollback-critical traffic.
        debug_assert!(ReplicationChannel::EntityUpdate.may_filter());
        debug_assert!(!ReplicationChannel::Input.may_filter());
        debug_assert!(!ReplicationChannel::Checksum.may_filter());
        // The tick that just simulated: advance() already moved
        // current_tick() one past it.
        let tick = self.current_tick().saturating_sub(1);
        let frame = {
            let provider = self.entity_provider.as_ref().expect("checked above");
            provider(tick, self.rollback.sim())
        };
        let remote = self.rollback.remote_player();
        let filtered = self.interest_filter.filter_tick(
            remote,
            frame.player_positions[remote],
            &frame.entities,
        );
        for packet in filtered.packets {
            let entity_id = packet.entity_id();
            match (Message::Entity { packet }).try_encode() {
                Ok(bytes) => {
                    self.stats.entity_packets_sent += 1;
                    self.send(&bytes);
                }
                Err(_) => {
                    self.stats.entity_packets_encode_rejected += 1;
                    self.interest_filter.set_for(remote).remove(entity_id);
                }
            }
        }
    }

    /// The local input the rollback session used (or has queued) for
    /// `tick`, if this side is the one that produced it. Used to build
    /// the redundancy window.
    fn rollback_inputs_used(&self, tick: u64) -> Option<PlayerInput> {
        // The session does not expose per-tick inputs directly; recover
        // them from the checksum-era record via a narrow accessor on
        // the session below. (Kept as a method so the window logic
        // stays in one place.)
        self.rollback.input_used(tick, self.rollback.local_player())
    }

    /// Send the checksums for every tick below the confirmed prefix
    /// that has not been sent yet, in tick order, through the normal
    /// (possibly delayed) send path. Call once per tick, after the
    /// sim advances.
    fn send_pending_checksums(&mut self) {
        if self.peer.is_none() {
            return;
        }
        let prefix = self.rollback.confirmed_prefix();
        while self.next_checksum_tick < prefix {
            let tick = self.next_checksum_tick;
            if let Some(sum) = self.rollback.checksum(tick) {
                self.send(&Message::Checksum { tick, sum }.encode());
            }
            self.next_checksum_tick += 1;
        }
    }

    /// Same as [`send_pending_checksums`](Self::send_pending_checksums),
    /// but sent immediately (bypassing the outgoing delay). Used by
    /// [`settle`](Self::settle): after the last tick no more ticks
    /// advance, so a delayed checksum would never flush.
    fn send_pending_checksums_now(&mut self) {
        if self.peer.is_none() {
            return;
        }
        let prefix = self.rollback.confirmed_prefix();
        while self.next_checksum_tick < prefix {
            let tick = self.next_checksum_tick;
            if let Some(sum) = self.rollback.checksum(tick) {
                self.send_now(&Message::Checksum { tick, sum }.encode());
            }
            self.next_checksum_tick += 1;
        }
    }

    /// Keep polling until every remote input for every simulated tick
    /// has arrived (or `timeout` expires), then verify checksums.
    /// Call after the last tick: it drains the late packets the tick
    /// loop could not wait for and lets final rollbacks land.
    /// Returns `true` when all remote inputs are confirmed.
    pub fn settle(&mut self, timeout: Duration) -> bool {
        // Deliver the delayed tail first (see flush_delayed_all):
        // the final inputs/checksums are still queued past the end.
        self.flush_delayed_all();
        let deadline = Instant::now() + timeout;
        loop {
            self.poll();
            self.flush_delayed();
            if self.rollback.all_remote_confirmed() {
                break;
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        // The last ticks' checksums only became confirmed during this
        // settle: send them now (undelayed — no more ticks advance),
        // give the peer a moment to receive them, then final-verify.
        self.send_pending_checksums_now();
        std::thread::sleep(Duration::from_millis(100));
        self.poll();
        self.rollback.verify_pending_checksums();
        self.rollback.all_remote_confirmed()
    }

    /// Convenience: has this session recorded a desync?
    pub fn desynced(&self) -> bool {
        self.rollback.desynced()
    }

    /// Rollback statistics, for the proof report.
    pub fn rollback_count(&self) -> u32 {
        self.rollback.rollback_count()
    }

    pub fn resimulated_ticks(&self) -> u64 {
        self.rollback.resimulated_ticks()
    }

    pub fn max_resimulated(&self) -> u32 {
        self.rollback.max_resimulated()
    }

    pub fn missed_rollbacks(&self) -> u32 {
        self.rollback.missed_rollbacks()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::BUTTON_JUMP;
    use crate::test_sim::DeterministicSim;
    use std::net::SocketAddr;

    fn scripted(tick: u64, player: usize) -> PlayerInput {
        // Same formula as the rollback tests: player 1 is non-trivial
        // from tick 0 (phase 2, full-left), so predictions of NONE are
        // wrong from the start and late packets must roll back.
        let phase = (tick / 15 + player as u64 * 2) % 4;
        let move_x = match phase {
            0 => 127,
            1 => 0,
            2 => -127,
            _ => 64,
        };
        let mut buttons = 0;
        if tick % 37 == (player as u64 * 11) % 37 {
            buttons |= BUTTON_JUMP;
        }
        PlayerInput {
            buttons,
            move_x,
            move_y: 0,
        }
    }

    /// Drive two sessions (same process, real UDP loopback sockets)
    /// for `ticks` ticks. Returns both sessions.
    ///
    /// The two peer threads are paced by a per-tick barrier: both
    /// advance one tick, then both wait for each other. That is the
    /// test's stand-in for the wall-clock 60 Hz pacing of a real
    /// session — without it, one thread could race through all its
    /// ticks while the other is still starting, and the artificial
    /// outgoing delay (counted in the sender's ticks) would never
    /// make a packet late at the receiver.
    fn run_pair(
        ticks: u32,
        host_delay: u32,
        join_delay: u32,
    ) -> (NetSession<DeterministicSim>, NetSession<DeterministicSim>) {
        use std::sync::{Arc, Barrier};
        use std::thread;
        let mut host = NetSession::host(DeterministicSim::new(), "127.0.0.1:0").unwrap();
        let host_addr = host.local_addr().unwrap();
        let mut join = NetSession::join(DeterministicSim::new(), host_addr).unwrap();
        host.set_outgoing_delay_ticks(host_delay);
        join.set_outgoing_delay_ticks(join_delay);
        // Handshake: pump without advancing, so both sides start from tick 0.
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
        let barrier = Arc::new(Barrier::new(2));
        let b1 = barrier.clone();
        let b2 = barrier.clone();
        let host_thread = thread::spawn(move || drive_peer(host, 0, b1, ticks));
        let join_thread = thread::spawn(move || drive_peer(join, 1, b2, ticks));
        let mut host = host_thread.join().expect("host thread panicked");
        let mut join = join_thread.join().expect("joiner thread panicked");
        host.settle(Duration::from_secs(5));
        join.settle(Duration::from_secs(5));
        (host, join)
    }

    /// Drive one peer for `ticks` ticks, waiting at the barrier after
    /// each tick so both peers advance in lockstep.
    fn drive_peer(
        mut session: NetSession<DeterministicSim>,
        slot: usize,
        barrier: std::sync::Arc<std::sync::Barrier>,
        ticks: u32,
    ) -> NetSession<DeterministicSim> {
        for _ in 0..ticks {
            session.tick(|t| scripted(t, slot));
            barrier.wait();
        }
        session
    }

    #[test]
    fn overlong_join_tokens_are_rejected_without_panicking() {
        let host_addr: SocketAddr = "127.0.0.1:9".parse().unwrap();
        let overlong = "x".repeat(MAX_AUTH_TOKEN_LEN + 1);

        let result =
            NetSession::join_with_token(DeterministicSim::new(), host_addr, overlong.clone());
        let error = match result {
            Err(error) => error,
            Ok(_) => panic!("overlong join token must be rejected"),
        };
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);

        let mut join = NetSession::join(DeterministicSim::new(), host_addr).unwrap();
        join.set_join_token("valid-token").unwrap();
        let error = join
            .set_join_token(overlong)
            .expect_err("overlong setter token must be rejected");
        assert!(error.contains("maximum"), "unexpected error: {error}");
        assert_eq!(join.auth().join_token(), "valid-token");
    }

    #[test]
    fn auth_token_accepts_match_and_rejects_mismatch() {
        // Host requires a token; joiner with the right token connects.
        let mut host =
            NetSession::host_with_token(DeterministicSim::new(), "127.0.0.1:0", "spark-7f3a")
                .unwrap();
        let host_addr = host.local_addr().unwrap();
        let mut join =
            NetSession::join_with_token(DeterministicSim::new(), host_addr, "spark-7f3a").unwrap();
        for _ in 0..2000 {
            let hc = host.pump_handshake();
            let jc = join.pump_handshake();
            if hc && jc {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(host.is_connected());
        assert!(join.is_connected());
        assert_eq!(host.stats().auth_rejections, 0);
        assert_eq!(join.stats().auth_rejections_received, 0);
        assert!(join.last_auth_error().is_none());

        // Same host token; joiner with the WRONG token is rejected:
        // neither side connects, the host counts the rejection, and
        // the joiner records the host's reason.
        let mut host2 =
            NetSession::host_with_token(DeterministicSim::new(), "127.0.0.1:0", "spark-7f3a")
                .unwrap();
        let host2_addr = host2.local_addr().unwrap();
        let mut bad =
            NetSession::join_with_token(DeterministicSim::new(), host2_addr, "wrong-token")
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
            host2.peer_addr().is_none(),
            "rejected joiner must not become the peer"
        );

        // A rejected joiner must not pin the host's connected UDP socket:
        // a distinct joiner with the correct token must still be accepted.
        let mut good =
            NetSession::join_with_token(DeterministicSim::new(), host2_addr, "spark-7f3a").unwrap();
        for _ in 0..2000 {
            let hc = host2.pump_handshake();
            let jc = good.pump_handshake();
            if hc && jc {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(host2.is_connected(), "host must accept the correct joiner");
        assert!(good.is_connected(), "correct-token joiner must connect");
        assert_eq!(host2.peer_addr(), Some(good.local_addr().unwrap()));
    }

    #[test]
    fn auth_wrong_token_can_be_corrected_and_then_connects() {
        let mut host =
            NetSession::host_with_token(DeterministicSim::new(), "127.0.0.1:0", "spark-7f3a")
                .unwrap();
        let host_addr = host.local_addr().unwrap();
        let mut join =
            NetSession::join_with_token(DeterministicSim::new(), host_addr, "wrong-token").unwrap();
        for _ in 0..200 {
            host.pump_handshake();
            join.pump_handshake();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(join.last_auth_error().is_some());
        // Correct the token: the failure clears and the handshake resumes.
        join.set_join_token("spark-7f3a").unwrap();
        assert!(join.last_auth_error().is_none());
        for _ in 0..2000 {
            let hc = host.pump_handshake();
            let jc = join.pump_handshake();
            if hc && jc {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(host.is_connected());
        assert!(join.is_connected());
    }

    #[test]
    fn auth_open_host_accepts_any_hello_and_token_config_is_validated() {
        // Default host (no token) still accepts an empty-token Hello.
        let mut host = NetSession::host(DeterministicSim::new(), "127.0.0.1:0").unwrap();
        let host_addr = host.local_addr().unwrap();
        let mut join = NetSession::join(DeterministicSim::new(), host_addr).unwrap();
        for _ in 0..2000 {
            let hc = host.pump_handshake();
            let jc = join.pump_handshake();
            if hc && jc {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(host.is_connected() && join.is_connected());
        // Token configuration refuses empty and over-long tokens.
        assert!(SessionAuth::with_token("").is_err());
        assert!(SessionAuth::with_token("t".repeat(129)).is_err());
        assert!(SessionAuth::with_token("t".repeat(128)).is_ok());
        assert!(NetSession::host_with_token(DeterministicSim::new(), "127.0.0.1:0", "").is_err());
    }

    #[test]
    fn host_join_handshake_connects_both_sides() {
        let mut host = NetSession::host(DeterministicSim::new(), "127.0.0.1:0").unwrap();
        let host_addr: SocketAddr = host.local_addr().unwrap();
        let mut join = NetSession::join(DeterministicSim::new(), host_addr).unwrap();
        for _ in 0..2000 {
            let hc = host.pump_handshake();
            let jc = join.pump_handshake();
            if hc && jc {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(host.is_connected());
        assert!(join.is_connected());
        assert_eq!(host.role(), Role::Host);
        assert_eq!(join.role(), Role::Joiner);
        assert_eq!(host.peer_addr(), Some(join.local_addr().unwrap()));
        assert_eq!(join.peer_addr(), Some(host_addr));
    }

    #[test]
    fn future_input_packets_are_limited_to_the_redundancy_horizon() {
        let mut session = NetSession::host(DeterministicSim::new(), "127.0.0.1:0").unwrap();
        let peer: SocketAddr = "127.0.0.1:9".parse().unwrap();
        session.peer = Some(peer);
        session.connected = true;
        let last_allowed = u64::from(session.rollback.input_delay()) + INPUT_REDUNDANCY as u64;
        let input = PlayerInput {
            buttons: BUTTON_JUMP,
            move_x: 42,
            move_y: -9,
        };

        session.handle_message(
            Message::Input {
                slot: 1,
                base_tick: last_allowed,
                inputs: vec![input],
            },
            peer,
        );
        assert_eq!(session.rollback.input_used(last_allowed, 1), Some(input));

        session.handle_message(
            Message::Input {
                slot: 1,
                base_tick: last_allowed + 1,
                inputs: vec![input],
            },
            peer,
        );
        assert_eq!(session.rollback.input_used(last_allowed + 1, 1), None);
        assert_eq!(session.stats().inputs_received, 1);
        assert_eq!(session.stats().messages_rejected, 1);
    }

    #[test]
    fn future_checksum_packets_are_limited_to_the_redundancy_horizon() {
        let mut session = NetSession::host(DeterministicSim::new(), "127.0.0.1:0").unwrap();
        let peer: SocketAddr = "127.0.0.1:9".parse().unwrap();
        session.peer = Some(peer);
        session.connected = true;
        let last_allowed = u64::from(session.rollback.input_delay()) + INPUT_REDUNDANCY as u64;

        session.handle_message(
            Message::Checksum {
                tick: last_allowed,
                sum: 123,
            },
            peer,
        );
        assert_eq!(session.stats().checksums_received, 1);

        session.handle_message(
            Message::Checksum {
                tick: last_allowed + 1,
                sum: 456,
            },
            peer,
        );
        assert_eq!(session.stats().checksums_received, 1);
        assert_eq!(session.stats().messages_rejected, 1);
    }

    #[test]
    fn two_sessions_agree_with_no_artificial_delay() {
        let (host, join) = run_pair(120, 0, 0);
        assert_eq!(host.current_tick(), join.current_tick());
        assert_eq!(
            host.rollback().checksum_history(),
            join.rollback().checksum_history(),
            "per-tick checksums must match with no delay"
        );
        assert_eq!(host.rollback().sim(), join.rollback().sim());
        assert!(!host.desynced());
        assert!(!join.desynced());
        assert!(host.rollback().all_remote_confirmed());
        assert!(join.rollback().all_remote_confirmed());
    }

    #[test]
    fn two_sessions_agree_with_forced_late_packets() {
        // Host's outgoing packets are held 5 ticks: the joiner
        // mispredicts the host's inputs, rolls back, resimulates —
        // and still ends with identical checksums.
        let (host, join) = run_pair(120, 5, 0);
        assert!(
            join.rollback_count() > 0,
            "joiner must have rolled back on the host's late packets"
        );
        assert_eq!(
            host.rollback().checksum_history(),
            join.rollback().checksum_history(),
            "per-tick checksums must match after rollback + resimulation"
        );
        assert_eq!(host.rollback().sim(), join.rollback().sim());
        assert!(!host.desynced());
        assert!(!join.desynced());
    }

    #[test]
    fn session_exposes_input_arrival_stats() {
        let (host, join) = run_pair(60, 3, 3);
        assert!(host.stats().packets_sent > 0);
        assert!(join.stats().packets_received > 0);
        assert!(host.stats().inputs_received > 0);
        assert!(join.stats().checksums_received > 0);
        assert_eq!(host.missed_rollbacks(), 0);
        assert_eq!(join.missed_rollbacks(), 0);
    }

    #[test]
    fn oversized_entity_snapshot_is_counted_and_retried_on_a_later_tick() {
        let (mut host, _join) = run_pair(1, 0, 0);
        host.set_entity_provider(|tick, _| {
            let snapshot_len = if tick == 1 { 1100 } else { 16 };
            EntityReplicationFrame::new(
                vec![TrackedEntity::new(
                    7,
                    1.0,
                    0.0,
                    vec![1, 2, 3, 4],
                    vec![7; snapshot_len],
                )],
                [(0.0, 0.0); MAX_PLAYERS],
            )
        });

        host.tick(|tick| scripted(tick, 0));
        assert_eq!(host.stats().entity_packets_encode_rejected, 1);
        assert_eq!(host.stats().entity_packets_sent, 0);

        host.tick(|tick| scripted(tick, 0));
        assert_eq!(host.stats().entity_packets_encode_rejected, 1);
        assert_eq!(host.stats().entity_packets_sent, 1);
    }
}
