//! Geometry and wording for the Timeline window, free of egui state so it
//! can be tested on its own: the year scale, tick marks, which part of a
//! lifespan is drawn as uncertain, and the plain-language lines shown on
//! hover.

use lineage_core::{DateAnalysis, DateCertainty, LifespanBand, TimelineRow, YearBound};

/// Horizontal padding inside the chart, so that bars at the axis ends stay
/// visible.
const PAD: f32 = 6.0;

/// The axis as drawn: a single year gets one year of room on each side.
fn drawn_axis(axis: (i32, i32)) -> (i32, i32) {
    if axis.1 > axis.0 {
        axis
    } else {
        (axis.0 - 1, axis.0 + 1)
    }
}

/// Maps years onto the chart width. Offsets are relative to the chart's left
/// edge.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct YearScale {
    lo: i32,
    hi: i32,
    width: f32,
}

impl YearScale {
    /// A scale for the inclusive `axis`, drawn `width` points wide.
    pub fn new(axis: (i32, i32), width: f32) -> Self {
        let (lo, hi) = drawn_axis(axis);
        YearScale { lo, hi, width }
    }

    /// The offset of `year` from the chart's left edge. Years outside the
    /// axis fall outside the chart, which the painter clips.
    pub fn x(&self, year: f32) -> f32 {
        let inner = (self.width - 2.0 * PAD).max(1.0);
        PAD + (year - self.lo as f32) / (self.hi - self.lo) as f32 * inner
    }
}

/// Tick years for the axis: a round step (1, 2, 5, 10, 20, 25, 50, …) that
/// gives at most ten intervals, with each tick a multiple of the step.
pub fn ticks(axis: (i32, i32)) -> Vec<i32> {
    let (lo, hi) = drawn_axis(axis);
    let span = hi - lo;
    const STEPS: [i32; 12] = [1, 2, 5, 10, 20, 25, 50, 100, 200, 250, 500, 1000];
    let step = STEPS.into_iter().find(|&s| span / s <= 10).unwrap_or(1000);
    let mut year = lo.div_euclid(step) * step;
    if year < lo {
        year += step;
    }
    let mut out = Vec::new();
    while year <= hi {
        out.push(year);
        year += step;
    }
    out
}

/// The year a bound is drawn at as a single point: its earliest year, or its
/// latest when it has no earliest. `None` for an unknown bound.
pub fn point_year(bound: Option<&YearBound>) -> Option<f32> {
    let b = bound?;
    b.earliest.or(b.latest).map(|y| y as f32)
}

/// The years a side of a lifespan is uncertain over, drawn as a hatched cap,
/// or `None` when the side is exact or partial (a single known year or
/// month). Open sides run out to the axis edge.
pub fn uncertain_window(bound: Option<&YearBound>, axis: (i32, i32)) -> Option<(f32, f32)> {
    let b = bound?;
    if is_exact(b.certainty) {
        return None;
    }
    let (lo, hi) = drawn_axis(axis);
    let from = b.earliest_possible().unwrap_or(lo) as f32;
    let to = b.latest_possible().unwrap_or(hi) as f32;
    Some((from.min(to), from.max(to)))
}

/// The plain-language lines a row's tooltip shows: each date with its
/// original text and how certain it is. Blank dates say so; nothing is shown
/// as more exact than its text.
pub fn row_tooltip_lines(row: &TimelineRow) -> Vec<String> {
    let mut lines = vec![row.name.clone()];
    lines.push(format!("Birth: {}", date_text(&row.birth)));
    lines.push(format!("Death: {}", date_text(&row.death)));
    for m in &row.marriages {
        if m.date.original.trim().is_empty() {
            lines.push(format!(
                "Partnership with {}: no date recorded",
                m.partner_name
            ));
        } else {
            lines.push(format!(
                "Married {}: {}",
                m.partner_name,
                date_text(&m.date)
            ));
        }
    }
    if row.band.certain_years().is_some() {
        lines.push("Solid bar: years certainly lived".to_owned());
    }
    if has_uncertain_side(&row.band) {
        lines.push("Hatched: uncertain part of a birth or death".to_owned());
    }
    lines
}

