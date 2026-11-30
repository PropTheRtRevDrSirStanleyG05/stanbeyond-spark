use asset_streaming::{page_priority, TexturePage};

#[test]
fn nan_coverage_does_not_produce_nan_priority() {
    let mut page = TexturePage::new(0, 0);
    page.visible = true;
    page.screen_coverage = f32::NAN;
    assert_eq!(page_priority(&page), 1.0);
}
