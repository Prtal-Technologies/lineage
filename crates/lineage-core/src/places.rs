//! Place names: conservative normalisation, the distinct places already
//! used in a tree, and offline autocomplete suggestions drawn from those
//! places and an embedded gazetteer of a few thousand places written in
//! full genealogical jurisdictions ("Chicago, Cook County, Illinois,
//! United States").
//!
//! Everything here is pure Rust with no I/O; the gazetteer is compiled in
//! (`gazetteer.txt`), so suggestions work offline and deterministically.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use crate::fuzzy;
use crate::model::TreeDocument;

/// Cleans up a free-text place without changing what it names.
///
/// * whitespace is trimmed around commas and runs of whitespace collapse
///   to one space;
/// * empty comma segments (`"York,, England"`, trailing commas) are dropped;
/// * a segment typed entirely in lower case is title-cased, keeping common
///   particles lower case (`"rio de janeiro"` → `"Rio de Janeiro"`) and
///   upper-casing well-known abbreviations (`"il"`, `"usa"`);
/// * any segment that already contains an upper-case letter is treated as
///   intentionally cased and only has its whitespace cleaned, so names
///   like `"McAllen"`, `"DeKalb"` or `"CHICAGO"` are never rewritten.
///
/// Normalising is idempotent: `normalize_place(&normalize_place(s)) ==
/// normalize_place(s)`.
pub fn normalize_place(raw: &str) -> String {
    let segments: Vec<String> = raw
        .split(',')
        .map(collapse_whitespace)
        .filter(|s| !s.is_empty())
        .collect();
    segments
        .iter()
        .enumerate()
        .map(|(i, s)| normalize_segment(s, i))
        .collect::<Vec<_>>()
        .join(", ")
}

fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Abbreviations upper-cased wherever they form a whole segment.
const ALWAYS_UPPER: &[&str] = &["usa", "uk", "uae", "ussr", "gdr", "frg", "drc", "prc"];

/// US state, territory and Canadian province / territory codes. Several
/// are ordinary words ("in", "or", "me", "de", "la"), so they are only
/// upper-cased as a whole segment after the first one (`"gary, in"`).
const REGION_CODES: &[&str] = &[
    "al", "ak", "az", "ar", "ca", "co", "ct", "de", "dc", "fl", "ga", "hi", "id", "il", "in", "ia",
    "ks", "ky", "la", "me", "md", "ma", "mi", "mn", "ms", "mo", "mt", "ne", "nv", "nh", "nj", "nm",
    "ny", "nc", "nd", "oh", "ok", "or", "pa", "ri", "sc", "sd", "tn", "tx", "ut", "vt", "va", "wa",
    "wv", "wi", "wy", "pr", "ab", "bc", "mb", "nb", "nl", "ns", "nt", "nu", "on", "pe", "qc", "sk",
    "yt", "nsw", "qld", "vic", "tas",
];

/// Words kept lower case inside a title-cased segment (never as its
/// first word): connecting particles of many European place names.
const PARTICLES: &[&str] = &[
    "a", "am", "an", "and", "bei", "da", "das", "de", "dei", "del", "della", "der", "des", "di",
    "do", "dos", "du", "e", "en", "im", "la", "le", "les", "of", "on", "op", "sur", "the", "upon",
    "van", "von", "y", "zu",
];

fn normalize_segment(segment: &str, index: usize) -> String {
    let has_upper = segment.chars().any(char::is_uppercase);
    let has_lower = segment.chars().any(char::is_lowercase);
    if has_upper || !has_lower {
        // Intentional casing (or nothing to case): keep it as typed.
        return segment.to_owned();
    }
    if ALWAYS_UPPER.contains(&segment) || (index > 0 && REGION_CODES.contains(&segment)) {
        return segment.to_uppercase();
    }
    segment
        .split(' ')
        .enumerate()
        .map(|(i, word)| {
            word.split('-')
                .enumerate()
                .map(|(j, part)| {
                    let first = i == 0 && j == 0;
                    if !first && PARTICLES.contains(&part) {
                        part.to_owned()
                    } else {
                        title_word(part)
                    }
                })
                .collect::<Vec<_>>()
                .join("-")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Capitalises one lower-case word: `"louis"` → `"Louis"`, `"o'fallon"`
/// → `"O'Fallon"`, `"mckinney"` → `"McKinney"`, `"ijmuiden"` →
/// `"IJmuiden"`. Letters whose upper case is more than one character
/// (e.g. `ß`) are left alone.
fn title_word(word: &str) -> String {
    let chars: Vec<char> = word.chars().collect();
    let mut out: Vec<char> = chars.clone();
    let upper_at = |out: &mut Vec<char>, i: usize| {
        if let Some(&c) = chars.get(i) {
            let mut up = c.to_uppercase();
            if let (Some(u), None) = (up.next(), up.next()) {
                out[i] = u;
            }
        }
    };
    upper_at(&mut out, 0);
    // Dutch "ij" digraph.
    if chars.len() > 2 && chars[0] == 'i' && chars[1] == 'j' {
        upper_at(&mut out, 1);
    }
    // O'Fallon, D'Iberville, L'Aquila.
    if chars.len() > 2 && (chars[1] == '\'' || chars[1] == '’') {
        upper_at(&mut out, 2);
    }
    // McKinney, McAllen.
    if chars.len() > 3 && chars[0] == 'm' && chars[1] == 'c' && chars[2].is_alphabetic() {
        upper_at(&mut out, 2);
    }
    out.into_iter().collect()
}

impl TreeDocument {
    /// Every distinct non-empty place used in the tree (birth, death and
    /// marriage places), with how often it occurs. Values are compared
    /// exactly after trimming. Sorted by frequency (highest first), then
    /// alphabetically.
    pub fn distinct_places(&self) -> Vec<(String, usize)> {
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        let person_places = self
            .people()
            .flat_map(|p| [p.data.birth_place.as_str(), p.data.death_place.as_str()]);
        let marriage_places = self
            .partner_links()
            .filter_map(|(a, b)| self.marriage(a, b))
            .map(|m| m.place.as_str());
        for place in person_places.chain(marriage_places) {
            let place = place.trim();
            if !place.is_empty() {
                *counts.entry(place).or_default() += 1;
            }
        }
        let mut out: Vec<(String, usize)> =
            counts.into_iter().map(|(p, n)| (p.to_owned(), n)).collect();
        // Stable sort keeps the alphabetical BTreeMap order within a count.
        out.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
        out
    }
}

/// Where a [`PlaceSuggestion`] came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaceSource {
    /// Already used in the tree this many times.
    Tree { count: usize },
    /// From the embedded offline gazetteer.
    Gazetteer,
    /// From an enabled gazetteer data pack; [`PlaceSuggestion::pack`] says
    /// which and what it knows about the place.
    Pack,
}

/// A position in decimal degrees (WGS 84): latitude −90 ..= 90 (north
/// positive), longitude −180 ..= 180 (east positive).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Coordinates {
    pub lat: f64,
    pub lon: f64,
}

/// What a gazetteer pack says about one of its places, beyond its name.
#[derive(Debug, Clone, PartialEq)]
pub struct PackPlace {
    /// Id of the pack the place came from.
    pub pack_id: Arc<str>,
    /// Display name of that pack (for attribution next to suggestions).
    pub pack_name: Arc<str>,
    /// The kind of place as the pack calls it (`"city"`, `"county"`, …).
    pub kind: Option<String>,
    pub coordinates: Option<Coordinates>,
    /// Historical names and other spellings that also find the place.
    pub aliases: Vec<String>,
    /// A short free-text note (e.g. when it was renamed).
    pub note: Option<String>,
}

/// One autocomplete suggestion for a place field.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaceSuggestion {
    pub text: String,
    pub source: PlaceSource,
    /// Details of a [`PlaceSource::Pack`] place.
    pub pack: Option<Arc<PackPlace>>,
    /// The alias (historical name or other spelling) the query matched,
    /// when it did not match the place's current name.
    pub matched_alias: Option<String>,
}

/// How a candidate matches the query; lower is better.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum MatchKind {
    Prefix,
    WordPrefix,
    /// Every comma-separated part of the query starts (or is the postal
    /// abbreviation of) a part of the candidate, in order: `"chicago, il"`
    /// matches `"Chicago, Cook County, Illinois, United States"`.
    Segments,
    Substring,
}

/// Case- and spacing-insensitive comparison key of a place.
fn match_key(s: &str) -> String {
    s.split(',')
        .map(collapse_whitespace)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
        .to_lowercase()
}

fn match_kind(candidate: &str, query: &str) -> Option<MatchKind> {
    // Every kind of match needs the query to be no longer than the
    // candidate (abbreviations are shorter than what they stand for);
    // checking first keeps long pasted queries cheap.
    if query.len() > candidate.len() {
        return None;
    }
    if candidate.starts_with(query) {
        return Some(MatchKind::Prefix);
    }
    let mut found = None;
    for (i, _) in candidate.match_indices(query) {
        let at_word = candidate[..i]
            .chars()
            .next_back()
            .is_some_and(|c| !c.is_alphanumeric());
        if at_word {
            return Some(MatchKind::WordPrefix);
        }
        found = Some(MatchKind::Substring);
    }
    if segments_match(candidate, query) {
        return Some(MatchKind::Segments);
    }
    found
}

