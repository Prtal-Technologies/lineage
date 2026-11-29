//! Relationship validation engine (ROADMAP 7.6): structural errors on raw
//! graph parts and documents, historical plausibility warnings with
//! conservative handling of partial / approximate dates, connectivity
//! notes, deterministic ordering and strictly non-destructive behaviour.

use lineage_core::{
    validate, validate_parts, validate_with, GraphParts, IssueKind, MarriageData, Person,
    PersonData, PersonId, Severity, Sex, TreeDocument, ValidationOptions, ValidationReport,
};

fn opts() -> ValidationOptions {
    ValidationOptions::new().with_today(2026, 6, 1)
}

fn person(id: u64, name: &str, birth: &str, death: &str) -> Person {
    Person::new(
        PersonId(id),
        PersonData {
            birth: birth.into(),
            death: death.into(),
            ..PersonData::named(name)
        },
    )
}

fn p(id: u64) -> PersonId {
    PersonId(id)
}

fn kinds(r: &ValidationReport) -> Vec<IssueKind> {
    r.issues.iter().map(|i| i.kind).collect()
}

fn only(r: &ValidationReport, kind: IssueKind) -> Vec<Vec<PersonId>> {
    r.of_kind(kind).map(|i| i.people.clone()).collect()
}

/// A connected family of three with no dates.
fn family_parts() -> GraphParts {
    GraphParts {
        people: vec![
            person(1, "Mother", "", ""),
            person(2, "Father", "", ""),
            person(3, "Child", "", ""),
        ],
        parent_child: vec![(p(1), p(3)), (p(2), p(3))],
        partners: vec![(p(1), p(2))],
        marriages: vec![],
    }
}

/// Builds a document: `people` as (name, birth, death, sex), links by
/// 0-based index.
fn doc_of(
    people: &[(&str, &str, &str, Sex)],
    parent_child: &[(usize, usize)],
    partners: &[(usize, usize, &str)],
) -> (TreeDocument, Vec<PersonId>) {
    let mut doc = TreeDocument::new();
    let ids: Vec<PersonId> = people
        .iter()
        .map(|&(n, b, d, sex)| {
            doc.add_person(PersonData {
                birth: b.into(),
                death: d.into(),
                sex,
                ..PersonData::named(n)
            })
            .unwrap()
        })
        .collect();
    for &(a, b) in parent_child {
        doc.link_parent(ids[a], ids[b]).unwrap();
    }
    for &(a, b, date) in partners {
        doc.link_partners(ids[a], ids[b]).unwrap();
        if !date.is_empty() {
            doc.set_marriage(
                ids[a],
                ids[b],
                MarriageData {
                    date: date.into(),
                    place: String::new(),
                },
            )
            .unwrap();
        }
    }
    (doc, ids)
}

const U: Sex = Sex::Unspecified;

// ----- structural errors on raw parts -------------------------------------

#[test]
fn a_well_formed_family_is_clean_on_parts_and_document() {
    let parts = family_parts();
    let report = validate_parts(&parts, &opts());
    assert!(report.issues.is_empty(), "{:?}", report.issues);
    assert!(report.is_clean());
    assert_eq!(report.people_checked, 3);

    let (doc, _) = doc_of(
        &[("M", "", "", U), ("F", "", "", U), ("C", "", "", U)],
        &[(0, 2), (1, 2)],
        &[(0, 1, "")],
    );
    assert!(validate_with(&doc, &opts()).issues.is_empty());
    assert_eq!(GraphParts::from_document(&doc).parent_child.len(), 2);
}

