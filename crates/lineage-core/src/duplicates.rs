//! Possible duplicate people within one tree.
//!
//! [`find_duplicate_candidates`] compares every pair of named people by
//! their structured names ([`crate::names`]), birth and death dates
//! ([`crate::dates`]) and places ([`crate::places::normalize_place`]) and
//! returns the pairs that look like the same person, each with a
//! [`Confidence`] and the human-readable reasons it was flagged.
//!
//! Detection is a pure, local, read-only suggestion: it never merges,
//! edits or otherwise changes the tree; deciding what to do with a pair is
//! left to the user.
//!
//! Matching is conservative:
//! * both people need a name, and their given names must agree (exactly,
//!   with a small typo, or as an initial); surnames recorded on both must
//!   agree exactly or with a small typo; a typo or an initial counts only
//!   together with an agreeing date or place;
//! * different suffixes ("Jr." / "Sr.") mean different people;
//! * a conflicting recorded sex (e.g. female / male, or other / male) counts
//!   against a pair and caps its confidence at medium; an unspecified or
//!   unknown sex is neutral;
//! * clearly conflicting birth or death years outweigh a matching name;
//!   different plain dates in the same year and different places count
//!   against a pair;
//! * a person is never paired with themselves, a partner, an ancestor or a
//!   descendant, and every pair is reported once.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

use crate::dates::normalize_date;
use crate::fuzzy;
use crate::model::{Person, PersonId, Sex, TreeDocument};
use crate::places::normalize_place;

/// Score a pair needs to be reported at all.
const MIN_SCORE: i32 = 60;
/// Score from which a pair without conflicting facts is [`Confidence::High`].
const HIGH_SCORE: i32 = 95;

/// Candidates [`find_duplicate_candidates`] returns at most.
pub const DEFAULT_CANDIDATE_LIMIT: usize = 200;

/// Year gap (between year ranges) still counted as "close".
const CLOSE_YEARS: u32 = 2;
/// Score penalty for two people with different known sexes.
const SEX_CONFLICT_PENALTY: i32 = -40;

/// Year gap from which dates clearly conflict.
const CONFLICT_YEARS: u32 = 6;

/// How likely a [`DuplicateCandidate`] is the same person recorded twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Confidence {
    Medium,
    High,
}

impl Confidence {
    /// Human-readable label, e.g. for a list of candidates.
    pub fn label(self) -> &'static str {
        match self {
            Confidence::High => "High",
            Confidence::Medium => "Medium",
        }
    }
}

/// Two people who may be the same person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateCandidate {
    /// The person with the lower id.
    pub a: PersonId,
    /// The person with the higher id.
    pub b: PersonId,
    /// Combined evidence; higher is more likely a duplicate.
    pub score: i32,
    pub confidence: Confidence,
    /// Why the pair was flagged (and any facts that count against it), in
    /// the order name, sex, birth, death.
    pub reasons: Vec<String>,
}

impl DuplicateCandidate {
    /// The pair as `(a, b)` with `a < b`, e.g. to remember dismissed pairs.
    pub fn pair(&self) -> (PersonId, PersonId) {
        (self.a, self.b)
    }
}

/// The result of [`scan_duplicates`]: the most likely candidates, at most
/// the requested limit, and how many pairs matched in all.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DuplicateScan {
    /// Most likely first; see [`find_duplicate_candidates`].
    pub candidates: Vec<DuplicateCandidate>,
    /// Number of matching pairs before the limit was applied.
    pub total: usize,
}

impl DuplicateScan {
    /// Whether some matching pairs were left out to respect the limit.
    pub fn truncated(&self) -> bool {
        self.total > self.candidates.len()
    }
}

/// Finds pairs of people in `doc` that may be duplicates, keeping at most
/// [`DEFAULT_CANDIDATE_LIMIT`] (the most likely ones); use
/// [`scan_duplicates`] to choose the limit or learn whether pairs were
/// left out.
///
/// Unnamed people are skipped. The result is sorted by confidence and
/// score (most likely first), then by the two person ids, so it is
/// deterministic for a given tree. The tree is not modified.
pub fn find_duplicate_candidates(doc: &TreeDocument) -> Vec<DuplicateCandidate> {
    scan_duplicates(doc, DEFAULT_CANDIDATE_LIMIT).candidates
}

/// Like [`find_duplicate_candidates`] with at most `limit` candidates.
pub fn scan_duplicates(doc: &TreeDocument, limit: usize) -> DuplicateScan {
    scan_duplicates_with(doc, &ScanOptions::new(limit)).expect("not cancellable")
}

/// Settings of [`scan_duplicates_with`].
#[derive(Debug, Clone, Copy)]
pub struct ScanOptions<'a> {
    /// Most candidates to keep (the most likely ones).
    pub limit: usize,
    /// Pairs `(a, b)` with `a < b` to leave out, e.g. ones the user
    /// dismissed, so lower-ranked pairs take their place. Excluded pairs
    /// are not counted in [`DuplicateScan::total`].
    pub exclude: Option<&'a BTreeSet<(PersonId, PersonId)>>,
    /// Checked regularly; once it is `true` the scan stops and returns
    /// `None`.
    pub cancel: Option<&'a AtomicBool>,
}

impl ScanOptions<'_> {
    pub fn new(limit: usize) -> Self {
        ScanOptions {
            limit,
            exclude: None,
            cancel: None,
        }
    }
}

/// Pair comparisons between two checks of [`ScanOptions::cancel`].
const CANCEL_CHECK_INTERVAL: u32 = 1024;