/// True when each part of `query` (both match keys) starts, or
/// abbreviates, a distinct part of `candidate`, in order.
fn segments_match(candidate: &str, query: &str) -> bool {
    let mut parts = candidate.split(", ");
    query.split(", ").all(|q| {
        let full = expand_abbreviation(q);
        parts.any(|c| c.starts_with(q) || full == Some(c))
    })
}

/// Lower-case postal and common abbreviations of jurisdictions, matched
/// against whole query parts so `"springfield, il"` finds Illinois.
const ABBREVIATIONS: &[(&str, &str)] = &[
    ("al", "alabama"),
    ("ak", "alaska"),
    ("az", "arizona"),
    ("ar", "arkansas"),
    ("ca", "california"),
    ("co", "colorado"),
    ("ct", "connecticut"),
    ("de", "delaware"),
    ("dc", "district of columbia"),
    ("d.c.", "district of columbia"),
    ("fl", "florida"),
    ("ga", "georgia"),
    ("hi", "hawaii"),
    ("id", "idaho"),
    ("il", "illinois"),
    ("in", "indiana"),
    ("ia", "iowa"),
    ("ks", "kansas"),
    ("ky", "kentucky"),
    ("la", "louisiana"),
    ("me", "maine"),
    ("md", "maryland"),
    ("ma", "massachusetts"),
    ("mi", "michigan"),
    ("mn", "minnesota"),
    ("ms", "mississippi"),
    ("mo", "missouri"),
    ("mt", "montana"),
    ("ne", "nebraska"),
    ("nv", "nevada"),
    ("nh", "new hampshire"),
    ("nj", "new jersey"),
    ("nm", "new mexico"),
    ("ny", "new york"),
    ("nc", "north carolina"),
    ("nd", "north dakota"),
    ("oh", "ohio"),
    ("ok", "oklahoma"),
    ("or", "oregon"),
    ("pa", "pennsylvania"),
    ("pr", "puerto rico"),
    ("ri", "rhode island"),
    ("sc", "south carolina"),
    ("sd", "south dakota"),
    ("tn", "tennessee"),
    ("tx", "texas"),
    ("ut", "utah"),
    ("vt", "vermont"),
    ("va", "virginia"),
    ("wa", "washington"),
    ("wv", "west virginia"),
    ("wi", "wisconsin"),
    ("wy", "wyoming"),
    ("ab", "alberta"),
    ("bc", "british columbia"),
    ("mb", "manitoba"),
    ("nb", "new brunswick"),
    ("nl", "newfoundland and labrador"),
    ("ns", "nova scotia"),
    ("nt", "northwest territories"),
    ("nu", "nunavut"),
    ("on", "ontario"),
    ("pe", "prince edward island"),
    ("pei", "prince edward island"),
    ("qc", "quebec"),
    ("sk", "saskatchewan"),
    ("yt", "yukon"),
    ("nsw", "new south wales"),
    ("qld", "queensland"),
    ("vic", "victoria"),
    ("tas", "tasmania"),
    ("act", "australian capital territory"),
    ("us", "united states"),
    ("usa", "united states"),
    ("u.s.", "united states"),
    ("u.s.a.", "united states"),
    ("uk", "united kingdom"),
    ("gb", "united kingdom"),
    ("nz", "new zealand"),
];

fn expand_abbreviation(part: &str) -> Option<&'static str> {
    ABBREVIATIONS
        .iter()
        .find(|(short, _)| *short == part)
        .map(|&(_, full)| full)
}

/// How the first part of a fuzzy query matched; lower is better.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum FuzzyHit {
    /// The place's own name (`"chicgao"` → Chicago).
    Name,
    /// A word of the place's own name (`"chicgao"` → East Chicago).
    NameWord,
    /// The start of the place's own name or one of its words.
    NamePrefix,
    /// A later, broader part (`"illnois"` → a county of Illinois).
    Jurisdiction,
}

/// Typos, then how the first part matched: the leading sort key of a
/// fuzzy suggestion.
type FuzzyRank = (usize, FuzzyHit);

/// The number of typos with which every part of `query` matches a distinct
/// part of `candidate` (both match keys), in order, and how the first
/// part matched, when at least one part only matches with typos:
/// `"chicgao"` and `"springfeild, il"` find Chicago and Springfield,
/// Illinois.
///
/// A query part matches exactly as in a part-by-part match (prefix or
/// abbreviation), or fuzzily as [`part_typos`] allows. Of all in-order
/// assignments of query parts to candidate parts the one with the fewest
/// typos (then the best [`FuzzyHit`]) counts, so an early fuzzy part never
/// shadows an exact later one (`"springfiel, illnois"` against
/// `"springfeld, springfield, illinois"` uses `springfield`).
fn fuzzy_match(candidate: &str, query: &str) -> Option<FuzzyRank> {
    let parts: Vec<&str> = candidate.split(", ").collect();
    let queries: Vec<&str> = query.split(", ").collect();
    let (n, m) = (queries.len(), parts.len());
    if n > m {
        return None;
    }
    // cost[i][j]: how query part i matches candidate part j, if at all.
    let cost: Vec<Vec<Option<(usize, FuzzyHit)>>> = queries
        .iter()
        .map(|q| {
            let full = expand_abbreviation(q);
            let q_chars: Vec<char> = q.chars().collect();
            let budget = fuzzy::max_typos(q_chars.len());
            parts
                .iter()
                .map(|c| {
                    if c.starts_with(q) || full == Some(*c) {
                        Some((0, FuzzyHit::Name))
                    } else if budget > 0 {
                        part_typos(c, &q_chars, budget)
                    } else {
                        None
                    }
                })
                .collect()
        })
        .collect();
    // rest[i][j]: fewest typos matching query parts i.. to candidate
    // parts j.., in order.
    let mut rest = vec![vec![None::<usize>; m + 1]; n + 1];
    rest[n].fill(Some(0));
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            let take = cost[i][j].and_then(|(d, _)| Some(d + rest[i + 1][j + 1]?));
            let skip = rest[i][j + 1];
            rest[i][j] = match (take, skip) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
        }
    }
    let best = (0..m)
        .filter_map(|j| {
            let (d, how) = cost[0][j]?;
            let total = d + rest[1][j + 1]?;
            let hit = if j == 0 { how } else { FuzzyHit::Jurisdiction };
            Some((total, hit))
        })
        .min()?;
    (best.0 > 0).then_some(best)
}

/// Most comma-separated parts a query may have for fuzzy matching; no
/// gazetteer place has more.
const MAX_FUZZY_PARTS: usize = 8;

/// True when `query` (a match key) is small enough to match fuzzily: at
/// most [`MAX_FUZZY_PARTS`] parts of at most [`fuzzy::MAX_FUZZY_LEN`]
/// letters. Longer (pasted) text skips the fuzzy pass entirely, so its
/// cost stays bounded however large the input.
fn fuzzy_query_ok(query: &str) -> bool {
    query.len() <= MAX_FUZZY_PARTS * (fuzzy::MAX_FUZZY_LEN * 4 + 2)
        && query.split(", ").count() <= MAX_FUZZY_PARTS
        && query
            .split(", ")
            .all(|q| q.chars().count() <= fuzzy::MAX_FUZZY_LEN)
}

/// The fewest typos (at most `budget`) between `query` and the candidate
/// part `part` or one of its words, with how it matched. From six query
/// letters the start of the part or a word, about as long as the query,
/// also counts (so a typo still matches while the rest is being typed),
/// and the first letter may itself be mistyped (`"hicgao"`); shorter
/// queries must start with the right letter. Words under four letters
/// and queries over [`fuzzy::MAX_FUZZY_LEN`] letters never match.
fn part_typos(part: &str, query: &[char], budget: usize) -> Option<(usize, FuzzyHit)> {
    query.first()?;
    if query.len() > fuzzy::MAX_FUZZY_LEN {
        return None;
    }
    let long = query.len() >= fuzzy::FIRST_LETTER_TYPO_LEN;
    let words = std::iter::once((part, FuzzyHit::Name)).chain(
        part.split([' ', '-'])
            .filter(|w| *w != part)
            .map(|w| (w, FuzzyHit::NameWord)),
    );
    let mut best: Option<(usize, FuzzyHit)> = None;
    let mut consider = |d: Option<usize>, how: FuzzyHit| {
        if let Some(d) = d {
            if best.is_none_or(|b| (d, how) < b) {
                best = Some((d, how));
            }
        }
    };
    let filter = TypoFilter::new(query, budget);
    for (word, how) in words {
        if !filter.word_may_match(word) {
            continue;
        }
        let chars: Vec<char> = word.chars().collect();
        consider(fuzzy::distance_within(query, &chars, budget), how);
        if long {
            for len in query.len()..=query.len() + 1 {
                if len < chars.len() {
                    consider(
                        fuzzy::distance_within(query, &chars[..len], budget),
                        FuzzyHit::NamePrefix,
                    );
                }
            }
        }
    }
    best
}

/// Cheap necessary conditions for [`part_typos`], checked before it
/// allocates anything.
struct TypoFilter {
    len: usize,
    first: Option<char>,
    long: bool,
    /// How often each letter (bucketed by [`char_bit`]) is in the query.
    counts: [u8; 64],
    budget: usize,
}