#[test]
fn ancestry_cycles_are_errors() {
    let mut parts = family_parts();
    parts.people.push(person(4, "Grandchild", "", ""));
    // 3 -> 4 -> 1 -> 3 closes a loop.
    parts.parent_child.push((p(3), p(4)));
    parts.parent_child.push((p(4), p(1)));
    let r = validate_parts(&parts, &opts());
    assert_eq!(
        only(&r, IssueKind::AncestryCycle),
        vec![vec![p(1), p(3), p(4)]]
    );
    let issue = r.of_kind(IssueKind::AncestryCycle).next().unwrap();
    assert_eq!(issue.severity, Severity::Error);
    assert!(issue.message.contains("own ancestors"), "{}", issue.message);
    // Two-person cycle.
    let parts = GraphParts {
        people: vec![person(1, "A", "", ""), person(2, "B", "", "")],
        parent_child: vec![(p(1), p(2)), (p(2), p(1))],
        ..GraphParts::default()
    };
    let r = validate_parts(&parts, &opts());
    assert_eq!(only(&r, IssueKind::AncestryCycle), vec![vec![p(1), p(2)]]);
    // Partner check sees them as each other's ancestors too, but no
    // partnership exists here.
    assert_eq!(r.error_count(), 1);
}

#[test]
fn self_references_are_errors() {
    let mut parts = family_parts();
    parts.parent_child.push((p(3), p(3)));
    parts.partners.push((p(2), p(2)));
    parts.marriages.push((p(1), p(1), MarriageData::default()));
    let r = validate_parts(&parts, &opts());
    let selfs: Vec<_> = r.of_kind(IssueKind::SelfReference).collect();
    assert_eq!(selfs.len(), 3);
    assert!(selfs.iter().all(|i| i.severity == Severity::Error));
    assert!(selfs.iter().any(|i| i
        .message
        .contains("Child (#3) is recorded as their own parent")));
    assert!(selfs.iter().any(|i| i
        .message
        .contains("Father (#2) is recorded as their own partner")));
    // A self-loop is not also reported as a cycle.
    assert_eq!(r.of_kind(IssueKind::AncestryCycle).count(), 0);
}

#[test]
fn duplicate_relationships_are_errors() {
    let mut parts = family_parts();
    parts.parent_child.push((p(1), p(3)));
    parts.partners.push((p(2), p(1))); // reversed orientation still duplicates
    parts.marriages.push((p(1), p(2), MarriageData::default()));
    parts.marriages.push((p(2), p(1), MarriageData::default()));
    let r = validate_parts(&parts, &opts());
    let dups = only(&r, IssueKind::DuplicateRelationship);
    assert_eq!(dups.len(), 3, "{:?}", r.issues);
    assert!(dups.contains(&vec![p(1), p(3)]));
    assert!(dups.contains(&vec![p(1), p(2)]));
    // Duplicates collapse, so the child still has exactly two parents.
    assert_eq!(r.of_kind(IssueKind::TooManyParents).count(), 0);
}

#[test]
fn duplicate_person_ids_are_errors() {
    let mut parts = family_parts();
    parts.people.push(person(3, "Impostor", "", ""));
    let r = validate_parts(&parts, &opts());
    let issue = r.of_kind(IssueKind::DuplicatePersonId).next().unwrap();
    assert_eq!(issue.people, vec![p(3)]);
    assert!(issue.message.contains("Impostor"));
    assert_eq!(r.people_checked, 3);
}

#[test]
fn dangling_references_are_errors() {
    let mut parts = family_parts();
    parts.parent_child.push((p(99), p(3)));
    parts.partners.push((p(3), p(98)));
    parts
        .marriages
        .push((p(97), p(96), MarriageData::default()));
    let r = validate_parts(&parts, &opts());
    let dangling: Vec<_> = r.of_kind(IssueKind::DanglingReference).collect();
    assert_eq!(dangling.len(), 3, "{:?}", r.issues);
    assert!(dangling
        .iter()
        .any(|i| i.message.contains("missing person #99")));
    assert!(dangling
        .iter()
        .any(|i| i.message.contains("missing person #97 and #96")));
    assert!(dangling.iter().all(|i| i.severity == Severity::Error));
    // Dangling links are left out of the other checks.
    assert_eq!(r.of_kind(IssueKind::TooManyParents).count(), 0);
}

#[test]
fn marriage_details_for_non_partners_are_errors() {
    let mut parts = family_parts();
    parts.marriages.push((
        p(3),
        p(1),
        MarriageData {
            date: "1900".into(),
            place: "Paris".into(),
        },
    ));
    let r = validate_parts(&parts, &opts());
    assert_eq!(
        only(&r, IssueKind::MarriageWithoutPartnership),
        vec![vec![p(1), p(3)]]
    );
}

