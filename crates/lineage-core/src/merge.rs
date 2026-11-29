//! Person merging & reconciliation: fold one person (the *absorbed* one)
//! into another (the *kept* one) with field-level choices, relationship
//! deduplication and marriage reconciliation.
//!
//! A merge is planned with a [`MergePlan`] (who is kept, who is absorbed,
//! and which side each field comes from), inspected with
//! [`TreeDocument::preview_merge`] and committed with
//! [`TreeDocument::merge_people`]. The commit is atomic: the merged
//! document is built and validated on a copy and only swapped in when no
//! [`MergeConflict`] blocks it, so on any error the document is unchanged.
//!
//! The kept person keeps their id; the absorbed person is removed and every
//! link that referenced them is re-pointed at the kept person. Links that
//! become identical are deduplicated; unknown file fields (extensions) of the
//! person and of the links are carried over, the kept side winning when both
//! sides define the same key.

use std::collections::{BTreeMap, BTreeSet};

use thiserror::Error;

use crate::model::{
    partner_key, MarriageData, PartnerLinkExtensions, PersonData, PersonId, TreeDocument,
    MAX_PARENTS,
};

/// Which side a single-valued field is taken from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum MergeFieldChoice {
    /// The kept person's value (the default).
    #[default]
    Keep,
    /// The absorbed person's value.
    Absorb,
}

impl MergeFieldChoice {
    /// The other side.
    pub fn flipped(self) -> Self {
        match self {
            MergeFieldChoice::Keep => MergeFieldChoice::Absorb,
            MergeFieldChoice::Absorb => MergeFieldChoice::Keep,
        }
    }
}

/// How the two people's notes are reconciled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum NotesChoice {
    /// The kept person's notes only.
    Keep,
    /// The absorbed person's notes only.
    Absorb,
    /// Both, kept first, without repeating identical text
    /// (see [`combine_notes`]).
    #[default]
    Combine,
}

impl NotesChoice {
    /// The choice that yields the same text once the sides are swapped.
    pub fn flipped(self) -> Self {
        match self {
            NotesChoice::Keep => NotesChoice::Absorb,
            NotesChoice::Absorb => NotesChoice::Keep,
            NotesChoice::Combine => NotesChoice::Combine,
        }
    }
}

/// A single-valued person field that a merge takes from one side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MergeField {
    /// Display name together with any structured name-part override.
    Name,
    Sex,
    Birth,
    BirthPlace,
    Death,
    DeathPlace,
    House,
    Title,
    Ruler,
}

impl MergeField {
    /// Every field, in display order.
    pub const ALL: [MergeField; 9] = [
        MergeField::Name,
        MergeField::Sex,
        MergeField::Birth,
        MergeField::BirthPlace,
        MergeField::Death,
        MergeField::DeathPlace,
        MergeField::House,
        MergeField::Title,
        MergeField::Ruler,
    ];

