//! Living-person privacy and anonymize-on-export (TASK-0130, ROADMAP 7.2).
//!
//! Three kinds of check:
//!
//! * the living-status heuristic and per-person overrides;
//! * the counts reported for each mode;
//! * zero leakage: each private export is byte-identical to the export of a
//!   hand-written tree that never contained the removed facts, and no canary
//!   string planted in a living person's fields appears in any text output.
//!   Image bytes are also scanned for canaries; PNG and PDF compress their
//!   content, so that scan is a backstop, not the proof.

use lineage_core::file::from_json;
use lineage_core::{
    effective_living_status, export_gedcom_as, export_private, export_tree_svg, export_tree_with,
    living_entries, living_status, preview_privacy, sanitize_privacy, ExportFormat, ExportOptions,
    GedcomVersion, LivingOverride, LivingStatus, PersonData, PrivacyMode, PrivacyOptions,
    PrivateFormat, TreeDocument,
};

/// Reference date for every heuristic test: 29 November 2026.
const REF: (i64, u32, u32) = (2026, 11, 29);

fn opts(mode: PrivacyMode) -> PrivacyOptions {
    let (y, m, d) = REF;
    PrivacyOptions::new(mode).with_reference_date(y, m, d)
}

/// Person `name` with a birth date (free text) and optional death date.
fn person_with_dates(doc: &mut TreeDocument, birth: &str, death: &str) -> lineage_core::PersonId {
    doc.add_person(PersonData {
        birth: birth.to_owned(),
        death: death.to_owned(),
        ..PersonData::named("Test Person")
    })
    .unwrap()
}

fn status_of(birth: &str, death: &str) -> LivingStatus {
    let mut doc = TreeDocument::new();
    let id = person_with_dates(&mut doc, birth, death);
    living_status(doc.person(id).unwrap(), &opts(PrivacyMode::None))
}

// ----- heuristic ---------------------------------------------------------

#[test]
fn a_death_date_means_deceased() {
    assert_eq!(status_of("1990", "2001"), LivingStatus::Deceased);
    // Even with no birth date at all.
    assert_eq!(status_of("", "1960"), LivingStatus::Deceased);
    // Whitespace-only death is not a death.
    assert_eq!(status_of("1990", "   "), LivingStatus::Living);
}

#[test]
fn recent_birth_is_living() {
    assert_eq!(status_of("1930", ""), LivingStatus::Living);
    assert_eq!(status_of("Abt 1930", ""), LivingStatus::Living);
    assert_eq!(status_of("Aft 1900", ""), LivingStatus::Living);
    assert_eq!(status_of("29 Nov 2016", ""), LivingStatus::Living);
}

#[test]
fn old_birth_is_deceased() {
    assert_eq!(status_of("1850", ""), LivingStatus::Deceased);
    assert_eq!(status_of("Bef 1900", ""), LivingStatus::Deceased);
    assert_eq!(status_of("Abt 1880", ""), LivingStatus::Deceased);
}

#[test]
fn the_110_year_boundary_is_exact() {
    // Born exactly 110 years before the reference day: old enough.
    assert_eq!(status_of("29 Nov 1916", ""), LivingStatus::Deceased);
    // One day younger: still possibly living.
    assert_eq!(status_of("30 Nov 1916", ""), LivingStatus::Living);
}

#[test]
fn a_birth_that_cannot_be_read_is_presumed_living() {
    assert_eq!(status_of("", ""), LivingStatus::PresumedLivingUnknown);
    assert_eq!(
        status_of("spring 1920", ""),
        LivingStatus::PresumedLivingUnknown
    );
    assert_eq!(
        status_of("@#DJULIAN@ 1750", ""),
        LivingStatus::PresumedLivingUnknown
    );
}

