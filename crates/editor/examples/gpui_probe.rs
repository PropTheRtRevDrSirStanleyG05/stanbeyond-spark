//! GPUI probe for the STANBEYOND Spark editor (v0.1).
//!
//! Minimal GPUI app: one window, one label, auto-quits after ~2 s so
//! it can be run headless under `xvfb-run`. This is the probe used to
//! decide honestly whether GPUI builds and runs with rustc 1.100.0
//! in this VM — see `crates/editor/GPUI_STATUS.md` for the recorded
//! result.
//!
//! Build/run with:
//!   CARGO_BUILD_JOBS=1 cargo run -p editor --example gpui_probe --features gpui
//! Under Xvfb (headless VM):
//!   xvfb-run -a cargo run -p editor --example gpui_probe --features gpui

use gpui::*;
use std::time::Duration;

struct ProbeLabel {
    text: SharedString,
}

impl Render for ProbeLabel {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .bg(rgb(0x1a1d29))
            .size_full()
            .justify_center()
            .items_center()
            .text_xl()
            .text_color(rgb(0xffffff))
            .child(format!("GPUI probe: {}", self.text))
    }
}

fn main() {
    Application::new().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(500.0), px(300.0)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, cx| {
                cx.new(|_| ProbeLabel {
                    text: "Hello, STANBEYOND Spark!".into(),
                })
            },
        )
        .expect("GPUI probe: failed to open window");
        cx.activate(true);

        // Auto-quit after 2 seconds so the probe terminates on its own
        // (it is a build/run probe, not an interactive app).
        cx.spawn(async move |cx| {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let _ = cx.update(|cx| cx.quit());
        })
        .detach();
    });
    println!("GPUI probe: window opened, ran, and exited cleanly");
}
