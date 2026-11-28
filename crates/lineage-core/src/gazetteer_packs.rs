//! Offline gazetteer packs: place lists installed as declarative data
//! packs ([`PackCategory::Gazetteer`]) that extend Smart Place
//! Autocomplete beyond the bundled base gazetteer.
//!
//! Every `.json` file a gazetteer pack declares is a [`GazetteerPackData`]
//! document (`"gazetteer_format": 1`): optional dataset metadata and a list
//! of [`GazetteerEntry`] places, each with its administrative hierarchy
//! (`admin2` county, `admin1` state / province, `country`), optional
//! aliases (historical names, other spellings), kind, coordinates and
//! note. Other declared files (a `README.md`, a licence text) are ignored.
//!
//! [`load_gazetteer_packs`] reads the active gazetteer packs of a
//! [`PackManager`] in load order — every read re-verifies the file's
//! SHA-256 — and builds one [`PlaceIndex`] of their places in front of the
//! base gazetteer. A pack that fails to read, parse or validate is left
//! out as a whole (reported in [`GazetteerLoad::errors`]); with no usable
//! pack the index is the base gazetteer itself.
//!
//! [`GazetteerCache`] makes this lazy: nothing is read until the first
//! [`GazetteerCache::get`], and the result is reused until the set of
//! active gazetteer packs changes (enabled, disabled, installed, updated,
//! removed, or the pack folder changes), which is detected from the
//! manager's verified manifests without touching the disk.
//!
//! Like the rest of Lineage's pack handling this never opens a network
//! connection.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::packs::{PackCategory, PackError, PackManager};
use crate::places::{Coordinates, PackPlace, PlaceIndex, PlaceRecord};

/// The gazetteer data format this build reads.
pub const GAZETTEER_FORMAT_VERSION: u32 = 1;

/// Most places one gazetteer pack may hold (over all its files).
pub const MAX_GAZETTEER_ENTRIES: usize = 500_000;

/// Most aliases of one place.
pub const MAX_ALIASES: usize = 32;

/// Longest name, alias, kind or note, in characters.
pub const MAX_FIELD_CHARS: usize = 300;

/// Dataset versioning and provenance of a gazetteer data file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GazetteerDataset {
    /// Name of the upstream dataset (`"US Census Gazetteer Files"`).
    pub name: String,
    /// The dataset's own version or vintage (`"2023"`).
    pub version: String,
    /// Where the data comes from / credit line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// When it was published (free text, e.g. `"2023-09-01"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published: Option<String>,
}

