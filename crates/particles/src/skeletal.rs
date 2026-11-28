//! Skeletal-animation model for GLBs + headless runtime.
//!
//! Editor seam: the animation panel binds a clip dropdown to
//! [`SkeletalClip::name`], a bone list to the channel `node` names, and
//! a play/loop checkbox pair to [`SkeletalAnimation::playing`] /
//! [`AnimLoop`]. Clips are plain serde data in the project JSON.
//!
//! ## Where clip data comes from (honest seam)
//!
//! The importers crate's [`ImportedModel`](importers::ImportedModel)
//! carries mesh data only — counts, node names, materials, `MeshInfo`.
//! It exposes NO animation data (no clips, no samplers, no skins: the
//! `gltf` parse in `import_glb_bytes` never reads `doc.animations()`).
//! So [`clips_from_imported_model`] correctly returns an empty list,
//! and the real loader here — [`load_gltf_skeleton`] — reads the GLB
//! bytes directly with the same `gltf` 1.4.1 parser the importers crate
//! uses, extracting `animations` + `skins` node names. If the importers
//! crate later exposes animations on `ImportedModel`, this crate's
//! `from_imported_model` path should be re-pointed at it; until then
//! the editor must call `load_gltf_skeleton` on the source GLB bytes
//! (or the file) to populate the clip dropdown.
//!
//! ## Goblin fixture fact
//!
//! `tests/fixtures/goblin.glb` (copied from the importers crate) has
//! **zero** animations and **zero** skins, but 66 named nodes
//! (`Torso`, `Left_Thigh`, `Right_Knee`, …) — i.e. a rig-shaped node
//! hierarchy with no animation data baked in. The loader test pins
//! exactly that: parse succeeds, 0 clips, 66 node names. A GLB with
//! real animation data exercises the channel path instead (see the
//! synthetic-animated-GLB test, which builds a minimal animated GLB
//! in-memory and asserts the loader reads its clip + keyframes).

use serde::{Deserialize, Serialize};

/// What happens at the end of a clip. Dropdown in the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnimLoop {
    Loop,
    Once,
}

/// Which transform property a channel animates. Dropdown in the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelProperty {
    Translation,
    Rotation,
    Scale,
}

/// One keyframe: a time plus a value.
/// - Translation / Scale: `[x, y, z, 0.0]` (w unused).
/// - Rotation: quaternion `[x, y, z, w]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Keyframe {
    pub time_secs: f32,
    pub value: [f32; 4],
}

/// One animated channel: one property of one node (bone).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Channel {
    /// Node (bone) name as it appears in the GLB.
    pub node: String,
    pub property: ChannelProperty,
    /// Sorted by `time_secs` ascending.
    pub keyframes: Vec<Keyframe>,
}

impl Channel {
    /// Sample the channel at time `t` (seconds, clamped to the clip
    /// range). Linear interpolation for Translation/Scale, spherical
    /// linear interpolation (slerp) for Rotation quaternions.
    pub fn sample(&self, t: f32) -> [f32; 4] {
        if self.keyframes.is_empty() {
            return [0.0, 0.0, 0.0, 0.0];
        }
        if self.keyframes.len() == 1 || t <= self.keyframes[0].time_secs {
            return self.keyframes[0].value;
        }
        let last = self.keyframes.len() - 1;
        if t >= self.keyframes[last].time_secs {
            return self.keyframes[last].value;
        }
        // Find the bracketing pair.
        let mut i = 0;
        while i < last && self.keyframes[i + 1].time_secs <= t {
            i += 1;
        }
        let a = &self.keyframes[i];
        let b = &self.keyframes[i + 1];
        let span = (b.time_secs - a.time_secs).max(1e-9);
        let u = ((t - a.time_secs) / span).clamp(0.0, 1.0);
        match self.property {
            ChannelProperty::Rotation => slerp(a.value, b.value, u),
            _ => {
                let mut out = [0.0; 4];
                for k in 0..4 {
                    out[k] = a.value[k] + (b.value[k] - a.value[k]) * u;
                }
                out
            }
        }
    }
}

