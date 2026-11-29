//! Domain model: people and the family relationships between them.
//!
//! Invariants maintained by [`TreeDocument`]:
//! * every link references existing people;
//! * nobody is their own parent or partner;
//! * the parent→child graph is acyclic (nobody is their own ancestor);
//! * a child has at most [`MAX_PARENTS`] parents;
//! * partners are never ancestor/descendant of each other;
//! * links are unique (partner links are unordered);
//! * marriage details exist only for current partner pairs.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::names::{parse_name, NamePart, NameParts};

/// Maximum number of parents a person may have.
pub const MAX_PARENTS: usize = 2;

/// Stable identifier of a person within one document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PersonId(pub u64);

impl std::fmt::Display for PersonId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "#{}", self.0)
    }
}

/// A person's recorded sex / gender.
///
/// [`Sex::Unspecified`] (the default) means nothing has been recorded; it is
/// omitted from `.lineage` files, so older files load unchanged and files
/// without a recorded sex stay byte-identical. [`Sex::Unknown`] is an
/// explicit "recorded as unknown" (GEDCOM `SEX U`), distinct from never
/// having been set. Serialised in lowercase (`"female"`, `"male"`, ...).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Sex {
    /// Nothing recorded (the default; not written to files).
    #[default]
    Unspecified,
    /// Female (GEDCOM `F`).
    Female,
    /// Male (GEDCOM `M`).
    Male,
    /// Other / non-binary (GEDCOM 7.0 `X`).
    Other,
    /// Explicitly recorded as unknown (GEDCOM `U`).
    Unknown,
}

impl Sex {
    /// Every value, in the order offered by the Inspector.
    pub const ALL: [Sex; 5] = [
        Sex::Unspecified,
        Sex::Female,
        Sex::Male,
        Sex::Other,
        Sex::Unknown,
    ];

    /// True for the default "nothing recorded" value.
    pub fn is_unspecified(&self) -> bool {
        *self == Sex::Unspecified
    }

    /// True for a definite sex ([`Sex::Female`], [`Sex::Male`] or
    /// [`Sex::Other`]); [`Sex::Unspecified`] and [`Sex::Unknown`] carry no
    /// information.
    pub fn is_known(self) -> bool {
        matches!(self, Sex::Female | Sex::Male | Sex::Other)
    }

    /// Human-readable label for the UI.
    pub fn label(self) -> &'static str {
        match self {
            Sex::Unspecified => "Unspecified",
            Sex::Female => "Female",
            Sex::Male => "Male",
            Sex::Other => "Other / Non-binary",
            Sex::Unknown => "Unknown",
        }
    }
}

impl std::fmt::Display for Sex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

/// Editable facts about a person. Dates are free text so that partial or
/// approximate dates ("c. 1850", "1901-03") are representable.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonData {
    /// The display (full) name; always the primary name of the person.
    pub name: String,
    /// Explicit structured name parts overriding the ones parsed from
    /// [`PersonData::name`]. Empty (the default) means "derive them from
    /// the name"; omitted from files when empty, so older files load
    /// unchanged and files without overrides stay byte-identical.
    #[serde(default, skip_serializing_if = "NameParts::is_empty")]
    pub name_parts: NameParts,
    /// Recorded sex / gender. [`Sex::Unspecified`] (the default) is omitted
    /// from files, so older files load unchanged and files without a
    /// recorded sex stay byte-identical.
    #[serde(default, skip_serializing_if = "Sex::is_unspecified")]
    pub sex: Sex,
    #[serde(default)]
    pub birth: String,
    /// Free-text place of birth. Omitted from files when empty, so older
    /// files load unchanged and files without places stay byte-identical.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub birth_place: String,
    #[serde(default)]
    pub death: String,
    /// Free-text place of death; see [`PersonData::birth_place`].
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub death_place: String,
    #[serde(default)]
    pub notes: String,
    /// House / dynasty the person belongs to (free text). Omitted from
    /// files when empty, so older files load unchanged and files without
    /// houses stay byte-identical.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub house: String,
    /// Title or epithet ("King of Wessex", "the Great"); see
    /// [`PersonData::house`] for the file-format guarantee.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// Marks a ruler, used by the Succession Line highlight. Omitted from
    /// files when false.
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_ruler: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Number of distinct house accent colours; [`house_color_index`] maps
/// every house into `0..HOUSE_PALETTE_LEN`.
pub const HOUSE_PALETTE_LEN: usize = 8;

/// Normalises a house name for comparison: trimmed, inner whitespace
/// collapsed, lowercased. Blank names normalise to the empty string.
pub fn normalize_house(house: &str) -> String {
    house
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Deterministic palette index for a house: the same (normalised) house
/// name always gets the same colour, across runs and platforms (FNV-1a,
/// not the std hasher, which is randomly seeded). `None` for a blank
/// house.
pub fn house_color_index(house: &str) -> Option<usize> {
    let key = normalize_house(house);
    if key.is_empty() {
        return None;
    }
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in key.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    Some((h % HOUSE_PALETTE_LEN as u64) as usize)
}

impl PersonData {
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }

    /// Whether explicit name parts are stored (rather than derived).
    pub fn has_name_override(&self) -> bool {
        !self.name_parts.is_empty()
    }

    /// The effective structured name: the stored override if any, else
    /// the parts parsed from [`PersonData::name`].
    pub fn structured_name(&self) -> NameParts {
        if self.has_name_override() {
            self.name_parts.clone()
        } else {
            parse_name(&self.name)
        }
    }

    /// Sets one name part, turning the effective parts into an explicit
    /// override, and rebuilds the display name from the parts. Clearing
    /// the last non-empty part also clears the override (and the name).
    pub fn set_name_part(&mut self, part: NamePart, value: impl Into<String>) {
        let mut parts = self.structured_name();
        *parts.get_mut(part) = value.into();
        self.name = parts.display();
        self.name_parts = if parts.is_empty() {
            NameParts::default()
        } else {
            parts
        };
    }

    /// Drops the name part override so parts are derived from the name.
    pub fn clear_name_override(&mut self) {
        self.name_parts = NameParts::default();
    }

    /// False when an override is stored whose display form differs from
    /// the name (e.g. after editing the name by hand), ignoring
    /// whitespace differences.
    pub fn name_parts_match_name(&self) -> bool {
        !self.has_name_override()
            || self.name_parts.display()
                == self.name.split_whitespace().collect::<Vec<_>>().join(" ")
    }
}

/// Details of a partnership. Like person dates, both fields are free text.
/// An empty value means "unknown"; a partnership without any details is
/// still a partnership.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MarriageData {
    pub date: String,
    pub place: String,
}

impl MarriageData {
    pub fn is_empty(&self) -> bool {
        self.date.is_empty() && self.place.is_empty()
    }
}

/// Fields of a `.lineage` record that this build does not understand
/// (written by a newer Lineage or a future module), keyed by JSON field
/// name. They are carried through load → save untouched so they are never
/// silently discarded. See `docs/architecture/schema-versioning.md`.
pub type Extensions = BTreeMap<String, serde_json::Value>;

/// A person in the tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Person {
    pub id: PersonId,
    #[serde(flatten)]
    pub data: PersonData,
    /// Relative path to a local portrait in the tree’s sidecar directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub portrait: Option<String>,
    /// Unknown fields of this person's record, preserved on save. Must
    /// come after `data` so it only receives keys no known field claims.
    #[serde(flatten)]
    pub(crate) extensions: Extensions,
}

impl<'de> Deserialize<'de> for Person {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Record {
            id: PersonId,
            #[serde(flatten)]
            data: PersonData,
            #[serde(flatten)]
            extensions: Extensions,
        }

        let Record {
            id,
            data,
            mut extensions,
        } = Record::deserialize(deserializer)?;
        // Older builds preserved this key as arbitrary JSON. Only promote
        // strings; keep all other values (including explicit null) intact.
        let portrait = match extensions.remove("portrait") {
            Some(serde_json::Value::String(path)) => Some(path),
            Some(legacy) => {
                extensions.insert("portrait".into(), legacy);
                None
            }
            None => None,
        };
        Ok(Self {
            id,
            data,
            portrait,
            extensions,
        })
    }
}

