//! Genealogy dates: conservative normalisation to the standard
//! `15 Feb 1944` / `Abt 1920` / `Bet 1880 and 1890` style, and typing hints
//! for date fields.
//!
//! Normalisation only rewrites dates whose meaning is certain. Anything
//! ambiguous (`2/3/1944`, two-digit years), invalid (`30 Feb 1944`),
//! free-form (`spring 1920`, `(stillborn)`) or outside the Gregorian
//! calendar (`@#DJULIAN@ …`, dual dates such as `1750/51`) is left exactly
//! as typed. Ambiguous numeric dates get both readings as suggestions
//! instead, so the user decides.
//!
//! Everything here is pure, allocation-light Rust with no I/O.

use crate::fuzzy::{self, Tolerance};

/// Standard English month abbreviations, as written in genealogy dates.
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

const MONTH_NAMES: [&str; 12] = [
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

/// A calendar date with optional day and month.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Date {
    day: Option<u8>,
    month: Option<u8>,
    year: u16,
}

impl Date {
    fn new(day: Option<u32>, month: Option<u32>, year: u32) -> Option<Date> {
        if !(1..=9999).contains(&year) {
            return None;
        }
        let year = year as u16;
        let month = match month {
            None if day.is_some() => return None,
            None => None,
            Some(m @ 1..=12) => Some(m as u8),
            Some(_) => return None,
        };
        let day = match (day, month) {
            (None, _) => None,
            (Some(d), Some(m)) if (1..=u32::from(days_in_month(m, year))).contains(&d) => {
                Some(d as u8)
            }
            _ => return None,
        };
        Some(Date { day, month, year })
    }

    fn render(self) -> String {
        match (self.day, self.month) {
            (Some(d), Some(m)) => format!("{d} {} {}", MONTHS[usize::from(m) - 1], self.year),
            (None, Some(m)) => format!("{} {}", MONTHS[usize::from(m) - 1], self.year),
            _ => self.year.to_string(),
        }
    }
}

/// Days in `month` (1–12) of `year` in the proleptic Gregorian calendar.
/// Julian-only leap days (`29 Feb 1700`) are therefore not normalised.
fn days_in_month(month: u8, year: u16) -> u8 {
    match month {
        4 | 6 | 9 | 11 => 30,
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        _ => 31,
    }
}

/// How a date core (without modifiers) reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reading {
    Exact(Date),
    /// A numeric date valid both as month/day (US) and day/month.
    Ambiguous {
        month_first: Date,
        day_first: Date,
    },
}

/// A one-date qualifier, rendered in its standard form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Qualifier {
    Abt,
    Cal,
    Est,
    Bef,
    Aft,
    From,
    To,
}

impl Qualifier {
    fn word(self) -> &'static str {
        match self {
            Qualifier::Abt => "Abt",
            Qualifier::Cal => "Cal",
            Qualifier::Est => "Est",
            Qualifier::Bef => "Bef",
            Qualifier::Aft => "Aft",
            Qualifier::From => "From",
            Qualifier::To => "To",
        }
    }
}

/// Words (lower case, without a trailing full stop) that introduce a
/// qualified date.
const QUALIFIER_WORDS: &[(&str, Qualifier)] = &[
    ("abt", Qualifier::Abt),
    ("about", Qualifier::Abt),
    ("c", Qualifier::Abt),
    ("ca", Qualifier::Abt),
    ("cir", Qualifier::Abt),
    ("circa", Qualifier::Abt),
    ("approx", Qualifier::Abt),
    ("approximately", Qualifier::Abt),
    ("around", Qualifier::Abt),
    ("cal", Qualifier::Cal),
    ("calc", Qualifier::Cal),
    ("calculated", Qualifier::Cal),
    ("est", Qualifier::Est),
    ("estimated", Qualifier::Est),
    ("bef", Qualifier::Bef),
    ("before", Qualifier::Bef),
    ("aft", Qualifier::Aft),
    ("after", Qualifier::Aft),
    ("from", Qualifier::From),
    ("to", Qualifier::To),
];

const BETWEEN_WORDS: &[&str] = &["bet", "btw", "betw", "between"];

/// A word that introduces a date phrase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Keyword {
    Qualifier(Qualifier),
    Between,
}

/// The keyword `word` (lower case, without a full stop) spells: exactly,
/// or, only for suggestions, with a typo (`"abotu"`, `"circ"`,
/// `"betwen"`) when one keyword is clearly closest. A mistyped keyword is
/// never rewritten on its own: free-form words such as `"formed"` or
/// `"around-ish"` must stay as typed.
fn keyword(word: &str, tolerance: Tolerance) -> Option<Keyword> {
    let all = || {
        QUALIFIER_WORDS
            .iter()
            .map(|&(w, q)| (w, Keyword::Qualifier(q)))
            .chain(BETWEEN_WORDS.iter().map(|&w| (w, Keyword::Between)))
    };
    all()
        .find(|(w, _)| *w == word)
        .map(|(_, k)| k)
        .or_else(|| match tolerance {
            Tolerance::Exact => None,
            Tolerance::Suggest => fuzzy::unique_best(word, all(), tolerance),
        })
}

/// A fully understood date phrase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phrase {
    Plain(Reading),
    Qualified(Qualifier, Reading),
    Between(Date, Date),
    FromTo(Date, Date),
}

impl Phrase {
    /// The standard text, or `None` when the reading is ambiguous.
    fn render(self) -> Option<String> {
        let exact = |r: Reading| match r {
            Reading::Exact(d) => Some(d.render()),
            Reading::Ambiguous { .. } => None,
        };
        Some(match self {
            Phrase::Plain(r) => exact(r)?,
            Phrase::Qualified(q, r) => format!("{} {}", q.word(), exact(r)?),
            Phrase::Between(a, b) => format!("Bet {} and {}", a.render(), b.render()),
            Phrase::FromTo(a, b) => format!("From {} to {}", a.render(), b.render()),
        })
    }
}

/// Normalises an unambiguous genealogy date to the standard form:
///
/// * `1944-02-15`, `February 15, 1944`, `Feb. 15th 1944`, `15 FEB 1944`
///   and `2/15/1944` (unambiguous because 15 > 12) become `15 Feb 1944`;
///   `February 1944` and `1944-02` become `Feb 1944`;
/// * `c. 1920`, `ca 1920`, `circa 1920`, `~1920` and `about 1920` become
///   `Abt 1920`; likewise `Bef`, `Aft`, `Cal`, `Est`, `From`, `To`;
/// * `between 1880 and 1890` (or `bet 1880-1890`) becomes
///   `Bet 1880 and 1890`, and `from 1880 to 1890` `From 1880 to 1890`;
/// * only exact month names and abbreviations are understood: a
///   misspelled month or qualifier (`Febuary 15, 1944`, `aril 1920`,
///   `abotu 1920`) is never rewritten here; [`suggest_dates`] offers the
///   corrected date for the user to pick instead.
///
/// Anything ambiguous, invalid, free-form or non-Gregorian is returned
/// unchanged, so normalising never alters what a date means.
/// Normalising is idempotent.
pub fn normalize_date(raw: &str) -> String {
    parse_phrase(raw, Tolerance::Exact)
        .and_then(Phrase::render)
        .unwrap_or_else(|| raw.to_owned())
}

/// What a [`DateSuggestion`] offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateHint {
    /// The standard form of an unambiguous date as typed.
    Standard,
    /// The month/day (US) reading of an ambiguous numeric date.
    MonthFirst,
    /// The day/month reading of an ambiguous numeric date.
    DayFirst,
    About,
    Before,
    After,
    /// A `Bet … and …` range template.
    Between,
    Calculated,
    Estimated,
}

