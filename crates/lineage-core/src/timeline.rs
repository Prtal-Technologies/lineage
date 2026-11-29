//! The data behind the Timeline / Lifespan view: who is in scope, where
//! each lifespan and marriage falls on a year axis, and which people have
//! no usable dates at all.
//!
//! Everything is read from the existing free-text date fields through
//! [`analyze_date`], so nothing is stored differently and no day is ever
//! invented: an approximate, partial, open or ranged date is placed with
//! exactly the years it states, and its certainty travels with it so the
//! caller can draw it as uncertain. The output is deterministic: the same
//! tree, scope and anchor always give the same rows in the same order.

use std::collections::BTreeSet;

use crate::dates::{analyze_date, DateAnalysis, DateCertainty};
use crate::model::{PersonId, TreeDocument};

/// Which people a [`TimelineData`] shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineScope {
    /// The anchor, their parents, siblings, partners and children.
    SelectedFamily,
    /// The anchor and all their ancestors.
    Ancestors,
    /// The anchor and all their descendants.
    Descendants,
    /// Every person in the tree. The anchor is not needed.
    WholeTree,
}

impl TimelineScope {
    /// Every scope, in the order the window offers them.
    pub const ALL: [TimelineScope; 4] = [
        TimelineScope::SelectedFamily,
        TimelineScope::Ancestors,
        TimelineScope::Descendants,
        TimelineScope::WholeTree,
    ];

    /// The label shown on the scope selector.
    pub fn label(self) -> &'static str {
        match self {
            TimelineScope::SelectedFamily => "Selected & Family",
            TimelineScope::Ancestors => "Ancestors",
            TimelineScope::Descendants => "Descendants",
            TimelineScope::WholeTree => "Whole Tree",
        }
    }

    /// Whether the scope is built around a selected person.
    pub fn needs_anchor(self) -> bool {
        !matches!(self, TimelineScope::WholeTree)
    }
}

/// Where a life event may fall, in years, with the certainty of the text
/// that gave it. `None` on a side means that side is open (`Bef`, `Aft`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct YearBound {
    /// The earliest year the event may fall in, or `None` when open.
    pub earliest: Option<i32>,
    /// The latest year the event may fall in, or `None` when open.
    pub latest: Option<i32>,
    /// How certain the text is.
    pub certainty: DateCertainty,
    /// Years of soft margin on each side of an approximate date (`Abt`,
    /// `Cal`, `Est`); `0` otherwise. The stated years are never widened in
    /// the data, only drawn and reasoned about with this margin.
    pub margin: i32,
}

impl YearBound {
    /// The earliest year the event may fall in, margin included.
    pub fn earliest_possible(&self) -> Option<i32> {
        self.earliest.map(|y| y - self.margin)
    }

    /// The latest year the event may fall in, margin included.
    pub fn latest_possible(&self) -> Option<i32> {
        self.latest.map(|y| y + self.margin)
    }
}

/// The years a person is drawn over: birth on one side, death on the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LifespanBand {
    /// Birth, when the text gives any years for it.
    pub start: Option<YearBound>,
    /// Death, when the text gives any years for it.
    pub end: Option<YearBound>,
}

impl LifespanBand {
    /// The years the person is certainly alive: from the latest year the
    /// birth may have happened to the earliest year the death may have
    /// happened. Uncertainty widens the result, so an approximate birth
    /// starts the solid part later, never earlier. `None` when either side
    /// is missing or open, or when the two do not form a span.
    pub fn certain_years(&self) -> Option<(i32, i32)> {
        let from = self.start?.latest_possible()?;
        let to = self.end?.earliest_possible()?;
        (from <= to).then_some((from, to))
    }
}

/// A marriage (partnership) shown on a row, with its partner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimelineMarriage {
    pub partner: PersonId,
    pub partner_name: String,
    /// The marriage date as analysed. Empty when the partnership has no date.
    pub date: DateAnalysis,
    /// Where the marriage falls on the axis, or `None` when undated or
    /// unparsed.
    pub year: Option<YearBound>,
}

/// One person on the timeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimelineRow {
    pub person: PersonId,
    /// The display name (`(unnamed)` when blank).
    pub name: String,
    /// Birth as analysed, with its original text.
    pub birth: DateAnalysis,
    /// Death as analysed, with its original text.
    pub death: DateAnalysis,
    pub band: LifespanBand,
    /// Partnerships, earliest marriage first (undated last, by partner name).
    pub marriages: Vec<TimelineMarriage>,
}

/// The timeline of one scope: dated rows, the Unknown lane and the axis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimelineData {
    pub scope: TimelineScope,
    /// The anchor the scope was built around, if any.
    pub anchor: Option<PersonId>,
    /// People with at least one known birth or death year, ordered by their
    /// first known year, then by name.
    pub rows: Vec<TimelineRow>,
    /// People whose birth and death are both unknown, blank or unparsed,
    /// ordered by name. They have no lifespan to draw.
    pub undated: Vec<TimelineRow>,
    /// The earliest and latest year over every known bound in the scope
    /// (lifespans and marriages), or `None` when no year is known. Open sides
    /// contribute the year they do state. Approximate margins are not
    /// included.
    pub axis: Option<(i32, i32)>,
}

