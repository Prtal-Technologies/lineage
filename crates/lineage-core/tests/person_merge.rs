//! Person merging & reconciliation (ROADMAP 7.5): field-level choices,
//! relationship deduplication, marriage reconciliation, unknown-field
//! preservation, graph-invariant rejection with atomic rollback and
//! preview accuracy.

use lineage_core::file::{from_json, to_json};
use lineage_core::{
    MarriageData, MergeChoices, MergeConflict, MergeError, MergeField, MergeFieldChoice, MergePlan,
    NamePart, NotesChoice, PersonData, PersonId, Sex, TreeDocument,
};

fn named(n: &str) -> PersonData {
    PersonData::named(n)
}

fn add(doc: &mut TreeDocument, n: &str) -> PersonId {
    doc.add_person(named(n)).unwrap()
}

#[test]
fn self_merge_and_missing_people_are_rejected() {
    let mut doc = TreeDocument::new();
    let a = add(&mut doc, "A");
    let before = doc.clone();
    let plan = MergePlan {
        keep: a,
        absorb: a,
        choices: MergeChoices::default(),
    };
    assert_eq!(doc.merge_people(&plan), Err(MergeError::SelfMerge(a)));
    assert_eq!(MergePlan::new(&doc, a, a), Err(MergeError::SelfMerge(a)));
    let ghost = PersonId(99);
    assert_eq!(
        MergePlan::new(&doc, a, ghost),
        Err(MergeError::UnknownPerson(ghost))
    );
    let plan = MergePlan {
        keep: ghost,
        absorb: a,
        choices: MergeChoices::default(),
    };
    assert_eq!(
        doc.preview_merge(&plan),
        Err(MergeError::UnknownPerson(ghost))
    );
    assert_eq!(
        doc.merge_people(&plan),
        Err(MergeError::UnknownPerson(ghost))
    );
    assert_eq!(doc, before);
}

#[test]
fn field_choices_pick_each_side() {
    let mut doc = TreeDocument::new();
    let a = doc
        .add_person(PersonData {
            name: "John Smith".into(),
            birth: "1850".into(),
            birth_place: String::new(),
            death: "1910".into(),
            death_place: "Leeds".into(),
            sex: Sex::Unknown,
            ..Default::default()
        })
        .unwrap();
    let mut b_data = PersonData {
        birth: "c. 1850".into(),
        birth_place: "York".into(),
        death: "1911".into(),
        death_place: "Hull".into(),
        sex: Sex::Male,
        ..Default::default()
    };
    b_data.set_name_part(NamePart::Given, "Johnny");
    b_data.set_name_part(NamePart::Surname, "Smyth");
    b_data.name = "J. Smyth".into(); // explicit override differing from name
    let b = doc.add_person(b_data.clone()).unwrap();

    // Suggested: keep A's values, fill blanks from B, prefer a known sex.
    let plan = MergePlan::new(&doc, a, b).unwrap();
    assert_eq!(plan.choices.name, MergeFieldChoice::Keep);
    assert_eq!(plan.choices.birth_place, MergeFieldChoice::Absorb);
    assert_eq!(plan.choices.sex, MergeFieldChoice::Absorb);
    assert_eq!(plan.choices.death, MergeFieldChoice::Keep);

    let mut plan = plan;
    plan.choices.set(MergeField::Name, MergeFieldChoice::Absorb);
    plan.choices
        .set(MergeField::Death, MergeFieldChoice::Absorb);
    plan.choices.set(MergeField::Sex, MergeFieldChoice::Keep);
    let preview = doc.preview_merge(&plan).unwrap();
    doc.merge_people(&plan).unwrap();
    let p = doc.person(a).unwrap();
    assert_eq!(p.data, preview.merged);
    assert_eq!(p.data.name, "J. Smyth");
    assert_eq!(p.data.name_parts, b_data.name_parts, "override preserved");
    assert!(p.data.has_name_override());
    assert_eq!(p.data.birth, "1850");
    assert_eq!(p.data.birth_place, "York");
    assert_eq!(p.data.death, "1911");
    assert_eq!(p.data.death_place, "Leeds");
    assert_eq!(p.data.sex, Sex::Unknown);
    assert!(!doc.contains(b));
    assert_eq!(doc.len(), 1);
}