/// [`scan_duplicates`] with exclusions and cooperative cancellation;
/// `None` when cancelled.
///
/// Rather than comparing every pair, people are grouped by the first
/// letter of their first given name: [`compare`] accepts a pair only when
/// those names are equal, an initial of one another or a small typo apart,
/// and all of these keep the first letter except a typo in the first
/// letter itself, which is only allowed for names of at least
/// [`fuzzy::FIRST_LETTER_TYPO_LEN`] letters. Such names are also indexed
/// by every form with up to [`fuzzy::max_typos`] letters deleted (two
/// words that close always share one), and people in the same index entry
/// with different initials are compared too. Memory stays bounded by the
/// limit however many pairs match, and only one person's ancestors and
/// descendants are held at a time.
pub fn scan_duplicates_with(doc: &TreeDocument, options: &ScanOptions) -> Option<DuplicateScan> {
    let cancelled = || {
        options
            .cancel
            .is_some_and(|c| c.load(AtomicOrdering::Relaxed))
    };
    let mut people: Vec<Features> = Vec::new();
    for (n, p) in doc.people().enumerate() {
        if n % 256 == 0 && cancelled() {
            return None;
        }
        people.extend(Features::of(p));
    }

    // Same-initial blocks, and an index of long first given names by
    // deletion form, split by initial.
    let mut by_initial: BTreeMap<char, Vec<usize>> = BTreeMap::new();
    let mut by_deletion: HashMap<String, BTreeMap<char, Vec<usize>>> = HashMap::new();
    let mut forms_of: Vec<Vec<String>> = vec![Vec::new(); people.len()];
    for (i, p) in people.iter().enumerate() {
        if i % 256 == 0 && cancelled() {
            return None;
        }
        let Some(initial) = p.initial() else {
            continue; // No given name: never matches (see `compare_given`).
        };
        by_initial.entry(initial).or_default().push(i);
        let first: Vec<char> = p.given[0].chars().collect();
        let budget = fuzzy::max_typos(first.len());
        if first.len() >= fuzzy::FIRST_LETTER_TYPO_LEN && budget > 0 {
            let forms: Vec<String> = deletion_forms(&first, budget).into_iter().collect();
            for key in &forms {
                by_deletion
                    .entry(key.clone())
                    .or_default()
                    .entry(initial)
                    .or_default()
                    .push(i);
            }
            forms_of[i] = forms;
        }
    }

    let mut scan = Scan {
        doc,
        limit: options.limit,
        exclude: options.exclude.filter(|e| !e.is_empty()),
        cancel: options.cancel,
        until_check: CANCEL_CHECK_INTERVAL,
        relatives: None,
        family: None,
        out: Vec::new(),
        total: 0,
    };
    for block in by_initial.values() {
        for (k, &i) in block.iter().enumerate() {
            if cancelled() {
                return None;
            }
            for &j in &block[k + 1..] {
                scan.consider(&people[i], &people[j])?;
            }
        }
    }
    // Different initials, sharing a deletion form (same-initial pairs were
    // all compared above). A pair may share several forms, so each
    // person's later partners are collected and deduplicated on their own;
    // memory stays proportional to one person's partners.
    let mut partners: Vec<usize> = Vec::new();
    for (i, forms) in forms_of.iter().enumerate() {
        if forms.is_empty() {
            continue;
        }
        if cancelled() {
            return None;
        }
        let initial = people[i].initial();
        partners.clear();
        for key in forms {
            for (&other, group) in &by_deletion[key] {
                if Some(other) != initial {
                    // Groups are in index order: skip those up to `i`.
                    let start = group.partition_point(|&j| j <= i);
                    partners.extend_from_slice(&group[start..]);
                }
            }
        }
        partners.sort_unstable();
        partners.dedup();
        for &j in &partners {
            scan.consider(&people[i], &people[j])?;
        }
    }
    Some(scan.finish())
}

/// `word` with every choice of up to `max` letters deleted (including
/// `word` itself). Two words within `max` edits (insertions, deletions,
/// substitutions or adjacent swaps) share at least one such form.
fn deletion_forms(word: &[char], max: usize) -> BTreeSet<String> {
    let mut forms = BTreeSet::from([word.iter().collect::<String>()]);
    let mut frontier = vec![word.to_vec()];
    for _ in 0..max {
        let mut next = Vec::new();
        for w in &frontier {
            for k in 0..w.len() {
                let mut v = w.clone();
                v.remove(k);
                if forms.insert(v.iter().collect()) {
                    next.push(v);
                }
            }
        }
        frontier = next;
    }
    forms
}

/// Bounded collection of candidates during [`scan_duplicates`].
struct Scan<'a> {
    doc: &'a TreeDocument,
    limit: usize,
    exclude: Option<&'a BTreeSet<(PersonId, PersonId)>>,
    cancel: Option<&'a AtomicBool>,
    /// Comparisons left until the next cancellation check.
    until_check: u32,
    /// Ancestors and descendants of the person currently compared with
    /// the others (the outer loop's person), computed when first needed.
    /// Only one person's relatives are kept, so memory stays linear in the
    /// tree size, and each is computed once per outer person since the
    /// scan compares one person with all their partners in a row.
    relatives: Option<(PersonId, BTreeSet<PersonId>)>,
    /// Parents and children of everyone, indexed once when first needed
    /// so walks need no per-step allocation.
    family: Option<Family>,
    out: Vec<DuplicateCandidate>,
    total: usize,
}

