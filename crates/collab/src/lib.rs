//! STANBEYOND Spark — item 18: live collaboration.
//!
//! Two editors editing the SAME project at the same time, over
//! loopback / LAN. Op-based sync: every edit is an [`Op`] (create
//! object, move object, set property, delete object, add event
//! row), serialized as JSON, sent to the peer over UDP, and applied
//! in arrival order — with deterministic convergence that does not
//! depend on arrival order (see [`CollabDoc`]).
//!
//! Layout:
//! * [`op`] — the op model + validation (whitelisted fields,
//!   ranges mirroring the editor inspector; bad ops rejected,
//!   never panics).
//! * [`doc`] — [`CollabDoc`]: the shared project + Lamport clock
//!   + per-field last-writer-wins stamps + op log (losers kept).
//! * [`wire`] — the `SPK2` UDP datagram protocol (Hello / JoinAck
//!   / chunked Snapshot / Op / Presence / Joined / Bye).
//! * [`presence`] — [`presence::PresenceList`]: peer names +
//!   selections, with staleness pruning.
//! * [`session`] — [`session::CollabSession`]: host/join over the
//!   netcode crate's connected-UDP transport, join-accept flow
//!   (host's project wins only with explicit accept), op +
//!   presence exchange.
//!
//! Start with [`session::CollabSession`] for a live session, or
//! with the two-instance proof: `cargo test -p collab --test
//! two_instance` (see `crates/collab/README.md`). No new external
//! dependencies: std + serde/serde_json (already in the workspace
//! lock) + in-workspace `engine-core` and `netcode` (transport +
//! checksum reuse only).

pub mod doc;
pub mod op;
pub mod presence;
pub mod session;
pub mod wire;

pub use doc::{CollabDoc, LogEntry, OpOutcome};
pub use netcode::session::SessionAuth;
pub use op::{Op, OpKind};
pub use presence::{PeerPresence, PresenceList, STALE_AFTER};
pub use session::{
    suggest_peer_id, CollabSession, PendingJoin, Role, SessionStats, CHUNK_MAX_ATTEMPTS,
    CHUNK_RETRY_INTERVAL, OP_MAX_ATTEMPTS, OP_RETRY_INTERVAL,
};
pub use wire::{split_snapshot, CollabMessage, MAX_DATAGRAM, PROTOCOL_VERSION};
