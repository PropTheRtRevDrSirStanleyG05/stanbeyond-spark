//! The real-engine adapter: drives an engine-core [`Scene`] +
//! Rapier [`PhysicsWorld`](physics::PhysicsWorld) through the
//! [`RollbackSim`](crate::sim::RollbackSim) trait, so rollback netcode
//! runs the REAL simulation, not only the test sim.
//!
//! Each player owns one scene object (by id — `player_ids[0]` is
//! player 0's object, `player_ids[1]` player 1's). Per tick, the
//! player's input sets that object's horizontal velocity (`move_x`
//! -> vx, `move_y` -> vz for 3D bodies) at [`MOVE_SPEED`] m/s and the
//! jump button applies an upward impulse when the body is grounded;
//! then the world steps exactly one fixed tick (1/60 s) and the scene
//! is synced back from the world.
//!
//! ## Snapshots (how a restore stays bit-exact)
//!
//! A snapshot is the **whole Rapier world**, serialized with Rapier
//! 0.36's `serde-serialize` support (`PhysicsWorld::snapshot_worlds_json`
//! / `restore_worlds_json` in the physics crate): bodies, colliders,
//! islands (sleep state), broad-phase, and narrow-phase contact
//! manifolds **including the warm-start impulses**. That last part is
//! the whole game: an earlier version of this adapter snapshotted
//! only positions + velocities and rebuilt the world from the scene,
//! and the netcode two-instance proof caught it — the first divergence
//! was tick 45, exactly first ground contact, because the rebuilt
//! world had lost the solver's warm-start state and resimulation
//! after contact diverged in the last float bits. The serde snapshot
//! restores the manifolds too, so resimulation after a rollback is
//! bit-identical to the uninterrupted run, in contact or out of it
//! (proven by the physics crate's `snapshot_restore_is_bit_exact_`
//! test and by the two-instance proof below). It also restores 3D
//! body rotation (the worlds hold the true quaternions, even though
//! the scene sync still leaves 3D rotation as authored for display)
//! and the narrow-phase contacts, so `is_grounded` reads correctly on
//! the first resimulated tick after a restore.
//!
//! Format (versioned, one byte first):
//! * `0x01` + UTF-8 JSON of the `(world2d, world3d)` pair — the real
//!   path. `serde_json` round-trips f32 exactly (ryu shortest
//!   representation). Snapshots are a few KB for a small scene and
//!   live in a 240-tick ring; a binary encoding is future work, not
//!   needed at this scale.
//! * `0x02` + the legacy positions+velocities encoding — fallback
//!   only, used when the worlds hold non-finite floats and JSON
//!   serialization refuses them (a physics explosion). The legacy
//!   path rebuilds the world and loses warm-start state, so a restore
//!   from it can diverge in the last float bits after contact; it
//!   exists so a broken sim still restores *something* instead of
//!   failing the session outright.

use crate::checksum::checksum_bytes;
use crate::input::{PlayerInput, BUTTON_JUMP};
use crate::sim::RollbackSim;
use engine_core::{GameObject, ObjectKind, Scene, Vec3};
use physics::PhysicsWorld;
/// Horizontal speed at full stick deflection (m/s).
pub const MOVE_SPEED: f32 = 4.0;
/// Upward jump impulse (N·s). At mass 1 kg this is +5 m/s.
pub const JUMP_IMPULSE: f32 = 5.0;

/// One body's snapshot fields, in snapshot order.
#[derive(Debug, Clone, Copy, PartialEq)]
struct BodySnapshot {
    position: Vec3,
    linear_velocity: Vec3,
    angular_velocity: Vec3,
    /// 2D rotation angle (rad), from the synced scene; 0.0 for 3D.
    rotation_z: f32,
}

/// The real-engine sim: a scene + a Rapier world, driven by rollback.
pub struct SceneSim {
    /// Authoritative scene (positions synced from the world each tick,
    /// so the editor can read it and snapshots can rebuild from it).
    pub scene: Scene,
    world: PhysicsWorld,
    player_ids: [String; 2],
    /// Per player: is the controlled body in the 2D world?
    player_is_2d: [bool; 2],
    pub move_speed: f32,
    pub jump_impulse: f32,
    gravity: Vec3,
}

