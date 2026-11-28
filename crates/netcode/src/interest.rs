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
//!   deltas: the receiving side has no prior state for that entity,
//!   so deltas would be meaningless. An entity crossing outward gets
//!   one [`OutgoingPacket::Despawn`] and then nothing. An entity
//!   inside the set gets one [`OutgoingPacket::Delta`] per tick.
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

use std::collections::{BTreeSet, HashMap};
use world_streaming::{ChunkId, DEFAULT_CHUNK_SIZE};

/// Default view distance in metres (Standard preset).
pub const DEFAULT_RADIUS_M: f64 = 50.0;
/// Default exit hysteresis in metres (0 = exact-boundary rule).
pub const DEFAULT_EXIT_MARGIN_M: f64 = 0.0;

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
        if !(radius_m > 0.0) || !radius_m.is_finite() {
            return Err(format!("interest radius must be positive and finite, got {radius_m}"));
        }
        if !(exit_margin_m >= 0.0) || !exit_margin_m.is_finite() {
            return Err(format!(
                "exit margin must be >= 0 and finite, got {exit_margin_m}"
            ));
        }
        Ok(Self { radius_m, exit_margin_m })
    }

    pub fn from_preset(preset: InterestPreset) -> Self {
        // Presets are all positive by construction.
        Self::new(preset.radius_m()).expect("preset radius is positive")
    }

    /// Radius used for the exit test (radius + hysteresis).
    pub fn exit_radius_m(self) -> f64 {
        self.radius_m + self.exit_margin_m
    }
}