#[test]
fn sex_reconciliation_prefers_definite_values() {
    let pairs = [
        (Sex::Unspecified, Sex::Female, MergeFieldChoice::Absorb),
        (Sex::Unknown, Sex::Female, MergeFieldChoice::Absorb),
        (Sex::Unspecified, Sex::Unknown, MergeFieldChoice::Absorb),
        (Sex::Male, Sex::Female, MergeFieldChoice::Keep),
        (Sex::Male, Sex::Unspecified, MergeFieldChoice::Keep),
        (Sex::Unknown, Sex::Unspecified, MergeFieldChoice::Keep),
        (Sex::Other, Sex::Unknown, MergeFieldChoice::Keep),
    ];
    for (k, a, want) in pairs {
        let keep = PersonData {
            sex: k,
            ..named("K")
        };
        let absorb = PersonData {
            sex: a,
            ..named("A")
        };
        assert_eq!(
            MergeChoices::suggested(&keep, &absorb).sex,
            want,
            "{k:?} + {a:?}"
        );
    }
}

#[test]
fn notes_keep_absorb_and_combine() {
    let mut doc = TreeDocument::new();
    let a = doc
        .add_person(PersonData {
            notes: "Baptised at St Mary.\n\nEmigrated 1880.".into(),
            ..named("A")
        })
        .unwrap();
    let b = doc
        .add_person(PersonData {
            notes: "Emigrated 1880.\n\nFarmer.".into(),
            ..named("A")
        })
        .unwrap();
    let mut plan = MergePlan::new(&doc, a, b).unwrap();
    assert_eq!(plan.choices.notes, NotesChoice::Combine);
    let notes =
        |doc: &TreeDocument, plan: &MergePlan| doc.preview_merge(plan).unwrap().merged.notes;
    assert_eq!(
        notes(&doc, &plan),
        "Baptised at St Mary.\n\nEmigrated 1880.\n\nFarmer."
    );
    plan.choices.notes = NotesChoice::Keep;
    assert_eq!(
        notes(&doc, &plan),
        "Baptised at St Mary.\n\nEmigrated 1880."
    );
    plan.choices.notes = NotesChoice::Absorb;
    assert_eq!(notes(&doc, &plan), "Emigrated 1880.\n\nFarmer.");

    // Identical notes (ignoring whitespace) are not duplicated.
    doc.person_data_mut(b).unwrap().notes = "  Baptised at St Mary.\n\nEmigrated 1880.\n".into();
    plan.choices.notes = NotesChoice::Combine;
    assert_eq!(
        notes(&doc, &plan),
        "Baptised at St Mary.\n\nEmigrated 1880."
    );
    assert_eq!(
        MergePlan::new(&doc, a, b).unwrap().choices.notes,
        NotesChoice::Keep
    );
}

#[test]
fn dynasty_fields_are_preserved() {
    let mut doc = TreeDocument::new();
    let a = add(&mut doc, "Alfred");
    let b = doc
        .add_person(PersonData {
            house: "Wessex".into(),
            title: "the Great".into(),
            is_ruler: true,
            ..named("Alfred")
        })
        .unwrap();
    let plan = MergePlan::new(&doc, a, b).unwrap();
    assert_eq!(plan.choices.house, MergeFieldChoice::Absorb);
    assert_eq!(plan.choices.title, MergeFieldChoice::Absorb);
    assert_eq!(plan.choices.ruler, MergeFieldChoice::Absorb);
    doc.merge_people(&plan).unwrap();
    let p = doc.person(a).unwrap();
    assert_eq!(p.house(), Some("Wessex"));
    assert_eq!(p.title(), Some("the Great"));
    assert!(p.data.is_ruler);
}

