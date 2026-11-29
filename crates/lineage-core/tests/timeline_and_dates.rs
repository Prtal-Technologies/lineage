//! Loss-aware date analysis (`analyze_date`), the Timeline / Lifespan model
//! (`TimelineData::compute`) and GEDCOM round-trips of uncertain dates.

use std::collections::BTreeSet;

use lineage_core::{
    analyze_date, export_gedcom_report, import_gedcom, DateCertainty, DatePrecision, GedcomVersion,
    MarriageData, PersonData, PersonId, TimelineData, TimelineRow, TimelineScope, TreeDocument,
};

// ----- date analysis ----------------------------------------------------

#[test]
fn exact_days_are_exact_and_keep_their_text() {
    for text in ["15 Feb 1944", "1944-02-15", "2/15/1944"] {
        let a = analyze_date(text);
        assert_eq!(a.certainty, DateCertainty::Exact, "{text}");
        assert_eq!(a.precision, DatePrecision::Day, "{text}");
        assert_eq!(a.earliest_year(), Some(1944), "{text}");
        assert_eq!(a.latest_year(), Some(1944), "{text}");
        assert_eq!(a.original, text, "original text kept verbatim");
        assert_eq!(a.margin_years(), 0);
        assert!(!a.ambiguous);
    }
}

#[test]
fn partial_dates_cover_the_whole_year_or_month_and_no_more() {
    let year = analyze_date("1850");
    assert_eq!(year.certainty, DateCertainty::Partial);
    assert_eq!(year.precision, DatePrecision::Year);
    assert_eq!(
        (year.earliest_year(), year.latest_year()),
        (Some(1850), Some(1850))
    );
    let iv = year.interval.unwrap();
    assert_eq!(
        iv.latest.unwrap() - iv.earliest.unwrap(),
        364,
        "1850 is not a leap year: 1 Jan to 31 Dec, no invented day"
    );

    let month = analyze_date("Feb 1944");
    assert_eq!(month.certainty, DateCertainty::Partial);
    assert_eq!(month.precision, DatePrecision::Month);
    let iv = month.interval.unwrap();
    assert_eq!(
        iv.latest.unwrap() - iv.earliest.unwrap(),
        28,
        "February 1944 spans 29 days (leap year)"
    );
}

#[test]
fn approximate_dates_are_flagged_with_a_margin_and_not_widened() {
    for text in [
        "Abt 1850",
        "about 1850",
        "c. 1850",
        "circa 1850",
        "Est 1850",
        "Cal 1850",
        "~1850",
    ] {
        let a = analyze_date(text);
        assert_eq!(a.certainty, DateCertainty::Approximate, "{text}");
        assert_eq!(a.margin_years(), 5, "{text}");
        assert_eq!(
            (a.earliest_year(), a.latest_year()),
            (Some(1850), Some(1850)),
            "the stated year is not widened in the data: {text}"
        );
        assert!(a.description().starts_with("Approximate"), "{text}");
    }
}

#[test]
fn open_ended_dates_have_one_open_side() {
    let before = analyze_date("Bef 1900");
    assert_eq!(before.certainty, DateCertainty::OpenEnded);
    assert_eq!(before.interval.unwrap().earliest, None);
    assert_eq!(before.latest_year(), Some(1900));
    assert!(before.description().contains("no earliest date"));

    let after = analyze_date("After 1900");
    assert_eq!(after.certainty, DateCertainty::OpenEnded);
    assert_eq!(after.interval.unwrap().latest, None);
    assert_eq!(after.earliest_year(), Some(1900));
    assert!(after.description().contains("no latest date"));

    let from = analyze_date("From 1880");
    assert_eq!(from.certainty, DateCertainty::OpenEnded);
    assert_eq!(from.earliest_year(), Some(1880));
}

