//! Lineage core: a headless genealogy domain model, a deterministic
//! generational layout engine, the `.lineage` file format and GEDCOM
//! 5.5.1 / 7.0 import and export.
//!
//! This crate has no GUI dependencies so it can be tested and reused
//! independently of the desktop application.

pub mod file;
pub mod gedcom;
pub mod history;
pub mod layout;
pub mod model;

pub use file::{load, save, FileError, FILE_EXTENSION};
pub use gedcom::{
    export_gedcom, export_gedcom_as, export_gedcom_report, import_gedcom, load_gedcom_file,
    save_gedcom_file, GedcomError, GedcomExport, GedcomImportResult, GedcomVersion, GedcomWarning,
    GEDCOM_EXTENSION,
};
pub use history::{resolve_selection, History, Restored, DEFAULT_HISTORY_CAPACITY};
pub use layout::{Junction, LayoutConfig, NodeLayout, Rect, TreeLayout, TreeLayoutEngine};
pub use model::{Person, PersonData, PersonId, TreeDocument, TreeError, MAX_PARENTS};
