//! Deterministic synthetic family trees for performance baselines and
//! large-tree tests.
//!
//! [`generate`] builds a multi-generational tree of exactly the requested
//! size from a seed: founding couples, partners who marry in, children with
//! plausible birth and death dates and places, occasional remarriages and
//! occasional cousin marriages (pedigree collapse). The same `(people,
//! seed)` always yields the same document, and every link is created
//! through the normal [`TreeDocument`] API, so all document invariants
//! hold (no cycles, at most two parents, partners are never ancestor and
//! descendant).
//!
//! Dates are chosen so that a generated tree is mostly clean under
//! [`crate::validation`]: parents are 18–45 at a child's birth and nobody
//! dies before their last child is born.

use crate::model::{PersonData, PersonId, Sex, TreeDocument};

/// Settings of [`generate_with`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyntheticConfig {
    /// Exact number of people in the generated document.
    pub people: usize,
    /// Seed of the deterministic random sequence.
    pub seed: u64,
    /// Birth year of the founders.
    pub founder_year: i32,
    /// Children are not born after this year, and people born within the
    /// last 90 years before it may still be living (no death date).
    pub present_year: i32,
    /// Percentage (0–100) of married children who marry a cousin from the
    /// same generation instead of someone from outside the tree, when one
    /// is available.
    pub cousin_marriage_percent: u32,
}

impl SyntheticConfig {
    pub fn new(people: usize, seed: u64) -> Self {
        SyntheticConfig {
            people,
            seed,
            founder_year: 1500,
            present_year: 2025,
            cousin_marriage_percent: 3,
        }
    }
}

/// A deterministic synthetic tree of exactly `people` people.
pub fn generate(people: usize, seed: u64) -> TreeDocument {
    generate_with(&SyntheticConfig::new(people, seed))
}

/// SplitMix64: tiny, fast and fully deterministic across platforms.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `0..n` (`n > 0`).
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    /// Uniform in `lo..=hi`.
    fn range(&mut self, lo: i32, hi: i32) -> i32 {
        lo + self.below((hi - lo + 1) as u64) as i32
    }

    fn percent(&mut self, p: u32) -> bool {
        self.below(100) < u64::from(p)
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len() as u64) as usize]
    }
}

const MALE: &[&str] = &[
    "John",
    "William",
    "Thomas",
    "James",
    "Henry",
    "Robert",
    "Richard",
    "Edward",
    "George",
    "Charles",
    "Francis",
    "Samuel",
    "Joseph",
    "Peter",
    "Walter",
    "Hugh",
    "Arthur",
    "Edmund",
    "Matthew",
    "Nicholas",
    "Ralph",
    "Roger",
    "Stephen",
    "Lewis",
    "Owen",
    "Alexander",
    "David",
    "Daniel",
    "Benjamin",
    "Frederick",
];

const FEMALE: &[&str] = &[
    "Mary",
    "Elizabeth",
    "Anne",
    "Margaret",
    "Jane",
    "Catherine",
    "Alice",
    "Joan",
    "Agnes",
    "Sarah",
    "Isabel",
    "Eleanor",
    "Martha",
    "Hannah",
    "Susanna",
    "Frances",
    "Dorothy",
    "Ellen",
    "Grace",
    "Emma",
    "Rose",
    "Lucy",
    "Charlotte",
    "Harriet",
    "Clara",
    "Edith",
    "Florence",
    "Matilda",
    "Beatrice",
    "Judith",
];

const SURNAMES: &[&str] = &[
    "Smith",
    "Taylor",
    "Brown",
    "Wilson",
    "Johnson",
    "Walker",
    "Wright",
    "Robinson",
    "Thompson",
    "White",
    "Hughes",
    "Edwards",
    "Green",
    "Hall",
    "Wood",
    "Harris",
    "Lewis",
    "Martin",
    "Jackson",
    "Clarke",
    "Clark",
    "Turner",
    "Hill",
    "Scott",
    "Cooper",
    "Morris",
    "Ward",
    "Moore",
    "King",
    "Watson",
    "Baker",
    "Harrison",
    "Morgan",
    "Patel",
    "Young",
    "Allen",
    "Mitchell",
    "James",
    "Anderson",
    "Phillips",
    "Lee",
    "Bell",
    "Parker",
    "Davis",
    "Fletcher",
    "Ashworth",
    "Holloway",
    "Pemberton",
    "Radcliffe",
    "Whitmore",
];

const PLACES: &[&str] = &[
    "London, England",
    "York, Yorkshire, England",
    "Leeds, Yorkshire, England",
    "Bristol, Gloucestershire, England",
    "Norwich, Norfolk, England",
    "Exeter, Devon, England",
    "Chester, Cheshire, England",
    "Manchester, Lancashire, England",
    "Liverpool, Lancashire, England",
    "Edinburgh, Scotland",
    "Glasgow, Scotland",
    "Cardiff, Wales",
    "Dublin, Ireland",
    "Cork, Ireland",
    "Boston, Massachusetts, USA",
    "Philadelphia, Pennsylvania, USA",
    "New York, New York, USA",
    "Toronto, Ontario, Canada",
    "Sydney, New South Wales, Australia",
    "Paris, France",
];

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// A person's generated facts that later steps depend on.
#[derive(Debug, Clone, Copy)]
struct Info {
    id: PersonId,
    birth: i32,
    /// Death year, if any.
    death: Option<i32>,
    sex: Sex,
    surname: usize,
}

