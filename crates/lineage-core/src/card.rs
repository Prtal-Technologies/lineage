//! Text shown on a person card, shared by the live canvas and the image
//! exports so both draw exactly the same lines in the same places.
//!
//! A card shows the person's name and up to two date lines. When the
//! whole life span (`birth – death`) fits on one line it stays on one;
//! otherwise it is split into `b. <birth>` and `d. <death>` so full dates
//! such as "February 15, 1944" and "September 28, 2020" are never cut.

use crate::model::Person;

/// Font size of the name line, in world units at zoom 1.
pub const NAME_SIZE: f32 = 14.0;
/// Font size of the date lines, in world units at zoom 1.
pub const DATE_SIZE: f32 = 11.0;
/// Horizontal space kept free on each side of the card's text.
pub const TEXT_PADDING: f32 = 12.0;
/// Conservative advance of one narrow name character at [`NAME_SIZE`].
const NAME_CHAR_WIDTH: f32 = 7.5;
/// Conservative advance of one narrow date character at [`DATE_SIZE`].
const DATE_CHAR_WIDTH: f32 = 6.0;
/// Vertical distance between the centres of two stacked date lines.
const DATE_LINE_STEP: f32 = 14.0;

/// The lines drawn on one card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardText {
    /// The (possibly truncated) display name.
    pub name: String,
    /// Zero, one or two date lines, top to bottom.
    pub dates: Vec<String>,
}

impl CardText {
    /// Builds the card text for `person` on a card `card_w` units wide.
    pub fn new(person: &Person, card_w: f32) -> Self {
        let name = truncate(person.display_name(), name_budget(card_w));
        let dates = date_lines(&person.data.birth, &person.data.death, card_w);
        Self { name, dates }
    }

    /// Vertical offset of the name line's centre from the card centre.
    pub fn name_offset(&self) -> f32 {
        match self.dates.len() {
            0 => 0.0,
            1 => -9.0,
            _ => -15.0,
        }
    }

    /// Vertical offsets of each date line's centre from the card centre.
    pub fn date_offsets(&self) -> Vec<f32> {
        match self.dates.len() {
            0 => Vec::new(),
            1 => vec![11.0],
            n => (0..n).map(|i| 4.0 + i as f32 * DATE_LINE_STEP).collect(),
        }
    }
}

/// Narrow-character budget of the name line.
fn name_budget(card_w: f32) -> usize {
    ((card_w / NAME_CHAR_WIDTH) as usize).max(3)
}

/// Narrow-character budget of one date line, leaving [`TEXT_PADDING`]
/// free on both sides.
pub fn date_budget(card_w: f32) -> usize {
    (((card_w - 2.0 * TEXT_PADDING) / DATE_CHAR_WIDTH) as usize).max(3)
}

/// Date lines for the given birth and death strings: one `birth – death`
/// line when it fits the card, else `b. birth` and `d. death` on their
/// own lines. Only text too long even for its own line is shortened.
pub fn date_lines(birth: &str, death: &str, card_w: f32) -> Vec<String> {
    let (b, d) = (birth.trim(), death.trim());
    let budget = date_budget(card_w);
    let lines = match (b.is_empty(), d.is_empty()) {
        (true, true) => return Vec::new(),
        (false, true) => vec![format!("b. {b}")],
        (true, false) => vec![format!("d. {d}")],
        (false, false) => {
            let one = format!("{b} – {d}");
            if text_width(&one) <= budget {
                vec![one]
            } else {
                vec![format!("b. {b}"), format!("d. {d}")]
            }
        }
    };
    lines.iter().map(|l| truncate(l, budget)).collect()
}

/// Whether `c` is drawn about twice as wide as a Latin letter.
pub fn is_wide(c: char) -> bool {
    matches!(c as u32,
        0x1100..=0x115F | 0x2E80..=0x303E | 0x3041..=0x33FF | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF | 0xA000..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF
        | 0xFE30..=0xFE4F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6 | 0x20000..=0x3FFFD)
}

fn char_width(c: char) -> usize {
    if is_wide(c) {
        2
    } else {
        1
    }
}

/// Width of `s` in narrow-character units (wide characters count double).
fn text_width(s: &str) -> usize {
    s.chars().map(char_width).sum()
}

/// Shortens `s` to `budget` narrow-character widths, ending with `…`.
pub fn truncate(s: &str, budget: usize) -> String {
    if text_width(s) <= budget {
        return s.to_owned();
    }
    let mut t = String::new();
    let mut used = 1; // room for the ellipsis
    for c in s.chars() {
        used += char_width(c);
        if used > budget {
            break;
        }
        t.push(c);
    }
    t.push('…');
    t
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::LayoutConfig;

    const W: f32 = 180.0;

    fn card_w() -> f32 {
        LayoutConfig::default().node_width
    }

    #[test]
    fn short_life_span_stays_on_one_line() {
        assert_eq!(date_lines("1944", "2020", W), vec!["1944 – 2020"]);
        assert_eq!(date_lines(" 1805 ", "", W), vec!["b. 1805"]);
        assert_eq!(date_lines("", "1890", W), vec!["d. 1890"]);
        assert!(date_lines(" ", "", W).is_empty());
    }

    #[test]
    fn full_dates_split_onto_two_untruncated_lines() {
        let lines = date_lines("February 15, 1944", "April 26, 2020", card_w());
        assert_eq!(lines, vec!["b. February 15, 1944", "d. April 26, 2020"]);
        let lines = date_lines("September 28, 1901", "September 28, 2020", card_w());
        assert_eq!(
            lines,
            vec!["b. September 28, 1901", "d. September 28, 2020"]
        );
        assert!(lines.iter().all(|l| !l.contains('…')));
    }

    #[test]
    fn longest_month_dates_leave_padding() {
        // "b. September 28, 2020" with a qualifier still fits with room.
        let budget = date_budget(card_w());
        assert!(text_width("d. abt. September 28, 2020") <= budget);
    }

    #[test]
    fn absurdly_long_dates_are_still_bounded() {
        let long = "x".repeat(200);
        let lines = date_lines(&long, &long, W);
        assert_eq!(lines.len(), 2);
        for l in &lines {
            assert!(l.ends_with('…'));
            assert_eq!(text_width(l), date_budget(W));
        }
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
            // Lines never overlap.
            let mut prev = t.name_offset() + NAME_SIZE / 2.0;
            for o in offs {
                assert!(o - DATE_SIZE / 2.0 >= prev, "{n} lines overlap");
                prev = o + DATE_SIZE / 2.0;
            }
        }
    }

    #[test]
    fn wide_characters_count_double_when_truncating() {
        let name = "山".repeat(30);
        assert_eq!(truncate(&name, 24), format!("{}…", "山".repeat(11)));
        assert_eq!(truncate("山田", 4), "山田");
        assert_eq!(truncate("abc", 3), "abc");
        assert_eq!(truncate("abcd", 3), "ab…");
        assert_eq!(truncate("ünïcödé names", 5), "ünïc…");
    }
}
