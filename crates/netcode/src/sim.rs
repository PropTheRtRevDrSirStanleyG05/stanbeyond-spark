//! The `RollbackSim` trait: the seam between the rollback core and
//! whatever simulation it drives.
//!
//! The core never knows what the simulation is — a deterministic test
//! sim ([`crate::test_sim::DeterministicSim`]), the real engine scene
//! ([`crate::scene_adapter::SceneSim`]), or a game's own sim. It only
//! needs three things: advance one fixed tick from inputs, snapshot
//! the whole state to bytes, and restore it. The checksum must be a
//! pure function of the state (same state -> same checksum, on any
//! machine, in any process).
//!
//! ## Determinism contract (binding on every implementor)
//!
//! * `step` must be a pure function of the current state + the inputs:
//!   no wall clock, no randomness (or a seeded RNG saved in the
//!   state), no HashMap iteration order, no thread scheduling.
//! * `save_state` must capture **everything** `step` reads: positions,
//!   velocities, timers, RNG state. Anything left out is a desync
//!   waiting to happen after a rollback.
//! * `save_state` / `load_state` must round-trip exactly: loading a
//!   snapshot and re-stepping must reproduce the uninterrupted run
//!   bit-for-bit (the rollback-correctness tests prove this per sim).

use crate::input::PlayerInput;

/// Number of players in a v0.1 session. Fixed at 2: host + one joiner.
/// (3+ players and spectators are post-v0.1; the trait takes a slice
/// so the core does not hard-code the count in its step path.)
pub const MAX_PLAYERS: usize = 2;

/// Fixed tick rate: 60 ticks per second, matching the engine's physics
/// step (1/60 s, `physics::DEFAULT_TIMESTEP`).
pub const TICK_HZ: u32 = 60;
/// Fixed tick length in seconds.
pub const TICK_DT: f32 = 1.0 / TICK_HZ as f32;

/// A deterministic fixed-timestep simulation driven by rollback netcode.
pub trait RollbackSim {
    /// Number of players this sim expects inputs for (v0.1: 2).
    fn player_count(&self) -> usize;

    /// Serialize the complete simulation state to bytes. Must capture
    /// everything `step` reads (see the module docs).
    fn save_state(&mut self) -> Vec<u8>;

    /// Restore state previously produced by [`save_state`](Self::save_state).
    /// Returns an error string on malformed/short input; never panics.
    fn load_state(&mut self, state: &[u8]) -> Result<(), String>;

    /// Advance exactly one fixed tick (1/60 s) from `inputs`
    /// (indexed by player slot, `player_count()` entries).
    fn step(&mut self, inputs: &[PlayerInput]);

    /// Checksum of the current state. Same state -> same checksum,
    /// on any machine and in any process. Usually the FNV-1a hash of
    /// [`save_state`](Self::save_state)'s bytes (see
    /// [`crate::checksum::checksum_bytes`]).
    fn checksum(&self) -> u64;
}
