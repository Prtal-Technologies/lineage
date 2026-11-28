//! Deterministic generational layout of a [`TreeDocument`].
//!
//! The algorithm:
//! 1. **Generations** – longest-path layering on the parent→child DAG, with
//!    partners pulled onto the same row and parentless ancestors pulled down
//!    to sit directly above their children.
//! 2. **Components** – each connected family is laid out as an independent
//!    block; blocks are placed left-to-right ordered by smallest person id.
//! 3. **Units** – within a row, partners form a unit that is kept adjacent.
//! 4. **Placement** – rows are processed top-down; units are ordered by the
//!    barycenter of their parents and placed as close to it as possible
//!    without ever overlapping the previous unit.
//!
//! 5. **Junctions** – children sharing the same parents (and row) hang off
//!    one connector whose horizontal bus gets its own lane in the gap above
//!    the row, so connectors whose spans overlap never share a bus line.
//!
//! All iteration uses ordered collections and ties are broken by id, so the
//! same document always yields exactly the same layout. Rows never overlap
//! vertically and nodes in a row are separated by at least a gap, so no two
//! node rectangles ever overlap.

use std::collections::{BTreeMap, BTreeSet};

use crate::model::{PersonId, TreeDocument};

/// Axis-aligned rectangle in layout (world) coordinates; y grows downward.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn center(&self) -> (f32, f32) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
    /// True if the interiors overlap (touching edges do not count).
    pub fn intersects(&self, o: &Rect) -> bool {
        self.x < o.right() && o.x < self.right() && self.y < o.bottom() && o.y < self.bottom()
    }
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.right() && py >= self.y && py <= self.bottom()
    }
    pub fn union(&self, o: &Rect) -> Rect {
        let x = self.x.min(o.x);
        let y = self.y.min(o.y);
        Rect::new(
            x,
            y,
            self.right().max(o.right()) - x,
            self.bottom().max(o.bottom()) - y,
        )
    }
}

/// Tunable spacing for the layout.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayoutConfig {
    pub node_width: f32,
    pub node_height: f32,
    /// Horizontal gap between partners in a unit.
    pub partner_gap: f32,
    /// Horizontal gap between neighbouring units in a row.
    pub sibling_gap: f32,
    /// Horizontal gap between disconnected families.
    pub component_gap: f32,
    /// Vertical gap between generations.
    pub generation_gap: f32,
}

impl Default for LayoutConfig {
    fn default() -> Self {
        Self {
            node_width: 180.0,
            node_height: 72.0,
            partner_gap: 30.0,
            sibling_gap: 40.0,
            component_gap: 100.0,
            generation_gap: 90.0,
        }
    }
}

/// Position of one person.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NodeLayout {
    pub rect: Rect,
    pub generation: u32,
}

/// One parent→children connector: lines drop from the parents to a
/// horizontal bus at `bus_y`, from which a line falls to each child.
#[derive(Debug, Clone, PartialEq)]
pub struct Junction {
    /// The children's shared parent set, ascending by id.
    pub parents: Vec<PersonId>,
    /// Children fed by this connector, ascending by id.
    pub children: Vec<PersonId>,
    /// World points where the connector leaves the parents: the midpoint
    /// between a partnered couple on one row, else each parent's bottom.
    pub drops: Vec<(f32, f32)>,
    /// World y of the horizontal bus; strictly inside the gap above the
    /// children's row and distinct from every overlapping junction there.
    pub bus_y: f32,
}

impl Junction {
    /// Horizontal extent of the bus (drops and child centres).
    pub fn span(&self, layout: &TreeLayout) -> (f32, f32) {
        let xs = self.drops.iter().map(|d| d.0).chain(
            self.children
                .iter()
                .filter_map(|c| layout.rect(*c).map(|r| r.center().0)),
        );
        xs.fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), x| {
            (lo.min(x), hi.max(x))
        })
    }
}

