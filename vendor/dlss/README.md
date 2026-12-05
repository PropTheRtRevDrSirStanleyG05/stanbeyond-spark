# NVIDIA DLSS SDK — runtime download, NOT vendored

## What this is

The **release** (`rel/`) DLSS Frame Generation (DLSS-G) runtime
binaries from the public NVIDIA DLSS SDK — **downloaded at
runtime from NVIDIA's official release, never shipped in this
repo**. No payment, no account, and no NVIDIA developer-portal
login is needed: the SDK is published publicly on GitHub, and
the app fetches the runtime from that public release the first
time DLSS is needed.

- **SDK version: 310.9.16** — the version is carried in the
  runtime filenames themselves.
- **Official source (pinned):**
  `https://raw.githubusercontent.com/NVIDIA/DLSS/v310.9.16/lib/<platform>/rel/<file>`
  — the release tag `v310.9.16`, not a floating branch.
  - Linux x86_64:
    `lib/Linux_x86_64/rel/libnvidia-ngx-dlssg.so.310.9.16`
  - Windows x86_64:
    `lib/Windows_x86_64/rel/nvngx_dlssg.dll`
- **SHA-256 (pinned in code — `crates/renderer/src/dlss_download.rs`,
  asserted by tests):**
  - `libnvidia-ngx-dlssg.so.310.9.16` (7,391,232 B) —
    `574839cae01c835de4d5845c36ca9cf75361f8160bd52397142c36a24e29e6f7`
  - `nvngx_dlssg.dll` (7,506,544 B) —
    `8d59d49b36410dd6b62fef2503a5871d347415bd85d943fa0848563a95dd50c7`
  Both verified 2026-12-05 by downloading the files from the
  `v310.9.16` tag and hashing them.

## Why the binaries are NOT in the repo

NVIDIA's RTX SDKs Licence §4(b) forbids distributing the SDK
as a stand-alone product, and a public repo exposes any file
in it as a one-click download — shipping the runtimes in this
repo would put them one click away from anyone, standalone.
So the repo carries only `LICENSE.txt` (the licence text) and
this README. The app downloads the runtime itself, once,
from NVIDIA's own release, verifies it, and stores it in the
app's per-user data directory — never in the repo tree.

## Runtime-download design

Implemented in `crates/renderer/src/dlss_download.rs`
(tests in the same file, stub fetcher — no test hits the
network):

