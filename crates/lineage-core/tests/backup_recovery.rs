//! End-to-end checks of `.lineage` backups and recovery through the public
//! API, plus the version baked into GEDCOM exports.

use std::fs;

use lineage_core::{
    backup_path, export_gedcom_as, load, load_backup, load_or_recover, save, GedcomVersion,
    LoadOutcome, PersonData, TreeDocument, APP_VERSION,
};

fn tree(names: &[&str]) -> TreeDocument {
    let mut d = TreeDocument::new();
    for n in names {
        d.add_person(PersonData::named(*n)).unwrap();
    }
    d
}

#[test]
fn save_cycle_keeps_previous_version_and_recovers_after_corruption() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("family.lineage");
    let bak = backup_path(&path);
    assert_eq!(bak, dir.path().join("family.lineage.bak"));

    let v1 = tree(&["Ada"]);
    save(&v1, &path).unwrap();
    assert!(!bak.exists(), "first save makes no backup");

    let v2 = tree(&["Ada", "Byron"]);
    save(&v2, &path).unwrap();
    assert_eq!(load_backup(&path).unwrap(), v1);

    let v3 = tree(&["Ada", "Byron", "Annabella"]);
    save(&v3, &path).unwrap();
    assert_eq!(
        load_backup(&path).unwrap(),
        v2,
        "backup updated on overwrite"
    );
    assert_eq!(load(&path).unwrap(), v3);

    // Simulate a damaged primary (e.g. disk or sync-tool corruption).
    fs::write(&path, &fs::read(&path).unwrap()[..20]).unwrap();
    assert!(load(&path).is_err());
    let outcome = load_or_recover(&path).unwrap();
    let LoadOutcome::Recovered {
        recovery,
        primary_error,
    } = outcome
    else {
        panic!("expected recovery from backup");
    };
    assert!(primary_error.is_recoverable());
    assert_eq!(recovery.backup_path, bak);
    assert_eq!(recovery.document, v2);

    // Saving the recovered tree repairs the primary; the good backup is
    // not replaced by the damaged bytes.
    save(&recovery.document, &path).unwrap();
    assert_eq!(load(&path).unwrap(), v2);
    assert_eq!(load_backup(&path).unwrap(), v2);
    assert!(matches!(
        load_or_recover(&path).unwrap(),
        LoadOutcome::Loaded(d) if d == v2
    ));
}

#[test]
fn gedcom_header_carries_the_app_version() {
    let d = tree(&["Ada"]);
    for version in [GedcomVersion::V551, GedcomVersion::V70] {
        let ged = export_gedcom_as(&d, version);
        assert!(
            ged.contains(&format!(
                "1 SOUR LINEAGE\n2 NAME Lineage\n2 VERS {APP_VERSION}\n"
            )),
            "{ged}"
        );
    }
    if option_env!("LINEAGE_RELEASE_VERSION").is_none_or(str::is_empty) {
        assert_eq!(APP_VERSION, "0.4.11-alpha");
    }
}
