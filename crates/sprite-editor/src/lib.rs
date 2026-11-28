//! STANBEYOND Spark — sprite editor (launch-competitiveness item 19)
//!
//! Built-in pixel-art sprite editor: a pixel canvas, a dropdown-friendly
//! palette, pen / erase / fill tools (enums, never free text), an undo
//! stack, animation frames with per-frame durations and onion-skin flags,
//! and export to the engine's sprite format — real PNG bytes produced by
//! a hand-written encoder in [`export`] (zero dependencies, MIT/Apache
//! only: no PNG library, no GPL anywhere) plus a JSON sidecar describing
//! frames and durations.
//!
//! Everything is pure Rust and headless: the editor panel (GPUI desktop /
//! wgpu Android) binds its dropdowns and checkboxes to the enums/structs
//! here — see README.md for the exact seam table. No GPU, no wall clock.

pub mod animation;
pub mod canvas;
pub mod export;
pub mod palette;

pub use animation::{Frame, SpriteAnimation};
pub use canvas::{PixelCanvas, Rgba, SpriteEditor, Tool};
pub use export::{decode_png, export_frame_png, export_png, SpriteFile};
pub use palette::Palette;

/// Default sprite size for a new sprite (16x16, classic pixel art).
pub const DEFAULT_SPRITE_SIZE: u32 = 16;
/// Maximum canvas dimension the editor accepts (256x256).
pub const MAX_SPRITE_SIZE: u32 = 256;