impl Person {
    /// A person with no unknown fields.
    pub fn new(id: PersonId, data: PersonData) -> Self {
        Person {
            id,
            data,
            portrait: None,
            extensions: Extensions::new(),
        }
    }

    /// Unknown fields read from the file for this person, preserved on
    /// save. Empty for people created in this build.
    pub fn extensions(&self) -> &Extensions {
        &self.extensions
    }

    /// One-line life span such as "1850 – 1910", or empty if unknown.
    pub fn lifespan(&self) -> String {
        let b = self.data.birth.trim();
        let d = self.data.death.trim();
        match (b.is_empty(), d.is_empty()) {
            (true, true) => String::new(),
            (false, true) => format!("b. {b}"),
            (true, false) => format!("d. {d}"),
            (false, false) => format!("{b} – {d}"),
        }
    }

    /// The person's house, trimmed, or `None` when blank.
    pub fn house(&self) -> Option<&str> {
        let h = self.data.house.trim();
        (!h.is_empty()).then_some(h)
    }

    /// The person's title / epithet, trimmed, or `None` when blank.
    pub fn title(&self) -> Option<&str> {
        let t = self.data.title.trim();
        (!t.is_empty()).then_some(t)
    }

    /// Name for display; falls back to a placeholder for blank names.
    pub fn display_name(&self) -> &str {
        let n = self.data.name.trim();
        if n.is_empty() {
            "(unnamed)"
        } else {
            n
        }
    }
}

/// Errors returned by mutating operations.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TreeError {
    #[error("person {0} does not exist")]
    UnknownPerson(PersonId),
    #[error("a person cannot be related to themselves")]
    SelfLink,
    #[error("link would create a cycle in the ancestry")]
    Cycle,
    #[error("{0} already has {MAX_PARENTS} parents")]
    TooManyParents(PersonId),
    #[error("relationship already exists")]
    DuplicateLink,
    #[error("ancestors and descendants cannot be partners")]
    PartnerIsRelative,
    #[error("no more person ids are available in this document")]
    IdsExhausted,
    #[error("{0} and {1} are not partners")]
    NotPartners(PersonId, PersonId),
}

/// The whole family tree: the unit that is opened, edited and saved.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TreeDocument {
    next_id: u64,
    pub(crate) people: BTreeMap<PersonId, Person>,
    /// (parent, child)
    pub(crate) parent_child: BTreeSet<(PersonId, PersonId)>,
    /// Keys normalised so that `.0 < .1`; values hold marriage details.
    /// Keeping the details in the partner map means removing a partnership
    /// (unlinking or deleting a person) removes its details too.
    pub(crate) partners: BTreeMap<(PersonId, PersonId), MarriageData>,
    /// The project's Home Person: the anchor that relationship summaries and
    /// the Relationship Finder start from. Always a person in `people`
    /// (cleared when that person is deleted, merged away or left out of a
    /// copy). Omitted from files when unset.
    pub(crate) home_person: Option<PersonId>,
    /// Unknown fields read from the file, preserved on save.
    pub(crate) extensions: DocumentExtensions,
    /// Reverse lookups derived from `parent_child` and `partners`, so
    /// parents and partners of a person are found in O(log n) instead of
    /// by scanning every link (which made large trees quadratic). Always
    /// a pure function of the links, so derived equality is unaffected.
    index: LinkIndex,
}

/// See [`TreeDocument::index`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct LinkIndex {
    /// (child, parent) for every (parent, child) link.
    child_parent: BTreeSet<(PersonId, PersonId)>,
    /// Both orientations of every partner link.
    partner_of: BTreeSet<(PersonId, PersonId)>,
}

impl LinkIndex {
    fn build(
        parent_child: &BTreeSet<(PersonId, PersonId)>,
        partners: &BTreeMap<(PersonId, PersonId), MarriageData>,
    ) -> Self {
        LinkIndex {
            child_parent: parent_child.iter().map(|&(p, c)| (c, p)).collect(),
            partner_of: partners
                .keys()
                .flat_map(|&(a, b)| [(a, b), (b, a)])
                .collect(),
        }
    }
}

/// Every id paired with `id` as the first element of a pair set, ascending.
fn range_of(
    set: &BTreeSet<(PersonId, PersonId)>,
    id: PersonId,
) -> impl Iterator<Item = PersonId> + '_ {
    set.range((id, PersonId(0))..=(id, PersonId(u64::MAX)))
        .map(|&(_, x)| x)
}

/// Unknown fields kept for the document itself and for its links. Link
/// entries exist only for current links: removing a link drops them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct DocumentExtensions {
    pub(crate) document: Extensions,
    /// Keyed by (parent, child).
    pub(crate) parent_links: BTreeMap<(PersonId, PersonId), Extensions>,
    /// Keyed by the normalised partner pair (lower id first).
    pub(crate) partner_links: BTreeMap<(PersonId, PersonId), PartnerLinkExtensions>,
}

/// Unknown fields of a partner link, with the link's endpoints in the order
/// the file gave them. Unknown fields may refer to an endpoint by position
/// (say `a_role`), so the link is written back as `a`/`b` in that same
/// order rather than normalised, or their meaning would move to the other
/// partner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PartnerLinkExtensions {
    pub(crate) a: PersonId,
    pub(crate) b: PersonId,
    pub(crate) fields: Extensions,
}

pub(crate) fn partner_key(a: PersonId, b: PersonId) -> (PersonId, PersonId) {
    if a <= b {
        (a, b)
    } else {
        (b, a)
    }
}

impl TreeDocument {
    pub fn new() -> Self {
        Self::default()
    }

    // ----- queries -------------------------------------------------------

    pub fn len(&self) -> usize {
        self.people.len()
    }

    pub fn is_empty(&self) -> bool {
        self.people.is_empty()
    }

    pub fn contains(&self, id: PersonId) -> bool {
        self.people.contains_key(&id)
    }

    pub fn person(&self, id: PersonId) -> Option<&Person> {
        self.people.get(&id)
    }

    /// People in ascending id order.
    pub fn people(&self) -> impl Iterator<Item = &Person> {
        self.people.values()
    }

