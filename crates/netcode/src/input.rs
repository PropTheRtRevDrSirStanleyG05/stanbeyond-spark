//! Per-tick player input: what one player does on one fixed tick.
//!
//! The wire format is 4 bytes, little-endian, and is identical on every
//! platform (no floats, no padding, no serde): `[buttons: u16 LE,
//! move_x: i8, move_y: i8]`. Two instances fed the same input stream
//! must reach identical states — that is the whole point of rollback
//! netcode — so inputs are integers only. Analogue sticks are
//! quantised to -127..=127 by the caller (the input crate's bindings
//! feed this); there is no float anywhere in the netcode path.

/// Button bit: jump (also "confirm" in menus).
pub const BUTTON_JUMP: u16 = 1 << 0;
/// Button bit: primary action / attack.
pub const BUTTON_ACTION: u16 = 1 << 1;
/// Button bit: secondary action.
pub const BUTTON_ACTION2: u16 = 1 << 2;
/// Button bit: dash.
pub const BUTTON_DASH: u16 = 1 << 3;

/// One player's input for one tick: 4 bytes on the wire.
///
/// `move_x` / `move_y` are the left stick / d-pad axes, -127..=127.
/// `buttons` is a bitmask of the `BUTTON_*` constants. Nothing else:
/// if a game needs more input, it extends this struct (and bumps
/// [`crate::transport::PROTOCOL_VERSION`]), it never smuggles floats in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PlayerInput {
    pub buttons: u16,
    pub move_x: i8,
    pub move_y: i8,
}

impl PlayerInput {
    /// No buttons, stick centred. The prediction default and the
    /// input for the first `input_delay` ticks of a session.
    pub const NONE: PlayerInput = PlayerInput {
        buttons: 0,
        move_x: 0,
        move_y: 0,
    };

    /// True when the jump button is held on this tick.
    pub fn jump(self) -> bool {
        self.buttons & BUTTON_JUMP != 0
    }

    /// True when the primary-action button is held on this tick.
    pub fn action(self) -> bool {
        self.buttons & BUTTON_ACTION != 0
    }

    /// Encode to the 4-byte wire format.
    pub fn to_bytes(self) -> [u8; 4] {
        let mut out = [0u8; 4];
        out[0..2].copy_from_slice(&self.buttons.to_le_bytes());
        out[2] = self.move_x as u8;
        out[3] = self.move_y as u8;
        out
    }

    /// Decode from the 4-byte wire format.
    pub fn from_bytes(b: &[u8]) -> Option<PlayerInput> {
        if b.len() < 4 {
            return None;
        }
        Some(PlayerInput {
            buttons: u16::from_le_bytes([b[0], b[1]]),
            move_x: b[2] as i8,
            move_y: b[3] as i8,
        })
    }
}

impl Default for PlayerInput {
    fn default() -> Self {
        Self::NONE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_round_trip_is_exact() {
        for input in [
            PlayerInput::NONE,
            PlayerInput {
                buttons: BUTTON_JUMP | BUTTON_DASH,
                move_x: -127,
                move_y: 127,
            },
            PlayerInput {
                buttons: 0xffff,
                move_x: 1,
                move_y: -1,
            },
        ] {
            let bytes = input.to_bytes();
            assert_eq!(bytes.len(), 4);
            assert_eq!(PlayerInput::from_bytes(&bytes), Some(input));
        }
        assert_eq!(PlayerInput::from_bytes(&[0u8; 3]), None);
        assert_eq!(PlayerInput::from_bytes(&[]), None);
    }

    #[test]
    fn button_helpers_read_the_bits() {
        let input = PlayerInput {
            buttons: BUTTON_JUMP | BUTTON_ACTION2,
            move_x: 0,
            move_y: 0,
        };
        assert!(input.jump());
        assert!(!input.action());
    }
}
