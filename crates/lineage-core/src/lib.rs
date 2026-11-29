//! Lineage core: a headless genealogy domain model, a deterministic
//! generational layout engine, the `.lineage` file format and GEDCOM
//! 5.5.1 / 7.0 import and export, SVG / PNG / PDF image export of
//! the whole tree, optional modules, declarative data packs, offline gazetteer packs
//! non-destructive relationship validation and deterministic synthetic
//! trees for large-tree performance baselines.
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
pub mod gazetteer_packs;
pub mod gedcom;
pub mod history;
pub mod layout;
pub mod merge;
pub mod model;
pub mod modules;
pub mod names;
pub mod packs;
pub mod places;
pub mod portraits;
pub mod privacy;
pub mod relationships;
pub mod render_export;
pub mod sample;
pub mod synthetic;
pub mod timeline;
pub mod validation;

pub use card::{CardFeatures, CardText};
pub use dates::{
    analyze_date, normalize_date, suggest_dates, DateAnalysis, DateCertainty, DateHint,
    DateInterval, DatePrecision, DateSuggestion,
};
pub use duplicates::{
    find_duplicate_candidates, scan_duplicates, scan_duplicates_with, Confidence,
    DuplicateCandidate, DuplicateScan, ScanOptions, DEFAULT_CANDIDATE_LIMIT,
};
pub use file::{
    backup_path, from_json_with_report, load, load_backup, load_or_recover, load_with_report,
    migrate_file, pre_migration_backup_path, recover_from_backup, save, save_with_report,
    write_atomic, BackupRecovery, FileError, LoadOutcome, MigrationReport, MigrationStep,
    SaveReport, BACKUP_SUFFIX, FILE_EXTENSION, FORMAT_VERSION, MIN_SUPPORTED_VERSION,
};
pub use focus::{prune_collapsed, BranchFocus, TreeView};
pub use gazetteer_packs::{
    load_gazetteer_packs, GazetteerCache, GazetteerDataset, GazetteerEntry, GazetteerError,
    GazetteerLoad, GazetteerPackData, GazetteerPackFailure, GazetteerPackInfo,
    GAZETTEER_FORMAT_VERSION,
};
pub use gedcom::{
    export_gedcom, export_gedcom_as, export_gedcom_report, import_gedcom, load_gedcom_file,
    save_gedcom_file, GedcomError, GedcomExport, GedcomImportResult, GedcomVersion, GedcomWarning,
    GEDCOM_EXTENSION,
};
pub use history::{resolve_selection, History, Restored, DEFAULT_HISTORY_CAPACITY};
pub use layout::{Junction, LayoutConfig, NodeLayout, Rect, TreeLayout, TreeLayoutEngine};
pub use merge::{
    combine_notes, MarriageReconciliation, MergeChoices, MergeConflict, MergeError, MergeField,
    MergeFieldChoice, MergePlan, MergePreview, NotesChoice,
};
pub use model::{
    house_color_index, normalize_house, Extensions, MarriageData, Person, PersonData, PersonId,
    Sex, TreeDocument, TreeError, HOUSE_PALETTE_LEN, MAX_PARENTS,
};
pub use modules::{
    Capability, ModuleDescriptor, ModuleError, ModuleRegistry, ModuleSet, Resolution,
    MODULE_API_VERSION,
};
pub use names::{complete_gedcom_parts, parse_name, NamePart, NameParts};
pub use packs::{
    sha256_hex, InstallReport, InstalledPack, PackCategory, PackDependency, PackError, PackFile,
    PackIssue, PackLimits, PackManager, PackManifest, PackStatus, PackStore, PackVersion,
    PACK_FORMAT_VERSION,
};
pub use places::{
    gazetteer, normalize_place, suggest_places, suggest_places_with, Coordinates, PackPlace,
    PlaceIndex, PlaceRecord, PlaceSource, PlaceSuggestion,
};
pub use privacy::{
    effective_living_status, export_private, living_entries, living_status,
    preview as preview_privacy, sanitize as sanitize_privacy, LivingEntry, LivingOverride,
    LivingOverrides, LivingStatus, PrivacyMode, PrivacyOptions, PrivacyReport, PrivateExport,
    PrivateFormat, SanitizedTree,
};
pub use relationships::{
    find_relationships, BloodLine, PathKind, RelationshipPath, RelationshipStep,
    RelationshipSummary, StepKind, MAX_RELATIONSHIP_PATHS,
};
pub use render_export::{
    export_tree, export_tree_pdf, export_tree_png, export_tree_svg, export_tree_with,
    missing_glyphs, missing_glyphs_with, save_tree_export, save_tree_export_with, ExportError,
    ExportFormat, ExportOptions,
};
pub use sample::{sample_tree, SAMPLE_HOME_PERSON, SAMPLE_TITLE};
pub use synthetic::{generate as generate_synthetic_tree, SyntheticConfig};
pub use timeline::{
    LifespanBand, TimelineData, TimelineMarriage, TimelineRow, TimelineScope, YearBound,
};
pub use validation::{
    validate, validate_parts, validate_with, GraphParts, IssueKind, Severity, ValidationIssue,
    ValidationOptions, ValidationReport,
};
