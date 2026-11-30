//! Item 56 proof: a two-player rollback session with interest
//! filtering ON still converges — per-tick checksums identical, no
//! desync — while the filter suppresses a far entity (zero bytes)
//! and snapshots entities on entry.
//!
//! The shape mirrors the core rollback test
//! (`rollback_correctness_wrong_prediction_resimulates_to_reference`)
//! but with the filter in the loop: every tick, after advancing,
//! each side builds its entity list from its own sim state (the two
//! players as entities, plus one far NPC) and runs it through an
//! [`InterestFilter`]. Inputs and checksums are queued directly on
//! the [`RollbackSession`] — they never pass through the filter —
//! which is exactly the rollback-safety rule: only unconfirmed/delta
//! entity updates may be filtered.

use netcode::interest::OutgoingPacket;
use netcode::{
    BandwidthStats, DeterministicSim, InterestFilter, PlayerInput, RollbackSession, RollbackSim,
    TrackedEntity, BUTTON_JUMP,
};

/// Same scripted inputs as the rollback core tests: player 1 is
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

/// Build the tick's entity list from a side's sim state:
/// * id 0 / 1 — the two players, at their live positions;
/// * id 2 — a far NPC, fixed at (500, 0): outside both players'
///   50 m interest radius for the whole run, so it must be
///   suppressed every tick (zero bytes for both players).
///
/// Delta = this tick's changed fields (8 bytes: x, y as i32 LE);
/// snapshot = the player's full 17-byte state encoding.
fn entities_for(sim: &DeterministicSim) -> Vec<TrackedEntity> {
    let mut out = Vec::with_capacity(3);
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
        out.push(TrackedEntity::new(
            i as u32,
            p.x as f64 / FP,
            p.y as f64 / FP,
            delta,
            snapshot,
        ));
    }
    // The far NPC: 4-byte delta, 4-byte snapshot, never in range.
    out.push(TrackedEntity::new(2, 500.0, 0.0, vec![2; 4], vec![2; 4]));
    out
}

/// The no-mispredict reference run: all inputs on time, no filter.
fn reference_run(ticks: u64) -> Vec<(u64, u64)> {
    let mut session = RollbackSession::new(DeterministicSim::new(), 0);
    for t in 0..ticks {
        session.queue_local_input(t, scripted(t, 0));
        session.queue_remote_input(t, scripted(t, 1));
    }
    for _ in 0..ticks {
        session.advance();
    }
    session.checksum_history()
}