    /// Human-readable label for the UI.
    pub fn label(self) -> &'static str {
        match self {
            MergeField::Name => "Name",
            MergeField::Sex => "Sex / Gender",
            MergeField::Birth => "Birth",
            MergeField::BirthPlace => "Birth place",
            MergeField::Death => "Death",
            MergeField::DeathPlace => "Death place",
            MergeField::House => "House",
            MergeField::Title => "Title",
            MergeField::Ruler => "Ruler",
        }
    }

    /// True for the dynasty-module fields (house, title, ruler).
    pub fn is_dynasty(self) -> bool {
        matches!(
            self,
            MergeField::House | MergeField::Title | MergeField::Ruler
        )
    }

    /// The field's value as display text (empty when unset).
    pub fn display_value(self, data: &PersonData) -> String {
        match self {
            MergeField::Name => {
                if data.has_name_override() && !data.name_parts_match_name() {
                    format!("{} [parts: {}]", data.name, data.name_parts.display())
                } else {
                    data.name.clone()
                }
            }
            MergeField::Sex => {
                if data.sex.is_unspecified() {
                    String::new()
                } else {
                    data.sex.label().to_owned()
                }
            }
            MergeField::Birth => data.birth.clone(),
            MergeField::BirthPlace => data.birth_place.clone(),
            MergeField::Death => data.death.clone(),
            MergeField::DeathPlace => data.death_place.clone(),
            MergeField::House => data.house.clone(),
            MergeField::Title => data.title.clone(),
            MergeField::Ruler => {
                if data.is_ruler {
                    "Ruler".to_owned()
                } else {
                    String::new()
                }
            }
        }
    }

    /// Whether the field holds no information.
    pub fn is_blank(self, data: &PersonData) -> bool {
        match self {
            MergeField::Name => data.name.trim().is_empty() && !data.has_name_override(),
            MergeField::Sex => data.sex.is_unspecified(),
            MergeField::Ruler => !data.is_ruler,
            _ => self.display_value(data).trim().is_empty(),
        }
    }

    /// Copies this field from `from` into `into`.
    fn copy(self, from: &PersonData, into: &mut PersonData) {
        match self {
            MergeField::Name => {
                into.name = from.name.clone();
                into.name_parts = from.name_parts.clone();
            }
            MergeField::Sex => into.sex = from.sex,
            MergeField::Birth => into.birth = from.birth.clone(),
            MergeField::BirthPlace => into.birth_place = from.birth_place.clone(),
            MergeField::Death => into.death = from.death.clone(),
            MergeField::DeathPlace => into.death_place = from.death_place.clone(),
            MergeField::House => into.house = from.house.clone(),
            MergeField::Title => into.title = from.title.clone(),
            MergeField::Ruler => into.is_ruler = from.is_ruler,
        }
    }
}

/// Field-level selection for a merge. Every field defaults to the kept
/// person; notes default to [`NotesChoice::Combine`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MergeChoices {
    pub name: MergeFieldChoice,
    pub sex: MergeFieldChoice,
    pub birth: MergeFieldChoice,
    pub birth_place: MergeFieldChoice,
    pub death: MergeFieldChoice,
    pub death_place: MergeFieldChoice,
    pub notes: NotesChoice,
    pub house: MergeFieldChoice,
    pub title: MergeFieldChoice,
    pub ruler: MergeFieldChoice,
}

impl MergeChoices {
    /// The choice for `field`.
    pub fn get(&self, field: MergeField) -> MergeFieldChoice {
        match field {
            MergeField::Name => self.name,
            MergeField::Sex => self.sex,
            MergeField::Birth => self.birth,
            MergeField::BirthPlace => self.birth_place,
            MergeField::Death => self.death,
            MergeField::DeathPlace => self.death_place,
            MergeField::House => self.house,
            MergeField::Title => self.title,
            MergeField::Ruler => self.ruler,
        }
    }

    /// Sets the choice for `field`.
    pub fn set(&mut self, field: MergeField, choice: MergeFieldChoice) {
        let slot = match field {
            MergeField::Name => &mut self.name,
            MergeField::Sex => &mut self.sex,
            MergeField::Birth => &mut self.birth,
            MergeField::BirthPlace => &mut self.birth_place,
            MergeField::Death => &mut self.death,
            MergeField::DeathPlace => &mut self.death_place,
            MergeField::House => &mut self.house,
            MergeField::Title => &mut self.title,
            MergeField::Ruler => &mut self.ruler,
        };
        *slot = choice;
    }

    /// Suggested choices: each field comes from the kept person unless
    /// only the absorbed person has a value for it; a definite sex beats
    /// an unknown or unrecorded one; notes are combined when both differ.
    pub fn suggested(keep: &PersonData, absorb: &PersonData) -> Self {
        let mut c = MergeChoices::default();
        for field in MergeField::ALL {
            let take_absorbed = match field {
                MergeField::Sex => {
                    (!keep.sex.is_known() && absorb.sex.is_known())
                        || (keep.sex.is_unspecified() && !absorb.sex.is_unspecified())
                }
                _ => field.is_blank(keep) && !field.is_blank(absorb),
            };
            if take_absorbed {
                c.set(field, MergeFieldChoice::Absorb);
            }
        }
        let (k, a) = (keep.notes.trim(), absorb.notes.trim());
        c.notes = match (k.is_empty(), a.is_empty()) {
            (_, true) => NotesChoice::Keep,
            (true, false) => NotesChoice::Absorb,
            (false, false) if k == a => NotesChoice::Keep,
            _ => NotesChoice::Combine,
        };
        c
    }