#[test]
fn ranges_are_bounded_and_inverted_ranges_are_flagged() {
    let bet = analyze_date("Bet 1880 and 1890");
    assert_eq!(bet.certainty, DateCertainty::Bounded);
    assert_eq!(
        (bet.earliest_year(), bet.latest_year()),
        (Some(1880), Some(1890))
    );
    assert!(!bet.inverted);
    assert!(bet.description().contains("Between 1880 and 1890"));

    let from_to = analyze_date("From 1880 to 1890");
    assert_eq!(from_to.certainty, DateCertainty::Bounded);
    assert_eq!(
        (from_to.earliest_year(), from_to.latest_year()),
        (Some(1880), Some(1890))
    );

    let inverted = analyze_date("Bet 1890 and 1880");
    assert!(inverted.inverted, "written end first");
    assert_eq!(
        (inverted.earliest_year(), inverted.latest_year()),
        (Some(1880), Some(1890))
    );
    assert!(inverted.description().contains("end first"));
}

#[test]
fn ambiguous_numeric_dates_cover_both_readings() {
    let a = analyze_date("2/3/1944");
    assert_eq!(a.certainty, DateCertainty::Bounded);
    assert!(a.ambiguous);
    assert_eq!(a.precision, DatePrecision::Day);
    let iv = a.interval.unwrap();
    // 2 Mar and 3 Feb 1944 are 28 days apart: both readings are covered.
    assert!(iv.latest.unwrap() - iv.earliest.unwrap() >= 28);
    assert!(a.description().contains("two ways"));
}

#[test]
fn non_gregorian_calendars_are_kept_verbatim_and_not_converted() {
    for text in [
        "@#DJULIAN@ 15 FEB 1700",
        "@#DHEBREW@ 5 TSH 5600",
        "@#DFRENCH R@ 3 VEND 2",
    ] {
        let a = analyze_date(text);
        assert_eq!(a.certainty, DateCertainty::Unparsed, "{text}");
        assert!(a.interval.is_none(), "no days invented: {text}");
        assert_eq!(a.precision, DatePrecision::Unknown);
        assert_eq!(a.original, text);
        assert!(a.calendar.is_some(), "marker recorded: {text}");
    }
    let julian = analyze_date("@#DJULIAN@ 15 FEB 1700");
    assert_eq!(julian.calendar.as_deref(), Some("JULIAN"));
    assert!(julian.description().contains("not converted"));
    let hebrew = analyze_date("@#DHEBREW@ 5 TSH 5600");
    assert_eq!(hebrew.calendar.as_deref(), Some("HEBREW"));
}

#[test]
fn gregorian_marker_is_read_as_gregorian() {
    let a = analyze_date("@#DGREGORIAN@ 1850");
    assert_eq!(a.calendar, None);
    assert_eq!(a.certainty, DateCertainty::Partial);
    assert_eq!(a.earliest_year(), Some(1850));
}

#[test]
fn free_text_dual_dates_and_typos_are_unparsed_never_guessed() {
    for text in [
        "spring 1920",
        "1750/51",
        "abotu 1920",
        "(stillborn)",
        "sometime",
    ] {
        let a = analyze_date(text);
        assert_eq!(a.certainty, DateCertainty::Unparsed, "{text}");
        assert!(a.interval.is_none(), "{text}");
        assert_eq!(a.original, text, "kept verbatim");
        assert_eq!(a.calendar, None);
    }
    assert!(analyze_date("spring 1920")
        .description()
        .starts_with("Free text"));
}

#[test]
fn blank_dates_are_empty() {
    for text in ["", "   "] {
        let a = analyze_date(text);
        assert_eq!(a.certainty, DateCertainty::Empty);
        assert!(a.interval.is_none());
        assert_eq!(a.description(), "No date recorded");
        assert_eq!(a.original, text);
    }
}

#[test]
fn analysis_never_changes_the_original_text() {
    let samples = [
        "c. 1920",
        "  Abt 1920  ",
        "Bet 1880 and 1890",
        "@#DJULIAN@ 1700",
        "spring 1920",
        "",
        "2/3/1944",
        "Feb 1944",
        "1944-02-15",
    ];
    for s in samples {
        assert_eq!(analyze_date(s).original, s);
    }
}

// ----- timeline ---------------------------------------------------------

