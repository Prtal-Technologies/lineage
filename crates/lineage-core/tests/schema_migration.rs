//! Schema versioning against checked-in historical `.lineage` files:
//! v1 → v2 migration, idempotence, pre-migration backups, rejection of
//! newer schemas and preservation of unknown fields.
//!
//! Fixtures live in `tests/fixtures/schemas/` and must never be edited once
//! released: they stand for files real users have on disk.

use std::fs;
use std::path::{Path, PathBuf};

use lineage_core::file::{from_json, to_json};
use lineage_core::{
    backup_path, from_json_with_report, load, load_or_recover, load_with_report, migrate_file,
    pre_migration_backup_path, recover_from_backup, save, save_with_report, FileError, PersonId,
    APP_VERSION, FORMAT_VERSION, MIN_SUPPORTED_VERSION,
};

const V1_FIXTURES: &[&str] = &[
    "v1_minimal.lineage",
    "v1_marriages_places.lineage",
    "v1_dynasty.lineage",
];

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/schemas")
        .join(name)
}

/// A fixture's text with LF line endings, whatever the checkout did
/// (Windows runners may convert to CRLF).
fn fixture(name: &str) -> String {
    fs::read_to_string(fixture_path(name))
        .unwrap()
        .replace("\r\n", "\n")
}

/// Copies a fixture into a fresh temp dir, returning the dir and the copy.
fn copy_fixture(name: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    fs::write(&path, fixture(name)).unwrap();
    (dir, path)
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
fn schema_version_is_separate_from_the_release_version() {
    assert_eq!(FORMAT_VERSION, 2);
    assert_eq!(MIN_SUPPORTED_VERSION, 1);
    assert_ne!(APP_VERSION, FORMAT_VERSION.to_string());
    let json = to_json(&lineage_core::TreeDocument::new());
    assert!(json.contains("\"version\": 2"), "{json}");
    assert!(
        !json.contains(APP_VERSION),
        "release version is not written"
    );
}

#[test]
fn v1_fixtures_load_and_report_their_migration() {
    for name in V1_FIXTURES {
        let (doc, report) = from_json_with_report(&fixture(name)).unwrap();
        assert!(!doc.is_empty(), "{name}");
        assert!(report.migrated(), "{name}");
        assert_eq!(report.source_version, 1, "{name}");
        assert_eq!(report.target_version, FORMAT_VERSION, "{name}");
        assert_eq!(report.steps.len(), 1, "{name}");
        assert_eq!((report.steps[0].from, report.steps[0].to), (1, 2));
        assert!(!report.steps[0].summary.is_empty());
        assert_eq!(report.preserved_unknown_fields, 0, "{name}");
        // The plain API loads the same document.
        assert_eq!(from_json(&fixture(name)).unwrap(), doc, "{name}");
    }
}

#[test]
fn v1_content_survives_migration_field_for_field() {
    let d = from_json(&fixture("v1_marriages_places.lineage")).unwrap();
    assert_eq!(d.len(), 4);
    let thomas = d.person(PersonId(1)).unwrap();
    assert_eq!(thomas.data.birth_place, "Dorchester, Dorset, England");
    assert_eq!(thomas.data.notes, "Stonemason.\nMoved to Bath c. 1880.");
    let m = d.marriage(PersonId(2), PersonId(1)).unwrap();
    assert_eq!(m.date, "4 JUN 1866");
    assert_eq!(m.place, "St Peter's, Dorchester");
    assert!(d.marriage(PersonId(3), PersonId(5)).unwrap().is_empty());
    assert_eq!(d.parents_of(PersonId(3)), vec![PersonId(1), PersonId(2)]);
    assert_eq!(
        d.person(PersonId(5)).unwrap().data.notes,
        "Née Fournier — “Lise”"
    );
    // next_id is kept, so id 4 (deleted in the old file) is never reused.
    let mut d = d;
    assert_eq!(
        d.add_person(lineage_core::PersonData::named("New"))
            .unwrap(),
        PersonId(6)
    );

    let d = from_json(&fixture("v1_dynasty.lineage")).unwrap();
    let king = d.person(PersonId(1)).unwrap();
    assert_eq!(king.house(), Some("House of Wessex"));
    assert_eq!(king.title(), Some("King of the English"));
    assert!(king.data.is_ruler);
    assert_eq!(king.data.name_parts.surname, "of Wessex");
    assert!(!d.person(PersonId(2)).unwrap().data.is_ruler);
}

#[test]
fn migration_is_deterministic_and_only_changes_the_version() {
    for name in V1_FIXTURES {
        let original = fixture(name);
        let migrated = to_json(&from_json(&original).unwrap()) + "\n";
        assert_eq!(
            migrated,
            original.replacen("\"version\": 1,", "\"version\": 2,", 1),
            "{name}: v1 → v2 rewrites nothing but the version"
        );
        // Same input, same bytes, every time.
        assert_eq!(to_json(&from_json(&original).unwrap()) + "\n", migrated);
    }
}

#[test]
fn migration_is_idempotent() {
    for name in V1_FIXTURES {
        let once = to_json(&from_json(&fixture(name)).unwrap());
        let (doc, report) = from_json_with_report(&once).unwrap();
        assert!(!report.migrated(), "{name}: already current");
        assert!(report.steps.is_empty());
        assert_eq!(to_json(&doc), once, "{name}: second pass changes nothing");

        // migrate_file twice: the second run touches nothing.
        let (dir, path) = copy_fixture(name);
        assert!(migrate_file(&path).unwrap().migrated());
        let after_first = fs::read(&path).unwrap();
        let names = dir_names(dir.path());
        let report = migrate_file(&path).unwrap();
        assert!(!report.migrated());
        assert_eq!(fs::read(&path).unwrap(), after_first);
        assert_eq!(dir_names(dir.path()), names);
    }
}

#[test]
fn loading_a_v1_file_never_writes_to_disk() {
    let (dir, path) = copy_fixture("v1_dynasty.lineage");
    let (_, report) = load_with_report(&path).unwrap();
    assert!(report.migrated());
    assert!(load_or_recover(&path).is_ok());
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        fixture("v1_dynasty.lineage")
    );
    assert_eq!(
        dir_names(dir.path()),
        vec!["v1_dynasty.lineage".to_string()]
    );
}

