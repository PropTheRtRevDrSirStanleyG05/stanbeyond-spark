# netcode — STANBEYOND Spark item 10: built-in multiplayer with rollback netcode

GGPO-style rollback netcode for 2 players over UDP: deterministic
fixed-timestep simulation (1/60 s tick, matching the engine's physics
step), per-tick input sampling, input delay, state snapshots +
rollback/resimulation on misprediction, per-tick checksums for desync
detection.

Status: **BUILT, proven by a real two-instance test** (see "The
two-instance proof"). No built-in AI, no bundled model, no node graph
— the editor hook is dropdowns/checkboxes only, per the engine rules.

## Layout

| Module | What it is |
|---|---|
| `input` | `PlayerInput`: 4-byte per-tick input (buttons u16 + two i8 axes). Integers only — no floats anywhere in the netcode path. |
| `checksum` | FNV-1a 64-bit state checksums (desync detection). Never Rust's default hasher: it is seeded per process and would report a desync between two identical instances. |
| `sim` | `RollbackSim` trait: the seam any sim plugs into — `save_state` / `load_state` / `step` / `checksum`, plus the determinism contract every implementor must meet. |
| `test_sim` | `DeterministicSim`: integer fixed-point (Q16.16) two-player sim. Proves the core itself without any physics engine in the loop; if the two-instance proof ever fails on this sim, the bug is in the netcode. |
| `rollback` | `RollbackSession`: snapshots (240-tick ring), prediction, rollback/resimulation, confirmed-prefix checksum comparison, desync reporting. |
| `transport` | UDP wire protocol (`SPK1` datagrams): `Hello` / `JoinAck` / `Input` (8-tick redundancy window) / `Checksum` / sequenced `Entity` / `SnapshotAck` (protocol v4). Decoders reject garbage without panicking. |
| `session` | `NetSession`: host/join handshake, per-tick input + checksum exchange, `settle` phase, outgoing-delay (local latency simulation), live interest-filtered entity replication (`Entity` and `SnapshotAck` messages, protocol v4). |
| `scene_adapter` | `SceneSim`: the REAL engine sim — engine-core scene + Rapier physics as a `RollbackSim`. |
| `interest` | Item 56: per-player interest management — the filter stage between the sim and the transport (see below). |
| `editor` | `NetcodePanelState`: framework-free multiplayer panel state (mode dropdown, host/join, status line) for the editor to adopt. |
| `mcp` | MCP tool definitions (`host_netcode_session`, `join_netcode_session`, `netcode_status`, `stop_netcode_session`) as data — the server wiring is shell/coordinator work, not a dependency. |
| `bin/netcode-proof` | Standalone proof peer: runs one side as its own OS process and writes a checksum report (see below). |

## Protocol

- **Tick:** 60 Hz fixed timestep (`TICK_DT = 1/60 s`), matching
  `physics::DEFAULT_TIMESTEP`. The sim never advances by wall clock.
- **Input delay:** 2 ticks (default). Local input sampled now applies
  2 ticks from now, giving the remote input ~33 ms to arrive. The
  first 2 ticks of a session use confirmed `NONE` (nothing was
  sampled before the session started — standard GGPO startup).
- **Prediction:** a missing remote input is predicted as the last
  confirmed remote input (else `NONE`). When the real input arrives
  and differs, the session restores the pre-tick snapshot and
  resimulates up to the current tick.
- **Snapshots:** a ring of the last 240 pre-tick snapshots (4 s).
  The scene adapter's snapshot is the whole Rapier world, serialized
  with Rapier 0.36's `serde-serialize` support — bodies, colliders,
  islands (sleep state), broad-phase, and narrow-phase contact
  manifolds **including the warm-start impulses**. A rollback to a
  tick older than the ring is a counted `missed_rollback`, never a
  panic.
- **Checksums:** FNV-1a over the snapshot bytes, per tick. A tick's
  checksum is sent — and compared — only once the **confirmed
  prefix** covers it (every tick up to it fully confirmed). A checksum
  sent from a predicted state goes stale when its sender rolls back,
  so comparing it early would report a false desync; the prefix rule
  is what makes desync reports trustworthy.
- **Messages** (all integers little-endian, `SPK1` magic + version 4):
  `Hello { token }` (join request, carries the session token),
  `AuthRejected { reason }` (host refused the token),
  `JoinAck { slot, start_tick }`,
  `Input { slot, base_tick, count, count * 4B inputs }`,
  `Checksum { tick, sum }`, `Entity { packet }` (item 56, see below).
  Version 4 is current (u64 ticks, token-carrying `Hello`); older
  peers' datagrams are rejected with a clear
  `unsupported protocol version: N` error
  (counted in `SessionStats::version_mismatches`), never silently
  misparsed. (An earlier draft of this document said "version 2" —
  that was drift; the code has been v4 since the u64-tick change.)

## How the rollback core drives the real engine simulation

`SceneSim` (in `scene_adapter.rs`) owns an engine-core `Scene` + a
Rapier `PhysicsWorld`. Per tick, each player's input sets its
object's horizontal velocity (`move_x` -> vx, `move_y` -> vz for 3D)
at 4 m/s and the jump button applies a 5 N·s upward impulse when the
body is grounded; then the world steps exactly one fixed tick and the
scene is synced back.

Snapshots are whole-world serde JSON (`PhysicsWorld::
snapshot_worlds_json` / `restore_worlds_json`, physics crate). An
earlier version snapshotted only positions + velocities and rebuilt
the world — and the two-instance proof caught it: the first
divergence was tick 45, exactly first ground contact, because the
rebuilt world had lost the solver's warm-start state. The serde
snapshot restores the manifolds too, so resimulation after a
rollback is bit-identical to the uninterrupted run, in contact or
out of it. (The legacy positions encoding survives as a versioned
`0x02` fallback, used only when the worlds hold non-finite floats
and JSON refuses them; a restore from it can diverge in the last
float bits after contact — documented, not hidden.)

## The two-instance proof

Required, not optional — item 10 is never claimed working until a
real two-instance test proves it.

**Threaded proof** (`cargo test -p netcode --test two_instance`,
3 tests): two threads, each with its own UDP socket on a different
loopback port, exchange real inputs over UDP for 180 ticks with
scripted inputs (direction changes every 15 ticks, jumps every 37).
One direction's packets are held N ticks by
`set_outgoing_delay_ticks` (local latency simulation), forcing
mispredictions, rollbacks, and resimulation. Both sides must end
with identical per-tick checksums, no desync, nothing missed.

Measured in this VM (2026-11-28, `cargo test -p netcode
--test two_instance`):

| Proof | Result |
|---|---|
| Test sim (integer), no delay | 180/180 checksums agree, 0 rollbacks both sides |
| Test sim, host delay 5 | 180/180 agree, joiner 19 rollbacks, 82 resimulated ticks, max 5/rollback |
| **Real Rapier scene, host delay 3** | **180/180 agree, joiner 19 rollbacks, 49 resimulated ticks, max 3/rollback** |

**Two-process proof** (`src/bin/netcode-proof.rs`): the same proof
as two separate OS processes. Run a host and a joiner and diff
their checksum sections:

```text
./target/debug/netcode-proof --role host --bind 127.0.0.1:7779 --ticks 180 --delay 3 --sim scene --out host.txt
./target/debug/netcode-proof --role join --bind 127.0.0.1:0 --peer 127.0.0.1:7779 --ticks 180 --delay 0 --sim scene --out join.txt
diff <(sed -n '/^checksums:/,$p' host.txt) <(sed -n '/^checksums:/,$p' join.txt)
```

Measured in this VM (2026-11-28, real Rapier scene, host delay 3):
**180/180 checksums identical, both sides desync-free** — host 11
rollbacks / 11 resimulated ticks, joiner 17 rollbacks / 25
resimulated ticks, 0 missed. A delay-0 control run gives the
identical checksum history, so resimulation equals the
uninterrupted run bit-for-bit.

## Interest management (item 56)

Only network the part of the world each player is near. `interest.rs`
is a filter stage between the sim and the transport: once per tick,
per player, the host runs the tick's entity list through
`InterestFilter::filter_tick` and sends only the packets it returns.

**The interest model.** Each player has an area of interest: a
circle of radius `radius_m` (the view distance) around the player's
(x, z) position. The radius is dropdown-configurable per game
(`InterestPreset`: Close 25 m, **Standard 50 m (default)**, Far
100 m, Very far 200 m, or a custom radius). The boundary is
inclusive: an entity exactly at the radius is inside. An
`exit_margin_m` hysteresis (default 0) keeps an entity in until it
passes `radius + margin`, so one hovering on the boundary does not
flap in and out.

**Spatial partition.** The circle is evaluated in two stages. First
a coarse chunk stage on the world-streaming grid (64 m chunks):
`InterestSet::relevant_chunks` is the set of chunks intersecting
the circle. Regions are named chunk sets, so a region is relevant
exactly when one of its chunks is (`region_is_relevant`). Then a
radius refinement: each entity is tested by exact Euclidean
distance. The chunk stage bounds the work to the neighbourhood;
the radius test decides membership.

**Snapshots, ACKs, and keyframes.** An entity crossing the boundary
inward gets a full-state `OutgoingPacket::Snapshot` carrying its
authoritative state — never a trickle of deltas (the receiver has no
prior state). The sender retries that snapshot every 10 filtered ticks
until the exact sequence is acknowledged; deltas are withheld while a
snapshot is in flight. Acknowledged entities get a full-state keyframe
every 60 filtered ticks, so a lost delta is eventually repaired. All
entity packets carry a monotonically advancing sequence, and the
receiver ignores duplicate or reordered packets. An entity leaving
gets a `Despawn`; an entity outside produces **zero bytes** for that
player. Protocol v4 widens absolute tick fields to u64. Packet layout for the entity submessage is `[type u8] [entity id u32 LE]
[sequence u64 LE] [payload len u32 LE] [payload…]` (17-byte header).
The `SnapshotAck` message carries `entity_id u32 + sequence u64`. The
sequence adds 8 bytes to each entity packet relative to protocol v2;
with the 1,024-byte datagram cap, an entity payload is at most 1,001
bytes.

**Rollback safety (binding).** Interest filtering applies ONLY to
the auxiliary entity-update channel (NPCs, props, projectiles
replicated on top of the deterministic sim). It NEVER touches
player inputs, checksums, or sim state — the filter's API cannot
even express them (it only ever sees `TrackedEntity` values), and
`ReplicationChannel::may_filter` returns `false` for `Input` and
`Checksum` and `true` only for `EntityUpdate`. The proof is
`tests/interest_rollback.rs`: two rollback sessions with remote
inputs 5 ticks late and filtering ON still converge to the
reference checksum history exactly, while a far NPC at 500 m is
suppressed on every tick (0 bytes) and both players snapshot on
entry then flow as acknowledged deltas with periodic keyframes.

**Bandwidth accounting (profiler seam).** Every filter keeps
per-player `BandwidthStats`: total bytes, ticks, last-tick bytes,
peak bytes/tick, deltas / snapshots / despawns sent, suppressed
updates. `bytes_per_tick_avg()` (and `bytes_per_second()`, avg ×
60) is what the profiler shows per player; `summary_line()` is
the one-line form for the editor status line. All numbers are
measured from the packets actually produced — a suppressed entity
contributes exactly 0 bytes. Measured in the updated rollback proof
(120 ticks, 2 players, 1 far NPC): 6,036 bytes total, 50.3 B/tick
average, 68 B/tick peak (two full snapshots), 120 suppressions. This
proof ACKs snapshots immediately; artificial-delay live runs also count
ticks during which deltas are withheld while an ACK is in flight.

**Live wiring (2026-11-28).** The filter stage is wired into the
live path: `NetSession::tick` evaluates the filter every tick (see
"Live wiring" below). The section above describes the model; what
follows is how it runs on the wire.

**Live wiring.** The host-side entity-replication channel lives in
`session.rs`. The shell (or a game) calls
`NetSession::set_entity_provider` with a closure that builds one
[`EntityReplicationFrame`](src/session.rs) per tick from the
post-step sim state — the tick's [`TrackedEntity`] list plus both
players' (x, z) positions. The provider owns the mapping from sim
state to entities, so the session never assumes what an entity is;
it must be deterministic in the sim state (same state -> same
frame), because both sides converge on the same sim state and so
agree on what was sent. Once per tick, after the sim advances,
`tick` runs the frame through the session's `InterestFilter` for
the **remote** player and sends each resulting packet as an
`Entity` message (`SPK1` magic + version 3 + type 4 + the packet's
17-byte-header encoding); the receiver replies with type 5
`SnapshotAck`. Entity packets travel the normal (possibly delayed)
send path, like inputs and checksums, and
`settle` flushes the tail — no entity packet is lost to the delay
at the end of a session. With no provider set, or filtering
switched off (`set_interest_enabled(false)`), the session sends no
entity traffic at all.

**Receiving side.** Incoming `Entity` messages are applied to the
session's [`RemoteEntityView`](src/interest.rs) (see
`NetSession::remote_entity_view`): a snapshot fully replaces the
entity's stored state, a delta patches on top (prefix patch — it
overwrites the leading bytes of the stored state, so games lay out
snapshot state with the fast-changing fields first), a despawn
removes it. A delta for an entity with no stored snapshot is
rejected and counted (`SessionStats::entity_packets_rejected`),
never applied, never a panic. The view logs every snapshot applied
and every despawn, so entry/exit are auditable.