    /// The choices that produce the same merged facts once the kept and
    /// absorbed people are swapped (combined notes then list the new kept
    /// person's notes first).
    pub fn swapped(&self) -> Self {
        let mut c = self.clone();
        for field in MergeField::ALL {
            c.set(field, self.get(field).flipped());
        }
        c.notes = self.notes.flipped();
        c
    }

    /// The merged person data. Combined notes put the kept person's first.
    pub fn apply(&self, keep: &PersonData, absorb: &PersonData) -> PersonData {
        let mut out = keep.clone();
        for field in MergeField::ALL {
            if self.get(field) == MergeFieldChoice::Absorb {
                field.copy(absorb, &mut out);
            }
        }
        out.notes = match self.notes {
            NotesChoice::Keep => keep.notes.clone(),
            NotesChoice::Absorb => absorb.notes.clone(),
            NotesChoice::Combine => combine_notes(&keep.notes, &absorb.notes),
        };
        out
    }
}

/// Joins two notes with a blank line, without repeating text: identical
/// notes (ignoring surrounding whitespace) appear once, and paragraphs of
/// `second` identical to a paragraph of `first` are skipped. Text that
/// merely contains the other note ("farmer" / "farmer's son") is kept in
/// full from both sides.
pub fn combine_notes(first: &str, second: &str) -> String {
    let (a, b) = (first.trim(), second.trim());
    if b.is_empty() || a == b {
        return first.to_owned();
    }
    if a.is_empty() {
        return second.to_owned();
    }
    let paragraphs = |s: &str| -> Vec<String> {
        s.split("\n\n")
            .map(|p| p.trim().to_owned())
            .filter(|p| !p.is_empty())
            .collect()
    };
    let existing: BTreeSet<String> = paragraphs(a).into_iter().collect();
    let extra: Vec<String> = paragraphs(b)
        .into_iter()
        .filter(|p| !existing.contains(p))
        .collect();
    if extra.is_empty() {
        return first.to_owned();
    }
    format!("{a}\n\n{}", extra.join("\n\n"))
}

/// A planned merge: `absorb` is folded into `keep`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergePlan {
    /// The person who survives (their id is kept).
    pub keep: PersonId,
    /// The person removed by the merge.
    pub absorb: PersonId,
    pub choices: MergeChoices,
}

impl MergePlan {
    /// A plan with [`MergeChoices::suggested`] choices.
    pub fn new(doc: &TreeDocument, keep: PersonId, absorb: PersonId) -> Result<Self, MergeError> {
        let (k, a) = check_pair(doc, keep, absorb)?;
        Ok(MergePlan {
            keep,
            absorb,
            choices: MergeChoices::suggested(&k.data, &a.data),
        })
    }

    /// The same merge with the kept and absorbed people exchanged; the
    /// merged facts are unchanged, only the surviving id differs.
    pub fn swapped(&self) -> Self {
        MergePlan {
            keep: self.absorb,
            absorb: self.keep,
            choices: self.choices.swapped(),
        }
    }
}

/// Why a merge cannot be committed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum MergeConflict {
    #[error("{ancestor} is an ancestor of {descendant}; merging them would make a person their own ancestor")]
    Cycle {
        ancestor: PersonId,
        descendant: PersonId,
    },
    #[error("{child} would have {} parents (at most {MAX_PARENTS} are allowed)", .parents.len())]
    TooManyParents {
        child: PersonId,
        parents: Vec<PersonId>,
    },
    #[error("partners {0} and {1} would become ancestor and descendant")]
    PartnerIsRelative(PersonId, PersonId),
    #[error("{0} and {1} are partners of each other; unlink them before merging")]
    MergingPartners(PersonId, PersonId),
}

/// Errors of [`TreeDocument::merge_people`] and
/// [`TreeDocument::preview_merge`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum MergeError {
    #[error("a person cannot be merged with themselves")]
    SelfMerge(PersonId),
    #[error("person {0} does not exist")]
    UnknownPerson(PersonId),
    #[error("merge blocked: {}", .0.iter().map(|c| c.to_string()).collect::<Vec<_>>().join("; "))]
    Blocked(Vec<MergeConflict>),
}

