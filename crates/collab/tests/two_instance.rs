//! The two-instance proof (item 18's proof bar, required not optional).
//!
//! Two real sessions — two `CollabSession`s, each with its own UDP
//! socket bound to a different loopback port and its own
//! `CollabDoc` (project) — exchange real ops over UDP. The tests
//! assert:
//!
//! 1. Edits made on one side appear on the other (both directions).
//! 2. Concurrent edits to *different* fields both survive.
//! 3. Concurrent edits to the *same* field converge to one value
//!    deterministically on both sides (equal project checksums,
//!    loser kept in the op log).
//! 4. Presence flows (each side sees the other's name + selection).
//!
//! Run: `cargo test -p collab --test two_instance`.
//!
//! What this proves: two editor/project states on one machine, real
//! UDP loopback, op sync + conflict convergence. What it does NOT
//! prove (needs two real machines): LAN latency/jitter/loss, NAT,
//! internet play, two-machine determinism — see the crate README.

use collab::op::OpKind;
use collab::{CollabDoc, CollabSession, OpOutcome};
use engine_core::{EventRow, GameObject, Project, Vec3};
use serde_json::json;
use std::time::Duration;

/// One side of the proof pair.
struct Pair {
    host: CollabSession,
    join: CollabSession,
}

impl Pair {
    /// Fresh pair: host owns the example project, joiner owns an
    /// empty project of its own. Fixed peer ids ("alice"/"bob") so
    /// the (lamport, origin) tie-break is readable in assertions.
    fn new() -> Pair {
        let host =
            CollabSession::host(CollabDoc::example("alice"), "Alice", "127.0.0.1:0").unwrap();
        let host_addr = host.local_addr().unwrap();
        let join = CollabSession::join(
            CollabDoc::new(Project::new("My Own Game"), "bob"),
            "Bob",
            host_addr,
        )
        .unwrap();
        Pair { host, join }
    }