#[test]
fn saving_over_a_v1_file_preserves_the_pre_migration_original() {
    for name in V1_FIXTURES {
        let (dir, path) = copy_fixture(name);
        let original = fs::read(&path).unwrap();
        let doc = load(&path).unwrap();
        let report = save_with_report(&doc, &path).unwrap();

        let v1_bak = pre_migration_backup_path(&path, 1);
        assert_eq!(v1_bak, dir.path().join(format!("{name}.v1.bak")));
        assert_eq!(report.upgraded_from, Some(1));
        assert_eq!(
            report.pre_migration_backup.as_deref(),
            Some(v1_bak.as_path())
        );
        assert!(report.pre_migration_backup_created);
        assert_eq!(fs::read(&v1_bak).unwrap(), original, "{name}: exact copy");
        assert_eq!(fs::read(backup_path(&path)).unwrap(), original);
        assert_eq!(
            dir_names(dir.path()),
            vec![
                name.to_string(),
                format!("{name}.bak"),
                format!("{name}.v1.bak")
            ]
        );
        let (reloaded, r) = load_with_report(&path).unwrap();
        assert_eq!(reloaded, doc);
        assert_eq!(r.source_version, FORMAT_VERSION);

        // The v1 original is still a loadable tree.
        assert_eq!(load(&v1_bak).unwrap(), doc);

        // Further saves rotate the ordinary backup but keep the original.
        let mut edited = doc.clone();
        edited
            .add_person(lineage_core::PersonData::named("Later"))
            .unwrap();
        let report = save_with_report(&edited, &path).unwrap();
        assert_eq!(report.upgraded_from, None);
        assert_eq!(fs::read(&v1_bak).unwrap(), original);
        assert_eq!(load(&backup_path(&path)).unwrap(), doc);
    }
}

