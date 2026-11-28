//! The Lineage app icon, embedded for the window title bar, taskbar and dock.
//!
//! Generated from `packaging/icons/lineage.svg` by
//! `packaging/icons/build-icons.sh`.

use eframe::egui::IconData;

/// 256×256 RGBA PNG of the app icon.
pub const PNG: &[u8] = include_bytes!("../../../packaging/icons/lineage-256.png");

/// Decoded RGBA icon for `ViewportBuilder::with_icon`.
pub fn icon_data() -> IconData {
    eframe::icon_data::from_png_bytes(PNG).expect("embedded app icon is a valid PNG")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_is_square_rgba_with_matching_buffer() {
        let icon = icon_data();
        assert_eq!((icon.width, icon.height), (256, 256));
        assert_eq!(icon.rgba.len(), 256 * 256 * 4);
    }

    #[test]
    fn icon_has_transparent_margin_and_opaque_tile() {
        let icon = icon_data();
        let alpha = |x: u32, y: u32| icon.rgba[((y * icon.width + x) * 4 + 3) as usize];
        // macOS grid: a transparent margin around a rounded tile.
        for (x, y) in [(0, 0), (255, 0), (0, 255), (255, 255)] {
            assert_eq!(alpha(x, y), 0, "corner ({x},{y}) is transparent");
        }
        assert_eq!(alpha(128, 128), 255, "centre is opaque");
        let opaque = icon.rgba.chunks_exact(4).filter(|p| p[3] == 255).count();
        let share = opaque as f64 / f64::from(icon.width * icon.height);
        assert!((0.5..0.8).contains(&share), "tile covers {share:.2}");
    }

    #[test]
    fn icon_has_light_glyph_on_dark_tile() {
        let icon = icon_data();
        let px = |x: u32, y: u32| {
            let i = ((y * icon.width + x) * 4) as usize;
            [icon.rgba[i], icon.rgba[i + 1], icon.rgba[i + 2]]
        };
        // Parent node centre (512, 322 in the 1024 SVG) is the cream glyph.
        let glyph = px(128, 80);
        assert!(glyph.iter().all(|&c| c > 200), "glyph {glyph:?}");
        // Just inside the tile's left edge is the green background.
        let tile = px(40, 128);
        assert!(tile[1] > tile[0] && tile[1] > tile[2], "tile {tile:?}");
    }
}
