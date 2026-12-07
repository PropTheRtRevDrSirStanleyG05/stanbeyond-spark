//! Spine 2D skeletal animation import (Spine JSON export format).
//!
//! Parses a Spine JSON export (the text export from Spine, the 2D
//! skeletal animation tool) into the engine's skeletal-animation data
//! model — the [`particles`](particles) crate's
//! [`SkeletalClip`](particles::SkeletalClip) /
//! [`Channel`](particles::Channel) /
//! [`Keyframe`](particles::Keyframe) types, so a Spine clip can be
//! played by exactly the same runtime (`SkeletalAnimation`) as a GLB
//! clip, and listed in the same animation-editor dropdown.
//!
//! ## What is parsed
//!
//! - `skeleton` (name, spine version — recorded, not enforced),
//! - `bones` (name, parent, x, y, rotation, scaleX, scaleY, length),
//! - `slots` (name, bone, attachment),
//! - `skins` (skin name -> slot -> attachment names; attachment
//!   payloads are NOT parsed — the renderer resolves them later),
//! - `animations`: per-bone `rotate` / `translate` / `scale`
//!   timelines become [`Channel`](particles::Channel)s. Slot timelines
//!   (`attachment`, `color`) and `drawOrder` / `events` are parsed
//!   only as far as their names: attachment keyframes are recorded on
//!   [`SpineClip::slot_attachments`] so the editor can show them;
//!   they are not turned into channels (the particles clip model has
//!   no slot channel). `shear` timelines are skipped and counted in
//!   [`SpineSkeleton::skipped_timelines`], honestly, not silently.
//!
//! ## Out of scope for v0.1 (honest limits)
//!
//! - Binary `.skel` exports are NOT supported: [`parse_skel_bytes`]
//!   returns [`SpineError::BinaryUnsupported`]. Only the JSON text
//!   export is parsed.
//! - No IK constraints, transform constraints, paths, or meshes are
//!   evaluated at runtime; constraint names are recorded on
//!   [`SpineSkeleton::ik_constraints`] for the editor to display.
//! - Bone transforms are 2D (x, y, rotation about Z, scale). A Spine
//!   skeleton is placed in the engine's 2D plane (z = 0).
//!
//! ## Editor seam
//!
//! The animation editor binds a clip dropdown to
//! [`SpineSkeleton::clips`]`[*].name`, a bone list to
//! [`SpineSkeleton::bones`]`[*].name`, and the bone hierarchy to
//! [`Bone::parent`]. [`SpineSkeleton::world_transforms`] gives the
//! composed world position/rotation/scale of every bone at rest pose,
//! for the viewport gizmo. The renderer (not this crate) turns a
//! sampled [`particles::SkeletalAnimation`] pose + slot attachments
//! into quads.

use particles::{
    AnimLoop, BonePose, Channel, ChannelProperty, Keyframe, SegmentInterpolation,
    SkeletalAnimation, SkeletalClip,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum SpineError {
    #[error("invalid Spine JSON: {0}")]
    Json(String),
    #[error("missing required field '{0}' in Spine JSON")]
    MissingField(&'static str),
    #[error("bone '{0}' has unknown parent '{1}'")]
    UnknownParent(String, String),
    #[error("duplicate bone name '{0}'")]
    DuplicateBone(String),
    #[error("bone hierarchy contains a parent cycle through '{0}'")]
    CyclicParent(String),
    #[error("animation references unknown bone '{0}'")]
    UnknownBone(String),
    #[error("slot '{0}' references unknown bone '{1}'")]
    SlotUnknownBone(String, String),
    #[error("invalid Spine animation curve: {0}")]
    InvalidCurve(String),
    #[error("unknown animation clip '{0}'")]
    UnknownClip(String),
    #[error("Spine numeric value is outside the finite f32 range")]
    NumericOutOfRange,
    #[error("binary .skel export is not supported in v0.1 — export JSON from Spine instead")]
    BinaryUnsupported,
    #[error("serde error: {0}")]
    Serde(#[from] serde_json::Error),
}

/// One bone in the rest pose, as exported by Spine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Bone {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default)]
    pub x: f32,
    #[serde(default)]
    pub y: f32,
    /// Rest rotation in degrees (Spine convention, counter-clockwise).
    #[serde(default)]
    pub rotation: f32,
    #[serde(default = "one_f32")]
    pub scale_x: f32,
    #[serde(default = "one_f32")]
    pub scale_y: f32,
    #[serde(default)]
    pub length: f32,
}

fn one_f32() -> f32 {
    1.0
}

/// One slot: a draw layer bound to a bone, with a default attachment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Slot {
    pub name: String,
    pub bone: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment: Option<String>,
}

/// One skin: slot name -> attachment names available in that skin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Skin {
    pub name: String,
    /// slot name -> attachment names.
    #[serde(default)]
    pub attachments: HashMap<String, Vec<String>>,
}

/// A composed 2D world transform for one bone (rest pose, or a
/// sampled pose when combined with a clip — see
/// [`SpineSkeleton::world_transforms`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorldTransform {
    pub x: f32,
    pub y: f32,
    /// World rotation in degrees, counter-clockwise.
    pub rotation: f32,
    pub scale_x: f32,
    pub scale_y: f32,
}

/// One slot-attachment keyframe (from a slot `attachment` timeline):
/// at `time_secs` the slot shows `attachment` (empty = hidden).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SlotAttachmentKeyframe {
    pub slot: String,
    pub time_secs: f32,
    pub attachment: String,
}

/// A Spine animation clip: the engine clip plus Spine-only extras.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpineClip {
    #[serde(flatten)]
    pub clip: SkeletalClip,
    /// Slot attachment keyframes (not representable as bone channels).
    #[serde(default)]
    pub slot_attachments: Vec<SlotAttachmentKeyframe>,
}