impl SceneSim {
    /// Build from a scene. The world is built with the auto-collider
    /// placement path (the same path the editor uses when an object is
    /// placed). Returns an error when either player id has no body in
    /// the world (physics disabled, unphysical kind, or unknown id).
    pub fn new(scene: Scene, player_ids: [String; 2]) -> Result<Self, String> {
        let mut scene = scene;
        let gravity = physics::DEFAULT_GRAVITY;
        let world = PhysicsWorld::from_scene_auto(&mut scene);
        let mut player_is_2d = [false; 2];
        for (i, id) in player_ids.iter().enumerate() {
            let Some(obj) = scene.objects.iter().find(|o| &o.id == id) else {
                return Err(format!("player {i} id {id:?} is not in the scene"));
            };
            if world.position_of(id).is_none() {
                return Err(format!(
                    "player {i} id {id:?} has no physics body (physics disabled or unphysical kind)"
                ));
            }
            player_is_2d[i] = matches!(obj.kind, ObjectKind::Sprite2d);
        }
        Ok(Self {
            scene,
            world,
            player_ids,
            player_is_2d,
            move_speed: MOVE_SPEED,
            jump_impulse: JUMP_IMPULSE,
            gravity,
        })
    }

    /// The ids of the player-controlled objects.
    pub fn player_ids(&self) -> &[String; 2] {
        &self.player_ids
    }

    /// Current position of a scene object (from the live world).
    pub fn position_of(&self, id: &str) -> Option<Vec3> {
        self.world.position_of(id)
    }

    /// Current linear velocity of a scene object (from the live world).
    pub fn velocity_of(&self, id: &str) -> Option<Vec3> {
        self.world.velocity_of(id)
    }

    /// Change gravity (takes effect on the next tick, and is kept
    /// across snapshot restores). Returns `false` without changing either
    /// the cached or simulated gravity if any component is non-finite.
    pub fn set_gravity(&mut self, gravity: Vec3) -> bool {
        if self.world.set_gravity(gravity) {
            self.gravity = gravity;
            true
        } else {
            false
        }
    }

    /// Apply one player's input to its body, then step one fixed tick.
    fn apply_input(&mut self, player: usize, input: PlayerInput) {
        let id = self.player_ids[player].clone();
        let is_2d = self.player_is_2d[player];
        let current = self.world.velocity_of(&id).unwrap_or(Vec3::zero());
        let vx = input.move_x as f32 / 127.0 * self.move_speed;
        let (vy, vz) = if is_2d {
            (current.y, 0.0)
        } else {
            (current.y, input.move_y as f32 / 127.0 * self.move_speed)
        };
        self.world.set_linear_velocity(&id, Vec3::new(vx, vy, vz));
        if input.buttons & BUTTON_JUMP != 0 && self.world.is_grounded(&id) == Some(true) {
            self.world
                .apply_impulse(&id, Vec3::new(0.0, self.jump_impulse, 0.0));
        }
    }

    /// Encode the current snapshot (versioned, see the module docs):
    /// `0x01` + whole-worlds JSON when serialization succeeds,
    /// `0x02` + the legacy positions+velocities encoding when it
    /// does not (non-finite state). The checksum hashes these exact
    /// bytes.
    fn encode_snapshot(&self) -> Vec<u8> {
        match self.world.snapshot_worlds_json() {
            Ok(json) => {
                let mut out = Vec::with_capacity(json.len() + 1);
                out.push(1u8);
                out.extend_from_slice(json.as_bytes());
                out
            }
            Err(_) => {
                let mut out = vec![2u8];
                out.extend_from_slice(&self.legacy_snapshot_bytes());
                out
            }
        }
    }

