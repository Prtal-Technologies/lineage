//! Read-only views of a tree: branch focus and collapsed subtrees.
//!
//! A [`TreeView`] decides which people the canvas shows. It never changes
//! the [`TreeDocument`] (or its undo history): the canvas lays out a
//! projection of the document holding only the visible people.
//!
//! # Rules
//!
//! **Focus** picks the base set of people around an anchor:
//!
//! * `All`: everyone.
//! * `Ancestors`: the anchor and all their ancestors.
//! * `Descendants`: the anchor, all their descendants and
//!   the partners of each of them (so couples and co-parents stay
//!   together).
//! * `Lineage`: both of the above.
//!
//! If the anchor is not in the document (deleted, or an undo gave its id
//! away) the view falls back to `All` and says so in
//! [`TreeView::anchor_missing`].
//!
//! **Collapse** hides the descendants of each collapsed person, on top of
//! the focus. Unknown ids, and ids with nothing to collapse in the view,
//! are ignored. Visibility is reachability: starting from everyone the
//! collapse cannot have cut off (people with no tie into a collapsed
//! subtree, plus the anchor line below), the view walks partner, parent
//! and child links. It never enters a hidden descendant sideways or
//! upwards, and enters one downwards only from a visible parent when none
//! of the child's parents is collapsed. So collapsing either partner of a
//! couple hides their shared children, a child-in-law who married into the
//! hidden subtree hides with it, and a descendant who is also reached
//! through another, expanded branch (e.g. a cousin marriage, or a spouse
//! whose own parents are in the tree) stays shown. The focus anchor and,
//! for `Ancestors` / `Lineage`, the anchor's ancestors are never hidden.
//!
//! **House filter** ([`TreeView::compute_with_house`]) narrows the result
//! further to the members of one house (compared like
//! [`crate::model::normalize_house`]) plus their partners, so spouses who
//! married into the house stay beside them. A house nobody belongs to is
//! ignored and reported in [`TreeView::house_missing`].

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::layout::{TreeLayout, TreeLayoutEngine};
use crate::model::{PersonId, TreeDocument};

/// Which branch of the tree the canvas shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum BranchFocus {
    /// The whole tree.
    #[default]
    All,
    /// A person and their ancestors.
    Ancestors(PersonId),
    /// A person, their descendants and those descendants' partners.
    Descendants(PersonId),
    /// A person's ancestors and descendants together.
    Lineage(PersonId),
}

impl BranchFocus {
    /// The person the focus is built around, if any.
    pub fn anchor(self) -> Option<PersonId> {
        match self {
            BranchFocus::All => None,
            BranchFocus::Ancestors(a) | BranchFocus::Descendants(a) | BranchFocus::Lineage(a) => {
                Some(a)
            }
        }
    }

    /// Short name of the focus mode.
    pub fn label(self) -> &'static str {
        match self {
            BranchFocus::All => "All",
            BranchFocus::Ancestors(_) => "Ancestors",
            BranchFocus::Descendants(_) => "Descendants",
            BranchFocus::Lineage(_) => "Lineage",
        }
    }

    /// This focus, or `All` if its anchor is not in `doc`.
    pub fn resolve(self, doc: &TreeDocument) -> BranchFocus {
        match self.anchor() {
            Some(a) if !doc.contains(a) => BranchFocus::All,
            _ => self,
        }
    }

    fn shows_ancestors(self) -> bool {
        matches!(self, BranchFocus::Ancestors(_) | BranchFocus::Lineage(_))
    }

    fn shows_descendants(self) -> bool {
        matches!(self, BranchFocus::Descendants(_) | BranchFocus::Lineage(_))
    }
}

/// Parent / child / partner lookups built once per view.
struct Adjacency {
    parents: BTreeMap<PersonId, Vec<PersonId>>,
    children: BTreeMap<PersonId, Vec<PersonId>>,
    partners: BTreeMap<PersonId, Vec<PersonId>>,
}