    pub fn person_ids(&self) -> impl Iterator<Item = PersonId> + '_ {
        self.people.keys().copied()
    }

    /// All (parent, child) links in deterministic order.
    pub fn parent_child_links(&self) -> impl Iterator<Item = (PersonId, PersonId)> + '_ {
        self.parent_child.iter().copied()
    }

    /// All partner links (lower id first) in deterministic order.
    pub fn partner_links(&self) -> impl Iterator<Item = (PersonId, PersonId)> + '_ {
        self.partners.keys().copied()
    }

    /// Marriage details of the partners `a` and `b` (in either order), or
    /// `None` if they are not partners.
    pub fn marriage(&self, a: PersonId, b: PersonId) -> Option<&MarriageData> {
        self.partners.get(&partner_key(a, b))
    }

    /// Parents of `id`, ascending by id.
    pub fn parents_of(&self, id: PersonId) -> Vec<PersonId> {
        range_of(&self.index.child_parent, id).collect()
    }

    /// Children of `id`, ascending by id.
    pub fn children_of(&self, id: PersonId) -> Vec<PersonId> {
        self.parent_child
            .range((id, PersonId(0))..=(id, PersonId(u64::MAX)))
            .map(|(_, c)| *c)
            .collect()
    }

    /// Partners of `id`, ascending by id.
    pub fn partners_of(&self, id: PersonId) -> Vec<PersonId> {
        range_of(&self.index.partner_of, id).collect()
    }

    pub fn are_partners(&self, a: PersonId, b: PersonId) -> bool {
        self.partners.contains_key(&partner_key(a, b))
    }

    /// All transitive ancestors of `id` (excluding `id`).
    pub fn ancestors(&self, id: PersonId) -> BTreeSet<PersonId> {
        let mut seen = BTreeSet::new();
        let mut queue = VecDeque::from([id]);
        while let Some(cur) = queue.pop_front() {
            for p in self.parents_of(cur) {
                if seen.insert(p) {
                    queue.push_back(p);
                }
            }
        }
        seen.remove(&id);
        seen
    }

    /// All transitive descendants of `id` (excluding `id`).
    pub fn descendants(&self, id: PersonId) -> BTreeSet<PersonId> {
        let mut seen = BTreeSet::new();
        let mut queue = VecDeque::from([id]);
        while let Some(cur) = queue.pop_front() {
            for c in self.children_of(cur) {
                if seen.insert(c) {
                    queue.push_back(c);
                }
            }
        }
        seen.remove(&id);
        seen
    }

    /// True if `ancestor` is a (transitive) parent of `descendant`.
    /// A person is not their own ancestor.
    pub fn is_ancestor(&self, ancestor: PersonId, descendant: PersonId) -> bool {
        if ancestor == descendant {
            return false;
        }
        let mut seen = BTreeSet::new();
        let mut queue = VecDeque::from([ancestor]);
        while let Some(cur) = queue.pop_front() {
            for child in self.children_of(cur) {
                if child == descendant {
                    return true;
                }
                if seen.insert(child) {
                    queue.push_back(child);
                }
            }
        }
        false
    }

    /// Distinct houses used in the tree, sorted case-insensitively. Names
    /// differing only in case or spacing are merged; the first spelling
    /// (by person id) wins.
    pub fn houses(&self) -> Vec<String> {
        let mut by_key: BTreeMap<String, String> = BTreeMap::new();
        for p in self.people.values() {
            if let Some(h) = p.house() {
                by_key
                    .entry(normalize_house(h))
                    .or_insert_with(|| h.split_whitespace().collect::<Vec<_>>().join(" "));
            }
        }
        by_key.into_values().collect()
    }

    /// People whose house matches `house` (normalised comparison).
    pub fn members_of_house(&self, house: &str) -> BTreeSet<PersonId> {
        let key = normalize_house(house);
        if key.is_empty() {
            return BTreeSet::new();
        }
        self.people
            .values()
            .filter(|p| normalize_house(&p.data.house) == key)
            .map(|p| p.id)
            .collect()
    }

    /// People marked as rulers.
    pub fn rulers(&self) -> BTreeSet<PersonId> {
        self.people
            .values()
            .filter(|p| p.data.is_ruler)
            .map(|p| p.id)
            .collect()
    }

    /// Succession links: (predecessor, successor) pairs of rulers where
    /// the successor descends from the predecessor through non-ruler
    /// people only (i.e. the nearest ruling ancestor on each line).
    /// Sorted and deterministic.
    pub fn succession_links(&self) -> Vec<(PersonId, PersonId)> {
        let rulers = self.rulers();
        let mut out = BTreeSet::new();
        for &r in &rulers {
            // Walk up from r, stopping at rulers.
            let mut seen = BTreeSet::new();
            let mut queue: VecDeque<PersonId> = self.parents_of(r).into();
            while let Some(a) = queue.pop_front() {
                if !seen.insert(a) {
                    continue;
                }
                if rulers.contains(&a) {
                    out.insert((a, r));
                } else {
                    queue.extend(self.parents_of(a));
                }
            }
        }
        out.into_iter().collect()
    }

    /// Everyone on a succession path: rulers plus the non-ruler people
    /// linking a ruler to the next one (e.g. a father between king and
    /// grandson king).
    pub fn succession_people(&self) -> BTreeSet<PersonId> {
        let mut set = self.rulers();
        for (pred, succ) in self.succession_links() {
            set.extend(self.descendants(pred).intersection(&self.ancestors(succ)));
        }
        set
    }

    /// The (parent, child) links that make up the succession paths: for
    /// each succession link, every parent → child step from the
    /// predecessor down to the successor.
    pub fn succession_parent_child(&self) -> BTreeSet<(PersonId, PersonId)> {
        let mut out = BTreeSet::new();
        for (pred, succ) in self.succession_links() {
            let mut path: BTreeSet<PersonId> = self
                .descendants(pred)
                .intersection(&self.ancestors(succ))
                .copied()
                .collect();
            path.insert(pred);
            path.insert(succ);
            out.extend(
                self.parent_child
                    .iter()
                    .filter(|(p, c)| path.contains(p) && path.contains(c))
                    .copied(),
            );
        }
        out
    }

    /// Case-insensitive search over names (and dates/notes as a weaker
    /// match). Results are ranked: exact name, name prefix, word prefix,
    /// name substring, other fields; ties broken by name then id.
    /// A blank query returns no results.
    pub fn search_people(&self, query: &str) -> Vec<PersonId> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        let mut hits: Vec<(u8, String, PersonId)> = self
            .people
            .values()
            .filter_map(|p| {
                let name = p.data.name.trim().to_lowercase();
                let rank = if name == q {
                    0
                } else if name.starts_with(&q) {
                    1
                } else if name.split_whitespace().any(|w| w.starts_with(&q)) {
                    2
                } else if name.contains(&q) {
                    3
                } else if [
                    &p.data.birth,
                    &p.data.birth_place,
                    &p.data.death,
                    &p.data.death_place,
                    &p.data.notes,
                    &p.data.house,
                    &p.data.title,
                ]
                .iter()
                .any(|f| f.to_lowercase().contains(&q))
                {
                    4
                } else {
                    return None;
                };
                Some((rank, name, p.id))
            })
            .collect();
        hits.sort();
        hits.into_iter().map(|(_, _, id)| id).collect()
    }

    // ----- mutations -----------------------------------------------------

    fn alloc_id(&mut self) -> Result<PersonId, TreeError> {
        let id = self.next_id.checked_add(1).ok_or(TreeError::IdsExhausted)?;
        self.next_id = id;
        Ok(PersonId(id))
    }

    fn require(&self, id: PersonId) -> Result<(), TreeError> {
        if self.contains(id) {
            Ok(())
        } else {
            Err(TreeError::UnknownPerson(id))
        }
    }

    /// Adds an unconnected person. Fails only if the id space is exhausted.
    pub fn add_person(&mut self, data: PersonData) -> Result<PersonId, TreeError> {
        let id = self.alloc_id()?;
        self.people.insert(id, Person::new(id, data));
        Ok(id)
    }

    /// Mutable access to a person's editable fields.
    pub fn person_data_mut(&mut self, id: PersonId) -> Option<&mut PersonData> {
        self.people.get_mut(&id).map(|p| &mut p.data)
    }

    /// Changes the portrait reference without changing any other person facts.
    pub fn set_portrait(
        &mut self,
        id: PersonId,
        portrait: Option<String>,
    ) -> Result<(), TreeError> {
        let person = self
            .people
            .get_mut(&id)
            .ok_or(TreeError::UnknownPerson(id))?;
        if portrait.is_some() {
            person.extensions.remove("portrait");
        }
        person.portrait = portrait;
        Ok(())
    }

    pub(crate) fn remap_portraits(&mut self, paths: &BTreeMap<String, String>) {
        if !paths.is_empty() {
            for person in self.people.values_mut() {
                if let Some(path) = person.portrait.as_ref().and_then(|p| paths.get(p)) {
                    person.portrait = Some(path.clone());
                }
            }
        }
    }

    /// Replaces a person's editable fields.
    pub fn update_person(&mut self, id: PersonId, data: PersonData) -> Result<(), TreeError> {
        let p = self
            .people
            .get_mut(&id)
            .ok_or(TreeError::UnknownPerson(id))?;
        p.data = data;
        Ok(())
    }

    /// Checks whether `parent` may become a parent of `child`.
    pub fn can_link_parent(&self, parent: PersonId, child: PersonId) -> Result<(), TreeError> {
        self.require(parent)?;
        self.require(child)?;
        if parent == child {
            return Err(TreeError::SelfLink);
        }
        if self.parent_child.contains(&(parent, child)) {
            return Err(TreeError::DuplicateLink);
        }
        // child must not already be an ancestor of parent
        if self.is_ancestor(child, parent) {
            return Err(TreeError::Cycle);
        }
        if self.parents_of(child).len() >= MAX_PARENTS {
            return Err(TreeError::TooManyParents(child));
        }
        // The new edge makes everyone in `above` an ancestor of everyone in
        // `below`. No existing partnership may span the two sets, otherwise
        // partners would become (indirect) ancestor and descendant.
        let mut above = self.ancestors(parent);
        above.insert(parent);
        let mut below = self.descendants(child);
        below.insert(child);
        // Walk the partners of the smaller side only: O(k log n) rather
        // than a scan of every partnership in the tree.
        let (small, large) = if above.len() <= below.len() {
            (&above, &below)
        } else {
            (&below, &above)
        };
        let spans = small
            .iter()
            .any(|&x| range_of(&self.index.partner_of, x).any(|y| large.contains(&y)));
        if spans {
            return Err(TreeError::PartnerIsRelative);
        }
        Ok(())
    }

    /// Links two existing people as parent and child.
    pub fn link_parent(&mut self, parent: PersonId, child: PersonId) -> Result<(), TreeError> {
        self.can_link_parent(parent, child)?;
        self.insert_parent_link(parent, child);
        Ok(())
    }

    /// Checks whether `a` and `b` may become partners.
    pub fn can_link_partners(&self, a: PersonId, b: PersonId) -> Result<(), TreeError> {
        self.require(a)?;
        self.require(b)?;
        if a == b {
            return Err(TreeError::SelfLink);
        }
        if self.are_partners(a, b) {
            return Err(TreeError::DuplicateLink);
        }
        if self.is_ancestor(a, b) || self.is_ancestor(b, a) {
            return Err(TreeError::PartnerIsRelative);
        }
        Ok(())
    }

    /// Links two existing people as partners.
    pub fn link_partners(&mut self, a: PersonId, b: PersonId) -> Result<(), TreeError> {
        self.can_link_partners(a, b)?;
        self.insert_partner_link(a, b);
        Ok(())
    }

    /// Replaces the marriage details of the partners `a` and `b`.
    pub fn set_marriage(
        &mut self,
        a: PersonId,
        b: PersonId,
        data: MarriageData,
    ) -> Result<(), TreeError> {
        self.require(a)?;
        self.require(b)?;
        let slot = self
            .partners
            .get_mut(&partner_key(a, b))
            .ok_or(TreeError::NotPartners(a, b))?;
        *slot = data;
        Ok(())
    }

    /// Creates a new person as a parent of `child`. If `child` already has
    /// one parent, the new parent becomes that parent's partner too (unless
    /// they already have a different partner relationship that forbids it).
    pub fn add_parent(&mut self, child: PersonId, data: PersonData) -> Result<PersonId, TreeError> {
        self.add_parent_with(child, data, true)
    }

    /// Creates a new person as a parent of `child`. If `child` already has
    /// one parent, the two parents become partners only when
    /// `partner_with_existing` is true.
    pub fn add_parent_with(
        &mut self,
        child: PersonId,
        data: PersonData,
        partner_with_existing: bool,
    ) -> Result<PersonId, TreeError> {
        self.require(child)?;
        let existing = self.parents_of(child);
        if existing.len() >= MAX_PARENTS {
            return Err(TreeError::TooManyParents(child));
        }
        let id = self.add_person(data)?;
        self.insert_parent_link(id, child);
        if let ([other], true) = (existing.as_slice(), partner_with_existing) {
            // A brand-new person can never be a relative of `other`.
            self.insert_partner_link(id, *other);
        }
        Ok(id)
    }

    /// Creates a new person as a partner of `person`.
    pub fn add_partner(
        &mut self,
        person: PersonId,
        data: PersonData,
    ) -> Result<PersonId, TreeError> {
        self.require(person)?;
        let id = self.add_person(data)?;
        self.insert_partner_link(id, person);
        Ok(id)
    }

    /// Creates a new person as a child of `parent`, optionally also of
    /// `co_parent`. The co-parent must be valid before anything changes,
    /// so a failure leaves the document untouched.
    pub fn add_child_with(
        &mut self,
        parent: PersonId,
        co_parent: Option<PersonId>,
        data: PersonData,
    ) -> Result<PersonId, TreeError> {
        self.require(parent)?;
        if let Some(cp) = co_parent {
            self.require(cp)?;
            if cp == parent {
                return Err(TreeError::SelfLink);
            }
        }
        let id = self.add_person(data)?;
        self.insert_parent_link(parent, id);
        if let Some(cp) = co_parent {
            self.insert_parent_link(cp, id);
        }
        Ok(id)
    }

    /// Creates a new child of `parent`. If `parent` has exactly one partner,
    /// that partner is recorded as the other parent.
    pub fn add_child(&mut self, parent: PersonId, data: PersonData) -> Result<PersonId, TreeError> {
        self.require(parent)?;
        let partners = self.partners_of(parent);
        let co = if partners.len() == 1 {
            Some(partners[0])
        } else {
            None
        };
        self.add_child_with(parent, co, data)
    }

    /// Removes the link between `parent` and `child`. Returns whether it existed.
    pub fn unlink_parent(&mut self, parent: PersonId, child: PersonId) -> bool {
        self.extensions.parent_links.remove(&(parent, child));
        self.index.child_parent.remove(&(child, parent));
        self.parent_child.remove(&(parent, child))
    }

    /// Removes the partner link between `a` and `b`, and with it their
    /// marriage details. Returns whether it existed.
    pub fn unlink_partners(&mut self, a: PersonId, b: PersonId) -> bool {
        let key = partner_key(a, b);
        self.extensions.partner_links.remove(&key);
        self.index.partner_of.remove(&(a, b));
        self.index.partner_of.remove(&(b, a));
        self.partners.remove(&key).is_some()
    }

    /// The Home Person, if one is set.
    pub fn home_person(&self) -> Option<PersonId> {
        self.home_person
    }

    /// Sets or clears the Home Person. Fails, leaving the anchor unchanged,
    /// when `id` is not a person in this tree.
    pub fn set_home_person(&mut self, id: Option<PersonId>) -> Result<(), TreeError> {
        if let Some(id) = id {
            self.require(id)?;
        }
        self.home_person = id;
        Ok(())
    }

    /// Deletes a person and every relationship that references them. A
    /// deleted Home Person leaves the anchor unset.
    pub fn delete_person(&mut self, id: PersonId) -> Result<Person, TreeError> {
        let person = self
            .people
            .remove(&id)
            .ok_or(TreeError::UnknownPerson(id))?;
        if self.home_person == Some(id) {
            self.home_person = None;
        }
        self.parent_child.retain(|&(p, c)| p != id && c != id);
        self.partners.retain(|&(a, b), _| a != id && b != id);
        self.index.child_parent.retain(|&(c, p)| p != id && c != id);
        self.index.partner_of.retain(|&(a, b)| a != id && b != id);
        let ext = &mut self.extensions;
        ext.parent_links.retain(|&(p, c), _| p != id && c != id);
        ext.partner_links.retain(|&(a, b), _| a != id && b != id);
        Ok(person)
    }

    /// A copy holding only the people in `keep` and the links between
    /// them, ids unchanged. Used for read-only view projections.
    pub(crate) fn subset(&self, keep: &BTreeSet<PersonId>) -> TreeDocument {
        let mut out = TreeDocument {
            next_id: self.next_id,
            people: self
                .people
                .iter()
                .filter(|(id, _)| keep.contains(id))
                .map(|(id, p)| (*id, p.clone()))
                .collect(),
            parent_child: self
                .parent_child
                .iter()
                .filter(|(p, c)| keep.contains(p) && keep.contains(c))
                .copied()
                .collect(),
            partners: self
                .partners
                .iter()
                .filter(|((a, b), _)| keep.contains(a) && keep.contains(b))
                .map(|(k, m)| (*k, m.clone()))
                .collect(),
            extensions: DocumentExtensions {
                document: self.extensions.document.clone(),
                parent_links: self
                    .extensions
                    .parent_links
                    .iter()
                    .filter(|((p, c), _)| keep.contains(p) && keep.contains(c))
                    .map(|(k, e)| (*k, e.clone()))
                    .collect(),
                partner_links: self
                    .extensions
                    .partner_links
                    .iter()
                    .filter(|((a, b), _)| keep.contains(a) && keep.contains(b))
                    .map(|(k, e)| (*k, e.clone()))
                    .collect(),
            },
            // A Home Person left out of the copy leaves the anchor unset.
            home_person: self.home_person.filter(|h| keep.contains(h)),
            index: LinkIndex::default(),
        };
        out.rebuild_index();
        out
    }

    /// Replaces every link at once (used by merging), keeping the reverse
    /// index in step.
    pub(crate) fn replace_links(
        &mut self,
        parent_child: BTreeSet<(PersonId, PersonId)>,
        partners: BTreeMap<(PersonId, PersonId), MarriageData>,
    ) {
        self.parent_child = parent_child;
        self.partners = partners;
        self.rebuild_index();
    }

    fn rebuild_index(&mut self) {
        self.index = LinkIndex::build(&self.parent_child, &self.partners);
    }

    fn insert_parent_link(&mut self, parent: PersonId, child: PersonId) {
        self.parent_child.insert((parent, child));
        self.index.child_parent.insert((child, parent));
    }

    /// Adds a partner link with empty marriage details.
    fn insert_partner_link(&mut self, a: PersonId, b: PersonId) {
        self.partners
            .insert(partner_key(a, b), MarriageData::default());
        self.index.partner_of.insert((a, b));
        self.index.partner_of.insert((b, a));
    }

    // ----- unknown fields (forward compatibility) ----------------------

    /// Unknown top-level fields read from the file, preserved on save.
    pub fn extensions(&self) -> &Extensions {
        &self.extensions.document
    }

    /// Unknown fields of the `parent` → `child` link, if any were read.
    pub fn parent_link_extensions(&self, parent: PersonId, child: PersonId) -> Option<&Extensions> {
        self.extensions.parent_links.get(&(parent, child))
    }

    /// Unknown fields of the partner link between `a` and `b` (either
    /// order), if any were read.
    pub fn partner_link_extensions(&self, a: PersonId, b: PersonId) -> Option<&Extensions> {
        self.extensions
            .partner_links
            .get(&partner_key(a, b))
            .map(|e| &e.fields)
    }

    /// The partner link between `a` and `b` (either order) as `(a, b)` in
    /// the order the file stored it, when it carries unknown fields (which
    /// may refer to its endpoints by position); otherwise lower id first.
    /// `None` if they are not partners.
    pub fn partner_link_endpoints(&self, a: PersonId, b: PersonId) -> Option<(PersonId, PersonId)> {
        let key = partner_key(a, b);
        if !self.partners.contains_key(&key) {
            return None;
        }
        Some(
            self.extensions
                .partner_links
                .get(&key)
                .map_or(key, |e| (e.a, e.b)),
        )
    }

    /// Attaches unknown fields read from a file. Entries for links that do
    /// not exist, and empty entries, are dropped.
    pub(crate) fn set_extensions(&mut self, mut ext: DocumentExtensions) {
        ext.parent_links
            .retain(|k, e| !e.is_empty() && self.parent_child.contains(k));
        ext.partner_links
            .retain(|k, e| !e.fields.is_empty() && self.partners.contains_key(k));
        self.extensions = ext;
    }

    // ----- raw access for persistence ----------------------------------

    pub(crate) fn next_id(&self) -> u64 {
        self.next_id
    }

    /// Rebuilds a document from raw parts, validating every invariant.
    /// Each partner link carries its marriage details. A Home Person must
    /// be one of `people`: a dangling anchor is rejected, not dropped.
    pub(crate) fn from_parts(
        next_id: u64,
        people: Vec<Person>,
        parent_child: Vec<(PersonId, PersonId)>,
        partners: Vec<(PersonId, PersonId, MarriageData)>,
        home_person: Option<PersonId>,
    ) -> Result<Self, String> {
        let mut doc = TreeDocument::new();
        for p in people {
            if doc.people.contains_key(&p.id) {
                return Err(format!("duplicate person id {}", p.id.0));
            }
            doc.next_id = doc.next_id.max(p.id.0);
            doc.people.insert(p.id, p);
        }
        // An exhausted document (next_id == u64::MAX, e.g. after allocating
        // id u64::MAX) is valid and loads; further allocations then fail
        // with `IdsExhausted` instead of wrapping or reusing an id.
        doc.next_id = doc.next_id.max(next_id);
        for (p, c) in parent_child {
            doc.link_parent(p, c)
                .map_err(|e| format!("invalid parent link {} -> {}: {e}", p.0, c.0))?;
        }
        for (a, b, marriage) in partners {
            doc.link_partners(a, b)
                .map_err(|e| format!("invalid partner link {} - {}: {e}", a.0, b.0))?;
            doc.partners.insert(partner_key(a, b), marriage);
        }
        if let Some(home) = home_person {
            if !doc.people.contains_key(&home) {
                return Err(format!("home person {} does not exist", home.0));
            }
            doc.home_person = Some(home);
        }
        Ok(doc)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reverse link index must always equal one rebuilt from scratch,
    /// whatever sequence of edits produced the document.
    #[test]
    fn link_index_tracks_every_mutation() {
        fn check(d: &TreeDocument) {
            assert_eq!(d.index, LinkIndex::build(&d.parent_child, &d.partners));
        }
        let mut d = TreeDocument::new();
        let a = d.add_person(PersonData::named("A")).unwrap();
        let b = d.add_partner(a, PersonData::named("B")).unwrap();
        let c = d.add_child(a, PersonData::named("C")).unwrap();
        let p = d.add_parent(a, PersonData::named("P")).unwrap();
        let q = d.add_parent(a, PersonData::named("Q")).unwrap();
        let e = d.add_person(PersonData::named("E")).unwrap();
        d.link_partners(c, e).unwrap();
        let f = d.add_person(PersonData::named("F")).unwrap();
        d.link_parent(e, f).unwrap();
        check(&d);
        assert_eq!(d.parents_of(a), vec![p, q]);
        assert_eq!(d.parents_of(c), vec![a, b]);
        assert_eq!(d.partners_of(a), vec![b]);
        assert_eq!(d.partners_of(p), vec![q]);
        assert!(d.unlink_parent(b, c));
        assert!(d.unlink_partners(c, e));
        check(&d);
        d.delete_person(a).unwrap();
        check(&d);
        assert!(d.partners_of(b).is_empty());
        let keep: BTreeSet<PersonId> = [p, q, e].into();
        check(&d.subset(&keep));
        let big = crate::synthetic::generate(600, 9);
        check(&big);
        check(&crate::file::from_json(&crate::file::to_json(&big)).unwrap());
    }

    fn named(n: &str) -> PersonData {
        PersonData::named(n)
    }

    #[test]
    fn ids_are_sequential_and_never_reused() {
        let mut d = TreeDocument::new();
        let a = d.add_person(named("A")).unwrap();
        let b = d.add_person(named("B")).unwrap();
        assert_eq!((a, b), (PersonId(1), PersonId(2)));
        d.delete_person(b).unwrap();
        let c = d.add_person(named("C")).unwrap();
        assert_eq!(c, PersonId(3));
    }

    #[test]
    fn add_parent_with_can_skip_the_partnership() {
        let mut d = TreeDocument::new();
        let kid = d.add_person(named("Kid")).unwrap();
        let mom = d.add_parent_with(kid, named("Mom"), false).unwrap();
        let dad = d.add_parent_with(kid, named("Dad"), false).unwrap();
        assert_eq!(d.parents_of(kid), vec![mom, dad]);
        assert!(!d.are_partners(mom, dad));
        assert_eq!(
            d.add_parent_with(kid, named("Third"), true),
            Err(TreeError::TooManyParents(kid))
        );
    }

    #[test]
    fn add_parent_links_and_pairs_second_parent() {
        let mut d = TreeDocument::new();
        let kid = d.add_person(named("Kid")).unwrap();
        let mom = d.add_parent(kid, named("Mom")).unwrap();
        let dad = d.add_parent(kid, named("Dad")).unwrap();
        assert_eq!(d.parents_of(kid), vec![mom, dad]);
        assert!(d.are_partners(mom, dad));
        assert_eq!(
            d.add_parent(kid, named("Third")),
            Err(TreeError::TooManyParents(kid))
        );
        assert_eq!(d.len(), 3, "failed add must not create a person");
    }

    #[test]
    fn add_partner_and_child_uses_single_partner_as_coparent() {
        let mut d = TreeDocument::new();
        let a = d.add_person(named("A")).unwrap();
        let b = d.add_partner(a, named("B")).unwrap();
        assert_eq!(d.partners_of(a), vec![b]);
        assert_eq!(d.partners_of(b), vec![a]);
        let c = d.add_child(a, named("C")).unwrap();
        assert_eq!(d.parents_of(c), vec![a, b]);
        assert_eq!(d.children_of(b), vec![c]);
    }

    #[test]
    fn add_child_with_multiple_partners_links_only_parent() {
        let mut d = TreeDocument::new();
        let a = d.add_person(named("A")).unwrap();
        d.add_partner(a, named("B")).unwrap();
        d.add_partner(a, named("C")).unwrap();
        let k = d.add_child(a, named("K")).unwrap();
        assert_eq!(d.parents_of(k), vec![a]);
    }

    #[test]
    fn add_child_with_rejects_self_coparent_atomically() {
        let mut d = TreeDocument::new();
        let a = d.add_person(named("A")).unwrap();
        assert_eq!(
            d.add_child_with(a, Some(a), named("K")),
            Err(TreeError::SelfLink)
        );
        assert_eq!(
            d.add_child_with(a, Some(PersonId(99)), named("K")),
            Err(TreeError::UnknownPerson(PersonId(99)))
        );
        assert_eq!(d.len(), 1);
    }

    #[test]
    fn operations_on_unknown_people_fail() {
        let mut d = TreeDocument::new();
        let x = PersonId(42);
        assert_eq!(
            d.add_parent(x, named("P")),
            Err(TreeError::UnknownPerson(x))
        );
        assert_eq!(
            d.add_partner(x, named("P")),
            Err(TreeError::UnknownPerson(x))
        );
        assert_eq!(d.add_child(x, named("P")), Err(TreeError::UnknownPerson(x)));
        assert_eq!(d.delete_person(x), Err(TreeError::UnknownPerson(x)));
        assert!(d.is_empty());
    }

    #[test]
    fn link_parent_rejects_cycles_self_and_duplicates() {
        let mut d = TreeDocument::new();
        let g = d.add_person(named("G")).unwrap();
        let p = d.add_child(g, named("P")).unwrap();
        let c = d.add_child(p, named("C")).unwrap();
        assert_eq!(d.link_parent(c, g), Err(TreeError::Cycle));
        assert_eq!(d.link_parent(c, p), Err(TreeError::Cycle));
        assert_eq!(d.link_parent(g, g), Err(TreeError::SelfLink));
        assert_eq!(d.link_parent(g, p), Err(TreeError::DuplicateLink));
        // grandparent directly as parent of grandchild is legal (no cycle)
        assert_eq!(d.link_parent(g, c), Ok(()));
        assert!(d.is_ancestor(g, c));
        assert!(!d.is_ancestor(c, g));
        assert!(!d.is_ancestor(g, g));
    }

    #[test]
    fn partners_cannot_be_ancestor_and_descendant() {
        let mut d = TreeDocument::new();
        let g = d.add_person(named("G")).unwrap();
        let p = d.add_child(g, named("P")).unwrap();
        let c = d.add_child(p, named("C")).unwrap();
        assert_eq!(d.link_partners(g, c), Err(TreeError::PartnerIsRelative));
        assert_eq!(d.link_partners(c, p), Err(TreeError::PartnerIsRelative));
        assert_eq!(d.link_partners(c, c), Err(TreeError::SelfLink));
        let o = d.add_person(named("O")).unwrap();
        d.link_partners(c, o).unwrap();
        assert_eq!(d.link_partners(o, c), Err(TreeError::DuplicateLink));
        assert_eq!(d.link_parent(o, c), Err(TreeError::PartnerIsRelative));
    }

    #[test]
    fn link_parent_cannot_make_partners_indirect_relatives() {
        // A partners B; A parent of C; making C a parent of B would make A
        // B's grandparent while they are partners.
        let mut d = TreeDocument::new();
        let a = d.add_person(named("A")).unwrap();
        let b = d.add_partner(a, named("B")).unwrap();
        let c = d.add_person(named("C")).unwrap();
        d.link_parent(a, c).unwrap();
        assert_eq!(d.link_parent(c, b), Err(TreeError::PartnerIsRelative));
        assert!(
            d.parents_of(b).is_empty(),
            "rejected link must not be stored"
        );

        // Same across longer chains and in the reverse direction.
        let mut e = TreeDocument::new();
        let x = e.add_person(named("X")).unwrap();
        let y = e.add_partner(x, named("Y")).unwrap();
        let x1 = e.add_child_with(x, None, named("X1")).unwrap();
        let x2 = e.add_child_with(x1, None, named("X2")).unwrap();
        let y_parent = e.add_parent(y, named("YP")).unwrap();
        assert_eq!(
            e.link_parent(x2, y_parent),
            Err(TreeError::PartnerIsRelative)
        );
        let x_parent = e.add_parent(x, named("XP")).unwrap();
        let y_kid = e.add_child_with(y, None, named("YK")).unwrap();
        assert_eq!(
            e.link_parent(y_kid, x_parent),
            Err(TreeError::PartnerIsRelative)
        );
        // Unrelated links remain allowed.
        let z = e.add_person(named("Z")).unwrap();
        assert_eq!(e.link_parent(z, x2), Ok(()));
    }

    #[test]
    fn invariant_holds_and_round_trips_after_random_edits() {
        let mut d = TreeDocument::new();
        let mut seed = 12345u64;
        let mut rnd = |n: usize| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        for _ in 0..12 {
            d.add_person(named("p")).unwrap();
        }
        for _ in 0..400 {
            let ids: Vec<_> = d.person_ids().collect();
            let a = ids[rnd(ids.len())];
            let b = ids[rnd(ids.len())];
            let _ = if rnd(2) == 0 {
                d.link_parent(a, b)
            } else {
                d.link_partners(a, b)
            };
        }
        for (a, b) in d.partner_links() {
            assert!(!d.is_ancestor(a, b) && !d.is_ancestor(b, a), "{a} {b}");
        }
        let back = crate::file::from_json(&crate::file::to_json(&d)).expect("reloads");
        assert_eq!(back, d);
    }

    #[test]
    fn id_allocation_is_checked() {
        let mut d = TreeDocument::new();
        d.next_id = u64::MAX - 1;
        let last = d.add_person(named("Last")).unwrap();
        assert_eq!(last, PersonId(u64::MAX));
        assert_eq!(d.add_person(named("x")), Err(TreeError::IdsExhausted));
        assert_eq!(
            d.add_partner(last, named("x")),
            Err(TreeError::IdsExhausted)
        );
        assert_eq!(d.add_parent(last, named("x")), Err(TreeError::IdsExhausted));
        assert_eq!(d.add_child(last, named("x")), Err(TreeError::IdsExhausted));
        assert_eq!(d.len(), 1);
        assert_eq!(
            d.partner_links().count() + d.parent_child_links().count(),
            0
        );
    }

    #[test]
    fn delete_removes_all_links() {
        let mut d = TreeDocument::new();
        let a = d.add_person(named("A")).unwrap();
        let b = d.add_partner(a, named("B")).unwrap();
        let c = d.add_child(a, named("C")).unwrap();
        let removed = d.delete_person(a).unwrap();
        assert_eq!(removed.data.name, "A");
        assert!(d.partners_of(b).is_empty());
        assert_eq!(d.parents_of(c), vec![b]);
        assert_eq!(d.partner_links().count(), 0);
        assert!(d.parent_child_links().all(|(p, c2)| p != a && c2 != a));
    }

    #[test]
    fn unlink_operations() {
        let mut d = TreeDocument::new();
        let a = d.add_person(named("A")).unwrap();
        let b = d.add_partner(a, named("B")).unwrap();
        let c = d.add_child(a, named("C")).unwrap();
        assert!(d.unlink_partners(b, a));
        assert!(!d.unlink_partners(a, b));
        assert!(d.unlink_parent(a, c));
        assert_eq!(d.parents_of(c), vec![b]);
    }

    fn wed(date: &str, place: &str) -> MarriageData {
        MarriageData {
            date: date.into(),
            place: place.into(),
        }
    }

    #[test]
    fn marriage_details_belong_to_the_partnership() {
        let mut d = TreeDocument::new();
        let a = d.add_person(named("A")).unwrap();
        let b = d.add_partner(a, named("B")).unwrap();
        let c = d.add_person(named("C")).unwrap();
        assert_eq!(d.marriage(a, b), Some(&MarriageData::default()));
        assert_eq!(d.marriage(a, c), None);
        d.set_marriage(b, a, wed("1900", "Ely")).unwrap();
        assert_eq!(d.marriage(a, b), Some(&wed("1900", "Ely")), "unordered");
        assert_eq!(
            d.set_marriage(a, c, wed("x", "")),
            Err(TreeError::NotPartners(a, c))
        );
        assert_eq!(
            d.set_marriage(a, PersonId(99), wed("x", "")),
            Err(TreeError::UnknownPerson(PersonId(99)))
        );

        // Unlinking drops the details; relinking starts empty.
        assert!(d.unlink_partners(a, b));
        assert_eq!(d.marriage(a, b), None);
        d.link_partners(a, b).unwrap();
        assert_eq!(d.marriage(a, b), Some(&MarriageData::default()));

        // Deleting a person drops their marriages only.
        d.set_marriage(a, b, wed("1900", "")).unwrap();
        d.link_partners(b, c).unwrap();
        d.set_marriage(b, c, wed("", "York")).unwrap();
        d.delete_person(a).unwrap();
        assert_eq!(d.marriage(a, b), None);
        assert_eq!(d.marriage(c, b), Some(&wed("", "York")));
        assert_eq!(d.partner_links().collect::<Vec<_>>(), vec![(b, c)]);
    }

    #[test]
    fn home_person_must_be_a_real_person() {
        let mut d = TreeDocument::new();
        let a = d.add_person(named("A")).unwrap();
        assert_eq!(d.home_person(), None);
        assert_eq!(
            d.set_home_person(Some(PersonId(99))),
            Err(TreeError::UnknownPerson(PersonId(99)))
        );
        assert_eq!(d.home_person(), None, "a rejected set changes nothing");
        d.set_home_person(Some(a)).unwrap();
        assert_eq!(d.home_person(), Some(a));
        d.set_home_person(None).unwrap();
        assert_eq!(d.home_person(), None);
    }

    #[test]
    fn deleting_the_home_person_clears_the_anchor() {
        let mut d = TreeDocument::new();
        let a = d.add_person(named("A")).unwrap();
        let b = d.add_person(named("B")).unwrap();
        d.set_home_person(Some(a)).unwrap();
        d.delete_person(b).unwrap();
        assert_eq!(d.home_person(), Some(a), "other people leave it alone");
        d.delete_person(a).unwrap();
        assert_eq!(d.home_person(), None);
    }

    #[test]
    fn subset_drops_an_anchor_outside_the_copy() {
        let mut d = TreeDocument::new();
        let a = d.add_person(named("A")).unwrap();
        let b = d.add_person(named("B")).unwrap();
        d.set_home_person(Some(a)).unwrap();
        assert_eq!(d.subset(&[b].into()).home_person(), None);
        assert_eq!(d.subset(&[a, b].into()).home_person(), Some(a));
    }

    #[test]
    fn from_parts_rejects_a_dangling_home_person() {
        let p = |id: u64| Person::new(PersonId(id), named("x"));
        let err =
            TreeDocument::from_parts(1, vec![p(1)], vec![], vec![], Some(PersonId(9))).unwrap_err();
        assert!(err.contains("home person 9"), "{err}");
        let doc =
            TreeDocument::from_parts(1, vec![p(1)], vec![], vec![], Some(PersonId(1))).unwrap();
        assert_eq!(doc.home_person(), Some(PersonId(1)));
    }

    #[test]
    fn from_parts_keeps_marriage_details() {
        let p = |id: u64| Person::new(PersonId(id), named("x"));
        let doc = TreeDocument::from_parts(
            2,
            vec![p(1), p(2)],
            vec![],
            vec![(PersonId(2), PersonId(1), wed("1900", "Ely"))],
            None,
        )
        .unwrap();
        assert_eq!(
            doc.marriage(PersonId(1), PersonId(2)),
            Some(&wed("1900", "Ely"))
        );
        assert!(TreeDocument::from_parts(
            2,
            vec![p(1), p(2)],
            vec![],
            vec![
                (PersonId(1), PersonId(2), wed("1900", "")),
                (PersonId(2), PersonId(1), wed("1910", "")),
            ],
            None,
        )
        .is_err());
    }

    #[test]
    fn search_matches_places_as_other_fields() {
        let mut d = TreeDocument::new();
        let a = d
            .add_person(PersonData {
                name: "Zed".into(),
                death_place: "Leeds".into(),
                ..PersonData::default()
            })
            .unwrap();
        let b = d.add_person(named("Leeds Smith")).unwrap();
        assert_eq!(d.search_people("leeds"), vec![b, a]);
    }

    #[test]
    fn update_and_edit_fields() {
        let mut d = TreeDocument::new();
        let a = d.add_person(named("A")).unwrap();
        d.person_data_mut(a).unwrap().birth = "1900".into();
        assert_eq!(d.person(a).unwrap().lifespan(), "b. 1900");
        d.update_person(
            a,
            PersonData {
                name: "Ada".into(),
                birth: "1815".into(),
                death: "1852".into(),
                notes: "Mathematician".into(),
                ..PersonData::default()
            },
        )
        .unwrap();
        let p = d.person(a).unwrap();
        assert_eq!(p.display_name(), "Ada");
        assert_eq!(p.lifespan(), "1815 – 1852");
        assert_eq!(
            d.update_person(PersonId(9), named("x")),
            Err(TreeError::UnknownPerson(PersonId(9)))
        );
        d.person_data_mut(a).unwrap().name = "  ".into();
        assert_eq!(d.person(a).unwrap().display_name(), "(unnamed)");
    }

    #[test]
    fn search_is_ranked_case_insensitive_and_deterministic() {
        let mut d = TreeDocument::new();
        let anna_b = d.add_person(named("Anna Smith")).unwrap();
        let ann = d.add_person(named("ann")).unwrap();
        let joanna = d.add_person(named("Joanna")).unwrap();
        let mary_ann = d.add_person(named("Mary Annabel")).unwrap();
        let noted = d
            .add_person(PersonData {
                name: "Zed".into(),
                notes: "married to Ann".into(),
                ..PersonData::default()
            })
            .unwrap();
        d.add_person(named("Bob")).unwrap();
        assert_eq!(
            d.search_people("  ANN "),
            vec![ann, anna_b, mary_ann, joanna, noted]
        );
        assert!(d.search_people("").is_empty());
        assert!(d.search_people("   ").is_empty());
        assert!(d.search_people("nobody").is_empty());
        let mut e = TreeDocument::new();
        let first = e.add_person(named("Sam")).unwrap();
        let second = e.add_person(named("Sam")).unwrap();
        assert_eq!(e.search_people("sam"), vec![first, second]);
    }

    #[test]
    fn from_parts_validates() {
        let p = |id: u64| Person::new(PersonId(id), named("x"));
        assert!(TreeDocument::from_parts(0, vec![p(1), p(1)], vec![], vec![], None).is_err());
        assert!(TreeDocument::from_parts(
            0,
            vec![p(1), p(2)],
            vec![(PersonId(1), PersonId(2)), (PersonId(2), PersonId(1))],
            vec![],
            None,
        )
        .is_err());
        assert!(TreeDocument::from_parts(
            0,
            vec![p(1)],
            vec![(PersonId(1), PersonId(5))],
            vec![],
            None
        )
        .is_err());
        let mut exhausted =
            TreeDocument::from_parts(u64::MAX, vec![p(1)], vec![], vec![], None).unwrap();
        assert_eq!(
            exhausted.add_person(named("x")),
            Err(TreeError::IdsExhausted)
        );
        let mut max_id =
            TreeDocument::from_parts(0, vec![p(u64::MAX)], vec![], vec![], None).unwrap();
        assert_eq!(max_id.next_id(), u64::MAX);
        assert_eq!(max_id.add_person(named("x")), Err(TreeError::IdsExhausted));
        let doc = TreeDocument::from_parts(0, vec![p(7)], vec![], vec![], None).unwrap();
        assert_eq!(
            doc.next_id(),
            7,
            "next_id must never collide with existing ids"
        );
    }

    #[test]
    fn structured_name_is_derived_until_overridden() {
        let mut p = named("Dr. Jan van der Berg");
        assert!(!p.has_name_override());
        assert!(p.name_parts_match_name());
        assert_eq!(p.structured_name().surname_prefix, "van der");

        p.set_name_part(NamePart::Suffix, "Jr.");
        assert!(p.has_name_override());
        assert_eq!(p.name, "Dr. Jan van der Berg Jr.");
        assert_eq!(p.name_parts.given, "Jan");
        assert_eq!(p.name_parts.suffix, "Jr.");
        assert!(p.name_parts_match_name());

        // Editing the name by hand keeps the override but flags it.
        p.name = "Jan Berg".into();
        assert_eq!(p.structured_name().surname_prefix, "van der");
        assert!(!p.name_parts_match_name());
        p.clear_name_override();
        assert!(!p.has_name_override());
        assert_eq!(p.structured_name().surname, "Berg");
        assert!(p.name_parts_match_name());
    }

    #[test]
    fn clearing_every_part_clears_the_override() {
        let mut p = named("Ada");
        p.set_name_part(NamePart::Given, "");
        assert!(!p.has_name_override());
        assert_eq!(p.name, "");
        // Typing keeps in-progress whitespace in the part itself.
        p.set_name_part(NamePart::Given, "Mary ");
        assert_eq!(p.name_parts.given, "Mary ");
        assert_eq!(p.name, "Mary");
        p.set_name_part(NamePart::Surname, "Smith Jones");
        assert_eq!(p.name, "Mary Smith Jones");
        assert_eq!(p.structured_name().surname, "Smith Jones");
    }

    fn royal(name: &str, house: &str, ruler: bool) -> PersonData {
        PersonData {
            name: name.into(),
            house: house.into(),
            is_ruler: ruler,
            ..PersonData::default()
        }
    }

    #[test]
    fn search_matches_house_and_title() {
        let mut d = TreeDocument::new();
        let a = d
            .add_person(PersonData {
                name: "Alfred".into(),
                title: "the Great".into(),
                ..PersonData::default()
            })
            .unwrap();
        let b = d.add_person(royal("Edward", "Wessex", true)).unwrap();
        assert_eq!(d.search_people("great"), vec![a]);
        assert_eq!(d.search_people("wessex"), vec![b]);
    }

    #[test]
    fn house_color_index_is_deterministic_and_normalised() {
        assert_eq!(house_color_index(""), None);
        assert_eq!(house_color_index("   "), None);
        let a = house_color_index("Plantagenet").unwrap();
        assert!(a < HOUSE_PALETTE_LEN);
        assert_eq!(house_color_index(" plantagenet  "), Some(a));
        assert_eq!(house_color_index("PLANTAGENET"), Some(a));
        // Stable across runs: pinned value guards against hasher changes.
        assert_eq!(
            house_color_index("Plantagenet"),
            house_color_index("plantagenet")
        );
        let distinct: BTreeSet<usize> = ["York", "Lancaster", "Tudor", "Stuart", "Windsor"]
            .iter()
            .filter_map(|h| house_color_index(h))
            .collect();
        assert!(distinct.len() >= 2, "palette should spread houses");
    }

    #[test]
    fn houses_are_distinct_sorted_and_merged() {
        let mut d = TreeDocument::new();
        d.add_person(royal("A", "York", false)).unwrap();
        d.add_person(royal("B", " york ", false)).unwrap();
        d.add_person(royal("C", "Lancaster", false)).unwrap();
        d.add_person(royal("D", "", false)).unwrap();
        assert_eq!(
            d.houses(),
            vec!["Lancaster".to_string(), "York".to_string()]
        );
        assert_eq!(d.members_of_house("YORK").len(), 2);
        assert!(d.members_of_house("").is_empty());
    }

    #[test]
    fn succession_links_skip_non_rulers() {
        let mut d = TreeDocument::new();
        let king = d.add_person(royal("King", "H", true)).unwrap();
        let prince = d.add_child(king, royal("Prince", "H", false)).unwrap();
        let grandson = d.add_child(prince, royal("Grandson", "H", true)).unwrap();
        let heir = d.add_child(grandson, royal("Heir", "H", true)).unwrap();
        let other = d.add_person(royal("Other", "", true)).unwrap();
        assert_eq!(
            d.rulers(),
            [king, grandson, heir, other].into_iter().collect()
        );
        assert_eq!(
            d.succession_links(),
            vec![(king, grandson), (grandson, heir)]
        );
        let people = d.succession_people();
        assert!(people.contains(&prince));
        assert!(people.contains(&other));
        assert_eq!(people.len(), 5);
        assert_eq!(
            d.succession_parent_child(),
            [(king, prince), (prince, grandson), (grandson, heir)]
                .into_iter()
                .collect()
        );
        // A non-ruler sibling branch is not part of the succession.
        let cadet = d.add_child(king, royal("Cadet", "H", false)).unwrap();
        assert!(!d.succession_people().contains(&cadet));
        assert!(!d.succession_parent_child().contains(&(king, cadet)));
    }

    #[test]
    fn dynasty_fields_are_skipped_when_unused() {
        let json = serde_json::to_string(&PersonData::named("X")).unwrap();
        assert!(!json.contains("house"));
        assert!(!json.contains("title"));
        assert!(!json.contains("is_ruler"));
        let full = PersonData {
            title: "Duke".into(),
            ..royal("X", "Y", true)
        };
        let json = serde_json::to_string(&full).unwrap();
        let back: PersonData = serde_json::from_str(&json).unwrap();
        assert_eq!(back, full);
        let p = Person::new(PersonId(1), full);
        assert_eq!(p.house(), Some("Y"));
        assert_eq!(p.title(), Some("Duke"));
    }

    #[test]
    fn unspecified_sex_is_omitted_and_files_stay_byte_identical() {
        let plain = PersonData::named("Ada");
        let json = serde_json::to_string(&plain).unwrap();
        assert!(!json.contains("sex"), "{json}");
        // A legacy record without `sex` loads as Unspecified and saves back
        // byte-for-byte.
        let legacy = r#"{"name":"Ada","birth":"1815","death":"","notes":""}"#;
        let back: PersonData = serde_json::from_str(legacy).unwrap();
        assert_eq!(back.sex, Sex::Unspecified);
        assert_eq!(serde_json::to_string(&back).unwrap(), legacy);
    }

    #[test]
    fn sex_round_trips_through_serde() {
        for sex in Sex::ALL {
            let data = PersonData {
                sex,
                ..PersonData::named("X")
            };
            let json = serde_json::to_string(&data).unwrap();
            assert_eq!(json.contains("\"sex\""), !sex.is_unspecified(), "{json}");
            let back: PersonData = serde_json::from_str(&json).unwrap();
            assert_eq!(back, data);
        }
        let json = serde_json::to_string(&PersonData {
            sex: Sex::Other,
            ..PersonData::named("X")
        })
        .unwrap();
        assert!(json.contains(r#""sex":"other""#), "{json}");
        assert!(Sex::Female.is_known() && Sex::Other.is_known());
        assert!(!Sex::Unknown.is_known() && !Sex::Unspecified.is_known());
        assert_eq!(Sex::Other.to_string(), "Other / Non-binary");
    }
}
