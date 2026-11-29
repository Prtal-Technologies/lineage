//! Relationship validation (ROADMAP 7.6): a strictly non-destructive
//! diagnostics engine for family trees.
//!
//! Validation only ever *reads* a tree. It never rewrites a date, a link or
//! any other historical information to make a heuristic happy: every
//! finding is reported for a person to review, and the tree is left exactly
//! as it was.
//!
//! Findings come in three severities:
//!
//! * [`Severity::Error`]: structural / data-integrity problems of the graph
//!   itself — ancestry cycles, self-references, duplicate links, dangling
//!   references, more than [`MAX_PARENTS`] parents, partners who are each
//!   other's ancestor and marriage details without a partnership. A
//!   [`TreeDocument`] maintains these invariants on every edit, so they
//!   normally show up only in raw, imported or corrupt data, which
//!   [`validate_parts`] checks before any document is built.
//! * [`Severity::Warning`]: historical implausibilities — death before
//!   birth, unusual parental ages, lifespans over 120 years, dates in the
//!   future, inverted ranges and marriages outside a partner's life.
//! * [`Severity::Info`]: observations that are not wrong — dates the
//!   checks cannot read, very early dates and people or branches not
//!   connected to the rest of the tree.
//!
//! Dates are read conservatively: a partial date (`1850`, `Mar 1850`) spans
//! every day it allows, approximations (`Abt 1850`) are widened by
//! [`APPROXIMATE_YEARS`](crate::dates::APPROXIMATE_YEARS) years, open
//! ranges (`Bef 1850`) are open ended and free text is never compared. A
//! warning is raised only when *every* reading of the dates is implausible,
//! so uncertain data does not produce false positives.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::dates::{add_years, date_span, days_from_civil, DateSpan, LeapDay};
use crate::model::{
    partner_key, MarriageData, Person, PersonData, PersonId, Sex, TreeDocument, MAX_PARENTS,
};

/// How serious a finding is. Orders most serious first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    /// A structural / data-integrity error of the relationship graph.
    Error,
    /// A historically implausible or inconsistent fact worth reviewing.
    Warning,
    /// An informational observation; nothing is necessarily wrong.
    Info,
}

impl Severity {
    pub const ALL: [Severity; 3] = [Severity::Error, Severity::Warning, Severity::Info];

    pub fn label(self) -> &'static str {
        match self {
            Severity::Error => "Error",
            Severity::Warning => "Warning",
            Severity::Info => "Info",
        }
    }
}

impl std::fmt::Display for Severity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

/// What a finding is about. Each kind has one fixed [`Severity`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IssueKind {
    // ----- structural errors ----------------------------------------------
    /// Two person records share one id.
    DuplicatePersonId,
    /// A link or marriage refers to a person who does not exist.
    DanglingReference,
    /// A person is their own parent, child or partner.
    SelfReference,
    /// The same parent-child link, partnership or marriage record is
    /// listed more than once.
    DuplicateRelationship,
    /// A person has more than [`MAX_PARENTS`] parents.
    TooManyParents,
    /// People who are (transitively) their own ancestors.
    AncestryCycle,
    /// Partners where one is the other's ancestor.
    PartnerIsRelative,
    /// Marriage details for two people who are not partners.
    MarriageWithoutPartnership,

    // ----- historical plausibility warnings -------------------------------
    /// A range written end first, such as `Bet 1890 and 1880`.
    InvertedDateRange,
    /// A date after today.
    FutureDate,
    /// Death recorded before birth.
    DeathBeforeBirth,
    /// A lifespan longer than the configured maximum (120 years).
    ImplausibleLifespan,
    /// A parent born after their child.
    ParentBornAfterChild,
    /// A parent younger than the minimum parental age (12) at the birth.
    ParentTooYoung,
    /// A mother older than the maximum maternal age (55) at the birth.
    MotherTooOld,
    /// A parent older than the maximum parental age (85) at the birth.
    ParentTooOld,
    /// A child born more than a year after a parent's death.
    BornAfterParentDeath,
    /// A marriage dated before one partner was born.
    MarriageBeforeBirth,
    /// A marriage dated after one partner died.
    MarriageAfterDeath,

    // ----- informational ----------------------------------------------------
    /// A date the checks cannot read (free text, other calendars, …).
    UnreadableDate,
    /// A date before the configured earliest plausible year.
    VeryEarlyDate,
    /// A person with no relationships, in a tree with other people.
    IsolatedPerson,
    /// A group of related people not connected to the main tree.
    DisconnectedBranch,
}