fn person(name: &str, birth: &str, death: &str) -> PersonData {
    PersonData {
        birth: birth.into(),
        death: death.into(),
        ..PersonData::named(name)
    }
}

struct Family {
    doc: TreeDocument,
    gp: PersonId,
    gm: PersonId,
    father: PersonId,
    mother: PersonId,
    kid: PersonId,
    sibling: PersonId,
    loner: PersonId,
    stranger: PersonId,
    kit: PersonId,
}

/// Grandpa + Grandma → Father (+ Mother, married 1878) → Kid (+ Kit).
/// Sibling is Father's brother, with no usable dates. Loner is unrelated and
/// undated. Stranger is unrelated and dated.
fn family() -> Family {
    let mut doc = TreeDocument::new();
    let gp = doc
        .add_person(person("Grandpa", "Abt 1820", "1890"))
        .unwrap();
    let gm = doc.add_person(person("Grandma", "1825", "")).unwrap();
    doc.link_partners(gp, gm).unwrap();
    // `add_child` links the sole partner as the second parent.
    let father = doc
        .add_child(gp, person("Father", "1850", "Bef 1920"))
        .unwrap();
    let mother = doc.add_person(person("Mother", "1855", "1930")).unwrap();
    doc.link_partners(father, mother).unwrap();
    doc.set_marriage(
        father,
        mother,
        MarriageData {
            date: "1878".into(),
            place: String::new(),
        },
    )
    .unwrap();
    let kid = doc
        .add_child(father, person("Kid", "1902", "Bet 1950 and 1960"))
        .unwrap();
    let sibling = doc
        .add_child(gp, person("Sibling", "@#DJULIAN@ 1700", ""))
        .unwrap();
    let loner = doc.add_person(person("Loner", "", "")).unwrap();
    let stranger = doc.add_person(person("Stranger", "1700", "1750")).unwrap();
    let kit = doc.add_person(person("Kit", "free text", "")).unwrap();
    doc.link_partners(kid, kit).unwrap();
    Family {
        doc,
        gp,
        gm,
        father,
        mother,
        kid,
        sibling,
        loner,
        stranger,
        kit,
    }
}

/// Every person on the timeline, dated or undated.
fn members(t: &TimelineData) -> BTreeSet<PersonId> {
    t.rows.iter().chain(&t.undated).map(|r| r.person).collect()
}

fn ids(rows: &[TimelineRow]) -> Vec<PersonId> {
    rows.iter().map(|r| r.person).collect()
}

fn row(t: &TimelineData, id: PersonId) -> &TimelineRow {
    t.rows
        .iter()
        .chain(&t.undated)
        .find(|r| r.person == id)
        .expect("person on the timeline")
}

#[test]
fn whole_tree_splits_dated_rows_from_the_unknown_lane() {
    let f = family();
    let t = TimelineData::compute(&f.doc, TimelineScope::WholeTree, None);
    assert_eq!(t.scope, TimelineScope::WholeTree);
    assert_eq!(t.anchor, None);
    assert_eq!(
        ids(&t.rows),
        [f.stranger, f.gp, f.gm, f.father, f.mother, f.kid],
        "ordered by first known year (Stranger 1700 first), then name"
    );
    // Birth and death both unknown, blank or unparsed: the Unknown lane.
    let names: Vec<&str> = t.undated.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["Kit", "Loner", "Sibling"]);
    assert_eq!(ids(&t.undated), [f.kit, f.loner, f.sibling]);
    assert!(t
        .undated
        .iter()
        .all(|r| r.band.start.is_none() && r.band.end.is_none()));
    // The two lanes partition the scope exactly.
    assert_eq!(t.rows.len() + t.undated.len(), f.doc.len());
}

#[test]
fn axis_spans_every_known_bound_in_scope() {
    let f = family();
    let whole = TimelineData::compute(&f.doc, TimelineScope::WholeTree, None);
    // Stranger born 1700; the latest bound is Kid's death, Bet 1950 and 1960.
    assert_eq!(whole.axis, Some((1700, 1960)));

    let desc = TimelineData::compute(&f.doc, TimelineScope::Descendants, Some(f.gp));
    // Abt 1820 is drawn at its stated year (the margin is not in the axis).
    assert_eq!(desc.axis, Some((1820, 1960)));
}

