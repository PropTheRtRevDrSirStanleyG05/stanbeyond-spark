#[cfg(unix)]
#[test]
fn zip_output_hardlink_to_bundle_file_does_not_truncate_input() {
    use share::create_zip;
    let root = std::env::temp_dir().join(format!("share-audit-hardlink-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let bundle = root.join("bundle");
    std::fs::create_dir_all(&bundle).unwrap();
    let original = bundle.join("asset.txt");
    std::fs::write(&original, b"asset contents").unwrap();
    let archive = root.join("alias.zip");
    std::fs::hard_link(&original, &archive).unwrap();

    let error = create_zip(&bundle, &archive).unwrap_err();
    assert!(error.to_string().contains("aliases bundle file"));
    assert_eq!(std::fs::read(&original).unwrap(), b"asset contents");
    assert_eq!(std::fs::read(&archive).unwrap(), b"asset contents");
    let _ = std::fs::remove_dir_all(&root);
}