impl DateHint {
    /// Short description shown beside the suggestion.
    pub fn label(self) -> &'static str {
        match self {
            DateHint::Standard => "standard form",
            DateHint::MonthFirst => "month/day (US)",
            DateHint::DayFirst => "day/month",
            DateHint::About => "about",
            DateHint::Before => "before",
            DateHint::After => "after",
            DateHint::Between => "between … and …",
            DateHint::Calculated => "calculated",
            DateHint::Estimated => "estimated",
        }
    }
}

/// One suggestion for a date field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DateSuggestion {
    pub text: String,
    pub hint: DateHint,
}

/// Up to `limit` suggestions for a date field containing `query`:
///
/// * the standard form of an unambiguous date (`feb 15 1944` →
///   `15 Feb 1944`);
/// * both readings of a slash-ambiguous numeric date (`2/3/1944` →
///   `3 Feb 1944` month/day (US), then `2 Mar 1944` day/month);
/// * for a plain date, the qualifier templates `Abt …`, `Bef …`, `Aft …`
///   and `Bet … and `;
/// * for `bet 1880`, the template `Bet 1880 and `;
/// * for the start of a qualifier word (`ab`, `bef`, `c`), its template
///   (`Abt `, `Bef `, …).
///
/// A suggestion equal to the query is left out; an empty query suggests
/// nothing.
pub fn suggest_dates(query: &str, limit: usize) -> Vec<DateSuggestion> {
    let q = query.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: Vec<DateSuggestion> = Vec::new();
    if q.is_empty() || limit == 0 {
        return out;
    }
    let mut push = |text: String, hint: DateHint| {
        if text != q && !out.iter().any(|s| s.text == text) {
            out.push(DateSuggestion { text, hint });
        }
    };
    match parse_phrase(&q, Tolerance::Suggest) {
        Some(Phrase::Plain(Reading::Exact(d))) => {
            let d = d.render();
            push(d.clone(), DateHint::Standard);
            push(format!("Abt {d}"), DateHint::About);
            push(format!("Bef {d}"), DateHint::Before);
            push(format!("Aft {d}"), DateHint::After);
            push(format!("Bet {d} and "), DateHint::Between);
        }
        Some(Phrase::Plain(Reading::Ambiguous {
            month_first,
            day_first,
        })) => {
            push(month_first.render(), DateHint::MonthFirst);
            push(day_first.render(), DateHint::DayFirst);
        }
        Some(Phrase::Qualified(
            qualifier,
            Reading::Ambiguous {
                month_first,
                day_first,
            },
        )) => {
            let w = qualifier.word();
            push(
                format!("{w} {}", month_first.render()),
                DateHint::MonthFirst,
            );
            push(format!("{w} {}", day_first.render()), DateHint::DayFirst);
        }
        Some(phrase) => {
            if let Some(text) = phrase.render() {
                push(text, DateHint::Standard);
            }
        }
        None => {
            if let Some(d) = open_between(&q, Tolerance::Suggest) {
                push(format!("Bet {} and ", d.render()), DateHint::Between);
            } else {
                for (template, hint) in qualifier_templates(&q) {
                    push(template.to_owned(), hint);
                }
            }
        }
    }
    out.truncate(limit);
    out
}

/// `bet 1880` / `between Feb 1880` (a range still being typed): its date.
fn open_between(q: &str, tolerance: Tolerance) -> Option<Date> {
    let (word, rest) = split_word(q)?;
    if keyword(&word, tolerance)? != Keyword::Between {
        return None;
    }
    match parse_reading(rest, tolerance)? {
        Reading::Exact(d) => Some(d),
        Reading::Ambiguous { .. } => None,
    }
}

/// Templates for a query that starts a qualifier word.
fn qualifier_templates(q: &str) -> Vec<(&'static str, DateHint)> {
    let word = q.trim_end_matches('.').to_ascii_lowercase();
    if word.is_empty() || !word.chars().all(|c| c.is_ascii_alphabetic()) {
        return Vec::new();
    }
    const TEMPLATES: &[(&str, &[&str], DateHint)] = &[
        (
            "Abt ",
            &["abt", "about", "circa", "ca", "approximately", "around"],
            DateHint::About,
        ),
        ("Bef ", &["bef", "before"], DateHint::Before),
        ("Aft ", &["aft", "after"], DateHint::After),
        ("Bet ", &["bet", "between"], DateHint::Between),
        ("Cal ", &["cal", "calculated"], DateHint::Calculated),
        ("Est ", &["est", "estimated"], DateHint::Estimated),
    ];
    let prefixed: Vec<_> = TEMPLATES
        .iter()
        .filter(|(_, words, _)| words.iter().any(|w| w.starts_with(&word)))
        .map(|&(t, _, hint)| (t, hint))
        .collect();
    if !prefixed.is_empty() {
        return prefixed;
    }
    // A mistyped keyword (`abotu`, `betwen`) offers its template.
    let template = |hint: DateHint| TEMPLATES.iter().find(|t| t.2 == hint).map(|t| (t.0, hint));
    let hint = match keyword(&word, Tolerance::Suggest) {
        Some(Keyword::Between) => DateHint::Between,
        Some(Keyword::Qualifier(q)) => match q {
            Qualifier::Abt => DateHint::About,
            Qualifier::Bef => DateHint::Before,
            Qualifier::Aft => DateHint::After,
            Qualifier::Cal => DateHint::Calculated,
            Qualifier::Est => DateHint::Estimated,
            Qualifier::From | Qualifier::To => return Vec::new(),
        },
        None => return Vec::new(),
    };
    template(hint).into_iter().collect()
}

/// Splits off the first word, lower-cased without a trailing full stop.
/// `c.1920` and `ca.1920` split at the full stop; `~1920` splits after
/// the tilde (returned as `"~"`).
fn split_word(s: &str) -> Option<(String, &str)> {
    let s = s.trim();
    if let Some(rest) = s.strip_prefix('~') {
        return Some(("~".to_owned(), rest.trim_start()));
    }
    let end = s
        .find(|c: char| c.is_whitespace() || c == '.')
        .unwrap_or(s.len());
    let word = s[..end].to_ascii_lowercase();
    let mut rest = &s[end..];
    if let Some(r) = rest.strip_prefix('.') {
        rest = r;
    }
    if word.is_empty() || !word.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    Some((word, rest.trim_start()))
}

/// Parses a date phrase, correcting typos as far as `tolerance` allows.
fn parse_phrase(raw: &str, tolerance: Tolerance) -> Option<Phrase> {
    let s = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.is_empty() {
        return None;
    }
    if let Some(reading) = parse_reading(&s, tolerance) {
        return Some(Phrase::Plain(reading));
    }
    let (word, rest) = split_word(&s)?;
    if rest.is_empty() {
        return None;
    }
    if word == "~" {
        return Some(Phrase::Qualified(
            Qualifier::Abt,
            parse_reading(rest, tolerance)?,
        ));
    }
    let qualifier = match keyword(&word, tolerance)? {
        Keyword::Between => {
            let (a, b) = split_range(rest, &["and", "&"], tolerance)?;
            return Some(Phrase::Between(a, b));
        }
        Keyword::Qualifier(q) => q,
    };
    if qualifier == Qualifier::From {
        if let Some((a, b)) = split_range(rest, &["to", "until", "till"], tolerance) {
            return Some(Phrase::FromTo(a, b));
        }
    }
    Some(Phrase::Qualified(
        qualifier,
        parse_reading(rest, tolerance)?,
    ))
}