/// A whole parsed Spine skeleton.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpineSkeleton {
    #[serde(default)]
    pub name: String,
    /// Spine version string from the export (e.g. "4.2"), if present.
    #[serde(default)]
    pub spine_version: String,
    #[serde(default)]
    pub bones: Vec<Bone>,
    #[serde(default)]
    pub slots: Vec<Slot>,
    #[serde(default)]
    pub skins: Vec<Skin>,
    /// Default skin name, if the export names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_skin: Option<String>,
    #[serde(default)]
    pub clips: Vec<SpineClip>,
    /// IK constraint names recorded (not evaluated) for the editor.
    #[serde(default)]
    pub ik_constraints: Vec<String>,
    /// Timelines skipped by design (e.g. `shear`): (animation, bone, kind).
    #[serde(default)]
    pub skipped_timelines: Vec<(String, String, String)>,
}

impl SpineSkeleton {
    pub fn bone(&self, name: &str) -> Option<&Bone> {
        self.bones.iter().find(|b| b.name == name)
    }

    /// Validate cross-references: every bone parent, slot bone, and
    /// animated bone must exist. Called by [`parse_spine_json`].
    pub fn validate(&self) -> Result<(), SpineError> {
        let mut bone_names = std::collections::HashSet::new();
        for b in &self.bones {
            if !bone_names.insert(b.name.as_str()) {
                return Err(SpineError::DuplicateBone(b.name.clone()));
            }
            if let Some(p) = &b.parent {
                if self.bone(p).is_none() {
                    return Err(SpineError::UnknownParent(b.name.clone(), p.clone()));
                }
            }
        }
        for bone in &self.bones {
            let mut path = std::collections::HashSet::new();
            let mut current = Some(bone.name.as_str());
            while let Some(name) = current {
                if !path.insert(name) {
                    return Err(SpineError::CyclicParent(name.to_string()));
                }
                current = self
                    .bone(name)
                    .and_then(|ancestor| ancestor.parent.as_deref());
            }
        }
        for s in &self.slots {
            if self.bone(&s.bone).is_none() {
                return Err(SpineError::SlotUnknownBone(s.name.clone(), s.bone.clone()));
            }
        }
        for c in &self.clips {
            for ch in &c.clip.channels {
                if self.bone(&ch.node).is_none() {
                    return Err(SpineError::UnknownBone(ch.node.clone()));
                }
            }
        }
        if self.bones.iter().any(|bone| {
            [
                bone.x,
                bone.y,
                bone.rotation,
                bone.scale_x,
                bone.scale_y,
                bone.length,
            ]
            .iter()
            .any(|value| !value.is_finite())
        }) || self.clips.iter().any(|clip| {
            !clip.clip.duration_secs.is_finite()
                || clip.clip.channels.iter().any(|channel| {
                    channel.keyframes.iter().any(|keyframe| {
                        !keyframe.time_secs.is_finite()
                            || keyframe.value.iter().any(|value| !value.is_finite())
                    })
                })
        }) || self.world_transforms().values().any(|transform| {
            [
                transform.x,
                transform.y,
                transform.rotation,
                transform.scale_x,
                transform.scale_y,
            ]
            .iter()
            .any(|value| !value.is_finite())
        }) {
            return Err(SpineError::NumericOutOfRange);
        }
        Ok(())
    }

    /// Composed world transforms of every bone in the rest pose.
    /// Parent rotation/scale apply to the child's offset, exactly as
    /// Spine composes bones: world = parent_world * local.
    pub fn world_transforms(&self) -> HashMap<String, WorldTransform> {
        let mut out: HashMap<String, WorldTransform> = HashMap::new();
        // Bones are listed parent-first in Spine exports; iterate in
        // order so parents are composed before their children, and
        // fall back to repeated passes for out-of-order files.
        for _ in 0..self.bones.len().max(1) {
            let mut progressed = false;
            for b in &self.bones {
                if out.contains_key(&b.name) {
                    continue;
                }
                let parent_wt = match &b.parent {
                    None => None,
                    Some(p) => match out.get(p) {
                        Some(w) => Some(w.clone()),
                        None => continue, // parent not composed yet
                    },
                };
                out.insert(b.name.clone(), compose(&parent_wt, b));
                progressed = true;
            }
            if !progressed {
                break;
            }
        }
        out
    }
}

/// Compose a bone's local transform onto its parent's world transform.
fn compose(parent: &Option<WorldTransform>, b: &Bone) -> WorldTransform {
    match parent {
        None => WorldTransform {
            x: b.x,
            y: b.y,
            rotation: b.rotation,
            scale_x: b.scale_x,
            scale_y: b.scale_y,
        },
        Some(p) => {
            let rad = p.rotation.to_radians();
            let (sin, cos) = rad.sin_cos();
            // Parent scale applies to the child's offset; parent
            // rotation rotates it.
            let ox = b.x * p.scale_x;
            let oy = b.y * p.scale_y;
            WorldTransform {
                x: p.x + ox * cos - oy * sin,
                y: p.y + ox * sin + oy * cos,
                rotation: p.rotation + b.rotation,
                scale_x: p.scale_x * b.scale_x,
                scale_y: p.scale_y * b.scale_y,
            }
        }
    }
}

// ------------------------------------------------------------ parsing

