//! # remove-1c — independent experimental Rust implementation for 1C data formats
//!
//! Layered architecture (see `ARCHITECTURE-RUST.md`):
//!
//! * [`storage`] — physical storage: `1Cv8.1CD` reader/writer, object pages, blobs.
//! * [`meta`]    — configuration metadata model (catalogs, documents, registers, forms...).
//! * [`core`]    — data engine: values, object stores, posting, registers, transactions.
//! * [`lang`]    — 1C:Enterprise built-in language: lexer, parser, interpreter.
//! * [`forms`]   - metadata-driven form model (no pixels; rendering lives in `ui`).
//! * [`designer`] - configurator model (`ConfigModel`) and project file format.
//! * [`ui`]      - skin constants and drawing kit; screens compose kit primitives.
//! * [`app`]     — legacy compatibility layer (current enterprise model + HTTP contract);
//!                 shrinks over time as the GUI/headless are ported onto `core`/`forms`.

pub mod storage;
pub mod meta;
pub mod core;
pub mod lang;
pub mod query;
pub mod forms;
pub mod designer;
pub mod report;
pub mod apply_config;
pub mod ui;
pub mod app;
pub mod api;
pub mod startup;

// Backwards-compatible re-exports for `main.rs` (headless) and `bin/gui.rs`.
pub use app::{
    apply_op, fmt_money, fmt_num, jesc, now_date, num, parse_num, state_json, DocEdit, DocRow, Ent,
    Line,
};
