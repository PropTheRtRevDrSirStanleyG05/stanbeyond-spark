use navmesh::{NavMesh, NavmeshBuilder, Rect};

#[test]
fn rejects_serialized_centroid_that_disagrees_with_triangle_vertices() {
    let mesh = NavmeshBuilder::new(Rect::new(0.0, 0.0, 2.0, 2.0))
        .build()
        .unwrap();
    let mut value = serde_json::to_value(mesh).unwrap();
    value["triangles"][0]["centroid"]["x"] = serde_json::json!(1.0e20);
    let decoded = serde_json::from_value::<NavMesh>(value);
    assert!(
        decoded.is_err(),
        "corrupt derived centroid must be rejected"
    );
}