#[test]
fn more_than_two_parents_is_an_error() {
    let mut parts = family_parts();
    parts.people.push(person(4, "Third", "", ""));
    parts.parent_child.push((p(4), p(3)));
    let r = validate_parts(&parts, &opts());
    let issue = r.of_kind(IssueKind::TooManyParents).next().unwrap();
    assert_eq!(issue.people, vec![p(3), p(1), p(2), p(4)]);
    assert!(issue.message.contains("has 3 parents"), "{}", issue.message);
}

#[test]
fn partners_who_are_ancestor_and_descendant_are_errors() {
    let mut parts = family_parts();
    parts.people.push(person(4, "Grandchild", "", ""));
    parts.parent_child.push((p(3), p(4)));
    parts.partners.push((p(4), p(1))); // grandmother and grandchild
    let r = validate_parts(&parts, &opts());
    let issue = r.of_kind(IssueKind::PartnerIsRelative).next().unwrap();
    assert_eq!(issue.people, vec![p(1), p(4)], "ancestor first");
    assert_eq!(issue.severity, Severity::Error);
    assert!(issue
        .message
        .contains("Mother (#1) is an ancestor of Grandchild (#4)"));
}

#[test]
fn a_document_round_trip_through_parts_matches_direct_validation() {
    let (doc, _) = doc_of(
        &[
            ("M", "1850", "1840", Sex::Female),
            ("F", "1848", "", U),
            ("C", "1845", "", U),
            ("Loner", "", "", U),
        ],
        &[(0, 2), (1, 2)],
        &[(0, 1, "1830")],
    );
    let direct = validate_with(&doc, &opts());
    let via_parts = validate_parts(&GraphParts::from_document(&doc), &opts());
    assert_eq!(direct, via_parts);
    assert!(!direct.issues.is_empty());
}

// ----- historical plausibility --------------------------------------------

#[test]
fn death_before_birth_and_long_lifespans_warn() {
    let (doc, ids) = doc_of(
        &[
            ("Backwards", "1900", "1850", U),
            ("Old", "1800", "1950", U),
            ("Fine", "1800", "1900", U),
        ],
        &[],
        &[(0, 1, ""), (1, 2, "")],
    );
    let r = validate_with(&doc, &opts());
    assert_eq!(only(&r, IssueKind::DeathBeforeBirth), vec![vec![ids[0]]]);
    assert_eq!(only(&r, IssueKind::ImplausibleLifespan), vec![vec![ids[1]]]);
    assert_eq!(r.warning_count(), 2);
    assert_eq!(r.error_count(), 0);
}

#[test]
fn future_inverted_unreadable_and_very_early_dates_are_reported() {
    let (doc, ids) = doc_of(
        &[
            ("Future", "3000", "", U),
            ("Inverted", "Bet 1890 and 1880", "", U),
            ("Freeform", "spring of the flood", "", U),
            ("Ancient", "Abt 800", "", U),
        ],
        &[],
        &[(0, 1, ""), (1, 2, ""), (2, 3, "")],
    );
    let r = validate_with(&doc, &opts());
    assert_eq!(only(&r, IssueKind::FutureDate), vec![vec![ids[0]]]);
    assert_eq!(only(&r, IssueKind::InvertedDateRange), vec![vec![ids[1]]]);
    assert_eq!(only(&r, IssueKind::UnreadableDate), vec![vec![ids[2]]]);
    assert_eq!(only(&r, IssueKind::VeryEarlyDate), vec![vec![ids[3]]]);
    assert_eq!(
        r.of_kind(IssueKind::UnreadableDate)
            .next()
            .unwrap()
            .severity,
        Severity::Info
    );
    // Today itself and last year are not in the future.
    let (doc, _) = doc_of(&[("Now", "1 Jun 2026", "", U)], &[], &[]);
    assert!(validate_with(&doc, &opts()).issues.is_empty());
}