impl Adjacency {
    fn new(doc: &TreeDocument) -> Self {
        let mut parents: BTreeMap<PersonId, Vec<PersonId>> = BTreeMap::new();
        let mut children: BTreeMap<PersonId, Vec<PersonId>> = BTreeMap::new();
        let mut partners: BTreeMap<PersonId, Vec<PersonId>> = BTreeMap::new();
        for (p, c) in doc.parent_child_links() {
            parents.entry(c).or_default().push(p);
            children.entry(p).or_default().push(c);
        }
        for (a, b) in doc.partner_links() {
            partners.entry(a).or_default().push(b);
            partners.entry(b).or_default().push(a);
        }
        Self {
            parents,
            children,
            partners,
        }
    }

    fn get(map: &BTreeMap<PersonId, Vec<PersonId>>, id: PersonId) -> &[PersonId] {
        map.get(&id).map(Vec::as_slice).unwrap_or(&[])
    }

    fn parents(&self, id: PersonId) -> &[PersonId] {
        Self::get(&self.parents, id)
    }

    fn children(&self, id: PersonId) -> &[PersonId] {
        Self::get(&self.children, id)
    }

    fn partners(&self, id: PersonId) -> &[PersonId] {
        Self::get(&self.partners, id)
    }

    /// Everyone reachable from `start` by one or more `step`s.
    fn reach(
        &self,
        start: impl IntoIterator<Item = PersonId>,
        step: impl Fn(PersonId) -> Vec<PersonId>,
    ) -> BTreeSet<PersonId> {
        let mut seen = BTreeSet::new();
        let mut queue: VecDeque<PersonId> = start.into_iter().collect();
        while let Some(cur) = queue.pop_front() {
            for next in step(cur) {
                if seen.insert(next) {
                    queue.push_back(next);
                }
            }
        }
        // Start nodes are only included when reached from another start
        // node (one collapsed person below another); the parent graph is
        // acyclic, so nobody reaches themselves.
        seen
    }
}

/// Which people the canvas shows for a focus and a set of collapsed
/// people. See the [module docs](self) for the rules.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TreeView {
    /// The focus in effect: the requested one, or `All` if its anchor is
    /// gone.
    pub focus: BranchFocus,
    /// The requested focus had an anchor that is not in the document.
    pub anchor_missing: bool,
    /// People shown on the canvas.
    pub visible: BTreeSet<PersonId>,
    /// Collapsed people that exist, are visible and have something to
    /// collapse in this view.
    pub collapsed: BTreeSet<PersonId>,
    /// For each collapsed person in [`Self::collapsed`], how many of their
    /// descendants the collapse hides (for the canvas badge).
    pub hidden_descendants: BTreeMap<PersonId, usize>,
    /// Visible people with descendants in this view that can be collapsed.
    pub collapsible: BTreeSet<PersonId>,
    /// People in the whole document.
    pub total: usize,
    /// The house filter in effect (as requested), if any.
    pub house: Option<String>,
    /// A house filter was requested but nobody in the document belongs
    /// to that house, so it was not applied.
    pub house_missing: bool,
}

impl TreeView {
    /// Works out the view narrowed to one house (see the
    /// [module docs](self)); `None` or a blank house is the same as
    /// [`TreeView::compute`]. `doc` is only read.
    pub fn compute_with_house(
        doc: &TreeDocument,
        focus: BranchFocus,
        collapsed: &BTreeSet<PersonId>,
        house: Option<&str>,
    ) -> TreeView {
        let mut view = Self::compute(doc, focus, collapsed);
        let Some(house) = house.filter(|h| !h.trim().is_empty()) else {
            return view;
        };
        view.house = Some(house.trim().to_owned());
        let members = doc.members_of_house(house);
        if members.is_empty() {
            view.house_missing = true;
            return view;
        }
        let mut keep = members.clone();
        for &m in &members {
            keep.extend(doc.partners_of(m));
        }
        view.visible.retain(|id| keep.contains(id));
        let visible = &view.visible;
        view.collapsed.retain(|id| visible.contains(id));
        view.collapsible.retain(|id| visible.contains(id));
        view.hidden_descendants.retain(|id, _| visible.contains(id));
        view
    }