impl Scan<'_> {
    /// Compares `outer` (the person of the outer loop) with `other`;
    /// `None` once the scan was cancelled.
    fn consider(&mut self, outer: &Features, other: &Features) -> Option<()> {
        let (x, y) = (outer, other);
        self.until_check -= 1;
        if self.until_check == 0 {
            self.until_check = CANCEL_CHECK_INTERVAL;
            if self.cancel.is_some_and(|c| c.load(AtomicOrdering::Relaxed)) {
                return None;
            }
        }
        // Reasons name the lower id first, whatever block found the pair.
        let (x, y) = if x.id < y.id { (x, y) } else { (y, x) };
        let pair = (x.id, y.id);
        if self.exclude.is_some_and(|e| e.contains(&pair)) {
            return Some(());
        }
        let Some(c) = compare(x, y) else {
            return Some(());
        };
        // Someone's partner, ancestor or descendant is someone else.
        if self.doc.are_partners(c.a, c.b) || self.related(outer.id, other.id) {
            return Some(());
        }
        self.total += 1;
        self.out.push(c);
        // Keep memory bounded: drop all but the best `limit` now and then.
        if self.out.len() >= self.limit.max(16).saturating_mul(2) {
            self.trim();
        }
        Some(())
    }

    /// Whether `other` is an ancestor or descendant of `outer`.
    fn related(&mut self, outer: PersonId, other: PersonId) -> bool {
        if !matches!(&self.relatives, Some((id, _)) if *id == outer) {
            let doc = self.doc;
            let family = self.family.get_or_insert_with(|| Family::of(doc));
            let mut r = family.reachable(outer, &family.parents);
            r.extend(family.reachable(outer, &family.children));
            self.relatives = Some((outer, r));
        }
        self.relatives
            .as_ref()
            .is_some_and(|(_, r)| r.contains(&other))
    }

    fn trim(&mut self) {
        self.out.sort_by(rank);
        self.out.truncate(self.limit);
    }

    fn finish(mut self) -> DuplicateScan {
        self.trim();
        DuplicateScan {
            candidates: self.out,
            total: self.total,
        }
    }
}

/// Parent and child lists of every person, for walking the tree in time
/// proportional to the people reached.
struct Family {
    parents: HashMap<PersonId, Vec<PersonId>>,
    children: HashMap<PersonId, Vec<PersonId>>,
}

impl Family {
    fn of(doc: &TreeDocument) -> Family {
        let mut f = Family {
            parents: HashMap::new(),
            children: HashMap::new(),
        };
        for (parent, child) in doc.parent_child_links() {
            f.parents.entry(child).or_default().push(parent);
            f.children.entry(parent).or_default().push(child);
        }
        f
    }

    /// Everyone reachable from `id` (excluding `id`) through `links`.
    fn reachable(
        &self,
        id: PersonId,
        links: &HashMap<PersonId, Vec<PersonId>>,
    ) -> BTreeSet<PersonId> {
        let mut seen = BTreeSet::new();
        let mut stack = vec![id];
        while let Some(cur) = stack.pop() {
            for &next in links.get(&cur).into_iter().flatten() {
                if next != id && seen.insert(next) {
                    stack.push(next);
                }
            }
        }
        seen
    }
}

/// Most likely first, then by person ids.
fn rank(p: &DuplicateCandidate, q: &DuplicateCandidate) -> Ordering {
    q.confidence
        .cmp(&p.confidence)
        .then(q.score.cmp(&p.score))
        .then(p.a.cmp(&q.a))
        .then(p.b.cmp(&q.b))
}

/// The comparable facts of one person, normalised once.
struct Features {
    id: PersonId,
    /// Given-name words, folded (lower case, no accents or punctuation).
    given: Vec<String>,
    /// Given names as written, for reasons.
    given_text: String,
    /// Full surname (with particles), folded, without spaces.
    surname: String,
    surname_text: String,
    suffix: String,
    sex: Sex,
    birth: DateFact,
    death: DateFact,
    birth_place: PlaceFact,
    death_place: PlaceFact,
}

impl Features {
    /// First letter of the first given name.
    fn initial(&self) -> Option<char> {
        self.given.first().and_then(|w| w.chars().next())
    }

    fn of(p: &Person) -> Option<Features> {
        if p.data.name.trim().is_empty() && p.data.name_parts.is_empty() {
            return None;
        }
        let parts = p.data.structured_name().normalized();
        let given: Vec<String> = words(&parts.given);
        let surname_text = parts.full_surname();
        let surname: String = words(&surname_text).concat();
        if given.is_empty() && surname.is_empty() {
            return None;
        }
        Some(Features {
            id: p.id,
            given,
            given_text: parts.given.clone(),
            surname,
            surname_text,
            suffix: words(&parts.suffix).concat(),
            sex: p.data.sex,
            birth: DateFact::of(&p.data.birth),
            death: DateFact::of(&p.data.death),
            birth_place: PlaceFact::of(&p.data.birth_place),
            death_place: PlaceFact::of(&p.data.death_place),
        })
    }
}

/// A date in standard form, the range of years it mentions and, for a
/// plain date without qualifiers, its `(day, month, year)`.
struct DateFact {
    text: String,
    years: Option<(u32, u32)>,
    exact: Option<(Option<u32>, Option<u32>, u32)>,
}

impl DateFact {
    fn of(raw: &str) -> DateFact {
        let text = normalize_date(raw).trim().to_owned();
        let mut years: Option<(u32, u32)> = None;
        for run in text.split(|c: char| !c.is_ascii_digit()) {
            // Days and two-digit dual-year tails ("1750/51") are not years.
            if !(3..=4).contains(&run.len()) {
                continue;
            }
            let Ok(y) = run.parse::<u32>() else { continue };
            if y == 0 {
                continue;
            }
            years = Some(match years {
                None => (y, y),
                Some((lo, hi)) => (lo.min(y), hi.max(y)),
            });
        }
        let exact = exact_date(&text);
        DateFact { text, years, exact }
    }
}

