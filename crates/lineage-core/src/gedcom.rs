//! GEDCOM 5.5.1 / 7.0 import and export.
//!
//! Import understands the subset of GEDCOM that maps onto the Lineage
//! model: `INDI` records (name with its `NPFX` / `GIVN` / `SPFX` / `SURN` /
//! `NSFX` pieces, `SEX`, birth and death date and place, notes, `TITL` title or
//! epithet, and the Lineage `_HOUSE` / `_RULER` extensions for house and
//! ruler status),
//! `FAM` records (`HUSB`/`WIFE` partners, marriage date and place, `CHIL`
//! children) and shared `NOTE` / `SNOTE` records. Everything else is skipped and reported as a
//! non-fatal [`GedcomWarning`]. Data that would violate a
//! [`TreeDocument`] invariant in a way that cannot be safely dropped
//! (ancestry cycles, partners who are ancestor and descendant) is
//! rejected with a [`GedcomError`].
//!
//! Export writes UTF-8 GEDCOM 5.5.1 by default (or 7.0 via
//! [`export_gedcom_as`]). Imported people always get fresh sequential ids
//! in file order (external xrefs are never trusted as ids), so exporting a
//! gap-free document and importing it again reproduces it exactly.
//! Names, dates and places that standard GEDCOM cannot carry verbatim (a
//! literal `/`, line breaks, irregular whitespace) are written in their
//! normalised standard form plus a `_FULLNAME` / `_FULLDATE` /
//! `_FULLPLACE` extension holding the exact text; [`export_gedcom_report`] lists each such value, since other
//! programs will only see the normalised form.
//!
//! Structured name parts ([`crate::NameParts`]) are exported as `NAME`
//! pieces beside a `NAME` value built from them ("Dr. Jan /van der Berg/
//! Jr.") only when a person has an explicit override, so the pieces of
//! other programs' files survive a round trip. Without an override the
//! `NAME` value is built from the parts parsed from the display name.
//!
//! Sex is written as `SEX F` / `M` / `U`, and [`Sex::Other`] as `SEX X`
//! in 7.0. GEDCOM 5.5.1 only defines `M`, `F` and `U`, so there it is
//! written as the standard `SEX U` plus a `_SEX X` extension that Lineage
//! reads back exactly (listed by [`export_gedcom_report`]). An unspecified
//! sex writes no `SEX` line. Import accepts `M`/`F`/`X`/`U` in either
//! version, case-insensitively.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::Path;

use thiserror::Error;

use crate::file::write_atomic;
use crate::model::{MarriageData, PersonData, PersonId, Sex, TreeDocument, TreeError};
use crate::names::{complete_gedcom_parts, NamePart, NameParts};

/// Conventional GEDCOM file extension (without the dot).
pub const GEDCOM_EXTENSION: &str = "ged";

/// Maximum bytes of text put on one exported line before wrapping with
/// `CONC` (5.5.1 limits whole lines to 255 characters).
const MAX_VALUE_BYTES: usize = 200;

/// Extension tag marking an exported family whose two parents are not
/// partners in Lineage (they share children only).
const NOT_PARTNERS_TAG: &str = "_NOPARTNER";

/// Extension tag under `NAME` holding the exact Lineage name when the
/// standard `NAME` value cannot represent it (a literal `/`, line breaks or
/// irregular whitespace).
const FULL_NAME_TAG: &str = "_FULLNAME";

/// Extension tag under `DATE` holding the exact Lineage date text when the
/// standard date value or phrase would not read back identically.
const FULL_DATE_TAG: &str = "_FULLDATE";

/// Extension tag under `PLAC` holding the exact Lineage place text when the
/// standard place value would not read back identically.
const FULL_PLACE_TAG: &str = "_FULLPLACE";

/// Extension tag under `TITL` holding the exact Lineage title text when the
/// standard (whitespace-tidied) title would not read back identically.
const FULL_TITLE_TAG: &str = "_FULLTITLE";

/// Extension tag on `INDI` holding the person's house / dynasty name.
const HOUSE_TAG: &str = "_HOUSE";

/// Extension tag on `INDI` (value `Y`) marking a ruler for the
/// succession line.
const RULER_TAG: &str = "_RULER";

/// Extension tag under a 5.5.1 `SEX U` (value `X`) marking
/// [`Sex::Other`], which 5.5.1 has no standard value for.
const EXACT_SEX_TAG: &str = "_SEX";

/// Sub-tag of the exact-value extensions naming how their value
/// is encoded. Without it the value is taken literally.
const ENCODING_TAG: &str = "_ENC";

/// [`ENCODING_TAG`] value for [`escape_extension`] encoding.
const ESCAPE_ENCODING: &str = "esc1";

/// GEDCOM dialect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GedcomVersion {
    V551,
    V70,
}

impl GedcomVersion {
    pub fn as_str(self) -> &'static str {
        match self {
            GedcomVersion::V551 => "5.5.1",
            GedcomVersion::V70 => "7.0",
        }
    }
}

/// Fatal import errors.
#[derive(Debug, Error)]
pub enum GedcomError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("the file is not valid UTF-8 text")]
    Encoding,
    #[error("not a GEDCOM file: it must start with a HEAD record")]
    MissingHeader,
    #[error("unsupported GEDCOM version {0} (supported: 5.5.1 and 7.0)")]
    UnsupportedVersion(String),
    #[error("line {line}: malformed GEDCOM: {reason}")]
    Malformed { line: usize, reason: String },
    #[error("line {line}: invalid family tree: {reason}")]
    InvalidTree { line: usize, reason: String },
}

/// Non-fatal problems found while importing. The import still succeeds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GedcomWarning {
    /// The header has no `GEDC.VERS`; the file was read as 5.5.1.
    MissingVersion,
    /// The header declares a character set other than UTF-8/ASCII; the
    /// text was read as UTF-8 anyway.
    UnsupportedCharset(String),
    /// The file has no `TRLR` record.
    MissingTrailer,
    /// A tag Lineage does not store. Repeats of the same tag path are
    /// counted in one warning, which points at the first occurrence.
    UnsupportedTag {
        path: String,
        line: usize,
        count: usize,
    },
    /// A cross-reference to a record that does not exist.
    UnresolvedPointer { line: usize, pointer: String },
    /// A repeated single-valued field (e.g. a second `NAME`); only the
    /// first was kept.
    ExtraValue { line: usize, path: String },
    /// A relationship that was dropped because Lineage cannot hold it.
    SkippedLink { line: usize, reason: String },
    /// A value Lineage read but could not keep, e.g. a `DATE.PHRASE` next
    /// to a date value.
    DiscardedValue {
        line: usize,
        path: String,
        value: String,
    },
}

impl fmt::Display for GedcomWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GedcomWarning::MissingVersion => {
                write!(f, "no GEDCOM version in header; read as 5.5.1")
            }
            GedcomWarning::UnsupportedCharset(c) => {
                write!(f, "character set {c} is not supported; read as UTF-8")
            }
            GedcomWarning::MissingTrailer => write!(f, "file has no TRLR record"),
            GedcomWarning::UnsupportedTag { path, line, count } => {
                if *count == 1 {
                    write!(f, "line {line}: {path} is not supported and was skipped")
                } else {
                    write!(
                        f,
                        "line {line}: {path} is not supported; skipped {count} times"
                    )
                }
            }
            GedcomWarning::UnresolvedPointer { line, pointer } => {
                write!(f, "line {line}: {pointer} does not refer to any record")
            }
            GedcomWarning::ExtraValue { line, path } => {
                write!(f, "line {line}: extra {path} ignored (first one kept)")
            }
            GedcomWarning::SkippedLink { line, reason } => {
                write!(f, "line {line}: relationship skipped: {reason}")
            }
            GedcomWarning::DiscardedValue { line, path, value } => {
                write!(f, "line {line}: {path} “{value}” was discarded")
            }
        }
    }
}

/// A successfully imported tree plus everything that was skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GedcomImportResult {
    pub document: TreeDocument,
    pub warnings: Vec<GedcomWarning>,
    pub version: GedcomVersion,
}

// ----- parsing -------------------------------------------------------------

/// One GEDCOM structure with its substructures.
#[derive(Debug)]
struct Node {
    line: usize,
    xref: Option<String>,
    tag: String,
    /// Line value exactly as written (escapes not decoded).
    raw: String,
    /// Decoded text value including `CONT`/`CONC` continuations.
    text: String,
    children: Vec<Node>,
}

impl Node {
    /// The pointer value, if the line value is a cross-reference.
    fn pointer(&self) -> Option<&str> {
        is_pointer(&self.raw).then_some(self.raw.as_str())
    }
}

fn is_pointer(v: &str) -> bool {
    v.len() > 2
        && v.starts_with('@')
        && v.ends_with('@')
        && !v[1..v.len() - 1].contains('@')
        && !v[1..].starts_with('#')
}

fn malformed(line: usize, reason: impl Into<String>) -> GedcomError {
    GedcomError::Malformed {
        line,
        reason: reason.into(),
    }
}

/// Parses one non-blank line into (level, xref, tag, value).
fn parse_line(
    num: usize,
    raw: &str,
) -> Result<(usize, Option<String>, String, String), GedcomError> {
    let s = raw.trim_start();
    let level_end = s.find(' ').unwrap_or(s.len());
    let level_str = &s[..level_end];
    if level_str.is_empty() || !level_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(malformed(
            num,
            format!("expected a level number in {raw:?}"),
        ));
    }
    let level: usize = level_str
        .parse()
        .map_err(|_| malformed(num, "level number is too large"))?;
    let mut rest = s[level_end..].trim_start_matches(' ');
    let mut xref = None;
    if rest.starts_with('@') {
        let close = rest[1..]
            .find('@')
            .map(|i| i + 1)
            .ok_or_else(|| malformed(num, "unterminated cross-reference id"))?;
        if close == 1 {
            return Err(malformed(num, "empty cross-reference id"));
        }
        xref = Some(rest[..=close].to_owned());
        rest = &rest[close + 1..];
        if !rest.starts_with(' ') {
            return Err(malformed(num, "missing tag after cross-reference id"));
        }
        rest = rest.trim_start_matches(' ');
    }
    let tag_end = rest.find(' ').unwrap_or(rest.len());
    let tag = &rest[..tag_end];
    if tag.is_empty() {
        return Err(malformed(num, "missing tag"));
    }
    if !tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(malformed(num, format!("invalid tag {tag:?}")));
    }
    // Exactly one delimiter separates tag and value; the rest is verbatim.
    let value = rest.get(tag_end + 1..).unwrap_or("");
    Ok((level, xref, tag.to_owned(), value.to_owned()))
}

/// Builds the record tree. Continuations are merged later, once the
/// version (which decides escaping rules) is known.
fn parse_records(text: &str) -> Result<Vec<Node>, GedcomError> {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut records = Vec::new();
    let mut stack: Vec<Node> = Vec::new();

    fn pop_into(stack: &mut Vec<Node>, records: &mut Vec<Node>) {
        let node = stack.pop().expect("caller checks non-empty");
        match stack.last_mut() {
            Some(parent) => parent.children.push(node),
            None => records.push(node),
        }
    }

    for (i, raw) in text.split('\n').enumerate() {
        let num = i + 1;
        if raw.trim().is_empty() {
            continue;
        }
        let (level, xref, tag, value) = parse_line(num, raw)?;
        if level > stack.len() {
            return Err(malformed(
                num,
                format!(
                    "level {level} cannot follow level {}",
                    stack.len().saturating_sub(1)
                ),
            ));
        }
        while stack.len() > level {
            pop_into(&mut stack, &mut records);
        }
        stack.push(Node {
            line: num,
            xref,
            tag,
            raw: value,
            text: String::new(),
            children: Vec::new(),
        });
    }
    while !stack.is_empty() {
        pop_into(&mut stack, &mut records);
    }
    Ok(records)
}

/// Decodes `@@` escapes of one line value.
fn decode_line(raw: &str, version: GedcomVersion) -> String {
    match version {
        // 5.5.1 doubles every `@`, decoded after continuations are joined.
        GedcomVersion::V551 => raw.to_owned(),
        // 7.0 only doubles a leading `@`.
        GedcomVersion::V70 => match raw.strip_prefix("@@") {
            Some(rest) => format!("@{rest}"),
            None => raw.to_owned(),
        },
    }
}

/// Fills `text` from the value and its `CONT`/`CONC` children, which are
/// then removed.
fn merge_continuations(node: &mut Node, version: GedcomVersion) {
    let mut text = decode_line(&node.raw, version);
    let mut rest = Vec::with_capacity(node.children.len());
    for child in std::mem::take(&mut node.children) {
        match child.tag.as_str() {
            "CONT" => {
                text.push('\n');
                text.push_str(&decode_line(&child.raw, version));
            }
            "CONC" => text.push_str(&decode_line(&child.raw, version)),
            _ => rest.push(child),
        }
    }
    if version == GedcomVersion::V551 {
        text = text.replace("@@", "@");
    }
    node.text = text;
    node.children = rest;
    for c in &mut node.children {
        merge_continuations(c, version);
    }
}

fn child<'a>(node: &'a Node, tag: &str) -> Option<&'a Node> {
    node.children.iter().find(|c| c.tag == tag)
}

// ----- import --------------------------------------------------------------

#[derive(Default)]
struct Importer {
    warnings: Vec<GedcomWarning>,
    /// tag path -> (first line, count)
    unsupported: BTreeMap<String, (usize, usize)>,
}

impl Importer {
    fn unsupported(&mut self, path: String, line: usize) {
        let e = self.unsupported.entry(path).or_insert((line, 0));
        e.1 += 1;
    }

    /// Reports `node` and, implicitly, everything beneath it as unsupported.
    fn skip(&mut self, parent_path: &str, node: &Node) {
        self.unsupported(format!("{parent_path}.{}", node.tag), node.line);
    }

    fn finish(mut self) -> Vec<GedcomWarning> {
        let mut tags: Vec<_> = std::mem::take(&mut self.unsupported)
            .into_iter()
            .map(|(path, (line, count))| GedcomWarning::UnsupportedTag { path, line, count })
            .collect();
        tags.sort_by_key(|w| match w {
            GedcomWarning::UnsupportedTag { line, .. } => *line,
            _ => 0,
        });
        self.warnings.extend(tags);
        self.warnings
    }

    fn read_header(&mut self, head: &Node) -> Result<GedcomVersion, GedcomError> {
        let version = match child(head, "GEDC").and_then(|g| child(g, "VERS")) {
            Some(v) => {
                let s = v.raw.trim();
                if s.starts_with("5.") {
                    GedcomVersion::V551
                } else if s.starts_with("7.") {
                    GedcomVersion::V70
                } else {
                    return Err(GedcomError::UnsupportedVersion(s.to_owned()));
                }
            }
            None => {
                self.warnings.push(GedcomWarning::MissingVersion);
                GedcomVersion::V551
            }
        };
        if let Some(c) = child(head, "CHAR") {
            let cs = c.raw.trim().to_ascii_uppercase();
            if !matches!(cs.as_str(), "UTF-8" | "UTF8" | "ASCII") {
                self.warnings
                    .push(GedcomWarning::UnsupportedCharset(c.raw.trim().to_owned()));
            }
        }
        // Everything else in the header is reported, except the producing
        // software (`SOUR`) and the submitter pointer, which are metadata
        // about the file rather than the tree.
        for c in &head.children {
            match c.tag.as_str() {
                "GEDC" => {
                    for gc in &c.children {
                        if !matches!(gc.tag.as_str(), "VERS" | "FORM") {
                            self.skip("HEAD.GEDC", gc);
                        }
                    }
                }
                "CHAR" => {
                    for gc in &c.children {
                        self.skip("HEAD.CHAR", gc);
                    }
                }
                "SOUR" | "SUBM" => {}
                _ => self.skip("HEAD", c),
            }
        }
        Ok(version)
    }

    /// Submitter records carry no tree data. Their `NAME` is expected
    /// metadata; anything else is reported as skipped.
    fn read_subm(&mut self, subm: &Node) {
        for c in &subm.children {
            if c.tag != "NAME" {
                self.skip("SUBM", c);
            }
        }
    }

