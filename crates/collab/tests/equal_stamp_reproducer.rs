use collab::op::{Op, OpKind};
use collab::{CollabDoc, OpOutcome};
use serde_json::json;

fn rename(seq: u64, name: &str) -> Op {
    Op {
        seq,
        lamport: 7,
        origin: "peer-a".to_string(),
        scene: 0,
        kind: OpKind::SetProperty {
            id: "obj-coin".to_string(),
            field: "name".to_string(),
            value: json!(name),
        },
    }
}

#[test]
fn same_origin_equal_lamport_updates_converge_independent_of_arrival_order() {
    let first = rename(1, "first");
    let second = rename(2, "second");
    let mut left = CollabDoc::example("left");
    let mut right = CollabDoc::example("right");

    assert_eq!(left.receive_op(first.clone()), OpOutcome::Applied);
    assert_eq!(left.receive_op(second.clone()), OpOutcome::Applied);
    assert_eq!(right.receive_op(second), OpOutcome::Applied);
    assert_eq!(right.receive_op(first), OpOutcome::Superseded);

    assert_eq!(left.project_checksum(), right.project_checksum());
}
