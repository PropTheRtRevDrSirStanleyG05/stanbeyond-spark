# spine — Spine 2D skeletal animation import

Parses a **Spine JSON export** (the text export from Spine, the 2D
skeletal animation tool) into the engine's skeletal-animation data
model — the `particles` crate's `SkeletalClip` / `Channel` /
`Keyframe` types — so a Spine clip plays through exactly the same
runtime (`particles::SkeletalAnimation`) as a GLB clip and appears
in the same animation-editor dropdown.

## What is parsed

- `skeleton` (name, Spine version — recorded, not enforced)
- `bones` (name, parent, x, y, rotation, scaleX, scaleY, length)
- `slots` (name, bone, attachment)
- `skins` (skin name → slot → attachment names; attachment payloads
  are NOT parsed — the renderer resolves them later)
- `animations`: per-bone `rotate` / `translate` / `scale` timelines
  become `Channel`s (rotate → Rotation quaternion about Z,
  translate → Translation `[x, y, 0, 0]`, scale → Scale
  `[sx, sy, 1, 0]`). Slot `attachment` keyframes are recorded on
  `SpineClip::slot_attachments`; slot `color` and bone `shear`
  timelines are skipped and **counted** in
  `SpineSkeleton::skipped_timelines`, not silently dropped.

## Honest limits (v0.1)

- **Binary `.skel` exports are NOT supported.** `parse_skel_bytes`
  returns `SpineError::BinaryUnsupported`. Export JSON from Spine.
- No IK / transform constraints, paths, or meshes are evaluated;
  IK constraint names are recorded for the editor to display.
- Bone transforms are 2D (x, y, rotation about Z, scale); a Spine
  skeleton is placed in the engine's 2D plane (z = 0).

## Fixture

`tests/fixtures/hero-spine.json` is a **synthetic fixture,
hand-written from the Spine JSON format** — NOT an official Spine
export (no Spine fixture exists in the VM). It has 3 bones
(root → torso → leg), 2 slots, 1 skin, and a 1-second `walk`
animation (torso translate + leg rotate).

## Editor seam

- Clip dropdown ← `SpineSkeleton::clips[*].clip.name`; bone list ←
  `bones[*].name`; hierarchy ← `Bone::parent`.
- Rest-pose world transforms for the viewport gizmo ←
  `SpineSkeleton::world_transforms()` (parent rotation/scale compose
  onto child offsets, Spine-style).
- The renderer (not this crate) turns a sampled
  `particles::SkeletalAnimation` pose + slot attachments into quads.
- Animation editor (round-1 item 5 worker): call
  `parse_spine_json` / `parse_spine_bytes` on the imported file and
  feed the resulting clips into the same clip list as GLB clips.

## Tests (8, all in `src/lib.rs`)

Fixture parses (bones, hierarchy, animation, skins); bone world
transforms compose to expected positions (leg at (34.33, 17.86),
rotation 20°); malformed JSON / missing bones / unknown parent /
unknown bone return clean errors; binary `.skel` rejected honestly;
clip plays through the particles runtime (torso midpoint (0, 3),
leg midpoint 20°); serde round-trip; `shear` timeline skipped,
not silent.
