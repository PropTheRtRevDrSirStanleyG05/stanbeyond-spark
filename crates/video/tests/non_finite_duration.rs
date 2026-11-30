use video::VideoAsset;

#[test]
fn duration_builder_normalizes_non_finite_values_and_preserves_json_round_trip() {
    let asset = VideoAsset::new("clip", "clip.mp4")
        .unwrap()
        .with_duration(f32::INFINITY);
    assert_eq!(asset.duration_secs, 0.0);
    let json = serde_json::to_string(&asset).unwrap();
    let decoded: VideoAsset = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, asset);
}