/// One place of a gazetteer pack.
///
/// Its canonical text is `display` if given, else `name, admin2, admin1,
/// country` with empty levels left out: `{"name": "Springfield", "admin2":
/// "Sangamon County", "admin1": "Illinois", "country": "United States"}`
/// is `"Springfield, Sangamon County, Illinois, United States"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GazetteerEntry {
    /// The place's own (current) name. No commas.
    pub name: String,
    /// `"city"`, `"town"`, `"village"`, `"county"`, `"state"`, `"country"`, …
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// County or equivalent. No commas.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin2: Option<String>,
    /// State, province or constituent country. No commas.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin1: Option<String>,
    /// No commas.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// Canonical text overriding the generated one (may contain commas).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<String>,
    /// Historical names and other spellings. Without a comma an alias
    /// replaces the name (`"Leningrad"`); with commas it is a complete
    /// alternative place (`"Bytown, Canada West"`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    /// Latitude in decimal degrees; given together with `lon`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lat: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lon: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl GazetteerEntry {
    /// The canonical place text.
    pub fn display_text(&self) -> String {
        let parts: Vec<String> = match &self.display {
            Some(d) => d.split(',').map(clean).collect(),
            None => std::iter::once(&self.name)
                .chain(self.admin2.iter())
                .chain(self.admin1.iter())
                .chain(self.country.iter())
                .map(|s| clean(s))
                .collect(),
        };
        parts
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", ")
    }

    pub fn coordinates(&self) -> Option<Coordinates> {
        Some(Coordinates {
            lat: self.lat?,
            lon: self.lon?,
        })
    }

    fn validate(&self) -> Result<(), String> {
        let text = |field: &str, s: &str, commas: Commas| -> Result<(), String> {
            if s.trim().is_empty() {
                return Err(format!("{field} is blank"));
            }
            if s.chars().count() > MAX_FIELD_CHARS {
                return Err(format!(
                    "{field} is longer than {MAX_FIELD_CHARS} characters"
                ));
            }
            if s.chars().any(char::is_control) {
                return Err(format!("{field} contains control characters"));
            }
            match commas {
                Commas::Refused if s.contains(',') => {
                    Err(format!("{field} “{s}” contains a comma"))
                }
                // A place written in jurisdictions needs every part.
                Commas::Jurisdictions if s.split(',').any(|part| part.trim().is_empty()) => {
                    Err(format!("{field} “{s}” has an empty part between commas"))
                }
                _ => Ok(()),
            }
        };
        text("name", &self.name, Commas::Refused)?;
        for (field, value) in [
            ("admin2", &self.admin2),
            ("admin1", &self.admin1),
            ("country", &self.country),
        ] {
            if let Some(v) = value {
                text(field, v, Commas::Refused)?;
            }
        }
        if let Some(v) = &self.display {
            text("display", v, Commas::Jurisdictions)?;
        }
        for (field, value) in [("kind", &self.kind), ("note", &self.note)] {
            if let Some(v) = value {
                text(field, v, Commas::Free)?;
            }
        }
        if self.aliases.len() > MAX_ALIASES {
            return Err(format!("more than {MAX_ALIASES} aliases"));
        }
        for a in &self.aliases {
            text("alias", a, Commas::Jurisdictions)?;
        }
        match (self.lat, self.lon) {
            (None, None) => {}
            (Some(lat), Some(lon)) => {
                if !(lat.is_finite() && (-90.0..=90.0).contains(&lat)) {
                    return Err(format!("latitude {lat} is outside −90 ..= 90"));
                }
                if !(lon.is_finite() && (-180.0..=180.0).contains(&lon)) {
                    return Err(format!("longitude {lon} is outside −180 ..= 180"));
                }
            }
            _ => return Err("lat and lon must be given together".to_owned()),
        }
        Ok(())
    }
}

/// How a validated text field may use commas.
#[derive(Clone, Copy)]
enum Commas {
    /// One jurisdiction level: no commas.
    Refused,
    /// A place in jurisdictions: commas separate non-blank parts.
    Jurisdictions,
    /// Free text.
    Free,
}

fn clean(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// One gazetteer data file of a pack.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GazetteerPackData {
    /// [`GAZETTEER_FORMAT_VERSION`].
    pub gazetteer_format: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dataset: Option<GazetteerDataset>,
    pub entries: Vec<GazetteerEntry>,
}

/// Why a gazetteer pack could not be used.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum GazetteerError {
    #[error(transparent)]
    Pack(#[from] PackError),
    #[error("“{path}” is not gazetteer data: {message}")]
    Parse { path: String, message: String },
    #[error("“{path}” uses gazetteer format {found}; this version reads format {GAZETTEER_FORMAT_VERSION}")]
    UnsupportedFormat { path: String, found: u32 },
    #[error("“{path}”, place {index}: {reason}")]
    InvalidEntry {
        path: String,
        index: usize,
        reason: String,
    },
    #[error("“{path}”: invalid dataset: {reason}")]
    InvalidDataset { path: String, reason: String },
    #[error("the pack has more than {MAX_GAZETTEER_ENTRIES} places")]
    TooManyEntries,
    #[error("the pack declares no gazetteer data (.json) file")]
    NoData,
}

impl GazetteerPackData {
    /// Parses and validates one data file (`path` is only used in errors).
    pub fn from_json(path: &str, bytes: &[u8]) -> Result<Self, GazetteerError> {
        // Read the format first so a newer file reports its version rather
        // than a schema error.
        #[derive(Deserialize)]
        struct Format {
            gazetteer_format: Option<u32>,
        }
        let parse = |e: serde_json::Error| GazetteerError::Parse {
            path: path.to_owned(),
            message: e.to_string(),
        };
        let format: Format = serde_json::from_slice(bytes).map_err(parse)?;
        match format.gazetteer_format {
            Some(GAZETTEER_FORMAT_VERSION) => {}
            Some(found) => {
                return Err(GazetteerError::UnsupportedFormat {
                    path: path.to_owned(),
                    found,
                })
            }
            None => {
                return Err(GazetteerError::Parse {
                    path: path.to_owned(),
                    message: "missing field `gazetteer_format`".to_owned(),
                })
            }
        }
        let data: GazetteerPackData = serde_json::from_slice(bytes).map_err(parse)?;
        data.validate(path)?;
        Ok(data)
    }

