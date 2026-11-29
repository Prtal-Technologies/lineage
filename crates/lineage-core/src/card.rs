//! Text shown on a person card, shared by the live canvas and the image
//! exports so both draw exactly the same lines in the same places.
//!
//! A card shows the person's name, an optional "title · house" line and
//! up to two date lines. Rulers get a crown badge in the top-right corner
//! (the name line keeps clear of it) and people with a house get an
//! accent bar along the card's left edge, coloured by
//! [`crate::model::house_color_index`]; see [`crown_parts`] and
//! [`HOUSE_BAR_WIDTH`]. When the
//! whole life span (`birth – death`) fits on one line it stays on one;
//! otherwise it is split into `b. <birth>` and `d. <death>` so full dates
//! such as "February 15, 1944" and "September 28, 2020" are never cut.
//!
//! Fitting uses the real width of the shaped text, supplied by each
//! renderer as a [`Measure`] function: the canvas measures with egui's
//! fonts, the exports with the export fonts' glyph advances.

use crate::model::Person;

/// Font size of the name line, in world units at zoom 1.
pub const NAME_SIZE: f32 = 14.0;
/// Font size of the date lines, in world units at zoom 1.
pub const DATE_SIZE: f32 = 11.0;
/// Horizontal space kept free on each side of the card's text.
pub const TEXT_PADDING: f32 = 12.0;
/// Font size of the title / house line, in world units at zoom 1.
pub const SUBTITLE_SIZE: f32 = 9.5;
/// Width of the house accent bar along a card's left edge.
pub const HOUSE_BAR_WIDTH: f32 = 5.0;
/// Size (width) of the ruler crown badge.
pub const CROWN_SIZE: f32 = 12.0;
/// Distance of the crown's centre from the card's top-right corner.
pub const CROWN_INSET: (f32, f32) = (13.0, 11.0);
/// Extra room the name line keeps free on each side on a ruler's card
/// so it never runs under the crown (kept symmetric so the name stays
/// centred).
pub const RULER_NAME_INSET: f32 = 8.0;
/// Radius of the Home Person star drawn in a card's top-left corner.
pub const HOME_STAR_RADIUS: f32 = 6.0;
/// Centre of the Home Person star from the card's top-left corner.
pub const HOME_STAR_CENTRE: (f32, f32) = (7.0, 7.0);
/// Extra room the name line keeps free on each side of the Home Person's
/// card. The star sits in the top-left corner, so the name keeps clear of
/// its right tip even when it runs the full width of the card.
pub const HOME_NAME_INSET: f32 = 4.0;
/// House accent colours (`0xRRGGBB`) for light backgrounds, indexed by
/// [`crate::model::house_color_index`]. Used by the image exports and the
/// light canvas theme; each keeps at least 3:1 contrast against a white
/// card.
pub const HOUSE_ACCENTS_LIGHT: [u32; crate::model::HOUSE_PALETTE_LEN] = [
    0xB03A2E, 0x1F618D, 0x1E8449, 0x7D3C98, 0x9C640C, 0x117A65, 0xA04000, 0x5D6D7E,
];
/// Ruler crown colour (`0xRRGGBB`) for light backgrounds.
pub const CROWN_LIGHT: u32 = 0x9A6B00;
/// Separator between title and house on the subtitle line.
pub const SUBTITLE_SEPARATOR: &str = " · ";
/// Vertical distance between the centres of two stacked date lines.
const DATE_LINE_STEP: f32 = 16.5;
/// Appended to text shortened to fit.
const ELLIPSIS: char = '…';

/// Width in world units of `text` drawn at font size `size` (world units).
pub type Measure<'a> = dyn FnMut(&str, f32) -> f32 + 'a;

/// Optional card decorations, switched by feature modules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CardFeatures {
    /// Dynasty visuals: the "title · house" line, the house accent bar
    /// and the ruler crown (with the name kept clear of it). Off, a card
    /// shows only the name and dates; the stored fields are untouched.
    pub dynasty: bool,
    /// The card is the Home Person's, so the star is drawn in its corner
    /// and the name keeps clear of it. Set per card on the canvas; the
    /// exports draw no star and leave it off.
    pub home: bool,
}

