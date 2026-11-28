//! Lineage core: a headless genealogy domain model, a deterministic
//! generational layout engine, the `.lineage` file format and GEDCOM
//! 5.5.1 / 7.0 import and export, and SVG / PNG / PDF image export of
//! the whole tree.
//!
//! This crate has no GUI dependencies so it can be tested and reused
//! independently of the desktop application.

/// Lineage's version, shown in the About dialog and written to GEDCOM
/// `HEAD.SOUR.VERS`. Release builds bake in the tag's version by setting
/// `LINEAGE_RELEASE_VERSION` at compile time (e.g. `0.4.0-alpha` for tag
/// `v0.4.0-alpha`); otherwise, or if it is empty, it is the crate version.
pub const APP_VERSION: &str = match option_env!("LINEAGE_RELEASE_VERSION") {
    Some(v) if !v.is_empty() => v,
    _ => env!("CARGO_PKG_VERSION"),
};

pub mod card;
pub mod dates;
pub mod duplicates;
pub mod file;
pub mod focus;
mod fuzzy;
pub mod gedcom;
pub mod history;
pub mod layout;
pub mod model;
pub mod names;
pub mod places;
pub mod relationships;
pub mod render_export;

pub use card::CardText;
pub use dates::{normalize_date, suggest_dates, DateHint, DateSuggestion};
pub use duplicates::{
    find_duplicate_candidates, scan_duplicates, scan_duplicates_with, Confidence,
    DuplicateCandidate, DuplicateScan, ScanOptions, DEFAULT_CANDIDATE_LIMIT,
};
pub use file::{
    backup_path, load, load_backup, load_or_recover, recover_from_backup, save, write_atomic,
    BackupRecovery, FileError, LoadOutcome, BACKUP_SUFFIX, FILE_EXTENSION,
};
pub use focus::{prune_collapsed, BranchFocus, TreeView};
pub use gedcom::{
    export_gedcom, export_gedcom_as, export_gedcom_report, import_gedcom, load_gedcom_file,
    save_gedcom_file, GedcomError, GedcomExport, GedcomImportResult, GedcomVersion, GedcomWarning,
    GEDCOM_EXTENSION,
};
pub use history::{resolve_selection, History, Restored, DEFAULT_HISTORY_CAPACITY};
pub use layout::{Junction, LayoutConfig, NodeLayout, Rect, TreeLayout, TreeLayoutEngine};
pub use model::{
    house_color_index, normalize_house, MarriageData, Person, PersonData, PersonId, TreeDocument,
    TreeError, HOUSE_PALETTE_LEN, MAX_PARENTS,
};
pub use names::{complete_gedcom_parts, parse_name, NamePart, NameParts};
pub use places::{gazetteer, normalize_place, suggest_places, PlaceSource, PlaceSuggestion};
pub use relationships::{
    find_relationships, BloodLine, PathKind, RelationshipPath, RelationshipStep,
    RelationshipSummary, StepKind, MAX_RELATIONSHIP_PATHS,
};
pub use render_export::{
    export_tree, export_tree_pdf, export_tree_png, export_tree_svg, missing_glyphs,
    save_tree_export, ExportError, ExportFormat,
};