impl IssueKind {
    pub fn severity(self) -> Severity {
        use IssueKind as K;
        match self {
            K::DuplicatePersonId
            | K::DanglingReference
            | K::SelfReference
            | K::DuplicateRelationship
            | K::TooManyParents
            | K::AncestryCycle
            | K::PartnerIsRelative
            | K::MarriageWithoutPartnership => Severity::Error,
            K::InvertedDateRange
            | K::FutureDate
            | K::DeathBeforeBirth
            | K::ImplausibleLifespan
            | K::ParentBornAfterChild
            | K::ParentTooYoung
            | K::MotherTooOld
            | K::ParentTooOld
            | K::BornAfterParentDeath
            | K::MarriageBeforeBirth
            | K::MarriageAfterDeath => Severity::Warning,
            K::UnreadableDate | K::VeryEarlyDate | K::IsolatedPerson | K::DisconnectedBranch => {
                Severity::Info
            }
        }
    }

    /// Stable machine-readable code.
    pub fn code(self) -> &'static str {
        use IssueKind as K;
        match self {
            K::DuplicatePersonId => "duplicate-person-id",
            K::DanglingReference => "dangling-reference",
            K::SelfReference => "self-reference",
            K::DuplicateRelationship => "duplicate-relationship",
            K::TooManyParents => "too-many-parents",
            K::AncestryCycle => "ancestry-cycle",
            K::PartnerIsRelative => "partner-is-relative",
            K::MarriageWithoutPartnership => "marriage-without-partnership",
            K::InvertedDateRange => "inverted-date-range",
            K::FutureDate => "future-date",
            K::DeathBeforeBirth => "death-before-birth",
            K::ImplausibleLifespan => "implausible-lifespan",
            K::ParentBornAfterChild => "parent-born-after-child",
            K::ParentTooYoung => "parent-too-young",
            K::MotherTooOld => "mother-too-old",
            K::ParentTooOld => "parent-too-old",
            K::BornAfterParentDeath => "born-after-parent-death",
            K::MarriageBeforeBirth => "marriage-before-birth",
            K::MarriageAfterDeath => "marriage-after-death",
            K::UnreadableDate => "unreadable-date",
            K::VeryEarlyDate => "very-early-date",
            K::IsolatedPerson => "isolated-person",
            K::DisconnectedBranch => "disconnected-branch",
        }
    }

    /// Short human-readable title.
    pub fn label(self) -> &'static str {
        use IssueKind as K;
        match self {
            K::DuplicatePersonId => "Duplicate person id",
            K::DanglingReference => "Missing person",
            K::SelfReference => "Self-referential relationship",
            K::DuplicateRelationship => "Duplicate relationship",
            K::TooManyParents => "Too many parents",
            K::AncestryCycle => "Ancestry cycle",
            K::PartnerIsRelative => "Partner is an ancestor",
            K::MarriageWithoutPartnership => "Marriage without partnership",
            K::InvertedDateRange => "Inverted date range",
            K::FutureDate => "Date in the future",
            K::DeathBeforeBirth => "Death before birth",
            K::ImplausibleLifespan => "Implausible lifespan",
            K::ParentBornAfterChild => "Parent born after child",
            K::ParentTooYoung => "Very young parent",
            K::MotherTooOld => "Very old mother",
            K::ParentTooOld => "Very old parent",
            K::BornAfterParentDeath => "Born after parent's death",
            K::MarriageBeforeBirth => "Marriage before birth",
            K::MarriageAfterDeath => "Marriage after death",
            K::UnreadableDate => "Unreadable date",
            K::VeryEarlyDate => "Very early date",
            K::IsolatedPerson => "Isolated person",
            K::DisconnectedBranch => "Disconnected branch",
        }
    }
}

/// One finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationIssue {
    pub severity: Severity,
    pub kind: IssueKind,
    /// The people involved, in a meaningful order (parent before child,
    /// the person a date belongs to first, …). May name ids that do not
    /// exist for [`IssueKind::DanglingReference`].
    pub people: Vec<PersonId>,
    /// A complete, human-readable explanation.
    pub message: String,
}

impl ValidationIssue {
    fn new(kind: IssueKind, people: Vec<PersonId>, message: String) -> Self {
        ValidationIssue {
            severity: kind.severity(),
            kind,
            people,
            message,
        }
    }

    /// True if `id` is one of the people involved.
    pub fn involves(&self, id: PersonId) -> bool {
        self.people.contains(&id)
    }
}