    /// Checks every entry and the dataset metadata.
    pub fn validate(&self, path: &str) -> Result<(), GazetteerError> {
        if self.entries.len() > MAX_GAZETTEER_ENTRIES {
            return Err(GazetteerError::TooManyEntries);
        }
        if let Some(d) = &self.dataset {
            let bad = [
                ("name", Some(&d.name)),
                ("version", Some(&d.version)),
                ("source", d.source.as_ref()),
                ("published", d.published.as_ref()),
            ]
            .into_iter()
            .find_map(|(field, v)| {
                let v = v?;
                (v.trim().is_empty()
                    || v.chars().count() > MAX_FIELD_CHARS
                    || v.chars().any(char::is_control))
                .then(|| format!("{field} is blank, too long or contains control characters"))
            });
            if let Some(reason) = bad {
                return Err(GazetteerError::InvalidDataset {
                    path: path.to_owned(),
                    reason,
                });
            }
        }
        for (index, e) in self.entries.iter().enumerate() {
            e.validate()
                .map_err(|reason| GazetteerError::InvalidEntry {
                    path: path.to_owned(),
                    index: index + 1,
                    reason,
                })?;
        }
        Ok(())
    }
}

/// A gazetteer pack whose places are in a [`GazetteerLoad`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GazetteerPackInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    pub license: String,
    /// The manifest's attribution.
    pub attribution: Option<String>,
    /// Dataset metadata of each data file that has some, in file order.
    pub datasets: Vec<GazetteerDataset>,
    /// Places the pack provided (before de-duplication).
    pub entries: usize,
}

/// A gazetteer pack that was left out.
#[derive(Debug, Clone, PartialEq)]
pub struct GazetteerPackFailure {
    pub id: String,
    pub name: String,
    pub error: GazetteerError,
}

/// The place index built from the active gazetteer packs.
#[derive(Debug, Clone)]
pub struct GazetteerLoad {
    /// Pack places (in load order) in front of the base gazetteer; the base
    /// gazetteer alone when no pack could be used.
    pub index: Arc<PlaceIndex>,
    /// Packs whose places are in `index`, in load order.
    pub packs: Vec<GazetteerPackInfo>,
    /// Active gazetteer packs that were left out, and why.
    pub errors: Vec<GazetteerPackFailure>,
}

impl GazetteerLoad {
    /// The base gazetteer only.
    pub fn base() -> Self {
        Self {
            index: PlaceIndex::base(),
            packs: Vec::new(),
            errors: Vec::new(),
        }
    }

    pub fn info(&self, id: &str) -> Option<&GazetteerPackInfo> {
        self.packs.iter().find(|p| p.id == id)
    }

    pub fn error(&self, id: &str) -> Option<&GazetteerError> {
        self.errors.iter().find(|f| f.id == id).map(|f| &f.error)
    }
}

/// Reads one active gazetteer pack's places.
fn load_pack(
    manager: &PackManager,
    id: &str,
) -> Result<(GazetteerPackInfo, Vec<PlaceRecord>), GazetteerError> {
    let manifest = manager
        .get(id)
        .and_then(|p| p.manifest.as_ref())
        .ok_or_else(|| PackError::NotInstalled(id.to_owned()))?;
    let pack_id: Arc<str> = Arc::from(manifest.id.as_str());
    let pack_name: Arc<str> = Arc::from(manifest.name.as_str());
    let mut records = Vec::new();
    let mut datasets = Vec::new();
    let mut any = false;
    for f in &manifest.files {
        if !f.path.to_ascii_lowercase().ends_with(".json") {
            continue;
        }
        any = true;
        let bytes = manager.read_file(id, &f.path)?;
        let data = GazetteerPackData::from_json(&f.path, &bytes)?;
        if records.len() + data.entries.len() > MAX_GAZETTEER_ENTRIES {
            return Err(GazetteerError::TooManyEntries);
        }
        datasets.extend(data.dataset);
        for e in data.entries {
            let text = e.display_text();
            let coordinates = e.coordinates();
            records.push(PlaceRecord {
                text,
                aliases: e.aliases.clone(),
                pack: Some(Arc::new(PackPlace {
                    pack_id: pack_id.clone(),
                    pack_name: pack_name.clone(),
                    kind: e.kind,
                    coordinates,
                    aliases: e.aliases,
                    note: e.note,
                })),
            });
        }
    }
    if !any {
        return Err(GazetteerError::NoData);
    }
    let info = GazetteerPackInfo {
        id: manifest.id.clone(),
        name: manifest.name.clone(),
        version: manifest.version.clone(),
        license: manifest.license.clone(),
        attribution: manifest.attribution.clone(),
        datasets,
        entries: records.len(),
    };
    Ok((info, records))
}

