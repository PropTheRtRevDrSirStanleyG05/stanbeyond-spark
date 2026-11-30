//! STANBEYOND Spark — item 56: multiplayer interest management.
//!
//! Only network the part of the world each player is near. This is a
//! **filter stage between the simulation and the transport**: the host
//! runs one [`InterestFilter`] per session, and once per tick, per
//! player, it decides which entity updates that player actually
//! receives.
//!
//! ## The interest model
//!
//! * Each player has an **area of interest**: a circle of radius
//!   `radius_m` (the view distance) around the player's (x, z)
//!   position, set from a dropdown per game — see [`InterestPreset`].
//!   The default is **Standard, 50 m**. The boundary is **inclusive**:
//!   an entity exactly at the radius is inside the interest set.
//! * The circle is evaluated in two stages. First a **coarse
//!   chunk stage**: the world-streaming chunk grid (64 m chunks,
//!   [`world_streaming::DEFAULT_CHUNK_SIZE`]) gives the set of chunks
//!   intersecting the circle ([`InterestSet::relevant_chunks`]) —
//!   regions are sets of chunks, so a region is relevant exactly when
//!   one of its chunks is ([`region_is_relevant`]). Then a **radius
//!   refinement**: each entity is tested by exact Euclidean distance
//!   to the player. The chunk stage is what keeps the per-tick work
//!   proportional to the neighbourhood, not the world.
//! * An entity **crossing the boundary inward gets a full-state
//!   snapshot** ([`OutgoingPacket::Snapshot`]), never a trickle of
//!   deltas: the receiver has no prior state. The sender retries that
//!   snapshot every 10 ticks until its exact sequence is acknowledged,
//!   with deltas withheld while it is in flight. Once acknowledged, a
//!   full keyframe is sent every 60 ticks; entities otherwise get one
//!   [`OutgoingPacket::Delta`] per tick. An entity crossing outward
//!   gets one [`OutgoingPacket::Despawn`] and then nothing.
//!   An entity outside the set produces **zero bytes** for that
//!   player.
//! * `exit_margin_m` (default 0) is hysteresis: an entity leaves
//!   only past `radius + margin`, so an entity hovering exactly on
//!   the boundary does not flap in and out every tick. Games that
//!   want the exact-boundary rule leave it at 0.
//!
//! ## What interest filtering NEVER touches (rollback safety)
//!
//! Interest filtering applies **only** to the auxiliary entity-update
//! channel — the replication of non-player entities (NPCs, props,
//! projectiles) on top of the deterministic simulation. It **never**
//! drops, delays, or reorders:
//!
//! * **player inputs** ([`crate::input::PlayerInput`]) — every input
//!   for every tick reaches every peer, confirmed or predicted, or
//!   rollback cannot resimulate;
//! * **checksums** — every tick's checksum flows, or desync
//!   detection goes blind;
//! * **sim state / snapshots** — the rollback ring is whole-world.
//!
//! The gate is [`ReplicationChannel::may_filter`]: `Input` and
//! `Checksum` return `false`, only `EntityUpdate` returns `true`.
//! The filter's own API cannot even express an input or a checksum —
//! it only ever sees [`TrackedEntity`] values — so a caller cannot
//! accidentally route rollback-critical traffic through it. The
//! two-player rollback test in `tests/interest_rollback.rs` proves
//! the point: with filtering ON, both sides still converge to
//! identical per-tick checksums.
//!
//! ## Bandwidth accounting (profiler seam)
//!
//! Every [`InterestFilter`] keeps per-player [`BandwidthStats`]:
//! bytes sent this tick, per-tick average, peak, and counts of
//! deltas / snapshots / despawns / suppressed updates. The profiler
//! reads [`InterestFilter::bandwidth`] and shows
//! `bytes_per_tick_avg` (and `bytes_per_second`, avg × 60) per
//! player. All numbers are measured from the packets actually
//! produced — a suppressed entity contributes exactly 0 bytes.
//!
//! ## Editor wiring
//!
//! The editor adopts [`InterestPanelState`]: an enable checkbox, a
//! radius dropdown ([`InterestPreset::dropdown_labels`]), and a
//! status line fed from [`BandwidthStats`] once per second. No node
//! graph — dropdowns and checkboxes only, per the engine rules.
//!
//! No new external dependencies: std plus the in-workspace
//! `world-streaming` crate (MIT OR Apache-2.0, same as the
//! workspace) for the chunk grid.

use std::collections::{BTreeSet, HashMap, VecDeque};
use world_streaming::{ChunkId, DEFAULT_CHUNK_SIZE};

/// Default view distance in metres (Standard preset).
pub const DEFAULT_RADIUS_M: f64 = 50.0;
/// Default exit hysteresis in metres (0 = exact-boundary rule).
pub const DEFAULT_EXIT_MARGIN_M: f64 = 0.0;
/// Maximum bounding-box candidates for one exact chunk-interest query.
const MAX_RELEVANT_CHUNK_CANDIDATES: u128 = 65_536;

/// Radius dropdown values for the editor / per-game config.
/// The radius is the view distance: the host only sends entity
/// updates for entities within this distance of the player.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum InterestPreset {
    /// 25 m — small arenas, dense interiors.
    Close,
    /// 50 m — the default.
    Standard,
    /// 100 m — open fields, towns.
    Far,
    /// 200 m — open worlds, vehicles.
    VeryFar,
    /// A game-specific radius in metres (must be > 0).
    Custom(f64),
}

impl InterestPreset {
    /// The radius in metres for this preset.
    pub fn radius_m(self) -> f64 {
        match self {
            InterestPreset::Close => 25.0,
            InterestPreset::Standard => 50.0,
            InterestPreset::Far => 100.0,
            InterestPreset::VeryFar => 200.0,
            InterestPreset::Custom(r) => r,
        }
    }

    /// The dropdown labels, in order. The editor renders these
    /// verbatim; [`from_dropdown_label`](Self::from_dropdown_label)
    /// parses a selection back.
    pub fn dropdown_labels() -> [&'static str; 4] {
        [
            "Close (25 m)",
            "Standard (50 m)",
            "Far (100 m)",
            "Very far (200 m)",
        ]
    }

    /// Parse a dropdown label back to a preset. `None` for anything
    /// else (a custom radius is set numerically, not from the
    /// dropdown).
    pub fn from_dropdown_label(label: &str) -> Option<Self> {
        match label {
            "Close (25 m)" => Some(InterestPreset::Close),
            "Standard (50 m)" => Some(InterestPreset::Standard),
            "Far (100 m)" => Some(InterestPreset::Far),
            "Very far (200 m)" => Some(InterestPreset::VeryFar),
            _ => None,
        }
    }

    /// The dropdown label for this preset (`None` for `Custom`).
    pub fn dropdown_label(self) -> Option<&'static str> {
        match self {
            InterestPreset::Close => Some("Close (25 m)"),
            InterestPreset::Standard => Some("Standard (50 m)"),
            InterestPreset::Far => Some("Far (100 m)"),
            InterestPreset::VeryFar => Some("Very far (200 m)"),
            InterestPreset::Custom(_) => None,
        }
    }
}

impl Default for InterestPreset {
    fn default() -> Self {
        InterestPreset::Standard
    }
}

/// Per-game interest configuration: radius + exit hysteresis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InterestConfig {
    /// View distance in metres. Must be > 0.
    pub radius_m: f64,
    /// Exit hysteresis in metres (>= 0): an entity leaves only past
    /// `radius_m + exit_margin_m`.
    pub exit_margin_m: f64,
}

impl InterestConfig {
    pub fn new(radius_m: f64) -> Result<Self, String> {
        Self::with_margin(radius_m, DEFAULT_EXIT_MARGIN_M)
    }

    pub fn with_margin(radius_m: f64, exit_margin_m: f64) -> Result<Self, String> {
        if !radius_m.is_finite() || radius_m <= 0.0 {
            return Err(format!(
                "interest radius must be positive and finite, got {radius_m}"
            ));
        }
        if !exit_margin_m.is_finite() || exit_margin_m < 0.0 {
            return Err(format!(
                "exit margin must be >= 0 and finite, got {exit_margin_m}"
            ));
        }
        if !(radius_m + exit_margin_m).is_finite() {
            return Err(format!(
                "interest radius plus exit margin must be finite, got {radius_m} + {exit_margin_m}"
            ));
        }
        Ok(Self {
            radius_m,
            exit_margin_m,
        })
    }

    pub fn from_preset(preset: InterestPreset) -> Result<Self, String> {
        Self::new(preset.radius_m())
    }

    /// Radius used for the exit test (radius + hysteresis).
    pub fn exit_radius_m(self) -> f64 {
        self.radius_m + self.exit_margin_m
    }
}

impl Default for InterestConfig {
    fn default() -> Self {
        Self {
            radius_m: DEFAULT_RADIUS_M,
            exit_margin_m: DEFAULT_EXIT_MARGIN_M,
        }
    }
}

/// One entity as the interest stage sees it: an id and an (x, z)
/// world position. Vertical (y) distance is ignored — the chunk
/// grid is an (x, z) grid, and view distance is horizontal.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InterestEntity {
    pub id: u32,
    pub x: f64,
    pub z: f64,
}

impl InterestEntity {
    pub fn new(id: u32, x: f64, z: f64) -> Self {
        Self { id, x, z }
    }

    /// Squared distance to a point (avoids a sqrt). This can overflow
    /// for large coordinate differences; use [`distance_to`](Self::distance_to)
    /// when comparing against a finite radius.
    pub fn dist2_to(&self, x: f64, z: f64) -> f64 {
        let dx = self.x - x;
        let dz = self.z - z;
        dx * dx + dz * dz
    }

    /// Distance to a point using a scaled hypot operation to avoid
    /// overflowing when squaring large, finite coordinate differences.
    pub fn distance_to(&self, x: f64, z: f64) -> f64 {
        (self.x - x).hypot(self.z - z)
    }
}

