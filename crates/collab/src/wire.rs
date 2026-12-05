//! Wire protocol: one UDP datagram = one message.
//!
//! Layout (all integers little-endian):
//!
//! ```text
//! [magic "SPK2" (4B)] [version u8] [type u8] [JSON payload...]
//! ```
//!
//! * `Hello` (0): join request. Payload: `{"name": "...",
//!   "token": "..."}` (the joiner's display name + session
//!   token; `token` defaults to `""` for old senders). Re-sent
//!   until acknowledged. The host checks the token against its
//!   configured token (see
//!   [`SessionAuth`](crate::session::SessionAuth), re-exported
//!   from the netcode crate) and answers a mismatch with
//!   `AuthRejected` instead of `JoinAck`.
//! * `AuthRejected` (10): the host refused the join: the Hello's
//!   token did not match the host's configured token. Payload:
//!   `{"reason": "..."}` — a human-readable reason that never
//!   contains the token. The joiner records it and stops
//!   re-sending Hello until the token is corrected (see
//!   [`CollabSession::set_join_token`](crate::session::CollabSession::set_join_token)).
//!   Like the netcode handshake, the token travels in cleartext
//!   and is NOT encryption: it stops casual joiners on a LAN, not
//!   an attacker on the path. Full DTLS is the follow-up; internet
//!   play must NOT be claimed secure on this handshake alone.
//! * `JoinAck` (1): host accepts the joiner. Payload:
//!   `{"host_name": "...", "project_name": "...",
//!   "object_count": N}`. The project itself follows as a
//!   `Snapshot` — the ack alone never replaces anything.
//! * `SnapshotStart` (2) / `SnapshotChunk` (7): the host's full
//!   project JSON, split into small pieces. The reused netcode
//!   transport receives into a 1024-byte buffer, so a whole project
//!   (the example scene is already ~8 KB) can never travel as one
//!   datagram — the snapshot is chunked (see
//!   [`split_snapshot`]) and reassembled by the joiner. The joiner
//!   holds the reassembled project as a *pending offer* until the
//!   user explicitly accepts it in the panel (see
//!   `CollabSession::accept_join`); declining discards it and the
//!   local project is untouched.
//! * `Op` (3): one project op, as `{"op": {...}}` (see `op::Op`).
//!   The sender transmits each op once and retransmits it until
//!   the peer acknowledges it with `OpAck` (or a retry cap is hit
//!   — see [`CollabSession::stats`](crate::session::CollabSession::stats));
//!   the receiver dedupes on `(origin, seq)`, so a retransmitted
//!   op applies nothing twice.
//! * `OpAck` (8): acknowledgement of one op, as
//!   `{"origin": "...", "seq": N}`. The sender clears the op from
//!   its pending set on receipt; unacknowledged ops are retried
//!   on a timer until the cap, then reported (never silently
//!   dropped).
//! * `ChunkAck` (9): acknowledgement of one snapshot chunk, as
//!   `{"transfer_id": N, "index": M}`. The host retransmits
//!   unacknowledged chunks (re-sending `SnapshotStart` first, so
//!   a lost start cannot strand the transfer) until acked or the
//!   retry cap, then reports.
//! * `Presence` (4): `{"peer_id": "...", "name": "...",
//!   "selected_object": "..."|null}`.
//! * `Joined` (5): the joiner accepted the snapshot and is ready
//!   for ops. Payload: `{"peer_id": "...", "name": "..."}`. The
//!   host ignores ops from a joiner until this arrives.
//! * `Bye` (6): the peer is leaving. Payload: `{"peer_id": "..."}`.
//!
//! Every decoder rejects short/truncated/garbage input with an
//! error string instead of panicking: anything can arrive on a UDP
//! socket. The largest datagram accepted is [`MAX_DATAGRAM`]
//! (1024 bytes — the netcode transport's receive buffer; chunks
//! are sized to fit it with room to spare).

use crate::op::Op;
use serde::{Deserialize, Serialize};

