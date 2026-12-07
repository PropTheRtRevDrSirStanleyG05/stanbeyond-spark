//! UDP transport: the wire protocol between two peers.
//!
//! One datagram = one message. No TCP or general-purpose reliability
//! layer: input packets repeat recent ticks, while full entity snapshots
//! use ACK/retry and 60-tick keyframes; entity deltas and despawns remain
//! best-effort. No encryption
//! (loopback + LAN only in v0.1 — internet play needs DTLS, which is
//! post-v0.1 work; see the README's known limits).
//!
//! Layout (all integers little-endian):
//!
//! ```text
//! [magic "SPK1" (4B)] [version u8] [type u8] [payload...]
//! ```
//!
//! * `Hello` (0): join request. Payload: `[token_len u8]
//!   [token bytes]` — the joiner's session token (see
//!   [`SessionAuth`](crate::session::SessionAuth)). Empty when the
//!   joiner has no token. The host accepts the Hello only when the
//!   token matches its configured token (or when the host set no
//!   token — see below); on a mismatch it answers `AuthRejected`
//!   and never connects. Sent (and re-sent until acknowledged) by
//!   the joiner.
//! * `AuthRejected` (6): the host refused the join: the Hello's
//!   token did not match the host's configured token. Payload:
//!   `[reason_len u8] [reason bytes]` — a human-readable reason
//!   that never contains the token. The joiner records it and
//!   stops re-sending Hello until the token is corrected (see
//!   [`NetSession::set_join_token`](crate::session::NetSession::set_join_token)).
//!
//! Authentication (Phase 2b): a host-set shared token, carried in
//! `Hello` and checked by the host before any `JoinAck`. The token
//! is configuration, never a hardcoded secret: the host sets it
//! with [`NetSession::host_with_token`](crate::session::NetSession::host_with_token)
//! (or leaves it unset — the default, which accepts any Hello,
//! preserving the loopback/LAN-open behaviour of v0.1). The token
//! travels in cleartext inside the UDP datagram — there is NO
//! encryption here, so this stops casual joiners on a LAN, not an
//! attacker on the path. Full DTLS for internet play is the
//! follow-up; internet play must NOT be claimed secure on this
//! handshake alone.
//! * `JoinAck` (1): host accepts the joiner. Payload: `assigned_slot
//!   u8, start_tick u64`. The joiner is always slot 1 in v0.1.
//! * `Input` (2): one player's inputs for a run of ticks. Payload:
//!   `slot u8, base_tick u64, count u8, count * 4B inputs` (see
//!   [`PlayerInput::to_bytes`](crate::input::PlayerInput::to_bytes)).
//!   Each packet repeats the last [`INPUT_REDUNDANCY`] ticks so a
//!   dropped packet does not stall the peer.
//! * `Checksum` (3): a tick's post-step checksum. Payload: `tick u64,
//!   sum u64`. Compared only once the tick's inputs are all confirmed
//!   (see [`RollbackSession::note_remote_checksum`](crate::rollback::RollbackSession::note_remote_checksum)).
//! * `Entity` (4): one interest-filtered entity packet. Payload: one
//!   [`OutgoingPacket`](crate::interest::OutgoingPacket) in its own
//!   17-byte-header encoding (`[type u8] [entity id u32 LE]
//!   [sequence u64 LE] [payload len u32 LE] [payload...]`).
//! * `SnapshotAck` (5): acknowledgement for a full entity snapshot.
//!   Payload: `entity_id u32, sequence u64`. The sender retries an
//!   unacknowledged snapshot and emits periodic full keyframes.
//!   Entity traffic only uses the entity-update channel — inputs and
//!   checksums travel on their own message types (see
//!   [`ReplicationChannel`](crate::interest::ReplicationChannel)).
//!
//! Every decoder rejects short/truncated/garbage input with an error
//! string instead of panicking: anything can arrive on a UDP socket.
//! A datagram whose version byte is not [`PROTOCOL_VERSION`] is
//! rejected with an `unsupported protocol version: N` error — an old
//! peer is never silently misparsed. Use
//! [`is_version_mismatch_error`] to tell that rejection apart from
//! other garbage.

use crate::input::PlayerInput;
use crate::interest::OutgoingPacket;
use std::io;
use std::net::{SocketAddr, UdpSocket};

