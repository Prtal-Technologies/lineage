use std::collections::HashMap;

use eframe::egui::{
    self, pos2, vec2, Color32, CornerRadius, Painter, Rect, Shape, Stroke, StrokeKind,
    TextureHandle, TextureId, Vec2,
};
use lineage_core::{portraits::PortraitStore, Sex};

use crate::theme::Theme;

/// Each reference names immutable bytes. Cache failed lookups too, so a
/// broken reference never turns into repeated I/O during pan or zoom.
#[derive(Default)]
pub(crate) struct ThumbnailCache(HashMap<String, Option<TextureHandle>>);

impl ThumbnailCache {
    pub fn get(
        &mut self,
        ctx: &egui::Context,
        store: &PortraitStore,
        reference: &str,
    ) -> Option<(TextureId, Vec2)> {
        let slot = match self.0.get(reference) {
            Some(cached) => cached,
            None => self.0.entry(reference.to_owned()).or_insert_with(|| {
                let rgba = store.thumbnail(reference)?;
                let size = [rgba.width() as usize, rgba.height() as usize];
                let color = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
                Some(ctx.load_texture(reference, color, egui::TextureOptions::LINEAR))
            }),
        };
        slot.as_ref().map(|t| (t.id(), t.size_vec2()))
    }

    pub fn remove(&mut self, reference: &str) {
        self.0.remove(reference);
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

/// Reserve a left rail below the home star and keep text in its own rect.
/// The crown keeps its existing right inset within the text area.
pub(crate) fn card_regions(card: Rect, zoom: f32) -> (Rect, Rect) {
    let top_left = card.left_top() + vec2(8.0, 18.0) * zoom;
    let portrait = Rect::from_min_size(top_left, vec2(44.0, 44.0) * zoom);
    let text = Rect::from_min_max(pos2(portrait.right() + 4.0 * zoom, card.top()), card.max);
    (portrait, text)
}

/// Aspect-fit a rectangular portrait into the available square.
pub(crate) fn fit_image(slot: Rect, size: Vec2) -> Rect {
    let scale = (slot.width() / size.x).min(slot.height() / size.y);
    Rect::from_center_size(slot.center(), size * scale)
}

/// Slot fill, accent border, and high-contrast glyph ink, respectively.
fn placeholder_colors(sex: Sex, theme: Theme) -> (Color32, Color32, Color32) {
    let rgb = Color32::from_rgb;
    let (light_ink, dark_ink) = match sex {
        Sex::Female => (rgb(135, 75, 99), rgb(212, 160, 181)),
        Sex::Male => (rgb(57, 95, 137), rgb(158, 188, 228)),
        Sex::Other => (rgb(50, 106, 97), rgb(138, 201, 184)),
        Sex::Unknown | Sex::Unspecified => (rgb(89, 95, 101), rgb(183, 191, 198)),
    };
    let (base, ink) = match theme {
        Theme::Light => (rgb(246, 244, 241), light_ink),
        Theme::Dark => (rgb(32, 37, 40), dark_ink),
    };
    (
        base.lerp_to_gamma(ink, 0.08),
        base.lerp_to_gamma(ink, 0.45),
        ink,
    )
}

/// Paint the same asset-free placeholder at card and Inspector scales. Shape
/// carries the distinction without relying on color or font glyph coverage.
pub(crate) fn paint_placeholder(painter: &Painter, slot: Rect, sex: Sex, theme: Theme) {
    let (fill, frame, ink) = placeholder_colors(sex, theme);
    let scale = slot.width().min(slot.height()) / 44.0;
    let point = |x, y| slot.center() + vec2(x, y) * scale;
    let stroke = Stroke::new(2.0 * scale, ink);
    painter.rect(
        slot,
        CornerRadius::same((4.0 * scale).round() as u8),
        fill,
        Stroke::new(scale, frame),
        StrokeKind::Inside,
    );

    match sex {
        Sex::Female => {
            painter.circle_stroke(point(0.0, -4.0), 6.0 * scale, stroke);
            painter.line_segment([point(0.0, 2.0), point(0.0, 12.0)], stroke);
            painter.line_segment([point(-4.0, 7.0), point(4.0, 7.0)], stroke);
        }
        Sex::Male => {
            painter.circle_stroke(point(-3.0, 3.0), 6.0 * scale, stroke);
            painter.line_segment([point(1.25, -1.25), point(10.0, -10.0)], stroke);
            painter.line(
                vec![point(4.0, -10.0), point(10.0, -10.0), point(10.0, -4.0)],
                stroke,
            );
        }
        Sex::Other => {
            painter.add(Shape::closed_line(
                vec![
                    point(0.0, -10.0),
                    point(10.0, 0.0),
                    point(0.0, 10.0),
                    point(-10.0, 0.0),
                ],
                stroke,
            ));
            painter.circle_filled(slot.center(), 2.5 * scale, ink);
        }
        Sex::Unknown | Sex::Unspecified => {
            // A vector question mark, in two curves so the hook stays smooth.
            for points in [
                [
                    point(-6.0, -5.0),
                    point(-6.0, -12.0),
                    point(6.0, -12.0),
                    point(6.0, -5.0),
                ],
                [
                    point(6.0, -5.0),
                    point(6.0, -1.0),
                    point(0.0, -1.0),
                    point(0.0, 4.0),
                ],
            ] {
                painter.add(egui::epaint::CubicBezierShape::from_points_stroke(
                    points,
                    false,
                    Color32::TRANSPARENT,
                    stroke,
                ));
            }
            painter.circle_filled(point(0.0, 9.0), 1.5 * scale, ink);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::contrast;

    #[test]
    fn portrait_placeholder_icons_have_contrast_against_their_fill() {
        for theme in [Theme::Light, Theme::Dark] {
            for sex in Sex::ALL {
                let (fill, _, ink) = placeholder_colors(sex, theme);
                assert!(contrast(ink, fill) >= 4.5, "{theme:?}/{sex:?}");
            }
        }
    }
}
