//! Relationship finder: how two people of a tree are related.
//!
//! [`find_relationships`] is pure and read-only. It reports
//!
//! * every **blood** (consanguineous) relationship through common
//!   ancestors — parent / child, (great-)grandparent / grandchild, full
//!   and half siblings, aunt / uncle, niece / nephew and Nth cousins M
//!   times removed — with one path per distinct line of descent, so
//!   pedigree collapse (cousins who married, double cousins) shows each
//!   route separately, shortest first and at most
//!   [`MAX_RELATIONSHIP_PATHS`] of them;
//! * a direct **partner** link;
//! * otherwise the shortest **connection** through parent, child and
//!   partner links (in-laws, step-relatives), or no recorded relationship.
//!
//! Each path lists its steps in order from person A to person B so a
//! canvas can highlight the people and connectors along it. The model has
//! no sex field, so labels are gender neutral ("Aunt/Uncle").

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::model::{PersonId, TreeDocument, TreeError, MAX_PARENTS};

/// At most this many blood paths are reported.
pub const MAX_RELATIONSHIP_PATHS: usize = 8;

/// Upward route nodes kept per person before giving up on finding further
/// (longer) routes. Routes share their prefixes ([`UpRoutes`]), so memory
/// stays linear in this bound however deep or collapsed the pedigree is.
const MAX_UP_NODES: usize = 50_000;

/// People visited while checking pairs of upward routes for disjointness
/// before giving up; bounds latency for deep and heavily collapsed trees.
const MAX_PAIR_WORK: usize = 2_000_000;

/// How `to` relates to `from` in one [`RelationshipStep`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StepKind {
    /// `to` is a parent of `from` (one generation up).
    Parent,
    /// `to` is a child of `from` (one generation down).
    Child,
    /// `to` is a partner of `from`.
    Partner,
}

impl StepKind {
    /// "parent", "child" or "partner".
    pub fn noun(self) -> &'static str {
        match self {
            StepKind::Parent => "parent",
            StepKind::Child => "child",
            StepKind::Partner => "partner",
        }
    }
}

/// One link of a [`RelationshipPath`]: `to` is `from`'s `kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RelationshipStep {
    pub from: PersonId,
    pub to: PersonId,
    pub kind: StepKind,
}

/// What kind of relationship a path describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PathKind {
    /// Descent from one or two common ancestors.
    Blood,
    /// A and B are partners.
    Partner,
    /// No blood relationship; the shortest route through parent, child
    /// and partner links (in-laws, step-relatives, co-parents).
    Connection,
}

/// For collateral blood relatives (siblings, cousins, aunts / uncles):
/// whether they descend from a couple or from one shared ancestor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BloodLine {
    /// Both ancestors of the line are shared (e.g. full siblings).
    Full,
    /// Only one ancestor is shared and the other parent differs.
    Half,
    /// One shared ancestor is recorded and no other parent on either side,
    /// so full or half cannot be told.
    Undetermined,
}

/// One way A and B are related.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationshipPath {
    pub kind: PathKind,
    /// What B is to A, e.g. "Grandparent", "Half sibling", "First cousin
    /// once removed", "Partner", "Parent-in-law".
    pub label: String,
    /// The common ancestors of a blood path (one, or two for a couple),
    /// ascending by id; empty for other kinds. When A is an ancestor of B
    /// (or the reverse) the ancestor itself is listed.
    pub common_ancestors: Vec<PersonId>,
    /// Links from A to B in order. A blood path goes up from A to its
    /// first common ancestor, then down to B.
    pub steps: Vec<RelationshipStep>,
    /// Blood paths only: generations from A up to the common ancestor and
    /// from there down to B.
    pub generations: Option<(usize, usize)>,
    /// Collateral blood paths only (both generations at least one).
    pub blood_line: Option<BloodLine>,
}

impl RelationshipPath {
    /// People along the path, in order from A to B, followed by any
    /// further common ancestor not on the step chain.
    pub fn people(&self) -> Vec<PersonId> {
        let mut out = Vec::with_capacity(self.steps.len() + 2);
        if let Some(first) = self.steps.first() {
            out.push(first.from);
        }
        out.extend(self.steps.iter().map(|s| s.to));
        for a in &self.common_ancestors {
            if !out.contains(a) {
                out.push(*a);
            }
        }
        out
    }

    /// Parent → child links to highlight: those along the steps, plus the
    /// links from a second common ancestor down to the two lines it heads.
    pub fn parent_child_edges(&self) -> Vec<(PersonId, PersonId)> {
        let mut out: Vec<(PersonId, PersonId)> = self
            .steps
            .iter()
            .filter_map(|s| match s.kind {
                StepKind::Parent => Some((s.to, s.from)),
                StepKind::Child => Some((s.from, s.to)),
                StepKind::Partner => None,
            })
            .collect();
        if let Some((up, down)) = self.generations {
            if up >= 1 && down >= 1 && self.steps.len() == up + down {
                let (top_a, top_b) = (self.steps[up - 1].from, self.steps[up].to);
                let apex = self.steps[up - 1].to;
                for &other in self.common_ancestors.iter().filter(|&&c| c != apex) {
                    out.push((other, top_a));
                    out.push((other, top_b));
                }
            }
        }
        out
    }

    /// Partner links to highlight, lower id first.
    pub fn partner_edges(&self) -> Vec<(PersonId, PersonId)> {
        self.steps
            .iter()
            .filter(|s| s.kind == StepKind::Partner)
            .map(|s| (s.from.min(s.to), s.from.max(s.to)))
            .collect()
    }
}

/// Everything [`find_relationships`] found about A and B.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationshipSummary {
    pub a: PersonId,
    pub b: PersonId,
    /// Whether A and B are recorded as partners.
    pub partners: bool,
    /// The partner path (if partners) first, then blood paths shortest
    /// first; or, without either, the one shortest connection path.
    /// Empty when no relationship is recorded.
    pub paths: Vec<RelationshipPath>,
    /// More blood paths exist (or may exist) than are listed.
    pub truncated: bool,
}

