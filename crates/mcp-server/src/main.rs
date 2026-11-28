//! `stanbeyond-mcp` — STANBEYOND Spark MCP server binary.
//!
//! Usage:
//!   stanbeyond-mcp                 serve JSON-RPC 2.0 over stdio (default)
//!   stanbeyond-mcp --stdio        same as default
//!   stanbeyond-mcp --http [ADDR]  serve POST /mcp on localhost HTTP
//!                                 (default ADDR 127.0.0.1:8765)
//!   stanbeyond-mcp --help         print this help

use mcp_server::{serve_http_on, serve_stdio, EngineState, DEFAULT_HTTP_ADDR};

fn usage() -> ! {
    eprintln!("stanbeyond-mcp — STANBEYOND Spark MCP server (v0.1)");
    eprintln!();
    eprintln!("Usage:");
    eprintln!("  stanbeyond-mcp                 JSON-RPC 2.0 over stdio (default)");
    eprintln!("  stanbeyond-mcp --stdio        same as default");
    eprintln!("  stanbeyond-mcp --http [ADDR]  localhost HTTP, POST /mcp");
    eprintln!("                                 (default ADDR {DEFAULT_HTTP_ADDR})");
    eprintln!("  stanbeyond-mcp --help         print this help");
    std::process::exit(0);
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let state = EngineState::new_shared();

    match args.get(1).map(|s| s.as_str()) {
        None | Some("--stdio") => serve_stdio(&state),
        Some("--help") | Some("-h") => usage(),
        Some("--http") => {
            let addr = args
                .get(2)
                .filter(|a| !a.starts_with('-'))
                .cloned()
                .unwrap_or_else(|| DEFAULT_HTTP_ADDR.to_string());
            eprintln!("stanbeyond-mcp: listening on http://{addr}/mcp");
            if let Err(e) = serve_http_on(&state, &addr) {
                eprintln!("stanbeyond-mcp: HTTP server failed: {e}");
                std::process::exit(1);
            }
        }
        Some(other) => {
            eprintln!("stanbeyond-mcp: unknown argument: {other}");
            usage();
        }
    }
}
