//! Place names: conservative normalisation, the distinct places already
//! used in a tree, and offline autocomplete suggestions drawn from those
//! places and a small embedded gazetteer.
//!
//! Everything here is pure Rust with no I/O; the gazetteer is a compiled-in
//! list, so suggestions work offline and deterministically.

use std::collections::{BTreeMap, HashSet};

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
    found
}

/// Up to `limit` suggestions for a place field containing `query`.
///
/// Places already in the tree (`tree_places`, as from
/// [`TreeDocument::distinct_places`]) come first, then gazetteer entries.
/// Within each group a match at the start beats one at the start of a
/// later word, which beats one inside a word; tree places then rank by
/// frequency. Matching ignores case and spacing; entries that differ only
/// by case or spacing are listed once: tree spellings are merged with
/// their counts summed, shown as the most frequent spelling, and a
/// gazetteer entry matching a tree place is dropped. An
/// entry equal to the query itself is left out. An empty query suggests
/// nothing.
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
    for (key, (total, _, place)) in grouped {
        if let Some(kind) = match_kind(&key, &query) {
            if seen.insert(key) {
                tree.push((kind, total, place));
            }
        }
    }
    tree.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)).then(a.2.cmp(b.2)));

    let mut gazetteer: Vec<(MatchKind, &str)> = Vec::new();
    for &place in GAZETTEER {
        let key = match_key(place);
        if let Some(kind) = match_kind(&key, &query) {
            if seen.insert(key) {
                gazetteer.push((kind, place));
            }
        }
    }
    gazetteer.sort();

    tree.into_iter()
        .map(|(_, count, text)| PlaceSuggestion {
            text: text.to_owned(),
            source: PlaceSource::Tree { count },
        })
        .chain(gazetteer.into_iter().map(|(_, text)| PlaceSuggestion {
            text: text.to_owned(),
            source: PlaceSource::Gazetteer,
        }))
        .take(limit)
        .collect()
}