    /// Legacy snapshot bytes (v2 fallback only): per body (in scene
    /// order) position + linear + angular velocity + 2D rotation.
    /// Format: `u32 body count`, then per body `u16 id len, id bytes,
    /// 10 x f32 LE bits (pos xyz, linvel xyz, angvel xyz, rot_z)`.
    fn legacy_snapshot_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let bodies: Vec<&GameObject> = self
            .scene
            .objects
            .iter()
            .filter(|o| self.world.position_of(&o.id).is_some())
            .collect();
        out.extend_from_slice(&(bodies.len() as u32).to_le_bytes());
        for obj in bodies {
            let id = obj.id.as_bytes();
            out.extend_from_slice(&(id.len() as u16).to_le_bytes());
            out.extend_from_slice(id);
            let snap = self.body_snapshot(&obj.id);
            for v in [
                snap.position.x,
                snap.position.y,
                snap.position.z,
                snap.linear_velocity.x,
                snap.linear_velocity.y,
                snap.linear_velocity.z,
                snap.angular_velocity.x,
                snap.angular_velocity.y,
                snap.angular_velocity.z,
                snap.rotation_z,
            ] {
                out.extend_from_slice(&v.to_bits().to_le_bytes());
            }
        }
        out
    }

    fn body_snapshot(&self, id: &str) -> BodySnapshot {
        let position = self.world.position_of(id).unwrap_or(Vec3::zero());
        let linear_velocity = self.world.velocity_of(id).unwrap_or(Vec3::zero());
        let angular_velocity = self.world.angular_velocity_of(id).unwrap_or(Vec3::zero());
        let rotation_z = self
            .scene
            .objects
            .iter()
            .find(|o| &o.id == id)
            .map(|o| o.rotation.z)
            .unwrap_or(0.0);
        BodySnapshot {
            position,
            linear_velocity,
            angular_velocity,
            rotation_z,
        }
    }

    fn decode_snapshot(bytes: &[u8]) -> Result<Vec<(String, BodySnapshot)>, String> {
        let mut off = 0usize;
        let need = |off: usize, n: usize, total: usize| -> Result<(), String> {
            if off + n > total {
                Err(format!(
                    "snapshot truncated at byte {off} (need {n}, have {})",
                    total - off
                ))
            } else {
                Ok(())
            }
        };
        need(off, 4, bytes.len())?;
        let count = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
        off += 4;
        let remaining = bytes.len().saturating_sub(off);
        const MIN_BODY_RECORD_BYTES: usize = 2 + 40;
        if count > remaining / MIN_BODY_RECORD_BYTES {
            return Err(format!(
                "snapshot body count {count} exceeds the remaining data"
            ));
        }
        let mut out = Vec::new();
        out.try_reserve(count)
            .map_err(|e| format!("snapshot body count is too large: {e}"))?;
        for _ in 0..count {
            need(off, 2, bytes.len())?;
            let id_len = u16::from_le_bytes([bytes[off], bytes[off + 1]]) as usize;
            off += 2;
            need(off, id_len, bytes.len())?;
            let id = String::from_utf8(bytes[off..off + id_len].to_vec())
                .map_err(|_| "snapshot id is not valid UTF-8".to_string())?;
            off += id_len;
            need(off, 40, bytes.len())?;
            let mut vals = [0f32; 10];
            for v in &mut vals {
                *v = f32::from_bits(u32::from_le_bytes([
                    bytes[off],
                    bytes[off + 1],
                    bytes[off + 2],
                    bytes[off + 3],
                ]));
                off += 4;
            }
            out.push((
                id,
                BodySnapshot {
                    position: Vec3::new(vals[0], vals[1], vals[2]),
                    linear_velocity: Vec3::new(vals[3], vals[4], vals[5]),
                    angular_velocity: Vec3::new(vals[6], vals[7], vals[8]),
                    rotation_z: vals[9],
                },
            ));
        }
        if off != bytes.len() {
            return Err(format!("snapshot has {} trailing bytes", bytes.len() - off));
        }
        Ok(out)
    }

    /// Restore a v2 (legacy positions+velocities) snapshot: rebuild
    /// the world from the snapshot scene via the same auto-collider
    /// path as construction and re-apply the velocities. Degraded
    /// (warm-start state is lost — see the module docs) but better
    /// than failing the session outright.
    fn load_legacy_state(&mut self, state: &[u8]) -> Result<(), String> {
        let bodies = Self::decode_snapshot(state)?;
        // Rebuild the scene positions/rotations from the snapshot,
        // then rebuild the world from that scene (same auto-collider
        // path as construction, so colliders are re-picked identically).
        let mut scene = self.scene.clone();
        for (id, snap) in &bodies {
            let Some(obj) = scene.objects.iter_mut().find(|o| &o.id == id) else {
                return Err(format!("snapshot body {id:?} is not in the scene"));
            };
            obj.position = snap.position;
            obj.rotation.z = snap.rotation_z;
        }
        let mut world = PhysicsWorld::from_scene_auto(&mut scene);
        world.set_gravity(self.gravity);
        // Re-apply velocities (fresh bodies start at rest). Static
        // bodies never move and refuse velocity writes: skip them.
        for (id, snap) in &bodies {
            if world.is_static(id) == Some(true) {
                continue;
            }
            if !world.set_linear_velocity(id, snap.linear_velocity) {
                return Err(format!("snapshot body {id:?} has no body after rebuild"));
            }
            world.set_angular_velocity(id, snap.angular_velocity);
        }
        self.scene = scene;
        self.world = world;
        Ok(())
    }
}

