//! MCP tool definitions for the netcode crate (a note, not a wiring).
//!
//! The standalone `mcp-server` crate does not depend on `netcode` in
//! v0.1, and this crate does not depend on `mcp-server` — wiring the
//! tools into the server is shell/coordinator work, and forcing the
//! dependency either way would couple the network session's lifetime
//! to the MCP server's. What ships here is the contract the server
//! should implement: tool names, descriptions, and input schemas, as
//! plain data the server (or the editor chat, which routes MCP tools)
//! can adopt verbatim. The editor-chat path is the expected one: the
//! user asks in chat ("host a multiplayer session"), the chat calls
//! these tools, the shell owns the live [`NetSession`](crate::session::NetSession).
//!
//! Safety note for the future wiring: `host_netcode_session` and
//! `join_netcode_session` open a UDP socket and start a simulation.
//! Like the other destructive/session-creating MCP tools they need
//! the explicit confirmation gate the MCP server already applies to
//! destructive actions — never auto-run from a chat suggestion.

/// One MCP tool definition: name, human description, and the JSON
/// Schema (as a string) for its input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpToolDef {
    pub name: &'static str,
    pub description: &'static str,
    pub input_schema_json: &'static str,
}

/// The four netcode tools, as the MCP server should list them.
pub fn netcode_tools() -> Vec<McpToolDef> {
    vec![
        McpToolDef {
            name: "host_netcode_session",
            description: "Host a 2-player rollback-multiplayer session on this machine (you are player 0). Opens a UDP port and waits for a joiner. Requires explicit user confirmation.",
            input_schema_json: r#"{"type":"object","properties":{"port":{"type":"integer","description":"UDP port to bind, e.g. 7777","default":7777}},"required":[]}"#,
        },
        McpToolDef {
            name: "join_netcode_session",
            description: "Join a 2-player rollback-multiplayer session at host:port (you are player 1). Requires explicit user confirmation.",
            input_schema_json: r#"{"type":"object","properties":{"address":{"type":"string","description":"Host address as host:port, e.g. 127.0.0.1:7777"}},"required":["address"]}"#,
        },
        McpToolDef {
            name: "netcode_status",
            description: "Report the live multiplayer session: connected, current tick, rollback count, resimulated ticks, desync state, packets sent/received.",
            input_schema_json: r#"{"type":"object","properties":{},"required":[]}"#,
        },
        McpToolDef {
            name: "stop_netcode_session",
            description: "Stop the live multiplayer session and close its UDP socket.",
            input_schema_json: r#"{"type":"object","properties":{},"required":[]}"#,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_defs_are_well_formed() {
        let tools = netcode_tools();
        assert_eq!(tools.len(), 4);
        let names: Vec<&str> = tools.iter().map(|t| t.name).collect();
        assert_eq!(
            names,
            [
                "host_netcode_session",
                "join_netcode_session",
                "netcode_status",
                "stop_netcode_session"
            ]
        );
        for tool in &tools {
            assert!(!tool.description.is_empty());
            // The schema must at least be a JSON object with a type.
            assert!(tool.input_schema_json.contains("\"type\":\"object\""));
            assert!(tool.input_schema_json.contains("\"properties\""));
        }
        // The join tool requires its address; the others require nothing.
        assert!(tools[1]
            .input_schema_json
            .contains("\"required\":[\"address\"]"));
        assert!(tools[2].input_schema_json.contains("\"required\":[]"));
    }
}
