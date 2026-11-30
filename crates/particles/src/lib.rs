//! STANBEYOND Spark — particles crate (launch-competitiveness item 5)
//!
//! Particle + animation editors, dropdown/checkbox style, NO node graph.
//! This crate is the working model + headless runtime behind the editor
//! panels; the editor (GPUI desktop / wgpu Android) binds its inspector
//! dropdowns and checkboxes to the enums/structs here — see README.md
//! for the exact seam table.
//!
//! Contents:
//! - [`particle`]: emitter model (`EmitterParams`, `Emitter`) with a
//!   deterministic headless `step(dt)`.
//! - [`tween`]: tween model (`Tween`, `Easing`, `LoopMode`) with a pure
//!   `value_at` and a headless `step(dt)`.
//! - [`sprite`]: sprite-animation model (`SpriteAnimation`, frame advance
//!   at `fps`).
//! - [`skeletal`]: skeletal-animation model for GLBs (`SkeletalClip`,
//!   `SkeletalAnimation`, keyframe sampling incl. quaternion slerp) plus
//!   a real GLB animation loader (`load_gltf_skeleton`) built on the
//!   `gltf` crate — the same parser the importers crate uses.
//!
//! Everything is pure Rust, no audio/GPU deps, fully deterministic
//! (xorshift PRNG, no wall clock, no `rand` crate), and every model
//! round-trips through serde JSON for the project file.

pub mod particle;
pub mod skeletal;
pub mod sprite;
pub mod tween;

pub use particle::{Emitter, EmitterParams, EmitterShape, Particle};
pub use skeletal::{
    clips_from_imported_model, load_gltf_skeleton, AnimLoop, BonePose, Channel, ChannelProperty,
    GltfSkeleton, Keyframe, SegmentInterpolation, SkeletalAnimation, SkeletalClip, SkeletalError,
};
pub use sprite::{SpriteAnimation, SpriteLoop};
pub use tween::{Easing, LoopMode, Tween, TweenProperty};