impl CardFeatures {
    /// Every decoration on (the Home Person star is per card, see `home`).
    pub const ALL: CardFeatures = CardFeatures {
        dynasty: true,
        home: false,
    };
    /// Only name and dates.
    pub const PLAIN: CardFeatures = CardFeatures {
        dynasty: false,
        home: false,
    };

    /// The decorations the enabled `modules` provide.
    pub fn from_modules(modules: &crate::modules::ModuleSet) -> Self {
        CardFeatures {
            dynasty: modules.has(crate::modules::dynasty::CARD_VISUALS),
            home: false,
        }
    }
}

impl Default for CardFeatures {
    fn default() -> Self {
        Self::ALL
    }
}

/// The lines drawn on one card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardText {
    /// The (possibly truncated) display name.
    pub name: String,
    /// Zero, one or two date lines, top to bottom.
    pub dates: Vec<String>,
    /// The (possibly truncated) "title · house" line, if either is set.
    pub subtitle: Option<String>,
}

impl CardText {
    /// Builds the card text for `person` on a card `card_w` units wide,
    /// measuring text with `measure`, with every decoration on.
    pub fn new(person: &Person, card_w: f32, measure: &mut Measure<'_>) -> Self {
        Self::with_features(person, card_w, measure, CardFeatures::ALL)
    }

    /// Like [`CardText::new`], showing only the decorations in `features`.
    pub fn with_features(
        person: &Person,
        card_w: f32,
        measure: &mut Measure<'_>,
        features: CardFeatures,
    ) -> Self {
        let room = text_room(card_w);
        // Both decorations inset the name symmetrically, by the larger of
        // the two, so the name stays centred.
        let mut inset = 0.0_f32;
        if features.dynasty && person.data.is_ruler {
            inset = inset.max(RULER_NAME_INSET);
        }
        if features.home {
            inset = inset.max(HOME_NAME_INSET);
        }
        let name_room = (room - 2.0 * inset).max(0.0);
        let name = fit(person.display_name(), NAME_SIZE, name_room, measure);
        let dates = date_lines(&person.data.birth, &person.data.death, card_w, measure);
        let subtitle = subtitle_line(person)
            .filter(|_| features.dynasty)
            .map(|s| fit(&s, SUBTITLE_SIZE, room, measure));
        Self {
            name,
            dates,
            subtitle,
        }
    }

    /// Vertical offset of the name line's centre from the card centre.
    pub fn name_offset(&self) -> f32 {
        match (self.subtitle.is_some(), self.dates.len()) {
            (false, 0) => 0.0,
            (false, 1) => -9.0,
            (false, _) => -16.0,
            (true, 0) => -7.0,
            (true, 1) => -15.0,
            (true, _) => -19.0,
        }
    }

    /// Vertical offset of the subtitle line's centre from the card
    /// centre (meaningful only when [`CardText::subtitle`] is set).
    pub fn subtitle_offset(&self) -> f32 {
        match self.dates.len() {
            0 => 9.0,
            1 => 0.5,
            _ => -5.5,
        }
    }

    /// Vertical offsets of each date line's centre from the card centre.
    pub fn date_offsets(&self) -> Vec<f32> {
        let sub = self.subtitle.is_some();
        match self.dates.len() {
            0 => Vec::new(),
            1 if sub => vec![15.0],
            1 => vec![11.0],
            n if sub => (0..n).map(|i| 7.5 + i as f32 * 13.0).collect(),
            n => (0..n).map(|i| 3.0 + i as f32 * DATE_LINE_STEP).collect(),
        }
    }
}

