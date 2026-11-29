//! Vector icons for the ribbon, painted with [`egui::Painter`] so they stay
//! crisp at any zoom / DPI and follow the active theme's colours.
//!
//! Every icon is drawn on a 24 × 24 design grid scaled into the target
//! rectangle. Outlines use the theme's ink colour; a single accent colour
//! picks out the part that says what the command does (the plus of "New",
//! the arrow of "Import", the path of "Find Relationship", …).

use std::f32::consts::{PI, TAU};

use eframe::egui::{self, vec2, Color32, Painter, Pos2, Rect, Shape, Stroke};

/// A ribbon command's icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RibbonIcon {
    New,
    Open,
    Save,
    SaveAs,
    Undo,
    Redo,
    AddPerson,
    FitAll,
    ZoomOut,
    /// Reset to 100%: a magnifier with a "1:1" bar.
    ZoomReset,
    ZoomIn,
    FindRelationship,
    FindDuplicates,
    /// Validate Tree: a clipboard with a check mark.
    ValidateTree,
    ImportGedcom,
    ExportGedcom,
    ExportImage,
    /// Switch to the light theme: a sun.
    LightTheme,
    /// Switch to the dark theme: a crescent moon.
    DarkTheme,
    Settings,
    /// Focus: the whole tree.
    FocusAll,
    /// Focus: a person and their ancestors (the anchor at the bottom).
    FocusAncestors,
    /// Focus: a person and their descendants (the anchor at the top).
    FocusDescendants,
    /// Focus: ancestors and descendants (the anchor in the middle).
    FocusLineage,
    /// Expand every collapsed branch.
    ExpandAll,
    /// The canvas overview map.
    Minimap,
    /// Succession highlight: a crown above a line of rulers.
    Succession,
    /// House filter: a heraldic shield.
    HouseFilter,
    /// Optional modules: four blocks, one picked out.
    Modules,
    /// Data packs: a parcel with an accent lid and tape.
    DataPacks,
    /// Export Private Copy: a page with a padlock.
    PrivateCopy,
    /// The Home Person: a house with a star in it.
    HomePerson,
    /// Timeline: a year axis with two lifespan bars.
    Timeline,
}

impl RibbonIcon {
    /// Every icon, for tests and previews.
    #[cfg(test)]
    pub const ALL: [RibbonIcon; 33] = [
        RibbonIcon::New,
        RibbonIcon::Open,
        RibbonIcon::Save,
        RibbonIcon::SaveAs,
        RibbonIcon::Undo,
        RibbonIcon::Redo,
        RibbonIcon::AddPerson,
        RibbonIcon::FitAll,
        RibbonIcon::ZoomOut,
        RibbonIcon::ZoomReset,
        RibbonIcon::ZoomIn,
        RibbonIcon::FindRelationship,
        RibbonIcon::FindDuplicates,
        RibbonIcon::ValidateTree,
        RibbonIcon::ImportGedcom,
        RibbonIcon::ExportGedcom,
        RibbonIcon::ExportImage,
        RibbonIcon::LightTheme,
        RibbonIcon::DarkTheme,
        RibbonIcon::Settings,
        RibbonIcon::FocusAll,
        RibbonIcon::FocusAncestors,
        RibbonIcon::FocusDescendants,
        RibbonIcon::FocusLineage,
        RibbonIcon::ExpandAll,
        RibbonIcon::Minimap,
        RibbonIcon::Succession,
        RibbonIcon::HouseFilter,
        RibbonIcon::Modules,
        RibbonIcon::DataPacks,
        RibbonIcon::PrivateCopy,
        RibbonIcon::HomePerson,
        RibbonIcon::Timeline,
    ];
}

/// Colours an icon is painted with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IconColors {
    /// Outlines.
    pub ink: Color32,
    /// The highlighted part.
    pub accent: Color32,
    /// Secondary highlight (relationship paths, pictures).
    pub accent2: Color32,
}

impl IconColors {
    /// Faded colours of a disabled button.
    pub fn disabled(self) -> Self {
        let fade = |c: Color32| c.gamma_multiply(0.4);
        Self {
            ink: fade(self.ink),
            accent: fade(self.accent),
            accent2: fade(self.accent2),
        }
    }
}