#[test]
fn the_maximum_age_is_configurable() {
    let mut doc = TreeDocument::new();
    let id = person_with_dates(&mut doc, "1920", "");
    let p = doc.person(id).unwrap();
    let (y, m, d) = REF;
    let strict = PrivacyOptions::new(PrivacyMode::None)
        .with_reference_date(y, m, d)
        .with_max_living_age(100);
    assert_eq!(living_status(p, &strict), LivingStatus::Deceased);
    assert_eq!(
        living_status(p, &opts(PrivacyMode::None)),
        LivingStatus::Living
    );
}

#[test]
fn overrides_replace_the_heuristic_both_ways() {
    let mut doc = TreeDocument::new();
    let dead = person_with_dates(&mut doc, "1850", "");
    let unknown = person_with_dates(&mut doc, "", "");

    let mut o = opts(PrivacyMode::RedactLiving);
    o.set_override(dead, Some(LivingOverride::Living));
    o.set_override(unknown, Some(LivingOverride::Deceased));

    assert_eq!(
        effective_living_status(doc.person(dead).unwrap(), &o),
        LivingStatus::Living
    );
    assert_eq!(
        effective_living_status(doc.person(unknown).unwrap(), &o),
        LivingStatus::Deceased
    );
    // The heuristic itself is unchanged.
    assert_eq!(
        living_status(doc.person(dead).unwrap(), &o),
        LivingStatus::Deceased
    );

    o.set_override(dead, None);
    assert_eq!(
        effective_living_status(doc.person(dead).unwrap(), &o),
        LivingStatus::Deceased
    );

    let entries = living_entries(&doc, &o);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[1].overridden, Some(LivingOverride::Deceased));
    assert_eq!(entries[1].automatic, LivingStatus::PresumedLivingUnknown);
    assert_eq!(entries[1].effective, LivingStatus::Deceased);
}

// ----- fixture -----------------------------------------------------------

/// Every canary is planted in a living person's facts, notes, house, title,
/// marriage, link or document extensions.
const CANARIES: &[&str] = &[
    "CANARYNAME",
    "CANARYPLACE",
    "CANARYNOTE",
    "CANARYHOUSE",
    "CANARYTITLE",
    "CANARYEXT",
    "CANARYMARR",
    "CANARYMPLACE",
    "CANARYWIT",
    "CANARYLINK",
    "CANARYDOC",
    "CANARYNAME2",
];

/// Ada (living, ruler, every field filled), Grandpa (deceased, a parent of
/// Ada) and Ben (no birth date: presumed living), with Ada partnered to Ben.
/// Ids 1, 2 and 3 are fixed so expected trees can be written by hand.
const SOURCE: &str = r#"{
  "format": "lineage", "version": 2, "x_doc": "CANARYDOC",
  "people": [
    {"id": 1, "name": "Ada CANARYNAME Lovelace", "birth": "1990", "birth_place": "CANARYPLACE",
     "notes": "CANARYNOTE", "house": "CANARYHOUSE", "title": "CANARYTITLE",
     "sex": "female", "is_ruler": true, "x_secret": "CANARYEXT"},
    {"id": 2, "name": "Grandpa Deceased", "birth": "1850", "death": "1920", "notes": "Kind man"},
    {"id": 3, "name": "Ben CANARYNAME2 Smith"}
  ],
  "parent_child": [{"parent": 2, "child": 1, "kind": "CANARYLINK"}],
  "partners": [{"a": 1, "b": 3, "marriage_date": "CANARYMARR", "marriage_place": "CANARYMPLACE",
                "witnesses": ["CANARYWIT"]}]
}"#;

/// What the living people look like after RedactLiving, written by hand.
const REDACTED: &str = r#"{
  "format": "lineage", "version": 2,
  "people": [
    {"id": 1, "name": "Living"},
    {"id": 2, "name": "Grandpa Deceased", "birth": "1850", "death": "1920", "notes": "Kind man"},
    {"id": 3, "name": "Living"}
  ],
  "parent_child": [{"parent": 2, "child": 1}],
  "partners": [{"a": 1, "b": 3}]
}"#;

