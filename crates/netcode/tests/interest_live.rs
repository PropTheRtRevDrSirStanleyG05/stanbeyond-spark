//! Item 56 live wiring proof: interest filtering inside real
//! [`NetSession`](netcode::NetSession) ticks over loopback UDP.
//!
//! The filter stage was already proven in isolation
//! (`tests/interest_rollback.rs`); these tests prove the **wired**
//! path: two live sessions, filtering ON, entity Snapshot / Delta /
//! Despawn packets travelling as `Entity` messages (protocol v3),
//! applied to each side's [`RemoteEntityView`](netcode::RemoteEntityView).
//!
//! What is proven here:
//! * a far entity produces **zero** entity packets for that player
//!   (it never appears in the peer's view);
//! * a near entity flows (snapshot on entry, ACK-gated deltas after,
//!   plus periodic keyframes);
//! * a boundary crossing delivers a snapshot whose state equals the
//!   authoritative state byte for byte;
//! * leaving delivers exactly one despawn, then silence;
//! * rollback convergence still holds end-to-end with filtering
//!   wired in (per-tick checksums match), and inputs/checksums keep
//!   flowing while entities are suppressed (the bypass proof);
//! * a protocol-version mismatch is rejected cleanly (counted, never
//!   a silent misparse or panic) and the session carries on;
//! * garbage entity packets are rejected without panicking.

use netcode::input::BUTTON_JUMP;
use netcode::{
    DeterministicSim, EntityReplicationFrame, Message, NetSession, OutgoingPacket, PlayerInput,
    TrackedEntity,
};
use std::thread;
use std::time::Duration;

/// Same scripted inputs as the other proofs: player 1 is
/// non-trivial from tick 0, so predictions of NONE are wrong from
/// the start and late packets must roll back.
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

/// Fixed-point scale of the test sim (1 world unit = 65536).
const FP: f64 = 65536.0;

/// NPC snapshot layout: [x f64 LE, z f64 LE, tick u32 LE, id u32 LE]
/// (24 bytes). The delta is the layout's prefix: [x f64 LE, z f64 LE]
/// (16 bytes) — the fields that change every tick. The tick/id tail
/// survives deltas untouched, which is what "delta applies on top"
/// means for this layout.
fn npc_snapshot(id: u32, x: f64, z: f64, tick: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(24);
    out.extend_from_slice(&x.to_le_bytes());
    out.extend_from_slice(&z.to_le_bytes());
    out.extend_from_slice(&tick.to_le_bytes());
    out.extend_from_slice(&id.to_le_bytes());
    out
}

fn npc_delta(x: f64, z: f64) -> Vec<u8> {
    let mut out = Vec::with_capacity(16);
    out.extend_from_slice(&x.to_le_bytes());
    out.extend_from_slice(&z.to_le_bytes());
    out
}

fn npc(id: u32, x: f64, z: f64, tick: u64) -> TrackedEntity {
    TrackedEntity::new(id, x, z, npc_delta(x, z), npc_snapshot(id, x, z, tick))
}

/// The provider both sessions use. Entities, per tick `tick`:
/// * ids 0/1 — the two players, at their live sim positions
///   (snapshot 17 bytes: x, y, vx, vy i32 LE + grounded; delta
///   8 bytes: x, y — the snapshot layout's prefix);
/// * id 2 — a near NPC, fixed at (10, 0): inside both players'
///   50 m radius for the whole run, so it must flow;
/// * id 3 — a far NPC, fixed at (500, 0): outside for the whole
///   run, so it must produce zero packets;
/// * id 4 — a boundary crosser: far for ticks 0..9, near for
///   ticks 10..19, far again from tick 20. Entry must snapshot,
///   exit must despawn exactly once.
fn frame_for(tick: u64, sim: &DeterministicSim) -> EntityReplicationFrame {
    let mut entities = Vec::with_capacity(5);
    for (i, p) in sim.players.iter().enumerate() {
        let mut delta = Vec::with_capacity(8);
        delta.extend_from_slice(&p.x.to_le_bytes());
        delta.extend_from_slice(&p.y.to_le_bytes());
        let mut snapshot = Vec::with_capacity(17);
        snapshot.extend_from_slice(&p.x.to_le_bytes());
        snapshot.extend_from_slice(&p.y.to_le_bytes());
        snapshot.extend_from_slice(&p.vx.to_le_bytes());
        snapshot.extend_from_slice(&p.vy.to_le_bytes());
        snapshot.push(p.grounded as u8);
        entities.push(TrackedEntity::new(
            i as u32,
            p.x as f64 / FP,
            p.y as f64 / FP,
            delta,
            snapshot,
        ));
    }
    entities.push(npc(2, 10.0, 0.0, tick));
    entities.push(npc(3, 500.0, 0.0, tick));
    let x4 = if (10..20).contains(&tick) {
        10.0
    } else {
        500.0
    };
    entities.push(npc(4, x4, 0.0, tick));
    let positions = [
        (sim.players[0].x as f64 / FP, sim.players[0].y as f64 / FP),
        (sim.players[1].x as f64 / FP, sim.players[1].y as f64 / FP),
    ];
    EntityReplicationFrame::new(entities, positions)
}

