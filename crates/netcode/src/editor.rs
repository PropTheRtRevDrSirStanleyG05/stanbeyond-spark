//! Minimal editor hook: framework-free multiplayer panel state.
//!
//! This is the state the editor's multiplayer panel renders — a
//! dropdown for the mode (Off / Host / Join), a text field for the
//! join address, a port field, Start/Stop buttons, and a status line.
//! It owns no socket and no sim: `start_host` / `start_join` validate
//! the fields and record the intent; the shell (or the app wiring)
//! constructs the real [`NetSession`](crate::session::NetSession)
//! from the validated values and reports back through
//! [`set_live_status`](NetcodePanelState::set_live_status).
//!
//! Deliberately kept out of the editor crate in this pass so the
//! netcode crate stays self-contained and the GPUI shell cannot break
//! on it: the shell adopts this struct when it wires the panel (see
//! the README's "Editor wiring" section for the snippet). No node
//! graph anywhere — dropdowns and text fields only, per the engine
//! rules.

/// The panel's mode dropdown value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NetcodeMode {
    /// Multiplayer off (default).
    #[default]
    Off,
    /// Host a session on this machine (player 0).
    Host,
    /// Join a session at `join_address` (player 1).
    Join,
}

/// Framework-free state for the editor's multiplayer panel.
#[derive(Debug, Clone)]
pub struct NetcodePanelState {
    pub mode: NetcodeMode,
    /// Port the host binds (default 7777).
    pub host_port: u16,
    /// Address the joiner connects to, e.g. `"127.0.0.1:7777"`.
    pub join_address: String,
    /// Last validation / lifecycle message for the status line.
    pub status: String,
    /// True once the shell reports a live session behind this panel.
    pub live: bool,
    /// Last known live-session facts, for the status line
    /// (tick, rollbacks, desync flag). Set by the shell, not the panel.
    pub live_tick: u64,
    pub live_rollbacks: u32,
    pub live_desynced: bool,
}

impl Default for NetcodePanelState {
    fn default() -> Self {
        Self {
            mode: NetcodeMode::Off,
            host_port: 7777,
            join_address: "127.0.0.1:7777".to_string(),
            status: "Multiplayer off.".to_string(),
            live: false,
            live_tick: 0,
            live_rollbacks: 0,
            live_desynced: false,
        }
    }
}

impl NetcodePanelState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Start hosting on `host_port`. Validates the port (0 is refused:
    /// the editor always shows an explicit port).
    pub fn start_host(&mut self) -> Result<(), String> {
        if self.host_port == 0 {
            return Err("host port must not be 0".to_string());
        }
        self.mode = NetcodeMode::Host;
        self.live = false;
        self.status = format!(
            "Hosting on 0.0.0.0:{} — waiting for a joiner.",
            self.host_port
        );
        Ok(())
    }

    /// Start joining `join_address` (`"host:port"`). Validates the
    /// address shape; the shell opens the real session from it.
    pub fn start_join(&mut self) -> Result<(), String> {
        let addr = self.join_address.trim();
        if addr.is_empty() {
            return Err("join address is empty".to_string());
        }
        // Validate shape without connecting: host:port, port numeric.
        let parsed: Result<std::net::SocketAddr, _> = addr.parse();
        if let Err(e) = parsed {
            return Err(format!(
                "join address {addr:?} is not a valid host:port ({e})"
            ));
        }
        self.mode = NetcodeMode::Join;
        self.live = false;
        self.status = format!("Joining {addr}…");
        Ok(())
    }

    /// Stop the session (from any mode) and return to Off.
    pub fn stop(&mut self) {
        self.mode = NetcodeMode::Off;
        self.live = false;
        self.live_tick = 0;
        self.live_rollbacks = 0;
        self.live_desynced = false;
        self.status = "Multiplayer off.".to_string();
    }

    /// The shell calls this once a tick (or once a second) with the
    /// live session's facts, so the panel can show them.
    pub fn set_live_status(&mut self, tick: u64, rollbacks: u32, desynced: bool) {
        self.live = true;
        self.live_tick = tick;
        self.live_rollbacks = rollbacks;
        self.live_desynced = desynced;
        let role = match self.mode {
            NetcodeMode::Host => "Hosting",
            NetcodeMode::Join => "Joined",
            NetcodeMode::Off => "Off",
        };
        self.status = if desynced {
            format!("{role} — DESYNC at tick {tick} (sims diverged — see netcode README)")
        } else {
            format!("{role} — tick {tick}, {rollbacks} rollbacks")
        };
    }

    /// One-line status for the panel's status row.
    pub fn status_line(&self) -> &str {
        &self.status
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_off_with_sane_defaults() {
        let panel = NetcodePanelState::new();
        assert_eq!(panel.mode, NetcodeMode::Off);
        assert_eq!(panel.host_port, 7777);
        assert_eq!(panel.join_address, "127.0.0.1:7777");
        assert!(!panel.live);
        assert_eq!(panel.status_line(), "Multiplayer off.");
    }

    #[test]
    fn host_join_stop_transitions_and_validation() {
        let mut panel = NetcodePanelState::new();
        panel.host_port = 0;
        assert!(panel.start_host().is_err());
        assert_eq!(panel.mode, NetcodeMode::Off);
        panel.host_port = 7777;
        assert!(panel.start_host().is_ok());
        assert_eq!(panel.mode, NetcodeMode::Host);
        assert!(panel.status_line().contains("Hosting"));

        panel.set_live_status(120, 3, false);
        assert!(panel.live);
        assert!(panel.status_line().contains("tick 120"));
        assert!(panel.status_line().contains("3 rollbacks"));

        panel.set_live_status(121, 3, true);
        assert!(panel.status_line().contains("DESYNC"));

        panel.stop();
        assert_eq!(panel.mode, NetcodeMode::Off);
        assert!(!panel.live);
        assert_eq!(panel.status_line(), "Multiplayer off.");

        panel.join_address = "not an address".to_string();
        assert!(panel.start_join().is_err());
        assert_eq!(panel.mode, NetcodeMode::Off);
        panel.join_address = "192.168.1.5:7777".to_string();
        assert!(panel.start_join().is_ok());
        assert_eq!(panel.mode, NetcodeMode::Join);
    }
}
