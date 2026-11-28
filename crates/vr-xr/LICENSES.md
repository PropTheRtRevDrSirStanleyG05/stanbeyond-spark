# Licences — vr-xr crate dependencies

Most-permissive rule (binding): MIT / BSD / Apache / OFL /
LGPL only, no GPL in shipped builds.

| Crate | Version | Licence | Notes |
| --- | --- | --- | --- |
| openxr | 0.19.0 | MIT / Apache-2.0 | Real OpenXR binding (feature `openxr`, default on). Verified in the crate's `Cargo.toml` (`license = "MIT/Apache-2.0"`). |
| openxr-sys | 0.11.0 | MIT / Apache-2.0 | Raw OpenXR bindings used by `openxr`. Verified in the crate's `Cargo.toml`. |
| libloading | 0.8 | ISC | Transitive via `openxr` (default `loaded` feature) — dynamically loads the system OpenXR loader at runtime. ISC is permissive. |
| serde / serde_json | 1 | MIT / Apache-2.0 | Workspace-standard. |
| thiserror | 2 | MIT / Apache-2.0 | Workspace-standard. |
| engine-core | (path) | MIT OR Apache-2.0 | Workspace crate. |

No other dependencies. In particular: no runtime is bundled
and no runtime library is linked — the loader is found at
runtime from `XR_RUNTIME_JSON` / the system manifest, so a
machine without a runtime still builds and runs.
