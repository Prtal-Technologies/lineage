//! Declarative data packs: installable bundles of reference data.
//!
//! A **data pack** is a folder holding a `manifest.json` ([`PackManifest`])
//! and the data files it declares — gazetteers, historical place lists,
//! calendars, themes, heraldry artwork, name dictionaries, translations or
//! reference datasets ([`PackCategory`]). Packs are *declarative only*:
//! they never contain or run code.
//!
//! # Trust boundary
//!
//! Everything in a pack is untrusted input, so it is checked before any of
//! it is copied into Lineage's storage and again whenever it is read:
//!
//! * **Manifest validation** ([`PackManifest::from_json`]): strict schema
//!   (unknown fields are refused), ids, SemVer versions, required
//!   attribution and license, bounded string, dependency and file counts.
//! * **Compatibility** ([`PackManifest::check_compatibility`]): the pack
//!   format version must be one this build reads ([`PACK_FORMAT_VERSION`])
//!   and `min_app_version` must not be newer than the running app.
//! * **Paths** ([`validate_pack_path`]): relative, `/`-separated, plain
//!   ASCII components only — no `..`, `.`, absolute paths, drive letters,
//!   backslashes, hidden files or case-insensitive duplicates. Only data
//!   file types are allowed ([`ALLOWED_EXTENSIONS`]); executable and script
//!   extensions are refused outright, and so are SVG / XML documents
//!   ([`ACTIVE_DOCUMENT_EXTENSIONS`]), which can carry scripts in forms no
//!   substring filter catches.
//! * **Content** ([`check_content`]): binaries (ELF, PE, Mach-O, WebAssembly,
//!   archives), shebang scripts, non-UTF-8 text and markup documents
//!   renamed to a text extension are refused; images must carry their
//!   format's magic.
//! * **Tree walk** ([`verify_dir`]): symlinks and special files anywhere in
//!   the folder are refused, as are undeclared files (except OS litter such
//!   as `.DS_Store`, which is ignored and never copied).
//! * **Integrity**: every declared file's size and SHA-256 ([`Sha256`]) must
//!   match the manifest.
//! * **Resource limits** ([`PackLimits`]): bounded manifest size, file
//!   count, per-file size, total size and path length / depth. Sizes are
//!   checked from metadata before a file is read, and reads are capped.
//!
//! # Storage
//!
//! A [`PackStore`] is one local folder; each installed pack lives in
//! `<root>/<id>/`. Installing (or updating) reads the source once, copying
//! the verified bytes into a hidden staging folder; the staged copy is
//! verified again and alone decides the target id before it is swapped into
//! place; the previous version is kept until the swap succeeded and is
//! restored if it fails (or by [`PackStore::recover`] after a crash).
//!
//! A [`PackManager`] adds the user's enabled set on top of a store and
//! resolves it deterministically against dependencies and conflicts.
//!
//! # No network
//!
//! This module never opens a network connection. Packs are installed only
//! from local folders the user picks; any future remote catalogue must ask
//! the user explicitly before fetching anything.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Version of the manifest format this build reads and writes. Packs
/// declaring a newer `pack_format_version` are refused as incompatible.
pub const PACK_FORMAT_VERSION: u32 = 1;

/// Name of the manifest at the root of every pack.
pub const MANIFEST_FILE: &str = "manifest.json";

/// File extensions a pack may contain (lower case). Everything else is
/// refused, so a pack can only ever carry data.
pub const ALLOWED_EXTENSIONS: &[&str] = &[
    "json", "geojson", "csv", "tsv", "txt", "md", "ftl", "po", "png", "jpg", "jpeg", "webp",
];

/// Document formats that can carry active content (scripts, event
/// handlers, `javascript:` links, embedded HTML — including in
/// namespace-prefixed or entity-encoded forms). They are refused outright
/// until Lineage has a dedicated sanitizer; substring filtering is not a
/// safe substitute.
pub const ACTIVE_DOCUMENT_EXTENSIONS: &[&str] = &["svg", "svgz", "xml", "xhtml", "xsl", "xslt"];

/// Extensions of executables, scripts, libraries and archives. They are
/// never allowed; listed separately to give a precise error.
pub const EXECUTABLE_EXTENSIONS: &[&str] = &[
    "exe",
    "dll",
    "so",
    "dylib",
    "bin",
    "com",
    "bat",
    "cmd",
    "ps1",
    "psm1",
    "vbs",
    "vbe",
    "js",
    "mjs",
    "cjs",
    "jse",
    "wsf",
    "wsh",
    "msi",
    "msp",
    "scr",
    "cpl",
    "jar",
    "class",
    "py",
    "pyc",
    "pyo",
    "rb",
    "pl",
    "php",
    "sh",
    "bash",
    "zsh",
    "fish",
    "csh",
    "ksh",
    "command",
    "app",
    "apk",
    "deb",
    "rpm",
    "pkg",
    "dmg",
    "lua",
    "wasm",
    "html",
    "htm",
    "xhtml",
    "hta",
    "lnk",
    "reg",
    "scpt",
    "applescript",
    "action",
    "workflow",
    "elf",
    "o",
    "a",
    "lib",
    "node",
    "zip",
    "tar",
    "gz",
    "tgz",
    "bz2",
    "xz",
    "7z",
    "rar",
];

/// Files operating systems drop into folders on their own. They are
/// ignored in a source folder (and never copied).
const OS_LITTER: &[&str] = &[".DS_Store", "Thumbs.db", "desktop.ini"];

/// Prefix of the hidden working folders inside a store.
const STAGING_PREFIX: &str = ".staging-";
const PREVIOUS_PREFIX: &str = ".previous-";
const REMOVING_PREFIX: &str = ".removing-";

// ---------------------------------------------------------------------------
// SHA-256
// ---------------------------------------------------------------------------

/// A small, dependency-free SHA-256 (FIPS 180-4).
#[derive(Clone)]
pub struct Sha256 {
    state: [u32; 8],
    block: [u8; 64],
    block_len: usize,
    total_len: u64,
}

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            block: [0; 64],
            block_len: 0,
            total_len: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.block_len > 0 {
            let take = (64 - self.block_len).min(data.len());
            self.block[self.block_len..self.block_len + take].copy_from_slice(&data[..take]);
            self.block_len += take;
            data = &data[take..];
            if self.block_len < 64 {
                return;
            }
            let block = self.block;
            self.compress(&block);
            self.block_len = 0;
        }
        let mut chunks = data.chunks_exact(64);
        for chunk in &mut chunks {
            let block: [u8; 64] = chunk.try_into().expect("64-byte chunk");
            self.compress(&block);
        }
        let rest = chunks.remainder();
        self.block[..rest.len()].copy_from_slice(rest);
        self.block_len = rest.len();
    }

    pub fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len.wrapping_mul(8);
        let mut pad = [0u8; 72];
        pad[0] = 0x80;
        let pad_len = if self.block_len < 56 {
            56 - self.block_len
        } else {
            120 - self.block_len
        };
        // `update` would count the padding into the length; save it first.
        let total = self.total_len;
        self.update(&pad[..pad_len]);
        self.update(&bit_len.to_be_bytes());
        self.total_len = total;
        debug_assert_eq!(self.block_len, 0);
        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, word) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes(word.try_into().expect("4 bytes"));
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (s, v) in self.state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *s = s.wrapping_add(v);
        }
    }
}

/// Lower-case hex SHA-256 of `data`.
pub fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------------------
// Categories and versions
// ---------------------------------------------------------------------------

/// What kind of data a pack provides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PackCategory {
    Gazetteer,
    HistoricalPlaces,
    CustomCalendars,
    Themes,
    HeraldryAssets,
    NameDictionaries,
    Localization,
    HistoricalReferenceDatasets,
}

impl PackCategory {
    pub const ALL: [PackCategory; 8] = [
        PackCategory::Gazetteer,
        PackCategory::HistoricalPlaces,
        PackCategory::CustomCalendars,
        PackCategory::Themes,
        PackCategory::HeraldryAssets,
        PackCategory::NameDictionaries,
        PackCategory::Localization,
        PackCategory::HistoricalReferenceDatasets,
    ];

    /// The value used in `manifest.json`.
    pub fn id(self) -> &'static str {
        match self {
            PackCategory::Gazetteer => "gazetteer",
            PackCategory::HistoricalPlaces => "historical-places",
            PackCategory::CustomCalendars => "custom-calendars",
            PackCategory::Themes => "themes",
            PackCategory::HeraldryAssets => "heraldry-assets",
            PackCategory::NameDictionaries => "name-dictionaries",
            PackCategory::Localization => "localization",
            PackCategory::HistoricalReferenceDatasets => "historical-reference-datasets",
        }
    }

    /// Human-readable name.
    pub fn label(self) -> &'static str {
        match self {
            PackCategory::Gazetteer => "Gazetteer",
            PackCategory::HistoricalPlaces => "Historical Places",
            PackCategory::CustomCalendars => "Custom Calendars",
            PackCategory::Themes => "Themes",
            PackCategory::HeraldryAssets => "Heraldry Assets",
            PackCategory::NameDictionaries => "Name Dictionaries",
            PackCategory::Localization => "Localization",
            PackCategory::HistoricalReferenceDatasets => "Historical Reference Datasets",
        }
    }
}

impl fmt::Display for PackCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// A Semantic Versioning 2.0 version (`MAJOR.MINOR.PATCH[-PRE][+BUILD]`).
/// Build metadata is accepted and ignored when comparing.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PackVersion {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    /// Dot-separated pre-release identifiers (empty for a release).
    pub pre: Vec<String>,
}

