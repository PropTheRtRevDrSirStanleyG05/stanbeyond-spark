//! A deterministic test simulation, used to prove the rollback core
//! itself (and to prove two instances agree) without any physics
//! engine in the loop.
//!
//! All state is integer fixed-point (Q16.16: 1 world unit = 65536), so
//! there is no floating point anywhere and two instances — same
//! machine, different machines, different processes — compute
//! bit-identical states from the same inputs. If the two-instance
//! proof ever fails on this sim, the bug is in the netcode, not the
//! sim; that separation is the point of having it.
//!
//! The game: two players on a flat ground (y = 0). Each player moves
//! horizontally from `move_x` and jumps from the jump button; gravity
//! pulls down; players collide with each other (a simple push-apart
//! on the x axis) and with the ground. That is enough state —
//! positions, velocities, grounded flags — to exercise snapshots,
//! rollback, and checksums honestly.

use crate::checksum::checksum_bytes;
use crate::input::{PlayerInput, BUTTON_JUMP};
use crate::sim::RollbackSim;

/// Fixed-point scale: 1 world unit = 65536.
pub const FP: i32 = 1 << 16;
/// Horizontal speed at full stick deflection, per tick
/// (~3.7 units/s at 60 ticks/s).
pub const MOVE_PER_TICK: i32 = 4030;
/// Gravity, per tick squared (~-11 units/s^2: 11/3600 units per tick^2).
pub const GRAVITY: i32 = -200;
/// Jump velocity on a grounded jump (~6.9 units/s -> 0.115 units/tick).
/// Peak height ~2.2 units, airtime ~75 ticks.
pub const JUMP_VELOCITY: i32 = 7536;
/// Player half-width, for the player-vs-player push-apart.
pub const HALF_WIDTH: i32 = FP / 2;
/// Player height (used only for the overlap test).
pub const HEIGHT: i32 = FP * 2;

/// One player's state. All integers; `grounded` is 0/1 in the snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TestPlayer {
    pub x: i32,
    pub y: i32,
    pub vx: i32,
    pub vy: i32,
    pub grounded: bool,
}

impl TestPlayer {
    fn spawn(x: i32) -> Self {
        Self {
            x,
            y: 0,
            vx: 0,
            vy: 0,
            grounded: true,
        }
    }
}

/// The deterministic test sim: two players, integer physics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeterministicSim {
    pub players: [TestPlayer; 2],
}

impl DeterministicSim {
    pub fn new() -> Self {
        Self {
            players: [TestPlayer::spawn(-2 * FP), TestPlayer::spawn(2 * FP)],
        }
    }

    /// Canonical state bytes: 2 players x (x, y, vx, vy as i32 LE,
    /// grounded as one byte). 34 bytes total (17 per player). Both
    /// `save_state` and `checksum` hash these exact bytes.
    fn state_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(34);
        for p in &self.players {
            out.extend_from_slice(&p.x.to_le_bytes());
            out.extend_from_slice(&p.y.to_le_bytes());
            out.extend_from_slice(&p.vx.to_le_bytes());
            out.extend_from_slice(&p.vy.to_le_bytes());
            out.push(p.grounded as u8);
        }
        out
    }

    fn load_bytes(&mut self, b: &[u8]) -> Result<(), String> {
        if b.len() != 34 {
            return Err(format!(
                "DeterministicSim state must be 34 bytes, got {}",
                b.len()
            ));
        }
        let mut off = 0;
        for p in &mut self.players {
            let rd = |b: &[u8], off: &mut usize| -> i32 {
                let v = i32::from_le_bytes([b[*off], b[*off + 1], b[*off + 2], b[*off + 3]]);
                *off += 4;
                v
            };
            p.x = rd(b, &mut off);
            p.y = rd(b, &mut off);
            p.vx = rd(b, &mut off);
            p.vy = rd(b, &mut off);
            p.grounded = b[off] != 0;
            off += 1;
        }
        Ok(())
    }
}

impl Default for DeterministicSim {
    fn default() -> Self {
        Self::new()
    }
}

impl RollbackSim for DeterministicSim {
    fn player_count(&self) -> usize {
        2
    }

    fn save_state(&mut self) -> Vec<u8> {
        self.state_bytes()
    }

    fn load_state(&mut self, state: &[u8]) -> Result<(), String> {
        self.load_bytes(state)
    }

