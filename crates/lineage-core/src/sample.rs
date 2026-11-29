//! A fictional, disposable sample tree for first-run exploration.
//!
//! Every name, date and place here is invented and no real person is
//! described. The desktop app opens it as an unsaved buffer that has no file
//! behind it, so Save always asks where to save and never writes over a
//! user's file.
//!
//! Four generations, sixteen people: two founding couples, the children of
//! the first generation's children marrying in, and a youngest pair whose
//! Home Person ([`SAMPLE_HOME_PERSON`]) relates to everyone else.

use crate::model::{MarriageData, PersonData, PersonId, Sex, TreeDocument};

/// Name of the sample tree's Home Person. The tree is built with this person
/// set as the Home Person, so relationships to them can be explored at once.
pub const SAMPLE_HOME_PERSON: &str = "Juno Hale";

/// Title shown for the sample tree while it is open and unsaved.
pub const SAMPLE_TITLE: &str = "Sample Tree (unsaved)";

/// One sample person's recorded facts.
struct Spec {
    name: &'static str,
    sex: Sex,
    born: &'static str,
    born_at: &'static str,
    died: &'static str,
    died_at: &'static str,
    notes: &'static str,
}

const NO_NOTES: &str = "";

fn person(doc: &mut TreeDocument, s: &Spec) -> PersonId {
    doc.add_person(PersonData {
        name: s.name.into(),
        sex: s.sex,
        birth: s.born.into(),
        birth_place: s.born_at.into(),
        death: s.died.into(),
        death_place: s.died_at.into(),
        notes: s.notes.into(),
        ..PersonData::default()
    })
    .expect("a sample tree of sixteen people cannot exhaust the id space")
}