struct Generator {
    rng: Rng,
    cfg: SyntheticConfig,
    doc: TreeDocument,
}

impl Generator {
    fn full(&self) -> bool {
        self.doc.len() >= self.cfg.people
    }

    /// Writes a year as a genealogy date: mostly full dates, sometimes
    /// `Abt`, sometimes year only.
    fn date(&mut self, year: i32) -> String {
        match self.rng.below(10) {
            0 => format!("Abt {year}"),
            1 | 2 => year.to_string(),
            _ => {
                let m = self.rng.below(12) as usize;
                let d = self.rng.range(1, 28);
                format!("{d} {} {year}", MONTHS[m])
            }
        }
    }

    fn death_year(&mut self, birth: i32, not_before: i32) -> Option<i32> {
        let present = self.cfg.present_year;
        let age = match self.rng.below(10) {
            0 => self.rng.range(1, 15),
            1..=3 => self.rng.range(40, 60),
            _ => self.rng.range(60, 95),
        };
        let year = (birth + age).max(not_before);
        // Some of the recent dead are simply unrecorded; the living have
        // no death date.
        (year <= present && !(birth > present - 100 && self.rng.percent(30))).then_some(year)
    }

    fn person(&mut self, sex: Sex, surname: usize, birth: i32, not_before: i32) -> Info {
        let given = match sex {
            Sex::Female => self.rng.pick(FEMALE),
            _ => self.rng.pick(MALE),
        };
        let middle = self.rng.percent(25).then(|| match sex {
            Sex::Female => self.rng.pick(FEMALE),
            _ => self.rng.pick(MALE),
        });
        let name = match middle {
            Some(m) if m != given => format!("{given} {m} {}", SURNAMES[surname]),
            _ => format!("{given} {}", SURNAMES[surname]),
        };
        let death = self.death_year(birth, not_before);
        let mut data = PersonData::named(name);
        data.sex = sex;
        if !self.rng.percent(4) {
            data.birth = self.date(birth);
            data.birth_place = self.rng.pick(PLACES).to_owned();
        }
        if let Some(d) = death {
            data.death = self.date(d);
            if self.rng.percent(80) {
                data.death_place = self.rng.pick(PLACES).to_owned();
            }
        }
        if self.rng.percent(5) {
            data.notes = format!("Synthetic record; census entry {}", self.rng.below(100_000));
        }
        let id = self.doc.add_person(data).expect("id space");
        Info {
            id,
            birth,
            death,
            sex,
            surname,
        }
    }

    fn random_sex(&mut self) -> Sex {
        if self.rng.percent(50) {
            Sex::Male
        } else {
            Sex::Female
        }
    }

    fn opposite(sex: Sex) -> Sex {
        if sex == Sex::Female {
            Sex::Male
        } else {
            Sex::Female
        }
    }

    fn marriage(&mut self, a: PersonId, b: PersonId, year: i32) {
        if self.rng.percent(60) {
            let date = self.date(year);
            let place = if self.rng.percent(70) {
                self.rng.pick(PLACES).to_owned()
            } else {
                String::new()
            };
            self.doc
                .set_marriage(a, b, crate::model::MarriageData { date, place })
                .expect("partners exist");
        }
    }

    /// A married-in partner of `p`, born a few years either side.
    fn married_in(&mut self, p: Info) -> Info {
        let birth = p.birth + self.rng.range(-6, 6);
        let surname = self.rng.below(SURNAMES.len() as u64) as usize;
        let spouse = self.person(Self::opposite(p.sex), surname, birth, birth + 18);
        self.doc
            .link_partners(p.id, spouse.id)
            .expect("a new person is nobody's relative");
        spouse
    }

    /// Children of a couple; returns them in birth order.
    fn children(&mut self, a: Info, b: Info, out: &mut Vec<Info>) {
        let (father, mother) = if a.sex == Sex::Female { (b, a) } else { (a, b) };
        let first = a.birth.max(b.birth) + self.rng.range(18, 26);
        let last_possible = (mother.birth + 45)
            .min(father.birth + 60)
            .min(a.death.unwrap_or(i32::MAX))
            .min(b.death.unwrap_or(i32::MAX))
            .min(self.cfg.present_year);
        let count = match self.rng.below(20) {
            0..=1 => 0,
            2..=4 => 1,
            5..=9 => 2,
            10..=14 => 3,
            15..=17 => 4,
            18 => 5,
            _ => 7,
        };
        let mut year = first;
        for _ in 0..count {
            if self.full() || year > last_possible {
                break;
            }
            let sex = self.random_sex();
            let child = self.person(sex, father.surname, year, year);
            self.doc
                .link_parent(father.id, child.id)
                .expect("new child of father");
            self.doc
                .link_parent(mother.id, child.id)
                .expect("new child of mother");
            out.push(child);
            year += self.rng.range(1, 4);
        }
    }

