//! UDP transport: the wire protocol between two peers.
//!
//! One datagram = one message. No TCP, no reliability layer beyond
//! input redundancy (each input packet repeats the last few ticks'
//! inputs, so a single dropped packet costs nothing), no encryption
//! (loopback + LAN only in v0.1 — internet play needs DTLS, which is
//! post-v0.1 work; see the README's known limits).
//!
//! Layout (all integers little-endian):
//!
//! ```text
//! [magic "SPK1" (4B)] [version u8] [type u8] [payload...]
//! ```
//!
//! * `Hello` (0): join request. Payload: empty. Sent (and re-sent
//!   until acknowledged) by the joiner.
//! * `JoinAck` (1): host accepts the joiner. Payload: `assigned_slot
//!   u8, start_tick u32`. The joiner is always slot 1 in v0.1.
//! * `Input` (2): one player's inputs for a run of ticks. Payload:
//!   `slot u8, base_tick u32, count u8, count * 4B inputs` (see
//!   [`PlayerInput::to_bytes`](crate::input::PlayerInput::to_bytes)).
//!   Each packet repeats the last [`INPUT_REDUNDANCY`] ticks so a
//!   dropped packet does not stall the peer.
//! * `Checksum` (3): a tick's post-step checksum. Payload: `tick u32,
//!   sum u64`. Compared only once the tick's inputs are all confirmed
//!   (see [`RollbackSession::note_remote_checksum`](crate::rollback::RollbackSession::note_remote_checksum)).
//! * `Entity` (4): one interest-filtered entity packet (item 56).
//!   Payload: one [`OutgoingPacket`](crate::interest::OutgoingPacket)
//!   in its own 9-byte-header encoding (`[type u8] [entity id u32 LE]
//!   [payload len u32 LE] [payload...]`). Only ever sent for the
//!   entity-update channel — inputs and checksums travel on their own
//!   message types and never pass through the interest filter (see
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
/// Protocol version. Bumped 1 -> 2 when the `Entity` message type
/// (item 56 live wiring) was added: a v1 peer's datagrams are
/// rejected with a clear `unsupported protocol version` error, never
/// silently misparsed. Bump again when the message layout changes.
pub const PROTOCOL_VERSION: u8 = 2;
/// How many ticks of inputs each input packet repeats (loss cover).
pub const INPUT_REDUNDANCY: usize = 8;
/// Largest datagram this layer will send or accept (8 inputs * 4 B +
/// header is far below this; anything larger is rejected).
pub const MAX_DATAGRAM: usize = 1024;

const TYPE_HELLO: u8 = 0;
const TYPE_JOIN_ACK: u8 = 1;
const TYPE_INPUT: u8 = 2;
const TYPE_CHECKSUM: u8 = 3;
const TYPE_ENTITY: u8 = 4;

/// True when a [`Message::decode`] error is a protocol-version
/// rejection (as opposed to other garbage). Sessions count these
/// separately so an old peer is visible, not silent.
pub fn is_version_mismatch_error(err: &str) -> bool {
    err.starts_with("unsupported protocol version:")
}

/// One decoded message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    Hello,
    JoinAck { slot: u8, start_tick: u32 },
    Input {
        slot: u8,
        base_tick: u32,
        inputs: Vec<PlayerInput>,
    },
    Checksum { tick: u32, sum: u64 },
    /// One interest-filtered entity packet (item 56): a Snapshot,
    /// Delta, or Despawn for a single entity, already filtered for
    /// the receiving player by the sender's [`InterestFilter`](crate::interest::InterestFilter).
    Entity { packet: OutgoingPacket },
}