    /// Works out the view; `doc` is only read.
    pub fn compute(
        doc: &TreeDocument,
        focus: BranchFocus,
        collapsed: &BTreeSet<PersonId>,
    ) -> TreeView {
        let effective = focus.resolve(doc);
        let anchor_missing = effective != focus;
        let adj = Adjacency::new(doc);

        // --- base set from the focus
        let mut base: BTreeSet<PersonId> = match effective.anchor() {
            None => doc.person_ids().collect(),
            Some(a) => BTreeSet::from([a]),
        };
        let mut forced = BTreeSet::new();
        if let Some(a) = effective.anchor() {
            forced.insert(a);
            if effective.shows_ancestors() {
                let anc = adj.reach([a], |id| adj.parents(id).to_vec());
                forced.extend(anc.iter().copied());
                base.extend(anc);
            }
            if effective.shows_descendants() {
                let desc = adj.reach([a], |id| adj.children(id).to_vec());
                let line: Vec<PersonId> = std::iter::once(a).chain(desc).collect();
                for &id in &line {
                    base.insert(id);
                    base.extend(adj.partners(id).iter().copied());
                }
            }
        }

        let in_base = |id: &PersonId| base.contains(id);
        let base_parents = |id: PersonId| -> Vec<PersonId> {
            adj.parents(id).iter().copied().filter(in_base).collect()
        };
        let base_children = |id: PersonId| -> Vec<PersonId> {
            adj.children(id).iter().copied().filter(in_base).collect()
        };
        let collapsible_in_base: BTreeSet<PersonId> = base
            .iter()
            .copied()
            .filter(|&id| base_children(id).iter().any(|c| !forced.contains(c)))
            .collect();
        let wanted: BTreeSet<PersonId> = collapsed
            .iter()
            .copied()
            .filter(|id| collapsible_in_base.contains(id))
            .collect();

        // --- candidates for hiding: descendants of collapsed people
        let mut candidates = adj.reach(wanted.iter().copied(), base_children);
        for f in &forced {
            candidates.remove(f);
        }
        let visible = if candidates.is_empty() {
            base.clone()
        } else {
            // A child may be entered from a visible parent only if none of
            // its parents is collapsed.
            let open_child = |c: PersonId| base_parents(c).iter().all(|p| !wanted.contains(p));
            // Whether a person is tied into a hidden subtree: a hidden
            // parent or partner, or a hidden child whose other parent is
            // hidden too (a family formed inside the subtree). A child of
            // the collapsed person themselves is not such a tie, so a
            // co-parent of the collapsed person (partnered or not) stays.
            let touches_hidden = |id: PersonId| {
                let up_or_side = adj
                    .parents(id)
                    .iter()
                    .chain(adj.partners(id))
                    .any(|w| candidates.contains(w));
                let down = !wanted.contains(&id)
                    && adj.children(id).iter().any(|w| {
                        candidates.contains(w)
                            && adj.parents(*w).iter().any(|p| candidates.contains(p))
                    });
                up_or_side || down
            };
            // Start from everyone the collapse cannot have cut off: the
            // forced people and those with no tie into a hidden subtree.
            let mut start: Vec<PersonId> = base
                .iter()
                .copied()
                .filter(|id| {
                    forced.contains(id) || (!candidates.contains(id) && !touches_hidden(*id))
                })
                .collect();
            if start.is_empty() {
                start = base.difference(&candidates).copied().collect();
            }
            let mut visible: BTreeSet<PersonId> = start.iter().copied().collect();
            let mut queue: VecDeque<PersonId> = start.into();
            while let Some(v) = queue.pop_front() {
                let side = adj
                    .parents(v)
                    .iter()
                    .chain(adj.partners(v))
                    .copied()
                    .filter(|w| !candidates.contains(w));
                let down = adj
                    .children(v)
                    .iter()
                    .copied()
                    .filter(|&w| !candidates.contains(&w) || open_child(w));
                let next: Vec<PersonId> = side.chain(down).filter(in_base).collect();
                for w in next {
                    if visible.insert(w) {
                        queue.push_back(w);
                    }
                }
            }
            visible
        };

        let collapsed: BTreeSet<PersonId> = wanted
            .iter()
            .copied()
            .filter(|id| visible.contains(id))
            .collect();
        let hidden_descendants = collapsed
            .iter()
            .map(|&c| {
                let n = adj
                    .reach([c], base_children)
                    .iter()
                    .filter(|id| !visible.contains(id))
                    .count();
                (c, n)
            })
            .collect();
        let collapsible = collapsible_in_base
            .into_iter()
            .filter(|id| visible.contains(id))
            .collect();

        TreeView {
            focus: effective,
            anchor_missing,
            visible,
            collapsed,
            hidden_descendants,
            collapsible,
            total: doc.len(),
            house: None,
            house_missing: false,
        }
    }