/// The result of validating a tree: every finding, most serious first,
/// in a deterministic order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ValidationReport {
    pub issues: Vec<ValidationIssue>,
    /// Number of distinct people checked.
    pub people_checked: usize,
}

impl ValidationReport {
    pub fn count(&self, severity: Severity) -> usize {
        self.issues
            .iter()
            .filter(|i| i.severity == severity)
            .count()
    }

    pub fn error_count(&self) -> usize {
        self.count(Severity::Error)
    }

    pub fn warning_count(&self) -> usize {
        self.count(Severity::Warning)
    }

    pub fn info_count(&self) -> usize {
        self.count(Severity::Info)
    }

    /// No errors and no warnings (informational notes may remain).
    pub fn is_clean(&self) -> bool {
        self.error_count() == 0 && self.warning_count() == 0
    }

    /// Findings of one kind.
    pub fn of_kind(&self, kind: IssueKind) -> impl Iterator<Item = &ValidationIssue> {
        self.issues.iter().filter(move |i| i.kind == kind)
    }

    /// Findings involving `id`.
    pub fn involving(&self, id: PersonId) -> impl Iterator<Item = &ValidationIssue> {
        self.issues.iter().filter(move |i| i.involves(id))
    }
}

/// Thresholds of the plausibility checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ValidationOptions {
    /// Today, as days since 1 Jan 1970; dates after it are in the future.
    pub today: i64,
    /// Dates entirely before 1 Jan of this year are noted as very early.
    pub earliest_plausible_year: i64,
    pub max_lifespan_years: i64,
    pub min_parent_age: i64,
    pub max_mother_age: i64,
    pub max_parent_age: i64,
    /// A child may be born this many years after a parent's death before
    /// it is flagged (posthumous births).
    pub max_posthumous_birth_years: i64,
}

impl ValidationOptions {
    /// The default thresholds with today set to the system clock.
    pub fn new() -> Self {
        let today = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| (d.as_secs() / 86_400) as i64);
        ValidationOptions {
            today,
            earliest_plausible_year: 1000,
            max_lifespan_years: 120,
            min_parent_age: 12,
            max_mother_age: 55,
            max_parent_age: 85,
            max_posthumous_birth_years: 1,
        }
    }

    /// These options with today set to the given Gregorian date (for
    /// deterministic results).
    pub fn with_today(mut self, year: i64, month: u32, day: u32) -> Self {
        self.today = days_from_civil(year, month, day);
        self
    }
}

impl Default for ValidationOptions {
    fn default() -> Self {
        Self::new()
    }
}

/// The raw relationship graph of a tree, as stored in a file or produced
/// by an importer, before any invariant has been enforced. Lets corrupt
/// data be diagnosed without building a [`TreeDocument`], which would
/// reject it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GraphParts {
    pub people: Vec<Person>,
    /// (parent, child), in any order, possibly repeated.
    pub parent_child: Vec<(PersonId, PersonId)>,
    /// Partner pairs in either orientation, possibly repeated.
    pub partners: Vec<(PersonId, PersonId)>,
    /// Marriage details keyed by partner pair (either orientation).
    pub marriages: Vec<(PersonId, PersonId, MarriageData)>,
}

impl GraphParts {
    /// The parts of a document: every person, link and non-empty marriage.
    pub fn from_document(doc: &TreeDocument) -> Self {
        GraphParts {
            people: doc.people().cloned().collect(),
            parent_child: doc.parent_child_links().collect(),
            partners: doc.partner_links().collect(),
            marriages: doc
                .partners
                .iter()
                .filter(|(_, m)| !m.is_empty())
                .map(|(&(a, b), m)| (a, b, m.clone()))
                .collect(),
        }
    }
}

/// Validates `doc` with the default options (today from the system clock).
pub fn validate(doc: &TreeDocument) -> ValidationReport {
    validate_with(doc, &ValidationOptions::new())
}

/// Validates `doc` without changing it.
pub fn validate_with(doc: &TreeDocument, options: &ValidationOptions) -> ValidationReport {
    let view = View {
        people: doc.people.iter().map(|(&id, p)| (id, &p.data)).collect(),
        parent_child: doc.parent_child.iter().copied().collect(),
        partners: doc
            .partners
            .iter()
            .map(|(&k, m)| (k, (!m.is_empty()).then_some(m)))
            .collect(),
    };
    finish(view, Vec::new(), options)
}