/// What one [`InterestSet::update`] call changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InterestDelta {
    /// Entities that entered the set this update (need a snapshot).
    pub entered: Vec<u32>,
    /// Entities that left the set this update (need a despawn).
    pub exited: Vec<u32>,
}

impl InterestDelta {
    pub fn is_empty(&self) -> bool {
        self.entered.is_empty() && self.exited.is_empty()
    }
}

/// One player's interest set: the entities currently inside that
/// player's area of interest, maintained across ticks.
#[derive(Debug, Clone)]
pub struct InterestSet {
    player: usize,
    config: InterestConfig,
    /// Player position (x, z), updated per tick.
    position: (f64, f64),
    /// Ids currently inside the set, sorted for deterministic output.
    members: BTreeSet<u32>,
}

impl InterestSet {
    pub fn new(player: usize, config: InterestConfig) -> Self {
        Self {
            player,
            config,
            position: (0.0, 0.0),
            members: BTreeSet::new(),
        }
    }

    pub fn player(&self) -> usize {
        self.player
    }

    pub fn config(&self) -> InterestConfig {
        self.config
    }

    pub fn set_config(&mut self, config: InterestConfig) {
        self.config = config;
    }

    pub fn position(&self) -> (f64, f64) {
        self.position
    }

    /// Current members, sorted by id.
    pub fn members(&self) -> Vec<u32> {
        self.members.iter().copied().collect()
    }

    pub fn contains(&self, entity_id: u32) -> bool {
        self.members.contains(&entity_id)
    }

    pub fn len(&self) -> usize {
        self.members.len()
    }

    pub fn is_empty(&self) -> bool {
        self.members.is_empty()
    }

    /// Add one entity id directly (no position test — the caller has
    /// already decided it is relevant). Returns `true` when it was
    /// newly added.
    pub fn add(&mut self, entity_id: u32) -> bool {
        self.members.insert(entity_id)
    }

    /// Remove one entity id directly. Returns `true` when it was present.
    pub fn remove(&mut self, entity_id: u32) -> bool {
        self.members.remove(&entity_id)
    }

    /// Is this entity inside the player's area of interest right now
    /// (radius test only — entry uses `radius_m`, exit uses
    /// `radius_m + exit_margin_m`, so a member hovering on the
    /// boundary stays in until it passes the exit radius)?
    /// The boundary is inclusive: distance exactly equal to the
    /// radius counts as inside.
    pub fn is_relevant(&self, entity: &InterestEntity) -> bool {
        let r = if self.members.contains(&entity.id) {
            self.config.exit_radius_m()
        } else {
            self.config.radius_m
        };
        if !r.is_finite() || r <= 0.0 {
            return false;
        }
        let distance = entity.distance_to(self.position.0, self.position.1);
        distance.is_finite() && distance <= r
    }

    /// Recompute the set from the player's new position and the full
    /// entity list. Returns what entered and what left. Call once
    /// per tick, per player, before filtering that tick's updates.
    /// Duplicate entity ids are treated as one member.
    /// Non-finite positions are ignored without changing the last valid
    /// position or membership.
    pub fn update(&mut self, position: (f64, f64), entities: &[InterestEntity]) -> InterestDelta {
        if !position.0.is_finite() || !position.1.is_finite() {
            return InterestDelta::default();
        }
        self.position = position;
        let mut entered = Vec::new();
        let mut exited = Vec::new();
        let mut next: BTreeSet<u32> = BTreeSet::new();
        for entity in entities {
            if self.is_relevant(entity) {
                let newly_inserted = next.insert(entity.id);
                if newly_inserted && !self.members.contains(&entity.id) {
                    entered.push(entity.id);
                }
            }
        }
        for id in &self.members {
            if !next.contains(id) {
                exited.push(*id);
            }
        }
        self.members = next;
        InterestDelta { entered, exited }
    }

    /// The entities in `entities` that are currently relevant to
    /// this player, in id order. (A read-only view of the set
    /// intersected with the supplied list.)
    pub fn relevant_entities(&self, entities: &[InterestEntity]) -> Vec<u32> {
        let mut out: Vec<u32> = entities
            .iter()
            .filter(|e| self.members.contains(&e.id))
            .map(|e| e.id)
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Coarse chunk stage: the world-streaming chunks intersecting
    /// the player's interest circle. A chunk is included when the
    /// closest point of its 64 m square to the player is within the
    /// radius. The caller refines with the exact radius test per
    /// entity ([`is_relevant`](Self::is_relevant)) — the chunk set
    /// only bounds the work, it never decides membership.
    /// Returns an error for non-finite or unrepresentable chunk bounds, or
    /// queries exceeding the bounded candidate budget.
    pub fn relevant_chunks(&self) -> Result<BTreeSet<ChunkId>, String> {
        relevant_chunks_for(self.position, self.config.radius_m)
    }
}

/// Chunks intersecting a circle of `radius_m` around `position`.
/// Pure function, so the chunk stage is testable without a set. Returns an
/// error rather than scanning an unbounded number of chunks, accepting
/// non-finite inputs, or silently saturating unrepresentable chunk bounds.
pub fn relevant_chunks_for(
    position: (f64, f64),
    radius_m: f64,
) -> Result<BTreeSet<ChunkId>, String> {
    let mut out = BTreeSet::new();
    if !radius_m.is_finite() || radius_m <= 0.0 {
        return Err("interest radius must be positive and finite".to_string());
    }
    let (px, pz) = position;
    if !px.is_finite() || !pz.is_finite() {
        return Err("interest position must be finite".to_string());
    }
    let size = DEFAULT_CHUNK_SIZE;
    let min_cx_f = ((px - radius_m) / size).floor();
    let max_cx_f = ((px + radius_m) / size).floor();
    let min_cz_f = ((pz - radius_m) / size).floor();
    let max_cz_f = ((pz + radius_m) / size).floor();
    let min_chunk = f64::from(i32::MIN);
    let max_chunk = f64::from(i32::MAX);
    if [min_cx_f, max_cx_f, min_cz_f, max_cz_f]
        .iter()
        .any(|bound| !bound.is_finite() || *bound < min_chunk || *bound > max_chunk)
    {
        return Err("interest query exceeds representable chunk coordinates".to_string());
    }
    let min_cx = min_cx_f as i32;
    let max_cx = max_cx_f as i32;
    let min_cz = min_cz_f as i32;
    let max_cz = max_cz_f as i32;
    let candidates_x = (i64::from(max_cx) - i64::from(min_cx) + 1) as u128;
    let candidates_z = (i64::from(max_cz) - i64::from(min_cz) + 1) as u128;
    let candidates = candidates_x * candidates_z;
    if candidates > MAX_RELEVANT_CHUNK_CANDIDATES {
        return Err(format!(
            "interest query spans {candidates} chunk candidates; maximum is {MAX_RELEVANT_CHUNK_CANDIDATES}"
        ));
    }
    for cx in min_cx..=max_cx {
        for cz in min_cz..=max_cz {
            let id = ChunkId::new(cx, cz);
            let (min_x, min_z, max_x, max_z) = id.bounds(size);
            // Closest point of the chunk square to the player.
            let cx_closest = px.clamp(min_x, max_x);
            let cz_closest = pz.clamp(min_z, max_z);
            let dx = px - cx_closest;
            let dz = pz - cz_closest;
            if dx.hypot(dz) <= radius_m {
                out.insert(id);
            }
        }
    }
    Ok(out)
}

/// Region relevance: a region (a set of chunks — see the `regions`
/// crate, where a region is exactly a named chunk set) is relevant
/// to a player when any of its chunks is in the player's
/// [`InterestSet::relevant_chunks`] set. The caller passes the
/// region's chunks (from `RegionManager::region_chunks`); this
/// function needs no `regions` dependency.
pub fn region_is_relevant(region_chunks: &[ChunkId], interest_chunks: &BTreeSet<ChunkId>) -> bool {
    region_chunks.iter().any(|c| interest_chunks.contains(c))
}

/// One entity's replication data for a tick: its position (for the
/// radius test), its delta payload for this tick, and its full
/// state (sent as a snapshot when it enters a player's set).
#[derive(Debug, Clone, PartialEq)]
pub struct TrackedEntity {
    pub id: u32,
    pub x: f64,
    pub z: f64,
    /// This tick's delta bytes (e.g. changed fields only).
    pub delta: Vec<u8>,
    /// Full authoritative state bytes (sent on entry).
    pub snapshot: Vec<u8>,
}

impl TrackedEntity {
    pub fn new(id: u32, x: f64, z: f64, delta: Vec<u8>, snapshot: Vec<u8>) -> Self {
        Self {
            id,
            x,
            z,
            delta,
            snapshot,
        }
    }

    pub fn as_interest_entity(&self) -> InterestEntity {
        InterestEntity::new(self.id, self.x, self.z)
    }
}

/// One packet the filter emits for one player. Wire format
/// (`encode` / `decode`): `[type u8] [entity id u32 LE]
/// [sequence u64 LE] [payload len u32 LE] [payload...]`; type 1 = Delta,
/// 2 = Snapshot, 3 = Despawn (empty payload). The header is 17 bytes.
/// Sequences let the receiver discard duplicate or reordered packets.
/// These packets travel on the entity-replication channel only — never
/// on the input or checksum paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutgoingPacket {
    /// Changed fields for an entity already in the player's set.
    Delta {
        entity_id: u32,
        sequence: u64,
        payload: Vec<u8>,
    },
    /// Full authoritative state for an entity that just entered the
    /// player's set or for a periodic/retransmitted keyframe.
    Snapshot {
        entity_id: u32,
        sequence: u64,
        state: Vec<u8>,
    },
    /// The entity left the player's set: stop rendering/tracking it.
    Despawn { entity_id: u32, sequence: u64 },
}

fn checked_payload_len_field(len: u64) -> Result<[u8; 4], String> {
    let len =
        u32::try_from(len).map_err(|_| format!("payload length exceeds u32 wire limit: {len}"))?;
    Ok(len.to_le_bytes())
}