#[test]
fn relationships_transfer_and_deduplicate() {
    let mut doc = TreeDocument::new();
    let a = add(&mut doc, "John");
    let b = add(&mut doc, "John dup");
    let mom = add(&mut doc, "Mom");
    let dad = add(&mut doc, "Dad");
    let wife = add(&mut doc, "Wife");
    let second = add(&mut doc, "Second wife");
    let kid1 = add(&mut doc, "Kid 1");
    let kid2 = add(&mut doc, "Kid 2");
    doc.link_parent(mom, a).unwrap();
    doc.link_parent(mom, b).unwrap(); // duplicate parent link
    doc.link_parent(dad, b).unwrap(); // transferred parent
    doc.link_partners(a, wife).unwrap();
    doc.link_partners(b, wife).unwrap(); // duplicate partner link
    doc.link_partners(b, second).unwrap(); // transferred partner
    doc.link_parent(a, kid1).unwrap();
    doc.link_parent(b, kid1).unwrap(); // shared child: deduplicated
    doc.link_parent(b, kid2).unwrap(); // transferred child

    let plan = MergePlan::new(&doc, a, b).unwrap();
    let preview = doc.preview_merge(&plan).unwrap();
    assert!(!preview.is_blocked(), "{:?}", preview.conflicts);
    assert_eq!(preview.parents, vec![mom, dad]);
    assert_eq!(preview.children, vec![kid1, kid2]);
    assert_eq!(preview.partners, vec![wife, second]);
    assert_eq!(preview.transferred_parents, vec![dad]);
    assert_eq!(preview.transferred_children, vec![kid2]);
    assert_eq!(preview.transferred_partners, vec![second]);
    assert_eq!(preview.deduplicated_links, 3);

    let committed = doc.merge_people(&plan).unwrap();
    assert_eq!(committed, preview, "commit reports what the preview showed");
    assert_eq!(doc.parents_of(a), preview.parents);
    assert_eq!(doc.children_of(a), preview.children);
    assert_eq!(doc.partners_of(a), preview.partners);
    assert_eq!(doc.parents_of(kid1), vec![a]);
    assert_eq!(doc.parents_of(kid2), vec![a]);
    assert_eq!(doc.parent_child_links().count(), 4);
    assert_eq!(doc.partner_links().count(), 2);
    assert!(doc.parent_child_links().all(|(p, c)| p != b && c != b));
    // The result survives a save/load round trip (all invariants hold).
    assert_eq!(from_json(&to_json(&doc)).unwrap(), doc);
}

#[test]
fn marriage_details_are_reconciled_for_shared_partner() {
    let mut doc = TreeDocument::new();
    let a = add(&mut doc, "John");
    let b = add(&mut doc, "John dup");
    let wife = add(&mut doc, "Mary");
    let other = add(&mut doc, "Ann");
    doc.link_partners(a, wife).unwrap();
    doc.link_partners(b, wife).unwrap();
    doc.link_partners(b, other).unwrap();
    doc.set_marriage(
        a,
        wife,
        MarriageData {
            date: "1875".into(),
            place: String::new(),
        },
    )
    .unwrap();
    doc.set_marriage(
        b,
        wife,
        MarriageData {
            date: "12 MAY 1875".into(),
            place: "Leeds".into(),
        },
    )
    .unwrap();
    doc.set_marriage(
        b,
        other,
        MarriageData {
            date: "1890".into(),
            place: "York".into(),
        },
    )
    .unwrap();

    let plan = MergePlan::new(&doc, a, b).unwrap();
    let preview = doc.preview_merge(&plan).unwrap();
    assert_eq!(preview.marriages.len(), 1);
    let m = &preview.marriages[0];
    assert_eq!(m.partner, wife);
    assert!(m.has_conflict(), "different non-empty dates");
    assert_eq!(
        m.result,
        MarriageData {
            date: "1875".into(),
            place: "Leeds".into()
        }
    );
    doc.merge_people(&plan).unwrap();
    assert_eq!(doc.marriage(a, wife), Some(&m.result));
    // A transferred partnership keeps its own details.
    assert_eq!(
        doc.marriage(other, a),
        Some(&MarriageData {
            date: "1890".into(),
            place: "York".into()
        })
    );
}

