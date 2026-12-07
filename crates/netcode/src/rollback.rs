//! GGPO-style rollback session: the core that drives any
//! [`RollbackSim`](crate::sim::RollbackSim).
//!
//! How it works, per tick:
//! 1. The session needs one input per player for tick `T`. The local
//!    player's input for `T` was sampled `input_delay` ticks earlier
//!    (default 2) so the remote player's input has time to arrive.
//! 2. If the remote input for `T` has not arrived yet, the session
//!    **predicts** it (repeats the last confirmed remote input, or
//!    [`PlayerInput::NONE`](crate::input::PlayerInput::NONE)) and
//!    simulates anyway — the game never stalls waiting for the network.
//! 3. When the real remote input for `T` arrives later and differs
//!    from the prediction, the session **rolls back**: it restores the
//!    snapshot taken before tick `T` and resimulates `T..current`
//!    with the corrected input. The player never sees this unless the
//!    resimulation changes something visible.
//! 4. Every tick's post-step checksum is recorded. Peers exchange
//!    checksums; a mismatch on a tick below the confirmed prefix —
//!    every tick up to it fully confirmed — is a **desync** (the sims
//!    have diverged for real, not just a late packet), reported via
//!    [`DesyncInfo`]. A checksum is only final once the whole prefix
//!    covers it, because the state at tick T depends on every tick
//!    before T: a rollback to an earlier tick can still change
//!    checksum(T) even when T's own inputs are confirmed.
//!
//! Snapshots are a ring of the last [`DEFAULT_HISTORY`] ticks (4
//! seconds at 60 Hz). A rollback to a tick older than the ring is a
//! `missed_rollback` — the session cannot recover that tick locally
//! (v0.1 reports it; a full state resync is post-v0.1 work).

use crate::checksum::checksum_bytes;
use crate::input::PlayerInput;
use crate::sim::{RollbackSim, MAX_PLAYERS};
use std::collections::{HashMap, VecDeque};

/// Default input delay in ticks: local input sampled now applies 2
/// ticks from now, giving the remote input 2 ticks (≈33 ms) to arrive
/// before the tick must simulate. GGPO's standard default.
pub const DEFAULT_INPUT_DELAY: u32 = 2;
/// How many pre-tick snapshots are kept (240 ticks = 4 s at 60 Hz).
/// A snapshot's size is the sim's state size (tens of bytes for the
/// test sim, a few KB for the scene adapter), so this is cheap.
pub const DEFAULT_HISTORY: usize = 240;

/// A confirmed desync: both sides simulated tick `tick` with all
/// inputs confirmed, and their checksums differ. The sims have
/// genuinely diverged — this is never caused by a late packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesyncInfo {
    pub tick: u64,
    pub local_checksum: u64,
    pub remote_checksum: u64,
}

/// What a late remote input did, for the caller to log/act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputArrival {
    /// The input was for a future tick, or matched the prediction:
    /// nothing to redo.
    Accepted,
    /// The input differed from a prediction already simulated:
    /// the session rolled back and resimulated.
    RolledBack { from_tick: u64, resimulated: u32 },
    /// The input was for a tick older than the snapshot ring: the
    /// session could not roll back to it.
    TooOld { tick: u64 },
}

/// The rollback session. Owns the sim; the network layer
/// ([`crate::session::NetSession`]) feeds it inputs and checksums.
pub struct RollbackSession<S: RollbackSim> {
    sim: S,
    local_player: usize,
    input_delay: u32,
    max_history: usize,
    /// Next tick to simulate.
    current_tick: u64,
    /// Pre-tick snapshots: (tick, state before tick `tick`).
    snapshots: VecDeque<(u64, Vec<u8>)>,
    /// Inputs actually used per simulated tick (confirmed or predicted).
    inputs_used: HashMap<u64, [PlayerInput; MAX_PLAYERS]>,
    /// Per tick, per player: was the used input confirmed (really
    /// received) or predicted?
    confirmed: HashMap<u64, [bool; MAX_PLAYERS]>,
    /// Post-step checksums per tick.
    checksums: HashMap<u64, u64>,
    /// Inputs confirmed for future (not yet simulated) ticks.
    future_inputs: HashMap<u64, [PlayerInput; MAX_PLAYERS]>,
    future_confirmed: HashMap<u64, [bool; MAX_PLAYERS]>,
    /// Last confirmed input per player (prediction source).
    last_confirmed: [PlayerInput; MAX_PLAYERS],
    /// Highest tick with a confirmed input, per player.
    last_confirmed_tick: [Option<u64>; MAX_PLAYERS],
    /// Remote checksums received, keyed by tick (compared lazily:
    /// only once the local tick's inputs are all confirmed).
    remote_checksums: HashMap<u64, u64>,
    desyncs: Vec<DesyncInfo>,
    rollback_count: u32,
    resimulated_ticks: u64,
    max_resimulated: u32,
    missed_rollbacks: u32,
}