/// Result of a layout pass.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TreeLayout {
    pub nodes: BTreeMap<PersonId, NodeLayout>,
    /// Bounding box of all nodes (zero rect if empty).
    pub bounds: Rect,
    /// Parent→children connectors, ordered by (parents, child row).
    pub junctions: Vec<Junction>,
}

impl TreeLayout {
    pub fn rect(&self, id: PersonId) -> Option<Rect> {
        self.nodes.get(&id).map(|n| n.rect)
    }

    /// Topmost-then-lowest-id node containing the point, if any.
    pub fn hit_test(&self, x: f32, y: f32) -> Option<PersonId> {
        self.nodes
            .iter()
            .find(|(_, n)| n.rect.contains(x, y))
            .map(|(id, _)| *id)
    }
}

/// Computes [`TreeLayout`]s.
#[derive(Debug, Clone, Copy, Default)]
pub struct TreeLayoutEngine {
    pub config: LayoutConfig,
}

impl TreeLayoutEngine {
    pub fn new(config: LayoutConfig) -> Self {
        Self { config }
    }

    pub fn layout(&self, doc: &TreeDocument) -> TreeLayout {
        if doc.is_empty() {
            return TreeLayout::default();
        }
        let gens = compute_generations(doc);
        let components = connected_components(doc);

        let mut nodes = BTreeMap::new();
        let mut cursor_x = 0.0f32;
        for comp in &components {
            let block = self.layout_component(doc, comp, &gens);
            // Shift block so its left edge sits at cursor_x.
            let min_x = block
                .values()
                .map(|n| n.rect.x)
                .fold(f32::INFINITY, f32::min);
            let max_x = block
                .values()
                .map(|n| n.rect.right())
                .fold(f32::NEG_INFINITY, f32::max);
            let dx = cursor_x - min_x;
            for (id, mut n) in block {
                n.rect.x += dx;
                nodes.insert(id, n);
            }
            cursor_x += (max_x - min_x) + self.config.component_gap;
        }

        let bounds = nodes
            .values()
            .map(|n| n.rect)
            .reduce(|a, b| a.union(&b))
            .unwrap_or_default();
        let mut layout = TreeLayout {
            nodes,
            bounds,
            junctions: Vec::new(),
        };
        layout.junctions = self.junctions(doc, &layout);
        layout
    }

    /// Groups children by (parent set, row) and gives each group's bus a
    /// lane. Within a row, lanes are assigned greedily left to right so
    /// that junctions whose spans overlap (or nearly touch) or that share a
    /// parent (one person's children with different partners) get
    /// different lanes; lanes are spread evenly over the gap above the row.
    fn junctions(&self, doc: &TreeDocument, layout: &TreeLayout) -> Vec<Junction> {
        let c = &self.config;
        let mut groups: BTreeMap<(Vec<PersonId>, u32), Vec<PersonId>> = BTreeMap::new();
        for child in doc.person_ids() {
            let parents = doc.parents_of(child);
            if parents.is_empty() {
                continue;
            }
            let gen = layout.nodes[&child].generation;
            groups.entry((parents, gen)).or_default().push(child);
        }

        let mut out = Vec::new();
        let mut rows: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
        for ((parents, gen), children) in groups {
            let rects: Vec<Rect> = parents.iter().filter_map(|p| layout.rect(*p)).collect();
            let drops = match (parents.as_slice(), rects.as_slice()) {
                ([a, b], [ra, rb]) if doc.are_partners(*a, *b) && ra.y == rb.y => {
                    vec![((ra.center().0 + rb.center().0) / 2.0, ra.center().1)]
                }
                _ => rects.iter().map(|r| (r.center().0, r.bottom())).collect(),
            };
            rows.entry(gen).or_default().push(out.len());
            out.push(Junction {
                parents,
                children,
                drops,
                bus_y: 0.0,
            });
        }

        let margin = c.sibling_gap / 2.0;
        for indices in rows.values() {
            let top = layout.nodes[&out[indices[0]].children[0]].rect.y;
            let mut order: Vec<(f32, f32, usize)> = indices
                .iter()
                .map(|&i| {
                    let (lo, hi) = out[i].span(layout);
                    (lo, hi, i)
                })
                .collect();
            order.sort_by(|a, b| {
                a.0.total_cmp(&b.0)
                    .then(a.1.total_cmp(&b.1))
                    .then(out[a.2].parents.cmp(&out[b.2].parents))
            });
            // Lane members as (lo, hi, junction index).
            let mut lanes: Vec<Vec<(f32, f32, usize)>> = Vec::new();
            let mut lane_of = Vec::with_capacity(order.len());
            for &(lo, hi, i) in &order {
                let conflicts = |&(l, h, k): &(f32, f32, usize)| {
                    (lo < h + margin && l < hi + margin)
                        || out[i].parents.iter().any(|p| out[k].parents.contains(p))
                };
                let free = lanes.iter().position(|lane| !lane.iter().any(conflicts));
                let lane = match free {
                    Some(k) => k,
                    None => {
                        lanes.push(Vec::new());
                        lanes.len() - 1
                    }
                };
                lanes[lane].push((lo, hi, i));
                lane_of.push((i, lane));
            }
            let n = lanes.len() as f32;
            for (i, lane) in lane_of {
                out[i].bus_y = top - c.generation_gap * (lane as f32 + 1.0) / (n + 1.0);
            }
        }
        out
    }