impl RelationshipSummary {
    /// Whether any relationship (blood, partner or connection) was found.
    pub fn is_related(&self) -> bool {
        !self.paths.is_empty()
    }

    /// Whether A and B are blood relatives.
    pub fn is_blood_related(&self) -> bool {
        self.paths.iter().any(|p| p.kind == PathKind::Blood)
    }

    /// The distinct path labels in path order.
    pub fn labels(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for p in &self.paths {
            if !out.contains(&p.label.as_str()) {
                out.push(&p.label);
            }
        }
        out
    }

    /// One line describing the relationship, e.g. "Partner; First cousin"
    /// or "No recorded relationship".
    pub fn headline(&self) -> String {
        if self.paths.is_empty() {
            "No recorded relationship".into()
        } else {
            self.labels().join("; ")
        }
    }
}

/// Finds how B is related to A. Errors if either person does not exist
/// ([`TreeError::UnknownPerson`]) or both are the same person
/// ([`TreeError::SelfLink`]).
pub fn find_relationships(
    doc: &TreeDocument,
    a: PersonId,
    b: PersonId,
) -> Result<RelationshipSummary, TreeError> {
    for id in [a, b] {
        if !doc.contains(id) {
            return Err(TreeError::UnknownPerson(id));
        }
    }
    if a == b {
        return Err(TreeError::SelfLink);
    }
    let graph = Graph::new(doc);
    let partners = doc.are_partners(a, b);
    let (blood, truncated) = blood_paths(&graph, a, b);
    let mut paths = Vec::new();
    if partners {
        paths.push(RelationshipPath {
            kind: PathKind::Partner,
            label: "Partner".into(),
            common_ancestors: Vec::new(),
            steps: vec![RelationshipStep {
                from: a,
                to: b,
                kind: StepKind::Partner,
            }],
            generations: None,
            blood_line: None,
        });
    }
    let has_blood = !blood.is_empty();
    paths.extend(blood);
    if !partners && !has_blood {
        if let Some(steps) = graph.shortest_connection(a, b) {
            paths.push(RelationshipPath {
                kind: PathKind::Connection,
                label: connection_label(&steps),
                common_ancestors: Vec::new(),
                steps,
                generations: None,
                blood_line: None,
            });
        }
    }
    Ok(RelationshipSummary {
        a,
        b,
        partners,
        paths,
        truncated,
    })
}

/// Adjacency lists of the tree, ascending by id.
struct Graph {
    parents: BTreeMap<PersonId, Vec<PersonId>>,
    children: BTreeMap<PersonId, Vec<PersonId>>,
    partners: BTreeMap<PersonId, Vec<PersonId>>,
}

const NONE: &[PersonId] = &[];

impl Graph {
    fn new(doc: &TreeDocument) -> Self {
        let mut parents: BTreeMap<PersonId, Vec<PersonId>> = BTreeMap::new();
        let mut children: BTreeMap<PersonId, Vec<PersonId>> = BTreeMap::new();
        let mut partners: BTreeMap<PersonId, Vec<PersonId>> = BTreeMap::new();
        // Links iterate in sorted order, so every list ends up ascending.
        for (p, c) in doc.parent_child_links() {
            parents.entry(c).or_default().push(p);
            children.entry(p).or_default().push(c);
        }
        for (x, y) in doc.partner_links() {
            partners.entry(x).or_default().push(y);
            partners.entry(y).or_default().push(x);
        }
        for v in partners.values_mut() {
            v.sort();
        }
        Self {
            parents,
            children,
            partners,
        }
    }

    fn parents(&self, id: PersonId) -> &[PersonId] {
        self.parents.get(&id).map_or(NONE, Vec::as_slice)
    }

    fn children(&self, id: PersonId) -> &[PersonId] {
        self.children.get(&id).map_or(NONE, Vec::as_slice)
    }

    fn partners(&self, id: PersonId) -> &[PersonId] {
        self.partners.get(&id).map_or(NONE, Vec::as_slice)
    }

    /// `start` and all its ancestors with their distance in generations
    /// and the BFS predecessor (the child the ancestor was reached from).
    fn ancestry(&self, start: PersonId) -> BTreeMap<PersonId, (usize, PersonId)> {
        let mut seen = BTreeMap::from([(start, (0, start))]);
        let mut queue = VecDeque::from([start]);
        while let Some(cur) = queue.pop_front() {
            let d = seen[&cur].0;
            for &p in self.parents(cur) {
                seen.entry(p).or_insert_with(|| {
                    queue.push_back(p);
                    (d + 1, cur)
                });
            }
        }
        seen
    }

    /// Every upward route from `start` through people in `useful`,
    /// breadth first (so shortest first), as a shared-prefix arena of at
    /// most [`MAX_UP_NODES`] nodes; routes ending at a person in `targets`
    /// are indexed by that person.
    fn up_routes(
        &self,
        start: PersonId,
        targets: &BTreeSet<PersonId>,
        useful: &BTreeSet<PersonId>,
    ) -> UpRoutes {
        let mut r = UpRoutes {
            nodes: vec![UpNode {
                person: start,
                depth: 0,
                prev: None,
            }],
            at_target: BTreeMap::new(),
            truncated: false,
        };
        let mut cursor = 0;
        while cursor < r.nodes.len() {
            let node = r.nodes[cursor];
            for &p in self.parents(node.person) {
                if !useful.contains(&p) {
                    continue;
                }
                if r.nodes.len() >= MAX_UP_NODES {
                    r.truncated = true;
                    break;
                }
                r.nodes.push(UpNode {
                    person: p,
                    depth: node.depth + 1,
                    prev: Some(cursor),
                });
            }
            if targets.contains(&node.person) {
                r.at_target.entry(node.person).or_default().push(cursor);
            }
            cursor += 1;
        }
        r
    }