#[test]
fn axis_is_none_when_no_year_is_known() {
    let mut doc = TreeDocument::new();
    doc.add_person(person("Loner", "", "")).unwrap();
    doc.add_person(person("Vague", "sometime", "")).unwrap();
    let t = TimelineData::compute(&doc, TimelineScope::WholeTree, None);
    assert!(t.rows.is_empty());
    assert_eq!(t.undated.len(), 2);
    assert_eq!(t.axis, None);
}

#[test]
fn ancestors_follow_the_anchor_up_the_tree() {
    let f = family();
    let t = TimelineData::compute(&f.doc, TimelineScope::Ancestors, Some(f.kid));
    assert_eq!(t.anchor, Some(f.kid));
    assert_eq!(
        members(&t),
        BTreeSet::from([f.kid, f.father, f.mother, f.gp, f.gm])
    );
    assert!(t.undated.is_empty());
}

#[test]
fn descendants_follow_the_anchor_down_the_tree() {
    let f = family();
    let t = TimelineData::compute(&f.doc, TimelineScope::Descendants, Some(f.gp));
    assert_eq!(
        members(&t),
        BTreeSet::from([f.gp, f.father, f.sibling, f.kid])
    );
    assert_eq!(ids(&t.rows), [f.gp, f.father, f.kid]);
    assert_eq!(ids(&t.undated), [f.sibling], "Sibling has no usable dates");
}

#[test]
fn selected_family_is_parents_siblings_partners_and_children() {
    let f = family();
    let t = TimelineData::compute(&f.doc, TimelineScope::SelectedFamily, Some(f.father));
    assert_eq!(
        members(&t),
        BTreeSet::from([f.father, f.gp, f.gm, f.sibling, f.mother, f.kid]),
        "no stranger, no partner's relatives"
    );
    assert!(!members(&t).contains(&f.stranger));
    assert!(!members(&t).contains(&f.kit));
}

#[test]
fn scopes_that_need_an_anchor_are_empty_without_one() {
    let f = family();
    for scope in [
        TimelineScope::SelectedFamily,
        TimelineScope::Ancestors,
        TimelineScope::Descendants,
    ] {
        assert!(scope.needs_anchor());
        let t = TimelineData::compute(&f.doc, scope, None);
        assert!(t.rows.is_empty() && t.undated.is_empty(), "{scope:?}");
        assert_eq!(t.axis, None);
    }
    assert!(!TimelineScope::WholeTree.needs_anchor());
    // A stale anchor (an id not in the tree) is the same as none.
    let gone = PersonId(999);
    assert!(!f.doc.contains(gone));
    let t = TimelineData::compute(&f.doc, TimelineScope::Ancestors, Some(gone));
    assert!(t.rows.is_empty() && t.undated.is_empty());
    assert_eq!(t.anchor, None);
}

#[test]
fn whole_tree_ignores_the_anchor() {
    let f = family();
    let without = TimelineData::compute(&f.doc, TimelineScope::WholeTree, None);
    let with = TimelineData::compute(&f.doc, TimelineScope::WholeTree, Some(f.kid));
    assert_eq!(without.rows, with.rows);
    assert_eq!(without.undated, with.undated);
    assert_eq!(without.axis, with.axis);
}

