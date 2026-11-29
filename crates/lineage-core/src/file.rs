//! `.lineage` file format: versioned, human-readable JSON.
//!
//! # Schema versions
//!
//! Every file carries a `version` field: the version of the **file
//! schema** ([`FORMAT_VERSION`]), which is unrelated to Lineage's release
//! version ([`crate::APP_VERSION`]). Files from any schema version between
//! [`MIN_SUPPORTED_VERSION`] and [`FORMAT_VERSION`] load: older ones go
//! through a deterministic, step-by-step migration pipeline (one step per
//! version, applied to the raw JSON before it is parsed) and
//! [`from_json_with_report`] / [`load_with_report`] say what was done.
//! Files from a newer schema are refused with
//! [`FileError::UnsupportedVersion`]; they are never recovered from an older
//! backup and [`save`] never overwrites (downgrades) them.
//!
//! Fields this build does not understand, at the document, person and link
//! level, are preserved through load → save. The policy is documented in
//! `docs/architecture/schema-versioning.md`.
//!
//! # Safe saving
//!
//! Saving is atomic: the document is written to a temporary file in the
//! destination directory, flushed to disk, then renamed over the target, so
//! a crash mid-save never leaves a truncated file behind.
//!
//! Before an existing tree is overwritten, its previous contents are copied
//! (with the same atomic write) to a sibling backup, `<name>.lineage.bak`,
//! so one bad save or a later corruption of the primary file can be undone
//! with [`load_or_recover`] / [`recover_from_backup`]. A damaged primary is
//! never copied over a good backup. When the file being overwritten uses an
//! older schema, its original bytes are additionally kept once at
//! `<name>.lineage.v<N>.bak` ([`pre_migration_backup_path`]), which later
//! saves never replace.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use thiserror::Error;

use crate::model::{
    DocumentExtensions, Extensions, MarriageData, PartnerLinkExtensions, Person, PersonId,
    TreeDocument,
};

/// File extension (without the dot).
pub const FILE_EXTENSION: &str = "lineage";
/// Value of the `format` field identifying a Lineage file.
pub const FORMAT_TAG: &str = "lineage";
/// Current on-disk schema version: the version every save writes. This is
/// the `.lineage` schema version, not the application release version.
pub const FORMAT_VERSION: u32 = 2;
/// Oldest schema version this build still reads (and migrates).
pub const MIN_SUPPORTED_VERSION: u32 = 1;

#[derive(Debug, Error)]
pub enum FileError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("not a Lineage file")]
    NotLineage,
    #[error("{}", unsupported_version_message(*.0))]
    UnsupportedVersion(u32),
    #[error(
        "the existing file was written by a newer version of Lineage (file format \
         version {0}; this build writes version {FORMAT_VERSION}). It was left unchanged \
         so it is not downgraded; save under a different name instead."
    )]
    WouldDowngrade(u32),
    #[error("corrupt tree: {0}")]
    Invalid(String),
}

fn unsupported_version_message(version: u32) -> String {
    if version > FORMAT_VERSION {
        format!(
            "this file was written by a newer version of Lineage (file format version \
             {version}; this build reads versions {MIN_SUPPORTED_VERSION} to {FORMAT_VERSION}). \
             Update Lineage to open it."
        )
    } else {
        format!(
            "unsupported file format version {version} (this build reads versions \
             {MIN_SUPPORTED_VERSION} to {FORMAT_VERSION})"
        )
    }
}

impl FileError {
    /// Whether the file exists but its contents are damaged or unreadable,
    /// so a backup may stand in for it. A missing file, or one written by a
    /// newer Lineage, is not damaged and is not recovered from a backup.
    pub fn is_recoverable(&self) -> bool {
        match self {
            FileError::Io(e) => e.kind() != io::ErrorKind::NotFound,
            FileError::Json(_) | FileError::NotLineage | FileError::Invalid(_) => true,
            // Only a version above ours is a newer Lineage; anything else
            // (from_json never produces it) would be damage.
            FileError::UnsupportedVersion(v) => *v <= FORMAT_VERSION,
            FileError::WouldDowngrade(_) => false,
        }
    }
}

/// Suffix appended to a tree's file name to name its backup.
pub const BACKUP_SUFFIX: &str = ".bak";

/// Path of the backup kept for `path`: the same file name with
/// [`BACKUP_SUFFIX`] appended, e.g. `family.lineage.bak`.
pub fn backup_path(path: &Path) -> PathBuf {
    with_suffix(path, BACKUP_SUFFIX)
}

/// Path of the pre-migration copy kept when a file of schema `version` is
/// first overwritten by a newer schema, e.g. `family.lineage.v1.bak`.
pub fn pre_migration_backup_path(path: &Path, version: u32) -> PathBuf {
    with_suffix(path, &format!(".v{version}{BACKUP_SUFFIX}"))
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path
        .file_name()
        .map(OsString::from)
        .unwrap_or_else(|| OsString::from(format!("untitled.{FILE_EXTENSION}")));
    name.push(suffix);
    path.with_file_name(name)
}

// ----- migration pipeline ------------------------------------------------

/// One applied migration step, `from` → `from + 1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationStep {
    pub from: u32,
    pub to: u32,
    /// Human-readable description of what the step changes.
    pub summary: String,
}

/// What loading a file did to bring it to [`FORMAT_VERSION`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationReport {
    /// Schema version found in the file.
    pub source_version: u32,
    /// Schema version of the loaded document (always [`FORMAT_VERSION`]).
    pub target_version: u32,
    /// Steps applied, in order; empty when the file was already current.
    pub steps: Vec<MigrationStep>,
    /// Number of unknown fields (document, person and link level) kept
    /// for the next save.
    pub preserved_unknown_fields: usize,
}

impl MigrationReport {
    /// Whether the file used an older schema and was migrated in memory.
    /// Saving it writes the current schema (after keeping a pre-migration
    /// copy, see [`pre_migration_backup_path`]).
    pub fn migrated(&self) -> bool {
        self.source_version < self.target_version
    }
}