impl<S: RollbackSim> RollbackSession<S> {
    /// New session driving `sim`. `local_player` is this side's slot
    /// (0 = host, 1 = joiner in v0.1).
    pub fn new(sim: S, local_player: usize) -> Self {
        Self::with_options(sim, local_player, DEFAULT_INPUT_DELAY, DEFAULT_HISTORY)
    }

    pub fn with_options(sim: S, local_player: usize, input_delay: u32, max_history: usize) -> Self {
        assert!(local_player < MAX_PLAYERS, "local_player must be 0 or 1");
        assert_eq!(
            sim.player_count(),
            MAX_PLAYERS,
            "v0.1 rollback sessions are 2-player"
        );
        let mut session = Self {
            sim,
            local_player,
            input_delay,
            max_history: max_history.max(2),
            current_tick: 0,
            snapshots: VecDeque::new(),
            inputs_used: HashMap::new(),
            confirmed: HashMap::new(),
            checksums: HashMap::new(),
            future_inputs: HashMap::new(),
            future_confirmed: HashMap::new(),
            last_confirmed: [PlayerInput::NONE; MAX_PLAYERS],
            last_confirmed_tick: [None; MAX_PLAYERS],
            remote_checksums: HashMap::new(),
            desyncs: Vec::new(),
            rollback_count: 0,
            resimulated_ticks: 0,
            max_resimulated: 0,
            missed_rollbacks: 0,
        };
        // Startup: the first `input_delay` ticks have no sampled local
        // input (sampling starts at tick 0 for tick `input_delay`) —
        // they use NONE, confirmed, as in GGPO. Without this the
        // local player's ticks 0..delay-1 would stay unconfirmed
        // forever and the confirmed prefix (hence every checksum
        // comparison) would never advance past 0.
        for tick in 0..u64::from(input_delay) {
            session.queue_local_input(tick, PlayerInput::NONE);
        }
        session
    }

    /// The sim this session drives (read-only).
    pub fn sim(&self) -> &S {
        &self.sim
    }

    /// The sim this session drives (mutable, e.g. for inspection).
    pub fn sim_mut(&mut self) -> &mut S {
        &mut self.sim
    }

    pub fn local_player(&self) -> usize {
        self.local_player
    }

    pub fn remote_player(&self) -> usize {
        1 - self.local_player
    }

    pub fn input_delay(&self) -> u32 {
        self.input_delay
    }

    /// The greatest remote tick accepted ahead of the local simulation.
    /// The allowance covers the configured input delay plus the wire
    /// protocol's complete redundancy window.
    pub fn max_acceptable_future_tick(&self) -> u64 {
        self.current_tick.saturating_add(
            u64::from(self.input_delay) + crate::transport::INPUT_REDUNDANCY as u64,
        )
    }

    /// Next tick to simulate.
    pub fn current_tick(&self) -> u64 {
        self.current_tick
    }

    pub fn rollback_count(&self) -> u32 {
        self.rollback_count
    }

    pub fn resimulated_ticks(&self) -> u64 {
        self.resimulated_ticks
    }

    pub fn max_resimulated(&self) -> u32 {
        self.max_resimulated
    }

    pub fn missed_rollbacks(&self) -> u32 {
        self.missed_rollbacks
    }

    /// Post-step checksum for a simulated tick, if it was simulated.
    pub fn checksum(&self, tick: u64) -> Option<u64> {
        self.checksums.get(&tick).copied()
    }

