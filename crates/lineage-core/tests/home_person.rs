//! The per-project Home Person anchor: file format, dangling anchors, and
//! what happens to it when its person is merged away or left out of a copy.

use lineage_core::file::{from_json, to_json, FileError};
use lineage_core::{
    sanitize_privacy, MergePlan, PersonData, PersonId, PrivacyMode, PrivacyOptions, TreeDocument,
};

fn named(name: &str) -> PersonData {
    PersonData::named(name)
}

fn two_people() -> (TreeDocument, PersonId, PersonId) {
    let mut d = TreeDocument::new();
    let a = d.add_person(named("Ann")).unwrap();
    let b = d.add_person(named("Ben")).unwrap();
    (d, a, b)
}

#[test]
fn a_tree_without_a_home_person_is_written_without_the_field() {
    let (mut d, a, b) = two_people();
    d.link_parent(a, b).unwrap();
    let json = to_json(&d);
    assert!(!json.contains("home_person"), "{json}");
    let reread = from_json(&json).unwrap();
    assert_eq!(reread.home_person(), None);
    assert_eq!(to_json(&reread), json, "load and save is byte-identical");
}

#[test]
fn a_home_person_round_trips_through_the_file() {
    let (mut d, _a, b) = two_people();
    d.set_home_person(Some(b)).unwrap();
    let json = to_json(&d);
    assert!(json.contains("\"home_person\": 2"), "{json}");
    let reread = from_json(&json).unwrap();
    assert_eq!(reread.home_person(), Some(b));
    assert_eq!(reread, d);
}

#[test]
fn a_dangling_home_person_in_a_file_is_rejected() {
    let (mut d, _a, b) = two_people();
    d.set_home_person(Some(b)).unwrap();
    let json = to_json(&d).replace("\"home_person\": 2", "\"home_person\": 42");
    match from_json(&json) {
        Err(FileError::Invalid(msg)) => assert!(msg.contains("42"), "{msg}"),
        other => panic!("expected Invalid, got {other:?}"),
    }
}

#[test]
fn merging_the_home_person_away_moves_the_anchor_to_the_kept_person() {
    let (mut d, keep, absorb) = two_people();
    d.set_home_person(Some(absorb)).unwrap();
    let plan = MergePlan::new(&d, keep, absorb).unwrap();
    d.merge_people(&plan).unwrap();
    assert!(!d.contains(absorb));
    assert_eq!(d.home_person(), Some(keep));
}

#[test]
fn merging_another_person_leaves_the_anchor_alone() {
    let mut d = TreeDocument::new();
    let home = d.add_person(named("Home")).unwrap();
    let keep = d.add_person(named("Keep")).unwrap();
    let absorb = d.add_person(named("Absorb")).unwrap();
    d.set_home_person(Some(home)).unwrap();
    let plan = MergePlan::new(&d, keep, absorb).unwrap();
    d.merge_people(&plan).unwrap();
    assert_eq!(d.home_person(), Some(home));
}

#[test]
fn excluding_living_people_clears_an_anchor_that_was_left_out() {
    let mut d = TreeDocument::new();
    let living = d
        .add_person(PersonData {
            birth: "1990".into(),
            ..named("Living Home")
        })
        .unwrap();
    let dead = d
        .add_person(PersonData {
            birth: "1900".into(),
            death: "1950".into(),
            ..named("Gone")
        })
        .unwrap();
    d.set_home_person(Some(living)).unwrap();

    let opts = PrivacyOptions::new(PrivacyMode::ExcludeLiving).with_reference_date(2026, 11, 29);
    let copy = sanitize_privacy(&d, &opts).document;
    assert!(!copy.contains(living));
    assert_eq!(copy.home_person(), None);
    assert!(copy.contains(dead));

    // An anchor on a deceased person survives the same copy.
    d.set_home_person(Some(dead)).unwrap();
    let copy = sanitize_privacy(&d, &opts).document;
    assert_eq!(copy.home_person(), Some(dead));
}

#[test]
fn redacting_living_people_keeps_the_anchor_on_the_redacted_record() {
    let mut d = TreeDocument::new();
    let living = d
        .add_person(PersonData {
            birth: "1990".into(),
            ..named("Living Home")
        })
        .unwrap();
    d.set_home_person(Some(living)).unwrap();
    let opts = PrivacyOptions::new(PrivacyMode::RedactLiving).with_reference_date(2026, 11, 29);
    let copy = sanitize_privacy(&d, &opts).document;
    assert_eq!(copy.home_person(), Some(living));
    assert_ne!(copy.person(living).unwrap().data.name, "Living Home");
}