/// Wire magic: "SPK1" (STANBEYOND Spark netcode, protocol 1).
pub const MAGIC: [u8; 4] = *b"SPK1";
/// Protocol version. Version 4 widens absolute tick identifiers to u64; v3 peers are rejected.
pub const PROTOCOL_VERSION: u8 = 4;
/// How many ticks of inputs each input packet repeats (loss cover).
pub const INPUT_REDUNDANCY: usize = 8;
/// Largest datagram this layer will send or accept (8 inputs * 4 B +
/// header is far below this; anything larger is rejected).
pub const MAX_DATAGRAM: usize = 1024;
/// Longest session token accepted in a `Hello` (bytes). Longer
/// tokens are refused at encode time.
pub const MAX_AUTH_TOKEN_LEN: usize = 128;
/// Longest auth-rejection reason accepted in an `AuthRejected`
/// (bytes). Longer reasons are refused at encode time.
pub const MAX_AUTH_REASON_LEN: usize = 200;

const TYPE_HELLO: u8 = 0;
const TYPE_JOIN_ACK: u8 = 1;
const TYPE_INPUT: u8 = 2;
const TYPE_CHECKSUM: u8 = 3;
const TYPE_ENTITY: u8 = 4;
const TYPE_SNAPSHOT_ACK: u8 = 5;
const TYPE_AUTH_REJECTED: u8 = 6;

/// Compare two tokens without short-circuiting on the first
/// differing byte (lengths still leak, values do not). The token
/// is a low-value LAN shared secret, not a cryptographic key, but
/// there is no reason to hand an observer a timing oracle for it.
pub fn tokens_equal(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..ab.len() {
        diff |= ab[i] ^ bb[i];
    }
    diff == 0
}

/// True when a [`Message::decode`] error is a protocol-version
/// rejection (as opposed to other garbage). Sessions count these
/// separately so an old peer is visible, not silent.
pub fn is_version_mismatch_error(err: &str) -> bool {
    err.starts_with("unsupported protocol version:")
}

/// One decoded message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    Hello {
        /// The joiner's session token (empty when the joiner has
        /// none). Checked by the host against its configured token.
        token: String,
    },
    /// The host refused the join: the Hello's token did not match
    /// the host's configured token. `reason` never contains the token.
    AuthRejected {
        reason: String,
    },
    JoinAck {
        slot: u8,
        start_tick: u64,
    },
    Input {
        slot: u8,
        base_tick: u64,
        inputs: Vec<PlayerInput>,
    },
    Checksum {
        tick: u64,
        sum: u64,
    },
    /// One interest-filtered entity packet (item 56): a Snapshot,
    /// Delta, or Despawn for a single entity, already filtered for
    /// the receiving player by the sender's [`InterestFilter`](crate::interest::InterestFilter).
    Entity {
        packet: OutgoingPacket,
    },
    /// Acknowledgement for one exact full snapshot sequence.
    SnapshotAck {
        entity_id: u32,
        sequence: u64,
    },
}

impl Message {
    /// Encode a valid message to datagram bytes.
    ///
    /// # Panics
    ///
    /// Panics if the message cannot be represented by the current wire
    /// protocol. Use [`try_encode`](Self::try_encode) for untrusted or
    /// dynamically-sized messages.
    pub fn encode(&self) -> Vec<u8> {
        self.try_encode()
            .expect("message is invalid or exceeds the maximum datagram size")
    }