#[test]
fn unusual_parental_ages_warn() {
    let (doc, ids) = doc_of(
        &[
            ("Young", "1900", "", U),           // 0: parent at ~5
            ("Kid1", "1905", "", U),            // 1
            ("Late", "1950", "", U),            // 2: born after child
            ("Kid2", "1940", "", U),            // 3
            ("Mum", "1800", "", Sex::Female),   // 4: 60 at birth
            ("Kid3", "1860", "", U),            // 5
            ("Dad", "1800", "1850", Sex::Male), // 6: 90 at birth, dead
            ("Kid4", "1890", "", U),            // 7
        ],
        &[(0, 1), (2, 3), (4, 5), (6, 7)],
        &[],
    );
    let r = validate_with(&doc, &opts());
    assert_eq!(
        only(&r, IssueKind::ParentTooYoung),
        vec![vec![ids[0], ids[1]]]
    );
    assert_eq!(
        only(&r, IssueKind::ParentBornAfterChild),
        vec![vec![ids[2], ids[3]]]
    );
    assert_eq!(
        only(&r, IssueKind::MotherTooOld),
        vec![vec![ids[4], ids[5]]]
    );
    assert_eq!(
        only(&r, IssueKind::ParentTooOld),
        vec![vec![ids[6], ids[7]]]
    );
    assert_eq!(
        only(&r, IssueKind::BornAfterParentDeath),
        vec![vec![ids[6], ids[7]]]
    );
    let msg = &r.of_kind(IssueKind::MotherTooOld).next().unwrap().message;
    assert!(msg.contains("older than 55"), "{msg}");
}

#[test]
fn fathers_are_not_held_to_the_maternal_age_limit() {
    let (doc, _) = doc_of(
        &[
            ("Dad", "1800", "", Sex::Male),
            ("Unknown", "1800", "", U),
            ("Kid", "1865", "", U),
        ],
        &[(0, 2), (1, 2)],
        &[(0, 1, "")],
    );
    let r = validate_with(&doc, &opts());
    assert!(r.is_clean(), "{:?}", r.issues);
}

#[test]
fn posthumous_births_within_a_year_are_fine() {
    let (doc, _) = doc_of(
        &[
            ("Dad", "1800", "Mar 1840", Sex::Male),
            ("Kid", "Nov 1840", "", U),
        ],
        &[(0, 1)],
        &[],
    );
    assert!(validate_with(&doc, &opts()).is_clean());
}

#[test]
fn partial_and_approximate_dates_avoid_false_positives() {
    // Year-only dates: the parent may have been almost 13.
    let (doc, _) = doc_of(
        &[("P", "1900", "", U), ("C", "1912", "", U)],
        &[(0, 1)],
        &[],
    );
    assert!(validate_with(&doc, &opts()).is_clean());
    // But exact dates make it certain.
    let (doc, ids) = doc_of(
        &[("P", "31 Dec 1900", "", U), ("C", "1 Jan 1912", "", U)],
        &[(0, 1)],
        &[],
    );
    let r = validate_with(&doc, &opts());
    assert_eq!(
        only(&r, IssueKind::ParentTooYoung),
        vec![vec![ids[0], ids[1]]]
    );
    // Approximate dates widen: "Abt 1900" may be 1895, so a child born
    // in 1908 is not proof of a parent under 12, but one born in 1880 is
    // still certainly born before the parent.
    let (doc, _) = doc_of(
        &[("P", "Abt 1900", "", U), ("C", "1908", "", U)],
        &[(0, 1)],
        &[],
    );
    assert!(validate_with(&doc, &opts()).is_clean());
    let (doc, _) = doc_of(
        &[("P", "Abt 1900", "", U), ("C", "1880", "", U)],
        &[(0, 1)],
        &[],
    );
    assert_eq!(
        kinds(&validate_with(&doc, &opts())),
        vec![IssueKind::ParentBornAfterChild]
    );
    // Open ranges never prove anything on their open side.
    let (doc, _) = doc_of(
        &[("P", "Aft 1900", "Bef 2030", U), ("C", "Bef 1950", "", U)],
        &[(0, 1)],
        &[],
    );
    assert!(validate_with(&doc, &opts()).is_clean());
    // Free text is never compared (only noted as unreadable).
    let (doc, _) = doc_of(
        &[("P", "in the reign of Henry", "", U), ("C", "1500", "", U)],
        &[(0, 1)],
        &[],
    );
    assert_eq!(
        kinds(&validate_with(&doc, &opts())),
        vec![IssueKind::UnreadableDate]
    );
    // An ambiguous numeric date spans both readings: one reading of these
    // puts death (3 Feb) before birth (2 Mar), the other does not.
    let (doc, _) = doc_of(&[("X", "2/3/1900", "3/2/1900", U)], &[], &[]);
    assert!(validate_with(&doc, &opts()).is_clean());
}