    fn layout_component(
        &self,
        doc: &TreeDocument,
        comp: &BTreeSet<PersonId>,
        gens: &BTreeMap<PersonId, u32>,
    ) -> BTreeMap<PersonId, NodeLayout> {
        let c = &self.config;
        let row_h = c.node_height + c.generation_gap;

        let mut rows: BTreeMap<u32, Vec<PersonId>> = BTreeMap::new();
        for &id in comp {
            rows.entry(gens[&id]).or_default().push(id);
        }

        let mut placed: BTreeMap<PersonId, NodeLayout> = BTreeMap::new();
        for (&gen, members) in &rows {
            let y = gen as f32 * row_h;
            let bary = |id: PersonId, placed: &BTreeMap<PersonId, NodeLayout>| -> Option<f32> {
                let xs: Vec<f32> = doc
                    .parents_of(id)
                    .into_iter()
                    .filter_map(|p| placed.get(&p).map(|n| n.rect.center().0))
                    .collect();
                if xs.is_empty() {
                    None
                } else {
                    Some(xs.iter().sum::<f32>() / xs.len() as f32)
                }
            };

            // Build partner units within this row.
            let in_row: BTreeSet<PersonId> = members.iter().copied().collect();
            let mut seen = BTreeSet::new();
            let mut units: Vec<Vec<PersonId>> = Vec::new();
            for &start in members {
                if !seen.insert(start) {
                    continue;
                }
                let mut unit = vec![start];
                let mut i = 0;
                while i < unit.len() {
                    for q in doc.partners_of(unit[i]) {
                        if in_row.contains(&q) && seen.insert(q) {
                            unit.push(q);
                        }
                    }
                    i += 1;
                }
                units.push(order_unit(doc, unit, |id| bary(id, &placed)));
            }

            // Order units by parent barycenter (unparented last), then min id.
            let mut keyed: Vec<(f32, PersonId, Vec<PersonId>)> = units
                .into_iter()
                .map(|u| {
                    let bs: Vec<f32> = u.iter().filter_map(|&id| bary(id, &placed)).collect();
                    let key = if bs.is_empty() {
                        f32::INFINITY
                    } else {
                        bs.iter().sum::<f32>() / bs.len() as f32
                    };
                    let min_id = *u.iter().min().expect("unit is non-empty");
                    (key, min_id, u)
                })
                .collect();
            keyed.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));

