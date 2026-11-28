//! Text shown on a person card, shared by the live canvas and the image
//! exports so both draw exactly the same lines in the same places.
//!
//! A card shows the person's name and up to two date lines. When the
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
/// Vertical distance between the centres of two stacked date lines.
const DATE_LINE_STEP: f32 = 16.5;
/// Appended to text shortened to fit.
const ELLIPSIS: char = '…';

/// Width in world units of `text` drawn at font size `size` (world units).
pub type Measure<'a> = dyn FnMut(&str, f32) -> f32 + 'a;

/// The lines drawn on one card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardText {
    /// The (possibly truncated) display name.
    pub name: String,
    /// Zero, one or two date lines, top to bottom.
    pub dates: Vec<String>,
}

impl CardText {
    /// Builds the card text for `person` on a card `card_w` units wide,
    /// measuring text with `measure`.
    pub fn new(person: &Person, card_w: f32, measure: &mut Measure<'_>) -> Self {
        let room = text_room(card_w);
        let name = fit(person.display_name(), NAME_SIZE, room, measure);
        let dates = date_lines(&person.data.birth, &person.data.death, card_w, measure);
        Self { name, dates }
    }

    /// Vertical offset of the name line's centre from the card centre.
    pub fn name_offset(&self) -> f32 {
        match self.dates.len() {
            0 => 0.0,
            1 => -9.0,
            _ => -16.0,
        }
    }

    /// Vertical offsets of each date line's centre from the card centre.
    pub fn date_offsets(&self) -> Vec<f32> {
        match self.dates.len() {
            0 => Vec::new(),
            1 => vec![11.0],
            n => (0..n).map(|i| 3.0 + i as f32 * DATE_LINE_STEP).collect(),
        }
    }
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
        for n in 0..=2 {
            let t = CardText {
                name: "N".into(),
                dates: vec!["d".into(); n],
            };
            let offs = t.date_offsets();
            assert_eq!(offs.len(), n);
            let top = t.name_offset() - NAME_SIZE / 2.0;
            let bottom = offs
                .last()
                .map_or(t.name_offset() + NAME_SIZE / 2.0, |o| o + DATE_SIZE / 2.0);
            assert!(top >= -h / 2.0 + 6.0, "{n} lines: top {top}");
            assert!(bottom <= h / 2.0 - 6.0, "{n} lines: bottom {bottom}");
            let mut prev = t.name_offset() + NAME_SIZE / 2.0;
            for o in offs {
                assert!(o - DATE_SIZE / 2.0 >= prev, "{n} lines overlap");
                prev = o + DATE_SIZE / 2.0;
            }
        }
    }
}