    /// The input this session used (confirmed or predicted) for
    /// `player` on `tick`, for simulated ticks; `None` when the tick
    /// has not been simulated yet. The transport uses it to build its
    /// redundancy window (re-sending what was actually used).
    pub fn input_used(&self, tick: u64, player: usize) -> Option<PlayerInput> {
        if player >= MAX_PLAYERS {
            return None;
        }
        if tick < self.current_tick {
            self.inputs_used.get(&tick).map(|inputs| inputs[player])
        } else {
            let entry = self.future_inputs.get(&tick)?;
            let flags = self.future_confirmed.get(&tick)?;
            if flags[player] {
                Some(entry[player])
            } else {
                None
            }
        }
    }

    /// All (tick, checksum) pairs, sorted by tick.
    pub fn checksum_history(&self) -> Vec<(u64, u64)> {
        let mut out: Vec<(u64, u64)> = self.checksums.iter().map(|(&t, &c)| (t, c)).collect();
        out.sort_unstable();
        out
    }

    /// True when every input for `tick` is confirmed (nothing
    /// predicted). Only meaningful for simulated ticks (`tick <
    /// current_tick`); future ticks are never "confirmed".
    pub fn inputs_confirmed(&self, tick: u64) -> bool {
        if tick >= self.current_tick {
            return false;
        }
        self.confirmed
            .get(&tick)
            .copied()
            .unwrap_or([false; MAX_PLAYERS])
            .iter()
            .all(|&c| c)
    }

    /// The confirmed prefix: every tick below the returned value has
    /// all inputs confirmed. A tick's checksum is only final once the
    /// whole prefix covers it — the state at tick T depends on every
    /// tick before T, so a later rollback to an earlier tick can still
    /// change checksum(T) even when T's own inputs are confirmed.
    /// Checksums are sent and compared only below this prefix.
    pub fn confirmed_prefix(&self) -> u64 {
        let mut tick = 0u64;
        while self.inputs_confirmed(tick) {
            tick += 1;
        }
        tick
    }

    /// Confirmed desyncs found so far.
    pub fn desyncs(&self) -> &[DesyncInfo] {
        &self.desyncs
    }

    pub fn desynced(&self) -> bool {
        !self.desyncs.is_empty()
    }

    /// True when every tick below `current_tick` has the remote
    /// player's input confirmed (nothing is still predicted).
    pub fn all_remote_confirmed(&self) -> bool {
        let remote = self.remote_player();
        for tick in 0..self.current_tick {
            match self.confirmed.get(&tick) {
                Some(flags) if flags[remote] => {}
                _ => return false,
            }
        }
        true
    }

    /// Queue the local player's input for `tick` (sampled now, applied
    /// at `tick` — the caller adds the input delay). Same path as a
    /// remote input: a late local input that contradicts a prediction
    /// also rolls back, so the logic has one code path.
    pub fn queue_local_input(&mut self, tick: u64, input: PlayerInput) -> InputArrival {
        self.queue_input(tick, self.local_player, input)
    }

    /// Queue the remote player's input for `tick`. Returns what the
    /// arrival did (see [`InputArrival`]).
    pub fn queue_remote_input(&mut self, tick: u64, input: PlayerInput) -> InputArrival {
        self.queue_input(tick, self.remote_player(), input)
    }

