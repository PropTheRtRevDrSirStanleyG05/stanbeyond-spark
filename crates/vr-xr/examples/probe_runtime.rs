// Probe example: detect the OpenXR runtime on this machine
// and print what it reports. No session is created, nothing is
// shown, nothing is drawn.
//
// Usage:
//   cargo run -p vr-xr --example probe_runtime
//   XR_RUNTIME_JSON=/usr/share/openxr/1/openxr_monado.json cargo run -p vr-xr --example probe_runtime
//
// Exit code 0 always: "no runtime" is a normal result, printed
// as such — the point of the probe is to report, not to fail.

use vr_xr::session::{BackendChoice, VrConfig, VrSession};

fn main() {
    let mut session = VrSession::new(VrConfig {
        enabled: true,
        backend: BackendChoice::Auto,
        ..VrConfig::default()
    })
    .expect("session construction");
    let info = session.probe().clone();
    println!("backend: {}", session.backend_name());
    println!("{}", info.status_line());
    println!("available: {}", info.available);
    println!("runtime name: {}", info.name);
    println!("runtime version: {}", info.version);
    if let Some(reason) = &info.reason {
        println!("note: {}", reason);
    }
    println!(
        "recommended view size: {}x{}",
        info.recommended_view_size.0, info.recommended_view_size.1
    );
    println!("horizontal FOV: {} deg", info.horizontal_fov_deg);
}
