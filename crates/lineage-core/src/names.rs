//! Structured personal names.
//!
//! A [`NameParts`] splits a name into the five GEDCOM name pieces:
//! `NPFX` (prefix such as "Dr."), `GIVN` (given and middle names), `SPFX`
//! (surname particle such as "van der"), `SURN` (surname) and `NSFX`
//! (suffix such as "Jr."). [`parse_name`] derives the parts from free
//! text, in natural order ("Dr. Jan van der Berg Jr.") or comma-inverted
//! ("van der Berg, Dr. Jan, Jr." / "Smith, John"); [`NameParts::display`]
//! formats them back into a display name.
//!
//! Parsing is heuristic and only a suggestion: a person's display name
//! ([`crate::PersonData::name`]) stays the primary value, and explicit
//! parts can be stored beside it as an override
//! ([`crate::PersonData::name_parts`]).

use serde::{Deserialize, Serialize};

/// The five structured pieces of a personal name. Every piece is free
/// text and may be empty; several words (or a GEDCOM comma list such as
/// "Prof., Dr.") are allowed in each.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NameParts {
    /// `NPFX`: title or prefix, e.g. "Dr." or "Prof. Sir".
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prefix: String,
    /// `GIVN`: given and middle names, e.g. "Mary Ann".
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub given: String,
    /// `SPFX`: surname particle, e.g. "van der" or "de la".
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub surname_prefix: String,
    /// `SURN`: the surname proper, e.g. "Berg".
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub surname: String,
    /// `NSFX`: suffix, e.g. "Jr." or "III".
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub suffix: String,
}

/// One of the five name pieces, in conventional display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum NamePart {
    Prefix,
    Given,
    SurnamePrefix,
    Surname,
    Suffix,
}

impl NamePart {
    /// All pieces in display (and GEDCOM) order.
    pub const ALL: [NamePart; 5] = [
        NamePart::Prefix,
        NamePart::Given,
        NamePart::SurnamePrefix,
        NamePart::Surname,
        NamePart::Suffix,
    ];

    /// The GEDCOM 5.5.1 / 7.0 tag of this piece.
    pub fn gedcom_tag(self) -> &'static str {
        match self {
            NamePart::Prefix => "NPFX",
            NamePart::Given => "GIVN",
            NamePart::SurnamePrefix => "SPFX",
            NamePart::Surname => "SURN",
            NamePart::Suffix => "NSFX",
        }
    }

    /// The piece with GEDCOM tag `tag`, if any.
    pub fn from_gedcom_tag(tag: &str) -> Option<NamePart> {
        NamePart::ALL.into_iter().find(|p| p.gedcom_tag() == tag)
    }

    /// Human-readable label, e.g. for an inspector field.
    pub fn label(self) -> &'static str {
        match self {
            NamePart::Prefix => "Prefix",
            NamePart::Given => "Given",
            NamePart::SurnamePrefix => "Surname prefix",
            NamePart::Surname => "Surname",
            NamePart::Suffix => "Suffix",
        }
    }
}

impl NameParts {
    /// True when every piece is empty or only whitespace.
    pub fn is_empty(&self) -> bool {
        NamePart::ALL.iter().all(|p| self.get(*p).trim().is_empty())
    }

    pub fn get(&self, part: NamePart) -> &str {
        match part {
            NamePart::Prefix => &self.prefix,
            NamePart::Given => &self.given,
            NamePart::SurnamePrefix => &self.surname_prefix,
            NamePart::Surname => &self.surname,
            NamePart::Suffix => &self.suffix,
        }
    }

    pub fn get_mut(&mut self, part: NamePart) -> &mut String {
        match part {
            NamePart::Prefix => &mut self.prefix,
            NamePart::Given => &mut self.given,
            NamePart::SurnamePrefix => &mut self.surname_prefix,
            NamePart::Surname => &mut self.surname,
            NamePart::Suffix => &mut self.suffix,
        }
    }

    /// The same parts with each piece trimmed and inner whitespace runs
    /// collapsed to one space.
    pub fn normalized(&self) -> NameParts {
        let mut out = self.clone();
        for p in NamePart::ALL {
            let s = out.get_mut(p);
            *s = collapse(s);
        }
        out
    }

