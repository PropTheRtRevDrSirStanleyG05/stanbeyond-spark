//! The two-instance proof (item 10's proof bar, required not optional).
//!
//! Two real sessions — two threads, each with its own UDP socket
//! bound to a different loopback port — exchange real inputs over
//! UDP, run 180 ticks, and must end with identical per-tick checksums
//! on both sides. One direction's packets are artificially delayed so
//! the receiving side mispredicts, rolls back, and resimulates: the
//! test asserts rollbacks actually happened (> 0) AND the final
//! checksums still match, which is the whole claim of rollback
//! netcode.
//!
//! Run: `cargo test -p netcode --test two_instance`.
//! The same proof as two separate OS processes is
//! `src/bin/netcode-proof.rs` (see the crate README).

use netcode::input::BUTTON_JUMP;
use netcode::{DeterministicSim, NetSession, PlayerInput, RollbackSim, SceneSim};
use std::thread;
use std::time::Duration;

/// Scripted input: deterministic function of tick + player, so two
/// instances fed it must agree exactly. Direction changes every 15
/// ticks, jumps every 37 — enough change to punish wrong predictions.
/// Player 1 is non-trivial from tick 0 (phase 2, full-left): if its
/// early inputs were all NONE, predictions would accidentally match
/// and no rollback would ever fire.
pub fn scripted(tick: u64, player: usize) -> PlayerInput {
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

/// What one proof peer reports when it finishes.
#[derive(Debug)]
struct PeerReport {
    role: &'static str,
    ticks: u64,
    checksums: Vec<(u64, u64)>,
    final_checksum: u64,
    rollback_count: u32,
    resimulated_ticks: u64,
    max_resimulated: u32,
    missed_rollbacks: u32,
    desynced: bool,
    all_remote_confirmed: bool,
    packets_sent: u64,
    packets_received: u64,
}

/// Run one peer in this thread: handshake, `ticks` ticks, settle.
/// The barrier paces the two peers in lockstep (see `run_pair`): it
/// is the test's stand-in for the wall-clock 60 Hz pacing of a real
/// session, so an outgoing delay counted in the sender's ticks really
/// does make packets late at the receiver.
fn run_peer<S: RollbackSim + Send + 'static>(
    mut session: NetSession<S>,
    slot: usize,
    ticks: u64,
    barrier: std::sync::Arc<std::sync::Barrier>,
) -> PeerReport {
    let role = if slot == 0 { "host" } else { "joiner" };
    // Handshake: pump without advancing, so both sides start from tick 0.
    for _ in 0..2000 {
        if session.pump_handshake() {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert!(
        session.is_connected(),
        "{role} never completed the handshake"
    );
    for _ in 0..ticks {
        session.tick(|t| scripted(t, slot));
        barrier.wait();
    }
    let settled = session.settle(Duration::from_secs(10));
    assert!(
        settled,
        "{role} did not confirm all remote inputs in settle"
    );
    let checksums = session.rollback().checksum_history();
    PeerReport {
        role,
        ticks: session.current_tick(),
        final_checksum: session.rollback().sim().checksum(),
        checksums,
        rollback_count: session.rollback_count(),
        resimulated_ticks: session.resimulated_ticks(),
        max_resimulated: session.max_resimulated(),
        missed_rollbacks: session.missed_rollbacks(),
        desynced: session.desynced(),
        all_remote_confirmed: session.rollback().all_remote_confirmed(),
        packets_sent: session.stats().packets_sent,
        packets_received: session.stats().packets_received,
    }
}

/// Run a host + joiner pair in two threads and return both reports.
fn run_pair<S: RollbackSim + Send + 'static, F: Fn() -> S + Send + 'static>(
    make_sim: F,
    ticks: u64,
    host_delay: u32,
    join_delay: u32,
) -> (PeerReport, PeerReport) {
    let mut host = NetSession::host(make_sim(), "127.0.0.1:0").unwrap();
    let host_addr = host.local_addr().unwrap();
    let mut join = NetSession::join(make_sim(), host_addr).unwrap();
    host.set_outgoing_delay_ticks(host_delay);
    join.set_outgoing_delay_ticks(join_delay);
    // Per-tick barrier (see run_peer): without it one thread could
    // race through all its ticks while the other is still starting,
    // and the sender-side delay would never make a packet late.
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let b1 = barrier.clone();
    let b2 = barrier.clone();
    let host_thread = thread::spawn(move || run_peer(host, 0, ticks, b1));
    let join_thread = thread::spawn(move || run_peer(join, 1, ticks, b2));
    let host_report = host_thread.join().expect("host thread panicked");
    let join_report = join_thread.join().expect("joiner thread panicked");
    (host_report, join_report)
}

/// Shared assertions for every proof run: same tick count, identical
/// per-tick checksums, no desync, nothing missed, everything confirmed.
fn assert_agreement(host: &PeerReport, join: &PeerReport, ticks: u64) {
    assert_eq!(host.ticks, ticks, "host tick count");
    assert_eq!(join.ticks, ticks, "joiner tick count");
    assert_eq!(host.missed_rollbacks, 0, "host missed rollbacks");
    assert_eq!(join.missed_rollbacks, 0, "joiner missed rollbacks");
    assert!(!host.desynced, "host recorded a desync");
    assert!(!join.desynced, "joiner recorded a desync");
    assert!(host.all_remote_confirmed, "host still has predicted inputs");
    assert!(
        join.all_remote_confirmed,
        "joiner still has predicted inputs"
    );
    assert_eq!(
        host.checksums.len() as u64,
        ticks,
        "host checksum history length"
    );
    assert_eq!(
        join.checksums.len() as u64,
        ticks,
        "joiner checksum history length"
    );
    if host.checksums != join.checksums {
        let first = host
            .checksums
            .iter()
            .zip(join.checksums.iter())
            .enumerate()
            .find(|(_, (a, b))| a != b)
            .map(|(i, (a, b))| format!("tick {i}: host {a:?} vs joiner {b:?}"));
        panic!(
            "per-tick checksums diverge; first mismatch: {}",
            first.unwrap_or_else(|| "lengths differ".to_string())
        );
    }
    assert_eq!(
        host.final_checksum, join.final_checksum,
        "final sim checksums must match"
    );
    println!(
        "proof: {} ticks agree | host rollbacks={} resim={} max_resim={} pkts {}/{} | joiner rollbacks={} resim={} max_resim={} pkts {}/{}",
        ticks,
        host.rollback_count,
        host.resimulated_ticks,
        host.max_resimulated,
        host.packets_sent,
        host.packets_received,
        join.rollback_count,
        join.resimulated_ticks,
        join.max_resimulated,
        join.packets_sent,
        join.packets_received,
    );
}

#[test]
fn two_instances_loopback_test_sim_with_forced_late_packets() {
    // Host's packets are held 5 ticks: the joiner mispredicts the
    // host's inputs for 5 ticks at a time, rolls back, resimulates.
    let (host, join) = run_pair(DeterministicSim::new, 180, 5, 0);
    assert!(
        join.rollback_count > 0,
        "joiner must have rolled back on the host's late packets (got 0)"
    );
    assert!(
        join.resimulated_ticks > 0,
        "joiner must have resimulated ticks"
    );
    assert_agreement(&host, &join, 180);
}

#[test]
fn two_instances_loopback_test_sim_no_delay() {
    let (host, join) = run_pair(DeterministicSim::new, 180, 0, 0);
    assert_agreement(&host, &join, 180);
}

#[test]
fn two_instances_loopback_real_physics_with_forced_late_packets() {
    // The real proof: the Rapier scene adapter, two threads, real UDP,
    // host packets held 3 ticks. The balls fall, land, and are driven
    // by scripted inputs for 180 ticks; both sides must agree on
    // every per-tick checksum despite rollbacks + Rapier restores.
    let make_scene = || {
        let (scene, ids) = netcode::proof_scene();
        SceneSim::new(scene, ids).unwrap()
    };
    let (host, join) = run_pair(make_scene, 180, 3, 0);
    assert!(
        join.rollback_count > 0,
        "joiner must have rolled back on the host's late packets (got 0)"
    );
    assert_agreement(&host, &join, 180);
}