**Inputs and checksums bypass the filter — in the wired path too.**
They travel as `Input` / `Checksum` messages and never pass
through `InterestFilter`: the tick code asserts it
(`debug_assert!` on `ReplicationChannel::may_filter` for all three
channels), and the live proof (`tests/interest_live.rs`,
rollback-with-delay test) shows inputs/checksums flowing on every
tick while entities are suppressed — had an input been filtered,
the per-tick checksums could not match. The editor reads live
bandwidth from `NetSession::interest_bandwidth()` (per remote
player) and packet counts from `SessionStats`
(`entity_packets_sent` / `received` / `rejected`,
`version_mismatches`).

**Measured on the live path** (30 ticks, two `NetSession`s over
loopback, filtering ON, 2 players + near NPC + far NPC + boundary
crosser): 101 entity packets per direction — 4 snapshots, 96
deltas, 1 despawn, 50 suppressions (far NPC every tick + crosser
on its far ticks); the far NPC never appears in the peer's view;
the boundary snapshot equals the authoritative tick-10 state byte
for byte; exactly one despawn lands on exit. With host delay 3
over 120 ticks: 371 entity packets, 230 suppressions, checksums
still identical on every tick after rollback + resimulation.

**Editor wiring.** The editor adopts `InterestPanelState`: an
enable checkbox, a radius dropdown (`InterestPreset::
dropdown_labels`), and a status line fed from `BandwidthStats`
about once a second. Dropdowns and checkboxes only — no node graph.