/// `(day, month, year)` of a plain date in standard form: "15 Feb 1944",
/// "Feb 1944" or "1944"; `None` for qualified, ranged or free-form dates.
fn exact_date(text: &str) -> Option<(Option<u32>, Option<u32>, u32)> {
    let month = |w: &str| {
        MONTHS
            .iter()
            .position(|m| m.eq_ignore_ascii_case(w))
            .map(|i| i as u32 + 1)
    };
    let year = |w: &str| {
        (w.len() <= 4 && w.chars().all(|c| c.is_ascii_digit()))
            .then(|| w.parse::<u32>().ok())
            .flatten()
            .filter(|&y| y > 0)
    };
    let words: Vec<&str> = text.split_whitespace().collect();
    match words[..] {
        [y] => Some((None, None, year(y)?)),
        [m, y] => Some((None, Some(month(m)?), year(y)?)),
        [d, m, y] => {
            let day = d.parse::<u32>().ok().filter(|d| (1..=31).contains(d))?;
            Some((Some(day), Some(month(m)?), year(y)?))
        }
        _ => None,
    }
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// A place in normalised form, plus a case-folded key and its first
/// (most specific) segment.
struct PlaceFact {
    text: String,
    key: String,
    locality: String,
    /// Every folded segment, most specific first.
    segments: Vec<String>,
}

impl PlaceFact {
    fn of(raw: &str) -> PlaceFact {
        let text = normalize_place(raw);
        let key = fold(&text);
        let segments: Vec<String> = key
            .split(',')
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
        let locality = segments.first().cloned().unwrap_or_default();
        PlaceFact {
            text,
            key,
            locality,
            segments,
        }
    }
}

/// Scores one pair, or `None` when it is clearly not a duplicate.
fn compare(x: &Features, y: &Features) -> Option<DuplicateCandidate> {
    if !x.suffix.is_empty() && !y.suffix.is_empty() && x.suffix != y.suffix {
        return None;
    }
    let mut score = 0;
    let mut conflict = false;
    let mut reasons = Vec::new();

    // Conflicting surnames reject most pairs of a large tree: check them
    // before the given names so those pairs cost no string formatting.
    let surname = compare_surname(x, y)?;
    let (s, reason) = compare_given(x, y)?;
    // A typo or an initial alone is too weak: such pairs also need an
    // agreeing date or place.
    let mut exact_name = s >= 40;
    score += s;
    reasons.push(reason);
    if let Some((s, reason)) = surname {
        exact_name &= s >= 40;
        score += s;
        reasons.push(reason);
    }
    let mut support = false;

    if x.sex.is_known() && y.sex.is_known() && x.sex != y.sex {
        conflict = true;
        score += SEX_CONFLICT_PENALTY;
        reasons.push(format!("Different sex ({} / {})", x.sex, y.sex));
    }

    for (label, dx, dy, weights) in [
        ("birth", &x.birth, &y.birth, (30, 20)),
        ("death", &x.death, &y.death, (25, 15)),
    ] {
        if let Some((s, reason)) = compare_dates(label, dx, dy, weights) {
            conflict |= s < 0;
            support |= s > 0;
            score += s;
            reasons.push(reason);
        }
    }
    for (label, px, py) in [
        ("birth", &x.birth_place, &y.birth_place),
        ("death", &x.death_place, &y.death_place),
    ] {
        if let Some((s, reason)) = compare_places(label, px, py) {
            conflict |= s < 0;
            support |= s > 0;
            score += s;
            reasons.push(reason);
        }
    }

    if score < MIN_SCORE || !(exact_name || support) {
        return None;
    }
    let confidence = if score >= HIGH_SCORE && !conflict {
        Confidence::High
    } else {
        Confidence::Medium
    };
    let (a, b) = if x.id < y.id {
        (x.id, y.id)
    } else {
        (y.id, x.id)
    };
    Some(DuplicateCandidate {
        a,
        b,
        score,
        confidence,
        reasons,
    })
}

fn compare_given(x: &Features, y: &Features) -> Option<(i32, String)> {
    let (fx, fy) = (x.given.first()?, y.given.first()?);
    if x.given == y.given {
        return Some((45, format!("Same given name ({})", x.given_text)));
    }
    if fx == fy {
        return Some((40, format!("Same first given name ({fx})")));
    }
    if similar(fx, fy) {
        return Some((
            30,
            format!("Similar given names ({} / {})", x.given_text, y.given_text),
        ));
    }
    let initial = |short: &str, long: &str| {
        short.chars().count() == 1 && long.chars().next() == short.chars().next()
    };
    if initial(fx, fy) || initial(fy, fx) {
        return Some((
            15,
            format!(
                "Given name initial matches ({} / {})",
                x.given_text, y.given_text
            ),
        ));
    }
    None
}

/// `None` when the surnames differ; `Some(None)` when one is unknown.
fn compare_surname(x: &Features, y: &Features) -> Option<Option<(i32, String)>> {
    if x.surname.is_empty() || y.surname.is_empty() {
        return Some(None);
    }
    if x.surname == y.surname {
        return Some(Some((40, format!("Same surname ({})", x.surname_text))));
    }
    if similar(&x.surname, &y.surname) {
        return Some(Some((
            28,
            format!("Similar surnames ({} / {})", x.surname_text, y.surname_text),
        )));
    }
    None
}

/// Points for two dates of one kind: `(same date, same year)` weights for
/// agreement, a penalty for differing years, `None` when either is unknown.
fn compare_dates(
    label: &str,
    x: &DateFact,
    y: &DateFact,
    (same_date, same_year): (i32, i32),
) -> Option<(i32, String)> {
    let (rx, ry) = (x.years?, y.years?);
    let cap = capitalize(label);
    if x.text.eq_ignore_ascii_case(&y.text) {
        return Some((same_date, format!("Same {label} date ({})", x.text)));
    }
    // Two plain dates in the same year whose months or days disagree are
    // different dates, not a matching year.
    if let (Some((dx, mx, yx)), Some((dy, my, yy))) = (x.exact, y.exact) {
        let differ =
            |a: Option<u32>, b: Option<u32>| matches!((a, b), (Some(a), Some(b)) if a != b);
        if yx == yy && (differ(mx, my) || differ(dx, dy)) {
            return Some((-20, format!("{cap} dates differ ({} / {})", x.text, y.text)));
        }
    }
    // Gap between the two year ranges; 0 when they overlap.
    let gap = if rx.1 < ry.0 {
        ry.0 - rx.1
    } else {
        rx.0.saturating_sub(ry.1)
    };
    let both = format!("{} / {}", x.text, y.text);
    Some(match gap {
        0 => (same_year, format!("{cap} years match ({both})")),
        g if g <= CLOSE_YEARS => (same_year / 2, format!("{cap} years close ({both})")),
        g if g < CONFLICT_YEARS => (-15, format!("{cap} years differ by {g} ({both})")),
        g => (-60, format!("{cap} years conflict by {g} ({both})")),
    })
}

/// Points for two places of one kind: agreement, consistency (one inside
/// the other) or a penalty for different places; `None` when either is
/// unknown.
fn compare_places(label: &str, x: &PlaceFact, y: &PlaceFact) -> Option<(i32, String)> {
    if x.key.is_empty() || y.key.is_empty() {
        return None;
    }
    if x.key == y.key {
        return Some((15, format!("Same {label} place ({})", x.text)));
    }
    // One place inside the other ("Leeds" / "Headingley, Leeds",
    // "England" / "Leeds, England") is consistent; anything else names
    // different places.
    if y.segments.contains(&x.locality) || x.segments.contains(&y.locality) {
        return Some((
            8,
            format!("Similar {label} places ({} / {})", x.text, y.text),
        ));
    }
    Some((
        -15,
        format!(
            "{} places differ ({} / {})",
            capitalize(label),
            x.text,
            y.text
        ),
    ))
}

/// Whether two folded words differ by a small typo: at most
/// [`fuzzy::max_typos`] edits for the shorter word ("smith" / "smyth",
/// "jonathan" / "jonathon"; one added letter for three-letter words), with the first letter right unless both are
/// at least [`fuzzy::FIRST_LETTER_TYPO_LEN`] letters long.
fn similar(a: &str, b: &str) -> bool {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let shorter = a.len().min(b.len());
    // Three-letter names allow one added letter ("jon" / "john").
    let budget = match shorter {
        3 if a.len() != b.len() => 1,
        n => fuzzy::max_typos(n),
    };
    if budget == 0 || (shorter < fuzzy::FIRST_LETTER_TYPO_LEN && a.first() != b.first()) {
        return false;
    }
    fuzzy::distance_within(&a, &b, budget).is_some()
}

/// Folded words of a name piece: lower case, accents removed, anything
/// but letters and digits dropped ("O'Brien" → "obrien"); hyphens and
/// whitespace separate words.
fn words(s: &str) -> Vec<String> {
    s.split(|c: char| c.is_whitespace() || c == '-')
        .map(|w| fold(w).chars().filter(|c| c.is_alphanumeric()).collect())
        .filter(|w: &String| !w.is_empty())
        .collect()
}

/// Lower case with common Latin accents removed.
fn fold(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => 'a',
            'ç' | 'ć' | 'č' => 'c',
            'ď' | 'đ' => 'd',
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ė' | 'ę' | 'ě' => 'e',
            'ì' | 'í' | 'î' | 'ï' | 'ī' | 'į' => 'i',
            'ł' | 'ľ' | 'ĺ' => 'l',
            'ñ' | 'ń' | 'ň' => 'n',
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ő' => 'o',
            'ŕ' | 'ř' => 'r',
            'ś' | 'š' | 'ş' => 's',
            'ť' | 'ţ' => 't',
            'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ů' | 'ű' => 'u',
            'ý' | 'ÿ' => 'y',
            'ź' | 'ż' | 'ž' => 'z',
            c => c,
        })
        .collect()
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::PersonData;

    fn person(name: &str, birth: &str, death: &str) -> PersonData {
        PersonData {
            birth: birth.into(),
            death: death.into(),
            ..PersonData::named(name)
        }
    }

    fn doc(people: &[PersonData]) -> (TreeDocument, Vec<PersonId>) {
        let mut d = TreeDocument::new();
        let ids = people
            .iter()
            .map(|p| d.add_person(p.clone()).unwrap())
            .collect();
        (d, ids)
    }

    #[test]
    fn identical_names_and_dates_are_high_confidence() {
        let (d, ids) = doc(&[
            person("John Smith", "1900", "1970"),
            person("John Smith", "1900", "1970"),
        ]);
        let c = find_duplicate_candidates(&d);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].pair(), (ids[0], ids[1]));
        assert_eq!(c[0].confidence, Confidence::High);
        assert!(c[0].reasons.iter().any(|r| r == "Same given name (John)"));
        assert!(c[0].reasons.iter().any(|r| r == "Same surname (Smith)"));
        assert!(c[0].reasons.iter().any(|r| r == "Same birth date (1900)"));
        assert!(c[0].reasons.iter().any(|r| r == "Same death date (1970)"));
    }

    #[test]
    fn name_only_match_is_medium_confidence() {
        let (d, _) = doc(&[person("Mary Jones", "", ""), person("Mary Jones", "", "")]);
        let c = find_duplicate_candidates(&d);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].confidence, Confidence::Medium);
    }

    #[test]
    fn conflicting_birth_years_are_penalised() {
        let (d, _) = doc(&[
            person("John Smith", "1900", ""),
            person("John Smith", "1950", ""),
        ]);
        assert!(find_duplicate_candidates(&d).is_empty());

        // A small difference lowers the score but still reports the pair.
        let (d, _) = doc(&[
            person("John Smith", "1900", ""),
            person("John Smith", "1904", ""),
        ]);
        let c = find_duplicate_candidates(&d);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].confidence, Confidence::Medium);
        assert!(c[0]
            .reasons
            .iter()
            .any(|r| r.starts_with("Birth years differ by 4")));
    }

    fn sexed(name: &str, birth: &str, death: &str, sex: Sex) -> PersonData {
        PersonData {
            sex,
            ..person(name, birth, death)
        }
    }

    #[test]
    fn conflicting_sex_is_penalised_and_unknown_is_neutral() {
        let base = |a: Sex, b: Sex| {
            let (d, _) = doc(&[
                sexed("John Smith", "1900", "1970", a),
                sexed("John Smith", "1900", "1970", b),
            ]);
            find_duplicate_candidates(&d)
        };
        let neutral = base(Sex::Unspecified, Sex::Unspecified);
        assert_eq!(neutral.len(), 1);
        assert_eq!(neutral[0].confidence, Confidence::High);

        // Unspecified / Unknown against anything, and agreeing sexes, change
        // nothing.
        for (a, b) in [
            (Sex::Unspecified, Sex::Male),
            (Sex::Unknown, Sex::Female),
            (Sex::Unknown, Sex::Other),
            (Sex::Unknown, Sex::Unknown),
            (Sex::Male, Sex::Male),
            (Sex::Other, Sex::Other),
        ] {
            assert_eq!(base(a, b), neutral, "{a:?} / {b:?}");
        }

        // Different known sexes lower the score and cap the confidence.
        for (a, b) in [
            (Sex::Female, Sex::Male),
            (Sex::Other, Sex::Male),
            (Sex::Female, Sex::Other),
        ] {
            let c = base(a, b);
            assert_eq!(c.len(), 1, "{a:?} / {b:?}");
            assert_eq!(c[0].confidence, Confidence::Medium);
            assert_eq!(c[0].score, neutral[0].score + SEX_CONFLICT_PENALTY);
            assert!(c[0].reasons.contains(&format!("Different sex ({a} / {b})")));
        }

        // Without other evidence, a sex conflict drops a name-only match.
        let (d, _) = doc(&[
            sexed("Mary Jones", "", "", Sex::Female),
            sexed("Mary Jones", "", "", Sex::Male),
        ]);
        assert!(find_duplicate_candidates(&d).is_empty());
        let (d, _) = doc(&[
            sexed("Mary Jones", "", "", Sex::Female),
            sexed("Mary Jones", "", "", Sex::Unknown),
        ]);
        assert_eq!(find_duplicate_candidates(&d).len(), 1);
    }

    #[test]
    fn dates_are_compared_in_normal_form() {
        let (d, _) = doc(&[
            person("Anna Berg", "15 february 1944", ""),
            person("Anna Berg", "15 Feb 1944", ""),
        ]);
        let c = find_duplicate_candidates(&d);
        assert_eq!(c[0].confidence, Confidence::High);
        assert!(c[0]
            .reasons
            .iter()
            .any(|r| r == "Same birth date (15 Feb 1944)"));

        let (d, _) = doc(&[
            person("Anna Berg", "Abt 1944", ""),
            person("Anna Berg", "3 Mar 1944", ""),
        ]);
        let c = find_duplicate_candidates(&d);
        assert!(c[0]
            .reasons
            .iter()
            .any(|r| r.starts_with("Birth years match")));
    }

    #[test]
    fn typos_initials_accents_and_structure_are_tolerated() {
        let (d, _) = doc(&[
            person("Jonathan Smith", "1900", ""),
            person("Jonathon Smyth", "1900", ""),
        ]);
        let c = find_duplicate_candidates(&d);
        assert_eq!(c.len(), 1);
        assert!(c[0].reasons.iter().any(|r| r.starts_with("Similar given")));
        assert!(c[0]
            .reasons
            .iter()
            .any(|r| r.starts_with("Similar surnames")));

        let (d, _) = doc(&[
            person("J. Smith", "1900", ""),
            person("John Smith", "1900", ""),
        ]);
        let c = find_duplicate_candidates(&d);
        assert_eq!(c.len(), 1);
        assert!(c[0].reasons[0].starts_with("Given name initial matches"));

        // Without a supporting date, a typo or initial is not enough.
        let (d, _) = doc(&[person("Mary Jones", "", ""), person("Mark Jones", "", "")]);
        assert!(find_duplicate_candidates(&d).is_empty());
        let (d, _) = doc(&[person("J. Smith", "", ""), person("John Smith", "", "")]);
        assert!(find_duplicate_candidates(&d).is_empty());

        let (d, _) = doc(&[
            person("José Müller", "", ""),
            person("Muller, Jose", "", ""),
        ]);
        assert_eq!(find_duplicate_candidates(&d).len(), 1);
    }

    #[test]
    fn different_people_are_not_flagged() {
        let (d, _) = doc(&[
            person("John Smith", "1900", ""),
            person("Peter Smith", "1900", ""),
            person("John Brown", "1900", ""),
            person("John Smith Jr.", "", ""),
            person("John Smith Sr.", "", ""),
        ]);
        let c = find_duplicate_candidates(&d);
        // Only "John Smith" pairs with each suffixed John Smith.
        assert!(c
            .iter()
            .all(|c| c.a == PersonId(1) && [PersonId(4), PersonId(5)].contains(&c.b)));
        assert!(!c.iter().any(|c| c.pair() == (PersonId(4), PersonId(5))));
    }

    #[test]
    fn blank_names_self_pairs_and_relatives_are_skipped() {
        let mut d = TreeDocument::new();
        d.add_person(PersonData::named("")).unwrap();
        d.add_person(PersonData::named("   ")).unwrap();
        let dad = d.add_person(person("John Smith", "", "")).unwrap();
        d.add_child(dad, person("John Smith", "", "")).unwrap();
        assert!(find_duplicate_candidates(&d).is_empty(), "parent and child");

        let mut d = TreeDocument::new();
        let a = d.add_person(person("Sam Lee", "", "")).unwrap();
        d.add_partner(a, person("Sam Lee", "", "")).unwrap();
        assert!(find_duplicate_candidates(&d).is_empty(), "partners");

        let (d, _) = doc(&[person("Solo Person", "1900", "")]);
        assert!(find_duplicate_candidates(&d).is_empty());
    }

    #[test]
    fn places_add_evidence() {
        let mut a = person("Mary Jones", "", "");
        a.birth_place = "york,  england".into();
        let mut b = a.clone();
        b.birth_place = "York, England".into();
        let (d, _) = doc(&[a, b]);
        let c = find_duplicate_candidates(&d);
        assert!(c[0]
            .reasons
            .iter()
            .any(|r| r == "Same birth place (York, England)"));
        assert_eq!(c[0].score, 45 + 40 + 15);
    }

    #[test]
    fn results_are_unique_and_sorted() {
        let (d, ids) = doc(&[
            person("Mary Jones", "", ""),
            person("John Smith", "1900", "1970"),
            person("Mary Jones", "", ""),
            person("John Smith", "1900", "1970"),
            person("Mary Jones", "", ""),
        ]);
        let c = find_duplicate_candidates(&d);
        let pairs: Vec<_> = c.iter().map(DuplicateCandidate::pair).collect();
        assert_eq!(
            pairs,
            [
                (ids[1], ids[3]),
                (ids[0], ids[2]),
                (ids[0], ids[4]),
                (ids[2], ids[4]),
            ]
        );
        assert!(c.iter().all(|c| c.a < c.b));
        assert_eq!(find_duplicate_candidates(&d), c, "deterministic");
    }

    #[test]
    fn detection_does_not_modify_the_tree() {
        let (d, _) = doc(&[person("Ann Lee", "", ""), person("Ann Lee", "", "")]);
        let before = d.clone();
        let _ = find_duplicate_candidates(&d);
        assert_eq!(d, before);
    }

    #[test]
    fn different_dates_in_the_same_year_count_against_a_pair() {
        for (x, y) in [
            ("15 Feb 1944", "3 Mar 1944"),
            ("15 Feb 1944", "16 Feb 1944"),
        ] {
            let (d, _) = doc(&[person("Anna Berg", x, ""), person("Anna Berg", y, "")]);
            let c = find_duplicate_candidates(&d);
            assert_eq!(c.len(), 1, "{x} / {y}");
            assert_eq!(c[0].confidence, Confidence::Medium);
            assert_eq!(c[0].score, 45 + 40 - 20);
            assert!(c[0]
                .reasons
                .iter()
                .any(|r| r == &format!("Birth dates differ ({x} / {y})")));
        }
        // A less precise date in the same year still agrees.
        let (d, _) = doc(&[
            person("Anna Berg", "Feb 1944", ""),
            person("Anna Berg", "15 Feb 1944", ""),
        ]);
        let c = find_duplicate_candidates(&d);
        assert!(c[0]
            .reasons
            .iter()
            .any(|r| r.starts_with("Birth years match")));
        // Different dates don't count as support for a typo'd name.
        let (d, _) = doc(&[
            person("Jonathan Smith", "15 Feb 1944", ""),
            person("Jonathon Smith", "3 Mar 1944", ""),
        ]);
        assert!(find_duplicate_candidates(&d).is_empty());
    }

    #[test]
    fn different_places_count_against_a_pair() {
        let mut a = person("Mary Jones", "1900", "");
        a.birth_place = "York, England".into();
        let mut b = a.clone();
        b.birth_place = "London, England".into();
        let (d, _) = doc(&[a.clone(), b]);
        let c = find_duplicate_candidates(&d);
        assert_eq!(c[0].score, 45 + 40 + 30 - 15);
        assert_eq!(
            c[0].confidence,
            Confidence::Medium,
            "conflict caps confidence"
        );
        assert!(c[0]
            .reasons
            .iter()
            .any(|r| r == "Birth places differ (York, England / London, England)"));

        // A place inside the other is consistent.
        for other in ["England", "Acomb, York, England"] {
            let mut b = a.clone();
            b.birth_place = other.into();
            let (d, _) = doc(&[a.clone(), b]);
            let c = find_duplicate_candidates(&d);
            assert!(
                c[0].reasons
                    .iter()
                    .any(|r| r.starts_with("Similar birth places")),
                "{other}"
            );
            assert_eq!(c[0].confidence, Confidence::High);
        }
    }

    #[test]
    fn scan_is_bounded_and_reports_truncation() {
        let people: Vec<PersonData> = (0..30).map(|_| person("Ann Lee", "", "")).collect();
        let (d, _) = doc(&people);
        let scan = scan_duplicates(&d, 10);
        assert_eq!(scan.total, 30 * 29 / 2);
        assert_eq!(scan.candidates.len(), 10);
        assert!(scan.truncated());
        // The kept candidates are the first ones of the full ranking.
        let full = scan_duplicates(&d, usize::MAX);
        assert!(!full.truncated());
        assert_eq!(&full.candidates[..10], &scan.candidates[..]);
        assert_eq!(find_duplicate_candidates(&d).len(), DEFAULT_CANDIDATE_LIMIT);
    }

    #[test]
    fn first_letter_typo_in_a_long_given_name_crosses_blocks() {
        let (d, _) = doc(&[
            person("Katherine Smith", "1900", ""),
            person("Catherine Smith", "1900", ""),
        ]);
        let c = find_duplicate_candidates(&d);
        assert_eq!(c.len(), 1);
        assert!(c[0].reasons[0].starts_with("Similar given names"));
    }

    #[test]
    fn first_letter_typo_with_a_fuzzy_or_missing_surname_is_found() {
        for other in ["Catherine Smyth", "Catherine"] {
            let (d, _) = doc(&[
                person("Katherine Smith", "15 Feb 1900", ""),
                person(other, "15 Feb 1900", ""),
            ]);
            let c = find_duplicate_candidates(&d);
            assert_eq!(c.len(), 1, "{other}");
        }
    }

    #[test]
    fn deletion_forms_cover_close_words() {
        let f = |w: &str| deletion_forms(&w.chars().collect::<Vec<_>>(), 2);
        for (a, b) in [
            ("katherine", "catherine"),
            ("jonathan", "jonathon"),
            ("elisabeth", "lisbeth"),
            ("marianne", "amrianne"),
        ] {
            assert!(!f(a).is_disjoint(&f(b)), "{a} / {b}");
        }
        assert_eq!(f("abc").len(), 1 + 3 + 3);
    }

    /// Every pair `compare` accepts, by brute force.
    fn exhaustive(d: &TreeDocument) -> Vec<DuplicateCandidate> {
        let people: Vec<Features> = d.people().filter_map(Features::of).collect();
        let mut out = Vec::new();
        for (i, x) in people.iter().enumerate() {
            for y in &people[i + 1..] {
                if let Some(c) = compare(x, y) {
                    if !d.are_partners(c.a, c.b)
                        && !d.is_ancestor(c.a, c.b)
                        && !d.is_ancestor(c.b, c.a)
                    {
                        out.push(c);
                    }
                }
            }
        }
        out.sort_by(rank);
        out
    }

    #[test]
    fn blocking_finds_exactly_the_pairs_an_exhaustive_scan_does() {
        let given = [
            "Katherine",
            "Catherine",
            "Kathryn",
            "Jonathan",
            "Jonathon",
            "Johnathan",
            "John",
            "Jon",
            "J.",
            "Mary",
            "Marie",
            "Ann",
            "Anne",
            "Elisabeth",
            "Elizabeth",
            "Lisbeth",
            "Christopher",
            "Kristopher",
            "Aleksander",
            "Alexander",
        ];
        let surnames = ["Smith", "Smyth", "", "Schmidt", "Lee", "Leigh", "Jr."];
        let births = ["", "1900", "1901", "15 Feb 1900", "3 Mar 1900", "1950"];
        let mut d = TreeDocument::new();
        let mut n = 0usize;
        for g in given {
            for s in surnames {
                // Not every combination, to keep the brute force quick.
                let b = births[n % births.len()];
                n += 1;
                d.add_person(person(&format!("{g} {s}"), b, "")).unwrap();
                d.add_person(person(&format!("{g} {s}"), births[(n * 7) % 6], ""))
                    .unwrap();
            }
        }
        // Some relatives too: they must be skipped the same way.
        let ids: Vec<PersonId> = d.person_ids().collect();
        d.add_child(ids[0], person("Katherine Smith", "1930", ""))
            .unwrap();
        d.link_partners(ids[2], ids[40]).unwrap();

        let fast = scan_duplicates(&d, usize::MAX);
        let slow = exhaustive(&d);
        assert!(slow.len() > 50, "the sample has many matches");
        let label = |c: &DuplicateCandidate| {
            let name = |id| d.person(id).map(|p| p.data.name.clone()).unwrap();
            format!("{} / {}", name(c.a), name(c.b))
        };
        let missing: Vec<String> = slow
            .iter()
            .filter(|c| !fast.candidates.contains(c))
            .map(label)
            .collect();
        let extra: Vec<String> = fast
            .candidates
            .iter()
            .filter(|c| !slow.contains(c))
            .map(label)
            .collect();
        assert!(
            missing.is_empty() && extra.is_empty(),
            "missing {missing:?}, extra {extra:?}"
        );
        assert_eq!(fast.candidates, slow, "same order");
        assert_eq!(fast.total, slow.len());
    }

    #[test]
    fn excluded_pairs_make_room_for_the_next_ones() {
        let people: Vec<PersonData> = (0..6).map(|_| person("Ann Lee", "", "")).collect();
        let (d, ids) = doc(&people);
        let top = scan_duplicates(&d, 2);
        let exclude: BTreeSet<_> = top
            .candidates
            .iter()
            .map(DuplicateCandidate::pair)
            .collect();
        let options = ScanOptions {
            exclude: Some(&exclude),
            ..ScanOptions::new(2)
        };
        let next = scan_duplicates_with(&d, &options).unwrap();
        assert_eq!(next.total, top.total - 2);
        assert_eq!(next.candidates.len(), 2);
        assert!(next.candidates.iter().all(|c| !exclude.contains(&c.pair())));
        assert_eq!(next.candidates[0].pair(), (ids[0], ids[3]));
    }

    #[test]
    fn cancelled_scan_returns_none() {
        let people: Vec<PersonData> = (0..100).map(|_| person("Ann Lee", "", "")).collect();
        let (d, _) = doc(&people);
        let cancel = AtomicBool::new(true);
        let options = ScanOptions {
            cancel: Some(&cancel),
            ..ScanOptions::new(10)
        };
        assert_eq!(scan_duplicates_with(&d, &options), None);
        // Also before any comparison: a tree of people without matches.
        let (few, _) = doc(&[person("Ann Lee", "", "")]);
        assert_eq!(scan_duplicates_with(&few, &options), None);
        cancel.store(false, AtomicOrdering::Relaxed);
        assert!(scan_duplicates_with(&d, &options).is_some());
    }

    #[test]
    fn year_ranges_are_read_from_dates() {
        assert_eq!(DateFact::of("Bet 1880 and 1890").years, Some((1880, 1890)));
        assert_eq!(DateFact::of("15 Feb 1944").years, Some((1944, 1944)));
        assert_eq!(DateFact::of("1750/51").years, Some((1750, 1750)));
        assert_eq!(DateFact::of("unknown").years, None);
        assert_eq!(DateFact::of("").years, None);
        assert_eq!(
            DateFact::of("15 feb 1944").exact,
            Some((Some(15), Some(2), 1944))
        );
        assert_eq!(DateFact::of("Feb 1944").exact, Some((None, Some(2), 1944)));
        assert_eq!(DateFact::of("1944").exact, Some((None, None, 1944)));
        assert_eq!(DateFact::of("Abt 1944").exact, None);
        assert_eq!(DateFact::of("Bet 1880 and 1890").exact, None);
    }
}