    /// Whether some people of the document are not shown.
    pub fn is_filtered(&self) -> bool {
        self.visible.len() < self.total
    }

    /// People of the document not shown.
    pub fn hidden_count(&self) -> usize {
        self.total - self.visible.len()
    }

    pub fn is_visible(&self, id: PersonId) -> bool {
        self.visible.contains(&id)
    }

    pub fn is_collapsed(&self, id: PersonId) -> bool {
        self.collapsed.contains(&id)
    }

    /// Descendants hidden by collapsing `id` (0 if it is not collapsed).
    pub fn hidden_descendants_of(&self, id: PersonId) -> usize {
        self.hidden_descendants.get(&id).copied().unwrap_or(0)
    }

    /// A copy of `doc` holding only the visible people and the links
    /// between them, ids unchanged.
    pub fn project(&self, doc: &TreeDocument) -> TreeDocument {
        doc.subset(&self.visible)
    }

    /// Lays out the visible people. Unfiltered views lay out `doc`
    /// itself, so they match the plain layout exactly.
    pub fn layout(&self, doc: &TreeDocument, engine: &TreeLayoutEngine) -> TreeLayout {
        if self.is_filtered() {
            engine.layout(&self.project(doc))
        } else {
            engine.layout(doc)
        }
    }
}