    /// Value of an exact-value extension tag: decoded only when marked
    /// `_ENC esc1`, else literal (so backslashes in unmarked values stay).
    fn read_extension(&mut self, node: &Node, parent_path: &str) -> String {
        let path = format!("{parent_path}.{}", node.tag);
        let mut escaped = false;
        let mut enc_seen = false;
        for c in &node.children {
            match c.tag.as_str() {
                ENCODING_TAG if enc_seen => self.warnings.push(GedcomWarning::ExtraValue {
                    line: c.line,
                    path: format!("{path}.{ENCODING_TAG}"),
                }),
                ENCODING_TAG => {
                    enc_seen = true;
                    if c.raw.trim() == ESCAPE_ENCODING {
                        escaped = true;
                    } else {
                        self.warnings.push(GedcomWarning::DiscardedValue {
                            line: c.line,
                            path: format!("{path}.{ENCODING_TAG}"),
                            value: c.raw.trim().to_owned(),
                        });
                    }
                }
                _ => self.skip(&path, c),
            }
        }
        if escaped {
            unescape_extension(&node.text)
        } else {
            node.text.clone()
        }
    }

    /// Reads the date and place of a `BIRT`/`DEAT`/`MARR` event.
    fn read_event(&mut self, event: &Node, path: &str) -> EventData {
        let mut date: Option<String> = None;
        let mut place: Option<String> = None;
        for c in &event.children {
            match c.tag.as_str() {
                "DATE" => {
                    if date.is_some() {
                        self.warnings.push(GedcomWarning::ExtraValue {
                            line: c.line,
                            path: format!("{path}.DATE"),
                        });
                        continue;
                    }
                    let phrase = child(c, "PHRASE");
                    let full = child(c, FULL_DATE_TAG);
                    // Only the first PHRASE / exact-date extension is read.
                    for tag in ["PHRASE", FULL_DATE_TAG] {
                        self.extra_children(c, tag, &format!("{path}.DATE"));
                    }
                    let d = match full {
                        // Exact Lineage text wins; the standard forms beside
                        // it are its lossy rendering.
                        Some(f) => self.read_extension(f, &format!("{path}.DATE")),
                        None => {
                            let d = date_from_parts(&c.text, phrase.map(|p| p.text.as_str()));
                            if let Some(p) = phrase {
                                if !c.text.trim().is_empty() && !p.text.trim().is_empty() {
                                    self.warnings.push(GedcomWarning::DiscardedValue {
                                        line: p.line,
                                        path: format!("{path}.DATE.PHRASE"),
                                        value: p.text.trim().to_owned(),
                                    });
                                }
                            }
                            d
                        }
                    };
                    for gc in &c.children {
                        if gc.tag != "PHRASE" && gc.tag != FULL_DATE_TAG {
                            self.skip(&format!("{path}.DATE"), gc);
                        }
                    }
                    date = Some(d);
                }
                "PLAC" => {
                    if place.is_some() {
                        self.warnings.push(GedcomWarning::ExtraValue {
                            line: c.line,
                            path: format!("{path}.PLAC"),
                        });
                        continue;
                    }
                    let plac_path = format!("{path}.PLAC");
                    self.extra_children(c, FULL_PLACE_TAG, &plac_path);
                    let p = match child(c, FULL_PLACE_TAG) {
                        Some(f) => self.read_extension(f, &plac_path),
                        None => c.text.trim().to_owned(),
                    };
                    // Place hierarchy, coordinates, translations and the
                    // like have no home in Lineage.
                    for gc in &c.children {
                        if gc.tag != FULL_PLACE_TAG {
                            self.skip(&plac_path, gc);
                        }
                    }
                    place = Some(p);
                }
                _ => self.skip(path, c),
            }
        }
        EventData {
            date: date.unwrap_or_default(),
            place: place.unwrap_or_default(),
        }
    }

    /// Reports every `tag` child of `node` after the first as an extra value.
    fn extra_children(&mut self, node: &Node, tag: &str, path: &str) {
        for extra in node.children.iter().filter(|g| g.tag == tag).skip(1) {
            self.warnings.push(GedcomWarning::ExtraValue {
                line: extra.line,
                path: format!("{path}.{tag}"),
            });
        }
    }

    fn read_note(&mut self, node: &Node, notes: &HashMap<String, String>) -> Option<String> {
        if let Some(ptr) = node.pointer() {
            match notes.get(ptr) {
                Some(t) => Some(t.clone()),
                None => {
                    self.warnings.push(GedcomWarning::UnresolvedPointer {
                        line: node.line,
                        pointer: ptr.to_owned(),
                    });
                    None
                }
            }
        } else {
            Some(node.text.clone())
        }
    }

    /// Reads a `NAME` structure: the display name (the exact
    /// [`FULL_NAME_TAG`] text if present, else the `NAME` value without its
    /// slashes, else the pieces joined) and the `NPFX` / `GIVN` / `SPFX` /
    /// `SURN` / `NSFX` pieces as structured name parts, any piece not
    /// supplied being taken from the `NAME` value.
    fn read_name(&mut self, node: &Node) -> (String, NameParts) {
        let mut parts = NameParts::default();
        let mut seen: Vec<NamePart> = Vec::new();
        let mut full = None;
        for gc in &node.children {
            if let Some(part) = NamePart::from_gedcom_tag(&gc.tag) {
                let path = format!("INDI.NAME.{}", gc.tag);
                for ggc in &gc.children {
                    self.skip(&path, ggc);
                }
                if seen.contains(&part) {
                    self.warnings.push(GedcomWarning::ExtraValue {
                        line: gc.line,
                        path,
                    });
                    continue;
                }
                seen.push(part);
                *parts.get_mut(part) = gc.text.clone();
                continue;
            }
            match gc.tag.as_str() {
                FULL_NAME_TAG if full.is_some() => self.warnings.push(GedcomWarning::ExtraValue {
                    line: gc.line,
                    path: format!("INDI.NAME.{FULL_NAME_TAG}"),
                }),
                FULL_NAME_TAG => full = Some(gc),
                _ => self.skip("INDI.NAME", gc),
            }
        }
        // Pieces not supplied are completed from the NAME value, so a
        // partial structure still has its given names and surname.
        let parts = if parts.is_empty() {
            NameParts::default()
        } else {
            complete_gedcom_parts(&node.text, &parts)
        };
        let name = match full {
            Some(f) => self.read_extension(f, "INDI.NAME"),
            None => {
                let name = clean_name(&node.text);
                if name.is_empty() {
                    parts.display()
                } else {
                    name
                }
            }
        };
        (name, parts)
    }

    /// Reads a `TITL`: the exact [`FULL_TITLE_TAG`] text if present, else
    /// the value. Other substructures (`DATE`, `PLAC`, …) are reported.
    fn read_title(&mut self, node: &Node) -> String {
        self.extra_children(node, FULL_TITLE_TAG, "INDI.TITL");
        let full = child(node, FULL_TITLE_TAG).map(|f| self.read_extension(f, "INDI.TITL"));
        for gc in &node.children {
            if gc.tag != FULL_TITLE_TAG {
                self.skip("INDI.TITL", gc);
            }
        }
        full.unwrap_or_else(|| node.text.clone())
    }

    /// Reads a `SEX` value (`M` / `F` / `X` / `U`, trimmed, any case),
    /// honouring the 5.5.1 [`EXACT_SEX_TAG`] marker under `SEX U`. An
    /// unrecognised value is discarded with a warning.
    fn read_sex(&mut self, node: &Node) -> Sex {
        let value = node.raw.trim();
        let mut sex = match value.to_ascii_uppercase().as_str() {
            "F" => Sex::Female,
            "M" => Sex::Male,
            "X" => Sex::Other,
            "U" => Sex::Unknown,
            _ => {
                self.warnings.push(GedcomWarning::DiscardedValue {
                    line: node.line,
                    path: "INDI.SEX".into(),
                    value: value.to_owned(),
                });
                Sex::Unspecified
            }
        };
        let mut exact_seen = false;
        for gc in &node.children {
            if gc.tag != EXACT_SEX_TAG {
                self.skip("INDI.SEX", gc);
                continue;
            }
            let path = format!("INDI.SEX.{EXACT_SEX_TAG}");
            if exact_seen {
                self.warnings.push(GedcomWarning::ExtraValue {
                    line: gc.line,
                    path,
                });
                continue;
            }
            exact_seen = true;
            for ggc in &gc.children {
                self.skip(&path, ggc);
            }
            // The marker is valid only as `_SEX X` beneath `SEX U`.
            let exact = gc.raw.trim();
            if exact.eq_ignore_ascii_case("X") && sex == Sex::Unknown {
                sex = Sex::Other;
            } else {
                self.warnings.push(GedcomWarning::DiscardedValue {
                    line: gc.line,
                    path,
                    value: exact.to_owned(),
                });
            }
        }
        sex
    }

    fn read_indi(
        &mut self,
        indi: &Node,
        notes: &HashMap<String, String>,
    ) -> (PersonData, Vec<Membership>) {
        let mut data = PersonData::default();
        let mut memberships = Vec::new();
        let (mut name_seen, mut birt_seen, mut deat_seen) = (false, false, false);
        let (mut titl_seen, mut house_seen, mut ruler_seen) = (false, false, false);
        let mut sex_seen = false;
        let mut note_parts = Vec::new();
        for c in &indi.children {
            match c.tag.as_str() {
                "NAME" => {
                    if name_seen {
                        self.warnings.push(GedcomWarning::ExtraValue {
                            line: c.line,
                            path: "INDI.NAME".into(),
                        });
                        continue;
                    }
                    name_seen = true;
                    let (name, parts) = self.read_name(c);
                    data.name = name;
                    data.name_parts = parts;
                }
                "SEX" => {
                    if sex_seen {
                        self.warnings.push(GedcomWarning::ExtraValue {
                            line: c.line,
                            path: "INDI.SEX".into(),
                        });
                        continue;
                    }
                    sex_seen = true;
                    data.sex = self.read_sex(c);
                }
                "BIRT" | "DEAT" => {
                    let seen = if c.tag == "BIRT" {
                        &mut birt_seen
                    } else {
                        &mut deat_seen
                    };
                    let path = format!("INDI.{}", c.tag);
                    if *seen {
                        self.warnings
                            .push(GedcomWarning::ExtraValue { line: c.line, path });
                        continue;
                    }
                    *seen = true;
                    let event = self.read_event(c, &path);
                    if c.tag == "BIRT" {
                        data.birth = event.date;
                        data.birth_place = event.place;
                    } else {
                        data.death = event.date;
                        data.death_place = event.place;
                    }
                }
                "NOTE" | "SNOTE" => {
                    if let Some(t) = self.read_note(c, notes) {
                        note_parts.push(t);
                    }
                    for gc in &c.children {
                        self.skip(&format!("INDI.{}", c.tag), gc);
                    }
                }
                "TITL" | HOUSE_TAG | RULER_TAG => {
                    let seen = match c.tag.as_str() {
                        "TITL" => &mut titl_seen,
                        HOUSE_TAG => &mut house_seen,
                        _ => &mut ruler_seen,
                    };
                    let path = format!("INDI.{}", c.tag);
                    if *seen {
                        self.warnings
                            .push(GedcomWarning::ExtraValue { line: c.line, path });
                        continue;
                    }
                    *seen = true;
                    match c.tag.as_str() {
                        "TITL" => data.title = self.read_title(c),
                        HOUSE_TAG => data.house = self.read_extension(c, "INDI"),
                        _ => {
                            for gc in &c.children {
                                self.skip(&path, gc);
                            }
                            match c.raw.trim().to_ascii_uppercase().as_str() {
                                "" | "Y" | "YES" | "TRUE" => data.is_ruler = true,
                                "N" | "NO" | "FALSE" => data.is_ruler = false,
                                other => self.warnings.push(GedcomWarning::DiscardedValue {
                                    line: c.line,
                                    path,
                                    value: other.to_owned(),
                                }),
                            }
                        }
                    }
                }
                // Reconciled with the FAM records after all are read.
                "FAMC" | "FAMS" => {
                    for gc in &c.children {
                        self.skip(&format!("INDI.{}", c.tag), gc);
                    }
                    match c.pointer() {
                        Some("@VOID@") => {}
                        Some(ptr) => memberships.push(Membership {
                            as_child: c.tag == "FAMC",
                            family: ptr.to_owned(),
                            line: c.line,
                        }),
                        None => self.warnings.push(GedcomWarning::UnresolvedPointer {
                            line: c.line,
                            pointer: c.raw.clone(),
                        }),
                    }
                }
                _ => self.skip("INDI", c),
            }
        }
        data.notes = note_parts.join("\n\n");
        (data, memberships)
    }
}

/// Date and place of one event. Either may be empty.
#[derive(Debug, Default)]
struct EventData {
    date: String,
    place: String,
}

/// An INDI-side `FAMC`/`FAMS` link to a family.
struct Membership {
    as_child: bool,
    family: String,
    line: usize,
}

struct Family {
    line: usize,
    xref: Option<String>,
    label: String,
    husb: Option<(String, usize)>,
    wife: Option<(String, usize)>,
    chil: Vec<(String, usize)>,
    /// Exported by Lineage for co-parents who are not partners.
    not_partners: bool,
    /// The first `MARR` event and its line.
    marriage: Option<(MarriageData, usize)>,
    /// People naming this family in `FAMS` / `FAMC` (resolved ids).
    fams_members: Vec<(PersonId, usize)>,
    famc_members: Vec<(PersonId, usize)>,
}

/// Escapes text for the exact-value extension tags: `\` → `\\` and a
/// carriage return → `\r`, so CR/CRLF survive GEDCOM's line handling
/// (line feeds are carried by `CONT`). Escaped values are written with an
/// `_ENC esc1` marker; only marked values are decoded on import.
fn escape_extension(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out
}

