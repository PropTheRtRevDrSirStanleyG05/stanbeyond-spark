# Vendored FidelityFX SDK — FSR 3 (frame generation + upscaler)

Vendored 2026-12-05 by the Spark frame-generation worker (W-FSR), per
Stanley's explicit direction (2026-12-04). LOCAL ONLY — do not push,
publish, or re-license.

## Source

- Repository: https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK
- Version: **AMD FSR SDK 2.4.0** (commit message of the vendored head)
- Commit: `7539ae8b6568ad29ed78a753404351daf3b5cca7` (2026-10-28)
- Fetch method: individual files via `raw.githubusercontent.com` at the
  pinned commit — **no clone** (the earlier sparse-clone attempt was
  flagged by a security notice and was discarded; the clone in /tmp was
  deleted, nothing from it was copied here).
- Size: 138 files, ~1.8 MB (sources) + 37 compiled SPIR-V modules, 752 KB.

## Licence — MIT for everything vendored here

The SDK's `LICENSE.md` (copied here as `LICENSE.md`) is two-part: a
binary-only AMD licence applies to the SDK as a whole **except** for the
source files it lists, which are subject to the MIT licence (verbatim MIT
text at the end of that file). Every file vendored here is on that MIT
list — the FSR 3 frame-interpolation, optical-flow, FSR 2/FSR 3 upscaler
`.hlsl` passes, their `gpu/*.h` headers, the `api/internal/gpu/ffx_core*`
headers, and the C API headers — and each file also carries the MIT
header in its own first lines ("Permission is hereby granted, free of
charge, to any person obtaining a copy … to deal in the Software without
restriction …"). No GPL code is vendored. The binary-only parts of the
SDK (signed `.dll`s, `MediaDelivery.exe`, sample binaries) were NOT
vendored.

## What is vendored

Layout preserves the SDK's relative structure (paths below are relative
to `vendor/fidelityfx/`, with the SDK's `Kits/FidelityFX/` prefix
stripped) so the shaders' relative `#include`s resolve unchanged:

| Path | Contents |
| --- | --- |
| `framegeneration/fsr3/internal/shaders/*.hlsl` (18) | FSR 3 frame-interpolation compute passes (11) + optical-flow compute passes (7) |
| `framegeneration/fsr3/include/gpu/{frameinterpolation,opticalflow,spd}/*.h` | Per-pass HLSL headers, resource/callback definitions |
| `framegeneration/fsr3/include/ffx_{frameinterpolation,opticalflow}.h`, `ffx_provider_fsr3framegeneration.h` | C API headers |
| `framegeneration/fsr3/internal/ffx_*_private.h`, `ffx_*_shaderblobs.{h,cpp}` | Host-side private headers + (empty) shader-blob tables — the checked-in blob tables reference `*_pass_permutations.h` headers that are **generated at SDK build time and not in the repo**, and embed no SPIR-V, so they are reference only |
| `upscalers/fsr3/internal/shaders/*.hlsl` (19) | FSR 2 upscaler passes (9) + FSR 3 upscaler passes (10) |
| `upscalers/fsr3/include/gpu/{fsr1,fsr2,fsr3,fsr3upscaler,spd}/*.h` | Upscaler HLSL headers |
| `upscalers/fsr3/include/ffx_fsr2.h`, `ffx_fsr3upscaler.h`, `ffx_spd.h`, provider headers | C API headers |
| `api/internal/gpu/ffx_core*.h`, `ffx_common_types.h` | Shared GPU core headers every pass includes |
| `api/internal/ffx_{interface,provider,error,assert,util,internal_types}.h`, `api/include/ffx_api{,_types}.h`, `upscalers/include/ffx_upscale.h` | C API infra headers the kit headers include |
| `docs-frame-interpolation.md` | SDK technique doc (reference for the dispatch inputs) |
| `spv/*.spv` (37) | Compiled SPIR-V — see below |

Deliberately NOT vendored:

- `FrameInterpolationSwapchain{DebugPacing,UiComposition}.hlsl` — DX12
  swapchain presentation shaders (vertex/pixel, not compute); the wgpu
  path presents through its own swapchain.
- `Kits/FidelityFX/backend/{dx12,vk}/*`, `dx12/*` swapchain code — the
  SDK's DX12/Vulkan C++ backends; this engine drives the shaders
  directly from wgpu instead.
