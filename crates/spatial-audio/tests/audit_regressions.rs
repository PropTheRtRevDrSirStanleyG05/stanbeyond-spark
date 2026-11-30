use spatial_audio::{Listener, SoundSource};

#[test]
fn distance_to_sanitizes_non_finite_positions_consistently_with_source_mix() {
    let listener = Listener::default();
    let source = SoundSource::new("invalid", [f32::NAN, f32::INFINITY, 3.0]);

    // source_mix treats non-finite position components as zero; the public
    // distance helper should not leak a NaN or infinity for the same input.
    let distance = source.distance_to(&listener);
    assert!(distance.is_finite(), "distance was {distance}");
    assert_eq!(distance, 3.0);
}
