//! `.lineage` file format: versioned, human-readable JSON.
//!
//! Saving is atomic: the document is written to a temporary file in the
//! destination directory, flushed to disk, then renamed over the target, so
//! a crash mid-save never leaves a truncated file behind.
//!
//! Before an existing tree is overwritten, its previous contents are copied
//! (with the same atomic write) to a sibling backup, `<name>.lineage.bak`,
//! so one bad save or a later corruption of the primary file can be undone
//! with [`load_or_recover`] / [`recover_from_backup`]. A damaged primary is
//! never copied over a good backup.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::model::{MarriageData, Person, PersonId, TreeDocument};

/// File extension (without the dot).
pub const FILE_EXTENSION: &str = "lineage";
/// Value of the `format` field identifying a Lineage file.
pub const FORMAT_TAG: &str = "lineage";
/// Current on-disk schema version.
pub const FORMAT_VERSION: u32 = 1;

#[derive(Debug, Error)]
pub enum FileError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("not a Lineage file")]
    NotLineage,
    #[error("unsupported file version {0} (this build supports up to {FORMAT_VERSION})")]
    UnsupportedVersion(u32),
    #[error("corrupt tree: {0}")]
    Invalid(String),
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
        }
    }
}

/// Suffix appended to a tree's file name to name its backup.
pub const BACKUP_SUFFIX: &str = ".bak";

/// Path of the backup kept for `path`: the same file name with
/// [`BACKUP_SUFFIX`] appended, e.g. `family.lineage.bak`.
pub fn backup_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(OsString::from)
        .unwrap_or_else(|| OsString::from(format!("untitled.{FILE_EXTENSION}")));
    name.push(BACKUP_SUFFIX);
    path.with_file_name(name)
}

#[derive(Serialize, Deserialize)]
struct ParentLink {
    parent: PersonId,
    child: PersonId,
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
}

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
}

/// Serialises a document to pretty JSON. Output is deterministic.
pub fn to_json(doc: &TreeDocument) -> String {
    let repr = FileRepr {
        format: FORMAT_TAG.to_owned(),
        version: FORMAT_VERSION,
        next_id: doc.next_id(),
        people: doc.people().cloned().collect(),
        parent_child: doc
            .parent_child_links()
            .map(|(parent, child)| ParentLink { parent, child })
            .collect(),
        partners: doc
            .partner_links()
            .map(|(a, b)| {
                let m = doc.marriage(a, b).cloned().unwrap_or_default();
                PartnerLink {
                    a,
                    b,
                    marriage_date: m.date,
                    marriage_place: m.place,
                }
            })
            .collect(),
    };
    serde_json::to_string_pretty(&repr).expect("document serialisation cannot fail")
}

/// Parses and validates a document from JSON.
pub fn from_json(json: &str) -> Result<TreeDocument, FileError> {
    let value: serde_json::Value = serde_json::from_str(json)?;
    if value.get("format").and_then(|f| f.as_str()) != Some(FORMAT_TAG) {
        return Err(FileError::NotLineage);
    }
    let repr: FileRepr = serde_json::from_value(value)?;
    // Versions start at 1, so 0 can only be damage, never a newer Lineage.
    if repr.version == 0 {
        return Err(FileError::Invalid("format version 0 is not valid".into()));
    }
    if repr.version > FORMAT_VERSION {
        return Err(FileError::UnsupportedVersion(repr.version));
    }
    TreeDocument::from_parts(
        repr.next_id,
        repr.people,
        repr.parent_child
            .into_iter()
            .map(|l| (l.parent, l.child))
            .collect(),
        repr.partners
            .into_iter()
            .map(|l| {
                let marriage = MarriageData {
                    date: l.marriage_date,
                    place: l.marriage_place,
                };
                (l.a, l.b, marriage)
            })
            .collect(),
    )
    .map_err(FileError::Invalid)
}

/// Atomically writes `doc` to `path`.
///
/// If `path` already holds a Lineage tree, its previous contents are first
/// preserved atomically at [`backup_path`]; if that fails, nothing is
/// written. A first save (no existing file) creates no backup, and an
/// existing file that is not a readable tree leaves any earlier backup
/// untouched, so saving over a corrupt file cannot destroy the last good
/// copy.
pub fn save(doc: &TreeDocument, path: &Path) -> Result<(), FileError> {
    let mut json = to_json(doc);
    json.push('\n');
    preserve_backup(path)?;
    write_atomic(path, json.as_bytes())?;
    Ok(())
}

/// Copies the current contents of `path` to its backup when they are a
/// readable Lineage tree, or one from a newer Lineage (not damage).
/// Returns whether a backup was written.
fn preserve_backup(path: &Path) -> io::Result<bool> {
    let previous = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    let is_tree = std::str::from_utf8(&previous).is_ok_and(|text| match from_json(text) {
        Ok(_) => true,
        Err(e) => !e.is_recoverable(),
    });
    if !is_tree {
        return Ok(false);
    }
    write_atomic(&backup_path(path), &previous)?;
    Ok(true)
}

/// Writes `bytes` to a temporary file next to `path`, syncs it, then
/// renames it over `path`, so readers never see a partial file.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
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
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

/// Reads and validates a document from `path`.
pub fn load(path: &Path) -> Result<TreeDocument, FileError> {
    let text = fs::read_to_string(path)?;
    from_json(&text)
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
    fn a_newer_format_file_is_still_backed_up_before_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("future.lineage");
        let future = r#"{"format":"lineage","version":99}"#;
        fs::write(&path, future).unwrap();
        save(&sample(), &path).unwrap();
        assert_eq!(fs::read_to_string(backup_path(&path)).unwrap(), future);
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
        assert_eq!(to_json(&d), old, "no new keys appear when unused");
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