    /// Fallible counterpart to [`encode`](Self::encode). Rejects invalid
    /// input windows, overflowing input tick ranges, and datagrams larger
    /// than [`MAX_DATAGRAM`].
    pub fn try_encode(&self) -> Result<Vec<u8>, String> {
        match self {
            Message::Input {
                base_tick, inputs, ..
            } => {
                if !(1..=INPUT_REDUNDANCY).contains(&inputs.len()) {
                    return Err(format!(
                        "Input count must be in 1..={INPUT_REDUNDANCY}, got {}",
                        inputs.len()
                    ));
                }
                if base_tick.checked_add((inputs.len() - 1) as u64).is_none() {
                    return Err("Input tick range overflows u64".to_string());
                }
            }
            Message::Entity { packet } if packet.encoded_len() > MAX_DATAGRAM - 6 => {
                return Err(format!(
                    "Entity message exceeds maximum datagram size of {MAX_DATAGRAM} bytes"
                ));
            }
            Message::Hello { token } if token.len() > MAX_AUTH_TOKEN_LEN => {
                return Err(format!(
                    "auth token is {} bytes; maximum is {MAX_AUTH_TOKEN_LEN}",
                    token.len()
                ));
            }
            Message::AuthRejected { reason } if reason.len() > MAX_AUTH_REASON_LEN => {
                return Err(format!(
                    "auth rejection reason is {} bytes; maximum is {MAX_AUTH_REASON_LEN}",
                    reason.len()
                ));
            }
            _ => {}
        }

        let mut out = Vec::with_capacity(16);
        out.extend_from_slice(&MAGIC);
        out.push(PROTOCOL_VERSION);
        match self {
            Message::Hello { token } => {
                out.push(TYPE_HELLO);
                out.push(token.len() as u8);
                out.extend_from_slice(token.as_bytes());
            }
            Message::AuthRejected { reason } => {
                out.push(TYPE_AUTH_REJECTED);
                out.push(reason.len() as u8);
                out.extend_from_slice(reason.as_bytes());
            }
            Message::JoinAck { slot, start_tick } => {
                out.push(TYPE_JOIN_ACK);
                out.push(*slot);
                out.extend_from_slice(&start_tick.to_le_bytes());
            }
            Message::Input {
                slot,
                base_tick,
                inputs,
            } => {
                out.push(TYPE_INPUT);
                out.push(*slot);
                out.extend_from_slice(&base_tick.to_le_bytes());
                out.push(inputs.len() as u8);
                for input in inputs {
                    out.extend_from_slice(&input.to_bytes());
                }
            }
            Message::Checksum { tick, sum } => {
                out.push(TYPE_CHECKSUM);
                out.extend_from_slice(&tick.to_le_bytes());
                out.extend_from_slice(&sum.to_le_bytes());
            }
            Message::Entity { packet } => {
                out.push(TYPE_ENTITY);
                out.extend_from_slice(&packet.try_encode()?);
            }
            Message::SnapshotAck {
                entity_id,
                sequence,
            } => {
                out.push(TYPE_SNAPSHOT_ACK);
                out.extend_from_slice(&entity_id.to_le_bytes());
                out.extend_from_slice(&sequence.to_le_bytes());
            }
        }
        if out.len() > MAX_DATAGRAM {
            return Err(format!(
                "datagram is {} bytes; maximum is {MAX_DATAGRAM}",
                out.len()
            ));
        }
        Ok(out)
    }