/// ExcludeLiving: Ada and Ben, and every link touching them, are gone.
const EXCLUDED: &str = r#"{
  "format": "lineage", "version": 2,
  "people": [{"id": 2, "name": "Grandpa Deceased", "birth": "1850", "death": "1920", "notes": "Kind man"}],
  "parent_child": [], "partners": []
}"#;

/// AnonymizeAll: every name is `Person #N`, every fact is gone, the ruler
/// flag is cleared too, topology kept.
const ANONYMIZED: &str = r#"{
  "format": "lineage", "version": 2,
  "people": [
    {"id": 1, "name": "Person #1"},
    {"id": 2, "name": "Person #2"},
    {"id": 3, "name": "Person #3"}
  ],
  "parent_child": [{"parent": 2, "child": 1}],
  "partners": [{"a": 1, "b": 3}]
}"#;

fn load(json: &str) -> TreeDocument {
    from_json(json).expect("fixture parses")
}

fn source() -> TreeDocument {
    load(SOURCE)
}

fn image_formats() -> [PrivateFormat; 5] {
    [
        PrivateFormat::Gedcom(GedcomVersion::V551),
        PrivateFormat::Gedcom(GedcomVersion::V70),
        PrivateFormat::Image(ExportFormat::Svg),
        PrivateFormat::Image(ExportFormat::Png),
        PrivateFormat::Image(ExportFormat::Pdf),
    ]
}

/// The bytes an ordinary, non-private export of `doc` writes.
fn plain_bytes(doc: &TreeDocument, format: PrivateFormat) -> Vec<u8> {
    match format {
        PrivateFormat::Gedcom(v) => export_gedcom_as(doc, v).into_bytes(),
        PrivateFormat::Image(f) => export_tree_with(doc, f, ExportOptions::default()).unwrap(),
    }
}

fn private_bytes(doc: &TreeDocument, mode: PrivacyMode, format: PrivateFormat) -> Vec<u8> {
    export_private(doc, &opts(mode), format, ExportOptions::default())
        .unwrap()
        .bytes
}

fn contains_bytes(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|w| w == needle.as_bytes())
}

// ----- counts ------------------------------------------------------------

#[test]
fn preview_counts_match_each_mode() {
    let doc = source();

    let r = preview_privacy(&doc, &opts(PrivacyMode::RedactLiving));
    assert_eq!(
        (r.people, r.living, r.presumed_unknown, r.deceased),
        (3, 1, 1, 1)
    );
    assert_eq!(
        (r.overridden, r.redacted_people, r.removed_people),
        (0, 2, 0)
    );
    assert_eq!(
        (r.links_total, r.links_kept, r.cleared_marriages),
        (2, 2, 1)
    );

    let r = preview_privacy(&doc, &opts(PrivacyMode::ExcludeLiving));
    assert_eq!(
        (r.removed_people, r.links_kept, r.people_in_output()),
        (2, 0, 1)
    );

    let r = preview_privacy(&doc, &opts(PrivacyMode::AnonymizeAll));
    assert_eq!(
        (r.anonymized_people, r.cleared_marriages, r.links_kept),
        (3, 1, 2)
    );

    let r = preview_privacy(&doc, &opts(PrivacyMode::None));
    assert_eq!(
        (r.redacted_people, r.removed_people, r.anonymized_people),
        (0, 0, 0)
    );
    assert_eq!(r.links_kept, r.links_total);
}

#[test]
fn preview_agrees_with_sanitize() {
    let doc = source();
    for mode in PrivacyMode::ALL {
        let mut o = opts(mode);
        o.set_override(lineage_core::PersonId(3), Some(LivingOverride::Deceased));
        let s = sanitize_privacy(&doc, &o);
        assert_eq!(s.report, preview_privacy(&doc, &o), "{mode:?}");
    }
}

#[test]
fn sanitizing_never_touches_the_source() {
    let doc = source();
    let before = doc.clone();
    for mode in PrivacyMode::ALL {
        let _ = sanitize_privacy(&doc, &opts(mode));
        for format in image_formats() {
            let _ = private_bytes(&doc, mode, format);
        }
        assert_eq!(doc, before, "{mode:?} changed the source");
    }
}