impl PackVersion {
    /// Parses a SemVer string; `None` if it is not one.
    pub fn parse(s: &str) -> Option<Self> {
        if s.is_empty() || s.len() > 64 {
            return None;
        }
        let ident_ok =
            |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
        let (core_pre, build) = match s.split_once('+') {
            Some((c, b)) => (c, Some(b)),
            None => (s, None),
        };
        if build.is_some_and(|b| !b.split('.').all(ident_ok)) {
            return None;
        }
        let (core, pre) = match core_pre.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (core_pre, None),
        };
        let nums: Vec<&str> = core.split('.').collect();
        if nums.len() != 3 {
            return None;
        }
        let num = |p: &str| -> Option<u64> {
            if p.is_empty()
                || !p.bytes().all(|b| b.is_ascii_digit())
                || (p.len() > 1 && p.starts_with('0'))
            {
                return None;
            }
            p.parse().ok()
        };
        let pre: Vec<String> = match pre {
            None => Vec::new(),
            Some(p) => {
                let ids: Vec<&str> = p.split('.').collect();
                if !ids.iter().all(|i| ident_ok(i)) {
                    return None;
                }
                ids.into_iter().map(str::to_owned).collect()
            }
        };
        Some(Self {
            major: num(nums[0])?,
            minor: num(nums[1])?,
            patch: num(nums[2])?,
            pre,
        })
    }
}

impl fmt::Display for PackVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre.is_empty() {
            write!(f, "-{}", self.pre.join("."))?;
        }
        Ok(())
    }
}

impl PartialOrd for PackVersion {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for PackVersion {
    /// SemVer precedence: a pre-release sorts before its release; numeric
    /// identifiers compare numerically and before alphanumeric ones.
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => {
                    for (a, b) in self.pre.iter().zip(&other.pre) {
                        let ord = match (a.parse::<u64>(), b.parse::<u64>()) {
                            (Ok(x), Ok(y)) => x.cmp(&y),
                            (Ok(_), Err(_)) => Ordering::Less,
                            (Err(_), Ok(_)) => Ordering::Greater,
                            (Err(_), Err(_)) => a.cmp(b),
                        };
                        if ord != Ordering::Equal {
                            return ord;
                        }
                    }
                    self.pre.len().cmp(&other.pre.len())
                }
            })
    }
}

// ---------------------------------------------------------------------------
// Manifest
// ---------------------------------------------------------------------------

/// Another pack this one needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackDependency {
    pub id: String,
    /// Lowest acceptable version (SemVer), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_version: Option<String>,
}

/// One data file a pack declares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackFile {
    /// Relative `/`-separated path inside the pack (see [`validate_pack_path`]).
    pub path: String,
    /// Lower-case hex SHA-256 of the file's bytes.
    pub sha256: String,
    /// Size in bytes.
    pub size: u64,
}

/// The `manifest.json` of a data pack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackManifest {
    /// Manifest format version ([`PACK_FORMAT_VERSION`]).
    pub pack_format_version: u32,
    /// Stable id and storage folder name: `[a-z0-9][a-z0-9._-]*`, ≤ 64 bytes.
    pub id: String,
    pub name: String,
    /// The pack's own SemVer version.
    pub version: String,
    pub category: PackCategory,
    #[serde(default)]
    pub description: String,
    /// Who made the pack.
    pub author: String,
    /// License of the data (an SPDX id such as `CC-BY-4.0` or free text).
    pub license: String,
    /// Credit for upstream sources, shown wherever the data is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribution: Option<String>,
    /// Oldest Lineage version (SemVer) the pack works with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_app_version: Option<String>,
    #[serde(default)]
    pub dependencies: Vec<PackDependency>,
    /// Ids of packs that must not be enabled together with this one.
    #[serde(default)]
    pub conflicts: Vec<String>,
    pub files: Vec<PackFile>,
}

/// Resource bounds applied to every pack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PackLimits {
    pub max_manifest_bytes: u64,
    pub max_files: usize,
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
    pub max_path_len: usize,
    pub max_path_depth: usize,
    /// Bound on dependencies and on conflicts (each).
    pub max_relations: usize,
}

impl Default for PackLimits {
    fn default() -> Self {
        Self {
            max_manifest_bytes: 256 * 1024,
            max_files: 512,
            max_file_bytes: 32 * 1024 * 1024,
            max_total_bytes: 128 * 1024 * 1024,
            max_path_len: 200,
            max_path_depth: 8,
            max_relations: 32,
        }
    }
}

/// Why a pack was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PackError {
    #[error("{path}: {message}")]
    Io { path: String, message: String },
    #[error("no {MANIFEST_FILE} in the pack folder")]
    ManifestMissing,
    #[error("{MANIFEST_FILE} is {size} bytes; the limit is {limit}")]
    ManifestTooLarge { size: u64, limit: u64 },
    #[error("{MANIFEST_FILE} is not valid: {0}")]
    ManifestParse(String),
    #[error("invalid pack id “{0}”")]
    InvalidId(String),
    #[error("invalid {field}: {reason}")]
    InvalidField { field: &'static str, reason: String },
    #[error("{field} “{value}” is not a SemVer version (e.g. 1.0.0)")]
    InvalidVersion { field: &'static str, value: String },
    #[error("pack format {found} is not supported (this version reads up to {supported})")]
    UnsupportedFormat { found: u32, supported: u32 },
    #[error("needs Lineage {required} or newer (this is {current})")]
    AppTooOld { required: String, current: String },
    #[error("invalid file path “{path}”: {reason}")]
    InvalidPath { path: String, reason: String },
    #[error("file “{0}” is listed twice (paths are compared ignoring case)")]
    DuplicatePath(String),
    #[error("“{path}” looks executable ({reason}); packs may only contain data")]
    ExecutableFile { path: String, reason: String },
    #[error("“{path}” is not valid {kind} data")]
    InvalidContent { path: String, kind: &'static str },
    #[error("the pack has {count} files; the limit is {limit}")]
    TooManyFiles { count: usize, limit: usize },
    #[error("“{path}” is {size} bytes; the limit is {limit}")]
    FileTooLarge { path: String, size: u64, limit: u64 },
    #[error("the pack is {size} bytes; the limit is {limit}")]
    PackTooLarge { size: u64, limit: u64 },
    #[error("“{path}” is {actual} bytes but the manifest says {declared}")]
    SizeMismatch {
        path: String,
        declared: u64,
        actual: u64,
    },
    #[error("“{path}” failed its integrity check (SHA-256 mismatch)")]
    ChecksumMismatch {
        path: String,
        expected: String,
        actual: String,
    },
    #[error("declared file “{0}” is missing")]
    MissingFile(String),
    #[error("“{0}” is in the pack folder but not declared in {MANIFEST_FILE}")]
    UndeclaredFile(String),
    #[error("“{0}” is a symbolic link; packs may not contain links")]
    Symlink(String),
    #[error("“{0}” is not a regular file or folder")]
    SpecialFile(String),
    #[error("the folder is named “{folder}” but holds pack “{id}”")]
    IdMismatch { folder: String, id: String },
    #[error("pack “{0}” is not installed")]
    NotInstalled(String),
    #[error("pack “{0}” is damaged or incompatible and can not be enabled")]
    Unusable(String),
    #[error("pack “{id}” needs “{dependency}”{}, which is not available", requirement.as_ref().map(|v| format!(" {v} or newer")).unwrap_or_default())]
    MissingDependency {
        id: String,
        dependency: String,
        requirement: Option<String>,
    },
    #[error("pack “{id}” conflicts with “{other}”")]
    Conflict { id: String, other: String },
    #[error("pack “{0}” depends on itself through its dependencies")]
    DependencyCycle(String),
}

impl PackError {
    fn io(path: &Path, e: &io::Error) -> Self {
        PackError::Io {
            path: path.display().to_string(),
            message: e.to_string(),
        }
    }
}

/// Whether `id` is a valid pack id: `[a-z0-9][a-z0-9._-]*`, at most 64
/// bytes. The first character excludes `.`/`..` and hidden folder names.
pub fn valid_pack_id(id: &str) -> bool {
    let b = id.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter()
            .all(|&c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"-_.".contains(&c))
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn extension(path: &str) -> Option<String> {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .filter(|e| !e.is_empty())
}

/// Checks one declared file path: relative, `/`-separated components of
/// `[A-Za-z0-9._-]` that do not start with `.`, no `..`, no absolute path or
/// drive letter, bounded length and depth, not the manifest itself, and a
/// data file extension from [`ALLOWED_EXTENSIONS`].
pub fn validate_pack_path(path: &str, limits: &PackLimits) -> Result<(), PackError> {
    let bad = |reason: &str| PackError::InvalidPath {
        path: path.to_owned(),
        reason: reason.to_owned(),
    };
    if path.is_empty() {
        return Err(bad("empty"));
    }
    if path.len() > limits.max_path_len {
        return Err(bad("too long"));
    }
    if path.starts_with('/') || path.contains('\\') || path.contains(':') {
        return Err(bad("must be a relative path using “/”"));
    }
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() > limits.max_path_depth {
        return Err(bad("nested too deeply"));
    }
    for part in &parts {
        if part.is_empty() {
            return Err(bad("empty path component"));
        }
        if *part == "." || *part == ".." {
            return Err(bad("“.” and “..” are not allowed"));
        }
        if part.starts_with('.') {
            return Err(bad("hidden files are not allowed"));
        }
        if !part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        {
            return Err(bad("only letters, digits, “-”, “_” and “.” are allowed"));
        }
    }
    if path.eq_ignore_ascii_case(MANIFEST_FILE) {
        return Err(bad("the manifest can not be declared as a data file"));
    }
    let Some(ext) = extension(path) else {
        return Err(bad("needs a file extension"));
    };
    if ACTIVE_DOCUMENT_EXTENSIONS.contains(&ext.as_str()) {
        return Err(PackError::ExecutableFile {
            path: path.to_owned(),
            reason: format!(
                ".{ext} files can contain scripts and are not accepted until Lineage has a \
                 sanitizer for them"
            ),
        });
    }
    if EXECUTABLE_EXTENSIONS.contains(&ext.as_str()) {
        return Err(PackError::ExecutableFile {
            path: path.to_owned(),
            reason: format!(".{ext} files are not allowed"),
        });
    }
    if !ALLOWED_EXTENSIONS.contains(&ext.as_str()) {
        return Err(bad(&format!(".{ext} is not an allowed data file type")));
    }
    Ok(())
}

/// Checks a file's bytes against its declared type: no executable or
/// archive formats or scripts, UTF-8 text for text types without SVG /
/// HTML / XML markup documents hidden inside, and real image signatures for
/// images.
pub fn check_content(path: &str, bytes: &[u8]) -> Result<(), PackError> {
    const MAGICS: &[(&[u8], &str)] = &[
        (b"\x7fELF", "ELF executable"),
        (b"MZ", "Windows executable"),
        (b"\xfe\xed\xfa\xce", "Mach-O executable"),
        (b"\xfe\xed\xfa\xcf", "Mach-O executable"),
        (b"\xce\xfa\xed\xfe", "Mach-O executable"),
        (b"\xcf\xfa\xed\xfe", "Mach-O executable"),
        (b"\xca\xfe\xba\xbe", "Mach-O universal binary or Java class"),
        (b"\0asm", "WebAssembly module"),
        (b"#!", "script"),
        (b"PK\x03\x04", "archive"),
        (b"\x1f\x8b", "compressed archive"),
    ];
    for (magic, what) in MAGICS {
        if bytes.starts_with(magic) {
            return Err(PackError::ExecutableFile {
                path: path.to_owned(),
                reason: (*what).to_owned(),
            });
        }
    }
    let ext = extension(path).unwrap_or_default();
    let invalid = |kind| PackError::InvalidContent {
        path: path.to_owned(),
        kind,
    };
    match ext.as_str() {
        "png" => {
            if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                return Err(invalid("PNG"));
            }
        }
        "jpg" | "jpeg" => {
            if !bytes.starts_with(b"\xff\xd8\xff") {
                return Err(invalid("JPEG"));
            }
        }
        "webp" => {
            if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
                return Err(invalid("WebP"));
            }
        }
        _ => {
            let text = std::str::from_utf8(bytes).map_err(|_| invalid("UTF-8 text"))?;
            if text.contains('\0') {
                return Err(invalid("UTF-8 text"));
            }
            if matches!(ext.as_str(), "json" | "geojson") && !text.trim().is_empty() {
                serde_json::from_str::<serde_json::Value>(text).map_err(|_| invalid("JSON"))?;
            }
            if let Some(kind) = markup_document(text) {
                return Err(PackError::ExecutableFile {
                    path: path.to_owned(),
                    reason: format!("{kind} document under a text file name"),
                });
            }
        }
    }
    Ok(())
}

/// The kind of markup document `text` is, if it is one. Such files could
/// be active content (SVG / HTML / XML) renamed to a text extension.
///
/// After a byte-order mark, leading whitespace and XML comments
/// (`<!-- … -->`) are skipped, any of the following counts as markup:
/// an unterminated comment, a processing instruction or XML declaration
/// (`<?…`), a declaration such as `<!DOCTYPE` or `<![CDATA[` (`<!…`), or an
/// element tag (`<name`, including namespace-prefixed `<s:svg`). Text that
/// merely contains markup later on (`Lion <rampant>`) is not affected.
fn markup_document(text: &str) -> Option<&'static str> {
    let mut rest = text.trim_start_matches('\u{feff}');
    loop {
        rest = rest.trim_start();
        if let Some(after) = rest.strip_prefix("<!--") {
            match after.find("-->") {
                Some(end) => rest = &after[end + 3..],
                None => return Some("an unterminated XML comment"),
            }
            continue;
        }
        break;
    }
    let mut chars = rest.chars();
    if chars.next() != Some('<') {
        return None;
    }
    match chars.next() {
        Some('?') => Some("an XML declaration or processing instruction"),
        Some('!') => Some("an XML / HTML declaration"),
        Some(c) if c.is_alphabetic() || c == '_' || c == ':' => {
            let name: String = rest[1..]
                .chars()
                .take_while(|c| !c.is_whitespace() && !matches!(c, '>' | '/'))
                .take(64)
                .collect::<String>()
                .to_lowercase();
            let local = name.rsplit(':').next().unwrap_or(&name);
            Some(match local {
                "svg" => "an SVG",
                "html" | "xhtml" | "body" | "head" => "an HTML",
                "script" => "a script",
                _ => "a markup (XML / HTML)",
            })
        }
        _ => None,
    }
}