/// The untruncated "title · house" line of `person`, or `None` when both
/// are blank.
pub fn subtitle_line(person: &Person) -> Option<String> {
    match (person.title(), person.house()) {
        (None, None) => None,
        (Some(t), None) => Some(t.split_whitespace().collect::<Vec<_>>().join(" ")),
        (None, Some(h)) => Some(h.split_whitespace().collect::<Vec<_>>().join(" ")),
        (Some(t), Some(h)) => Some(format!(
            "{}{SUBTITLE_SEPARATOR}{}",
            t.split_whitespace().collect::<Vec<_>>().join(" "),
            h.split_whitespace().collect::<Vec<_>>().join(" ")
        )),
    }
}

/// The ruler crown as convex polygons (a band and three spikes), in
/// world units, for a card whose top-right corner is `(right, top)`.
/// Renderers fill every part in one colour; splitting it keeps each part
/// convex so the canvas can fill them directly.
pub fn crown_parts(right: f32, top: f32) -> Vec<Vec<(f32, f32)>> {
    let (cx, cy) = (right - CROWN_INSET.0, top + CROWN_INSET.1);
    let s = CROWN_SIZE;
    let unit: [&[(f32, f32)]; 4] = [
        &[(-0.5, 0.12), (0.5, 0.12), (0.5, 0.42), (-0.5, 0.42)],
        &[(-0.5, 0.12), (-0.5, -0.38), (-0.14, 0.12)],
        &[(-0.24, 0.12), (0.0, -0.45), (0.24, 0.12)],
        &[(0.14, 0.12), (0.5, -0.38), (0.5, 0.12)],
    ];
    unit.iter()
        .map(|part| {
            part.iter()
                .map(|&(x, y)| (cx + x * s, cy + y * s))
                .collect()
        })
        .collect()
}

/// Width available to one text line on a card `card_w` units wide,
/// leaving [`TEXT_PADDING`] free on both sides.
pub fn text_room(card_w: f32) -> f32 {
    (card_w - 2.0 * TEXT_PADDING).max(0.0)
}

/// Date lines for the given birth and death strings: one `birth – death`
/// line when it fits the card, else `b. birth` and `d. death` on their
/// own lines. Only text too long even for its own line is shortened.
pub fn date_lines(birth: &str, death: &str, card_w: f32, measure: &mut Measure<'_>) -> Vec<String> {
    let (b, d) = (birth.trim(), death.trim());
    let room = text_room(card_w);
    let lines = match (b.is_empty(), d.is_empty()) {
        (true, true) => return Vec::new(),
        (false, true) => vec![format!("b. {b}")],
        (true, false) => vec![format!("d. {d}")],
        (false, false) => {
            let one = format!("{b} – {d}");
            if measure(&one, DATE_SIZE) <= room {
                vec![one]
            } else {
                vec![format!("b. {b}"), format!("d. {d}")]
            }
        }
    };
    lines
        .iter()
        .map(|l| fit(l, DATE_SIZE, room, measure))
        .collect()
}