## Environment quirk (this VM's sandbox)

UDP `sendto(2)` returns `EPERM` here (verified in both Python and
Rust: `bind` works, TCP loopback works, connected-UDP `send` works,
`sendto` fails for loopback and external alike). The transport
therefore uses **connected** UDP sockets (`connect` once the peer is
known, then `send`) — the datagrams on the wire are identical to
`send_to`; only the destination comes from the connected address.
On a machine without that restriction the two forms are
interchangeable.

## Editor wiring

The editor adopts `NetcodePanelState` (mode dropdown Off/Host/Join,
`host_port`, `join_address`, `start_host` / `start_join` / `stop`,
`set_live_status(tick, rollbacks, desynced)` for the status line)
and constructs a `NetSession` from the validated values:

```rust
use netcode::{NetSession, SceneSim};
// Host:
let mut session = NetSession::host(SceneSim::new(scene, ids)?, "0.0.0.0:7777")?;
// Join:
let mut session = NetSession::join(SceneSim::new(scene, ids)?, host_addr)?;
// Per tick (input sampled as a function of the tick it applies to):
session.tick(|tick| sample_local_input(tick));
// After the last tick:
session.settle(std::time::Duration::from_secs(5));
```

The MCP tools in `mcp.rs` are the contract for the server to
implement; they need the same explicit confirmation gate as the
other session-creating MCP tools (opening a UDP socket + starting a
simulation is never auto-run from a chat suggestion).

