//! The collaborative document: one `Project` plus the state that
//! makes two copies of it converge.
//!
//! [`CollabDoc`] owns the project both editors share, a Lamport
//! clock, one last-writer-wins stamp per `(object id, field)`, an
//! ordering key per object and per event row, and the full op log.
//!
//! ## Convergence rules (all deterministic — same inputs, same
//! result on both sides, whatever the arrival order)
//!
//! * **Different fields:** concurrent edits to different fields of
//!   the same object (or different objects) never conflict — both
//!   survive. The field stamps are independent.
//! * **Same field:** the op with the larger `(lamport, origin)`
//!   stamp wins; the loser is recorded in the op log as
//!   [`OpOutcome::Superseded`] with its value, so nothing is
//!   silently lost.
//! * **Creates:** objects are kept sorted by the stamp of the
//!   `CreateObject` op that made them (pre-existing objects sort
//!   first, stamp `(0, "")`, in their original order). Two peers
//!   creating different objects concurrently therefore end up with
//!   the same object order. Concurrent creates that reuse an id are
//!   resolved by the same `(lamport, origin)` order: the newer object
//!   replaces the older generation, independent of arrival order.
//! * **Deletes:** a delete of a missing object records a tombstone, so
//!   an earlier create delivered later cannot resurrect it. Deleting
//!   an object clears its field stamps, so a later re-create starts clean.
//! * **Event rows:** rows are kept sorted by the stamp of the
//!   `AddEventRow` op that added them, so concurrent adds converge
//!   to one row order on both sides.
//!
//! Collaboration edits ANY scene, not just the first: every op
//! carries the scene index it addresses (`Op::scene`), and the
//! document routes it to `project.scenes[scene]` — objects,
//! field stamps, creation order, delete tombstones, pending edits
//! and event rows are all tracked per scene. The same object id
//! in two scenes is two independent objects. An op whose scene
//! does not exist in the receiving project is rejected, never
//! misrouted to another scene. Snapshots are the whole project
//! JSON, so they always cover every scene.

use crate::op::{validate_game_object, validate_op, Op, OpKind};
use engine_core::{GameObject, Light, LightType, MaterialKind, ObjectKind, Project, Shape, Vec3};
use std::collections::{HashMap, HashSet};

/// What happened to one op. Every outcome is recorded in the op
/// log — including the losing side of a conflict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpOutcome {
    /// Applied to the document.
    Applied,
    /// Valid op, but a newer stamp already holds this field or object
    /// lifecycle state — the existing value stands. The op stays logged.
    Superseded,
    /// Invalid op, or a field edit that cannot apply (for example,
    /// setting a light field on an object with no light). The reason
    /// is in the log entry's `detail`.
    Rejected,
    /// A field edit is waiting for its target object generation to arrive.
    Pending,
    /// An exact `(origin, seq)` duplicate — the transport re-sends
    /// each op, so this is normal, not an error.
    Duplicate,
}

/// One entry in the op log: the op, what happened to it, and why.
#[derive(Debug, Clone)]
pub struct LogEntry {
    pub op: Op,
    pub outcome: OpOutcome,
    pub detail: String,
}

/// The shared document: a `Project` plus convergence state.
pub struct CollabDoc {
    project: Project,
    /// This peer's id (display name + session suffix).
    peer_id: String,
    /// Lamport clock. Incremented on every local op; raised to
    /// `max(local, received)` on every received op.
    lamport: u64,
    /// Next local `seq` (starts at 1).
    next_seq: u64,
    /// Last-writer-wins stamp per `(scene, object id, field)`.
    stamps: HashMap<(usize, String, String), (u64, String, u64)>,
    /// Creation stamp per `(scene, object id)` (drives object order).
    object_order: HashMap<(usize, String), (u64, String, u64)>,
    /// Latest delete stamp per `(scene, object id)`; retained across recreates so
    /// delayed older deletes cannot remove a newer generation.
    delete_stamps: HashMap<(usize, String), (u64, String, u64)>,
    /// Field edits delivered before the object generation they target.
    pending_edits: HashMap<(usize, String), Vec<Op>>,
    /// Creation stamp per event row, per scene, parallel to
    /// `project.scenes[scene].events`.
    event_stamps: Vec<Vec<(u64, String, u64)>>,
    /// Every op ever seen, in arrival order, with its outcome.
    log: Vec<LogEntry>,
    /// `(origin, seq)` pairs already applied/seen (dedupe).
    seen: HashSet<(String, u64)>,
}

impl CollabDoc {
    /// New document around `project`, owned by `peer_id`. A project
    /// with no scenes gains one empty main scene.
    pub fn new(mut project: Project, peer_id: impl Into<String>) -> Self {
        if project.scenes.is_empty() {
            project.scenes.push(engine_core::Scene {
                name: "Main".to_string(),
                objects: vec![],
                events: vec![],
                active_camera_id: None,
                background: [0.1, 0.12, 0.18],
                lighting_quality: engine_core::QualityMode::Auto,
                frame_gen: engine_core::FrameGenMode::Auto,
                respawn_point: None,
            });
        }
        // Pre-existing rows sort as pre-existing (stamp (0, "")),
        // in their original order — without this the insert
        // position for the first remote add would be computed
        // against an empty stamp list and land at 0. One stamp
        // list per scene.
        let event_stamps = project
            .scenes
            .iter()
            .map(|s| vec![(0, String::new(), 0); s.events.len()])
            .collect();
        Self {
            project,
            peer_id: peer_id.into(),
            lamport: 0,
            next_seq: 1,
            stamps: HashMap::new(),
            object_order: HashMap::new(),
            delete_stamps: HashMap::new(),
            pending_edits: HashMap::new(),
            event_stamps,
            log: Vec::new(),
            seen: HashSet::new(),
        }
    }

    /// A document seeded from the example scene (handy for tests
    /// and for the two-instance proof).
    pub fn example(peer_id: impl Into<String>) -> Self {
        let mut project = Project::new("Collab Game");
        project.scenes[0] = engine_core::example_scene();
        Self::new(project, peer_id)
    }

    pub fn peer_id(&self) -> &str {
        &self.peer_id
    }

    pub fn project(&self) -> &Project {
        &self.project
    }

    pub fn lamport(&self) -> u64 {
        self.lamport
    }

    /// The main (first) scene.
    pub fn scene(&self) -> &engine_core::Scene {
        &self.project.scenes[0]
    }

    /// The scene at `index`, if the project has one.
    pub fn scene_at(&self, index: usize) -> Option<&engine_core::Scene> {
        self.project.scenes.get(index)
    }

    /// How many scenes the project has.
    pub fn scene_count(&self) -> usize {
        self.project.scenes.len()
    }

    /// Append a scene to the project (the editor's "add scene"
    /// action). The new scene starts with empty convergence state
    /// (no stamps, no rows beyond its own events, which sort as
    /// pre-existing). Ops can address it by its index from now on.
    pub fn add_scene(&mut self, scene: engine_core::Scene) {
        self.event_stamps
            .push(vec![(0, String::new(), 0); scene.events.len()]);
        self.project.scenes.push(scene);
    }

    /// The op log: every op seen, in arrival order, with its
    /// outcome. Losers and rejects are here, not dropped.
    pub fn op_log(&self) -> &[LogEntry] {
        &self.log
    }

    /// Deterministic checksum of the whole project (FNV-1a over the
    /// canonical project JSON, via netcode's checksum — the same
    /// function the rollback proof uses, so two docs with equal
    /// checksums hold equal projects). The two-instance proof
    /// compares this across peers.
    pub fn project_checksum(&self) -> u64 {
        let json = serde_json::to_string(&self.project).expect("project always serializes");
        netcode::checksum::checksum_bytes(json.as_bytes())
    }

    /// Full-project snapshot JSON (the join handshake payload).
    pub fn snapshot_json(&self) -> Result<String, String> {
        self.project
            .to_json()
            .map_err(|e| format!("snapshot serialize failed: {e}"))
    }