/// A step that upgrades a raw JSON document from schema `from` to
/// `from + 1`. The pipeline stamps the new version afterwards.
struct Migration {
    from: u32,
    summary: &'static str,
    apply: fn(&mut Map<String, Value>),
}

/// Every migration step, one per supported old version, in order.
const MIGRATIONS: &[Migration] = &[Migration {
    from: 1,
    summary: "schema 2 guarantees that unknown fields are preserved; \
              version 1 content carries over unchanged",
    apply: migrate_v1_to_v2,
}];

/// Version 2 has the same records as version 1; what changed is the
/// contract: readers must preserve fields they do not understand instead of
/// dropping them (Lineage 0.4.0 and earlier, which wrote version 1, dropped
/// them). Nothing in a version 1 document needs rewriting, and any extra
/// fields it happens to hold are kept like any other unknown field.
fn migrate_v1_to_v2(_doc: &mut Map<String, Value>) {}

/// Runs every step from `source` up to [`FORMAT_VERSION`] on `doc`.
fn migrate(doc: &mut Map<String, Value>, source: u32) -> Vec<MigrationStep> {
    let mut steps = Vec::new();
    let mut version = source;
    while version < FORMAT_VERSION {
        let m = MIGRATIONS
            .iter()
            .find(|m| m.from == version)
            .expect("a migration step exists for every supported version");
        (m.apply)(doc);
        version += 1;
        doc.insert("version".into(), Value::from(version));
        steps.push(MigrationStep {
            from: m.from,
            to: version,
            summary: m.summary.to_owned(),
        });
    }
    steps
}

/// Reads and checks the `version` field before anything else is parsed,
/// so a newer file is recognised even if its records changed shape.
fn read_version(doc: &Map<String, Value>) -> Result<u32, FileError> {
    let Some(raw) = doc.get("version") else {
        return Err(FileError::Invalid("missing format version".into()));
    };
    match raw.as_u64() {
        // Versions start at 1, so 0 can only be damage, never a newer Lineage.
        Some(0) => Err(FileError::Invalid("format version 0 is not valid".into())),
        Some(v) if v > u64::from(FORMAT_VERSION) => Err(FileError::UnsupportedVersion(
            u32::try_from(v).unwrap_or(u32::MAX),
        )),
        Some(v) if v < u64::from(MIN_SUPPORTED_VERSION) => {
            Err(FileError::UnsupportedVersion(v as u32))
        }
        Some(v) => Ok(v as u32),
        None => Err(FileError::Invalid(format!(
            "format version must be a positive integer, found {raw}"
        ))),
    }
}

// ----- on-disk representation --------------------------------------------

#[derive(Serialize, Deserialize)]
struct ParentLink {
    parent: PersonId,
    child: PersonId,
    #[serde(flatten)]
    extensions: Extensions,
}

/// Marriage fields are omitted when empty, so files without marriage
/// details are byte-identical to those written before they existed.
#[derive(Serialize, Deserialize)]
struct PartnerLink {
    a: PersonId,
    b: PersonId,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    marriage_date: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    marriage_place: String,
    #[serde(flatten)]
    extensions: Extensions,
}

/// Unknown keys at each level land in the `extensions` maps (which must
/// stay the last field) and are written back after the known ones.
#[derive(Serialize, Deserialize)]
struct FileRepr {
    format: String,
    version: u32,
    #[serde(default)]
    next_id: u64,
    #[serde(default)]
    people: Vec<Person>,
    #[serde(default)]
    parent_child: Vec<ParentLink>,
    #[serde(default)]
    partners: Vec<PartnerLink>,
    /// The Home Person anchor. Omitted when unset, so a tree without one
    /// is written exactly as before this field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    home_person: Option<PersonId>,
    #[serde(flatten)]
    extensions: Extensions,
}

impl FileRepr {
    fn unknown_field_count(&self) -> usize {
        self.extensions.len()
            + self
                .people
                .iter()
                .map(|p| p.extensions().len())
                .sum::<usize>()
            + self
                .parent_child
                .iter()
                .map(|l| l.extensions.len())
                .sum::<usize>()
            + self
                .partners
                .iter()
                .map(|l| l.extensions.len())
                .sum::<usize>()
    }

    fn into_document(self) -> Result<TreeDocument, FileError> {
        let mut ext = DocumentExtensions {
            document: self.extensions,
            ..DocumentExtensions::default()
        };
        let mut parent_child = Vec::with_capacity(self.parent_child.len());
        for l in self.parent_child {
            ext.parent_links.insert((l.parent, l.child), l.extensions);
            parent_child.push((l.parent, l.child));
        }
        let mut partners = Vec::with_capacity(self.partners.len());
        for l in self.partners {
            let key = if l.a <= l.b { (l.a, l.b) } else { (l.b, l.a) };
            ext.partner_links.insert(
                key,
                PartnerLinkExtensions {
                    a: l.a,
                    b: l.b,
                    fields: l.extensions,
                },
            );
            let marriage = MarriageData {
                date: l.marriage_date,
                place: l.marriage_place,
            };
            partners.push((l.a, l.b, marriage));
        }
        let mut doc = TreeDocument::from_parts(
            self.next_id,
            self.people,
            parent_child,
            partners,
            self.home_person,
        )
        .map_err(FileError::Invalid)?;
        doc.set_extensions(ext);
        Ok(doc)
    }
}