#[test]
fn lifespan_bands_keep_certain_and_uncertain_bounds_apart() {
    let f = family();
    let t = TimelineData::compute(&f.doc, TimelineScope::WholeTree, None);

    // Abt 1820 birth: drawn with a 5-year margin; the solid part starts after it.
    let gp = row(&t, f.gp).band;
    let start = gp.start.unwrap();
    assert_eq!(start.certainty, DateCertainty::Approximate);
    assert_eq!(
        (start.earliest, start.latest, start.margin),
        (Some(1820), Some(1820), 5)
    );
    assert_eq!(start.earliest_possible(), Some(1815));
    assert_eq!(start.latest_possible(), Some(1825));
    assert_eq!(gp.certain_years(), Some((1825, 1890)));

    // Bef 1920 death: open on the early side, so no certain core.
    let father = row(&t, f.father).band;
    let end = father.end.unwrap();
    assert_eq!(end.certainty, DateCertainty::OpenEnded);
    assert_eq!(end.earliest, None);
    assert_eq!(end.latest, Some(1920));
    assert_eq!(father.certain_years(), None);

    // Bet 1950 and 1960 death: the core ends at the earliest possible death.
    let kid = row(&t, f.kid).band;
    assert_eq!(kid.end.unwrap().certainty, DateCertainty::Bounded);
    assert_eq!(kid.certain_years(), Some((1902, 1950)));

    // No death recorded: no certain core.
    assert_eq!(row(&t, f.gm).band.end, None);
    assert_eq!(row(&t, f.gm).band.certain_years(), None);

    // Stranger: exact both sides.
    assert_eq!(row(&t, f.stranger).band.certain_years(), Some((1700, 1750)));
}

#[test]
fn marriages_show_on_both_spouses_with_partner_names_and_dates() {
    let f = family();
    let t = TimelineData::compute(&f.doc, TimelineScope::WholeTree, None);

    let father = &row(&t, f.father).marriages;
    assert_eq!(father.len(), 1);
    assert_eq!(father[0].partner, f.mother);
    assert_eq!(father[0].partner_name, "Mother");
    assert_eq!(father[0].date.original, "1878");
    assert_eq!(father[0].year.unwrap().earliest, Some(1878));

    let mother = &row(&t, f.mother).marriages;
    assert_eq!(mother.len(), 1, "the marker appears on both spouses");
    assert_eq!(mother[0].partner, f.father);
    assert_eq!(mother[0].partner_name, "Father");

    // Kid and Kit have a partnership with no date: listed, but no year.
    let kid = &row(&t, f.kid).marriages;
    assert_eq!(kid.len(), 1);
    assert_eq!(kid[0].partner, f.kit);
    assert_eq!(kid[0].year, None);
    assert!(kid[0].date.original.is_empty());

    // Marriage years count toward the axis: 1878 is within the tree's span.
    let (lo, hi) = t.axis.unwrap();
    assert!(lo <= 1878 && 1878 <= hi);
}

#[test]
fn undated_marriage_years_do_not_move_the_axis() {
    let mut doc = TreeDocument::new();
    let a = doc.add_person(person("Ann", "", "")).unwrap();
    let b = doc.add_person(person("Ben", "", "")).unwrap();
    doc.link_partners(a, b).unwrap();
    let t = TimelineData::compute(&doc, TimelineScope::WholeTree, None);
    assert_eq!(t.axis, None, "only undated people, no marriage year");
    assert_eq!(t.undated.len(), 2);
}

#[test]
fn timeline_is_deterministic() {
    let f = family();
    for scope in TimelineScope::ALL {
        let anchor = Some(f.father);
        let first = TimelineData::compute(&f.doc, scope, anchor);
        let second = TimelineData::compute(&f.doc, scope, anchor);
        assert_eq!(first, second, "{scope:?}");
    }
}

#[test]
fn scope_labels_are_the_window_labels() {
    let labels: Vec<&str> = TimelineScope::ALL.iter().map(|s| s.label()).collect();
    assert_eq!(
        labels,
        [
            "Selected & Family",
            "Ancestors",
            "Descendants",
            "Whole Tree"
        ]
    );
}

// ----- GEDCOM round-trip of uncertain dates -------------------------------

/// One person per date string, all born with it.
fn doc_with_births(dates: &[&str]) -> TreeDocument {
    let mut doc = TreeDocument::new();
    for (i, date) in dates.iter().enumerate() {
        doc.add_person(person(&format!("P{i}"), date, "")).unwrap();
    }
    doc
}