fn check_relation_id(field: &'static str, id: &str, own: &str) -> Result<(), PackError> {
    if !valid_pack_id(id) {
        return Err(PackError::InvalidField {
            field,
            reason: format!("“{id}” is not a valid pack id"),
        });
    }
    if id == own {
        return Err(PackError::InvalidField {
            field,
            reason: "a pack can not name itself".to_owned(),
        });
    }
    Ok(())
}

fn check_text(
    field: &'static str,
    value: &str,
    max: usize,
    required: bool,
) -> Result<(), PackError> {
    let reason = if required && value.trim().is_empty() {
        Some("is required".to_owned())
    } else if value.chars().count() > max {
        Some(format!("is longer than {max} characters"))
    } else if value.chars().any(|c| c.is_control() && c != '\n') {
        Some("contains control characters".to_owned())
    } else {
        None
    };
    match reason {
        Some(reason) => Err(PackError::InvalidField { field, reason }),
        None => Ok(()),
    }
}

impl PackManifest {
    /// Parses and validates a manifest. The format version is read first,
    /// so a pack for a newer format reports [`PackError::UnsupportedFormat`]
    /// rather than a schema error.
    pub fn from_json(bytes: &[u8], limits: &PackLimits) -> Result<Self, PackError> {
        if bytes.len() as u64 > limits.max_manifest_bytes {
            return Err(PackError::ManifestTooLarge {
                size: bytes.len() as u64,
                limit: limits.max_manifest_bytes,
            });
        }
        let value: serde_json::Value =
            serde_json::from_slice(bytes).map_err(|e| PackError::ManifestParse(e.to_string()))?;
        let format = value
            .get("pack_format_version")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| {
                PackError::ManifestParse("missing or invalid “pack_format_version”".to_owned())
            })?;
        let format = u32::try_from(format).unwrap_or(u32::MAX);
        if format == 0 || format > PACK_FORMAT_VERSION {
            return Err(PackError::UnsupportedFormat {
                found: format,
                supported: PACK_FORMAT_VERSION,
            });
        }
        let manifest: PackManifest =
            serde_json::from_value(value).map_err(|e| PackError::ManifestParse(e.to_string()))?;
        manifest.validate(limits)?;
        Ok(manifest)
    }

    /// Serializes the manifest as pretty JSON (the inverse of
    /// [`PackManifest::from_json`]).
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("manifest serializes")
    }

    /// The parsed [`PackManifest::version`]. Valid after validation.
    pub fn parsed_version(&self) -> Option<PackVersion> {
        PackVersion::parse(&self.version)
    }

    /// Sum of the declared file sizes.
    pub fn total_size(&self) -> u64 {
        self.files
            .iter()
            .map(|f| f.size)
            .fold(0, u64::saturating_add)
    }

    /// Checks every field against the schema rules and `limits`.
    pub fn validate(&self, limits: &PackLimits) -> Result<(), PackError> {
        if self.pack_format_version == 0 || self.pack_format_version > PACK_FORMAT_VERSION {
            return Err(PackError::UnsupportedFormat {
                found: self.pack_format_version,
                supported: PACK_FORMAT_VERSION,
            });
        }
        if !valid_pack_id(&self.id) {
            return Err(PackError::InvalidId(self.id.clone()));
        }
        check_text("name", &self.name, 120, true)?;
        check_text("description", &self.description, 2000, false)?;
        check_text("author", &self.author, 200, true)?;
        check_text("license", &self.license, 200, true)?;
        if let Some(a) = &self.attribution {
            check_text("attribution", a, 2000, false)?;
        }
        if PackVersion::parse(&self.version).is_none() {
            return Err(PackError::InvalidVersion {
                field: "version",
                value: self.version.clone(),
            });
        }
        if let Some(v) = &self.min_app_version {
            if PackVersion::parse(v).is_none() {
                return Err(PackError::InvalidVersion {
                    field: "min_app_version",
                    value: v.clone(),
                });
            }
        }
        for (field, len) in [
            ("dependencies", self.dependencies.len()),
            ("conflicts", self.conflicts.len()),
        ] {
            if len > limits.max_relations {
                return Err(PackError::InvalidField {
                    field,
                    reason: format!("more than {} entries", limits.max_relations),
                });
            }
        }
        let mut deps = BTreeSet::new();
        for d in &self.dependencies {
            check_relation_id("dependencies", &d.id, &self.id)?;
            if !deps.insert(d.id.as_str()) {
                return Err(PackError::InvalidField {
                    field: "dependencies",
                    reason: format!("“{}” is listed twice", d.id),
                });
            }
            if let Some(v) = &d.min_version {
                if PackVersion::parse(v).is_none() {
                    return Err(PackError::InvalidVersion {
                        field: "dependencies.min_version",
                        value: v.clone(),
                    });
                }
            }
        }
        let mut conflicts = BTreeSet::new();
        for c in &self.conflicts {
            check_relation_id("conflicts", c, &self.id)?;
            if !conflicts.insert(c.as_str()) {
                return Err(PackError::InvalidField {
                    field: "conflicts",
                    reason: format!("“{c}” is listed twice"),
                });
            }
            if deps.contains(c.as_str()) {
                return Err(PackError::InvalidField {
                    field: "conflicts",
                    reason: format!("“{c}” is both a dependency and a conflict"),
                });
            }
        }
        if self.files.is_empty() {
            return Err(PackError::InvalidField {
                field: "files",
                reason: "a pack must declare at least one data file".to_owned(),
            });
        }
        if self.files.len() > limits.max_files {
            return Err(PackError::TooManyFiles {
                count: self.files.len(),
                limit: limits.max_files,
            });
        }
        let mut seen = BTreeSet::new();
        let mut dirs = BTreeSet::new();
        let mut total: u64 = 0;
        for f in &self.files {
            validate_pack_path(&f.path, limits)?;
            if !is_sha256_hex(&f.sha256) {
                return Err(PackError::InvalidField {
                    field: "files.sha256",
                    reason: format!("“{}” needs a 64-digit lower-case hex SHA-256", f.path),
                });
            }
            if f.size > limits.max_file_bytes {
                return Err(PackError::FileTooLarge {
                    path: f.path.clone(),
                    size: f.size,
                    limit: limits.max_file_bytes,
                });
            }
            total = total.saturating_add(f.size);
            let lower = f.path.to_ascii_lowercase();
            if !seen.insert(lower.clone()) {
                return Err(PackError::DuplicatePath(f.path.clone()));
            }
            let mut prefix = String::new();
            for part in lower
                .split('/')
                .collect::<Vec<_>>()
                .split_last()
                .map_or(&[][..], |(_, d)| d)
            {
                if !prefix.is_empty() {
                    prefix.push('/');
                }
                prefix.push_str(part);
                dirs.insert(prefix.clone());
            }
        }
        if let Some(clash) = seen.iter().find(|p| dirs.contains(*p)) {
            return Err(PackError::InvalidPath {
                path: clash.clone(),
                reason: "is both a file and a folder".to_owned(),
            });
        }
        if total > limits.max_total_bytes {
            return Err(PackError::PackTooLarge {
                size: total,
                limit: limits.max_total_bytes,
            });
        }
        Ok(())
    }

    /// Checks that this build can use the pack: a supported format version
    /// and `min_app_version` not newer than `app_version`.
    pub fn check_compatibility(&self, app_version: &str) -> Result<(), PackError> {
        if self.pack_format_version == 0 || self.pack_format_version > PACK_FORMAT_VERSION {
            return Err(PackError::UnsupportedFormat {
                found: self.pack_format_version,
                supported: PACK_FORMAT_VERSION,
            });
        }
        if let Some(min) = &self.min_app_version {
            let required = PackVersion::parse(min).ok_or_else(|| PackError::InvalidVersion {
                field: "min_app_version",
                value: min.clone(),
            })?;
            // An app version that is not SemVer (a custom build) is treated
            // as new enough rather than locking every pack out.
            if let Some(current) = PackVersion::parse(app_version) {
                if current < required {
                    return Err(PackError::AppTooOld {
                        required: min.clone(),
                        current: app_version.to_owned(),
                    });
                }
            }
        }
        Ok(())
    }

    fn file(&self, path: &str) -> Option<&PackFile> {
        self.files.iter().find(|f| f.path == path)
    }
}

