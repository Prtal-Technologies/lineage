use std::collections::HashMap;

use eframe::egui::{self, pos2, vec2, Rect, TextureHandle, TextureId, Vec2};
use lineage_core::portraits::PortraitStore;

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