impl OutgoingPacket {
    pub const HEADER_LEN: usize = 17;

    pub fn entity_id(&self) -> u32 {
        match self {
            OutgoingPacket::Delta { entity_id, .. }
            | OutgoingPacket::Snapshot { entity_id, .. }
            | OutgoingPacket::Despawn { entity_id, .. } => *entity_id,
        }
    }

    pub fn sequence(&self) -> u64 {
        match self {
            OutgoingPacket::Delta { sequence, .. }
            | OutgoingPacket::Snapshot { sequence, .. }
            | OutgoingPacket::Despawn { sequence, .. } => *sequence,
        }
    }

    /// Encoded byte length (header + payload): what the bandwidth
    /// accounting charges for this packet.
    pub fn encoded_len(&self) -> usize {
        let payload = match self {
            OutgoingPacket::Delta { payload, .. } => payload.len(),
            OutgoingPacket::Snapshot { state, .. } => state.len(),
            OutgoingPacket::Despawn { .. } => 0,
        };
        Self::HEADER_LEN + payload
    }

    /// Encode a packet whose payload length fits the wire format.
    /// Prefer [`try_encode`](Self::try_encode) when the payload size is
    /// not already bounded.
    pub fn encode(&self) -> Vec<u8> {
        self.try_encode()
            .expect("entity packet payload length does not fit the wire format")
    }

    pub fn try_encode(&self) -> Result<Vec<u8>, String> {
        let (ty, payload): (u8, &[u8]) = match self {
            OutgoingPacket::Delta { payload, .. } => (1, payload),
            OutgoingPacket::Snapshot { state, .. } => (2, state),
            OutgoingPacket::Despawn { .. } => (3, &[]),
        };
        let len = u64::try_from(payload.len())
            .map_err(|_| "payload length exceeds the u64 address space".to_string())?;
        let len_field = checked_payload_len_field(len)?;
        let mut out = Vec::with_capacity(self.encoded_len());
        out.push(ty);
        out.extend_from_slice(&self.entity_id().to_le_bytes());
        out.extend_from_slice(&self.sequence().to_le_bytes());
        out.extend_from_slice(&len_field);
        out.extend_from_slice(payload);
        Ok(out)
    }

    /// Decode. `Err` on a bad type, a truncated payload, or trailing
    /// bytes — never a panic.
    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < Self::HEADER_LEN {
            return Err(format!("packet too short: {} bytes", bytes.len()));
        }
        let ty = bytes[0];
        let entity_id = u32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
        let sequence = u64::from_le_bytes([
            bytes[5], bytes[6], bytes[7], bytes[8], bytes[9], bytes[10], bytes[11], bytes[12],
        ]);
        let len = u32::from_le_bytes([bytes[13], bytes[14], bytes[15], bytes[16]]) as usize;
        if bytes.len() != Self::HEADER_LEN + len {
            return Err(format!(
                "packet length mismatch: {} bytes for a {len}-byte payload",
                bytes.len()
            ));
        }
        let payload = bytes[Self::HEADER_LEN..].to_vec();
        match ty {
            1 => Ok(OutgoingPacket::Delta {
                entity_id,
                sequence,
                payload,
            }),
            2 => Ok(OutgoingPacket::Snapshot {
                entity_id,
                sequence,
                state: payload,
            }),
            3 => {
                if len != 0 {
                    return Err("Despawn must have an empty payload".to_string());
                }
                Ok(OutgoingPacket::Despawn {
                    entity_id,
                    sequence,
                })
            }
            other => Err(format!("unknown packet type: {other}")),
        }
    }
}

/// What [`InterestFilter::filter_tick`] produced for one player.
#[derive(Debug, Clone, Default)]
pub struct FilteredTick {
    /// Packets to send to this player this tick, in id order
    /// (snapshots for entered entities, deltas for members,
    /// despawns for exited entities).
    pub packets: Vec<OutgoingPacket>,
    /// Total encoded bytes of `packets` (what the bandwidth
    /// accounting charges for this tick).
    pub bytes_sent: usize,
    pub deltas: usize,
    pub snapshots: usize,
    pub despawns: usize,
    /// Entities suppressed this tick (outside the set): 0 bytes each.
    pub suppressed: usize,
}

impl FilteredTick {
    pub fn is_empty(&self) -> bool {
        self.packets.is_empty()
    }
}

/// Bandwidth accounting for one player, for the profiler.
/// Every number is measured from the packets actually produced:
/// a suppressed entity contributes exactly 0 bytes.
#[derive(Debug, Clone, Default)]
pub struct BandwidthStats {
    /// Total entity-replication bytes sent to this player, all ticks.
    pub bytes_sent_total: u64,
    /// Ticks filtered for this player.
    pub ticks: u64,
    /// Bytes sent on the most recent tick.
    pub bytes_last_tick: u64,
    /// Largest single-tick byte count seen.
    pub peak_bytes_per_tick: u64,
    /// Deltas / snapshots / despawns sent, all ticks.
    pub deltas_sent: u64,
    pub snapshots_sent: u64,
    pub despawns_sent: u64,
    /// Entity-updates suppressed (outside the set), all ticks.
    pub suppressed_total: u64,
}

impl BandwidthStats {
    /// Mean bytes per tick (0 when no tick has run yet). The
    /// profiler shows this per player; multiply by 60 for
    /// bytes/second (see [`bytes_per_second`](Self::bytes_per_second)).
    pub fn bytes_per_tick_avg(&self) -> f64 {
        if self.ticks == 0 {
            0.0
        } else {
            self.bytes_sent_total as f64 / self.ticks as f64
        }
    }

    /// Mean bytes per second at the 60 Hz tick rate.
    pub fn bytes_per_second(&self) -> f64 {
        self.bytes_per_tick_avg() * 60.0
    }

    /// One-line summary for the profiler / editor status line.
    pub fn summary_line(&self) -> String {
        format!(
            "{:.1} B/tick ({:.0} B/s), peak {} B/tick, {} snapshots, {} suppressed",
            self.bytes_per_tick_avg(),
            self.bytes_per_second(),
            self.peak_bytes_per_tick,
            self.snapshots_sent,
            self.suppressed_total,
        )
    }
}

/// Which replication channel a piece of traffic belongs to.
/// The interest filter may only ever see `EntityUpdate` traffic —
/// see the module docs. [`may_filter`](ReplicationChannel::may_filter)
/// is the gate: inputs and checksums always return `false`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplicationChannel {
    /// Per-tick player inputs — rollback-critical, never filtered.
    Input,
    /// Per-tick state checksums — desync detection, never filtered.
    Checksum,
    /// Auxiliary entity updates (NPCs, props, projectiles) — the
    /// only channel interest filtering may touch.
    EntityUpdate,
}

impl ReplicationChannel {
    /// True only for the entity-update channel. Inputs and checksums
    /// must always flow, or rollback / desync detection breaks.
    pub fn may_filter(self) -> bool {
        matches!(self, ReplicationChannel::EntityUpdate)
    }
}

/// Number of entity ticks between retransmitting an unacknowledged
/// full snapshot. At 60 Hz this retries roughly every 167 ms.
pub const SNAPSHOT_RETRANSMIT_INTERVAL_TICKS: u64 = 10;
/// Maximum entity ticks between acknowledged full-state keyframes.
pub const SNAPSHOT_KEYFRAME_INTERVAL_TICKS: u64 = 60;

#[derive(Debug, Clone, Copy)]
struct SnapshotProgress {
    sequence: u64,
    last_snapshot_tick: u64,
    last_sent_tick: u64,
    awaiting_ack: bool,
}

/// The filter stage: one [`InterestSet`] per player plus per-player
/// bandwidth accounting. The host owns one of these per session and
/// calls [`filter_tick`](Self::filter_tick) once per tick, per
/// player, with that player's position and the tick's entity list.
/// Full snapshots are retried until their exact sequence is acknowledged;
/// acknowledged entities receive a full keyframe every 60 filtered ticks.
#[derive(Debug)]
pub struct InterestFilter {
    sets: HashMap<usize, InterestSet>,
    stats: HashMap<usize, BandwidthStats>,
    config: InterestConfig,
    ticks_by_player: HashMap<usize, u64>,
    next_sequence_by_player: HashMap<usize, u64>,
    snapshot_progress: HashMap<(usize, u32), SnapshotProgress>,
}

impl InterestFilter {
    pub fn new(config: InterestConfig) -> Self {
        Self {
            sets: HashMap::new(),
            stats: HashMap::new(),
            config,
            ticks_by_player: HashMap::new(),
            next_sequence_by_player: HashMap::new(),
            snapshot_progress: HashMap::new(),
        }
    }

    pub fn with_default_config() -> Self {
        Self::new(InterestConfig::default())
    }

    pub fn config(&self) -> InterestConfig {
        self.config
    }

    pub fn set_config(&mut self, config: InterestConfig) {
        self.config = config;
        for set in self.sets.values_mut() {
            set.set_config(config);
        }
    }

    /// The interest set for `player`, creating it on first use.
    pub fn set_for(&mut self, player: usize) -> &mut InterestSet {
        self.sets
            .entry(player)
            .or_insert_with(|| InterestSet::new(player, self.config))
    }

    /// Bandwidth stats for `player` (zeroed when never filtered).
    pub fn bandwidth(&self, player: usize) -> BandwidthStats {
        self.stats.get(&player).cloned().unwrap_or_default()
    }

    fn next_sequence(&mut self, player: usize) -> u64 {
        let sequence = self.next_sequence_by_player.entry(player).or_default();
        *sequence = sequence.wrapping_add(1);
        *sequence
    }