const UNCERTAIN_DATES: &[&str] = &[
    "1850",
    "Feb 1944",
    "15 Feb 1944",
    "Abt 1850",
    "c. 1850",
    "Est 1850",
    "Cal 1850",
    "Bef 1900",
    "Aft 1900",
    "Bet 1880 and 1890",
    "From 1880 to 1890",
    "From 1880",
    "@#DJULIAN@ 15 FEB 1700",
    "@#DHEBREW@ 5 TSH 5600",
    "spring 1920",
    "1750/51",
    "(stillborn)",
];

#[test]
fn uncertain_dates_survive_a_gedcom_round_trip_in_both_versions() {
    for version in [GedcomVersion::V551, GedcomVersion::V70] {
        let doc = doc_with_births(UNCERTAIN_DATES);
        let export = export_gedcom_report(&doc, version);
        let back = import_gedcom(&export.text)
            .unwrap_or_else(|e| panic!("{version:?}: {e:?}\n{}", export.text));
        for (i, date) in UNCERTAIN_DATES.iter().enumerate() {
            let person = back
                .document
                .people()
                .find(|p| p.data.name == format!("P{i}"))
                .unwrap_or_else(|| panic!("P{i} missing"));
            assert_eq!(
                person.data.birth, *date,
                "{version:?}: birth of P{i} changed\n{}",
                export.text
            );
        }
    }
}

#[test]
fn uncertainty_is_the_same_after_a_round_trip() {
    let doc = doc_with_births(&["Abt 1850", "Bet 1880 and 1890", "@#DJULIAN@ 1700"]);
    let export = export_gedcom_report(&doc, GedcomVersion::V551);
    let back = import_gedcom(&export.text).unwrap().document;
    let before = TimelineData::compute(&doc, TimelineScope::WholeTree, None);
    let after = TimelineData::compute(&back, TimelineScope::WholeTree, None);
    let bands = |t: &TimelineData| -> Vec<_> {
        t.rows
            .iter()
            .chain(&t.undated)
            .map(|r| (r.name.clone(), r.band, r.birth.certainty))
            .collect()
    };
    assert_eq!(bands(&before), bands(&after));
    assert_eq!(before.axis, after.axis);
}

#[test]
fn calendar_phrase_and_uncertain_dates_are_not_reported_as_lossy_when_they_read_back_exactly() {
    // A calendar marker, a free-text phrase and standard uncertain dates all
    // read back to the same text in both versions, so nothing is lost and
    // nothing is reported.
    let dates = [
        "@#DJULIAN@ 15 FEB 1700",
        "spring 1920",
        "Abt 1850",
        "Bet 1880 and 1890",
    ];
    for version in [GedcomVersion::V551, GedcomVersion::V70] {
        let doc = doc_with_births(&dates);
        let report = export_gedcom_report(&doc, version);
        assert!(report.lossy.is_empty(), "{version:?}: {:?}", report.lossy);
    }
}

#[test]
fn a_date_written_differently_for_other_programs_is_disclosed() {
    // Stored with extra spaces: other programs read the normalised text, so
    // the change is disclosed and the exact text travels in an extension.
    let raw = "  spring   1920 ";
    let doc = doc_with_births(&[raw]);
    for version in [GedcomVersion::V551, GedcomVersion::V70] {
        let report = export_gedcom_report(&doc, version);
        assert_eq!(report.lossy.len(), 1, "{version:?}: {:?}", report.lossy);
        assert!(report.lossy[0].contains("birth date"), "{:?}", report.lossy);
        let back = import_gedcom(&report.text).unwrap().document;
        let p = back.people().next().unwrap();
        assert_eq!(p.data.birth, raw, "{version:?}: exact text restored");
    }
}

#[test]
fn the_kinship_helpers_are_still_linked_for_the_fixture() {
    // Guard the fixture itself: the timeline tests assume these links.
    let f = family();
    assert!(f.doc.are_partners(f.father, f.mother));
    assert!(f.doc.parents_of(f.father).contains(&f.gp));
    assert!(f.doc.parents_of(f.kid).contains(&f.mother));
    assert!(f.doc.children_of(f.gp).contains(&f.sibling));
    assert_eq!(f.doc.len(), 9);
}
