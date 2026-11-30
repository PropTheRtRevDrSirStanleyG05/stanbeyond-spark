# video — in-game video playback

## Native decoder status

The crate includes `FfmpegCliDecoder` for native targets. It uses `ffprobe` to inspect a file and a system-installed `ffmpeg` executable to stream decoded RGBA frames with presentation timestamps. It supports seeking by restarting decode and scanning forward to the first frame at or after the requested time; this is correct but can be slow for long clips.

`FfmpegCliDecoder::new()` looks for `ffmpeg` and `ffprobe` on `PATH`; `with_binaries` accepts explicit executable paths. The backend does **not** bundle or link FFmpeg. If a product distribution later includes FFmpeg, its build and dynamic-linking arrangement must satisfy the project's licence requirements; do not ship a GPL build.

Native frame playback has a synchronous `VideoPlaybackSession` and a renderer path that uploads a decoded frame and draws it fullscreen. A generated-MP4 test exercises decode → playback session → GPU pixels. The editor's desktop GPUI shell now exposes open/play/pause/stop/seek controls and displays the controller's latest PTS-selected frame using the system FFmpeg decoder. Decode remains synchronous and can block the editor; audio, timeline-row binding, and Android MediaCodec/browser decoding remain platform work. The native FFmpeg decoder is available only on non-WASM targets.

The GPUI controls and frame-display code are implemented, but this shell integration is not yet compiler-verified: the focused GPUI test and feature check stopped during dependency linking before editor diagnostics while workspace disk space was exhausted. See the editor README for the retry commands.

## Model and APIs

- `VideoAsset` stores a project-relative path, container family, optional duration, loop setting, and volume.
- `VideoPlayer` tracks stopped/playing/paused/finished state, time, looping, seeking, and volume. It stays independent of the decoder and GPU.
- `VideoPlaybackSession<D>` owns a player and decoder, advances with host `dt`, and keeps the latest decoded frame at or before the playhead. Loop wraps and backward seeks restart decode from the beginning, so long clips can seek slowly.
- `VideoDecoder` is the common backend interface: `open`, `next_frame`, `seek`, `close`, `duration_secs`, and `is_open`.
- `VideoFrame` contains tightly packed RGBA bytes, dimensions, and a presentation timestamp. `is_well_formed()` checks that the byte count matches the dimensions.
- `MockDecoder` supplies scripted frames for tests and editor workflows that do not need a real codec.
- `FfmpegCliDecoder` is the optional native implementation. It validates frame dimensions and caps one decoded frame at 256 MiB before allocating.

Unsupported extensions are rejected by `VideoAsset::new`. A missing file returns `FileNotFound`; missing system tools return `DecoderUnavailable`; probe and decode failures return `Decoder` with diagnostics. Supported formats/codecs depend on the installed FFmpeg build.

## Editor and renderer seam

A cutscene/timeline clip binds to `VideoAsset`; the editor crate provides `VideoPreviewController<D>` to own and drive `VideoPlaybackSession` through open/play/pause/stop/seek/advance, and exposes the latest PTS-selected frame to a host. Native hosts can construct it with the system `FfmpegCliDecoder`; tests use `MockDecoder`. The GPUI shell's native preview panel provides transport controls and renders the current frame. The renderer also accepts frames through `Renderer::render_to_image_with_video` or `Renderer::render_presented_with_video` and draws them fullscreen over the scene and UI rects. Timeline rows are not wired to the controller. Decode is synchronous; audio and Android/Web decoder integration remain outstanding.

## Tests

`CARGO_BUILD_JOBS=1 cargo test -p video` covers the model, mock decoder, timestamp-synchronized session, and native FFmpeg backend. The decoder tests generate a small MP4 through system FFmpeg and verify RGBA pixels, timestamps, duration, end-of-stream behavior, seeking, and close. The renderer test separately generates a red/blue MP4 and verifies both timestamped frames reach headless GPU output. FFmpeg-dependent tests skip when either executable is unavailable; mock tests remain local and codec-independent.
