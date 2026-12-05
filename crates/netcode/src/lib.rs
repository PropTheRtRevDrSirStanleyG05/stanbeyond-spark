//! STANBEYOND Spark — item 10: built-in multiplayer with rollback netcode.
//!
//! GGPO-style rollback netcode for 2 players over UDP: deterministic
//! fixed-timestep simulation (1/60 s tick, matching the engine's
//! physics step), per-tick input sampling, input delay, state
//! snapshots + rollback/resimulation on misprediction, per-tick
//! checksums for desync detection.
//!
//! Layout:
//! * [`input`] — the 4-byte per-tick player input.
//! * [`checksum`] — FNV-1a state checksums (desync detection).
//! * [`sim`] — the [`sim::RollbackSim`] trait: the seam any simulation
//!   plugs into (test sim, real scene, or a game's own sim).
//! * [`test_sim`] — the deterministic integer test sim.
//! * [`rollback`] — the [`rollback::RollbackSession`]: snapshots,
//!   prediction, rollback/resimulation, desync detection.
//! * [`transport`] — the UDP wire protocol (`SPK1` datagrams).
//! * [`session`] — the [`session::NetSession`]: host/join handshake,
//!   input + checksum exchange, settle phase.
//! * [`scene_adapter`] — the real-engine adapter: engine-core scene +
//!   Rapier physics as a [`sim::RollbackSim`].
//! * [`interest`] — item 56: per-player interest management — the
//!   filter stage between the sim and the transport. Only entity
//!   updates for entities inside a player's area of interest are
//!   sent; inputs and checksums always flow (see
//!   [`interest::ReplicationChannel`]). Wired into the live path by
//!   [`session::NetSession::set_entity_provider`] (protocol v4
//!   `Entity` messages, receiving side in
//!   [`interest::RemoteEntityView`]); see `tests/interest_live.rs`.
//! * [`editor`] — framework-free multiplayer panel state for the editor.
//! * [`mcp`] — the MCP tool contract (definitions, not a wiring).
//!
//! Start with [`session::NetSession`] for a live session, or with the
//! two-instance proof: `cargo test -p netcode --test two_instance`
//! (see `crates/netcode/README.md` for the protocol, the proof, and
//! the known limits). Item 56 (interest management) is the
//! [`interest`] module: a filter stage between the sim and the
//! transport — see `tests/interest_rollback.rs` for the proof that
//! filtering does not break rollback. No new external dependencies:
//! the crate is std plus the in-workspace `engine-core`, `physics`
//! and `world-streaming` crates (the last only for the chunk grid
//! [`interest`] uses as its spatial partition).

pub mod checksum;
pub mod editor;
pub mod input;
pub mod interest;
pub mod mcp;
pub mod rollback;
pub mod scene_adapter;
pub mod session;
pub mod sim;
pub mod test_sim;
pub mod transport;

pub use input::{PlayerInput, BUTTON_ACTION, BUTTON_ACTION2, BUTTON_DASH, BUTTON_JUMP};
pub use interest::{
    BandwidthStats, FilteredTick, InterestConfig, InterestDelta, InterestEntity, InterestFilter,
    InterestPanelState, InterestPreset, InterestSet, OutgoingPacket, RemoteEntityView,
    ReplicationChannel, TrackedEntity,
};
pub use rollback::{DesyncInfo, InputArrival, RollbackSession};
pub use scene_adapter::{proof_scene, SceneSim};
pub use session::{EntityReplicationFrame, NetSession, Role, SessionAuth, SessionStats};
pub use sim::{RollbackSim, MAX_PLAYERS, TICK_DT, TICK_HZ};
pub use test_sim::DeterministicSim;
pub use transport::{is_version_mismatch_error, Message, UdpTransport, PROTOCOL_VERSION};