/// Reverses [`escape_extension`]; `\n` is also accepted. An unknown or
/// trailing backslash escape is kept literally.
fn unescape_extension(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('r') => out.push('\r'),
            Some('n') => out.push('\n'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// The Lineage date for a `DATE` value and optional `PHRASE`: the value
/// itself (a 5.5.1 parenthesised phrase is unwrapped), else the phrase.
fn date_from_parts(value: &str, phrase: Option<&str>) -> String {
    let d = value.trim();
    if d.is_empty() {
        return phrase.map(|p| p.trim().to_owned()).unwrap_or_default();
    }
    match d.strip_prefix('(').and_then(|x| x.strip_suffix(')')) {
        // 5.5.1 date phrase: free text in parentheses.
        Some(inner) => inner.to_owned(),
        None => d.to_owned(),
    }
}

/// Turns a GEDCOM name ("John /Smith/") into display form ("John Smith").
fn clean_name(s: &str) -> String {
    s.replace('/', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Parses GEDCOM text (5.5.1 or 7.0) into a validated document.
pub fn import_gedcom(text: &str) -> Result<GedcomImportResult, GedcomError> {
    let mut records = parse_records(text)?;
    let mut imp = Importer::default();
    let head = match records.first() {
        Some(r) if r.tag == "HEAD" => r,
        _ => return Err(GedcomError::MissingHeader),
    };
    let version = imp.read_header(head)?;
    for r in &mut records {
        merge_continuations(r, version);
    }

    let mut seen_xrefs = HashSet::new();
    for r in &records {
        if let Some(x) = &r.xref {
            if !seen_xrefs.insert(x.as_str()) {
                return Err(malformed(r.line, format!("duplicate record id {x}")));
            }
        }
    }

    // Only records that are actually imported (after HEAD, before TRLR)
    // may be referenced as shared notes.
    let mut notes = HashMap::new();
    for r in records.iter().skip(1).take_while(|r| r.tag != "TRLR") {
        if let ("NOTE" | "SNOTE", Some(x)) = (r.tag.as_str(), &r.xref) {
            notes.insert(x.clone(), r.text.clone());
        }
    }

    let mut indis: Vec<(Option<String>, PersonData, Vec<Membership>)> = Vec::new();
    let mut families = Vec::new();
    let mut trailer = false;
    for r in records.iter().skip(1) {
        if trailer {
            imp.unsupported(format!("{} (after TRLR)", r.tag), r.line);
            continue;
        }
        match r.tag.as_str() {
            "INDI" => {
                let (data, memberships) = imp.read_indi(r, &notes);
                indis.push((r.xref.clone(), data, memberships));
            }
            "FAM" => families.push(read_fam(&mut imp, r)),
            "NOTE" | "SNOTE" => {
                for c in &r.children {
                    imp.skip(&r.tag, c);
                }
            }
            // Submitter metadata has no place in the tree.
            "SUBM" => imp.read_subm(r),
            "TRLR" => trailer = true,
            "HEAD" => return Err(malformed(r.line, "second HEAD record")),
            _ => imp.unsupported(r.tag.clone(), r.line),
        }
    }
    if !trailer {
        imp.warnings.push(GedcomWarning::MissingTrailer);
    }

    // Fresh sequential ids in file order. External xrefs (even ones that
    // look like Lineage's own `@I<id>@`) are never used as ids, so an
    // imported file can never exhaust or skew the id space.
    let mut doc = TreeDocument::new();
    let mut by_xref: HashMap<String, PersonId> = HashMap::new();
    let mut all_memberships = Vec::new();
    for (xref, data, memberships) in indis {
        let id = doc.add_person(data).map_err(|e| GedcomError::InvalidTree {
            line: 0,
            reason: e.to_string(),
        })?;
        if let Some(x) = xref {
            by_xref.insert(x, id);
        }
        all_memberships.extend(memberships.into_iter().map(|m| (id, m)));
    }

    // Reconcile INDI-side FAMC/FAMS with the FAM records.
    let fam_index: HashMap<String, usize> = families
        .iter()
        .enumerate()
        .filter_map(|(i, f)| f.xref.clone().map(|x| (x, i)))
        .collect();
    for (id, m) in all_memberships {
        match fam_index.get(&m.family) {
            Some(&i) if m.as_child => families[i].famc_members.push((id, m.line)),
            Some(&i) => families[i].fams_members.push((id, m.line)),
            None => imp.warnings.push(GedcomWarning::UnresolvedPointer {
                line: m.line,
                pointer: m.family,
            }),
        }
    }

    for fam in &families {
        link_family(&mut imp, &mut doc, &by_xref, fam)?;
    }

    Ok(GedcomImportResult {
        document: doc,
        warnings: imp.finish(),
        version,
    })
}

fn read_fam(imp: &mut Importer, fam: &Node) -> Family {
    let mut f = Family {
        line: fam.line,
        xref: fam.xref.clone(),
        label: fam.xref.clone().unwrap_or_else(|| "family".into()),
        husb: None,
        wife: None,
        chil: Vec::new(),
        not_partners: false,
        marriage: None,
        fams_members: Vec::new(),
        famc_members: Vec::new(),
    };
    for c in &fam.children {
        match c.tag.as_str() {
            "HUSB" | "WIFE" | "CHIL" => {
                for gc in &c.children {
                    imp.skip(&format!("FAM.{}", c.tag), gc);
                }
                let Some(ptr) = c.pointer() else {
                    imp.warnings.push(GedcomWarning::UnresolvedPointer {
                        line: c.line,
                        pointer: c.raw.clone(),
                    });
                    continue;
                };
                if ptr == "@VOID@" {
                    continue;
                }
                let entry = (ptr.to_owned(), c.line);
                let slot = match c.tag.as_str() {
                    "HUSB" => &mut f.husb,
                    "WIFE" => &mut f.wife,
                    _ => {
                        f.chil.push(entry);
                        continue;
                    }
                };
                if slot.is_some() {
                    imp.warnings.push(GedcomWarning::ExtraValue {
                        line: c.line,
                        path: format!("FAM.{}", c.tag),
                    });
                } else {
                    *slot = Some(entry);
                }
            }
            NOT_PARTNERS_TAG => f.not_partners = true,
            "MARR" if f.marriage.is_some() => imp.warnings.push(GedcomWarning::ExtraValue {
                line: c.line,
                path: "FAM.MARR".into(),
            }),
            "MARR" => {
                let event = imp.read_event(c, "FAM.MARR");
                let marriage = MarriageData {
                    date: event.date,
                    place: event.place,
                };
                f.marriage = Some((marriage, c.line));
            }
            _ => imp.skip("FAM", c),
        }
    }
    f
}

fn link_family(
    imp: &mut Importer,
    doc: &mut TreeDocument,
    by_xref: &HashMap<String, PersonId>,
    fam: &Family,
) -> Result<(), GedcomError> {
    let resolve = |imp: &mut Importer, (ptr, line): &(String, usize)| {
        let id = by_xref.get(ptr).copied();
        if id.is_none() {
            imp.warnings.push(GedcomWarning::UnresolvedPointer {
                line: *line,
                pointer: ptr.clone(),
            });
        }
        id
    };
    let mut husb = fam.husb.as_ref().and_then(|p| resolve(imp, p));
    let mut wife = fam.wife.as_ref().and_then(|p| resolve(imp, p));
    // Partners named only by an INDI's FAMS fill the family's empty slots.
    for &(p, line) in &fam.fams_members {
        if husb == Some(p) || wife == Some(p) {
            continue;
        }
        if husb.is_none() {
            husb = Some(p);
        } else if wife.is_none() {
            wife = Some(p);
        } else {
            imp.warnings.push(GedcomWarning::SkippedLink {
                line,
                reason: format!(
                    "{}: {} is listed as a partner (FAMS) but the family already has two",
                    fam.label,
                    display(doc, p)
                ),
            });
        }
    }
    let mut parents: Vec<PersonId> = Vec::new();
    for p in [husb, wife].into_iter().flatten() {
        if !parents.contains(&p) {
            parents.push(p);
        }
    }
    let invalid = |line: usize, reason: String| GedcomError::InvalidTree { line, reason };

    let mut couple = None;
    if let (Some(h), Some(w), false) = (husb, wife, fam.not_partners) {
        match doc.link_partners(h, w) {
            Ok(()) | Err(TreeError::DuplicateLink) => couple = Some((h, w)),
            Err(TreeError::PartnerIsRelative) => {
                return Err(invalid(
                    fam.line,
                    format!(
                        "{}: partners {} and {} are ancestor and descendant",
                        fam.label,
                        display(doc, h),
                        display(doc, w)
                    ),
                ))
            }
            Err(e) => imp.warnings.push(GedcomWarning::SkippedLink {
                line: fam.line,
                reason: format!("{}: {e}", fam.label),
            }),
        }
    }
    if let Some((marriage, line)) = fam.marriage.as_ref().filter(|(m, _)| !m.is_empty()) {
        match couple {
            // Another family of the same couple already gave the details.
            Some((h, w)) if doc.marriage(h, w).is_some_and(|m| !m.is_empty()) => {
                imp.warnings.push(GedcomWarning::ExtraValue {
                    line: *line,
                    path: "FAM.MARR".into(),
                })
            }
            Some((h, w)) => {
                doc.set_marriage(h, w, marriage.clone())
                    .expect("the couple was just linked as partners");
            }
            // A marriage needs a Lineage partnership to belong to.
            None => imp.warnings.push(GedcomWarning::DiscardedValue {
                line: *line,
                path: "FAM.MARR".into(),
                value: [marriage.date.trim(), marriage.place.trim()]
                    .into_iter()
                    .filter(|v| !v.is_empty())
                    .collect::<Vec<_>>()
                    .join(", "),
            }),
        }
    }

    // Children from CHIL, then any only named by an INDI's FAMC.
    let mut children: Vec<(PersonId, usize)> = Vec::new();
    for c in &fam.chil {
        if let Some(id) = resolve(imp, c) {
            children.push((id, c.1));
        }
    }
    children.extend(fam.famc_members.iter().copied());
    let mut seen = HashSet::new();
    children.retain(|(id, _)| seen.insert(*id));

    for c in &children {
        let child = c.0;
        for &parent in &parents {
            let result = doc.link_parent(parent, child);
            let what = format!(
                "{}: {} as child of {}",
                fam.label,
                display(doc, child),
                display(doc, parent)
            );
            match result {
                Ok(()) | Err(TreeError::DuplicateLink) => {}
                Err(TreeError::SelfLink) | Err(TreeError::Cycle) => {
                    return Err(invalid(c.1, format!("{what} would create a cycle")))
                }
                Err(TreeError::PartnerIsRelative) => {
                    return Err(invalid(
                        c.1,
                        format!("{what} would make partners ancestor and descendant"),
                    ))
                }
                Err(TreeError::TooManyParents(_)) => {
                    imp.warnings.push(GedcomWarning::SkippedLink {
                        line: c.1,
                        reason: format!("{what}: already has {} parents", crate::MAX_PARENTS),
                    })
                }
                Err(e) => imp.warnings.push(GedcomWarning::SkippedLink {
                    line: c.1,
                    reason: format!("{what}: {e}"),
                }),
            }
        }
    }
    Ok(())
}

fn display(doc: &TreeDocument, id: PersonId) -> String {
    doc.person(id)
        .map(|p| format!("“{}”", p.display_name()))
        .unwrap_or_else(|| id.to_string())
}

// ----- export --------------------------------------------------------------

struct Writer {
    out: String,
    version: GedcomVersion,
}

/// Exported GEDCOM text plus notes on values that standard GEDCOM cannot
/// represent exactly. Such values are also written to Lineage extension
/// tags, so Lineage reads them back unchanged; other programs see the
/// normalised form described in each note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GedcomExport {
    pub text: String,
    pub lossy: Vec<String>,
}

impl Writer {
    fn line(&mut self, level: usize, xref: Option<&str>, tag: &str, value: &str) {
        use fmt::Write;
        let _ = write!(self.out, "{level}");
        if let Some(x) = xref {
            let _ = write!(self.out, " {x}");
        }
        let _ = write!(self.out, " {tag}");
        if !value.is_empty() {
            let _ = write!(self.out, " {value}");
        }
        self.out.push('\n');
    }

    /// Writes a text value, escaping `@` and wrapping with CONT/CONC.
    fn text(&mut self, level: usize, tag: &str, text: &str) {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        for (i, segment) in text.split('\n').enumerate() {
            let escaped = match self.version {
                GedcomVersion::V551 => segment.replace('@', "@@"),
                GedcomVersion::V70 => match segment.strip_prefix('@') {
                    Some(rest) => format!("@@{rest}"),
                    None => segment.to_owned(),
                },
            };
            let chunks = match self.version {
                GedcomVersion::V551 => split_chunks(&escaped, MAX_VALUE_BYTES),
                GedcomVersion::V70 => vec![escaped.as_str()],
            };
            for (j, chunk) in chunks.into_iter().enumerate() {
                match (i, j) {
                    (0, 0) => self.line(level, None, tag, chunk),
                    (_, 0) => self.line(level + 1, None, "CONT", chunk),
                    _ => self.line(level + 1, None, "CONC", chunk),
                }
            }
        }
    }

    /// Writes an exact-value extension. Values with a backslash or CR are
    /// escaped and marked with `_ENC esc1`; others are written literally.
    fn extension(&mut self, level: usize, tag: &str, value: &str) {
        let escaped = escape_extension(value);
        self.text(level, tag, &escaped);
        if escaped != value {
            self.line(level + 1, None, ENCODING_TAG, ESCAPE_ENCODING);
        }
    }

    /// Writes a `DATE`. Returns the normalised text other programs will
    /// read if it differs from `date` (the exact text then also goes in a
    /// [`FULL_DATE_TAG`] extension).
    fn date(&mut self, level: usize, date: &str) -> Option<String> {
        let norm = date.split_whitespace().collect::<Vec<_>>().join(" ");
        // Lineage's standard forms ("Abt 1920", "15 Feb 1944") are GEDCOM
        // dates once upper-cased; the exact text is kept in the extension.
        let upper = norm.to_ascii_uppercase();
        let (value, phrase) = if is_gedcom_date(&upper) {
            (upper, None)
        } else {
            match self.version {
                GedcomVersion::V551 => (format!("({norm})"), None),
                GedcomVersion::V70 => (String::new(), Some(norm.clone())),
            }
        };
        if value.is_empty() {
            self.line(level, None, "DATE", "");
        } else {
            self.text(level, "DATE", &value);
        }
        if let Some(p) = &phrase {
            self.text(level + 1, "PHRASE", p);
        }
        let read_back = date_from_parts(&value, phrase.as_deref());
        if read_back == date {
            return None;
        }
        self.extension(level + 1, FULL_DATE_TAG, date);
        // Only the letter case differs ("Abt 1920" → "ABT 1920"): other
        // programs read the same date, so it is not worth reporting.
        if read_back == date.to_ascii_uppercase() {
            return None;
        }
        Some(read_back)
    }

    /// Writes a `PLAC`. Returns the normalised text other programs will
    /// read if it differs from `place` (the exact text then also goes in a
    /// [`FULL_PLACE_TAG`] extension).
    fn place(&mut self, level: usize, place: &str) -> Option<String> {
        let norm = place.split_whitespace().collect::<Vec<_>>().join(" ");
        self.text(level, "PLAC", &norm);
        if norm == place {
            return None;
        }
        self.extension(level + 1, FULL_PLACE_TAG, place);
        Some(norm)
    }

    /// Writes an event (`BIRT`, `DEAT`, `MARR`) with its date and place,
    /// or nothing when both are empty. `subject` ("#1 birth") prefixes the
    /// notes pushed to `lossy`; whitespace-only values are left out.
    fn event(
        &mut self,
        level: usize,
        tag: &str,
        subject: &str,
        date: &str,
        place: &str,
        lossy: &mut Vec<String>,
    ) {
        let mut has = [false; 2];
        for (i, (what, value)) in [("date", date), ("place", place)].into_iter().enumerate() {
            if !value.is_empty() && value.trim().is_empty() {
                lossy.push(format!(
                    "{subject} {what} is only whitespace and is left out"
                ));
            } else {
                has[i] = !value.is_empty();
            }
        }
        if !has.contains(&true) {
            return;
        }
        self.line(level, None, tag, "");
        if has[0] {
            if let Some(read_back) = self.date(level + 1, date) {
                lossy.push(format!(
                    "{subject} date {date:?} is written as {read_back:?} for other programs"
                ));
            }
        }
        if has[1] {
            if let Some(read_back) = self.place(level + 1, place) {
                lossy.push(format!(
                    "{subject} place {place:?} is written as {read_back:?} for other programs"
                ));
            }
        }
    }
}

/// Splits `s` into pieces of at most `max` bytes, preferring boundaries
/// that do not touch a space (some readers trim line ends).
fn split_chunks(s: &str, max: usize) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = s;
    while rest.len() > max {
        let mut cut = max;
        while !rest.is_char_boundary(cut) {
            cut -= 1;
        }
        let hard = cut;
        let ok = |i: usize| {
            rest.is_char_boundary(i) && !rest[..i].ends_with(' ') && !rest[i..].starts_with(' ')
        };
        while cut > max / 2 && !ok(cut) {
            cut -= 1;
        }
        if !ok(cut) {
            cut = hard;
        }
        if cut == 0 {
            // max smaller than one char: emit the char whole.
            cut = rest.chars().next().map_or(rest.len(), char::len_utf8);
        }
        out.push(&rest[..cut]);
        rest = &rest[cut..];
    }
    out.push(rest);
    out
}

/// True for structured GEDCOM date values such as `1850`, `12 DEC 1815`,
/// `ABT 1850` or `BET 1850 AND 1860` with valid calendar dates. Anything
/// else is exported as a date phrase so no free text is lost.
fn is_gedcom_date(s: &str) -> bool {
    crate::dates::is_gedcom_date(s)
}

/// Serialises `doc` as UTF-8 GEDCOM 5.5.1.
pub fn export_gedcom(doc: &TreeDocument) -> String {
    export_gedcom_as(doc, GedcomVersion::V551)
}

/// Serialises `doc` as UTF-8 GEDCOM of the given version. Output is
/// deterministic.
pub fn export_gedcom_as(doc: &TreeDocument, version: GedcomVersion) -> String {
    export_gedcom_report(doc, version).text
}

/// Like [`export_gedcom_as`], also listing every name or date that other
/// programs will read in a normalised (lossy) form.
pub fn export_gedcom_report(doc: &TreeDocument, version: GedcomVersion) -> GedcomExport {
    // Family key: (lower parent id, other parent, sole child).
    // * Two known parents: one family per parent pair holding all their
    //   joint children. Every partner pair has a family, even without
    //   children; a pair who are not partners is marked with
    //   NOT_PARTNERS_TAG so importing it does not invent a partnership.
    // * One known parent: a separate family per child, since sharing one
    //   family would claim the children are full siblings when the other
    //   parent is unknown.
    type FamilyKey = (PersonId, Option<PersonId>, Option<PersonId>);
    let mut fams: BTreeMap<FamilyKey, Vec<PersonId>> = BTreeMap::new();
    for (a, b) in doc.partner_links() {
        fams.entry((a, Some(b), None)).or_default();
    }
    for child in doc.person_ids() {
        let key = match doc.parents_of(child).as_slice() {
            [] => continue,
            [a] => (*a, None, Some(child)),
            // At most MAX_PARENTS (2) parents, ascending by id.
            [a, b, ..] => (*a, Some(*b), None),
        };
        fams.entry(key).or_default().push(child);
    }
    let mut famc: BTreeMap<PersonId, Vec<usize>> = BTreeMap::new();
    let mut fams_of: BTreeMap<PersonId, Vec<usize>> = BTreeMap::new();
    for (n, ((a, b, _), children)) in fams.iter().enumerate() {
        let n = n + 1;
        fams_of.entry(*a).or_default().push(n);
        if let Some(b) = b {
            fams_of.entry(*b).or_default().push(n);
        }
        for c in children {
            famc.entry(*c).or_default().push(n);
        }
    }

    let mut w = Writer {
        out: String::new(),
        version,
    };
    let mut lossy = Vec::new();
    w.line(0, None, "HEAD", "");
    w.line(1, None, "GEDC", "");
    w.line(2, None, "VERS", version.as_str());
    if version == GedcomVersion::V551 {
        w.line(2, None, "FORM", "LINEAGE-LINKED");
        w.line(1, None, "CHAR", "UTF-8");
    }
    w.line(1, None, "SOUR", "LINEAGE");
    w.line(2, None, "NAME", "Lineage");
    w.line(2, None, "VERS", crate::APP_VERSION);
    if version == GedcomVersion::V551 {
        w.line(1, None, "SUBM", "@U1@");
    }

    for p in doc.people() {
        w.line(0, Some(&format!("@I{}@", p.id.0)), "INDI", "");
        let raw_name = &p.data.name;
        let blank = raw_name.trim().is_empty();
        let has_parts = p.data.has_name_override();
        let parts = p.data.structured_name().normalized();
        let name = parts.gedcom_value();
        // The name an importer reads back without the exact extension.
        let read_back = match clean_name(&name) {
            n if n.is_empty() && has_parts => parts.display(),
            n => n,
        };
        let want = if blank { "" } else { raw_name.as_str() };
        let exact_name = read_back == want;
        if !name.is_empty() || !exact_name || has_parts {
            w.text(1, "NAME", &name);
        }
        if !raw_name.is_empty() && blank {
            lossy.push(format!("{} name is only whitespace and is left out", p.id));
        }
        if !exact_name {
            w.extension(2, FULL_NAME_TAG, want);
            if !blank {
                lossy.push(format!(
                    "{} name {:?} is written as {:?} for other programs",
                    p.id, raw_name, read_back
                ));
            }
        }
        if has_parts {
            for part in NamePart::ALL {
                let value = parts.get(part);
                if !value.is_empty() {
                    w.text(2, part.gedcom_tag(), value);
                }
            }
            if parts != p.data.name_parts {
                lossy.push(format!(
                    "{} name parts are written with whitespace tidied",
                    p.id
                ));
            }
        }
        match (p.data.sex, version) {
            (Sex::Unspecified, _) => {}
            (Sex::Female, _) => w.line(1, None, "SEX", "F"),
            (Sex::Male, _) => w.line(1, None, "SEX", "M"),
            (Sex::Unknown, _) => w.line(1, None, "SEX", "U"),
            (Sex::Other, GedcomVersion::V70) => w.line(1, None, "SEX", "X"),
            (Sex::Other, GedcomVersion::V551) => {
                // 5.5.1 has no `X`: standard `U` plus the exact extension.
                w.line(1, None, "SEX", "U");
                w.line(2, None, EXACT_SEX_TAG, "X");
                lossy.push(format!(
                    "{} sex Other / Non-binary is written as U for other programs (GEDCOM 5.5.1 has no X)",
                    p.id
                ));
            }
        }
        for (tag, label, date, place) in [
            ("BIRT", "birth", &p.data.birth, &p.data.birth_place),
            ("DEAT", "death", &p.data.death, &p.data.death_place),
        ] {
            let subject = format!("{} {label}", p.id);
            w.event(1, tag, &subject, date, place, &mut lossy);
        }
        let title = &p.data.title;
        if !title.is_empty() {
            // A whitespace-only title is written as an empty `TITL` whose
            // exact text is in the extension, so Lineage reads it back.
            let norm = title.split_whitespace().collect::<Vec<_>>().join(" ");
            w.text(1, "TITL", &norm);
            if norm != *title {
                w.extension(2, FULL_TITLE_TAG, title);
                lossy.push(format!(
                    "{} title {:?} is written as {:?} for other programs",
                    p.id, title, norm
                ));
            }
        }
        if !p.data.house.is_empty() {
            w.extension(1, HOUSE_TAG, &p.data.house);
        }
        if p.data.is_ruler {
            w.line(1, None, RULER_TAG, "Y");
        }
        if !p.data.notes.is_empty() {
            w.text(1, "NOTE", &p.data.notes);
        }
        for n in famc.get(&p.id).into_iter().flatten() {
            w.line(1, None, "FAMC", &format!("@F{n}@"));
        }
        for n in fams_of.get(&p.id).into_iter().flatten() {
            w.line(1, None, "FAMS", &format!("@F{n}@"));
        }
    }

    for (n, ((a, b, _), children)) in fams.iter().enumerate() {
        w.line(0, Some(&format!("@F{}@", n + 1)), "FAM", "");
        w.line(1, None, "HUSB", &format!("@I{}@", a.0));
        if let Some(b) = b {
            w.line(1, None, "WIFE", &format!("@I{}@", b.0));
        }
        if b.is_some_and(|b| !doc.are_partners(*a, b)) {
            w.line(1, None, NOT_PARTNERS_TAG, "Y");
        }
        if let Some((b, m)) = b.and_then(|b| doc.marriage(*a, b).map(|m| (b, m))) {
            let subject = format!("{a} and {b} marriage");
            w.event(1, "MARR", &subject, &m.date, &m.place, &mut lossy);
        }
        for c in children {
            w.line(1, None, "CHIL", &format!("@I{}@", c.0));
        }
    }

    if version == GedcomVersion::V551 {
        w.line(0, Some("@U1@"), "SUBM", "");
        w.line(1, None, "NAME", "Lineage user");
    }
    w.line(0, None, "TRLR", "");
    GedcomExport { text: w.out, lossy }
}

/// Atomically writes `doc` to `path` as GEDCOM 5.5.1. Returns the notes of
/// [`export_gedcom_report`] about values other programs will read lossily.
pub fn save_gedcom_file(doc: &TreeDocument, path: &Path) -> Result<Vec<String>, GedcomError> {
    let export = export_gedcom_report(doc, GedcomVersion::V551);
    write_atomic(path, export.text.as_bytes())?;
    Ok(export.lossy)
}

/// Reads and imports a GEDCOM file from `path`.
pub fn load_gedcom_file(path: &Path) -> Result<GedcomImportResult, GedcomError> {
    let bytes = fs::read(path)?;
    let text = String::from_utf8(bytes).map_err(|_| GedcomError::Encoding)?;
    import_gedcom(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> TreeDocument {
        let mut d = TreeDocument::new();
        let a = d
            .add_person(PersonData {
                name: "Ada \"Quoted\" Lovelace".into(),
                birth: "1815-12-10".into(),
                death: "27 NOV 1852".into(),
                notes: format!(
                    "Line one\nLine two — ünïcödé\n\nmail: ada@example.com\n@start\n{}",
                    "long words ".repeat(60).trim_end()
                ),
                ..PersonData::default()
            })
            .unwrap();
        let b = d.add_partner(a, PersonData::named("William")).unwrap();
        let c = d.add_child(a, PersonData::named("Byron")).unwrap();
        d.add_parent(a, PersonData::named("Annabella Milbanke"))
            .unwrap();
        // Single-parent child and non-partner co-parents.
        let solo = d.add_person(PersonData::named("Solo")).unwrap();
        d.add_child_with(solo, None, PersonData::named("Kid of solo"))
            .unwrap();
        let x = d.add_person(PersonData::named("X")).unwrap();
        d.add_child_with(solo, Some(x), PersonData::named("Shared kid"))
            .unwrap();
        d.add_person(PersonData {
            name: String::new(),
            birth: "ABT 1900".into(),
            death: "(c. 1950)".into(),
            ..PersonData::default()
        })
        .unwrap();
        let _ = (b, c);
        d
    }

    fn import(text: &str) -> GedcomImportResult {
        import_gedcom(text).unwrap_or_else(|e| panic!("import failed: {e}"))
    }

    const HEAD551: &str = "0 HEAD\n1 GEDC\n2 VERS 5.5.1\n1 CHAR UTF-8\n";
    const HEAD70: &str = "0 HEAD\n1 GEDC\n2 VERS 7.0\n";

    fn names(d: &TreeDocument) -> Vec<String> {
        d.people().map(|p| p.data.name.clone()).collect()
    }

    #[test]
    fn round_trip_551_preserves_document() {
        let d = sample();
        let ged = export_gedcom(&d);
        let r = import(&ged);
        assert_eq!(r.version, GedcomVersion::V551);
        assert_eq!(r.warnings, vec![]);
        assert_eq!(r.document, d);
        assert_eq!(export_gedcom(&r.document), ged, "export is deterministic");
    }

    #[test]
    fn round_trip_70_preserves_document() {
        let d = sample();
        let ged = export_gedcom_as(&d, GedcomVersion::V70);
        assert!(ged.contains("2 VERS 7.0\n"));
        assert!(!ged.contains("CHAR"));
        assert!(!ged.contains("CONC"));
        assert!(ged.contains("2 DATE\n3 PHRASE 1815-12-10\n"));
        assert!(ged.contains("2 CONT @@start\n"));
        let r = import(&ged);
        assert_eq!(r.version, GedcomVersion::V70);
        assert_eq!(r.warnings, vec![]);
        assert_eq!(r.document, d);
    }

    #[test]
    fn export_is_well_formed_551() {
        let d = sample();
        let ged = export_gedcom(&d);
        assert!(
            ged.starts_with("0 HEAD\n1 GEDC\n2 VERS 5.5.1\n2 FORM LINEAGE-LINKED\n1 CHAR UTF-8\n")
        );
        assert!(ged.ends_with("0 TRLR\n"));
        assert!(ged.contains("0 @I1@ INDI\n1 NAME Ada \"Quoted\" /Lovelace/\n"));
        assert!(ged.contains("1 BIRT\n2 DATE (1815-12-10)\n"));
        assert!(ged.contains("1 DEAT\n2 DATE 27 NOV 1852\n"));
        assert!(ged.contains("mail: ada@@example.com"));
        assert!(ged.contains("\n2 CONC "), "long note wrapped");
        assert!(ged.contains("0 @F1@ FAM\n1 HUSB @I1@\n1 WIFE @I2@\n1 CHIL @I3@\n"));
        for line in ged.lines() {
            assert!(line.len() <= 255, "line too long: {line}");
            assert!(!line.ends_with(' '), "trailing space: {line:?}");
        }
        // One family per parent set: Solo alone (Kid of solo), and Solo
        // with X (Shared kid), marked as not partners.
        assert!(ged.contains("0 @F3@ FAM\n1 HUSB @I5@\n1 CHIL @I6@\n0 @F4@ FAM\n"));
        assert!(ged.contains("0 @F4@ FAM\n1 HUSB @I5@\n1 WIFE @I7@\n1 _NOPARTNER Y\n1 CHIL @I8@\n"));
        assert!(ged.contains("0 @I8@ INDI\n1 NAME Shared /kid/\n1 FAMC @F4@\n"));
    }

    #[test]
    fn conc_and_cont_551() {
        let ged = format!(
            "{HEAD551}0 @I1@ INDI\n1 NAME Jo /Bloggs/\n1 NOTE First li\n2 CONC ne\n2 CONT \n2 CONT Third @@ line\n2 CONC  end\n0 TRLR\n"
        );
        let r = import(&ged);
        let p = r.document.person(PersonId(1)).unwrap();
        assert_eq!(p.data.name, "Jo Bloggs");
        assert_eq!(p.data.notes, "First line\n\nThird @ line end");
        assert_eq!(r.warnings, vec![]);
    }

    #[test]
    fn cont_and_leading_escape_70() {
        let ged = format!("{HEAD70}0 @I1@ INDI\n1 NOTE @@handle and a@@b\n2 CONT second\n0 TRLR\n");
        let r = import(&ged);
        assert_eq!(
            r.document.person(PersonId(1)).unwrap().data.notes,
            "@handle and a@@b\nsecond"
        );
    }

    #[test]
    fn bom_crlf_and_cr_line_endings() {
        let body = format!(
            "{HEAD551}0 @I1@ INDI\n1 NAME A /B/\n1 BIRT\n2 DATE 1900\n0 @I2@ INDI\n1 NAME C\n0 @F1@ FAM\n1 HUSB @I1@\n1 CHIL @I2@\n0 TRLR\n"
        );
        for text in [
            format!("\u{FEFF}{}", body.replace('\n', "\r\n")),
            body.replace('\n', "\r"),
            format!("\u{FEFF}{body}"),
        ] {
            let r = import(&text);
            assert_eq!(names(&r.document), ["A B", "C"]);
            assert_eq!(r.document.person(PersonId(1)).unwrap().data.birth, "1900");
            assert_eq!(r.document.parents_of(PersonId(2)), vec![PersonId(1)]);
            assert_eq!(r.warnings, vec![]);
        }
    }

    #[test]
    fn shared_note_records_resolve() {
        let ged = format!(
            "{HEAD551}0 @N1@ NOTE Shared\n1 CONT text\n0 @P1@ INDI\n1 NOTE @N1@\n1 NOTE own\n0 @P2@ INDI\n1 NOTE @N1@\n0 @P3@ INDI\n1 NOTE @N9@\n0 TRLR\n"
        );
        let r = import(&ged);
        let notes: Vec<_> = r.document.people().map(|p| p.data.notes.clone()).collect();
        assert_eq!(notes, ["Shared\ntext\n\nown", "Shared\ntext", ""]);
        assert_eq!(
            r.warnings,
            vec![GedcomWarning::UnresolvedPointer {
                line: 13,
                pointer: "@N9@".into()
            }]
        );

        let ged7 = format!("{HEAD70}0 @I1@ INDI\n1 SNOTE @S1@\n0 @S1@ SNOTE From seven\n0 TRLR\n");
        let r = import(&ged7);
        assert_eq!(
            r.document.person(PersonId(1)).unwrap().data.notes,
            "From seven"
        );
    }

    #[test]
    fn names_and_dates() {
        let ged = format!(
            "{HEAD551}0 @A@ INDI\n1 NAME /Doe/ Jane\n0 @B@ INDI\n1 NAME\n2 GIVN Ann\n2 SURN Lee\n0 @C@ INDI\n1 NAME   Mary  /Ann/  Smith \n1 DEAT\n2 DATE (about 1900)\n0 @D@ INDI\n1 BIRT\n2 DATE\n3 PHRASE sometime\n0 TRLR\n"
        );
        let r = import(&ged);
        assert_eq!(
            names(&r.document),
            ["Doe Jane", "Ann Lee", "Mary Ann Smith", ""]
        );
        // Not @I<n>@ xrefs: numbered in file order.
        assert_eq!(
            r.document.person_ids().collect::<Vec<_>>(),
            (1..=4).map(PersonId).collect::<Vec<_>>()
        );
        assert_eq!(
            r.document.person(PersonId(3)).unwrap().data.death,
            "about 1900"
        );
        assert_eq!(
            r.document.person(PersonId(4)).unwrap().data.birth,
            "sometime"
        );
    }

    fn sexed() -> TreeDocument {
        let mut d = TreeDocument::new();
        for (name, sex) in [
            ("Nobody", Sex::Unspecified),
            ("Ada", Sex::Female),
            ("Byron", Sex::Male),
            ("Sam", Sex::Other),
            ("Anon", Sex::Unknown),
        ] {
            d.add_person(PersonData {
                sex,
                ..PersonData::named(name)
            })
            .unwrap();
        }
        d
    }

    #[test]
    fn sex_round_trips_551() {
        let d = sexed();
        let report = export_gedcom_report(&d, GedcomVersion::V551);
        let ged = &report.text;
        assert!(
            ged.contains("1 NAME Nobody\n0 @I2@"),
            "no SEX when unspecified"
        );
        assert!(ged.contains("1 NAME Ada\n1 SEX F\n"));
        assert!(ged.contains("1 NAME Byron\n1 SEX M\n"));
        assert!(ged.contains("1 NAME Sam\n1 SEX U\n2 _SEX X\n"));
        assert!(ged.contains("1 NAME Anon\n1 SEX U\n0 "));
        assert!(!ged.contains("1 SEX X"), "X is not a 5.5.1 value");
        assert_eq!(report.lossy.len(), 1, "{:?}", report.lossy);
        assert!(report.lossy[0].contains("#4 sex Other"));
        let r = import(ged);
        assert_eq!(r.warnings, vec![]);
        assert_eq!(r.document, d);
        assert_eq!(export_gedcom(&r.document), *ged, "deterministic");
    }

    #[test]
    fn sex_round_trips_70() {
        let d = sexed();
        let report = export_gedcom_report(&d, GedcomVersion::V70);
        let ged = &report.text;
        assert!(ged.contains("1 NAME Sam\n1 SEX X\n"));
        assert!(ged.contains("1 NAME Anon\n1 SEX U\n"));
        assert!(!ged.contains("_SEX"));
        assert_eq!(report.lossy, Vec::<String>::new());
        let r = import(ged);
        assert_eq!(r.version, GedcomVersion::V70);
        assert_eq!(r.warnings, vec![]);
        assert_eq!(r.document, d);
        assert_eq!(export_gedcom_as(&r.document, GedcomVersion::V70), *ged);
    }

    #[test]
    fn sex_import_is_lenient_in_case_and_space_and_accepts_x_in_551() {
        for head in [HEAD551, HEAD70] {
            let ged = format!(
                "{head}0 @I1@ INDI\n1 SEX  f \n0 @I2@ INDI\n1 SEX m\n0 @I3@ INDI\n1 SEX x\n0 @I4@ INDI\n1 SEX u\n0 TRLR\n"
            );
            let r = import(&ged);
            assert_eq!(r.warnings, vec![]);
            let sexes: Vec<Sex> = r.document.people().map(|p| p.data.sex).collect();
            assert_eq!(sexes, [Sex::Female, Sex::Male, Sex::Other, Sex::Unknown]);
        }
    }

    #[test]
    fn invalid_and_duplicate_sex_are_warned() {
        let ged = format!(
            "{HEAD551}0 @I1@ INDI\n1 SEX Q\n0 @I2@ INDI\n1 SEX F\n1 SEX M\n\
             0 @I3@ INDI\n1 SEX M\n2 _SEX X\n2 _FOO y\n0 @I4@ INDI\n1 SEX U\n2 _SEX X\n2 _SEX X\n\
             0 @I5@ INDI\n1 SEX X\n2 _SEX X\n0 @I6@ INDI\n1 SEX U\n2 _SEX Y\n0 TRLR\n"
        );
        let r = import(&ged);
        let sexes: Vec<Sex> = r.document.people().map(|p| p.data.sex).collect();
        assert_eq!(
            sexes,
            [
                Sex::Unspecified,
                Sex::Female,
                Sex::Male,
                Sex::Other,
                Sex::Other,
                Sex::Unknown
            ]
        );
        assert_eq!(
            r.warnings,
            vec![
                GedcomWarning::DiscardedValue {
                    line: 6,
                    path: "INDI.SEX".into(),
                    value: "Q".into()
                },
                GedcomWarning::ExtraValue {
                    line: 9,
                    path: "INDI.SEX".into()
                },
                GedcomWarning::DiscardedValue {
                    line: 12,
                    path: "INDI.SEX._SEX".into(),
                    value: "X".into()
                },
                GedcomWarning::ExtraValue {
                    line: 17,
                    path: "INDI.SEX._SEX".into()
                },
                // `_SEX X` is valid only beneath `SEX U`.
                GedcomWarning::DiscardedValue {
                    line: 20,
                    path: "INDI.SEX._SEX".into(),
                    value: "X".into()
                },
                GedcomWarning::DiscardedValue {
                    line: 23,
                    path: "INDI.SEX._SEX".into(),
                    value: "Y".into()
                },
                GedcomWarning::UnsupportedTag {
                    path: "INDI.SEX._FOO".into(),
                    line: 13,
                    count: 1
                },
            ]
        );
    }

    #[test]
    fn unsupported_tags_are_reported_once_per_path() {
        let ged = format!(
            "{HEAD551}0 @I1@ INDI\n1 SEX M\n1 BIRT\n2 AGE 0\n0 @I2@ INDI\n1 SEX F\n1 NAME A\n1 NAME B\n0 @F1@ FAM\n1 DIV\n1 CHIL @I7@\n0 @S1@ SOUR\n1 TITL x\n"
        );
        let r = import(&ged);
        assert_eq!(r.document.len(), 2);
        assert_eq!(
            r.warnings,
            vec![
                GedcomWarning::ExtraValue {
                    line: 12,
                    path: "INDI.NAME".into()
                },
                GedcomWarning::MissingTrailer,
                GedcomWarning::UnresolvedPointer {
                    line: 15,
                    pointer: "@I7@".into()
                },
                GedcomWarning::UnsupportedTag {
                    path: "INDI.BIRT.AGE".into(),
                    line: 8,
                    count: 1
                },
                GedcomWarning::UnsupportedTag {
                    path: "FAM.DIV".into(),
                    line: 14,
                    count: 1
                },
                GedcomWarning::UnsupportedTag {
                    path: "SOUR".into(),
                    line: 16,
                    count: 1
                },
            ]
        );
        for w in &r.warnings {
            assert!(!w.to_string().is_empty());
        }
    }

    #[test]
    fn header_checks() {
        let r = import("0 HEAD\n0 @I1@ INDI\n0 TRLR\n");
        assert_eq!(r.warnings, vec![GedcomWarning::MissingVersion]);
        assert_eq!(r.version, GedcomVersion::V551);
        let r = import("0 HEAD\n1 GEDC\n2 VERS 5.5\n1 CHAR ANSEL\n0 TRLR\n");
        assert_eq!(
            r.warnings,
            vec![GedcomWarning::UnsupportedCharset("ANSEL".into())]
        );
        assert!(matches!(
            import_gedcom("0 HEAD\n1 GEDC\n2 VERS 4.0\n0 TRLR\n"),
            Err(GedcomError::UnsupportedVersion(v)) if v == "4.0"
        ));
    }

    #[test]
    fn malformed_input_is_rejected() {
        let cases: &[(&str, Option<usize>)] = &[
            ("", None),
            ("0 @I1@ INDI\n0 TRLR\n", None),
            ("HEAD\n", Some(1)),
            ("0 HEAD\n2 GEDC\n", Some(2)),
            ("0 HEAD\n1\n", Some(2)),
            ("0 HEAD\n0 @I1 INDI\n", Some(2)),
            ("0 HEAD\n0 @@ INDI\n", Some(2)),
            ("0 HEAD\n0 @I1@INDI\n", Some(2)),
            ("0 HEAD\n1 NA-ME x\n", Some(2)),
            ("0 HEAD\n0 @I1@ INDI\n0 @I1@ INDI\n", Some(3)),
            ("0 HEAD\n0 HEAD\n", Some(2)),
        ];
        for (text, line) in cases {
            match (import_gedcom(text), line) {
                (Err(GedcomError::MissingHeader), None) => {}
                (Err(GedcomError::Malformed { line: l, .. }), Some(want)) if l == *want => {}
                (other, _) => panic!("{text:?}: unexpected {other:?}"),
            }
        }
    }

    #[test]
    fn cycles_are_rejected() {
        let ged = format!(
            "{HEAD551}0 @I1@ INDI\n0 @I2@ INDI\n0 @F1@ FAM\n1 HUSB @I1@\n1 CHIL @I2@\n0 @F2@ FAM\n1 HUSB @I2@\n1 CHIL @I1@\n0 TRLR\n"
        );
        assert!(matches!(
            import_gedcom(&ged),
            Err(GedcomError::InvalidTree { line: 12, .. })
        ));
        let own_parent =
            format!("{HEAD551}0 @I1@ INDI\n0 @F1@ FAM\n1 HUSB @I1@\n1 CHIL @I1@\n0 TRLR\n");
        assert!(matches!(
            import_gedcom(&own_parent),
            Err(GedcomError::InvalidTree { .. })
        ));
    }

    #[test]
    fn partner_ancestors_are_rejected_in_either_order() {
        let parent_then_partner = format!(
            "{HEAD551}0 @I1@ INDI\n0 @I2@ INDI\n0 @I3@ INDI\n0 @F1@ FAM\n1 HUSB @I1@\n1 CHIL @I3@\n0 @F2@ FAM\n1 HUSB @I3@\n1 CHIL @I2@\n0 @F3@ FAM\n1 HUSB @I1@\n1 WIFE @I2@\n0 TRLR\n"
        );
        let partner_then_parent = format!(
            "{HEAD551}0 @I1@ INDI\n0 @I2@ INDI\n0 @I3@ INDI\n0 @F3@ FAM\n1 HUSB @I1@\n1 WIFE @I2@\n0 @F1@ FAM\n1 HUSB @I1@\n1 CHIL @I3@\n0 @F2@ FAM\n1 HUSB @I3@\n1 CHIL @I2@\n0 TRLR\n"
        );
        for ged in [parent_then_partner, partner_then_parent] {
            match import_gedcom(&ged) {
                Err(GedcomError::InvalidTree { reason, .. }) => {
                    assert!(reason.contains("ancestor and descendant"), "{reason}")
                }
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    #[test]
    fn more_than_two_parents_keeps_first_two_and_warns() {
        let ged = format!(
            "{HEAD551}0 @I1@ INDI\n0 @I2@ INDI\n0 @I3@ INDI\n0 @I4@ INDI\n0 @I5@ INDI\n1 NAME Kid\n0 @F1@ FAM\n1 HUSB @I1@\n1 WIFE @I2@\n1 CHIL @I5@\n0 @F2@ FAM\n1 HUSB @I3@\n1 WIFE @I4@\n1 CHIL @I5@\n1 CHIL @I5@\n0 TRLR\n"
        );
        let r = import(&ged);
        assert_eq!(
            r.document.parents_of(PersonId(5)),
            vec![PersonId(1), PersonId(2)]
        );
        assert!(r.document.are_partners(PersonId(3), PersonId(4)));
        let skipped = r
            .warnings
            .iter()
            .filter(|w| matches!(w, GedcomWarning::SkippedLink { line: 18, .. }))
            .count();
        assert_eq!(skipped, 2, "{:?}", r.warnings);
        assert_eq!(
            r.warnings.len(),
            2,
            "duplicate CHIL is deduplicated: {:?}",
            r.warnings
        );
    }

    #[test]
    fn duplicate_links_and_void_pointers_are_harmless() {
        let ged = format!(
            "{HEAD70}0 @I1@ INDI\n0 @I2@ INDI\n0 @F1@ FAM\n1 HUSB @I1@\n1 WIFE @I2@\n0 @F2@ FAM\n1 HUSB @I2@\n1 WIFE @I1@\n1 CHIL @VOID@\n0 TRLR\n"
        );
        let r = import(&ged);
        assert_eq!(r.warnings, vec![]);
        assert_eq!(r.document.partner_links().count(), 1);
    }

    #[test]
    fn external_xref_numbers_are_never_used_as_ids() {
        let ged = format!(
            "{HEAD551}0 @I18446744073709551615@ INDI\n1 NAME Max\n0 @I7@ INDI\n1 NAME Seven\n\
             0 @F1@ FAM\n1 HUSB @I18446744073709551615@\n1 CHIL @I7@\n0 TRLR\n"
        );
        let mut d = import(&ged).document;
        assert_eq!(
            d.person_ids().collect::<Vec<_>>(),
            vec![PersonId(1), PersonId(2)]
        );
        assert_eq!(names(&d), ["Max", "Seven"]);
        assert_eq!(d.parents_of(PersonId(2)), vec![PersonId(1)]);
        assert_eq!(d.add_person(PersonData::named("next")), Ok(PersonId(3)));
    }

    fn back_parents(ged: &str, child: PersonId) -> Vec<PersonId> {
        import(ged).document.parents_of(child)
    }

    #[test]
    fn export_groups_families_by_complete_parent_set() {
        let mut d = TreeDocument::new();
        let a = d.add_person(PersonData::named("A")).unwrap();
        let b = d.add_partner(a, PersonData::named("B")).unwrap();
        let c = d.add_person(PersonData::named("C")).unwrap();
        let ab = d
            .add_child_with(a, Some(b), PersonData::named("AB"))
            .unwrap();
        let ac = d
            .add_child_with(a, Some(c), PersonData::named("AC"))
            .unwrap();
        let a_only = d
            .add_child_with(a, None, PersonData::named("A only"))
            .unwrap();
        let ac2 = d
            .add_child_with(c, Some(a), PersonData::named("AC2"))
            .unwrap();
        let a_only2 = d
            .add_child_with(a, None, PersonData::named("A only 2"))
            .unwrap();
        let ab2 = d
            .add_child_with(b, Some(a), PersonData::named("AB2"))
            .unwrap();
        let ged = export_gedcom(&d);
        // Children with one known parent: a separate family each, so they
        // are not presented as full siblings.
        assert!(ged.contains(&format!(
            "0 @F1@ FAM\n1 HUSB @I1@\n1 CHIL @I{}@\n0 @F2@",
            a_only.0
        )));
        assert!(ged.contains(&format!(
            "0 @F2@ FAM\n1 HUSB @I1@\n1 CHIL @I{}@\n0 @F3@",
            a_only2.0
        )));
        // Children with the same two known parents share one family.
        assert!(ged.contains(&format!(
            "0 @F3@ FAM\n1 HUSB @I1@\n1 WIFE @I2@\n1 CHIL @I{}@\n1 CHIL @I{}@\n0 @F4@",
            ab.0, ab2.0
        )));
        assert!(ged.contains(&format!(
            "0 @F4@ FAM\n1 HUSB @I1@\n1 WIFE @I3@\n1 _NOPARTNER Y\n1 CHIL @I{}@\n1 CHIL @I{}@\n",
            ac.0, ac2.0
        )));
        assert_eq!(ged.matches(" FAM\n").count(), 4);
        assert!(ged.contains(&format!(
            "0 @I{}@ INDI\n1 NAME A only /2/\n1 FAMC @F2@\n",
            a_only2.0
        )));
        assert!(ged.contains("1 FAMS @F1@\n1 FAMS @F2@\n1 FAMS @F3@\n1 FAMS @F4@\n"));
        assert_eq!(back_parents(&ged, a_only2), vec![a]);
        let back = import(&ged);
        assert_eq!(back.warnings, vec![]);
        assert_eq!(back.document, d);
        assert!(!back.document.are_partners(a, c));
        assert_eq!(back.document.parents_of(a_only), vec![a]);

        // Without the marker, a FAM with two parents is a partnership.
        let plain = ged.replace("1 _NOPARTNER Y\n", "");
        assert!(import(&plain).document.are_partners(a, c));
    }

    #[test]
    fn famc_and_fams_are_reconciled_with_fam_records() {
        let ged = format!(
            "{HEAD551}0 @I1@ INDI\n1 FAMS @F1@\n0 @I2@ INDI\n1 FAMS @F1@\n\
             0 @I3@ INDI\n1 FAMC @F1@\n1 FAMC @F9@\n0 @I4@ INDI\n1 FAMS @F1@\n\
             0 @F1@ FAM\n1 HUSB @I1@\n0 TRLR\n"
        );
        let r = import(&ged);
        let d = &r.document;
        assert!(d.are_partners(PersonId(1), PersonId(2)), "FAMS fills WIFE");
        assert_eq!(
            d.parents_of(PersonId(3)),
            vec![PersonId(1), PersonId(2)],
            "FAMC adds the child"
        );
        assert!(d.partners_of(PersonId(4)).is_empty());
        assert_eq!(r.warnings.len(), 2, "{:?}", r.warnings);
        assert_eq!(
            r.warnings[0],
            GedcomWarning::UnresolvedPointer {
                line: 11,
                pointer: "@F9@".into()
            }
        );
        assert!(matches!(
            &r.warnings[1],
            GedcomWarning::SkippedLink { line: 13, reason } if reason.contains("FAMS")
        ));

        // Consistent FAMC/FAMS (as Lineage exports them) add nothing extra.
        let d = sample();
        assert_eq!(import(&export_gedcom(&d)).document, d);
    }

    #[test]
    fn split_chunks_respects_limits_and_chars() {
        let s = "é".repeat(150);
        let parts = split_chunks(&s, 201);
        assert!(parts.iter().all(|p| p.len() <= 201));
        assert_eq!(parts.concat(), s);
        let spaced = "abc ".repeat(100);
        let parts = split_chunks(&spaced, 50);
        assert_eq!(parts.concat(), spaced);
        assert!(parts[..parts.len() - 1]
            .iter()
            .all(|p| !p.ends_with(' ') && !p.starts_with(' ')));
        assert_eq!(split_chunks("", 10), vec![""]);
    }

    #[test]
    fn date_detection() {
        for ok in [
            "1850",
            "12 DEC 1815",
            "ABT 1850",
            "BET 1850 AND 1860",
            "FROM 1 JAN 1900 TO 1901",
        ] {
            assert!(is_gedcom_date(ok), "{ok}");
        }
        for bad in ["", "c. 1850", "1850-03", "abt 1850", "DEC", "12345"] {
            assert!(!is_gedcom_date(bad), "{bad}");
        }
    }

    #[test]
    fn save_and_load_file_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("family.ged");
        let d = sample();
        save_gedcom_file(&d, &path).unwrap();
        save_gedcom_file(&d, &path).unwrap();
        let r = load_gedcom_file(&path).unwrap();
        assert_eq!(r.document, d);
        let names: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, vec!["family.ged".to_string()]);

        fs::write(&path, b"0 HEAD\n1 NOTE \xff\n").unwrap();
        assert!(matches!(
            load_gedcom_file(&path),
            Err(GedcomError::Encoding)
        ));
        assert!(matches!(
            load_gedcom_file(&dir.path().join("missing.ged")),
            Err(GedcomError::Io(_))
        ));
        assert!(matches!(
            save_gedcom_file(&d, &dir.path().join("no/such/dir.ged")),
            Err(GedcomError::Io(_))
        ));
    }

    #[test]
    fn notes_after_trailer_are_not_resolved() {
        let ged = format!(
            "{HEAD551}0 @I1@ INDI\n1 NOTE @N1@\n0 @N2@ NOTE kept\n0 TRLR\n0 @N1@ NOTE late\n"
        );
        let r = import(&ged);
        assert_eq!(r.document.person(PersonId(1)).unwrap().data.notes, "");
        assert!(r.warnings.contains(&GedcomWarning::UnresolvedPointer {
            line: 6,
            pointer: "@N1@".into()
        }));
        assert!(r.warnings.iter().any(|w| matches!(
            w,
            GedcomWarning::UnsupportedTag { path, .. } if path == "NOTE (after TRLR)"
        )));
    }

    fn np(prefix: &str, given: &str, spfx: &str, surname: &str, suffix: &str) -> NameParts {
        NameParts {
            prefix: prefix.into(),
            given: given.into(),
            surname_prefix: spfx.into(),
            surname: surname.into(),
            suffix: suffix.into(),
        }
    }

    #[test]
    fn name_pieces_are_imported_as_structured_parts() {
        let ged = format!(
            "{HEAD551}0 @A@ INDI\n1 NAME John /Smith/\n2 NPFX Dr.\n2 GIVN John\n2 SURN Smith\n2 NSFX Jr.\n\
             0 @B@ INDI\n1 NAME Dr. Ann /Lee/ III\n2 NPFX Dr.\n2 NSFX III\n\
             0 @C@ INDI\n1 NAME\n2 NSFX Sr.\n2 SURN Doe\n2 GIVN  Jo \n2 NPFX Rev.\n\
             0 @D@ INDI\n1 NAME Jan /van der Berg/\n0 TRLR\n"
        );
        let r = import(&ged);
        assert_eq!(r.warnings, vec![]);
        assert_eq!(
            names(&r.document),
            [
                "John Smith",
                "Dr. Ann Lee III",
                "Rev. Jo Doe Sr.",
                "Jan van der Berg"
            ]
        );
        let parts: Vec<NameParts> = r
            .document
            .people()
            .map(|p| p.data.name_parts.clone())
            .collect();
        assert_eq!(
            parts,
            [
                np("Dr.", "John", "", "Smith", "Jr."),
                np("Dr.", "Ann", "", "Lee", "III"),
                np("Rev.", "Jo", "", "Doe", "Sr."),
                NameParts::default(),
            ]
        );
        // Without pieces the parts are still derived from the name.
        let d = r.document.person(PersonId(4)).unwrap();
        assert!(!d.data.has_name_override());
        assert_eq!(
            d.data.structured_name(),
            np("", "Jan", "van der", "Berg", "")
        );
    }

    #[test]
    fn partial_name_pieces_import_edit_and_export_551_and_70() {
        for (head, version) in [(HEAD551, GedcomVersion::V551), (HEAD70, GedcomVersion::V70)] {
            let ged = format!(
                "{head}0 @I1@ INDI\n1 NAME John /Smith/\n2 NPFX Dr.\n\
                 0 @I2@ INDI\n1 NAME Jan /van der Berg/ Jr.\n2 SURN Berg\n\
                 0 @I3@ INDI\n1 NAME Mary Ann /Lee/\n2 GIVN Mary Ann\n2 NSFX PhD\n0 TRLR\n"
            );
            // Import: the missing parts come from the NAME value.
            let r = import(&ged);
            assert_eq!(r.warnings, vec![], "{version:?}");
            assert_eq!(
                names(&r.document),
                ["John Smith", "Jan van der Berg Jr.", "Mary Ann Lee"]
            );
            let parts: Vec<NameParts> = r
                .document
                .people()
                .map(|p| p.data.name_parts.clone())
                .collect();
            assert_eq!(
                parts,
                [
                    np("Dr.", "John", "", "Smith", ""),
                    np("", "Jan", "van der", "Berg", "Jr."),
                    np("", "Mary Ann", "", "Lee", "PhD"),
                ],
                "{version:?}"
            );

            // Unchanged export writes complete NAME values and pieces and
            // reads back identically.
            let text = export_gedcom_as(&r.document, version);
            assert!(
                text.contains(
                    "1 NAME Dr. John /Smith/\n2 _FULLNAME John Smith\n2 NPFX Dr.\n2 GIVN John\n\
                 2 SURN Smith\n"
                ),
                "{text}"
            );
            assert!(
                text.contains(
                    "1 NAME Jan /van der Berg/ Jr.\n2 GIVN Jan\n2 SPFX van der\n2 SURN Berg\n\
                 2 NSFX Jr.\n"
                ),
                "{text}"
            );
            assert_eq!(import(&text).document, r.document, "{version:?}");

            // Editing one part keeps the others and the rest of the name.
            let mut d = r.document.clone();
            d.person_data_mut(PersonId(1))
                .unwrap()
                .set_name_part(NamePart::Prefix, "Prof.");
            let p = d.person(PersonId(1)).unwrap();
            assert_eq!(p.data.name, "Prof. John Smith");
            assert!(p.data.name_parts_match_name());
            let text = export_gedcom_as(&d, version);
            assert!(
                text.contains(
                    "1 NAME Prof. John /Smith/\n2 NPFX Prof.\n2 GIVN John\n2 SURN Smith\n"
                ),
                "{text}"
            );
            let back = import(&text);
            assert_eq!(back.warnings, vec![]);
            assert_eq!(back.document, d, "{version:?}");
        }
    }

    /// Imports `ged`, checks the parts, re-exports unchanged and after
    /// `edit`, checking each export reads back identically.
    fn check_name_cycle(
        version: GedcomVersion,
        ged: &str,
        want_name: &str,
        want_parts: NameParts,
        unchanged_export: &str,
        // The part edited, its new value, and the name and export text
        // expected afterwards.
        edit: (NamePart, &str, &str, &str),
    ) -> String {
        let (part, value, edited_name, edited_export) = edit;
        let r = import(ged);
        assert_eq!(r.warnings, vec![], "{version:?}");
        let p = r.document.person(PersonId(1)).unwrap();
        assert_eq!(p.data.name, want_name, "{version:?}");
        assert_eq!(p.data.name_parts, want_parts, "{version:?}");
        let text = export_gedcom_as(&r.document, version);
        assert!(text.contains(unchanged_export), "{version:?}\n{text}");
        assert_eq!(import(&text).document, r.document, "{version:?}");
        let mut d = r.document.clone();
        d.person_data_mut(PersonId(1))
            .unwrap()
            .set_name_part(part, value);
        assert_eq!(d.person(PersonId(1)).unwrap().data.name, edited_name);
        let text = export_gedcom_as(&d, version);
        assert!(text.contains(edited_export), "{version:?}\n{text}");
        let back = import(&text);
        assert_eq!(back.warnings, vec![]);
        assert_eq!(back.document, d, "{version:?}");
        text
    }

    #[test]
    fn repeated_name_words_match_only_their_own_role_551_and_70() {
        for (head, version) in [(HEAD551, GedcomVersion::V551), (HEAD70, GedcomVersion::V70)] {
            check_name_cycle(
                version,
                &format!("{head}0 @I1@ INDI\n1 NAME John /John/\n2 SURN John\n0 TRLR\n"),
                "John John",
                np("", "John", "", "John", ""),
                "1 NAME John /John/\n2 GIVN John\n2 SURN John\n0 ",
                (
                    NamePart::Given,
                    "Johann",
                    "Johann John",
                    "1 NAME Johann /John/\n2 GIVN Johann\n2 SURN John\n0 ",
                ),
            );
            check_name_cycle(
                version,
                &format!(
                    "{head}0 @I1@ INDI\n1 NAME Jr. /Jr./ Jr.\n2 NSFX Jr.\n2 GIVN Jr.\n0 TRLR\n"
                ),
                "Jr. Jr. Jr.",
                np("", "Jr.", "", "Jr.", "Jr."),
                "1 NAME Jr. /Jr./ Jr.\n2 GIVN Jr.\n2 SURN Jr.\n2 NSFX Jr.\n0 ",
                (
                    NamePart::Surname,
                    "Junior",
                    "Jr. Junior Jr.",
                    "1 NAME Jr. /Junior/ Jr.\n2 GIVN Jr.\n2 SURN Junior\n2 NSFX Jr.\n0 ",
                ),
            );
        }
    }

    #[test]
    fn slashless_repeated_name_words_match_their_own_role_551_and_70() {
        for (head, version) in [(HEAD551, GedcomVersion::V551), (HEAD70, GedcomVersion::V70)] {
            check_name_cycle(
                version,
                &format!("{head}0 @I1@ INDI\n1 NAME John John\n2 SURN John\n0 TRLR\n"),
                "John John",
                np("", "John", "", "John", ""),
                "1 NAME John /John/\n2 GIVN John\n2 SURN John\n0 ",
                (
                    NamePart::Given,
                    "Johann",
                    "Johann John",
                    "1 NAME Johann /John/\n2 GIVN Johann\n2 SURN John\n0 ",
                ),
            );
            check_name_cycle(
                version,
                &format!("{head}0 @I1@ INDI\n1 NAME John John\n2 GIVN John\n0 TRLR\n"),
                "John John",
                np("", "John", "", "John", ""),
                "1 NAME John /John/\n2 GIVN John\n2 SURN John\n0 ",
                (
                    NamePart::Suffix,
                    "Sr.",
                    "John John Sr.",
                    "1 NAME John /John/ Sr.\n2 GIVN John\n2 SURN John\n2 NSFX Sr.\n0 ",
                ),
            );
            check_name_cycle(
                version,
                &format!(
                    "{head}0 @I1@ INDI\n1 NAME John John Jr.\n2 SURN John\n2 NSFX Jr.\n0 TRLR\n"
                ),
                "John John Jr.",
                np("", "John", "", "John", "Jr."),
                "1 NAME John /John/ Jr.\n2 GIVN John\n2 SURN John\n2 NSFX Jr.\n0 ",
                (
                    NamePart::Surname,
                    "Johnson",
                    "John Johnson Jr.",
                    "1 NAME John /Johnson/ Jr.\n2 GIVN John\n2 SURN Johnson\n2 NSFX Jr.\n0 ",
                ),
            );
        }
    }

    #[test]
    fn conflicting_name_pieces_replace_rather_than_reclassify_551_and_70() {
        for (head, version) in [(HEAD551, GedcomVersion::V551), (HEAD70, GedcomVersion::V70)] {
            let text = check_name_cycle(
                version,
                &format!("{head}0 @I1@ INDI\n1 NAME John /Smith/\n2 GIVN Jack\n0 TRLR\n"),
                // The NAME text stays the display name; GIVN wins in the parts.
                "John Smith",
                np("", "Jack", "", "Smith", ""),
                "1 NAME Jack /Smith/\n2 _FULLNAME John Smith\n2 GIVN Jack\n2 SURN Smith\n0 ",
                (
                    NamePart::Suffix,
                    "Jr.",
                    "Jack Smith Jr.",
                    "1 NAME Jack /Smith/ Jr.\n2 GIVN Jack\n2 SURN Smith\n2 NSFX Jr.\n0 ",
                ),
            );
            assert!(!text.contains("John"), "replaced given name is gone");
            check_name_cycle(
                version,
                &format!(
                    "{head}0 @I1@ INDI\n1 NAME Dr. John /de Smith/ Sr.\n2 NPFX Prof.\n\
                     2 SPFX van\n2 NSFX Jr.\n0 TRLR\n"
                ),
                "Dr. John de Smith Sr.",
                np("Prof.", "John", "van", "Smith", "Jr."),
                "1 NAME Prof. John /van Smith/ Jr.\n2 _FULLNAME Dr. John de Smith Sr.\n\
                 2 NPFX Prof.\n2 GIVN John\n2 SPFX van\n2 SURN Smith\n2 NSFX Jr.\n0 ",
                (
                    NamePart::Given,
                    "Johan",
                    "Prof. Johan van Smith Jr.",
                    "1 NAME Prof. Johan /van Smith/ Jr.\n2 NPFX Prof.\n2 GIVN Johan\n",
                ),
            );
        }
    }

    #[test]
    fn repeated_or_nested_name_pieces_are_reported() {
        let ged = format!(
            "{HEAD70}0 @I1@ INDI\n1 NAME Ann /Lee/\n2 GIVN Ann\n2 GIVN Anne\n2 SURN Lee\n3 TRAN x\n\
             2 TYPE BIRTH\n0 TRLR\n"
        );
        let r = import(&ged);
        let p = r.document.person(PersonId(1)).unwrap();
        assert_eq!(p.data.name_parts, np("", "Ann", "", "Lee", ""));
        assert_eq!(
            r.warnings,
            vec![
                GedcomWarning::ExtraValue {
                    line: 7,
                    path: "INDI.NAME.GIVN".into()
                },
                GedcomWarning::UnsupportedTag {
                    path: "INDI.NAME.SURN.TRAN".into(),
                    line: 9,
                    count: 1
                },
                GedcomWarning::UnsupportedTag {
                    path: "INDI.NAME.TYPE".into(),
                    line: 10,
                    count: 1
                },
            ]
        );
    }

    fn structured() -> TreeDocument {
        let mut d = TreeDocument::new();
        let people = [
            (
                "Dr. Jan van der Berg Jr.",
                np("Dr.", "Jan", "van der", "Berg", "Jr."),
            ),
            // Comma-inverted display name with explicit parts.
            ("Smith, Mary Ann", np("", "Mary Ann", "", "Smith", "")),
            // Multi-word surname the parser alone would split differently.
            ("Ana Cruz Garcia", np("", "Ana", "", "Cruz Garcia", "")),
            // Parts and a name that disagree (name edited by hand).
            ("Johnny Smith", np("", "John", "", "Smith", "")),
            // Parts without a display name.
            ("", np("", "Lone", "", "", "")),
            // A slash inside a piece.
            ("AC/DC Band", np("", "AC/DC", "", "Band", "")),
            ("Prof., Dr. Ann Lee", np("Prof., Dr.", "Ann", "", "Lee", "")),
        ];
        for (name, parts) in people {
            d.add_person(PersonData {
                name: name.into(),
                name_parts: parts,
                ..PersonData::default()
            })
            .unwrap();
        }
        // No override: no pieces are written.
        d.add_person(PersonData::named("Smith, John")).unwrap();
        d.add_person(PersonData::named("Ludwig van Beethoven"))
            .unwrap();
        d
    }

    #[test]
    fn structured_names_round_trip_551_and_70() {
        let d = structured();
        for version in [GedcomVersion::V551, GedcomVersion::V70] {
            let export = export_gedcom_report(&d, version);
            let r = import(&export.text);
            assert_eq!(r.warnings, vec![], "{version:?}");
            assert_eq!(r.document, d, "{version:?}");
            assert_eq!(export_gedcom_as(&r.document, version), export.text);
            let lossy = export.lossy.join("\n");
            assert!(lossy.contains("\"Smith, Mary Ann\""), "{lossy}");
            assert!(lossy.contains("\"Smith, John\""), "{lossy}");
            assert!(!lossy.contains("Berg"), "{lossy}");
            assert!(!lossy.contains("Beethoven"), "{lossy}");
        }
        let ged = export_gedcom(&d);
        assert!(ged.contains(
            "1 NAME Dr. Jan /van der Berg/ Jr.\n2 NPFX Dr.\n2 GIVN Jan\n2 SPFX van der\n\
             2 SURN Berg\n2 NSFX Jr.\n"
        ));
        assert!(ged.contains(
            "1 NAME Mary Ann /Smith/\n2 _FULLNAME Smith, Mary Ann\n2 GIVN Mary Ann\n2 SURN Smith\n"
        ));
        assert!(ged.contains("1 NAME Ana /Cruz Garcia/\n2 GIVN Ana\n2 SURN Cruz Garcia\n"));
        assert!(ged.contains("1 NAME John /Smith/\n2 _FULLNAME Johnny Smith\n2 GIVN John\n"));
        assert!(ged.contains("1 NAME Lone\n2 _FULLNAME\n2 GIVN Lone\n"));
        assert!(ged.contains("1 NAME AC DC /Band/\n2 _FULLNAME AC/DC Band\n2 GIVN AC/DC\n"));
        assert!(ged.contains("1 NAME Prof., Dr. Ann /Lee/\n2 NPFX Prof., Dr.\n"));
        assert!(ged.contains("1 NAME John /Smith/\n2 _FULLNAME Smith, John\n0 "));
        assert!(ged.contains("1 NAME Ludwig /van Beethoven/\n0 "));
        assert_eq!(ged.matches("GIVN").count(), 7, "pieces only for overrides");
    }

    #[test]
    fn untidy_name_parts_are_tidied_and_reported() {
        let mut d = TreeDocument::new();
        d.add_person(PersonData {
            name: "Jan Berg".into(),
            name_parts: np("", " Jan\n", "", "Berg  ", "   "),
            ..PersonData::default()
        })
        .unwrap();
        let export = export_gedcom_report(&d, GedcomVersion::V551);
        assert!(export
            .text
            .contains("1 NAME Jan /Berg/\n2 GIVN Jan\n2 SURN Berg\n0 "));
        assert_eq!(
            export.lossy,
            ["#1 name parts are written with whitespace tidied"]
        );
        let r = import(&export.text);
        assert_eq!(
            r.document.person(PersonId(1)).unwrap().data.name_parts,
            np("", "Jan", "", "Berg", "")
        );
    }

    #[test]
    fn date_phrase_beside_a_date_is_reported() {
        let ged = format!(
            "{HEAD70}0 @I1@ INDI\n1 BIRT\n2 DATE ABT 1850\n3 PHRASE about then\n\
             1 DEAT\n2 DATE\n3 PHRASE sometime\n0 TRLR\n"
        );
        let r = import(&ged);
        let p = r.document.person(PersonId(1)).unwrap();
        assert_eq!(p.data.birth, "ABT 1850");
        assert_eq!(p.data.death, "sometime");
        assert_eq!(
            r.warnings,
            vec![GedcomWarning::DiscardedValue {
                line: 7,
                path: "INDI.BIRT.DATE.PHRASE".into(),
                value: "about then".into()
            }]
        );
    }

    #[test]
    fn unhandled_header_and_submitter_structures_are_reported() {
        let ged = "0 HEAD\n1 GEDC\n2 VERS 5.5.1\n2 FORM LINEAGE-LINKED\n3 VERS 5.5.1\n\
                   1 CHAR UTF-8\n2 VERS 1\n1 SOUR App\n2 VERS 2\n2 CORP Acme\n1 SUBM @U1@\n\
                   1 DATE 1 JAN 2000\n1 FILE x.ged\n0 @U1@ SUBM\n1 NAME Me\n1 ADDR Street\n0 TRLR\n";
        let r = import(ged);
        let paths: Vec<&str> = r
            .warnings
            .iter()
            .map(|w| match w {
                GedcomWarning::UnsupportedTag { path, .. } => path.as_str(),
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        assert_eq!(
            paths,
            ["HEAD.CHAR.VERS", "HEAD.DATE", "HEAD.FILE", "SUBM.ADDR"]
        );
        // FORM's own children are covered by the GEDC.FORM entry being
        // accepted; Lineage's own header produces no warnings at all.
        assert_eq!(import(&export_gedcom(&sample())).warnings, vec![]);
    }

    #[test]
    fn extra_date_phrases_and_extensions_are_reported() {
        let ged = format!(
            "{HEAD70}0 @I1@ INDI\n1 BIRT\n2 DATE\n3 PHRASE first\n3 PHRASE second\n\
             1 DEAT\n2 DATE 1900\n3 _FULLDATE 1900 \n3 _FULLDATE other\n\
             1 NAME A\n2 _FULLNAME A \n2 _FULLNAME B\n0 TRLR\n"
        );
        let r = import(&ged);
        let p = r.document.person(PersonId(1)).unwrap();
        assert_eq!(p.data.birth, "first");
        assert_eq!(p.data.death, "1900 ");
        assert_eq!(p.data.name, "A ");
        assert_eq!(
            r.warnings,
            vec![
                GedcomWarning::ExtraValue {
                    line: 8,
                    path: "INDI.BIRT.DATE.PHRASE".into()
                },
                GedcomWarning::ExtraValue {
                    line: 12,
                    path: "INDI.DEAT.DATE._FULLDATE".into()
                },
                GedcomWarning::ExtraValue {
                    line: 15,
                    path: "INDI.NAME._FULLNAME".into()
                },
            ]
        );
    }

    #[test]
    fn carriage_returns_and_backslashes_round_trip_exactly() {
        let mut d = TreeDocument::new();
        for (name, birth) in [
            ("Carriage\rReturn", "c.\r\n1850"),
            ("Win\r\nLine\r\n", "\r1850"),
            ("back\\slash \\r not a CR", "1850\\r"),
            ("trailing\\", "BET 1850\rAND 1860"),
        ] {
            d.add_person(PersonData {
                name: name.into(),
                birth: birth.into(),
                ..PersonData::default()
            })
            .unwrap();
        }
        for version in [GedcomVersion::V551, GedcomVersion::V70] {
            let ged = export_gedcom_as(&d, version);
            assert!(!ged.contains('\r'), "{version:?}: no raw CR in output");
            let r = import(&ged);
            assert_eq!(r.warnings, vec![], "{version:?}");
            assert_eq!(r.document, d, "{version:?}");
            // Also through CRLF line endings on disk.
            let r = import(&ged.replace('\n', "\r\n"));
            assert_eq!(r.document, d, "{version:?} CRLF file");
        }
        let ged = export_gedcom(&d);
        assert!(ged.contains("2 _FULLNAME Carriage\\rReturn\n3 _ENC esc1\n"));
        assert!(ged.contains("2 _FULLNAME Win\\r\n3 CONT Line\\r\n3 CONT\n3 _ENC esc1\n"));
        assert_eq!(unescape_extension("a\\q\\"), "a\\q\\");
        assert_eq!(unescape_extension(&escape_extension("x\\r\r")), "x\\r\r");
    }

    #[test]
    fn extension_escapes_need_the_encoding_marker() {
        let ged = format!(
            "{HEAD551}0 @I1@ INDI\n1 NAME AC DC /route/\n2 _FULLNAME AC/DC\\route\n\
             1 BIRT\n2 DATE (c. 1850)\n3 _FULLDATE c.\\r1850\\\\x\n\
             0 @I2@ INDI\n1 NAME AC DC /route/\n2 _FULLNAME AC/DC\\route\n3 _ENC esc1\n\
             1 BIRT\n2 DATE (c. 1850)\n3 _FULLDATE c.\\r1850\\\\x\n4 _ENC esc1\n\
             0 @I3@ INDI\n1 NAME X\n2 _FULLNAME a\\rb\n3 _ENC rot13\n0 TRLR\n"
        );
        let r = import(&ged);
        let people: Vec<_> = r.document.people().map(|p| p.data.clone()).collect();
        // Unmarked (legacy) values keep their backslashes literally.
        assert_eq!(people[0].name, "AC/DC\\route");
        assert_eq!(people[0].birth, "c.\\r1850\\\\x");
        // Marked values are decoded.
        assert_eq!(people[1].name, "AC/DC\route");
        assert_eq!(people[1].birth, "c.\r1850\\x");
        // Unknown encodings are taken literally and reported.
        assert_eq!(people[2].name, "a\\rb");
        assert_eq!(
            r.warnings,
            vec![GedcomWarning::DiscardedValue {
                line: 22,
                path: "INDI.NAME._FULLNAME._ENC".into(),
                value: "rot13".into()
            }]
        );

        // Lineage only marks values it actually escaped, and those
        // round-trip; a plain extension value stays unmarked.
        let mut d = TreeDocument::new();
        d.add_person(PersonData::named("AC/DC\\route")).unwrap();
        d.add_person(PersonData::named("AC/DC band")).unwrap();
        let ged = export_gedcom(&d);
        assert!(ged.contains("2 _FULLNAME AC/DC\\\\route\n3 _ENC esc1\n"));
        assert!(ged.contains("2 _FULLNAME AC/DC band\n0 "));
        assert_eq!(import(&ged).document, d);
    }

    fn awkward() -> TreeDocument {
        let mut d = TreeDocument::new();
        for (name, birth, death) in [
            ("AC/DC band", "10/12/1850", ""),
            ("Two\nLines", "c.\n1850", "ABT  1900"),
            ("  Padded  name ", " 1850", "1900 "),
            (
                "/Slashed/",
                "(already in parens)",
                "BET 1 JAN 1900 AND 1901",
            ),
            ("   ", "   ", ""),
            ("Plain Name", "12 DEC 1815", "@home"),
        ] {
            d.add_person(PersonData {
                name: name.into(),
                birth: birth.into(),
                death: death.into(),
                ..PersonData::default()
            })
            .unwrap();
        }
        d
    }

    #[test]
    fn awkward_names_and_dates_round_trip_exactly() {
        let d = awkward();
        for version in [GedcomVersion::V551, GedcomVersion::V70] {
            let export = export_gedcom_report(&d, version);
            let r = import(&export.text);
            assert_eq!(r.warnings, vec![], "{version:?}");
            let got: Vec<_> = r.document.people().map(|p| p.data.clone()).collect();
            let mut want: Vec<_> = d.people().map(|p| p.data.clone()).collect();
            // Whitespace-only fields are treated as empty.
            want[4].name.clear();
            want[4].birth.clear();
            assert_eq!(got, want, "{version:?}");
            assert_eq!(got[4].name, "");
            for line in export.text.lines() {
                assert!(line.len() <= 255, "{line}");
            }
            // Each lossy value is reported; exact ones are not.
            let lossy = export.lossy.join("\n");
            assert!(lossy.contains("\"AC/DC band\""), "{lossy}");
            assert!(lossy.contains("\"Two\\nLines\""), "{lossy}");
            assert!(lossy.contains("\"ABT  1900\""), "{lossy}");
            assert!(lossy.contains("\"1900 \""), "{lossy}");
            assert!(lossy.contains("#5 name is only whitespace"), "{lossy}");
            assert!(
                lossy.contains("#5 birth date is only whitespace"),
                "{lossy}"
            );
            assert!(!lossy.contains("Plain Name"), "{lossy}");
            assert!(!lossy.contains("12 DEC 1815"), "{lossy}");
        }
        let ged = export_gedcom(&d);
        assert!(ged.contains("1 NAME AC DC /band/\n2 _FULLNAME AC/DC band\n"));
        assert!(ged.contains("1 NAME Two /Lines/\n2 _FULLNAME Two\n3 CONT Lines\n"));
        assert!(ged.contains("2 DATE (c. 1850)\n3 _FULLDATE c.\n4 CONT 1850\n"));
        assert!(ged.contains("2 DATE ABT 1900\n3 _FULLDATE ABT  1900\n"));
        assert!(
            ged.contains("2 DATE (10/12/1850)\n1 NAME") || ged.contains("2 DATE (10/12/1850)\n0 ")
        );
        assert!(!ged.contains("_FULLNAME Plain"));
    }

    #[test]
    fn standard_mixed_case_dates_export_as_gedcom_dates() {
        let mut d = TreeDocument::new();
        d.add_person(PersonData {
            birth: "Abt 1920".into(),
            death: "15 Feb 1944".into(),
            ..PersonData::named("A")
        })
        .unwrap();
        for version in [GedcomVersion::V551, GedcomVersion::V70] {
            let export = export_gedcom_report(&d, version);
            assert!(
                export
                    .text
                    .contains("2 DATE ABT 1920\n3 _FULLDATE Abt 1920\n"),
                "{}",
                export.text
            );
            assert!(export
                .text
                .contains("2 DATE 15 FEB 1944\n3 _FULLDATE 15 Feb 1944\n"));
            assert_eq!(export.lossy, Vec::<String>::new(), "case-only: not lossy");
            let back = import(&export.text).document;
            let p = back.people().next().unwrap();
            assert_eq!(
                (p.data.birth.as_str(), p.data.death.as_str()),
                ("Abt 1920", "15 Feb 1944")
            );
        }
    }

    #[test]
    fn invalid_or_malformed_mixed_case_dates_export_as_phrases() {
        let mut d = TreeDocument::new();
        d.add_person(PersonData {
            birth: "30 Feb 1944".into(),
            death: "Feb 1944 15".into(),
            ..PersonData::named("A")
        })
        .unwrap();
        let v551 = export_gedcom_report(&d, GedcomVersion::V551).text;
        assert!(v551.contains("2 DATE (30 Feb 1944)\n"), "{v551}");
        assert!(v551.contains("2 DATE (Feb 1944 15)\n"), "{v551}");
        let v70 = export_gedcom_report(&d, GedcomVersion::V70).text;
        assert!(v70.contains("2 DATE\n3 PHRASE 30 Feb 1944\n"), "{v70}");
        assert!(v70.contains("2 DATE\n3 PHRASE Feb 1944 15\n"), "{v70}");
        for text in [&v551, &v70] {
            assert!(!text.contains("30 FEB 1944"), "{text}");
            assert!(!text.contains("FEB 1944 15"), "{text}");
            let back = import(text).document;
            let p = back.people().next().unwrap();
            assert_eq!(
                (p.data.birth.as_str(), p.data.death.as_str()),
                ("30 Feb 1944", "Feb 1944 15"),
                "round-trips exactly"
            );
        }
    }

    /// People with places and couples with marriage details, including
    /// values that need the exact-value extension.
    fn with_places() -> TreeDocument {
        let mut d = TreeDocument::new();
        let a = d
            .add_person(PersonData {
                name: "Ada Lovelace".into(),
                birth: "10 DEC 1815".into(),
                birth_place: "London, England".into(),
                death: "27 NOV 1852".into(),
                death_place: "Marylebone,  London\n(home)".into(),
                ..PersonData::default()
            })
            .unwrap();
        let b = d.add_partner(a, PersonData::named("William King")).unwrap();
        d.set_marriage(
            a,
            b,
            MarriageData {
                date: "8 JUL 1835".into(),
                place: "St George's, Hanover Square".into(),
            },
        )
        .unwrap();
        // Place only, no date: the event is still written.
        let c = d
            .add_person(PersonData {
                name: "Placed".into(),
                death_place: "@sea \\ back\r\nslash".into(),
                ..PersonData::default()
            })
            .unwrap();
        let e = d.add_partner(c, PersonData::named("Spouse")).unwrap();
        d.set_marriage(
            c,
            e,
            MarriageData {
                date: "c. 1900".into(),
                place: String::new(),
            },
        )
        .unwrap();
        // Partners without details, and a place-only marriage.
        let f = d.add_partner(c, PersonData::named("Other")).unwrap();
        let g = d.add_partner(f, PersonData::named("Third")).unwrap();
        d.set_marriage(
            f,
            g,
            MarriageData {
                date: String::new(),
                place: " Gretna  Green ".into(),
            },
        )
        .unwrap();
        d
    }

    #[test]
    fn places_and_marriages_round_trip_551_and_70() {
        let d = with_places();
        for version in [GedcomVersion::V551, GedcomVersion::V70] {
            let export = export_gedcom_report(&d, version);
            let r = import(&export.text);
            assert_eq!(r.version, version);
            assert_eq!(r.warnings, vec![], "{version:?}");
            assert_eq!(r.document, d, "{version:?}");
            assert_eq!(
                export_gedcom_report(&r.document, version),
                export,
                "{version:?}: export is deterministic"
            );
            for line in export.text.lines() {
                assert!(line.len() <= 255, "{line}");
                assert!(!line.contains('\r'), "{line:?}");
            }
            let ged = &export.text;
            assert!(
                ged.contains("1 BIRT\n2 DATE 10 DEC 1815\n2 PLAC London, England\n"),
                "{ged}"
            );
            assert!(
                ged.contains("1 MARR\n2 DATE 8 JUL 1835\n2 PLAC St George's, Hanover Square\n"),
                "{ged}"
            );
            // Exact values that standard PLAC cannot carry.
            assert!(ged.contains(
                "2 PLAC Marylebone, London (home)\n3 _FULLPLACE Marylebone,  London\n4 CONT (home)\n"
            ));
            assert!(ged.contains("1 MARR\n2 PLAC Gretna Green\n3 _FULLPLACE  Gretna  Green \n"));
            assert!(ged.contains("3 _FULLPLACE @"));
            assert!(ged.contains("4 _ENC esc1\n"));
            let lossy = export.lossy.join("\n");
            assert!(lossy.contains("#1 death place"), "{lossy}");
            assert!(lossy.contains("#3 death place"), "{lossy}");
            assert!(lossy.contains("#5 and #6 marriage place"), "{lossy}");
            assert!(!lossy.contains("London, England"), "{lossy}");
            assert!(!lossy.contains("Hanover"), "{lossy}");
        }
        // Partners without details export no MARR; the date-only marriage
        // has no PLAC.
        let ged = export_gedcom(&d);
        assert_eq!(ged.matches("1 MARR\n").count(), 3);
        assert!(
            ged.contains("1 MARR\n2 DATE (c. 1900)\n1 CHIL")
                || ged.contains("1 MARR\n2 DATE (c. 1900)\n0 ")
        );
        assert!(
            ged.contains("1 DEAT\n2 PLAC @@sea"),
            "5.5.1 doubles @: {ged}"
        );
        let ged70 = export_gedcom_as(&d, GedcomVersion::V70);
        assert!(ged70.contains("1 MARR\n2 DATE\n3 PHRASE c. 1900\n"));
        assert!(
            ged70.contains("1 DEAT\n2 PLAC @@sea"),
            "7.0 doubles leading @"
        );
    }

    #[test]
    fn foreign_places_and_marriages_import() {
        for head in [HEAD551, HEAD70] {
            let ged = format!(
                "{head}0 @I1@ INDI\n1 NAME Jo /Bloggs/\n1 BIRT\n2 PLAC  Leeds, Yorkshire \n3 FORM City, County\n\
                 1 DEAT Y\n2 PLAC York\n2 PLAC Hull\n0 @I2@ INDI\n1 NAME Al /Smith/\n\
                 0 @F1@ FAM\n1 HUSB @I1@\n1 WIFE @I2@\n1 MARR\n2 DATE 1 MAY 1900\n2 PLAC Ripon\n3 MAP\n4 LATI N54.1\n\
                 2 TYPE civil\n1 MARR\n2 DATE 1901\n0 TRLR\n"
            );
            let r = import(&ged);
            let d = &r.document;
            let jo = d.person(PersonId(1)).unwrap();
            assert_eq!(jo.data.birth_place, "Leeds, Yorkshire", "trimmed");
            assert_eq!(jo.data.death_place, "York", "first PLAC kept");
            assert_eq!(jo.data.death, "");
            let m = d.marriage(PersonId(1), PersonId(2)).unwrap();
            assert_eq!(m.date, "1 MAY 1900");
            assert_eq!(m.place, "Ripon");
            // Body lines are numbered after the header.
            let o = head.lines().count();
            assert_eq!(
                r.warnings,
                vec![
                    GedcomWarning::ExtraValue {
                        line: o + 8,
                        path: "INDI.DEAT.PLAC".into()
                    },
                    GedcomWarning::ExtraValue {
                        line: o + 20,
                        path: "FAM.MARR".into()
                    },
                    GedcomWarning::UnsupportedTag {
                        path: "INDI.BIRT.PLAC.FORM".into(),
                        line: o + 5,
                        count: 1
                    },
                    GedcomWarning::UnsupportedTag {
                        path: "FAM.MARR.PLAC.MAP".into(),
                        line: o + 17,
                        count: 1
                    },
                    GedcomWarning::UnsupportedTag {
                        path: "FAM.MARR.TYPE".into(),
                        line: o + 19,
                        count: 1
                    },
                ],
                "{head}"
            );
        }
    }

    #[test]
    fn marriages_without_a_partnership_are_reported() {
        let ged = format!(
            "{HEAD551}0 @I1@ INDI\n1 NAME A\n0 @I2@ INDI\n1 NAME B\n\
             0 @F1@ FAM\n1 HUSB @I1@\n1 MARR\n2 DATE 1900\n2 PLAC Ely\n\
             0 @F2@ FAM\n1 HUSB @I1@\n1 WIFE @I2@\n1 _NOPARTNER Y\n1 MARR\n2 PLAC Bath\n\
             0 @F3@ FAM\n1 HUSB @I1@\n1 WIFE @I2@\n1 MARR Y\n\
             0 @F4@ FAM\n1 HUSB @I2@\n1 WIFE @I1@\n1 MARR\n2 _FULLDATE x\n0 TRLR\n"
        );
        let r = import(&ged);
        // F3 links the partners (an empty MARR is fine); F4's MARR has no
        // date or place Lineage reads, so the details stay empty.
        assert_eq!(
            r.document.marriage(PersonId(1), PersonId(2)),
            Some(&MarriageData::default())
        );
        assert_eq!(
            r.warnings,
            vec![
                GedcomWarning::DiscardedValue {
                    line: 11,
                    path: "FAM.MARR".into(),
                    value: "1900, Ely".into()
                },
                GedcomWarning::DiscardedValue {
                    line: 18,
                    path: "FAM.MARR".into(),
                    value: "Bath".into()
                },
                GedcomWarning::UnsupportedTag {
                    path: "FAM.MARR._FULLDATE".into(),
                    line: 28,
                    count: 1
                },
            ]
        );
        for w in &r.warnings {
            assert!(!w.to_string().is_empty());
        }

        // Two families of one couple: the first details win.
        let ged = format!(
            "{HEAD70}0 @I1@ INDI\n0 @I2@ INDI\n\
             0 @F1@ FAM\n1 HUSB @I1@\n1 WIFE @I2@\n1 MARR\n2 DATE 1900\n\
             0 @F2@ FAM\n1 HUSB @I2@\n1 WIFE @I1@\n1 MARR\n2 DATE 1910\n0 TRLR\n"
        );
        let r = import(&ged);
        assert_eq!(
            r.document.marriage(PersonId(2), PersonId(1)).unwrap().date,
            "1900"
        );
        assert_eq!(
            r.warnings,
            vec![GedcomWarning::ExtraValue {
                line: 14,
                path: "FAM.MARR".into()
            }]
        );
    }

    #[test]
    fn whitespace_only_places_are_left_out_and_reported() {
        let mut d = TreeDocument::new();
        let a = d
            .add_person(PersonData {
                name: "A".into(),
                birth_place: "  ".into(),
                ..PersonData::default()
            })
            .unwrap();
        let b = d.add_partner(a, PersonData::named("B")).unwrap();
        d.set_marriage(
            a,
            b,
            MarriageData {
                date: "1900".into(),
                place: "\t".into(),
            },
        )
        .unwrap();
        let export = export_gedcom_report(&d, GedcomVersion::V551);
        assert!(!export.text.contains("BIRT"));
        assert!(export.text.contains("1 MARR\n2 DATE 1900\n0 "));
        let lossy = export.lossy.join("\n");
        assert!(
            lossy.contains("#1 birth place is only whitespace"),
            "{lossy}"
        );
        assert!(
            lossy.contains("#1 and #2 marriage place is only whitespace"),
            "{lossy}"
        );
    }

    #[test]
    fn gedcom_name_marks_the_parsed_surname() {
        let g = |n: &str| crate::names::parse_name(n).gedcom_value();
        assert_eq!(g("Ada Lovelace"), "Ada /Lovelace/");
        assert_eq!(g("Cher"), "Cher");
        assert_eq!(g("  "), "");
        assert_eq!(g("AC/DC band"), "AC DC /band/");
        assert_eq!(g("Dr. Ann Lee III"), "Dr. Ann /Lee/ III");
        assert_eq!(g("Jan van der Berg"), "Jan /van der Berg/");
    }

    fn dynasty() -> TreeDocument {
        let mut d = TreeDocument::new();
        let king = d
            .add_person(PersonData {
                name: "Alfred".into(),
                title: "King of Wessex".into(),
                house: "House of Wessex".into(),
                is_ruler: true,
                ..PersonData::default()
            })
            .unwrap();
        d.add_child(
            king,
            PersonData {
                name: "Edward".into(),
                title: "the  Elder\nII".into(),
                house: "Wessex \\ @odd\r".into(),
                ..PersonData::default()
            },
        )
        .unwrap();
        d.add_person(PersonData::named("Commoner")).unwrap();
        d
    }

    #[test]
    fn titles_houses_and_rulers_round_trip_551_and_70() {
        let d = dynasty();
        for version in [GedcomVersion::V551, GedcomVersion::V70] {
            let export = export_gedcom_report(&d, version);
            let ged = &export.text;
            assert!(
                ged.contains("1 TITL King of Wessex\n1 _HOUSE House of Wessex\n1 _RULER Y\n"),
                "{ged}"
            );
            assert!(
                ged.contains("1 TITL the Elder II\n2 _FULLTITLE the  Elder\n"),
                "{ged}"
            );
            assert_eq!(ged.matches("_RULER").count(), 1);
            assert!(export.lossy.iter().any(|l| l.contains("title")));
            let r = import(ged);
            assert_eq!(r.warnings, vec![], "{version:?}");
            assert_eq!(r.document, d, "{version:?}");
            assert_eq!(export_gedcom_report(&r.document, version), export);
        }
    }

    #[test]
    fn people_without_dynasty_fields_export_no_new_tags() {
        let d = sample();
        let ged = export_gedcom(&d);
        for tag in ["TITL", "_HOUSE", "_RULER", "_FULLTITLE"] {
            assert!(!ged.contains(tag), "{tag}");
        }
    }

    #[test]
    fn foreign_titles_and_ruler_values_import() {
        let ged = format!(
            "{HEAD551}0 @I1@ INDI\n1 NAME Henry /Tudor/\n1 TITL King of England\n2 DATE 1485\n\
             1 TITL Lord of Ireland\n1 _RULER\n0 @I2@ INDI\n1 NAME Bess\n1 _RULER N\n\
             1 _HOUSE Tudor\n0 @I3@ INDI\n1 _RULER maybe\n0 TRLR\n"
        );
        let r = import(&ged);
        let p1 = r.document.person(PersonId(1)).unwrap();
        assert_eq!(p1.data.title, "King of England");
        assert!(p1.data.is_ruler);
        let p2 = r.document.person(PersonId(2)).unwrap();
        assert!(!p2.data.is_ruler);
        assert_eq!(p2.data.house, "Tudor");
        assert!(!r.document.person(PersonId(3)).unwrap().data.is_ruler);
        assert!(r.warnings.contains(&GedcomWarning::ExtraValue {
            line: 9,
            path: "INDI.TITL".into()
        }));
        assert!(r.warnings.contains(&GedcomWarning::DiscardedValue {
            line: 16,
            path: "INDI._RULER".into(),
            value: "MAYBE".into()
        }));
        assert!(r.warnings.iter().any(
            |w| matches!(w, GedcomWarning::UnsupportedTag { path, .. } if path == "INDI.TITL.DATE")
        ));
    }

    #[test]
    fn whitespace_only_titles_round_trip_551_and_70() {
        let mut d = TreeDocument::new();
        let a = d
            .add_person(PersonData {
                name: "Blank".into(),
                title: "  ".into(),
                ..PersonData::default()
            })
            .unwrap();
        d.add_person(PersonData {
            name: "Tabbed".into(),
            title: "\t\n ".into(),
            ..PersonData::default()
        })
        .unwrap();
        for version in [GedcomVersion::V551, GedcomVersion::V70] {
            let export = export_gedcom_report(&d, version);
            let ged = &export.text;
            assert!(
                ged.contains("1 TITL\n2 _FULLTITLE   \n"),
                "{version:?}: {ged}"
            );
            assert!(export.lossy.iter().any(|l| l.contains(&a.to_string())));
            let r = import(ged);
            assert_eq!(r.warnings, vec![], "{version:?}");
            assert_eq!(r.document, d, "{version:?}");
            assert_eq!(export_gedcom_report(&r.document, version), export);
        }
    }
}