    /// Shortest route from `a` to `b` over parent, child and partner
    /// links; neighbours are tried parents, children, then partners.
    fn shortest_connection(&self, a: PersonId, b: PersonId) -> Option<Vec<RelationshipStep>> {
        let mut prev: BTreeMap<PersonId, RelationshipStep> = BTreeMap::new();
        let mut queue = VecDeque::from([a]);
        let mut seen = BTreeSet::from([a]);
        while let Some(cur) = queue.pop_front() {
            if cur == b {
                let mut steps = Vec::new();
                let mut at = b;
                while at != a {
                    let s = prev[&at];
                    steps.push(s);
                    at = s.from;
                }
                steps.reverse();
                return Some(steps);
            }
            let neighbours = self
                .parents(cur)
                .iter()
                .map(|&p| (p, StepKind::Parent))
                .chain(self.children(cur).iter().map(|&c| (c, StepKind::Child)))
                .chain(self.partners(cur).iter().map(|&p| (p, StepKind::Partner)));
            for (next, kind) in neighbours {
                if seen.insert(next) {
                    prev.insert(
                        next,
                        RelationshipStep {
                            from: cur,
                            to: next,
                            kind,
                        },
                    );
                    queue.push_back(next);
                }
            }
        }
        None
    }
}

/// One node of [`UpRoutes`]: `person`, reached from node `prev` (its
/// child on the route), `depth` generations above the start.
#[derive(Debug, Clone, Copy)]
struct UpNode {
    person: PersonId,
    depth: usize,
    prev: Option<usize>,
}

/// Upward routes from one person sharing their common prefixes: a route is
/// a node index, read by following `prev` links back to the start.
#[derive(Debug)]
struct UpRoutes {
    nodes: Vec<UpNode>,
    /// Common ancestor → nodes of the routes ending there, shortest first.
    at_target: BTreeMap<PersonId, Vec<usize>>,
    /// The node bound stopped the search.
    truncated: bool,
}

impl UpRoutes {
    /// People of the route ending at `node`, from that node back down to
    /// the start; empty for `None`.
    fn chain(&self, node: Option<usize>) -> impl Iterator<Item = PersonId> + '_ {
        std::iter::successors(node, |&i| self.nodes[i].prev).map(|i| self.nodes[i].person)
    }

    /// The route ending at `node` in order from the start.
    fn path(&self, node: usize) -> Vec<PersonId> {
        let mut v: Vec<PersonId> = self.chain(Some(node)).collect();
        v.reverse();
        v
    }
}

/// Blood paths between `a` and `b`, shortest first, at most
/// [`MAX_RELATIONSHIP_PATHS`]; and whether more exist or may exist.
fn blood_paths(g: &Graph, a: PersonId, b: PersonId) -> (Vec<RelationshipPath>, bool) {
    let anc_a = g.ancestry(a);
    let anc_b = g.ancestry(b);
    let common: BTreeSet<PersonId> = anc_a
        .keys()
        .filter(|id| anc_b.contains_key(id))
        .copied()
        .collect();
    if common.is_empty() {
        return (Vec::new(), false);
    }
    // Only people who are common ancestors, or descend from one, can lie
    // on a route; walking just those keeps the search small.
    let mut useful = common.clone();
    let mut queue: VecDeque<PersonId> = common.iter().copied().collect();
    while let Some(cur) = queue.pop_front() {
        for &c in g.children(cur) {
            if (anc_a.contains_key(&c) || anc_b.contains_key(&c)) && useful.insert(c) {
                queue.push_back(c);
            }
        }
    }
    let ups_a = g.up_routes(a, &common, &useful);
    let ups_b = g.up_routes(b, &common, &useful);
    let mut truncated = ups_a.truncated || ups_b.truncated;

    // Routes that differ only in their apex are one line of descent from
    // a couple. Collateral routes are keyed by the nodes just below the
    // apex (which identify everything below it), direct-line routes by
    // their own nodes. Value: (generations up, down, apexes).
    type GroupKey = (bool, usize, usize);
    type Group = (usize, usize, Vec<PersonId>);
    let mut groups: BTreeMap<GroupKey, Group> = BTreeMap::new();
    let mut work = 0usize;
    let mut on_up: BTreeSet<PersonId> = BTreeSet::new();
    // Nearest apexes first, so the work budget goes to the shortest lines.
    let mut apexes: Vec<PersonId> = common.iter().copied().collect();
    apexes.sort_by_key(|c| (anc_a[c].0 + anc_b[c].0, *c));
    'apex: for apex in &apexes {
        let (Some(pa), Some(pb)) = (ups_a.at_target.get(apex), ups_b.at_target.get(apex)) else {
            continue;
        };
        for &ia in pa {
            let na = ups_a.nodes[ia];
            work += na.depth + 1;
            on_up.clear();
            on_up.extend(ups_a.chain(na.prev));
            for &ib in pb {
                let nb = ups_b.nodes[ib];
                work += nb.depth + 1;
                if work > MAX_PAIR_WORK {
                    truncated = true;
                    break 'apex;
                }
                // A route whose two halves meet below the apex passes
                // through a nearer common ancestor and is not its own line.
                if ups_b.chain(nb.prev).any(|p| on_up.contains(&p)) {
                    continue;
                }
                let key = match (na.prev, nb.prev) {
                    (Some(below_a), Some(below_b)) => (true, below_a, below_b),
                    _ => (false, ia, ib),
                };
                groups
                    .entry(key)
                    .or_insert_with(|| (na.depth, nb.depth, Vec::new()))
                    .2
                    .push(*apex);
            }
        }
    }

    let mut ranked: Vec<_> = groups.into_iter().collect();
    ranked.sort_by(|(kx, (ux, dx, ax)), (ky, (uy, dy, ay))| {
        (ux + dx)
            .cmp(&(uy + dy))
            .then(ay.len().cmp(&ax.len()))
            .then(kx.cmp(ky))
    });
    if ranked.len() > MAX_RELATIONSHIP_PATHS {
        ranked.truncate(MAX_RELATIONSHIP_PATHS);
        truncated = true;
    }
    // Only the listed routes are spelled out in full.
    let mut paths: Vec<RelationshipPath> = ranked
        .into_iter()
        .map(|((collateral, ia, ib), (_, _, mut apexes))| {
            apexes.sort();
            apexes.dedup();
            let (mut up, mut down) = (ups_a.path(ia), ups_b.path(ib));
            if collateral {
                up.push(apexes[0]);
                down.push(apexes[0]);
            }
            build_blood_path(g, up, down, apexes)
        })
        .collect();
    if paths.is_empty() {
        // Only possible when the bounds stopped the search: fall back to
        // the shortest route through the nearest common ancestor. Its
        // halves cannot meet below the apex, or that point would be nearer.
        let apex = apexes[0];
        let climb = |anc: &BTreeMap<PersonId, (usize, PersonId)>| {
            let mut path = vec![apex];
            let mut at = apex;
            while anc[&at].0 > 0 {
                at = anc[&at].1;
                path.push(at);
            }
            path.reverse();
            path
        };
        paths.push(build_blood_path(
            g,
            climb(&anc_a),
            climb(&anc_b),
            vec![apex],
        ));
        truncated = true;
    }
    (paths, truncated)
}