// ---------------------------------------------------------------------------
// Verifying a pack folder
// ---------------------------------------------------------------------------

/// Reads at most `limit` bytes of a regular, non-symlink file.
fn read_bounded(path: &Path, limit: u64, shown: &str) -> Result<Vec<u8>, PackError> {
    let meta = fs::symlink_metadata(path).map_err(|e| PackError::io(path, &e))?;
    if meta.file_type().is_symlink() {
        return Err(PackError::Symlink(shown.to_owned()));
    }
    if !meta.is_file() {
        return Err(PackError::SpecialFile(shown.to_owned()));
    }
    if meta.len() > limit {
        return Err(PackError::FileTooLarge {
            path: shown.to_owned(),
            size: meta.len(),
            limit,
        });
    }
    let file = fs::File::open(path).map_err(|e| PackError::io(path, &e))?;
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| PackError::io(path, &e))?;
    if bytes.len() as u64 > limit {
        return Err(PackError::FileTooLarge {
            path: shown.to_owned(),
            size: bytes.len() as u64,
            limit,
        });
    }
    Ok(bytes)
}

/// Lists every file under `root` (relative `/` paths), refusing symlinks
/// and special files, and stopping once the tree is clearly too big.
fn walk(root: &Path, limits: &PackLimits) -> Result<BTreeSet<String>, PackError> {
    let mut files = BTreeSet::new();
    let max_entries = limits.max_files.saturating_mul(4).saturating_add(64);
    let mut entries = 0usize;
    let mut stack: Vec<(PathBuf, String, usize)> = vec![(root.to_path_buf(), String::new(), 0)];
    while let Some((dir, rel, depth)) = stack.pop() {
        let read = fs::read_dir(&dir).map_err(|e| PackError::io(&dir, &e))?;
        for entry in read {
            let entry = entry.map_err(|e| PackError::io(&dir, &e))?;
            entries += 1;
            if entries > max_entries {
                return Err(PackError::TooManyFiles {
                    count: entries,
                    limit: limits.max_files,
                });
            }
            let name = entry.file_name();
            let name = name.to_string_lossy().into_owned();
            let shown = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            let ty = entry
                .file_type()
                .map_err(|e| PackError::io(&entry.path(), &e))?;
            if ty.is_symlink() {
                return Err(PackError::Symlink(shown));
            }
            if ty.is_dir() {
                if depth + 1 >= limits.max_path_depth {
                    return Err(PackError::InvalidPath {
                        path: shown,
                        reason: "nested too deeply".to_owned(),
                    });
                }
                stack.push((entry.path(), shown, depth + 1));
            } else if ty.is_file() {
                if OS_LITTER.contains(&name.as_str()) {
                    continue;
                }
                files.insert(shown);
            } else {
                return Err(PackError::SpecialFile(shown));
            }
        }
    }
    Ok(files)
}

/// A pack folder that passed every check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedPack {
    pub manifest: PackManifest,
    /// The exact manifest bytes that were verified.
    pub manifest_bytes: Vec<u8>,
}

/// Fully verifies the pack folder `dir`: manifest, paths, the folder tree
/// (no symlinks, special or undeclared files), resource limits, file
/// contents and SHA-256 checksums. `each_file` receives every verified
/// file's bytes (used to copy exactly what was checked).
fn verify_dir_with(
    dir: &Path,
    limits: &PackLimits,
    mut each_file: impl FnMut(&PackFile, &[u8]) -> Result<(), PackError>,
) -> Result<VerifiedPack, PackError> {
    let meta = fs::symlink_metadata(dir).map_err(|e| PackError::io(dir, &e))?;
    if meta.file_type().is_symlink() {
        return Err(PackError::Symlink(dir.display().to_string()));
    }
    if !meta.is_dir() {
        return Err(PackError::Io {
            path: dir.display().to_string(),
            message: "not a folder".to_owned(),
        });
    }
    let manifest_path = dir.join(MANIFEST_FILE);
    match fs::symlink_metadata(&manifest_path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(PackError::ManifestMissing),
        Err(e) => return Err(PackError::io(&manifest_path, &e)),
        Ok(m) if m.is_file() && m.len() > limits.max_manifest_bytes => {
            return Err(PackError::ManifestTooLarge {
                size: m.len(),
                limit: limits.max_manifest_bytes,
            })
        }
        Ok(_) => {}
    }
    let manifest_bytes = read_bounded(&manifest_path, limits.max_manifest_bytes, MANIFEST_FILE)?;
    let manifest = PackManifest::from_json(&manifest_bytes, limits)?;

    let found = walk(dir, limits)?;
    let declared: BTreeSet<&str> = manifest.files.iter().map(|f| f.path.as_str()).collect();
    if let Some(extra) = found
        .iter()
        .find(|p| p.as_str() != MANIFEST_FILE && !declared.contains(p.as_str()))
    {
        // Undeclared files are refused so an installed pack is always
        // exactly what its manifest says.
        return Err(PackError::UndeclaredFile(extra.clone()));
    }
    if let Some(missing) = manifest.files.iter().find(|f| !found.contains(&f.path)) {
        return Err(PackError::MissingFile(missing.path.clone()));
    }
    let mut total: u64 = 0;
    for f in &manifest.files {
        let path = f.path.split('/').fold(dir.to_path_buf(), |p, c| p.join(c));
        let size = fs::symlink_metadata(&path)
            .map_err(|e| PackError::io(&path, &e))?
            .len();
        if size != f.size {
            return Err(PackError::SizeMismatch {
                path: f.path.clone(),
                declared: f.size,
                actual: size,
            });
        }
        total = total.saturating_add(size);
        if total > limits.max_total_bytes {
            return Err(PackError::PackTooLarge {
                size: total,
                limit: limits.max_total_bytes,
            });
        }
        let bytes = read_bounded(&path, limits.max_file_bytes.min(f.size), &f.path)?;
        if bytes.len() as u64 != f.size {
            return Err(PackError::SizeMismatch {
                path: f.path.clone(),
                declared: f.size,
                actual: bytes.len() as u64,
            });
        }
        let actual = sha256_hex(&bytes);
        if actual != f.sha256 {
            return Err(PackError::ChecksumMismatch {
                path: f.path.clone(),
                expected: f.sha256.clone(),
                actual,
            });
        }
        check_content(&f.path, &bytes)?;
        each_file(f, &bytes)?;
    }
    Ok(VerifiedPack {
        manifest,
        manifest_bytes,
    })
}

/// Fully verifies the pack folder `dir` without changing anything.
pub fn verify_dir(dir: &Path, limits: &PackLimits) -> Result<VerifiedPack, PackError> {
    verify_dir_with(dir, limits, |_, _| Ok(()))
}

