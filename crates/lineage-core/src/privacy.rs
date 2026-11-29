//! Living-person privacy for exports (ROADMAP 7.2, TASK-0130).
//!
//! Exports can be produced from a *private copy* of the tree in which living
//! people are redacted, removed, or every person is anonymized. The source
//! [`TreeDocument`] is never modified: [`sanitize`] returns a new document,
//! and [`export_private`] writes only what that copy contains, so nothing
//! that was removed from the copy can reach the output.
//!
//! # Living-status heuristic
//!
//! Every person is classified from their dates alone, conservatively:
//!
//! * a non-empty death field → [`LivingStatus::Deceased`];
//! * a birth date whose latest possible day is at least
//!   [`PrivacyOptions::max_living_age`] years before the reference date →
//!   [`LivingStatus::Deceased`] (e.g. `Bef 1900` with a 2026 reference date);
//! * a birth date that is read and is not that old → [`LivingStatus::Living`];
//! * no birth date, or one that cannot be read → [`LivingStatus::PresumedLivingUnknown`].
//!
//! Only the last two count as living for privacy. A per-person
//! [`LivingOverride`] in [`PrivacyOptions::overrides`] replaces the heuristic
//! for that person, in either direction.
//!
//! # Modes
//!
//! * [`PrivacyMode::RedactLiving`]: a living person keeps their place in the
//!   graph but is shown as `Living`, with every fact, name part, ruler flag and
//!   extension cleared. Marriage details and extensions on links touching them
//!   are cleared, and so are document-level extensions; the links themselves
//!   are kept.
//! * [`PrivacyMode::ExcludeLiving`]: living people and every link touching
//!   them are removed from the copy.
//! * [`PrivacyMode::AnonymizeAll`]: every person is named `Person #N` (N in
//!   ascending id order) and loses dates, places, notes, sex, house, title,
//!   name parts, the ruler flag and extensions; all marriage details and document-level
//!   extensions are cleared. Topology is kept.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::dates::{add_years, date_span, days_from_civil, DateSpan, LeapDay};
use crate::gedcom::{export_gedcom_report, GedcomVersion};
use crate::model::{
    DocumentExtensions, Extensions, MarriageData, Person, PersonId, Sex, TreeDocument,
};
use crate::names::NameParts;
use crate::render_export::{export_tree_with, ExportError, ExportFormat, ExportOptions};

/// Name given to every living person under [`PrivacyMode::RedactLiving`].
pub const REDACTED_NAME: &str = "Living";
/// Prefix of the name given to each person under [`PrivacyMode::AnonymizeAll`].
pub const ANONYMIZED_NAME_PREFIX: &str = "Person #";
/// Default maximum age, in years, of a living person.
pub const DEFAULT_MAX_LIVING_AGE: u32 = 110;

/// What an export does with living people.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum PrivacyMode {
    /// Nothing is changed (a full copy).
    #[default]
    None,
    /// Living people are shown as `Living` with their facts cleared.
    RedactLiving,
    /// Living people and their links are left out.
    ExcludeLiving,
    /// Every person is anonymized; topology is kept.
    AnonymizeAll,
}

impl PrivacyMode {
    /// Every mode, in the order offered by the export dialog.
    pub const ALL: [PrivacyMode; 4] = [
        PrivacyMode::None,
        PrivacyMode::RedactLiving,
        PrivacyMode::ExcludeLiving,
        PrivacyMode::AnonymizeAll,
    ];

    /// Human-readable label for the UI.
    pub fn label(self) -> &'static str {
        match self {
            PrivacyMode::None => "Full copy (no privacy)",
            PrivacyMode::RedactLiving => "Redact living people",
            PrivacyMode::ExcludeLiving => "Exclude living people",
            PrivacyMode::AnonymizeAll => "Anonymize everyone",
        }
    }
}

/// The privacy classification of one person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LivingStatus {
    /// Born within the maximum living age, and not recorded as dead.
    Living,
    /// No readable birth date and no death: assumed living.
    PresumedLivingUnknown,
    /// Recorded as dead, or born long enough ago that they cannot be living.
    Deceased,
}

impl LivingStatus {
    /// True for [`LivingStatus::Living`] and [`LivingStatus::PresumedLivingUnknown`].
    pub fn is_living(self) -> bool {
        !matches!(self, LivingStatus::Deceased)
    }