/// Maps the 24 × 24 design grid into a square target rectangle.
struct Grid {
    origin: Pos2,
    scale: f32,
}

impl Grid {
    fn new(rect: Rect) -> Self {
        let side = rect.width().min(rect.height());
        let origin = rect.center() - vec2(side, side) / 2.0;
        Self {
            origin,
            scale: side / 24.0,
        }
    }

    fn p(&self, x: f32, y: f32) -> Pos2 {
        self.origin + vec2(x, y) * self.scale
    }

    fn pts(&self, xy: &[(f32, f32)]) -> Vec<Pos2> {
        xy.iter().map(|&(x, y)| self.p(x, y)).collect()
    }

    fn rect(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> Rect {
        Rect::from_min_max(self.p(x0, y0), self.p(x1, y1))
    }

    fn len(&self, v: f32) -> f32 {
        v * self.scale
    }

    /// Points on a circle arc, `from` to `to` radians (y grows downwards).
    fn arc(&self, cx: f32, cy: f32, r: f32, from: f32, to: f32) -> Vec<Pos2> {
        let steps = (((to - from).abs() / TAU) * 48.0).ceil().max(4.0) as usize;
        (0..=steps)
            .map(|i| {
                let a = from + (to - from) * i as f32 / steps as f32;
                self.p(cx + r * a.cos(), cy + r * a.sin())
            })
            .collect()
    }
}

/// Paints `icon` into `rect` (a square is centred in it).
pub fn paint(painter: &Painter, rect: Rect, icon: RibbonIcon, colors: IconColors) {
    let g = Grid::new(rect);
    // 1.5 design units: ~2px at 32px, never thinner than one pixel.
    let w = g.len(1.5).max(1.0);
    let ink = Stroke::new(w, colors.ink);
    let accent = Stroke::new(w, colors.accent);
    let accent_bold = Stroke::new(g.len(2.0).max(1.25), colors.accent);
    let accent2 = Stroke::new(w, colors.accent2);
    let line = |xy: &[(f32, f32)], s: Stroke| {
        painter.add(Shape::line(g.pts(xy), s));
    };
    let closed = |xy: &[(f32, f32)], s: Stroke| {
        painter.add(Shape::closed_line(g.pts(xy), s));
    };
    let soft = |c: Color32| c.gamma_multiply(0.22);

    match icon {
        RibbonIcon::New => {
            let page = [
                (6.0, 3.0),
                (14.0, 3.0),
                (19.0, 8.0),
                (19.0, 21.0),
                (6.0, 21.0),
            ];
            painter.add(Shape::convex_polygon(
                g.pts(&page),
                soft(colors.ink).gamma_multiply(0.4),
                Stroke::NONE,
            ));
            closed(&page, ink);
            line(&[(14.0, 3.0), (14.0, 8.0), (19.0, 8.0)], ink);
            line(&[(12.5, 11.0), (12.5, 18.0)], accent_bold);
            line(&[(9.0, 14.5), (16.0, 14.5)], accent_bold);
        }
        RibbonIcon::Open => {
            closed(
                &[
                    (3.0, 5.0),
                    (9.0, 5.0),
                    (11.0, 7.5),
                    (20.0, 7.5),
                    (20.0, 19.0),
                    (3.0, 19.0),
                ],
                ink,
            );
            let flap = [(3.0, 19.0), (6.5, 11.0), (23.0, 11.0), (20.0, 19.0)];
            painter.add(Shape::convex_polygon(
                g.pts(&flap),
                soft(colors.accent),
                accent,
            ));
        }
        RibbonIcon::Save => floppy(painter, &g, 4.0, 4.0, 16.0, colors, w),
        RibbonIcon::SaveAs => {
            floppy(painter, &g, 2.5, 2.5, 14.0, colors, w);
            // Pencil writing a new name.
            let pencil = [(13.0, 19.5), (19.5, 13.0), (22.0, 15.5), (15.5, 22.0)];
            painter.add(Shape::convex_polygon(
                g.pts(&pencil),
                colors.accent2,
                Stroke::NONE,
            ));
            line(&[(13.0, 19.5), (12.0, 23.0), (15.5, 22.0)], ink);
        }
        RibbonIcon::Undo | RibbonIcon::Redo => {
            let flip = |x: f32| {
                if icon == RibbonIcon::Redo {
                    24.0 - x
                } else {
                    x
                }
            };
            let mut path = vec![g.p(flip(5.0), 9.0), g.p(flip(14.0), 9.0)];
            let (from, to) = (-PI / 2.0, PI / 2.0);
            for p in g.arc(14.0, 14.0, 5.0, from, to) {
                let x = (p.x - g.origin.x) / g.scale;
                path.push(g.p(flip(x), (p.y - g.origin.y) / g.scale));
            }
            path.push(g.p(flip(8.0), 19.0));
            painter.add(Shape::line(path, accent_bold));
            line(
                &[(flip(9.0), 5.0), (flip(5.0), 9.0), (flip(9.0), 13.0)],
                accent_bold,
            );
        }
        RibbonIcon::AddPerson => {
            painter.circle_stroke(g.p(10.0, 8.0), g.len(4.0), ink);
            painter.add(Shape::line(g.arc(10.0, 21.0, 7.0, PI, TAU), ink));
            line(&[(3.0, 21.0), (17.0, 21.0)], ink);
            line(&[(19.5, 6.0), (19.5, 14.0)], accent_bold);
            line(&[(15.5, 10.0), (23.5, 10.0)], accent_bold);
        }
        RibbonIcon::FitAll => {
            for c in [
                [(3.0, 8.0), (3.0, 3.0), (8.0, 3.0)],
                [(16.0, 3.0), (21.0, 3.0), (21.0, 8.0)],
                [(21.0, 16.0), (21.0, 21.0), (16.0, 21.0)],
                [(8.0, 21.0), (3.0, 21.0), (3.0, 16.0)],
            ] {
                line(&c, ink);
            }
            // A tiny family tree, framed.
            line(&[(12.0, 9.0), (12.0, 12.0)], accent);
            line(
                &[(8.5, 15.0), (8.5, 12.0), (15.5, 12.0), (15.5, 15.0)],
                accent,
            );
            for (x, y) in [(12.0, 8.0), (8.5, 16.0), (15.5, 16.0)] {
                painter.circle_filled(g.p(x, y), g.len(2.0), colors.accent);
            }
        }
        RibbonIcon::ZoomOut | RibbonIcon::ZoomIn | RibbonIcon::ZoomReset => {
            painter.circle_stroke(g.p(10.0, 10.0), g.len(6.5), ink);
            line(
                &[(15.0, 15.0), (21.0, 21.0)],
                Stroke::new(g.len(2.5), colors.ink),
            );
            match icon {
                RibbonIcon::ZoomReset => {
                    line(&[(7.0, 8.5), (13.0, 8.5)], accent);
                    line(&[(7.0, 11.5), (13.0, 11.5)], accent);
                }
                _ => {
                    line(&[(6.5, 10.0), (13.5, 10.0)], accent_bold);
                    if icon == RibbonIcon::ZoomIn {
                        line(&[(10.0, 6.5), (10.0, 13.5)], accent_bold);
                    }
                }
            }
        }
        RibbonIcon::FindRelationship => {
            line(&[(6.0, 10.0), (6.0, 18.0), (14.0, 18.0)], accent2);
            line(&[(11.0, 15.0), (14.0, 18.0), (11.0, 21.0)], accent2);
            painter.circle(g.p(6.0, 6.0), g.len(3.5), soft(colors.ink), ink);
            painter.circle(g.p(18.5, 18.0), g.len(3.5), soft(colors.ink), ink);
            line(&[(13.0, 4.0), (21.0, 4.0)], ink);
            line(&[(13.0, 8.0), (19.0, 8.0)], ink);
        }
        RibbonIcon::Timeline => {
            // A year axis along the bottom, two lifespan bars above it.
            line(&[(3.0, 20.0), (21.0, 20.0)], ink);
            line(&[(6.0, 19.0), (6.0, 21.5)], ink);
            line(&[(12.0, 19.0), (12.0, 21.5)], ink);
            line(&[(18.0, 19.0), (18.0, 21.5)], ink);
            let early = g.rect(3.0, 5.0, 13.0, 9.0);
            painter.rect(
                early,
                g.len(1.0),
                soft(colors.accent),
                accent,
                egui::StrokeKind::Middle,
            );
            let late = g.rect(9.0, 11.5, 21.0, 15.5);
            painter.rect(
                late,
                g.len(1.0),
                soft(colors.accent),
                accent,
                egui::StrokeKind::Middle,
            );
        }
        RibbonIcon::FindDuplicates => {
            let back = g.rect(2.5, 3.0, 15.5, 15.0);
            painter.rect_stroke(back, g.len(2.0), ink, egui::StrokeKind::Middle);
            let front = g.rect(8.5, 9.0, 21.5, 21.0);
            painter.rect(
                front,
                g.len(2.0),
                soft(colors.accent),
                accent,
                egui::StrokeKind::Middle,
            );
            line(&[(12.0, 13.5), (18.0, 13.5)], accent);
            line(&[(12.0, 16.5), (18.0, 16.5)], accent);
        }
        RibbonIcon::ValidateTree => {
            let board = g.rect(4.0, 4.0, 20.0, 22.0);
            painter.rect_stroke(board, g.len(2.0), ink, egui::StrokeKind::Middle);
            let clip = g.rect(8.5, 2.0, 15.5, 6.0);
            painter.rect(
                clip,
                g.len(1.0),
                soft(colors.ink),
                ink,
                egui::StrokeKind::Middle,
            );
            line(&[(7.5, 13.5), (11.0, 17.0), (17.0, 10.0)], accent_bold);
        }
        RibbonIcon::ImportGedcom | RibbonIcon::ExportGedcom => {
            line(&[(3.0, 14.0), (3.0, 21.0), (21.0, 21.0), (21.0, 14.0)], ink);
            if icon == RibbonIcon::ImportGedcom {
                line(&[(12.0, 2.5), (12.0, 16.0)], accent_bold);
                line(&[(7.5, 11.5), (12.0, 16.0), (16.5, 11.5)], accent_bold);
            } else {
                line(&[(12.0, 16.0), (12.0, 2.5)], accent_bold);
                line(&[(7.5, 7.0), (12.0, 2.5), (16.5, 7.0)], accent_bold);
            }
        }
        RibbonIcon::ExportImage => {
            let frame = g.rect(2.5, 4.5, 21.5, 19.5);
            painter.rect_stroke(frame, g.len(2.0), ink, egui::StrokeKind::Middle);
            line(
                &[
                    (5.0, 17.0),
                    (10.0, 11.0),
                    (13.5, 14.5),
                    (15.5, 12.5),
                    (19.0, 17.0),
                ],
                accent,
            );
            painter.circle_filled(g.p(16.5, 8.5), g.len(1.8), colors.accent2);
        }
        RibbonIcon::LightTheme => {
            painter.circle(g.p(12.0, 12.0), g.len(4.5), soft(colors.accent), accent);
            for i in 0..8 {
                let a = i as f32 * TAU / 8.0;
                let (s, c) = a.sin_cos();
                line(
                    &[
                        (12.0 + 7.0 * c, 12.0 + 7.0 * s),
                        (12.0 + 10.0 * c, 12.0 + 10.0 * s),
                    ],
                    ink,
                );
            }
        }
        RibbonIcon::DarkTheme => {
            let moon = crescent(&g);
            painter.add(Shape::closed_line(moon, accent));
            painter.circle_filled(g.p(18.5, 5.0), g.len(1.0), colors.ink);
            painter.circle_filled(g.p(21.0, 10.0), g.len(0.8), colors.ink);
        }
        RibbonIcon::Settings => {
            let mut gear = Vec::new();
            for i in 0..8 {
                let base = i as f32 * TAU / 8.0;
                for (da, r) in [(-0.38, 7.0), (-0.2, 10.0), (0.2, 10.0), (0.38, 7.0)] {
                    let a = base + da;
                    gear.push(g.p(12.0 + r * a.cos(), 12.0 + r * a.sin()));
                }
            }
            painter.add(Shape::closed_line(gear, ink));
            painter.circle(g.p(12.0, 12.0), g.len(3.0), soft(colors.accent), accent);
        }
        RibbonIcon::FocusAll => {
            // A small three-generation tree, every node lit.
            line(&[(12.0, 7.0), (12.0, 10.0)], ink);
            line(&[(6.0, 13.5), (6.0, 10.0), (18.0, 10.0), (18.0, 13.5)], ink);
            line(&[(6.0, 16.5), (6.0, 18.0)], ink);
            line(&[(18.0, 16.5), (18.0, 18.0)], ink);
            for (x, y) in [
                (12.0, 5.0),
                (6.0, 14.5),
                (18.0, 14.5),
                (6.0, 19.5),
                (18.0, 19.5),
            ] {
                painter.circle_filled(g.p(x, y), g.len(2.25), colors.accent);
            }
        }
        RibbonIcon::FocusAncestors | RibbonIcon::FocusDescendants => {
            // The anchor (accent) with two relatives branching away.
            let up = icon == RibbonIcon::FocusAncestors;
            let fy = |y: f32| if up { 24.0 - y } else { y };
            line(&[(12.0, fy(8.0)), (12.0, fy(12.0))], ink);
            line(
                &[
                    (6.0, fy(15.5)),
                    (6.0, fy(12.0)),
                    (18.0, fy(12.0)),
                    (18.0, fy(15.5)),
                ],
                ink,
            );
            painter.circle(g.p(12.0, fy(5.5)), g.len(2.75), colors.accent, accent);
            for x in [6.0, 18.0] {
                painter.circle(g.p(x, fy(18.0)), g.len(2.5), soft(colors.ink), ink);
            }
        }
        RibbonIcon::FocusLineage => {
            line(&[(12.0, 4.5), (12.0, 19.5)], accent2);
            for y in [4.5, 19.5] {
                painter.circle(g.p(12.0, y), g.len(2.5), soft(colors.ink), ink);
            }
            for x in [5.5, 18.5] {
                painter.circle(g.p(x, 12.0), g.len(1.75), soft(colors.ink), ink);
            }
            painter.circle(g.p(12.0, 12.0), g.len(3.0), colors.accent, accent);
        }
        RibbonIcon::ExpandAll => {
            let frame = g.rect(5.0, 5.0, 19.0, 19.0);
            painter.rect_stroke(frame, g.len(2.0), ink, egui::StrokeKind::Middle);
            line(&[(12.0, 8.5), (12.0, 15.5)], accent_bold);
            line(&[(8.5, 12.0), (15.5, 12.0)], accent_bold);
            for c in [
                [(2.5, 6.0), (2.5, 2.5), (6.0, 2.5)],
                [(18.0, 2.5), (21.5, 2.5), (21.5, 6.0)],
                [(21.5, 18.0), (21.5, 21.5), (18.0, 21.5)],
                [(6.0, 21.5), (2.5, 21.5), (2.5, 18.0)],
            ] {
                line(&c, ink);
            }
        }
        RibbonIcon::Minimap => {
            let frame = g.rect(2.5, 4.5, 21.5, 19.5);
            painter.rect(
                frame,
                g.len(1.5),
                soft(colors.ink).gamma_multiply(0.5),
                ink,
                egui::StrokeKind::Middle,
            );
            for (x0, y0) in [(5.0, 7.0), (11.0, 7.0), (8.0, 12.5), (14.0, 12.5)] {
                painter.rect_filled(g.rect(x0, y0, x0 + 4.0, y0 + 2.5), 0.0, colors.ink);
            }
            let view = g.rect(10.0, 10.5, 19.5, 17.5);
            painter.rect_stroke(view, g.len(1.0), accent, egui::StrokeKind::Middle);
        }
        RibbonIcon::Succession => {
            // A crown (convex parts, filled) over a line of three rulers.
            for part in [
                &[(5.0, 8.0), (19.0, 8.0), (19.0, 10.5), (5.0, 10.5)][..],
                &[(5.0, 8.0), (5.0, 3.0), (9.0, 8.0)][..],
                &[(8.5, 8.0), (12.0, 2.5), (15.5, 8.0)][..],
                &[(15.0, 8.0), (19.0, 3.0), (19.0, 8.0)][..],
            ] {
                painter.add(Shape::convex_polygon(
                    g.pts(part),
                    colors.accent,
                    Stroke::NONE,
                ));
            }
            line(&[(5.0, 16.5), (19.0, 21.0)], accent2);
            for (x, y) in [(5.0, 16.5), (12.0, 18.75), (19.0, 21.0)] {
                painter.circle(g.p(x, y), g.len(2.0), soft(colors.ink), ink);
            }
        }
        RibbonIcon::HouseFilter => {
            // A shield split per pale: one half in the accent colour.
            let mut outline = vec![(4.5, 3.5), (19.5, 3.5), (19.5, 11.0)];
            let curve: Vec<(f32, f32)> = (1..=8)
                .map(|i| {
                    let t = i as f32 / 8.0;
                    (19.5 - 7.5 * t, 11.0 + 9.5 * (t * PI / 2.0).sin())
                })
                .collect();
            outline.extend(curve.iter().copied());
            outline.extend(curve.iter().rev().skip(1).map(|&(x, y)| (24.0 - x, y)));
            outline.push((4.5, 11.0));
            // Left half: top edge, left side, then the curve to the tip.
            let mut half = vec![(12.0, 3.5), (4.5, 3.5), (4.5, 11.0)];
            half.extend(curve.iter().map(|&(x, y)| (24.0 - x, y)));
            painter.add(Shape::convex_polygon(
                g.pts(&half),
                soft(colors.accent).gamma_multiply(2.5),
                Stroke::NONE,
            ));
            closed(&outline, ink);
            line(&[(12.0, 3.5), (12.0, 20.5)], accent);
        }
        RibbonIcon::Modules => {
            // A 2 × 2 grid of rounded blocks; the top-right one is the
            // accent (an added module).
            for (x0, y0) in [(3.5, 3.5), (3.5, 13.0), (13.0, 13.0)] {
                painter.rect_stroke(
                    g.rect(x0, y0, x0 + 7.5, y0 + 7.5),
                    g.len(1.5),
                    ink,
                    egui::StrokeKind::Middle,
                );
            }
            painter.rect(
                g.rect(13.0, 3.5, 20.5, 11.0),
                g.len(1.5),
                soft(colors.accent).gamma_multiply(2.5),
                accent,
                egui::StrokeKind::Middle,
            );
        }
        RibbonIcon::DataPacks => {
            // A parcel: the box, an accent lid and the tape down the
            // middle, with a label line (data, not code).
            painter.rect_stroke(
                g.rect(4.5, 9.5, 19.5, 20.5),
                g.len(1.0),
                ink,
                egui::StrokeKind::Middle,
            );
            painter.rect(
                g.rect(3.5, 4.5, 20.5, 9.5),
                g.len(1.0),
                soft(colors.accent).gamma_multiply(2.5),
                accent,
                egui::StrokeKind::Middle,
            );
            line(&[(12.0, 4.5), (12.0, 9.5)], accent);
            line(&[(8.0, 13.5), (16.0, 13.5)], ink);
        }
        RibbonIcon::PrivateCopy => {
            // A page of text with a padlock over its corner: the copy has
            // its living people hidden.
            painter.rect_stroke(
                g.rect(4.5, 2.5, 16.5, 21.5),
                g.len(1.5),
                ink,
                egui::StrokeKind::Middle,
            );
            line(&[(8.0, 7.5), (13.0, 7.5)], ink);
            line(&[(8.0, 11.0), (13.0, 11.0)], ink);
            painter.rect(
                g.rect(12.0, 13.5, 20.5, 21.0),
                g.len(1.0),
                soft(colors.accent).gamma_multiply(2.5),
                accent,
                egui::StrokeKind::Middle,
            );
            line(
                &[
                    (14.0, 13.5),
                    (14.0, 10.5),
                    (16.25, 8.5),
                    (18.5, 10.5),
                    (18.5, 13.5),
                ],
                accent,
            );
        }
        RibbonIcon::HomePerson => {
            // A house outline with a star in its body: the Home Person.
            line(&[(3.5, 11.5), (12.0, 3.5), (20.5, 11.5)], ink);
            line(&[(6.0, 10.0), (6.0, 20.5), (18.0, 20.5), (18.0, 10.0)], ink);
            let star = [
                (12.0, 11.9),
                (12.88, 14.29),
                (15.42, 14.39),
                (13.43, 15.96),
                (14.12, 18.41),
                (12.0, 17.0),
                (9.88, 18.41),
                (10.57, 15.96),
                (8.58, 14.39),
                (11.12, 14.29),
            ];
            painter.add(Shape::convex_polygon(
                g.pts(&star),
                colors.accent,
                Stroke::NONE,
            ));
        }
    }
}

/// A floppy disk with its top-left corner at (`x`, `y`) on the grid.
fn floppy(painter: &Painter, g: &Grid, x: f32, y: f32, size: f32, colors: IconColors, w: f32) {
    let ink = Stroke::new(w, colors.ink);
    let k = size / 16.0;
    let at = |dx: f32, dy: f32| (x + dx * k, y + dy * k);
    let body = [
        at(0.0, 0.0),
        at(13.0, 0.0),
        at(16.0, 3.0),
        at(16.0, 16.0),
        at(0.0, 16.0),
    ];
    painter.add(Shape::closed_line(g.pts(&body), ink));
    // Metal shutter.
    let (sx0, sy0) = at(4.0, 0.0);
    let (sx1, sy1) = at(11.0, 5.0);
    painter.rect_stroke(
        g.rect(sx0, sy0, sx1, sy1),
        0.0,
        ink,
        egui::StrokeKind::Middle,
    );
    // Label.
    let (lx0, ly0) = at(3.0, 9.0);
    let (lx1, ly1) = at(13.0, 16.0);
    painter.rect_filled(g.rect(lx0, ly0, lx1, ly1), g.len(1.0), colors.accent);
}

/// Outline of a crescent moon: the part of a disc not covered by a second,
/// offset disc.
fn crescent(g: &Grid) -> Vec<Pos2> {
    let (c1, r1) = (vec2(12.0, 12.5), 8.5_f32);
    let (c2, r2) = (vec2(17.0, 8.0), 7.5_f32);
    let d = (c2 - c1).length();
    let u = (c2 - c1) / d;
    // Distance from c1 to the chord through both intersections.
    let a = (r1 * r1 - r2 * r2 + d * d) / (2.0 * d);
    let phi = u.y.atan2(u.x);
    let alpha = (a / r1).clamp(-1.0, 1.0).acos();
    let beta = ((d - a) / r2).clamp(-1.0, 1.0).acos();
    // Outer arc: the long way round c1, away from c2.
    let mut pts = g.arc(c1.x, c1.y, r1, phi + alpha, phi + TAU - alpha);
    // Inner arc: the part of c2 inside c1, back to the start.
    let psi = phi + PI;
    pts.extend(g.arc(c2.x, c2.y, r2, psi + beta, psi - beta));
    pts
}

/// Size of a design-grid point, for tests.
#[cfg(test)]
pub fn grid_point(rect: Rect, x: f32, y: f32) -> Pos2 {
    Grid::new(rect).p(x, y)
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::pos2;

    fn shapes_of(icon: RibbonIcon, rect: Rect) -> Vec<egui::epaint::ClippedShape> {
        let ctx = egui::Context::default();
        let marker = rect.expand(7.25);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let colors = IconColors {
                ink: Color32::BLACK,
                accent: Color32::GREEN,
                accent2: Color32::BLUE,
            };
            // A distinctive clip rect marks this icon's shapes.
            paint(&ui.painter().with_clip_rect(marker), rect, icon, colors);
        });
        out.textures_delta.clear();
        out.shapes
            .into_iter()
            .filter(|s| s.clip_rect == marker)
            .collect()
    }

    #[test]
    fn every_icon_paints_inside_its_rect() {
        for size in [16.0, 24.0, 32.0] {
            let rect = Rect::from_min_size(pos2(40.0, 30.0), vec2(size, size));
            for icon in RibbonIcon::ALL {
                let shapes = shapes_of(icon, rect);
                assert!(shapes.len() >= 2, "{icon:?} draws something");
                for s in &shapes {
                    let b = s.shape.visual_bounding_rect();
                    assert!(
                        rect.expand(1.5).contains_rect(b),
                        "{icon:?} at {size}px stays in its box: {b:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn grid_scales_into_a_centred_square() {
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(48.0, 24.0));
        assert_eq!(grid_point(rect, 0.0, 0.0), pos2(12.0, 0.0));
        assert_eq!(grid_point(rect, 24.0, 24.0), pos2(36.0, 24.0));
    }
}