/// Letter and digit counts of `chars`, bucketed by [`char_bit`].
fn letter_counts(chars: impl Iterator<Item = char>) -> [u8; 64] {
    let mut counts = [0u8; 64];
    for c in chars.filter(|c| c.is_alphanumeric()) {
        let n = &mut counts[char_bit(c) as usize];
        *n = n.saturating_add(1);
    }
    counts
}

impl TypoFilter {
    fn new(query: &[char], budget: usize) -> Self {
        TypoFilter {
            len: query.len(),
            first: query.first().copied(),
            long: query.len() >= fuzzy::FIRST_LETTER_TYPO_LEN,
            counts: letter_counts(query.iter().copied()),
            budget,
        }
    }

    /// Query letters (with repeats) that `chars` lacks. Each edit loses at
    /// most one of them, so more than `budget` rules a match out.
    fn missing(&self, chars: impl Iterator<Item = char>) -> usize {
        let have = letter_counts(chars);
        self.counts
            .iter()
            .zip(have)
            .map(|(&want, have)| usize::from(want.saturating_sub(have)))
            .sum()
    }

    /// False when `word` (a candidate part or one of its words) certainly
    /// is not within the budget of the query, whole or (for long queries)
    /// by its start: its length differs too much, its first letter is
    /// wrong for a short query, or it lacks more of the query's letters
    /// than there are edits.
    fn word_may_match(&self, word: &str) -> bool {
        let len = word.chars().count();
        if len < fuzzy::MIN_FUZZY_LEN || (!self.long && word.chars().next() != self.first) {
            return false;
        }
        let whole =
            len.abs_diff(self.len) <= self.budget && self.missing(word.chars()) <= self.budget;
        // part_typos compares starts of `len` and `len + 1` characters.
        whole
            || (self.long
                && len > self.len
                && self.missing(word.chars().take(self.len + 1)) <= self.budget)
    }

    /// False when no part of `candidate` can match the query part, exactly
    /// (by its start) or with typos ([`part_typos`]).
    fn key_may_match(&self, candidate: &str, query: &str) -> bool {
        candidate.split(", ").any(|part| {
            part.starts_with(query)
                || (self.budget > 0
                    && (self.word_may_match(part)
                        || part.split([' ', '-']).any(|w| self.word_may_match(w))))
        })
    }
}

/// Up to `limit` suggestions for a place field containing `query`, from
/// the tree's places and the bundled base gazetteer only; see
/// [`suggest_places_with`].
pub fn suggest_places(
    query: &str,
    tree_places: &[(String, usize)],
    limit: usize,
) -> Vec<PlaceSuggestion> {
    suggest_places_with(query, tree_places, &BASE_INDEX, limit)
}

/// Up to `limit` suggestions for a place field containing `query`.
///
/// Places already in the tree (`tree_places`, as from
/// [`TreeDocument::distinct_places`]) come first, then gazetteer entries
/// of `index` (the bundled base gazetteer, plus any gazetteer pack places
/// it was built with, see [`PlaceIndex::with_base`]).
/// Within each group a match at the start beats one at the start of a
/// later word, which beats a part-by-part match (`"chicago, il"`), which
/// beats one inside a word; tree places then rank by frequency and
/// gazetteer places by name, then by curation order (pack places before
/// base places; for part-by-part and inner matches, broader jurisdictions
/// first). A gazetteer place also matches through its aliases (historical
/// names, other spellings): `"constantinople"` suggests
/// `"Istanbul, Turkey"`, reported in [`PlaceSuggestion::matched_alias`].
/// Matching ignores case and spacing; entries that differ only by case or
/// spacing are listed once: tree spellings are merged with their counts
/// summed, shown as the most frequent spelling, and a gazetteer entry
/// matching a tree place is dropped. An entry equal to the query itself
/// is left out. An empty query suggests nothing.
///
/// When those matches number fewer than `limit` (and the query is not
/// oversized), places that match with a few typos ([`fuzzy_match`]: `"chicgao"`, `"springfeild, il"`,
/// `"illnois"`) fill the remaining slots, after every other match: tree
/// places first, each group ranked by fewest typos, then by a hit on the
/// place's own name over a word of it, its start, or a broader part, then
/// as above (frequency for tree places; for the gazetteer, broader
/// jurisdictions first when a broader part matched, then name).
pub fn suggest_places_with(
    query: &str,
    tree_places: &[(String, usize)],
    index: &PlaceIndex,
    limit: usize,
) -> Vec<PlaceSuggestion> {
    let query = match_key(query);
    if query.is_empty() || limit == 0 {
        return Vec::new();
    }
    let mut seen = HashSet::from([query.clone()]);

    // Spellings that differ only by case or spacing are one place: sum
    // their counts and show the most frequent spelling (ties: the
    // lexicographically smallest), independent of input order.
    let mut grouped: BTreeMap<String, (usize, usize, &str)> = BTreeMap::new();
    for (place, count) in tree_places {
        let key = match_key(place);
        if key.is_empty() {
            continue;
        }
        let place = place.trim();
        let entry = grouped.entry(key).or_insert((0, 0, place));
        entry.0 += count;
        if *count > entry.1 || (*count == entry.1 && place < entry.2) {
            entry.1 = *count;
            entry.2 = place;
        }
    }
    let mut tree: Vec<(MatchKind, usize, &str)> = Vec::new();
    for (key, &(total, _, place)) in &grouped {
        if let Some(kind) = match_kind(key, &query) {
            if seen.insert(key.clone()) {
                tree.push((kind, total, place));
            }
        }
    }
    tree.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)).then(a.2.cmp(b.2)));

    let exact = index.exact_matches(&query, &seen, limit.saturating_sub(tree.len()));
    let mut gazetteer: Vec<(MatchKind, usize, &str, usize, usize)> = exact
        .iter()
        .map(|(&entry, &(kind, _, depth, name, key))| (kind, depth, name, entry, key))
        .collect();
    gazetteer.sort_unstable();

    // Typo-tolerant fallback, only when the exact matches leave room.
    let mut fuzzy_tree: Vec<(FuzzyRank, usize, &str)> = Vec::new();
    let mut fuzzy_gazetteer: Vec<(FuzzyRank, usize, &str, usize, usize)> = Vec::new();
    if tree.len() + gazetteer.len() < limit && fuzzy_query_ok(&query) {
        for (key, &(total, _, place)) in &grouped {
            if seen.contains(key.as_str()) {
                continue;
            }
            if let Some(rank) = fuzzy_match(key, &query) {
                fuzzy_tree.push((rank, total, place));
                seen.insert(key.clone());
            }
        }
        fuzzy_tree.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)).then(a.2.cmp(b.2)));
        fuzzy_gazetteer = index
            .fuzzy_matches(&query, &seen, &exact)
            .into_iter()
            .map(|(entry, (rank, _, depth, name, key))| (rank, depth, name, entry, key))
            .collect();
        fuzzy_gazetteer.sort_unstable();
    }

    let tree_suggestion = |(count, text): (usize, &str)| PlaceSuggestion {
        text: text.to_owned(),
        source: PlaceSource::Tree { count },
        pack: None,
        matched_alias: None,
    };
    tree.into_iter()
        .map(|(_, count, text)| tree_suggestion((count, text)))
        .chain(
            gazetteer
                .into_iter()
                .map(|(.., entry, key)| index.suggestion(entry, key)),
        )
        .chain(
            fuzzy_tree
                .into_iter()
                .map(|(_, count, text)| tree_suggestion((count, text))),
        )
        .chain(
            fuzzy_gazetteer
                .into_iter()
                .map(|(.., entry, key)| index.suggestion(entry, key)),
        )
        .take(limit)
        .collect()
}

/// The embedded gazetteer source; see the format notes at its top.
const GAZETTEER_DATA: &str = include_str!("gazetteer.txt");

/// One place to put in a [`PlaceIndex`].
#[derive(Debug, Clone, PartialEq)]
pub struct PlaceRecord {
    /// The canonical place, in full jurisdictions, most specific first.
    pub text: String,
    /// Other names that find it. An alias without a comma replaces the
    /// place's own name (`"Leningrad"` for `"Saint Petersburg, Russia"`
    /// matches as `"Leningrad, Russia"`); one with commas is a complete
    /// alternative place (`"Bytown, Canada West"`).
    pub aliases: Vec<String>,
    pub pack: Option<Arc<PackPlace>>,
}

/// One indexed place.
struct IndexedPlace {
    text: String,
    /// Match key of `text`.
    key: String,
    pack: Option<Arc<PackPlace>>,
}

/// One searchable name of an indexed place: its canonical text or an alias.
struct IndexedKey {
    key: String,
    entry: u32,
    /// Byte length of the first part of `key` (the place's own name).
    name_len: u32,
    /// Number of jurisdiction levels (1 for a country).
    depth: u32,
    /// [`letter_mask`] of `key`.
    mask: u64,
    /// The alias as written, for alias keys.
    alias: Option<String>,
}

impl IndexedKey {
    fn name(&self) -> &str {
        &self.key[..self.name_len as usize]
    }
}