    /// Human-readable label for the UI.
    pub fn label(self) -> &'static str {
        match self {
            LivingStatus::Living => "Living",
            LivingStatus::PresumedLivingUnknown => "Presumed living (no birth date)",
            LivingStatus::Deceased => "Deceased",
        }
    }
}

/// A manual decision that replaces the heuristic for one person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LivingOverride {
    /// Treat as living, whatever the dates say.
    Living,
    /// Treat as deceased (publish), whatever the dates say.
    Deceased,
}

/// Per-person overrides, keyed by person id.
pub type LivingOverrides = BTreeMap<PersonId, LivingOverride>;

/// Everything that decides what a private copy contains.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivacyOptions {
    /// What to do with living people.
    pub mode: PrivacyMode,
    /// Manual living / deceased decisions.
    pub overrides: LivingOverrides,
    /// Age in years after which a person is presumed deceased.
    pub max_living_age: u32,
    /// Reference day, in days since 1 Jan 1970 (proleptic Gregorian).
    today: i64,
}

impl PrivacyOptions {
    /// Options for `mode` with no overrides, the default maximum age and
    /// today's date (from the system clock).
    pub fn new(mode: PrivacyMode) -> Self {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        PrivacyOptions {
            mode,
            overrides: LivingOverrides::new(),
            max_living_age: DEFAULT_MAX_LIVING_AGE,
            today: (secs / 86_400) as i64,
        }
    }

    /// Uses `year`-`month`-`day` as the reference date instead of today.
    /// Makes the heuristic reproducible; out-of-range months and days are
    /// taken as given.
    pub fn with_reference_date(mut self, year: i64, month: u32, day: u32) -> Self {
        self.today = days_from_civil(year, month, day);
        self
    }

    /// Sets the maximum living age, in years.
    pub fn with_max_living_age(mut self, years: u32) -> Self {
        self.max_living_age = years;
        self
    }

    /// Sets (or with `None`, clears) the override for one person.
    pub fn set_override(&mut self, id: PersonId, decision: Option<LivingOverride>) {
        match decision {
            Some(d) => {
                self.overrides.insert(id, d);
            }
            None => {
                self.overrides.remove(&id);
            }
        }
    }

    /// The reference day, in days since 1 Jan 1970.
    pub fn reference_day(&self) -> i64 {
        self.today
    }
}

/// The privacy classification from the dates alone (overrides ignored).
pub fn living_status(person: &Person, opts: &PrivacyOptions) -> LivingStatus {
    if !person.data.death.trim().is_empty() {
        return LivingStatus::Deceased;
    }
    let cutoff = add_years(opts.today, -i64::from(opts.max_living_age), LeapDay::Feb28);
    match date_span(&person.data.birth) {
        DateSpan::Known {
            latest: Some(latest),
            ..
        } if latest <= cutoff => LivingStatus::Deceased,
        DateSpan::Known { .. } => LivingStatus::Living,
        DateSpan::Empty | DateSpan::Unknown => LivingStatus::PresumedLivingUnknown,
    }
}

/// The classification after the person's override, if any.
pub fn effective_living_status(person: &Person, opts: &PrivacyOptions) -> LivingStatus {
    match opts.overrides.get(&person.id) {
        Some(LivingOverride::Living) => LivingStatus::Living,
        Some(LivingOverride::Deceased) => LivingStatus::Deceased,
        None => living_status(person, opts),
    }
}

/// One row of the living-person list shown beside the export dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LivingEntry {
    pub id: PersonId,
    pub name: String,
    /// The heuristic's answer, ignoring any override.
    pub automatic: LivingStatus,
    /// The override in force, if any.
    pub overridden: Option<LivingOverride>,
    /// The answer after the override.
    pub effective: LivingStatus,
}

/// Every person with their heuristic and effective classification, in id order.
pub fn living_entries(doc: &TreeDocument, opts: &PrivacyOptions) -> Vec<LivingEntry> {
    doc.people()
        .map(|p| LivingEntry {
            id: p.id,
            name: p.display_name().to_owned(),
            automatic: living_status(p, opts),
            overridden: opts.overrides.get(&p.id).copied(),
            effective: effective_living_status(p, opts),
        })
        .collect()
}

