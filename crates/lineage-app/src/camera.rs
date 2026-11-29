//! Pan/zoom camera mapping layout (world) coordinates to screen pixels.

use eframe::egui::{pos2, vec2, Pos2, Rect, Vec2};

/// Low enough that Fit All can frame trees thousands of nodes wide.
pub const MIN_ZOOM: f32 = 0.005;
pub const MAX_ZOOM: f32 = 4.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera {
    /// World point shown at the centre of the canvas.
    pub center: Pos2,
    pub zoom: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            center: Pos2::ZERO,
            zoom: 1.0,
        }
    }
}

impl Camera {
    pub fn to_screen(self, canvas: Rect, world: Pos2) -> Pos2 {
        canvas.center() + (world - self.center) * self.zoom
    }

    pub fn to_world(self, canvas: Rect, screen: Pos2) -> Pos2 {
        self.center + (screen - canvas.center()) / self.zoom
    }

    pub fn rect_to_screen(self, canvas: Rect, r: lineage_core::Rect) -> Rect {
        let min = self.to_screen(canvas, pos2(r.x, r.y));
        Rect::from_min_size(min, vec2(r.w, r.h) * self.zoom)
    }

    /// The world rectangle the canvas shows, grown by `margin_px` screen
    /// pixels on every side (so strokes straddling the edge still draw).
    pub fn visible_world(self, canvas: Rect, margin_px: f32) -> lineage_core::Rect {
        let min = self.to_world(canvas, canvas.min - Vec2::splat(margin_px));
        let max = self.to_world(canvas, canvas.max + Vec2::splat(margin_px));
        lineage_core::Rect::new(min.x, min.y, max.x - min.x, max.y - min.y)
    }

    /// Pans by a screen-space delta (e.g. a mouse drag).
    pub fn pan_screen(&mut self, delta: Vec2) {
        self.center -= delta / self.zoom;
    }

    /// Multiplies zoom by `factor`, keeping the world point under `anchor`
    /// (in screen space) fixed.
    pub fn zoom_at(&mut self, canvas: Rect, anchor: Pos2, factor: f32) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let world = self.to_world(canvas, anchor);
        self.zoom = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        self.center = world - (anchor - canvas.center()) / self.zoom;
    }

    /// Frames `bounds` inside `canvas` with a margin, never zooming past 1.5×.
    pub fn fit(&mut self, canvas: Rect, bounds: lineage_core::Rect, margin: f32) {
        let (cx, cy) = bounds.center();
        self.center = pos2(cx, cy);
        let avail = (canvas.size() - Vec2::splat(2.0 * margin)).max(Vec2::splat(1.0));
        let zx = avail.x / bounds.w.max(1.0);
        let zy = avail.y / bounds.h.max(1.0);
        self.zoom = zx.min(zy).clamp(MIN_ZOOM, 1.5);
    }

    /// Centres on a world rectangle, zooming in if currently too far out to read.
    pub fn center_on(&mut self, r: lineage_core::Rect) {
        let (cx, cy) = r.center();
        self.center = pos2(cx, cy);
        if self.zoom < 0.6 {
            self.zoom = 1.0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn canvas() -> Rect {
        Rect::from_min_size(pos2(100.0, 50.0), vec2(800.0, 600.0))
    }

    #[test]
    fn visible_world_inverts_the_screen_mapping() {
        let cam = Camera {
            center: pos2(500.0, -200.0),
            zoom: 2.0,
        };
        let v = cam.visible_world(canvas(), 0.0);
        assert_eq!((v.x, v.y, v.w, v.h), (300.0, -350.0, 400.0, 300.0));
        let grown = cam.visible_world(canvas(), 10.0);
        assert_eq!((grown.x, grown.w), (295.0, 410.0), "margin is in pixels");
        let back = cam.rect_to_screen(canvas(), v);
        assert!((back.min - canvas().min).length() < 1e-3);
        assert!((back.max - canvas().max).length() < 1e-3);
    }

    #[test]
    fn round_trip_screen_world() {
        let cam = Camera {
            center: pos2(37.0, -12.0),
            zoom: 1.7,
        };
        let w = pos2(250.0, 400.0);
        let back = cam.to_world(canvas(), cam.to_screen(canvas(), w));
        assert!((back - w).length() < 1e-3);
    }

    #[test]
    fn zoom_keeps_anchor_fixed_and_clamps() {
        let mut cam = Camera::default();
        let anchor = pos2(300.0, 200.0);
        let before = cam.to_world(canvas(), anchor);
        cam.zoom_at(canvas(), anchor, 2.0);
        let after = cam.to_world(canvas(), anchor);
        assert!((before - after).length() < 1e-3);
        cam.zoom_at(canvas(), anchor, 1000.0);
        assert_eq!(cam.zoom, MAX_ZOOM);
        cam.zoom_at(canvas(), anchor, 0.0);
        assert_eq!(cam.zoom, MAX_ZOOM, "invalid factor ignored");
    }

    #[test]
    fn fit_contains_bounds() {
        let mut cam = Camera::default();
        let b = lineage_core::Rect::new(-500.0, 0.0, 3000.0, 900.0);
        cam.fit(canvas(), b, 20.0);
        let s = cam.rect_to_screen(canvas(), b);
        assert!(canvas().expand(0.5).contains_rect(s), "{s:?}");
    }

    #[test]
    fn fit_contains_oversized_bounds() {
        // ~700 nodes side by side: needs a zoom well below the old 0.05.
        let mut cam = Camera::default();
        let b = lineage_core::Rect::new(0.0, 0.0, 150_000.0, 3_000.0);
        cam.fit(canvas(), b, 20.0);
        assert!(cam.zoom < 0.05 && cam.zoom >= MIN_ZOOM, "{}", cam.zoom);
        let s = cam.rect_to_screen(canvas(), b);
        assert!(canvas().expand(0.5).contains_rect(s), "{s:?}");
        // Zooming out stops at the floor.
        cam.zoom_at(canvas(), canvas().center(), 1e-6);
        assert_eq!(cam.zoom, MIN_ZOOM);
    }

    #[test]
    fn pan_moves_opposite_to_world() {
        let mut cam = Camera {
            center: Pos2::ZERO,
            zoom: 2.0,
        };
        cam.pan_screen(vec2(20.0, -10.0));
        assert_eq!(cam.center, pos2(-10.0, 5.0));
    }
}