/// Validates raw graph parts, reporting what a [`TreeDocument`] would
/// refuse (dangling ids, self-links, duplicates, cycles, …) as errors and
/// then running every plausibility check on the well-formed remainder.
pub fn validate_parts(parts: &GraphParts, options: &ValidationOptions) -> ValidationReport {
    let mut issues = Vec::new();
    let mut people: BTreeMap<PersonId, &PersonData> = BTreeMap::new();
    for p in &parts.people {
        match people.entry(p.id) {
            std::collections::btree_map::Entry::Occupied(_) => issues.push(ValidationIssue::new(
                IssueKind::DuplicatePersonId,
                vec![p.id],
                format!(
                    "Person id {} is used by more than one record (also by \"{}\")",
                    p.id,
                    p.display_name()
                ),
            )),
            std::collections::btree_map::Entry::Vacant(slot) => {
                slot.insert(&p.data);
            }
        }
    }
    let mut view = View {
        people,
        parent_child: BTreeSet::new(),
        partners: BTreeMap::new(),
    };
    let missing = |view: &View, ids: &[PersonId]| -> Vec<PersonId> {
        let mut m: Vec<PersonId> = ids
            .iter()
            .copied()
            .filter(|id| !view.people.contains_key(id))
            .collect();
        m.dedup();
        m
    };
    let dangling = |view: &View, what: &str, ids: &[PersonId], absent: &[PersonId]| {
        let absent: Vec<String> = absent.iter().map(|id| id.to_string()).collect();
        ValidationIssue::new(
            IssueKind::DanglingReference,
            ids.to_vec(),
            format!(
                "{what} {} refers to missing person {}",
                view.pair(ids[0], ids[1]),
                absent.join(" and ")
            ),
        )
    };

    for &(p, c) in &parts.parent_child {
        if p == c {
            issues.push(ValidationIssue::new(
                IssueKind::SelfReference,
                vec![p],
                format!("{} is recorded as their own parent", view.name(p)),
            ));
            continue;
        }
        let absent = missing(&view, &[p, c]);
        if !absent.is_empty() {
            issues.push(dangling(&view, "Parent-child link", &[p, c], &absent));
        } else if !view.parent_child.insert((p, c)) {
            issues.push(ValidationIssue::new(
                IssueKind::DuplicateRelationship,
                vec![p, c],
                format!(
                    "{} is listed as a parent of {} more than once",
                    view.name(p),
                    view.name(c)
                ),
            ));
        }
    }

    for &(a, b) in &parts.partners {
        if a == b {
            issues.push(ValidationIssue::new(
                IssueKind::SelfReference,
                vec![a],
                format!("{} is recorded as their own partner", view.name(a)),
            ));
            continue;
        }
        let absent = missing(&view, &[a, b]);
        let key = partner_key(a, b);
        if !absent.is_empty() {
            issues.push(dangling(&view, "Partnership", &[a, b], &absent));
        } else if view.partners.insert(key, None).is_some() {
            issues.push(ValidationIssue::new(
                IssueKind::DuplicateRelationship,
                vec![key.0, key.1],
                format!(
                    "The partnership of {} is listed more than once",
                    view.pair(key.0, key.1)
                ),
            ));
        }
    }

    let mut married = BTreeSet::new();
    for (a, b, m) in &parts.marriages {
        let (a, b) = (*a, *b);
        if a == b {
            issues.push(ValidationIssue::new(
                IssueKind::SelfReference,
                vec![a],
                format!("{} has marriage details with themselves", view.name(a)),
            ));
            continue;
        }
        let absent = missing(&view, &[a, b]);
        let key = partner_key(a, b);
        let partnered = view.partners.contains_key(&key);
        if !absent.is_empty() {
            issues.push(dangling(&view, "Marriage record", &[a, b], &absent));
        } else if !partnered {
            issues.push(ValidationIssue::new(
                IssueKind::MarriageWithoutPartnership,
                vec![key.0, key.1],
                format!(
                    "{} have marriage details but are not recorded as partners",
                    view.pair(key.0, key.1)
                ),
            ));
        } else if !married.insert(key) {
            issues.push(ValidationIssue::new(
                IssueKind::DuplicateRelationship,
                vec![key.0, key.1],
                format!(
                    "{} have more than one marriage record; only the first is checked",
                    view.pair(key.0, key.1)
                ),
            ));
        } else if !m.is_empty() {
            view.partners.insert(key, Some(m));
        }
    }

    finish(view, issues, options)
}

/// A well-formed (deduplicated, no self-links, no dangling ids) borrowed
/// view of a graph; may still contain cycles and too many parents.
struct View<'a> {
    people: BTreeMap<PersonId, &'a PersonData>,
    parent_child: BTreeSet<(PersonId, PersonId)>,
    /// Normalised pairs with their non-empty marriage details.
    partners: BTreeMap<(PersonId, PersonId), Option<&'a MarriageData>>,
}