#[test]
fn the_override_is_counted_and_applied() {
    let doc = source();
    let mut o = opts(PrivacyMode::RedactLiving);
    // Ben is presumed living; publish him.
    o.set_override(lineage_core::PersonId(3), Some(LivingOverride::Deceased));
    let r = preview_privacy(&doc, &o);
    assert_eq!(
        (r.living, r.presumed_unknown, r.deceased, r.overridden),
        (1, 0, 2, 1)
    );
    assert_eq!(r.redacted_people, 1);

    let out = sanitize_privacy(&doc, &o).document;
    assert_eq!(
        out.person(lineage_core::PersonId(3)).unwrap().data.name,
        "Ben CANARYNAME2 Smith"
    );
}

// ----- zero leakage ------------------------------------------------------

#[test]
fn redact_living_matches_a_tree_that_never_had_the_facts() {
    let expected = load(REDACTED);
    for format in image_formats() {
        assert_eq!(
            private_bytes(&source(), PrivacyMode::RedactLiving, format),
            plain_bytes(&expected, format),
            "{format:?}"
        );
    }
}

#[test]
fn exclude_living_matches_a_tree_without_them() {
    let expected = load(EXCLUDED);
    for format in image_formats() {
        assert_eq!(
            private_bytes(&source(), PrivacyMode::ExcludeLiving, format),
            plain_bytes(&expected, format),
            "{format:?}"
        );
    }
}

#[test]
fn anonymize_all_matches_an_anonymized_tree() {
    let expected = load(ANONYMIZED);
    for format in image_formats() {
        assert_eq!(
            private_bytes(&source(), PrivacyMode::AnonymizeAll, format),
            plain_bytes(&expected, format),
            "{format:?}"
        );
    }
}

#[test]
fn no_canary_reaches_any_text_output() {
    for mode in [
        PrivacyMode::RedactLiving,
        PrivacyMode::ExcludeLiving,
        PrivacyMode::AnonymizeAll,
    ] {
        let doc = source();
        let svg = export_tree_svg(&sanitize_privacy(&doc, &opts(mode)).document);
        let gedcom: Vec<u8> = private_bytes(&doc, mode, PrivateFormat::Gedcom(GedcomVersion::V551));
        let gedcom70: Vec<u8> =
            private_bytes(&doc, mode, PrivateFormat::Gedcom(GedcomVersion::V70));
        for canary in CANARIES {
            assert!(!svg.contains(canary), "{mode:?}: SVG leaks {canary}");
            assert!(
                !contains_bytes(&gedcom, canary),
                "{mode:?}: GEDCOM 5.5.1 leaks {canary}"
            );
            assert!(
                !contains_bytes(&gedcom70, canary),
                "{mode:?}: GEDCOM 7.0 leaks {canary}"
            );
        }
    }
}

#[test]
fn the_canary_scan_can_fail() {
    // Positive control: a full copy does carry the canaries, so the scans
    // above are looking at real output and would catch a leak.
    let gedcom = String::from_utf8(private_bytes(
        &source(),
        PrivacyMode::None,
        PrivateFormat::Gedcom(GedcomVersion::V551),
    ))
    .unwrap();
    assert!(gedcom.contains("CANARYNAME"));
    assert!(gedcom.contains("CANARYPLACE"));
    assert!(gedcom.contains("1990"));
    let svg = export_tree_svg(&sanitize_privacy(&source(), &opts(PrivacyMode::None)).document);
    assert!(svg.contains("Ada"));
}

