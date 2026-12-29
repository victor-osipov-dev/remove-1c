//! Physical storage layer.
//!
//! `cd1` implements the native 1C:Enterprise 8 file infobase format (`1Cv8.1CD`,
//! format 8.3.8.0 with configurable page size, and the 8.2.14 fixed 4K layout).
//! Higher layers work with logical tables/rows and never touch page numbers.

pub mod cd1;
pub mod cf;
pub mod deflate;
pub mod dt;
pub mod serialized;

pub use cd1::{
    Cd1BlobRef, Cd1Error, Cd1Field, Cd1File, Cd1Row, Cd1Table, Cd1Value, Cd1Writer, DateTime,
};
pub use cf::{
    CfContainerKind, CfEntry, CfError, CfFile, CfReader, MAX_ENTRY_SIZE, MAX_INFLATED_ENTRY,
};