impl View<'_> {
    fn name(&self, id: PersonId) -> String {
        match self.people.get(&id) {
            Some(d) => {
                let n = d.name.trim();
                let n = if n.is_empty() { "(unnamed)" } else { n };
                format!("{n} ({id})")
            }
            None => format!("{id} (missing)"),
        }
    }

    fn pair(&self, a: PersonId, b: PersonId) -> String {
        format!("{} and {}", self.name(a), self.name(b))
    }
}

/// Runs the graph, date and connectivity checks on `view` and sorts.
fn finish(
    view: View<'_>,
    mut issues: Vec<ValidationIssue>,
    options: &ValidationOptions,
) -> ValidationReport {
    check_structure(&view, &mut issues);
    check_dates(&view, options, &mut issues);
    check_connectivity(&view, &mut issues);
    issues.sort_by(|x, y| {
        (x.severity, x.kind, &x.people, &x.message)
            .cmp(&(y.severity, y.kind, &y.people, &y.message))
    });
    issues.dedup();
    ValidationReport {
        issues,
        people_checked: view.people.len(),
    }
}

// ----- structural checks -----------------------------------------------------

fn check_structure(view: &View<'_>, issues: &mut Vec<ValidationIssue>) {
    let mut parents: BTreeMap<PersonId, Vec<PersonId>> = BTreeMap::new();
    let mut children: BTreeMap<PersonId, Vec<PersonId>> = BTreeMap::new();
    for &(p, c) in &view.parent_child {
        parents.entry(c).or_default().push(p);
        children.entry(p).or_default().push(c);
    }

    for (&child, ps) in &parents {
        if ps.len() > MAX_PARENTS {
            let names: Vec<String> = ps.iter().map(|&p| view.name(p)).collect();
            let mut people = vec![child];
            people.extend(ps);
            issues.push(ValidationIssue::new(
                IssueKind::TooManyParents,
                people,
                format!(
                    "{} has {} parents (at most {MAX_PARENTS} are allowed): {}",
                    view.name(child),
                    ps.len(),
                    names.join(", ")
                ),
            ));
        }
    }

    for cycle in cycles(&view.people, &children, &parents) {
        let names: Vec<String> = cycle.iter().map(|&p| view.name(p)).collect();
        issues.push(ValidationIssue::new(
            IssueKind::AncestryCycle,
            cycle,
            format!(
                "These people are their own ancestors (a cycle in the ancestry): {}",
                names.join(", ")
            ),
        ));
    }

    for &(a, b) in view.partners.keys() {
        let (anc, desc) = if ancestors_of(b, &parents).contains(&a) {
            (a, b)
        } else if ancestors_of(a, &parents).contains(&b) {
            (b, a)
        } else {
            continue;
        };
        issues.push(ValidationIssue::new(
            IssueKind::PartnerIsRelative,
            vec![anc, desc],
            format!(
                "{} and {} are partners, but {} is an ancestor of {}",
                view.name(anc),
                view.name(desc),
                view.name(anc),
                view.name(desc)
            ),
        ));
    }
}

/// All transitive ancestors of `id` (excluding `id` unless it lies on a
/// cycle).
fn ancestors_of(id: PersonId, parents: &BTreeMap<PersonId, Vec<PersonId>>) -> BTreeSet<PersonId> {
    let mut seen = BTreeSet::new();
    let mut queue = VecDeque::from([id]);
    while let Some(x) = queue.pop_front() {
        for &p in parents.get(&x).into_iter().flatten() {
            if seen.insert(p) {
                queue.push_back(p);
            }
        }
    }
    seen
}

/// Strongly connected components with more than one person, each sorted,
/// in ascending order of their first id (Kosaraju, iterative).
fn cycles(
    people: &BTreeMap<PersonId, &PersonData>,
    children: &BTreeMap<PersonId, Vec<PersonId>>,
    parents: &BTreeMap<PersonId, Vec<PersonId>>,
) -> Vec<Vec<PersonId>> {
    let none = Vec::new();
    // First pass: finish order on the child edges.
    let mut visited = BTreeSet::new();
    let mut order = Vec::with_capacity(people.len());
    for &start in people.keys() {
        if !visited.insert(start) {
            continue;
        }
        let mut stack = vec![(start, 0usize)];
        while let Some((node, i)) = stack.pop() {
            let next = children.get(&node).unwrap_or(&none);
            if let Some(&c) = next.get(i) {
                stack.push((node, i + 1));
                if visited.insert(c) {
                    stack.push((c, 0));
                }
            } else {
                order.push(node);
            }
        }
    }
    // Second pass: components on the parent edges, in reverse finish order.
    let mut assigned = BTreeSet::new();
    let mut out = Vec::new();
    for &start in order.iter().rev() {
        if !assigned.insert(start) {
            continue;
        }
        let mut component = vec![start];
        let mut stack = vec![start];
        while let Some(node) = stack.pop() {
            for &p in parents.get(&node).unwrap_or(&none) {
                if assigned.insert(p) {
                    component.push(p);
                    stack.push(p);
                }
            }
        }
        if component.len() > 1 {
            component.sort();
            out.push(component);
        }
    }
    out.sort();
    out
}