    /// Accept an acknowledgement only for the currently outstanding
    /// snapshot of this player/entity. Delayed or duplicate ACKs are
    /// ignored and cannot stop a newer retry.
    pub fn acknowledge_snapshot(&mut self, player: usize, entity_id: u32, sequence: u64) -> bool {
        let Some(progress) = self.snapshot_progress.get_mut(&(player, entity_id)) else {
            return false;
        };
        if !progress.awaiting_ack || progress.sequence != sequence {
            return false;
        }
        progress.awaiting_ack = false;
        true
    }

    /// Filter one tick's entity updates for one player.
    ///
    /// * New entities get a full-state snapshot.
    /// * Unacknowledged snapshots are retransmitted every
    ///   [`SNAPSHOT_RETRANSMIT_INTERVAL_TICKS`] ticks; deltas are withheld
    ///   until the matching ACK arrives.
    /// * Acknowledged entities get deltas, plus a full keyframe every
    ///   [`SNAPSHOT_KEYFRAME_INTERVAL_TICKS`] ticks.
    /// * Entities that leave get one [`OutgoingPacket::Despawn`].
    /// * Entities outside the set get nothing: 0 bytes, counted in
    ///   `suppressed`.
    /// * Duplicate ids are collapsed to one packet; the first record in
    ///   input order is used.
    pub fn filter_tick(
        &mut self,
        player: usize,
        position: (f64, f64),
        entities: &[TrackedEntity],
    ) -> FilteredTick {
        let current_tick = {
            let tick = self.ticks_by_player.entry(player).or_default();
            *tick = tick.saturating_add(1);
            *tick
        };
        if !position.0.is_finite() || !position.1.is_finite() {
            let stats = self.stats.entry(player).or_default();
            stats.ticks += 1;
            stats.bytes_last_tick = 0;
            return FilteredTick::default();
        }
        // Deduplicate once before either the interest test or packet
        // selection, so the documented first-record-wins rule is consistent.
        let mut unique_entities = Vec::with_capacity(entities.len());
        let mut seen_entity_ids = BTreeSet::new();
        for entity in entities {
            if seen_entity_ids.insert(entity.id) {
                unique_entities.push(entity);
            }
        }
        let interest: Vec<InterestEntity> = unique_entities
            .iter()
            .map(|entity| entity.as_interest_entity())
            .collect();
        let delta = self.set_for(player).update(position, &interest);
        let entered: BTreeSet<u32> = delta.entered.iter().copied().collect();
        let exited: BTreeSet<u32> = delta.exited.iter().copied().collect();
        let members: BTreeSet<u32> = self.sets[&player].members().into_iter().collect();

        let mut out = FilteredTick::default();
        let mut sorted = unique_entities;
        sorted.sort_by_key(|e| e.id);
        for entity in sorted {
            let key = (player, entity.id);
            let progress = self.snapshot_progress.get(&key).copied();
            if entered.contains(&entity.id) || progress.is_none() && members.contains(&entity.id) {
                let sequence = self.next_sequence(player);
                self.snapshot_progress.insert(
                    key,
                    SnapshotProgress {
                        sequence,
                        last_snapshot_tick: current_tick,
                        last_sent_tick: current_tick,
                        awaiting_ack: true,
                    },
                );
                out.packets.push(OutgoingPacket::Snapshot {
                    entity_id: entity.id,
                    sequence,
                    state: entity.snapshot.clone(),
                });
                out.snapshots += 1;
            } else if members.contains(&entity.id) {
                let progress = progress.expect("member has snapshot progress");
                let retry = progress.awaiting_ack
                    && current_tick.saturating_sub(progress.last_sent_tick)
                        >= SNAPSHOT_RETRANSMIT_INTERVAL_TICKS;
                let keyframe = !progress.awaiting_ack
                    && current_tick.saturating_sub(progress.last_snapshot_tick)
                        >= SNAPSHOT_KEYFRAME_INTERVAL_TICKS;
                if retry || keyframe {
                    let sequence = self.next_sequence(player);
                    self.snapshot_progress.insert(
                        key,
                        SnapshotProgress {
                            sequence,
                            last_snapshot_tick: current_tick,
                            last_sent_tick: current_tick,
                            awaiting_ack: true,
                        },
                    );
                    out.packets.push(OutgoingPacket::Snapshot {
                        entity_id: entity.id,
                        sequence,
                        state: entity.snapshot.clone(),
                    });
                    out.snapshots += 1;
                } else if !progress.awaiting_ack {
                    let sequence = self.next_sequence(player);
                    out.packets.push(OutgoingPacket::Delta {
                        entity_id: entity.id,
                        sequence,
                        payload: entity.delta.clone(),
                    });
                    out.deltas += 1;
                }
            } else {
                out.suppressed += 1;
            }
        }
        for id in &exited {
            let sequence = self.next_sequence(player);
            out.packets.push(OutgoingPacket::Despawn {
                entity_id: *id,
                sequence,
            });
            self.snapshot_progress.remove(&(player, *id));
            out.despawns += 1;
        }
        out.packets.sort_by_key(|p| p.entity_id());
        out.bytes_sent = out.packets.iter().map(|p| p.encoded_len()).sum();

        let stats = self.stats.entry(player).or_default();
        stats.bytes_sent_total += out.bytes_sent as u64;
        stats.ticks += 1;
        stats.bytes_last_tick = out.bytes_sent as u64;
        stats.peak_bytes_per_tick = stats.peak_bytes_per_tick.max(out.bytes_sent as u64);
        stats.deltas_sent += out.deltas as u64;
        stats.snapshots_sent += out.snapshots as u64;
        stats.despawns_sent += out.despawns as u64;
        stats.suppressed_total += out.suppressed as u64;
        out
    }
}

/// The receiving side's view of the remote entities. Per-entity sequence
/// checks make duplicate and reordered UDP packets harmless.
///
/// * `Snapshot` fully replaces the entity's stored state. Repeated or
///   out-of-order packets are ignored by their sequence number.
/// * `Delta` applies **on top** of the stored state: the payload is
///   a prefix patch — it overwrites the first `payload.len()` bytes
///   of the stored state, and extends it when longer. Games lay out
///   snapshot state with the frequently-changing fields first (for
///   the test sim: x, y), so a delta carries just those leading
///   fields. A delta for an entity with no stored state is an error
///   (the receiver cannot patch state it never got) — the caller
///   counts it and moves on, never panics, never invents state.
/// * `Despawn` removes the entity. A duplicate or stale despawn is
///   ignored, so it cannot erase a newer snapshot. Recently inactive IDs
///   keep bounded sequence tombstones; evicting one advances a wrap-aware
///   sequence floor that still rejects older delayed snapshots.
///
/// The view keeps bounded recent snapshot and despawn histories for
/// tests and diagnostics; these are not complete lifetime audit logs.
pub const REMOTE_ENTITY_HISTORY_LIMIT: usize = 256;
/// Maximum number of despawned or unknown-delta entity IDs whose
/// sequence tombstones are retained to reject delayed UDP packets.
pub const REMOTE_ENTITY_SEQUENCE_HISTORY_LIMIT: usize = 65_536;

fn push_bounded_history<T>(history: &mut Vec<T>, entry: T) {
    if history.len() >= REMOTE_ENTITY_HISTORY_LIMIT {
        let excess = history.len() - REMOTE_ENTITY_HISTORY_LIMIT + 1;
        history.drain(..excess);
    }
    history.push(entry);
}

fn sequence_is_newer(candidate: u64, previous: u64) -> bool {
    let distance = candidate.wrapping_sub(previous);
    distance != 0 && distance < (1_u64 << 63)
}

#[derive(Debug, Clone, Default)]
pub struct RemoteEntityView {
    states: HashMap<u32, Vec<u8>>,
    /// Last packet sequence for currently active entities.
    last_sequences: HashMap<u32, u64>,
    /// Last applied snapshot sequence for currently active entities.
    snapshot_sequences: HashMap<u32, u64>,
    /// Recently inactive IDs and their last sequence, bounded to avoid
    /// unbounded growth in long sessions with frequent entity churn.
    sequence_tombstones: HashMap<u32, u64>,
    sequence_tombstone_order: VecDeque<u32>,
    /// Oldest snapshot sequence accepted for an ID without active history,
    /// advanced when an inactive-ID tombstone is evicted.
    sequence_floor: Option<u64>,
    /// (entity id, state bytes) for the most recent bounded snapshots.
    pub snapshot_log: Vec<(u32, Vec<u8>)>,
    /// Most recent entity despawns, including no-op repeats.
    pub despawn_log: Vec<u32>,
    /// Deltas applied, all entities.
    pub deltas_applied: u64,
    /// Snapshots applied, all entities.
    pub snapshots_applied: u64,
    /// Deltas rejected because the entity had no stored state.
    pub deltas_rejected_unknown: u64,
}

impl RemoteEntityView {
    pub fn new() -> Self {
        Self::default()
    }

    /// Apply one incoming packet. `Err` only for a delta with no
    /// stored state to patch — never a panic. Duplicate and stale
    /// packets return `Ok(())` without changing state.
    pub fn apply(&mut self, packet: &OutgoingPacket) -> Result<(), String> {
        let entity_id = packet.entity_id();
        let sequence = packet.sequence();
        let previous = self
            .last_sequences
            .get(&entity_id)
            .or_else(|| self.sequence_tombstones.get(&entity_id))
            .copied();
        if let Some(previous) = previous {
            if !sequence_is_newer(sequence, previous) {
                return Ok(());
            }
        }
        if matches!(packet, OutgoingPacket::Snapshot { .. })
            && !self.last_sequences.contains_key(&entity_id)
        {
            if let Some(floor) = self.sequence_floor {
                if !sequence_is_newer(sequence, floor) {
                    return Ok(());
                }
            }
        }
        match packet {
            OutgoingPacket::Snapshot {
                entity_id,
                sequence,
                state,
            } => {
                self.forget_sequence_tombstone(*entity_id);
                self.states.insert(*entity_id, state.clone());
                self.last_sequences.insert(*entity_id, *sequence);
                self.snapshot_sequences.insert(*entity_id, *sequence);
                push_bounded_history(&mut self.snapshot_log, (*entity_id, state.clone()));
                self.snapshots_applied += 1;
                Ok(())
            }
            OutgoingPacket::Delta {
                entity_id, payload, ..
            } => {
                let Some(stored) = self.states.get_mut(entity_id) else {
                    self.deltas_rejected_unknown += 1;
                    self.remember_sequence_tombstone(*entity_id, sequence);
                    return Err(format!(
                        "delta for unknown entity {entity_id}: no snapshot received yet"
                    ));
                };
                self.last_sequences.insert(*entity_id, sequence);
                if payload.len() > stored.len() {
                    stored.resize(payload.len(), 0);
                }
                stored[..payload.len()].copy_from_slice(payload);
                self.deltas_applied += 1;
                Ok(())
            }
            OutgoingPacket::Despawn {
                entity_id,
                sequence,
            } => {
                self.states.remove(entity_id);
                self.last_sequences.remove(entity_id);
                self.snapshot_sequences.remove(entity_id);
                self.remember_sequence_tombstone(*entity_id, *sequence);
                push_bounded_history(&mut self.despawn_log, *entity_id);
                Ok(())
            }
        }
    }