impl RollbackSim for SceneSim {
    fn player_count(&self) -> usize {
        2
    }

    fn save_state(&mut self) -> Vec<u8> {
        // Sync first: the scene must carry the world positions, so the
        // editor can read the live state from it.
        self.world.sync_to_scene(&mut self.scene);
        self.encode_snapshot()
    }

    fn load_state(&mut self, state: &[u8]) -> Result<(), String> {
        let Some((&version, rest)) = state.split_first() else {
            return Err("empty snapshot".to_string());
        };
        match version {
            1 => {
                let json = std::str::from_utf8(rest)
                    .map_err(|_| "v1 snapshot is not valid UTF-8".to_string())?;
                self.world.restore_worlds_json(json)?;
                self.gravity = self.world.gravity;
                self.world.sync_to_scene(&mut self.scene);
                Ok(())
            }
            2 => self.load_legacy_state(rest),
            other => Err(format!("unknown snapshot version: {other}")),
        }
    }

    fn step(&mut self, inputs: &[PlayerInput]) {
        for player in 0..2 {
            let input = inputs.get(player).copied().unwrap_or(PlayerInput::NONE);
            self.apply_input(player, input);
        }
        self.world.step_tick();
        self.world.sync_to_scene(&mut self.scene);
    }

    fn checksum(&self) -> u64 {
        checksum_bytes(&self.encode_snapshot())
    }
}