impl TimelineData {
    /// Builds the timeline of `scope`. `anchor` is the person the scope is
    /// built around; it is ignored for [`TimelineScope::WholeTree`], and a
    /// scope that needs one but has none (or whose anchor is not in the
    /// tree) is empty.
    pub fn compute(
        doc: &TreeDocument,
        scope: TimelineScope,
        anchor: Option<PersonId>,
    ) -> TimelineData {
        let mut rows = Vec::new();
        let mut undated = Vec::new();
        for id in scope_members(doc, scope, anchor) {
            let Some(person) = doc.person(id) else {
                continue;
            };
            let birth = analyze_date(&person.data.birth);
            let death = analyze_date(&person.data.death);
            let band = LifespanBand {
                start: year_bound(&birth),
                end: year_bound(&death),
            };
            let marriages = marriages_of(doc, id);
            let row = TimelineRow {
                person: id,
                name: person.display_name().to_owned(),
                birth,
                death,
                band,
                marriages,
            };
            if band.start.is_none() && band.end.is_none() {
                undated.push(row);
            } else {
                rows.push(row);
            }
        }
        rows.sort_by_cached_key(|r| (first_year(r), r.name.to_lowercase(), r.person));
        undated.sort_by_cached_key(|r| (r.name.to_lowercase(), r.person));
        let axis = axis_of(rows.iter().chain(&undated));
        TimelineData {
            scope,
            anchor: anchor.filter(|a| doc.contains(*a)),
            rows,
            undated,
            axis,
        }
    }
}

/// The people in `scope`, in id order.
fn scope_members(
    doc: &TreeDocument,
    scope: TimelineScope,
    anchor: Option<PersonId>,
) -> BTreeSet<PersonId> {
    if scope == TimelineScope::WholeTree {
        return doc.person_ids().collect();
    }
    let Some(anchor) = anchor.filter(|a| doc.contains(*a)) else {
        return BTreeSet::new();
    };
    let mut set = BTreeSet::from([anchor]);
    match scope {
        TimelineScope::Ancestors => set.extend(doc.ancestors(anchor)),
        TimelineScope::Descendants => set.extend(doc.descendants(anchor)),
        TimelineScope::SelectedFamily => {
            let parents = doc.parents_of(anchor);
            for &parent in &parents {
                set.insert(parent);
                // Siblings share a parent with the anchor.
                set.extend(doc.children_of(parent));
            }
            set.extend(doc.partners_of(anchor));
            set.extend(doc.children_of(anchor));
        }
        TimelineScope::WholeTree => {}
    }
    set
}

/// The partnerships of `id`, earliest dated marriage first; undated ones
/// last, each group by partner name.
fn marriages_of(doc: &TreeDocument, id: PersonId) -> Vec<TimelineMarriage> {
    let mut out: Vec<TimelineMarriage> = doc
        .partners_of(id)
        .into_iter()
        .filter_map(|partner| {
            let person = doc.person(partner)?;
            let text = doc.marriage(id, partner).map_or("", |m| m.date.as_str());
            let date = analyze_date(text);
            Some(TimelineMarriage {
                partner,
                partner_name: person.display_name().to_owned(),
                year: year_bound(&date),
                date,
            })
        })
        .collect();
    out.sort_by_cached_key(|m| {
        (
            m.year.is_none(),
            m.year.and_then(|y| y.earliest.or(y.latest)).unwrap_or(0),
            m.partner_name.to_lowercase(),
            m.partner,
        )
    });
    out
}

/// The years `date` may fall in, or `None` when it has no interval (blank,
/// free text or a non-Gregorian calendar).
fn year_bound(date: &DateAnalysis) -> Option<YearBound> {
    date.interval?;
    Some(YearBound {
        earliest: date.earliest_year(),
        latest: date.latest_year(),
        certainty: date.certainty,
        margin: date.margin_years(),
    })
}

/// The year a row first appears on the axis, for ordering.
fn first_year(row: &TimelineRow) -> i32 {
    let year = |b: &YearBound| b.earliest.or(b.latest);
    row.band
        .start
        .as_ref()
        .and_then(year)
        .or_else(|| row.band.end.as_ref().and_then(year))
        .unwrap_or(i32::MAX)
}

/// The min and max year over every bound in `rows`, marriages included.
fn axis_of<'a>(rows: impl Iterator<Item = &'a TimelineRow>) -> Option<(i32, i32)> {
    let mut bounds: Vec<(i32, i32)> = Vec::new();
    let mut add = |b: &YearBound| {
        if let (Some(lo), Some(hi)) = (b.earliest.or(b.latest), b.latest.or(b.earliest)) {
            bounds.push((lo, hi));
        }
    };
    for row in rows {
        if let Some(b) = &row.band.start {
            add(b);
        }
        if let Some(b) = &row.band.end {
            add(b);
        }
        for m in &row.marriages {
            if let Some(b) = &m.year {
                add(b);
            }
        }
    }
    let lo = bounds.iter().map(|&(lo, _)| lo).min()?;
    let hi = bounds.iter().map(|&(_, hi)| hi).max()?;
    Some((lo, hi))
}