/// Splits `1880 and 1890` (any of `separators`, or `1880-1890` between two
/// bare years) into two exact dates.
fn split_range(s: &str, separators: &[&str], tolerance: Tolerance) -> Option<(Date, Date)> {
    let exact = |s: &str| match parse_reading(s, tolerance)? {
        Reading::Exact(d) => Some(d),
        Reading::Ambiguous { .. } => None,
    };
    let words: Vec<&str> = s.split(' ').collect();
    if let Some(i) = words
        .iter()
        .position(|w| separators.iter().any(|sep| w.eq_ignore_ascii_case(sep)))
    {
        return Some((
            exact(&words[..i].join(" "))?,
            exact(&words[i + 1..].join(" "))?,
        ));
    }
    let (a, b) = s.split_once('-')?;
    let (a, b) = (a.trim(), b.trim());
    let is_year = |s: &str| (3..=4).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    if is_year(a) && is_year(b) {
        return Some((exact(a)?, exact(b)?));
    }
    None
}

/// Parses a date without qualifiers.
fn parse_reading(s: &str, tolerance: Tolerance) -> Option<Reading> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if s.chars().any(char::is_alphabetic) {
        return parse_words(s, tolerance).map(Reading::Exact);
    }
    parse_numeric(s)
}

/// A year: 3 or 4 digits without a leading zero.
fn year(s: &str) -> Option<u32> {
    if (3..=4).contains(&s.len()) && !s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit()) {
        s.parse().ok()
    } else {
        None
    }
}

/// A day or month number: 1 or 2 digits.
fn small(s: &str) -> Option<u32> {
    if (1..=2).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit()) {
        s.parse().ok()
    } else {
        None
    }
}

/// `1944`, `1944-02-15`, `1944/2/15`, `1944-02`, `2/1944`, `15/2/1944`,
/// `2/15/1944`, `2.3.1944` … using a single kind of separator.
fn parse_numeric(s: &str) -> Option<Reading> {
    if let Some(y) = year(s) {
        return Date::new(None, None, y).map(Reading::Exact);
    }
    let sep = s.chars().find(|c| !c.is_ascii_digit())?;
    if !matches!(sep, '/' | '-' | '.') {
        return None;
    }
    let parts: Vec<&str> = s.split(sep).collect();
    if parts
        .iter()
        .any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let exact = |d: Option<Date>| d.map(Reading::Exact);
    match parts.as_slice() {
        // ISO year-month (dash only: `1750/51` is a dual year).
        [y, m] if sep == '-' && y.len() == 4 && m.len() == 2 => {
            exact(Date::new(None, small(m), year(y)?))
        }
        [m, y] => exact(Date::new(None, Some(small(m)?), year(y)?)),
        [y, m, d] if y.len() == 4 => exact(Date::new(Some(small(d)?), Some(small(m)?), year(y)?)),
        [a, b, y] => {
            let (a, b, y) = (small(a)?, small(b)?, year(y)?);
            let month_first = Date::new(Some(b), Some(a), y);
            let day_first = Date::new(Some(a), Some(b), y);
            match (month_first, day_first) {
                (Some(m), Some(d)) if m == d => Some(Reading::Exact(m)),
                (Some(m), Some(d)) => Some(Reading::Ambiguous {
                    month_first: m,
                    day_first: d,
                }),
                (Some(only), None) | (None, Some(only)) => Some(Reading::Exact(only)),
                (None, None) => None,
            }
        }
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Token<'a> {
    /// The digits of a number (an ordinal suffix removed).
    Number(&'a str),
    Month(u32),
}

/// The month (1–12) a word names: an exact name or abbreviation
/// (`February`, `feb`, `Sept`) always wins; otherwise, for suggestions
/// only ([`Tolerance::Suggest`]), a typo of a full name closest to
/// exactly one month ([`fuzzy::unique_best`]): `Febuary`, `Septmeber`,
/// `Januray`, `augusts`, `Ebruary`. Short words (`Ma`, `Mai`) and
/// ambiguous typos (`Juny`) match nothing.
fn month_number(word: &str, tolerance: Tolerance) -> Option<u32> {
    let w = word.to_lowercase();
    let exact = MONTH_NAMES
        .iter()
        .position(|name| *name == w || (w.len() == 3 && name.starts_with(&w)))
        .or_else(|| (w == "sept").then_some(8));
    let i = exact.or_else(|| {
        let names = MONTH_NAMES.iter().enumerate().map(|(i, n)| (*n, i));
        fuzzy::unique_best(&w, names.chain([("sept", 8)]), tolerance)
    })?;
    Some(i as u32 + 1)
}

/// `February 15, 1944`, `Feb. 15th 1944`, `15 February 1944`,
/// `15-Feb-1944`, `FEB 1944`.
fn parse_words(s: &str, tolerance: Tolerance) -> Option<Date> {
    let mut tokens = Vec::new();
    for raw in s.split(|c: char| c.is_whitespace() || matches!(c, ',' | '-' | '/')) {
        if raw.is_empty() {
            continue;
        }
        let word = raw.strip_suffix('.').unwrap_or(raw);
        let digits = word.trim_end_matches(|c: char| c.is_ascii_alphabetic());
        if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
            let suffix = word[digits.len()..].to_ascii_lowercase();
            if !matches!(suffix.as_str(), "" | "st" | "nd" | "rd" | "th") {
                return None;
            }
            if !suffix.is_empty() && digits.len() > 2 {
                return None;
            }
            tokens.push(Token::Number(digits));
        } else {
            tokens.push(Token::Month(month_number(word, tolerance)?));
        }
    }
    match tokens.as_slice() {
        [Token::Month(m), Token::Number(y)] => Date::new(None, Some(*m), year(y)?),
        [Token::Month(m), Token::Number(d), Token::Number(y)]
        | [Token::Number(d), Token::Month(m), Token::Number(y)] => {
            Date::new(Some(small(d)?), Some(*m), year(y)?)
        }
        _ => None,
    }
}

/// How many years an approximate date (`Abt`, `Cal`, `Est`, `~`) is
/// widened by on each side before it is compared with another date, so
/// plausibility checks never flag what an approximation can explain.
pub(crate) const APPROXIMATE_YEARS: i64 = 5;

/// What a date field says about when something happened, as inclusive day
/// numbers (days since 1 Jan 1970 in the proleptic Gregorian calendar).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DateSpan {
    /// The field is blank.
    Empty,
    /// Free text, a non-Gregorian calendar, a dual date or anything else
    /// this module does not understand. Never compared.
    Unknown,
    /// The earliest and latest day the text allows (`None`: open ended,
    /// as in `Bef 1900` or `Aft 1900`).
    Known {
        earliest: Option<i64>,
        latest: Option<i64>,
        /// A qualified approximation (`Abt`, `Cal`, `Est`), already widened
        /// by [`APPROXIMATE_YEARS`].
        approximate: bool,
        /// A range written end first (`Bet 1890 and 1880`). The bounds are
        /// then those of the range read either way round.
        inverted: bool,
    },
}

impl DateSpan {
    pub(crate) fn earliest(self) -> Option<i64> {
        match self {
            DateSpan::Known { earliest, .. } => earliest,
            _ => None,
        }
    }

    pub(crate) fn latest(self) -> Option<i64> {
        match self {
            DateSpan::Known { latest, .. } => latest,
            _ => None,
        }
    }
}