    /// The full surname including its particle, e.g. "van der Berg".
    pub fn full_surname(&self) -> String {
        join_words([self.surname_prefix.as_str(), self.surname.as_str()])
    }

    /// Display form in natural order: "Dr. Jan van der Berg Jr.".
    pub fn display(&self) -> String {
        join_words(NamePart::ALL.map(|p| self.get(p)))
    }

    /// Comma-inverted form: "van der Berg, Dr. Jan, Jr.". Parsing it with
    /// [`parse_name`] gives these parts back for typical names. Without a
    /// surname this is the same as [`Self::display`].
    pub fn display_inverted(&self) -> String {
        let surname = self.full_surname();
        if surname.is_empty() {
            return self.display();
        }
        let given = join_words([self.prefix.as_str(), self.given.as_str()]);
        let suffix = collapse(&self.suffix);
        let mut out = surname;
        if !given.is_empty() || !suffix.is_empty() {
            out.push_str(", ");
            out.push_str(&given);
        }
        if !suffix.is_empty() {
            out.push_str(", ");
            out.push_str(&suffix);
        }
        out
    }

    /// GEDCOM `NAME` value: "Dr. Jan /van der Berg/ Jr.". The surname
    /// (with its particle) is enclosed in slashes; a `/` inside a piece is
    /// replaced by a space since GEDCOM reserves it as the delimiter.
    pub fn gedcom_value(&self) -> String {
        let clean = |s: &str| collapse(&s.replace('/', " "));
        let before = join_words([clean(&self.prefix).as_str(), clean(&self.given).as_str()]);
        let surname = join_words([
            clean(&self.surname_prefix).as_str(),
            clean(&self.surname).as_str(),
        ]);
        let suffix = clean(&self.suffix);
        let mut words = Vec::new();
        if !before.is_empty() {
            words.push(before);
        }
        if !surname.is_empty() {
            words.push(format!("/{surname}/"));
        }
        if !suffix.is_empty() {
            words.push(suffix);
        }
        words.join(" ")
    }
}