## Verification

`cargo test -p netcode` — 42 lib tests + 4 interest-live
integration tests + 2 interest-rollback integration tests + 3
two-instance integration tests, 0 failures.
`cargo test -p physics` — 30 tests + 1 doc test,
including the whole-world snapshot tests (`snapshot_restore_is_bit_exact_mid_fall_and_at_rest`).
The lib tests cover: input wire round-trip, FNV vectors,
snapshot round-trips (test sim + real scene), rollback correctness
(wrong prediction resimulates to the reference run exactly),
checksum desync detection (corrupt one input -> divergence reported
at the exact tick, and predicted checksums never false-desync),
host/join handshake, two sessions agreeing with and without forced
late packets, editor panel transitions/validation, MCP tool defs.
The interest tests (15 lib + 2 integration + 4 live) cover: interest-set
add/remove/query, the exact-radius boundary (inside at exactly
50 m, outside a hair past it), far entity = zero bytes, near
entity flows (snapshot on entry, deltas after), boundary crossing
-> snapshot whose state equals the authoritative state byte for
byte, exit -> exactly one despawn then silence, re-entry ->
snapshot again, bandwidth numbers (totals, average, peak, counts),
inputs/checksums never filtered, packet encode/decode round-trip +
garbage rejection, chunk/region relevance, exit hysteresis,
preset dropdown round-trip, per-player sets differing, the
two-player rollback-with-filtering convergence proof, the remote
view (snapshot replaces, delta patches on top, delta-without-
snapshot rejected, despawn removes, repeat despawn harmless),
and — live, in `tests/interest_live.rs` — two real `NetSession`s
over loopback with filtering ON (far silent / near flows /
boundary snapshot equals authoritative state / exit exactly one
despawn, exact packet counts 101 per direction over 30 ticks),
rollback convergence end-to-end with filtering wired in and a
3-tick host delay (120 ticks, 371 entity packets, 230
suppressions, checksums identical), protocol-v1 rejection counted
cleanly with the session carrying on, and garbage entity packets
(truncated, bad packet type, delta for an unknown entity)
rejected without panicking.