// ---------------------------------------------------------------------------
// Store
// ---------------------------------------------------------------------------

/// The health of an installed pack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackStatus {
    /// Manifest valid, every file present and matching its checksum, and
    /// compatible with this build.
    Verified,
    /// The manifest is missing or invalid.
    InvalidManifest(PackError),
    /// A file is missing, altered, undeclared or otherwise unsafe.
    IntegrityFailed(PackError),
    /// Valid, but for a newer pack format or Lineage version.
    Incompatible(PackError),
}

impl PackStatus {
    pub fn is_usable(&self) -> bool {
        matches!(self, PackStatus::Verified)
    }

    /// The problem, if any.
    pub fn error(&self) -> Option<&PackError> {
        match self {
            PackStatus::Verified => None,
            PackStatus::InvalidManifest(e)
            | PackStatus::IntegrityFailed(e)
            | PackStatus::Incompatible(e) => Some(e),
        }
    }
}

/// One folder in a [`PackStore`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledPack {
    /// The folder name (the pack id for a healthy pack).
    pub id: String,
    /// The manifest, if it could be read and validated.
    pub manifest: Option<PackManifest>,
    pub status: PackStatus,
}

/// What [`PackStore::install_from_dir`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallReport {
    pub manifest: PackManifest,
    /// Version of the pack this replaced, if it was already installed.
    pub replaced_version: Option<String>,
}

/// A local folder of installed packs (`<root>/<id>/`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackStore {
    root: PathBuf,
    limits: PackLimits,
}

fn unique_suffix() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!(
        "{}-{nanos}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

impl PackStore {
    /// A store rooted at `root`. Nothing is created until a pack is
    /// installed.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self::with_limits(root, PackLimits::default())
    }

    pub fn with_limits(root: impl Into<PathBuf>, limits: PackLimits) -> Self {
        Self {
            root: root.into(),
            limits,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn limits(&self) -> &PackLimits {
        &self.limits
    }

    /// The folder of pack `id`; refuses ids that are not valid (so no id
    /// can point outside the store).
    pub fn pack_dir(&self, id: &str) -> Result<PathBuf, PackError> {
        if !valid_pack_id(id) {
            return Err(PackError::InvalidId(id.to_owned()));
        }
        Ok(self.root.join(id))
    }

    /// Finishes or rolls back work an interrupted install, update or
    /// removal left behind: a pack whose folder is gone but whose previous
    /// version was set aside is restored, and leftover working folders are
    /// deleted. Returns the ids restored.
    pub fn recover(&self) -> Result<Vec<String>, PackError> {
        let read = match fs::read_dir(&self.root) {
            Ok(r) => r,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(PackError::io(&self.root, &e)),
        };
        let mut restored = Vec::new();
        let mut names: Vec<String> = read
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        for name in names {
            let path = self.root.join(&name);
            if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
                continue;
            }
            if let Some(id) = name.strip_prefix(PREVIOUS_PREFIX) {
                if valid_pack_id(id) && !self.root.join(id).exists() {
                    fs::rename(&path, self.root.join(id)).map_err(|e| PackError::io(&path, &e))?;
                    restored.push(id.to_owned());
                } else {
                    let _ = fs::remove_dir_all(&path);
                }
            } else if name.starts_with(STAGING_PREFIX) || name.starts_with(REMOVING_PREFIX) {
                let _ = fs::remove_dir_all(&path);
            }
        }
        Ok(restored)
    }

    /// Every pack folder in the store, sorted by id, each fully verified.
    /// A missing store is empty. Hidden working folders are skipped.
    pub fn list(&self, app_version: &str) -> Result<Vec<InstalledPack>, PackError> {
        let read = match fs::read_dir(&self.root) {
            Ok(r) => r,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(PackError::io(&self.root, &e)),
        };
        let mut ids: Vec<String> = Vec::new();
        for entry in read {
            let entry = entry.map_err(|e| PackError::io(&self.root, &e))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
            let is_link = entry.file_type().is_ok_and(|t| t.is_symlink());
            if is_dir || is_link {
                ids.push(name);
            }
        }
        ids.sort();
        Ok(ids
            .into_iter()
            .map(|id| self.inspect(&id, app_version))
            .collect())
    }

    /// Verifies one installed folder.
    fn inspect(&self, id: &str, app_version: &str) -> InstalledPack {
        let dir = self.root.join(id);
        if !valid_pack_id(id) {
            return InstalledPack {
                id: id.to_owned(),
                manifest: None,
                status: PackStatus::InvalidManifest(PackError::InvalidId(id.to_owned())),
            };
        }
        // Read the manifest on its own first so a pack with a valid
        // manifest but a damaged file still shows its details.
        let manifest = read_bounded(
            &dir.join(MANIFEST_FILE),
            self.limits.max_manifest_bytes,
            MANIFEST_FILE,
        )
        .and_then(|b| PackManifest::from_json(&b, &self.limits));
        let manifest = match manifest {
            Ok(m) => m,
            Err(e) => {
                let e = match e {
                    PackError::Io { .. } if !dir.join(MANIFEST_FILE).exists() => {
                        PackError::ManifestMissing
                    }
                    other => other,
                };
                let status = match e {
                    PackError::UnsupportedFormat { .. } => PackStatus::Incompatible(e),
                    PackError::Symlink(_) => PackStatus::IntegrityFailed(e),
                    _ => PackStatus::InvalidManifest(e),
                };
                return InstalledPack {
                    id: id.to_owned(),
                    manifest: None,
                    status,
                };
            }
        };
        let status = if manifest.id != id {
            PackStatus::InvalidManifest(PackError::IdMismatch {
                folder: id.to_owned(),
                id: manifest.id.clone(),
            })
        } else if let Err(e) = verify_dir(&dir, &self.limits) {
            PackStatus::IntegrityFailed(e)
        } else if let Err(e) = manifest.check_compatibility(app_version) {
            PackStatus::Incompatible(e)
        } else {
            PackStatus::Verified
        };
        InstalledPack {
            id: id.to_owned(),
            manifest: Some(manifest),
            status,
        }
    }

    /// Verifies the installed pack `id`.
    pub fn get(&self, id: &str, app_version: &str) -> Result<InstalledPack, PackError> {
        let dir = self.pack_dir(id)?;
        if fs::symlink_metadata(&dir).is_err() {
            return Err(PackError::NotInstalled(id.to_owned()));
        }
        Ok(self.inspect(id, app_version))
    }

    /// Installs (or updates) the pack in the local folder `src`, offline.
    ///
    /// The source is read **once**: each file is verified (size, SHA-256,
    /// content) against the manifest read in the same pass and the exact
    /// verified bytes are written into a hidden staging folder. From then
    /// on only the staged copy is used: it is verified again, its manifest
    /// decides the target `<root>/<id>` and the compatibility check, and it
    /// must name the same id as the manifest that was streamed. Changing
    /// the source during an install can therefore never install one pack
    /// under another pack's id. If anything fails the store is left as it
    /// was; an installed older version is only discarded once the new one
    /// is in place.
    pub fn install_from_dir(
        &self,
        src: &Path,
        app_version: &str,
    ) -> Result<InstallReport, PackError> {
        self.install_from_dir_inner(src, app_version, &mut |_| {})
    }

    /// [`Self::install_from_dir`] with a hook run on the staging folder
    /// right after the source was copied (tests use it to change the
    /// source or the staged copy mid-install).
    fn install_from_dir_inner(
        &self,
        src: &Path,
        app_version: &str,
        after_stage: &mut dyn FnMut(&Path),
    ) -> Result<InstallReport, PackError> {
        fs::create_dir_all(&self.root).map_err(|e| PackError::io(&self.root, &e))?;
        // The id is not known before the source has been read.
        let staging = self
            .root
            .join(format!("{STAGING_PREFIX}install-{}", unique_suffix()));
        fs::create_dir(&staging).map_err(|e| PackError::io(&staging, &e))?;
        let result = self.stage_and_swap(src, &staging, app_version, after_stage);
        if staging.exists() {
            let _ = fs::remove_dir_all(&staging);
        }
        result
    }

    fn stage_and_swap(
        &self,
        src: &Path,
        staging: &Path,
        app_version: &str,
        after_stage: &mut dyn FnMut(&Path),
    ) -> Result<InstallReport, PackError> {
        // One pass over the source: copy exactly the bytes that were hashed.
        let streamed = verify_dir_with(src, &self.limits, |f, bytes| {
            let dest = f
                .path
                .split('/')
                .fold(staging.to_path_buf(), |p, c| p.join(c));
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent).map_err(|e| PackError::io(parent, &e))?;
            }
            fs::write(&dest, bytes).map_err(|e| PackError::io(&dest, &e))
        })?;
        let manifest_dest = staging.join(MANIFEST_FILE);
        fs::write(&manifest_dest, &streamed.manifest_bytes)
            .map_err(|e| PackError::io(&manifest_dest, &e))?;
        after_stage(staging);

        // Everything below uses the staged copy only, never `src` again.
        let staged = verify_dir(staging, &self.limits)?;
        if staged.manifest != streamed.manifest || staged.manifest_bytes != streamed.manifest_bytes
        {
            return Err(PackError::ManifestParse(
                "the pack changed while it was being installed".to_owned(),
            ));
        }
        let id = staged.manifest.id.clone();
        if id != streamed.manifest.id {
            return Err(PackError::IdMismatch {
                folder: streamed.manifest.id.clone(),
                id,
            });
        }
        staged.manifest.check_compatibility(app_version)?;
        let target = self.pack_dir(&id)?;
        let target = target.as_path();

        let replaced_version = if fs::symlink_metadata(target).is_ok() {
            Some(
                read_bounded(
                    &target.join(MANIFEST_FILE),
                    self.limits.max_manifest_bytes,
                    MANIFEST_FILE,
                )
                .ok()
                .and_then(|b| PackManifest::from_json(&b, &self.limits).ok())
                .map_or_else(|| "unknown".to_owned(), |m| m.version),
            )
        } else {
            None
        };
        if replaced_version.is_some() {
            let previous = self.root.join(format!("{PREVIOUS_PREFIX}{id}"));
            debug_assert_eq!(target.file_name(), Some(std::ffi::OsStr::new(&id)));
            if fs::symlink_metadata(&previous).is_ok() {
                fs::remove_dir_all(&previous).map_err(|e| PackError::io(&previous, &e))?;
            }
            fs::rename(target, &previous).map_err(|e| PackError::io(target, &e))?;
            if let Err(e) = fs::rename(staging, target) {
                // Put the old version back.
                let _ = fs::rename(&previous, target);
                return Err(PackError::io(target, &e));
            }
            let _ = fs::remove_dir_all(&previous);
        } else {
            fs::rename(staging, target).map_err(|e| PackError::io(target, &e))?;
        }
        Ok(InstallReport {
            manifest: staged.manifest,
            replaced_version,
        })
    }

    /// Deletes the installed pack `id` (moved aside first, so a failure
    /// never leaves half a pack under its id).
    pub fn remove(&self, id: &str) -> Result<(), PackError> {
        let dir = self.pack_dir(id)?;
        let meta =
            fs::symlink_metadata(&dir).map_err(|_| PackError::NotInstalled(id.to_owned()))?;
        if meta.file_type().is_symlink() {
            // Remove the link itself, never what it points to.
            return fs::remove_file(&dir).map_err(|e| PackError::io(&dir, &e));
        }
        let trash = self
            .root
            .join(format!("{REMOVING_PREFIX}{id}-{}", unique_suffix()));
        fs::rename(&dir, &trash).map_err(|e| PackError::io(&dir, &e))?;
        fs::remove_dir_all(&trash).map_err(|e| PackError::io(&trash, &e))
    }

    /// Reads one declared file of an installed pack, re-checking its path,
    /// size and SHA-256 against the installed manifest.
    pub fn read_file(&self, id: &str, path: &str) -> Result<Vec<u8>, PackError> {
        let dir = self.pack_dir(id)?;
        match fs::symlink_metadata(&dir) {
            Err(_) => return Err(PackError::NotInstalled(id.to_owned())),
            Ok(m) if m.file_type().is_symlink() => return Err(PackError::Symlink(id.to_owned())),
            Ok(_) => {}
        }
        let manifest = PackManifest::from_json(
            &read_bounded(
                &dir.join(MANIFEST_FILE),
                self.limits.max_manifest_bytes,
                MANIFEST_FILE,
            )?,
            &self.limits,
        )?;
        validate_pack_path(path, &self.limits)?;
        let f = manifest
            .file(path)
            .ok_or_else(|| PackError::MissingFile(path.to_owned()))?;
        // Refuse links anywhere along the path.
        let mut cur = dir.clone();
        for part in path.split('/') {
            cur = cur.join(part);
            if fs::symlink_metadata(&cur).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(PackError::Symlink(path.to_owned()));
            }
        }
        let bytes = read_bounded(&cur, self.limits.max_file_bytes.min(f.size), path).map_err(
            |e| match e {
                PackError::Io { .. } => PackError::MissingFile(path.to_owned()),
                other => other,
            },
        )?;
        if bytes.len() as u64 != f.size {
            return Err(PackError::SizeMismatch {
                path: path.to_owned(),
                declared: f.size,
                actual: bytes.len() as u64,
            });
        }
        let actual = sha256_hex(&bytes);
        if actual != f.sha256 {
            return Err(PackError::ChecksumMismatch {
                path: path.to_owned(),
                expected: f.sha256.clone(),
                actual,
            });
        }
        Ok(bytes)
    }
}