/// `"original text" — what that means`, or `not recorded` for blank text.
fn date_text(date: &DateAnalysis) -> String {
    let original = date.original.trim();
    if original.is_empty() {
        "not recorded".to_owned()
    } else {
        format!("\"{original}\" — {}", date.description())
    }
}

fn is_exact(certainty: DateCertainty) -> bool {
    matches!(certainty, DateCertainty::Exact | DateCertainty::Partial)
}

fn has_uncertain_side(band: &LifespanBand) -> bool {
    [band.start.as_ref(), band.end.as_ref()]
        .into_iter()
        .flatten()
        .any(|b| !is_exact(b.certainty))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bound(earliest: Option<i32>, latest: Option<i32>, certainty: DateCertainty) -> YearBound {
        let margin = if certainty == DateCertainty::Approximate {
            5
        } else {
            0
        };
        YearBound {
            earliest,
            latest,
            certainty,
            margin,
        }
    }

    #[test]
    fn ticks_are_round_multiples_inside_the_axis() {
        // Smallest round step that leaves at most ten intervals.
        assert_eq!(ticks((1820, 1830)), (1820..=1830).collect::<Vec<i32>>());
        assert_eq!(
            ticks((1700, 1960)),
            (1700..=1950).step_by(25).collect::<Vec<i32>>()
        );
        assert_eq!(ticks((1851, 1853)), [1851, 1852, 1853]);
        // A single year is drawn with a year of room either side.
        assert_eq!(ticks((1850, 1850)), [1849, 1850, 1851]);
        let all = ticks((-50, 2000));
        assert!(all.iter().all(|y| (-50..=2000).contains(y)));
        assert!(all.len() <= 11, "about ten intervals at most: {all:?}");
    }

    #[test]
    fn scale_maps_the_axis_ends_inside_the_padding() {
        let s = YearScale::new((1800, 1900), 210.0);
        assert_eq!(s.x(1800.0), PAD);
        assert_eq!(s.x(1900.0), 210.0 - PAD);
        assert!((s.x(1850.0) - 105.0).abs() < 1e-3);
    }

    #[test]
    fn exact_and_partial_sides_have_no_uncertain_cap() {
        let axis = (1800, 1900);
        assert_eq!(
            uncertain_window(
                Some(&bound(Some(1850), Some(1850), DateCertainty::Exact)),
                axis
            ),
            None
        );
        assert_eq!(
            uncertain_window(
                Some(&bound(Some(1850), Some(1850), DateCertainty::Partial)),
                axis
            ),
            None
        );
        assert_eq!(uncertain_window(None, axis), None);
    }

    #[test]
    fn approximate_caps_extend_by_the_margin() {
        let b = bound(Some(1850), Some(1850), DateCertainty::Approximate);
        assert_eq!(
            uncertain_window(Some(&b), (1800, 1900)),
            Some((1845.0, 1855.0))
        );
    }

    #[test]
    fn open_sides_run_to_the_axis_edge() {
        let before = bound(None, Some(1900), DateCertainty::OpenEnded);
        assert_eq!(
            uncertain_window(Some(&before), (1800, 1950)),
            Some((1800.0, 1900.0))
        );
        let after = bound(Some(1880), None, DateCertainty::OpenEnded);
        assert_eq!(
            uncertain_window(Some(&after), (1800, 1950)),
            Some((1880.0, 1950.0))
        );
    }

    #[test]
    fn ranges_are_drawn_between_their_ends() {
        let b = bound(Some(1880), Some(1890), DateCertainty::Bounded);
        assert_eq!(
            uncertain_window(Some(&b), (1800, 1900)),
            Some((1880.0, 1890.0))
        );
    }

    #[test]
    fn point_year_uses_the_earliest_year_then_the_latest() {
        assert_eq!(
            point_year(Some(&bound(Some(1850), Some(1850), DateCertainty::Partial))),
            Some(1850.0)
        );
        assert_eq!(
            point_year(Some(&bound(None, Some(1900), DateCertainty::OpenEnded))),
            Some(1900.0)
        );
        assert_eq!(point_year(None), None);
    }
}