            // Units sharing a barycenter (typically siblings) are placed as one
            // group centred under their parents.
            let unit_width = |u: &[PersonId]| {
                let k = u.len() as f32;
                k * c.node_width + (k - 1.0) * c.partner_gap
            };
            let mut groups: Vec<(f32, Vec<Vec<PersonId>>)> = Vec::new();
            for (key, _, unit) in keyed {
                match groups.last_mut() {
                    Some((k, g)) if key.is_finite() && *k == key => g.push(unit),
                    _ => groups.push((key, vec![unit])),
                }
            }

            let mut cursor = f32::NEG_INFINITY;
            for (key, group) in groups {
                let width: f32 = group.iter().map(|u| unit_width(u)).sum::<f32>()
                    + (group.len() as f32 - 1.0) * c.sibling_gap;
                let desired = if key.is_finite() {
                    key - width / 2.0
                } else {
                    cursor
                };
                let mut left = if cursor.is_finite() {
                    desired.max(cursor)
                } else if desired.is_finite() {
                    desired
                } else {
                    0.0
                };
                for unit in group {
                    for (i, id) in unit.iter().enumerate() {
                        let x = left + i as f32 * (c.node_width + c.partner_gap);
                        placed.insert(
                            *id,
                            NodeLayout {
                                rect: Rect::new(x, y, c.node_width, c.node_height),
                                generation: gen,
                            },
                        );
                    }
                    left += unit_width(&unit) + c.sibling_gap;
                }
                cursor = left;
            }
        }
        placed
    }
}

/// Orders the members of a partner unit. Pairs are ordered by their parents'
/// positions so each partner leans toward their own family; larger units put
/// the most-partnered person in the middle with partners alternating sides.
fn order_unit(
    doc: &TreeDocument,
    mut unit: Vec<PersonId>,
    bary: impl Fn(PersonId) -> Option<f32>,
) -> Vec<PersonId> {
    if unit.len() <= 2 {
        unit.sort_by(|&a, &b| {
            let ka = bary(a).unwrap_or(f32::INFINITY);
            let kb = bary(b).unwrap_or(f32::INFINITY);
            ka.total_cmp(&kb).then(a.cmp(&b))
        });
        return unit;
    }
    unit.sort();
    let hub = *unit
        .iter()
        .max_by(|&&a, &&b| {
            doc.partners_of(a)
                .len()
                .cmp(&doc.partners_of(b).len())
                .then(b.cmp(&a)) // prefer lower id on ties
        })
        .expect("non-empty");
    let mut left = Vec::new();
    let mut right = Vec::new();
    for (i, id) in unit.iter().copied().filter(|&id| id != hub).enumerate() {
        if i % 2 == 0 {
            left.push(id);
        } else {
            right.push(id);
        }
    }
    left.reverse();
    left.push(hub);
    left.extend(right);
    left
}

