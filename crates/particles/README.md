# particles — Particle + Animation Editors (item 5)

Working models + headless runtimes behind the particle / tween / sprite /
skeletal editor panels. Dropdown/checkbox style, **no node graph**.
Pure Rust, no GPU/audio deps, deterministic (fixed-seed xorshift RNG).

## What is real

- **Emitter** (`particle.rs`): `EmitterParams` (shape / rate / lifetime /
  speed / direction / spread / gravity / size / colour start→end /
  extent / looping / burst) + `Emitter::step(dt)` spawning, integrating
  and culling. Spawn counts are exact (fractional rates accumulate);
  positions respect the chosen shape; one-shot bursts stop.
- **Tween** (`tween.rs`): `TweenProperty` × `Easing` (12 curves) ×
  `LoopMode` (Once/Loop/PingPong). `value_at(t)` is pure; `step(dt)`
  advances, wraps, reverses, and holds at `to` when finished.
- **Sprite animation** (`sprite.rs`): ordered frame ids at `fps`,
  Loop/Once, pause/play/restart, headless `step(dt)`.
- **Skeletal animation** (`skeletal.rs`): `SkeletalClip` (name, duration,
  per-node `Channel`s with `Keyframe`s), linear sampling for
  translation/scale, quaternion **slerp** for rotation, `pose()` per
  bone, Loop/Once playback. `load_gltf_skeleton(bytes)` reads real GLB
  animation clips via the `gltf` crate (same parser the importers crate
  uses) — proven by a synthetic animated GLB built in the test.

## Honest gap — skeletal clips vs the importers crate

The importers crate's `ImportedModel` carries **mesh data only**
(counts, node names, materials, `MeshInfo`) — it exposes **no**
animation data. `clips_from_imported_model(&model)` therefore returns
an empty `Vec` by design (pinned by test). The editor must call
`load_gltf_skeleton(glb_bytes)` on the source GLB to populate the clip
dropdown. If importers later exposes animations, re-point that path.

Measured fixture fact: `goblin.glb` has **0 animations, 0 skins, 66
named nodes** (`Torso`, `Left_Thigh`, `Right_Knee`, …) — a rig-shaped
hierarchy with no baked clips. The loader test pins exactly that.

Caveats: STEP/CUBICSPLINE interpolation is read as raw keyframes and
sampled linearly (not preserved); morph-target-weight channels are
skipped. No skinning/joint-matrix evaluation yet — `pose()` returns
per-bone local transforms; the renderer must compose them.

## Editor-UI seam (what the inspector binds to)

| Panel control | Type in this crate |
|---|---|
| Emitter shape dropdown | `EmitterShape::{Point, Circle, Sphere, Box, Cone}` |
| Emitter numeric fields | `EmitterParams` fields (`rate_per_sec`, `lifetime_secs`, `speed`, `spread_degrees`, `gravity`, `size`, `extent`, `max_particles`, `burst_count`) |
| Emitter looping checkbox | `EmitterParams::looping` |
| Colour pickers | `EmitterParams::color_start` / `color_end` (`[f32;4]` RGBA 0–1) |
| Tween property dropdown | `TweenProperty` (incl. `Custom(String)`) |
| Tween easing dropdown | `Easing` (12 variants) |
| Tween loop dropdown | `LoopMode::{Once, Loop, PingPong}` |
| Tween numeric fields | `Tween::{from, to, duration_secs}`; runtime: `Tween::step(dt) -> f32`, `Tween::value()` |
| Sprite frame list | `SpriteAnimation::frames: Vec<String>` (frame ids, in order) |
| Sprite fps field | `SpriteAnimation::fps`; loop dropdown `SpriteLoop::{Loop, Once}` |
| Skeletal clip dropdown | `SkeletalClip::name`; bones list `SkeletalClip::bones()` |
| Skeletal playback | `SkeletalAnimation::{step(dt) -> Vec<BonePose>, pose(), playing}`; loop dropdown `AnimLoop::{Loop, Once}` |
| Loading a GLB's clips | `load_gltf_skeleton(bytes) -> Result<GltfSkeleton, SkeletalError>` (`GltfSkeleton::{clips, node_names}`) |

All params structs are serde JSON — they go straight into the project
file; the editor never needs its own copy of the data.

## Tests

`cargo test -p particles` — 31 tests (particle 10, tween 6, sprite 6,
skeletal 9), all headless.
