# collab — STANBEYOND Spark item 18: live collaboration

Two editors editing the SAME project at the same time, over
loopback / LAN. Op-based sync: every edit is an op (create object,
move object, set property, delete object, add event row),
serialized as JSON, sent to the peer over UDP, and applied in
arrival order — with deterministic convergence that does not
depend on arrival order.

Status: **BUILT, proven by a real two-instance test** (see "The
two-instance proof"). No built-in AI, no bundled model, no node
graph — the editor hook is dropdowns/checkboxes only, per the
engine rules. Single-player editing is untouched when
collaboration is off: the editor only constructs a
`CollabSession` when the user starts one from the panel.

## Layout

| Module | What it is |
|---|---|
| `op` | `Op` / `OpKind`: the five edit kinds + validation (whitelisted fields, ranges mirroring the editor inspector). Bad ops are rejected, never panics. |
| `doc` | `CollabDoc`: the shared `Project` + Lamport clock + per-field last-writer-wins stamps + object/event ordering keys + the full op log (losers kept). |
| `wire` | `SPK2` UDP datagram protocol: `Hello` (carries the session token) / `AuthRejected` / `JoinAck` / chunked `Snapshot` (`SnapshotStart` + `SnapshotChunk` + per-chunk `ChunkAck`) / `Op` (+ `OpAck`, ack/retry to a cap, then reported) / `Presence` / `Joined` / `Bye`. Decoders reject garbage without panicking. |
| `presence` | `PresenceList`: peer names + selected object, with 10 s staleness pruning. |
| `session` | `CollabSession`: host/join handshake, join-accept flow, op + presence exchange over the netcode transport. |

## The op model

One op = one user edit:

```json
{"seq": 3, "lamport": 3, "origin": "alice-123-456",
 "type": "set_property", "id": "obj-coin",
 "field": "position", "value": [5.0, 1.0, 0.0]}
```

| Op | What it does |
|---|---|
| `create_object` | Add a whole `GameObject` (validated like the editor's placement). |
| `move_object` | Move an object (stamps the `position` field — conflicts exactly like a `set_property` on `position`). |
| `set_property` | Set one whitelisted field (name, position, rotation, scale, visible, asset, kind, physics.*, behaviours.*, material.*, light.*, auto_collider.enabled). |
| `delete_object` | Remove the object by id. |
| `add_event_row` | Append a validated event row (when/condition/action must be in the editor catalogs). |

Every op carries `seq` (per-origin sequence, for dedupe — the
transport retransmits an unacknowledged op until its `OpAck`
arrives or the retry cap is hit) and a Lamport stamp
`(lamport, origin)`, plus `scene` (the scene index it addresses).

## Conflict rule (last-writer-wins per object field)

* **Different fields:** concurrent edits to different fields of
  the same object (or different objects) never conflict — both
  survive.
* **Same field:** the op with the larger `(lamport, origin)` stamp
  wins. The loser is recorded in the op log as `Superseded` with
  its value — nothing is silently lost.
* **Creates:** objects sort by the stamp of the `CreateObject` op
  that made them (pre-existing objects first, in original order),
  so concurrent creates converge to one object order. A create
  whose id already exists is rejected (first create wins) and
  logged.
* **Deletes:** delete of a missing object is rejected and logged;
  deleting clears the object's field stamps, so a later re-create
  starts clean.
* **Event rows:** rows sort by the stamp of the `AddEventRow` op
  that added them, so concurrent adds converge to one row order.

Collaboration edits ANY scene: every op carries the scene index
it addresses (`Op::scene`), and the document routes it to
`project.scenes[scene]` — objects, field stamps, creation order,
delete tombstones, pending edits and event rows are all tracked
per scene. The same object id in two scenes is two independent
objects. An op for a scene the receiving project does not have is
rejected, never misrouted. Snapshots are the whole project JSON,
so they always cover every scene.

## Join flow (host's project wins — only with explicit accept)

1. Joiner sends `Hello` (re-sent until acknowledged), carrying
   its session token; a host with a token configured answers a
   mismatch with `AuthRejected` instead of `JoinAck`.
2. Host replies `JoinAck` + a chunked snapshot (its full project
   JSON, split into ≤700-char pieces — the reused netcode
   transport receives into a 1024-byte buffer, so a whole project
   can never travel as one datagram; the joiner reassembles the
   pieces in order).
3. The joiner holds the snapshot as a **pending offer**: the local
   project is untouched. The panel shows the host's project name +
   object count and asks.
4. Accept replaces the local project with the snapshot (pre-accept
   local edits are discarded — the panel says so first) and sends
   `Joined`; decline discards the offer, sends `Bye`, and the local
   project is untouched.
5. Only after `Joined` does the host accept the joiner's ops; ops
   that arrive early are buffered and applied in order after the
   accept.

## Presence

Each peer broadcasts its display name + selected object id.
Presence is advisory only (never edits the project). Entries go
stale after 10 s without a message; a peer that leaves sends
`Bye` and is removed immediately. The editor panel lists peers
sorted by name.

## The two-instance proof

Required, not optional — item 18 is never claimed working until a
real two-instance test proves it.

**Threaded proof** (`cargo test -p collab --test two_instance`,
4 tests): two `CollabSession`s, each with its own UDP socket on a
different loopback port and its own `CollabDoc`, exchange real ops
over UDP. Edits on each side appear on the other; concurrent
different-field edits both survive; concurrent same-field edits
converge (equal project checksums + equal project JSON on both
sides, loser in the op log); presence is visible both ways. The
same-field test is also run with the send order swapped — the
converged result is identical.

Measured in this VM (2026-11-28, `cargo test -p collab --test
two_instance`): **4/4 pass**; both peers end with identical
project checksums in every test.

## Editor wiring

The editor adopts `CollabPanelState` (`editor::collab_panel` —
mode dropdown Off/Host/Join, host port, join address, display
name, status line, presence list, pending-join offer with
Accept/Decline) and constructs a `CollabSession` from the
validated values:

```rust
use collab::{CollabDoc, CollabSession, suggest_peer_id};
// Host:
let doc = CollabDoc::new(project, suggest_peer_id("Alice"));
let mut session = CollabSession::host(doc, "Alice", "0.0.0.0:7778")?;
// Join:
let mut session = CollabSession::join(doc, "Bob", host_addr)?;
// Pump every editor tick; send edits as the user makes them:
session.pump();
session.send_op(op_kind)?;          // local edit + send to peer
session.send_presence(selected_id); // selection changed
// Joiner, after the user accepts in the panel:
session.accept_join()?;
```

The default host port is **7778** (netcode multiplayer uses
7777 — the two sessions never collide). The session is pumped on
the editor tick; there is no background thread and no auto-run:
nothing happens until the user starts it from the panel, and
`stop()` sends `Bye` and disconnects.

## Verification

`cargo test -p collab` — lib tests (op round-trip + validation,
doc convergence, wire round-trip + rejection, presence, session
handshake/join-accept/decline/presence) + 4 two-instance
integration tests, 0 failures. `cargo test -p editor` — existing
editor tests still green (single-player regression: the panel is
an added field with a default, no existing behaviour changed).

## Known limits (honest)

- **2 peers only** (host + one joiner), like the netcode session.
  3+ peers is post-v0.1.
- **Loopback + LAN only.** No encryption, no NAT traversal, no
  internet play. The handshake has a host-set token (`Hello`
  carries the token; a mismatch is answered `AuthRejected` and
  never connects), but the token travels in cleartext and is not
  encryption: a host with no token configured still accepts any
  Hello, and internet play must NOT be claimed secure until DTLS
  lands. (Same limits as item 10.)
- **Ack/retry, not fire-and-forget:** each op is sent once and
  retransmitted until the peer's `OpAck` arrives (or the retry
  cap — 5 sends — is hit, then the op is reported as
  unacknowledged in the session stats + `last_error`, never
  silently dropped). Snapshot chunks are acked per chunk
  (`ChunkAck`) and retransmitted the same way. The receiver
  dedupes on `(origin, seq)`, so a retransmission never applies
  twice. Loss is proven recoverable by the loopback tests that
  drop the first op / chunk on purpose.
- **Snapshot size cap:** snapshots are chunked, so ordinary
  projects join fine; the joiner refuses a snapshot claiming
  more than 10 MB of project JSON (a sanity cap against a
  runaway peer buffering without bound). A project that big
  should be shared as a file first, then joined — the op stream
  itself has no size problem.
- **LAN latency/jitter/loss beyond loopback, NAT traversal,
  internet play, and two-machine determinism still need two real
  machines.** What was proven here: two instances on one machine,
  real UDP, op sync + conflict convergence + join-accept +
  presence + ack/retry loss recovery + multi-scene routing. What
  was NOT proven: any real-network behaviour, or the GPUI/Android
  rendering of the panel (state only — the shell renders it).

## Dependencies and licences

No new external crates. The crate is std + `serde` 1 (MIT OR
Apache-2.0) + `serde_json` 1 (MIT OR Apache-2.0) — both already
in the workspace lock — plus two in-workspace crates:
`engine-core` (MIT OR Apache-2.0) and `netcode` (MIT OR
Apache-2.0), used only for its UDP transport
(`netcode::transport::UdpTransport`) and its FNV-1a checksum
(`netcode::checksum`). No GPL anywhere.