impl Default for InterestConfig {
    fn default() -> Self {
        Self::from_preset(InterestPreset::Standard)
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

    /// Squared distance to a point (avoids a sqrt; the boundary
    /// test compares squared distances, which is exact).
    pub fn dist2_to(&self, x: f64, z: f64) -> f64 {
        let dx = self.x - x;
        let dz = self.z - z;
        dx * dx + dz * dz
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
        entity.dist2_to(self.position.0, self.position.1) <= r * r
    }

    /// Recompute the set from the player's new position and the full
    /// entity list. Returns what entered and what left. Call once
    /// per tick, per player, before filtering that tick's updates.
    pub fn update(
        &mut self,
        position: (f64, f64),
        entities: &[InterestEntity],
    ) -> InterestDelta {
        self.position = position;
        let mut entered = Vec::new();
        let mut exited = Vec::new();
        let mut next: BTreeSet<u32> = BTreeSet::new();
        for entity in entities {
            if self.is_relevant(entity) {
                next.insert(entity.id);
                if !self.members.contains(&entity.id) {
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
        out
    }

    /// Coarse chunk stage: the world-streaming chunks intersecting
    /// the player's interest circle. A chunk is included when the
    /// closest point of its 64 m square to the player is within the
    /// radius. The caller refines with the exact radius test per
    /// entity ([`is_relevant`](Self::is_relevant)) — the chunk set
    /// only bounds the work, it never decides membership.
    pub fn relevant_chunks(&self) -> BTreeSet<ChunkId> {
        relevant_chunks_for(self.position, self.config.radius_m)
    }
}

/// Chunks intersecting a circle of `radius_m` around `position`.
/// Pure function, so the chunk stage is testable without a set.
pub fn relevant_chunks_for(position: (f64, f64), radius_m: f64) -> BTreeSet<ChunkId> {
    let mut out = BTreeSet::new();
    if !(radius_m > 0.0) || !radius_m.is_finite() {
        return out;
    }
    let (px, pz) = position;
    let size = DEFAULT_CHUNK_SIZE;
    let min_cx = ((px - radius_m) / size).floor() as i32;
    let max_cx = ((px + radius_m) / size).floor() as i32;
    let min_cz = ((pz - radius_m) / size).floor() as i32;
    let max_cz = ((pz + radius_m) / size).floor() as i32;
    for cx in min_cx..=max_cx {
        for cz in min_cz..=max_cz {
            let id = ChunkId::new(cx, cz);
            let (min_x, min_z, max_x, max_z) = id.bounds(size);
            // Closest point of the chunk square to the player.
            let cx_closest = px.clamp(min_x, max_x);
            let cz_closest = pz.clamp(min_z, max_z);
            let dx = px - cx_closest;
            let dz = pz - cz_closest;
            if dx * dx + dz * dz <= radius_m * radius_m {
                out.insert(id);
            }
        }
    }
    out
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
        Self { id, x, z, delta, snapshot }
    }

    pub fn as_interest_entity(&self) -> InterestEntity {
        InterestEntity::new(self.id, self.x, self.z)
    }
}

/// One packet the filter emits for one player. Wire format
/// (`encode` / `decode`): `[type u8] [entity id u32 LE]
/// [payload len u32 LE] [payload...]`; type 1 = Delta, 2 =
/// Snapshot, 3 = Despawn (empty payload). The header is 9 bytes.
/// These packets travel on the entity-replication channel only —
/// never on the input or checksum paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutgoingPacket {
    /// Changed fields for an entity already in the player's set.
    Delta { entity_id: u32, payload: Vec<u8> },
    /// Full authoritative state for an entity that just entered
    /// the player's set (snapshot-on-enter, never a delta trickle).
    Snapshot { entity_id: u32, state: Vec<u8> },
    /// The entity left the player's set: stop rendering/tracking it.
    Despawn { entity_id: u32 },
}

impl OutgoingPacket {
    pub const HEADER_LEN: usize = 9;

    pub fn entity_id(&self) -> u32 {
        match self {
            OutgoingPacket::Delta { entity_id, .. }
            | OutgoingPacket::Snapshot { entity_id, .. }
            | OutgoingPacket::Despawn { entity_id } => *entity_id,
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

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.encoded_len());
        let (ty, payload): (u8, &[u8]) = match self {
            OutgoingPacket::Delta { payload, .. } => (1, payload),
            OutgoingPacket::Snapshot { state, .. } => (2, state),
            OutgoingPacket::Despawn { .. } => (3, &[]),
        };
        out.push(ty);
        out.extend_from_slice(&self.entity_id().to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
        out
    }

    /// Decode. `Err` on a bad type, a truncated payload, or trailing
    /// bytes — never a panic.
    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < Self::HEADER_LEN {
            return Err(format!("packet too short: {} bytes", bytes.len()));
        }
        let ty = bytes[0];
        let entity_id = u32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
        let len = u32::from_le_bytes([bytes[5], bytes[6], bytes[7], bytes[8]]) as usize;
        if bytes.len() != Self::HEADER_LEN + len {
            return Err(format!(
                "packet length mismatch: {} bytes for a {len}-byte payload",
                bytes.len()
            ));
        }
        let payload = bytes[Self::HEADER_LEN..].to_vec();
        match ty {
            1 => Ok(OutgoingPacket::Delta { entity_id, payload }),
            2 => Ok(OutgoingPacket::Snapshot { entity_id, state: payload }),
            3 => {
                if len != 0 {
                    return Err("Despawn must have an empty payload".to_string());
                }
                Ok(OutgoingPacket::Despawn { entity_id })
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

/// The filter stage: one [`InterestSet`] per player plus per-player
/// bandwidth accounting. The host owns one of these per session and
/// calls [`filter_tick`](Self::filter_tick) once per tick, per
/// player, with that player's position and the tick's entity list.
///
/// The filter never sees inputs, checksums, or sim state — only
/// [`TrackedEntity`] values — so it cannot drop anything rollback
/// needs. What it drops is unconfirmed/delta entity updates for
/// entities outside a player's area of interest, and nothing else.
#[derive(Debug)]
pub struct InterestFilter {
    sets: HashMap<usize, InterestSet>,
    stats: HashMap<usize, BandwidthStats>,
    config: InterestConfig,
}

impl InterestFilter {
    pub fn new(config: InterestConfig) -> Self {
        Self {
            sets: HashMap::new(),
            stats: HashMap::new(),
            config,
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

    /// Filter one tick's entity updates for one player.
    ///
    /// * Entities that entered the set this tick get a
    ///   [`OutgoingPacket::Snapshot`] carrying their full
    ///   authoritative state — never a delta.
    /// * Entities already in the set get a [`OutgoingPacket::Delta`].
    /// * Entities that left get one [`OutgoingPacket::Despawn`].
    /// * Entities outside the set get nothing: 0 bytes, counted in
    ///   `suppressed`.
    ///
    /// Packets come out in entity-id order (deterministic on every
    /// machine). The filter does not touch inputs, checksums, or sim
    /// state — see [`ReplicationChannel`].
    pub fn filter_tick(
        &mut self,
        player: usize,
        position: (f64, f64),
        entities: &[TrackedEntity],
    ) -> FilteredTick {
        let interest: Vec<InterestEntity> =
            entities.iter().map(|e| e.as_interest_entity()).collect();
        let delta = self.set_for(player).update(position, &interest);
        let entered: BTreeSet<u32> = delta.entered.iter().copied().collect();
        let exited: BTreeSet<u32> = delta.exited.iter().copied().collect();
        let members: BTreeSet<u32> = self.sets[&player]
            .members()
            .into_iter()
            .collect();

        let mut out = FilteredTick::default();
        // Id order, so the packet stream is deterministic.
        let mut sorted: Vec<&TrackedEntity> = entities.iter().collect();
        sorted.sort_by_key(|e| e.id);
        for entity in sorted {
            if entered.contains(&entity.id) {
                out.packets.push(OutgoingPacket::Snapshot {
                    entity_id: entity.id,
                    state: entity.snapshot.clone(),
                });
                out.snapshots += 1;
            } else if members.contains(&entity.id) {
                out.packets.push(OutgoingPacket::Delta {
                    entity_id: entity.id,
                    payload: entity.delta.clone(),
                });
                out.deltas += 1;
            } else {
                out.suppressed += 1;
            }
        }
        for id in &exited {
            out.packets.push(OutgoingPacket::Despawn { entity_id: *id });
            out.despawns += 1;
        }
        // Despawn packets sort after the id-ordered updates (they are
        // for entities no longer in `entities`' id order in general);
        // re-sort the whole list by id for a deterministic stream.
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

/// The receiving side's view of the remote entities: what a peer's
/// [`OutgoingPacket`]s have told this side about the world, applied
/// in arrival order.
///
/// * `Snapshot` fully replaces the entity's stored state (the
///   sender only ever sends a snapshot on entry, when the receiver
///   has no prior state).
/// * `Delta` applies **on top** of the stored state: the payload is
///   a prefix patch — it overwrites the first `payload.len()` bytes
///   of the stored state, and extends it when longer. Games lay out
///   snapshot state with the frequently-changing fields first (for
///   the test sim: x, y), so a delta carries just those leading
///   fields. A delta for an entity with no stored state is an error
///   (the receiver cannot patch state it never got) — the caller
///   counts it and moves on, never panics, never invents state.
/// * `Despawn` removes the entity. Removing an entity that is
///   already gone is a no-op (UDP can duplicate a datagram), still
///   logged so the caller can count despawns.
///
/// The view also keeps a log of every snapshot applied and every
/// despawn, so tests (and the editor) can prove entry delivered a
/// snapshot whose state equals the authoritative state, and exit
/// delivered exactly one despawn.
#[derive(Debug, Clone, Default)]
pub struct RemoteEntityView {
    states: HashMap<u32, Vec<u8>>,
    /// (entity id, state bytes) for every snapshot applied, in order.
    pub snapshot_log: Vec<(u32, Vec<u8>)>,
    /// Entity ids despawned, in arrival order (one entry per Despawn
    /// packet applied, including no-op repeats).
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
    /// stored state to patch — never a panic.
    pub fn apply(&mut self, packet: &OutgoingPacket) -> Result<(), String> {
        match packet {
            OutgoingPacket::Snapshot { entity_id, state } => {
                self.states.insert(*entity_id, state.clone());
                self.snapshot_log.push((*entity_id, state.clone()));
                self.snapshots_applied += 1;
                Ok(())
            }
            OutgoingPacket::Delta { entity_id, payload } => {
                let Some(stored) = self.states.get_mut(entity_id) else {
                    self.deltas_rejected_unknown += 1;
                    return Err(format!(
                        "delta for unknown entity {entity_id}: no snapshot received yet"
                    ));
                };
                if payload.len() > stored.len() {
                    stored.resize(payload.len(), 0);
                }
                stored[..payload.len()].copy_from_slice(payload);
                self.deltas_applied += 1;
                Ok(())
            }
            OutgoingPacket::Despawn { entity_id } => {
                self.states.remove(entity_id);
                self.despawn_log.push(*entity_id);
                Ok(())
            }
        }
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

    /// How many despawns arrived for this entity (exactly 1 in a
    /// clean exit — see the live test).
    pub fn despawn_count(&self, entity_id: u32) -> usize {
        self.despawn_log.iter().filter(|id| **id == entity_id).count()
    }

    /// The snapshot state this view last received for an entity, if
    /// it ever snapshot one in.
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
    pub fn config(&self) -> InterestConfig {
        InterestConfig::from_preset(self.preset)
    }

    /// Feed the panel one player's live bandwidth stats (the shell
    /// calls this about once a second).
    pub fn set_live_bandwidth(&mut self, player: usize, stats: &BandwidthStats) {
        self.status = format!(
            "Player {player}: {} — {}",
            if self.enabled { "interest on" } else { "interest off" },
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
            vec![id as u8; 4],          // 4-byte delta
            vec![id as u8; 16],         // 16-byte full state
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
        // Tick 0: entry -> snapshot (16-byte state + 9-byte header).
        let first = filter.filter_tick(0, (0.0, 0.0), &[tracked(1, 10.0, 0.0)]);
        assert_eq!(first.snapshots, 1);
        assert_eq!(first.deltas, 0);
        assert_eq!(first.bytes_sent, 9 + 16);
        assert_eq!(first.packets.len(), 1);
        assert!(matches!(
            first.packets[0],
            OutgoingPacket::Snapshot { entity_id: 1, .. }
        ));
        // Tick 1: still inside -> delta (4-byte payload + 9-byte header).
        let second = filter.filter_tick(0, (0.0, 0.0), &[tracked(1, 10.0, 0.0)]);
        assert_eq!(second.snapshots, 0);
        assert_eq!(second.deltas, 1);
        assert_eq!(second.bytes_sent, 9 + 4);
        assert!(matches!(
            second.packets[0],
            OutgoingPacket::Delta { entity_id: 1, .. }
        ));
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
        let entering = TrackedEntity::new(5, 10.0, 0.0, vec![1, 2, 3, 4], authoritative_state.clone());
        let out = filter.filter_tick(0, (0.0, 0.0), &[entering]);
        assert_eq!(out.snapshots, 1, "entry must produce a snapshot, not a delta");
        assert_eq!(out.deltas, 0);
        match &out.packets[0] {
            OutgoingPacket::Snapshot { entity_id, state } => {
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
        assert!(matches!(out.packets[0], OutgoingPacket::Despawn { entity_id: 5 }));
        let out = filter.filter_tick(0, (0.0, 0.0), &[tracked(5, 500.0, 0.0)]);
        assert!(out.is_empty(), "after the despawn, a far entity is silent");
        // Re-entering snapshots again (the peer dropped the entity).
        let out = filter.filter_tick(0, (0.0, 0.0), &[tracked(5, 10.0, 0.0)]);
        assert_eq!(out.snapshots, 1, "re-entry must snapshot again");
    }

    #[test]
    fn bandwidth_accounting_numbers_are_sane() {
        let mut filter = InterestFilter::with_default_config();
        // Tick 0: two entries -> 2 snapshots (16 B state + 9 B header each).
        let t0 = filter.filter_tick(
            0,
            (0.0, 0.0),
            &[tracked(1, 5.0, 0.0), tracked(2, 6.0, 0.0), tracked(3, 900.0, 0.0)],
        );
        assert_eq!(t0.bytes_sent, 2 * (9 + 16));
        assert_eq!(t0.suppressed, 1);
        // Tick 1: two deltas (4 B + 9 B each), far one still suppressed.
        let t1 = filter.filter_tick(
            0,
            (0.0, 0.0),
            &[tracked(1, 5.0, 0.0), tracked(2, 6.0, 0.0), tracked(3, 900.0, 0.0)],
        );
        assert_eq!(t1.bytes_sent, 2 * (9 + 4));
        let stats = filter.bandwidth(0);
        assert_eq!(stats.ticks, 2);
        assert_eq!(stats.bytes_sent_total, (2 * 25 + 2 * 13) as u64);
        assert_eq!(stats.bytes_last_tick, 26);
        assert_eq!(stats.peak_bytes_per_tick, 50, "snapshot tick is the peak");
        assert_eq!(stats.deltas_sent, 2);
        assert_eq!(stats.snapshots_sent, 2);
        assert_eq!(stats.suppressed_total, 2);
        assert!((stats.bytes_per_tick_avg() - 38.0).abs() < 1e-9, "avg = 76/2");
        assert!((stats.bytes_per_second() - 38.0 * 60.0).abs() < 1e-9);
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
            OutgoingPacket::Delta { entity_id: 3, payload: vec![1, 2, 3] },
            OutgoingPacket::Snapshot { entity_id: 3, state: vec![9; 20] },
            OutgoingPacket::Despawn { entity_id: 3 },
        ] {
            let bytes = packet.encode();
            assert_eq!(bytes.len(), packet.encoded_len());
            assert_eq!(OutgoingPacket::decode(&bytes).unwrap(), packet);
        }
        assert!(OutgoingPacket::decode(&[]).is_err());
        assert!(OutgoingPacket::decode(&[1u8; 5]).is_err());
        let mut bad_type = OutgoingPacket::Despawn { entity_id: 1 }.encode();
        bad_type[0] = 99;
        assert!(OutgoingPacket::decode(&bad_type).is_err());
        // Truncated payload.
        let full = OutgoingPacket::Delta { entity_id: 1, payload: vec![1, 2, 3] }.encode();
        assert!(OutgoingPacket::decode(&full[..full.len() - 1]).is_err());
        // Despawn with a payload is rejected.
        let mut bad_despawn = OutgoingPacket::Despawn { entity_id: 1 }.encode();
        bad_despawn[5] = 1; // claim 1 payload byte (but none follows)
        assert!(OutgoingPacket::decode(&bad_despawn).is_err());
    }

    #[test]
    fn relevant_chunks_cover_the_circle_and_nothing_far() {
        // Radius 50 m at the origin: the player's own chunk (0,0) and
        // its neighbours are in; chunk (2,0) — 128..192 m away — is out.
        let chunks = relevant_chunks_for((0.0, 0.0), 50.0);
        assert!(chunks.contains(&ChunkId::new(0, 0)));
        assert!(chunks.contains(&ChunkId::new(-1, 0)), "chunk touching the circle counts");
        assert!(!chunks.contains(&ChunkId::new(2, 0)));
        assert!(!chunks.contains(&ChunkId::new(0, 2)));
        // Every chunk in the set really does intersect the circle.
        for id in &chunks {
            let (min_x, min_z, max_x, max_z) = id.bounds(DEFAULT_CHUNK_SIZE);
            let cx = 0.0f64.clamp(min_x, max_x);
            let cz = 0.0f64.clamp(min_z, max_z);
            assert!(cx * cx + cz * cz <= 50.0 * 50.0 + 1e-9, "chunk {id} is outside the circle");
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
        assert!(!set.contains(1), "chunk (0,0) is relevant but 60 m is past the radius");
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
        assert_eq!(panel.config().radius_m, 50.0);
        assert!(panel.select_preset("Far (100 m)").is_ok());
        assert_eq!(panel.config().radius_m, 100.0);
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
    fn remote_view_snapshot_replaces_delta_patches_despawn_removes() {
        let mut view = RemoteEntityView::new();
        // A delta with no prior snapshot is rejected, not applied,
        // and never panics or invents state.
        assert!(view
            .apply(&OutgoingPacket::Delta {
                entity_id: 7,
                payload: vec![1, 2, 3],
            })
            .is_err());
        assert_eq!(view.deltas_rejected_unknown, 1);
        assert!(!view.contains(7));
        // Snapshot fully replaces the state.
        let state = vec![10u8, 20, 30, 40, 50];
        view.apply(&OutgoingPacket::Snapshot {
            entity_id: 7,
            state: state.clone(),
        })
        .unwrap();
        assert_eq!(view.get(7), Some(state.as_slice()));
        assert_eq!(view.snapshots_applied, 1);
        assert_eq!(view.last_snapshot(7), Some(state.as_slice()));
        // Delta applies on top: the first 2 bytes change, the rest
        // of the snapshot survives.
        view.apply(&OutgoingPacket::Delta {
            entity_id: 7,
            payload: vec![11, 21],
        })
        .unwrap();
        assert_eq!(view.get(7), Some(vec![11u8, 21, 30, 40, 50].as_slice()));
        assert_eq!(view.deltas_applied, 1);
        // A longer delta extends the stored state.
        view.apply(&OutgoingPacket::Delta {
            entity_id: 7,
            payload: vec![1, 2, 3, 4, 5, 6, 7],
        })
        .unwrap();
        assert_eq!(view.get(7), Some(vec![1u8, 2, 3, 4, 5, 6, 7].as_slice()));
        // A second snapshot replaces everything again.
        let state2 = vec![9u8; 3];
        view.apply(&OutgoingPacket::Snapshot {
            entity_id: 7,
            state: state2.clone(),
        })
        .unwrap();
        assert_eq!(view.get(7), Some(state2.as_slice()));
        assert_eq!(view.snapshots_applied, 2);
        // Despawn removes it; a repeat despawn is a harmless no-op.
        view.apply(&OutgoingPacket::Despawn { entity_id: 7 }).unwrap();
        assert!(!view.contains(7));
        assert!(view.get(7).is_none());
        assert_eq!(view.despawn_count(7), 1);
        view.apply(&OutgoingPacket::Despawn { entity_id: 7 }).unwrap();
        assert_eq!(view.despawn_count(7), 2, "repeats are logged, not errors");
        assert!(view.is_empty());
        assert!(view.ids().is_empty());
    }
}
