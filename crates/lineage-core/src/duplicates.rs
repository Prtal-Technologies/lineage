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
//! * clearly conflicting birth or death years outweigh a matching name;
//! * a person is never paired with themselves, a partner, an ancestor or a
//!   descendant, and every pair is reported once.

use crate::dates::normalize_date;
use crate::fuzzy;
use crate::model::{Person, PersonId, TreeDocument};
use crate::places::normalize_place;

/// Score a pair needs to be reported at all.
const MIN_SCORE: i32 = 60;
/// Score from which a pair without conflicting facts is [`Confidence::High`].
const HIGH_SCORE: i32 = 95;

/// Year gap (between year ranges) still counted as "close".
const CLOSE_YEARS: u32 = 2;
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
    /// the order name, birth, death.
    pub reasons: Vec<String>,
}

impl DuplicateCandidate {
    /// The pair as `(a, b)` with `a < b`, e.g. to remember dismissed pairs.
    pub fn pair(&self) -> (PersonId, PersonId) {
        (self.a, self.b)
    }
}

/// Finds pairs of people in `doc` that may be duplicates.
///
/// Unnamed people are skipped. The result is sorted by confidence and
/// score (most likely first), then by the two person ids, so it is
/// deterministic for a given tree. The tree is not modified.
pub fn find_duplicate_candidates(doc: &TreeDocument) -> Vec<DuplicateCandidate> {
    let people: Vec<Features> = doc.people().filter_map(Features::of).collect();
    let mut out = Vec::new();
    for (i, x) in people.iter().enumerate() {
        for y in &people[i + 1..] {
            let Some(c) = compare(x, y) else {
                continue;
            };
            // Someone's partner, ancestor or descendant is someone else.
            if doc.are_partners(c.a, c.b) || doc.is_ancestor(c.a, c.b) || doc.is_ancestor(c.b, c.a)
            {
                continue;
            }
            out.push(c);
        }
    }
    out.sort_by(|p, q| {
        q.confidence
            .cmp(&p.confidence)
            .then(q.score.cmp(&p.score))
            .then(p.a.cmp(&q.a))
            .then(p.b.cmp(&q.b))
    });
    out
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
    birth: DateFact,
    death: DateFact,
    birth_place: PlaceFact,
    death_place: PlaceFact,
}

impl Features {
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
            birth: DateFact::of(&p.data.birth),
            death: DateFact::of(&p.data.death),
            birth_place: PlaceFact::of(&p.data.birth_place),
            death_place: PlaceFact::of(&p.data.death_place),
        })
    }
}

/// A date in standard form and the range of years it mentions.
struct DateFact {
    text: String,
    years: Option<(u32, u32)>,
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
        DateFact { text, years }
    }
}

/// A place in normalised form, plus a case-folded key and its first
/// (most specific) segment.
struct PlaceFact {
    text: String,
    key: String,
    locality: String,
}

impl PlaceFact {
    fn of(raw: &str) -> PlaceFact {
        let text = normalize_place(raw);
        let key = fold(&text);
        let locality = key.split(',').next().unwrap_or("").trim().to_owned();
        PlaceFact {
            text,
            key,
            locality,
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

    let (s, reason) = compare_given(x, y)?;
    // A typo or an initial alone is too weak: such pairs also need an
    // agreeing date or place.
    let mut exact_name = s >= 40;
    score += s;
    reasons.push(reason);
    if let Some((s, reason)) = compare_surname(x, y)? {
        exact_name &= s >= 40;
        score += s;
        reasons.push(reason);
    }
    let mut support = false;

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
            support = true;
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

fn compare_places(label: &str, x: &PlaceFact, y: &PlaceFact) -> Option<(i32, String)> {
    if x.key.is_empty() || y.key.is_empty() {
        return None;
    }
    if x.key == y.key {
        return Some((15, format!("Same {label} place ({})", x.text)));
    }
    if !x.locality.is_empty() && x.locality == y.locality {
        return Some((
            8,
            format!("Similar {label} places ({} / {})", x.text, y.text),
        ));
    }
    None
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
    fn year_ranges_are_read_from_dates() {
        assert_eq!(DateFact::of("Bet 1880 and 1890").years, Some((1880, 1890)));
        assert_eq!(DateFact::of("15 Feb 1944").years, Some((1944, 1944)));
        assert_eq!(DateFact::of("1750/51").years, Some((1750, 1750)));
        assert_eq!(DateFact::of("unknown").years, None);
        assert_eq!(DateFact::of("").years, None);
    }
}
