# timeline — Cutscene / Timeline Editor (Round 3, item 23)

Model + headless playback engine for cutscenes. The editor presents a
timeline as dropdown-friendly rows; this crate is the model and the
player only. It knows nothing about GPUI, wgpu, or the renderer.

## Model (all dropdown-friendly)

- `TrackKind` — `Camera | Dialogue | Fade | Music | Object` (one dropdown).
- `Track { id, name, kind }` — one row in the timeline panel.
- `Clip { id, track_id, start, duration, params }` — a clip on a track.
- `ClipParams` (serde-tagged enum, every field a plain value):
  - `Camera { x, y, zoom }` — move the camera to (x, y) at this zoom.
  - `Dialogue { speaker, line }` — show a line of dialogue.
  - `Fade { from_alpha, to_alpha }` — fade the screen (0.0 clear → 1.0 black).
  - `Music { cue, volume }` — start a music cue.
  - `Object { object_id, action }` — trigger a named action on an object.
- `Timeline { name, tracks, clips }` + `Timeline::validate()` (duplicate
  ids, unknown track, kind mismatch, bad ranges) and serde round-trips
  (`to_json` / `from_json`, validation enforced on load).

## Playback

- `Timeline::state_at(t) -> TimelineState` — one winning `TrackOutput` for
  each active track, in `Timeline::tracks` order. Each output includes its
  `track_id` and a `TrackOutputState` (camera target, dialogue line, fade
  alpha, music cue, or object action). Multiple active tracks of the same
  kind remain separate in `TimelineState::outputs`.
- `Timeline::active_clips(t)` / `Timeline::winning_clip(track_id, t)` —
  scrub preview.
- `Player` — `play() / pause() / seek(t) / advance(&timeline, dt) ->
  Vec<PlaybackEvent>`. Events are plain data: `ClipStarted`, `ClipEnded`,
  `CameraTarget`, `DialogueLine`, `FadeAlpha`, `MusicCue`, `ObjectAction`,
  `Finished`. Output events include `track_id`; one-shot events (dialogue /
  music / object) fire once per activation, while camera and fade events
  are emitted every step for each active track.

## Overlap rule (deterministic)

Clips on different tracks are independent. Clips on the **same** track
that overlap resolve to one winner: latest `start` wins; ties break by
later position in `Timeline::clips`. Scrubbing to the same time always
yields the same state.

## UI seam (for the editor / shell worker)

- Timeline panel: one row per `Track`, one block per `Clip`; track kind
  is a `TrackKind` dropdown, clip params are the `ClipParams` fields.
- Playback loop: call `player.advance(&timeline, dt)` once per frame and
  route each event using its `track_id` — `CameraTarget` → `camera` crate
  (`zoom_target` / follow target), `DialogueLine` → dialogue UI,
  `FadeAlpha` → fullscreen fade overlay, `MusicCue` → `sfx` / audio,
  `ObjectAction` → scripting event or object animation.
- Scrubber: `player.seek(t)` then `timeline.state_at(t)` for the preview
  frame (all per-track outputs); `active_clips(t)` to highlight active blocks.
- Persistence: `Timeline::to_json` / `from_json` — store the JSON in the
  project file (GDevelop-JSON-compatible project owns the field name).

## Tests

`cargo test -p timeline` — 3-track timeline plays in order (start edges
`cam1, dlg1, mus1`, dialogue before music, `Finished` at the end);
overlapping clips resolve deterministically (later start wins, same-start
tie goes to the later clip); scrubbing yields the right active clips at
0.5 / 3.0 / 5.0 / 6.5 s and re-fires a cue after seeking back; fade
interpolates 0.0 → 0.5 → 0.75; music cue fires exactly once per
activation; paused player advances nothing; serde round-trip;
validation rejects unknown track / duplicate clip / kind mismatch /
non-positive duration.

## Gaps / honest limits

- Camera clips carry a static target, not a path — no keyframed camera
  moves within one clip (use consecutive clips for multi-point moves).
- No clip easing curves yet (fade is linear; camera moves are the
  renderer's smoothing, not the timeline's).
- `Player` has no variable speed / reverse playback; `seek` + `advance`
  only move forward.
- Music cues are "start this cue" events — looping, crossfades, and
  stopping a cue on clip end are the audio system's job, not this crate's.
