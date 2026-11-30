use viewport_tools::LayerSet;

#[test]
fn deserialization_rejects_duplicate_layer_ids() {
    let json = r#"{"layers":[{"id":"same","name":"first"},{"id":"same","name":"second"}],"object_layer":{}}"#;
    assert!(
        serde_json::from_str::<LayerSet>(json).is_err(),
        "duplicate layer IDs must not bypass add_layer invariant"
    );
}