/// Compact offline gazetteer: countries, US states, Canadian provinces and
/// territories, Australian states, and major cities, written most-specific
/// first as genealogy software conventionally records places.
pub const GAZETTEER: &[&str] = &[
    // Countries and constituent countries.
    "Argentina",
    "Australia",
    "Austria",
    "Belarus",
    "Belgium",
    "Brazil",
    "Canada",
    "Chile",
    "China",
    "Colombia",
    "Croatia",
    "Cuba",
    "Czech Republic",
    "Denmark",
    "Egypt",
    "England",
    "Estonia",
    "Finland",
    "France",
    "Germany",
    "Greece",
    "Hungary",
    "Iceland",
    "India",
    "Indonesia",
    "Iran",
    "Ireland",
    "Israel",
    "Italy",
    "Jamaica",
    "Japan",
    "Kenya",
    "Latvia",
    "Lebanon",
    "Lithuania",
    "Luxembourg",
    "Mexico",
    "Netherlands",
    "New Zealand",
    "Nigeria",
    "Northern Ireland",
    "Norway",
    "Pakistan",
    "Peru",
    "Philippines",
    "Poland",
    "Portugal",
    "Puerto Rico",
    "Romania",
    "Russia",
    "Scotland",
    "Serbia",
    "Slovakia",
    "South Africa",
    "South Korea",
    "Spain",
    "Sweden",
    "Switzerland",
    "Syria",
    "Turkey",
    "Ukraine",
    "United Kingdom",
    "United States",
    "USA",
    "Venezuela",
    "Vietnam",
    "Wales",
    // US states and DC.
    "Alabama, USA",
    "Alaska, USA",
    "Arizona, USA",
    "Arkansas, USA",
    "California, USA",
    "Colorado, USA",
    "Connecticut, USA",
    "Delaware, USA",
    "District of Columbia, USA",
    "Florida, USA",
    "Georgia, USA",
    "Hawaii, USA",
    "Idaho, USA",
    "Illinois, USA",
    "Indiana, USA",
    "Iowa, USA",
    "Kansas, USA",
    "Kentucky, USA",
    "Louisiana, USA",
    "Maine, USA",
    "Maryland, USA",
    "Massachusetts, USA",
    "Michigan, USA",
    "Minnesota, USA",
    "Mississippi, USA",
    "Missouri, USA",
    "Montana, USA",
    "Nebraska, USA",
    "Nevada, USA",
    "New Hampshire, USA",
    "New Jersey, USA",
    "New Mexico, USA",
    "New York, USA",
    "North Carolina, USA",
    "North Dakota, USA",
    "Ohio, USA",
    "Oklahoma, USA",
    "Oregon, USA",
    "Pennsylvania, USA",
    "Rhode Island, USA",
    "South Carolina, USA",
    "South Dakota, USA",
    "Tennessee, USA",
    "Texas, USA",
    "Utah, USA",
    "Vermont, USA",
    "Virginia, USA",
    "Washington, USA",
    "West Virginia, USA",
    "Wisconsin, USA",
    "Wyoming, USA",
    // Canadian provinces and territories.
    "Alberta, Canada",
    "British Columbia, Canada",
    "Manitoba, Canada",
    "New Brunswick, Canada",
    "Newfoundland and Labrador, Canada",
    "Northwest Territories, Canada",
    "Nova Scotia, Canada",
    "Nunavut, Canada",
    "Ontario, Canada",
    "Prince Edward Island, Canada",
    "Quebec, Canada",
    "Saskatchewan, Canada",
    "Yukon, Canada",
    // Australian states and regions of the British Isles.
    "New South Wales, Australia",
    "Queensland, Australia",
    "South Australia, Australia",
    "Tasmania, Australia",
    "Victoria, Australia",
    "Western Australia, Australia",
    "Cornwall, England",
    "Devon, England",
    "Kent, England",
    "Lancashire, England",
    "Yorkshire, England",
    // North American cities.
    "Atlanta, Georgia, USA",
    "Baltimore, Maryland, USA",
    "Boston, Massachusetts, USA",
    "Brooklyn, New York, USA",
    "Buffalo, New York, USA",
    "Charleston, South Carolina, USA",
    "Chicago, Illinois, USA",
    "Cincinnati, Ohio, USA",
    "Cleveland, Ohio, USA",
    "Dallas, Texas, USA",
    "Denver, Colorado, USA",
    "Detroit, Michigan, USA",
    "Hartford, Connecticut, USA",
    "Honolulu, Hawaii, USA",
    "Houston, Texas, USA",
    "Indianapolis, Indiana, USA",
    "Kansas City, Missouri, USA",
    "Los Angeles, California, USA",
    "Louisville, Kentucky, USA",
    "Miami, Florida, USA",
    "Milwaukee, Wisconsin, USA",
    "Minneapolis, Minnesota, USA",
    "Nashville, Tennessee, USA",
    "New Orleans, Louisiana, USA",
    "New York City, New York, USA",
    "Philadelphia, Pennsylvania, USA",
    "Phoenix, Arizona, USA",
    "Pittsburgh, Pennsylvania, USA",
    "Portland, Oregon, USA",
    "Providence, Rhode Island, USA",
    "Richmond, Virginia, USA",
    "Salt Lake City, Utah, USA",
    "San Antonio, Texas, USA",
    "San Francisco, California, USA",
    "Seattle, Washington, USA",
    "St. Louis, Missouri, USA",
    "Washington, District of Columbia, USA",
    "Calgary, Alberta, Canada",
    "Edmonton, Alberta, Canada",
    "Halifax, Nova Scotia, Canada",
    "Montreal, Quebec, Canada",
    "Ottawa, Ontario, Canada",
    "Quebec City, Quebec, Canada",
    "Toronto, Ontario, Canada",
    "Vancouver, British Columbia, Canada",
    "Winnipeg, Manitoba, Canada",
    "Guadalajara, Mexico",
    "Havana, Cuba",
    "Kingston, Jamaica",
    "Mexico City, Mexico",
    "San Juan, Puerto Rico",
    // British Isles cities.
    "Aberdeen, Scotland",
    "Belfast, Northern Ireland",
    "Birmingham, England",
    "Bristol, England",
    "Cardiff, Wales",
    "Cork, Ireland",
    "Dublin, Ireland",
    "Edinburgh, Scotland",
    "Galway, Ireland",
    "Glasgow, Scotland",
    "Leeds, England",
    "Limerick, Ireland",
    "Liverpool, England",
    "London, England",
    "Manchester, England",
    "Newcastle upon Tyne, England",
    "Sheffield, England",
    "Swansea, Wales",
    "York, England",
    // European cities.
    "Amsterdam, Netherlands",
    "Antwerp, Belgium",
    "Athens, Greece",
    "Barcelona, Spain",
    "Bergen, Norway",
    "Berlin, Germany",
    "Brussels, Belgium",
    "Bucharest, Romania",
    "Budapest, Hungary",
    "Cologne, Germany",
    "Copenhagen, Denmark",
    "Florence, Italy",
    "Frankfurt am Main, Germany",
    "Geneva, Switzerland",
    "Gothenburg, Sweden",
    "Hamburg, Germany",
    "Helsinki, Finland",
    "Istanbul, Turkey",
    "Kraków, Poland",
    "Kyiv, Ukraine",
    "Lisbon, Portugal",
    "Lviv, Ukraine",
    "Lyon, France",
    "Madrid, Spain",
    "Marseille, France",
    "Milan, Italy",
    "Minsk, Belarus",
    "Moscow, Russia",
    "Munich, Germany",
    "Naples, Italy",
    "Odesa, Ukraine",
    "Oslo, Norway",
    "Palermo, Italy",
    "Paris, France",
    "Porto, Portugal",
    "Prague, Czech Republic",
    "Reykjavík, Iceland",
    "Riga, Latvia",
    "Rome, Italy",
    "Rotterdam, Netherlands",
    "Saint Petersburg, Russia",
    "Stockholm, Sweden",
    "Venice, Italy",
    "Vienna, Austria",
    "Vilnius, Lithuania",
    "Warsaw, Poland",
    "Zürich, Switzerland",
    // Cities elsewhere.
    "Adelaide, South Australia, Australia",
    "Auckland, New Zealand",
    "Beijing, China",
    "Beirut, Lebanon",
    "Bogotá, Colombia",
    "Brisbane, Queensland, Australia",
    "Buenos Aires, Argentina",
    "Cairo, Egypt",
    "Cape Town, South Africa",
    "Caracas, Venezuela",
    "Chennai, India",
    "Christchurch, New Zealand",
    "Damascus, Syria",
    "Delhi, India",
    "Hong Kong, China",
    "Jerusalem, Israel",
    "Johannesburg, South Africa",
    "Karachi, Pakistan",
    "Kolkata, India",
    "Lagos, Nigeria",
    "Lahore, Pakistan",
    "Lima, Peru",
    "Manila, Philippines",
    "Melbourne, Victoria, Australia",
    "Mumbai, India",
    "Nairobi, Kenya",
    "Osaka, Japan",
    "Perth, Western Australia, Australia",
    "Rio de Janeiro, Brazil",
    "Santiago, Chile",
    "São Paulo, Brazil",
    "Seoul, South Korea",
    "Shanghai, China",
    "Sydney, New South Wales, Australia",
    "Tel Aviv, Israel",
    "Tokyo, Japan",
    "Wellington, New Zealand",
];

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
        let tree = vec![("chicago,  illinois, usa".to_owned(), 2)];
        let s = suggest_places("Chicago", &tree, 10);
        assert_eq!(s[0].text, "chicago,  illinois, usa");
        assert_eq!(s[0].source, PlaceSource::Tree { count: 2 });
        assert!(
            !texts(&s).contains(&"Chicago, Illinois, USA"),
            "gazetteer duplicate of a tree place is dropped: {s:?}"
        );
        assert!(s[1..].iter().all(|s| s.source == PlaceSource::Gazetteer));

        // Gazetteer only, prefix first.
        let s = suggest_places("chi", &[], 3);
        assert_eq!(texts(&s), ["Chicago, Illinois, USA", "Chile", "China"]);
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
            texts(&suggest_places("new  york ,", &[], 1)),
            ["New York City, New York, USA"]
        );
    }

    #[test]
    fn gazetteer_entries_are_normalized_and_unique() {
        let mut keys = HashSet::new();
        for &p in GAZETTEER {
            assert_eq!(normalize_place(p), p, "gazetteer entry is normalised");
            assert!(keys.insert(match_key(p)), "duplicate gazetteer entry {p}");
        }
    }
}