    fn remember_sequence_tombstone(&mut self, entity_id: u32, sequence: u64) {
        if self.sequence_tombstones.contains_key(&entity_id) {
            self.sequence_tombstone_order
                .retain(|existing| *existing != entity_id);
        }
        self.sequence_tombstones.insert(entity_id, sequence);
        self.sequence_tombstone_order.push_back(entity_id);
        while self.sequence_tombstone_order.len() > REMOTE_ENTITY_SEQUENCE_HISTORY_LIMIT {
            if let Some(expired) = self.sequence_tombstone_order.pop_front() {
                if let Some(expired_sequence) = self.sequence_tombstones.remove(&expired) {
                    if self
                        .sequence_floor
                        .map_or(true, |floor| sequence_is_newer(expired_sequence, floor))
                    {
                        self.sequence_floor = Some(expired_sequence);
                    }
                }
            }
        }
    }

    fn forget_sequence_tombstone(&mut self, entity_id: u32) {
        if self.sequence_tombstones.remove(&entity_id).is_some() {
            self.sequence_tombstone_order
                .retain(|existing| *existing != entity_id);
        }
    }

    /// Sequence of the newest snapshot applied for an entity that is
    /// currently in view. Recent despawn tombstones reject delayed packets.
    pub fn snapshot_sequence(&self, entity_id: u32) -> Option<u64> {
        self.snapshot_sequences.get(&entity_id).copied()
    }

    /// Current stored state for an entity, if it is in view.
    pub fn get(&self, entity_id: u32) -> Option<&[u8]> {
        self.states.get(&entity_id).map(|v| v.as_slice())
    }

    pub fn contains(&self, entity_id: u32) -> bool {
        self.states.contains_key(&entity_id)
    }

    /// Ids currently in view, sorted.
    pub fn ids(&self) -> Vec<u32> {
        let mut ids: Vec<u32> = self.states.keys().copied().collect();
        ids.sort_unstable();
        ids
    }

    pub fn len(&self) -> usize {
        self.states.len()
    }

    pub fn is_empty(&self) -> bool {
        self.states.is_empty()
    }

    /// How many recent despawns for this entity remain in bounded history.
    pub fn despawn_count(&self, entity_id: u32) -> usize {
        self.despawn_log
            .iter()
            .filter(|id| **id == entity_id)
            .count()
    }

    /// The latest retained snapshot state for an entity, if still in history.
    pub fn last_snapshot(&self, entity_id: u32) -> Option<&[u8]> {
        self.snapshot_log
            .iter()
            .rev()
            .find(|(id, _)| *id == entity_id)
            .map(|(_, state)| state.as_slice())
    }
}

/// Framework-free state for the editor's interest-management panel:
/// an enable checkbox, a radius dropdown, and a status line fed
/// from [`BandwidthStats`]. Owns no session: the shell constructs
/// the real [`InterestFilter`] from the validated values.
#[derive(Debug, Clone)]
pub struct InterestPanelState {
    /// Interest management on/off (default ON — filtering only ever
    /// suppresses auxiliary entity updates, never inputs/checksums).
    pub enabled: bool,
    /// Radius dropdown selection.
    pub preset: InterestPreset,
    /// Last bandwidth summary for the status line.
    pub status: String,
}

impl Default for InterestPanelState {
    fn default() -> Self {
        Self {
            enabled: true,
            preset: InterestPreset::Standard,
            status: "Interest management on — Standard (50 m).".to_string(),
        }
    }
}

impl InterestPanelState {
    pub fn new() -> Self {
        Self::default()
    }

    /// The dropdown labels the panel renders.
    pub fn dropdown_labels() -> [&'static str; 4] {
        InterestPreset::dropdown_labels()
    }

    /// Apply a dropdown selection. `Err` for an unknown label.
    pub fn select_preset(&mut self, label: &str) -> Result<(), String> {
        let preset = InterestPreset::from_dropdown_label(label)
            .ok_or_else(|| format!("unknown interest preset label: {label:?}"))?;
        self.preset = preset;
        self.status = format!(
            "Interest management {} — {} ({} m).",
            if self.enabled { "on" } else { "off" },
            label,
            preset.radius_m() as u64
        );
        Ok(())
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        self.status = format!(
            "Interest management {} — {} ({} m).",
            if enabled { "on" } else { "off" },
            self.preset.dropdown_label().unwrap_or("Custom"),
            self.preset.radius_m() as u64
        );
    }

    /// The config the shell builds the [`InterestFilter`] from.
    pub fn config(&self) -> Result<InterestConfig, String> {
        InterestConfig::from_preset(self.preset)
    }

    /// Feed the panel one player's live bandwidth stats (the shell
    /// calls this about once a second).
    pub fn set_live_bandwidth(&mut self, player: usize, stats: &BandwidthStats) {
        self.status = format!(
            "Player {player}: {} — {}",
            if self.enabled {
                "interest on"
            } else {
                "interest off"
            },
            stats.summary_line()
        );
    }