/// Serialises a document to pretty JSON in the current schema
/// ([`FORMAT_VERSION`]), including any preserved unknown fields. Output is
/// deterministic.
pub fn to_json(doc: &TreeDocument) -> String {
    let repr = FileRepr {
        format: FORMAT_TAG.to_owned(),
        version: FORMAT_VERSION,
        next_id: doc.next_id(),
        people: doc.people().cloned().collect(),
        home_person: doc.home_person(),
        parent_child: doc
            .parent_child_links()
            .map(|(parent, child)| ParentLink {
                parent,
                child,
                extensions: doc
                    .parent_link_extensions(parent, child)
                    .cloned()
                    .unwrap_or_default(),
            })
            .collect(),
        partners: doc
            .partner_links()
            .map(|(lo, hi)| {
                let m = doc.marriage(lo, hi).cloned().unwrap_or_default();
                // Keep the file's endpoint order for links with unknown
                // fields, which may refer to `a` / `b` by position.
                let (a, b) = doc.partner_link_endpoints(lo, hi).unwrap_or((lo, hi));
                PartnerLink {
                    a,
                    b,
                    marriage_date: m.date,
                    marriage_place: m.place,
                    extensions: doc
                        .partner_link_extensions(a, b)
                        .cloned()
                        .unwrap_or_default(),
                }
            })
            .collect(),
        extensions: doc.extensions().clone(),
    };
    serde_json::to_string_pretty(&repr).expect("document serialisation cannot fail")
}

/// Parses and validates a document from JSON of any supported schema
/// version, migrating older ones in memory.
pub fn from_json(json: &str) -> Result<TreeDocument, FileError> {
    from_json_with_report(json).map(|(doc, _)| doc)
}

/// Like [`from_json`], also reporting which schema the JSON used and the
/// migration steps applied to it.
pub fn from_json_with_report(json: &str) -> Result<(TreeDocument, MigrationReport), FileError> {
    let value: Value = serde_json::from_str(json)?;
    let Value::Object(mut map) = value else {
        return Err(FileError::NotLineage);
    };
    if map.get("format").and_then(Value::as_str) != Some(FORMAT_TAG) {
        return Err(FileError::NotLineage);
    }
    let source_version = read_version(&map)?;
    let steps = migrate(&mut map, source_version);
    let repr: FileRepr = serde_json::from_value(Value::Object(map))?;
    debug_assert_eq!(repr.version, FORMAT_VERSION);
    let report = MigrationReport {
        source_version,
        target_version: FORMAT_VERSION,
        steps,
        preserved_unknown_fields: repr.unknown_field_count(),
    };
    Ok((repr.into_document()?, report))
}

// ----- saving --------------------------------------------------------------

/// What [`save_with_report`] preserved before overwriting a file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SaveReport {
    /// The standard backup written from the previous contents, if a tree
    /// was overwritten.
    pub backup: Option<PathBuf>,
    /// Schema version of the overwritten file, when it was older than
    /// [`FORMAT_VERSION`] (the save upgraded it).
    pub upgraded_from: Option<u32>,
    /// Where the pre-upgrade original is kept, when the save upgraded it.
    pub pre_migration_backup: Option<PathBuf>,
    /// Whether this save wrote [`SaveReport::pre_migration_backup`]; false
    /// when an earlier copy already existed and was left untouched.
    pub pre_migration_backup_created: bool,
}

/// Atomically writes `doc` to `path`.
///
/// If `path` already holds a Lineage tree, its previous contents are first
/// preserved atomically at [`backup_path`] and, if it used an older schema,
/// also at [`pre_migration_backup_path`] (only if no such copy exists yet);
/// if either fails, nothing is written. A first save (no existing file)
/// creates no backup, and an existing file that is not a readable tree
/// leaves any earlier backup untouched, so saving over a corrupt file
/// cannot destroy the last good copy. A file from a newer schema is never
/// overwritten: the save fails with [`FileError::WouldDowngrade`].
pub fn save(doc: &TreeDocument, path: &Path) -> Result<(), FileError> {
    save_with_report(doc, path).map(|_| ())
}

/// Like [`save`], also reporting which backups were written.
pub fn save_with_report(doc: &TreeDocument, path: &Path) -> Result<SaveReport, FileError> {
    save_with_assets(doc, path, || Ok(()))
}

/// Ensure the destination is safe to overwrite before touching its sidecar,
/// and write assets before publishing the JSON that references them.
pub(crate) fn save_with_assets(
    doc: &TreeDocument,
    path: &Path,
    write_assets: impl FnOnce() -> io::Result<()>,
) -> Result<SaveReport, FileError> {
    let mut json = to_json(doc);
    json.push('\n');
    let report = preserve_backups(path, write_assets)?;
    write_atomic(path, json.as_bytes())?;
    Ok(report)
}

/// Upgrades the file at `path` to [`FORMAT_VERSION`] in place, keeping the
/// original at [`pre_migration_backup_path`] (and the usual backup). A file
/// already at the current version is left untouched, so running this twice
/// is harmless.
pub fn migrate_file(path: &Path) -> Result<MigrationReport, FileError> {
    let (doc, report) = load_with_report(path)?;
    if report.migrated() {
        save(&doc, path)?;
    }
    Ok(report)
}

/// How the file about to be overwritten is treated.
enum Existing {
    /// A readable tree of this schema version.
    Tree(u32),
    /// A tree from a newer schema: must not be overwritten.
    Newer(u32),
    /// Unreadable: not worth backing up over a good backup.
    Damaged,
}

fn classify(bytes: &[u8]) -> Existing {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Existing::Damaged;
    };
    match from_json_with_report(text) {
        Ok((_, report)) => Existing::Tree(report.source_version),
        Err(FileError::UnsupportedVersion(v)) if v > FORMAT_VERSION => Existing::Newer(v),
        Err(_) => Existing::Damaged,
    }
}

/// Refuses newer trees before writing assets, and updates backups only
/// when all asset writes have succeeded.
fn preserve_backups(
    path: &Path,
    write_assets: impl FnOnce() -> io::Result<()>,
) -> Result<SaveReport, FileError> {
    let previous = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e.into()),
    };
    let existing = classify(&previous);
    if let Existing::Newer(v) = existing {
        return Err(FileError::WouldDowngrade(v));
    }
    write_assets()?;
    let Existing::Tree(version) = existing else {
        return Ok(SaveReport::default());
    };
    let mut report = SaveReport::default();
    if version < FORMAT_VERSION {
        let original = pre_migration_backup_path(path, version);
        report.pre_migration_backup_created = write_atomic_new(&original, &previous)?;
        report.upgraded_from = Some(version);
        report.pre_migration_backup = Some(original);
    }
    let backup = backup_path(path);
    write_atomic(&backup, &previous)?;
    report.backup = Some(backup);
    Ok(report)
}

