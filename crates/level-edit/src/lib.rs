//! STANBEYOND Spark — level-edit crate (launch-competitiveness item 6)
//!
//! Tilemap editor (2D) + terrain editor (3D heightmap sculpting) as
//! pure data models with deterministic pure-function operations.
//! No renderer, no physics dep: the editor panels bind to the structs
//! here, and the physics crate consumes the exported
//! [`terrain::HeightfieldDescriptor`] (see README.md for the seam).
//!
//! Everything round-trips through serde JSON for the project file.

pub mod terrain;
pub mod tilemap;

pub use terrain::{Brush, BrushFalloff, BrushOp, HeightfieldDescriptor, Heightmap};
pub use tilemap::{LevelError, TileLayer, Tilemap, Tileset};