/// Builds the place index of `manager`'s active gazetteer packs (in load
/// order) in front of the base gazetteer. Reads only the local pack
/// folder, re-verifying every file; a pack with any problem is left out
/// entirely and reported.
pub fn load_gazetteer_packs(manager: &PackManager) -> GazetteerLoad {
    let mut load = GazetteerLoad::base();
    let mut records = Vec::new();
    for pack in manager.active_in(PackCategory::Gazetteer) {
        match load_pack(manager, &pack.id) {
            Ok((info, mut r)) => {
                load.packs.push(info);
                records.append(&mut r);
            }
            Err(error) => load.errors.push(GazetteerPackFailure {
                id: pack.id.clone(),
                name: pack
                    .manifest
                    .as_ref()
                    .map_or_else(|| pack.id.clone(), |m| m.name.clone()),
                error,
            }),
        }
    }
    if !records.is_empty() {
        load.index = Arc::new(PlaceIndex::with_base(records));
    }
    load
}

/// What identifies the loaded gazetteer: the pack folder and each active
/// gazetteer pack's id and complete verified manifest (version, name,
/// author, license, attribution, … and every file's checksum), in load
/// order. Any change to a pack's metadata therefore reloads it too.
fn signature(manager: &PackManager) -> Vec<String> {
    std::iter::once(manager.store().root().display().to_string())
        .chain(
            manager
                .active_in(PackCategory::Gazetteer)
                .into_iter()
                .map(|p| match &p.manifest {
                    Some(m) => format!("{}\n{}", p.id, m.to_json()),
                    None => p.id.clone(),
                }),
        )
        .collect()
}

/// Lazily loaded gazetteer packs, reloaded only when the active set
/// changes.
#[derive(Debug, Default)]
pub struct GazetteerCache {
    signature: Option<Vec<String>>,
    loaded: Option<Arc<GazetteerLoad>>,
    loads: usize,
}

impl GazetteerCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// The gazetteer for `manager`'s active packs: loaded on first use and
    /// again whenever a gazetteer pack is enabled, disabled, installed,
    /// updated or removed (or the folder changes); otherwise the cached
    /// load. Without active gazetteer packs this is the base gazetteer and
    /// reads nothing.
    pub fn get(&mut self, manager: &PackManager) -> Arc<GazetteerLoad> {
        let sig = signature(manager);
        if let (Some(old), Some(loaded)) = (&self.signature, &self.loaded) {
            if *old == sig {
                return loaded.clone();
            }
        }
        let load = Arc::new(if sig.len() == 1 {
            GazetteerLoad::base()
        } else {
            self.loads += 1;
            load_gazetteer_packs(manager)
        });
        self.signature = Some(sig);
        self.loaded = Some(load.clone());
        load
    }

    /// The current load, if [`Self::get`] ran and nothing changed since —
    /// without loading anything.
    pub fn peek(&self, manager: &PackManager) -> Option<&Arc<GazetteerLoad>> {
        (self.signature.as_ref() == Some(&signature(manager)))
            .then_some(self.loaded.as_ref())
            .flatten()
    }

    /// Forgets the cached load, so the next [`Self::get`] reads the packs
    /// again. Call it after re-scanning the pack folder
    /// ([`PackManager::refresh`]): a pack whose read failed (e.g. a file was
    /// briefly damaged) keeps the same manifest, so only this retries it.
    pub fn invalidate(&mut self) {
        self.signature = None;
        self.loaded = None;
    }

    /// How many times packs were actually read (for tests and diagnostics).
    pub fn load_count(&self) -> usize {
        self.loads
    }
}
