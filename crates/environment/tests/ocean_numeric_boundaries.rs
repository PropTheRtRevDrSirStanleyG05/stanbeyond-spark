use environment::{ocean_height_at, OceanParams};

#[test]
fn ocean_height_stays_finite_for_finite_extreme_coordinates() {
    let height = ocean_height_at(f32::MAX, f32::MAX, f32::MAX, OceanParams::default());
    assert!(height.is_finite(), "finite inputs produced {height}");
    assert!(height.abs() <= OceanParams::default().max_height());
}
