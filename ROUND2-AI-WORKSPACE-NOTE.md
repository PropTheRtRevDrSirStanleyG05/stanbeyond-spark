# ROUND 2 — AI items 11–12: workspace-membership note

The coordinator owns the workspace root `Cargo.toml` — do NOT edit it
from this worker. Add the two new crates to the `members` list:

```toml
[workspace]
members = [
    "crates/engine-core",
    "crates/input",
    "crates/physics",
    "crates/renderer",
    "crates/scripting",
    "crates/editor",
    "crates/byok",
    "crates/mcp-server",
    "crates/glb-tab",
    "crates/importers",
    "crates/ai-playtest",
    "crates/ai-balance",
    "app",
]
```

New crates (both created by the round-2 AI worker, 2026-11-27):

- `crates/ai-playtest/` — item 11, AI playtester. Deps: engine-core,
  mcp-server, byok, serde, serde_json, thiserror, tokio.
- `crates/ai-balance/` — item 12, AI difficulty balancing. Deps:
  engine-core, mcp-server, ai-playtest, serde, serde_json, thiserror.

Gating (binding, Stanley 2026-11-27 — ALL AI is optional): both crates
share `AiAssist` (`ai-playtest` crate) with TWO gates, both default
OFF — gate 1 `ai_enabled` (general AI master switch) and gate 2
`playtest_enabled` / `balance_enabled` (per-feature). Every entry
point checks both first; the MCP tools (`run_ai_playtest`,
`run_ai_balance`, `apply_balance_suggestion`) refuse with a clear
"disabled — enable AI, then enable this feature" error when either
gate is off. See the per-crate READMEs for the editor/chat toggle seam.