// ----- date checks -------------------------------------------------------------

/// True when `later` is certainly more than `n` calendar years after
/// `earlier` (a 29 February anniversary counts from 1 March, so the check
/// never fires early).
fn more_than_years_after(later: i64, earlier: i64, n: i64) -> bool {
    later > add_years(earlier, n, LeapDay::Mar1)
}

/// True when `later` is certainly less than `n` calendar years after
/// `earlier` (a 29 February anniversary counts from 28 February).
fn less_than_years_after(later: i64, earlier: i64, n: i64) -> bool {
    later < add_years(earlier, n, LeapDay::Feb28)
}

/// A person's readable life dates.
#[derive(Clone, Copy)]
struct Life {
    birth: DateSpan,
    death: DateSpan,
}

fn check_dates(view: &View<'_>, opt: &ValidationOptions, issues: &mut Vec<ValidationIssue>) {
    let earliest_ok = days_from_civil(opt.earliest_plausible_year, 1, 1);
    // Reports what is wrong with one date field on its own.
    let field = |issues: &mut Vec<ValidationIssue>,
                 people: Vec<PersonId>,
                 what: String,
                 raw: &str,
                 span: DateSpan| {
        let raw = raw.trim();
        match span {
            DateSpan::Empty => {}
            DateSpan::Unknown => issues.push(ValidationIssue::new(
                IssueKind::UnreadableDate,
                people,
                format!(
                    "The {what} \"{raw}\" is not a date Lineage can read, so it was not checked"
                ),
            )),
            DateSpan::Known {
                earliest,
                latest,
                inverted,
                ..
            } => {
                if inverted {
                    issues.push(ValidationIssue::new(
                        IssueKind::InvertedDateRange,
                        people.clone(),
                        format!("The {what} \"{raw}\" is a range that ends before it starts"),
                    ));
                }
                if earliest.is_some_and(|e| e > opt.today) {
                    issues.push(ValidationIssue::new(
                        IssueKind::FutureDate,
                        people,
                        format!("The {what} \"{raw}\" is in the future"),
                    ));
                } else if latest.is_some_and(|l| l < earliest_ok) {
                    issues.push(ValidationIssue::new(
                        IssueKind::VeryEarlyDate,
                        people,
                        format!(
                            "The {what} \"{raw}\" is before the year {}",
                            opt.earliest_plausible_year
                        ),
                    ));
                }
            }
        }
    };

    let mut lives: BTreeMap<PersonId, (Life, &PersonData)> = BTreeMap::new();
    for (&id, data) in &view.people {
        let life = Life {
            birth: date_span(&data.birth),
            death: date_span(&data.death),
        };
        let who = view.name(id);
        field(
            issues,
            vec![id],
            format!("birth date of {who}"),
            &data.birth,
            life.birth,
        );
        field(
            issues,
            vec![id],
            format!("death date of {who}"),
            &data.death,
            life.death,
        );
        if let (Some(d), Some(b)) = (life.death.latest(), life.birth.earliest()) {
            if d < b {
                issues.push(ValidationIssue::new(
                    IssueKind::DeathBeforeBirth,
                    vec![id],
                    format!(
                        "{who} died ({}) before they were born ({})",
                        data.death.trim(),
                        data.birth.trim()
                    ),
                ));
            }
        }
        if let (Some(d), Some(b)) = (life.death.earliest(), life.birth.latest()) {
            if more_than_years_after(d, b, opt.max_lifespan_years) {
                issues.push(ValidationIssue::new(
                    IssueKind::ImplausibleLifespan,
                    vec![id],
                    format!(
                        "{who} lived more than {} years ({} – {})",
                        opt.max_lifespan_years,
                        data.birth.trim(),
                        data.death.trim()
                    ),
                ));
            }
        }
        lives.insert(id, (life, data));
    }

    for &(p, c) in &view.parent_child {
        let (Some(&(parent, pdata)), Some(&(child, cdata))) = (lives.get(&p), lives.get(&c)) else {
            continue;
        };
        let (pn, cn) = (view.name(p), view.name(c));
        let people = vec![p, c];
        let born = cdata.birth.trim();
        let push = |issues: &mut Vec<ValidationIssue>, kind, message| {
            issues.push(ValidationIssue::new(kind, people.clone(), message));
        };
        // Each rule compares only the two bounds it needs, so open-ended
        // dates (`Aft 1900`, `Bef 1900`) still prove what they can.
        let (pe, pl) = (parent.birth.earliest(), parent.birth.latest());
        let (ce, cl) = (child.birth.earliest(), child.birth.latest());
        let pb = pdata.birth.trim();
        // The parent's youngest and oldest possible ages are bounded by
        // (child earliest − parent latest) and (child latest − parent
        // earliest).
        let born_after = matches!((pe, cl), (Some(pe), Some(cl)) if pe > cl);
        let too_young = matches!((pe, cl), (Some(pe), Some(cl))
            if less_than_years_after(cl, pe, opt.min_parent_age));
        let older_than =
            |age| matches!((pl, ce), (Some(pl), Some(ce)) if more_than_years_after(ce, pl, age));
        if born_after {
            push(
                issues,
                IssueKind::ParentBornAfterChild,
                format!("{pn} (born {pb}) was born after their child {cn} (born {born})"),
            );
        } else if too_young {
            push(
                issues,
                IssueKind::ParentTooYoung,
                format!(
                    "{pn} (born {pb}) was younger than {} when their child {cn} was \
                         born ({born})",
                    opt.min_parent_age
                ),
            );
        } else if older_than(opt.max_parent_age) {
            push(
                issues,
                IssueKind::ParentTooOld,
                format!(
                    "{pn} (born {pb}) was older than {} when their child {cn} was \
                         born ({born})",
                    opt.max_parent_age
                ),
            );
        } else if pdata.sex == Sex::Female && older_than(opt.max_mother_age) {
            push(
                issues,
                IssueKind::MotherTooOld,
                format!(
                    "{pn} (born {pb}) was older than {} when she gave birth to {cn} \
                         ({born})",
                    opt.max_mother_age
                ),
            );
        }
        if let (Some(ce), Some(pd)) = (child.birth.earliest(), parent.death.latest()) {
            if more_than_years_after(ce, pd, opt.max_posthumous_birth_years) {
                push(
                    issues,
                    IssueKind::BornAfterParentDeath,
                    format!(
                        "{cn} was born ({born}) more than {} year(s) after their parent {pn} \
                         died ({})",
                        opt.max_posthumous_birth_years,
                        pdata.death.trim()
                    ),
                );
            }
        }
    }

    for (&(a, b), marriage) in &view.partners {
        let Some(m) = marriage else { continue };
        let span = date_span(&m.date);
        let pair = view.pair(a, b);
        field(
            issues,
            vec![a, b],
            format!("marriage date of {pair}"),
            &m.date,
            span,
        );
        let date = m.date.trim();
        for (x, y) in [(a, b), (b, a)] {
            let Some(&(life, data)) = lives.get(&x) else {
                continue;
            };
            let xn = view.name(x);
            if let (Some(ml), Some(be)) = (span.latest(), life.birth.earliest()) {
                if ml < be {
                    issues.push(ValidationIssue::new(
                        IssueKind::MarriageBeforeBirth,
                        vec![x, y],
                        format!(
                            "The marriage of {pair} ({date}) is dated before {xn} was born \
                             ({})",
                            data.birth.trim()
                        ),
                    ));
                }
            }
            if let (Some(me), Some(dl)) = (span.earliest(), life.death.latest()) {
                if me > dl {
                    issues.push(ValidationIssue::new(
                        IssueKind::MarriageAfterDeath,
                        vec![x, y],
                        format!(
                            "The marriage of {pair} ({date}) is dated after {xn} died ({})",
                            data.death.trim()
                        ),
                    ));
                }
            }
        }
    }
}