    /// Handshake + snapshot offer + accept, so ops flow both ways.
    fn connect(&mut self) {
        for _ in 0..2000 {
            let hc = self.host.pump_handshake();
            let jc = self.join.pump_handshake();
            if hc && jc {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(self.host.is_connected(), "host never connected");
        assert!(self.join.is_connected(), "joiner never connected");
        self.pump_both(Duration::from_millis(200));
        assert!(
            self.join.pending_join().is_some(),
            "joiner never received the snapshot offer"
        );
        self.join.accept_join().unwrap();
        assert!(self.join.is_peer_ready(), "joiner not ready after accept");
        self.pump_both(Duration::from_millis(200));
        assert!(self.host.is_peer_ready(), "host never saw Joined");
    }

    /// Pump both sessions for `duration`.
    fn pump_both(&mut self, duration: Duration) {
        let deadline = std::time::Instant::now() + duration;
        loop {
            self.host.pump();
            self.join.pump();
            if std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Both projects must be identical (checksum + full JSON).
    fn assert_converged(&self) {
        assert_eq!(
            self.host.doc().project_checksum(),
            self.join.doc().project_checksum(),
            "project checksums differ — peers diverged"
        );
        assert_eq!(
            serde_json::to_string(self.host.doc().project()).unwrap(),
            serde_json::to_string(self.join.doc().project()).unwrap(),
            "project JSON differs — peers diverged"
        );
    }
}

#[test]
fn edits_on_each_side_appear_on_the_other() {
    let mut pair = Pair::new();
    pair.connect();

    // Host creates an object and moves the coin.
    pair.host
        .send_op(OpKind::CreateObject {
            object: GameObject::sprite_2d("obj-hero", "Hero", "sprites/hero.png"),
        })
        .unwrap();
    pair.host
        .send_op(OpKind::MoveObject {
            id: "obj-coin".to_string(),
            position: Vec3::new(5.0, 1.0, 0.0),
        })
        .unwrap();
    // Joiner renames the tree and adds an event row.
    pair.join
        .send_op(OpKind::SetProperty {
            id: "obj-tree".to_string(),
            field: "name".to_string(),
            value: json!("Mighty Oak"),
        })
        .unwrap();
    pair.join
        .send_op(OpKind::AddEventRow {
            row: EventRow::new("on_start", "always", "play_sound"),
        })
        .unwrap();
    pair.pump_both(Duration::from_millis(500));
    pair.assert_converged();

    let host_scene = pair.host.doc().scene();
    assert!(host_scene.objects.iter().any(|o| o.id == "obj-hero"));
    let coin = host_scene
        .objects
        .iter()
        .find(|o| o.id == "obj-coin")
        .unwrap();
    assert_eq!(coin.position.x, 5.0);
    let tree = host_scene
        .objects
        .iter()
        .find(|o| o.id == "obj-tree")
        .unwrap();
    assert_eq!(tree.name, "Mighty Oak");
    assert_eq!(host_scene.events.len(), 2);
    assert_eq!(pair.join.stats().ops_applied, 2, "joiner applied host ops");
    assert_eq!(pair.host.stats().ops_applied, 2, "host applied joiner ops");
}

#[test]
fn concurrent_different_field_edits_both_survive() {
    let mut pair = Pair::new();
    pair.connect();

    // Same object, same moment (both stamp lamport 1 — neither has
    // made an op yet), different fields: name vs position.
    pair.host
        .send_op(OpKind::SetProperty {
            id: "obj-coin".to_string(),
            field: "name".to_string(),
            value: json!("Gold Coin"),
        })
        .unwrap();
    pair.join
        .send_op(OpKind::MoveObject {
            id: "obj-coin".to_string(),
            position: Vec3::new(8.0, 2.0, 0.0),
        })
        .unwrap();
    pair.pump_both(Duration::from_millis(500));
    pair.assert_converged();

    for doc in [pair.host.doc(), pair.join.doc()] {
        let coin = doc
            .scene()
            .objects
            .iter()
            .find(|o| o.id == "obj-coin")
            .unwrap();
        assert_eq!(coin.name, "Gold Coin", "name edit survived");
        assert_eq!(coin.position.x, 8.0, "move edit survived");
    }
    // No superseded ops anywhere: different fields never conflict.
    assert!(
        !pair
            .host
            .doc()
            .op_log()
            .iter()
            .any(|e| e.outcome == OpOutcome::Superseded),
        "different-field edits must not supersede each other"
    );
}

#[test]
fn concurrent_same_field_edits_converge_deterministically() {
    let mut pair = Pair::new();
    pair.connect();

    // Same object, same field, same lamport (1): the (lamport,
    // origin) tie-break picks "bob" over "alice" on BOTH sides.
    pair.host
        .send_op(OpKind::SetProperty {
            id: "obj-coin".to_string(),
            field: "name".to_string(),
            value: json!("Alice Name"),
        })
        .unwrap();
    pair.join
        .send_op(OpKind::SetProperty {
            id: "obj-coin".to_string(),
            field: "name".to_string(),
            value: json!("Bob Name"),
        })
        .unwrap();
    pair.pump_both(Duration::from_millis(500));
    pair.assert_converged();

    for doc in [pair.host.doc(), pair.join.doc()] {
        let coin = doc
            .scene()
            .objects
            .iter()
            .find(|o| o.id == "obj-coin")
            .unwrap();
        assert_eq!(
            coin.name, "Bob Name",
            "tie-break winner must win everywhere"
        );
    }
    // The losing op is in the winner's log, with its value —
    // nothing silently lost. (The host applied Bob's winning op;
    // the joiner is the side that saw Alice's losing op arrive
    // after its own edit and superseded it.)
    let loser = pair
        .join
        .doc()
        .op_log()
        .iter()
        .find(|e| e.outcome == OpOutcome::Superseded)
        .expect("joiner must have logged the superseded op");
    assert_eq!(loser.op.origin, "alice");
    // And the exchange is symmetric: run the same edits with the
    // roles' send order swapped and the result must be identical.
    let mut pair2 = Pair::new();
    pair2.connect();
    pair2
        .join
        .send_op(OpKind::SetProperty {
            id: "obj-coin".to_string(),
            field: "name".to_string(),
            value: json!("Bob Name"),
        })
        .unwrap();
    pair2
        .host
        .send_op(OpKind::SetProperty {
            id: "obj-coin".to_string(),
            field: "name".to_string(),
            value: json!("Alice Name"),
        })
        .unwrap();
    pair2.pump_both(Duration::from_millis(500));
    pair2.assert_converged();
    assert_eq!(
        pair.host.doc().project_checksum(),
        pair2.host.doc().project_checksum(),
        "send order must not change the converged result"
    );
}

#[test]
fn presence_is_visible_on_both_sides() {
    let mut pair = Pair::new();
    pair.connect();

    pair.host.send_presence(Some("obj-coin".to_string()));
    pair.join.send_presence(Some("obj-tree".to_string()));
    pair.pump_both(Duration::from_millis(300));

    let host_peers = pair.host.presence().peers();
    assert_eq!(host_peers.len(), 1);
    assert_eq!(host_peers[0].name, "Bob");
    assert_eq!(host_peers[0].selected_object.as_deref(), Some("obj-tree"));
    let join_peers = pair.join.presence().peers();
    assert_eq!(join_peers.len(), 1);
    assert_eq!(join_peers[0].name, "Alice");
    assert_eq!(join_peers[0].selected_object.as_deref(), Some("obj-coin"));
}

#[test]
fn dropped_op_is_retransmitted_and_delivered_exactly_once() {
    let mut pair = Pair::new();
    pair.connect();

    // Drop the next op the host sends (loss simulation): ack/retry
    // must still deliver it, exactly once.
    pair.host.set_test_drop_next_ops(1);
    pair.host
        .send_op(OpKind::MoveObject {
            id: "obj-coin".to_string(),
            position: Vec3::new(12.0, 1.0, 0.0),
        })
        .unwrap();
    pair.pump_both(Duration::from_millis(800));
    pair.assert_converged();

    let coin = pair
        .join
        .doc()
        .scene()
        .objects
        .iter()
        .find(|o| o.id == "obj-coin")
        .unwrap();
    assert_eq!(coin.position.x, 12.0, "dropped op must still land");
    assert_eq!(pair.join.stats().ops_applied, 1, "op applies exactly once");
    assert!(
        pair.host.stats().ops_retried >= 1,
        "a retry must have been sent"
    );
    assert_eq!(pair.host.stats().ops_acked, 1);
    assert_eq!(pair.host.stats().ops_unacked, 0);
}

#[test]
fn multi_scene_edits_route_to_the_addressed_scene() {
    // Host project gains a second scene before the joiner connects,
    // so the snapshot carries both scenes.
    let mut host_doc = CollabDoc::example("alice");
    let mut second = engine_core::Scene {
        name: "Level 2".to_string(),
        objects: vec![
            GameObject::sprite_2d("obj-coin", "Coin 2", "sprites/coin.png"),
            GameObject::sprite_2d("obj-gem", "Gem", "sprites/gem.png"),
        ],
        events: vec![],
        active_camera_id: None,
        background: [0.0, 0.0, 0.0],
        lighting_quality: engine_core::QualityMode::Auto,
        frame_gen: engine_core::FrameGenMode::Auto,
        respawn_point: None,
    };
    second.objects[0].position = Vec3::new(10.0, 0.0, 0.0);
    host_doc.add_scene(second);

    let mut host = CollabSession::host(host_doc, "Alice", "127.0.0.1:0").unwrap();
    let host_addr = host.local_addr().unwrap();
    let mut join = CollabSession::join(
        CollabDoc::new(Project::new("My Own Game"), "bob"),
        "Bob",
        host_addr,
    )
    .unwrap();
    let mut pair = Pair { host, join };
    pair.connect();
    assert_eq!(
        pair.join.doc().scene_count(),
        2,
        "snapshot covers both scenes"
    );

    // Host moves the scene-1 coin; joiner renames the scene-1 gem.
    // Scene 0 must be untouched on both sides.
    pair.host
        .send_op_in_scene(
            OpKind::MoveObject {
                id: "obj-coin".to_string(),
                position: Vec3::new(11.0, 2.0, 0.0),
            },
            1,
        )
        .unwrap();
    pair.join
        .send_op_in_scene(
            OpKind::SetProperty {
                id: "obj-gem".to_string(),
                field: "name".to_string(),
                value: json!("Ruby"),
            },
            1,
        )
        .unwrap();
    pair.pump_both(Duration::from_millis(500));
    pair.assert_converged();

    for doc in [pair.host.doc(), pair.join.doc()] {
        let coin1 = doc
            .scene_at(1)
            .unwrap()
            .objects
            .iter()
            .find(|o| o.id == "obj-coin")
            .unwrap();
        assert_eq!(coin1.position.x, 11.0);
        let gem = doc
            .scene_at(1)
            .unwrap()
            .objects
            .iter()
            .find(|o| o.id == "obj-gem")
            .unwrap();
        assert_eq!(gem.name, "Ruby");
        // Same id, other scene: the scene-0 coin never moved.
        let coin0 = doc
            .scene()
            .objects
            .iter()
            .find(|o| o.id == "obj-coin")
            .unwrap();
        assert_eq!(coin0.position.x, 2.0);
        assert_eq!(coin0.name, "Coin");
    }
}
