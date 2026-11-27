//! Lineage core: a headless genealogy domain model, a deterministic
//! generational layout engine and the `.lineage` file format.
//!
//! This crate has no GUI dependencies so it can be tested and reused
//! independently of the desktop application.

pub mod file;
pub mod history;
pub mod layout;
pub mod model;

pub use file::{load, save, FileError, FILE_EXTENSION};
pub use history::{resolve_selection, History, Restored, DEFAULT_HISTORY_CAPACITY};
pub use layout::{LayoutConfig, NodeLayout, Rect, TreeLayout, TreeLayoutEngine};
pub use model::{Person, PersonData, PersonId, TreeDocument, TreeError, MAX_PARENTS};