/// Days since 1 Jan 1970 of a proleptic Gregorian date (Howard Hinnant's
/// `days_from_civil`).
pub(crate) fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The proleptic Gregorian `(year, month, day)` of a day number (the
/// inverse of [`days_from_civil`]).
pub(crate) fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// How an anniversary of 29 February lands in a year without one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LeapDay {
    /// On 28 February (the earlier reading).
    Feb28,
    /// On 1 March (the later reading).
    Mar1,
}

/// The day `n` calendar years after `day`: the same month and day, with
/// 29 February moved as `leap` says when the target year has none.
pub(crate) fn add_years(day: i64, n: i64, leap: LeapDay) -> i64 {
    let (y, m, d) = civil_from_days(day);
    let target = y + n;
    let is_leap = (target % 4 == 0 && target % 100 != 0) || target % 400 == 0;
    if (m, d) == (2, 29) && !is_leap {
        return match leap {
            LeapDay::Feb28 => days_from_civil(target, 2, 28),
            LeapDay::Mar1 => days_from_civil(target, 3, 1),
        };
    }
    days_from_civil(target, m, d)
}

impl Date {
    /// First and last day this (possibly partial) date covers.
    fn bounds(self) -> (i64, i64) {
        let y = i64::from(self.year);
        match (self.month, self.day) {
            (Some(m), Some(d)) => {
                let n = days_from_civil(y, u32::from(m), u32::from(d));
                (n, n)
            }
            (Some(m), None) => (
                days_from_civil(y, u32::from(m), 1),
                days_from_civil(y, u32::from(m), u32::from(days_in_month(m, self.year))),
            ),
            _ => (days_from_civil(y, 1, 1), days_from_civil(y, 12, 31)),
        }
    }
}

impl Reading {
    /// Bounds of the reading; an ambiguous numeric date covers both.
    fn bounds(self) -> (i64, i64) {
        match self {
            Reading::Exact(d) => d.bounds(),
            Reading::Ambiguous {
                month_first,
                day_first,
            } => {
                let (a, b) = (month_first.bounds(), day_first.bounds());
                (a.0.min(b.0), a.1.max(b.1))
            }
        }
    }
}

/// Reads a date field conservatively into the span of days it allows.
/// Only text [`normalize_date`] understands exactly is read; typos are
/// never guessed at.
pub(crate) fn date_span(raw: &str) -> DateSpan {
    if raw.trim().is_empty() {
        return DateSpan::Empty;
    }
    let Some(phrase) = parse_phrase(raw, Tolerance::Exact) else {
        return DateSpan::Unknown;
    };
    let known = |earliest, latest| DateSpan::Known {
        earliest,
        latest,
        approximate: false,
        inverted: false,
    };
    match phrase {
        Phrase::Plain(r) => {
            let (a, b) = r.bounds();
            known(Some(a), Some(b))
        }
        Phrase::Qualified(q, r) => {
            let (a, b) = r.bounds();
            let widen = APPROXIMATE_YEARS * 366;
            match q {
                Qualifier::Abt | Qualifier::Cal | Qualifier::Est => DateSpan::Known {
                    earliest: Some(a - widen),
                    latest: Some(b + widen),
                    approximate: true,
                    inverted: false,
                },
                Qualifier::Bef | Qualifier::To => known(None, Some(b)),
                Qualifier::Aft | Qualifier::From => known(Some(a), None),
            }
        }
        Phrase::Between(x, y) | Phrase::FromTo(x, y) => {
            let (x, y) = (x.bounds(), y.bounds());
            DateSpan::Known {
                earliest: Some(x.0.min(y.0)),
                latest: Some(x.1.max(y.1)),
                approximate: false,
                inverted: x.0 > y.1,
            }
        }
    }
}

/// True for a structured GEDCOM date value: upper-case keywords and
/// months, single spaces, and a valid Gregorian date in each position —
/// `1850`, `DEC 1815`, `12 DEC 1815`, `ABT 1850` (also `CAL`, `EST`,
/// `BEF`, `AFT`, `TO`), `FROM 1850`, `FROM 1850 TO 1860` and
/// `BET 1850 AND 1860`. Anything else (`30 FEB 1944`, `FEB 1944 15`,
/// `ABT`, mixed case) must be written as a date phrase instead.
pub(crate) fn is_gedcom_date(s: &str) -> bool {
    let words: Vec<&str> = s.split(' ').collect();
    let range = |rest: &[&str], sep: &str| match rest.iter().position(|w| *w == sep) {
        Some(i) => gedcom_simple_date(&rest[..i]) && gedcom_simple_date(&rest[i + 1..]),
        None => false,
    };
    match words.as_slice() {
        ["BET", rest @ ..] => range(rest, "AND"),
        ["FROM", rest @ ..] if rest.contains(&"TO") => range(rest, "TO"),
        ["FROM" | "ABT" | "CAL" | "EST" | "BEF" | "AFT" | "TO", rest @ ..] => {
            gedcom_simple_date(rest)
        }
        all => gedcom_simple_date(all),
    }
}

/// `[[day] month] year` with an upper-case month abbreviation, a 1–4
/// digit year and a day that exists in that month.
fn gedcom_simple_date(words: &[&str]) -> bool {
    let number = |s: &str, max_len: usize| {
        (1..=max_len).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
    };
    let month = |s: &str| {
        MONTHS
            .iter()
            .position(|m| m.to_ascii_uppercase() == s)
            .map(|i| i as u32 + 1)
    };
    let year = |s: &str| number(s, 4).then(|| s.parse::<u32>().ok()).flatten();
    let (day, month, year) = match words {
        [y] => (None, None, year(y)),
        [m, y] => match month(m) {
            Some(m) => (None, Some(m), year(y)),
            None => return false,
        },
        [d, m, y] if number(d, 2) => match month(m) {
            Some(m) => (d.parse().ok(), Some(m), year(y)),
            None => return false,
        },
        _ => return false,
    };
    year.is_some_and(|y| Date::new(day, month, y).is_some())
}

// ----- structured analysis ----------------------------------------------

/// How much of a day a date states. Ordered finest first, so the coarser of
/// two ends is their `max`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DatePrecision {
    /// A specific day is stated (`15 Feb 1944`).
    Day,
    /// A month is stated (`Feb 1944`).
    Month,
    /// Only a year is stated (`1944`).
    Year,
    /// Nothing is stated: blank text, free text or a non-Gregorian calendar.
    Unknown,
}

/// How certain a date field is, as read by [`analyze_date`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateCertainty {
    /// A specific day is stated (`15 Feb 1944`).
    Exact,
    /// Only a month or year is stated: the event happened somewhere in it.
    Partial,
    /// Stated as approximate (`Abt`, `Est`, `Cal`, `~`). The stated interval
    /// is not widened; the timeline draws a soft margin instead.
    Approximate,
    /// Between two dates (`Bet … And …`, `From … To …`), or a numeric date
    /// that reads two ways (`2/3/1944`).
    Bounded,
    /// One side is open (`Bef`, `Aft`, `To`, `From` without an end).
    OpenEnded,
    /// Free text, a dual date, or a non-Gregorian calendar. The text is
    /// kept verbatim and its meaning is not read.
    Unparsed,
    /// Blank text.
    Empty,
}

/// The days a date allows, as day numbers since 1 Jan 1970 (proleptic
/// Gregorian, inclusive). `None` on a side means that side is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateInterval {
    /// The first day the date allows, or `None` when open.
    pub earliest: Option<i64>,
    /// The last day the date allows, or `None` when open.
    pub latest: Option<i64>,
}