#[test]
fn marriage_dates_are_checked_against_both_lives() {
    let (doc, ids) = doc_of(
        &[
            ("Bride", "1900", "1950", Sex::Female),
            ("Groom", "1890", "1920", Sex::Male),
        ],
        &[],
        &[(0, 1, "1895")],
    );
    let r = validate_with(&doc, &opts());
    assert_eq!(
        only(&r, IssueKind::MarriageBeforeBirth),
        vec![vec![ids[0], ids[1]]]
    );
    assert!(r.of_kind(IssueKind::MarriageAfterDeath).next().is_none());

    let (doc, ids) = doc_of(
        &[
            ("Bride", "1900", "1950", Sex::Female),
            ("Groom", "1890", "1920", Sex::Male),
        ],
        &[],
        &[(0, 1, "1925")],
    );
    let r = validate_with(&doc, &opts());
    assert_eq!(
        only(&r, IssueKind::MarriageAfterDeath),
        vec![vec![ids[1], ids[0]]],
        "the partner who had died comes first"
    );

    let (doc, _) = doc_of(
        &[("A", "1900", "", U), ("B", "1900", "", U)],
        &[],
        &[(0, 1, "Bet 1930 and 1920")],
    );
    let r = validate_with(&doc, &opts());
    assert_eq!(kinds(&r), vec![IssueKind::InvertedDateRange]);
    assert!(r.issues[0].message.contains("marriage date"));

    let (doc, _) = doc_of(
        &[("A", "1900", "", U), ("B", "1900", "", U)],
        &[],
        &[(0, 1, "the summer after the war")],
    );
    assert_eq!(
        kinds(&validate_with(&doc, &opts())),
        vec![IssueKind::UnreadableDate]
    );

    // A marriage within both lives is fine.
    let (doc, _) = doc_of(
        &[("A", "1900", "1980", U), ("B", "1902", "1970", U)],
        &[],
        &[(0, 1, "12 Jun 1925")],
    );
    assert!(validate_with(&doc, &opts()).issues.is_empty());
}

// ----- connectivity --------------------------------------------------------

#[test]
fn disconnected_people_and_branches_are_informational() {
    let (doc, ids) = doc_of(
        &[
            ("M", "", "", U),
            ("F", "", "", U),
            ("C", "", "", U),
            ("Loner", "", "", U),
            ("X", "", "", U),
            ("Y", "", "", U),
        ],
        &[(0, 2), (1, 2)],
        &[(4, 5, "")],
    );
    let r = validate_with(&doc, &opts());
    assert_eq!(only(&r, IssueKind::IsolatedPerson), vec![vec![ids[3]]]);
    assert_eq!(
        only(&r, IssueKind::DisconnectedBranch),
        vec![vec![ids[4], ids[5]]]
    );
    assert_eq!(r.error_count(), 0);
    assert_eq!(r.warning_count(), 0);
    assert_eq!(r.info_count(), 2);
    assert!(r.is_clean(), "informational notes keep a tree clean");
    let branch = r.of_kind(IssueKind::DisconnectedBranch).next().unwrap();
    assert!(branch.message.contains("main tree (3 people)"));
}