- **Consent first, always.** Nothing downloads silently. When
  the runtime is missing and DLSS is selected (or the "DLSS
  runtime" row in the frame-generation settings is clicked),
  the editor shows a prompt naming the official NVIDIA source,
  the file size (~7.4 MB), and what it is for. A second, explicit
  click starts the download. A declined download leaves DLSS
  off with a clear message.
- **Where it lands:** `<data dir>/stanbeyond-spark/dlss/`
  (`$XDG_DATA_HOME/stanbeyond-spark/dlss` on Linux,
  `%APPDATA%\stanbeyond-spark\dlss` on Windows). Overridable
  with `STANBEYOND_DLSS_RUNTIME_DIR`. Deleting that directory
  degrades gracefully to `LibraryNotFound` — DLSS off, no crash.
- **Verification:** the download is capped at 16 MiB, then
  checked against the pinned size **and** SHA-256 before it is
  installed (temp file in the same directory, verified on disk,
  then renamed — an atomic install). A size or checksum
  mismatch is refused and nothing is installed; the temp file
  is removed. An already-verified copy is returned as-is
  (idempotent — no re-download).
- **Failure modes:** offline, HTTP error, oversize body, size
  mismatch, checksum mismatch, or a declined download all
  leave a clear message and DLSS off — never a crash, never a
  silent pretend. DLSS also stays off on platforms with no
  NGX runtime (anything but Windows/Linux x86_64).
- **Loader order** (`crates/renderer/src/dlss.rs`,
  `default_candidates`): downloaded location **first**, then a
  locally re-vendored copy (developers, see below), then the
  system library path.

## What is here — and what is deliberately NOT

In this directory:

- `LICENSE.txt` — the NVIDIA RTX SDKs License (v. March 14, 2024),
  verbatim from the SDK.
- This README.

NOT here, on purpose:

- **No runtime binaries.** They are downloaded at runtime (see
  above). A developer's local copy under
  `vendor/dlss/lib/<platform>/rel/` is a local re-vendor only
  — it is never pushed to the repo (the Dec 5 push deliberately
  excluded the binaries; the loader still accepts a local copy
  as a fallback).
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

## How to re-vendor manually (developers only)

If you want a local copy instead of (or as well as) the runtime
download — for offline development, or to test against the exact
bytes the downloader verifies:

1. Download the runtime for your platform from the pinned URL
   above (or the matching file in the
   [NVIDIA/DLSS `v310.9.16` release](https://github.com/NVIDIA/DLSS/releases/tag/v310.9.16)).
2. Verify it: `sha256sum <file>` must equal the pinned hash above
   (Linux 7,391,232 B, Windows 7,506,544 B).
3. Place it at `vendor/dlss/lib/Linux_x86_64/rel/libnvidia-ngx-dlssg.so.310.9.16`
   or `vendor/dlss/lib/Windows_x86_64/rel/nvngx_dlssg.dll`.
4. Never commit it: the binaries are excluded from the repo by
   design (§4(b) — see above). The loader finds the local copy
   automatically (second in the lookup order, after the download
   dir) and the download module's tests use it to verify the
   pinned size and checksum when it is present.

## FSR stays vendored — no downloader for it

AMD FSR 3 (`vendor/fidelityfx/`, MIT, 698 KB in-repo) is
permissively licensed and ships in the repo as-is. It needs no
downloader, and none is built for it. Only the NVIDIA runtime
is downloaded at runtime, because only it carries the
standalone-distribution restriction.

## Licence — read before shipping anything with this in it

Governed by `LICENSE.txt` (NVIDIA RTX SDKs License), **not** by this
repo's MIT licence. The DLSS runtime is carved out of the MIT
licence: it remains NVIDIA's property, and is obtained by the user
from NVIDIA's own release — never distributed by this repo as a
stand-alone file.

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
  distributed or sublicensed as a stand-alone product. The runtime
  is never shipped by this repo at all — the app downloads it from
  NVIDIA's official release into the user's own data directory.
  It must only ever be used as part of the Spark application,
  never distributed alone.
- **§4(e) — no copyleft contamination:** the SDK must not be used in
  a way that would subject it to an open-source licence. Keep the
  runtime under the NVIDIA licence (this README + `LICENSE.txt`);
  do not re-licence it under MIT.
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

The downloaded file (`libnvidia-ngx-dlssg.so.310.9.16` /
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
downloaded / vendored snippet lives (feature search path) and loads the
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
to this directory. No runtime present anywhere means the loader
reports `LibraryNotFound` and frame generation stays off, exactly
as on a machine without an RTX GPU. There are two loads: the
**probe** opens the DLSS-G snippet (`DlssLoader`) to prove the
runtime resolves, and the **session** opens the driver NGX core
(`DlssCoreLoader`) and runs the real activation — init with the
project id, feature requirements for feature id 11
(FrameGeneration), parameter allocation, feature creation,
per-frame evaluate.

Lookup order: the downloaded runtime in the per-user data dir
first (`<data dir>/stanbeyond-spark/dlss/`), then a locally
re-vendored copy next to the executable / in the source tree
(`vendor/dlss/lib/<platform>/rel/…`), then the bare soname /
DLL name on the system library path (`libnvidia-ngx-dlssg.so.310.9.16`,
`libnvidia-ngx-dlssg.so` / `nvngx_dlssg.dll`). The driver core is
looked up on the system library path only (`libnvidia-ngx.so.1`,
`libnvidia-ngx.so` / `nvngx.dll`) — it ships with the driver,
never vendored here.

## Status (honest)

Runtime download + loader + full activation path wired, **never
proven to run end to end**: this VM has no NVIDIA GPU, so NGX
initialisation, DLSS-G feature creation, and frame evaluation
have never executed here — and the real download itself has
never run (no network fetch in tests, by design; the pinned
URL and hashes were verified with curl on 2026-12-05). DLSS is
now **selectable** in the editor dropdown and via the MCP server
(`set_frame_gen` / `get_frame_gen_status`): `dlss_supported`
means the plumbing is complete, not that an RTX GPU is present.
Selecting DLSS runs the activation state machine in
`crates/renderer/src/dlss.rs` (`DlssSession::activate` →
`evaluate`); on this VM activation fails cleanly at core load
(no driver NGX core) with a clear, step-naming error and frame
generation falls back to Off — that path is tested
(`frame_gen_is_off_on_this_adapter`). Proving the rest needs
an RTX GPU and a driver on a real machine (Stanley's RTX 3070):
a real runtime download, init, requirements, feature creation,
and a real evaluated frame.