/// Marriage details of a partner both people shared, and how they were
/// reconciled: each field keeps the kept person's non-empty value and
/// otherwise takes the absorbed person's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarriageReconciliation {
    pub partner: PersonId,
    pub kept: MarriageData,
    pub absorbed: MarriageData,
    pub result: MarriageData,
}

impl MarriageReconciliation {
    /// True when both sides recorded different non-empty values for the
    /// same field (the kept value won).
    pub fn has_conflict(&self) -> bool {
        let differs =
            |a: &str, b: &str| !a.trim().is_empty() && !b.trim().is_empty() && a.trim() != b.trim();
        differs(&self.kept.date, &self.absorbed.date)
            || differs(&self.kept.place, &self.absorbed.place)
    }
}

/// What a merge would do, computed without changing the document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergePreview {
    pub keep: PersonId,
    pub absorb: PersonId,
    /// The kept person's facts after the merge.
    pub merged: PersonData,
    /// The kept person's parents, children and partners after the merge.
    pub parents: Vec<PersonId>,
    pub children: Vec<PersonId>,
    pub partners: Vec<PersonId>,
    /// Relatives of the absorbed person newly linked to the kept person.
    pub transferred_parents: Vec<PersonId>,
    pub transferred_children: Vec<PersonId>,
    pub transferred_partners: Vec<PersonId>,
    /// Links of the absorbed person that duplicated one of the kept
    /// person's and were folded into it.
    pub deduplicated_links: usize,
    /// Shared partners whose marriage details were reconciled.
    pub marriages: Vec<MarriageReconciliation>,
    /// Unknown fields of an absorbed partner link that were not carried
    /// over because the kept link with the same partner has its own
    /// unknown fields and lists the two partners in the opposite order
    /// (positional fields such as `a_role` would otherwise change person).
    pub dropped_link_fields: usize,
    /// Everything that prevents committing; empty when the merge is valid.
    pub conflicts: Vec<MergeConflict>,
}

impl MergePreview {
    pub fn is_blocked(&self) -> bool {
        !self.conflicts.is_empty()
    }
}

fn check_pair(
    doc: &TreeDocument,
    keep: PersonId,
    absorb: PersonId,
) -> Result<(&crate::model::Person, &crate::model::Person), MergeError> {
    if keep == absorb {
        return Err(MergeError::SelfMerge(keep));
    }
    let k = doc.person(keep).ok_or(MergeError::UnknownPerson(keep))?;
    let a = doc
        .person(absorb)
        .ok_or(MergeError::UnknownPerson(absorb))?;
    Ok((k, a))
}

fn without(list: Vec<PersonId>, exclude: &[PersonId], also: PersonId) -> Vec<PersonId> {
    list.into_iter()
        .filter(|p| *p != also && !exclude.contains(p))
        .collect()
}

