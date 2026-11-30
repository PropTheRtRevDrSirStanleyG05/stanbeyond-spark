use controllers::{step, BodyState, ControllerInput, ControllerKind};

#[test]
fn top_down_infinite_axis_does_not_poison_output() {
    let output = step(
        ControllerKind::TopDown,
        ControllerKind::TopDown.default_params(),
        ControllerInput {
            move_x: f32::INFINITY,
            move_y: 1.0,
            ..Default::default()
        },
        BodyState::at_rest(1.0),
        1.0 / 60.0,
    );
    assert!(output.velocity.x.is_finite() && output.velocity.y.is_finite());
}