/// What a private copy would contain, computed without building it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PrivacyReport {
    pub mode: PrivacyMode,
    /// People in the source tree.
    pub people: usize,
    /// People whose effective status is [`LivingStatus::Living`].
    pub living: usize,
    /// People whose effective status is [`LivingStatus::PresumedLivingUnknown`].
    pub presumed_unknown: usize,
    /// People whose effective status is [`LivingStatus::Deceased`].
    pub deceased: usize,
    /// People with a manual override.
    pub overridden: usize,
    /// Living people whose facts are cleared ([`PrivacyMode::RedactLiving`]).
    pub redacted_people: usize,
    /// Living people left out of the copy ([`PrivacyMode::ExcludeLiving`]).
    pub removed_people: usize,
    /// People renamed and stripped ([`PrivacyMode::AnonymizeAll`]).
    pub anonymized_people: usize,
    /// Links in the source tree (parent→child and partner).
    pub links_total: usize,
    /// Links in the copy.
    pub links_kept: usize,
    /// Partner links whose non-empty marriage details are cleared.
    pub cleared_marriages: usize,
}

impl PrivacyReport {
    /// People in the copy.
    pub fn people_in_output(&self) -> usize {
        self.people - self.removed_people
    }
}

/// A private copy and the report describing it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SanitizedTree {
    /// The copy to export. The source document is untouched.
    pub document: TreeDocument,
    pub report: PrivacyReport,
}

/// The living people under `opts`, as a set of ids.
fn hidden_people(doc: &TreeDocument, opts: &PrivacyOptions) -> BTreeSet<PersonId> {
    doc.people()
        .filter(|p| effective_living_status(p, opts).is_living())
        .map(|p| p.id)
        .collect()
}

/// Counts what [`sanitize`] would do, without building the copy.
pub fn preview(doc: &TreeDocument, opts: &PrivacyOptions) -> PrivacyReport {
    let hidden = hidden_people(doc, opts);
    let mut r = PrivacyReport {
        mode: opts.mode,
        people: doc.len(),
        overridden: doc
            .person_ids()
            .filter(|id| opts.overrides.contains_key(id))
            .count(),
        links_total: doc.parent_child_links().count() + doc.partner_links().count(),
        ..PrivacyReport::default()
    };
    for p in doc.people() {
        match effective_living_status(p, opts) {
            LivingStatus::Living => r.living += 1,
            LivingStatus::PresumedLivingUnknown => r.presumed_unknown += 1,
            LivingStatus::Deceased => r.deceased += 1,
        }
    }
    let touches_hidden = |(a, b): (PersonId, PersonId)| hidden.contains(&a) || hidden.contains(&b);
    let links_touching_hidden = doc
        .parent_child_links()
        .filter(|&l| touches_hidden(l))
        .count()
        + doc.partner_links().filter(|&l| touches_hidden(l)).count();
    match opts.mode {
        PrivacyMode::None => {
            r.links_kept = r.links_total;
        }
        PrivacyMode::RedactLiving => {
            r.redacted_people = hidden.len();
            r.links_kept = r.links_total;
            r.cleared_marriages = doc
                .partner_links()
                .filter(|&l| touches_hidden(l))
                .filter(|&(a, b)| doc.marriage(a, b).is_some_and(|m| !m.is_empty()))
                .count();
        }
        PrivacyMode::ExcludeLiving => {
            r.removed_people = hidden.len();
            r.links_kept = r.links_total - links_touching_hidden;
        }
        PrivacyMode::AnonymizeAll => {
            r.anonymized_people = doc.len();
            r.links_kept = r.links_total;
            r.cleared_marriages = doc
                .partner_links()
                .filter(|&(a, b)| doc.marriage(a, b).is_some_and(|m| !m.is_empty()))
                .count();
        }
    }
    r
}