    /// Decode datagram bytes. `Err` on bad magic, bad version, unknown
    /// type, or a truncated payload — never a panic.
    pub fn decode(bytes: &[u8]) -> Result<Message, String> {
        if bytes.len() < 6 {
            return Err(format!("datagram too short: {} bytes", bytes.len()));
        }
        if bytes[0..4] != MAGIC {
            return Err("bad magic".to_string());
        }
        if bytes[4] != PROTOCOL_VERSION {
            return Err(format!("unsupported protocol version: {}", bytes[4]));
        }
        match bytes[5] {
            TYPE_HELLO => {
                if bytes.len() < 7 {
                    return Err(format!(
                        "Hello must be at least 7 bytes, got {}",
                        bytes.len()
                    ));
                }
                let len = bytes[6] as usize;
                if bytes.len() != 7 + len {
                    return Err(format!(
                        "Hello length mismatch: {} bytes for a {len}-byte token",
                        bytes.len()
                    ));
                }
                if len > MAX_AUTH_TOKEN_LEN {
                    return Err(format!(
                        "Hello token is {len} bytes; maximum is {MAX_AUTH_TOKEN_LEN}"
                    ));
                }
                match std::str::from_utf8(&bytes[7..]) {
                    Ok(token) => Ok(Message::Hello {
                        token: token.to_string(),
                    }),
                    Err(_) => Err("Hello token is not valid UTF-8".to_string()),
                }
            }
            TYPE_AUTH_REJECTED => {
                if bytes.len() < 7 {
                    return Err(format!(
                        "AuthRejected must be at least 7 bytes, got {}",
                        bytes.len()
                    ));
                }
                let len = bytes[6] as usize;
                if bytes.len() != 7 + len {
                    return Err(format!(
                        "AuthRejected length mismatch: {} bytes for a {len}-byte reason",
                        bytes.len()
                    ));
                }
                if len > MAX_AUTH_REASON_LEN {
                    return Err(format!(
                        "AuthRejected reason is {len} bytes; maximum is {MAX_AUTH_REASON_LEN}"
                    ));
                }
                match std::str::from_utf8(&bytes[7..]) {
                    Ok(reason) => Ok(Message::AuthRejected {
                        reason: reason.to_string(),
                    }),
                    Err(_) => Err("AuthRejected reason is not valid UTF-8".to_string()),
                }
            }
            TYPE_JOIN_ACK => {
                if bytes.len() != 15 {
                    return Err(format!("JoinAck must be 15 bytes, got {}", bytes.len()));
                }
                Ok(Message::JoinAck {
                    slot: bytes[6],
                    start_tick: u64::from_le_bytes(bytes[7..15].try_into().unwrap()),
                })
            }
            TYPE_INPUT => {
                if bytes.len() < 16 {
                    return Err(format!("Input too short: {} bytes", bytes.len()));
                }
                let slot = bytes[6];
                let base_tick = u64::from_le_bytes(bytes[7..15].try_into().unwrap());
                let count = bytes[15] as usize;
                if count == 0 || count > INPUT_REDUNDANCY {
                    return Err(format!("Input count out of range: {count}"));
                }
                if bytes.len() != 16 + count * 4 {
                    return Err(format!(
                        "Input length mismatch: {} bytes for {count} inputs",
                        bytes.len()
                    ));
                }
                if base_tick.checked_add((count - 1) as u64).is_none() {
                    return Err("Input tick range overflows u64".to_string());
                }
                let mut inputs = Vec::with_capacity(count);
                for i in 0..count {
                    let off = 16 + i * 4;
                    inputs.push(PlayerInput::from_bytes(&bytes[off..off + 4]).unwrap());
                }
                Ok(Message::Input {
                    slot,
                    base_tick,
                    inputs,
                })
            }
            TYPE_CHECKSUM => {
                if bytes.len() != 22 {
                    return Err(format!("Checksum must be 22 bytes, got {}", bytes.len()));
                }
                Ok(Message::Checksum {
                    tick: u64::from_le_bytes(bytes[6..14].try_into().unwrap()),
                    sum: u64::from_le_bytes(bytes[14..22].try_into().unwrap()),
                })
            }
            TYPE_ENTITY => {
                // The rest of the datagram is one OutgoingPacket in
                // its own encoding; its decoder rejects garbage
                // without panicking, and the error is surfaced here.
                match OutgoingPacket::decode(&bytes[6..]) {
                    Ok(packet) => Ok(Message::Entity { packet }),
                    Err(e) => Err(format!("Entity packet invalid: {e}")),
                }
            }
            TYPE_SNAPSHOT_ACK => {
                if bytes.len() != 18 {
                    return Err(format!("SnapshotAck must be 18 bytes, got {}", bytes.len()));
                }
                Ok(Message::SnapshotAck {
                    entity_id: u32::from_le_bytes([bytes[6], bytes[7], bytes[8], bytes[9]]),
                    sequence: u64::from_le_bytes([
                        bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
                        bytes[16], bytes[17],
                    ]),
                })
            }
            other => Err(format!("unknown message type: {other}")),
        }
    }
}

/// A non-blocking UDP socket, **connected** to the single peer.
/// Connected UDP sends the exact same datagrams as `send_to` — the
/// kernel just fills in the destination from the connected address
/// instead of a per-call address, and drops datagrams from anyone
/// else (which is what a 2-player session wants anyway).
///
/// Why connected: this VM's sandbox returns `EPERM` for the `sendto`
/// syscall on UDP sockets (verified directly: `bind` works, TCP
/// loopback works, connected-UDP `send` works, `sendto` fails in both
/// Python and Rust), so the transport connects the socket to the peer
/// once the peer is known (the joiner at construction, the host when
/// the first `Hello` arrives) and sends with `send`. On a machine
/// without that restriction the two forms are interchangeable — the
/// bytes on the wire are identical.
pub struct UdpTransport {
    socket: UdpSocket,
}