#[test]
fn no_canary_or_living_date_reaches_any_output_bytes() {
    for mode in [
        PrivacyMode::RedactLiving,
        PrivacyMode::ExcludeLiving,
        PrivacyMode::AnonymizeAll,
    ] {
        let doc = source();
        for format in image_formats() {
            let bytes = private_bytes(&doc, mode, format);
            for canary in CANARIES {
                assert!(
                    !contains_bytes(&bytes, canary),
                    "{mode:?} {format:?} leaks {canary}"
                );
            }
        }
    }
    // Ada's birth year is a living person's fact, so it never reaches GEDCOM
    // under RedactLiving or ExcludeLiving.
    let gedcom = String::from_utf8(private_bytes(
        &source(),
        PrivacyMode::RedactLiving,
        PrivateFormat::Gedcom(GedcomVersion::V551),
    ))
    .unwrap();
    assert!(!gedcom.contains("1990"));
}

#[test]
fn the_export_report_describes_the_copy() {
    let doc = source();
    let export = export_private(
        &doc,
        &opts(PrivacyMode::ExcludeLiving),
        PrivateFormat::Gedcom(GedcomVersion::V551),
        ExportOptions::default(),
    )
    .unwrap();
    assert_eq!(export.report.removed_people, 2);
    assert!(export.notes.is_empty());
    assert_eq!(export.report.people_in_output(), 1);
}

#[test]
fn name_parts_of_the_living_never_reach_the_copy() {
    // Structured name parts are a second copy of the name: they must be
    // cleared too, or a living person's surname survives RedactLiving.
    let mut doc = TreeDocument::new();
    let id = doc
        .add_person(PersonData {
            birth: "1990".into(),
            ..PersonData::default()
        })
        .unwrap();
    {
        let data = doc.person_data_mut(id).unwrap();
        data.set_name_part(lineage_core::NamePart::Given, "CANARYPARTGIVEN");
        data.set_name_part(lineage_core::NamePart::Surname, "CANARYPARTSURN");
    }
    assert!(doc.person(id).unwrap().data.has_name_override());

    let redacted = sanitize_privacy(&doc, &opts(PrivacyMode::RedactLiving)).document;
    let data = &redacted.person(id).unwrap().data;
    assert_eq!(data.name, "Living");
    assert!(!data.has_name_override(), "redacted name parts are cleared");

    let anonymized = sanitize_privacy(&doc, &opts(PrivacyMode::AnonymizeAll)).document;
    let data = &anonymized.person(id).unwrap().data;
    assert_eq!(data.name, "Person #1");
    assert!(
        !data.has_name_override(),
        "anonymized name parts are cleared"
    );

    for mode in [PrivacyMode::RedactLiving, PrivacyMode::AnonymizeAll] {
        for format in [
            PrivateFormat::Gedcom(GedcomVersion::V551),
            PrivateFormat::Gedcom(GedcomVersion::V70),
            PrivateFormat::Image(ExportFormat::Svg),
        ] {
            let bytes = private_bytes(&doc, mode, format);
            for canary in ["CANARYPARTGIVEN", "CANARYPARTSURN"] {
                assert!(
                    !contains_bytes(&bytes, canary),
                    "{mode:?} {format:?} leaks {canary}"
                );
            }
        }
    }
}

#[test]
fn document_fields_and_ruler_flags_of_the_living_never_survive() {
    // Unknown document-level fields can describe anyone, so every mode that
    // changes the copy clears them. A full copy keeps them (the control).
    assert!(!sanitize_privacy(&source(), &opts(PrivacyMode::None))
        .document
        .extensions()
        .is_empty());
    for mode in [
        PrivacyMode::RedactLiving,
        PrivacyMode::ExcludeLiving,
        PrivacyMode::AnonymizeAll,
    ] {
        let copy = sanitize_privacy(&source(), &opts(mode)).document;
        assert!(
            copy.extensions().is_empty(),
            "{mode:?} keeps document fields"
        );
    }
    // Ada is a living ruler: neither her redaction nor her anonymized
    // entry keeps the flag.
    let ada = lineage_core::PersonId(1);
    for mode in [PrivacyMode::RedactLiving, PrivacyMode::AnonymizeAll] {
        let copy = sanitize_privacy(&source(), &opts(mode)).document;
        assert!(
            !copy.person(ada).unwrap().data.is_ruler,
            "{mode:?} keeps the ruler flag"
        );
    }
}