/// Assigns each person a generation (row). Children are always strictly
/// below all of their parents; partners share a row whenever the
/// constraints allow it.
pub fn compute_generations(doc: &TreeDocument) -> BTreeMap<PersonId, u32> {
    let mut gen: BTreeMap<PersonId, i64> = doc.person_ids().map(|id| (id, 0)).collect();
    let links: Vec<_> = doc.parent_child_links().collect();
    let partners: Vec<_> = doc.partner_links().collect();
    let has_parents: BTreeSet<PersonId> = links.iter().map(|&(_, c)| c).collect();

    // Values only ever increase and are bounded, so this terminates; the cap
    // guards against pathological partner constraints that cannot all hold.
    let cap = 4 * (doc.len() + 2);
    for _ in 0..cap {
        let mut changed = false;
        for &(p, c) in &links {
            let want = gen[&p] + 1;
            if gen[&c] < want {
                gen.insert(c, want);
                changed = true;
            }
        }
        for &(a, b) in &partners {
            let m = gen[&a].max(gen[&b]);
            for x in [a, b] {
                if gen[&x] < m {
                    gen.insert(x, m);
                    changed = true;
                }
            }
        }
        // Pull parentless ancestors down to sit just above their children.
        for id in doc.person_ids() {
            if has_parents.contains(&id) {
                continue;
            }
            if let Some(min_child) = doc.children_of(id).iter().map(|c| gen[c]).min() {
                if gen[&id] < min_child - 1 {
                    gen.insert(id, min_child - 1);
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    // If the cap was hit, partner equalisation may have left a parent on or
    // below a child's row. Re-establish the hard constraint (children strictly
    // below parents) on the DAG alone; this always reaches a fixpoint.
    loop {
        let mut changed = false;
        for &(p, c) in &links {
            let want = gen[&p] + 1;
            if gen[&c] < want {
                gen.insert(c, want);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    // Compact to dense ranks: removes empty rows, keeps relative order.
    let levels: BTreeSet<i64> = gen.values().copied().collect();
    let rank: BTreeMap<i64, u32> = levels.into_iter().zip(0u32..).collect();
    gen.into_iter().map(|(id, g)| (id, rank[&g])).collect()
}

/// Connected families (via any relationship), ordered by smallest id.
pub fn connected_components(doc: &TreeDocument) -> Vec<BTreeSet<PersonId>> {
    let mut adj: BTreeMap<PersonId, Vec<PersonId>> =
        doc.person_ids().map(|id| (id, Vec::new())).collect();
    for (a, b) in doc.parent_child_links().chain(doc.partner_links()) {
        adj.get_mut(&a).expect("valid link").push(b);
        adj.get_mut(&b).expect("valid link").push(a);
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for id in doc.person_ids() {
        if seen.contains(&id) {
            continue;
        }
        let mut comp = BTreeSet::new();
        let mut stack = vec![id];
        while let Some(cur) = stack.pop() {
            if !seen.insert(cur) {
                continue;
            }
            comp.insert(cur);
            stack.extend(adj[&cur].iter().copied().filter(|n| !seen.contains(n)));
        }
        out.push(comp);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::PersonData;

    fn p(n: &str) -> PersonData {
        PersonData::named(n)
    }

    #[test]
    fn default_cards_fit_full_birth_and_death_dates() {
        use crate::card::{date_lines, text_room, CardText, DATE_SIZE, NAME_SIZE};
        use crate::render_export::GlyphMeasure;
        let c = LayoutConfig::default();
        let mut m = GlyphMeasure::default();
        let mut measure = |t: &str, size: f32| m.width(t, size);
        // The longest month name, on both lines, fits without truncation,
        // even with a qualifier, measured with the export fonts.
        let lines = date_lines(
            "September 28, 1901",
            "September 28, 2020",
            c.node_width,
            &mut measure,
        );
        assert_eq!(lines, ["b. September 28, 1901", "d. September 28, 2020"]);
        let longest = measure("d. abt. September 28, 2020", DATE_SIZE);
        assert!(longest <= text_room(c.node_width), "{longest}");
        // Name plus two date lines fit the card height with padding.
        let mut d = TreeDocument::new();
        let id = d
            .add_person(PersonData {
                name: "Eleanor".into(),
                birth: "February 15, 1944".into(),
                death: "April 26, 2020".into(),
                ..PersonData::default()
            })
            .unwrap();
        let layout = TreeLayoutEngine::default().layout(&d);
        let r = layout.rect(id).unwrap();
        let text = CardText::new(d.person(id).unwrap(), r.w, &mut measure);
        assert_eq!(text.dates, ["b. February 15, 1944", "d. April 26, 2020"]);
        let top = text.name_offset() - NAME_SIZE / 2.0;
        let bottom = text.date_offsets()[1] + DATE_SIZE / 2.0;
        assert!(r.h / 2.0 + top >= 10.0 && r.h / 2.0 - bottom >= 10.0);
    }

    fn assert_no_overlap(layout: &TreeLayout) {
        let v: Vec<_> = layout.nodes.iter().collect();
        for i in 0..v.len() {
            for j in i + 1..v.len() {
                assert!(
                    !v[i].1.rect.intersects(&v[j].1.rect),
                    "{} {:?} overlaps {} {:?}",
                    v[i].0,
                    v[i].1.rect,
                    v[j].0,
                    v[j].1.rect
                );
            }
        }
    }

    fn assert_children_below_parents(doc: &TreeDocument, layout: &TreeLayout) {
        for (parent, child) in doc.parent_child_links() {
            let pg = layout.nodes[&parent].generation;
            let cg = layout.nodes[&child].generation;
            assert!(
                cg > pg,
                "child {child} (gen {cg}) not below parent {parent} (gen {pg})"
            );
            assert!(layout.nodes[&child].rect.y > layout.nodes[&parent].rect.bottom());
        }
    }

    /// Small deterministic PRNG so the tests need no extra dependencies.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            self.0 >> 33
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    fn random_tree(seed: u64, ops: usize) -> TreeDocument {
        let mut rng = Lcg(seed);
        let mut d = TreeDocument::new();
        d.add_person(p("root")).unwrap();
        for i in 0..ops {
            let ids: Vec<_> = d.person_ids().collect();
            let target = ids[rng.below(ids.len() as u64) as usize];
            let name = p(&format!("P{i}"));
            let _ = match rng.below(6) {
                0 => d.add_parent(target, name).map(|_| ()),
                1 => d.add_partner(target, name).map(|_| ()),
                2 | 3 => d.add_child(target, name).map(|_| ()),
                4 => {
                    d.add_person(name).unwrap();
                    Ok(())
                }
                _ => {
                    let other = ids[rng.below(ids.len() as u64) as usize];
                    if rng.below(2) == 0 {
                        d.link_parent(target, other)
                    } else {
                        d.link_partners(target, other)
                    }
                }
            };
            if rng.below(15) == 0 && d.len() > 1 {
                let victim = ids[rng.below(ids.len() as u64) as usize];
                let _ = d.delete_person(victim);
            }
        }
        d
    }

    #[test]
    fn empty_document_has_empty_layout() {
        let l = TreeLayoutEngine::default().layout(&TreeDocument::new());
        assert!(l.nodes.is_empty());
        assert_eq!(l.bounds, Rect::default());
    }

    #[test]
    fn single_person_at_origin() {
        let mut d = TreeDocument::new();
        let a = d.add_person(p("A")).unwrap();
        let l = TreeLayoutEngine::default().layout(&d);
        let r = l.rect(a).unwrap();
        assert_eq!((r.x, r.y), (0.0, 0.0));
        assert_eq!(l.bounds, r);
    }

    #[test]
    fn nuclear_family_layout() {
        let mut d = TreeDocument::new();
        let mom = d.add_person(p("Mom")).unwrap();
        let dad = d.add_partner(mom, p("Dad")).unwrap();
        let k1 = d.add_child(mom, p("K1")).unwrap();
        let k2 = d.add_child(mom, p("K2")).unwrap();
        let l = TreeLayoutEngine::default().layout(&d);
        assert_eq!(l.nodes[&mom].generation, 0);
        assert_eq!(l.nodes[&dad].generation, 0);
        assert_eq!(l.nodes[&k1].generation, 1);
        assert_eq!(l.nodes[&k2].generation, 1);
        // partners adjacent, same row
        let (rm, rd) = (l.rect(mom).unwrap(), l.rect(dad).unwrap());
        assert_eq!(rm.y, rd.y);
        assert!((rd.x - rm.right() - LayoutConfig::default().partner_gap).abs() < 1e-3);
        // children are centred under the couple
        let couple_mid = (rm.center().0 + rd.center().0) / 2.0;
        let kids_mid = (l.rect(k1).unwrap().center().0 + l.rect(k2).unwrap().center().0) / 2.0;
        assert!(
            (couple_mid - kids_mid).abs() < 1.0,
            "{couple_mid} vs {kids_mid}"
        );
        assert_no_overlap(&l);
        assert_children_below_parents(&d, &l);
    }

    #[test]
    fn married_in_spouse_and_their_parents_align() {
        let mut d = TreeDocument::new();
        let g = d.add_person(p("G")).unwrap();
        let child = d.add_child(g, p("Child")).unwrap();
        let grandkid = d.add_child(child, p("Grandkid")).unwrap();
        let spouse = d.add_partner(grandkid, p("Spouse")).unwrap();
        let in_law = d.add_parent(spouse, p("InLaw")).unwrap();
        let gens = compute_generations(&d);
        assert_eq!(gens[&g], 0);
        assert_eq!(gens[&grandkid], 2);
        assert_eq!(gens[&spouse], 2, "spouse shares partner's generation");
        assert_eq!(gens[&in_law], 1, "in-law pulled down to just above child");
        let l = TreeLayoutEngine::default().layout(&d);
        assert_no_overlap(&l);
        assert_children_below_parents(&d, &l);
    }

    #[test]
    fn disconnected_families_are_side_by_side() {
        let mut d = TreeDocument::new();
        let a = d.add_person(p("A")).unwrap();
        d.add_child(a, p("A1")).unwrap();
        let b = d.add_person(p("B")).unwrap();
        d.add_child(b, p("B1")).unwrap();
        let comps = connected_components(&d);
        assert_eq!(comps.len(), 2);
        let l = TreeLayoutEngine::default().layout(&d);
        let max_a = comps[0]
            .iter()
            .map(|id| l.rect(*id).unwrap().right())
            .fold(f32::MIN, f32::max);
        let min_b = comps[1]
            .iter()
            .map(|id| l.rect(*id).unwrap().x)
            .fold(f32::MAX, f32::min);
        assert!(min_b >= max_a + LayoutConfig::default().component_gap - 1e-3);
    }

    #[test]
    fn multiple_partners_unit_keeps_hub_in_middle() {
        let mut d = TreeDocument::new();
        let hub = d.add_person(p("Hub")).unwrap();
        let x = d.add_partner(hub, p("X")).unwrap();
        let y = d.add_partner(hub, p("Y")).unwrap();
        let l = TreeLayoutEngine::default().layout(&d);
        let xs = [
            l.rect(x).unwrap().x,
            l.rect(hub).unwrap().x,
            l.rect(y).unwrap().x,
        ];
        assert!(xs[0] < xs[1] && xs[1] < xs[2], "{xs:?}");
        assert_no_overlap(&l);
    }

    /// Every child hangs off exactly one junction, every bus sits strictly
    /// inside the gap above its row, and overlapping buses in one row never
    /// share a lane.
    fn assert_junctions_valid(doc: &TreeDocument, l: &TreeLayout) {
        let gap = LayoutConfig::default().generation_gap;
        let mut fed = BTreeSet::new();
        for j in &l.junctions {
            for &c in &j.children {
                assert!(fed.insert(c), "{c} in two junctions");
                assert_eq!(doc.parents_of(c), j.parents);
                let top = l.rect(c).unwrap().y;
                assert!(j.bus_y < top && j.bus_y > top - gap, "{j:?}");
            }
        }
        let with_parents = doc
            .person_ids()
            .filter(|c| !doc.parents_of(*c).is_empty())
            .count();
        assert_eq!(fed.len(), with_parents);
        for (i, a) in l.junctions.iter().enumerate() {
            for b in &l.junctions[i + 1..] {
                let (ga, gb) = (
                    l.nodes[&a.children[0]].generation,
                    l.nodes[&b.children[0]].generation,
                );
                let ((alo, ahi), (blo, bhi)) = (a.span(l), b.span(l));
                let share = a.parents.iter().any(|p| b.parents.contains(p));
                if ga == gb && (share || (alo <= bhi && blo <= ahi)) {
                    assert_ne!(a.bus_y, b.bus_y, "{a:?} vs {b:?}");
                }
            }
        }
    }

    #[test]
    fn multi_partner_children_get_distinct_bus_lanes() {
        let mut d = TreeDocument::new();
        let hub = d.add_person(p("Hub")).unwrap();
        let x = d.add_partner(hub, p("X")).unwrap();
        let y = d.add_partner(hub, p("Y")).unwrap();
        for (co, n) in [(x, "XK"), (y, "YK")] {
            for i in 0..2 {
                d.add_child_with(hub, Some(co), p(&format!("{n}{i}")))
                    .unwrap();
            }
        }
        let solo = d.add_child_with(hub, None, p("Solo")).unwrap();
        let l = TreeLayoutEngine::default().layout(&d);
        assert_eq!(l.junctions.len(), 3);
        let lanes: BTreeSet<u32> = l.junctions.iter().map(|j| j.bus_y.to_bits()).collect();
        assert_eq!(lanes.len(), 3, "{:?}", l.junctions);
        // Couples drop from their midpoint; a single parent from below.
        let solo_j = l.junctions.iter().find(|j| j.children == [solo]).unwrap();
        let hr = l.rect(hub).unwrap();
        assert_eq!(solo_j.drops, vec![(hr.center().0, hr.bottom())]);
        let xr = l.rect(x).unwrap();
        let xj = l.junctions.iter().find(|j| j.parents.contains(&x)).unwrap();
        assert_eq!(
            xj.drops,
            vec![((xr.center().0 + hr.center().0) / 2.0, hr.center().1)]
        );
        assert_junctions_valid(&d, &l);
    }

    #[test]
    fn disjoint_sibling_groups_share_a_lane() {
        let mut d = TreeDocument::new();
        let a = d.add_person(p("A")).unwrap();
        d.add_child(a, p("A1")).unwrap();
        let far = d.add_person(p("Far")).unwrap();
        let b = d.add_partner(far, p("B")).unwrap();
        // Link the two families so they are one component but far apart.
        let g = d.add_person(p("G")).unwrap();
        d.link_parent(g, a).unwrap();
        d.link_parent(g, far).unwrap();
        let b1 = d.add_child(b, p("B1")).unwrap();
        let l = TreeLayoutEngine::default().layout(&d);
        assert_junctions_valid(&d, &l);
        let a1 = l.junctions.iter().find(|j| j.parents == [a]).unwrap();
        let bj = l.junctions.iter().find(|j| j.children == [b1]).unwrap();
        let ((_, ahi), (blo, _)) = (a1.span(&l), bj.span(&l));
        assert!(ahi + 20.0 < blo, "spans are apart");
        assert_eq!(a1.bus_y, bj.bus_y, "unrelated, apart: one lane");
    }

    #[test]
    fn bounds_cover_all_nodes() {
        let d = random_tree(7, 60);
        let l = TreeLayoutEngine::default().layout(&d);
        for n in l.nodes.values() {
            assert_eq!(l.bounds.union(&n.rect), l.bounds);
        }
    }

    #[test]
    fn hit_test_finds_node() {
        let mut d = TreeDocument::new();
        let a = d.add_person(p("A")).unwrap();
        let b = d.add_partner(a, p("B")).unwrap();
        let l = TreeLayoutEngine::default().layout(&d);
        let (cx, cy) = l.rect(b).unwrap().center();
        assert_eq!(l.hit_test(cx, cy), Some(b));
        assert_eq!(l.hit_test(-1000.0, -1000.0), None);
    }

    #[test]
    fn randomized_trees_are_valid_and_deterministic() {
        for seed in 0..60 {
            let d = random_tree(seed, 80);
            let engine = TreeLayoutEngine::default();
            let l1 = engine.layout(&d);
            let l2 = engine.layout(&d.clone());
            assert_eq!(l1, l2, "seed {seed}: layout not deterministic");
            assert_eq!(l1.nodes.len(), d.len());
            assert_no_overlap(&l1);
            assert_children_below_parents(&d, &l1);
            assert_junctions_valid(&d, &l1);
        }
    }

    #[test]
    fn layout_survives_file_round_trip_identically() {
        let d = random_tree(99, 50);
        let back = crate::file::from_json(&crate::file::to_json(&d)).unwrap();
        let e = TreeLayoutEngine::default();
        assert_eq!(e.layout(&d), e.layout(&back));
    }
}