/// Wire magic: "SPK2" (STANBEYOND Spark collaboration, protocol 1).
pub const MAGIC: [u8; 4] = *b"SPK2";
/// Protocol version. Bump when the message layout changes.
pub const PROTOCOL_VERSION: u8 = 1;
/// Largest datagram this layer will send or accept. Matches the
/// netcode transport's 1024-byte receive buffer: anything larger
/// would arrive truncated and fail decode, so the snapshot is
/// chunked instead (see [`split_snapshot`]).
pub const MAX_DATAGRAM: usize = 1024;
/// Legacy redundancy count: the pre-Phase-2b sender transmitted
/// each op this many times with no acknowledgement. The sender now
/// uses ack/retry instead (one send + `OpAck`, retransmit until
/// acked or the retry cap — see `session.rs`); this constant is
/// retained only for the pre-ready dedupe test, which delivers one
/// op this many times by hand. Do not use it to send.
pub const OP_REDUNDANCY: usize = 3;
/// Snapshot chunk size in characters. A chunk message carries at
/// most this many chars of project JSON plus ~120 bytes of framing,
/// so the encoded datagram stays well under [`MAX_DATAGRAM`]
/// (JSON escaping can expand a char, hence the margin).
pub const SNAPSHOT_CHUNK_CHARS: usize = 700;
/// Largest snapshot the joiner will reassemble (10 MB of project
/// JSON — far above any real project; a bigger claim is rejected
/// rather than buffered without bound).
pub const MAX_SNAPSHOT_BYTES: usize = 10_000_000;