/// Builds a blood path from `up` (A … apex) and `down` (B … apex), both
/// ending at the first of `apexes`; further apexes are the other parent of
/// a collateral line's two top people.
fn build_blood_path(
    g: &Graph,
    up: Vec<PersonId>,
    down: Vec<PersonId>,
    apexes: Vec<PersonId>,
) -> RelationshipPath {
    let (gen_up, gen_down) = (up.len() - 1, down.len() - 1);
    let blood_line = (gen_up >= 1 && gen_down >= 1).then(|| {
        let (top_a, top_b) = (up[gen_up - 1], down[gen_down - 1]);
        let (pa, pb) = (g.parents(top_a), g.parents(top_b));
        if apexes.len() >= 2 {
            BloodLine::Full
        } else if pa.len() == MAX_PARENTS && pb.len() == MAX_PARENTS {
            // Both lines have both parents recorded: a different second
            // parent makes them half; the same one (only seen when the
            // search was cut short) makes them full.
            if pa == pb {
                BloodLine::Full
            } else {
                BloodLine::Half
            }
        } else {
            // A missing parent may be the shared one: cannot tell.
            BloodLine::Undetermined
        }
    });
    let mut steps = Vec::with_capacity(gen_up + gen_down);
    for w in up.windows(2) {
        steps.push(RelationshipStep {
            from: w[0],
            to: w[1],
            kind: StepKind::Parent,
        });
    }
    for w in down.windows(2).rev() {
        steps.push(RelationshipStep {
            from: w[1],
            to: w[0],
            kind: StepKind::Child,
        });
    }
    RelationshipPath {
        kind: PathKind::Blood,
        label: blood_label(gen_up, gen_down, blood_line),
        common_ancestors: apexes,
        steps,
        generations: Some((gen_up, gen_down)),
        blood_line,
    }
}

/// "First", "Second", … "Tenth", then "11th", "21st", ….
fn ordinal_word(n: usize) -> String {
    const WORDS: [&str; 10] = [
        "first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth",
        "tenth",
    ];
    match n {
        1..=10 => WORDS[n - 1].into(),
        _ => ordinal_suffix(n),
    }
}

