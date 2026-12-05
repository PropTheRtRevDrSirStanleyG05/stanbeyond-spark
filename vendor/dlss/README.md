# Vendored NVIDIA DLSS SDK — Frame Generation runtime only

## What this is

The **release** (`rel/`) DLSS Frame Generation (DLSS-G) runtime binaries
from the public NVIDIA DLSS SDK, vendored so STANBEYOND Spark can load
DLSS frame generation at runtime on machines that have an RTX GPU.
No payment, no account, and no NVIDIA developer-portal login was needed:
the SDK is published publicly on GitHub.

- **Source:** https://github.com/NVIDIA/DLSS
  (public repo; fetched 2026-12-04/05 as the `main`-branch tarball via
  `https://codeload.github.com/NVIDIA/DLSS/tar.gz/refs/heads/main`)
- **SDK version: 310.9.16** — matches the latest GitHub release
  `v310.9.16` ("DLSS 310.9.16 SDK") at fetch time; the version is
  carried in the runtime filenames themselves.
- **SHA-256:**
  - `lib/Linux_x86_64/rel/libnvidia-ngx-dlssg.so.310.9.16` —
    `574839cae01c835de4d5845c36ca9cf75361f8160bd52397142c36a24e29e6f7`
  - `lib/Windows_x86_64/rel/nvngx_dlssg.dll` —
    `8d59d49b36410dd6b62fef2503a5871d347415bd85d943fa0848563a95dd50c7`

## What is vendored — and what is deliberately NOT

Vendored (15 MB total):

- `lib/Linux_x86_64/rel/libnvidia-ngx-dlssg.so.310.9.16` — Linux x86_64
  DLSS-G runtime (frame generation only).
- `lib/Windows_x86_64/rel/nvngx_dlssg.dll` — Windows x86_64 DLSS-G
  runtime (frame generation only).
- `LICENSE.txt` — the NVIDIA RTX SDKs License (v. March 14, 2024),
  verbatim from the SDK.

NOT vendored, on purpose:

- **No NGX headers.** The Rust loader in `crates/renderer/src/dlss.rs`
  declares the handful of NGX entry points it needs as `extern "C"`
  function pointers (clean-room FFI declarations against the public
  NGX ABI). Shipping NVIDIA's SDK headers in this tree would
  distribute SDK source code; the licence only clearly permits
  distributing SDK material *incorporated in object code format into
  a software application* (§1(c)).
- **No DLSS Super Resolution (`nvngx_dlss`) or Ray Reconstruction
  (`nvngx_dlssd`) runtimes.** Frame generation is the only feature
  wired; the `dlssg` runtime has no link-time dependency on them
  (verified: its only `NEEDED` entries are libc/libm/librt/
  libpthread/libdl). Add them only if SR/RR are ever wired.
- **No `dev/` (watermarked debug) libraries, no aarch64 builds, no
  demos, no docs, no sample source.** The `rel/` binaries are the
  distributable ones per the DLSS Programming Guide §4.2.

## Licence — read before shipping anything with this in it

Governed by `LICENSE.txt` (NVIDIA RTX SDKs License), **not** by this
repo's MIT licence. These files are carved out of the MIT licence:
they remain NVIDIA's property, distributed here only as object code
incorporated into the STANBEYOND Spark application, as §1(c) permits.

Key terms (summarised — the licence text in `LICENSE.txt` controls):

- **§1(c) — redistribution allowed:** "Distribute any software and
  materials within the SDK, other than developer tools provided for
  your internal use, as incorporated in object code format into a
  software application subject to the distribution requirements."
- **§2 — distribution requirements:** the application must have
  material additional functionality beyond the SDK portions; modified
  / derivative SDK *source* that is distributed must carry the
  notice "This software contains source code provided by NVIDIA
  Corporation."; the SDK must be distributed under terms at least as
  protective as this licence; known non-compliant distribution must
  be reported to NVIDIA.
- **§4(b) — no standalone distribution:** the SDK may not be
  distributed or sublicensed as a stand-alone product. These binaries
  must only ever ship as part of the Spark application, never alone.
- **§4(e) — no copyleft contamination:** the SDK must not be used in
  a way that would subject it to an open-source licence. Keep these
  binaries under the NVIDIA licence (this README + `LICENSE.txt`);
  do not re-licence them under MIT.
- **Supplement §1 — NVIDIA GPUs only:** the DLSS SDK is licensed
  for applications "only for their use in systems with NVIDIA GPUs".
  The loader enforces this: it refuses to initialise on a
  non-NVIDIA adapter.
- **Supplement §3 — cloud restriction:** use in a cloud service is
  outside the licence scope except on systems consuming NVIDIA vGPU
  software.