/// Builds the sample tree with [`SAMPLE_HOME_PERSON`] as its Home Person.
///
/// The tree is built only through the public document API, so every
/// invariant holds by construction and it validates without errors or
/// warnings.
pub fn sample_tree() -> TreeDocument {
    let mut d = TreeDocument::new();
    let mut add = |s: Spec| person(&mut d, &s);
    let note = "Fictional sample family for trying out Lineage. No one here is real. \
                Changes stay in memory until you choose Save As…";

    // Generation 1
    let henrik = add(Spec {
        name: "Henrik Aldermoor",
        sex: Sex::Male,
        born: "1856-04-02",
        born_at: "Wrenfield",
        died: "1929-11-18",
        died_at: "Wrenfield",
        notes: note,
    });
    let clara = add(Spec {
        name: "Clara Aldermoor",
        sex: Sex::Female,
        born: "1861-09-09",
        born_at: "Lowmere",
        died: "1938-02-14",
        died_at: "Wrenfield",
        notes: NO_NOTES,
    });
    let silas = add(Spec {
        name: "Silas Marrow",
        sex: Sex::Male,
        born: "1858-06-21",
        born_at: "Saltcombe",
        died: "1931-03-03",
        died_at: "Saltcombe",
        notes: NO_NOTES,
    });
    let ines = add(Spec {
        name: "Ines Marrow",
        sex: Sex::Female,
        born: "1862-01-30",
        born_at: "Ostrow",
        died: "1944-07-12",
        died_at: "Saltcombe",
        notes: NO_NOTES,
    });

    // Generation 2
    let thomas = add(Spec {
        name: "Thomas Aldermoor",
        sex: Sex::Male,
        born: "1885-03-14",
        born_at: "Wrenfield",
        died: "1957-08-30",
        died_at: "Lowmere",
        notes: NO_NOTES,
    });
    let ada = add(Spec {
        name: "Ada Aldermoor",
        sex: Sex::Female,
        born: "1888-11-02",
        born_at: "Wrenfield",
        died: "1960-05-19",
        died_at: "Ostrow",
        notes: NO_NOTES,
    });
    let oskar = add(Spec {
        name: "Oskar Lindqvist",
        sex: Sex::Male,
        born: "1884-07-07",
        born_at: "Ostrow",
        died: "1950-12-01",
        died_at: "Ostrow",
        notes: NO_NOTES,
    });
    let eleanor = add(Spec {
        name: "Eleanor Marrow",
        sex: Sex::Female,
        born: "1890-04-17",
        born_at: "Saltcombe",
        died: "1975-10-26",
        died_at: "Saltcombe",
        notes: NO_NOTES,
    });

    // Generation 3
    let mira = add(Spec {
        name: "Mira Aldermoor",
        sex: Sex::Female,
        born: "1913-05-05",
        born_at: "Wrenfield",
        died: "2001-01-08",
        died_at: "Lowmere",
        notes: NO_NOTES,
    });
    let felix = add(Spec {
        name: "Felix Aldermoor",
        sex: Sex::Male,
        born: "1916-09-12",
        born_at: "Wrenfield",
        died: "1944-06-06",
        died_at: "Ostrow",
        notes: NO_NOTES,
    });
    let ruth = add(Spec {
        name: "Ruth Aldermoor",
        sex: Sex::Female,
        born: "1921-02-28",
        born_at: "Wrenfield",
        died: "2009-04-11",
        died_at: "Lowmere",
        notes: NO_NOTES,
    });
    let daniel = add(Spec {
        name: "Daniel Hale",
        sex: Sex::Male,
        born: "1910-01-25",
        born_at: "Millbrook",
        died: "1981-02-02",
        died_at: "Millbrook",
        notes: NO_NOTES,
    });
    let anders = add(Spec {
        name: "Anders Lindqvist",
        sex: Sex::Male,
        born: "1919-12-03",
        born_at: "Ostrow",
        died: "1990-06-17",
        died_at: "Ostrow",
        notes: NO_NOTES,
    });
    let maud = add(Spec {
        name: "Maud Berglund",
        sex: Sex::Female,
        born: "1923-10-10",
        born_at: "Lowmere",
        died: "",
        died_at: "",
        notes: NO_NOTES,
    });

    // Generation 4
    let juno = add(Spec {
        name: SAMPLE_HOME_PERSON,
        sex: Sex::Female,
        born: "1942-03-15",
        born_at: "Millbrook",
        died: "",
        died_at: "",
        notes: "The sample's Home Person. Relationships to everyone else in the \
                tree are measured from here.",
    });
    let lars = add(Spec {
        name: "Lars Lindqvist",
        sex: Sex::Male,
        born: "1946-08-22",
        born_at: "Ostrow",
        died: "",
        died_at: "",
        notes: NO_NOTES,
    });

    // Links are made through the document API, so the invariants hold.
    let marry = |d: &mut TreeDocument, a: PersonId, b: PersonId, date: &str, place: &str| {
        d.link_partners(a, b).expect("sample partners are distinct");
        d.set_marriage(
            a,
            b,
            MarriageData {
                date: date.into(),
                place: place.into(),
            },
        )
        .expect("sample partners exist");
    };
    let parents = |d: &mut TreeDocument, child: PersonId, mother: PersonId, father: PersonId| {
        d.link_parent(mother, child)
            .expect("sample parent links are acyclic");
        d.link_parent(father, child)
            .expect("sample parent links are acyclic");
    };

    marry(&mut d, henrik, clara, "1883", "Wrenfield");
    marry(&mut d, silas, ines, "1884", "Saltcombe");
    marry(&mut d, thomas, eleanor, "1912", "Saltcombe");
    marry(&mut d, ada, oskar, "1913", "Ostrow");
    marry(&mut d, daniel, mira, "1936", "Lowmere");
    marry(&mut d, anders, maud, "1945", "Ostrow");

    parents(&mut d, thomas, clara, henrik);
    parents(&mut d, ada, clara, henrik);
    parents(&mut d, eleanor, ines, silas);
    parents(&mut d, mira, eleanor, thomas);
    parents(&mut d, felix, eleanor, thomas);
    parents(&mut d, ruth, eleanor, thomas);
    parents(&mut d, anders, ada, oskar);
    parents(&mut d, juno, mira, daniel);
    parents(&mut d, lars, maud, anders);

    d.set_home_person(Some(juno))
        .expect("the Home Person is a sample person");
    d
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::TreeDocument;
    use crate::validation::{validate_with, Severity, ValidationOptions};

    /// Generations from the oldest person up: the depth of the longest
    /// ancestor chain, counting the person itself as generation 1.
    fn depth(doc: &TreeDocument, id: PersonId) -> usize {
        1 + doc
            .parents_of(id)
            .into_iter()
            .map(|p| depth(doc, p))
            .max()
            .unwrap_or(0)
    }

    fn named(doc: &TreeDocument, name: &str) -> PersonId {
        doc.people()
            .find(|p| p.data.name == name)
            .map(|p| p.id)
            .unwrap_or_else(|| panic!("sample has no {name}"))
    }

    #[test]
    fn sample_has_four_generations_and_sixteen_people() {
        let doc = sample_tree();
        assert_eq!(doc.len(), 16);
        let deepest = doc.person_ids().map(|id| depth(&doc, id)).max();
        assert_eq!(deepest, Some(4));
    }

    #[test]
    fn sample_validates_without_errors_or_warnings() {
        let doc = sample_tree();
        let report = validate_with(&doc, &ValidationOptions::new());
        let problems: Vec<_> = report
            .issues
            .iter()
            .filter(|i| i.severity != Severity::Info)
            .collect();
        assert!(problems.is_empty(), "{problems:#?}");
    }

    #[test]
    fn sample_has_the_default_home_person() {
        let doc = sample_tree();
        assert_eq!(doc.home_person(), Some(named(&doc, SAMPLE_HOME_PERSON)));
    }

    #[test]
    fn sample_is_fictional_and_relations_read_correctly() {
        let doc = sample_tree();
        let juno = named(&doc, SAMPLE_HOME_PERSON);
        let mira = named(&doc, "Mira Aldermoor");
        let felix = named(&doc, "Felix Aldermoor");
        let lars = named(&doc, "Lars Lindqvist");
        assert_eq!(doc.parents_of(juno), vec![mira, named(&doc, "Daniel Hale")]);
        assert_eq!(doc.parents_of(felix), doc.parents_of(mira));
        let rel = crate::find_relationships(&doc, juno, lars).unwrap();
        assert_eq!(rel.headline(), "Second cousin");
    }

    #[test]
    fn sample_round_trips_through_the_file_format() {
        let doc = sample_tree();
        let json = crate::file::to_json(&doc);
        let back = crate::file::from_json(&json).unwrap();
        assert_eq!(back, doc);
        assert_eq!(back.home_person(), doc.home_person());
    }
}