    /// Replace the whole project with a snapshot (the join-accept
    /// step — see `CollabSession::accept_join`). Convergence state
    /// resets: every object/row in the snapshot sorts as
    /// pre-existing (stamp `(0, "")`), the op log is kept (it is
    /// history, not state) and the Lamport clock is kept (it only
    /// ever grows).
    pub fn replace_project(&mut self, project: Project) -> Result<(), String> {
        if project.scenes.is_empty() {
            return Err("snapshot has no scenes".to_string());
        }
        if project.name.trim().is_empty() {
            return Err("snapshot project name must not be empty".to_string());
        }
        self.project = project;
        self.stamps.clear();
        self.object_order.clear();
        self.delete_stamps.clear();
        self.pending_edits.clear();
        self.event_stamps = self
            .project
            .scenes
            .iter()
            .map(|s| vec![(0, String::new(), 0); s.events.len()])
            .collect();
        Ok(())
    }

    /// Create a local op in the main (first) scene: stamp it
    /// (`lamport + 1`, next `seq`), validate it, apply it, log it.
    /// Returns the stamped op (the caller sends it to the peer) or
    /// an error — on error nothing was applied and no sequence
    /// number was consumed. See
    /// [`local_op_in_scene`](Self::local_op_in_scene) for other scenes.
    pub fn local_op(&mut self, kind: OpKind) -> Result<Op, String> {
        self.local_op_in_scene(kind, 0)
    }

    /// Create a local op addressing scene `scene`: same contract
    /// as [`local_op`](Self::local_op), routed to
    /// `project.scenes[scene]`. Errors when the scene does not
    /// exist.
    pub fn local_op_in_scene(&mut self, kind: OpKind, scene: usize) -> Result<Op, String> {
        let scene_count = self.project.scenes.len();
        if scene >= scene_count {
            return Err(format!(
                "no scene {scene} (project has {scene_count} scene(s))"
            ));
        }
        // Existence pre-checks, before stamping, so a rejected
        // local edit consumes no sequence number.
        match &kind {
            OpKind::CreateObject { object } => {
                validate_game_object(object)?;
                if self.project.scenes[scene]
                    .objects
                    .iter()
                    .any(|o| o.id == object.id)
                {
                    return Err(format!(
                        "an object with id '{}' already exists in scene {scene}",
                        object.id
                    ));
                }
            }
            OpKind::DeleteObject { id }
            | OpKind::MoveObject { id, .. }
            | OpKind::SetProperty { id, .. } => {
                if !self.project.scenes[scene]
                    .objects
                    .iter()
                    .any(|o| o.id == *id)
                {
                    return Err(format!("no object with id '{id}' in scene {scene}"));
                }
                if let OpKind::SetProperty { field, value, .. } = &kind {
                    crate::op::validate_set_property(field, value)?;
                    if field.starts_with("light.") && field != "light.type" {
                        let obj = self.project.scenes[scene]
                            .objects
                            .iter()
                            .find(|o| o.id == *id)
                            .unwrap();
                        if obj.light.is_none() {
                            return Err(
                                "selected object has no light (set a light type first)".to_string()
                            );
                        }
                    }
                }
            }
            OpKind::AddEventRow { row } => crate::op::validate_event_row(row)?,
        }
        let next_lamport = self
            .lamport
            .checked_add(1)
            .ok_or_else(|| "Lamport clock exhausted".to_string())?;
        let next_seq = self
            .next_seq
            .checked_add(1)
            .ok_or_else(|| "operation sequence exhausted".to_string())?;
        let op = Op {
            seq: self.next_seq,
            lamport: next_lamport,
            origin: self.peer_id.clone(),
            scene,
            kind,
        };
        validate_op(&op)?;
        self.lamport = next_lamport;
        self.next_seq = next_seq;
        self.seen.insert((op.origin.clone(), op.seq));
        // Record the stamp: a later remote op on the same field
        // must compare against this local edit, not against an
        // empty stamp table (otherwise a stale remote op would
        // overwrite a newer local one).
        if let Some((id, field)) = op.field_key() {
            let stamp = op.stamp();
            self.stamps
                .insert((scene, id, field), (stamp.0, stamp.1.to_string(), stamp.2));
        }
        // A local op's stamp is always newer than anything this doc
        // has seen for that field (the clock only grows), so it
        // always applies.
        let outcome = self.apply_unchecked(&op);
        debug_assert_eq!(outcome, OpOutcome::Applied);
        self.log.push(LogEntry {
            op: op.clone(),
            outcome,
            detail: "local edit".to_string(),
        });
        Ok(op)
    }