    fn run(mut self) -> TreeDocument {
        let target = self.cfg.people;
        let founders = (target / 400).clamp(1, 12);
        let mut generation: Vec<Info> = Vec::new();
        // Founding couples.
        for _ in 0..founders {
            if self.full() {
                break;
            }
            let surname = self.rng.below(SURNAMES.len() as u64) as usize;
            let birth = self.cfg.founder_year + self.rng.range(-10, 10);
            let f = self.person(Sex::Male, surname, birth, birth + 30);
            generation.push(f);
        }
        let mut stall = 0;
        while !self.full() {
            // Pair everyone in this generation: cousins occasionally,
            // otherwise someone from outside the tree; then add children.
            let mut next: Vec<Info> = Vec::new();
            let mut married = vec![false; generation.len()];
            for i in 0..generation.len() {
                if self.full() {
                    break;
                }
                let p = generation[i];
                // Founders always marry, so the tree can grow.
                let marries = stall > 0 || next.len() < 2 || self.rng.percent(75);
                if married[i] || !marries {
                    continue;
                }
                let mut spouse = None;
                if self.rng.percent(self.cfg.cousin_marriage_percent) {
                    let parents = self.doc.parents_of(p.id);
                    if let Some(j) = (i + 1..generation.len()).find(|&j| {
                        let q = generation[j];
                        !married[j]
                            && q.sex != p.sex
                            && !self
                                .doc
                                .parents_of(q.id)
                                .iter()
                                .any(|x| parents.contains(x))
                            && self.doc.can_link_partners(p.id, q.id).is_ok()
                    }) {
                        let q = generation[j];
                        self.doc.link_partners(p.id, q.id).expect("checked");
                        married[j] = true;
                        spouse = Some(q);
                    }
                }
                let spouse = match spouse {
                    Some(s) => s,
                    None if self.full() => break,
                    None => self.married_in(p),
                };
                married[i] = true;
                let wed = p.birth.max(spouse.birth) + self.rng.range(18, 25);
                self.marriage(p.id, spouse.id, wed);
                self.children(p, spouse, &mut next);
                // Occasional second marriage, with more children.
                if self.rng.percent(6) && !self.full() {
                    let second = self.married_in(p);
                    self.marriage(p.id, second.id, wed + 12);
                    self.children(p, second, &mut next);
                }
            }
            if next.is_empty() && !self.full() {
                // The line died out or ran past the present: start a new
                // family branch so the requested size is always reached.
                stall += 1;
                let surname = self.rng.below(SURNAMES.len() as u64) as usize;
                let birth = self.cfg.founder_year + self.rng.range(0, 200);
                next.push(self.person(Sex::Male, surname, birth, birth + 30));
            } else {
                stall = 0;
            }
            generation = next;
        }
        self.doc
    }
}

/// A deterministic synthetic tree built from `config`.
pub fn generate_with(config: &SyntheticConfig) -> TreeDocument {
    let mut cfg = *config;
    cfg.cousin_marriage_percent = cfg.cousin_marriage_percent.min(100);
    Generator {
        rng: Rng(cfg.seed ^ 0x4C49_4E45_4147_4521),
        cfg,
        doc: TreeDocument::new(),
    }
    .run()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::MAX_PARENTS;

    #[test]
    fn exact_size_and_deterministic() {
        for n in [0, 1, 2, 7, 150, 1000] {
            let a = generate(n, 42);
            assert_eq!(a.len(), n);
            assert_eq!(a, generate(n, 42), "same seed, same tree");
        }
        assert_ne!(generate(500, 1), generate(500, 2));
    }

    #[test]
    fn is_multi_generational_with_partners_and_collapse() {
        let doc = generate(2000, 7);
        assert!(doc.partner_links().count() > 400);
        assert!(doc.parent_child_links().count() > 1500);
        let gens = crate::layout::compute_generations(&doc);
        assert!(gens.values().copied().max().unwrap_or(0) >= 8);
        for id in doc.person_ids() {
            assert!(doc.parents_of(id).len() <= MAX_PARENTS);
        }
        // Pedigree collapse: some partners share an ancestor.
        let collapse = doc.partner_links().any(|(a, b)| {
            let aa = doc.ancestors(a);
            !aa.is_empty() && doc.ancestors(b).iter().any(|x| aa.contains(x))
        });
        assert!(collapse, "expected at least one cousin marriage");
    }

    #[test]
    fn round_trips_through_the_file_format() {
        let doc = generate(800, 3);
        let back = crate::file::from_json(&crate::file::to_json(&doc)).expect("valid");
        assert_eq!(back, doc);
    }
}