    /// Queue `player`'s input for `tick`.
    pub fn queue_input(&mut self, tick: u64, player: usize, input: PlayerInput) -> InputArrival {
        assert!(player < MAX_PLAYERS);
        if tick >= self.current_tick {
            let entry = self
                .future_inputs
                .entry(tick)
                .or_insert([PlayerInput::NONE; MAX_PLAYERS]);
            entry[player] = input;
            let flags = self
                .future_confirmed
                .entry(tick)
                .or_insert([false; MAX_PLAYERS]);
            flags[player] = true;
            return InputArrival::Accepted;
        }
        // Tick already simulated: compare with what was used.
        let used = self.inputs_used.get(&tick).copied();
        match used {
            Some(inputs) if inputs[player] != input => {
                // A correction is only accepted if its pre-tick state is
                // still available. A rejected late packet must not change
                // either the recorded input or the prediction source.
                if !self
                    .snapshots
                    .iter()
                    .any(|(snapshot_tick, _)| *snapshot_tick == tick)
                {
                    self.missed_rollbacks += 1;
                    return InputArrival::TooOld { tick };
                }
                let previous_last_confirmed = self.last_confirmed[player];
                let previous_last_confirmed_tick = self.last_confirmed_tick[player];
                if self.last_confirmed_tick[player].map_or(true, |t| tick >= t) {
                    self.last_confirmed[player] = input;
                    self.last_confirmed_tick[player] = Some(tick);
                }
                // Correct the record, then roll back to this tick.
                let mut corrected_inputs = inputs;
                corrected_inputs[player] = input;
                self.inputs_used.insert(tick, corrected_inputs);
                let previous_flags = self.confirmed.get(&tick).copied();
                let mut flags = previous_flags.unwrap_or([false; MAX_PLAYERS]);
                flags[player] = true;
                self.confirmed.insert(tick, flags);
                match self.rollback_to(tick) {
                    Ok(resimulated) => InputArrival::RolledBack {
                        from_tick: tick,
                        resimulated,
                    },
                    Err(_) => {
                        self.inputs_used.insert(tick, inputs);
                        if let Some(flags) = previous_flags {
                            self.confirmed.insert(tick, flags);
                        } else {
                            self.confirmed.remove(&tick);
                        }
                        self.last_confirmed[player] = previous_last_confirmed;
                        self.last_confirmed_tick[player] = previous_last_confirmed_tick;
                        self.missed_rollbacks += 1;
                        InputArrival::TooOld { tick }
                    }
                }
            }
            Some(_) => {
                // Matches the prediction (or an earlier confirmation):
                // just mark it confirmed.
                if self.last_confirmed_tick[player].map_or(true, |t| tick >= t) {
                    self.last_confirmed[player] = input;
                    self.last_confirmed_tick[player] = Some(tick);
                }
                let mut flags = self
                    .confirmed
                    .get(&tick)
                    .copied()
                    .unwrap_or([false; MAX_PLAYERS]);
                flags[player] = true;
                self.confirmed.insert(tick, flags);
                self.verify_pending_checksums();
                InputArrival::Accepted
            }
            None => {
                // Tick was simulated but its inputs record is gone
                // (trimmed with the snapshot ring): treat as too old.
                self.missed_rollbacks += 1;
                InputArrival::TooOld { tick }
            }
        }
    }

    /// Simulate the next tick and return its post-step checksum.
    /// Inputs come from confirmed queues where available, else from
    /// prediction (last confirmed input per player, else NONE).
    pub fn advance(&mut self) -> u64 {
        let tick = self.current_tick;
        // Resolve inputs for this tick.
        let mut used = [PlayerInput::NONE; MAX_PLAYERS];
        let mut flags = [false; MAX_PLAYERS];
        if let Some(queued) = self.future_inputs.remove(&tick) {
            let qflags = self
                .future_confirmed
                .remove(&tick)
                .unwrap_or([false; MAX_PLAYERS]);
            for p in 0..MAX_PLAYERS {
                if qflags[p] {
                    used[p] = queued[p];
                    flags[p] = true;
                    // A future input becomes a prediction source only
                    // when its scheduled tick is actually reached.
                    self.last_confirmed[p] = queued[p];
                    self.last_confirmed_tick[p] = Some(tick);
                }
            }
        }
        for p in 0..MAX_PLAYERS {
            if !flags[p] {
                used[p] = self.last_confirmed[p];
            }
        }
        // Snapshot the pre-tick state, then step.
        let state = self.sim.save_state();
        self.snapshots.push_back((tick, state));
        while self.snapshots.len() > self.max_history {
            self.snapshots.pop_front();
        }
        self.sim.step(&used);
        let sum = self.sim.checksum();
        self.inputs_used.insert(tick, used);
        self.confirmed.insert(tick, flags);
        self.checksums.insert(tick, sum);
        self.current_tick = self
            .current_tick
            .checked_add(1)
            .expect("absolute tick counter exhausted");
        self.verify_pending_checksums();
        sum
    }