    pub fn status_line(&self) -> &str {
        &self.status
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entity(id: u32, x: f64, z: f64) -> InterestEntity {
        InterestEntity::new(id, x, z)
    }

    fn tracked(id: u32, x: f64, z: f64) -> TrackedEntity {
        TrackedEntity::new(
            id,
            x,
            z,
            vec![id as u8; 4],  // 4-byte delta
            vec![id as u8; 16], // 16-byte full state
        )
    }

    #[test]
    fn interest_set_add_remove_query() {
        let mut set = InterestSet::new(0, InterestConfig::default());
        assert!(set.is_empty());
        assert!(set.add(7));
        assert!(!set.add(7), "adding twice must report already present");
        assert!(set.contains(7));
        assert_eq!(set.members(), vec![7]);
        assert_eq!(set.len(), 1);
        assert!(set.remove(7));
        assert!(!set.remove(7), "removing twice must report absent");
        assert!(!set.contains(7));
        assert!(set.is_empty());
    }

    #[test]
    fn boundary_entity_exactly_at_radius_is_inside() {
        let mut set = InterestSet::new(0, InterestConfig::default()); // 50 m
                                                                      // (30, 40) is exactly 50 m from the origin; (50, 0) too.
        let delta = set.update(
            (0.0, 0.0),
            &[
                entity(1, 30.0, 40.0),
                entity(2, 50.0, 0.0),
                entity(3, 50.000_001, 0.0),
                entity(4, -30.0, -40.0),
            ],
        );
        assert_eq!(set.members(), vec![1, 2, 4]);
        assert_eq!(delta.entered, vec![1, 2, 4]);
        assert!(delta.exited.is_empty());
        assert!(set.contains(1));
        assert!(set.contains(2), "exactly at the radius must be inside");
        assert!(!set.contains(3), "a hair past the radius must be outside");
    }

    #[test]
    fn far_entity_produces_zero_bytes_for_that_player() {
        let mut filter = InterestFilter::with_default_config();
        let out = filter.filter_tick(0, (0.0, 0.0), &[tracked(9, 500.0, 0.0)]);
        assert!(out.is_empty(), "far entity must produce no packets");
        assert_eq!(out.bytes_sent, 0);
        assert_eq!(out.suppressed, 1);
        let stats = filter.bandwidth(0);
        assert_eq!(stats.bytes_sent_total, 0);
        assert_eq!(stats.bytes_last_tick, 0);
        assert_eq!(stats.suppressed_total, 1);
        assert_eq!(stats.bytes_per_tick_avg(), 0.0);
    }

    #[test]
    fn near_entity_flows_as_delta_after_snapshot() {
        let mut filter = InterestFilter::with_default_config();
        // First tick: entry -> snapshot (16-byte state + 17-byte header).
        let first = filter.filter_tick(0, (0.0, 0.0), &[tracked(1, 10.0, 0.0)]);
        assert_eq!(first.snapshots, 1);
        assert_eq!(first.deltas, 0);
        assert_eq!(first.bytes_sent, OutgoingPacket::HEADER_LEN + 16);
        assert_eq!(first.packets.len(), 1);
        assert!(matches!(
            first.packets[0],
            OutgoingPacket::Snapshot { entity_id: 1, .. }
        ));
        let sequence = first.packets[0].sequence();
        assert!(filter.acknowledge_snapshot(0, 1, sequence));
        // The next tick sends a delta (4-byte payload + 17-byte header).
        let second = filter.filter_tick(0, (0.0, 0.0), &[tracked(1, 10.0, 0.0)]);
        assert_eq!(second.snapshots, 0);
        assert_eq!(second.deltas, 1);
        assert_eq!(second.bytes_sent, OutgoingPacket::HEADER_LEN + 4);
        assert!(matches!(
            second.packets[0],
            OutgoingPacket::Delta { entity_id: 1, .. }
        ));
    }

    #[test]
    fn duplicate_entity_ids_produce_one_entry_and_one_packet_per_tick() {
        let mut set = InterestSet::new(0, InterestConfig::default());
        let delta = set.update((0.0, 0.0), &[entity(7, 1.0, 0.0), entity(7, 2.0, 0.0)]);
        assert_eq!(delta.entered, vec![7]);
        assert_eq!(set.members(), vec![7]);
        assert_eq!(
            set.relevant_entities(&[entity(7, 1.0, 0.0), entity(7, 2.0, 0.0)]),
            vec![7]
        );

        let mut filter = InterestFilter::with_default_config();
        let first = TrackedEntity::new(7, 1.0, 0.0, vec![1], vec![1, 2]);
        let duplicate = TrackedEntity::new(7, 2.0, 0.0, vec![3], vec![3, 4]);
        let entering = filter.filter_tick(0, (0.0, 0.0), &[first.clone(), duplicate.clone()]);
        assert_eq!(entering.snapshots, 1);
        assert_eq!(entering.packets.len(), 1);
        assert_eq!(
            entering.packets[0],
            OutgoingPacket::Snapshot {
                entity_id: 7,
                sequence: 1,
                state: first.snapshot.clone()
            }
        );

        assert!(filter.acknowledge_snapshot(0, 7, entering.packets[0].sequence()));
        let steady = filter.filter_tick(0, (0.0, 0.0), &[first.clone(), duplicate]);
        assert_eq!(steady.deltas, 1);
        assert_eq!(steady.packets.len(), 1);
        assert_eq!(
            steady.packets[0],
            OutgoingPacket::Delta {
                entity_id: 7,
                sequence: 2,
                payload: first.delta.clone()
            }
        );

        // An out-of-range first record wins over a later in-range
        // duplicate for both membership and packet selection.
        let mut conflict_filter = InterestFilter::with_default_config();
        let outside_first = TrackedEntity::new(8, 500.0, 0.0, vec![8], vec![8, 8]);
        let inside_duplicate = TrackedEntity::new(8, 1.0, 0.0, vec![9], vec![9, 9]);
        let conflict =
            conflict_filter.filter_tick(0, (0.0, 0.0), &[outside_first, inside_duplicate]);
        assert!(conflict.packets.is_empty());
        assert_eq!(conflict.suppressed, 1);
        assert!(!conflict_filter.set_for(0).contains(8));
    }

    #[test]
    fn nonfinite_player_position_preserves_membership_without_emitting_packets() {
        let mut set = InterestSet::new(0, InterestConfig::default());
        set.update((0.0, 0.0), &[entity(1, 10.0, 0.0)]);
        let invalid_delta = set.update((f64::NAN, 0.0), &[]);
        assert!(invalid_delta.is_empty());
        assert!(set.contains(1));
        assert_eq!(set.position(), (0.0, 0.0));

        let mut filter = InterestFilter::with_default_config();
        let first = filter.filter_tick(0, (0.0, 0.0), &[tracked(1, 10.0, 0.0)]);
        assert_eq!(first.snapshots, 1);
        assert!(filter.acknowledge_snapshot(0, 1, first.packets[0].sequence()));

        let invalid = filter.filter_tick(0, (f64::NAN, 0.0), &[tracked(1, 10.0, 0.0)]);
        assert!(invalid.is_empty());
        assert_eq!(invalid.bytes_sent, 0);
        assert!(filter.set_for(0).contains(1));
        assert_eq!(filter.set_for(0).position(), (0.0, 0.0));

        let resumed = filter.filter_tick(0, (0.0, 0.0), &[tracked(1, 10.0, 0.0)]);
        assert_eq!(
            resumed.deltas, 1,
            "a valid next tick should not require a re-snapshot"
        );
        assert_eq!(filter.bandwidth(0).ticks, 3);
    }

    #[test]
    fn crossing_the_boundary_triggers_snapshot_with_authoritative_state() {
        let mut filter = InterestFilter::with_default_config();
        // Far away first: nothing flows.
        let out = filter.filter_tick(0, (0.0, 0.0), &[tracked(5, 500.0, 0.0)]);
        assert!(out.is_empty());
        // The entity walks into range with a NEW authoritative state
        // (snapshot bytes differ from the far-away tick's).
        let authoritative_state = vec![0xAA; 32];
        let entering =
            TrackedEntity::new(5, 10.0, 0.0, vec![1, 2, 3, 4], authoritative_state.clone());
        let out = filter.filter_tick(0, (0.0, 0.0), &[entering]);
        assert_eq!(
            out.snapshots, 1,
            "entry must produce a snapshot, not a delta"
        );
        assert_eq!(out.deltas, 0);
        match &out.packets[0] {
            OutgoingPacket::Snapshot {
                entity_id, state, ..
            } => {
                assert_eq!(*entity_id, 5);
                assert_eq!(
                    *state, authoritative_state,
                    "snapshot state must equal the authoritative state exactly"
                );
            }
            other => panic!("expected a Snapshot packet, got {other:?}"),
        }
        // Leaving again produces exactly one Despawn, then silence.
        let out = filter.filter_tick(0, (0.0, 0.0), &[tracked(5, 500.0, 0.0)]);
        assert_eq!(out.despawns, 1);
        assert_eq!(out.packets.len(), 1);
        assert!(matches!(
            out.packets[0],
            OutgoingPacket::Despawn { entity_id: 5, .. }
        ));
        let out = filter.filter_tick(0, (0.0, 0.0), &[tracked(5, 500.0, 0.0)]);
        assert!(out.is_empty(), "after the despawn, a far entity is silent");
        // Re-entering snapshots again (the peer dropped the entity).
        let out = filter.filter_tick(0, (0.0, 0.0), &[tracked(5, 10.0, 0.0)]);
        assert_eq!(out.snapshots, 1, "re-entry must snapshot again");
    }

    #[test]
    fn bandwidth_accounting_numbers_are_sane() {
        let mut filter = InterestFilter::with_default_config();
        // First tick: two entries -> 2 snapshots (16 B state + 17 B header each).
        let t0 = filter.filter_tick(
            0,
            (0.0, 0.0),
            &[
                tracked(1, 5.0, 0.0),
                tracked(2, 6.0, 0.0),
                tracked(3, 900.0, 0.0),
            ],
        );
        assert_eq!(t0.bytes_sent, 2 * (OutgoingPacket::HEADER_LEN + 16));
        assert_eq!(t0.suppressed, 1);
        for packet in &t0.packets {
            assert!(filter.acknowledge_snapshot(0, packet.entity_id(), packet.sequence()));
        }
        // Next tick: two deltas (4 B + 17 B each), far one still suppressed.
        let t1 = filter.filter_tick(
            0,
            (0.0, 0.0),
            &[
                tracked(1, 5.0, 0.0),
                tracked(2, 6.0, 0.0),
                tracked(3, 900.0, 0.0),
            ],
        );
        assert_eq!(t1.bytes_sent, 2 * (OutgoingPacket::HEADER_LEN + 4));
        let stats = filter.bandwidth(0);
        assert_eq!(stats.ticks, 2);
        assert_eq!(stats.bytes_sent_total, (2 * 33 + 2 * 21) as u64);
        assert_eq!(stats.bytes_last_tick, 42);
        assert_eq!(stats.peak_bytes_per_tick, 66, "snapshot tick is the peak");
        assert_eq!(stats.deltas_sent, 2);
        assert_eq!(stats.snapshots_sent, 2);
        assert_eq!(stats.suppressed_total, 2);
        assert!(
            (stats.bytes_per_tick_avg() - 54.0).abs() < 1e-9,
            "avg = 108/2"
        );
        assert!((stats.bytes_per_second() - 54.0 * 60.0).abs() < 1e-9);
        // A player never filtered has zeroed stats, not a panic.
        let untouched = filter.bandwidth(1);
        assert_eq!(untouched.ticks, 0);
        assert_eq!(untouched.bytes_per_tick_avg(), 0.0);
        assert_eq!(untouched.peak_bytes_per_tick, 0);
        assert!(untouched.summary_line().contains("0.0 B/tick"));
    }

    #[test]
    fn inputs_and_checksums_are_never_filtered() {
        assert!(
            !ReplicationChannel::Input.may_filter(),
            "inputs must always flow — rollback needs every input"
        );
        assert!(
            !ReplicationChannel::Checksum.may_filter(),
            "checksums must always flow — desync detection needs every checksum"
        );
        assert!(
            ReplicationChannel::EntityUpdate.may_filter(),
            "only entity updates may be filtered"
        );
    }

    #[test]
    fn packet_encode_decode_round_trips_and_rejects_garbage() {
        for packet in [
            OutgoingPacket::Delta {
                entity_id: 3,
                sequence: 1,
                payload: vec![1, 2, 3],
            },
            OutgoingPacket::Snapshot {
                entity_id: 3,
                sequence: 2,
                state: vec![9; 20],
            },
            OutgoingPacket::Despawn {
                entity_id: 3,
                sequence: 3,
            },
        ] {
            let bytes = packet.encode();
            assert_eq!(bytes.len(), packet.encoded_len());
            assert_eq!(OutgoingPacket::decode(&bytes).unwrap(), packet);
        }
        assert!(OutgoingPacket::decode(&[]).is_err());
        assert!(OutgoingPacket::decode(&[1u8; 5]).is_err());
        let mut bad_type = OutgoingPacket::Despawn {
            entity_id: 1,
            sequence: 1,
        }
        .encode();
        bad_type[0] = 99;
        assert!(OutgoingPacket::decode(&bad_type).is_err());
        // Truncated payload.
        let full = OutgoingPacket::Delta {
            entity_id: 1,
            sequence: 1,
            payload: vec![1, 2, 3],
        }
        .encode();
        assert!(OutgoingPacket::decode(&full[..full.len() - 1]).is_err());
        // Despawn with a payload is rejected.
        let mut bad_despawn = OutgoingPacket::Despawn {
            entity_id: 1,
            sequence: 1,
        }
        .encode();
        bad_despawn[13] = 1; // claim 1 payload byte (but none follows)
        assert!(OutgoingPacket::decode(&bad_despawn).is_err());
    }

    #[test]
    fn packet_length_field_rejects_u32_overflow_without_large_allocation() {
        assert_eq!(
            checked_payload_len_field(u64::from(u32::MAX)).unwrap(),
            u32::MAX.to_le_bytes()
        );
        assert!(checked_payload_len_field(u64::from(u32::MAX) + 1).is_err());
    }

    #[test]
    fn relevant_chunks_cover_the_circle_and_nothing_far() {
        // Radius 50 m at the origin: the player's own chunk (0,0) and
        // its neighbours are in; chunk (2,0) — 128..192 m away — is out.
        let chunks = relevant_chunks_for((0.0, 0.0), 50.0).unwrap();
        assert!(chunks.contains(&ChunkId::new(0, 0)));
        assert!(
            chunks.contains(&ChunkId::new(-1, 0)),
            "chunk touching the circle counts"
        );
        assert!(!chunks.contains(&ChunkId::new(2, 0)));
        assert!(!chunks.contains(&ChunkId::new(0, 2)));
        // Every chunk in the set really does intersect the circle.
        for id in &chunks {
            let (min_x, min_z, max_x, max_z) = id.bounds(DEFAULT_CHUNK_SIZE);
            let cx = 0.0f64.clamp(min_x, max_x);
            let cz = 0.0f64.clamp(min_z, max_z);
            assert!(
                cx * cx + cz * cz <= 50.0 * 50.0 + 1e-9,
                "chunk {id} is outside the circle"
            );
        }
        // A region is relevant iff one of its chunks is.
        let town = [ChunkId::new(0, 0), ChunkId::new(1, 0)];
        let far_region = [ChunkId::new(5, 5)];
        assert!(region_is_relevant(&town, &chunks));
        assert!(!region_is_relevant(&far_region, &chunks));
        assert!(!region_is_relevant(&[], &chunks));
        // Radius refinement still decides membership: an entity in a
        // relevant chunk but past the radius is outside the set.
        let mut set = InterestSet::new(0, InterestConfig::default());
        set.update((0.0, 0.0), &[entity(1, 60.0, 0.0)]);
        assert!(
            !set.contains(1),
            "chunk (0,0) is relevant but 60 m is past the radius"
        );
    }

    #[test]
    fn relevant_chunks_rejects_unbounded_or_non_finite_queries() {
        assert!(relevant_chunks_for((0.0, 0.0), f64::MAX).is_err());
        assert!(relevant_chunks_for((f64::NAN, 0.0), 50.0).is_err());
        let set = InterestSet::new(0, InterestConfig::new(f64::MAX).unwrap());
        assert!(set.relevant_chunks().is_err());
    }

    #[test]
    fn relevant_chunks_rejects_unrepresentable_chunk_coordinates() {
        assert!(relevant_chunks_for((1.0e308, 1.0e308), 1.0e307).is_err());
        let first_unrepresentable = (f64::from(i32::MAX) + 1.0) * DEFAULT_CHUNK_SIZE;
        assert!(relevant_chunks_for((first_unrepresentable, 0.0), 1.0).is_err());
    }

    #[test]
    fn interest_membership_uses_overflow_safe_distances() {
        let mut set = InterestSet::new(0, InterestConfig::new(1.0e307).unwrap());
        let delta = set.update((0.0, 0.0), &[entity(1, 1.0e308, 1.0e308)]);
        assert!(delta.entered.is_empty());
        assert!(!set.contains(1));

        // Public config fields can bypass validation; an overflowing exit
        // radius must fail closed rather than making inf <= inf true.
        let invalid_config = InterestConfig {
            radius_m: f64::MAX,
            exit_margin_m: f64::MAX,
        };
        let mut invalid_set = InterestSet::new(1, invalid_config);
        invalid_set.update((0.0, 0.0), &[entity(2, 0.0, 0.0)]);
        let delta = invalid_set.update((0.0, 0.0), &[entity(2, f64::MAX, f64::MAX)]);
        assert_eq!(delta.exited, vec![2]);
    }

    #[test]
    fn exit_hysteresis_keeps_a_boundary_entity_in() {
        let config = InterestConfig::with_margin(50.0, 10.0).unwrap();
        let mut set = InterestSet::new(0, config);
        set.update((0.0, 0.0), &[entity(1, 40.0, 0.0)]);
        assert!(set.contains(1));
        // 55 m is past the radius but inside radius + margin: stays in.
        let delta = set.update((0.0, 0.0), &[entity(1, 55.0, 0.0)]);
        assert!(set.contains(1), "hysteresis must keep it in at 55 m");
        assert!(delta.exited.is_empty());
        // 61 m is past radius + margin: leaves.
        let delta = set.update((0.0, 0.0), &[entity(1, 61.0, 0.0)]);
        assert!(!set.contains(1));
        assert_eq!(delta.exited, vec![1]);
    }

    #[test]
    fn config_rejects_bad_radii_and_presets_round_trip() {
        assert!(InterestConfig::new(0.0).is_err());
        assert!(InterestConfig::new(-5.0).is_err());
        assert!(InterestConfig::new(f64::NAN).is_err());
        assert!(InterestConfig::with_margin(50.0, -1.0).is_err());
        assert!(InterestConfig::with_margin(f64::MAX, f64::MAX).is_err());
        assert!(InterestConfig::from_preset(InterestPreset::Custom(f64::NAN)).is_err());
        assert!(InterestConfig::from_preset(InterestPreset::Custom(-1.0)).is_err());
        assert_eq!(InterestPreset::Standard.radius_m(), DEFAULT_RADIUS_M);
        assert_eq!(InterestPreset::Close.radius_m(), 25.0);
        assert_eq!(InterestPreset::Far.radius_m(), 100.0);
        assert_eq!(InterestPreset::VeryFar.radius_m(), 200.0);
        for label in InterestPreset::dropdown_labels() {
            let preset = InterestPreset::from_dropdown_label(label).unwrap();
            assert_eq!(preset.dropdown_label(), Some(label));
        }
        assert_eq!(InterestPreset::from_dropdown_label("Nope"), None);
        assert_eq!(InterestPreset::Custom(75.0).radius_m(), 75.0);
        assert_eq!(InterestPreset::Custom(75.0).dropdown_label(), None);
    }

    #[test]
    fn two_players_get_different_interest_sets() {
        let mut filter = InterestFilter::with_default_config();
        let entities = vec![tracked(1, 10.0, 0.0), tracked(2, 500.0, 0.0)];
        // Player 0 at the origin sees entity 1; player 1 at (500, 0)
        // sees entity 2 — the same world, filtered per player.
        let p0 = filter.filter_tick(0, (0.0, 0.0), &entities);
        let p1 = filter.filter_tick(1, (500.0, 0.0), &entities);
        assert_eq!(p0.snapshots, 1);
        assert_eq!(p0.packets[0].entity_id(), 1);
        assert_eq!(p1.snapshots, 1);
        assert_eq!(p1.packets[0].entity_id(), 2);
        assert_eq!(filter.bandwidth(0).snapshots_sent, 1);
        assert_eq!(filter.bandwidth(1).snapshots_sent, 1);
    }

    #[test]
    fn interest_panel_dropdown_and_bandwidth_line() {
        let mut panel = InterestPanelState::new();
        assert!(panel.enabled);
        assert_eq!(panel.preset, InterestPreset::Standard);
        assert_eq!(panel.config().unwrap().radius_m, 50.0);
        assert!(panel.select_preset("Far (100 m)").is_ok());
        assert_eq!(panel.config().unwrap().radius_m, 100.0);
        assert!(panel.select_preset("Nope").is_err());
        panel.set_enabled(false);
        assert!(!panel.enabled);
        assert!(panel.status_line().contains("off"));
        let mut stats = BandwidthStats::default();
        stats.bytes_sent_total = 760;
        stats.ticks = 20;
        stats.snapshots_sent = 2;
        panel.set_live_bandwidth(0, &stats);
        assert!(panel.status_line().contains("Player 0"));
        assert!(panel.status_line().contains("38.0 B/tick"));
    }

    #[test]
    fn remote_view_history_is_bounded_while_current_state_is_kept() {
        let mut view = RemoteEntityView::new();
        let limit = REMOTE_ENTITY_HISTORY_LIMIT;
        for sequence in 0..limit + 3 {
            view.apply(&OutgoingPacket::Snapshot {
                entity_id: 7,
                sequence: sequence as u64,
                state: vec![sequence as u8; 4],
            })
            .unwrap();
        }
        let latest = vec![(limit + 2) as u8; 4];
        assert_eq!(view.snapshot_log.len(), limit);
        assert_eq!(view.snapshot_log[0].1, vec![3; 4]);
        assert_eq!(view.last_snapshot(7), Some(latest.as_slice()));
        assert_eq!(view.get(7), Some(latest.as_slice()));

        for sequence in limit + 3..(limit + 3) * 2 {
            view.apply(&OutgoingPacket::Despawn {
                entity_id: 7,
                sequence: sequence as u64,
            })
            .unwrap();
        }
        assert_eq!(view.despawn_log.len(), limit);
        assert_eq!(view.despawn_count(7), limit);
        assert!(view.is_empty());
    }

    #[test]
    fn remote_view_snapshot_replaces_delta_patches_and_sequences_reject_stale_packets() {
        let mut view = RemoteEntityView::new();
        assert!(view
            .apply(&OutgoingPacket::Delta {
                entity_id: 7,
                sequence: 1,
                payload: vec![1, 2, 3],
            })
            .is_err());
        assert_eq!(view.deltas_rejected_unknown, 1);
        assert!(!view.contains(7));

        let state = vec![10u8, 20, 30, 40, 50];
        view.apply(&OutgoingPacket::Snapshot {
            entity_id: 7,
            sequence: 2,
            state: state.clone(),
        })
        .unwrap();
        assert_eq!(view.get(7), Some(state.as_slice()));
        assert_eq!(view.snapshots_applied, 1);
        assert_eq!(view.last_snapshot(7), Some(state.as_slice()));

        view.apply(&OutgoingPacket::Delta {
            entity_id: 7,
            sequence: 3,
            payload: vec![11, 21],
        })
        .unwrap();
        assert_eq!(view.get(7), Some(vec![11u8, 21, 30, 40, 50].as_slice()));
        assert_eq!(view.deltas_applied, 1);
        view.apply(&OutgoingPacket::Delta {
            entity_id: 7,
            sequence: 4,
            payload: vec![1, 2, 3, 4, 5, 6, 7],
        })
        .unwrap();
        assert_eq!(view.get(7), Some(vec![1u8, 2, 3, 4, 5, 6, 7].as_slice()));

        let state2 = vec![9u8; 3];
        view.apply(&OutgoingPacket::Snapshot {
            entity_id: 7,
            sequence: 5,
            state: state2.clone(),
        })
        .unwrap();
        assert_eq!(view.get(7), Some(state2.as_slice()));
        assert_eq!(view.snapshots_applied, 2);
        // A delayed older snapshot cannot roll back the newer state.
        view.apply(&OutgoingPacket::Snapshot {
            entity_id: 7,
            sequence: 2,
            state: vec![99; 3],
        })
        .unwrap();
        assert_eq!(view.get(7), Some(state2.as_slice()));
        assert_eq!(view.snapshots_applied, 2);

        view.apply(&OutgoingPacket::Despawn {
            entity_id: 7,
            sequence: 6,
        })
        .unwrap();
        assert!(!view.contains(7));
        assert!(view.get(7).is_none());
        assert_eq!(view.despawn_count(7), 1);
        // A delayed older snapshot cannot resurrect a recently despawned ID.
        view.apply(&OutgoingPacket::Snapshot {
            entity_id: 7,
            sequence: 5,
            state: vec![99; 3],
        })
        .unwrap();
        assert!(!view.contains(7));
        // A duplicate datagram is ignored, while a distinct later despawn
        // remains a harmless no-op and is logged.
        view.apply(&OutgoingPacket::Despawn {
            entity_id: 7,
            sequence: 6,
        })
        .unwrap();
        assert_eq!(view.despawn_count(7), 1);
        view.apply(&OutgoingPacket::Despawn {
            entity_id: 7,
            sequence: 7,
        })
        .unwrap();
        assert_eq!(view.despawn_count(7), 2);
        assert!(view.is_empty());
        assert!(view.ids().is_empty());
    }

    #[test]
    fn remote_view_sequence_comparison_handles_wraparound() {
        let mut view = RemoteEntityView::new();
        view.apply(&OutgoingPacket::Snapshot {
            entity_id: 9,
            sequence: u64::MAX,
            state: vec![1],
        })
        .unwrap();
        view.apply(&OutgoingPacket::Delta {
            entity_id: 9,
            sequence: 0,
            payload: vec![2],
        })
        .unwrap();
        assert_eq!(view.get(9), Some(&[2][..]));
        view.apply(&OutgoingPacket::Despawn {
            entity_id: 9,
            sequence: 1,
        })
        .unwrap();
        view.apply(&OutgoingPacket::Snapshot {
            entity_id: 9,
            sequence: 0,
            state: vec![3],
        })
        .unwrap();
        assert!(!view.contains(9));
        view.apply(&OutgoingPacket::Snapshot {
            entity_id: 9,
            sequence: 2,
            state: vec![4],
        })
        .unwrap();
        assert_eq!(view.get(9), Some(&[4][..]));
    }

    #[test]
    fn remote_view_sequence_tombstones_are_bounded() {
        let mut view = RemoteEntityView::new();
        for entity_id in 0..=REMOTE_ENTITY_SEQUENCE_HISTORY_LIMIT as u32 {
            view.apply(&OutgoingPacket::Despawn {
                entity_id,
                sequence: 1,
            })
            .unwrap();
        }
        assert_eq!(
            view.sequence_tombstones.len(),
            REMOTE_ENTITY_SEQUENCE_HISTORY_LIMIT
        );
        assert_eq!(
            view.sequence_tombstone_order.len(),
            REMOTE_ENTITY_SEQUENCE_HISTORY_LIMIT
        );
        assert!(!view.sequence_tombstones.contains_key(&0));
        assert!(view
            .sequence_tombstones
            .contains_key(&(REMOTE_ENTITY_SEQUENCE_HISTORY_LIMIT as u32)));
        assert_eq!(view.sequence_floor, Some(1));

        // Even after entity 0's tombstone is evicted, its old snapshot is
        // below the global floor and cannot resurrect it. A fresh sequence
        // remains acceptable for a legitimate re-entry.
        view.apply(&OutgoingPacket::Snapshot {
            entity_id: 0,
            sequence: 0,
            state: vec![99],
        })
        .unwrap();
        assert!(!view.contains(0));
        assert_eq!(view.snapshots_applied, 0);
        view.apply(&OutgoingPacket::Snapshot {
            entity_id: 0,
            sequence: 2,
            state: vec![1],
        })
        .unwrap();
        assert_eq!(view.get(0), Some(&[1][..]));
    }
}

#[cfg(test)]
mod snapshot_reliability_regressions {
    use super::*;

