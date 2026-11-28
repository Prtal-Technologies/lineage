//! End-to-end checks of structured names through the public API: the
//! `.lineage` file format and GEDCOM files on disk.

use lineage_core::{
    export_gedcom_as, import_gedcom, load, load_gedcom_file, parse_name, save, save_gedcom_file,
    GedcomVersion, NamePart, NameParts, PersonData, PersonId, TreeDocument,
};

fn doc() -> TreeDocument {
    let mut d = TreeDocument::new();
    let mut jan = PersonData::named("van der Berg, Dr. Jan, Jr.");
    // Turn the parsed parts into an override by editing one of them.
    jan.set_name_part(NamePart::Given, "Jan Pieter");
    let a = d.add_person(jan).unwrap();
    d.add_partner(a, PersonData::named("Maria de la Cruz"))
        .unwrap();
    d.add_child(a, PersonData::named("Kees")).unwrap();
    d
}

#[test]
fn comma_inverted_names_parse_into_parts() {
    let p = parse_name("van der Berg, Dr. Jan, Jr.");
    assert_eq!(
        p,
        NameParts {
            prefix: "Dr.".into(),
            given: "Jan".into(),
            surname_prefix: "van der".into(),
            surname: "Berg".into(),
            suffix: "Jr.".into(),
        }
    );
    assert_eq!(p.display(), "Dr. Jan van der Berg Jr.");
    assert_eq!(p.display_inverted(), "van der Berg, Dr. Jan, Jr.");
}

#[test]
fn lineage_files_keep_name_overrides() {
    let d = doc();
    let jan = d.person(PersonId(1)).unwrap();
    assert_eq!(jan.data.name, "Dr. Jan Pieter van der Berg Jr.");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("names.lineage");
    save(&d, &path).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(text.matches("\"name_parts\"").count(), 1, "{text}");
    assert_eq!(load(&path).unwrap(), d);
}

#[test]
fn gedcom_files_round_trip_name_parts() {
    let d = doc();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("names.ged");
    save_gedcom_file(&d, &path).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains(
        "1 NAME Dr. Jan Pieter /van der Berg/ Jr.\n2 NPFX Dr.\n2 GIVN Jan Pieter\n\
         2 SPFX van der\n2 SURN Berg\n2 NSFX Jr.\n"
    ));
    assert!(text.contains("1 NAME Maria /de la Cruz/\n"));
    let r = load_gedcom_file(&path).unwrap();
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    assert_eq!(r.document, d);

    let ged70 = export_gedcom_as(&d, GedcomVersion::V70);
    assert_eq!(import_gedcom(&ged70).unwrap().document, d);
}

#[test]
fn foreign_gedcom_pieces_become_overrides() {
    let ged = "0 HEAD\n1 GEDC\n2 VERS 5.5.1\n1 CHAR UTF-8\n\
               0 @X@ INDI\n1 NAME Wilhelmina /Ter Horst/\n2 GIVN Wilhelmina\n2 SPFX Ter\n2 SURN Horst\n\
               0 TRLR\n";
    let r = import_gedcom(ged).unwrap();
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    let p = r.document.person(PersonId(1)).unwrap();
    assert_eq!(p.data.name, "Wilhelmina Ter Horst");
    assert!(p.data.has_name_override());
    assert_eq!(p.data.structured_name().full_surname(), "Ter Horst");
    assert!(p.data.name_parts_match_name());
}