## Known limits (honest)

- **2 players only** (host + one joiner). 3+ players and spectators
  are post-v0.1; the `RollbackSim` trait takes input slices so the
  core does not hard-code the count, but the session is 2-player.
- **Loopback + LAN only.** No encryption (DTLS), no NAT traversal,
  no internet play. The wire protocol has a host-set token handshake
  (`Hello` carries the token; a mismatch is answered `AuthRejected`
  and never connects), but the token travels in cleartext and is not
  encryption: a host with no token configured still accepts any
  Hello, and internet play must NOT be claimed secure until DTLS
  lands.
- **LAN latency beyond loopback, NAT traversal, and internet play
  still need two real machines** (and a network between them). What
  was proven here: two instances on one machine, real UDP, forced
  late packets, real Rapier physics, bit-identical checksums.
  What was NOT proven: real-world latency/jitter/loss, two-machine
  determinism (same binary on different hardware — f32 behaviour
  should match on x86-64, but it has not been run), or any
  WAN behaviour.
- **Snapshot size:** whole-world JSON snapshots are a few KB for a
  small scene (17 KB for a 2-body world at tick 0) and live in a
  240-tick ring; large scenes will want a binary encoding (future
  work, not needed at this scale).
- **Fixed body set:** snapshots assume no objects are added or
  removed mid-session (true for a session today; the adapter does
  not support mid-session adds).
- **No state resync:** a rollback to a tick older than the 240-tick
  ring is counted as `missed_rollback` and the session keeps going
  on predictions; a full state resync is post-v0.1 work.
- **Checksums are compared only below the confirmed prefix** (see
  Protocol): a desync on the very last ticks is reported after
  `settle`, not mid-game.

## Dependencies and licences

No new external crates. The crate is std-only plus three
in-workspace crates (`engine-core`, `physics`, `world-streaming`,
all MIT OR Apache-2.0, same as the workspace). Enabling the whole-world
snapshot added Rapier's `serde-serialize` feature to the physics
crate's existing Rapier 0.36.1 dependency (Apache-2.0, no licence
change); it pulled one new transitive crate, `serde_arrays`
(MIT OR Apache-2.0), already present in `Cargo.lock`. Item 56 added
the in-workspace `world-streaming` dependency (chunk grid only);
it brings no new external crate — `world-streaming` itself depends
only on `serde` (MIT OR Apache-2.0) and `thiserror` (MIT OR
Apache-2.0), both already in `Cargo.lock`. The item-56 live wiring
(protocol v4 `Entity` / `SnapshotAck` messages, session channel,
`RemoteEntityView`) added no new dependency at all.
