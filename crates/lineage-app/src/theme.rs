//! Light and dark colour themes for the Lineage window and tree canvas.

use eframe::egui::{self, Color32};

/// Storage key under which the chosen theme is persisted.
pub const STORAGE_KEY: &str = "lineage.theme";

/// The app's colour theme. Light is the clean default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Theme {
    #[default]
    Light,
    Dark,
}

/// Colours used to draw the tree canvas and a few accent widgets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub canvas_bg: Color32,
    pub card_fill: Color32,
    pub card_hover: Color32,
    pub card_selected: Color32,
    pub card_border: Color32,
    pub selection_stroke: Color32,
    pub text: Color32,
    pub selected_text: Color32,
    pub weak_text: Color32,
    pub connector: Color32,
    pub search_hit: Color32,
    /// Outline and connectors of the Find Relationship path.
    pub path_highlight: Color32,
    pub danger: Color32,
    pub warning: Color32,
    /// Ribbon tab bar background (always visible).
    pub ribbon_bar: Color32,
    /// Ribbon body background; the active tab shares it.
    pub ribbon_body: Color32,
    /// Subtle vertical line between ribbon groups.
    pub ribbon_divider: Color32,
    /// Small muted label under each ribbon group, and inactive tab text.
    pub ribbon_label: Color32,
    /// Underline of the active ribbon tab.
    pub ribbon_accent: Color32,
    /// House accent bars, indexed by `lineage_core::house_color_index`.
    pub house_accents: [Color32; lineage_core::HOUSE_PALETTE_LEN],
    /// The ruler crown badge on cards.
    pub crown: Color32,
    /// Outline of rulers and connectors of the succession line while the
    /// Succession highlight is on.
    pub succession: Color32,
}

/// Light house accents: the same hues the image exports use.
const fn light_house_accents() -> [Color32; lineage_core::HOUSE_PALETTE_LEN] {
    let a = lineage_core::card::HOUSE_ACCENTS_LIGHT;
    [
        hex(a[0]),
        hex(a[1]),
        hex(a[2]),
        hex(a[3]),
        hex(a[4]),
        hex(a[5]),
        hex(a[6]),
        hex(a[7]),
    ]
}

const fn hex(rgb: u32) -> Color32 {
    Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

const LIGHT: Palette = Palette {
    canvas_bg: hex(0xF7F5F0),
    card_fill: hex(0xFFFFFF),
    card_hover: hex(0xEEF5F1),
    card_selected: hex(0xD7EDE2),
    card_border: hex(0xC9C4B8),
    selection_stroke: hex(0x1D7A55),
    text: hex(0x1F2421),
    selected_text: hex(0x0F3D2B),
    weak_text: hex(0x5E625F),
    connector: hex(0x8A857A),
    search_hit: hex(0xD98E04),
    path_highlight: hex(0x2F6FDB),
    danger: hex(0xC0392B),
    warning: hex(0xA8661A),
    ribbon_bar: hex(0xECE9E2),
    ribbon_body: hex(0xFAF9F6),
    ribbon_divider: hex(0xD5D0C5),
    ribbon_label: hex(0x5E625F),
    ribbon_accent: hex(0x1D7A55),
    house_accents: light_house_accents(),
    crown: hex(lineage_core::card::CROWN_LIGHT),
    succession: hex(0x946200),
};

const DARK: Palette = Palette {
    canvas_bg: hex(0x16191B),
    card_fill: hex(0x24292C),
    card_hover: hex(0x2E3539),
    card_selected: hex(0x1F4A3A),
    card_border: hex(0x3E464B),
    selection_stroke: hex(0x4FC08D),
    text: hex(0xE8EAE6),
    selected_text: hex(0xEAFBF2),
    weak_text: hex(0xA3A9A5),
    connector: hex(0x7C8580),
    search_hit: hex(0xF0B429),
    path_highlight: hex(0x6FA8FF),
    danger: hex(0xE06C5F),
    warning: hex(0xF0B429),
    ribbon_bar: hex(0x1B1F21),
    ribbon_body: hex(0x262B2E),
    ribbon_divider: hex(0x3E464B),
    ribbon_label: hex(0xA3A9A5),
    ribbon_accent: hex(0x4FC08D),
    house_accents: [
        hex(0xEC7063),
        hex(0x5DADE2),
        hex(0x58D68D),
        hex(0xBB8FCE),
        hex(0xF5B041),
        hex(0x48C9B0),
        hex(0xE59866),
        hex(0xAEB6BF),
    ],
    crown: hex(0xF0C419),
    succession: hex(0xE8B923),
};

impl Theme {
    pub fn toggled(self) -> Self {
        match self {
            Theme::Light => Theme::Dark,
            Theme::Dark => Theme::Light,
        }
    }

    pub fn palette(self) -> &'static Palette {
        match self {
            Theme::Light => &LIGHT,
            Theme::Dark => &DARK,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Theme::Light => "Light",
            Theme::Dark => "Dark",
        }
    }

    /// Stable value written to storage.
    pub fn key(self) -> &'static str {
        match self {
            Theme::Light => "light",
            Theme::Dark => "dark",
        }
    }

    /// Parses a stored [`Theme::key`]; unknown values give `None`.
    pub fn from_key(s: &str) -> Option<Self> {
        match s.trim() {
            "light" => Some(Theme::Light),
            "dark" => Some(Theme::Dark),
            _ => None,
        }
    }

    pub fn egui_theme(self) -> egui::Theme {
        match self {
            Theme::Light => egui::Theme::Light,
            Theme::Dark => egui::Theme::Dark,
        }
    }

    /// Switches egui's widgets to this theme (overriding the system theme).
    pub fn apply(self, ctx: &egui::Context) {
        ctx.set_theme(self.egui_theme());
    }
}