/// Collapses whitespace runs to single spaces and trims.
fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Joins the non-empty, whitespace-collapsed pieces with single spaces.
fn join_words<'a>(pieces: impl IntoIterator<Item = &'a str>) -> String {
    pieces
        .into_iter()
        .map(collapse)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Lowercased token with trailing periods removed, for list lookups.
fn key(token: &str) -> String {
    token.trim_end_matches('.').to_lowercase()
}

/// Titles and honorifics recognised as a name prefix (`NPFX`).
const PREFIXES: &[&str] = &[
    "mr",
    "mrs",
    "ms",
    "miss",
    "mx",
    "dr",
    "prof",
    "professor",
    "rev",
    "revd",
    "reverend",
    "fr",
    "father",
    "sr",
    "sister",
    "br",
    "brother",
    "sir",
    "dame",
    "lord",
    "lady",
    "hon",
    "capt",
    "captain",
    "col",
    "colonel",
    "gen",
    "general",
    "lt",
    "maj",
    "major",
    "sgt",
    "cpl",
    "pvt",
    "adm",
    "cmdr",
    "rabbi",
    "imam",
    "pastor",
    "bishop",
    "abp",
    "msgr",
    "mme",
    "mlle",
    "m",
    "herr",
    "frau",
    "fräulein",
    "don",
    "doña",
    "dona",
    "sra",
    "srta",
    "sig",
    "sig.ra",
    "jhr",
    "jkvr",
];

/// Prefixes that are also common given names or suffixes; only taken as a
/// prefix when written with a period ("Sr." can be "Señor" or "Senior",
/// "M." is "Monsieur", "Don" is a given name).
const AMBIGUOUS_PREFIXES: &[&str] = &["sr", "m", "don", "br", "fr", "general", "major"];

/// Generational and professional suffixes (`NSFX`).
const SUFFIXES: &[&str] = &[
    "jr", "jnr", "junior", "sr", "snr", "senior", "ii", "iii", "iv", "v", "vi", "vii", "viii",
    "ix", "x", "xi", "xii", "1st", "2nd", "3rd", "4th", "5th", "esq", "esquire", "phd", "md",
    "dds", "dmd", "jd", "llb", "lld", "mba", "ma", "msc", "bsc", "ba", "rn", "cpa", "kc", "qc",
    "obe", "mbe", "cbe", "kbe", "dbe", "frs", "ret", "fils", "père", "pere", "filho", "neto",
];

/// Surname particles (`SPFX`).
const PARTICLES: &[&str] = &[
    "van", "von", "der", "den", "de", "del", "della", "delle", "dei", "degli", "di", "da", "das",
    "dos", "do", "du", "des", "la", "le", "les", "lo", "ten", "ter", "te", "op", "het", "'t", "zu",
    "zum", "zur", "vom", "am", "af", "av", "bin", "ibn", "bint", "ben", "al", "el", "y", "st",
    "ste", "saint", "mac", "ap", "ua", "ó", "ui", "ní", "nic", "mic",
];

/// Particles that are also common given names or initials when
/// capitalised ("Ben Smith", "Al Jones", "Y"), recognised only in lower
/// case.
const LOWERCASE_ONLY_PARTICLES: &[&str] = &[
    "ben", "al", "el", "y", "le", "la", "da", "do", "di", "de", "te", "am", "op", "ap", "mac",
    "st", "ste", "saint", "ó",
];

fn is_prefix(token: &str) -> bool {
    let k = key(token);
    if !PREFIXES.contains(&k.as_str()) {
        return false;
    }
    !AMBIGUOUS_PREFIXES.contains(&k.as_str()) || token.ends_with('.')
}

fn is_suffix(token: &str) -> bool {
    let t = token.trim_end_matches(',');
    // "Jr.", "III", "PhD"; Roman numerals only in upper case so "Vi" or
    // "x" stay names.
    let k = key(t);
    if !SUFFIXES.contains(&k.as_str()) {
        return false;
    }
    let roman = k.chars().all(|c| matches!(c, 'i' | 'v' | 'x'));
    !roman
        || t.trim_end_matches('.')
            .chars()
            .all(|c| c.is_ascii_uppercase())
}

fn is_particle(token: &str) -> bool {
    let k = token.to_lowercase();
    let k = k.trim_end_matches('.');
    if !PARTICLES.contains(&k) {
        return false;
    }
    let lower = token.chars().next().is_some_and(char::is_lowercase);
    lower || !LOWERCASE_ONLY_PARTICLES.contains(&k)
}

/// Parses a display name into its parts.
///
/// Natural order: leading titles become the prefix, trailing
/// generational or professional suffixes the suffix, the last remaining
/// word the surname (with any particles just before it as the surname
/// prefix) and everything else the given names. A single word is a given
/// name.
///
/// Comma inversion: "Surname, Given[, Suffix]" — the text before the
/// first comma is the full surname (leading particles become the surname
/// prefix), the next segment the given names (with any leading title as
/// prefix) and further segments suffixes. A comma that only introduces
/// suffixes, as in "John Smith, Jr.", is not an inversion.
pub fn parse_name(name: &str) -> NameParts {
    let segments: Vec<String> = name
        .split(',')
        .map(collapse)
        .filter(|s| !s.is_empty())
        .collect();
    let Some((first, rest)) = segments.split_first() else {
        return NameParts::default();
    };
    // Segments after the first that consist only of suffix words.
    let all_suffix = |s: &str| s.split_whitespace().all(is_suffix);
    let trailing: Vec<&String> = rest.iter().take_while(|s| all_suffix(s)).collect();
    if trailing.len() == rest.len() {
        // "John Smith" or "John Smith, Jr., PhD".
        let mut parts = parse_natural(first);
        let extra: Vec<&str> = trailing.iter().map(|s| s.as_str()).collect();
        if !extra.is_empty() {
            let suffix = join_words(std::iter::once(parts.suffix.as_str()).chain(extra));
            parts.suffix = suffix;
        }
        return parts;
    }
    parse_inverted(first, &rest[0], &rest[1..])
}

/// "Dr. Jan van der Berg Jr." order.
fn parse_natural(text: &str) -> NameParts {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    let mut parts = NameParts::default();
    let (mut start, mut end) = (0, tokens.len());
    // Prefixes, keeping at least one word unless the name is all titles.
    while start < end && is_prefix(tokens[start]) && (end - start > 1 || start == 0) {
        start += 1;
    }
    if start == end {
        // Only titles ("Dr."): nothing else to split.
        parts.prefix = tokens.join(" ");
        return parts;
    }
    // Suffixes, keeping at least one core word.
    while end - start > 1 && is_suffix(tokens[end - 1]) {
        end -= 1;
    }
    parts.prefix = tokens[..start].join(" ");
    parts.suffix = tokens[end..].join(" ");
    let core = &tokens[start..end];
    match core {
        [] => {}
        [only] => parts.given = (*only).to_owned(),
        [given @ .., surname] => {
            parts.surname = (*surname).to_owned();
            // Particles directly before the surname. The first core word
            // stays a given name unless it is a lower-case particle
            // ("van Gogh").
            let mut p = given.len();
            while p > 0 && is_particle(given[p - 1]) {
                if p - 1 == 0 && !given[0].chars().next().is_some_and(char::is_lowercase) {
                    break;
                }
                p -= 1;
            }
            parts.given = given[..p].join(" ");
            parts.surname_prefix = given[p..].join(" ");
        }
    }
    parts
}

/// "van der Berg, Dr. Jan, Jr." order.
fn parse_inverted(surname: &str, given: &str, suffixes: &[String]) -> NameParts {
    let mut parts = NameParts::default();
    let s: Vec<&str> = surname.split_whitespace().collect();
    let mut p = 0;
    while p + 1 < s.len() && is_particle(s[p]) {
        p += 1;
    }
    parts.surname_prefix = s[..p].join(" ");
    parts.surname = s[p..].join(" ");

    let g: Vec<&str> = given.split_whitespace().collect();
    let (mut start, mut end) = (0, g.len());
    while start < end && is_prefix(g[start]) {
        start += 1;
    }
    while end > start + 1 && is_suffix(g[end - 1]) {
        end -= 1;
    }
    // "Berg, Dr." — a lone title stays a prefix.
    parts.prefix = g[..start].join(" ");
    parts.given = g[start..end].join(" ");
    let own = g[end..].join(" ");
    parts.suffix =
        join_words(std::iter::once(own.as_str()).chain(suffixes.iter().map(String::as_str)));
    parts
}

/// Completes the explicit pieces of a GEDCOM `NAME` structure (`NPFX`,
/// `GIVN`, `SPFX`, `SURN`, `NSFX`; empty means "not supplied") with the
/// parts implied by its `NAME` value, so a partial structure such as
/// `NAME John /Smith/` + `NPFX Dr.` gives "Dr." / "John" / "Smith".
///
/// Supplied pieces always win and are kept verbatim. With slashes, each
/// piece is looked for only in its own part of the value: `NPFX` / `GIVN`
/// before the slashes, `SPFX` / `SURN` between them, `NSFX` after them
/// (whole words, case-insensitive). A supplied piece that is not found
/// there replaces what the value says for that role: the words it
/// replaces are dropped, never reclassified — only recognised titles
/// (before) or particles (between) can still fill the companion prefix
/// part. So `NAME John /Smith/` + `GIVN Jack` gives "Jack Smith", not
/// "John Jack Smith". A value without slashes has no explicit roles: the
/// supplied pieces' words are removed wherever they occur and the rest is
/// split as [`parse_name`] would, filling only parts not supplied.
pub fn complete_gedcom_parts(value: &str, supplied: &NameParts) -> NameParts {
    let mut out = supplied.normalized();
    match slash_regions(value).as_slice() {
        [before, surname, after] => {
            let (p, g) = split_role_pair(before, &out.prefix, &out.given, is_prefix, false);
            let (sp, sn) = split_role_pair(
                surname,
                &out.surname_prefix,
                &out.surname,
                is_particle,
                true,
            );
            let sfx = if out.suffix.is_empty() {
                after.join(" ")
            } else {
                out.suffix.clone()
            };
            out = NameParts {
                prefix: p,
                given: g,
                surname_prefix: sp,
                surname: sn,
                suffix: sfx,
            };
        }
        [all] => {
            // Roles as parse_name gives them for the whole value.
            let parsed = parse_name(&all.join(" "));
            let words: Vec<(NamePart, String)> = NamePart::ALL
                .into_iter()
                .flat_map(|p| {
                    parsed
                        .get(p)
                        .split_whitespace()
                        .map(move |w| (p, w.to_owned()))
                })
                .collect();
            let keys: Vec<String> = words.iter().map(|(_, w)| token_key(w)).collect();
            let mut used = vec![false; words.len()];
            // A supplied piece covers a run of unused words, first within
            // its own parsed role; only a piece that matches nothing there
            // (e.g. a GIVN "Isaac Newton" parsed as given + surname) may
            // then cover words of other roles, in a second pass so it never
            // takes words another piece matches in its own role.
            let mut claim = |needle: &[String], role: Option<NamePart>| {
                let n = needle.len();
                if n == 0 || n > words.len() {
                    return true;
                }
                let found = (0..=words.len() - n).find(|&i| {
                    (i..i + n).all(|j| !used[j] && role.is_none_or(|r| words[j].0 == r))
                        && keys[i..i + n] == *needle
                });
                if let Some(i) = found {
                    used[i..i + n].iter_mut().for_each(|u| *u = true);
                }
                found.is_some()
            };
            let mut unmatched = Vec::new();
            for part in NamePart::ALL {
                let needle = piece_keys(out.get(part));
                if !claim(&needle, Some(part)) {
                    unmatched.push(needle);
                }
            }
            for needle in unmatched {
                claim(&needle, None);
            }
            // Unused words in a supplied part's role are what it replaced.
            for part in NamePart::ALL {
                if out.get(part).is_empty() {
                    let mine: Vec<&str> = words
                        .iter()
                        .zip(&used)
                        .filter(|((p, _), used)| *p == part && !**used)
                        .map(|((_, w), _)| w.as_str())
                        .collect();
                    *out.get_mut(part) = mine.join(" ");
                }
            }
        }
        _ => unreachable!("slash_regions gives one or three regions"),
    }
    out
}

/// Position of the first whole-word, case-insensitive run of `needle`.
fn find_run(words: &[String], needle: &[String]) -> Option<usize> {
    if needle.is_empty() || needle.len() > words.len() {
        return None;
    }
    let keys: Vec<String> = words.iter().map(|t| token_key(t)).collect();
    keys.windows(needle.len()).position(|w| w == needle)
}

/// Fills a (prefix-like, main) pair of parts — `NPFX`/`GIVN` or
/// `SPFX`/`SURN` — from the words of their region. Supplied values are
/// returned unchanged; see [`complete_gedcom_parts`] for the rules.
/// `keep_main` keeps at least one word for the main part when both are
/// missing (a surname is never all particle).
fn split_role_pair(
    region: &[String],
    lead: &str,
    main: &str,
    is_lead: fn(&str) -> bool,
    keep_main: bool,
) -> (String, String) {
    let leading = |words: &[String], keep: bool| {
        let mut n = words.iter().take_while(|w| is_lead(w)).count();
        if keep && n == words.len() && n > 0 {
            n -= 1;
        }
        n
    };
    let mut words = region;
    if !lead.is_empty() {
        let needle = piece_keys(lead);
        words = match find_run(words, &needle) {
            Some(i) => &words[i + needle.len()..],
            // Not in the value: the value's own lead words are replaced.
            None => &words[leading(words, false)..],
        };
    }
    let lead_out = if !lead.is_empty() {
        lead.to_owned()
    } else if !main.is_empty() {
        // Only words before the supplied main part, and only recognised
        // lead words, can be the missing lead part.
        let before = match find_run(words, &piece_keys(main)) {
            Some(i) => &words[..i],
            None => words,
        };
        before[..leading(before, false)].join(" ")
    } else {
        words[..leading(words, keep_main)].join(" ")
    };
    let main_out = if !main.is_empty() {
        main.to_owned()
    } else if !lead.is_empty() {
        words.join(" ")
    } else {
        words[leading(words, keep_main)..].join(" ")
    };
    (lead_out, main_out)
}

/// Words of a GEDCOM `NAME` value: one region without slashes, else the
/// text before, between and after the first pair of slashes (an unclosed
/// slash runs to the end; later slashes count as spaces).
fn slash_regions(value: &str) -> Vec<Vec<String>> {
    let words = |s: &str| -> Vec<String> { s.split_whitespace().map(str::to_owned).collect() };
    let mut it = value.splitn(3, '/');
    let before = it.next().unwrap_or("");
    match it.next() {
        None => vec![words(before)],
        Some(surname) => {
            let after = it.next().unwrap_or("").replace('/', " ");
            vec![words(before), words(surname), words(&after)]
        }
    }
}

/// Comparison key of one word: lower case, without list commas.
fn token_key(token: &str) -> String {
    token.trim_matches(',').to_lowercase()
}

/// Comparison keys of a piece's words; commas and slashes separate words
/// as they do in (exported) `NAME` values.
fn piece_keys(piece: &str) -> Vec<String> {
    piece
        .split(|c: char| c.is_whitespace() || c == ',' || c == '/')
        .filter(|w| !w.is_empty())
        .map(token_key)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(prefix: &str, given: &str, spfx: &str, surname: &str, suffix: &str) -> NameParts {
        NameParts {
            prefix: prefix.into(),
            given: given.into(),
            surname_prefix: spfx.into(),
            surname: surname.into(),
            suffix: suffix.into(),
        }
    }

    #[test]
    fn natural_order() {
        let cases = [
            ("", parts("", "", "", "", "")),
            ("   ", parts("", "", "", "", "")),
            ("Ada", parts("", "Ada", "", "", "")),
            ("Ada Lovelace", parts("", "Ada", "", "Lovelace", "")),
            ("Mary  Ann\tSmith", parts("", "Mary Ann", "", "Smith", "")),
            (
                "Dr. John Smith Jr.",
                parts("Dr.", "John", "", "Smith", "Jr."),
            ),
            (
                "Prof. Dr. Jan van der Berg III",
                parts("Prof. Dr.", "Jan", "van der", "Berg", "III"),
            ),
            (
                "Ludwig van Beethoven",
                parts("", "Ludwig", "van", "Beethoven", ""),
            ),
            ("van Gogh", parts("", "", "van", "Gogh", "")),
            ("Van Morrison", parts("", "Van", "", "Morrison", "")),
            ("Ben Smith", parts("", "Ben", "", "Smith", "")),
            ("Ali ibn Sina", parts("", "Ali", "ibn", "Sina", "")),
            ("Juan de la Cruz", parts("", "Juan", "de la", "Cruz", "")),
            ("Henry VIII", parts("", "Henry", "", "", "VIII")),
            ("Dr.", parts("Dr.", "", "", "", "")),
            ("Mr Bean", parts("Mr", "Bean", "", "", "")),
            ("Don Smith", parts("", "Don", "", "Smith", "")),
            (
                "Sir Isaac Newton PhD",
                parts("Sir", "Isaac", "", "Newton", "PhD"),
            ),
            ("Mary Vi", parts("", "Mary", "", "Vi", "")),
        ];
        for (name, want) in cases {
            assert_eq!(parse_name(name), want, "{name:?}");
        }
    }

    #[test]
    fn comma_inversion() {
        let cases = [
            ("Smith, John", parts("", "John", "", "Smith", "")),
            (
                "van der Berg, Dr. Jan, Jr.",
                parts("Dr.", "Jan", "van der", "Berg", "Jr."),
            ),
            ("Smith, John Jr.", parts("", "John", "", "Smith", "Jr.")),
            (
                "Smith , Mary Ann , III , PhD",
                parts("", "Mary Ann", "", "Smith", "III PhD"),
            ),
            (
                "de la Cruz Garcia, Juan",
                parts("", "Juan", "de la", "Cruz Garcia", ""),
            ),
            ("Berg, Dr.", parts("Dr.", "", "", "Berg", "")),
            // A comma that only introduces suffixes is not an inversion.
            ("John Smith, Jr.", parts("", "John", "", "Smith", "Jr.")),
            (
                "John Smith, Jr., PhD",
                parts("", "John", "", "Smith", "Jr. PhD"),
            ),
            ("Smith,", parts("", "Smith", "", "", "")),
            (",John", parts("", "John", "", "", "")),
        ];
        for (name, want) in cases {
            assert_eq!(parse_name(name), want, "{name:?}");
        }
    }

    #[test]
    fn formatting() {
        let p = parts("Dr.", "Jan", "van der", "Berg", "Jr.");
        assert_eq!(p.display(), "Dr. Jan van der Berg Jr.");
        assert_eq!(p.display_inverted(), "van der Berg, Dr. Jan, Jr.");
        assert_eq!(p.gedcom_value(), "Dr. Jan /van der Berg/ Jr.");
        assert_eq!(p.full_surname(), "van der Berg");
        let given_only = parts("", " Ada ", "", "", "");
        assert_eq!(given_only.display(), "Ada");
        assert_eq!(given_only.display_inverted(), "Ada");
        assert_eq!(given_only.gedcom_value(), "Ada");
        let surname_only = parts("", "", "", "Doe", "");
        assert_eq!(surname_only.display_inverted(), "Doe");
        assert_eq!(surname_only.gedcom_value(), "/Doe/");
        assert_eq!(parts("", "A/B", "", "C/D", "").gedcom_value(), "A B /C D/");
        assert_eq!(NameParts::default().display(), "");
        assert_eq!(NameParts::default().gedcom_value(), "");
    }

    #[test]
    fn parse_and_format_round_trip() {
        for name in [
            "Ada Lovelace",
            "Dr. John Smith Jr.",
            "Prof. Dr. Jan van der Berg III",
            "Ludwig van Beethoven",
            "Juan de la Cruz",
            "Sir Isaac Newton PhD",
            "Ada",
        ] {
            let p = parse_name(name);
            assert_eq!(p.display(), name, "display of {name:?}");
            assert_eq!(parse_name(&p.display_inverted()), p, "inverted {name:?}");
        }
    }

    #[test]
    fn helpers() {
        let mut p = NameParts::default();
        assert!(p.is_empty());
        p.suffix = "  ".into();
        assert!(p.is_empty(), "whitespace only counts as empty");
        for part in NamePart::ALL {
            *p.get_mut(part) = format!("  {}  x ", part.gedcom_tag());
            assert_eq!(NamePart::from_gedcom_tag(part.gedcom_tag()), Some(part));
            assert!(!part.label().is_empty());
        }
        assert!(!p.is_empty());
        let n = p.normalized();
        assert_eq!(n.get(NamePart::Given), "GIVN x");
        assert_eq!(n, parts("NPFX x", "GIVN x", "SPFX x", "SURN x", "NSFX x"));
        assert_eq!(NamePart::from_gedcom_tag("NAME"), None);
    }

    #[test]
    fn serde_skips_empty_pieces() {
        let p = parts("", "Jan", "", "Berg", "");
        let json = serde_json::to_string(&p).unwrap();
        assert_eq!(json, r#"{"given":"Jan","surname":"Berg"}"#);
        assert_eq!(serde_json::from_str::<NameParts>(&json).unwrap(), p);
        assert_eq!(
            serde_json::from_str::<NameParts>("{}").unwrap(),
            NameParts::default()
        );
    }

    #[test]
    fn partial_gedcom_pieces_are_completed_from_the_name_value() {
        let c = complete_gedcom_parts;
        let only = |part: NamePart, v: &str| {
            let mut p = NameParts::default();
            *p.get_mut(part) = v.into();
            p
        };
        let cases = [
            // Prefix outside the NAME text.
            (
                "John /Smith/",
                only(NamePart::Prefix, "Dr."),
                parts("Dr.", "John", "", "Smith", ""),
            ),
            // Prefix and suffix inside it.
            (
                "Dr. Ann /Lee/ III",
                parts("Dr.", "", "", "", "III"),
                parts("Dr.", "Ann", "", "Lee", "III"),
            ),
            (
                "Dr. Jan /van der Berg/ Jr.",
                only(NamePart::Given, "Jan"),
                parts("Dr.", "Jan", "van der", "Berg", "Jr."),
            ),
            (
                "Jan /van der Berg/",
                only(NamePart::Surname, "Berg"),
                parts("", "Jan", "van der", "Berg", ""),
            ),
            (
                "Jan /van der Berg/",
                only(NamePart::SurnamePrefix, "van der"),
                parts("", "Jan", "van der", "Berg", ""),
            ),
            // No slashes: split like a display name.
            (
                "John Smith",
                only(NamePart::Given, "John"),
                parts("", "John", "", "Smith", ""),
            ),
            (
                "Dr. III",
                parts("Dr.", "", "", "", "III"),
                parts("Dr.", "", "", "", "III"),
            ),
            // Pieces written as lists or with slashes still match.
            (
                "Prof. Dr. Ann /Lee/",
                only(NamePart::Prefix, "Prof., Dr."),
                parts("Prof., Dr.", "Ann", "", "Lee", ""),
            ),
            (
                "AC DC /Band/",
                only(NamePart::Given, "AC/DC"),
                parts("", "AC/DC", "", "Band", ""),
            ),
            // Case-insensitive; an unclosed slash runs to the end.
            (
                "john /Smith",
                only(NamePart::Given, "John"),
                parts("", "John", "", "Smith", ""),
            ),
            ("", only(NamePart::Given, "Jo"), parts("", "Jo", "", "", "")),
            // Pieces match only their own region: a repeated word.
            (
                "John /John/",
                only(NamePart::Surname, "John"),
                parts("", "John", "", "John", ""),
            ),
            (
                "John /John/",
                only(NamePart::Given, "John"),
                parts("", "John", "", "John", ""),
            ),
            (
                "Jr. /Jr./ Jr.",
                only(NamePart::Suffix, "Jr."),
                parts("", "Jr.", "", "Jr.", "Jr."),
            ),
            // A conflicting explicit piece replaces the value's words for
            // its role; they are not reclassified.
            (
                "John /Smith/",
                only(NamePart::Given, "Jack"),
                parts("", "Jack", "", "Smith", ""),
            ),
            (
                "Dr. John /Smith/",
                only(NamePart::Given, "Jack"),
                parts("Dr.", "Jack", "", "Smith", ""),
            ),
            (
                "Dr. John /Smith/",
                only(NamePart::Prefix, "Prof."),
                parts("Prof.", "John", "", "Smith", ""),
            ),
            (
                "John /van Smith/",
                only(NamePart::Surname, "Jones"),
                parts("", "John", "van", "Jones", ""),
            ),
            (
                "John /de Smith/",
                only(NamePart::SurnamePrefix, "van"),
                parts("", "John", "van", "Smith", ""),
            ),
            (
                "John /Smith/ Jr.",
                only(NamePart::Suffix, "Sr."),
                parts("", "John", "", "Smith", "Sr."),
            ),
            (
                "John Smith",
                only(NamePart::Given, "Jack"),
                parts("", "Jack", "", "Smith", ""),
            ),
            (
                "Dr. John Smith",
                only(NamePart::Surname, "Jones"),
                parts("Dr.", "John", "", "Jones", ""),
            ),
        ];
        for (value, supplied, want) in cases {
            assert_eq!(c(value, &supplied), want, "{value:?} + {supplied:?}");
        }
        // Every exported override comes back as itself.
        for p in [
            parts("", "Sir Isaac", "", "", ""),
            parts("Dr.", "", "", "", "III"),
            parts("", "", "van", "", ""),
            parts("Dr.", "Jan", "van der", "Berg", "Jr."),
            parts("", "Jr.", "", "Smith", ""),
            parts("Sir", "Isaac Newton", "", "", ""),
            parts("", "Ada", "", "", "Smith"),
            parts("", "", "", "", "III"),
            parts("John", "John", "John", "John", "John"),
            parts("", "Mary", "van", "", ""),
            parts("Foo", "", "", "Bar", ""),
        ] {
            assert_eq!(c(&p.gedcom_value(), &p), p, "{p:?}");
        }
    }
}
