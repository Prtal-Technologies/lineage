//! `.lineage` file format: versioned, human-readable JSON.
//!
//! Saving is atomic: the document is written to a temporary file in the
//! destination directory, flushed to disk, then renamed over the target, so
//! a crash mid-save never leaves a truncated file behind.

use std::fs;
use std::io::{self, Write};
use std::path::Path;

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
    if repr.version == 0 || repr.version > FORMAT_VERSION {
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
pub fn save(doc: &TreeDocument, path: &Path) -> Result<(), FileError> {
    let mut json = to_json(doc);
    json.push('\n');
    write_atomic(path, json.as_bytes())?;
    Ok(())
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

        // No temp files left behind.
        let names: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, vec!["family.lineage".to_string()]);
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
}
