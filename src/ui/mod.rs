//! Presentation layer: measured skin constants (`skin`) and drawing kit
//! primitives (`kit`). Screen modules compose these; the legacy egui screens
//! currently live in `src/bin/gui.rs` and import these definitions.

pub mod skin;
pub mod kit;
pub mod designer_skin;
