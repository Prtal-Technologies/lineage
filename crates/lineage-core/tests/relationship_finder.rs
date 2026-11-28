//! End-to-end relationship finding through the public API, including a
//! tree that went through a `.lineage` save / load and a GEDCOM round trip.

use lineage_core::{
    export_gedcom, find_relationships, import_gedcom, load, save, BloodLine, PathKind, PersonData,
    PersonId, RelationshipSummary, StepKind, TreeDocument, TreeError, MAX_RELATIONSHIP_PATHS,
};

fn p(name: &str) -> PersonData {
    PersonData::named(name)
}

fn by_name(doc: &TreeDocument, name: &str) -> PersonId {
    doc.people()
        .find(|x| x.data.name == name)
        .unwrap_or_else(|| panic!("{name} exists"))
        .id
}

fn labels(doc: &TreeDocument, a: &str, b: &str) -> Vec<String> {
    find_relationships(doc, by_name(doc, a), by_name(doc, b))
        .unwrap()
        .labels()
        .into_iter()
        .map(str::to_owned)
        .collect()
}

/// Four generations with an in-law, a half sibling, and cousins who
/// married and had a child (pedigree collapse).
fn sample_tree() -> TreeDocument {
    let mut d = TreeDocument::new();
    let arthur = d.add_person(p("Arthur")).unwrap();
    let beatrice = d.add_partner(arthur, p("Beatrice")).unwrap();
    let carl = d.add_child_with(arthur, Some(beatrice), p("Carl")).unwrap();
    let dora = d.add_child_with(arthur, Some(beatrice), p("Dora")).unwrap();
    let erin = d.add_partner(carl, p("Erin")).unwrap();
    let frank = d.add_partner(dora, p("Frank")).unwrap();
    let gwen = d.add_child_with(carl, Some(erin), p("Gwen")).unwrap();
    let hugo = d.add_child_with(dora, Some(frank), p("Hugo")).unwrap();
    // Carl's child with someone else.
    let iris = d.add_person(p("Iris")).unwrap();
    d.add_child_with(carl, Some(iris), p("Jack")).unwrap();
    // The first cousins Gwen and Hugo married.
    d.link_partners(gwen, hugo).unwrap();
    d.add_child_with(gwen, Some(hugo), p("Kim")).unwrap();
    // Someone with no recorded links.
    d.add_person(p("Lone")).unwrap();
    d
}

fn assert_paths_are_valid(doc: &TreeDocument, s: &RelationshipSummary) {
    assert!(s.paths.len() <= MAX_RELATIONSHIP_PATHS + 1);
    for path in &s.paths {
        assert_eq!(path.steps.first().unwrap().from, s.a);
        assert_eq!(path.steps.last().unwrap().to, s.b);
        for w in path.steps.windows(2) {
            assert_eq!(w[0].to, w[1].from);
        }
        for st in &path.steps {
            let ok = match st.kind {
                StepKind::Parent => doc.parents_of(st.from).contains(&st.to),
                StepKind::Child => doc.children_of(st.from).contains(&st.to),
                StepKind::Partner => doc.are_partners(st.from, st.to),
            };
            assert!(ok, "{st:?} is a recorded link");
        }
        let people = path.people();
        for c in &path.common_ancestors {
            assert!(people.contains(c));
            assert!(*c == s.a || *c == s.b || doc.is_ancestor(*c, s.a));
        }
    }
}

#[test]
fn sample_tree_relationships() {
    let d = sample_tree();
    assert_eq!(labels(&d, "Gwen", "Arthur"), ["Grandparent"]);
    assert_eq!(labels(&d, "Arthur", "Kim"), ["Great-grandchild"]);
    assert_eq!(labels(&d, "Carl", "Dora"), ["Full sibling"]);
    assert_eq!(labels(&d, "Gwen", "Jack"), ["Half sibling"]);
    assert_eq!(labels(&d, "Gwen", "Dora"), ["Aunt/Uncle"]);
    assert_eq!(labels(&d, "Jack", "Hugo"), ["First cousin"]);
    assert_eq!(
        labels(&d, "Jack", "Kim"),
        ["Half niece/nephew", "First cousin once removed"]
    );
    assert_eq!(labels(&d, "Gwen", "Hugo"), ["Partner", "First cousin"]);
    assert_eq!(labels(&d, "Erin", "Carl"), ["Partner"]);
    assert_eq!(labels(&d, "Erin", "Arthur"), ["Parent-in-law"]);
    assert_eq!(
        labels(&d, "Erin", "Iris"),
        ["Related by partnership (3 links)"]
    );
    assert!(labels(&d, "Lone", "Arthur").is_empty());

    // Kim descends from Arthur through both parents.
    let s = find_relationships(&d, by_name(&d, "Kim"), by_name(&d, "Arthur")).unwrap();
    assert_eq!(s.paths.len(), 2);
    assert!(s.paths.iter().all(|p| p.kind == PathKind::Blood));
    assert!(s.paths.iter().all(|p| p.generations == Some((3, 0))));

    for a in d.person_ids() {
        for b in d.person_ids() {
            match find_relationships(&d, a, b) {
                Ok(s) => assert_paths_are_valid(&d, &s),
                Err(e) => {
                    assert_eq!(a, b);
                    assert_eq!(e, TreeError::SelfLink);
                }
            }
        }
    }
}

#[test]
fn relationships_survive_save_load_and_gedcom() {
    let d = sample_tree();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("family.lineage");
    save(&d, &path).unwrap();
    let loaded = load(&path).unwrap();
    let imported = import_gedcom(&export_gedcom(&d)).unwrap().document;
    for (a, b) in [
        ("Gwen", "Hugo"),
        ("Jack", "Kim"),
        ("Kim", "Arthur"),
        ("Erin", "Arthur"),
        ("Gwen", "Jack"),
        ("Lone", "Kim"),
    ] {
        let want = labels(&d, a, b);
        assert_eq!(labels(&loaded, a, b), want, "{a}/{b} after load");
        assert_eq!(labels(&imported, a, b), want, "{a}/{b} after GEDCOM");
    }
}

#[test]
fn collateral_lines_report_their_shared_ancestors() {
    let d = sample_tree();
    let s = find_relationships(&d, by_name(&d, "Jack"), by_name(&d, "Hugo")).unwrap();
    let path = &s.paths[0];
    let couple = vec![by_name(&d, "Arthur"), by_name(&d, "Beatrice")];
    assert_eq!(path.common_ancestors, couple);
    assert_eq!(path.blood_line, Some(BloodLine::Full));
    assert_eq!(path.generations, Some((2, 2)));
    assert_eq!(
        path.parent_child_edges().len(),
        6,
        "4 steps + 2 from Beatrice"
    );
    assert!(path.partner_edges().is_empty());
}