#[test]
fn unknown_fields_are_preserved_on_people_and_links() {
    let json = r#"{"format":"lineage","version":2,"next_id":5,
      "people":[
        {"id":1,"name":"John","birth":"","death":"","notes":"","dna":{"kit":"K1"},"shared":"kept"},
        {"id":2,"name":"John","birth":"","death":"","notes":"","media":["a.jpg"],"shared":"absorbed"},
        {"id":3,"name":"Mary","birth":"","death":"","notes":""},
        {"id":4,"name":"Kid","birth":"","death":"","notes":""}
      ],
      "parent_child":[
        {"parent":1,"child":4,"kind":"birth"},
        {"parent":2,"child":4,"kind":"adopted","certainty":0.5}
      ],
      "partners":[
        {"a":3,"b":2,"marriage_place":"Leeds","a_role":"wife","sources":["S1"]}
      ]}"#;
    let mut doc = from_json(json).unwrap();
    let (a, b, mary, kid) = (PersonId(1), PersonId(2), PersonId(3), PersonId(4));
    let plan = MergePlan::new(&doc, a, b).unwrap();
    doc.merge_people(&plan).unwrap();

    let ext = doc.person(a).unwrap().extensions();
    assert_eq!(ext["dna"]["kit"], "K1");
    assert_eq!(ext["media"][0], "a.jpg");
    assert_eq!(ext["shared"], "kept", "kept side wins collisions");

    let link = doc.parent_link_extensions(a, kid).unwrap();
    assert_eq!(link["kind"], "birth");
    assert_eq!(link["certainty"], 0.5);

    let partner = doc.partner_link_extensions(a, mary).unwrap();
    assert_eq!(partner["a_role"], "wife");
    assert_eq!(doc.partner_link_endpoints(a, mary), Some((mary, a)));
    assert_eq!(doc.marriage(a, mary).unwrap().place, "Leeds");

    // Round trip keeps everything.
    let reloaded = from_json(&to_json(&doc)).unwrap();
    assert_eq!(reloaded, doc);
}

#[test]
fn ancestry_cycles_are_rejected_atomically() {
    let mut doc = TreeDocument::new();
    let grandpa = add(&mut doc, "Grandpa");
    let dad = doc.add_child(grandpa, named("Dad")).unwrap();
    let kid = doc.add_child(dad, named("Kid")).unwrap();
    let before = doc.clone();
    for (keep, absorb) in [(grandpa, kid), (kid, grandpa), (dad, kid), (kid, dad)] {
        let plan = MergePlan::new(&doc, keep, absorb).unwrap();
        let preview = doc.preview_merge(&plan).unwrap();
        assert!(preview.is_blocked());
        assert!(matches!(preview.conflicts[0], MergeConflict::Cycle { .. }));
        let err = doc.merge_people(&plan).unwrap_err();
        assert!(matches!(err, MergeError::Blocked(_)), "{err:?}");
        assert_eq!(doc, before, "document unchanged on error");
    }
}

#[test]
fn too_many_parents_is_rejected() {
    let mut doc = TreeDocument::new();
    let a = add(&mut doc, "John");
    let b = add(&mut doc, "John dup");
    let p1 = doc.add_parent_with(a, named("P1"), false).unwrap();
    let p2 = doc.add_parent_with(a, named("P2"), false).unwrap();
    let p3 = doc.add_parent_with(b, named("P3"), false).unwrap();
    let before = doc.clone();
    let plan = MergePlan::new(&doc, a, b).unwrap();
    let preview = doc.preview_merge(&plan).unwrap();
    assert_eq!(
        preview.conflicts,
        vec![MergeConflict::TooManyParents {
            child: a,
            parents: vec![p1, p2, p3]
        }]
    );
    assert!(doc.merge_people(&plan).is_err());
    assert_eq!(doc, before);

    // Merging one of the parents into another parent with a shared child
    // is fine (the shared child's link is deduplicated).
    let plan = MergePlan::new(&doc, p1, p2).unwrap();
    let preview = doc.merge_people(&plan).unwrap();
    assert_eq!(preview.deduplicated_links, 1);
    assert_eq!(doc.parents_of(a), vec![p1]);
}

#[test]
fn duplicate_child_with_extra_parent_is_rejected() {
    // Kid has two parents; their duplicate has a third, different one.
    let mut doc = TreeDocument::new();
    let x = add(&mut doc, "X");
    let y = add(&mut doc, "Y");
    let kid = add(&mut doc, "Kid");
    let kid_dup = add(&mut doc, "Kid dup");
    doc.link_parent(x, kid).unwrap();
    doc.link_parent(y, kid).unwrap();
    let z = doc.add_parent_with(kid_dup, named("Z"), false).unwrap();
    let plan = MergePlan::new(&doc, kid, kid_dup).unwrap();
    let preview = doc.preview_merge(&plan).unwrap();
    assert_eq!(
        preview.conflicts,
        vec![MergeConflict::TooManyParents {
            child: kid,
            parents: vec![x, y, z]
        }]
    );
}