fn temp_file_beside(path: &Path, bytes: &[u8]) -> io::Result<tempfile::NamedTempFile> {
    let dir = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let mut tmp = tempfile::Builder::new()
        .prefix(".lineage-save-")
        .suffix(".tmp")
        .tempfile_in(dir)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    Ok(tmp)
}

/// Writes `bytes` to a temporary file next to `path`, syncs it, then
/// renames it over `path`, so readers never see a partial file.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    temp_file_beside(path, bytes)?
        .persist(path)
        .map_err(|e| e.error)?;
    Ok(())
}

/// Like [`write_atomic`], but never replaces an existing `path`. Returns
/// whether the file was written (false: something already exists there).
pub(crate) fn write_atomic_new(path: &Path, bytes: &[u8]) -> io::Result<bool> {
    if path.exists() {
        return Ok(false);
    }
    match temp_file_beside(path, bytes)?.persist_noclobber(path) {
        Ok(_) => Ok(true),
        Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e.error),
    }
}

// ----- loading ---------------------------------------------------------------

/// Reads and validates a document from `path`, migrating an older schema
/// in memory (the file itself is not changed).
pub fn load(path: &Path) -> Result<TreeDocument, FileError> {
    load_with_report(path).map(|(doc, _)| doc)
}

/// Like [`load`], also reporting the file's schema version and the
/// migration steps applied.
pub fn load_with_report(path: &Path) -> Result<(TreeDocument, MigrationReport), FileError> {
    let text = fs::read_to_string(path)?;
    from_json_with_report(&text)
}

/// Reads and validates the backup kept for the tree at `path`.
pub fn load_backup(path: &Path) -> Result<TreeDocument, FileError> {
    load(&backup_path(path))
}

/// A tree read from the backup because its primary file could not be.
#[derive(Debug)]
pub struct BackupRecovery {
    /// The backup file the document was read from.
    pub backup_path: PathBuf,
    /// The document as it was before the last save.
    pub document: TreeDocument,
}

/// If `error` (from loading `path`) means the primary file is damaged and
/// a valid backup exists, returns the backup's document. The backup is
/// only read; nothing on disk changes.
pub fn recover_from_backup(path: &Path, error: &FileError) -> Option<BackupRecovery> {
    if !error.is_recoverable() {
        return None;
    }
    let backup_path = backup_path(path);
    let document = load(&backup_path).ok()?;
    Some(BackupRecovery {
        backup_path,
        document,
    })
}

/// Result of [`load_or_recover`].
#[derive(Debug)]
pub enum LoadOutcome {
    /// The primary file loaded normally.
    Loaded(TreeDocument),
    /// The primary file was damaged; the document came from its backup.
    Recovered {
        recovery: BackupRecovery,
        /// Why the primary file could not be loaded.
        primary_error: FileError,
    },
}

impl LoadOutcome {
    /// The loaded document, wherever it came from.
    pub fn document(&self) -> &TreeDocument {
        match self {
            LoadOutcome::Loaded(doc) => doc,
            LoadOutcome::Recovered { recovery, .. } => &recovery.document,
        }
    }

    pub fn into_document(self) -> TreeDocument {
        match self {
            LoadOutcome::Loaded(doc) => doc,
            LoadOutcome::Recovered { recovery, .. } => recovery.document,
        }
    }
}