// ---------------------------------------------------------------------------
// Manager: enabled set, dependencies and conflicts
// ---------------------------------------------------------------------------

/// Why a pack the user enabled is not active.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackIssue {
    /// Not installed in the current store (kept in the preference).
    NotInstalled,
    /// Installed but damaged or incompatible.
    Unusable(PackStatus),
    /// A dependency is missing, too old, unusable or itself inactive.
    MissingDependency {
        dependency: String,
        requirement: Option<String>,
    },
    /// Conflicts with an active pack that won (lower id).
    Conflict(String),
    /// Part of a dependency cycle.
    DependencyCycle,
}

impl fmt::Display for PackIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PackIssue::NotInstalled => f.write_str("not installed"),
            PackIssue::Unusable(status) => match status.error() {
                Some(e) => write!(f, "{e}"),
                None => f.write_str("unusable"),
            },
            PackIssue::MissingDependency {
                dependency,
                requirement,
            } => match requirement {
                Some(v) => write!(f, "needs “{dependency}” {v} or newer"),
                None => write!(f, "needs “{dependency}”"),
            },
            PackIssue::Conflict(other) => write!(f, "conflicts with “{other}”"),
            PackIssue::DependencyCycle => f.write_str("depends on itself"),
        }
    }
}

/// The installed packs of a [`PackStore`] plus the user's enabled set,
/// resolved deterministically:
///
/// 1. A requested pack must be installed and [`PackStatus::Verified`].
/// 2. Packs in a dependency cycle are refused.
/// 3. Every dependency must be active with at least its `min_version`;
///    packs whose dependencies drop out drop out too (to a fixed point).
/// 4. Conflicts (declared by either side) are settled in id order: the
///    pack with the lower id stays active.
///
/// Steps 3 and 4 repeat until nothing changes. The result only depends on
/// the installed packs and the requested ids, never on the order in which
/// they were enabled.
#[derive(Debug, Clone)]
pub struct PackManager {
    store: PackStore,
    app_version: String,
    packs: BTreeMap<String, InstalledPack>,
    /// The user's preference (persisted), including ids not installed now.
    requested: BTreeSet<String>,
    active: BTreeSet<String>,
    issues: BTreeMap<String, PackIssue>,
}

impl PackManager {
    /// A manager over `store`; call [`PackManager::refresh`] to scan it.
    pub fn new(store: PackStore, app_version: impl Into<String>) -> Self {
        Self {
            store,
            app_version: app_version.into(),
            packs: BTreeMap::new(),
            requested: BTreeSet::new(),
            active: BTreeSet::new(),
            issues: BTreeMap::new(),
        }
    }

    /// Recovers interrupted work in the store, then scans it.
    pub fn open(store: PackStore, app_version: impl Into<String>) -> Result<Self, PackError> {
        let mut m = Self::new(store, app_version);
        m.store.recover()?;
        m.refresh()?;
        Ok(m)
    }

    pub fn store(&self) -> &PackStore {
        &self.store
    }

    pub fn app_version(&self) -> &str {
        &self.app_version
    }

    /// Re-scans and re-verifies the store and re-resolves the enabled set.
    /// On error (e.g. the folder is unreadable) no packs are listed.
    pub fn refresh(&mut self) -> Result<(), PackError> {
        let listed = self.store.list(&self.app_version);
        self.packs = listed
            .as_ref()
            .map(|l| l.iter().map(|p| (p.id.clone(), p.clone())).collect())
            .unwrap_or_default();
        self.resolve();
        listed.map(|_| ())
    }

    /// Every installed pack folder, sorted by id.
    pub fn packs(&self) -> impl Iterator<Item = &InstalledPack> {
        self.packs.values()
    }

    pub fn get(&self, id: &str) -> Option<&InstalledPack> {
        self.packs.get(id)
    }

    /// Whether the user enabled `id` (it may still be inactive).
    pub fn is_requested(&self, id: &str) -> bool {
        self.requested.contains(id)
    }

    /// Whether `id` is enabled and usable right now.
    pub fn is_active(&self, id: &str) -> bool {
        self.active.contains(id)
    }

    /// Active pack ids, sorted.
    pub fn active(&self) -> impl Iterator<Item = &str> {
        self.active.iter().map(String::as_str)
    }

    /// Why an enabled pack is not active.
    pub fn issue(&self, id: &str) -> Option<&PackIssue> {
        self.issues.get(id)
    }

    /// Enabled ids that are not installed in this store (kept so changing
    /// the folder back restores them).
    pub fn missing_requested(&self) -> Vec<&str> {
        self.requested
            .iter()
            .filter(|id| !self.packs.contains_key(*id))
            .map(String::as_str)
            .collect()
    }

    /// Active packs of `category` in load order.
    pub fn active_in(&self, category: PackCategory) -> Vec<&InstalledPack> {
        self.load_order()
            .into_iter()
            .filter_map(|id| self.packs.get(id))
            .filter(|p| p.manifest.as_ref().is_some_and(|m| m.category == category))
            .collect()
    }

    /// Active packs, dependencies first, ties broken by id.
    pub fn load_order(&self) -> Vec<&str> {
        let mut order: Vec<&str> = Vec::new();
        let mut placed = BTreeSet::new();
        while order.len() < self.active.len() {
            let next = self.active.iter().find(|id| {
                !placed.contains(id.as_str())
                    && self
                        .deps_of(id)
                        .iter()
                        .all(|d| placed.contains(d.id.as_str()))
            });
            match next {
                Some(id) => {
                    placed.insert(id.as_str());
                    order.push(id.as_str());
                }
                // Unreachable: resolution keeps cycles out of the set.
                None => break,
            }
        }
        order
    }

    /// The preference value to persist: requested ids, sorted, comma
    /// separated.
    pub fn enabled_for_storage(&self) -> String {
        self.requested.iter().cloned().collect::<Vec<_>>().join(",")
    }