/// Builds the private copy of `doc` under `opts`. The source is not modified.
pub fn sanitize(doc: &TreeDocument, opts: &PrivacyOptions) -> SanitizedTree {
    let report = preview(doc, opts);
    let mut out = doc.clone();
    let hidden = hidden_people(doc, opts);
    match opts.mode {
        PrivacyMode::None => {}
        PrivacyMode::RedactLiving => {
            for id in &hidden {
                if let Some(p) = out.people.get_mut(id) {
                    redact_person(p);
                }
            }
            clear_links_touching(&mut out, &hidden);
            // The Home Person anchor stays: a redacted person is still in the
            // copy, with no name or facts, so the anchor reveals nothing new.
            // Unknown document-level fields may describe the living too.
            out.extensions = DocumentExtensions::default();
        }
        PrivacyMode::ExcludeLiving => {
            // One pass over the links, rather than a removal per person.
            let keep: BTreeSet<PersonId> =
                doc.person_ids().filter(|id| !hidden.contains(id)).collect();
            out = doc.subset(&keep);
            // As above: no unknown document-level field survives the copy.
            out.extensions = DocumentExtensions::default();
        }
        PrivacyMode::AnonymizeAll => {
            let ids: Vec<PersonId> = out.person_ids().collect();
            for (n, id) in ids.into_iter().enumerate() {
                if let Some(p) = out.people.get_mut(&id) {
                    anonymize_person(p, n + 1);
                }
            }
            for details in out.partners.values_mut() {
                *details = MarriageData::default();
            }
            out.extensions = DocumentExtensions::default();
        }
    }
    SanitizedTree {
        document: out,
        report,
    }
}

/// Clears everything about a living person except their place in the graph.
fn redact_person(p: &mut Person) {
    let d = &mut p.data;
    d.name = REDACTED_NAME.to_owned();
    d.name_parts = NameParts::default();
    d.sex = Sex::Unspecified;
    d.birth.clear();
    d.birth_place.clear();
    d.death.clear();
    d.death_place.clear();
    d.notes.clear();
    d.house.clear();
    d.title.clear();
    d.is_ruler = false;
    p.portrait = None;
    p.extensions = Extensions::new();
}

/// Renames a person to `Person #n` and clears every fact, including the
/// ruler flag: a ruler's place in a succession can point to who they are.
fn anonymize_person(p: &mut Person, n: usize) {
    let d = &mut p.data;
    d.name = format!("{ANONYMIZED_NAME_PREFIX}{n}");
    d.name_parts = NameParts::default();
    d.sex = Sex::Unspecified;
    d.birth.clear();
    d.birth_place.clear();
    d.death.clear();
    d.death_place.clear();
    d.notes.clear();
    d.house.clear();
    d.title.clear();
    d.is_ruler = false;
    p.portrait = None;
    p.extensions = Extensions::new();
}

/// Clears marriage details and link extensions on every link with a
/// hidden endpoint. The links themselves stay.
fn clear_links_touching(doc: &mut TreeDocument, hidden: &BTreeSet<PersonId>) {
    let touches = |&(a, b): &(PersonId, PersonId)| hidden.contains(&a) || hidden.contains(&b);
    for (key, details) in doc.partners.iter_mut() {
        if touches(key) {
            *details = MarriageData::default();
        }
    }
    doc.extensions.partner_links.retain(|key, _| !touches(key));
    doc.extensions.parent_links.retain(|key, _| !touches(key));
}

/// Output formats a private copy can be written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrivateFormat {
    /// GEDCOM of the given version.
    Gedcom(GedcomVersion),
    /// SVG, PNG or PDF.
    Image(ExportFormat),
}

/// A private export: the bytes to write and what was done to produce them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivateExport {
    pub bytes: Vec<u8>,
    pub report: PrivacyReport,
    /// Notes from the GEDCOM writer about values other programs read in a
    /// normalised form. Empty for images. Built from the copy, so they never
    /// mention a removed name.
    pub notes: Vec<String>,
}

/// Sanitizes `doc` under `opts` and writes it in `format`. Only the private
/// copy is ever serialised.
pub fn export_private(
    doc: &TreeDocument,
    opts: &PrivacyOptions,
    format: PrivateFormat,
    image: ExportOptions,
) -> Result<PrivateExport, ExportError> {
    let SanitizedTree { document, report } = sanitize(doc, opts);
    let (bytes, notes) = match format {
        PrivateFormat::Gedcom(version) => {
            let export = export_gedcom_report(&document, version);
            (export.text.into_bytes(), export.lossy)
        }
        PrivateFormat::Image(fmt) => (export_tree_with(&document, fmt, image)?, Vec::new()),
    };
    Ok(PrivateExport {
        bytes,
        report,
        notes,
    })
}