#[test]
fn ties_pick_the_lowest_ids_as_the_main_tree() {
    let (doc, ids) = doc_of(
        &[
            ("A", "", "", U),
            ("B", "", "", U),
            ("C", "", "", U),
            ("D", "", "", U),
        ],
        &[],
        &[(0, 1, ""), (2, 3, "")],
    );
    let r = validate_with(&doc, &opts());
    assert_eq!(kinds(&r), vec![IssueKind::DisconnectedBranch]);
    assert_eq!(r.issues[0].people, vec![ids[2], ids[3]]);
}

#[test]
fn every_person_is_reported_when_no_one_is_related() {
    // Regression: the first singleton used to be taken as the "main tree"
    // and silently skipped.
    let (doc, ids) = doc_of(&[("A", "", "", U), ("B", "", "", U)], &[], &[]);
    let r = validate_with(&doc, &opts());
    assert_eq!(
        only(&r, IssueKind::IsolatedPerson),
        vec![vec![ids[0]], vec![ids[1]]]
    );
    assert!(r.issues[0].message.contains("no one in this tree"));
    let (doc, ids) = doc_of(
        &[("A", "", "", U), ("B", "", "", U), ("C", "", "", U)],
        &[],
        &[],
    );
    assert_eq!(
        only(&validate_with(&doc, &opts()), IssueKind::IsolatedPerson),
        vec![vec![ids[0]], vec![ids[1]], vec![ids[2]]]
    );
    // A single person alone is not "disconnected".
    let (doc, _) = doc_of(&[("A", "", "", U)], &[], &[]);
    assert!(validate_with(&doc, &opts()).issues.is_empty());
}

#[test]
fn open_ended_birth_dates_still_prove_parental_warnings() {
    // Regression: the checks used to require all four birth bounds.
    let check = |parent: &str, child: &str| {
        let (doc, _) = doc_of(&[("P", parent, "", U), ("C", child, "", U)], &[(0, 1)], &[]);
        kinds(&validate_with(&doc, &opts()))
    };
    assert_eq!(
        check("Aft 2000", "Bef 1900"),
        vec![IssueKind::ParentBornAfterChild]
    );
    assert_eq!(
        check("Aft 1900", "Bef 1905"),
        vec![IssueKind::ParentTooYoung]
    );
    assert_eq!(check("Bef 1800", "Aft 1900"), vec![IssueKind::ParentTooOld]);
    let (doc, _) = doc_of(
        &[("M", "Bef 1800", "", Sex::Female), ("C", "Aft 1860", "", U)],
        &[(0, 1)],
        &[],
    );
    assert_eq!(
        kinds(&validate_with(&doc, &opts())),
        vec![IssueKind::MotherTooOld]
    );
    // The open side proves nothing.
    assert!(check("Aft 1900", "Aft 1905").is_empty());
    assert!(check("Bef 1900", "Bef 1950").is_empty());
}