    /// Replaces the requested set with stored ids. Blank and invalid ids
    /// are dropped; ids of packs not installed are kept.
    pub fn set_enabled_from_storage(&mut self, stored: &str) {
        self.requested = stored
            .split(',')
            .map(str::trim)
            .filter(|id| valid_pack_id(id))
            .map(str::to_owned)
            .collect();
        self.resolve();
    }

    fn deps_of(&self, id: &str) -> &[PackDependency] {
        self.packs
            .get(id)
            .and_then(|p| p.manifest.as_ref())
            .map_or(&[], |m| m.dependencies.as_slice())
    }

    fn conflicts_between(&self, a: &str, b: &str) -> bool {
        let names = |x: &str, y: &str| {
            self.packs
                .get(x)
                .and_then(|p| p.manifest.as_ref())
                .is_some_and(|m| m.conflicts.iter().any(|c| c == y))
        };
        names(a, b) || names(b, a)
    }

    /// Whether `dep` is satisfied by the installed pack of that id.
    fn satisfies(&self, dep: &PackDependency) -> bool {
        let Some(m) = self.packs.get(&dep.id).and_then(|p| p.manifest.as_ref()) else {
            return false;
        };
        match &dep.min_version {
            None => true,
            Some(min) => match (m.parsed_version(), PackVersion::parse(min)) {
                (Some(have), Some(want)) => have >= want,
                _ => false,
            },
        }
    }

    /// Installed packs on a dependency cycle.
    fn cyclic(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for start in self.packs.keys() {
            // Is `start` reachable from its own dependencies?
            let mut seen = BTreeSet::new();
            let mut stack: Vec<&str> = self.deps_of(start).iter().map(|d| d.id.as_str()).collect();
            while let Some(cur) = stack.pop() {
                if cur == start {
                    out.insert(start.clone());
                    break;
                }
                if seen.insert(cur) {
                    stack.extend(self.deps_of(cur).iter().map(|d| d.id.as_str()));
                }
            }
        }
        out
    }

    fn resolve(&mut self) {
        let mut issues = BTreeMap::new();
        let cyclic = self.cyclic();
        let mut active: BTreeSet<String> = BTreeSet::new();
        for id in &self.requested {
            match self.packs.get(id) {
                None => {
                    issues.insert(id.clone(), PackIssue::NotInstalled);
                }
                Some(p) if !p.status.is_usable() => {
                    issues.insert(id.clone(), PackIssue::Unusable(p.status.clone()));
                }
                Some(_) if cyclic.contains(id) => {
                    issues.insert(id.clone(), PackIssue::DependencyCycle);
                }
                Some(_) => {
                    active.insert(id.clone());
                }
            }
        }
        loop {
            let before = active.len();
            // Dependencies, to a fixed point.
            loop {
                let drop: Vec<(String, PackIssue)> = active
                    .iter()
                    .filter_map(|id| {
                        self.deps_of(id)
                            .iter()
                            .find(|d| !active.contains(&d.id) || !self.satisfies(d))
                            .map(|d| {
                                (
                                    id.clone(),
                                    PackIssue::MissingDependency {
                                        dependency: d.id.clone(),
                                        requirement: d.min_version.clone(),
                                    },
                                )
                            })
                    })
                    .collect();
                if drop.is_empty() {
                    break;
                }
                for (id, issue) in drop {
                    active.remove(&id);
                    issues.insert(id, issue);
                }
            }
            // Conflicts, lower id wins.
            let mut kept: Vec<String> = Vec::new();
            for id in &active {
                match kept.iter().find(|k| self.conflicts_between(k, id)) {
                    Some(winner) => {
                        issues.insert(id.clone(), PackIssue::Conflict(winner.clone()));
                    }
                    None => kept.push(id.clone()),
                }
            }
            active = kept.into_iter().collect();
            if active.len() == before {
                break;
            }
        }
        self.active = active;
        self.issues = issues;
    }

    /// `id` and its transitive dependencies, dependencies first (ties by
    /// id). Every pack must be installed, usable and new enough.
    pub fn dependency_closure(&self, id: &str) -> Result<Vec<String>, PackError> {
        let mut order = Vec::new();
        let mut visiting = BTreeSet::new();
        self.visit(id, &mut visiting, &mut order)?;
        Ok(order)
    }

    fn visit(
        &self,
        id: &str,
        visiting: &mut BTreeSet<String>,
        order: &mut Vec<String>,
    ) -> Result<(), PackError> {
        let p = self
            .packs
            .get(id)
            .ok_or_else(|| PackError::NotInstalled(id.to_owned()))?;
        if !p.status.is_usable() {
            return Err(PackError::Unusable(id.to_owned()));
        }
        if order.iter().any(|o| o == id) {
            return Ok(());
        }
        if !visiting.insert(id.to_owned()) {
            return Err(PackError::DependencyCycle(id.to_owned()));
        }
        let mut deps: Vec<&PackDependency> = self.deps_of(id).iter().collect();
        deps.sort_by(|a, b| a.id.cmp(&b.id));
        for d in deps {
            if !self.satisfies(d) {
                return Err(PackError::MissingDependency {
                    id: id.to_owned(),
                    dependency: d.id.clone(),
                    requirement: d.min_version.clone(),
                });
            }
            self.visit(&d.id, visiting, order).map_err(|e| match e {
                PackError::NotInstalled(missing) | PackError::Unusable(missing) => {
                    PackError::MissingDependency {
                        id: id.to_owned(),
                        dependency: missing,
                        requirement: d.min_version.clone(),
                    }
                }
                other => other,
            })?;
        }
        visiting.remove(id);
        order.push(id.to_owned());
        Ok(())
    }

    /// Enables `id` and its dependencies. Refused (nothing changes) if a
    /// dependency is unavailable or any of them conflicts with an active
    /// pack or with each other. Returns the ids newly enabled,
    /// dependencies first.
    pub fn enable(&mut self, id: &str) -> Result<Vec<String>, PackError> {
        let closure = self.dependency_closure(id)?;
        for (i, a) in closure.iter().enumerate() {
            for b in closure[i + 1..].iter().chain(self.active.iter()) {
                if a != b && self.conflicts_between(a, b) {
                    return Err(PackError::Conflict {
                        id: a.clone(),
                        other: b.clone(),
                    });
                }
            }
        }
        let added: Vec<String> = closure
            .into_iter()
            .filter(|c| self.requested.insert(c.clone()))
            .collect();
        self.resolve();
        Ok(added)
    }

    /// Installed packs that (transitively) depend on `id`, sorted.
    pub fn dependents(&self, id: &str) -> Vec<String> {
        let mut out = BTreeSet::new();
        let mut frontier = vec![id.to_owned()];
        while let Some(cur) = frontier.pop() {
            for p in self.packs.keys() {
                if self.deps_of(p).iter().any(|d| d.id == cur) && out.insert(p.clone()) {
                    frontier.push(p.clone());
                }
            }
        }
        out.remove(id);
        out.into_iter().collect()
    }

    /// Disables `id` and every enabled pack that depends on it. Returns the
    /// ids disabled, sorted (empty if `id` was not enabled).
    pub fn disable(&mut self, id: &str) -> Vec<String> {
        if !self.requested.contains(id) {
            return Vec::new();
        }
        let mut off: Vec<String> = std::iter::once(id.to_owned())
            .chain(self.dependents(id))
            .filter(|d| self.requested.remove(d))
            .collect();
        off.sort();
        self.resolve();
        off
    }

    /// Installs or updates a pack from a local folder and re-scans. An
    /// enabled pack stays enabled across an update.
    pub fn install_from_dir(&mut self, src: &Path) -> Result<InstallReport, PackError> {
        let report = self.store.install_from_dir(src, &self.app_version);
        // Re-scan even after a failure: the store must be shown as it is.
        let _ = self.refresh();
        report
    }

    /// Disables (with its dependents) and deletes the pack `id`. Returns
    /// the ids that were disabled.
    pub fn remove(&mut self, id: &str) -> Result<Vec<String>, PackError> {
        if !self.packs.contains_key(id) {
            return Err(PackError::NotInstalled(id.to_owned()));
        }
        let result = self.store.remove(id);
        let off = if result.is_ok() {
            self.disable(id)
        } else {
            Vec::new()
        };
        let _ = self.refresh();
        result.map(|()| off)
    }