/// "1st", "2nd", "3rd", "4th", "11th", "12th", "13th", "21st", ….
fn ordinal_suffix(n: usize) -> String {
    let suffix = match (n % 10, n % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{n}{suffix}")
}

/// "" for 0, "great-" for 1, "2nd great-" for 2, ….
fn greats(n: usize) -> String {
    match n {
        0 => String::new(),
        1 => "great-".into(),
        _ => format!("{} great-", ordinal_suffix(n)),
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// What B is to A when B is `down` generations below the common ancestor
/// that is `up` generations above A.
pub fn blood_label(up: usize, down: usize, line: Option<BloodLine>) -> String {
    let base = match (up, down) {
        (0, 0) => "same person".to_string(),
        (1, 0) => "parent".into(),
        (n, 0) => format!("{}grandparent", greats(n - 2)),
        (0, 1) => "child".into(),
        (0, n) => format!("{}grandchild", greats(n - 2)),
        (1, 1) => "sibling".into(),
        (n, 1) => {
            if n == 2 {
                "Aunt/Uncle".into()
            } else {
                format!("{}aunt/uncle", greats(n - 2))
            }
        }
        (1, n) => {
            if n == 2 {
                "Niece/Nephew".into()
            } else {
                format!("{}niece/nephew", greats(n - 2))
            }
        }
        (u, d) => {
            let degree = u.min(d) - 1;
            let removed = u.abs_diff(d);
            let removed = match removed {
                0 => String::new(),
                1 => " once removed".into(),
                2 => " twice removed".into(),
                n => format!(" {n} times removed"),
            };
            format!("{} cousin{removed}", ordinal_word(degree))
        }
    };
    match line {
        Some(BloodLine::Half) => format!("Half {}", base.to_lowercase()),
        Some(BloodLine::Full) if (up, down) == (1, 1) => "Full sibling".into(),
        _ => capitalize(&base),
    }
}

/// Label of a non-blood connection path.
fn connection_label(steps: &[RelationshipStep]) -> String {
    use StepKind::{Child, Parent, Partner};
    let kinds: Vec<StepKind> = steps.iter().map(|s| s.kind).collect();
    match kinds.as_slice() {
        [Partner, Parent] => "Parent-in-law".into(),
        [Child, Partner] => "Child-in-law".into(),
        [Partner, Parent, Child] | [Parent, Child, Partner] => "Sibling-in-law".into(),
        [Parent, Partner] => "Step-parent".into(),
        [Partner, Child] => "Step-child".into(),
        [Parent, Partner, Child] => "Step-sibling".into(),
        [Child, Parent] => "Co-parent".into(),
        k if k.contains(&Partner) => {
            format!("Related by partnership ({} links)", k.len())
        }
        k => format!("Connected through family ({} links)", k.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::PersonData;

    fn p(name: &str) -> PersonData {
        PersonData::named(name)
    }

    fn rel(doc: &TreeDocument, a: PersonId, b: PersonId) -> RelationshipSummary {
        find_relationships(doc, a, b).unwrap()
    }

    fn first_label(doc: &TreeDocument, a: PersonId, b: PersonId) -> String {
        rel(doc, a, b).paths[0].label.clone()
    }

    /// Checks that steps form a chain from A to B and each link exists.
    fn assert_valid_chain(doc: &TreeDocument, s: &RelationshipSummary) {
        for path in &s.paths {
            assert_eq!(path.steps.first().unwrap().from, s.a);
            assert_eq!(path.steps.last().unwrap().to, s.b);
            for w in path.steps.windows(2) {
                assert_eq!(w[0].to, w[1].from, "steps chain");
            }
            for st in &path.steps {
                match st.kind {
                    StepKind::Parent => assert!(doc.parents_of(st.from).contains(&st.to)),
                    StepKind::Child => assert!(doc.children_of(st.from).contains(&st.to)),
                    StepKind::Partner => assert!(doc.are_partners(st.from, st.to)),
                }
            }
            for (par, child) in path.parent_child_edges() {
                assert!(doc.parents_of(child).contains(&par), "edge exists");
            }
            for (x, y) in path.partner_edges() {
                assert!(doc.are_partners(x, y));
            }
        }
    }

    /// Grandparents gp1+gp2 → children p1 (with partner s1), p2 (with s2);
    /// p1+s1 → c1 → gc1; p2+s2 → c2 → gc2.
    struct Family {
        doc: TreeDocument,
        gp1: PersonId,
        gp2: PersonId,
        p1: PersonId,
        s1: PersonId,
        p2: PersonId,
        c1: PersonId,
        c2: PersonId,
        gc1: PersonId,
        gc2: PersonId,
    }

    fn family() -> Family {
        let mut d = TreeDocument::new();
        let gp1 = d.add_person(p("GP1")).unwrap();
        let gp2 = d.add_partner(gp1, p("GP2")).unwrap();
        let p1 = d.add_child_with(gp1, Some(gp2), p("P1")).unwrap();
        let p2 = d.add_child_with(gp1, Some(gp2), p("P2")).unwrap();
        let s1 = d.add_partner(p1, p("S1")).unwrap();
        let s2 = d.add_partner(p2, p("S2")).unwrap();
        let c1 = d.add_child_with(p1, Some(s1), p("C1")).unwrap();
        let c2 = d.add_child_with(p2, Some(s2), p("C2")).unwrap();
        let gc1 = d.add_child(c1, p("GC1")).unwrap();
        let gc2 = d.add_child(c2, p("GC2")).unwrap();
        Family {
            doc: d,
            gp1,
            gp2,
            p1,
            s1,
            p2,
            c1,
            c2,
            gc1,
            gc2,
        }
    }

    #[test]
    fn rejects_unknown_and_identical_people() {
        let f = family();
        assert_eq!(
            find_relationships(&f.doc, f.p1, PersonId(999)),
            Err(TreeError::UnknownPerson(PersonId(999)))
        );
        assert_eq!(
            find_relationships(&f.doc, PersonId(998), f.p1),
            Err(TreeError::UnknownPerson(PersonId(998)))
        );
        assert_eq!(
            find_relationships(&f.doc, f.p1, f.p1),
            Err(TreeError::SelfLink)
        );
    }

    #[test]
    fn direct_line_labels() {
        let f = family();
        assert_eq!(first_label(&f.doc, f.c1, f.p1), "Parent");
        assert_eq!(first_label(&f.doc, f.p1, f.c1), "Child");
        assert_eq!(first_label(&f.doc, f.c1, f.gp1), "Grandparent");
        assert_eq!(first_label(&f.doc, f.gp1, f.c1), "Grandchild");
        assert_eq!(first_label(&f.doc, f.gc1, f.gp2), "Great-grandparent");
        assert_eq!(first_label(&f.doc, f.gp2, f.gc1), "Great-grandchild");

        let s = rel(&f.doc, f.gc1, f.gp1);
        assert_eq!(s.paths.len(), 1);
        let path = &s.paths[0];
        assert_eq!(path.common_ancestors, vec![f.gp1]);
        assert_eq!(path.generations, Some((3, 0)));
        assert_eq!(path.blood_line, None);
        assert_eq!(path.people(), vec![f.gc1, f.c1, f.p1, f.gp1]);
        assert!(path.steps.iter().all(|s| s.kind == StepKind::Parent));
        assert_valid_chain(&f.doc, &s);
    }

    #[test]
    fn full_and_half_siblings() {
        let mut f = family();
        let s = rel(&f.doc, f.p1, f.p2);
        assert_eq!(s.paths.len(), 1, "one line through the couple");
        let path = &s.paths[0];
        assert_eq!(path.label, "Full sibling");
        assert_eq!(path.blood_line, Some(BloodLine::Full));
        assert_eq!(path.common_ancestors, vec![f.gp1, f.gp2]);
        assert_eq!(path.generations, Some((1, 1)));
        // Steps go through the first common ancestor; the edges add the
        // second parent's links.
        assert_eq!(path.people(), vec![f.p1, f.gp1, f.p2, f.gp2]);
        let edges: BTreeSet<_> = path.parent_child_edges().into_iter().collect();
        assert_eq!(
            edges,
            BTreeSet::from([(f.gp1, f.p1), (f.gp1, f.p2), (f.gp2, f.p1), (f.gp2, f.p2)])
        );
        assert_valid_chain(&f.doc, &s);

        // A child of P1 with someone else is C1's half sibling.
        let other = f.doc.add_person(p("Other")).unwrap();
        let half = f.doc.add_child_with(f.p1, Some(other), p("Half")).unwrap();
        let s = rel(&f.doc, f.c1, half);
        assert_eq!(s.paths.len(), 1);
        assert_eq!(s.paths[0].label, "Half sibling");
        assert_eq!(s.paths[0].blood_line, Some(BloodLine::Half));
        assert_eq!(s.paths[0].common_ancestors, vec![f.p1]);

        // GC1 has one recorded parent only; so does a new child of C1.
        let sib = f.doc.add_child(f.c1, p("Sib")).unwrap();
        let s = rel(&f.doc, f.gc1, sib);
        assert_eq!(s.paths[0].label, "Sibling");
        assert_eq!(s.paths[0].blood_line, Some(BloodLine::Undetermined));
    }

    #[test]
    fn aunts_nieces_and_cousins() {
        let f = family();
        assert_eq!(first_label(&f.doc, f.c1, f.p2), "Aunt/Uncle");
        assert_eq!(first_label(&f.doc, f.p2, f.c1), "Niece/Nephew");
        assert_eq!(first_label(&f.doc, f.gc1, f.p2), "Great-aunt/uncle");
        assert_eq!(first_label(&f.doc, f.p2, f.gc1), "Great-niece/nephew");
        assert_eq!(first_label(&f.doc, f.c1, f.c2), "First cousin");
        assert_eq!(
            first_label(&f.doc, f.gc1, f.c2),
            "First cousin once removed"
        );
        assert_eq!(
            first_label(&f.doc, f.c2, f.gc1),
            "First cousin once removed"
        );
        assert_eq!(first_label(&f.doc, f.gc1, f.gc2), "Second cousin");

        let s = rel(&f.doc, f.gc1, f.gc2);
        let path = &s.paths[0];
        assert_eq!(path.generations, Some((3, 3)));
        assert_eq!(path.common_ancestors, vec![f.gp1, f.gp2]);
        assert_eq!(path.blood_line, Some(BloodLine::Full));
        assert_eq!(path.steps.len(), 6);
        assert_valid_chain(&f.doc, &s);
        assert!(!s.partners);
        assert!(!s.truncated);
        assert_eq!(s.headline(), "Second cousin");
    }

    #[test]
    fn label_table() {
        let full = Some(BloodLine::Full);
        let half = Some(BloodLine::Half);
        assert_eq!(blood_label(4, 0, None), "2nd great-grandparent");
        assert_eq!(blood_label(5, 0, None), "3rd great-grandparent");
        assert_eq!(blood_label(0, 4, None), "2nd great-grandchild");
        assert_eq!(blood_label(4, 1, full), "2nd great-aunt/uncle");
        assert_eq!(blood_label(1, 5, full), "3rd great-niece/nephew");
        assert_eq!(blood_label(3, 3, full), "Second cousin");
        assert_eq!(blood_label(4, 6, full), "Third cousin twice removed");
        assert_eq!(blood_label(5, 2, full), "First cousin 3 times removed");
        assert_eq!(blood_label(12, 12, full), "11th cousin");
        assert_eq!(blood_label(22, 22, full), "21st cousin");
        assert_eq!(blood_label(2, 2, half), "Half first cousin");
        assert_eq!(blood_label(2, 1, half), "Half aunt/uncle");
        assert_eq!(blood_label(1, 1, half), "Half sibling");
        assert_eq!(blood_label(1, 1, Some(BloodLine::Undetermined)), "Sibling");
        assert_eq!(ordinal_suffix(13), "13th");
        assert_eq!(ordinal_suffix(102), "102nd");
    }

    #[test]
    fn partners_and_in_laws() {
        let f = family();
        let s = rel(&f.doc, f.p1, f.s1);
        assert!(s.partners);
        assert_eq!(s.paths.len(), 1);
        assert_eq!(s.paths[0].kind, PathKind::Partner);
        assert_eq!(s.paths[0].label, "Partner");
        assert_eq!(
            s.paths[0].partner_edges(),
            vec![(f.p1.min(f.s1), f.p1.max(f.s1))]
        );
        assert_valid_chain(&f.doc, &s);

        assert_eq!(first_label(&f.doc, f.s1, f.gp1), "Parent-in-law");
        assert_eq!(first_label(&f.doc, f.gp1, f.s1), "Child-in-law");
        assert_eq!(first_label(&f.doc, f.s1, f.p2), "Sibling-in-law");
        assert_eq!(first_label(&f.doc, f.p2, f.s1), "Sibling-in-law");
        let s = rel(&f.doc, f.s1, f.gc2);
        assert_eq!(s.paths.len(), 1);
        assert_eq!(s.paths[0].kind, PathKind::Connection);
        assert!(s.paths[0].label.starts_with("Related by partnership"));
        assert!(s.is_related());
        assert!(!s.is_blood_related());
        assert_valid_chain(&f.doc, &s);
    }

    #[test]
    fn step_relatives_and_co_parents() {
        let mut d = TreeDocument::new();
        let mom = d.add_person(p("Mom")).unwrap();
        let kid = d.add_child(mom, p("Kid")).unwrap();
        let step = d.add_partner(mom, p("Step")).unwrap();
        let steps_kid = d.add_child_with(step, None, p("StepKid")).unwrap();
        assert_eq!(first_label(&d, kid, step), "Step-parent");
        assert_eq!(first_label(&d, step, kid), "Step-child");
        assert_eq!(first_label(&d, kid, steps_kid), "Step-sibling");

        let mut d = TreeDocument::new();
        let x = d.add_person(p("X")).unwrap();
        let y = d.add_person(p("Y")).unwrap();
        d.add_child_with(x, Some(y), p("Kid")).unwrap();
        let s = rel(&d, x, y);
        assert!(!s.partners);
        assert_eq!(s.paths[0].label, "Co-parent");
        assert_valid_chain(&d, &s);
    }

    #[test]
    fn unrelated_people_report_nothing() {
        let mut d = TreeDocument::new();
        let x = d.add_person(p("X")).unwrap();
        let y = d.add_person(p("Y")).unwrap();
        d.add_child(x, p("Kid")).unwrap();
        let s = rel(&d, x, y);
        assert!(!s.is_related());
        assert!(s.paths.is_empty());
        assert_eq!(s.headline(), "No recorded relationship");
        assert!(s.labels().is_empty());
    }

    #[test]
    fn cousins_who_marry_have_both_relationships() {
        let mut f = family();
        f.doc.link_partners(f.c1, f.c2).unwrap();
        let s = rel(&f.doc, f.c1, f.c2);
        assert!(s.partners);
        assert_eq!(s.paths[0].kind, PathKind::Partner);
        assert_eq!(s.paths[1].label, "First cousin");
        assert_eq!(s.headline(), "Partner; First cousin");
        assert!(s.is_blood_related());

        // Their child descends from GP1+GP2 along two lines.
        let kid = f.doc.add_child_with(f.c1, Some(f.c2), p("Kid")).unwrap();
        let s = rel(&f.doc, kid, f.gp1);
        assert_eq!(s.paths.len(), 2, "pedigree collapse: two routes");
        for path in &s.paths {
            assert_eq!(path.label, "Great-grandparent");
            assert_eq!(path.common_ancestors, vec![f.gp1]);
        }
        assert_ne!(s.paths[0].steps, s.paths[1].steps);
        assert_valid_chain(&f.doc, &s);

        // Kid is P1's grandchild, and P1's niece/nephew's child too.
        let s = rel(&f.doc, f.p1, kid);
        assert_eq!(s.labels(), vec!["Grandchild", "Great-niece/nephew"]);
        assert_eq!(s.paths[0].steps.len(), 2, "shortest first");
        assert_valid_chain(&f.doc, &s);
    }

    #[test]
    fn double_first_cousins_have_two_lines() {
        // Two brothers marry two sisters.
        let mut d = TreeDocument::new();
        let a1 = d.add_person(p("A1")).unwrap();
        let a2 = d.add_partner(a1, p("A2")).unwrap();
        let b1 = d.add_person(p("B1")).unwrap();
        let b2 = d.add_partner(b1, p("B2")).unwrap();
        let bro1 = d.add_child_with(a1, Some(a2), p("Bro1")).unwrap();
        let bro2 = d.add_child_with(a1, Some(a2), p("Bro2")).unwrap();
        let sis1 = d.add_child_with(b1, Some(b2), p("Sis1")).unwrap();
        let sis2 = d.add_child_with(b1, Some(b2), p("Sis2")).unwrap();
        d.link_partners(bro1, sis1).unwrap();
        d.link_partners(bro2, sis2).unwrap();
        let x = d.add_child_with(bro1, Some(sis1), p("X")).unwrap();
        let y = d.add_child_with(bro2, Some(sis2), p("Y")).unwrap();
        let s = rel(&d, x, y);
        assert_eq!(s.paths.len(), 2);
        assert!(s.paths.iter().all(|p| p.label == "First cousin"));
        let mut tops: Vec<_> = s.paths.iter().map(|p| p.common_ancestors.clone()).collect();
        tops.sort();
        assert_eq!(tops, vec![vec![a1, a2], vec![b1, b2]]);
        assert_valid_chain(&d, &s);
        assert!(!s.truncated);
    }

    #[test]
    fn paths_are_bounded_under_heavy_pedigree_collapse() {
        // Each generation's couple are both children of the previous one,
        // so the number of routes doubles every generation.
        let mut d = TreeDocument::new();
        let root = d.add_person(p("X0")).unwrap();
        let mut x = root;
        let mut y = d.add_partner(x, p("Y0")).unwrap();
        for i in 1..=24 {
            let nx = d.add_child_with(x, Some(y), p(&format!("X{i}"))).unwrap();
            let ny = d.add_child_with(x, Some(y), p(&format!("Y{i}"))).unwrap();
            d.link_partners(nx, ny).unwrap();
            x = nx;
            y = ny;
        }
        let s = rel(&d, x, root);
        assert!(!s.paths.is_empty());
        assert!(s.paths.len() <= MAX_RELATIONSHIP_PATHS);
        assert!(s.truncated);
        assert!(s.paths.iter().all(|p| p.kind == PathKind::Blood));
        assert_valid_chain(&d, &s);
        // X and Y of the last generation are full siblings (and partners).
        let s = rel(&d, x, y);
        assert_eq!(s.paths[0].kind, PathKind::Partner);
        assert_eq!(s.paths[1].label, "Full sibling");
        assert!(s.paths.len() <= MAX_RELATIONSHIP_PATHS + 1);
        let lens: Vec<_> = s.paths[1..].iter().map(|p| p.steps.len()).collect();
        assert!(lens.windows(2).all(|w| w[0] <= w[1]), "shortest first");
    }

    #[test]
    fn partial_parents_leave_siblings_undetermined() {
        let mut d = TreeDocument::new();
        let mom = d.add_person(p("Mom")).unwrap();
        let dad = d.add_person(p("Dad")).unwrap();
        let other = d.add_person(p("Other")).unwrap();
        let both = d.add_child_with(mom, Some(dad), p("Both")).unwrap();
        let only_mom = d.add_child_with(mom, None, p("OnlyMom")).unwrap();
        let mom_other = d.add_child_with(mom, Some(other), p("MomOther")).unwrap();
        // OnlyMom's unrecorded parent may be Dad: full or half is unknown,
        // whichever side has the second parent recorded.
        for (x, y) in [(both, only_mom), (only_mom, both), (only_mom, mom_other)] {
            let s = rel(&d, x, y);
            assert_eq!(s.paths[0].label, "Sibling", "{x}/{y}");
            assert_eq!(s.paths[0].blood_line, Some(BloodLine::Undetermined));
        }
        // Both second parents recorded and different: half.
        let s = rel(&d, both, mom_other);
        assert_eq!(s.paths[0].label, "Half sibling");
        assert_eq!(s.paths[0].blood_line, Some(BloodLine::Half));
        assert_eq!(s.paths[0].common_ancestors, vec![mom]);
    }

    #[test]
    fn partial_parents_leave_cousins_undetermined() {
        let mut d = TreeDocument::new();
        let gp = d.add_person(p("GP")).unwrap();
        let gp2 = d.add_person(p("GP2")).unwrap();
        let gp3 = d.add_person(p("GP3")).unwrap();
        let full = d.add_child_with(gp, Some(gp2), p("Full")).unwrap();
        let partial = d.add_child_with(gp, None, p("Partial")).unwrap();
        let half = d.add_child_with(gp, Some(gp3), p("Half")).unwrap();
        let x = d.add_child_with(full, None, p("X")).unwrap();
        let y = d.add_child_with(partial, None, p("Y")).unwrap();
        let z = d.add_child_with(half, None, p("Z")).unwrap();
        for (a, b) in [(x, y), (y, x), (y, z)] {
            let s = rel(&d, a, b);
            assert_eq!(s.paths[0].label, "First cousin", "{a}/{b}");
            assert_eq!(s.paths[0].blood_line, Some(BloodLine::Undetermined));
        }
        let s = rel(&d, x, z);
        assert_eq!(s.paths[0].label, "Half first cousin");
        assert_eq!(s.paths[0].blood_line, Some(BloodLine::Half));
        // Aunt/uncle lines use the same rule.
        assert_eq!(first_label(&d, x, partial), "Aunt/Uncle");
        assert_eq!(first_label(&d, x, half), "Half aunt/uncle");
    }

    /// A couple per generation, both children of the previous couple: the
    /// number of upward routes doubles each generation.
    fn ladder(generations: usize) -> (TreeDocument, PersonId, PersonId, PersonId) {
        let mut d = TreeDocument::new();
        let root = d.add_person(p("X0")).unwrap();
        let (mut x, mut y) = (root, d.add_partner(root, p("Y0")).unwrap());
        for i in 1..=generations {
            let nx = d.add_child_with(x, Some(y), p(&format!("X{i}"))).unwrap();
            let ny = d.add_child_with(x, Some(y), p(&format!("Y{i}"))).unwrap();
            d.link_partners(nx, ny).unwrap();
            (x, y) = (nx, ny);
        }
        (d, root, x, y)
    }

    #[test]
    fn upward_routes_share_prefixes_within_the_node_bound() {
        let (d, root, x, _) = ladder(40);
        let g = Graph::new(&d);
        let useful: BTreeSet<PersonId> = d.person_ids().collect();
        let targets = BTreeSet::from([root]);
        let r = g.up_routes(x, &targets, &useful);
        assert!(r.truncated, "2^40 routes cannot all be kept");
        assert_eq!(r.nodes.len(), MAX_UP_NODES, "bounded, one id per node");
        // Each node is one shared step; any kept route reads back as a
        // valid chain of parents from the start.
        let last = r.nodes.len() - 1;
        let path = r.path(last);
        assert_eq!(path[0], x);
        assert_eq!(path.len(), r.nodes[last].depth + 1);
        for w in path.windows(2) {
            assert!(d.parents_of(w[0]).contains(&w[1]));
        }
    }

    #[test]
    fn deep_and_collapsed_pedigrees_stay_bounded() {
        let started = std::time::Instant::now();
        // Exponential pedigree collapse, 60 generations deep.
        let (d, root, x, y) = ladder(60);
        let s = rel(&d, x, root);
        assert!(s.truncated);
        assert!(!s.paths.is_empty() && s.paths.len() <= MAX_RELATIONSHIP_PATHS);
        assert_eq!(s.paths[0].label, "58th great-grandparent");
        assert_valid_chain(&d, &s);
        let s = rel(&d, x, y);
        assert_eq!(s.paths[1].label, "Full sibling");
        assert_valid_chain(&d, &s);

        // Two lines 3,000 generations deep from one couple.
        let mut d = TreeDocument::new();
        let top = d.add_person(p("Top")).unwrap();
        let top2 = d.add_partner(top, p("Top2")).unwrap();
        let mut ends = Vec::new();
        for side in 0..2 {
            let mut cur = d
                .add_child_with(top, Some(top2), p(&format!("S{side}")))
                .unwrap();
            for i in 0..3_000 {
                cur = d
                    .add_child_with(cur, None, p(&format!("S{side}-{i}")))
                    .unwrap();
            }
            ends.push(cur);
        }
        let s = rel(&d, ends[0], ends[1]);
        assert_eq!(s.paths.len(), 1);
        assert_eq!(s.paths[0].label, "3000th cousin");
        assert_eq!(s.paths[0].common_ancestors, vec![top, top2]);
        assert_eq!(s.paths[0].steps.len(), 2 * 3_001);
        assert!(!s.truncated);
        assert_valid_chain(&d, &s);
        let s = rel(&d, ends[0], top);
        assert_eq!(s.paths[0].generations, Some((3_001, 0)));

        assert!(
            started.elapsed() < std::time::Duration::from_secs(20),
            "took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn results_are_deterministic_and_symmetric_in_shape() {
        let f = family();
        let one = rel(&f.doc, f.gc1, f.c2);
        let two = rel(&f.doc, f.gc1, f.c2);
        assert_eq!(one, two);
        let back = rel(&f.doc, f.c2, f.gc1);
        assert_eq!(back.paths[0].generations, Some((2, 3)));
        assert_eq!(one.paths[0].generations, Some((3, 2)));
        assert_eq!(
            back.paths[0].common_ancestors,
            one.paths[0].common_ancestors
        );
    }
}