/// Quaternion slerp (inputs assumed unit quaternions; output unit).
fn slerp(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    let mut dot = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3];
    let mut b = b;
    // Shortest path: flip `b` when the dot product is negative.
    if dot < 0.0 {
        dot = -dot;
        b = [-b[0], -b[1], -b[2], -b[3]];
    }
    if dot > 0.9995 {
        // Nearly identical: normalised lerp is fine and stable.
        let mut out = [0.0; 4];
        for k in 0..4 {
            out[k] = a[k] + (b[k] - a[k]) * t;
        }
        let l = (out[0] * out[0] + out[1] * out[1] + out[2] * out[2] + out[3] * out[3]).sqrt();
        if l < 1e-9 {
            return a;
        }
        for k in 0..4 {
            out[k] /= l;
        }
        return out;
    }
    let theta = dot.clamp(-1.0, 1.0).acos();
    let sin_theta = theta.sin();
    let wa = ((1.0 - t) * theta).sin() / sin_theta;
    let wb = (t * theta).sin() / sin_theta;
    let mut out = [0.0; 4];
    for k in 0..4 {
        out[k] = a[k] * wa + b[k] * wb;
    }
    out
}

/// One animation clip: named, with per-node channels.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkeletalClip {
    pub name: String,
    /// Duration in seconds (max keyframe time across channels).
    pub duration_secs: f32,
    pub channels: Vec<Channel>,
}

impl SkeletalClip {
    /// Distinct node (bone) names this clip animates, in first-seen order.
    pub fn bones(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for c in &self.channels {
            if !out.contains(&c.node.as_str()) {
                out.push(c.node.as_str());
            }
        }
        out
    }
}

/// One sampled bone transform at a point in time.
#[derive(Debug, Clone, PartialEq)]
pub struct BonePose {
    pub node: String,
    pub translation: [f32; 3],
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
}

/// A running skeletal animation: clip + playback state.
#[derive(Debug, Clone)]
pub struct SkeletalAnimation {
    pub clip: SkeletalClip,
    pub loop_mode: AnimLoop,
    pub time: f32,
    pub playing: bool,
    pub finished: bool,
}

impl SkeletalAnimation {
    pub fn new(clip: SkeletalClip, loop_mode: AnimLoop) -> Self {
        Self { clip, loop_mode, time: 0.0, playing: true, finished: false }
    }

    /// Sample the full pose at the current time: one [`BonePose`] per
    /// distinct bone in the clip (identity for any property the clip
    /// does not animate on that bone).
    pub fn pose(&self) -> Vec<BonePose> {
        let mut poses: Vec<BonePose> = Vec::new();
        for bone in self.clip.bones() {
            let mut p = BonePose {
                node: bone.to_string(),
                translation: [0.0, 0.0, 0.0],
                rotation: [0.0, 0.0, 0.0, 1.0],
                scale: [1.0, 1.0, 1.0],
            };
            for ch in &self.clip.channels {
                if ch.node != bone {
                    continue;
                }
                let v = ch.sample(self.time);
                match ch.property {
                    ChannelProperty::Translation => p.translation = [v[0], v[1], v[2]],
                    ChannelProperty::Rotation => p.rotation = v,
                    ChannelProperty::Scale => p.scale = [v[0], v[1], v[2]],
                }
            }
            poses.push(p);
        }
        poses
    }

    /// Advance by `dt` seconds; returns the pose at the new time.
    pub fn step(&mut self, dt: f32) -> Vec<BonePose> {
        if dt <= 0.0 || !self.playing || self.finished {
            return self.pose();
        }
        let dur = self.clip.duration_secs.max(1e-6);
        self.time += dt;
        if self.time >= dur {
            match self.loop_mode {
                AnimLoop::Loop => self.time %= dur,
                AnimLoop::Once => {
                    self.time = dur;
                    self.finished = true;
                }
            }
        }
        self.pose()
    }
}