#[test]
fn partners_becoming_relatives_are_rejected() {
    let mut doc = TreeDocument::new();
    let mom = add(&mut doc, "Mom");
    let kid = doc.add_child(mom, named("Kid")).unwrap();
    let wife = add(&mut doc, "Wife");
    doc.link_partners(kid, wife).unwrap();
    let before = doc.clone();
    // Wife absorbed into Mom: Mom would be partner of her own child.
    let plan = MergePlan::new(&doc, mom, wife).unwrap();
    let preview = doc.preview_merge(&plan).unwrap();
    assert_eq!(
        preview.conflicts,
        vec![MergeConflict::PartnerIsRelative(mom, kid)]
    );
    assert!(doc.merge_people(&plan).is_err());
    assert_eq!(doc, before);

    // Indirect: grandparent's duplicate is partner of a grandchild.
    let mut doc = TreeDocument::new();
    let gp = add(&mut doc, "GP");
    let p = doc.add_child(gp, named("P")).unwrap();
    let gc = doc.add_child(p, named("GC")).unwrap();
    let gp_dup = add(&mut doc, "GP dup");
    let spouse = doc.add_partner(gc, named("Spouse")).unwrap();
    doc.link_parent(gp_dup, spouse).unwrap();
    // Merging GP dup into GP makes Spouse GC's aunt as well as partner:
    // not an ancestor, so allowed.
    assert!(!doc
        .preview_merge(&MergePlan::new(&doc, gp, gp_dup).unwrap())
        .unwrap()
        .is_blocked());
    // Merging GC's spouse into P makes P partner of its own child GC.
    let plan = MergePlan::new(&doc, p, spouse).unwrap();
    let preview = doc.preview_merge(&plan).unwrap();
    assert!(preview
        .conflicts
        .contains(&MergeConflict::PartnerIsRelative(p, gc)));
}

#[test]
fn merging_partners_of_each_other_is_rejected() {
    let mut doc = TreeDocument::new();
    let a = add(&mut doc, "A");
    let b = doc.add_partner(a, named("B")).unwrap();
    let before = doc.clone();
    let plan = MergePlan::new(&doc, b, a).unwrap();
    assert_eq!(
        doc.merge_people(&plan),
        Err(MergeError::Blocked(vec![MergeConflict::MergingPartners(
            a, b
        )]))
    );
    assert_eq!(doc, before);
}

#[test]
fn swapped_plan_yields_same_facts_with_other_id() {
    let mut doc = TreeDocument::new();
    let a = doc
        .add_person(PersonData {
            birth: "1850".into(),
            ..named("John")
        })
        .unwrap();
    let b = doc
        .add_person(PersonData {
            death: "1910".into(),
            sex: Sex::Male,
            ..named("Jon")
        })
        .unwrap();
    let kid = doc.add_child(b, named("Kid")).unwrap();
    let plan = MergePlan::new(&doc, a, b).unwrap();
    let swapped = plan.swapped();
    assert_eq!((swapped.keep, swapped.absorb), (b, a));
    let p1 = doc.preview_merge(&plan).unwrap();
    let p2 = doc.preview_merge(&swapped).unwrap();
    assert_eq!(p1.merged, p2.merged);
    assert_eq!(p1.children, vec![kid]);
    assert_eq!(p2.children, vec![kid]);
    assert_eq!(p1.transferred_children, vec![kid]);
    assert!(p2.transferred_children.is_empty());
}

#[test]
fn preview_does_not_change_the_document() {
    let mut doc = TreeDocument::new();
    let a = add(&mut doc, "A");
    let b = add(&mut doc, "B");
    doc.add_child(b, named("C")).unwrap();
    let before = doc.clone();
    let plan = MergePlan::new(&doc, a, b).unwrap();
    let _ = doc.preview_merge(&plan).unwrap();
    assert_eq!(doc, before);
    // Ids are never reused after a merge.
    doc.merge_people(&plan).unwrap();
    assert_eq!(doc.add_person(named("D")).unwrap(), PersonId(4));
}