/// Build a host + joiner pair with the entity provider set on both
/// sides and the handshake completed (no ticks advanced yet).
fn handshake_pair() -> (NetSession<DeterministicSim>, NetSession<DeterministicSim>) {
    let mut host = NetSession::host(DeterministicSim::new(), "127.0.0.1:0").unwrap();
    let host_addr = host.local_addr().unwrap();
    let mut join = NetSession::join(DeterministicSim::new(), host_addr).unwrap();
    host.set_entity_provider(|tick, sim| frame_for(tick, sim));
    join.set_entity_provider(|tick, sim| frame_for(tick, sim));
    for _ in 0..2000 {
        let hc = host.pump_handshake();
        let jc = join.pump_handshake();
        if hc && jc {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert!(host.is_connected(), "host never connected");
    assert!(join.is_connected(), "joiner never connected");
    (host, join)
}

/// Drive a connected pair for `ticks` ticks in lockstep (barrier),
/// then settle both sides. Returns the finished sessions.
fn drive_pair(
    host: NetSession<DeterministicSim>,
    join: NetSession<DeterministicSim>,
    ticks: u32,
    host_delay: u32,
    join_delay: u32,
) -> (NetSession<DeterministicSim>, NetSession<DeterministicSim>) {
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let b1 = barrier.clone();
    let b2 = barrier.clone();
    let host_thread = thread::spawn(move || {
        let mut session = host;
        session.set_outgoing_delay_ticks(host_delay);
        for _ in 0..ticks {
            session.tick(|t| scripted(t, 0));
            b1.wait();
        }
        session
    });
    let join_thread = thread::spawn(move || {
        let mut session = join;
        session.set_outgoing_delay_ticks(join_delay);
        for _ in 0..ticks {
            session.tick(|t| scripted(t, 1));
            b2.wait();
        }
        session
    });
    let mut host = host_thread.join().expect("host thread panicked");
    let mut join = join_thread.join().expect("joiner thread panicked");
    host.settle(Duration::from_secs(5));
    join.settle(Duration::from_secs(5));
    (host, join)
}

#[test]
fn live_filtering_far_silent_near_flows_boundary_snapshot_exit_despawn() {
    let (host, join) = handshake_pair();
    let (host, join) = drive_pair(host, join, 30, 0, 0);

    // The sim itself is untouched by filtering: checksums agree.
    assert_eq!(
        host.rollback().checksum_history(),
        join.rollback().checksum_history(),
        "per-tick checksums must match with filtering wired in"
    );
    assert!(!host.desynced());
    assert!(!join.desynced());

    // Snapshot/despawn/suppression accounting is exact. Deltas are
    // ACK-gated: depending on whether each snapshot ACK is polled before
    // the next tick, at most one delta opportunity per snapshot is
    // deferred. Four snapshots therefore yield 92..=96 deltas.
    let bw = host.interest_bandwidth();
    assert_eq!(bw.ticks, 30);
    assert_eq!(bw.snapshots_sent, 4, "tick-0 entries + boundary entry");
    assert!(
        (92..=96).contains(&bw.deltas_sent),
        "four ACK-gated snapshots allow 92..=96 deltas, got {}",
        bw.deltas_sent
    );
    assert_eq!(bw.despawns_sent, 1);
    assert_eq!(bw.suppressed_total, 50, "far NPC 30 + crosser far 20");
    let expected_packets = bw.snapshots_sent + bw.deltas_sent + bw.despawns_sent;
    assert_eq!(host.stats().entity_packets_sent, expected_packets);
    assert_eq!(join.stats().entity_packets_received, expected_packets);
    assert_eq!(join.stats().entity_packets_rejected, 0);
    // Each direction's received count must match its actual sent count;
    // startup timing can differ by a couple of ACK-gated deltas.
    assert_eq!(
        join.stats().entity_packets_received,
        host.stats().entity_packets_sent
    );
    assert_eq!(
        host.stats().entity_packets_received,
        join.stats().entity_packets_sent
    );

    // The far NPC never appears in either view: zero packets.
    let view = join.remote_entity_view();
    assert!(
        !view.contains(3),
        "far NPC must never reach the peer's view"
    );
    assert!(!host.remote_entity_view().contains(3));
    // The near NPC flows and its final view state is its
    // authoritative state: snapshot (tick 0) + acknowledged deltas
    // on top, all carrying the same (10, 0) position.
    assert!(view.contains(2));
    assert_eq!(
        view.get(2),
        Some(npc_snapshot(2, 10.0, 0.0, 0).as_slice()),
        "near NPC view state must equal its authoritative state"
    );
    // Boundary crossing delivered exactly one snapshot for entity 4,
    // whose state equals the authoritative state at the crossing
    // tick (10): position (10, 0), tick 10, id 4.
    let snaps4: Vec<&Vec<u8>> = view
        .snapshot_log
        .iter()
        .filter(|(id, _)| *id == 4)
        .map(|(_, state)| state)
        .collect();
    assert_eq!(
        snaps4.len(),
        1,
        "crosser must snapshot exactly once, on entry"
    );
    assert_eq!(
        snaps4[0],
        &npc_snapshot(4, 10.0, 0.0, 10),
        "entry snapshot must equal the authoritative state at tick 10"
    );
    assert_eq!(
        view.last_snapshot(4),
        Some(npc_snapshot(4, 10.0, 0.0, 10).as_slice())
    );
    // Exit delivered exactly one despawn, then silence: entity 4 is
    // gone from the view, and only one despawn arrived for it.
    assert!(!view.contains(4), "crosser must be gone after its despawn");
    assert_eq!(
        view.despawn_count(4),
        1,
        "exit must deliver exactly one despawn"
    );
    assert_eq!(view.despawn_log, vec![4]);
    assert_eq!(host.remote_entity_view().despawn_count(4), 1);
    // A player entity's view state tracks the authoritative sim:
    // its x/y (the delta prefix) equal the peer's own final sim
    // state for that player, and the snapshot tail is intact.
    let p0 = &join.rollback().sim().players[0];
    let state0 = view.get(0).expect("player 0 must be in view");
    assert_eq!(state0.len(), 17);
    assert_eq!(i32::from_le_bytes(state0[0..4].try_into().unwrap()), p0.x);
    assert_eq!(i32::from_le_bytes(state0[4..8].try_into().unwrap()), p0.y);
    // The view holds exactly the entities in range at the end:
    // players 0, 1 and near NPC 2.
    assert_eq!(view.ids(), vec![0, 1, 2]);
}

#[test]
fn live_filtering_rollback_convergence_with_delay() {
    let (host, join) = handshake_pair();
    let (host, join) = drive_pair(host, join, 120, 3, 0);

    // Rollback convergence end-to-end with filtering wired in:
    // the joiner rolled back on the host's late packets, yet every
    // per-tick checksum still matches.
    assert!(
        join.rollback_count() > 0,
        "joiner must have rolled back on the host's late packets"
    );
    assert_eq!(
        host.rollback().checksum_history(),
        join.rollback().checksum_history(),
        "per-tick checksums must match after rollback + resimulation with filtering ON"
    );
    assert!(!host.desynced());
    assert!(!join.desynced());
    assert!(host.rollback().all_remote_confirmed());
    assert!(join.rollback().all_remote_confirmed());

    // Inputs and checksums bypassed the filter while entities were
    // suppressed: they kept flowing on every tick (if an input had
    // been filtered, the checksums above could not match).
    assert!(host.stats().inputs_received > 0);
    assert!(join.stats().inputs_received > 0);
    assert!(host.stats().checksums_received > 0);
    assert!(join.stats().checksums_received > 0);
    assert!(!netcode::ReplicationChannel::Input.may_filter());
    assert!(!netcode::ReplicationChannel::Checksum.may_filter());
    assert!(netcode::ReplicationChannel::EntityUpdate.may_filter());

    // The far entity stayed suppressed for the whole run (120 ticks
    // for NPC 3 + 110 far ticks for crosser 4), the boundary
    // snapshot + single despawn still landed despite the delay, and
    // every entity packet sent arrived (settle flushed the tail).
    // Persistent entities also receive a 60-tick keyframe; ACK latency
    // intentionally withholds deltas while each snapshot is in flight.
    let bw = host.interest_bandwidth();
    assert_eq!(bw.suppressed_total, 230);
    assert!(bw.snapshots_sent >= 7, "four entries + three keyframes");
    assert_eq!(bw.despawns_sent, 1);
    assert!(bw.deltas_sent > 0);
    assert_eq!(
        host.stats().entity_packets_sent,
        bw.snapshots_sent + bw.deltas_sent + bw.despawns_sent
    );
    assert_eq!(
        join.stats().entity_packets_received,
        host.stats().entity_packets_sent
    );
    assert_eq!(join.stats().entity_packets_rejected, 0);
    let view = join.remote_entity_view();
    assert!(
        !view.contains(3),
        "far NPC must never reach the peer's view"
    );
    assert!(view.contains(2));
    assert!(!view.contains(4));
    assert_eq!(view.despawn_count(4), 1);
    assert_eq!(
        view.last_snapshot(4),
        Some(npc_snapshot(4, 10.0, 0.0, 10).as_slice()),
        "boundary snapshot must still be the authoritative tick-10 state"
    );
}

#[test]
fn protocol_version_mismatch_is_rejected_cleanly_and_session_carries_on() {
    let (mut host, mut join) = handshake_pair();
    // A v1 peer's datagram (pre-Entity-message): same bytes as a
    // v2 Hello except the version byte.
    let mut v1_hello = Message::Hello {
        token: String::new(),
    }
    .encode();
    v1_hello[4] = 1;
    assert_eq!(host.stats().version_mismatches, 0);
    let decoded_before = host.stats().messages_decoded;
    join.send_raw_datagram(&v1_hello);
    host.poll();
    assert_eq!(
        host.stats().version_mismatches,
        1,
        "the old-version datagram must be counted as a version mismatch"
    );
    assert_eq!(host.stats().messages_rejected, 1);
    assert_eq!(
        host.stats().messages_decoded,
        decoded_before,
        "a v1 datagram must never decode as a message"
    );
    assert!(
        host.is_connected(),
        "session must stay connected after a v1 datagram"
    );
    assert!(join.is_connected());
    assert!(!host.desynced());

    // The session carries on as if nothing happened: 30 ticks agree.
    let (host, join) = drive_pair(host, join, 30, 0, 0);
    assert_eq!(
        host.rollback().checksum_history(),
        join.rollback().checksum_history()
    );
    assert!(!host.desynced());
    assert!(!join.desynced());
    assert_eq!(
        host.stats().version_mismatches,
        1,
        "no further mismatches once the peer speaks v3"
    );
}

#[test]
fn garbage_entity_packets_are_rejected_without_panicking() {
    let (mut host, mut join) = handshake_pair();
    let rejected_before = host.stats().messages_rejected;
    let decoded_before = host.stats().messages_decoded;

    // (a) v3 header + Entity type, garbage packet payload inside.
    let mut garbage = vec![b'S', b'P', b'K', b'1', netcode::PROTOCOL_VERSION, 4];
    garbage.extend_from_slice(&[99u8, 0, 0, 0, 0, 0, 0, 0, 0]);
    join.send_raw_datagram(&garbage);
    // (b) A well-formed Entity message whose delta has no snapshot
    // behind it (unknown entity 99): decodes, but cannot apply.
    let unknown_delta = Message::Entity {
        packet: OutgoingPacket::Delta {
            entity_id: 99,
            sequence: 1,
            payload: vec![1, 2, 3],
        },
    }
    .encode();
    join.send_raw_datagram(&unknown_delta);
    // (c) A truncated Entity datagram.
    let full = Message::Entity {
        packet: OutgoingPacket::Despawn {
            entity_id: 1,
            sequence: 2,
        },
    }
    .encode();
    join.send_raw_datagram(&full[..full.len() - 1]);

    host.poll();
    assert_eq!(
        host.stats().messages_rejected,
        rejected_before + 2,
        "garbage + truncated entity datagrams must be rejected at decode"
    );
    assert_eq!(
        host.stats().messages_decoded,
        decoded_before + 1,
        "only the well-formed unknown-entity delta decodes"
    );
    assert_eq!(host.stats().entity_packets_received, 1);
    assert_eq!(
        host.stats().entity_packets_rejected,
        1,
        "the delta for an unknown entity must be counted, not applied"
    );
    assert!(
        !host.remote_entity_view().contains(99),
        "a rejected delta must not invent entity state"
    );
    assert!(
        host.is_connected(),
        "session must stay connected after garbage"
    );
    assert!(!host.desynced());

    // The session carries on: 30 ticks agree, entity traffic flows.
    let (host, join) = drive_pair(host, join, 30, 0, 0);
    assert_eq!(
        host.rollback().checksum_history(),
        join.rollback().checksum_history()
    );
    assert!(!host.desynced());
    assert!(!join.desynced());
    assert_eq!(
        host.stats().entity_packets_received,
        join.stats().entity_packets_sent + 1,
        "received live packets plus the 1 injected unknown-entity delta"
    );
    assert_eq!(
        host.stats().entity_packets_rejected,
        1,
        "no further rejections"
    );
}