/// Build the two-player proof scene: a static ground slab and two
/// dynamic spheres, one per player.
pub fn proof_scene() -> (Scene, [String; 2]) {
    use engine_core::{FrameGenMode, PhysicsProps, QualityMode, Shape};
    let mut ground = GameObject::model_3d("ground", "Ground", "");
    ground.kind = ObjectKind::Box3d;
    ground.asset = None;
    ground.position = Vec3::new(0.0, -0.5, 0.0);
    ground.scale = Vec3::new(20.0, 1.0, 20.0);
    ground.physics = PhysicsProps {
        enabled: true,
        is_static: true,
        mass_kg: 1.0,
        friction: 0.8,
        restitution: 0.0,
        gravity_scale: 1.0,
        ccd: true,
        shape: Shape::Box,
    };
    let mut p1 = GameObject::model_3d("p1", "Player 1", "");
    p1.kind = ObjectKind::Box3d;
    p1.asset = None;
    p1.position = Vec3::new(-2.0, 3.0, 0.0);
    p1.scale = Vec3::new(1.0, 1.0, 1.0);
    p1.physics = PhysicsProps {
        enabled: true,
        is_static: false,
        mass_kg: 1.0,
        friction: 0.5,
        restitution: 0.0,
        gravity_scale: 1.0,
        ccd: true,
        shape: Shape::Sphere,
    };
    let mut p2 = p1.clone();
    p2.id = "p2".to_string();
    p2.name = "Player 2".to_string();
    p2.position = Vec3::new(2.0, 3.0, 0.0);
    let scene = Scene {
        name: "Netcode proof".to_string(),
        objects: vec![ground, p1, p2],
        events: vec![],
        active_camera_id: None,
        background: [0.1, 0.12, 0.18],
        lighting_quality: QualityMode::Auto,
        frame_gen: FrameGenMode::Auto,
        respawn_point: None,
    };
    (scene, ["p1".to_string(), "p2".to_string()])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::BUTTON_JUMP;
    use crate::rollback::RollbackSession;

    fn scripted(tick: u64, player: usize) -> PlayerInput {
        let phase = (tick / 15 + player as u64) % 4;
        let move_x = match phase {
            0 => 127,
            1 => 0,
            2 => -127,
            _ => 64,
        };
        let mut buttons = 0;
        if tick % 37 == (player as u64 * 11) % 37 {
            buttons |= BUTTON_JUMP;
        }
        PlayerInput {
            buttons,
            move_x,
            move_y: 0,
        }
    }

    #[test]
    fn scene_snapshot_round_trip_is_exact() {
        let (scene, ids) = proof_scene();
        let mut sim = SceneSim::new(scene, ids).unwrap();
        for t in 0..30 {
            sim.step(&[scripted(t, 0), scripted(t, 1)]);
        }
        let state = sim.save_state();
        let checksum_before = sim.checksum();
        let pos_before = sim.position_of("p1").unwrap();
        let vel_before = sim.velocity_of("p1").unwrap();
        // Restore into a fresh sim and compare everything observable.
        let (scene2, ids2) = proof_scene();
        let mut restored = SceneSim::new(scene2, ids2).unwrap();
        restored.load_state(&state).unwrap();
        assert_eq!(restored.checksum(), checksum_before);
        assert_eq!(restored.position_of("p1").unwrap(), pos_before);
        assert_eq!(restored.velocity_of("p1").unwrap(), vel_before);
        // Stepping both onward matches exactly (no contact yet: the
        // balls are still falling at tick 30).
        for t in 30..60 {
            let inputs = [scripted(t, 0), scripted(t, 1)];
            sim.step(&inputs);
            restored.step(&inputs);
        }
        assert_eq!(sim.checksum(), restored.checksum());
        assert_eq!(sim.position_of("p1"), restored.position_of("p1"));
        assert_eq!(sim.position_of("p2"), restored.position_of("p2"));
    }

    #[test]
    fn scene_rollback_resimulates_falling_bodies_exactly() {
        // Same shape as the core rollback test, but on the REAL
        // physics sim: remote inputs 5 ticks late, rollbacks throughout.
        // The balls are still falling (no ground contact inside the
        // window), so the restore must be bit-exact.
        let ticks = 40;
        let mut reference =
            RollbackSession::new(SceneSim::new(proof_scene().0, proof_scene().1).unwrap(), 0);
        for t in 0..ticks {
            reference.queue_local_input(t, scripted(t, 0));
            reference.queue_remote_input(t, scripted(t, 1));
        }
        for _ in 0..ticks {
            reference.advance();
        }
        let ref_checksums = reference.checksum_history();

        let mut session =
            RollbackSession::new(SceneSim::new(proof_scene().0, proof_scene().1).unwrap(), 0);
        for t in 0..ticks {
            session.queue_local_input(t, scripted(t, 0));
            if t >= 5 {
                session.queue_remote_input(t - 5, scripted(t - 5, 1));
            }
            session.advance();
        }
        for t in (ticks - 5)..ticks {
            session.queue_remote_input(t, scripted(t, 1));
        }
        assert!(session.rollback_count() > 0, "late inputs must roll back");
        assert_eq!(
            session.checksum_history(),
            ref_checksums,
            "real-physics rollback resimulation must match the reference run exactly"
        );
        assert_eq!(session.sim().checksum(), reference.sim().checksum());
    }

    #[test]
    fn resting_bodies_restore_exactly() {
        // What used to be the adapter's honest limit (a rebuild
        // restore lost warm-start state, so a resting ball re-settled
        // with measurable drift) is now exact: the whole-world serde
        // snapshot restores the contact manifolds too, so a ball at
        // rest in contact restores and steps onward BIT-EXACTLY like
        // the uninterrupted run — same positions, same velocities,
        // same checksum.
        let (scene, ids) = proof_scene();
        let mut sim = SceneSim::new(scene, ids).unwrap();
        let idle = [PlayerInput::NONE, PlayerInput::NONE];
        for _ in 0..180 {
            sim.step(&idle);
        }
        let rest = sim.position_of("p1").unwrap();
        assert!(
            (rest.y - 0.5).abs() < 0.06,
            "ball must be resting on the ground, y={}",
            rest.y
        );
        let checksum_before = sim.checksum();
        let state = sim.save_state();
        let (scene2, ids2) = proof_scene();
        let mut restored = SceneSim::new(scene2, ids2).unwrap();
        restored.load_state(&state).unwrap();
        assert_eq!(
            restored.position_of("p1").unwrap(),
            rest,
            "restored position must be exact"
        );
        assert_eq!(restored.checksum(), checksum_before);
        for _ in 0..60 {
            sim.step(&idle);
            restored.step(&idle);
        }
        assert_eq!(
            restored.position_of("p1"),
            sim.position_of("p1"),
            "restored resting ball must not drift by even one float bit"
        );
        assert_eq!(restored.velocity_of("p1"), sim.velocity_of("p1"));
        assert_eq!(
            restored.checksum(),
            sim.checksum(),
            "restored resting sim must checksum identically after 60 ticks"
        );
    }

    #[test]
    fn new_rejects_unknown_and_bodiless_player_ids() {
        let (scene, _) = proof_scene();
        assert!(SceneSim::new(scene.clone(), ["nope".to_string(), "p2".to_string()]).is_err());
        // A Light object has no body.
        let mut scene2 = scene.clone();
        let mut light = GameObject::model_3d("lamp", "Lamp", "");
        light.kind = ObjectKind::Light;
        scene2.objects.push(light);
        assert!(SceneSim::new(scene2, ["lamp".to_string(), "p2".to_string()]).is_err());
        // Malformed snapshots are rejected, never panics.
        let (scene3, ids3) = proof_scene();
        let mut sim = SceneSim::new(scene3, ids3).unwrap();
        assert!(sim.load_state(&[]).is_err());
        assert!(sim.load_state(&[0u8; 10]).is_err());
    }

    #[test]
    fn legacy_v2_snapshot_loads() {
        // The v2 fallback (positions+velocities, used only when the
        // worlds hold non-finite floats and JSON refuses them) must
        // still load: hand-build a v2 blob for the proof scene at its
        // initial pose and check the restore puts the bodies back.
        fn push_f32(out: &mut Vec<u8>, v: f32) {
            out.extend_from_slice(&v.to_bits().to_le_bytes());
        }
        let mut blob = vec![2u8];
        blob.extend_from_slice(&3u32.to_le_bytes());
        for (id, pos) in [
            ("ground", Vec3::new(0.0, -0.5, 0.0)),
            ("p1", Vec3::new(-2.0, 3.0, 0.0)),
            ("p2", Vec3::new(2.0, 3.0, 0.0)),
        ] {
            blob.extend_from_slice(&(id.len() as u16).to_le_bytes());
            blob.extend_from_slice(id.as_bytes());
            for v in [pos.x, pos.y, pos.z, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0] {
                push_f32(&mut blob, v);
            }
        }
        let (scene, ids) = proof_scene();
        let mut sim = SceneSim::new(scene, ids).unwrap();
        // Move away from the initial pose first, so the restore is observable.
        let idle = [PlayerInput::NONE, PlayerInput::NONE];
        for _ in 0..30 {
            sim.step(&idle);
        }
        assert!(sim.position_of("p1").unwrap().y < 3.0);
        sim.load_state(&blob).unwrap();
        assert_eq!(sim.position_of("p1").unwrap(), Vec3::new(-2.0, 3.0, 0.0));
        assert_eq!(sim.position_of("p2").unwrap(), Vec3::new(2.0, 3.0, 0.0));
        assert_eq!(
            sim.position_of("ground").unwrap(),
            Vec3::new(0.0, -0.5, 0.0)
        );
    }

    #[test]
    fn legacy_v2_snapshot_rejects_impossible_body_count_without_panicking() {
        let (scene, ids) = proof_scene();
        let mut sim = SceneSim::new(scene, ids).unwrap();
        let mut state = vec![2u8];
        state.extend_from_slice(&u32::MAX.to_le_bytes());

        assert!(sim.load_state(&state).is_err());
    }
}