    /// Roll back to `tick` (restoring its pre-tick snapshot) and
    /// resimulate up to the current tick. Returns the number of ticks
    /// resimulated, or an error when the snapshot is gone.
    fn rollback_to(&mut self, tick: u64) -> Result<u32, String> {
        let state = match self.snapshots.iter().find(|(t, _)| *t == tick) {
            Some((_, s)) => s.clone(),
            None => return Err(format!("no snapshot for tick {tick}")),
        };
        self.sim.load_state(&state).map_err(|e| e)?;
        let end = self.current_tick;
        let mut resimulated = 0u32;
        // Rebuild the prediction source as-of the rollback point. The
        // session-wide last_confirmed value may come from a later tick
        // and must not leak backward into earlier predictions.
        let mut prediction = [PlayerInput::NONE; MAX_PLAYERS];
        let mut prediction_tick = [None; MAX_PLAYERS];
        for (&confirmed_tick, flags) in &self.confirmed {
            if confirmed_tick >= tick {
                continue;
            }
            let Some(inputs) = self.inputs_used.get(&confirmed_tick) else {
                continue;
            };
            for player in 0..MAX_PLAYERS {
                if flags[player]
                    && prediction_tick[player].map_or(true, |previous| confirmed_tick > previous)
                {
                    prediction[player] = inputs[player];
                    prediction_tick[player] = Some(confirmed_tick);
                }
            }
        }
        for t in tick..end {
            // Inputs for the resimulated tick: confirmed where known,
            // else re-predict from the newest confirmed input.
            let mut used = self
                .inputs_used
                .get(&t)
                .copied()
                .unwrap_or([PlayerInput::NONE; MAX_PLAYERS]);
            let mut flags = self
                .confirmed
                .get(&t)
                .copied()
                .unwrap_or([false; MAX_PLAYERS]);
            // A future-queue entry may hold a confirmed input that
            // arrived after the tick was first simulated.
            if let Some(queued) = self.future_inputs.get(&t) {
                if let Some(qflags) = self.future_confirmed.get(&t) {
                    for p in 0..MAX_PLAYERS {
                        if qflags[p] {
                            used[p] = queued[p];
                            flags[p] = true;
                        }
                    }
                }
            }
            for p in 0..MAX_PLAYERS {
                if !flags[p] {
                    used[p] = prediction[p];
                } else {
                    prediction[p] = used[p];
                }
            }
            self.sim.step(&used);
            let sum = self.sim.checksum();
            self.inputs_used.insert(t, used);
            self.confirmed.insert(t, flags);
            self.checksums.insert(t, sum);
            // The pre-state snapshot for t+1 is now the current state.
            if t + 1 < end {
                let next_state = self.sim.save_state();
                self.set_snapshot(t + 1, next_state);
            }
            resimulated += 1;
        }
        self.rollback_count += 1;
        self.resimulated_ticks += resimulated as u64;
        self.max_resimulated = self.max_resimulated.max(resimulated);
        self.verify_pending_checksums();
        Ok(resimulated)
    }

    fn set_snapshot(&mut self, tick: u64, state: Vec<u8>) {
        if let Some(slot) = self.snapshots.iter_mut().find(|(t, _)| *t == tick) {
            slot.1 = state;
        } else {
            self.snapshots.push_back((tick, state));
        }
    }

    /// Record the peer's checksum for `tick`. Compared lazily, only
    /// once the confirmed prefix covers `tick` (see
    /// [`confirmed_prefix`](Self::confirmed_prefix)): a checksum sent
    /// from a predicted state goes stale when its sender rolls back,
    /// so comparing it early would report a false desync.
    pub fn note_remote_checksum(&mut self, tick: u64, sum: u64) -> bool {
        let oldest_acceptable_tick = self.current_tick.saturating_sub(self.max_history as u64);
        let newest_acceptable_tick = self.max_acceptable_future_tick();
        self.remote_checksums.retain(|&pending_tick, _| {
            pending_tick >= oldest_acceptable_tick && pending_tick <= newest_acceptable_tick
        });
        if tick < oldest_acceptable_tick || tick > newest_acceptable_tick {
            return false;
        }
        self.remote_checksums.insert(tick, sum);
        self.verify_pending_checksums();
        true
    }