impl Message {
    /// Encode to datagram bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(16);
        out.extend_from_slice(&MAGIC);
        out.push(PROTOCOL_VERSION);
        match self {
            Message::Hello => out.push(TYPE_HELLO),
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
                out.extend_from_slice(&packet.encode());
            }
        }
        out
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
                if bytes.len() != 6 {
                    return Err(format!("Hello must be 6 bytes, got {}", bytes.len()));
                }
                Ok(Message::Hello)
            }
            TYPE_JOIN_ACK => {
                if bytes.len() != 11 {
                    return Err(format!("JoinAck must be 11 bytes, got {}", bytes.len()));
                }
                Ok(Message::JoinAck {
                    slot: bytes[6],
                    start_tick: u32::from_le_bytes([bytes[7], bytes[8], bytes[9], bytes[10]]),
                })
            }
            TYPE_INPUT => {
                if bytes.len() < 12 {
                    return Err(format!("Input too short: {} bytes", bytes.len()));
                }
                let slot = bytes[6];
                let base_tick = u32::from_le_bytes([bytes[7], bytes[8], bytes[9], bytes[10]]);
                let count = bytes[11] as usize;
                if count == 0 || count > INPUT_REDUNDANCY {
                    return Err(format!("Input count out of range: {count}"));
                }
                if bytes.len() != 12 + count * 4 {
                    return Err(format!(
                        "Input length mismatch: {} bytes for {count} inputs",
                        bytes.len()
                    ));
                }
                let mut inputs = Vec::with_capacity(count);
                for i in 0..count {
                    let off = 12 + i * 4;
                    inputs.push(PlayerInput::from_bytes(&bytes[off..off + 4]).unwrap());
                }
                Ok(Message::Input {
                    slot,
                    base_tick,
                    inputs,
                })
            }
            TYPE_CHECKSUM => {
                if bytes.len() != 18 {
                    return Err(format!("Checksum must be 18 bytes, got {}", bytes.len()));
                }
                Ok(Message::Checksum {
                    tick: u32::from_le_bytes([bytes[6], bytes[7], bytes[8], bytes[9]]),
                    sum: u64::from_le_bytes([
                        bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
                        bytes[16], bytes[17],
                    ]),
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

    /// Send one datagram to the connected peer. Returns the bytes sent.
    /// Fails (silently dropped by the caller) when no peer is connected yet.
    pub fn send(&self, bytes: &[u8]) -> io::Result<usize> {
        self.socket.send(bytes)
    }

    /// Drain all currently queued datagrams: `Vec<(bytes, sender)>`.
    /// Empty when nothing has arrived; never blocks.
    pub fn recv_all(&self) -> Vec<(Vec<u8>, SocketAddr)> {
        let mut out = Vec::new();
        let mut buf = [0u8; MAX_DATAGRAM];
        loop {
            match self.socket.recv_from(&mut buf) {
                Ok((n, from)) => out.push((buf[..n].to_vec(), from)),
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
            Message::Hello,
            Message::JoinAck {
                slot: 1,
                start_tick: 0,
            },
            Message::Input {
                slot: 0,
                base_tick: 42,
                inputs: vec![PlayerInput::NONE, PlayerInput { buttons: 5, move_x: -3, move_y: 120 }],
            },
            Message::Checksum {
                tick: 7,
                sum: 0xdeadbeef_cafebabe,
            },
            Message::Entity {
                packet: OutgoingPacket::Snapshot {
                    entity_id: 5,
                    state: vec![1, 2, 3, 4],
                },
            },
            Message::Entity {
                packet: OutgoingPacket::Delta {
                    entity_id: 5,
                    payload: vec![9, 9],
                },
            },
            Message::Entity {
                packet: OutgoingPacket::Despawn { entity_id: 5 },
            },
        ];
        for msg in messages {
            let bytes = msg.encode();
            assert!(bytes.len() <= MAX_DATAGRAM);
            assert_eq!(Message::decode(&bytes).unwrap(), msg);
        }
    }

    #[test]
    fn decoder_rejects_garbage_without_panicking() {
        assert!(Message::decode(&[]).is_err());
        assert!(Message::decode(b"SPK1").is_err());
        let mut bad_magic = Message::Hello.encode();
        bad_magic[0] = b'X';
        assert!(Message::decode(&bad_magic).is_err());
        let mut bad_version = Message::Hello.encode();
        bad_version[4] = 99;
        assert!(Message::decode(&bad_version).is_err());
        let mut bad_type = Message::Hello.encode();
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
        lying[11] = 8;
        assert!(Message::decode(&lying).is_err());
    }

    #[test]
    fn old_protocol_version_is_rejected_with_a_clear_error() {
        // A v1 peer (pre-Entity-message): its datagrams must be
        // rejected as a version mismatch, never silently misparsed.
        let mut v1_hello = Message::Hello.encode();
        v1_hello[4] = 1;
        let err = Message::decode(&v1_hello).unwrap_err();
        assert!(
            err.contains("unsupported protocol version: 1"),
            "v1 datagram must name the version, got: {err}"
        );
        assert!(is_version_mismatch_error(&err));
        // The current version still decodes.
        assert_eq!(Message::decode(&Message::Hello.encode()).unwrap(), Message::Hello);
        assert!(!is_version_mismatch_error("bad magic"));
        assert!(!is_version_mismatch_error("unknown message type: 77"));
    }

    #[test]
    fn garbage_entity_packets_are_rejected_without_panicking() {
        // Well-formed Entity message, garbage packet payload inside.
        let mut garbage = vec![MAGIC[0], MAGIC[1], MAGIC[2], MAGIC[3], PROTOCOL_VERSION, TYPE_ENTITY];
        garbage.extend_from_slice(&[99u8, 0, 0, 0, 0, 0, 0, 0, 0]); // unknown packet type
        assert!(Message::decode(&garbage).is_err());
        // Truncated entity payload.
        let full = Message::Entity {
            packet: OutgoingPacket::Delta {
                entity_id: 1,
                payload: vec![1, 2, 3],
            },
        }
        .encode();
        assert!(Message::decode(&full[..full.len() - 1]).is_err());
        // Entity datagram with no packet bytes at all.
        let bare = vec![MAGIC[0], MAGIC[1], MAGIC[2], MAGIC[3], PROTOCOL_VERSION, TYPE_ENTITY];
        assert!(Message::decode(&bare).is_err());
        // A valid entity packet still decodes.
        assert_eq!(Message::decode(&full).unwrap(), Message::Entity {
            packet: OutgoingPacket::Delta {
                entity_id: 1,
                payload: vec![1, 2, 3],
            },
        });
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
        a.send(&Message::Hello.encode()).unwrap();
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
        assert_eq!(Message::decode(&got[0].0).unwrap(), Message::Hello);
        assert!(b.recv_all().is_empty(), "second drain must be empty");
    }
}