impl DateInterval {
    /// The year of the first day the date allows.
    pub fn earliest_year(self) -> Option<i32> {
        self.earliest.map(year_of_day)
    }

    /// The year of the last day the date allows.
    pub fn latest_year(self) -> Option<i32> {
        self.latest.map(year_of_day)
    }
}

fn year_of_day(day: i64) -> i32 {
    civil_from_days(day).0 as i32
}

/// A date field read into what it states. The original text is always kept
/// exactly as stored; nothing here rewrites it or invents a day it does not
/// state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DateAnalysis {
    /// The text exactly as stored.
    pub original: String,
    pub certainty: DateCertainty,
    pub precision: DatePrecision,
    /// The days the text allows. `None` for blank or unparsed text.
    pub interval: Option<DateInterval>,
    /// The non-Gregorian calendar named by an `@#D…@` marker, e.g.
    /// `"JULIAN"` or `"HEBREW"`. `None` for Gregorian or no marker.
    pub calendar: Option<String>,
    /// A range written end first (`Bet 1890 and 1880`); the interval is the
    /// range read either way round.
    pub inverted: bool,
    /// A numeric date valid both as month/day and day/month; the interval
    /// covers both readings.
    pub ambiguous: bool,
}

impl DateAnalysis {
    /// The year of the earliest day allowed, if known.
    pub fn earliest_year(&self) -> Option<i32> {
        self.interval.and_then(DateInterval::earliest_year)
    }

    /// The year of the latest day allowed, if known.
    pub fn latest_year(&self) -> Option<i32> {
        self.interval.and_then(DateInterval::latest_year)
    }

    /// Years of soft margin the timeline draws beyond an approximate date
    /// on each side; `0` for every other certainty.
    pub fn margin_years(&self) -> i32 {
        match self.certainty {
            DateCertainty::Approximate => APPROXIMATE_YEARS as i32,
            _ => 0,
        }
    }

    /// Plain-language description of how certain the date is, for tooltips.
    pub fn description(&self) -> String {
        match self.certainty {
            DateCertainty::Empty => "No date recorded".to_owned(),
            DateCertainty::Unparsed => match &self.calendar {
                Some(name) => format!(
                    "Non-Gregorian calendar ({name}): kept exactly as written and not converted"
                ),
                None => "Free text: kept exactly as written; its meaning is not read".to_owned(),
            },
            DateCertainty::Exact => "Exact day".to_owned(),
            DateCertainty::Partial => match self.precision {
                DatePrecision::Month => "Partial: only the month is known".to_owned(),
                _ => "Partial: only the year is known".to_owned(),
            },
            DateCertainty::Approximate => {
                format!("Approximate: the timeline shows a soft ±{APPROXIMATE_YEARS} year margin")
            }
            DateCertainty::Bounded if self.ambiguous => {
                "Numeric date that reads two ways (month/day or day/month); both are covered"
                    .to_owned()
            }
            DateCertainty::Bounded => {
                let range = format!(
                    "{} and {}",
                    year_text(self.earliest_year()),
                    year_text(self.latest_year())
                );
                if self.inverted {
                    format!("Range written end first: between {range}")
                } else {
                    format!("Between {range}")
                }
            }
            DateCertainty::OpenEnded => match self.interval {
                Some(DateInterval {
                    earliest: None,
                    latest: Some(_),
                }) => format!(
                    "Open-ended: no earliest date (before {})",
                    year_text(self.latest_year())
                ),
                _ => format!(
                    "Open-ended: no latest date (after {})",
                    year_text(self.earliest_year())
                ),
            },
        }
    }
}

fn year_text(year: Option<i32>) -> String {
    year.map_or_else(|| "?".to_owned(), |y| y.to_string())
}

impl Date {
    fn precision(self) -> DatePrecision {
        match (self.day, self.month) {
            (Some(_), _) => DatePrecision::Day,
            (None, Some(_)) => DatePrecision::Month,
            _ => DatePrecision::Year,
        }
    }
}

impl Reading {
    fn precision(self) -> DatePrecision {
        match self {
            Reading::Exact(d) => d.precision(),
            Reading::Ambiguous { .. } => DatePrecision::Day,
        }
    }

    fn is_ambiguous(self) -> bool {
        matches!(self, Reading::Ambiguous { .. })
    }
}

/// `(name, rest)` of an `@#D<NAME>@ rest` calendar marker. GEDCOM calendar
/// names are upper-case words, some with a space (`@#DFRENCH R@`).
fn calendar_marker(s: &str) -> Option<(&str, &str)> {
    let rest = s.strip_prefix("@#D")?;
    let end = rest.find('@')?;
    let name = rest[..end].trim();
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b' ' || b == b'_')
    {
        return None;
    }
    Some((name, rest[end + 1..].trim_start()))
}