    /// Compare every held remote checksum against the local one, for
    /// ticks below the confirmed prefix (see
    /// [`confirmed_prefix`](Self::confirmed_prefix)). Returns the
    /// newly found desyncs (if any).
    pub fn verify_pending_checksums(&mut self) -> Vec<DesyncInfo> {
        let mut found = Vec::new();
        let prefix = self.confirmed_prefix();
        let ticks: Vec<u64> = self.remote_checksums.keys().copied().collect();
        for tick in ticks {
            if tick >= prefix {
                continue;
            }
            let Some(&remote) = self.remote_checksums.get(&tick) else {
                continue;
            };
            let Some(&local) = self.checksums.get(&tick) else {
                continue;
            };
            if local != remote && !self.desyncs.iter().any(|d| d.tick == tick) {
                let info = DesyncInfo {
                    tick,
                    local_checksum: local,
                    remote_checksum: remote,
                };
                self.desyncs.push(info.clone());
                found.push(info);
            }
            // Once the confirmed prefix covers this tick and the local
            // checksum exists, the comparison is final: a rollback cannot
            // change it. Keep the durable result in `desyncs`, not in the
            // pending remote-checksum queue.
            self.remote_checksums.remove(&tick);
        }
        found
    }
}

/// Convenience: hash a snapshot's bytes (used by sims whose checksum
/// is the hash of their state bytes).
pub fn state_checksum(state: &[u8]) -> u64 {
    checksum_bytes(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::BUTTON_JUMP;
    use crate::test_sim::DeterministicSim;

    /// Scripted input: deterministic function of tick + player, so two
    /// sessions fed it must agree exactly. The `* 2` on the player
    /// slot matters: player 1 must be doing something non-trivial
    /// from tick 0 (phase 2, full-left), or predictions of NONE would
    /// accidentally match reality for the first 15 ticks and no test
    /// would ever exercise a misprediction.
    fn scripted(tick: u64, player: usize) -> PlayerInput {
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

    /// Run a session for `ticks` ticks with all inputs confirmed ahead
    /// of time (the no-mispredict reference run).
    fn reference_run(ticks: u64) -> (DeterministicSim, Vec<(u64, u64)>) {
        let mut session = RollbackSession::new(DeterministicSim::new(), 0);
        for t in 0..ticks {
            session.queue_local_input(t, scripted(t, 0));
            session.queue_remote_input(t, scripted(t, 1));
        }
        for _ in 0..ticks {
            session.advance();
        }
        let sim = session.sim().clone();
        (sim, session.checksum_history())
    }

    #[test]
    fn current_tick_advances_past_u32_boundary() {
        let sim = DeterministicSim::new();
        let mut session = RollbackSession::new(sim, 0);
        session.current_tick = u64::from(u32::MAX);
        session.advance();
        assert_eq!(session.current_tick(), u64::from(u32::MAX) + 1);
    }
    #[test]
    fn rollback_correctness_wrong_prediction_resimulates_to_reference() {
        // Session A: perfect knowledge (reference). Session B: remote
        // inputs arrive late — every remote input is predicted wrong
        // (NONE) until the real one arrives 5 ticks later, forcing
        // rollbacks. Both must end with identical states + checksums.
        let ticks = 120;
        let (ref_sim, ref_checksums) = reference_run(ticks);

        let mut session = RollbackSession::new(DeterministicSim::new(), 0);
        for t in 0..ticks {
            // Local inputs are always on time.
            session.queue_local_input(t, scripted(t, 0));
            // Remote inputs for tick t-5 arrive now (5 ticks late);
            // ticks t..t+4 are predicted from the last confirmed one.
            if t >= 5 {
                session.queue_remote_input(t - 5, scripted(t - 5, 1));
            }
            session.advance();
        }
        // Drain the last 5 late inputs.
        for t in (ticks - 5)..ticks {
            session.queue_remote_input(t, scripted(t, 1));
        }
        assert!(
            session.rollback_count() > 0,
            "late inputs must have triggered rollbacks"
        );
        assert_eq!(
            session.sim(),
            &ref_sim,
            "state must match the reference run"
        );
        assert_eq!(
            session.checksum_history(),
            ref_checksums,
            "every per-tick checksum must match the reference run"
        );
        assert!(!session.desynced());
    }

    #[test]
    fn checksum_desync_detection_corrupt_input_diverges_and_reports() {
        // Two sessions, same inputs except session B's remote player
        // does something different on tick 40 (a corrupted input).
        // Their checksums must diverge from tick 40 on, and exchanging
        // checksums must report the desync at tick 40.
        let ticks = 80;
        let mut a = RollbackSession::new(DeterministicSim::new(), 0);
        let mut b = RollbackSession::new(DeterministicSim::new(), 0);
        for t in 0..ticks {
            let ia = scripted(t, 0);
            let ib = scripted(t, 1);
            a.queue_local_input(t, ia);
            a.queue_remote_input(t, ib);
            b.queue_local_input(t, ia);
            // Corrupt tick 40 for B only: jump + full-left instead of
            // the scripted input.
            let ib_corrupt = if t == 40 {
                PlayerInput {
                    buttons: BUTTON_JUMP,
                    move_x: -127,
                    move_y: 0,
                }
            } else {
                ib
            };
            b.queue_remote_input(t, ib_corrupt);
        }
        for _ in 0..ticks {
            a.advance();
            b.advance();
        }
        // Checksums agree before 40, diverge at 40.
        for t in 0..40 {
            assert_eq!(a.checksum(t), b.checksum(t), "tick {t} must agree");
        }
        assert_ne!(a.checksum(40), b.checksum(40), "tick 40 must diverge");
        assert_ne!(a.sim(), b.sim());
        // Exchange checksums: A learns B's, and must report desyncs.
        for (tick, sum) in b.checksum_history() {
            a.note_remote_checksum(tick, sum);
        }
        assert!(a.desynced(), "desync must be reported");
        let first = a.desyncs().iter().min_by_key(|d| d.tick).unwrap();
        assert_eq!(first.tick, 40, "first desync must be tick 40");
        assert_eq!(first.local_checksum, a.checksum(40).unwrap());
        assert_eq!(first.remote_checksum, b.checksum(40).unwrap());
    }

    #[test]
    fn predicted_checksums_never_false_desync() {
        // Remote checksums arrive while the local tick is still
        // predicted: no desync is reported until inputs confirm.
        // After the real inputs arrive and the rollback resimulates,
        // the checksums agree and still no desync is reported.
        let mut a = RollbackSession::new(DeterministicSim::new(), 0);
        let mut b = RollbackSession::new(DeterministicSim::new(), 0);
        for t in 0..30 {
            a.queue_local_input(t, scripted(t, 0));
            b.queue_local_input(t, scripted(t, 0));
            // NOTE: A deliberately does NOT queue remote inputs here:
            // it must simulate its first 10 ticks on predictions.
            b.queue_remote_input(t, scripted(t, 1));
        }
        // A simulates 10 ticks with NO remote inputs (all predicted),
        // while B simulates them with the real inputs.
        for _ in 0..10 {
            a.advance();
            b.advance();
        }
        // B's checksums arrive at A while A's ticks are predicted.
        for (tick, sum) in b.checksum_history() {
            a.note_remote_checksum(tick, sum);
        }
        assert!(!a.desynced(), "predicted ticks must not false-desync");
        // Now the real remote inputs arrive; A rolls back and agrees.
        for t in 0..10 {
            a.queue_remote_input(t, scripted(t, 1));
        }
        assert!(a.rollback_count() > 0);
        assert!(!a.desynced(), "no desync after the rollback corrects");
        for t in 0..10 {
            assert_eq!(
                a.checksum(t),
                b.checksum(t),
                "tick {t} must agree after rollback"
            );
        }
    }

    #[test]
    fn input_delay_and_snapshot_ring_behave() {
        let mut session = RollbackSession::with_options(DeterministicSim::new(), 1, 2, 8);
        assert_eq!(session.local_player(), 1);
        assert_eq!(session.remote_player(), 0);
        assert_eq!(session.input_delay(), 2);
        for t in 0..20 {
            session.queue_local_input(t, scripted(t, 1));
            session.queue_remote_input(t, scripted(t, 0));
            session.advance();
        }
        assert_eq!(session.current_tick(), 20);
        // The ring keeps at most 8 snapshots.
        assert!(session.checksum_history().len() == 20);
        // A rollback to a trimmed tick fails honestly (TooOld), and is
        // counted instead of panicking. (Tick 0's scripted remote input
        // is jump + full-right, so full-left with no buttons is a real
        // contradiction, not a repeat of the prediction.)
        let arrival = session.queue_remote_input(
            0,
            PlayerInput {
                buttons: 0,
                move_x: -127,
                move_y: 0,
            },
        );
        assert_eq!(arrival, InputArrival::TooOld { tick: 0 });
        assert_eq!(session.missed_rollbacks(), 1);
        assert_eq!(session.input_used(0, 0), Some(scripted(0, 0)));
    }

    #[test]
    fn future_input_does_not_affect_predictions_before_its_tick() {
        let mut session = RollbackSession::new(DeterministicSim::new(), 0);
        let future = PlayerInput {
            buttons: BUTTON_JUMP,
            move_x: -127,
            move_y: 0,
        };
        assert_eq!(
            session.queue_remote_input(5, future),
            InputArrival::Accepted
        );

        for _ in 0..6 {
            session.advance();
        }
        for tick in 0..5 {
            assert_eq!(
                session.input_used(tick, session.remote_player()),
                Some(PlayerInput::NONE),
                "tick {tick} must not consume an input scheduled for tick 5"
            );
        }
        assert_eq!(session.input_used(5, session.remote_player()), Some(future));

        session.advance();
        assert_eq!(
            session.input_used(6, session.remote_player()),
            Some(future),
            "the confirmed input becomes the prediction source after it is applied"
        );
    }

    #[test]
    fn pending_remote_checksums_are_bounded_to_recent_simulated_ticks() {
        let mut session = RollbackSession::with_options(DeterministicSim::new(), 0, 0, 4);

        session.note_remote_checksum(u64::MAX, 123);
        assert!(
            !session.remote_checksums.contains_key(&u64::MAX),
            "an impossible far-future checksum must not be retained"
        );

        for tick in 0..100 {
            session.advance();
            session.note_remote_checksum(tick, tick);
            assert!(
                session.remote_checksums.len() <= 4,
                "pending checksums exceeded the four-tick history bound"
            );
        }
    }

    #[test]
    fn rollback_replay_uses_time_local_predictions_for_reordered_inputs() {
        let mut session = RollbackSession::new(DeterministicSim::new(), 0);
        let first = PlayerInput {
            buttons: 0,
            move_x: -100,
            move_y: 0,
        };
        let correction = PlayerInput {
            buttons: 0,
            move_x: 64,
            move_y: 0,
        };
        let middle = PlayerInput {
            buttons: 0,
            move_x: 100,
            move_y: 0,
        };
        let latest = PlayerInput {
            buttons: BUTTON_JUMP,
            move_x: 0,
            move_y: 0,
        };
        session.queue_remote_input(0, first);
        session.queue_remote_input(5, middle);
        session.queue_remote_input(8, latest);
        for _ in 0..10 {
            session.advance();
        }

        assert!(matches!(
            session.queue_remote_input(2, correction),
            InputArrival::RolledBack { from_tick: 2, .. }
        ));
        let remote = session.remote_player();
        for tick in [3, 4] {
            assert_eq!(
                session.input_used(tick, remote),
                Some(correction),
                "tick {tick} should predict from the corrected tick 2 input"
            );
        }
        for tick in [6, 7] {
            assert_eq!(
                session.input_used(tick, remote),
                Some(middle),
                "tick {tick} should predict from the confirmed tick 5 input"
            );
        }
        assert_eq!(session.input_used(9, remote), Some(latest));
    }

    #[test]
    fn long_session_retires_compared_remote_checksums_without_losing_history() {
        let ticks = 1_000;
        let mut session = RollbackSession::with_options(DeterministicSim::new(), 0, 0, 4);

        for tick in 0..ticks {
            let local = scripted(tick, 0);
            let remote = scripted(tick, 1);
            session.queue_local_input(tick, local);
            session.queue_remote_input(tick, remote);
            let local_sum = session.advance();
            session.note_remote_checksum(tick, local_sum);
        }

        assert_eq!(session.snapshots.len(), 4);
        assert!(session.remote_checksums.is_empty());
        // These APIs intentionally expose complete session history, so
        // their backing records must remain available beyond the ring.
        assert_eq!(session.checksum_history().len(), ticks as usize);
        assert_eq!(session.checksum(0), Some(session.checksum_history()[0].1));
        assert_eq!(session.input_used(0, 0), Some(scripted(0, 0)));
        assert!(session.inputs_confirmed(ticks - 1));
        assert!(session.all_remote_confirmed());
        assert_eq!(session.confirmed_prefix(), ticks);
        assert!(!session.desynced());
    }
}