impl UdpTransport {
    /// Bind to `addr` (e.g. `"127.0.0.1:7777"`), non-blocking.
    pub fn bind(addr: &str) -> io::Result<Self> {
        let socket = UdpSocket::bind(addr)?;
        socket.set_nonblocking(true)?;
        Ok(Self { socket })
    }

    /// Bind an ephemeral loopback port (`127.0.0.1:0`).
    pub fn bind_ephemeral() -> io::Result<Self> {
        Self::bind("127.0.0.1:0")
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    /// Connect this socket to the peer. After this, [`send`](Self::send)
    /// delivers to the peer and [`recv_all`](Self::recv_all) only
    /// returns datagrams from the peer.
    pub fn connect_peer(&self, peer: SocketAddr) -> io::Result<()> {
        self.socket.connect(peer)
    }

    /// Disconnect the socket: drop it and rebind a fresh
    /// unconnected socket to the same local address, so the peer
    /// can receive from anyone again. (Rust's std `UdpSocket`
    /// has no disconnect; rebinding is the only way back, and for
    /// UDP the port is freed the moment the old socket closes —
    /// there is no TIME_WAIT. Datagrams queued on the old socket
    /// are lost, which UDP tolerates.)
    ///
    /// Used by the auth-rejection path, which briefly connects to a
    /// rejected `Hello` sender to deliver `AuthRejected`, and by the
    /// collaboration host after `Bye`. In both cases the socket must
    /// return to an unconnected state to receive a later peer's `Hello`.
    pub fn disconnect(&mut self) -> io::Result<()> {
        let addr = self.socket.local_addr()?;
        // Keep a valid transport value while closing the connected socket.
        // Binding the replacement before dropping it fails with AddrInUse.
        let placeholder_addr = SocketAddr::new(addr.ip(), 0);
        let placeholder = UdpSocket::bind(placeholder_addr)?;
        placeholder.set_nonblocking(true)?;
        let old_socket = std::mem::replace(&mut self.socket, placeholder);
        drop(old_socket);
        let socket = UdpSocket::bind(addr)?;
        socket.set_nonblocking(true)?;
        self.socket = socket;
        Ok(())
    }

    /// Send one datagram to the connected peer. Returns the bytes sent.
    /// Fails (silently dropped by the caller) when no peer is connected yet.
    pub fn send(&self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_DATAGRAM {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "datagram is {} bytes; maximum is {MAX_DATAGRAM}",
                    bytes.len()
                ),
            ));
        }
        self.socket.send(bytes)
    }

    /// Drain all currently queued datagrams: `Vec<(bytes, sender)>`.
    /// Datagrams larger than [`MAX_DATAGRAM`] are discarded rather than
    /// truncated into a potentially valid-looking prefix. Empty when
    /// nothing has arrived; never blocks.
    pub fn recv_all(&self) -> Vec<(Vec<u8>, SocketAddr)> {
        let mut out = Vec::new();
        // Read one byte beyond the cap so oversized datagrams can be
        // distinguished from legal datagrams exactly MAX_DATAGRAM bytes
        // long. A buffer of exactly MAX_DATAGRAM would silently truncate.
        let mut buf = [0u8; MAX_DATAGRAM + 1];
        loop {
            match self.socket.recv_from(&mut buf) {
                Ok((n, from)) if n <= MAX_DATAGRAM => out.push((buf[..n].to_vec(), from)),
                Ok(_) => {}
                Err(_) => break,
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_round_trips_are_exact() {
        let messages = [
            Message::Hello {
                token: String::new(),
            },
            Message::Hello {
                token: "spark-session-7f3a".to_string(),
            },
            Message::AuthRejected {
                reason: "authentication failed: token mismatch".to_string(),
            },
            Message::JoinAck {
                slot: 1,
                start_tick: 0,
            },
            Message::Input {
                slot: 0,
                base_tick: 42,
                inputs: vec![
                    PlayerInput::NONE,
                    PlayerInput {
                        buttons: 5,
                        move_x: -3,
                        move_y: 120,
                    },
                ],
            },
            Message::Checksum {
                tick: 7,
                sum: 0xdeadbeef_cafebabe,
            },
            Message::Entity {
                packet: OutgoingPacket::Snapshot {
                    entity_id: 5,
                    sequence: 7,
                    state: vec![1, 2, 3, 4],
                },
            },
            Message::Entity {
                packet: OutgoingPacket::Delta {
                    entity_id: 5,
                    sequence: 8,
                    payload: vec![9, 9],
                },
            },
            Message::Entity {
                packet: OutgoingPacket::Despawn {
                    entity_id: 5,
                    sequence: 9,
                },
            },
            Message::SnapshotAck {
                entity_id: 5,
                sequence: 0x0102_0304_0506_0708,
            },
        ];
        for msg in messages {
            let bytes = msg.encode();
            assert!(bytes.len() <= MAX_DATAGRAM);
            assert_eq!(Message::decode(&bytes).unwrap(), msg);
        }
    }

    #[test]
    fn absolute_ticks_round_trip_above_u32_max() {
        let tick = u64::from(u32::MAX) + 0x1234_5678;
        for msg in [
            Message::JoinAck {
                slot: 1,
                start_tick: tick,
            },
            Message::Input {
                slot: 0,
                base_tick: tick,
                inputs: vec![PlayerInput::NONE],
            },
            Message::Checksum { tick, sum: 42 },
        ] {
            assert_eq!(Message::decode(&msg.encode()).unwrap(), msg);
        }
    }
    #[test]
    fn decoder_rejects_garbage_without_panicking() {
        let mut v3 = Message::Hello {
            token: String::new(),
        }
        .encode();
        v3[4] = 3;
        assert!(is_version_mismatch_error(
            &Message::decode(&v3).unwrap_err()
        ));
        assert!(Message::decode(&[]).is_err());
        assert!(Message::decode(b"SPK1").is_err());
        let mut bad_magic = Message::Hello {
            token: String::new(),
        }
        .encode();
        bad_magic[0] = b'X';
        assert!(Message::decode(&bad_magic).is_err());
        let mut bad_version = Message::Hello {
            token: String::new(),
        }
        .encode();
        bad_version[4] = 99;
        assert!(Message::decode(&bad_version).is_err());
        let mut bad_type = Message::Hello {
            token: String::new(),
        }
        .encode();
        bad_type[5] = 77;
        assert!(Message::decode(&bad_type).is_err());
        // Truncated input packet.
        let full = Message::Input {
            slot: 0,
            base_tick: 0,
            inputs: vec![PlayerInput::NONE, PlayerInput::NONE],
        }
        .encode();
        assert!(Message::decode(&full[..full.len() - 2]).is_err());
        // Count lies about the length.
        let mut lying = full.clone();
        lying[15] = 8;
        assert!(Message::decode(&lying).is_err());
        let mut overflowing = full.clone();
        overflowing[7..15].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(Message::decode(&overflowing)
            .unwrap_err()
            .contains("tick range overflows"));
    }

    #[test]
    fn fallible_encoder_rejects_invalid_input_windows_and_oversized_entities() {
        for (base_tick, count, valid) in [(u64::MAX - 1, 2, true), (u64::MAX, 2, false)] {
            let msg = Message::Input {
                slot: 0,
                base_tick,
                inputs: vec![PlayerInput::NONE; count],
            };
            assert_eq!(msg.try_encode().is_ok(), valid);
            if valid {
                assert_eq!(Message::decode(&msg.encode()).unwrap(), msg);
            }
        }
        for count in [0, INPUT_REDUNDANCY + 1, 256] {
            let message = Message::Input {
                slot: 0,
                base_tick: 0,
                inputs: vec![PlayerInput::NONE; count],
            };
            assert!(message.try_encode().is_err(), "count {count} must fail");
        }

        let overflowing_ticks = Message::Input {
            slot: 0,
            base_tick: u64::MAX,
            inputs: vec![PlayerInput::NONE, PlayerInput::NONE],
        };
        assert!(overflowing_ticks.try_encode().is_err());

        let fits = Message::Entity {
            packet: OutgoingPacket::Snapshot {
                entity_id: 1,
                sequence: 1,
                state: vec![0; MAX_DATAGRAM - 23],
            },
        };
        assert_eq!(fits.try_encode().unwrap().len(), MAX_DATAGRAM);

        let too_large = Message::Entity {
            packet: OutgoingPacket::Snapshot {
                entity_id: 1,
                sequence: 1,
                state: vec![0; MAX_DATAGRAM - 22],
            },
        };
        assert!(too_large.try_encode().is_err());
    }

    #[test]
    fn hello_carries_a_token_and_rejects_bad_tokens() {
        // Empty, short, and max-length tokens all round-trip.
        for token in ["", "spark-1", &"t".repeat(MAX_AUTH_TOKEN_LEN)] {
            let msg = Message::Hello {
                token: token.to_string(),
            };
            assert_eq!(Message::decode(&msg.encode()).unwrap(), msg);
        }
        // Over-long tokens are refused at encode time, never sent.
        let too_long = Message::Hello {
            token: "t".repeat(MAX_AUTH_TOKEN_LEN + 1),
        };
        assert!(too_long.try_encode().is_err());
        // A lying length byte is rejected at decode time.
        let mut lying = Message::Hello {
            token: "abc".to_string(),
        }
        .encode();
        lying[6] = 9;
        assert!(Message::decode(&lying).is_err());
        // Non-UTF-8 token bytes are rejected, never panicking.
        let mut bad_utf8 = Message::Hello {
            token: "ab".to_string(),
        }
        .encode();
        bad_utf8[7] = 0xFF;
        assert!(Message::decode(&bad_utf8).is_err());
        // AuthRejected round-trips; over-long reasons are refused.
        let rej = Message::AuthRejected {
            reason: "authentication failed: token mismatch".to_string(),
        };
        assert_eq!(Message::decode(&rej.encode()).unwrap(), rej);
        let long_reason = Message::AuthRejected {
            reason: "r".repeat(MAX_AUTH_REASON_LEN + 1),
        };
        assert!(long_reason.try_encode().is_err());
    }

    #[test]
    fn token_comparison_is_exact_and_length_sensitive() {
        assert!(tokens_equal("spark-1", "spark-1"));
        assert!(tokens_equal("", ""));
        assert!(!tokens_equal("spark-1", "spark-2"));
        assert!(!tokens_equal("spark-1", "spark-12"));
        assert!(!tokens_equal("", "x"));
    }

    #[test]
    fn old_protocol_version_is_rejected_with_a_clear_error() {
        // Older peers' datagrams must be rejected as a version mismatch,
        // never silently misparsed after the v3 entity layout change.
        let mut v1_hello = Message::Hello {
            token: String::new(),
        }
        .encode();
        v1_hello[4] = 1;
        let err = Message::decode(&v1_hello).unwrap_err();
        assert!(
            err.contains("unsupported protocol version: 1"),
            "v1 datagram must name the version, got: {err}"
        );
        assert!(is_version_mismatch_error(&err));
        let mut v2_hello = Message::Hello {
            token: String::new(),
        }
        .encode();
        v2_hello[4] = 2;
        assert!(Message::decode(&v2_hello)
            .unwrap_err()
            .contains("unsupported protocol version: 2"));
        // The current version still decodes.
        assert_eq!(
            Message::decode(
                &Message::Hello {
                    token: String::new()
                }
                .encode()
            )
            .unwrap(),
            Message::Hello {
                token: String::new()
            }
        );
        assert!(!is_version_mismatch_error("bad magic"));
        assert!(!is_version_mismatch_error("unknown message type: 77"));
    }

    #[test]
    fn garbage_entity_packets_are_rejected_without_panicking() {
        // Well-formed Entity message, garbage packet payload inside.
        let mut garbage = vec![
            MAGIC[0],
            MAGIC[1],
            MAGIC[2],
            MAGIC[3],
            PROTOCOL_VERSION,
            TYPE_ENTITY,
        ];
        garbage.extend_from_slice(&[99u8, 0, 0, 0, 0, 0, 0, 0, 0]); // unknown packet type
        assert!(Message::decode(&garbage).is_err());
        // Truncated entity payload.
        let full = Message::Entity {
            packet: OutgoingPacket::Delta {
                entity_id: 1,
                sequence: 1,
                payload: vec![1, 2, 3],
            },
        }
        .encode();
        assert!(Message::decode(&full[..full.len() - 1]).is_err());
        // Entity datagram with no packet bytes at all.
        let bare = vec![
            MAGIC[0],
            MAGIC[1],
            MAGIC[2],
            MAGIC[3],
            PROTOCOL_VERSION,
            TYPE_ENTITY,
        ];
        assert!(Message::decode(&bare).is_err());
        // A valid entity packet still decodes.
        assert_eq!(
            Message::decode(&full).unwrap(),
            Message::Entity {
                packet: OutgoingPacket::Delta {
                    entity_id: 1,
                    sequence: 1,
                    payload: vec![1, 2, 3],
                },
            }
        );
    }

    #[test]
    fn loopback_send_recv_round_trip() {
        let a = UdpTransport::bind_ephemeral().unwrap();
        let b = UdpTransport::bind_ephemeral().unwrap();
        let a_addr = a.local_addr().unwrap();
        let b_addr = b.local_addr().unwrap();
        assert_ne!(a_addr, b_addr);
        a.connect_peer(b_addr).unwrap();
        b.connect_peer(a_addr).unwrap();
        a.send(
            &Message::Hello {
                token: String::new(),
            }
            .encode(),
        )
        .unwrap();
        // Loopback delivery is fast but not synchronous: poll briefly.
        let mut got = Vec::new();
        for _ in 0..100 {
            got = b.recv_all();
            if !got.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].1, a_addr);
        assert_eq!(
            Message::decode(&got[0].0).unwrap(),
            Message::Hello {
                token: String::new()
            }
        );
        assert!(b.recv_all().is_empty(), "second drain must be empty");
    }

    #[test]
    fn disconnect_rebinds_same_local_address() {
        let mut transport = UdpTransport::bind_ephemeral().unwrap();
        let original_addr = transport.local_addr().unwrap();
        let peer = UdpTransport::bind_ephemeral().unwrap();
        transport.connect_peer(peer.local_addr().unwrap()).unwrap();

        transport.disconnect().unwrap();

        assert_eq!(transport.local_addr().unwrap(), original_addr);
        assert!(UdpSocket::bind(original_addr).is_err());
        assert!(transport.connect_peer(peer.local_addr().unwrap()).is_ok());
    }

    #[test]
    fn loopback_discards_oversized_datagrams_instead_of_accepting_prefix() {
        let a = UdpTransport::bind_ephemeral().unwrap();
        let b = UdpTransport::bind_ephemeral().unwrap();
        a.connect_peer(b.local_addr().unwrap()).unwrap();
        b.connect_peer(a.local_addr().unwrap()).unwrap();

        // The first MAX_DATAGRAM bytes form a valid entity message; a
        // fixed-size receive buffer would truncate the suffix and accept it.
        let mut datagram = Message::Entity {
            packet: OutgoingPacket::Snapshot {
                entity_id: 1,
                sequence: 1,
                state: vec![0; MAX_DATAGRAM - 23],
            },
        }
        .encode();
        assert_eq!(datagram.len(), MAX_DATAGRAM);
        assert_eq!(
            Message::decode(&datagram).unwrap(),
            Message::Entity {
                packet: OutgoingPacket::Snapshot {
                    entity_id: 1,
                    sequence: 1,
                    state: vec![0; MAX_DATAGRAM - 23],
                },
            }
        );
        datagram.push(0xAA);
        // Bypass the public send guard to simulate an oversized peer.
        a.socket.send(&datagram).unwrap();
        a.send(
            &Message::Hello {
                token: String::new(),
            }
            .encode(),
        )
        .unwrap();

        let mut received = Vec::new();
        for _ in 0..100 {
            received = b.recv_all();
            if !received.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(received.len(), 1);
        assert_eq!(
            Message::decode(&received[0].0).unwrap(),
            Message::Hello {
                token: String::new()
            }
        );
    }

    #[test]
    fn sender_rejects_oversized_datagrams_before_io() {
        let a = UdpTransport::bind_ephemeral().unwrap();
        let b = UdpTransport::bind_ephemeral().unwrap();
        a.connect_peer(b.local_addr().unwrap()).unwrap();

        let err = a.send(&vec![0; MAX_DATAGRAM + 1]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }
}