/// Loads `path`, falling back to its backup when the primary file is
/// damaged. The outcome says which was used; if neither loads, the
/// primary file's error is returned.
pub fn load_or_recover(path: &Path) -> Result<LoadOutcome, FileError> {
    match load(path) {
        Ok(doc) => Ok(LoadOutcome::Loaded(doc)),
        Err(primary_error) => match recover_from_backup(path, &primary_error) {
            Some(recovery) => Ok(LoadOutcome::Recovered {
                recovery,
                primary_error,
            }),
            None => Err(primary_error),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::PersonData;

    fn sample() -> TreeDocument {
        let mut d = TreeDocument::new();
        let a = d
            .add_person(PersonData {
                name: "Ada \"Quoted\" Lovelace".into(),
                birth: "1815-12-10".into(),
                death: "1852".into(),
                notes: "Line one\nLine two — ünïcödé".into(),
                birth_place: "London, England".into(),
                death_place: "Marylebone\n“London”".into(),
                ..PersonData::default()
            })
            .unwrap();
        let b = d.add_partner(a, PersonData::named("William")).unwrap();
        d.set_marriage(
            a,
            b,
            MarriageData {
                date: "8 JUL 1835".into(),
                place: "Fordhook, Ealing".into(),
            },
        )
        .unwrap();
        let c = d.add_child(a, PersonData::named("Byron")).unwrap();
        d.add_parent(a, PersonData::named("Annabella")).unwrap();
        let gone = d.add_person(PersonData::named("Temp")).unwrap();
        d.delete_person(gone).unwrap();
        let _ = (b, c);
        d
    }

    #[test]
    fn json_round_trip_preserves_everything() {
        let d = sample();
        let json = to_json(&d);
        let back = from_json(&json).unwrap();
        assert_eq!(back, d);
        assert_eq!(to_json(&back), json, "serialisation is deterministic");
    }

    #[test]
    fn next_id_survives_round_trip_so_deleted_ids_are_not_reused() {
        let d = sample();
        let mut back = from_json(&to_json(&d)).unwrap();
        let new = back.add_person(PersonData::named("New")).unwrap();
        assert_eq!(new, PersonId(6));
    }

    #[test]
    fn save_and_load_file_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("family.lineage");
        let d = sample();
        save(&d, &path).unwrap();
        assert_eq!(load(&path).unwrap(), d);

        // Overwrite with a different document.
        let mut d2 = d.clone();
        d2.add_person(PersonData::named("Extra")).unwrap();
        save(&d2, &path).unwrap();
        assert_eq!(load(&path).unwrap(), d2);

        // No temp files left behind; the previous version is the backup.
        assert_eq!(
            dir_names(dir.path()),
            vec![
                "family.lineage".to_string(),
                "family.lineage.bak".to_string()
            ]
        );
    }

    fn dir_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn backup_path_appends_bak_to_the_file_name() {
        assert_eq!(
            backup_path(Path::new("/a/b/family.lineage")),
            PathBuf::from("/a/b/family.lineage.bak")
        );
        assert_eq!(
            backup_path(Path::new("tree.lineage")),
            PathBuf::from("tree.lineage.bak")
        );
        assert_eq!(
            backup_path(Path::new("no-extension")),
            PathBuf::from("no-extension.bak")
        );
    }

    #[test]
    fn first_save_creates_no_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new.lineage");
        save(&sample(), &path).unwrap();
        assert!(!backup_path(&path).exists());
        assert_eq!(dir_names(dir.path()), vec!["new.lineage".to_string()]);
    }

    #[test]
    fn saving_over_a_tree_backs_up_the_previous_version_each_time() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("family.lineage");
        let v1 = sample();
        save(&v1, &path).unwrap();
        let v1_bytes = fs::read(&path).unwrap();

        let mut v2 = v1.clone();
        v2.add_person(PersonData::named("Second")).unwrap();
        save(&v2, &path).unwrap();
        assert_eq!(
            fs::read(backup_path(&path)).unwrap(),
            v1_bytes,
            "exact copy"
        );
        assert_eq!(load_backup(&path).unwrap(), v1);
        assert_eq!(load(&path).unwrap(), v2);

        // The backup follows along: it always holds the version before the
        // current one.
        let mut v3 = v2.clone();
        v3.add_person(PersonData::named("Third")).unwrap();
        save(&v3, &path).unwrap();
        assert_eq!(load_backup(&path).unwrap(), v2);
        assert_eq!(load(&path).unwrap(), v3);
        assert_eq!(
            dir_names(dir.path()),
            vec![
                "family.lineage".to_string(),
                "family.lineage.bak".to_string()
            ]
        );
    }

    #[test]
    fn saving_over_a_corrupt_file_keeps_the_last_good_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("family.lineage");
        let v1 = sample();
        save(&v1, &path).unwrap();
        save(&v1, &path).unwrap(); // backup = v1
        fs::write(&path, "{ truncated").unwrap();

        let mut v2 = v1.clone();
        v2.add_person(PersonData::named("Fixed")).unwrap();
        save(&v2, &path).unwrap();
        assert_eq!(load(&path).unwrap(), v2);
        assert_eq!(load_backup(&path).unwrap(), v1, "garbage not backed up");

        // A non-tree file with no earlier backup gets none either.
        let other = dir.path().join("other.lineage");
        fs::write(&other, [0xff, 0xfe, 0x00]).unwrap();
        save(&v2, &other).unwrap();
        assert!(!backup_path(&other).exists());
    }

    #[test]
    fn a_newer_format_file_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("future.lineage");
        let future = r#"{"format":"lineage","version":99}"#;
        fs::write(&path, future).unwrap();
        let err = save(&sample(), &path).unwrap_err();
        assert!(matches!(err, FileError::WouldDowngrade(99)), "{err:?}");
        assert!(!err.is_recoverable());
        assert!(
            err.to_string().contains("newer version of Lineage"),
            "{err}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), future, "untouched");
        assert_eq!(dir_names(dir.path()), vec!["future.lineage".to_string()]);
    }

    #[test]
    fn saving_over_a_v1_file_keeps_the_original_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.lineage");
        let v1 = r#"{"format":"lineage","version":1,"people":[{"id":1,"name":"A"}]}"#;
        fs::write(&path, v1).unwrap();
        let doc = load(&path).unwrap();

        let report = save_with_report(&doc, &path).unwrap();
        let original = pre_migration_backup_path(&path, 1);
        assert_eq!(original, dir.path().join("old.lineage.v1.bak"));
        assert_eq!(
            report,
            SaveReport {
                backup: Some(backup_path(&path)),
                upgraded_from: Some(1),
                pre_migration_backup: Some(original.clone()),
                pre_migration_backup_created: true,
            }
        );
        assert_eq!(fs::read_to_string(&original).unwrap(), v1);
        assert_eq!(fs::read_to_string(backup_path(&path)).unwrap(), v1);
        let (_, r) = load_with_report(&path).unwrap();
        assert_eq!(r.source_version, FORMAT_VERSION);

        // Later saves are ordinary: no new pre-migration copy.
        let report = save_with_report(&doc, &path).unwrap();
        assert_eq!(report.upgraded_from, None);
        assert_eq!(report.pre_migration_backup, None);
        assert_eq!(fs::read_to_string(&original).unwrap(), v1);

        // An existing pre-migration copy is never clobbered.
        fs::write(&path, v1.replace("\"A\"", "\"B\"")).unwrap();
        let report = save_with_report(&doc, &path).unwrap();
        assert_eq!(report.upgraded_from, Some(1));
        assert_eq!(report.pre_migration_backup.as_ref(), Some(&original));
        assert!(!report.pre_migration_backup_created);
        assert_eq!(fs::read_to_string(&original).unwrap(), v1);
    }

    #[test]
    fn migration_pipeline_covers_every_supported_version() {
        for v in MIN_SUPPORTED_VERSION..FORMAT_VERSION {
            assert_eq!(
                MIGRATIONS.iter().filter(|m| m.from == v).count(),
                1,
                "exactly one step from version {v}"
            );
        }
        assert!(MIGRATIONS
            .iter()
            .all(|m| (MIN_SUPPORTED_VERSION..FORMAT_VERSION).contains(&m.from)));
        let mut doc = Map::new();
        let steps = migrate(&mut doc, MIN_SUPPORTED_VERSION);
        assert_eq!(steps.len() as u32, FORMAT_VERSION - MIN_SUPPORTED_VERSION);
        assert_eq!(doc["version"], Value::from(FORMAT_VERSION));
        assert!(migrate(&mut doc, FORMAT_VERSION).is_empty());
    }

    #[test]
    fn version_is_checked_before_the_records_are_parsed() {
        // A future file whose records no longer fit today's shape is still
        // reported as newer (not as damage that a backup could replace).
        let err =
            from_json(r#"{"format":"lineage","version":3,"people":{"new":"shape"}}"#).unwrap_err();
        assert!(matches!(err, FileError::UnsupportedVersion(3)), "{err:?}");
        assert!(!err.is_recoverable());
        assert!(err.to_string().contains("Update Lineage"), "{err}");
        for bad in [
            r#"{"format":"lineage"}"#,
            r#"{"format":"lineage","version":"2"}"#,
            r#"{"format":"lineage","version":-1}"#,
            r#"{"format":"lineage","version":1.5}"#,
        ] {
            let err = from_json(bad).unwrap_err();
            assert!(matches!(err, FileError::Invalid(_)), "{bad}: {err:?}");
            assert!(err.is_recoverable());
        }
        assert!(matches!(
            from_json(r#"{"format":"lineage","version":99999999999}"#),
            Err(FileError::UnsupportedVersion(u32::MAX))
        ));
        assert!(matches!(from_json("[1]"), Err(FileError::NotLineage)));
    }

    #[test]
    fn report_says_whether_the_file_was_migrated() {
        let (_, r) = from_json_with_report(r#"{"format":"lineage","version":1}"#).unwrap();
        assert!(r.migrated());
        assert_eq!((r.source_version, r.target_version), (1, FORMAT_VERSION));
        assert_eq!(r.steps.len(), 1);
        assert_eq!((r.steps[0].from, r.steps[0].to), (1, 2));
        assert_eq!(r.preserved_unknown_fields, 0);
        let (_, r) = from_json_with_report(&to_json(&sample())).unwrap();
        assert!(!r.migrated());
        assert!(r.steps.is_empty());
    }

    #[test]
    fn unknown_fields_survive_load_and_save_at_every_level() {
        let json = r#"{"format":"lineage","version":2,"next_id":2,
            "people":[{"id":1,"name":"A","dna":{"haplogroup":"R1b"}},{"id":2,"name":"B"}],
            "parent_child":[{"parent":1,"child":2,"kind":"adopted"}],
            "partners":[],
            "sources":[{"id":"S1","title":"Parish register"}]}"#;
        let (d, r) = from_json_with_report(json).unwrap();
        assert_eq!(r.preserved_unknown_fields, 3);
        assert_eq!(d.extensions()["sources"][0]["id"], "S1");
        assert_eq!(
            d.person(PersonId(1)).unwrap().extensions()["dna"]["haplogroup"],
            "R1b"
        );
        assert_eq!(
            d.parent_link_extensions(PersonId(1), PersonId(2)).unwrap()["kind"],
            "adopted"
        );
        let out = to_json(&d);
        let back = from_json(&out).unwrap();
        assert_eq!(back, d);
        assert_eq!(to_json(&back), out);

        // Editing keeps them; removing the link drops the link's fields only.
        let mut e = back.clone();
        e.person_data_mut(PersonId(1)).unwrap().notes = "edited".into();
        assert_eq!(e.person(PersonId(1)).unwrap().extensions().len(), 1);
        assert!(e.unlink_parent(PersonId(1), PersonId(2)));
        assert!(e.parent_link_extensions(PersonId(1), PersonId(2)).is_none());
        e.link_parent(PersonId(1), PersonId(2)).unwrap();
        assert!(e.parent_link_extensions(PersonId(1), PersonId(2)).is_none());
        assert!(!to_json(&e).contains("adopted"));
        assert!(to_json(&e).contains("Parish register"));
    }

    #[test]
    fn partner_link_unknown_fields_keep_the_file_endpoint_order() {
        let json = r#"{"format":"lineage","version":2,
            "people":[{"id":1,"name":"A"},{"id":2,"name":"B"},{"id":3,"name":"C"}],
            "partners":[{"a":2,"b":1,"marriage_date":"1900","witnesses":["X"]}]}"#;
        let mut d = from_json(json).unwrap();
        assert_eq!(
            d.partner_link_extensions(PersonId(1), PersonId(2)).unwrap()["witnesses"][0],
            "X"
        );
        assert_eq!(
            d.partner_link_extensions(PersonId(2), PersonId(1)),
            d.partner_link_extensions(PersonId(1), PersonId(2))
        );
        let out = to_json(&d);
        assert!(out.contains("\"witnesses\""), "{out}");
        assert_eq!(
            d.partner_link_endpoints(PersonId(1), PersonId(2)),
            Some((PersonId(2), PersonId(1))),
            "file order kept for a link with unknown fields"
        );
        assert!(out.contains("\"a\": 2,\n      \"b\": 1,"), "{out}");
        assert_eq!(from_json(&out).unwrap(), d);
        d.delete_person(PersonId(2)).unwrap();
        assert!(!to_json(&d).contains("witnesses"));
    }

    #[test]
    fn format_version_zero_is_damage_not_a_newer_file() {
        let zero = r#"{"format":"lineage","version":0,"people":[{"id":1,"name":"A"}]}"#;
        let err = from_json(zero).unwrap_err();
        assert!(matches!(err, FileError::Invalid(_)), "{err:?}");
        assert!(err.is_recoverable());
        assert!(FileError::UnsupportedVersion(0).is_recoverable());
        assert!(!FileError::UnsupportedVersion(FORMAT_VERSION + 1).is_recoverable());

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("family.lineage");
        let v1 = sample();
        save(&v1, &path).unwrap();
        save(&v1, &path).unwrap(); // backup = v1
        fs::write(&path, zero).unwrap();

        // Opening recovers from the backup.
        match load_or_recover(&path).unwrap() {
            LoadOutcome::Recovered {
                recovery,
                primary_error,
            } => {
                assert_eq!(recovery.document, v1);
                assert!(matches!(primary_error, FileError::Invalid(_)));
            }
            other => panic!("expected recovery, got {other:?}"),
        }

        // Saving over it keeps the good backup instead of copying the
        // damaged file over it.
        let mut v2 = v1.clone();
        v2.add_person(PersonData::named("Fixed")).unwrap();
        save(&v2, &path).unwrap();
        assert_eq!(load(&path).unwrap(), v2);
        assert_eq!(load_backup(&path).unwrap(), v1);
    }

    #[test]
    fn failed_backup_aborts_the_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("family.lineage");
        let v1 = sample();
        save(&v1, &path).unwrap();
        // A directory where the backup should go makes the backup fail.
        fs::create_dir(backup_path(&path)).unwrap();
        let mut v2 = v1.clone();
        v2.add_person(PersonData::named("Never")).unwrap();
        assert!(matches!(save(&v2, &path), Err(FileError::Io(_))));
        assert_eq!(load(&path).unwrap(), v1, "primary untouched");
    }

    #[test]
    fn corrupt_primary_recovers_from_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("family.lineage");
        let v1 = sample();
        save(&v1, &path).unwrap();
        let mut v2 = v1.clone();
        v2.add_person(PersonData::named("Latest")).unwrap();
        save(&v2, &path).unwrap();

        // Healthy primary: loaded as-is.
        assert!(matches!(load_or_recover(&path).unwrap(), LoadOutcome::Loaded(d) if d == v2));

        fs::write(&path, "not json at all").unwrap();
        let err = load(&path).unwrap_err();
        assert!(err.is_recoverable());
        let r = recover_from_backup(&path, &err).unwrap();
        assert_eq!(r.backup_path, backup_path(&path));
        assert_eq!(r.document, v1);
        match load_or_recover(&path).unwrap() {
            LoadOutcome::Recovered {
                recovery,
                primary_error,
            } => {
                assert_eq!(recovery.document, v1);
                assert!(matches!(primary_error, FileError::Json(_)));
            }
            other => panic!("expected recovery, got {other:?}"),
        }
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "not json at all",
            "recovery only reads"
        );

        // Invalid tree and non-UTF-8 bytes recover too.
        fs::write(
            &path,
            r#"{"format":"lineage","version":1,"partners":[{"a":1,"b":2}]}"#,
        )
        .unwrap();
        assert_eq!(load_or_recover(&path).unwrap().into_document(), v1);
        fs::write(&path, [0xff, 0xfe]).unwrap();
        assert_eq!(load_or_recover(&path).unwrap().document(), &v1);
    }

    #[test]
    fn recovery_is_not_offered_without_a_usable_backup_or_for_newer_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("family.lineage");

        // Corrupt primary, no backup.
        fs::write(&path, "garbage").unwrap();
        assert!(matches!(load_or_recover(&path), Err(FileError::Json(_))));

        // Corrupt primary, corrupt backup: the primary's error is reported.
        fs::write(backup_path(&path), "also garbage").unwrap();
        assert!(matches!(load_or_recover(&path), Err(FileError::Json(_))));

        // Valid backup, but the primary is from a newer Lineage (not
        // damaged) or missing: no recovery.
        save(&sample(), &backup_path(&path)).unwrap();
        fs::write(&path, r#"{"format":"lineage","version":99}"#).unwrap();
        let err = load(&path).unwrap_err();
        assert!(!err.is_recoverable());
        assert!(recover_from_backup(&path, &err).is_none());
        assert!(matches!(
            load_or_recover(&path),
            Err(FileError::UnsupportedVersion(99))
        ));
        let gone = dir.path().join("gone.lineage");
        save(&sample(), &backup_path(&gone)).unwrap();
        assert!(matches!(load_or_recover(&gone), Err(FileError::Io(_))));
    }

    #[test]
    fn save_to_missing_directory_fails_without_touching_anything() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nope").join("x.lineage");
        assert!(matches!(save(&sample(), &path), Err(FileError::Io(_))));
        assert!(!path.exists());
    }

    #[test]
    fn load_rejects_bad_input() {
        assert!(matches!(from_json("not json"), Err(FileError::Json(_))));
        assert!(matches!(from_json("{}"), Err(FileError::NotLineage)));
        assert!(matches!(
            from_json(r#"{"format":"other","version":1}"#),
            Err(FileError::NotLineage)
        ));
        assert!(matches!(
            from_json(r#"{"format":"lineage","version":99}"#),
            Err(FileError::UnsupportedVersion(99))
        ));
        let cyclic = r#"{"format":"lineage","version":1,
            "people":[{"id":1,"name":"A"},{"id":2,"name":"B"}],
            "parent_child":[{"parent":1,"child":2},{"parent":2,"child":1}]}"#;
        assert!(matches!(from_json(cyclic), Err(FileError::Invalid(_))));
        let dangling = r#"{"format":"lineage","version":1,
            "people":[{"id":1,"name":"A"}],
            "partners":[{"a":1,"b":3}]}"#;
        assert!(matches!(from_json(dangling), Err(FileError::Invalid(_))));
        // A partners B, A parent of C, C parent of B: partners would be
        // grandparent and grandchild. Rejected regardless of link order.
        let indirect = r#"{"format":"lineage","version":1,
            "people":[{"id":1,"name":"A"},{"id":2,"name":"B"},{"id":3,"name":"C"}],
            "parent_child":[{"parent":1,"child":3},{"parent":3,"child":2}],
            "partners":[{"a":1,"b":2}]}"#;
        assert!(matches!(from_json(indirect), Err(FileError::Invalid(_))));
        assert!(matches!(
            load(Path::new("/definitely/not/here.lineage")),
            Err(FileError::Io(_))
        ));
    }

    #[test]
    fn id_space_boundary_save_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("edge.lineage");

        // next_id = u64::MAX - 1: one id left; the document saves and reloads.
        let json = format!(
            r#"{{"format":"lineage","version":1,"next_id":{},"people":[{{"id":1,"name":"A"}}]}}"#,
            u64::MAX - 1
        );
        let mut d = from_json(&json).unwrap();
        save(&d, &path).unwrap();
        assert_eq!(load(&path).unwrap(), d);

        // Allocate the very last id (u64::MAX); still saves and reloads.
        let a = PersonId(1);
        let last = d.add_partner(a, PersonData::named("Last")).unwrap();
        assert_eq!(last, PersonId(u64::MAX));
        save(&d, &path).unwrap();
        let mut back = load(&path).unwrap();
        assert_eq!(back, d);
        assert_eq!(back.partners_of(a), vec![last]);

        // The reloaded, exhausted document refuses further allocation and
        // is left unchanged, and it can still be edited and saved again.
        assert_eq!(
            back.add_person(PersonData::named("x")),
            Err(crate::model::TreeError::IdsExhausted)
        );
        assert_eq!(back, d);
        back.person_data_mut(last).unwrap().notes = "edited".into();
        save(&back, &path).unwrap();
        assert_eq!(load(&path).unwrap(), back);
    }

    #[test]
    fn files_without_places_or_marriages_load_and_save_byte_identically() {
        // A file written before places and marriage details existed.
        let old = r#"{
  "format": "lineage",
  "version": 1,
  "next_id": 2,
  "people": [
    {
      "id": 1,
      "name": "A",
      "birth": "1900",
      "death": "",
      "notes": ""
    },
    {
      "id": 2,
      "name": "B",
      "birth": "",
      "death": "",
      "notes": ""
    }
  ],
  "parent_child": [],
  "partners": [
    {
      "a": 1,
      "b": 2
    }
  ]
}"#;
        let d = from_json(old).unwrap();
        let p = d.person(PersonId(1)).unwrap();
        assert_eq!(
            (p.data.birth_place.as_str(), p.data.death_place.as_str()),
            ("", "")
        );
        assert_eq!(
            d.marriage(PersonId(1), PersonId(2)),
            Some(&MarriageData::default())
        );
        // Saved in the current schema; nothing else changes.
        assert_eq!(
            to_json(&d),
            old.replace(
                "\"version\": 1,",
                &format!("\"version\": {FORMAT_VERSION},")
            ),
            "no new keys appear when unused"
        );
    }

    #[test]
    fn places_and_marriage_details_are_saved_and_reloaded() {
        let d = sample();
        let json = to_json(&d);
        assert!(json.contains("\"birth_place\": \"London, England\""));
        assert!(json.contains("\"marriage_date\": \"8 JUL 1835\""));
        assert!(json.contains("\"marriage_place\": \"Fordhook, Ealing\""));
        let back = from_json(&json).unwrap();
        let m = back.marriage(PersonId(2), PersonId(1)).unwrap();
        assert_eq!(m.place, "Fordhook, Ealing");
        assert_eq!(
            back.person(PersonId(1)).unwrap().data.death_place,
            "Marylebone\n“London”"
        );

        // Marriage details on a link that is not a valid partnership still
        // fail validation like any other bad link.
        let bad = r#"{"format":"lineage","version":1,
            "people":[{"id":1,"name":"A"}],
            "partners":[{"a":1,"b":1,"marriage_date":"1900"}]}"#;
        assert!(matches!(from_json(bad), Err(FileError::Invalid(_))));
    }

    #[test]
    fn name_parts_are_saved_only_when_overridden() {
        let mut d = sample();
        let plain = to_json(&d);
        assert!(!plain.contains("name_parts"), "no key without an override");
        d.person_data_mut(PersonId(1))
            .unwrap()
            .set_name_part(crate::NamePart::Prefix, "Countess");
        let json = to_json(&d);
        assert!(json.contains(
            "\"name_parts\": {\n        \"prefix\": \"Countess\",\n        \"given\": \"Ada \\\"Quoted\\\"\",\n        \"surname\": \"Lovelace\"\n      }"
        ), "{json}");
        let back = from_json(&json).unwrap();
        assert_eq!(back, d);
        assert_eq!(
            back.person(PersonId(1)).unwrap().data.name,
            "Countess Ada \"Quoted\" Lovelace"
        );
        assert_eq!(to_json(&back), json);
    }

    #[test]
    fn minimal_file_loads_with_defaults() {
        let d = from_json(r#"{"format":"lineage","version":1,"people":[{"id":3,"name":"Solo"}]}"#)
            .unwrap();
        assert_eq!(d.len(), 1);
        let p = d.person(PersonId(3)).unwrap();
        assert_eq!(p.data.birth, "");
        assert_eq!(p.data.notes, "");
    }

    #[test]
    fn dynasty_fields_are_saved_only_when_set_and_round_trip() {
        let mut d = sample();
        let plain = to_json(&d);
        for key in ["\"house\"", "\"title\"", "\"is_ruler\""] {
            assert!(!plain.contains(key), "no {key} key when unused");
        }
        {
            let p = d.person_data_mut(PersonId(1)).unwrap();
            p.house = "House of Byron".into();
            p.title = "Countess of Lovelace".into();
            p.is_ruler = true;
        }
        let json = to_json(&d);
        assert!(json.contains("\"house\": \"House of Byron\""), "{json}");
        assert!(json.contains("\"title\": \"Countess of Lovelace\""));
        assert!(json.contains("\"is_ruler\": true"));
        let back = from_json(&json).unwrap();
        assert_eq!(back, d);
        assert_eq!(to_json(&back), json);

        // Clearing the fields restores the byte-identical legacy output.
        {
            let p = d.person_data_mut(PersonId(1)).unwrap();
            p.house.clear();
            p.title.clear();
            p.is_ruler = false;
        }
        assert_eq!(to_json(&d), plain);
    }

    #[test]
    fn explicit_false_ruler_and_empty_house_load_and_normalise() {
        let d = from_json(
            r#"{"format":"lineage","version":1,"people":[{"id":1,"name":"A","house":"","is_ruler":false}]}"#,
        )
        .unwrap();
        let p = d.person(PersonId(1)).unwrap();
        assert!(!p.data.is_ruler);
        assert_eq!(p.house(), None);
        assert!(!to_json(&d).contains("is_ruler"));
    }
}