- **Supplement §4 — notify NVIDIA before commercial release:**
  before any commercial release of an application incorporating the
  DLSS SDK, NVIDIA must be notified at
  https://developer.nvidia.com/sw-notification (company/publisher/
  developer name, SDK used, application name, platform, scheduled
  ship date, product/video link). **This has NOT been done — it is
  a pre-release obligation for Stanley, not something an agent can
  file.**
- **Supplement §7.1(b) — trademark attribution:** applications
  incorporating the DLSS SDK must attribute the SDK and include the
  NVIDIA Marks on splash screens, in the about box (if present),
  and in credits for game applications. **Not yet implemented in
  Spark — required before any release that ships DLSS.**

## NGX core vs DLSS-G snippet — two libraries, not one

The file vendored here (`libnvidia-ngx-dlssg.so.310.9.16` /
`nvngx_dlssg.dll`) is the **DLSS-G feature implementation**
(the "snippet"). It is NOT the library the application calls:
its plain `NVSDK_NGX_VULKAN_Init` is a stub that unconditionally
returns `FAIL_FeatureNotSupported`, and it exports no way to
obtain an `NVSDK_NGX_Parameter*` (no `AllocateParameters` /
`GetParameters`). The application-facing API lives in the
**driver NGX core** — `libnvidia-ngx.so.<version>` on Linux
(shipped with the NVIDIA driver) / `nvngx.dll` on Windows —
which the loader opens at runtime (`libnvidia-ngx.so.1` /
`libnvidia-ngx.so`, `nvngx.dll`). The core is told where the
vendored snippet lives (feature search path) and loads the
feature implementation itself. The app must never call the
snippet's entry points directly.

Initialisation uses `NVSDK_NGX_VULKAN_Init_with_ProjectID`
(SDK 310.9.16, NGX 1.5.0), never plain `Init` with an invented
numeric application id — no NVIDIA-issued numeric id exists
for this engine. The stable engine project id is:

- **Project id:** `f0b7b36a-9296-4ca7-8a36-01537843e295`
  (a GUID, generated 2026-12-05; recorded in
  `crates/renderer/src/dlss.rs` as `SPARK_NGX_PROJECT_ID`).
  Never change it: NVIDIA keys per-application customisations
  (including over-the-air updates) off this id. Engine type
  is `CUSTOM`, engine version is the crate version.

The NGX data path is `<config dir>/stanbeyond-spark/ngx`
(`STANBEYOND_NGX_DATA` overrides it).

## How it is used

`crates/renderer/src/dlss.rs` loads the runtime **dynamically at
runtime only** (`dlopen`/`LoadLibrary` via `libloading`) — there is
no link-time dependency, no `build.rs`, and no build-time reference
to this directory. Deleting `vendor/dlss/` does not break the build:
the loader then reports `LibraryNotFound` and frame generation
stays off, exactly as on a machine without an RTX GPU. There are
two loads: the **probe** opens the vendored DLSS-G snippet
(`DlssLoader`) to prove the runtime resolves, and the **session**
opens the driver NGX core (`DlssCoreLoader`) and runs the real
activation — init with the project id, feature requirements for
feature id 11 (FrameGeneration), parameter allocation, feature
creation, per-frame evaluate.

Lookup order on Linux: the vendored path next to the executable /
in the source tree (`vendor/dlss/lib/Linux_x86_64/rel/…`),
then the unversioned/soname names on the system library path
(`libnvidia-ngx-dlssg.so.310.9.16`, `libnvidia-ngx-dlssg.so`).
On Windows: the vendored `nvngx_dlssg.dll`, then the DLL search
path (`nvngx_dlssg.dll`). The driver core is looked up on the
system library path only (`libnvidia-ngx.so.1`, `libnvidia-ngx.so`
/ `nvngx.dll`) — it ships with the driver, never vendored here.

## Status (honest)

Vendored + loader + full activation path wired, **never proven
to run end to end**: this VM has no NVIDIA GPU, so NGX
initialisation, DLSS-G feature creation, and frame evaluation
have never executed here. DLSS is now **selectable** in the
editor dropdown and via the MCP server (`set_frame_gen` /
`get_frame_gen_status`): `dlss_supported` means the plumbing is
complete, not that an RTX GPU is present. Selecting DLSS runs
the activation state machine in `crates/renderer/src/dlss.rs`
(`DlssSession::activate` → `evaluate`); on this VM activation
fails cleanly at core load (no driver NGX core) with a clear,
step-naming error and frame generation falls back to Off — that
path is tested (`frame_gen_is_off_on_this_adapter`). Proving
the rest needs an RTX GPU and a driver on a real machine
(Stanley's RTX 3070): init, requirements, feature creation,
and a real evaluated frame.