// ----- connectivity --------------------------------------------------------------

fn check_connectivity(view: &View<'_>, issues: &mut Vec<ValidationIssue>) {
    if view.people.len() < 2 {
        return;
    }
    let mut adjacent: BTreeMap<PersonId, Vec<PersonId>> = BTreeMap::new();
    for &(x, y) in view.parent_child.iter().chain(view.partners.keys()) {
        adjacent.entry(x).or_default().push(y);
        adjacent.entry(y).or_default().push(x);
    }
    let mut seen = BTreeSet::new();
    let mut components: Vec<Vec<PersonId>> = Vec::new();
    for &start in view.people.keys() {
        if !seen.insert(start) {
            continue;
        }
        let mut component = vec![start];
        let mut stack = vec![start];
        while let Some(x) = stack.pop() {
            for &y in adjacent.get(&x).into_iter().flatten() {
                if seen.insert(y) {
                    component.push(y);
                    stack.push(y);
                }
            }
        }
        component.sort();
        components.push(component);
    }
    if components.len() < 2 {
        return;
    }
    // The main tree is the largest component; on a tie, the one with the
    // lowest id (components are discovered in ascending id order).
    let main = components
        .iter()
        .enumerate()
        .max_by(|(i, x), (j, y)| x.len().cmp(&y.len()).then(j.cmp(i)))
        .map_or(0, |(i, _)| i);
    let main_size = components[main].len();
    for (i, component) in components.into_iter().enumerate() {
        // Every isolated person is reported, even when no one in the tree
        // has a relationship (then there is no main tree to exempt).
        if i == main && main_size > 1 {
            continue;
        }
        if component.len() == 1 {
            let id = component[0];
            let message = if main_size > 1 {
                format!(
                    "{} has no recorded relationships and is not connected to the main \
                     tree ({main_size} people)",
                    view.name(id)
                )
            } else {
                format!(
                    "{} has no recorded relationships; no one in this tree is connected \
                     to anyone else",
                    view.name(id)
                )
            };
            issues.push(ValidationIssue::new(
                IssueKind::IsolatedPerson,
                component,
                message,
            ));
        } else {
            const SHOWN: usize = 3;
            let mut names: Vec<String> = component
                .iter()
                .take(SHOWN)
                .map(|&p| view.name(p))
                .collect();
            if component.len() > SHOWN {
                names.push(format!("and {} more", component.len() - SHOWN));
            }
            issues.push(ValidationIssue::new(
                IssueKind::DisconnectedBranch,
                component.clone(),
                format!(
                    "A branch of {} related people is not connected to the main tree \
                     ({main_size} people): {}",
                    component.len(),
                    names.join(", ")
                ),
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts() -> ValidationOptions {
        ValidationOptions::new().with_today(2026, 1, 1)
    }

    #[test]
    fn empty_and_single_person_trees_are_clean() {
        let mut doc = TreeDocument::new();
        assert!(validate_with(&doc, &opts()).issues.is_empty());
        doc.add_person(PersonData::named("A")).unwrap();
        let report = validate_with(&doc, &opts());
        assert!(report.issues.is_empty());
        assert_eq!(report.people_checked, 1);
    }

    #[test]
    fn year_thresholds_use_calendar_years() {
        let d = days_from_civil;
        assert!(!more_than_years_after(d(2021, 1, 1), d(2020, 1, 1), 1));
        assert!(more_than_years_after(d(2021, 1, 2), d(2020, 1, 1), 1));
        assert!(less_than_years_after(d(1912, 12, 31), d(1901, 1, 1), 12));
        assert!(!less_than_years_after(d(1913, 1, 1), d(1901, 1, 1), 12));
    }

    #[test]
    fn severities_follow_kinds_and_sort_most_serious_first() {
        assert!(Severity::Error < Severity::Warning);
        assert!(Severity::Warning < Severity::Info);
        assert_eq!(IssueKind::AncestryCycle.severity(), Severity::Error);
        assert_eq!(IssueKind::DeathBeforeBirth.severity(), Severity::Warning);
        assert_eq!(IssueKind::DisconnectedBranch.severity(), Severity::Info);
    }

    #[test]
    fn cycles_find_each_component_once() {
        let mut people = BTreeMap::new();
        let d = PersonData::default();
        for i in 1..=5 {
            people.insert(PersonId(i), &d);
        }
        let edges = [(1, 2), (2, 3), (3, 1), (4, 5)];
        let mut children: BTreeMap<PersonId, Vec<PersonId>> = BTreeMap::new();
        let mut parents: BTreeMap<PersonId, Vec<PersonId>> = BTreeMap::new();
        for (p, c) in edges {
            children.entry(PersonId(p)).or_default().push(PersonId(c));
            parents.entry(PersonId(c)).or_default().push(PersonId(p));
        }
        assert_eq!(
            cycles(&people, &children, &parents),
            vec![vec![PersonId(1), PersonId(2), PersonId(3)]]
        );
    }
}