#[test]
fn two_player_rollback_with_interest_filtering_converges() {
    let ticks = 120;
    let ref_checksums = reference_run(ticks);

    let mut session = RollbackSession::new(DeterministicSim::new(), 0);
    let mut filter = InterestFilter::with_default_config();
    let mut far_suppressed_every_tick = true;
    let mut saw_player_snapshot = false;
    let mut saw_player_delta = false;

    for t in 0..ticks {
        session.queue_local_input(t, scripted(t, 0));
        // Remote inputs arrive 5 ticks late, forcing rollbacks.
        if t >= 5 {
            session.queue_remote_input(t - 5, scripted(t - 5, 1));
        }
        session.advance();
        // Interest filtering runs AFTER the sim advances, on this
        // side's own state — for the local player's viewpoint.
        let entities = entities_for(session.sim());
        let pos = (
            session.sim().players[0].x as f64 / FP,
            session.sim().players[0].y as f64 / FP,
        );
        let out = filter.filter_tick(0, pos, &entities);
        // The far NPC (id 2) must never produce a packet.
        assert!(
            !out.packets.iter().any(|p| p.entity_id() == 2),
            "tick {t}: far NPC produced a packet — filtering leaked"
        );
        if out.suppressed != 1 {
            far_suppressed_every_tick = false;
        }
        for packet in &out.packets {
            match packet {
                OutgoingPacket::Snapshot {
                    entity_id,
                    sequence,
                    ..
                } if *entity_id < 2 => {
                    saw_player_snapshot = true;
                    assert!(filter.acknowledge_snapshot(0, *entity_id, *sequence));
                }
                OutgoingPacket::Delta { entity_id, .. } if *entity_id < 2 => {
                    saw_player_delta = true
                }
                _ => {}
            }
        }
    }
    // Drain the last 5 late inputs (the session must still converge).
    for t in (ticks - 5)..ticks {
        session.queue_remote_input(t, scripted(t, 1));
    }

    assert!(session.rollback_count() > 0, "late inputs must roll back");
    assert!(
        far_suppressed_every_tick,
        "far NPC must be suppressed on every tick"
    );
    assert!(saw_player_snapshot, "players must snapshot on entry");
    assert!(saw_player_delta, "players in range must flow as deltas");
    assert_eq!(
        session.checksum_history(),
        ref_checksums,
        "filtering ON must not change a single per-tick checksum"
    );
    assert_eq!(session.sim().checksum(), {
        let mut ref_sim = DeterministicSim::new();
        for t in 0..ticks {
            ref_sim.step(&[scripted(t, 0), scripted(t, 1)]);
        }
        ref_sim.checksum()
    });
    assert!(!session.desynced());

    // Bandwidth accounting for the run: the far NPC contributed 0
    // bytes, so the average is exactly the two players' traffic —
    // entry snapshots, a 60-tick keyframe, then acknowledged deltas.
    let stats: BandwidthStats = filter.bandwidth(0);
    assert_eq!(stats.ticks, ticks as u64);
    assert_eq!(
        stats.suppressed_total, ticks as u64,
        "one suppression per tick"
    );
    assert_eq!(stats.snapshots_sent, 4, "entry and 60-tick keyframes");
    assert_eq!(stats.deltas_sent, 2 * (ticks as u64 - 2));
    let expected_total = 4 * (17 + 17) + 2 * (ticks as u64 - 2) * (17 + 8);
    assert_eq!(stats.bytes_sent_total, expected_total);
    assert!(stats.bytes_per_tick_avg() > 0.0);
    assert!(
        stats.bytes_per_tick_avg() < 60.0,
        "avg must be near the delta rate, not the snapshot rate"
    );
    assert_eq!(stats.peak_bytes_per_tick, 2 * (17 + 17));
}

#[test]
fn both_sides_filtering_agree_with_each_other() {
    // Two sessions (one per player slot), each filtering for its own
    // viewpoint, with late inputs on both sides. Both must end with
    // identical checksum histories — the filter is a pure function
    // of each side's own state, and the states converge.
    let ticks = 90;
    let ref_checksums = reference_run(ticks);

    let mut results = Vec::new();
    for local in [0usize, 1usize] {
        let mut session = RollbackSession::new(DeterministicSim::new(), local);
        let mut filter = InterestFilter::with_default_config();
        for t in 0..ticks {
            session.queue_local_input(t, scripted(t, local));
            if t >= 5 {
                session.queue_remote_input(t - 5, scripted(t - 5, 1 - local));
            }
            session.advance();
            let entities = entities_for(session.sim());
            let player = &session.sim().players[local];
            let pos = (player.x as f64 / FP, player.y as f64 / FP);
            let out = filter.filter_tick(local, pos, &entities);
            assert!(
                !out.packets.iter().any(|p| p.entity_id() == 2),
                "slot {local} tick {t}: far NPC leaked through the filter"
            );
            for packet in &out.packets {
                if let OutgoingPacket::Snapshot {
                    entity_id,
                    sequence,
                    ..
                } = packet
                {
                    assert!(filter.acknowledge_snapshot(local, *entity_id, *sequence));
                }
            }
        }
        for t in (ticks - 5)..ticks {
            session.queue_remote_input(t, scripted(t, 1 - local));
        }
        assert!(
            session.rollback_count() > 0,
            "slot {local} must have rolled back"
        );
        assert!(!session.desynced(), "slot {local} must not desync");
        assert_eq!(
            session.checksum_history(),
            ref_checksums,
            "slot {local} checksums must match the reference run"
        );
        results.push(filter.bandwidth(local));
    }
    // Both sides sent the same amount of entity traffic (symmetric
    // scene, same filter): identical bandwidth totals.
    assert_eq!(
        results[0].bytes_sent_total, results[1].bytes_sent_total,
        "both sides must account the same filtered traffic"
    );
    assert_eq!(results[0].snapshots_sent, results[1].snapshots_sent);
}