/// Best match of one place across its keys: how it matched, whether
/// through an alias, depth, name, key index.
type Hit<'a, K> = (K, bool, usize, &'a str, usize);

/// A searchable set of gazetteer places: the bundled base gazetteer
/// ([`PlaceIndex::base`]), optionally with gazetteer pack places in front
/// ([`PlaceIndex::with_base`]).
///
/// Every key (canonical name or alias) is indexed by each of its word
/// starts in one sorted array, so prefix, word-prefix and part-by-part
/// matches are found by binary search instead of a scan; a scan for
/// matches inside words only runs when those leave free slots. The typo
/// pass skips every key that lacks more of the query's letters than the
/// query's typo budget allows (a cheap, exact pre-filter).
pub struct PlaceIndex {
    entries: Vec<IndexedPlace>,
    keys: Vec<IndexedKey>,
    /// (key, byte offset) of every word start, sorted by the key's suffix
    /// from there.
    words: Vec<(u32, u32)>,
    pack_entries: usize,
}

impl std::fmt::Debug for PlaceIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlaceIndex")
            .field("entries", &self.entries.len())
            .field("pack_entries", &self.pack_entries)
            .field("keys", &self.keys.len())
            .finish()
    }
}

/// A 64-bit signature of the letters and digits in `s` (a match key):
/// ASCII letters and digits have a bit each, other alphanumeric
/// characters share the remaining bits by code point. A query letter whose
/// bit is missing is certainly missing from `s`.
fn letter_mask(s: &str) -> u64 {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .fold(0, |m, c| m | 1 << char_bit(c))
}

fn char_bit(c: char) -> u32 {
    match c {
        'a'..='z' => c as u32 - 'a' as u32,
        '0'..='9' => 26 + c as u32 - '0' as u32,
        _ => 36 + c as u32 % 28,
    }
}

/// `text` with its comma-separated parts trimmed, inner spacing collapsed
/// and empty parts dropped.
fn tidy_place(text: &str) -> String {
    text.split(',')
        .map(collapse_whitespace)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

/// For every place of four or more parts, the match key it has without its
/// second part (`"tyler, texas, united states"` for `"Tyler, Smith County,
/// Texas, United States"`), mapped to that fuller text, or to `None` when
/// several different places share the key.
fn qualified_places<'a>(texts: impl Iterator<Item = &'a str>) -> HashMap<String, Option<String>> {
    let mut qualified: HashMap<String, Option<String>> = HashMap::new();
    for text in texts {
        let parts: Vec<&str> = text.split(", ").collect();
        if parts.len() < 4 {
            continue;
        }
        let shorter = std::iter::once(parts[0])
            .chain(parts[2..].iter().copied())
            .collect::<Vec<_>>()
            .join(", ");
        qualified
            .entry(match_key(&shorter))
            .and_modify(|fuller| {
                if fuller
                    .as_ref()
                    .is_some_and(|f| match_key(f) != match_key(text))
                {
                    *fuller = None;
                }
            })
            .or_insert_with(|| Some(text.to_owned()));
    }
    qualified
}

static BASE_TEXTS: LazyLock<Vec<String>> =
    LazyLock::new(|| parse_gazetteer(GAZETTEER_DATA).expect("embedded gazetteer is well-formed"));

static BASE_INDEX: LazyLock<Arc<PlaceIndex>> = LazyLock::new(|| {
    Arc::new(PlaceIndex::new(BASE_TEXTS.iter().map(|text| PlaceRecord {
        text: text.clone(),
        aliases: Vec::new(),
        pack: None,
    })))
});

impl PlaceIndex {
    /// Indexes `records` in order. Records whose text is empty are dropped;
    /// one equal (ignoring case and spacing) to an earlier record merges
    /// into it: the earlier text and position stay, the first record with
    /// pack details gives them, and the aliases of both are kept. Aliases
    /// equal to the place itself or repeated are dropped.
    ///
    /// A pack place of three or more parts that another record names with
    /// one more level right after the place's own name (the Census places
    /// pack's `"Tyler, Texas, United States"` and the base gazetteer's
    /// `"Tyler, Smith County, Texas, United States"`) takes that fuller
    /// text and so merges with it as above, whichever comes first, and the
    /// place is listed once with the pack details and every alias. It is left as it is when several records qualify it that way.
    pub fn new(records: impl IntoIterator<Item = PlaceRecord>) -> Self {
        let mut index = PlaceIndex {
            entries: Vec::new(),
            keys: Vec::new(),
            words: Vec::new(),
            pack_entries: 0,
        };
        let mut records: Vec<(String, PlaceRecord)> = records
            .into_iter()
            .map(|r| (tidy_place(&r.text), r))
            .collect();
        let qualified = qualified_places(records.iter().map(|(text, _)| text.as_str()));
        for (text, record) in &mut records {
            if record.pack.is_some() && text.matches(", ").count() >= 2 {
                if let Some(Some(fuller)) = qualified.get(&match_key(text)) {
                    *text = fuller.clone();
                }
            }
        }
        // Records naming the same place merge into the first, whatever
        // their order: the first pack details win and aliases are united.
        let mut slots: HashMap<String, usize> = HashMap::new();
        let mut merged: Vec<(String, String, PlaceRecord)> = Vec::new();
        for (text, record) in records {
            let key = match_key(&text);
            if key.is_empty() {
                continue;
            }
            if let Some(&i) = slots.get(&key) {
                let first = &mut merged[i].2;
                first.aliases.extend(record.aliases);
                if first.pack.is_none() {
                    first.pack = record.pack;
                }
            } else {
                slots.insert(key.clone(), merged.len());
                merged.push((text, key, record));
            }
        }
        for (text, key, record) in merged {
            let Ok(entry) = u32::try_from(index.entries.len()) else {
                break;
            };
            index.push_key(key.clone(), entry, None);
            let rest = &key[key.find(", ").unwrap_or(key.len())..];
            let mut own = HashSet::from([key.clone()]);
            for alias in &record.aliases {
                let shown = alias
                    .split(',')
                    .map(collapse_whitespace)
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(", ");
                let alias_key = if alias.contains(',') {
                    match_key(&shown)
                } else {
                    format!("{}{rest}", match_key(&shown))
                };
                if shown.is_empty() || !own.insert(alias_key.clone()) {
                    continue;
                }
                index.push_key(alias_key, entry, Some(shown));
            }
            if record.pack.is_some() {
                index.pack_entries += 1;
            }
            index.entries.push(IndexedPlace {
                text,
                key,
                pack: record.pack,
            });
        }
        let keys = &index.keys;
        index.words.sort_unstable_by(|&(a, i), &(b, j)| {
            keys[a as usize].key[i as usize..].cmp(&keys[b as usize].key[j as usize..])
        });
        index
    }

    /// `records` (typically gazetteer pack places) followed by the bundled
    /// base gazetteer, so a pack place replaces an identical base place.
    pub fn with_base(records: impl IntoIterator<Item = PlaceRecord>) -> Self {
        let base = BASE_TEXTS.iter().map(|text| PlaceRecord {
            text: text.clone(),
            aliases: Vec::new(),
            pack: None,
        });
        Self::new(records.into_iter().chain(base))
    }

    /// The bundled base gazetteer, built once on first use.
    pub fn base() -> Arc<PlaceIndex> {
        BASE_INDEX.clone()
    }

    /// Number of places.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Number of places that came from gazetteer packs.
    pub fn pack_len(&self) -> usize {
        self.pack_entries
    }

    /// Every place, in index order.
    pub fn texts(&self) -> impl ExactSizeIterator<Item = &str> {
        self.entries.iter().map(|e| e.text.as_str())
    }

    /// The pack details of the place written `text` (compared ignoring
    /// case and spacing), if it came from a gazetteer pack.
    pub fn pack_place(&self, text: &str) -> Option<&Arc<PackPlace>> {
        let key = match_key(text);
        self.word_range(&key)
            .iter()
            .map(|&(k, _)| &self.keys[k as usize])
            .find(|k| k.alias.is_none() && k.key == key)
            .and_then(|k| self.entries[k.entry as usize].pack.as_ref())
    }

    fn push_key(&mut self, key: String, entry: u32, alias: Option<String>) {
        let Ok(k) = u32::try_from(self.keys.len()) else {
            return;
        };
        let mut prev_alnum = false;
        for (i, c) in key.char_indices() {
            if !prev_alnum {
                if let Ok(i) = u32::try_from(i) {
                    self.words.push((k, i));
                }
            }
            prev_alnum = c.is_alphanumeric();
        }
        let name_len = key.find(", ").unwrap_or(key.len());
        self.keys.push(IndexedKey {
            name_len: u32::try_from(name_len).unwrap_or(0),
            depth: u32::try_from(key.matches(", ").count() + 1).unwrap_or(u32::MAX),
            mask: letter_mask(&key),
            key,
            entry,
            alias,
        });
    }

    /// Word starts whose suffix starts with `prefix`.
    fn word_range(&self, prefix: &str) -> &[(u32, u32)] {
        let suffix = |&(k, i): &(u32, u32)| &self.keys[k as usize].key[i as usize..];
        let start = self.words.partition_point(|w| suffix(w) < prefix);
        let len = self.words[start..].partition_point(|w| suffix(w).starts_with(prefix));
        &self.words[start..start + len]
    }