- `ffx_frameinterpolation.cpp` / `ffx_opticalflow.cpp` / `ffx_fsr3upscaler.cpp`
  host dispatch code — reference only; the wgpu dispatch is written in
  Rust in `crates/renderer` (see `frame_gen.rs`).
- Signed binaries (`signedbin/*.dll`), samples, Cauldron2.

## Compiled SPIR-V (`spv/`)

The shaders are HLSL; wgpu cannot consume HLSL and naga has no HLSL
frontend, so the vendored `.hlsl` is compiled to SPIR-V with Microsoft's
DirectXShaderCompiler and the `.spv` is what the renderer loads
(`wgpu::ShaderSource::SpirV`, `spirv` feature). The `.spv` files are
build output of the vendored MIT sources — reproducible with this exact
command (DXC 1.8.2505.1, `linux_dxc_2025_07_14.x86_64.tar.gz` from
microsoft/DirectXShaderCompiler; no DXC install is needed at engine
build time because the `.spv` is checked in):

```
dxc -spirv -T cs_6_0 -E CS -DFFX_GPU -DFFX_HLSL -fspv-target-env=vulkan1.2 \
  -fvk-b-shift 0 0 -fvk-t-shift 100 0 -fvk-u-shift 200 0 -fvk-s-shift 300 0 \
  -I framegeneration/fsr3/include/gpu -I upscalers/fsr3/include/gpu \
  -I api/internal/gpu -Fo spv/<pass>.spv <pass>.hlsl
```

The `-fvk-*-shift` flags are required: without them DXC maps HLSL
registers `b0`/`t0`/`u0` all to Vulkan binding 0 (three resources
colliding on set 0, binding 0), which is not a legal descriptor set.
With the shifts, constant buffers land at binding 0+, sampled textures
at 100+, storage images at 200+, samplers at 300+ — e.g. the optical-flow
prepare-luma pass is `cbOF` = 0, `r_input_color` = 100,
`rw_optical_flow_input` = 200. These are the same shift values the
SDK's own Vulkan build uses.

Verification performed on this VM (2026-12-05):

- All 37 `.hlsl` passes compile with DXC 1.8.2505.1 — 0 failures.
- All 37 `.spv` files pass `spirv-val` (SPIRV-Tools 2025.1).
- No descriptor (set, binding) collisions in any module.
- **Only 18 of the 37 load as wgpu shader modules** on lavapipe.
  naga 30 (wgpu 30's shader compiler) rejects the other 19 — see
  `FSR3_WGPU_REJECTED_PASSES` in `crates/renderer/src/frame_gen.rs`
  for the exact error per pass. The five rejection causes are:
  image atomics (`InterlockedMin/Max` on `RWTexture2D` →
  `OpImageTexelPointer` → `UnsupportedStorageClass(11)`; WebGPU has
  no image atomics), wave quad ops (`GroupNonUniformQuad`), subgroup
  elect (`GroupNonUniformElect`), storage-image writes without a
  format (`StorageImageWriteWithoutFormat`), and `globallycoherent`
  UAVs (`@coherent` capability). `-O0` was tried and still emits the
  same constructs, so no DXC flag fixes this. The final
  frame-interpolation pass itself is among the rejected ones — full
  FSR 3 frame generation cannot run through wgpu 30 at all, and no
  SPIR-V post-processing was attempted (rewriting compiled shaders
  to dodge the validator would be unverifiable fiddling, and it
  would not fix the atomics/quad/elect passes anyway).

## What is wired (and what is not)

See `crates/renderer/src/frame_gen.rs` (module docs). In short: the
shaders are vendored, compile, and validate, 18 of the 37 load as
wgpu modules, and exactly ONE real FSR 3 pass is driven end to end —
optical-flow prepare-luma
(`Renderer::fsr_optical_flow_prepare_luma`), whose only input is the
current colour frame, which the renderer already has. The full frame
generation pipeline is NOT wired, for two independent reasons: (a)
naga 30 rejects 19 of the 37 passes including the final
frame-interpolation pass itself, so the pipeline cannot run through
wgpu 30 at all; (b) it needs game motion vectors, depth, and exposure
from the engine, which do not exist as renderer inputs yet, plus the
remaining frame-interpolation passes, the optical-flow chain, and
swapchain pacing. `fsr_supported` therefore stays `false`
and the FSR dropdown mode can never activate — the engine never fakes
frame generation.