#[test]
fn an_existing_pre_migration_backup_is_never_clobbered() {
    let (dir, path) = copy_fixture("v1_minimal.lineage");
    let v1_bak = pre_migration_backup_path(&path, 1);
    fs::write(&v1_bak, "an older original the user kept").unwrap();
    let report = migrate_file(&path).unwrap();
    assert!(report.migrated());
    assert_eq!(
        fs::read_to_string(&v1_bak).unwrap(),
        "an older original the user kept"
    );
    // The standard backup still holds this file's pre-migration bytes.
    assert_eq!(
        fs::read_to_string(backup_path(&path)).unwrap(),
        fixture("v1_minimal.lineage")
    );
    assert_eq!(dir_names(dir.path()).len(), 3);
}

#[test]
fn future_schema_is_rejected_and_never_overwritten_or_recovered() {
    let text = fixture("future_v99.lineage");
    let err = from_json(&text).unwrap_err();
    assert!(matches!(err, FileError::UnsupportedVersion(99)), "{err:?}");
    assert!(!err.is_recoverable());
    let msg = err.to_string();
    assert!(msg.contains("newer version of Lineage"), "{msg}");
    assert!(msg.contains("99"), "{msg}");

    // Even with a good backup beside it, the newer file is not swapped
    // for the older backup...
    let (dir, path) = copy_fixture("future_v99.lineage");
    let older = from_json(&fixture("v1_minimal.lineage")).unwrap();
    save(&older, &backup_path(&path)).unwrap();
    let err = load(&path).unwrap_err();
    assert!(recover_from_backup(&path, &err).is_none());
    assert!(matches!(
        load_or_recover(&path),
        Err(FileError::UnsupportedVersion(99))
    ));

    // ...nor downgraded by saving over it, nor by an explicit migration.
    let err = save(&older, &path).unwrap_err();
    assert!(matches!(err, FileError::WouldDowngrade(99)), "{err:?}");
    assert!(!err.is_recoverable());
    assert!(matches!(
        migrate_file(&path),
        Err(FileError::UnsupportedVersion(99))
    ));
    assert_eq!(fs::read_to_string(&path).unwrap(), text, "untouched");
    assert!(!pre_migration_backup_path(&path, 99).exists());
    assert_eq!(
        dir_names(dir.path()),
        vec![
            "future_v99.lineage".to_string(),
            "future_v99.lineage.bak".to_string()
        ]
    );
}

#[test]
fn unknown_fields_round_trip_byte_for_byte() {
    let text = fixture("v2_with_unknown_fields.lineage");
    let (doc, report) = from_json_with_report(&text).unwrap();
    assert!(!report.migrated());
    // research + sources, dna + media, certainty + kind, sources.
    assert_eq!(report.preserved_unknown_fields, 7);
    assert_eq!(
        doc.extensions()["sources"][0]["title"],
        "Ealing parish register"
    );
    let ada = doc.person(PersonId(1)).unwrap();
    assert_eq!(ada.extensions()["dna"]["haplogroup"], "H");
    assert!(doc.person(PersonId(2)).unwrap().extensions().is_empty());
    let link = doc
        .parent_link_extensions(PersonId(1), PersonId(3))
        .unwrap();
    assert_eq!(link["kind"], "birth");
    assert_eq!(link["certainty"], 0.95);
    assert!(doc
        .parent_link_extensions(PersonId(2), PersonId(3))
        .is_none());
    assert_eq!(
        doc.partner_link_extensions(PersonId(2), PersonId(1))
            .unwrap()["sources"][0],
        "S1"
    );
    assert_eq!(to_json(&doc) + "\n", text, "saved back unchanged");

    // Through the file API too, after an edit elsewhere in the tree.
    let (_dir, path) = copy_fixture("v2_with_unknown_fields.lineage");
    let mut doc = load(&path).unwrap();
    doc.person_data_mut(PersonId(2)).unwrap().notes = "Earl of Lovelace".into();
    let report = save_with_report(&doc, &path).unwrap();
    assert_eq!(report.upgraded_from, None, "already current: no v2.bak");
    let saved = fs::read_to_string(&path).unwrap();
    for key in [
        "\"research\"",
        "\"sources\"",
        "\"dna\"",
        "\"media\"",
        "\"certainty\"",
        "\"kind\"",
    ] {
        assert!(saved.contains(key), "{key} kept");
    }
    assert_eq!(load(&path).unwrap(), doc);
}