    fn suggestion(&self, entry: usize, key: usize) -> PlaceSuggestion {
        let e = &self.entries[entry];
        PlaceSuggestion {
            text: e.text.clone(),
            source: if e.pack.is_some() {
                PlaceSource::Pack
            } else {
                PlaceSource::Gazetteer
            },
            pack: e.pack.clone(),
            matched_alias: self.keys[key].alias.clone(),
        }
    }

    fn consider_exact<'a>(
        &'a self,
        k: usize,
        query: &str,
        seen: &HashSet<String>,
        best: &mut HashMap<usize, Hit<'a, MatchKind>>,
    ) {
        let key = &self.keys[k];
        let entry = key.entry as usize;
        if seen.contains(&self.entries[entry].key) {
            return;
        }
        if let Some(kind) = match_kind(&key.key, query) {
            let depth = if kind >= MatchKind::Segments {
                key.depth as usize
            } else {
                0
            };
            let hit = (kind, key.alias.is_some(), depth, key.name(), k);
            best.entry(entry)
                .and_modify(|b| *b = (*b).min(hit))
                .or_insert(hit);
        }
    }

    /// Places matching `query` exactly (see [`match_kind`]), by their best
    /// key. Every prefix, word-prefix and part-by-part match is found
    /// through the word index; matches inside a word are only looked for
    /// (by a scan) when the others number fewer than `needed`, since they
    /// rank after all of them.
    fn exact_matches(
        &self,
        query: &str,
        seen: &HashSet<String>,
        needed: usize,
    ) -> HashMap<usize, Hit<'_, MatchKind>> {
        let mut best = HashMap::new();
        if needed == 0 {
            return best;
        }
        // A part-by-part match starts its first part at a word start of
        // the candidate, as it typed or as its abbreviation's expansion.
        let first = query.split(", ").next().unwrap_or(query);
        for prefix in std::iter::once(first).chain(expand_abbreviation(first)) {
            for &(k, _) in self.word_range(prefix) {
                self.consider_exact(k as usize, query, seen, &mut best);
            }
        }
        let strong = best.values().filter(|h| h.0 < MatchKind::Substring).count();
        if strong < needed {
            // Only matches inside a word are left to find. A key without
            // the query in it can match only part by part, and every such
            // match was found through the word index above.
            for (k, key) in self.keys.iter().enumerate() {
                if key.key.contains(query) {
                    self.consider_exact(k, query, seen, &mut best);
                }
            }
        }
        best
    }

    /// Places (not in `seen` or `exact`) matching `query` with typos, by
    /// their best key.
    fn fuzzy_matches(
        &self,
        query: &str,
        seen: &HashSet<String>,
        exact: &HashMap<usize, Hit<'_, MatchKind>>,
    ) -> HashMap<usize, Hit<'_, FuzzyRank>> {
        // Each typo leaves at most one of the query's letters out of the
        // candidate; abbreviations match their expansion, so their own
        // letters prove nothing.
        // The same holds part by part: every query part must match some
        // part of the candidate ([`TypoFilter`]). This filter matters
        // because every key shares words such as "united states".
        let (mut mask, mut budget) = (0u64, 0usize);
        let mut part_filters = Vec::new();
        for q in query.split(", ") {
            let chars: Vec<char> = q.chars().collect();
            let part_budget = fuzzy::max_typos(chars.len());
            budget += part_budget;
            if expand_abbreviation(q).is_none() {
                mask |= letter_mask(q);
                part_filters.push((q, TypoFilter::new(&chars, part_budget)));
            }
        }
        let mut best: HashMap<usize, Hit<'_, FuzzyRank>> = HashMap::new();
        for (k, key) in self.keys.iter().enumerate() {
            let entry = key.entry as usize;
            if (mask & !key.mask).count_ones() as usize > budget
                || !part_filters
                    .iter()
                    .all(|(q, f)| f.key_may_match(&key.key, q))
                || exact.contains_key(&entry)
                || seen.contains(&self.entries[entry].key)
            {
                continue;
            }
            if let Some(rank) = fuzzy_match(&key.key, query) {
                let depth = if rank.1 == FuzzyHit::Jurisdiction {
                    key.depth as usize
                } else {
                    0
                };
                let hit = (rank, key.alias.is_some(), depth, key.name(), k);
                best.entry(entry)
                    .and_modify(|b| *b = (*b).min(hit))
                    .or_insert(hit);
            }
        }
        best
    }
}

/// Every place of the compiled-in offline gazetteer, in curation order:
/// all US states, DC and Puerto Rico with major counties and cities,
/// the nations, counties and cities of the United Kingdom and Ireland,
/// Canadian provinces and territories with their cities, and countries,
/// regions and cities worldwide. Places use full jurisdictions, most
/// specific first, as professional genealogy records do:
/// `"Chicago, Cook County, Illinois, United States"`,
/// `"London, Greater London, England, United Kingdom"`,
/// `"Toronto, Ontario, Canada"`.
pub fn gazetteer() -> impl ExactSizeIterator<Item = &'static str> {
    BASE_TEXTS.iter().map(String::as_str)
}