/// Builds the merged document on a copy. The copy is only meaningful when
/// the preview has no conflicts.
fn build(doc: &TreeDocument, plan: &MergePlan) -> Result<(TreeDocument, MergePreview), MergeError> {
    let (keep, absorb) = (plan.keep, plan.absorb);
    let (kept_person, absorbed_person) = check_pair(doc, keep, absorb)?;
    let remap = |id: PersonId| if id == absorb { keep } else { id };
    let touches = |(a, b): (PersonId, PersonId)| a == absorb || b == absorb;

    let mut conflicts = Vec::new();
    let cycle = if doc.is_ancestor(keep, absorb) {
        Some((keep, absorb))
    } else if doc.is_ancestor(absorb, keep) {
        Some((absorb, keep))
    } else {
        None
    };
    if let Some((ancestor, descendant)) = cycle {
        conflicts.push(MergeConflict::Cycle {
            ancestor,
            descendant,
        });
    }
    if doc.are_partners(keep, absorb) {
        let (a, b) = partner_key(keep, absorb);
        conflicts.push(MergeConflict::MergingPartners(a, b));
    }

    let mut out = doc.clone();
    let mut dedup = 0usize;

    // The person: chosen facts, unknown fields of both (kept side wins).
    let merged = plan.choices.apply(&kept_person.data, &absorbed_person.data);
    let absorbed = out.people.remove(&absorb).expect("checked above");
    // The anchor follows the person: the kept record is the one that remains.
    if out.home_person == Some(absorb) {
        out.home_person = Some(keep);
    }
    {
        let kept = out.people.get_mut(&keep).expect("checked above");
        kept.data = merged.clone();
        if kept.portrait.is_none() {
            kept.portrait = absorbed.portrait;
        }
        for (key, value) in absorbed.extensions {
            kept.extensions.entry(key).or_insert(value);
        }
        if kept.portrait.is_some() {
            kept.extensions.remove("portrait");
        }
    }

    // Parent/child links. Links not touching the absorbed person are
    // inserted first so the kept side wins any extension collision.
    let mut parent_child = BTreeSet::new();
    let mut parent_ext = BTreeMap::new();
    for link in doc.parent_child.iter().copied().filter(|l| !touches(*l)) {
        parent_child.insert(link);
    }
    for (p, c) in doc.parent_child.iter().copied().filter(|l| touches(*l)) {
        let link = (remap(p), remap(c));
        if link.0 == link.1 {
            continue; // parent merged with child: reported as a cycle
        }
        if !parent_child.insert(link) {
            dedup += 1;
        }
    }
    for (&link, fields) in doc
        .extensions
        .parent_links
        .iter()
        .filter(|(l, _)| !touches(**l))
    {
        parent_ext.insert(link, fields.clone());
    }
    for (&(p, c), fields) in doc
        .extensions
        .parent_links
        .iter()
        .filter(|(l, _)| touches(**l))
    {
        let link = (remap(p), remap(c));
        if link.0 == link.1 {
            continue;
        }
        let slot: &mut crate::model::Extensions = parent_ext.entry(link).or_default();
        for (k, v) in fields {
            slot.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }

    // Partner links and marriage details.
    let mut partners = BTreeMap::new();
    let mut marriages = Vec::new();
    for (&key, m) in doc.partners.iter().filter(|(k, _)| !touches(**k)) {
        partners.insert(key, m.clone());
    }
    for (&(a, b), m) in doc.partners.iter().filter(|(k, _)| touches(**k)) {
        let (na, nb) = (remap(a), remap(b));
        if na == nb {
            continue; // the two people were partners: reported above
        }
        let key = partner_key(na, nb);
        match partners.get_mut(&key) {
            Some(existing) => {
                dedup += 1;
                let kept: MarriageData = existing.clone();
                let pick = |k: &str, a: &str| {
                    if k.trim().is_empty() {
                        a.to_owned()
                    } else {
                        k.to_owned()
                    }
                };
                let result = MarriageData {
                    date: pick(&kept.date, &m.date),
                    place: pick(&kept.place, &m.place),
                };
                *existing = result.clone();
                marriages.push(MarriageReconciliation {
                    partner: if na == keep { nb } else { na },
                    kept,
                    absorbed: m.clone(),
                    result,
                });
            }
            None => {
                partners.insert(key, m.clone());
            }
        }
    }
    let mut partner_ext: BTreeMap<(PersonId, PersonId), PartnerLinkExtensions> = BTreeMap::new();
    let mut dropped_link_fields = 0usize;
    for (&key, e) in doc
        .extensions
        .partner_links
        .iter()
        .filter(|(k, _)| !touches(**k))
    {
        partner_ext.insert(key, e.clone());
    }
    for (&key, e) in doc
        .extensions
        .partner_links
        .iter()
        .filter(|(k, _)| touches(**k))
    {
        let (na, nb) = (remap(e.a), remap(e.b));
        if na == nb {
            continue;
        }
        let new_key = partner_key(na, nb);
        debug_assert_eq!(new_key, partner_key(remap(key.0), remap(key.1)));
        match partner_ext.get_mut(&new_key) {
            // Unknown fields may name an endpoint by position (`a_role`),
            // so absorbed fields join the kept link's only when both list
            // the partners in the same order; otherwise copying them would
            // move their meaning to the other person, and they are dropped
            // (counted in the preview).
            Some(existing) if (existing.a, existing.b) == (na, nb) => {
                for (k, v) in &e.fields {
                    existing
                        .fields
                        .entry(k.clone())
                        .or_insert_with(|| v.clone());
                }
            }
            Some(_) => dropped_link_fields += e.fields.len(),
            None => {
                partner_ext.insert(
                    new_key,
                    PartnerLinkExtensions {
                        a: na,
                        b: nb,
                        fields: e.fields.clone(),
                    },
                );
            }
        }
    }
    out.replace_links(parent_child, partners);
    out.extensions.parent_links = parent_ext;
    out.extensions.partner_links = partner_ext;

    // No child may end up with more than MAX_PARENTS parents.
    let mut parent_count: BTreeMap<PersonId, Vec<PersonId>> = BTreeMap::new();
    for &(p, c) in &out.parent_child {
        parent_count.entry(c).or_default().push(p);
    }
    for (child, parents) in parent_count {
        if parents.len() > MAX_PARENTS {
            conflicts.push(MergeConflict::TooManyParents { child, parents });
        }
    }

    // Every new ancestor relation runs through the merged person, so only
    // partner pairs spanning its ancestors and descendants can break.
    if cycle.is_none() {
        let mut above = out.ancestors(keep);
        above.insert(keep);
        let mut below = out.descendants(keep);
        below.insert(keep);
        for &(a, b) in out.partners.keys() {
            if (above.contains(&a) && below.contains(&b))
                || (above.contains(&b) && below.contains(&a))
            {
                conflicts.push(MergeConflict::PartnerIsRelative(a, b));
            }
        }
    }

    let (k_parents, k_children, k_partners) = (
        doc.parents_of(keep),
        doc.children_of(keep),
        doc.partners_of(keep),
    );
    let preview = MergePreview {
        keep,
        absorb,
        merged,
        parents: out.parents_of(keep),
        children: out.children_of(keep),
        partners: out.partners_of(keep),
        transferred_parents: without(doc.parents_of(absorb), &k_parents, keep),
        transferred_children: without(doc.children_of(absorb), &k_children, keep),
        transferred_partners: without(doc.partners_of(absorb), &k_partners, keep),
        deduplicated_links: dedup,
        marriages,
        dropped_link_fields,
        conflicts,
    };
    Ok((out, preview))
}

impl TreeDocument {
    /// What committing `plan` would do, including any blocking conflicts.
    /// Fails only for a self-merge or a missing person.
    pub fn preview_merge(&self, plan: &MergePlan) -> Result<MergePreview, MergeError> {
        build(self, plan).map(|(_, preview)| preview)
    }

    /// Merges `plan.absorb` into `plan.keep` atomically. On any error the
    /// document is left unchanged.
    pub fn merge_people(&mut self, plan: &MergePlan) -> Result<MergePreview, MergeError> {
        let (doc, preview) = build(self, plan)?;
        if preview.is_blocked() {
            return Err(MergeError::Blocked(preview.conflicts));
        }
        *self = doc;
        Ok(preview)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combine_notes_skips_duplicates() {
        assert_eq!(combine_notes("a", "a"), "a");
        assert_eq!(combine_notes(" a \n", "a"), " a \n");
        assert_eq!(combine_notes("", "b"), "b");
        assert_eq!(combine_notes("a", ""), "a");
        assert_eq!(combine_notes("a", "b"), "a\n\nb");
        assert_eq!(
            combine_notes("long a text", "a text"),
            "long a text\n\na text"
        );
        assert_eq!(combine_notes("x", "the x y"), "x\n\nthe x y");
        assert_eq!(
            combine_notes("farmer", "farmer\u{2019}s son"),
            "farmer\n\nfarmer\u{2019}s son"
        );
        assert_eq!(combine_notes("p1\n\np2", "p2"), "p1\n\np2");
        assert_eq!(combine_notes("p1\n\np2", "p2\n\np3"), "p1\n\np2\n\np3");
    }

    #[test]
    fn swapped_choices_flip_sides() {
        let c = MergeChoices {
            name: MergeFieldChoice::Absorb,
            notes: NotesChoice::Keep,
            ..Default::default()
        };
        let s = c.swapped();
        assert_eq!(s.name, MergeFieldChoice::Keep);
        assert_eq!(s.birth, MergeFieldChoice::Absorb);
        assert_eq!(s.notes, NotesChoice::Absorb);
        assert_eq!(s.swapped(), c);
    }
}