/// Split a snapshot (project JSON) into [`SNAPSHOT_CHUNK_CHARS`]
/// pieces, split only on UTF-8 char boundaries. The pieces
/// concatenate back to the original string, in order.
pub fn split_snapshot(project_json: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut start = 0;
    while start < project_json.len() {
        let mut end = (start + SNAPSHOT_CHUNK_CHARS).min(project_json.len());
        while end < project_json.len() && !project_json.is_char_boundary(end) {
            end -= 1;
        }
        out.push(project_json[start..end].to_string());
        start = end;
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

const TYPE_HELLO: u8 = 0;
const TYPE_JOIN_ACK: u8 = 1;
const TYPE_SNAPSHOT_START: u8 = 2;
const TYPE_OP: u8 = 3;
const TYPE_PRESENCE: u8 = 4;
const TYPE_JOINED: u8 = 5;
const TYPE_BYE: u8 = 6;
const TYPE_SNAPSHOT_CHUNK: u8 = 7;
const TYPE_OP_ACK: u8 = 8;
const TYPE_CHUNK_ACK: u8 = 9;
const TYPE_AUTH_REJECTED: u8 = 10;

/// One decoded message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CollabMessage {
    Hello {
        name: String,
        /// Session token (empty when the joiner has none). Old
        /// senders omit it; it defaults to `""`.
        #[serde(default)]
        token: String,
    },
    /// The host refused the join: the Hello's token did not match
    /// the host's configured token. `reason` never contains the token.
    AuthRejected {
        reason: String,
    },
    JoinAck {
        host_name: String,
        project_name: String,
        object_count: usize,
    },
    SnapshotStart {
        transfer_id: u64,
        total_chunks: u32,
        total_bytes: usize,
    },
    SnapshotChunk {
        transfer_id: u64,
        index: u32,
        total: u32,
        chunk: String,
    },
    Op {
        op: Op,
    },
    /// Acknowledgement of one op: `(origin, seq)` from the op
    /// being acked. Idempotent — acking a duplicate is harmless.
    OpAck {
        origin: String,
        seq: u64,
    },
    /// Acknowledgement of one snapshot chunk.
    ChunkAck {
        transfer_id: u64,
        index: u32,
    },
    Presence {
        peer_id: String,
        name: String,
        selected_object: Option<String>,
    },
    Joined {
        peer_id: String,
        name: String,
    },
    Bye {
        peer_id: String,
    },
}

impl CollabMessage {
    fn type_byte(&self) -> u8 {
        match self {
            CollabMessage::Hello { .. } => TYPE_HELLO,
            CollabMessage::AuthRejected { .. } => TYPE_AUTH_REJECTED,
            CollabMessage::JoinAck { .. } => TYPE_JOIN_ACK,
            CollabMessage::SnapshotStart { .. } => TYPE_SNAPSHOT_START,
            CollabMessage::SnapshotChunk { .. } => TYPE_SNAPSHOT_CHUNK,
            CollabMessage::Op { .. } => TYPE_OP,
            CollabMessage::OpAck { .. } => TYPE_OP_ACK,
            CollabMessage::ChunkAck { .. } => TYPE_CHUNK_ACK,
            CollabMessage::Presence { .. } => TYPE_PRESENCE,
            CollabMessage::Joined { .. } => TYPE_JOINED,
            CollabMessage::Bye { .. } => TYPE_BYE,
        }
    }

    /// Encode to datagram bytes.
    pub fn encode(&self) -> Result<Vec<u8>, String> {
        let payload =
            serde_json::to_vec(self).map_err(|e| format!("message serialize failed: {e}"))?;
        let mut out = Vec::with_capacity(6 + payload.len());
        out.extend_from_slice(&MAGIC);
        out.push(PROTOCOL_VERSION);
        out.push(self.type_byte());
        out.extend_from_slice(&payload);
        if out.len() > MAX_DATAGRAM {
            return Err(format!(
                "datagram too large: {} bytes (max {MAX_DATAGRAM})",
                out.len()
            ));
        }
        Ok(out)
    }

    /// Decode datagram bytes. `Err` on bad magic, bad version,
    /// unknown type, oversize, or bad JSON — never a panic.
    pub fn decode(bytes: &[u8]) -> Result<CollabMessage, String> {
        if bytes.len() > MAX_DATAGRAM {
            return Err(format!(
                "datagram too large: {} bytes (max {MAX_DATAGRAM})",
                bytes.len()
            ));
        }
        if bytes.len() < 6 {
            return Err(format!("datagram too short: {} bytes", bytes.len()));
        }
        if bytes[0..4] != MAGIC {
            return Err("bad magic".to_string());
        }
        if bytes[4] != PROTOCOL_VERSION {
            return Err(format!("unsupported protocol version: {}", bytes[4]));
        }
        let ty = bytes[5];
        if !matches!(
            ty,
            TYPE_HELLO
                | TYPE_AUTH_REJECTED
                | TYPE_JOIN_ACK
                | TYPE_SNAPSHOT_START
                | TYPE_SNAPSHOT_CHUNK
                | TYPE_OP
                | TYPE_OP_ACK
                | TYPE_CHUNK_ACK
                | TYPE_PRESENCE
                | TYPE_JOINED
                | TYPE_BYE
        ) {
            return Err(format!("unknown message type: {ty}"));
        }
        let msg: CollabMessage = serde_json::from_slice(&bytes[6..])
            .map_err(|e| format!("message parse failed: {e}"))?;
        if msg.type_byte() != ty {
            return Err("message type byte disagrees with payload".to_string());
        }
        Ok(msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::op::OpKind;
    use engine_core::Vec3;
    use serde_json::json;

    #[test]
    fn messages_round_trip_exactly() {
        let op = Op {
            seq: 1,
            lamport: 1,
            origin: "alice".to_string(),
            scene: 0,
            kind: OpKind::MoveObject {
                id: "obj-coin".to_string(),
                position: Vec3::new(1.0, 2.0, 3.0),
            },
        };
        let messages = vec![
            CollabMessage::Hello {
                name: "Bob".to_string(),
                token: "spark-7f3a".to_string(),
            },
            CollabMessage::Hello {
                name: "Bob".to_string(),
                token: String::new(),
            },
            CollabMessage::AuthRejected {
                reason: "authentication failed: token mismatch".to_string(),
            },
            CollabMessage::JoinAck {
                host_name: "Alice".to_string(),
                project_name: "Game".to_string(),
                object_count: 2,
            },
            CollabMessage::SnapshotStart {
                transfer_id: 7,
                total_chunks: 3,
                total_bytes: 1500,
            },
            CollabMessage::SnapshotChunk {
                transfer_id: 7,
                index: 1,
                total: 3,
                chunk: "{\"format\":".to_string(),
            },
            CollabMessage::Op { op },
            CollabMessage::OpAck {
                origin: "alice".to_string(),
                seq: 1,
            },
            CollabMessage::ChunkAck {
                transfer_id: 7,
                index: 1,
            },
            CollabMessage::Presence {
                peer_id: "bob-1".to_string(),
                name: "Bob".to_string(),
                selected_object: Some("obj-coin".to_string()),
            },
            CollabMessage::Joined {
                peer_id: "bob-1".to_string(),
                name: "Bob".to_string(),
            },
            CollabMessage::Bye {
                peer_id: "bob-1".to_string(),
            },
        ];
        for msg in messages {
            let bytes = msg.encode().unwrap();
            assert!(bytes.len() <= MAX_DATAGRAM);
            assert_eq!(CollabMessage::decode(&bytes).unwrap(), msg);
        }
    }

    #[test]
    fn decoder_rejects_garbage_without_panicking() {
        assert!(CollabMessage::decode(&[]).is_err());
        assert!(CollabMessage::decode(b"SPK2").is_err());
        let mut bad_magic = CollabMessage::Hello {
            name: "Bob".to_string(),
            token: String::new(),
        }
        .encode()
        .unwrap();
        bad_magic[0] = b'X';
        assert!(CollabMessage::decode(&bad_magic).is_err());
        let mut bad_version = CollabMessage::Hello {
            name: "Bob".to_string(),
            token: String::new(),
        }
        .encode()
        .unwrap();
        bad_version[4] = 99;
        assert!(CollabMessage::decode(&bad_version).is_err());
        let mut bad_type = CollabMessage::Hello {
            name: "Bob".to_string(),
            token: String::new(),
        }
        .encode()
        .unwrap();
        bad_type[5] = 77;
        assert!(CollabMessage::decode(&bad_type).is_err());
        // Truncated payload.
        let full = CollabMessage::Hello {
            name: "Bob".to_string(),
            token: String::new(),
        }
        .encode()
        .unwrap();
        assert!(CollabMessage::decode(&full[..full.len() - 2]).is_err());
        // Type byte disagrees with the payload's tag.
        let mut lying = CollabMessage::Hello {
            name: "Bob".to_string(),
            token: String::new(),
        }
        .encode()
        .unwrap();
        lying[5] = TYPE_BYE;
        assert!(CollabMessage::decode(&lying).is_err());
        // Oversize datagram.
        let big = vec![b'x'; MAX_DATAGRAM + 1];
        assert!(CollabMessage::decode(&big).is_err());
        // A chunk that would exceed the datagram cap is refused
        // at encode time, not sent truncated.
        let huge = CollabMessage::SnapshotChunk {
            transfer_id: 1,
            index: 0,
            total: 1,
            chunk: "x".repeat(MAX_DATAGRAM),
        };
        assert!(huge.encode().is_err());
        let _ = json!(null);
    }

    #[test]
    fn split_snapshot_round_trips_including_unicode() {
        // ASCII, multi-byte, and empty inputs all reassemble.
        for original in [
            String::new(),
            "{}".to_string(),
            "x".repeat(5000),
            "héllo wörld — ünïcode 🎮".repeat(200),
        ] {
            let chunks = split_snapshot(&original);
            assert!(!chunks.is_empty());
            assert!(chunks
                .iter()
                .all(|c| c.chars().count() <= SNAPSHOT_CHUNK_CHARS));
            let joined: String = chunks.concat();
            assert_eq!(joined, original);
            // Every chunk message fits the datagram cap.
            for (i, chunk) in chunks.iter().enumerate() {
                let msg = CollabMessage::SnapshotChunk {
                    transfer_id: 1,
                    index: i as u32,
                    total: chunks.len() as u32,
                    chunk: chunk.clone(),
                };
                assert!(msg.encode().unwrap().len() <= MAX_DATAGRAM);
            }
        }
    }
}