/// Expands the line-based gazetteer source into full place names.
fn parse_gazetteer(data: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut country: Option<&str> = None;
    let mut region: Option<&str> = None;
    let name = |s: &str, line: usize| -> Result<(), String> {
        if s.is_empty() || s.contains(',') || s != s.trim() {
            Err(format!("line {line}: bad name {s:?}"))
        } else {
            Ok(())
        }
    };
    for (i, raw) in data.lines().enumerate() {
        let line_no = i + 1;
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(c) = line.strip_prefix('@') {
            name(c, line_no)?;
            country = Some(c);
            region = None;
            out.push(c.to_owned());
            continue;
        }
        let country = country.ok_or_else(|| format!("line {line_no}: no country yet"))?;
        if let Some(r) = line.strip_prefix('=') {
            if r.is_empty() {
                region = None;
            } else {
                name(r, line_no)?;
                region = Some(r);
                out.push(format!("{r}, {country}"));
            }
            continue;
        }
        let (sub, cities) = line
            .split_once(':')
            .ok_or_else(|| format!("line {line_no}: expected '@', '=' or ':'"))?;
        let sub = sub.trim();
        let mut parent: Vec<&str> = Vec::new();
        if !sub.is_empty() {
            name(sub, line_no)?;
            parent.push(sub);
        }
        parent.extend(region);
        parent.push(country);
        let parent = parent.join(", ");
        if !sub.is_empty() {
            out.push(parent.clone());
        }
        let cities = cities.trim();
        if cities.is_empty() {
            if sub.is_empty() {
                return Err(format!("line {line_no}: nothing listed"));
            }
            continue;
        }
        for city in cities.split(',') {
            let city = city.trim();
            name(city, line_no)?;
            out.push(format!("{city}, {parent}"));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{MarriageData, PersonData};

    #[test]
    fn normalize_cleans_whitespace_and_empty_segments() {
        assert_eq!(
            normalize_place("  chicago ,  il , usa "),
            "Chicago, IL, USA"
        );
        assert_eq!(normalize_place("York,,  England,"), "York, England");
        assert_eq!(
            normalize_place("New   York\t City , NY"),
            "New York City, NY"
        );
        assert_eq!(normalize_place(" , ,"), "");
        assert_eq!(normalize_place(""), "");
    }

    #[test]
    fn normalize_title_cases_lowercase_segments() {
        assert_eq!(normalize_place("st. louis, mo"), "St. Louis, MO");
        assert_eq!(
            normalize_place("rio de janeiro, brazil"),
            "Rio de Janeiro, Brazil"
        );
        assert_eq!(
            normalize_place("newcastle upon tyne, england"),
            "Newcastle upon Tyne, England"
        );
        assert_eq!(normalize_place("winston-salem, nc"), "Winston-Salem, NC");
        assert_eq!(
            normalize_place("saint-jean-de-luz, france"),
            "Saint-Jean-de-Luz, France"
        );
        assert_eq!(normalize_place("o'fallon, il"), "O'Fallon, IL");
        assert_eq!(normalize_place("mckinney, tx"), "McKinney, TX");
        assert_eq!(
            normalize_place("toronto, on, canada"),
            "Toronto, ON, Canada"
        );
        assert_eq!(normalize_place("usa"), "USA");
    }

    #[test]
    fn normalize_handles_non_english_names() {
        assert_eq!(normalize_place("são paulo, brasil"), "São Paulo, Brasil");
        assert_eq!(normalize_place("münchen,bayern"), "München, Bayern");
        assert_eq!(normalize_place("ijmuiden"), "IJmuiden");
        assert_eq!(normalize_place("αθήνα"), "Αθήνα");
        // No case in the script: unchanged apart from spacing.
        assert_eq!(normalize_place(" 東京 , 日本 "), "東京, 日本");
        // A letter whose capital is two letters is left alone.
        assert_eq!(normalize_place("ßtadt"), "ßtadt");
    }

    #[test]
    fn normalize_preserves_intentional_casing() {
        for s in [
            "McAllen, Texas",
            "DeKalb, Illinois",
            "CHICAGO",
            "Frankfurt am Main",
            "la Paz",
            "van Buren, AR",
        ] {
            assert_eq!(normalize_place(s), s);
        }
        // Word-like codes are not upper-cased as the first segment.
        assert_eq!(normalize_place("in"), "In");
        assert_eq!(normalize_place("gary, in"), "Gary, IN");
        // Only the lower-case segment changes.
        assert_eq!(normalize_place("DeKalb, il"), "DeKalb, IL");
    }

    #[test]
    fn normalize_is_idempotent() {
        for s in [
            "  chicago ,  il , usa ",
            "st. louis, mo",
            "rio de janeiro",
            "o'fallon",
            "York,,England",
        ] {
            let once = normalize_place(s);
            assert_eq!(normalize_place(&once), once, "{s}");
        }
    }

    #[test]
    fn distinct_places_counts_birth_death_and_marriage_places() {
        let mut doc = TreeDocument::new();
        let a = doc
            .add_person(PersonData {
                birth_place: "Leeds".into(),
                death_place: " York ".into(),
                ..PersonData::named("A")
            })
            .unwrap();
        let b = doc
            .add_partner(
                a,
                PersonData {
                    birth_place: "York".into(),
                    ..PersonData::named("B")
                },
            )
            .unwrap();
        doc.set_marriage(
            a,
            b,
            MarriageData {
                date: "1900".into(),
                place: "York".into(),
            },
        )
        .unwrap();
        doc.add_person(PersonData::named("C")).unwrap();
        assert_eq!(
            doc.distinct_places(),
            vec![("York".to_owned(), 3), ("Leeds".to_owned(), 1)]
        );
        assert!(TreeDocument::new().distinct_places().is_empty());
    }

    fn texts(s: &[PlaceSuggestion]) -> Vec<&str> {
        s.iter().map(|s| s.text.as_str()).collect()
    }

    #[test]
    fn suggestions_rank_prefix_word_prefix_substring_then_frequency() {
        let tree = vec![
            ("Michigan City, Indiana".to_owned(), 5),
            ("Chicago Heights, Illinois".to_owned(), 1),
            ("Chicago, Illinois".to_owned(), 4),
            ("East Chicago, Indiana".to_owned(), 9),
        ];
        let s = suggest_places("chi", &tree, 4);
        assert_eq!(
            texts(&s),
            [
                "Chicago, Illinois",
                "Chicago Heights, Illinois",
                "East Chicago, Indiana",
                "Michigan City, Indiana",
            ]
        );
        assert_eq!(s[0].source, PlaceSource::Tree { count: 4 });
    }

    #[test]
    fn tree_places_come_before_gazetteer_and_dedupe_case_insensitively() {
        let tree = vec![(
            "chicago,  cook county,illinois, united states".to_owned(),
            2,
        )];
        let s = suggest_places("Chicago", &tree, 10);
        assert_eq!(s[0].text, "chicago,  cook county,illinois, united states");
        assert_eq!(s[0].source, PlaceSource::Tree { count: 2 });
        assert!(
            !texts(&s).contains(&"Chicago, Cook County, Illinois, United States"),
            "gazetteer duplicate of a tree place is dropped: {s:?}"
        );
        assert!(s[1..].iter().all(|s| s.source == PlaceSource::Gazetteer));

        // Gazetteer only, prefix matches alphabetically by name.
        let s = suggest_places("chica", &[], 3);
        assert_eq!(
            texts(&s),
            [
                "Chicago, Cook County, Illinois, United States",
                "Chicago Heights, Cook County, Illinois, United States",
                "East Chicago, Lake County, Indiana, United States",
            ]
        );
    }

    #[test]
    fn tree_spelling_variants_aggregate_counts_before_ranking() {
        let tree = vec![
            ("Leeds, England".to_owned(), 3),
            ("leeds,england".to_owned(), 1),
            ("LEEDS ,  ENGLAND".to_owned(), 2),
            ("Leicester, England".to_owned(), 5),
        ];
        let s = suggest_places("le", &tree, 10);
        // 3 + 1 + 2 = 6 beats Leicester's 5; the most frequent spelling shows.
        assert_eq!(s[0].text, "Leeds, England");
        assert_eq!(s[0].source, PlaceSource::Tree { count: 6 });
        assert_eq!(s[1].text, "Leicester, England");
        assert_eq!(
            s.iter()
                .filter(|s| s.text.eq_ignore_ascii_case("leeds, england"))
                .count(),
            1,
            "variants and the gazetteer entry are merged: {s:?}"
        );
        // Order of the input does not change the representative.
        let mut reversed = tree.clone();
        reversed.reverse();
        assert_eq!(suggest_places("le", &reversed, 10), s);
        // Equal counts: the smallest spelling is the representative.
        let tie = vec![("york".to_owned(), 1), ("York".to_owned(), 1)];
        assert_eq!(suggest_places("yo", &tie, 1)[0].text, "York");
        assert_eq!(
            suggest_places("yo", &tie, 1)[0].source,
            PlaceSource::Tree { count: 2 }
        );
    }

    #[test]
    fn suggestions_skip_empty_query_exact_match_and_respect_limit() {
        let tree = vec![("Leeds".to_owned(), 1)];
        assert!(suggest_places("", &tree, 5).is_empty());
        assert!(suggest_places("  , ", &tree, 5).is_empty());
        assert!(suggest_places("lee", &tree, 0).is_empty());
        assert!(!texts(&suggest_places("leeds", &tree, 5)).contains(&"Leeds"));
        assert_eq!(suggest_places("e", &[], 3).len(), 3);
        assert!(suggest_places("zzqx", &tree, 5).is_empty());
        // Spacing in the query is ignored.
        assert_eq!(
            texts(&suggest_places("new  york ,", &[], 2)),
            [
                "New York, United States",
                "New York City, New York, United States"
            ]
        );
    }

    #[test]
    fn gazetteer_entries_are_normalized_and_unique() {
        let mut keys = HashSet::new();
        for p in gazetteer() {
            assert_eq!(normalize_place(p), p, "gazetteer entry is normalised");
            assert!(keys.insert(match_key(p)), "duplicate gazetteer entry {p}");
        }
    }

    #[test]
    fn gazetteer_uses_full_jurisdictions() {
        let all: HashSet<&str> = gazetteer().collect();
        assert!(all.len() > 3000, "thousands of places: {}", all.len());
        for p in [
            "Chicago, Cook County, Illinois, United States",
            "London, Greater London, England, United Kingdom",
            "Toronto, Ontario, Canada",
            "Washington, District of Columbia, United States",
            "New Orleans, Orleans Parish, Louisiana, United States",
            "Baltimore, Maryland, United States",
            "Dublin, County Dublin, Ireland",
            "Munich, Bavaria, Germany",
            "Sydney, New South Wales, Australia",
            "Cork, County Cork, Ireland",
            "Prussia",
        ] {
            assert!(all.contains(p), "missing {p}");
        }
        // No postal abbreviations: every part is a full name.
        for p in &all {
            for part in p.split(", ") {
                assert!(
                    !(part.len() <= 3 && part.chars().all(|c| c.is_ascii_uppercase())),
                    "abbreviated part in {p}"
                );
            }
        }
    }

    #[test]
    fn gazetteer_covers_every_us_state_and_canadian_province() {
        let all: HashSet<&str> = gazetteer().collect();
        let states = ABBREVIATIONS
            .iter()
            .take_while(|(code, _)| *code != "ab")
            .map(|(_, name)| *name)
            .collect::<HashSet<_>>();
        assert_eq!(states.len(), 52, "50 states, DC and Puerto Rico");
        let provinces = [
            "Alberta",
            "British Columbia",
            "Manitoba",
            "New Brunswick",
            "Newfoundland and Labrador",
            "Northwest Territories",
            "Nova Scotia",
            "Nunavut",
            "Ontario",
            "Prince Edward Island",
            "Quebec",
            "Saskatchewan",
            "Yukon",
        ];
        for state in states {
            let state = normalize_place(state).replace(" Of ", " of ");
            let entry = format!("{state}, United States");
            assert!(all.contains(entry.as_str()), "missing {entry}");
            let cities = all
                .iter()
                .filter(|p| p.ends_with(&format!(", {entry}")))
                .count();
            assert!(cities >= 2, "{entry} has places within it");
        }
        for province in provinces {
            let entry = format!("{province}, Canada");
            assert!(all.contains(entry.as_str()), "missing {entry}");
        }
    }

    #[test]
    fn gazetteer_parser_expands_and_rejects_malformed_lines() {
        let data = "# c\n@Land\n: Capital\n=North\nShire: A, B\nWold:\n=\n: Port\n";
        assert_eq!(
            parse_gazetteer(data).unwrap(),
            [
                "Land",
                "Capital, Land",
                "North, Land",
                "Shire, North, Land",
                "A, Shire, North, Land",
                "B, Shire, North, Land",
                "Wold, North, Land",
                "Port, Land",
            ]
        );
        for bad in [
            "=North",
            ": City",
            "@Land\nno colon",
            "@Land\n: A,, B",
            "@Land\n:",
            "@",
        ] {
            assert!(parse_gazetteer(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn part_by_part_queries_and_postal_abbreviations_match() {
        let first = |q: &str| suggest_places(q, &[], 1)[0].text.clone();
        assert_eq!(
            first("chicago, il"),
            "Chicago, Cook County, Illinois, United States"
        );
        assert_eq!(
            first("springfield, il"),
            "Springfield, Sangamon County, Illinois, United States"
        );
        assert_eq!(
            first("springfield, ma"),
            "Springfield, Hampden County, Massachusetts, United States"
        );
        assert_eq!(first("toronto, on"), "Toronto, Ontario, Canada");
        assert_eq!(
            first("london, uk"),
            "London, Greater London, England, United Kingdom"
        );
        // A lone abbreviation lists the state before its counties and cities.
        assert_eq!(first("tx"), "Texas, United States");
        // Name matches still rank above part-by-part ones.
        let s = suggest_places("london", &[], 2);
        assert_eq!(
            texts(&s),
            [
                "London, Greater London, England, United Kingdom",
                "London, Ontario, Canada"
            ]
        );
        // Parts must match in order.
        assert!(suggest_places("illinois, chicago", &[], 5).is_empty());
        // Tree places match part by part too.
        let tree = vec![("Gary, Lake, Indiana, USA".to_owned(), 1)];
        assert_eq!(
            suggest_places("gary, in", &tree, 1)[0].text,
            "Gary, Lake, Indiana, USA"
        );
    }

    #[test]
    fn misspelled_places_fall_back_to_fuzzy_matches() {
        let first = |q: &str| suggest_places(q, &[], 1)[0].text.clone();
        let s = suggest_places("Chicgao", &[], 4);
        assert_eq!(
            texts(&s),
            [
                "Chicago, Cook County, Illinois, United States",
                "Chicago Heights, Cook County, Illinois, United States",
                "East Chicago, Lake County, Indiana, United States",
                "Chico, Butte County, California, United States",
            ],
            "own name first, then a word of it, then two typos"
        );
        assert!(s.iter().all(|s| s.source == PlaceSource::Gazetteer));
        assert_eq!(
            texts(&suggest_places("Springfeild, il", &[], 5)),
            ["Springfield, Sangamon County, Illinois, United States"]
        );
        assert_eq!(
            first("springfeild, mass"),
            "Springfield, Hampden County, Massachusetts, United States"
        );
        // A broader part: the state itself, then its counties.
        let s = suggest_places("Illnois", &[], 3);
        assert_eq!(
            texts(&s),
            [
                "Illinois, United States",
                "Adams County, Illinois, United States",
                "Champaign County, Illinois, United States",
            ]
        );
        assert_eq!(first("toronot, on"), "Toronto, Ontario, Canada");
        assert_eq!(
            first("londno"),
            "London, Greater London, England, United Kingdom"
        );
        // From six letters a mistyped start matches while typing on.
        assert_eq!(
            first("chicgo"),
            "Chicago, Cook County, Illinois, United States"
        );
        assert_eq!(
            first("philadelpia, pa"),
            "Philadelphia, Philadelphia County, Pennsylvania, United States"
        );
    }

    #[test]
    fn fuzzy_matches_rank_after_exact_ones_and_only_fill_free_slots() {
        // Every exact match of "chica" comes before the first fuzzy one
        // ("Chico" is one typo away).
        let s = suggest_places("chica", &[], 50);
        let exact = s
            .iter()
            .take_while(|s| s.text.to_lowercase().contains("chica"))
            .count();
        assert!(exact > 0 && exact < s.len(), "{s:?}");
        assert!(s[exact..]
            .iter()
            .all(|s| !s.text.to_lowercase().contains("chica")));
        assert!(texts(&s[exact..]).contains(&"Chico, Butte County, California, United States"));
        // A query with a few exact matches keeps them first, then typos.
        let tree = vec![
            ("Chicgao Ridge, Illinois".to_owned(), 1),
            ("Chicago, Illinois".to_owned(), 3),
        ];
        let s = suggest_places("chicgao", &tree, 10);
        assert_eq!(s[0].text, "Chicgao Ridge, Illinois", "exact tree match");
        assert_eq!(s[0].source, PlaceSource::Tree { count: 1 });
        assert_eq!(s[1].text, "Chicago, Illinois", "fuzzy tree match");
        assert_eq!(s[1].source, PlaceSource::Tree { count: 3 });
        assert_eq!(
            s[2].text, "Chicago, Cook County, Illinois, United States",
            "then fuzzy gazetteer matches"
        );
        // A full list of exact matches leaves no room for fuzzy ones.
        let s = suggest_places("chicgao", &tree, 1);
        assert_eq!(texts(&s), ["Chicgao Ridge, Illinois"]);
        // Fuzzy tree places dedupe with the gazetteer too.
        let tree = vec![(
            "chicago, cook county, illinois, united states".to_owned(),
            2,
        )];
        let s = suggest_places("chicgao", &tree, 10);
        assert_eq!(s[0].source, PlaceSource::Tree { count: 2 });
        assert!(!texts(&s).contains(&"Chicago, Cook County, Illinois, United States"));
    }

    #[test]
    fn fuzzy_place_matching_stays_conservative() {
        for q in ["chix", "xhic", "zzqx", "chcgo", "abc", "lnd", "hicgo"] {
            assert!(
                suggest_places(q, &[], 5).is_empty(),
                "{q:?}: {:?}",
                suggest_places(q, &[], 5)
            );
        }
        // Too many typos.
        assert!(suggest_places("chxyzgo", &[], 5).is_empty());
        // Short parts must still match exactly: "xx" is no abbreviation.
        assert!(suggest_places("springfeild, xx", &[], 5).is_empty());
        // Parts must match in order, even with typos.
        assert!(suggest_places("illnois, chicgao", &[], 5).is_empty());
        assert_eq!(fuzzy_match("chicago, illinois", "chicago"), None, "exact");
        assert_eq!(
            fuzzy_match("chicago, cook county, illinois", "chicgao, il"),
            Some((1, FuzzyHit::Name))
        );
        assert_eq!(
            fuzzy_match("east chicago, indiana", "chicgao"),
            Some((1, FuzzyHit::NameWord))
        );
        assert_eq!(
            fuzzy_match("chicago, illinois", "chicagx"),
            Some((1, FuzzyHit::Name))
        );
        assert_eq!(
            fuzzy_match("chicago heights, illinois", "chicagx"),
            Some((1, FuzzyHit::NameWord))
        );
        assert_eq!(
            fuzzy_match("chicopee, massachusetts", "chicoep"),
            Some((1, FuzzyHit::NamePrefix))
        );
        assert_eq!(
            fuzzy_match("cook county, illinois", "illnois"),
            Some((1, FuzzyHit::Jurisdiction))
        );
    }

    #[test]
    fn long_fuzzy_queries_may_mistype_the_first_letter() {
        let first = |q: &str| suggest_places(q, &[], 1)[0].text.clone();
        assert_eq!(
            first("hicgao"),
            "Chicago, Cook County, Illinois, United States"
        );
        assert_eq!(
            first("xhicago"),
            "Chicago, Cook County, Illinois, United States"
        );
        assert_eq!(first("llinois"), "Illinois, United States");
        assert_eq!(
            first("pringfield, il"),
            "Springfield, Sangamon County, Illinois, United States"
        );
        // Under six letters the first letter must be right.
        assert!(suggest_places("hicgo", &[], 5).is_empty());
    }

    #[test]
    fn fuzzy_parts_align_at_the_lowest_total_cost() {
        // A greedy match would spend two typos on "springfeld" and miss
        // the exact "springfield" part right after it.
        assert_eq!(
            fuzzy_match("springfeld, springfield, illinois", "springfiel, illnois"),
            Some((1, FuzzyHit::Jurisdiction))
        );
        assert_eq!(
            fuzzy_match("springfelt, illinois", "springfiel, illnois"),
            Some((3, FuzzyHit::Name))
        );
        // Repeated and similar jurisdictions: the cheaper alignment ranks
        // first even though the other place is used more often.
        let tree = vec![
            ("Springfelt, Illinois".to_owned(), 9),
            ("Springfeld, Springfield, Illinois".to_owned(), 1),
        ];
        let s = suggest_places("springfiel, illnois", &tree, 2);
        assert_eq!(
            texts(&s),
            ["Springfeld, Springfield, Illinois", "Springfelt, Illinois"]
        );
        // Same name at two levels: each query part takes its own level.
        assert_eq!(
            fuzzy_match("new york, new york, united states", "nwe york, new yrok"),
            Some((2, FuzzyHit::Name))
        );
        assert_eq!(
            fuzzy_match("new york, united states", "nwe york, new yrok"),
            None,
            "one level cannot serve two parts"
        );
        // More query parts than candidate parts never match.
        assert_eq!(fuzzy_match("chicago", "chicgao, il"), None);
    }

    #[test]
    fn oversized_queries_skip_fuzzy_matching() {
        assert!(fuzzy_query_ok("chicgao, cook county, il"));
        let at_most = ["chicgao"; MAX_FUZZY_PARTS].join(", ");
        assert!(fuzzy_query_ok(&at_most));
        let too_many = ["chicgao"; MAX_FUZZY_PARTS + 1].join(", ");
        assert!(!fuzzy_query_ok(&too_many));
        let too_long = "chicgao".repeat(10);
        assert!(!fuzzy_query_ok(&too_long));
        assert!(suggest_places(&too_long, &[], 5).is_empty());
        assert_eq!(
            part_typos("chicago", &too_long.chars().collect::<Vec<_>>(), 2),
            None
        );
        // Huge pasted text returns quickly and suggests nothing.
        let pasted = "chicago illinois ".repeat(20_000);
        assert!(suggest_places(&pasted, &[], 8).is_empty());
        let pasted = "chicgao, ".repeat(20_000);
        assert!(suggest_places(&pasted, &[], 8).is_empty());
    }

    #[test]
    fn indexed_search_finds_exactly_what_a_full_scan_finds() {
        let index = PlaceIndex::with_base([PlaceRecord {
            text: "Istanbul, Turkey".to_owned(),
            aliases: vec![
                "Constantinople".to_owned(),
                "Bytown, Canada West".to_owned(),
            ],
            pack: None,
        }]);
        let queries = [
            "s",
            "spring",
            "springfield, il",
            "il",
            "us",
            "gb",
            "chicago, il",
            "york",
            "ork",
            "new y",
            "county",
            "dublin, ireland",
            "constant",
            "bytown, can",
            "chicgao",
            "illnois",
            "springfeild, il",
            "constantinopel",
            "hicgao",
            "x",
            "st.",
            "-on",
            "upon",
            "gdańsk",
            "münchen",
            "zürich",
            "turkey",
            // Typos in a word, at a part's start, in a later part, with
            // repeated letters, and inside a word (TASK-0125 filters).
            "springfiel",
            "sprngfield, illinois",
            "chicago, ilinois",
            "manchster",
            "anchester",
            "aabama",
            "alabma, united states",
            "nwe york",
            "yrok",
            "kent, englnd",
            "ingfield",
            "ancouver",
            "cook county, illinois",
        ];
        for q in queries {
            let q = match_key(q);
            let seen = HashSet::from([q.clone()]);
            fn top<'a>(
                hits: &HashMap<usize, Hit<'a, MatchKind>>,
            ) -> Vec<(MatchKind, usize, &'a str, usize, usize)> {
                let mut v: Vec<_> = hits
                    .iter()
                    .map(|(&e, &(kind, _, depth, name, key))| (kind, depth, name, e, key))
                    .collect();
                v.sort_unstable();
                v.truncate(8);
                v
            }
            let full = index.exact_matches(&q, &seen, usize::MAX);
            assert_eq!(top(&index.exact_matches(&q, &seen, 8)), top(&full), "{q}");
            // The substring scan's filter never drops a match.
            let brute: HashSet<usize> = index
                .keys
                .iter()
                .filter(|k| {
                    !seen.contains(&index.entries[k.entry as usize].key)
                        && match_kind(&k.key, &q).is_some()
                })
                .map(|k| k.entry as usize)
                .collect();
            assert_eq!(full.keys().copied().collect::<HashSet<_>>(), brute, "{q}");
            // The letter pre-filter never drops a typo match.
            let fuzzy = index.fuzzy_matches(&q, &seen, &full);
            let brute: HashSet<usize> = index
                .keys
                .iter()
                .filter(|k| {
                    let e = k.entry as usize;
                    !full.contains_key(&e) && fuzzy_match(&k.key, &q).is_some()
                })
                .map(|k| k.entry as usize)
                .collect();
            assert_eq!(fuzzy.keys().copied().collect::<HashSet<_>>(), brute, "{q}");
        }
    }

    fn pack_record(text: &str, kind: &str, aliases: &[&str]) -> PlaceRecord {
        PlaceRecord {
            text: text.to_owned(),
            aliases: aliases.iter().map(|a| (*a).to_owned()).collect(),
            pack: Some(Arc::new(PackPlace {
                pack_id: "places".into(),
                pack_name: "Places".into(),
                kind: Some(kind.to_owned()),
                coordinates: None,
                aliases: Vec::new(),
                note: None,
            })),
        }
    }

    #[test]
    fn county_less_pack_place_merges_into_county_qualified_place() {
        // The base gazetteer has "Tyler, Smith County, Texas, United States".
        let index = PlaceIndex::with_base([
            pack_record("Tyler, Texas, United States", "city", &["Tylerton"]),
            pack_record("Tyler, Minnesota, United States", "city", &[]),
        ]);
        let texts: Vec<&str> = index.texts().collect();
        let tylers: Vec<&str> = texts
            .iter()
            .copied()
            .filter(|t| t.starts_with("Tyler,") && t.contains("Texas"))
            .collect();
        assert_eq!(
            tylers,
            ["Tyler, Smith County, Texas, United States"],
            "listed once"
        );
        // The merged place keeps the pack details and aliases.
        let pack = index
            .pack_place("Tyler, Smith County, Texas, United States")
            .expect("pack details kept");
        assert_eq!(pack.kind.as_deref(), Some("city"));
        assert_eq!(index.pack_len(), 2);
        let s = suggest_places_with("tylerton", &[], &index, 5);
        assert_eq!(s[0].text, "Tyler, Smith County, Texas, United States");
        assert_eq!(s[0].matched_alias.as_deref(), Some("Tylerton"));
        let s = suggest_places_with("tyler, tx", &[], &index, 8);
        assert_eq!(
            s.iter().filter(|s| s.text.contains("Texas")).count(),
            1,
            "{s:?}"
        );
        // No county-qualified counterpart: kept as the pack wrote it.
        assert!(texts.contains(&"Tyler, Minnesota, United States"));
    }

    fn plain_record(text: &str, aliases: &[&str]) -> PlaceRecord {
        PlaceRecord {
            text: text.to_owned(),
            aliases: aliases.iter().map(|a| (*a).to_owned()).collect(),
            pack: None,
        }
    }

    /// The folded pack place and the fuller plain place keep each other's
    /// metadata whichever is indexed first.
    #[test]
    fn folded_pack_place_merges_metadata_in_either_order() {
        let fuller = "Tyler, Smith County, Texas, United States";
        let pack = || pack_record("Tyler, Texas, United States", "city", &["Tylerton"]);
        let plain = || plain_record(fuller, &["Rose City", "Tylerton"]);
        for (name, records) in [
            ("fuller plain place first", vec![plain(), pack()]),
            ("pack place first", vec![pack(), plain()]),
        ] {
            let index = PlaceIndex::new(records);
            assert_eq!(index.texts().collect::<Vec<_>>(), [fuller], "{name}");
            assert_eq!(index.pack_len(), 1, "{name}");
            let details = index.pack_place(fuller).expect(name);
            assert_eq!(details.kind.as_deref(), Some("city"), "{name}");
            assert_eq!(&*details.pack_id, "places", "{name}");
            for (query, alias) in [("tylerton", "Tylerton"), ("rose city", "Rose City")] {
                let s = suggest_places_with(query, &[], &index, 5);
                assert_eq!(s.len(), 1, "{name}: {query} once: {s:?}");
                assert_eq!(s[0].text, fuller, "{name}: {query}");
                assert_eq!(s[0].matched_alias.as_deref(), Some(alias), "{name}");
                assert_eq!(s[0].source, PlaceSource::Pack, "{name}: {query}");
            }
        }
    }

    /// Equal places merge the same way: the first pack details win and
    /// aliases are united.
    #[test]
    fn equal_places_merge_aliases_and_first_pack_details() {
        let index = PlaceIndex::new([
            plain_record("Bytown, Canada", &["Old Bytown"]),
            pack_record("bytown,  canada", "town", &["Ottawa Village"]),
            pack_record("Bytown, Canada", "city", &[]),
        ]);
        assert_eq!(index.texts().collect::<Vec<_>>(), ["Bytown, Canada"]);
        assert_eq!(
            index.pack_place("Bytown, Canada").unwrap().kind.as_deref(),
            Some("town")
        );
        for query in ["old bytown", "ottawa village"] {
            let s = suggest_places_with(query, &[], &index, 5);
            assert_eq!(s.len(), 1, "{query}: {s:?}");
            assert_eq!(s[0].text, "Bytown, Canada");
        }
    }

    #[test]
    fn ambiguous_county_qualification_keeps_the_pack_place() {
        let index = PlaceIndex::new([
            pack_record("Springfield, Ohio, United States", "city", &[]),
            PlaceRecord {
                text: "Springfield, Clark County, Ohio, United States".to_owned(),
                aliases: Vec::new(),
                pack: None,
            },
            PlaceRecord {
                text: "Springfield, Summit County, Ohio, United States".to_owned(),
                aliases: Vec::new(),
                pack: None,
            },
            // Only pack places are merged, and only 3+ part ones.
            PlaceRecord {
                text: "Dayton, Ohio, United States".to_owned(),
                aliases: Vec::new(),
                pack: None,
            },
            PlaceRecord {
                text: "Dayton, Montgomery County, Ohio, United States".to_owned(),
                aliases: Vec::new(),
                pack: None,
            },
        ]);
        assert_eq!(
            index.texts().collect::<Vec<_>>(),
            [
                "Springfield, Ohio, United States",
                "Springfield, Clark County, Ohio, United States",
                "Springfield, Summit County, Ohio, United States",
                "Dayton, Ohio, United States",
                "Dayton, Montgomery County, Ohio, United States",
            ]
        );
    }
}