fn f<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    v.get(key)
}
fn as_f(v: &serde_json::Value) -> Result<f32, SpineError> {
    let Some(value) = v.as_f64() else {
        return Err(SpineError::Json(
            "expected a numeric value for a Spine field".to_string(),
        ));
    };
    let value = value as f32;
    if value.is_finite() {
        Ok(value)
    } else {
        Err(SpineError::NumericOutOfRange)
    }
}
fn as_s(v: &serde_json::Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

/// Parse Spine JSON export text into a [`SpineSkeleton`].
///
/// Accepts the Spine JSON format (top-level `skeleton`, `bones`,
/// `slots`, `skins`, `animations`). Malformed JSON or a missing
/// `bones` array is a clean [`SpineError`], never a panic.
pub fn parse_spine_json(text: &str) -> Result<SpineSkeleton, SpineError> {
    let v: serde_json::Value =
        serde_json::from_str(text).map_err(|e| SpineError::Json(e.to_string()))?;
    let obj = v
        .as_object()
        .ok_or(SpineError::MissingField("root object"))?;

    let mut skel = SpineSkeleton {
        name: String::new(),
        spine_version: String::new(),
        bones: Vec::new(),
        slots: Vec::new(),
        skins: Vec::new(),
        default_skin: None,
        clips: Vec::new(),
        ik_constraints: Vec::new(),
        skipped_timelines: Vec::new(),
    };
    if let Some(s) = obj.get("skeleton") {
        skel.name = f(s, "name").map(as_s).unwrap_or_default();
        skel.spine_version = f(s, "spine").map(as_s).unwrap_or_default();
    }
    let bones_v = obj.get("bones").ok_or(SpineError::MissingField("bones"))?;
    let bones_a = bones_v
        .as_array()
        .ok_or(SpineError::MissingField("bones"))?;
    for b in bones_a {
        skel.bones.push(Bone {
            name: f(b, "name").map(as_s).unwrap_or_default(),
            parent: f(b, "parent").map(as_s),
            x: f(b, "x").map(as_f).transpose()?.unwrap_or(0.0),
            y: f(b, "y").map(as_f).transpose()?.unwrap_or(0.0),
            rotation: f(b, "rotation").map(as_f).transpose()?.unwrap_or(0.0),
            scale_x: f(b, "scaleX").map(as_f).transpose()?.unwrap_or(1.0),
            scale_y: f(b, "scaleY").map(as_f).transpose()?.unwrap_or(1.0),
            length: f(b, "length").map(as_f).transpose()?.unwrap_or(0.0),
        });
    }
    if skel.bones.is_empty() {
        return Err(SpineError::MissingField("bones (empty)"));
    }
    if let Some(slots_v) = obj.get("slots").and_then(|s| s.as_array()) {
        for s in slots_v {
            skel.slots.push(Slot {
                name: f(s, "name").map(as_s).unwrap_or_default(),
                bone: f(s, "bone").map(as_s).unwrap_or_default(),
                attachment: f(s, "attachment").map(as_s),
            });
        }
    }
    if let Some(skins_v) = obj.get("skins") {
        // Skins is either an array [{name, attachments:{slot:{att:{}}}}]
        // (Spine 3.8+) or an object {skinName: {slot: {att: {}}}} (older).
        if let Some(arr) = skins_v.as_array() {
            for s in arr {
                skel.skins.push(parse_skin(s));
            }
        } else if let Some(map) = skins_v.as_object() {
            for (name, body) in map {
                let mut skin = parse_skin(body);
                skin.name = name.clone();
                skel.skins.push(skin);
            }
        }
        skel.default_skin = skel
            .skins
            .iter()
            .find(|skin| skin.name == "default")
            .map(|skin| skin.name.clone());
    }
    if let Some(ik) = obj.get("ik").and_then(|i| i.as_array()) {
        for c in ik {
            if let Some(n) = f(c, "name").and_then(|n| n.as_str()) {
                skel.ik_constraints.push(n.to_string());
            }
        }
    }
    if let Some(anims) = obj.get("animations").and_then(|a| a.as_object()) {
        for (name, body) in anims {
            skel.clips.push(parse_animation(
                name,
                body,
                &mut skel.skipped_timelines,
                &skel.bones,
            )?);
        }
    }
    skel.validate()?;
    Ok(skel)
}

fn parse_skin(s: &serde_json::Value) -> Skin {
    let mut skin = Skin {
        name: f(s, "name").map(as_s).unwrap_or_default(),
        attachments: HashMap::new(),
    };
    if let Some(atts) = f(s, "attachments").and_then(|a| a.as_object()) {
        for (slot, map) in atts {
            if let Some(m) = map.as_object() {
                skin.attachments
                    .insert(slot.clone(), m.keys().cloned().collect());
            }
        }
    }
    skin
}

fn parse_curve(keyframe: &serde_json::Value) -> Result<SegmentInterpolation, SpineError> {
    match f(keyframe, "curve") {
        None | Some(serde_json::Value::Null) => Ok(SegmentInterpolation::Linear),
        Some(serde_json::Value::String(value)) if value == "stepped" => {
            Ok(SegmentInterpolation::Stepped)
        }
        Some(serde_json::Value::Array(values)) if values.len() == 4 => {
            let mut controls = [0.0; 4];
            for (index, value) in values.iter().enumerate() {
                let Some(number) = value.as_f64() else {
                    return Err(SpineError::InvalidCurve(
                        "Bezier controls must be four numbers".to_string(),
                    ));
                };
                let number = number as f32;
                if !number.is_finite() {
                    return Err(SpineError::InvalidCurve(
                        "Bezier controls must be finite numbers".to_string(),
                    ));
                }
                controls[index] = number;
            }
            Ok(SegmentInterpolation::Bezier(controls))
        }
        Some(_) => Err(SpineError::InvalidCurve(
            "expected null, 'stepped', or an array of four numbers".to_string(),
        )),
    }
}

/// Parse one animation object into a [`SpineClip`] reusing the
/// particles clip model: rotate -> Rotation quaternion about Z,
/// translate -> Translation [x, y, 0, 0], scale -> Scale [sx, sy, 1, 0].
fn parse_animation(
    name: &str,
    body: &serde_json::Value,
    skipped: &mut Vec<(String, String, String)>,
    setup_bones: &[Bone],
) -> Result<SpineClip, SpineError> {
    let mut channels: Vec<Channel> = Vec::new();
    let mut slot_attachments: Vec<SlotAttachmentKeyframe> = Vec::new();
    let mut duration: f32 = 0.0;
    if let Some(bones) = f(body, "bones").and_then(|b| b.as_object()) {
        for (bone, timelines) in bones {
            let Some(tl) = timelines.as_object() else {
                continue;
            };
            for (kind, frames) in tl {
                let Some(arr) = frames.as_array() else {
                    continue;
                };
                match kind.as_str() {
                    "rotate" => {
                        let kfs: Vec<Keyframe> = arr
                            .iter()
                            .map(|k| {
                                let interpolation = parse_curve(k)?;
                                let t = f(k, "time").map(as_f).transpose()?.unwrap_or(0.0);
                                let setup = setup_bones
                                    .iter()
                                    .find(|b| b.name == *bone)
                                    .map(|b| b.rotation)
                                    .unwrap_or(0.0);
                                let angle = f(k, "angle").map(as_f).transpose()?.unwrap_or(0.0);
                                let a = (setup + angle).to_radians();
                                duration = duration.max(t);
                                Ok(Keyframe {
                                    time_secs: t,
                                    interpolation,
                                    value: [0.0, 0.0, (a / 2.0).sin(), (a / 2.0).cos()],
                                })
                            })
                            .collect::<Result<_, SpineError>>()?;
                        if !kfs.is_empty() {
                            channels.push(Channel {
                                node: bone.clone(),
                                property: ChannelProperty::Rotation,
                                keyframes: kfs,
                            });
                        }
                    }
                    "translate" => {
                        let kfs: Vec<Keyframe> = arr
                            .iter()
                            .map(|k| {
                                let interpolation = parse_curve(k)?;
                                let t = f(k, "time").map(as_f).transpose()?.unwrap_or(0.0);
                                let x = f(k, "x").map(as_f).transpose()?.unwrap_or(0.0);
                                let y = f(k, "y").map(as_f).transpose()?.unwrap_or(0.0);
                                duration = duration.max(t);
                                Ok(Keyframe {
                                    time_secs: t,
                                    interpolation,
                                    value: [
                                        setup_bones
                                            .iter()
                                            .find(|b| b.name == *bone)
                                            .map(|b| b.x)
                                            .unwrap_or(0.0)
                                            + x,
                                        setup_bones
                                            .iter()
                                            .find(|b| b.name == *bone)
                                            .map(|b| b.y)
                                            .unwrap_or(0.0)
                                            + y,
                                        0.0,
                                        0.0,
                                    ],
                                })
                            })
                            .collect::<Result<_, SpineError>>()?;
                        if !kfs.is_empty() {
                            channels.push(Channel {
                                node: bone.clone(),
                                property: ChannelProperty::Translation,
                                keyframes: kfs,
                            });
                        }
                    }
                    "scale" => {
                        let kfs: Vec<Keyframe> = arr
                            .iter()
                            .map(|k| {
                                let interpolation = parse_curve(k)?;
                                let t = f(k, "time").map(as_f).transpose()?.unwrap_or(0.0);
                                let x = f(k, "x").map(as_f).transpose()?.unwrap_or(1.0);
                                let y = f(k, "y").map(as_f).transpose()?.unwrap_or(1.0);
                                duration = duration.max(t);
                                let setup = setup_bones.iter().find(|b| b.name == *bone);
                                Ok(Keyframe {
                                    time_secs: t,
                                    interpolation,
                                    value: [
                                        setup.map(|b| b.scale_x).unwrap_or(1.0) * x,
                                        setup.map(|b| b.scale_y).unwrap_or(1.0) * y,
                                        1.0,
                                        0.0,
                                    ],
                                })
                            })
                            .collect::<Result<_, SpineError>>()?;
                        if !kfs.is_empty() {
                            channels.push(Channel {
                                node: bone.clone(),
                                property: ChannelProperty::Scale,
                                keyframes: kfs,
                            });
                        }
                    }
                    other => {
                        skipped.push((name.to_string(), bone.clone(), other.to_string()));
                    }
                }
            }
        }
    }
    // SkeletalAnimation defaults omitted properties to identity. A Spine
    // bone with only one animated property must retain its setup pose for
    // the other two, so add constant channels for those missing values.
    let mut animated_bones = Vec::new();
    for channel in &channels {
        if !animated_bones.contains(&channel.node) {
            animated_bones.push(channel.node.clone());
        }
    }
    for bone_name in animated_bones {
        let Some(setup) = setup_bones.iter().find(|bone| bone.name == bone_name) else {
            continue;
        };
        let setup_rotation = setup.rotation.to_radians() * 0.5;
        let (sin, cos) = setup_rotation.sin_cos();
        let setup_channels = [
            (ChannelProperty::Translation, [setup.x, setup.y, 0.0, 0.0]),
            (ChannelProperty::Rotation, [0.0, 0.0, sin, cos]),
            (
                ChannelProperty::Scale,
                [setup.scale_x, setup.scale_y, 1.0, 0.0],
            ),
        ];
        for (property, value) in setup_channels {
            if channels
                .iter()
                .any(|channel| channel.node == bone_name && channel.property == property)
            {
                continue;
            }
            channels.push(Channel {
                node: bone_name.clone(),
                property,
                keyframes: vec![Keyframe {
                    time_secs: 0.0,
                    value,
                    interpolation: SegmentInterpolation::Linear,
                }],
            });
        }
    }
    if let Some(slots) = f(body, "slots").and_then(|s| s.as_object()) {
        for (slot, timelines) in slots {
            if let Some(att) = timelines.get("attachment").and_then(|a| a.as_array()) {
                for k in att {
                    let t = f(k, "time").map(as_f).transpose()?.unwrap_or(0.0);
                    duration = duration.max(t);
                    slot_attachments.push(SlotAttachmentKeyframe {
                        slot: slot.clone(),
                        time_secs: t,
                        attachment: f(k, "name").map(as_s).unwrap_or_default(),
                    });
                }
            }
            // `color` slot timelines are not modelled in v0.1; they are
            // counted as skipped so the loss is visible, not silent.
            if timelines.get("color").is_some() {
                skipped.push((name.to_string(), slot.clone(), "slot:color".to_string()));
            }
        }
    }
    Ok(SpineClip {
        clip: SkeletalClip {
            name: name.to_string(),
            duration_secs: duration,
            channels,
        },
        slot_attachments,
    })
}

/// Parse from raw bytes: JSON text is parsed; binary `.skel` bytes
/// are rejected with [`SpineError::BinaryUnsupported`]. Spine binary
/// exports start with a varint/string header, not `{`, so a leading
/// non-`{` byte is the discriminator used here.
pub fn parse_spine_bytes(bytes: &[u8]) -> Result<SpineSkeleton, SpineError> {
    let trimmed: &[u8] = {
        let mut i = 0;
        while i < bytes.len() && (bytes[i] as char).is_whitespace() {
            i += 1;
        }
        &bytes[i..]
    };
    if trimmed.is_empty() || trimmed[0] != b'{' {
        return Err(SpineError::BinaryUnsupported);
    }
    let text = std::str::from_utf8(bytes).map_err(|e| SpineError::Json(e.to_string()))?;
    parse_spine_json(text)
}

/// Binary `.skel` entry point: always the honest v0.1 answer.
pub fn parse_skel_bytes(_bytes: &[u8]) -> Result<SpineSkeleton, SpineError> {
    Err(SpineError::BinaryUnsupported)
}

// ---------------------------------------------------------------------------
// Play-loop player
// ---------------------------------------------------------------------------

/// Headless per-tick player for one Spine skeleton: the play loop
/// calls [`step`](Self::step) once per tick and hands the returned
/// bone pose to the renderer (which turns it + slot attachments into
/// quads). Bone motion reuses the particles crate's
/// [`SkeletalAnimation`] — the same runtime that plays GLB clips —
/// so Spine and GLB animation agree frame for frame. IK / transform
/// constraints are still recorded-only (see the module docs); the
/// player samples bone channels only.
#[derive(Debug, Clone)]
pub struct SpinePlayer {
    skeleton_name: String,
    skin: Option<String>,
    animation: SkeletalAnimation,
    /// Slot -> attachment keyframes for the current clip.
    slot_attachments: Vec<SlotAttachmentKeyframe>,
    /// Slot -> default attachment, from the skeleton's slots.
    default_attachments: HashMap<String, String>,
}

impl SpinePlayer {
    /// Start playing `clip_name` from `skeleton`, looping. The
    /// skeleton's default skin is used unless [`set_skin`](Self::set_skin)
    /// is called.
    pub fn new(skeleton: &SpineSkeleton, clip_name: &str) -> Result<Self, SpineError> {
        Self::with_loop_mode(skeleton, clip_name, AnimLoop::Loop)
    }

    /// As [`new`](Self::new), with an explicit loop mode.
    pub fn with_loop_mode(
        skeleton: &SpineSkeleton,
        clip_name: &str,
        loop_mode: AnimLoop,
    ) -> Result<Self, SpineError> {
        let clip = find_clip(skeleton, clip_name)?;
        let default_attachments = skeleton
            .slots
            .iter()
            .filter_map(|slot| {
                slot.attachment
                    .clone()
                    .map(|attachment| (slot.name.clone(), attachment))
            })
            .collect();
        Ok(Self {
            skeleton_name: skeleton.name.clone(),
            skin: skeleton.default_skin.clone(),
            animation: SkeletalAnimation::new(clip.clip.clone(), loop_mode),
            slot_attachments: clip.slot_attachments.clone(),
            default_attachments,
        })
    }

    /// Switch to another clip of the same skeleton, restarting it
    /// from time 0 and keeping the current loop mode.
    pub fn play_clip(
        &mut self,
        skeleton: &SpineSkeleton,
        clip_name: &str,
    ) -> Result<(), SpineError> {
        let clip = find_clip(skeleton, clip_name)?;
        let loop_mode = self.animation.loop_mode;
        self.animation = SkeletalAnimation::new(clip.clip.clone(), loop_mode);
        self.slot_attachments = clip.slot_attachments.clone();
        Ok(())
    }

    /// Advance by `dt` seconds; returns the bone pose at the new
    /// time (one [`BonePose`] per animated bone).
    pub fn step(&mut self, dt: f32) -> Vec<BonePose> {
        self.animation.step(dt)
    }

    /// The pose at the current time, without advancing.
    pub fn pose(&self) -> Vec<BonePose> {
        self.animation.pose()
    }

    /// Current clip name.
    pub fn clip_name(&self) -> &str {
        &self.animation.clip.name
    }

    /// Playhead position in seconds.
    pub fn time_secs(&self) -> f32 {
        self.animation.time
    }

    /// True once a non-looping clip has finished.
    pub fn finished(&self) -> bool {
        self.animation.finished
    }

    /// Skeleton this player was built from.
    pub fn skeleton_name(&self) -> &str {
        &self.skeleton_name
    }

    /// Active skin name, if the skeleton named a default skin or
    /// [`set_skin`](Self::set_skin) was called.
    pub fn skin(&self) -> Option<&str> {
        self.skin.as_deref()
    }

    /// Switch skins (attachment sets are resolved by the renderer;
    /// this only records the choice).
    pub fn set_skin(&mut self, skin: impl Into<String>) {
        self.skin = Some(skin.into());
    }

    /// Current attachment for a slot: the latest slot-attachment
    /// keyframe at or before the playhead, else the slot's default
    /// attachment from the skeleton. `None` when the slot has
    /// neither.
    pub fn slot_attachment(&self, slot: &str) -> Option<&str> {
        let mut current: Option<&str> = None;
        for keyframe in &self.slot_attachments {
            if keyframe.slot == slot && keyframe.time_secs <= self.animation.time {
                current = Some(keyframe.attachment.as_str());
            }
        }
        current.or_else(|| self.default_attachments.get(slot).map(String::as_str))
    }
}

fn find_clip<'a>(
    skeleton: &'a SpineSkeleton,
    clip_name: &str,
) -> Result<&'a SpineClip, SpineError> {
    skeleton
        .clips
        .iter()
        .find(|clip| clip.clip.name == clip_name)
        .ok_or_else(|| SpineError::UnknownClip(clip_name.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Synthetic fixture (hand-written from the Spine JSON format,
    /// NOT an official Spine export — no Spine fixture exists in
    /// the VM). See tests/fixtures/hero-spine.json.
    fn fixture() -> &'static str {
        include_str!("../tests/fixtures/hero-spine.json")
    }

    #[test]
    fn fixture_parses_bones_hierarchy_and_animation() {
        let skel = parse_spine_json(fixture()).expect("fixture must parse");
        assert_eq!(skel.name, "hero");
        assert_eq!(skel.spine_version, "4.2");
        assert_eq!(skel.bones.len(), 3);
        assert_eq!(skel.bones[0].name, "root");
        assert_eq!(skel.bones[1].parent.as_deref(), Some("root"));
        assert_eq!(skel.bones[2].parent.as_deref(), Some("torso"));
        assert_eq!(skel.slots.len(), 2);
        assert_eq!(skel.slots[0].bone, "torso");
        assert_eq!(skel.skins.len(), 1);
        assert!(skel.skins[0].attachments["body-slot"].contains(&"body".to_string()));
        assert_eq!(skel.clips.len(), 1);
        let clip = &skel.clips[0];
        assert_eq!(clip.clip.name, "walk");
        assert!((clip.clip.duration_secs - 1.0).abs() < 1e-6);
        // walk animates torso translate + leg rotate; missing properties
        // on both bones are supplied by their setup-pose channels.
        assert_eq!(clip.clip.channels.len(), 6);
        assert!(clip
            .clip
            .channels
            .iter()
            .any(|c| c.node == "torso" && c.property == ChannelProperty::Translation));
        assert!(clip
            .clip
            .channels
            .iter()
            .any(|c| c.node == "leg" && c.property == ChannelProperty::Rotation));
        assert_eq!(clip.slot_attachments.len(), 1);
        assert_eq!(clip.slot_attachments[0].attachment, "body");
    }

    #[test]
    fn bone_world_transforms_compose() {
        let skel = parse_spine_json(fixture()).expect("fixture must parse");
        let world = skel.world_transforms();
        // root at (10, 20), no rotation.
        let root = &world["root"];
        assert!((root.x - 10.0).abs() < 1e-6 && (root.y - 20.0).abs() < 1e-6);
        // torso: local (0, 30) under root rotated 0 -> world (10, 50),
        // rotation 30 inherited.
        let torso = &world["torso"];
        assert!((torso.x - 10.0).abs() < 1e-4, "torso x {}", torso.x);
        assert!((torso.y - 50.0).abs() < 1e-4, "torso y {}", torso.y);
        assert!((torso.rotation - 30.0).abs() < 1e-4);
        // leg: local (5, -40) under torso rotated 30 deg:
        // offset rotated: x' = 5*cos30 - (-40)*sin30 = 4.33 + 20 = 24.33
        //                 y' = 5*sin30 + (-40)*cos30 = 2.5 - 34.64 = -32.14
        // world = (10 + 24.33, 50 - 32.14) = (34.33, 17.86), rotation 30 + -10 = 20.
        let leg = &world["leg"];
        assert!((leg.x - 34.3301).abs() < 1e-3, "leg x {}", leg.x);
        assert!((leg.y - 17.8589).abs() < 1e-3, "leg y {}", leg.y);
        assert!(
            (leg.rotation - 20.0).abs() < 1e-4,
            "leg rot {}",
            leg.rotation
        );
    }

    #[test]
    fn malformed_json_returns_clean_error() {
        assert!(matches!(
            parse_spine_json("{not json"),
            Err(SpineError::Json(_))
        ));
        assert!(matches!(
            parse_spine_json("{}"),
            Err(SpineError::MissingField(_))
        ));
        assert!(matches!(
            parse_spine_json(r#"{"bones":[]}"#),
            Err(SpineError::MissingField(_))
        ));
    }

    #[test]
    fn rejects_numbers_that_overflow_f32_runtime_values() {
        let oversized_bone = r#"{"bones":[{"name":"root","x":1e100}]}"#;
        assert!(matches!(
            parse_spine_json(oversized_bone),
            Err(SpineError::NumericOutOfRange)
        ));

        let oversized_keyframe = r#"{"bones":[{"name":"root"}],"animations":{"move":{"bones":{"root":{"translate":[{"time":1e100,"x":0,"y":0}]}}}}}"#;
        assert!(matches!(
            parse_spine_json(oversized_keyframe),
            Err(SpineError::NumericOutOfRange)
        ));
    }

    #[test]
    fn rejects_finite_numbers_that_overflow_derived_values() {
        let overflowing_animation = r#"{
            "bones":[{"name":"root","x":3e38}],
            "animations":{"move":{"bones":{"root":{"translate":[{"time":0,"x":3e38,"y":0}]}}}}
        }"#;
        assert!(matches!(
            parse_spine_json(overflowing_animation),
            Err(SpineError::NumericOutOfRange)
        ));

        let overflowing_world_transform = r#"{
            "bones":[
                {"name":"root","scaleX":3e38},
                {"name":"child","parent":"root","scaleX":2}
            ]
        }"#;
        assert!(matches!(
            parse_spine_json(overflowing_world_transform),
            Err(SpineError::NumericOutOfRange)
        ));
    }

    #[test]
    fn unknown_parent_and_unknown_bone_are_clean_errors() {
        let bad_parent = r#"{"bones":[{"name":"a","parent":"ghost"}]}"#;
        assert!(matches!(
            parse_spine_json(bad_parent),
            Err(SpineError::UnknownParent(_, _))
        ));
        let bad_anim = r#"{"bones":[{"name":"a"}],"animations":{"idle":{"bones":{"ghost":{"rotate":[{"time":0,"angle":0}]}}}}}"#;
        assert!(matches!(
            parse_spine_json(bad_anim),
            Err(SpineError::UnknownBone(_))
        ));
    }

    #[test]
    fn binary_skel_is_rejected_honestly() {
        assert!(matches!(
            parse_skel_bytes(&[0x01, 0x02, 0x03]),
            Err(SpineError::BinaryUnsupported)
        ));
        assert!(matches!(
            parse_spine_bytes(b"\x00spine"),
            Err(SpineError::BinaryUnsupported)
        ));
        // But JSON bytes still parse through the bytes entry point.
        assert!(parse_spine_bytes(fixture().as_bytes()).is_ok());
    }

    #[test]
    fn clip_plays_through_particles_runtime() {
        let skel = parse_spine_json(fixture()).expect("fixture must parse");
        let clip = skel.clips[0].clip.clone();
        let mut anim = particles::SkeletalAnimation::new(clip, particles::AnimLoop::Once);
        let pose = anim.step(0.5);
        // torso setup y=30 plus translate 0 -> 6: midpoint y=33.
        let torso = pose.iter().find(|p| p.node == "torso").expect("torso pose");
        assert!(
            (torso.translation[1] - 33.0).abs() < 1e-6,
            "torso y {}",
            torso.translation[1]
        );
        // leg setup rotation -10 plus midpoint offset 20 = 10 deg about Z.
        let leg = pose.iter().find(|p| p.node == "leg").expect("leg pose");
        let expected = (10f32.to_radians() / 2.0).sin();
        assert!(
            (leg.rotation[2] - expected).abs() < 1e-5,
            "leg quat z {}",
            leg.rotation[2]
        );
    }

    #[test]
    fn rotation_timeline_adds_setup_rotation_to_offsets() {
        let skel = parse_spine_json(r#"{"bones":[{"name":"a","rotation":30}],"animations":{"turn":{"bones":{"a":{"rotate":[{"time":0,"angle":0},{"time":1,"angle":15}]}}}}}"#).unwrap();
        let clip = skel.clips[0].clip.clone();
        let mut anim = particles::SkeletalAnimation::new(clip, particles::AnimLoop::Once);
        let pose0 = anim.step(0.0);
        let pose1 = anim.step(1.0);
        let q0 = pose0.iter().find(|p| p.node == "a").unwrap().rotation;
        let q1 = pose1.iter().find(|p| p.node == "a").unwrap().rotation;
        assert!((q0[2] - (30f32.to_radians() / 2.0).sin()).abs() < 1e-5);
        assert!((q1[2] - (45f32.to_radians() / 2.0).sin()).abs() < 1e-5);
    }

    #[test]
    fn rotation_only_timeline_preserves_setup_translation_and_scale() {
        let skel = parse_spine_json(r#"{"bones":[{"name":"a","x":4,"y":-3,"rotation":30,"scaleX":2,"scaleY":3}],"animations":{"turn":{"bones":{"a":{"rotate":[{"time":0,"angle":0},{"time":1,"angle":15}]}}}}}"#).unwrap();
        let clip = skel.clips[0].clip.clone();
        let mut anim = particles::SkeletalAnimation::new(clip, particles::AnimLoop::Once);
        let pose = anim.step(1.0);
        let bone = pose.iter().find(|bone| bone.node == "a").unwrap();
        assert_eq!(bone.translation, [4.0, -3.0, 0.0]);
        assert_eq!(bone.scale, [2.0, 3.0, 1.0]);
        assert!((bone.rotation[2] - (45f32.to_radians() / 2.0).sin()).abs() < 1e-5);
    }

    #[test]
    fn skeleton_serde_round_trip() {
        let skel = parse_spine_json(fixture()).expect("fixture must parse");
        let json = serde_json::to_string(&skel).unwrap();
        let back: SpineSkeleton = serde_json::from_str(&json).unwrap();
        assert_eq!(skel, back);
    }

    #[test]
    fn shear_timeline_is_skipped_not_silent() {
        let json = r#"{"bones":[{"name":"a"}],"animations":{"idle":{"bones":{"a":{"shear":[{"time":0,"x":1}]}}}}}"#;
        let skel = parse_spine_json(json).expect("parse must succeed");
        assert_eq!(skel.skipped_timelines.len(), 1);
        assert_eq!(skel.skipped_timelines[0].2, "shear");
        assert_eq!(skel.clips[0].clip.channels.len(), 0);
    }
    #[test]
    fn translate_timeline_adds_setup_bone_translation() {
        let skel = parse_spine_json(r#"{"bones":[{"name":"a","x":4,"y":-3}],"animations":{"move":{"bones":{"a":{"translate":[{"time":0,"x":0,"y":0},{"time":1,"x":2,"y":6}]}}}}}"#).unwrap();
        let clip = skel.clips[0].clip.clone();
        let mut anim = particles::SkeletalAnimation::new(clip, particles::AnimLoop::Once);
        let pose = anim.step(0.5);
        let bone = pose.iter().find(|p| p.node == "a").unwrap();
        assert!((bone.translation[0] - 5.0).abs() < 1e-6);
        assert!((bone.translation[1] - 0.0).abs() < 1e-6);
    }

    #[test]
    fn scale_timeline_preserves_setup_scale_for_omitted_axis() {
        let skel = parse_spine_json(r#"{"bones":[{"name":"a","scaleX":2,"scaleY":3}],"animations":{"scale":{"bones":{"a":{"scale":[{"time":0,"x":1.5}]}}}}}"#).unwrap();
        let clip = skel.clips[0].clip.clone();
        let mut anim = particles::SkeletalAnimation::new(clip, particles::AnimLoop::Once);
        let pose = anim.step(0.0);
        let bone = pose.iter().find(|p| p.node == "a").unwrap();
        assert!((bone.scale[0] - 3.0).abs() < 1e-6);
        assert!((bone.scale[1] - 3.0).abs() < 1e-6);
        assert!((bone.scale[2] - 1.0).abs() < 1e-6);
    }
}

#[cfg(test)]
mod audit_regressions {
    use super::*;

    #[test]
    fn rejects_self_parenting_bone_hierarchy() {
        let json = r#"{
            "skeleton": {"spine": "4.0"},
            "bones": [{"name": "root", "parent": "root"}]
        }"#;
        assert!(parse_spine_json(json).is_err());
    }

    #[test]
    fn legacy_skins_select_only_the_named_default() {
        let with_default =
            parse_spine_json(r#"{"bones":[{"name":"root"}],"skins":{"alt":{},"default":{}}}"#)
                .unwrap();
        assert_eq!(with_default.default_skin.as_deref(), Some("default"));
        let without_default =
            parse_spine_json(r#"{"bones":[{"name":"root"}],"skins":{"alt":{},"other":{}}}"#)
                .unwrap();
        assert_eq!(without_default.default_skin, None);
    }

    #[test]
    fn array_skins_select_named_default_not_first_entry() {
        let skel = parse_spine_json(
            r#"{"bones":[{"name":"root"}],"skins":[{"name":"alt"},{"name":"default"}]}"#,
        )
        .unwrap();
        assert_eq!(skel.default_skin.as_deref(), Some("default"));
    }

    #[test]
    fn imports_step_and_bezier_curves_in_transform_keyframes() {
        let json = r#"{"bones":[{"name":"root"}],"animations":{"move":{"bones":{"root":{
            "translate":[{"time":0,"x":0,"y":0,"curve":"stepped"},{"time":1,"x":1,"y":1}],
            "rotate":[{"time":0,"angle":0,"curve":[0.1,0.2,0.8,0.9]},{"time":1,"angle":10}],
            "scale":[{"time":0,"x":1,"y":1,"curve":null},{"time":1,"x":2,"y":2}]
        }}}}}"#;
        let skel = parse_spine_json(json).unwrap();
        let channels = &skel.clips[0].clip.channels;
        let translation = channels
            .iter()
            .find(|c| c.property == ChannelProperty::Translation)
            .unwrap();
        assert_eq!(
            translation.keyframes[0].interpolation,
            SegmentInterpolation::Stepped
        );
        assert_eq!(
            translation.keyframes[1].interpolation,
            SegmentInterpolation::Linear
        );
        let rotation = channels
            .iter()
            .find(|c| c.property == ChannelProperty::Rotation)
            .unwrap();
        assert_eq!(
            rotation.keyframes[0].interpolation,
            SegmentInterpolation::Bezier([0.1, 0.2, 0.8, 0.9])
        );
        assert_eq!(
            rotation.keyframes[1].interpolation,
            SegmentInterpolation::Linear
        );
        let scale = channels
            .iter()
            .find(|c| c.property == ChannelProperty::Scale)
            .unwrap();
        assert_eq!(
            scale.keyframes[0].interpolation,
            SegmentInterpolation::Linear
        );
    }

    #[test]
    fn rejects_invalid_curve_values() {
        for curve in [r#""smooth""#, "[1,2,3]", r#"[1,2,3,"x"]"#] {
            let json = format!(
                r#"{{"bones":[{{"name":"root"}}],"animations":{{"a":{{"bones":{{"root":{{"translate":[{{"time":0,"curve":{curve}}}]}}}}}}}}}}"#
            );
            assert!(matches!(
                parse_spine_json(&json),
                Err(SpineError::InvalidCurve(_))
            ));
        }
    }

    #[test]
    fn rejects_present_non_numeric_fields_but_keeps_omitted_field_defaults() {
        for value in [r#""bad""#, "true", "null", "[]", "{}"] {
            let bone = format!(r#"{{"bones":[{{"name":"root","scaleX":{value}}}]}}"#);
            assert!(
                parse_spine_json(&bone).is_err(),
                "non-numeric bone scale should fail: {value}"
            );

            let keyframe = format!(
                r#"{{"bones":[{{"name":"root"}}],"animations":{{"move":{{"bones":{{"root":{{"translate":[{{"time":{value},"x":0,"y":0}}]}}}}}}}}}}"#
            );
            assert!(
                parse_spine_json(&keyframe).is_err(),
                "non-numeric keyframe time should fail: {value}"
            );
        }

        let omitted = parse_spine_json(r#"{"bones":[{"name":"root"}]}"#).unwrap();
        assert_eq!(omitted.bones[0].scale_x, 1.0);
        assert_eq!(omitted.bones[0].length, 0.0);
    }

    #[test]
    fn duplicate_bone_names_are_not_silently_collapsed() {
        let json = r#"{"bones":[{"name":"root","x":1},{"name":"root","x":2}] }"#;
        assert!(
            matches!(parse_spine_json(json), Err(SpineError::DuplicateBone(name)) if name == "root")
        );
    }
}

#[cfg(test)]
mod player_tests {
    use super::*;
    use particles::AnimLoop;

    fn skeleton() -> SpineSkeleton {
        parse_spine_json(include_str!("../tests/fixtures/hero-spine.json")).unwrap()
    }

    #[test]
    fn player_steps_and_samples_pose() {
        let skel = skeleton();
        let mut player = SpinePlayer::new(&skel, "walk").unwrap();
        assert_eq!(player.clip_name(), "walk");
        assert_eq!(player.skeleton_name(), "hero");
        assert!((player.time_secs() - 0.0).abs() < 1e-6);
        // Half the 1 s clip: torso has moved, leg has rotated.
        let pose = player.step(0.5);
        assert!((player.time_secs() - 0.5).abs() < 1e-6);
        assert_eq!(pose.len(), 2);
        let torso = pose.iter().find(|p| p.node == "torso").unwrap();
        assert!(
            torso.translation[0] != 0.0 || torso.translation[1] != 0.0,
            "torso must have moved by t=0.5: {torso:?}"
        );
        // Looping: a full extra second wraps back to the same time.
        let pose_after_loop = player.step(1.0);
        assert!((player.time_secs() - 0.5).abs() < 1e-4);
        assert_eq!(pose_after_loop.len(), 2);
    }

    #[test]
    fn player_rejects_unknown_clip() {
        let skel = skeleton();
        assert!(matches!(
            SpinePlayer::new(&skel, "nope"),
            Err(SpineError::UnknownClip(name)) if name == "nope"
        ));
    }

    #[test]
    fn slot_attachment_follows_keyframes_then_default() {
        let skel = skeleton();
        let player = SpinePlayer::new(&skel, "walk").unwrap();
        // The fixture's walk clip keys "body" onto a slot at t=0;
        // before any step the playhead is at 0, so it already applies.
        assert_eq!(player.slot_attachment("body-slot"), Some("body"));
        assert_eq!(player.slot_attachment("no-such-slot"), None);
    }

    #[test]
    fn non_looping_player_finishes() {
        let skel = skeleton();
        let mut player = SpinePlayer::with_loop_mode(&skel, "walk", AnimLoop::Once).unwrap();
        player.step(2.0);
        assert!(player.finished());
        assert!((player.time_secs() - 1.0).abs() < 1e-6);
    }
}