/// Reads a date field into a [`DateAnalysis`]: what it states, how precisely
/// and how certainly, and the days it allows.
///
/// * `15 Feb 1944`, `2/15/1944` (unambiguous) → [`DateCertainty::Exact`];
/// * `Feb 1944`, `1944` → [`DateCertainty::Partial`] (the whole month or year);
/// * `Abt`, `Est`, `Cal`, `~`, `c.` → [`DateCertainty::Approximate`]. The
///   stated interval is the year or day named; no extra precision is added;
/// * `Bef`, `Aft`, `To`, `From` without an end → [`DateCertainty::OpenEnded`]
///   with the open side set to `None`;
/// * `Bet … And …` and `From … To …` → [`DateCertainty::Bounded`]. A range
///   written end first is flagged [`DateAnalysis::inverted`];
/// * a numeric date that reads two ways → `Bounded` and `ambiguous`;
/// * `@#DJULIAN@ …`, `@#DHEBREW@ …` and other non-Gregorian markers, dual
///   dates and free text → [`DateCertainty::Unparsed`], kept verbatim;
/// * blank text → [`DateCertainty::Empty`].
///
/// `@#DGREGORIAN@` is read as Gregorian. The original text is always kept.
pub fn analyze_date(raw: &str) -> DateAnalysis {
    let mut out = DateAnalysis {
        original: raw.to_owned(),
        certainty: DateCertainty::Empty,
        precision: DatePrecision::Unknown,
        interval: None,
        calendar: None,
        inverted: false,
        ambiguous: false,
    };
    let mut body = raw.trim();
    if body.is_empty() {
        return out;
    }
    if let Some((name, rest)) = calendar_marker(body) {
        if !name.eq_ignore_ascii_case("GREGORIAN") {
            out.calendar = Some(name.to_ascii_uppercase());
            out.certainty = DateCertainty::Unparsed;
            return out;
        }
        body = rest;
    }
    let Some(phrase) = parse_phrase(body, Tolerance::Exact) else {
        out.certainty = DateCertainty::Unparsed;
        return out;
    };
    let span = |(earliest, latest): (i64, i64)| DateInterval {
        earliest: Some(earliest),
        latest: Some(latest),
    };
    let open = |earliest: Option<i64>, latest: Option<i64>| DateInterval { earliest, latest };
    match phrase {
        Phrase::Plain(r) => {
            out.ambiguous = r.is_ambiguous();
            out.certainty = match r {
                Reading::Exact(d) if d.day.is_some() => DateCertainty::Exact,
                Reading::Exact(_) => DateCertainty::Partial,
                Reading::Ambiguous { .. } => DateCertainty::Bounded,
            };
            out.precision = r.precision();
            out.interval = Some(span(r.bounds()));
        }
        Phrase::Qualified(q, r) => {
            out.ambiguous = r.is_ambiguous();
            out.precision = r.precision();
            let (a, b) = r.bounds();
            match q {
                Qualifier::Abt | Qualifier::Cal | Qualifier::Est => {
                    out.certainty = DateCertainty::Approximate;
                    out.interval = Some(span((a, b)));
                }
                Qualifier::Bef | Qualifier::To => {
                    out.certainty = DateCertainty::OpenEnded;
                    out.interval = Some(open(None, Some(b)));
                }
                Qualifier::Aft | Qualifier::From => {
                    out.certainty = DateCertainty::OpenEnded;
                    out.interval = Some(open(Some(a), None));
                }
            }
        }
        Phrase::Between(x, y) | Phrase::FromTo(x, y) => {
            let ((ax, bx), (ay, by)) = (x.bounds(), y.bounds());
            out.certainty = DateCertainty::Bounded;
            out.precision = x.precision().max(y.precision());
            out.inverted = ax > by;
            out.interval = Some(span((ax.min(ay), bx.max(by))));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_years_respect_leap_days() {
        let day = days_from_civil;
        for n in [-800_000, -1, 0, 1, 59, 11_016, 2_932_896] {
            let (y, m, d) = civil_from_days(n);
            assert_eq!(day(y, m, d), n);
        }
        assert_eq!(
            add_years(day(2020, 1, 1), 1, LeapDay::Mar1),
            day(2021, 1, 1),
            "a leap year is still one year"
        );
        assert_eq!(
            add_years(day(2019, 3, 1), 1, LeapDay::Feb28),
            day(2020, 3, 1)
        );
        assert_eq!(
            add_years(day(2000, 2, 29), 1, LeapDay::Feb28),
            day(2001, 2, 28)
        );
        assert_eq!(
            add_years(day(2000, 2, 29), 1, LeapDay::Mar1),
            day(2001, 3, 1)
        );
        assert_eq!(
            add_years(day(2000, 2, 29), 4, LeapDay::Mar1),
            day(2004, 2, 29)
        );
        assert_eq!(
            add_years(day(1900, 6, 15), 120, LeapDay::Mar1),
            day(2020, 6, 15)
        );
    }

    #[test]
    fn date_spans_are_read_conservatively() {
        let day = |y, m, d| days_from_civil(y, m, d);
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        assert_eq!(date_span("  "), DateSpan::Empty);
        assert_eq!(date_span("spring 1920"), DateSpan::Unknown);
        assert_eq!(date_span("@#DJULIAN@ 1750"), DateSpan::Unknown);
        let s = date_span("15 Feb 1944");
        assert_eq!(
            (s.earliest(), s.latest()),
            (Some(day(1944, 2, 15)), Some(day(1944, 2, 15)))
        );
        let s = date_span("Feb 1944");
        assert_eq!(
            (s.earliest(), s.latest()),
            (Some(day(1944, 2, 1)), Some(day(1944, 2, 29)))
        );
        let s = date_span("1944");
        assert_eq!(
            (s.earliest(), s.latest()),
            (Some(day(1944, 1, 1)), Some(day(1944, 12, 31)))
        );
        let s = date_span("Abt 1900");
        assert!(s.earliest().unwrap() < day(1895, 1, 2));
        assert!(s.latest().unwrap() > day(1905, 12, 30));
        assert_eq!(date_span("BEF 1900").earliest(), None);
        assert_eq!(date_span("after 1900").latest(), None);
        let s = date_span("Bet 1890 and 1880");
        assert!(matches!(s, DateSpan::Known { inverted: true, .. }));
        assert_eq!(
            (s.earliest(), s.latest()),
            (Some(day(1880, 1, 1)), Some(day(1890, 12, 31)))
        );
        assert!(matches!(
            date_span("Bet 1880 and 1890"),
            DateSpan::Known {
                inverted: false,
                ..
            }
        ));
        // An ambiguous numeric date covers both readings.
        let s = date_span("2/3/1944");
        assert_eq!(
            (s.earliest(), s.latest()),
            (Some(day(1944, 2, 3)), Some(day(1944, 3, 2)))
        );
    }

    #[test]
    fn gedcom_date_grammar_and_calendar_validity() {
        for ok in [
            "1850",
            "850",
            "DEC 1815",
            "12 DEC 1815",
            "29 FEB 2000",
            "ABT 1850",
            "CAL 1850",
            "EST 3 MAR 1850",
            "BEF 1850",
            "AFT 1850",
            "TO 1850",
            "FROM 1850",
            "FROM 1 JAN 1900 TO 1901",
            "BET 1850 AND 1860",
            "BET JAN 1850 AND 4 MAR 1860",
        ] {
            assert!(is_gedcom_date(ok), "{ok}");
        }
        for bad in [
            "",
            " 1850",
            "1850 ",
            "ABT  1850",
            "30 FEB 1944",
            "31 APR 1944",
            "29 FEB 1900",
            "0 FEB 1944",
            "FEB 1944 15",
            "1944 FEB 15",
            "15 FEB",
            "FEB",
            "DEC",
            "ABT",
            "BET 1850",
            "BET 1850 AND",
            "BET AND 1860",
            "FROM 1850 TO",
            "ABT ABT 1850",
            "AND 1850",
            "12345",
            "0",
            "123 FEB 1944",
            "15 Feb 1944",
            "abt 1850",
            "c. 1850",
            "1850-03",
            "1850/51",
        ] {
            assert!(!is_gedcom_date(bad), "{bad}");
        }
    }

    #[test]
    fn full_dates_normalize_to_day_month_year() {
        for raw in [
            "1944-02-15",
            "1944/02/15",
            "February 15, 1944",
            "february 15 1944",
            "Feb 15 1944",
            "Feb. 15, 1944",
            "Feb 15th, 1944",
            "15 February 1944",
            "15th of February 1944",
            "15 FEB 1944",
            "15-Feb-1944",
            "2/15/1944",
            "15/2/1944",
            "15.02.1944",
            "  15   Feb  1944 ",
        ] {
            let expected = if raw.contains(" of ") {
                raw
            } else {
                "15 Feb 1944"
            };
            assert_eq!(normalize_date(raw), expected, "{raw:?}");
        }
        assert_eq!(normalize_date("Sept 3 1939"), "3 Sep 1939");
        assert_eq!(normalize_date("1 jan 1900"), "1 Jan 1900");
        assert_eq!(normalize_date("29 Feb 2000"), "29 Feb 2000");
        assert_eq!(normalize_date("3/3/1944"), "3 Mar 1944", "same either way");
    }

    #[test]
    fn partial_dates_normalize() {
        assert_eq!(normalize_date("February 1944"), "Feb 1944");
        assert_eq!(normalize_date("feb, 1944"), "Feb 1944");
        assert_eq!(normalize_date("1944-02"), "Feb 1944");
        assert_eq!(normalize_date("2/1944"), "Feb 1944");
        assert_eq!(normalize_date(" 1944 "), "1944");
        assert_eq!(normalize_date("850"), "850");
    }

    #[test]
    fn qualifiers_normalize() {
        for raw in [
            "c. 1920",
            "c 1920",
            "c.1920",
            "ca. 1920",
            "circa 1920",
            "~1920",
            "~ 1920",
            "about 1920",
            "ABT 1920",
            "abt. 1920",
            "approx. 1920",
        ] {
            assert_eq!(normalize_date(raw), "Abt 1920", "{raw:?}");
        }
        assert_eq!(normalize_date("before 1890"), "Bef 1890");
        assert_eq!(normalize_date("bef. 1890"), "Bef 1890");
        assert_eq!(normalize_date("after 1910"), "Aft 1910");
        assert_eq!(normalize_date("AFT 1910"), "Aft 1910");
        assert_eq!(normalize_date("est 1700"), "Est 1700");
        assert_eq!(normalize_date("calculated 1700"), "Cal 1700");
        assert_eq!(normalize_date("about March 3, 1920"), "Abt 3 Mar 1920");
        assert_eq!(normalize_date("to 1890"), "To 1890");
        assert_eq!(normalize_date("from 1880"), "From 1880");
    }

    #[test]
    fn ranges_normalize() {
        for raw in [
            "between 1880 and 1890",
            "Between 1880 And 1890",
            "bet 1880 and 1890",
            "BET 1880 AND 1890",
            "bet. 1880 & 1890",
            "between 1880-1890",
        ] {
            assert_eq!(normalize_date(raw), "Bet 1880 and 1890", "{raw:?}");
        }
        assert_eq!(
            normalize_date("between jan 1880 and 1890-03-04"),
            "Bet Jan 1880 and 4 Mar 1890"
        );
        assert_eq!(normalize_date("from 1880 to 1890"), "From 1880 to 1890");
        assert_eq!(normalize_date("FROM 1880 TO 1890"), "From 1880 to 1890");
    }

    #[test]
    fn ambiguous_custom_and_non_gregorian_dates_are_untouched() {
        for raw in [
            "",
            "   ",
            "2/3/1944",
            "02/03/1944",
            "2.3.1944",
            "abt 2/3/1944",
            "between 2/3/1880 and 1890",
            "2/3/44",
            "15 Feb 44",
            "30 Feb 1944",
            "31/4/1944",
            "13/13/1944",
            "29 Feb 1700",
            "1750/51",
            "15 Feb 1750/51",
            "@#DJULIAN@ 15 FEB 1700",
            "@#DHEBREW@ 1 TSH 5700",
            "spring 1920",
            "(stillborn)",
            "INT 1920 (per census)",
            "1880-1890",
            "1880 - 1890",
            "about then",
            "abt",
            "between 1880",
            "Feb",
            "15 Feb",
            "19",
            "12345",
            "0944",
            "1920?",
            "1920 BC",
            "15th 1944",
            "Feb 1944 15",
            "1944 Feb 15",
            "Feb 123rd 1944",
            "Feb 15xx 1944",
            "Feb 0944",
            "12-1944x",
            "2/15/1944/1",
            "2/15-1944",
        ] {
            assert_eq!(normalize_date(raw), raw, "{raw:?}");
        }
    }

    #[test]
    fn normalizing_is_idempotent() {
        for raw in [
            "February 15, 1944",
            "c. 1920",
            "between 1880 and 1890",
            "from 1880 to 1890",
            "feb 1944",
            "2/3/1944",
            "spring 1920",
        ] {
            let once = normalize_date(raw);
            assert_eq!(normalize_date(&once), once, "{raw:?}");
        }
    }

    fn texts(s: &[DateSuggestion]) -> Vec<&str> {
        s.iter().map(|s| s.text.as_str()).collect()
    }

    #[test]
    fn ambiguous_slash_dates_suggest_both_readings() {
        let s = suggest_dates("2/3/1944", 10);
        assert_eq!(texts(&s), ["3 Feb 1944", "2 Mar 1944"]);
        assert_eq!(s[0].hint, DateHint::MonthFirst);
        assert_eq!(s[1].hint, DateHint::DayFirst);
        assert_eq!(
            texts(&suggest_dates("abt 2/3/1944", 10)),
            ["Abt 3 Feb 1944", "Abt 2 Mar 1944"]
        );
        // Only one reading is valid: it is the standard form.
        let s = suggest_dates("2/15/1944", 1);
        assert_eq!(texts(&s), ["15 Feb 1944"]);
        assert_eq!(s[0].hint, DateHint::Standard);
    }

    #[test]
    fn plain_dates_suggest_standard_form_then_qualifier_templates() {
        let s = suggest_dates("feb 15 1944", 10);
        assert_eq!(
            texts(&s),
            [
                "15 Feb 1944",
                "Abt 15 Feb 1944",
                "Bef 15 Feb 1944",
                "Aft 15 Feb 1944",
                "Bet 15 Feb 1944 and ",
            ]
        );
        assert_eq!(s[0].hint, DateHint::Standard);
        assert_eq!(s[4].hint, DateHint::Between);
        // Already standard: only the templates.
        assert_eq!(
            texts(&suggest_dates("1920", 10)),
            ["Abt 1920", "Bef 1920", "Aft 1920", "Bet 1920 and "]
        );
        assert_eq!(suggest_dates("1920", 2).len(), 2);
    }

    #[test]
    fn qualified_and_partial_queries_suggest_templates() {
        assert_eq!(texts(&suggest_dates("circa 1920", 10)), ["Abt 1920"]);
        assert!(suggest_dates("Abt 1920", 10).is_empty(), "already standard");
        assert_eq!(texts(&suggest_dates("bet 1880", 10)), ["Bet 1880 and "]);
        assert_eq!(
            texts(&suggest_dates("between feb 1880", 10)),
            ["Bet Feb 1880 and "]
        );
        assert_eq!(texts(&suggest_dates("ab", 10)), ["Abt "]);
        assert_eq!(texts(&suggest_dates("a", 10)), ["Abt ", "Aft "]);
        assert_eq!(texts(&suggest_dates("c.", 10)), ["Abt ", "Cal "]);
        assert_eq!(texts(&suggest_dates("Bef", 10)), ["Bef "]);
        let s = suggest_dates("be", 10);
        assert_eq!(texts(&s), ["Bef ", "Bet "]);
        assert_eq!(s[1].hint.label(), "between … and …");
    }

    #[test]
    fn nothing_is_suggested_for_empty_or_unknown_text() {
        assert!(suggest_dates("", 5).is_empty());
        assert!(suggest_dates("   ", 5).is_empty());
        assert!(suggest_dates("1920", 0).is_empty());
        assert!(suggest_dates("19", 5).is_empty());
        assert!(suggest_dates("spring 1920", 5).is_empty());
        assert!(suggest_dates("30 Feb 1944", 5).is_empty());
        assert!(suggest_dates("@#DJULIAN@ 1700", 5).is_empty());
    }

    #[test]
    fn misspelled_months_are_suggested_never_normalized() {
        for (raw, expected) in [
            ("Febuary 15, 1944", "15 Feb 1944"),
            ("febuary 15 1944", "15 Feb 1944"),
            ("15 Februayr 1944", "15 Feb 1944"),
            ("Septmeber 6, 1977", "6 Sep 1977"),
            ("Setpember 6 1977", "6 Sep 1977"),
            ("Januray 1920", "Jan 1920"),
            ("Janury 1920", "Jan 1920"),
            ("Agust 3, 1901", "3 Aug 1901"),
            ("Aprl 1850", "Apr 1850"),
            ("aril 1920", "Apr 1920"),
            ("Marc 1920", "Mar 1920"),
            ("Juen 1850", "Jun 1850"),
            ("Marhc 3 1920", "3 Mar 1920"),
            ("Ocotber 31, 1899", "31 Oct 1899"),
            ("Novmber 1918", "Nov 1918"),
            ("Decmeber 25, 1900", "25 Dec 1900"),
            ("Setp 3 1939", "3 Sep 1939"),
            ("15-Febuary-1944", "15 Feb 1944"),
        ] {
            let s = suggest_dates(raw, 1);
            assert_eq!(texts(&s), [expected], "{raw:?}");
            assert_eq!(s[0].hint, DateHint::Standard);
            assert_eq!(normalize_date(raw), raw, "{raw:?} is left as typed");
        }
        // Typos inside qualified dates and ranges.
        assert_eq!(
            suggest_dates("about Febuary 1944", 1)[0].text,
            "Abt Feb 1944"
        );
        assert_eq!(normalize_date("about Febuary 1944"), "about Febuary 1944");
        let raw = "between Januray 1880 and Decmeber 1890";
        assert_eq!(suggest_dates(raw, 1)[0].text, "Bet Jan 1880 and Dec 1890");
        assert_eq!(normalize_date(raw), raw);
        // The calendar is still checked after the correction.
        assert!(suggest_dates("Febuary 30, 1944", 5).is_empty());
    }

    #[test]
    fn exact_month_names_always_win() {
        assert_eq!(normalize_date("May 1920"), "May 1920");
        assert_eq!(normalize_date("Mar 1920"), "Mar 1920");
        assert_eq!(normalize_date("march 1920"), "Mar 1920");
        assert_eq!(normalize_date("june 1920"), "Jun 1920");
        assert_eq!(normalize_date("july 1920"), "Jul 1920");
        assert_eq!(normalize_date("Sept 1920"), "Sep 1920");
        assert_eq!(month_number("may", Tolerance::Exact), Some(5));
        assert_eq!(month_number("june", Tolerance::Exact), Some(6));
        assert_eq!(month_number("july", Tolerance::Exact), Some(7));
    }

    #[test]
    fn short_ambiguous_and_non_month_words_never_misfire() {
        for raw in [
            // Too short to correct.
            "Ma 1920",
            "Mai 1920",
            "Jnu 1920",
            "Fbe 1920",
            "Sep. 1920x",
            // Equally close to two months.
            "Juny 1920",
            "Jule 1920",
            "Mayr 1920",
            // Real words one substitution or more away from a month.
            "Mary 1920",
            "junk 1920",
            "jury 1920",
            "match 1920",
            "Augusta Georgia 1920",
            "spring 1920",
            "summer 1920",
            "winter 1920",
            "fall 1920",
            "Easter 1920",
            "Monday 1920",
            "Octavia 1920",
            "Marion 1920",
            // Wrong first letter of a short word.
            "Uly 1920",
            "Ugust 1920",
        ] {
            assert_eq!(normalize_date(raw), raw, "{raw:?}");
            assert!(
                suggest_dates(raw, 5).is_empty(),
                "{raw:?}: {:?}",
                suggest_dates(raw, 5)
            );
        }
    }

    #[test]
    fn blur_never_rewrites_misspelled_or_free_form_words() {
        for raw in [
            "aril 1920",
            "Marc 1920",
            "Febuary 15, 1944",
            "Septmeber 6, 1977",
            "abt Febuary 15, 1944",
            "augusts 1920",
            "Auguat 1920",
            "Augusta 1920",
            "Sebtembr 1920",
            "Ebruary 15, 1944",
            "formed 1920",
            "forms 1920",
            "abotu 1920",
            "circ 1920",
            "befroe 1890",
            "betwen 1880 and 1890",
            "form 1880 to 1890",
            "abotu Febuary 15, 1944",
            "around-ish 1920",
        ] {
            assert_eq!(normalize_date(raw), raw, "{raw:?}");
        }
        // Exact names and abbreviations are still normalized.
        assert_eq!(normalize_date("April 1920"), "Apr 1920");
        assert_eq!(normalize_date("mar 1920"), "Mar 1920");
        assert_eq!(normalize_date("abt February 15, 1944"), "Abt 15 Feb 1944");
    }

    #[test]
    fn misspelled_qualifiers_are_suggested_not_rewritten() {
        let first = |q: &str| suggest_dates(q, 1).first().map(|s| s.text.clone());
        for raw in [
            "abotu 1920",
            "abuot 1920",
            "abut 1920",
            "circ 1920",
            "cirac 1920",
            "arond 1920",
        ] {
            assert_eq!(first(raw).as_deref(), Some("Abt 1920"), "{raw:?}");
            assert_eq!(normalize_date(raw), raw, "{raw:?}");
        }
        assert_eq!(first("befroe 1890").as_deref(), Some("Bef 1890"));
        assert_eq!(first("aftre 1910").as_deref(), Some("Aft 1910"));
        assert_eq!(first("calcualted 1700").as_deref(), Some("Cal 1700"));
        assert_eq!(first("estimtaed 1700").as_deref(), Some("Est 1700"));
        assert_eq!(
            first("betwen 1880 and 1890").as_deref(),
            Some("Bet 1880 and 1890")
        );
        assert_eq!(first("frmo 1880").as_deref(), Some("From 1880"));
        assert_eq!(
            first("form 1880 to 1890").as_deref(),
            Some("From 1880 to 1890")
        );
        assert_eq!(
            first("abotu Febuary 15, 1944").as_deref(),
            Some("Abt 15 Feb 1944"),
            "both corrected"
        );
        // Short or unrelated words, or no date after them: nothing.
        for raw in [
            "abo 1920",
            "ab 1920",
            "cr 1920",
            "abotu then",
            "INT 1920",
            "around about 1920",
            "until 1920",
            "after-ish 1920",
            "formed 1920",
        ] {
            assert!(suggest_dates(raw, 5).is_empty(), "{raw:?}");
            assert_eq!(normalize_date(raw), raw, "{raw:?}");
        }
    }

    #[test]
    fn looser_month_typos_are_only_suggested() {
        for (raw, expected) in [
            ("augusts 1920", "Aug 1920"),
            ("Auguat 1920", "Aug 1920"),
            ("Sebtembr 1920", "Sep 1920"),
            ("Ebruary 15, 1944", "15 Feb 1944"),
            ("Xeptember 6, 1977", "6 Sep 1977"),
        ] {
            let s = suggest_dates(raw, 1);
            assert_eq!(texts(&s), [expected], "{raw:?}");
            assert_eq!(s[0].hint, DateHint::Standard);
            assert_eq!(normalize_date(raw), raw, "{raw:?}");
        }
    }

    #[test]
    fn misspelled_dates_suggest_the_corrected_standard_form() {
        let s = suggest_dates("Febuary 15, 1944", 10);
        assert_eq!(
            texts(&s),
            [
                "15 Feb 1944",
                "Abt 15 Feb 1944",
                "Bef 15 Feb 1944",
                "Aft 15 Feb 1944",
                "Bet 15 Feb 1944 and ",
            ]
        );
        assert_eq!(s[0].hint, DateHint::Standard);
        assert_eq!(suggest_dates("Septmeber 6, 1977", 1)[0].text, "6 Sep 1977");
        assert_eq!(suggest_dates("Januray 1920", 1)[0].text, "Jan 1920");
        assert_eq!(
            texts(&suggest_dates("betwen Febuary 1880", 10)),
            ["Bet Feb 1880 and "]
        );
        assert_eq!(texts(&suggest_dates("abotu 1920", 10)), ["Abt 1920"]);
        // A mistyped qualifier on its own offers its template.
        assert_eq!(texts(&suggest_dates("abotu", 10)), ["Abt "]);
        assert_eq!(texts(&suggest_dates("befroe", 10)), ["Bef "]);
        assert_eq!(texts(&suggest_dates("betwen", 10)), ["Bet "]);
        assert!(suggest_dates("frmo", 10).is_empty(), "no From template");
        assert!(suggest_dates("xbout", 10).is_empty());
    }
}