/// What [`load_gltf_skeleton`] returns for one GLB.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GltfSkeleton {
    /// Animation clips found in the GLB (possibly empty — see the
    /// Goblin note in the module docs).
    pub clips: Vec<SkeletalClip>,
    /// Names of all nodes in the GLB, in document order. For a rigged
    /// model these are the bone candidates the editor lists even when
    /// the file carries no clips.
    pub node_names: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum SkeletalError {
    #[error("glTF parse failed: {0}")]
    Gltf(String),
    #[error("animation data unreadable: {0}")]
    Data(String),
}

/// Load animation clips + node names from raw GLB/glTF bytes.
///
/// Uses the `gltf` crate (same parser the importers crate uses).
/// Translation/rotation/scale channels are read via the accessor
/// readers; unsupported interpolation modes (STEP/CUBICSPLINE) are
/// read as raw keyframes and sampled linearly by [`Channel::sample`]
/// — the clip's `interpolation` is NOT preserved, which is documented
/// here rather than silently claimed.
pub fn load_gltf_skeleton(bytes: &[u8]) -> Result<GltfSkeleton, SkeletalError> {
    let doc = gltf::Gltf::from_slice(bytes).map_err(|e| SkeletalError::Gltf(e.to_string()))?;
    let buffers: Vec<gltf::buffer::Data> = doc
        .blob
        .as_ref()
        .map(|b| vec![gltf::buffer::Data(b.clone())])
        .unwrap_or_default();
    let node_names: Vec<String> = doc
        .nodes()
        .filter_map(|n| n.name().map(|s| s.to_string()))
        .collect();
    let mut clips = Vec::new();
    for anim in doc.animations() {
        let name = anim
            .name()
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("clip_{}", clips.len()));
        let mut channels: Vec<Channel> = Vec::new();
        let mut duration: f32 = 0.0;
        for channel in anim.channels() {
            let node_name = channel
                .target()
                .node()
                .name()
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("node_{}", channel.target().node().index()));
            let property = match channel.target().property() {
                gltf::animation::Property::Translation => ChannelProperty::Translation,
                gltf::animation::Property::Rotation => ChannelProperty::Rotation,
                gltf::animation::Property::Scale => ChannelProperty::Scale,
                gltf::animation::Property::MorphTargetWeights => continue,
            };
            let reader = channel.reader(|buffer| buffers.get(buffer.index()).map(|d| &d.0[..]));
            let Some(times) = reader.read_inputs() else { continue };
            let times: Vec<f32> = times.collect();
            let keyframes: Vec<Keyframe> = match reader.read_outputs() {
                Some(gltf::animation::util::ReadOutputs::Translations(v)) => v
                    .zip(times.iter())
                    .map(|(vec, &t)| Keyframe { time_secs: t, value: [vec[0], vec[1], vec[2], 0.0] })
                    .collect(),
                Some(gltf::animation::util::ReadOutputs::Rotations(v)) => v
                    .into_f32()
                    .zip(times.iter())
                    .map(|(q, &t)| Keyframe { time_secs: t, value: [q[0], q[1], q[2], q[3]] })
                    .collect(),
                Some(gltf::animation::util::ReadOutputs::Scales(v)) => v
                    .zip(times.iter())
                    .map(|(vec, &t)| Keyframe { time_secs: t, value: [vec[0], vec[1], vec[2], 0.0] })
                    .collect(),
                Some(gltf::animation::util::ReadOutputs::MorphTargetWeights(_)) => continue,
                None => continue,
            };
            if keyframes.is_empty() {
                continue;
            }
            if let Some(last) = keyframes.last() {
                duration = duration.max(last.time_secs);
            }
            channels.push(Channel { node: node_name, property, keyframes });
        }
        clips.push(SkeletalClip { name, duration_secs: duration, channels });
    }
    Ok(GltfSkeleton { clips, node_names })
}