#[test]
fn year_thresholds_follow_the_calendar_across_leap_years() {
    // Regression: 2020 has 366 days, so 1 Jan 2021 is exactly one year
    // after 1 Jan 2020, not "more than one year".
    let (doc, _) = doc_of(
        &[
            ("Dad", "1980", "1 Jan 2020", Sex::Male),
            ("Kid", "1 Jan 2021", "", U),
        ],
        &[(0, 1)],
        &[],
    );
    assert!(validate_with(&doc, &opts()).is_clean());
    let (doc, ids) = doc_of(
        &[
            ("Dad", "1980", "1 Jan 2020", Sex::Male),
            ("Kid", "2 Jan 2021", "", U),
        ],
        &[(0, 1)],
        &[],
    );
    assert_eq!(
        only(
            &validate_with(&doc, &opts()),
            IssueKind::BornAfterParentDeath
        ),
        vec![vec![ids[0], ids[1]]]
    );
    // A leap-day birth: 120 years after 29 Feb 1896 is 29 Feb 2016 (a
    // leap year); 121 years lands in 2017, which has no 29 Feb, so the
    // anniversary is read as 1 Mar and 1 Mar is not yet "more than".
    let lifespan = |birth: &str, death: &str| {
        let (doc, _) = doc_of(&[("X", birth, death, U)], &[], &[]);
        kinds(&validate_with(&doc, &opts()))
    };
    assert!(lifespan("29 Feb 1896", "29 Feb 2016").is_empty());
    assert_eq!(
        lifespan("29 Feb 1896", "1 Mar 2016"),
        vec![IssueKind::ImplausibleLifespan]
    );
    let long = ValidationOptions {
        max_lifespan_years: 121,
        ..opts()
    };
    let (doc, _) = doc_of(&[("X", "29 Feb 1896", "1 Mar 2017", U)], &[], &[]);
    assert!(validate_with(&doc, &long).is_clean());
    let (doc, _) = doc_of(&[("X", "29 Feb 1896", "2 Mar 2017", U)], &[], &[]);
    assert_eq!(
        kinds(&validate_with(&doc, &long)),
        vec![IssueKind::ImplausibleLifespan]
    );
    // Parental age: exactly 12 years is not "younger than 12"; one day
    // short is. 29 Feb 1888 + 12 years lands in 1900 (no leap day), read
    // as 28 Feb so the check never fires early.
    let parent = |p: &str, c: &str| {
        let (doc, _) = doc_of(&[("P", p, "", U), ("C", c, "", U)], &[(0, 1)], &[]);
        kinds(&validate_with(&doc, &opts()))
    };
    assert!(parent("29 Feb 1904", "29 Feb 1916").is_empty());
    assert_eq!(
        parent("29 Feb 1904", "28 Feb 1916"),
        vec![IssueKind::ParentTooYoung]
    );
    assert!(parent("29 Feb 1888", "28 Feb 1900").is_empty());
    assert_eq!(
        parent("29 Feb 1888", "27 Feb 1900"),
        vec![IssueKind::ParentTooYoung]
    );
    // Too old: exactly 85 years is not "older than 85".
    assert!(parent("1 Jan 1800", "1 Jan 1885").is_empty());
    assert_eq!(
        parent("1 Jan 1800", "2 Jan 1885"),
        vec![IssueKind::ParentTooOld]
    );
}

// ----- report shape & non-destructiveness ------------------------------------

#[test]
fn reports_are_sorted_by_severity_and_deterministic() {
    let mut parts = family_parts();
    parts.people.push(person(4, "Loner", "", ""));
    parts.people.push(person(5, "Backwards", "1900", "1800"));
    parts.parent_child.push((p(3), p(3)));
    parts.partners.push((p(5), p(4)));
    let a = validate_parts(&parts, &opts());
    let b = validate_parts(&parts, &opts());
    assert_eq!(a, b);
    let severities: Vec<Severity> = a.issues.iter().map(|i| i.severity).collect();
    let mut sorted = severities.clone();
    sorted.sort();
    assert_eq!(severities, sorted);
    assert_eq!(a.issues[0].severity, Severity::Error);
    assert_eq!(
        a.error_count() + a.warning_count() + a.info_count(),
        a.issues.len()
    );
    assert!(a.involving(p(5)).count() >= 1);
    for i in &a.issues {
        assert_eq!(i.severity, i.kind.severity());
        assert!(!i.message.is_empty());
        assert!(!i.kind.code().is_empty() && !i.kind.label().is_empty());
    }
}

#[test]
fn validation_never_changes_the_tree() {
    let (doc, _) = doc_of(
        &[
            ("M", "1950", "1900", Sex::Female),
            ("F", "Bet 1890 and 1880", "", U),
            ("C", "1700", "3000", U),
            ("Loner", "spring", "", U),
        ],
        &[(0, 2), (1, 2)],
        &[(0, 1, "1800")],
    );
    let before = doc.clone();
    let json_before = lineage_core::file::to_json(&doc);
    let report = validate(&doc);
    assert!(report.warning_count() > 0);
    assert_eq!(doc, before, "validation is read-only");
    assert_eq!(lineage_core::file::to_json(&doc), json_before);
    // Dates are reported verbatim, never normalised or "fixed".
    assert!(report
        .issues
        .iter()
        .any(|i| i.message.contains("\"Bet 1890 and 1880\"")));
    let parts = GraphParts::from_document(&doc);
    let copy = parts.clone();
    validate_parts(&parts, &opts());
    assert_eq!(parts, copy);
}
