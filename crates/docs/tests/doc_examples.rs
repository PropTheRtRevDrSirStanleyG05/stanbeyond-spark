//! Integration proof: every doc example in the bundled docs runs
//! cleanly, and the counts are printed so a run can be checked by
//! eye (`cargo test -- --nocapture`).

use docs::run_doc_examples;

#[test]
fn all_bundled_doc_examples_execute_cleanly() {
    let results = run_doc_examples();
    let passed = results.iter().filter(|r| r.passed).count();
    let failed: Vec<_> = results.iter().filter(|r| !r.passed).collect();
    let lua = results.iter().filter(|r| r.language == "lua").count();
    let basic = results.iter().filter(|r| r.language == "basic").count();
    println!(
        "doc examples: {} total ({} lua, {} basic), {} passed, {} failed",
        results.len(),
        lua,
        basic,
        passed,
        failed.len()
    );
    for r in &failed {
        println!(
            "FAILED {}:{} [{}]: {}",
            r.page_id,
            r.line,
            r.language,
            r.error.as_deref().unwrap_or("?")
        );
    }
    assert!(
        results.len() >= 18,
        "only {} doc examples found — extraction is broken",
        results.len()
    );
    assert!(failed.is_empty(), "{} doc example(s) failed", failed.len());
}

#[test]
fn search_and_help_seams_answer_from_the_cli_side() {
    // What the chat and the script panel will call, exercised the
    // same way from outside the crate.
    let hits = docs::search_docs("how do I move the hero in a platformer");
    assert!(!hits.is_empty(), "search_docs returned nothing");
    assert_eq!(hits[0].page_id, "cookbook-platformer");
    let help = docs::help_for_api("move_object").expect("move_object help");
    assert_eq!(help.page_id, "lua-guide");
    assert!(docs::help_for_api("definitely_not_an_api").is_none());
}
