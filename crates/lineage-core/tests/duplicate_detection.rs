//! End-to-end duplicate detection through the public API, including a tree
//! that went through GEDCOM import (the usual source of duplicates).

use lineage_core::{
    find_duplicate_candidates, import_gedcom, Confidence, PersonData, PersonId, TreeDocument,
};

fn person(name: &str, birth: &str, birth_place: &str, death: &str) -> PersonData {
    PersonData {
        birth: birth.into(),
        birth_place: birth_place.into(),
        death: death.into(),
        ..PersonData::named(name)
    }
}

#[test]
fn mixed_tree_reports_only_plausible_pairs_in_order() {
    let mut d = TreeDocument::new();
    let john = d
        .add_person(person(
            "John Smith",
            "12 Mar 1880",
            "Leeds, England",
            "1950",
        ))
        .unwrap();
    let wife = d
        .add_partner(john, person("Mary Brown", "1882", "", ""))
        .unwrap();
    let son = d
        .add_child_with(john, Some(wife), person("John Smith", "1910", "", ""))
        .unwrap();
    // A second record of John typed slightly differently.
    let john2 = d
        .add_person(person("Smith, Jon", "12 march 1880", "leeds, england", ""))
        .unwrap();
    // A second record of Mary with only her name.
    let mary2 = d.add_person(person("Mary Brown", "", "", "")).unwrap();
    // Unrelated and unnamed people.
    d.add_person(person("Peter Smith", "1880", "", "")).unwrap();
    d.add_person(PersonData::default()).unwrap();
    let before = d.clone();

    let found = find_duplicate_candidates(&d);
    assert_eq!(d, before, "detection never modifies the tree");

    let pairs: Vec<(PersonId, PersonId)> = found.iter().map(|c| c.pair()).collect();
    assert_eq!(pairs.first(), Some(&(john, john2)), "{found:#?}");
    assert!(pairs.contains(&(wife, mary2)));
    // The son's birth year conflicts with the second John's.
    assert!(!pairs.contains(&(son, john2)));
    // Parent and child are never the same person.
    assert!(!pairs.contains(&(john, son)));

    let top = &found[0];
    assert_eq!(top.confidence, Confidence::High);
    assert!(top
        .reasons
        .iter()
        .any(|r| r == "Same birth date (12 Mar 1880)"));
    assert!(top
        .reasons
        .iter()
        .any(|r| r == "Same birth place (Leeds, England)"));

    let mary = found.iter().find(|c| c.pair() == (wife, mary2)).unwrap();
    assert_eq!(mary.confidence, Confidence::Medium);

    for w in found.windows(2) {
        assert!(
            (w[0].confidence, w[0].score) >= (w[1].confidence, w[1].score),
            "sorted most likely first"
        );
    }
    for c in &found {
        assert!(c.a < c.b);
        assert!(!c.reasons.is_empty());
    }
}

#[test]
fn imported_gedcom_duplicates_are_found() {
    let ged = "0 HEAD\n1 GEDC\n2 VERS 5.5.1\n1 CHAR UTF-8\n\
               0 @I1@ INDI\n1 NAME Anna /Berg/\n1 BIRT\n2 DATE 15 FEB 1944\n2 PLAC Oslo, Norway\n\
               0 @I2@ INDI\n1 NAME Anna /Berg/\n1 BIRT\n2 DATE 15 FEB 1944\n\
               0 @I3@ INDI\n1 NAME Anna /Berg/\n1 BIRT\n2 DATE 1990\n\
               0 TRLR\n";
    let doc = import_gedcom(ged).expect("valid GEDCOM").document;
    let found = find_duplicate_candidates(&doc);
    assert_eq!(found.len(), 1, "{found:#?}");
    assert_eq!(found[0].confidence, Confidence::High);
    assert!(found[0]
        .reasons
        .iter()
        .any(|r| r.starts_with("Same birth date")));
}

#[test]
fn empty_and_single_person_trees_have_no_candidates() {
    assert!(find_duplicate_candidates(&TreeDocument::new()).is_empty());
    let mut d = TreeDocument::new();
    d.add_person(PersonData::named("Only One")).unwrap();
    assert!(find_duplicate_candidates(&d).is_empty());
}

#[test]
fn large_tree_with_many_identical_names_stays_bounded() {
    use lineage_core::{scan_duplicates, DEFAULT_CANDIDATE_LIMIT};
    let mut d = TreeDocument::new();
    // Many distinct people (spread over name blocks) and a pathological
    // run of identical names.
    for i in 0..2000u32 {
        let given = format!("{}{}", char::from(b'a' + (i % 26) as u8), i);
        d.add_person(person(&format!("{given} Family{i}"), "", "", ""))
            .unwrap();
    }
    for _ in 0..600 {
        d.add_person(person("Ann Lee", "", "", "")).unwrap();
    }
    let scan = scan_duplicates(&d, DEFAULT_CANDIDATE_LIMIT);
    assert_eq!(scan.total, 600 * 599 / 2);
    assert_eq!(scan.candidates.len(), DEFAULT_CANDIDATE_LIMIT);
    assert!(scan.truncated());
    let ids: Vec<_> = scan.candidates.iter().map(|c| c.pair()).collect();
    let mut sorted = ids.clone();
    sorted.sort();
    assert_eq!(ids, sorted, "equal scores are ordered by ids");
}

#[test]
fn deep_chain_of_same_named_relatives_has_no_candidates() {
    // Every pair matches by name and birth date, but each is an ancestor
    // and descendant of the other: none may be reported. Only one
    // person's relatives are held at a time, so memory stays linear.
    let mut d = TreeDocument::new();
    let mut parent = d
        .add_person(person("John Smith", "1900", "Leeds", ""))
        .unwrap();
    for _ in 1..1200 {
        parent = d
            .add_child(parent, person("John Smith", "1900", "Leeds", ""))
            .unwrap();
    }
    // One unrelated record of the same name, by contrast, is a possible
    // duplicate of every person in the chain.
    assert!(find_duplicate_candidates(&d).is_empty());
    let loner = d
        .add_person(person("John Smith", "1900", "Leeds", ""))
        .unwrap();
    let scan = lineage_core::scan_duplicates(&d, usize::MAX);
    assert_eq!(scan.total, 1200);
    assert!(scan.candidates.iter().all(|c| c.b == loner));
}