/// WCAG relative luminance of an sRGB colour.
#[cfg(test)]
pub(crate) fn luminance(c: Color32) -> f64 {
    let lin = |v: u8| {
        let v = f64::from(v) / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
}

/// WCAG contrast ratio between two colours (1.0 to 21.0).
#[cfg(test)]
pub(crate) fn contrast(a: Color32, b: Color32) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_light_and_toggle_round_trips() {
        assert_eq!(Theme::default(), Theme::Light);
        assert_eq!(Theme::Light.toggled(), Theme::Dark);
        assert_eq!(Theme::Dark.toggled(), Theme::Light);
        assert_eq!(Theme::Light.toggled().toggled(), Theme::Light);
    }

    #[test]
    fn storage_key_round_trips() {
        for t in [Theme::Light, Theme::Dark] {
            assert_eq!(Theme::from_key(t.key()), Some(t));
        }
        assert_eq!(Theme::from_key(" dark\n"), Some(Theme::Dark));
        assert_eq!(Theme::from_key("sepia"), None);
        assert_eq!(Theme::from_key(""), None);
    }

    #[test]
    fn palettes_differ_and_match_their_brightness() {
        let (l, d) = (Theme::Light.palette(), Theme::Dark.palette());
        assert_ne!(l, d);
        assert!(luminance(l.canvas_bg) > 0.8, "light canvas is light");
        assert!(luminance(d.canvas_bg) < 0.05, "dark canvas is dark");
        assert!(luminance(l.text) < luminance(l.canvas_bg));
        assert!(luminance(d.text) > luminance(d.canvas_bg));
    }

    #[test]
    fn palettes_are_readable() {
        for t in [Theme::Light, Theme::Dark] {
            let p = t.palette();
            let name = t.label();
            assert!(contrast(p.text, p.card_fill) >= 7.0, "{name}: card text");
            assert!(contrast(p.text, p.card_hover) >= 7.0, "{name}: hover text");
            assert!(
                contrast(p.selected_text, p.card_selected) >= 4.5,
                "{name}: selected text"
            );
            assert!(contrast(p.weak_text, p.card_fill) >= 4.5, "{name}: dates");
            assert!(contrast(p.text, p.canvas_bg) >= 7.0, "{name}: empty state");
            assert!(contrast(p.connector, p.canvas_bg) >= 3.0, "{name}: lines");
            assert!(
                contrast(p.selection_stroke, p.canvas_bg) >= 3.0,
                "{name}: selection outline"
            );
            assert!(
                contrast(p.search_hit, p.canvas_bg) >= 2.0,
                "{name}: search outline"
            );
            assert!(
                contrast(p.path_highlight, p.canvas_bg) >= 3.0,
                "{name}: relationship path"
            );
            assert!(
                contrast(p.path_highlight, p.card_fill) >= 3.0,
                "{name}: relationship path on cards"
            );
            assert_ne!(
                p.path_highlight, p.selection_stroke,
                "{name}: path distinct"
            );
            assert_ne!(p.path_highlight, p.search_hit, "{name}: path distinct");
            assert_ne!(p.card_fill, p.card_selected, "{name}: selection visible");
            assert_ne!(p.card_fill, p.card_hover, "{name}: hover visible");
        }
    }

    #[test]
    fn house_crown_and_succession_colours_contrast_in_both_themes() {
        for t in [Theme::Light, Theme::Dark] {
            let p = t.palette();
            let name = t.label();
            for (i, c) in p.house_accents.iter().enumerate() {
                for (bg, what) in [
                    (p.card_fill, "card"),
                    (p.card_hover, "hover"),
                    (p.card_selected, "selected"),
                ] {
                    assert!(
                        contrast(*c, bg) >= 3.0,
                        "{name}: house {i} on {what} ({:.2})",
                        contrast(*c, bg)
                    );
                }
            }
            let unique: std::collections::BTreeSet<_> =
                p.house_accents.iter().map(|c| c.to_array()).collect();
            assert_eq!(unique.len(), p.house_accents.len(), "{name}: distinct");
            for bg in [p.card_fill, p.card_hover, p.card_selected] {
                assert!(contrast(p.crown, bg) >= 3.0, "{name}: crown");
            }
            assert!(
                contrast(p.succession, p.canvas_bg) >= 3.0,
                "{name}: succession line"
            );
            assert!(
                contrast(p.succession, p.card_fill) >= 2.0,
                "{name}: succession outline"
            );
            assert_ne!(p.succession, p.selection_stroke, "{name}");
            assert_ne!(p.succession, p.path_highlight, "{name}");
        }
    }

    #[test]
    fn apply_switches_egui_visuals() {
        let ctx = egui::Context::default();
        let frame = || {
            ctx.run_ui(Default::default(), |_| {})
                .textures_delta
                .clear()
        };
        Theme::Dark.apply(&ctx);
        frame();
        assert!(ctx.global_style().visuals.dark_mode);
        Theme::Light.apply(&ctx);
        frame();
        assert!(!ctx.global_style().visuals.dark_mode);
    }
}