/// `s` if it is at most `room` wide at font `size`, else its longest
/// prefix that fits followed by `…` (just `…` if nothing else fits).
pub fn fit(s: &str, size: f32, room: f32, measure: &mut Measure<'_>) -> String {
    if measure(s, size) <= room {
        return s.to_owned();
    }
    let ends: Vec<usize> = s.char_indices().map(|(i, _)| i).collect();
    let shortened = |k: usize| {
        let mut t = s[..ends[k]].trim_end().to_owned();
        t.push(ELLIPSIS);
        t
    };
    // Largest k (chars kept) whose shortened form fits; widths grow
    // with k, so binary search. k = 0 is the bare ellipsis.
    let (mut lo, mut hi) = (0, ends.len());
    while hi - lo > 1 {
        let mid = (lo + hi) / 2;
        if measure(&shortened(mid), size) <= room {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    shortened(lo)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::LayoutConfig;

    const W: f32 = 180.0;

    /// Fake proportional font: 'W' and CJK are wide, digits/letters
    /// about half an em.
    fn fake(s: &str, size: f32) -> f32 {
        s.chars()
            .map(|c| match c {
                'W' | 'M' => 0.95,
                c if c as u32 >= 0x2E80 => 1.0,
                _ => 0.5,
            })
            .sum::<f32>()
            * size
    }

    fn lines(b: &str, d: &str) -> Vec<String> {
        date_lines(b, d, W, &mut fake)
    }

    #[test]
    fn short_life_span_stays_on_one_line() {
        assert_eq!(lines("1944", "2020"), vec!["1944 – 2020"]);
        assert_eq!(lines(" 1805 ", ""), vec!["b. 1805"]);
        assert_eq!(lines("", "1890"), vec!["d. 1890"]);
        assert!(lines(" ", "").is_empty());
    }

    #[test]
    fn full_dates_split_onto_two_untruncated_lines() {
        let l = lines("February 15, 1944", "April 26, 2020");
        assert_eq!(l, vec!["b. February 15, 1944", "d. April 26, 2020"]);
        let l = lines("September 28, 1901", "September 28, 2020");
        assert_eq!(l, vec!["b. September 28, 1901", "d. September 28, 2020"]);
    }

    #[test]
    fn overlong_text_is_cut_to_the_measured_room() {
        let room = text_room(W);
        for s in [
            "W".repeat(23),
            "W".repeat(40),
            "山".repeat(30),
            "x".repeat(200),
        ] {
            for size in [NAME_SIZE, DATE_SIZE] {
                let t = fit(&s, size, room, &mut fake);
                assert!(t.ends_with(ELLIPSIS), "{t}");
                assert!(fake(&t, size) <= room, "{t} too wide");
                // One more character would not have fitted.
                let kept = t.chars().count() - 1;
                let longer: String = s.chars().take(kept + 1).chain([ELLIPSIS]).collect();
                assert!(fake(&longer, size) > room, "{t} cut too early");
            }
        }
        assert_eq!(fit("abc", NAME_SIZE, 1.0, &mut fake), "…");
        assert_eq!(fit("ab cd", 1.0, 2.0, &mut fake), "ab…");
    }

    #[test]
    fn wide_dates_fall_back_to_truncation_per_line() {
        let wide = "W".repeat(30);
        let l = lines(&wide, &wide);
        assert_eq!(l.len(), 2);
        assert!(l.iter().all(|x| fake(x, DATE_SIZE) <= text_room(W)));
        let cjk = lines("一九四四年二月十五日", "二〇二〇年四月二十六日");
        assert_eq!(
            cjk,
            ["b. 一九四四年二月十五日", "d. 二〇二〇年四月二十六日"]
        );
    }

    #[test]
    fn offsets_match_line_count_and_stay_inside_the_card() {
        let h = LayoutConfig::default().node_height;
        for sub in [false, true] {
            for n in 0..=2 {
                let t = CardText {
                    name: "N".into(),
                    dates: vec!["d".into(); n],
                    subtitle: sub.then(|| "s".into()),
                };
                let offs = t.date_offsets();
                assert_eq!(offs.len(), n);
                let top = t.name_offset() - NAME_SIZE / 2.0;
                let mut lines = vec![(t.name_offset(), NAME_SIZE)];
                if sub {
                    lines.push((t.subtitle_offset(), SUBTITLE_SIZE));
                }
                lines.extend(offs.iter().map(|&o| (o, DATE_SIZE)));
                let (lo, ls) = *lines.last().unwrap();
                let bottom = lo + ls / 2.0;
                assert!(top >= -h / 2.0 + 6.0, "{n} lines: top {top}");
                assert!(bottom <= h / 2.0 - 6.0, "{n} lines: bottom {bottom}");
                for w in lines.windows(2) {
                    let (a, asz) = w[0];
                    let (b, bsz) = w[1];
                    assert!(b - bsz / 2.0 >= a + asz / 2.0, "{sub} {n} lines overlap");
                }
            }
        }
    }

    fn royal(title: &str, house: &str, ruler: bool) -> Person {
        Person::new(
            crate::PersonId(1),
            crate::PersonData {
                name: "W".repeat(40),
                title: title.into(),
                house: house.into(),
                is_ruler: ruler,
                ..crate::PersonData::default()
            },
        )
    }

    #[test]
    fn subtitle_joins_title_and_house_and_fits() {
        let p = royal(" King  of\nWessex ", "House of Wessex", false);
        assert_eq!(
            subtitle_line(&p).as_deref(),
            Some("King of Wessex · House of Wessex")
        );
        assert_eq!(
            subtitle_line(&royal("", " Tudor ", false)).as_deref(),
            Some("Tudor")
        );
        assert_eq!(
            subtitle_line(&royal("Duke", "", false)).as_deref(),
            Some("Duke")
        );
        assert_eq!(subtitle_line(&royal(" ", "", false)), None);
        let long = royal(&"M".repeat(80), "House", false);
        let t = CardText::new(&long, W, &mut fake);
        let sub = t.subtitle.unwrap();
        assert!(sub.ends_with(ELLIPSIS));
        assert!(fake(&sub, SUBTITLE_SIZE) <= text_room(W));
    }

    #[test]
    fn ruler_names_keep_clear_of_the_crown() {
        let ruler = CardText::new(&royal("", "", true), W, &mut fake);
        let plain = CardText::new(&royal("", "", false), W, &mut fake);
        let room = text_room(W) - 2.0 * RULER_NAME_INSET;
        assert!(fake(&ruler.name, NAME_SIZE) <= room);
        assert!(ruler.name.chars().count() < plain.name.chars().count());
        // The name's right end stays left of the crown's left edge.
        let half = fake(&ruler.name, NAME_SIZE) / 2.0;
        let crown_left = W - CROWN_INSET.0 - CROWN_SIZE / 2.0;
        assert!(W / 2.0 + half <= crown_left, "{half}");
    }

    #[test]
    fn home_names_keep_clear_of_the_star() {
        let long = crate::model::Person::new(
            crate::model::PersonId(1),
            crate::model::PersonData::named("W".repeat(60)),
        );
        let home = CardFeatures {
            home: true,
            ..CardFeatures::PLAIN
        };
        let plain = CardText::with_features(&long, W, &mut fake, CardFeatures::PLAIN);
        let starred = CardText::with_features(&long, W, &mut fake, home);
        assert!(starred.name.chars().count() < plain.name.chars().count());
        assert!(fake(&starred.name, NAME_SIZE) <= text_room(W) - 2.0 * HOME_NAME_INSET);
        // The name's left end stays right of the star's right tip.
        let half = fake(&starred.name, NAME_SIZE) / 2.0;
        assert!(W / 2.0 - half >= HOME_STAR_CENTRE.0 + HOME_STAR_RADIUS);
    }

    #[test]
    fn plain_cards_drop_dynasty_lines_but_keep_name_and_dates() {
        let p = royal("King of Wessex", "Wessex", true);
        let full = CardText::with_features(&p, W, &mut fake, CardFeatures::ALL);
        let plain = CardText::with_features(&p, W, &mut fake, CardFeatures::PLAIN);
        assert!(full.subtitle.is_some());
        assert_eq!(plain.subtitle, None);
        assert_eq!(plain, CardText::new(&royal("", "", false), W, &mut fake));
        assert_eq!(CardFeatures::default(), CardFeatures::ALL);
        let none = crate::modules::ModuleSet::empty();
        assert_eq!(CardFeatures::from_modules(&none), CardFeatures::PLAIN);
        let r = crate::modules::ModuleRegistry::builtin();
        let on = r.resolve([crate::modules::dynasty::ID]).set;
        assert_eq!(CardFeatures::from_modules(&on), CardFeatures::ALL);
    }

    #[test]
    fn crown_parts_sit_inside_the_card_corner() {
        let h = LayoutConfig::default().node_height;
        let parts = crown_parts(W, 0.0);
        assert_eq!(parts.len(), 4);
        for part in &parts {
            assert!(part.len() >= 3);
            for &(x, y) in part {
                assert!(x > W / 2.0 && x < W - 2.0, "{x}");
                assert!(y > 2.0 && y < h / 2.0, "{y}");
            }
        }
    }
}