    /// Reads a verified file of an active pack.
    pub fn read_file(&self, id: &str, path: &str) -> Result<Vec<u8>, PackError> {
        if !self.is_active(id) {
            return Err(PackError::Unusable(id.to_owned()));
        }
        self.store.read_file(id, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_known_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        let million = vec![b'a'; 1_000_000];
        assert_eq!(
            sha256_hex(&million),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
        // Streaming in odd chunks gives the same digest.
        let data: Vec<u8> = (0..1000u32).map(|i| (i * 7 % 251) as u8).collect();
        for chunk in [1, 3, 63, 64, 65, 127, 999] {
            let mut h = Sha256::new();
            for c in data.chunks(chunk) {
                h.update(c);
            }
            let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
            assert_eq!(hex, sha256_hex(&data), "chunk {chunk}");
        }
        // Lengths around the padding boundary.
        for len in 54..=66 {
            let v = vec![0x61u8; len];
            let mut h = Sha256::new();
            h.update(&v[..len / 2]);
            h.update(&v[len / 2..]);
            let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
            assert_eq!(hex, sha256_hex(&v));
        }
    }

    #[test]
    fn semver_parses_and_orders_by_precedence() {
        let v = |s| PackVersion::parse(s).unwrap_or_else(|| panic!("{s}"));
        assert_eq!(v("1.2.3").to_string(), "1.2.3");
        assert_eq!(v("0.4.3-alpha").to_string(), "0.4.3-alpha");
        assert_eq!(v("1.0.0+build.5"), v("1.0.0"));
        let ordered = [
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-alpha.beta",
            "1.0.0-beta",
            "1.0.0-beta.2",
            "1.0.0-beta.11",
            "1.0.0-rc.1",
            "1.0.0",
            "1.0.1",
            "1.1.0",
            "2.0.0",
        ];
        for w in ordered.windows(2) {
            assert!(v(w[0]) < v(w[1]), "{} < {}", w[0], w[1]);
        }
        for bad in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "01.2.3",
            "1.2.x",
            "v1.2.3",
            "1.2.3-",
            "1.2.3-a..b",
            "1.2.3+",
            "-1.2.3",
            "1.2.3-ä",
        ] {
            assert_eq!(PackVersion::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn pack_ids_are_safe_folder_names() {
        for ok in ["uk-gazetteer", "a", "0.names", "x_y.z-1"] {
            assert!(valid_pack_id(ok), "{ok}");
        }
        for bad in [
            "", ".", "..", ".hidden", "-x", "Upper", "a/b", "a\\b", "a b", "ä",
        ] {
            assert!(!valid_pack_id(bad), "{bad}");
        }
        assert!(!valid_pack_id(&"a".repeat(65)));
    }

    #[test]
    fn categories_round_trip_through_json() {
        for c in PackCategory::ALL {
            let json = serde_json::to_string(&c).unwrap();
            assert_eq!(json, format!("\"{}\"", c.id()));
            assert_eq!(serde_json::from_str::<PackCategory>(&json).unwrap(), c);
            assert!(!c.label().is_empty());
        }
    }

    const APP: &str = "0.4.3-alpha";

    /// Writes (or overwrites) a valid one-file pack into `dir`.
    fn write_pack(dir: &Path, id: &str, version: &str, data: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("places.json"), data).unwrap();
        let manifest = serde_json::json!({
            "pack_format_version": PACK_FORMAT_VERSION,
            "id": id,
            "name": id,
            "version": version,
            "category": "gazetteer",
            "author": "tests",
            "license": "CC0-1.0",
            "files": [{"path": "places.json", "sha256": sha256_hex(data.as_bytes()), "size": data.len()}],
        });
        fs::write(dir.join(MANIFEST_FILE), manifest.to_string()).unwrap();
    }

    fn installed(store: &PackStore, id: &str) -> (String, Vec<u8>) {
        let p = store.get(id, APP).unwrap();
        assert_eq!(p.status, PackStatus::Verified, "{id}");
        (
            p.manifest.unwrap().version,
            store.read_file(id, "places.json").unwrap(),
        )
    }

    fn store_entries(store: &PackStore) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(store.root())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    /// Two packs installed, plus a source folder updating `alpha`.
    fn two_installed() -> (tempfile::TempDir, PackStore, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let store = PackStore::new(tmp.path().join("store"));
        for id in ["alpha", "beta"] {
            let src = tmp.path().join(format!("src-{id}"));
            write_pack(&src, id, "1.0.0", &format!("{{\"{id}\":1}}"));
            store.install_from_dir(&src, APP).unwrap();
        }
        let src = tmp.path().join("update");
        write_pack(&src, "alpha", "2.0.0", "{\"alpha\":2}");
        (tmp, store, src)
    }

    #[test]
    fn a_source_switched_to_another_id_mid_install_never_replaces_that_pack() {
        // Review regression (TOCTOU / id swap): the source becomes pack
        // "beta" right after it was staged. Only what was read and verified
        // (alpha 2.0.0) is installed; beta is untouched.
        let (_tmp, store, src) = two_installed();
        let report = store
            .install_from_dir_inner(&src, APP, &mut |_| {
                write_pack(&src, "beta", "9.9.9", "{\"evil\":true}");
            })
            .unwrap();
        assert_eq!(report.manifest.id, "alpha");
        assert_eq!(report.manifest.version, "2.0.0");
        assert_eq!(report.replaced_version.as_deref(), Some("1.0.0"));
        assert_eq!(
            installed(&store, "alpha"),
            ("2.0.0".into(), b"{\"alpha\":2}".to_vec())
        );
        assert_eq!(
            installed(&store, "beta"),
            ("1.0.0".into(), b"{\"beta\":1}".to_vec())
        );
        assert_eq!(store_entries(&store), ["alpha", "beta"]);
    }

    #[test]
    fn a_staged_copy_naming_another_id_is_refused_and_nothing_is_replaced() {
        // The staged copy itself is replaced by a valid pack for "beta":
        // the install must fail without touching alpha or beta.
        let (_tmp, store, src) = two_installed();
        let err = store
            .install_from_dir_inner(&src, APP, &mut |staging| {
                write_pack(staging, "beta", "9.9.9", "{\"evil\":true}");
            })
            .unwrap_err();
        assert!(
            matches!(
                err,
                PackError::ManifestParse(_) | PackError::IdMismatch { .. }
            ),
            "{err:?}"
        );
        assert_eq!(
            installed(&store, "alpha"),
            ("1.0.0".into(), b"{\"alpha\":1}".to_vec())
        );
        assert_eq!(
            installed(&store, "beta"),
            ("1.0.0".into(), b"{\"beta\":1}".to_vec())
        );
        assert_eq!(
            store_entries(&store),
            ["alpha", "beta"],
            "staging cleaned up"
        );

        // Same for a fresh install whose staged copy is swapped.
        let tmp = tempfile::tempdir().unwrap();
        let fresh = tmp.path().join("gamma");
        write_pack(&fresh, "gamma", "1.0.0", "{}");
        assert!(store
            .install_from_dir_inner(&fresh, APP, &mut |staging| {
                write_pack(staging, "beta", "9.9.9", "{\"evil\":true}");
            })
            .is_err());
        assert_eq!(installed(&store, "beta").0, "1.0.0");
        assert_eq!(store_entries(&store), ["alpha", "beta"]);
    }

    #[test]
    fn a_source_file_changed_mid_copy_is_caught_by_its_checksum() {
        // Tampering with a staged data file (as if the source changed
        // between hashing and writing) fails the second verification.
        let (_tmp, store, src) = two_installed();
        let err = store
            .install_from_dir_inner(&src, APP, &mut |staging| {
                fs::write(staging.join("places.json"), b"{\"alpha\":3}").unwrap();
            })
            .unwrap_err();
        assert!(matches!(err, PackError::ChecksumMismatch { .. }), "{err:?}");
        assert_eq!(installed(&store, "alpha").0, "1.0.0");
        assert_eq!(store_entries(&store), ["alpha", "beta"]);
    }

    #[test]
    fn svg_and_other_active_documents_are_refused() {
        let limits = PackLimits::default();
        for p in [
            "arms.svg",
            "art/Lion.SVG",
            "arms.svgz",
            "data.xml",
            "page.xhtml",
            "t.xslt",
        ] {
            assert!(
                matches!(
                    validate_pack_path(p, &limits),
                    Err(PackError::ExecutableFile { .. })
                ),
                "{p}"
            );
        }
        // Review regressions: a namespace-prefixed script element and an
        // entity-encoded javascript: URL. Neither can reach a pack as SVG,
        // nor disguised as text.
        let prefixed = "<svg xmlns=\"http://www.w3.org/2000/svg\" \
                        xmlns:s=\"http://www.w3.org/2000/svg\"><s:script>alert(1)</s:script></svg>";
        let encoded = "<svg xmlns=\"http://www.w3.org/2000/svg\" \
                       xmlns:xlink=\"http://www.w3.org/1999/xlink\"><a xlink:href=\"&#x6a;avascript:alert(1)\">\
                       <text>x</text></a></svg>";
        for text in [prefixed, encoded] {
            for name in ["arms.txt", "arms.md", "arms.csv"] {
                assert!(
                    matches!(
                        check_content(name, text.as_bytes()),
                        Err(PackError::ExecutableFile { .. })
                    ),
                    "{name}: {text}"
                );
            }
        }
        // Re-review regression: markup behind leading comments, prologs
        // and namespace prefixes.
        let commented = "<!--x--><svg xmlns='http://www.w3.org/2000/svg'><s:script \
                         xmlns:s='http://www.w3.org/2000/svg'>alert(1)</s:script></svg>";
        for text in [
            commented,
            "<!-- a --> \n <!--b--><svg/>",
            "\u{feff}<!--x-->\n<?xml version='1.0'?><svg/>",
            "<!--x--><!DOCTYPE svg><svg/>",
            "<!--x--><s:svg xmlns:s='http://www.w3.org/2000/svg'/>",
            "<s:svg xmlns:s='http://www.w3.org/2000/svg'/>",
            "<?xml-stylesheet href='x.xsl'?><data/>",
            "<![CDATA[<svg/>]]>",
            "<!--never closed <svg/>",
            "<HTML><body/>",
            "<root><a/></root>",
        ] {
            for name in ["arms.txt", "arms.md", "arms.csv", "arms.tsv"] {
                assert!(
                    matches!(
                        check_content(name, text.as_bytes()),
                        Err(PackError::ExecutableFile { .. })
                    ),
                    "{name}: {text}"
                );
            }
        }
        assert!(
            check_content("a.txt", "<!-- note -->\nKent, England\n".as_bytes()).is_ok(),
            "a leading comment before plain text is fine"
        );
        assert!(check_content("a.csv", b"<5,small\n").is_ok());
        let bom_xml = "\u{feff}  <?xml version=\"1.0\"?><svg/>";
        assert!(check_content("a.txt", bom_xml.as_bytes()).is_err());
        assert!(check_content("a.txt", b"<!DOCTYPE html><p>").is_err());
        // Plain text that merely mentions markup is fine.
        assert!(check_content("a.md", b"# Arms\nUse <svg> later.\n").is_ok());
        assert!(check_content("a.csv", b"name\nLion <rampant>\n").is_ok());
    }
}