#[test]
fn unknown_fields_in_v1_files_are_kept_through_migration() {
    let v1 = r#"{"format":"lineage","version":1,
        "people":[{"id":1,"name":"A","custom":1}],
        "plugin_data":{"x":true}}"#;
    let (doc, report) = from_json_with_report(v1).unwrap();
    assert!(report.migrated());
    assert_eq!(report.preserved_unknown_fields, 2);
    let out = to_json(&doc);
    assert!(out.contains("\"plugin_data\""));
    assert!(out.contains("\"custom\": 1"));
}

#[test]
fn reversed_partner_link_keeps_endpoint_relative_unknown_fields_with_their_person() {
    let text = fixture("v2_reversed_partner_link.lineage");
    let (james, margaret, archibald) = (PersonId(2), PersonId(1), PersonId(3));
    let doc = from_json(&text).unwrap();
    assert_eq!(
        doc.partner_link_endpoints(margaret, james),
        Some((james, margaret)),
        "a = James, b = Margaret, as in the file"
    );
    let ext = doc.partner_link_extensions(margaret, james).unwrap();
    assert_eq!(
        (&ext["a_role"], &ext["b_role"]),
        (&"husband".into(), &"wife".into())
    );
    // A link without unknown fields has nothing to protect: lower id first.
    assert_eq!(
        doc.partner_link_endpoints(archibald, margaret),
        Some((margaret, archibald))
    );
    assert_eq!(doc.partner_link_endpoints(james, archibald), None);

    // Saved back unchanged: "husband" still belongs to James (a = 2).
    assert_eq!(to_json(&doc) + "\n", text);

    // Editing the marriage keeps the orientation and the fields.
    let mut edited = doc.clone();
    edited
        .set_marriage(
            margaret,
            james,
            lineage_core::MarriageData {
                date: "8 AUG 1503".into(),
                place: "Holyrood Abbey".into(),
            },
        )
        .unwrap();
    let out = to_json(&edited);
    let reloaded = from_json(&out).unwrap();
    assert_eq!(reloaded, edited);
    assert_eq!(
        reloaded.partner_link_endpoints(james, margaret),
        Some((james, margaret))
    );
    assert!(out.contains("\"a\": 2,\n      \"b\": 1,"), "{out}");

    // Undo / redo restore the orientation with the rest of the document.
    let mut history = lineage_core::History::new(10);
    let mut current = doc.clone();
    history.record(current.clone(), None);
    assert!(current.unlink_partners(james, margaret));
    assert_eq!(current.partner_link_endpoints(james, margaret), None);
    let undone = history.undo(current.clone(), None).unwrap().doc;
    assert_eq!(undone, doc);
    assert_eq!(to_json(&undone) + "\n", text);
    let redone = history.redo(undone, None).unwrap().doc;
    assert_eq!(redone, current);

    // Through the file API: save, reload, still oriented.
    let (_dir, path) = copy_fixture("v2_reversed_partner_link.lineage");
    let d = load(&path).unwrap();
    save(&d, &path).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
}

#[test]
fn files_without_sex_load_as_unspecified_and_stay_byte_identical() {
    for name in V1_FIXTURES.iter().chain(
        [
            "v2_with_unknown_fields.lineage",
            "v2_reversed_partner_link.lineage",
        ]
        .iter(),
    ) {
        let text = fixture(name);
        assert!(!text.contains("\"sex\""), "{name} predates sex");
        let doc = from_json(&text).unwrap();
        assert!(
            doc.people()
                .all(|p| p.data.sex == lineage_core::Sex::Unspecified),
            "{name}"
        );
        let saved = to_json(&doc);
        assert!(!saved.contains("\"sex\""), "{name}: nothing new is written");
        if name.starts_with("v2_") {
            assert_eq!(saved + "\n", text, "{name} saves back byte-for-byte");
        }
    }
}
