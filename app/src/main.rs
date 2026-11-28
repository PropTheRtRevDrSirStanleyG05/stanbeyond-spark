// STANBEYOND Spark v0.1 — app entry point.
// All wiring lives in the library (src/lib.rs) so it is unit-
// testable: this binary only forwards its arguments and exits
// with the runner's code.
fn main() {
    let args: Vec<String> = std::env::args().collect();
    std::process::exit(stanbeyond_engine::run(&args));
}