    fn tracked_state(snapshot_byte: u8, delta: Vec<u8>) -> TrackedEntity {
        TrackedEntity::new(42, 10.0, 0.0, delta, vec![snapshot_byte; 16])
    }

    #[test]
    fn lost_entry_snapshot_retries_until_matching_ack_and_keyframe_repairs_lost_delta() {
        let mut filter = InterestFilter::with_default_config();
        let mut receiver = RemoteEntityView::new();

        let entry = filter.filter_tick(0, (0.0, 0.0), &[tracked_state(1, vec![1])]);
        let OutgoingPacket::Snapshot {
            entity_id: 42,
            sequence: first_sequence,
            ..
        } = entry.packets[0]
        else {
            panic!("entry should produce a snapshot");
        };
        // The first snapshot is lost. No delta is sent without its ACK.
        for _ in 1..SNAPSHOT_RETRANSMIT_INTERVAL_TICKS {
            let waiting = filter.filter_tick(0, (0.0, 0.0), &[tracked_state(1, vec![1])]);
            assert!(waiting.is_empty());
        }
        assert!(!receiver.contains(42));

        // A retry is also lost; an old ACK for the original packet must
        // not clear the newer in-flight sequence or suppress its retry.
        let second_retry = filter.filter_tick(0, (0.0, 0.0), &[tracked_state(11, vec![11])]);
        let second_sequence = second_retry.packets[0].sequence();
        assert!(matches!(
            second_retry.packets[0],
            OutgoingPacket::Snapshot { .. }
        ));
        assert!(second_sequence > first_sequence);
        assert!(!filter.acknowledge_snapshot(0, 42, first_sequence));
        for _ in 1..SNAPSHOT_RETRANSMIT_INTERVAL_TICKS {
            let waiting = filter.filter_tick(0, (0.0, 0.0), &[tracked_state(11, vec![11])]);
            assert!(waiting.is_empty());
        }

        // The next retransmission reaches the receiver. Only its exact ACK
        // stops retries; delayed earlier snapshots cannot overwrite it.
        let third_retry = filter.filter_tick(0, (0.0, 0.0), &[tracked_state(21, vec![21])]);
        let third_sequence = third_retry.packets[0].sequence();
        assert!(third_sequence > second_sequence);
        receiver.apply(&third_retry.packets[0]).unwrap();
        assert_eq!(receiver.get(42), Some(vec![21; 16].as_slice()));
        assert!(filter.acknowledge_snapshot(0, 42, third_sequence));
        assert!(!filter.acknowledge_snapshot(0, 42, second_sequence));
        receiver.apply(&entry.packets[0]).unwrap();
        receiver.apply(&second_retry.packets[0]).unwrap();
        assert_eq!(receiver.get(42), Some(vec![21; 16].as_slice()));
        assert_eq!(receiver.snapshots_applied, 1);

        // One acknowledged delta changes the leading field. A later delta
        // is deliberately dropped, and subsequent empty deltas cannot heal
        // it; the 60-tick full keyframe must restore the complete state.
        let first_delta = filter.filter_tick(0, (0.0, 0.0), &[tracked_state(22, vec![22])]);
        assert_eq!(first_delta.deltas, 1);
        receiver.apply(&first_delta.packets[0]).unwrap();
        let mut pre_keyframe_state = vec![21; 16];
        pre_keyframe_state[0] = 22;
        assert_eq!(receiver.get(42), Some(pre_keyframe_state.as_slice()));

        for tick in 23..=80u8 {
            let (snapshot_byte, delta) = if tick == 30 {
                (0xAA, vec![0xAA])
            } else if tick > 30 {
                (0xAA, Vec::new())
            } else {
                (22, Vec::new())
            };
            let filtered =
                filter.filter_tick(0, (0.0, 0.0), &[tracked_state(snapshot_byte, delta)]);
            assert_eq!(filtered.deltas, 1, "tick {tick} should remain a delta");
            if tick != 30 {
                receiver.apply(&filtered.packets[0]).unwrap();
            }
        }
        assert_eq!(receiver.get(42), Some(pre_keyframe_state.as_slice()));

        let keyframe = filter.filter_tick(0, (0.0, 0.0), &[tracked_state(0xAA, Vec::new())]);
        assert_eq!(keyframe.snapshots, 1);
        let OutgoingPacket::Snapshot { sequence, .. } = keyframe.packets[0] else {
            panic!("60-tick recovery should be a full snapshot");
        };
        receiver.apply(&keyframe.packets[0]).unwrap();
        assert_eq!(receiver.get(42), Some(vec![0xAA; 16].as_slice()));
        assert!(filter.acknowledge_snapshot(0, 42, sequence));
        assert_eq!(receiver.snapshots_applied, 2);
    }
}
