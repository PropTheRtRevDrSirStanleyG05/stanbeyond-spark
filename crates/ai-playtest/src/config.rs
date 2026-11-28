//! The single gating config for the AI-assist features (items 11–12).
//!
//! TWO gates, both default OFF (Stanley 2026-11-27, binding — ALL AI is
//! optional): (1) `ai_enabled`, the general AI master switch, AND
//! (2) the per-feature flag (`playtest_enabled` for item 11,
//! `balance_enabled` for item 12). Every entry point checks BOTH, in
//! that order, FIRST — before any driver call, interpreter call, or
//! network traffic. Either gate off means: no BYOK client is
//! constructed, no MCP play session starts, no network call happens.
//! The editor / chat shell must wire two checkboxes per feature (see
//! the crate READMEs for the seam).

use serde::{Deserialize, Serialize};

/// Master + per-feature opt-in for the AI assist features.
///
/// TWO gates (Stanley 2026-11-27, binding — ALL AI is optional):
/// * `ai_enabled` — gate 1, the general AI master switch. OFF by
///   default. When `false`, every AI feature refuses immediately,
///   whatever the per-feature flags say.
/// * `playtest_enabled` — gate 2 for item 11 (AI playtester).
///   OFF by default. On its own it enables nothing: gate 1 must
///   also be on.
/// * `balance_enabled` — gate 2 for item 12 (AI difficulty
///   balancing). OFF by default; same rule. Read by `ai-balance`.
/// * `stall_ticks` — consecutive ticks with no forward progress before a
///   stall is recorded (default 180 = 3 s at the 1/60 s fixed timestep).
/// * `stall_epsilon` — how far (world units) the player must move per
///   tick to count as progress (default 0.05).
/// * `max_ticks` — cap on one playtest session (default 3600 = 60 s).
/// * `move_step` — world units the deterministic policy moves the player
///   per tick toward the objective (default 0.5).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AiAssist {
    pub ai_enabled: bool,
    pub playtest_enabled: bool,
    pub balance_enabled: bool,
    pub stall_ticks: u64,
    pub stall_epsilon: f32,
    pub max_ticks: u64,
    pub move_step: f32,
}

impl Default for AiAssist {
    fn default() -> Self {
        Self {
            ai_enabled: false,
            playtest_enabled: false,
            balance_enabled: false,
            stall_ticks: 180,
            stall_epsilon: 0.05,
            max_ticks: 3600,
            move_step: 0.5,
        }
    }
}

impl AiAssist {
    /// True only when gate 1 (general AI) AND gate 2 (playtester)
    /// are both on. The runner and the MCP tool check this first.
    pub fn playtest_on(&self) -> bool {
        self.ai_enabled && self.playtest_enabled
    }

    /// True only when gate 1 (general AI) AND gate 2 (balancer) are
    /// both on. The `ai-balance` session and its MCP tools check
    /// this first.
    pub fn balance_on(&self) -> bool {
        self.ai_enabled && self.balance_enabled
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_fully_off() {
        let cfg = AiAssist::default();
        assert!(!cfg.ai_enabled);
        assert!(!cfg.playtest_enabled);
        assert!(!cfg.balance_enabled);
        assert!(!cfg.playtest_on());
        assert!(!cfg.balance_on());
        assert_eq!(cfg.stall_ticks, 180);
        assert_eq!(cfg.max_ticks, 3600);
    }

    #[test]
    fn serde_default_from_empty_object_is_off() {
        // An old / hand-written config file with no keys must NOT
        // silently opt the user in.
        let cfg: AiAssist = serde_json::from_str("{}").unwrap();
        assert!(!cfg.ai_enabled);
        assert!(!cfg.playtest_enabled);
        assert!(!cfg.balance_enabled);
    }

    #[test]
    fn master_off_overrides_sub_flags() {
        let cfg = AiAssist {
            ai_enabled: false,
            playtest_enabled: true,
            balance_enabled: true,
            ..AiAssist::default()
        };
        assert!(!cfg.playtest_on());
        assert!(!cfg.balance_on());
    }

    #[test]
    fn both_on_means_on() {
        let cfg = AiAssist {
            ai_enabled: true,
            playtest_enabled: true,
            ..AiAssist::default()
        };
        assert!(cfg.playtest_on());
        assert!(!cfg.balance_on());
    }

    #[test]
    fn round_trips_through_json() {
        let cfg = AiAssist {
            ai_enabled: true,
            playtest_enabled: true,
            stall_ticks: 60,
            ..AiAssist::default()
        };
        let back: AiAssist =
            serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
        assert!(back.playtest_on());
        assert_eq!(back.stall_ticks, 60);
    }
}
