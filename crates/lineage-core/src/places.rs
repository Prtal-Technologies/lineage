//! Place names: conservative normalisation, the distinct places already
//! used in a tree, and offline autocomplete suggestions drawn from those
//! places and an embedded gazetteer of a few thousand places written in
//! full genealogical jurisdictions ("Chicago, Cook County, Illinois,
//! United States").
//!
//! Everything here is pure Rust with no I/O; the gazetteer is compiled in
//! (`gazetteer.txt`), so suggestions work offline and deterministically.

use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;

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
}

/// One autocomplete suggestion for a place field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaceSuggestion {
    pub text: String,
    pub source: PlaceSource,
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
    let first = *query.first()?;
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
    for (word, how) in words {
        let chars: Vec<char> = word.chars().collect();
        if chars.len() < fuzzy::MIN_FUZZY_LEN || (!long && chars.first() != Some(&first)) {
            continue;
        }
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

/// Up to `limit` suggestions for a place field containing `query`.
///
/// Places already in the tree (`tree_places`, as from
/// [`TreeDocument::distinct_places`]) come first, then gazetteer entries.
/// Within each group a match at the start beats one at the start of a
/// later word, which beats a part-by-part match (`"chicago, il"`), which
/// beats one inside a word; tree places then rank by frequency and
/// gazetteer places by name, then by curation order (for part-by-part and
/// inner matches, broader jurisdictions first). Matching ignores
/// case and spacing; entries that differ only by case or spacing are
/// listed once: tree spellings are merged with their counts summed, shown
/// as the most frequent spelling, and a gazetteer entry matching a tree
/// place is dropped. An entry equal to the query itself is left out. An
/// empty query suggests nothing.
///
/// When those matches number fewer than `limit` (and the query is not
/// oversized), places that match with a few typos ([`fuzzy_match`]: `"chicgao"`, `"springfeild, il"`,
/// `"illnois"`) fill the remaining slots, after every other match: tree
/// places first, each group ranked by fewest typos, then by a hit on the
/// place's own name over a word of it, its start, or a broader part, then
/// as above (frequency for tree places; for the gazetteer, broader
/// jurisdictions first when a broader part matched, then name).
pub fn suggest_places(
    query: &str,
    tree_places: &[(String, usize)],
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

    // Name matches list alphabetically by the place's own name; looser
    // matches put broader jurisdictions first ("tx" → Texas, then cities).
    let mut gazetteer: Vec<(MatchKind, usize, &str, usize, &str)> = Vec::new();
    for (index, entry) in gazetteer_entries().iter().enumerate() {
        if let Some(kind) = match_kind(&entry.key, &query) {
            if !seen.contains(&entry.key) {
                let depth = if kind >= MatchKind::Segments {
                    entry.depth
                } else {
                    0
                };
                gazetteer.push((kind, depth, entry.name(), index, &entry.text));
            }
        }
    }
    gazetteer.sort_unstable();

    // Typo-tolerant fallback, only when the exact matches leave room.
    // (typos and hit, count, text) and (typos and hit, depth, name,
    // curation index, text), like the exact groups above.
    let mut fuzzy_tree: Vec<(FuzzyRank, usize, &str)> = Vec::new();
    let mut fuzzy_gazetteer: Vec<(FuzzyRank, usize, &str, usize, &str)> = Vec::new();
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
        for (index, entry) in gazetteer_entries().iter().enumerate() {
            if seen.contains(&entry.key) || match_kind(&entry.key, &query).is_some() {
                continue;
            }
            if let Some(rank) = fuzzy_match(&entry.key, &query) {
                let depth = if rank.1 == FuzzyHit::Jurisdiction {
                    entry.depth
                } else {
                    0
                };
                fuzzy_gazetteer.push((rank, depth, entry.name(), index, &entry.text));
            }
        }
        fuzzy_gazetteer.sort_unstable();
    }

    tree.into_iter()
        .map(|(_, count, text)| PlaceSuggestion {
            text: text.to_owned(),
            source: PlaceSource::Tree { count },
        })
        .chain(gazetteer.into_iter().map(|(.., text)| PlaceSuggestion {
            text: text.to_owned(),
            source: PlaceSource::Gazetteer,
        }))
        .chain(
            fuzzy_tree
                .into_iter()
                .map(|(_, count, text)| PlaceSuggestion {
                    text: text.to_owned(),
                    source: PlaceSource::Tree { count },
                }),
        )
        .chain(
            fuzzy_gazetteer
                .into_iter()
                .map(|(.., text)| PlaceSuggestion {
                    text: text.to_owned(),
                    source: PlaceSource::Gazetteer,
                }),
        )
        .take(limit)
        .collect()
}

/// The embedded gazetteer source; see the format notes at its top.
const GAZETTEER_DATA: &str = include_str!("gazetteer.txt");

/// One gazetteer place with its precomputed match key.
struct GazetteerEntry {
    text: String,
    key: String,
    /// Byte length of the first part of `key` (the place's own name).
    name_len: usize,
    /// Number of jurisdiction levels (1 for a country).
    depth: usize,
}

impl GazetteerEntry {
    fn name(&self) -> &str {
        &self.key[..self.name_len]
    }
}

fn gazetteer_entries() -> &'static [GazetteerEntry] {
    static ENTRIES: LazyLock<Vec<GazetteerEntry>> = LazyLock::new(|| {
        parse_gazetteer(GAZETTEER_DATA)
            .expect("embedded gazetteer is well-formed")
            .into_iter()
            .map(|text| {
                let key = match_key(&text);
                let name_len = key.find(", ").unwrap_or(key.len());
                let depth = key.matches(", ").count() + 1;
                GazetteerEntry {
                    text,
                    key,
                    name_len,
                    depth,
                }
            })
            .collect()
    });
    &ENTRIES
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
    gazetteer_entries().iter().map(|e| e.text.as_str())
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
}