/// Keep (#1) and absorb (#2) both partnered with #3; `kept` and
/// `absorbed` are the two partner link records as JSON.
fn shared_partner_doc(kept: &str, absorbed: &str) -> TreeDocument {
    from_json(&format!(
        r#"{{"format":"lineage","version":2,"next_id":3,
          "people":[
            {{"id":1,"name":"John","birth":"","death":"","notes":""}},
            {{"id":2,"name":"John","birth":"","death":"","notes":""}},
            {{"id":3,"name":"Mary","birth":"","death":"","notes":""}}
          ],
          "parent_child":[],
          "partners":[{kept},{absorbed}]}}"#
    ))
    .unwrap()
}

#[test]
fn absorbed_link_orientation_is_kept_when_kept_link_has_no_unknown_fields() {
    let (keep, absorb, mary) = (PersonId(1), PersonId(2), PersonId(3));
    let mut doc = shared_partner_doc(
        r#"{"a":1,"b":3}"#,
        r#"{"a":3,"b":2,"a_role":"wife","b_role":"husband"}"#,
    );
    let plan = MergePlan::new(&doc, keep, absorb).unwrap();
    assert_eq!(doc.preview_merge(&plan).unwrap().dropped_link_fields, 0);
    doc.merge_people(&plan).unwrap();
    // Mary stays in slot `a`, so `a_role` still describes her.
    assert_eq!(doc.partner_link_endpoints(keep, mary), Some((mary, keep)));
    let ext = doc.partner_link_extensions(keep, mary).unwrap();
    assert_eq!(ext["a_role"], "wife");
    assert_eq!(ext["b_role"], "husband");
    let reloaded = from_json(&to_json(&doc)).unwrap();
    assert_eq!(
        reloaded.partner_link_endpoints(keep, mary),
        Some((mary, keep))
    );
}

#[test]
fn opposite_orientation_absorbed_fields_never_move_to_the_wrong_person() {
    let (keep, absorb, mary) = (PersonId(1), PersonId(2), PersonId(3));
    let mut doc = shared_partner_doc(
        r#"{"a":1,"b":3,"b_role":"wife"}"#,
        r#"{"a":3,"b":2,"a_role":"wife","b_role":"husband"}"#,
    );
    let plan = MergePlan::new(&doc, keep, absorb).unwrap();
    let preview = doc.preview_merge(&plan).unwrap();
    assert_eq!(preview.dropped_link_fields, 2, "a_role and b_role of B");
    doc.merge_people(&plan).unwrap();
    assert_eq!(doc.partner_link_endpoints(keep, mary), Some((keep, mary)));
    let ext = doc.partner_link_extensions(keep, mary).unwrap();
    assert_eq!(ext["b_role"], "wife", "the kept link's own field");
    assert!(
        !ext.contains_key("a_role"),
        "B's a_role (Mary) must not be assigned to John"
    );
    assert_eq!(ext.len(), 1);
}

#[test]
fn same_orientation_absorbed_fields_are_combined() {
    let (keep, absorb, mary) = (PersonId(1), PersonId(2), PersonId(3));
    let mut doc = shared_partner_doc(
        r#"{"a":1,"b":3,"b_role":"wife"}"#,
        r#"{"a":2,"b":3,"a_role":"husband","b_role":"spouse"}"#,
    );
    let plan = MergePlan::new(&doc, keep, absorb).unwrap();
    assert_eq!(doc.preview_merge(&plan).unwrap().dropped_link_fields, 0);
    doc.merge_people(&plan).unwrap();
    assert_eq!(doc.partner_link_endpoints(keep, mary), Some((keep, mary)));
    let ext = doc.partner_link_extensions(keep, mary).unwrap();
    assert_eq!(ext["a_role"], "husband");
    assert_eq!(ext["b_role"], "wife", "kept side wins collisions");
}

#[test]
fn combined_notes_keep_text_that_only_contains_the_other() {
    let mut doc = TreeDocument::new();
    let a = doc
        .add_person(PersonData {
            notes: "farmer".into(),
            ..named("John")
        })
        .unwrap();
    let b = doc
        .add_person(PersonData {
            notes: "farmer\u{2019}s son".into(),
            ..named("John")
        })
        .unwrap();
    let plan = MergePlan::new(&doc, a, b).unwrap();
    assert_eq!(plan.choices.notes, NotesChoice::Combine);
    doc.merge_people(&plan).unwrap();
    assert_eq!(
        doc.person(a).unwrap().data.notes,
        "farmer\n\nfarmer\u{2019}s son"
    );
}
