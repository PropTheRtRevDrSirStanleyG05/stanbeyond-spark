use asset_library::{AssetEntry, AssetKind, AssetSource, DownloadKind};

fn entry(url: &str) -> AssetEntry {
    AssetEntry {
        id: "test-model".into(),
        name: "Test model".into(),
        source: AssetSource::PolyPizza,
        source_url: "https://example.test/model".into(),
        download_url: url.into(),
        download_kind: DownloadKind::DirectFile,
        kind: AssetKind::Model,
        licence: "CC0".into(),
        licence_url: "https://creativecommons.org/publicdomain/zero/1.0/".into(),
        tags: vec![],
        description: "test".into(),
    }
}

#[test]
fn direct_url_extension_ignores_query_string() {
    let asset = entry("https://example.test/model.glb?download=1");
    assert_eq!(asset.file_extension(), Some("glb"));
}