    fn step(&mut self, inputs: &[PlayerInput]) {
        for (i, p) in self.players.iter_mut().enumerate() {
            let input = inputs.get(i).copied().unwrap_or(PlayerInput::NONE);
            // Horizontal velocity is set directly from the stick:
            // deterministic, and identical on every resimulation.
            p.vx = (input.move_x as i32 * MOVE_PER_TICK) / 127;
            if input.buttons & BUTTON_JUMP != 0 && p.grounded {
                p.vy = JUMP_VELOCITY;
                p.grounded = false;
            }
            p.vy += GRAVITY;
            p.x += p.vx;
            p.y += p.vy;
            if p.y <= 0 {
                p.y = 0;
                p.vy = 0;
                p.grounded = true;
            } else {
                p.grounded = false;
            }
        }
        // Player-vs-player push-apart on x (only when overlapping in
        // both axes). Symmetric, deterministic, order-independent:
        // the lower slot is always pushed left.
        let (a, b) = (&self.players[0], &self.players[1]);
        let dx = b.x - a.x;
        let dy = b.y - a.y;
        if dx.abs() < 2 * HALF_WIDTH && dy.abs() < HEIGHT {
            let overlap = 2 * HALF_WIDTH - dx.abs();
            let push = overlap / 2 + 1;
            if dx >= 0 {
                self.players[0].x -= push;
                self.players[1].x += push;
            } else {
                self.players[0].x += push;
                self.players[1].x -= push;
            }
        }
    }

    fn checksum(&self) -> u64 {
        checksum_bytes(&self.state_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_round_trip_is_exact() {
        let mut sim = DeterministicSim::new();
        let inputs = [
            PlayerInput {
                buttons: BUTTON_JUMP,
                move_x: 127,
                move_y: 0,
            },
            PlayerInput {
                buttons: 0,
                move_x: -64,
                move_y: 0,
            },
        ];
        for _ in 0..30 {
            sim.step(&inputs);
        }
        let state = sim.save_state();
        assert_eq!(state.len(), 34);
        let checksum_before = sim.checksum();
        let mut restored = DeterministicSim::new();
        restored.load_state(&state).unwrap();
        assert_eq!(restored, sim);
        assert_eq!(restored.checksum(), checksum_before);
        // And stepping the restored sim matches the original.
        restored.step(&inputs);
        sim.step(&inputs);
        assert_eq!(restored, sim);
        assert_eq!(restored.checksum(), sim.checksum());
    }

    #[test]
    fn same_inputs_same_state_different_inputs_differ() {
        let inputs_a = [
            PlayerInput {
                buttons: 0,
                move_x: 127,
                move_y: 0,
            },
            PlayerInput::NONE,
        ];
        let inputs_b = [
            PlayerInput {
                buttons: 0,
                move_x: -127,
                move_y: 0,
            },
            PlayerInput::NONE,
        ];
        let mut s1 = DeterministicSim::new();
        let mut s2 = DeterministicSim::new();
        for _ in 0..60 {
            s1.step(&inputs_a);
            s2.step(&inputs_a);
        }
        assert_eq!(s1, s2);
        assert_eq!(s1.checksum(), s2.checksum());
        let mut s3 = DeterministicSim::new();
        for _ in 0..60 {
            s3.step(&inputs_b);
        }
        assert_ne!(s1, s3);
        assert_ne!(s1.checksum(), s3.checksum());
    }

    #[test]
    fn jump_and_land_returns_to_ground() {
        let mut sim = DeterministicSim::new();
        let jump = [
            PlayerInput {
                buttons: BUTTON_JUMP,
                move_x: 0,
                move_y: 0,
            },
            PlayerInput::NONE,
        ];
        sim.step(&jump);
        assert!(sim.players[0].y > 0);
        assert!(!sim.players[0].grounded);
        let idle = [PlayerInput::NONE, PlayerInput::NONE];
        for _ in 0..120 {
            sim.step(&idle);
        }
        assert_eq!(sim.players[0].y, 0);
        assert!(sim.players[0].grounded);
    }

    #[test]
    fn load_state_rejects_garbage() {
        let mut sim = DeterministicSim::new();
        assert!(sim.load_state(&[]).is_err());
        assert!(sim.load_state(&[0u8; 41]).is_err());
        assert!(sim.load_state(&[0u8; 43]).is_err());
    }
}