/// Clips available from an importers-crate [`ImportedModel`](importers::ImportedModel).
///
/// HONEST ANSWER: none. `ImportedModel` carries mesh data only
/// (counts, node names, materials, `MeshInfo`) — no animation data.
/// Returns an empty `Vec` by design; the editor must use
/// [`load_gltf_skeleton`] on the source GLB bytes to get clips.
/// This function exists so the seam is explicit and tested, instead
/// of the editor silently assuming `to_game_object` carries clips.
pub fn clips_from_imported_model(_model: &importers::ImportedModel) -> Vec<SkeletalClip> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two_key_translation_clip() -> SkeletalClip {
        SkeletalClip {
            name: "walk".to_string(),
            duration_secs: 1.0,
            channels: vec![Channel {
                node: "Left_Thigh".to_string(),
                property: ChannelProperty::Translation,
                keyframes: vec![
                    Keyframe { time_secs: 0.0, value: [0.0, 0.0, 0.0, 0.0] },
                    Keyframe { time_secs: 1.0, value: [2.0, 4.0, 6.0, 0.0] },
                ],
            }],
        }
    }

    #[test]
    fn skeletal_translation_samples_linear_midpoint() {
        let clip = two_key_translation_clip();
        let mut anim = SkeletalAnimation::new(clip, AnimLoop::Once);
        let pose = anim.step(0.5);
        assert_eq!(pose.len(), 1);
        assert_eq!(pose[0].node, "Left_Thigh");
        assert!((pose[0].translation[0] - 1.0).abs() < 1e-6);
        assert!((pose[0].translation[1] - 2.0).abs() < 1e-6);
        assert!((pose[0].translation[2] - 3.0).abs() < 1e-6);
        // Untouched properties stay identity.
        assert_eq!(pose[0].rotation, [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(pose[0].scale, [1.0, 1.0, 1.0]);
    }

    #[test]
    fn skeletal_rotation_slerp_midpoint_is_half_angle() {
        // 0° -> 90° about Y; midpoint must be 45° about Y:
        // quat (0, sin22.5°, 0, cos22.5°).
        let clip = SkeletalClip {
            name: "turn".to_string(),
            duration_secs: 1.0,
            channels: vec![Channel {
                node: "Torso".to_string(),
                property: ChannelProperty::Rotation,
                keyframes: vec![
                    Keyframe { time_secs: 0.0, value: [0.0, 0.0, 0.0, 1.0] },
                    Keyframe { time_secs: 1.0, value: [0.0, 0.70710678, 0.0, 0.70710678] },
                ],
            }],
        };
        let mut anim = SkeletalAnimation::new(clip, AnimLoop::Once);
        let pose = anim.step(0.5);
        let q = pose[0].rotation;
        let s = (std::f32::consts::FRAC_PI_8).sin();
        let c = (std::f32::consts::FRAC_PI_8).cos();
        assert!((q[1] - s).abs() < 1e-5, "slerp y should be sin(22.5°), got {}", q[1]);
        assert!((q[3] - c).abs() < 1e-5, "slerp w should be cos(22.5°), got {}", q[3]);
        assert!((q[0]).abs() < 1e-6 && (q[2]).abs() < 1e-6);
    }

    #[test]
    fn skeletal_once_stops_at_clip_end() {
        let mut anim = SkeletalAnimation::new(two_key_translation_clip(), AnimLoop::Once);
        anim.step(1.0);
        assert!(anim.finished);
        let pose = anim.step(5.0);
        assert!((pose[0].translation[0] - 2.0).abs() < 1e-6, "holds the final keyframe");
    }

    #[test]
    fn skeletal_loop_wraps_time() {
        let mut anim = SkeletalAnimation::new(two_key_translation_clip(), AnimLoop::Loop);
        anim.step(1.25);
        assert!(!anim.finished);
        assert!((anim.time - 0.25).abs() < 1e-6, "time wraps: got {}", anim.time);
    }

    #[test]
    fn skeletal_clip_serde_round_trip() {
        let clip = two_key_translation_clip();
        let json = serde_json::to_string(&clip).unwrap();
        let back: SkeletalClip = serde_json::from_str(&json).unwrap();
        assert_eq!(clip, back);
    }

    #[test]
    fn goblin_glb_loads_zero_clips_but_named_nodes() {
        // The real fixture: a rig-shaped model with NO animation data.
        let bytes = include_bytes!("../tests/fixtures/goblin.glb");
        let skel = load_gltf_skeleton(bytes).expect("goblin.glb must parse");
        assert_eq!(skel.clips.len(), 0, "goblin.glb carries no animations — the loader must say so, not invent clips");
        assert_eq!(skel.node_names.len(), 66, "goblin has 66 nodes, got {}", skel.node_names.len());
        assert!(skel.node_names.contains(&"Torso".to_string()));
        assert!(skel.node_names.contains(&"Left_Thigh".to_string()));
        assert!(skel.node_names.contains(&"Right_Knee".to_string()));
    }

    #[test]
    fn cube_glb_loads_zero_clips() {
        let bytes = include_bytes!("../tests/fixtures/three_exported_cube.glb");
        let skel = load_gltf_skeleton(bytes).expect("cube GLB must parse");
        assert_eq!(skel.clips.len(), 0);
        assert!(skel.node_names.contains(&"TestCube".to_string()));
    }

    #[test]
    fn clips_from_imported_model_is_empty_by_design() {
        let bytes = include_bytes!("../tests/fixtures/goblin.glb");
        let model = importers::import_glb_bytes(bytes, "goblin.glb").expect("import must succeed");
        assert_eq!(model.node_names.len(), 66);
        assert!(clips_from_imported_model(&model).is_empty(),
            "ImportedModel exposes no animation data, so no clips can come from it");
    }

    #[test]
    fn loader_reads_a_real_animated_glb() {
        // Build a minimal animated GLB in-memory: one node "Bone1",
        // one animation "bob" translating it 0 -> (1,2,3) over 1s.
        let bytes = build_animated_glb();
        let skel = load_gltf_skeleton(&bytes).expect("synthetic animated GLB must parse");
        assert_eq!(skel.clips.len(), 1);
        assert_eq!(skel.clips[0].name, "bob");
        assert_eq!(skel.clips[0].channels.len(), 1);
        let ch = &skel.clips[0].channels[0];
        assert_eq!(ch.node, "Bone1");
        assert_eq!(ch.property, ChannelProperty::Translation);
        assert_eq!(ch.keyframes.len(), 2);
        let mid = ch.sample(0.5);
        assert!((mid[0] - 0.5).abs() < 1e-6);
        assert!((mid[1] - 1.0).abs() < 1e-6);
        assert!((mid[2] - 1.5).abs() < 1e-6);
    }

    /// Minimal GLB: JSON chunk + BIN chunk (times [0,1], vec3 [0,0,0],[1,2,3]).
    fn build_animated_glb() -> Vec<u8> {
        let json = r#"{"asset":{"version":"2.0"},"scene":0,"scenes":[{"nodes":[0]}],"nodes":[{"name":"Bone1"}],"animations":[{"name":"bob","samplers":[{"input":0,"output":1,"interpolation":"LINEAR"}],"channels":[{"sampler":0,"target":{"node":0,"path":"translation"}}]}],"accessors":[{"bufferView":0,"componentType":5126,"count":2,"type":"SCALAR"},{"bufferView":1,"componentType":5126,"count":2,"type":"VEC3"}],"bufferViews":[{"buffer":0,"byteOffset":0,"byteLength":8},{"buffer":0,"byteOffset":8,"byteLength":24}],"buffers":[{"byteLength":32}]}"#;
        let mut json_bytes = json.as_bytes().to_vec();
        while json_bytes.len() % 4 != 0 {
            json_bytes.push(b' ');
        }
        let mut bin: Vec<u8> = Vec::new();
        bin.extend_from_slice(&0f32.to_le_bytes());
        bin.extend_from_slice(&1f32.to_le_bytes());
        for v in [0f32, 0.0, 0.0, 1.0, 2.0, 3.0] {
            bin.extend_from_slice(&v.to_le_bytes());
        }
        let mut out: Vec<u8> = Vec::new();
        let total = 12 + 8 + json_bytes.len() + 8 + bin.len();
        out.extend_from_slice(&0x46546C67u32.to_le_bytes()); // "glTF"
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x4E4F534Au32.to_le_bytes()); // "JSON"
        out.extend_from_slice(&json_bytes);
        out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x004E4942u32.to_le_bytes()); // "BIN\0"
        out.extend_from_slice(&bin);
        out
    }
}