/// Drops ids that are not in `doc` from a collapsed set.
pub fn prune_collapsed(doc: &TreeDocument, collapsed: &mut BTreeSet<PersonId>) {
    collapsed.retain(|id| doc.contains(*id));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::PersonData;

    /// ```text
    ///  gpa ─ gma        other_gpa
    ///     │                 │
    ///  dad ─ mom         aunt_in_law ─ uncle   (uncle: child of gpa/gma)
    ///     │
    ///  me ─ spouse      sib
    ///     │
    ///  kid ─ kid_spouse
    ///     │
    ///  grandkid
    /// ```
    struct Family {
        doc: TreeDocument,
        gpa: PersonId,
        gma: PersonId,
        dad: PersonId,
        mom: PersonId,
        uncle: PersonId,
        aunt: PersonId,
        me: PersonId,
        spouse: PersonId,
        sib: PersonId,
        kid: PersonId,
        kid_spouse: PersonId,
        grandkid: PersonId,
        loner: PersonId,
    }

    fn family() -> Family {
        let mut d = TreeDocument::new();
        let mut add = |n: &str| d.add_person(PersonData::named(n)).unwrap();
        let gpa = add("gpa");
        let gma = add("gma");
        let dad = add("dad");
        let mom = add("mom");
        let uncle = add("uncle");
        let aunt = add("aunt");
        let me = add("me");
        let spouse = add("spouse");
        let sib = add("sib");
        let kid = add("kid");
        let kid_spouse = add("kid_spouse");
        let grandkid = add("grandkid");
        let loner = add("loner");
        d.link_partners(gpa, gma).unwrap();
        for c in [dad, uncle] {
            d.link_parent(gpa, c).unwrap();
            d.link_parent(gma, c).unwrap();
        }
        d.link_partners(dad, mom).unwrap();
        d.link_partners(uncle, aunt).unwrap();
        for c in [me, sib] {
            d.link_parent(dad, c).unwrap();
            d.link_parent(mom, c).unwrap();
        }
        d.link_partners(me, spouse).unwrap();
        d.link_parent(me, kid).unwrap();
        d.link_parent(spouse, kid).unwrap();
        d.link_partners(kid, kid_spouse).unwrap();
        d.link_parent(kid, grandkid).unwrap();
        d.link_parent(kid_spouse, grandkid).unwrap();
        Family {
            doc: d,
            gpa,
            gma,
            dad,
            mom,
            uncle,
            aunt,
            me,
            spouse,
            sib,
            kid,
            kid_spouse,
            grandkid,
            loner,
        }
    }

    fn set(ids: &[PersonId]) -> BTreeSet<PersonId> {
        ids.iter().copied().collect()
    }

    fn none() -> BTreeSet<PersonId> {
        BTreeSet::new()
    }

    #[test]
    fn all_shows_everyone_and_lays_out_like_the_plain_engine() {
        let f = family();
        let v = TreeView::compute(&f.doc, BranchFocus::All, &none());
        assert_eq!(v.visible, f.doc.person_ids().collect());
        assert!(!v.is_filtered());
        assert_eq!(v.hidden_count(), 0);
        assert!(!v.anchor_missing);
        let engine = TreeLayoutEngine::default();
        assert_eq!(v.layout(&f.doc, &engine), engine.layout(&f.doc));
    }

    #[test]
    fn ancestors_focus_keeps_only_the_anchor_and_their_ancestors() {
        let f = family();
        let v = TreeView::compute(&f.doc, BranchFocus::Ancestors(f.me), &none());
        assert_eq!(v.visible, set(&[f.me, f.dad, f.mom, f.gpa, f.gma]));
        assert!(v.is_filtered());
        assert_eq!(v.hidden_count(), f.doc.len() - 5);
        // Nothing in this view has descendants to fold away.
        assert!(v.collapsible.is_empty(), "{:?}", v.collapsible);
    }

    #[test]
    fn descendants_focus_keeps_partners_of_the_line() {
        let f = family();
        let v = TreeView::compute(&f.doc, BranchFocus::Descendants(f.me), &none());
        assert_eq!(
            v.visible,
            set(&[f.me, f.spouse, f.kid, f.kid_spouse, f.grandkid])
        );
        assert_eq!(v.collapsible, set(&[f.me, f.spouse, f.kid, f.kid_spouse]));
    }

    #[test]
    fn lineage_focus_is_ancestors_and_descendants() {
        let f = family();
        let v = TreeView::compute(&f.doc, BranchFocus::Lineage(f.me), &none());
        assert_eq!(
            v.visible,
            set(&[
                f.gpa,
                f.gma,
                f.dad,
                f.mom,
                f.me,
                f.spouse,
                f.kid,
                f.kid_spouse,
                f.grandkid
            ])
        );
        assert!(!v.visible.contains(&f.sib));
        assert!(!v.visible.contains(&f.uncle));
        // Ancestors only lead down to the anchor, which never hides.
        assert!(!v.collapsible.contains(&f.dad));
        assert!(v.collapsible.contains(&f.me));
    }

    #[test]
    fn collapsing_hides_descendants_and_married_in_partners() {
        let f = family();
        let v = TreeView::compute(&f.doc, BranchFocus::All, &set(&[f.dad]));
        for id in [f.me, f.sib, f.kid, f.grandkid, f.spouse, f.kid_spouse] {
            assert!(!v.is_visible(id), "{id} hidden");
        }
        for id in [f.dad, f.mom, f.gpa, f.gma, f.uncle, f.aunt, f.loner] {
            assert!(v.is_visible(id), "{id} shown");
        }
        assert!(v.is_collapsed(f.dad));
        // me, sib, kid, grandkid.
        assert_eq!(v.hidden_descendants_of(f.dad), 4);
        assert_eq!(v.hidden_count(), 6);
        // Partner-only and childless people are not collapsible.
        assert!(!v.collapsible.contains(&f.aunt));
        assert!(!v.collapsible.contains(&f.loner));
    }

    #[test]
    fn collapsing_one_partner_hides_shared_children() {
        let f = family();
        let v = TreeView::compute(&f.doc, BranchFocus::All, &set(&[f.mom]));
        assert!(!v.is_visible(f.me) && !v.is_visible(f.sib));
        assert!(v.is_visible(f.dad), "the other partner stays");
        assert_eq!(v.hidden_descendants_of(f.mom), 4);
    }

    #[test]
    fn nested_collapse_reports_only_the_outer_badge() {
        let f = family();
        let v = TreeView::compute(&f.doc, BranchFocus::All, &set(&[f.gpa, f.kid]));
        assert!(!v.is_visible(f.kid));
        assert!(v.is_collapsed(f.gpa));
        assert!(!v.is_collapsed(f.kid), "hidden people show no badge");
        let v = TreeView::compute(&f.doc, BranchFocus::All, &set(&[f.kid]));
        assert_eq!(v.hidden_descendants_of(f.kid), 1);
        assert!(v.is_visible(f.kid_spouse), "kid's spouse still has kid");
    }

    #[test]
    fn unpartnered_co_parent_of_the_collapsed_person_stays_visible() {
        // a -> c <- b, with no partnership between a and b.
        let mut d = TreeDocument::new();
        let mut add = |n: &str| d.add_person(PersonData::named(n)).unwrap();
        let a = add("a");
        let b = add("b");
        let c = add("c");
        d.link_parent(a, c).unwrap();
        d.link_parent(b, c).unwrap();
        let v = TreeView::compute(&d, BranchFocus::All, &set(&[a]));
        assert!(!v.is_visible(c), "a's child hides");
        assert!(v.is_visible(a));
        assert!(v.is_visible(b), "b is not a descendant of a");
        assert_eq!(v.hidden_descendants_of(a), 1);
        assert_eq!(v.visible, set(&[a, b]));

        // But an unpartnered co-parent of a hidden descendant's child,
        // tied only to the hidden subtree, hides with it.
        let mut d2 = d.clone();
        let x = d2.add_person(PersonData::named("x")).unwrap();
        let gc = d2.add_child(c, PersonData::named("gc")).unwrap();
        d2.link_parent(x, gc).unwrap();
        let v = TreeView::compute(&d2, BranchFocus::All, &set(&[a]));
        assert_eq!(v.visible, set(&[a, b]), "x and gc hide with c");
        assert_eq!(v.hidden_descendants_of(a), 2);

        // Collapsing b too keeps both parents visible and c hidden.
        let v = TreeView::compute(&d, BranchFocus::All, &set(&[a, b]));
        assert_eq!(v.visible, set(&[a, b]));
    }

    #[test]
    fn collapsed_person_below_another_collapse_hides_with_their_family() {
        let f = family();
        let v = TreeView::compute(&f.doc, BranchFocus::All, &set(&[f.me, f.gpa]));
        assert_eq!(v.visible, set(&[f.gpa, f.gma, f.loner]));
        assert!(!v.is_collapsed(f.me), "hidden, so no badge");
        assert_eq!(v.hidden_descendants_of(f.gpa), 6);
    }

    #[test]
    fn descendant_reached_by_another_expanded_branch_stays_visible() {
        // a and b are unrelated; their children marry and have x.
        let mut d = TreeDocument::new();
        let mut add = |n: &str| d.add_person(PersonData::named(n)).unwrap();
        let a = add("a");
        let b = add("b");
        let ca = add("ca");
        let cb = add("cb");
        let x = add("x");
        d.link_parent(a, ca).unwrap();
        d.link_parent(b, cb).unwrap();
        d.link_partners(ca, cb).unwrap();
        d.link_parent(ca, x).unwrap();
        d.link_parent(cb, x).unwrap();
        let v = TreeView::compute(&d, BranchFocus::All, &set(&[a]));
        assert!(!v.is_visible(ca), "a's own child hides");
        assert!(v.is_visible(x), "x is still reached through b's branch");
        assert!(v.is_visible(cb));
        assert_eq!(v.hidden_descendants_of(a), 1);
        // Collapsing both branches hides everything below them.
        let v = TreeView::compute(&d, BranchFocus::All, &set(&[a, b]));
        assert_eq!(v.visible, set(&[a, b]));
        assert_eq!(v.hidden_descendants_of(b), 2);
    }

    #[test]
    fn spouse_with_their_own_family_keeps_shared_children_visible() {
        let mut f = family();
        let in_law = f
            .doc
            .add_parent(f.spouse, PersonData::named("in-law"))
            .unwrap();
        let v = TreeView::compute(&f.doc, BranchFocus::All, &set(&[f.dad]));
        assert!(!v.is_visible(f.me), "dad's own child hides");
        for id in [in_law, f.spouse, f.kid, f.kid_spouse, f.grandkid] {
            assert!(v.is_visible(id), "{id} reached through the in-law branch");
        }
        assert_eq!(v.hidden_descendants_of(f.dad), 2, "me and sib");
    }

    #[test]
    fn ancestor_line_never_hides_in_ancestor_views() {
        let f = family();
        let v = TreeView::compute(&f.doc, BranchFocus::Lineage(f.me), &set(&[f.gpa, f.me]));
        for id in [f.gpa, f.gma, f.dad, f.mom, f.me, f.spouse] {
            assert!(v.is_visible(id), "{id}");
        }
        assert!(!v.is_collapsed(f.gpa), "nothing to collapse there");
        assert!(v.is_collapsed(f.me));
        assert!(!v.is_visible(f.kid) && !v.is_visible(f.grandkid));
        assert!(!v.is_visible(f.kid_spouse), "stranded by the collapse");
    }

    #[test]
    fn missing_anchor_falls_back_to_all() {
        let mut f = family();
        f.doc.delete_person(f.me).unwrap();
        for focus in [
            BranchFocus::Ancestors(f.me),
            BranchFocus::Descendants(f.me),
            BranchFocus::Lineage(f.me),
        ] {
            let v = TreeView::compute(&f.doc, focus, &none());
            assert_eq!(v.focus, BranchFocus::All);
            assert!(v.anchor_missing);
            assert_eq!(v.visible.len(), f.doc.len());
        }
        assert_eq!(BranchFocus::Lineage(f.me).resolve(&f.doc), BranchFocus::All);
        assert_eq!(
            BranchFocus::Lineage(f.dad).resolve(&f.doc),
            BranchFocus::Lineage(f.dad)
        );
    }

    #[test]
    fn unknown_and_out_of_view_collapsed_ids_are_ignored() {
        let f = family();
        let ghost = PersonId(9_999);
        let v = TreeView::compute(&f.doc, BranchFocus::All, &set(&[ghost]));
        assert_eq!(v.visible.len(), f.doc.len());
        assert!(v.collapsed.is_empty());
        // gpa is outside a Descendants(me) view.
        let v = TreeView::compute(&f.doc, BranchFocus::Descendants(f.me), &set(&[f.gpa]));
        assert_eq!(v.visible.len(), 5);
        assert!(v.collapsed.is_empty());

        let mut c = set(&[ghost, f.me]);
        prune_collapsed(&f.doc, &mut c);
        assert_eq!(c, set(&[f.me]));
    }

    #[test]
    fn views_never_change_the_document() {
        let f = family();
        let before = f.doc.clone();
        for focus in [
            BranchFocus::All,
            BranchFocus::Ancestors(f.kid),
            BranchFocus::Descendants(f.gpa),
            BranchFocus::Lineage(f.dad),
        ] {
            let v = TreeView::compute(&f.doc, focus, &set(&[f.dad, f.kid]));
            let _ = v.layout(&f.doc, &TreeLayoutEngine::default());
            let _ = v.project(&f.doc);
        }
        assert_eq!(f.doc, before);
    }

    #[test]
    fn projection_and_layout_hold_only_visible_people_and_their_links() {
        let f = family();
        let v = TreeView::compute(&f.doc, BranchFocus::Descendants(f.me), &none());
        let p = v.project(&f.doc);
        assert_eq!(p.person_ids().collect::<BTreeSet<_>>(), v.visible);
        assert_eq!(p.person(f.me).unwrap().data.name, "me");
        assert!(
            p.parents_of(f.me).is_empty(),
            "links to hidden parents dropped"
        );
        assert_eq!(p.children_of(f.me), vec![f.kid]);
        assert!(p.are_partners(f.me, f.spouse));
        let layout = v.layout(&f.doc, &TreeLayoutEngine::default());
        assert_eq!(
            layout.nodes.keys().copied().collect::<BTreeSet<_>>(),
            v.visible
        );
        assert!(layout.rect(f.dad).is_none());
    }

    #[test]
    fn focus_labels_and_anchors() {
        let id = PersonId(3);
        assert_eq!(BranchFocus::All.anchor(), None);
        assert_eq!(BranchFocus::Ancestors(id).anchor(), Some(id));
        assert_eq!(BranchFocus::Descendants(id).label(), "Descendants");
        assert_eq!(BranchFocus::Lineage(id).label(), "Lineage");
        assert_eq!(BranchFocus::default(), BranchFocus::All);
    }

    fn housed(f: &mut Family) {
        for id in [f.gpa, f.dad, f.uncle, f.me, f.sib] {
            f.doc.person_data_mut(id).unwrap().house = "Windsor".into();
        }
        f.doc.person_data_mut(f.kid).unwrap().house = " windsor ".into();
        f.doc.person_data_mut(f.loner).unwrap().house = "Tudor".into();
    }

    #[test]
    fn house_filter_keeps_members_and_their_partners() {
        let mut f = family();
        housed(&mut f);
        let before = f.doc.clone();
        let v = TreeView::compute_with_house(&f.doc, BranchFocus::All, &none(), Some("WINDSOR"));
        assert_eq!(
            v.visible,
            set(&[
                f.gpa,
                f.gma,
                f.dad,
                f.mom,
                f.uncle,
                f.aunt,
                f.me,
                f.spouse,
                f.sib,
                f.kid,
                f.kid_spouse
            ])
        );
        assert!(!v.visible.contains(&f.grandkid));
        assert!(!v.visible.contains(&f.loner));
        assert_eq!(v.house.as_deref(), Some("WINDSOR"));
        assert!(!v.house_missing);
        assert!(v.is_filtered());
        assert_eq!(f.doc, before, "filtering never mutates the document");
        let tudor = TreeView::compute_with_house(&f.doc, BranchFocus::All, &none(), Some("Tudor"));
        assert_eq!(tudor.visible, set(&[f.loner]));
    }

    #[test]
    fn house_filter_combines_with_focus_and_collapse() {
        let mut f = family();
        housed(&mut f);
        let v = TreeView::compute_with_house(
            &f.doc,
            BranchFocus::Descendants(f.me),
            &set(&[f.kid]),
            Some("Windsor"),
        );
        assert_eq!(v.visible, set(&[f.me, f.spouse, f.kid, f.kid_spouse]));
        assert!(v.collapsed.contains(&f.kid));
        assert!(v.collapsible.iter().all(|id| v.visible.contains(id)));
    }

    #[test]
    fn unknown_or_blank_house_is_ignored() {
        let mut f = family();
        housed(&mut f);
        let plain = TreeView::compute(&f.doc, BranchFocus::All, &none());
        for h in [None, Some(""), Some("  ")] {
            assert_eq!(
                TreeView::compute_with_house(&f.doc, BranchFocus::All, &none(), h),
                plain
            );
        }
        let v = TreeView::compute_with_house(&f.doc, BranchFocus::All, &none(), Some("Stuart"));
        assert!(v.house_missing);
        assert_eq!(v.visible, plain.visible);
    }
}