    /// Receive a remote op: validate, dedupe, raise the Lamport
    /// clock, then apply-or-supersede-or-reject. Never panics on
    /// any input; every result is logged and returned.
    pub fn receive_op(&mut self, op: Op) -> OpOutcome {
        if let Err(e) = validate_op(&op) {
            let outcome = OpOutcome::Rejected;
            self.log.push(LogEntry {
                op,
                outcome: outcome.clone(),
                detail: e,
            });
            return outcome;
        }
        if !self.seen.insert((op.origin.clone(), op.seq)) {
            let outcome = OpOutcome::Duplicate;
            self.log.push(LogEntry {
                op,
                outcome: outcome.clone(),
                detail: "already seen (transport re-send)".to_string(),
            });
            return outcome;
        }
        // Multi-scene routing: the op addresses op.scene, and only
        // that scene. An op for a scene this project does not have
        // is rejected — never misrouted to another scene.
        let scene = op.scene;
        if scene >= self.project.scenes.len() {
            return self.log_rejected(
                op,
                format!(
                    "op targets scene {scene}, but the project has only {} scene(s)",
                    self.project.scenes.len()
                ),
            );
        }
        self.lamport = self.lamport.max(op.lamport);
        // A field edit may overtake its create on the transport. Keep it
        // pending until the object generation arrives, unless a delete
        // already proves that the edit is stale.
        if let OpKind::MoveObject { id, .. } | OpKind::SetProperty { id, .. } = &op.kind {
            if !self.project.scenes[scene]
                .objects
                .iter()
                .any(|object| object.id == *id)
            {
                if self
                    .delete_stamps
                    .get(&(scene, id.clone()))
                    .is_some_and(|deleted| op.stamp() <= (deleted.0, deleted.1.as_str(), deleted.2))
                {
                    return self
                        .log_superseded(op, "field edit predates the latest delete".to_string());
                }
                self.pending_edits
                    .entry((scene, id.clone()))
                    .or_default()
                    .push(op.clone());
                return self.log_pending(
                    op,
                    "waiting for the create of the edited object".to_string(),
                );
            }
            if let OpKind::SetProperty { field, .. } = &op.kind {
                if field.starts_with("light.") && field != "light.type" {
                    let has_light = self.project.scenes[scene]
                        .objects
                        .iter()
                        .find(|object| object.id == *id)
                        .is_some_and(|object| object.light.is_some());
                    if !has_light {
                        return self.log_rejected(
                            op,
                            "object has no light (set a light type first)".to_string(),
                        );
                    }
                }
            }
        }
        let lifecycle_error = match &op.kind {
            OpKind::CreateObject { object } => {
                let stamp = op.stamp();
                if self.project.scenes[scene]
                    .objects
                    .iter()
                    .any(|existing| existing.id == object.id)
                {
                    let created = self
                        .object_order
                        .get(&(scene, object.id.clone()))
                        .cloned()
                        .unwrap_or((0, String::new(), 0));
                    if (stamp.0, stamp.1, stamp.2) <= (created.0, created.1.as_str(), created.2) {
                        Some(
                            "older create cannot replace the current object generation".to_string(),
                        )
                    } else {
                        None
                    }
                } else if let Some(deleted) = self.delete_stamps.get(&(scene, object.id.clone())) {
                    if (stamp.0, stamp.1, stamp.2) <= (deleted.0, deleted.1.as_str(), deleted.2) {
                        Some(format!(
                            "create stamp ({}, {:?}) is not newer than delete stamp ({}, {:?})",
                            stamp.0, stamp.1, deleted.0, deleted.1
                        ))
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            OpKind::DeleteObject { id } => {
                let stamp = op.stamp();
                let created = self
                    .object_order
                    .get(&(scene, id.clone()))
                    .cloned()
                    .unwrap_or((0, String::new(), 0));
                if (stamp.0, stamp.1, stamp.2) <= (created.0, created.1.as_str(), created.2) {
                    Some("delete predates the current object generation".to_string())
                } else if let Some(deleted) = self.delete_stamps.get(&(scene, id.clone())) {
                    if (stamp.0, stamp.1, stamp.2) <= (deleted.0, deleted.1.as_str(), deleted.2) {
                        Some("an equal or newer delete was already recorded".to_string())
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            OpKind::MoveObject { id, .. } | OpKind::SetProperty { id, .. } => {
                let stamp = op.stamp();
                let created = self
                    .object_order
                    .get(&(scene, id.clone()))
                    .cloned()
                    .unwrap_or((0, String::new(), 0));
                if (stamp.0, stamp.1, stamp.2) <= (created.0, created.1.as_str(), created.2) {
                    Some("field edit predates the current object generation".to_string())
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some(detail) = lifecycle_error {
            return self.log_superseded(op, detail);
        }
        // Per-field last-writer-wins for set-property / move.
        if let Some((id, field)) = op.field_key() {
            let stamp = op.stamp();
            let key = (scene, id, field);
            if let Some(prev) = self.stamps.get(&key) {
                if (stamp.0, stamp.1, stamp.2) <= (prev.0, prev.1.as_str(), prev.2) {
                    let outcome = OpOutcome::Superseded;
                    self.log.push(LogEntry {
                        op,
                        outcome: outcome.clone(),
                        detail: format!(
                            "superseded by stamp ({}, {:?}) — existing value stands",
                            prev.0, prev.1
                        ),
                    });
                    return outcome;
                }
            }
            self.stamps
                .insert(key, (stamp.0, stamp.1.to_string(), stamp.2));
        }
        let outcome = self.apply_unchecked(&op);
        self.log.push(LogEntry {
            op,
            outcome: outcome.clone(),
            detail: match outcome {
                OpOutcome::Applied => "applied".to_string(),
                OpOutcome::Rejected => "apply failed (see log)".to_string(),
                _ => "applied".to_string(),
            },
        });
        outcome
    }

    fn log_rejected(&mut self, op: Op, detail: String) -> OpOutcome {
        self.log.push(LogEntry {
            op,
            outcome: OpOutcome::Rejected,
            detail,
        });
        OpOutcome::Rejected
    }

    fn log_superseded(&mut self, op: Op, detail: String) -> OpOutcome {
        self.log.push(LogEntry {
            op,
            outcome: OpOutcome::Superseded,
            detail,
        });
        OpOutcome::Superseded
    }

    fn log_pending(&mut self, op: Op, detail: String) -> OpOutcome {
        self.log.push(LogEntry {
            op,
            outcome: OpOutcome::Pending,
            detail,
        });
        OpOutcome::Pending
    }

    fn settle_pending_log(&mut self, op: &Op, outcome: OpOutcome, detail: String) {
        if let Some(entry) = self
            .log
            .iter_mut()
            .rev()
            .find(|entry| entry.op.origin == op.origin && entry.op.seq == op.seq)
        {
            entry.outcome = outcome;
            entry.detail = detail;
        }
    }

    fn replay_pending_edits(&mut self, scene: usize, id: &str, created: (u64, &str, u64)) {
        let Some(mut edits) = self.pending_edits.remove(&(scene, id.to_string())) else {
            return;
        };
        edits.sort_by(|a, b| a.stamp().cmp(&b.stamp()));
        for edit in edits {
            let stamp = edit.stamp();
            if (stamp.0, stamp.1, stamp.2) <= created {
                self.settle_pending_log(
                    &edit,
                    OpOutcome::Superseded,
                    "field edit predates the current object generation".to_string(),
                );
                continue;
            }
            if let Some((edited_id, field)) = edit.field_key() {
                let key = (scene, edited_id, field);
                if self.stamps.get(&key).is_some_and(|previous| {
                    (stamp.0, stamp.1, stamp.2) <= (previous.0, previous.1.as_str(), previous.2)
                }) {
                    self.settle_pending_log(
                        &edit,
                        OpOutcome::Superseded,
                        "superseded by a newer field edit".to_string(),
                    );
                    continue;
                }
                self.stamps
                    .insert(key, (stamp.0, stamp.1.to_string(), stamp.2));
            }
            let outcome = self.apply_unchecked(&edit);
            let detail = match outcome {
                OpOutcome::Applied => "applied after the object create arrived".to_string(),
                OpOutcome::Rejected => "field edit cannot apply to the created object".to_string(),
                _ => "field edit could not be applied".to_string(),
            };
            self.settle_pending_log(&edit, outcome, detail);
        }
    }

    /// Apply an op that has already passed validation and lifecycle
    /// ordering checks. Returns `Applied` (or `Rejected` if a set
    /// fails at apply time — defensive; validation should have
    /// caught it).
    fn apply_unchecked(&mut self, op: &Op) -> OpOutcome {
        // The scene this op addresses (validated by the caller:
        // local ops stamp a real scene, received ops passed the
        // scene-exists check in receive_op).
        let scene_idx = op.scene;
        match &op.kind {
            OpKind::CreateObject { object } => {
                let stamp = op.stamp();
                // A newer generation supersedes the current object, but
                // edits already applied with later stamps belong to this
                // generation regardless of delivery order.
                let has_existing_generation = self.project.scenes[scene_idx]
                    .objects
                    .iter()
                    .any(|existing| existing.id == object.id);
                if has_existing_generation {
                    let newer_edits: Vec<Op> = self
                        .log
                        .iter()
                        .filter(|entry| {
                            entry.outcome == OpOutcome::Applied
                                && entry.op.scene == scene_idx
                                && entry.op.stamp() > stamp
                                && matches!(
                                    &entry.op.kind,
                                    OpKind::MoveObject { id: edited_id, .. }
                                        | OpKind::SetProperty { id: edited_id, .. }
                                        if edited_id == &object.id
                                )
                        })
                        .map(|entry| entry.op.clone())
                        .collect();
                    if !newer_edits.is_empty() {
                        self.pending_edits
                            .entry((scene_idx, object.id.clone()))
                            .or_default()
                            .extend(newer_edits);
                    }
                }
                self.project.scenes[scene_idx]
                    .objects
                    .retain(|existing| existing.id != object.id);
                self.stamps
                    .retain(|(s, id, _), _| !(s == &scene_idx && id == &object.id));
                self.object_order.insert(
                    (scene_idx, object.id.clone()),
                    (stamp.0, stamp.1.to_string(), stamp.2),
                );
                self.project.scenes[scene_idx].objects.push(object.clone());
                self.sort_objects(scene_idx);
                self.replay_pending_edits(scene_idx, &object.id, (stamp.0, stamp.1, stamp.2));
                OpOutcome::Applied
            }
            OpKind::DeleteObject { id } => {
                let stamp = op.stamp();
                // An edit can arrive first even though its stamp places it
                // after this reordered delete. Replay it onto a pending
                // recreate rather than losing it with the old generation.
                let post_delete_edits: Vec<Op> = self
                    .log
                    .iter()
                    .filter(|entry| {
                        entry.outcome == OpOutcome::Applied
                            && entry.op.scene == scene_idx
                            && entry.op.stamp() > stamp
                            && matches!(
                                &entry.op.kind,
                                OpKind::MoveObject { id: edited_id, .. }
                                    | OpKind::SetProperty { id: edited_id, .. }
                                    if edited_id == id
                            )
                    })
                    .map(|entry| entry.op.clone())
                    .collect();
                let scene = &mut self.project.scenes[scene_idx];
                if let Some(idx) = scene.objects.iter().position(|o| &o.id == id) {
                    scene.objects.remove(idx);
                }
                self.object_order.remove(&(scene_idx, id.clone()));
                self.stamps
                    .retain(|(s, oid, _), _| !(s == &scene_idx && oid == id));
                self.delete_stamps.insert(
                    (scene_idx, id.clone()),
                    (stamp.0, stamp.1.to_string(), stamp.2),
                );

                let latest_delete = self
                    .delete_stamps
                    .get(&(scene_idx, id.clone()))
                    .cloned()
                    .unwrap_or((stamp.0, stamp.1.to_string(), stamp.2));
                if let Some(mut edits) = self.pending_edits.remove(&(scene_idx, id.clone())) {
                    let mut later = Vec::new();
                    for edit in edits.drain(..) {
                        if edit.stamp()
                            <= (latest_delete.0, latest_delete.1.as_str(), latest_delete.2)
                        {
                            self.settle_pending_log(
                                &edit,
                                OpOutcome::Superseded,
                                "superseded by the latest delete".to_string(),
                            );
                        } else {
                            later.push(edit);
                        }
                    }
                    if !later.is_empty() {
                        self.pending_edits.insert((scene_idx, id.clone()), later);
                    }
                }
                if !post_delete_edits.is_empty() {
                    let edits = self
                        .pending_edits
                        .entry((scene_idx, id.clone()))
                        .or_default();
                    edits.extend(post_delete_edits);
                }
                OpOutcome::Applied
            }
            OpKind::MoveObject { id, position } => {
                let scene = &mut self.project.scenes[scene_idx];
                match scene.objects.iter_mut().find(|o| &o.id == id) {
                    Some(obj) => {
                        obj.position = *position;
                        OpOutcome::Applied
                    }
                    None => OpOutcome::Rejected,
                }
            }
            OpKind::SetProperty { id, field, value } => {
                let scene = &mut self.project.scenes[scene_idx];
                match scene.objects.iter_mut().find(|o| &o.id == id) {
                    Some(obj) => match apply_field(obj, field, value) {
                        Ok(()) => OpOutcome::Applied,
                        // Validation already passed; this is
                        // defensive — the caller logs the outcome
                        // once, so apply must not log as well.
                        Err(_) => OpOutcome::Rejected,
                    },
                    None => OpOutcome::Rejected,
                }
            }
            OpKind::AddEventRow { row } => {
                let stamp = op.stamp();
                let stamps = &mut self.event_stamps[scene_idx];
                let pos = stamps
                    .iter()
                    .position(|s| (s.0, s.1.as_str(), s.2) > (stamp.0, stamp.1, stamp.2))
                    .unwrap_or(stamps.len());
                self.project.scenes[scene_idx]
                    .events
                    .insert(pos, row.clone());
                self.event_stamps[scene_idx].insert(pos, (stamp.0, stamp.1.to_string(), stamp.2));
                OpOutcome::Applied
            }
        }
    }

    /// Stable-sort one scene's objects by creation stamp
    /// (pre-existing objects sort first, stamp `(0, "")`, in
    /// original order).
    fn sort_objects(&mut self, scene: usize) {
        let order = &self.object_order;
        self.project.scenes[scene].objects.sort_by(|a, b| {
            let ka = order
                .get(&(scene, a.id.clone()))
                .cloned()
                .unwrap_or((0, String::new(), 0));
            let kb = order
                .get(&(scene, b.id.clone()))
                .cloned()
                .unwrap_or((0, String::new(), 0));
            ka.cmp(&kb)
        });
    }
}

/// Apply one validated set-property value to an object. The field
/// whitelist + ranges were already checked by `validate_set_property`;
/// this only does the assignment (and the light attach for
/// `light.type`).
fn apply_field(obj: &mut GameObject, field: &str, value: &serde_json::Value) -> Result<(), String> {
    let num = |v: &serde_json::Value| -> Result<f32, String> {
        v.as_f64()
            .map(|n| n as f32)
            .ok_or_else(|| format!("{field} must be a number"))
    };
    let vec3 = |v: &serde_json::Value| -> Result<[f32; 3], String> {
        let arr = v
            .as_array()
            .ok_or_else(|| format!("{field} must be a [x, y, z] array"))?;
        Ok([
            arr[0].as_f64().unwrap_or(0.0) as f32,
            arr[1].as_f64().unwrap_or(0.0) as f32,
            arr[2].as_f64().unwrap_or(0.0) as f32,
        ])
    };
    let flag = |v: &serde_json::Value| -> Result<bool, String> {
        v.as_bool()
            .ok_or_else(|| format!("{field} must be a boolean"))
    };
    let text = |v: &serde_json::Value| -> Result<String, String> {
        v.as_str()
            .map(|s| s.to_string())
            .ok_or_else(|| format!("{field} must be a string"))
    };
    match field {
        "name" => obj.name = text(value)?,
        "position" => {
            let v = vec3(value)?;
            obj.position = Vec3::new(v[0], v[1], v[2]);
        }
        "rotation" => {
            let v = vec3(value)?;
            obj.rotation = Vec3::new(v[0], v[1], v[2]);
        }
        "scale" => {
            let v = vec3(value)?;
            obj.scale = Vec3::new(v[0], v[1], v[2]);
        }
        "visible" => obj.visible = flag(value)?,
        "asset" => {
            obj.asset = if value.is_null() {
                None
            } else {
                Some(text(value)?)
            };
        }
        "kind" => {
            obj.kind = match text(value)?.as_str() {
                "sprite_2d" => ObjectKind::Sprite2d,
                "model_3d" => ObjectKind::Model3d,
                "box_3d" => ObjectKind::Box3d,
                "light" => ObjectKind::Light,
                "camera" => ObjectKind::Camera,
                "text" => ObjectKind::Text,
                other => return Err(format!("unknown object kind '{other}'")),
            };
        }
        "physics.enabled" => obj.physics.enabled = flag(value)?,
        "physics.is_static" => obj.physics.is_static = flag(value)?,
        "physics.ccd" => obj.physics.ccd = flag(value)?,
        "physics.mass_kg" => obj.physics.mass_kg = num(value)?,
        "physics.friction" => obj.physics.friction = num(value)?,
        "physics.restitution" => obj.physics.restitution = num(value)?,
        "physics.gravity_scale" => obj.physics.gravity_scale = num(value)?,
        "physics.shape" => {
            obj.physics.shape = match text(value)?.as_str() {
                "sphere" => Shape::Sphere,
                "box" => Shape::Box,
                "capsule" => Shape::Capsule,
                "mesh" => Shape::Mesh,
                "plane" => Shape::Plane,
                other => return Err(format!("unknown physics shape '{other}'")),
            };
        }
        "behaviours.platformer" => obj.behaviours.platformer = flag(value)?,
        "behaviours.top_down_movement" => obj.behaviours.top_down_movement = flag(value)?,
        "behaviours.draggable" => obj.behaviours.draggable = flag(value)?,
        "behaviours.physics" => obj.behaviours.physics = flag(value)?,
        "behaviours.tween" => obj.behaviours.tween = flag(value)?,
        "behaviours.pathfinding" => obj.behaviours.pathfinding = flag(value)?,
        "material.kind" => {
            obj.material.kind = match text(value)?.as_str() {
                "pbr" => MaterialKind::Pbr,
                "unlit" => MaterialKind::Unlit,
                "emissive" => MaterialKind::Emissive,
                other => return Err(format!("unknown material kind '{other}'")),
            };
        }
        "material.base_colour" => {
            let v = vec3(value)?;
            obj.material.base_colour = v;
        }
        "material.metallic" => obj.material.metallic = num(value)?,
        "material.roughness" => obj.material.roughness = num(value)?,
        "material.emissive_strength" => obj.material.emissive_strength = num(value)?,
        "light.type" => {
            let ty = match text(value)?.as_str() {
                "directional" => LightType::Directional,
                "point" => LightType::Point,
                "spot" => LightType::Spot,
                "ambient" => LightType::Ambient,
                "hemisphere" => LightType::Hemisphere,
                other => return Err(format!("unknown light type '{other}'")),
            };
            match &mut obj.light {
                Some(light) => {
                    light.light_type = ty;
                    if ty == LightType::Point && light.range <= 0.0 {
                        light.range = 5.0;
                    }
                    if ty == LightType::Spot {
                        if light.range <= 0.0 {
                            light.range = 10.0;
                        }
                        if light.angle_deg <= 0.0 {
                            light.angle_deg = 45.0;
                        }
                    }
                }
                None => {
                    obj.light = Some(match ty {
                        LightType::Directional => Light::directional(1.0),
                        LightType::Point => Light::point(1.0, 5.0),
                        LightType::Spot => Light {
                            light_type: ty,
                            intensity: 1.0,
                            colour: [1.0, 1.0, 1.0],
                            shadows: false,
                            range: 10.0,
                            angle_deg: 45.0,
                        },
                        LightType::Ambient => Light {
                            light_type: ty,
                            intensity: 0.3,
                            colour: [1.0, 1.0, 1.0],
                            shadows: false,
                            range: 0.0,
                            angle_deg: 0.0,
                        },
                        LightType::Hemisphere => Light {
                            light_type: ty,
                            intensity: 0.6,
                            colour: [0.6, 0.8, 1.0],
                            shadows: false,
                            range: 0.0,
                            angle_deg: 0.0,
                        },
                    });
                }
            }
        }
        "light.intensity" => {
            obj.light.as_mut().ok_or("object has no light")?.intensity = num(value)?;
        }
        "light.colour" => {
            let v = vec3(value)?;
            obj.light.as_mut().ok_or("object has no light")?.colour = v;
        }
        "light.shadows" => {
            obj.light.as_mut().ok_or("object has no light")?.shadows = flag(value)?;
        }
        "light.range" => {
            obj.light.as_mut().ok_or("object has no light")?.range = num(value)?;
        }
        "light.angle_deg" => {
            obj.light.as_mut().ok_or("object has no light")?.angle_deg = num(value)?;
        }
        "auto_collider.enabled" => obj.auto_collider.enabled = flag(value)?,
        other => return Err(format!("unknown property field '{other}'")),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::op::OpKind;
    use engine_core::{EventRow, GameObject, Vec3};
    use serde_json::json;

    fn set_prop(id: &str, field: &str, value: serde_json::Value) -> OpKind {
        OpKind::SetProperty {
            id: id.to_string(),
            field: field.to_string(),
            value,
        }
    }

    #[test]
    fn local_ops_apply_and_serialize() {
        let mut doc = CollabDoc::example("alice");
        let op = doc
            .local_op(OpKind::MoveObject {
                id: "obj-coin".to_string(),
                position: Vec3::new(5.0, 1.0, 0.0),
            })
            .unwrap();
        assert_eq!(op.seq, 1);
        assert_eq!(op.lamport, 1);
        let coin = doc
            .scene()
            .objects
            .iter()
            .find(|o| o.id == "obj-coin")
            .unwrap();
        assert_eq!(coin.position.x, 5.0);
        // A second local op stamps higher.
        let op2 = doc
            .local_op(set_prop("obj-coin", "name", json!("Gold")))
            .unwrap();
        assert_eq!(op2.seq, 2);
        assert_eq!(op2.lamport, 2);
        assert_eq!(doc.op_log().len(), 2);
        assert!(doc.op_log().iter().all(|e| e.outcome == OpOutcome::Applied));
    }

    #[test]
    fn local_op_rejection_consumes_no_sequence_number() {
        let mut doc = CollabDoc::example("alice");
        // Duplicate create.
        let dup = GameObject::sprite_2d("obj-coin", "Copy", "c.png");
        assert!(doc.local_op(OpKind::CreateObject { object: dup }).is_err());
        // Set on a missing object.
        assert!(doc
            .local_op(set_prop("obj-nope", "name", json!("X")))
            .is_err());
        // Next good op is still seq 1.
        let op = doc
            .local_op(set_prop("obj-coin", "name", json!("Gold")))
            .unwrap();
        assert_eq!(op.seq, 1);
        assert_eq!(op.lamport, 1);
    }

    #[test]
    fn maximum_remote_lamport_does_not_panic_or_consume_local_sequence() {
        let mut doc = CollabDoc::example("alice");
        let remote = Op {
            seq: 1,
            lamport: u64::MAX,
            origin: "bob".to_string(),
            scene: 0,
            kind: set_prop("obj-coin", "name", json!("remote")),
        };
        assert_eq!(doc.receive_op(remote), OpOutcome::Applied);
        assert_eq!(doc.lamport, u64::MAX);

        let next_seq = doc.next_seq;
        let log_len = doc.op_log().len();
        let error = doc
            .local_op(set_prop("obj-coin", "name", json!("local")))
            .unwrap_err();

        assert!(error.contains("Lamport clock exhausted"));
        assert_eq!(doc.lamport, u64::MAX);
        assert_eq!(doc.next_seq, next_seq);
        assert_eq!(doc.op_log().len(), log_len);
        let coin = doc
            .scene()
            .objects
            .iter()
            .find(|object| object.id == "obj-coin")
            .unwrap();
        assert_eq!(coin.name, "remote");
    }

    #[test]
    fn op_apply_order_is_arrival_order_for_different_fields() {
        // Two docs, same start. A sets name, B sets position; each
        // receives the other's op. Both fields end up set on both
        // sides — order of arrival does not matter.
        let mut a = CollabDoc::example("alice");
        let mut b = CollabDoc::example("bob");
        let op_a = a
            .local_op(set_prop("obj-coin", "name", json!("Gold Coin")))
            .unwrap();
        let op_b = b
            .local_op(set_prop("obj-coin", "position", json!([9.0, 9.0, 0.0])))
            .unwrap();
        assert_eq!(a.receive_op(op_b), OpOutcome::Applied);
        assert_eq!(b.receive_op(op_a), OpOutcome::Applied);
        for doc in [&a, &b] {
            let coin = doc
                .scene()
                .objects
                .iter()
                .find(|o| o.id == "obj-coin")
                .unwrap();
            assert_eq!(coin.name, "Gold Coin");
            assert_eq!(coin.position.x, 9.0);
        }
        assert_eq!(a.project_checksum(), b.project_checksum());
    }

    #[test]
    fn same_field_conflict_converges_deterministically() {
        // Both peers edit the SAME field at the SAME lamport (both
        // made exactly one local op first). The (lamport, origin)
        // tie-break picks "bob" over "alice" on both sides,
        // whichever order the ops arrive in.
        let mut a = CollabDoc::example("alice");
        let mut b = CollabDoc::example("bob");
        let op_a = a
            .local_op(set_prop("obj-coin", "name", json!("Alice Name")))
            .unwrap();
        let op_b = b
            .local_op(set_prop("obj-coin", "name", json!("Bob Name")))
            .unwrap();
        assert_eq!(op_a.lamport, op_b.lamport);
        // A receives B's (winning) op: applies.
        assert_eq!(a.receive_op(op_b.clone()), OpOutcome::Applied);
        // B receives A's (losing) op: superseded, logged, value kept.
        assert_eq!(b.receive_op(op_a.clone()), OpOutcome::Superseded);
        for doc in [&a, &b] {
            let coin = doc
                .scene()
                .objects
                .iter()
                .find(|o| o.id == "obj-coin")
                .unwrap();
            assert_eq!(coin.name, "Bob Name");
        }
        assert_eq!(a.project_checksum(), b.project_checksum());
        // The losing op is in B's log with its value, not dropped.
        let loser = b
            .op_log()
            .iter()
            .find(|e| e.outcome == OpOutcome::Superseded)
            .unwrap();
        assert_eq!(loser.op.origin, "alice");
        // Arrival order reversed gives the same result: replay on
        // fresh docs with the ops swapped.
        let mut a2 = CollabDoc::example("alice");
        let mut b2 = CollabDoc::example("bob");
        let op_a2 = a2
            .local_op(set_prop("obj-coin", "name", json!("Alice Name")))
            .unwrap();
        let op_b2 = b2
            .local_op(set_prop("obj-coin", "name", json!("Bob Name")))
            .unwrap();
        // B applies A first (loses), then its own op was already
        // local — same end state; A applies B and wins.
        assert_eq!(b2.receive_op(op_a2), OpOutcome::Superseded);
        assert_eq!(a2.receive_op(op_b2), OpOutcome::Applied);
        assert_eq!(a2.project_checksum(), b2.project_checksum());
        assert_eq!(a.project_checksum(), a2.project_checksum());
    }

    #[test]
    fn newer_lamport_beats_older_regardless_of_origin() {
        // Alice edits twice (lamport 2); Bob edits once (lamport
        // 1). Alice's newer op wins even though "bob" > "alice".
        let mut a = CollabDoc::example("alice");
        let mut b = CollabDoc::example("bob");
        let op_a1 = a
            .local_op(set_prop("obj-coin", "position", json!([1.0, 0.0, 0.0])))
            .unwrap();
        let op_a = a
            .local_op(set_prop("obj-coin", "name", json!("Alice v2")))
            .unwrap();
        let op_b = b
            .local_op(set_prop("obj-coin", "name", json!("Bob v1")))
            .unwrap();
        assert!(op_a.lamport > op_b.lamport);
        // Both of Alice's ops reach Bob (the test must deliver
        // every op — an undelivered op is a missing edit, not a
        // convergence failure).
        assert_eq!(b.receive_op(op_a1), OpOutcome::Applied);
        assert_eq!(b.receive_op(op_a), OpOutcome::Applied);
        assert_eq!(a.receive_op(op_b), OpOutcome::Superseded);
        for doc in [&a, &b] {
            let coin = doc
                .scene()
                .objects
                .iter()
                .find(|o| o.id == "obj-coin")
                .unwrap();
            assert_eq!(coin.name, "Alice v2");
        }
        assert_eq!(a.project_checksum(), b.project_checksum());
    }

    #[test]
    fn move_and_set_property_conflict_on_position() {
        // A MoveObject and a SetProperty on "position" are the same
        // field — they conflict by stamp, not by kind.
        let mut a = CollabDoc::example("alice");
        let mut b = CollabDoc::example("bob");
        let op_a = a
            .local_op(OpKind::MoveObject {
                id: "obj-coin".to_string(),
                position: Vec3::new(1.0, 1.0, 0.0),
            })
            .unwrap();
        let op_b = b
            .local_op(set_prop("obj-coin", "position", json!([7.0, 7.0, 0.0])))
            .unwrap();
        assert_eq!(a.receive_op(op_b), OpOutcome::Applied);
        assert_eq!(b.receive_op(op_a), OpOutcome::Superseded);
        for doc in [&a, &b] {
            let coin = doc
                .scene()
                .objects
                .iter()
                .find(|o| o.id == "obj-coin")
                .unwrap();
            assert_eq!(coin.position.x, 7.0);
        }
        assert_eq!(a.project_checksum(), b.project_checksum());
    }

    #[test]
    fn invalid_ops_are_rejected_and_logged_never_panicking() {
        let mut doc = CollabDoc::example("alice");
        let before = doc.project_checksum();
        // Unknown field.
        let bad = Op {
            seq: 9,
            lamport: 9,
            origin: "mallory".to_string(),
            scene: 0,
            kind: OpKind::SetProperty {
                id: "obj-coin".to_string(),
                field: "teleport".to_string(),
                value: json!(true),
            },
        };
        assert_eq!(doc.receive_op(bad), OpOutcome::Rejected);
        // A missing object may simply have a reordered create in flight.
        let bad = Op {
            seq: 10,
            lamport: 10,
            origin: "mallory".to_string(),
            scene: 0,
            kind: OpKind::SetProperty {
                id: "obj-ghost".to_string(),
                field: "name".to_string(),
                value: json!("Boo"),
            },
        };
        assert_eq!(doc.receive_op(bad), OpOutcome::Pending);
        // A newer create reusing an existing id wins by its deterministic stamp.
        let bad = Op {
            seq: 11,
            lamport: 11,
            origin: "mallory".to_string(),
            scene: 0,
            kind: OpKind::CreateObject {
                object: GameObject::sprite_2d("obj-coin", "Copy", "c.png"),
            },
        };
        assert_eq!(doc.receive_op(bad), OpOutcome::Applied);
        let after_duplicate_create = doc.project_checksum();
        assert_ne!(after_duplicate_create, before);
        assert_eq!(
            doc.scene()
                .objects
                .iter()
                .find(|object| object.id == "obj-coin")
                .unwrap()
                .name,
            "Copy"
        );
        // A delete of a missing object records a tombstone.
        let bad = Op {
            seq: 12,
            lamport: 12,
            origin: "mallory".to_string(),
            scene: 0,
            kind: OpKind::DeleteObject {
                id: "obj-ghost".to_string(),
            },
        };
        assert_eq!(doc.receive_op(bad), OpOutcome::Applied);
        // Garbage JSON never reaches here (wire layer), but a
        // structurally valid op with seq 0 is rejected.
        let bad = Op {
            seq: 0,
            lamport: 1,
            origin: "mallory".to_string(),
            scene: 0,
            kind: OpKind::DeleteObject {
                id: "obj-coin".to_string(),
            },
        };
        assert_eq!(doc.receive_op(bad), OpOutcome::Rejected);
        assert_eq!(
            doc.project_checksum(),
            after_duplicate_create,
            "rejected ops and tombstones do not alter the project snapshot"
        );
        assert_eq!(
            doc.op_log()
                .iter()
                .filter(|e| e.outcome == OpOutcome::Rejected)
                .count(),
            2
        );
    }

    #[test]
    fn duplicate_delivery_applies_once() {
        let mut a = CollabDoc::example("alice");
        let mut b = CollabDoc::example("bob");
        let op = a
            .local_op(set_prop("obj-coin", "name", json!("Gold")))
            .unwrap();
        assert_eq!(b.receive_op(op.clone()), OpOutcome::Applied);
        assert_eq!(b.receive_op(op.clone()), OpOutcome::Duplicate);
        assert_eq!(b.receive_op(op), OpOutcome::Duplicate);
        assert_eq!(
            b.op_log()
                .iter()
                .filter(|e| e.outcome == OpOutcome::Applied)
                .count(),
            1
        );
    }

    #[test]
    fn concurrent_creates_and_event_rows_converge_in_order() {
        let mut a = CollabDoc::example("alice");
        let mut b = CollabDoc::example("bob");
        let op_a = a
            .local_op(OpKind::CreateObject {
                object: GameObject::sprite_2d("obj-a", "A", "a.png"),
            })
            .unwrap();
        let op_b = b
            .local_op(OpKind::CreateObject {
                object: GameObject::sprite_2d("obj-b", "B", "b.png"),
            })
            .unwrap();
        let ev_a = a
            .local_op(OpKind::AddEventRow {
                row: EventRow::new("on_start", "always", "play_sound"),
            })
            .unwrap();
        let ev_b = b
            .local_op(OpKind::AddEventRow {
                row: EventRow::new("every_frame", "always", "add_score"),
            })
            .unwrap();
        assert_eq!(a.receive_op(op_b), OpOutcome::Applied);
        assert_eq!(a.receive_op(ev_b), OpOutcome::Applied);
        assert_eq!(b.receive_op(op_a), OpOutcome::Applied);
        assert_eq!(b.receive_op(ev_a), OpOutcome::Applied);
        // Same objects, same order, same events, same order.
        assert_eq!(a.project_checksum(), b.project_checksum());
        let ids_a: Vec<&str> = a.scene().objects.iter().map(|o| o.id.as_str()).collect();
        let ids_b: Vec<&str> = b.scene().objects.iter().map(|o| o.id.as_str()).collect();
        assert_eq!(ids_a, ids_b);
        // Pre-existing objects still first, in original order.
        assert_eq!(&ids_a[..2], ["obj-coin", "obj-tree"]);
        assert_eq!(a.scene().events.len(), 3);
        assert_eq!(a.scene().events[1].when, "on_start");
        assert_eq!(a.scene().events[2].when, "every_frame");
    }

    #[test]
    fn delete_then_recreate_starts_clean() {
        let mut a = CollabDoc::example("alice");
        let mut b = CollabDoc::example("bob");
        // Alice renames the coin (stamp 1), then deletes it (stamp 2).
        let rename = a
            .local_op(set_prop("obj-coin", "name", json!("Gold")))
            .unwrap();
        let del = a
            .local_op(OpKind::DeleteObject {
                id: "obj-coin".to_string(),
            })
            .unwrap();
        assert_eq!(b.receive_op(rename), OpOutcome::Applied);
        assert_eq!(b.receive_op(del), OpOutcome::Applied);
        assert!(!b.scene().objects.iter().any(|o| o.id == "obj-coin"));
        // Bob re-creates a coin with the same id; a late duplicate of
        // the old rename (re-sent by the transport) must not resurrect
        // the old name onto the new object: the delete cleared the
        // stamp, but the re-sent op is a dedupe hit anyway.
        let recreate = b
            .local_op(OpKind::CreateObject {
                object: GameObject::sprite_2d("obj-coin", "New Coin", "c.png"),
            })
            .unwrap();
        assert_eq!(a.receive_op(recreate), OpOutcome::Applied);
        let coin = a
            .scene()
            .objects
            .iter()
            .find(|o| o.id == "obj-coin")
            .unwrap();
        assert_eq!(coin.name, "New Coin");
        assert_eq!(a.project_checksum(), b.project_checksum());
    }

    #[test]
    fn delayed_field_edit_from_previous_generation_cannot_mutate_recreated_object() {
        let mut doc = CollabDoc::example("receiver");
        let delete = Op {
            seq: 1,
            lamport: 10,
            origin: "alice".to_string(),
            scene: 0,
            kind: OpKind::DeleteObject {
                id: "obj-coin".to_string(),
            },
        };
        let recreate = Op {
            seq: 2,
            lamport: 20,
            origin: "alice".to_string(),
            scene: 0,
            kind: OpKind::CreateObject {
                object: GameObject::sprite_2d("obj-coin", "New Coin", "new.png"),
            },
        };
        let delayed_old_edit = Op {
            seq: 1,
            lamport: 15,
            origin: "carol".to_string(),
            scene: 0,
            kind: OpKind::SetProperty {
                id: "obj-coin".to_string(),
                field: "name".to_string(),
                value: json!("Stale Name"),
            },
        };

        assert_eq!(doc.receive_op(delete), OpOutcome::Applied);
        assert_eq!(doc.receive_op(recreate), OpOutcome::Applied);
        assert_eq!(doc.receive_op(delayed_old_edit), OpOutcome::Superseded);
        let coin = doc
            .scene()
            .objects
            .iter()
            .find(|object| object.id == "obj-coin")
            .unwrap();
        assert_eq!(coin.name, "New Coin");
    }

    #[test]
    fn recreate_delivered_before_its_preceding_delete_converges() {
        let mut origin = CollabDoc::example("alice");
        let mut reordered = CollabDoc::example("bob");
        let mut ordered = CollabDoc::example("carol");

        let delete = origin
            .local_op(OpKind::DeleteObject {
                id: "obj-coin".to_string(),
            })
            .unwrap();
        let recreate = origin
            .local_op(OpKind::CreateObject {
                object: GameObject::sprite_2d("obj-coin", "Recreated Coin", "new.png"),
            })
            .unwrap();
        let recreate_seq = recreate.seq;

        assert_eq!(reordered.receive_op(recreate.clone()), OpOutcome::Applied);
        assert_eq!(reordered.receive_op(delete.clone()), OpOutcome::Superseded);
        assert_eq!(ordered.receive_op(delete), OpOutcome::Applied);
        assert_eq!(ordered.receive_op(recreate), OpOutcome::Applied);

        for doc in [&reordered, &ordered] {
            let coin = doc
                .scene()
                .objects
                .iter()
                .find(|o| o.id == "obj-coin")
                .unwrap();
            assert_eq!(coin.name, "Recreated Coin");
            assert_eq!(doc.project_checksum(), origin.project_checksum());
        }
        let recreate_entry = reordered
            .op_log()
            .iter()
            .find(|entry| entry.op.origin == "alice" && entry.op.seq == recreate_seq)
            .unwrap();
        assert_eq!(recreate_entry.outcome, OpOutcome::Applied);
    }

    #[test]
    fn field_edit_before_reordered_recreate_and_delete_survives() {
        let mut doc = CollabDoc::example("receiver");
        let field_edit = Op {
            seq: 1,
            lamport: 30,
            origin: "carol".to_string(),
            scene: 0,
            kind: OpKind::SetProperty {
                id: "obj-coin".to_string(),
                field: "name".to_string(),
                value: json!("Edited Recreated Coin"),
            },
        };
        let recreate = Op {
            seq: 2,
            lamport: 20,
            origin: "alice".to_string(),
            scene: 0,
            kind: OpKind::CreateObject {
                object: GameObject::sprite_2d("obj-coin", "Recreated Coin", "new.png"),
            },
        };
        let delete = Op {
            seq: 1,
            lamport: 10,
            origin: "alice".to_string(),
            scene: 0,
            kind: OpKind::DeleteObject {
                id: "obj-coin".to_string(),
            },
        };

        assert_eq!(doc.receive_op(field_edit), OpOutcome::Applied);
        assert_eq!(doc.receive_op(recreate), OpOutcome::Applied);
        assert_eq!(doc.receive_op(delete), OpOutcome::Superseded);
        let coin = doc
            .scene()
            .objects
            .iter()
            .find(|object| object.id == "obj-coin")
            .unwrap();
        assert_eq!(coin.name, "Edited Recreated Coin");
    }

    #[test]
    fn field_edit_survives_when_it_overtakes_delete_and_late_recreate() {
        let mut origin = CollabDoc::example("alice");
        let mut reordered = CollabDoc::example("bob");
        let mut ordered = CollabDoc::example("carol");

        let delete = origin
            .local_op(OpKind::DeleteObject {
                id: "obj-coin".to_string(),
            })
            .unwrap();
        let recreate = origin
            .local_op(OpKind::CreateObject {
                object: GameObject::sprite_2d("obj-coin", "Recreated Coin", "new.png"),
            })
            .unwrap();
        let edit = origin
            .local_op(set_prop("obj-coin", "name", json!("Edited Recreated Coin")))
            .unwrap();

        assert_eq!(reordered.receive_op(edit.clone()), OpOutcome::Applied);
        assert_eq!(reordered.receive_op(delete.clone()), OpOutcome::Applied);
        assert_eq!(reordered.receive_op(recreate.clone()), OpOutcome::Applied);
        assert_eq!(ordered.receive_op(delete), OpOutcome::Applied);
        assert_eq!(ordered.receive_op(recreate), OpOutcome::Applied);
        assert_eq!(ordered.receive_op(edit), OpOutcome::Applied);

        let edited_name = |doc: &CollabDoc| {
            doc.scene()
                .objects
                .iter()
                .find(|object| object.id == "obj-coin")
                .unwrap()
                .name
                .clone()
        };
        assert_eq!(edited_name(&reordered), "Edited Recreated Coin");
        assert_eq!(reordered.project_checksum(), ordered.project_checksum());
        let edit_entry = reordered
            .op_log()
            .iter()
            .find(|entry| entry.op.origin == "alice" && entry.op.seq == 3)
            .unwrap();
        assert_eq!(edit_entry.outcome, OpOutcome::Applied);
    }

    #[test]
    fn non_finite_create_is_rejected_without_mutating_document() {
        let mut doc = CollabDoc::example("receiver");
        let before = doc.project_checksum();
        let mut object = GameObject::sprite_2d("obj-invalid", "Invalid", "bad.png");
        object.material.emissive_strength = f32::NAN;
        let op = Op {
            seq: 1,
            lamport: 1,
            origin: "alice".to_string(),
            scene: 0,
            kind: OpKind::CreateObject { object },
        };

        assert_eq!(doc.receive_op(op), OpOutcome::Rejected);
        assert_eq!(doc.project_checksum(), before);
        assert!(!doc
            .scene()
            .objects
            .iter()
            .any(|object| object.id == "obj-invalid"));
    }

    #[test]
    fn delete_delivered_before_its_create_records_a_tombstone() {
        let mut origin = CollabDoc::new(Project::new("Empty"), "alice");
        let mut receiver = CollabDoc::new(Project::new("Empty"), "bob");
        let create = origin
            .local_op(OpKind::CreateObject {
                object: GameObject::sprite_2d("obj-temp", "Temporary", "temp.png"),
            })
            .unwrap();
        let delete = origin
            .local_op(OpKind::DeleteObject {
                id: "obj-temp".to_string(),
            })
            .unwrap();

        assert_eq!(receiver.receive_op(delete), OpOutcome::Applied);
        assert_eq!(receiver.receive_op(create), OpOutcome::Superseded);
        assert!(!receiver.scene().objects.iter().any(|o| o.id == "obj-temp"));
        assert_eq!(receiver.project_checksum(), origin.project_checksum());
    }

    #[test]
    fn field_edit_delivered_before_its_create_is_replayed() {
        let mut origin = CollabDoc::new(Project::new("Empty"), "alice");
        let mut receiver = CollabDoc::new(Project::new("Empty"), "bob");
        let create = origin
            .local_op(OpKind::CreateObject {
                object: GameObject::sprite_2d("obj-new", "Original", "new.png"),
            })
            .unwrap();
        let edit = origin
            .local_op(set_prop("obj-new", "name", json!("Edited")))
            .unwrap();

        assert_eq!(receiver.receive_op(edit), OpOutcome::Pending);
        assert_eq!(receiver.receive_op(create), OpOutcome::Applied);
        let object = receiver
            .scene()
            .objects
            .iter()
            .find(|object| object.id == "obj-new")
            .unwrap();
        assert_eq!(object.name, "Edited");
        assert_eq!(receiver.project_checksum(), origin.project_checksum());
    }

    #[test]
    fn snapshot_round_trips_and_resets_convergence_state() {
        let mut a = CollabDoc::example("alice");
        a.local_op(set_prop("obj-coin", "name", json!("Gold")))
            .unwrap();
        let snap = a.snapshot_json().unwrap();
        let project = Project::from_json(&snap).unwrap();
        let mut b = CollabDoc::new(Project::new("Other"), "bob");
        b.replace_project(project).unwrap();
        assert_eq!(a.project_checksum(), b.project_checksum());
        // A set-property op stamped before the snapshot does not
        // supersede a fresh edit after the snapshot: stamps reset.
        let mut c = CollabDoc::example("carol");
        let op = c
            .local_op(set_prop("obj-coin", "name", json!("Carol Name")))
            .unwrap();
        assert_eq!(b.receive_op(op), OpOutcome::Applied);
    }
}

#[cfg(test)]
mod same_id_create_audit_regressions {
    use super::*;
    use crate::op::OpKind;
    use engine_core::{EventRow, GameObject, Project};
    use serde_json::json;

    fn set_prop(id: &str, field: &str, value: serde_json::Value) -> OpKind {
        OpKind::SetProperty {
            id: id.to_string(),
            field: field.to_string(),
            value,
        }
    }

    #[test]
    fn concurrent_same_id_creates_converge_deterministically() {
        let mut alice = CollabDoc::new(Project::new("shared"), "alice");
        let mut bob = CollabDoc::new(Project::new("shared"), "bob");
        let alice_create = alice
            .local_op(OpKind::CreateObject {
                object: GameObject::sprite_2d("obj-race", "Alice version", "alice.png"),
            })
            .unwrap();
        let bob_create = bob
            .local_op(OpKind::CreateObject {
                object: GameObject::sprite_2d("obj-race", "Bob version", "bob.png"),
            })
            .unwrap();

        alice.receive_op(bob_create);
        bob.receive_op(alice_create);
        assert_eq!(alice.project_checksum(), bob.project_checksum());
        assert_eq!(alice.scene().objects.len(), 1);
        assert_eq!(bob.scene().objects.len(), 1);
        assert_eq!(alice.scene().objects[0].name, "Bob version");
        assert_eq!(bob.scene().objects[0].name, "Bob version");
        assert!(alice
            .op_log()
            .iter()
            .all(|entry| entry.outcome != OpOutcome::Pending));
    }

    // --- Multi-scene routing (Phase 2b) ---

    fn two_scene_doc(peer_id: &str) -> CollabDoc {
        let mut doc = CollabDoc::example(peer_id);
        // Second scene with its own coin (same id, independent
        // object) and a gem.
        let mut second = engine_core::Scene {
            name: "Level 2".to_string(),
            objects: vec![
                GameObject::sprite_2d("obj-coin", "Coin 2", "sprites/coin.png"),
                GameObject::sprite_2d("obj-gem", "Gem", "sprites/gem.png"),
            ],
            events: vec![EventRow::new("on_start", "always", "play_sound")],
            active_camera_id: None,
            background: [0.0, 0.0, 0.0],
            lighting_quality: engine_core::QualityMode::Auto,
            frame_gen: engine_core::FrameGenMode::Auto,
            respawn_point: None,
        };
        second.objects[0].position = Vec3::new(10.0, 0.0, 0.0);
        doc.add_scene(second);
        doc
    }

    #[test]
    fn ops_route_to_the_addressed_scene() {
        let mut a = two_scene_doc("alice");
        let mut b = two_scene_doc("bob");
        // Alice moves the scene-1 coin; Bob renames the scene-1 gem.
        let op_a = a
            .local_op_in_scene(
                OpKind::MoveObject {
                    id: "obj-coin".to_string(),
                    position: Vec3::new(11.0, 2.0, 0.0),
                },
                1,
            )
            .unwrap();
        assert_eq!(op_a.scene, 1);
        let op_b = b
            .local_op_in_scene(set_prop("obj-gem", "name", json!("Ruby")), 1)
            .unwrap();
        assert_eq!(b.receive_op(op_a), OpOutcome::Applied);
        assert_eq!(a.receive_op(op_b), OpOutcome::Applied);
        for doc in [&a, &b] {
            // Scene 1 changed on both sides...
            let coin = doc
                .scene_at(1)
                .unwrap()
                .objects
                .iter()
                .find(|o| o.id == "obj-coin")
                .unwrap();
            assert_eq!(coin.position.x, 11.0);
            let gem = doc
                .scene_at(1)
                .unwrap()
                .objects
                .iter()
                .find(|o| o.id == "obj-gem")
                .unwrap();
            assert_eq!(gem.name, "Ruby");
            // ...scene 0 untouched on both sides.
            let coin0 = doc
                .scene()
                .objects
                .iter()
                .find(|o| o.id == "obj-coin")
                .unwrap();
            assert_eq!(coin0.position.x, 2.0);
            assert_eq!(coin0.name, "Coin");
        }
        assert_eq!(a.project_checksum(), b.project_checksum());
    }

    #[test]
    fn same_object_id_in_two_scenes_is_independent() {
        let mut a = two_scene_doc("alice");
        let mut b = two_scene_doc("bob");
        // Rename the coin in scene 1 only; the scene-0 coin keeps
        // its name on both sides after the op crosses.
        let op = a
            .local_op_in_scene(set_prop("obj-coin", "name", json!("Coin Two")), 1)
            .unwrap();
        assert_eq!(b.receive_op(op), OpOutcome::Applied);
        for doc in [&a, &b] {
            assert_eq!(
                doc.scene()
                    .objects
                    .iter()
                    .find(|o| o.id == "obj-coin")
                    .unwrap()
                    .name,
                "Coin"
            );
            assert_eq!(
                doc.scene_at(1)
                    .unwrap()
                    .objects
                    .iter()
                    .find(|o| o.id == "obj-coin")
                    .unwrap()
                    .name,
                "Coin Two"
            );
        }
        assert_eq!(a.project_checksum(), b.project_checksum());
    }

    #[test]
    fn op_for_missing_scene_is_rejected_never_misrouted() {
        let mut doc = CollabDoc::example("alice");
        let before = doc.project_checksum();
        let op = Op {
            seq: 1,
            lamport: 1,
            origin: "mallory".to_string(),
            scene: 5,
            kind: OpKind::MoveObject {
                id: "obj-coin".to_string(),
                position: Vec3::new(9.0, 9.0, 0.0),
            },
        };
        assert_eq!(doc.receive_op(op), OpOutcome::Rejected);
        assert_eq!(doc.project_checksum(), before);
        let detail = doc
            .op_log()
            .iter()
            .find(|e| e.outcome == OpOutcome::Rejected)
            .unwrap()
            .detail
            .clone();
        assert!(
            detail.contains("scene 5"),
            "rejection must name the scene: {detail}"
        );
        // A local op for a missing scene errors before stamping.
        assert!(doc
            .local_op_in_scene(
                OpKind::MoveObject {
                    id: "obj-coin".to_string(),
                    position: Vec3::new(1.0, 0.0, 0.0),
                },
                3,
            )
            .is_err());
    }

    #[test]
    fn event_rows_route_per_scene() {
        let mut a = two_scene_doc("alice");
        let mut b = two_scene_doc("bob");
        let row = EventRow::new("every_frame", "always", "add_score");
        let op = a.local_op_in_scene(OpKind::AddEventRow { row }, 1).unwrap();
        assert_eq!(b.receive_op(op), OpOutcome::Applied);
        for doc in [&a, &b] {
            assert_eq!(doc.scene().events.len(), 1, "scene 0 events untouched");
            assert_eq!(doc.scene_at(1).unwrap().events.len(), 2);
            assert_eq!(doc.scene_at(1).unwrap().events[1].when, "every_frame");
        }
        assert_eq!(a.project_checksum(), b.project_checksum());
    }

    #[test]
    fn snapshot_covers_all_scenes() {
        let doc = two_scene_doc("alice");
        let json = doc.snapshot_json().unwrap();
        let back = Project::from_json(&json).unwrap();
        assert_eq!(back.scenes.len(), 2);
        assert_eq!(back.scenes[1].name, "Level 2");
        assert_eq!(back.scenes[1].objects.len(), 2);
    }
}
