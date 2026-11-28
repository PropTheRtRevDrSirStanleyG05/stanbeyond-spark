# video — in-game video playback (cutscenes as video files)

## ⚠️ v0.1 scope — read this first

**This crate does NOT bundle a video decoder, and video playback
does NOT work end-to-end in v0.1.** The v0.1 deliverable is:

- `VideoAsset` — a video file reference (path, format, loop,
  volume) as serde data in the project JSON.
- `VideoPlayer` — a playback state machine (stopped / playing /
  paused / finished) with position advancing on `dt`, loop wrap,
  seek, and volume. Headless-testable, no GPU.
- `VideoDecoder` — the trait a real decoder must implement
  (`open`, `next_frame` → RGBA bytes + timestamp, `seek`, `close`),
  plus `MockDecoder`, a scripted mock that yields frames in order
  so the player + timeline editor can be built and tested today.

Do **not** claim video playback works end-to-end until a real
decoder is integrated AND tested with a real video file.

## Real-backend plan (documented, not built)

Candidates, most permissive licence first:

1. A pure-Rust permissively-licensed decoder (MIT/Apache) for one
   standardised container/codec (e.g. WebM + VP9 via a Rust port,
   or AV1 via `rav1d` — Apache-2.0 — behind a C FFI the packaging
   layer builds per platform).
2. Platform decoders via the packaging layer: Android MediaCodec,
   Windows Media Foundation, Linux GStreamer / FFmpeg. **Licence
   warning:** FFmpeg is LGPL/GPL depending on build flags — only
   an LGPL build with dynamic linking is acceptable under the
   most-permissive rule; a GPL FFmpeg build is NOT allowed in a
   shipped build.
3. Transcode-on-import: the editor converts the user's video to
   the engine's one supported format at import time, so the
   runtime decoder only ever sees that format.

Whichever lands, it implements `VideoDecoder` and the player,
timeline editor, and cutscene system need no changes.

## Editor / renderer seam

- Cutscene/timeline editor (round-3B item 23, `crates/timeline`):
  a video clip row binds to `VideoAsset`; its play/pause/loop/
  volume controls bind to `VideoPlayer`; its preview uses
  `VideoDecoder::next_frame` RGBA frames (today: `MockDecoder`).
- Renderer (not this crate): draws the latest
  `VideoFrame::rgba` bytes as a fullscreen quad / texture and
  calls `VideoPlayer::step(dt)` each frame.
- `VideoError::DecoderUnavailable` is the error a "play" request
  returns until a real decoder exists; the editor should surface
  that message, not pretend playback started.

## Tests (8, all in `src/lib.rs`)

State-machine transitions (incl. paused-stop no-op, Finished →
play restarts); position advances with `dt` and holds while
paused; non-looping player finishes at duration and holds;
loop wraps keeping the overflow (10.5s on a 10s loop → 0.5s);
seek clamps and un-finishes; mock decoder yields frames in order
(0.0–0.4s), seeks to the first frame ≥ target, errors when not
open; missing file = `FileNotFound`, `.avi` = `UnsupportedFormat`;
volume clamps 0–1 and asset serde round-trips.
