//! Export of the whole family tree as an image: SVG, PNG or PDF.
//!
//! Everything is drawn from one SVG description of the complete
//! [`TreeLayoutEngine`] layout (person cards with names and life spans,
//! partner lines and the parent→children connectors). PNG output is
//! rasterised from that SVG with `resvg`/`tiny-skia` and PDF output is a
//! single vector page produced by `svg2pdf`. All three are pure Rust, so
//! no C/C++ toolchain is needed on any platform.
//!
//! The PNG and PDF renderers draw text with an embedded font (Ubuntu
//! Light, shipped with egui, covering Latin, Greek and Cyrillic), so that
//! text looks the same on every machine. Characters it lacks (CJK, Arabic,
//! Devanagari, …) fall back to the fonts installed on the system;
//! [`missing_glyphs`] lists any character no font can draw. The SVG names a
//! font list that viewers resolve themselves.
//!
//! Output size is capped: PNGs never exceed [`PNG_MAX_SIDE`] pixels on a
//! side or [`PNG_MAX_PIXELS`] in total, and PDF pages never exceed
//! [`PDF_MAX_PAGE_PT`] points; larger trees are scaled down to fit.

use std::io;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use resvg::tiny_skia;
use resvg::usvg;
use thiserror::Error;

use crate::card::CardFeatures;
use crate::card::{
    crown_parts, CardText, CROWN_LIGHT, DATE_SIZE, HOUSE_ACCENTS_LIGHT, HOUSE_BAR_WIDTH, NAME_SIZE,
    SUBTITLE_SIZE,
};
use crate::file::write_atomic;
use crate::layout::{Rect, TreeLayout, TreeLayoutEngine};
use crate::model::house_color_index;
use crate::model::TreeDocument;

/// Blank space around the tree in SVG/PNG output, in layout units.
pub const PADDING: f32 = 40.0;
/// Preferred PNG pixels per layout unit (2× for crisp text).
pub const PNG_SCALE: f32 = 2.0;
/// Largest PNG width or height, in pixels.
pub const PNG_MAX_SIDE: u32 = 16_384;
/// Largest PNG area, in pixels (≈ 160 MiB of RGBA while rendering).
pub const PNG_MAX_PIXELS: u64 = 40_000_000;
/// Printable margin around the tree on the PDF page, in points.
pub const PDF_MARGIN_PT: f32 = 36.0;
/// Largest PDF page side, in points (the 200-inch PDF viewer limit).
pub const PDF_MAX_PAGE_PT: f32 = 14_400.0;

const FONT_STACK: &str = "Ubuntu, 'Segoe UI', 'Helvetica Neue', Arial, sans-serif";
const BACKGROUND: &str = "#ffffff";
const CARD_FILL: &str = "#f3f5f9";
const CARD_STROKE: &str = "#8e9aab";
const LINE: &str = "#5b6676";
const NAME_COLOR: &str = "#1d2430";
const DATE_COLOR: &str = "#5a6577";
const EMPTY_SIZE: (f32, f32) = (360.0, 120.0);

/// Image formats the tree can be exported to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Svg,
    Png,
    Pdf,
}

impl ExportFormat {
    pub const ALL: [ExportFormat; 3] = [ExportFormat::Svg, ExportFormat::Png, ExportFormat::Pdf];

    /// File extension without the dot.
    pub fn extension(self) -> &'static str {
        match self {
            ExportFormat::Svg => "svg",
            ExportFormat::Png => "png",
            ExportFormat::Pdf => "pdf",
        }
    }

    /// Human-readable name for file dialogs.
    pub fn label(self) -> &'static str {
        match self {
            ExportFormat::Svg => "SVG image",
            ExportFormat::Png => "PNG image",
            ExportFormat::Pdf => "PDF document",
        }
    }

    /// Format named by `path`'s extension (case-insensitive), if any.
    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        Self::ALL.into_iter().find(|f| f.extension() == ext)
    }
}

#[derive(Debug, Error)]
pub enum ExportError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("could not prepare the image: {0}")]
    Svg(String),
    #[error("could not allocate a {0}×{1} pixel image")]
    Raster(u32, u32),
    #[error("could not encode the PNG: {0}")]
    Png(String),
    #[error("could not create the PDF: {0}")]
    Pdf(String),
    #[error("unsupported export file type (use .svg, .png or .pdf)")]
    UnsupportedFormat,
}

/// What an image export draws beyond the core card content.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExportOptions {
    /// Card decorations; the app passes the ones its enabled modules
    /// provide so exports match the canvas.
    pub card: CardFeatures,
}

/// Maps layout coordinates onto the output page.
#[derive(Debug, Clone, Copy)]
struct Frame {
    page_w: f32,
    page_h: f32,
    scale: f32,
    tx: f32,
    ty: f32,
}

impl Frame {
    /// Page fitting `bounds` plus `pad` on each side at scale 1.
    fn padded(bounds: Rect, pad: f32) -> Self {
        Frame {
            page_w: bounds.w + 2.0 * pad,
            page_h: bounds.h + 2.0 * pad,
            scale: 1.0,
            tx: pad - bounds.x,
            ty: pad - bounds.y,
        }
    }
}

fn layout_of(doc: &TreeDocument) -> TreeLayout {
    TreeLayoutEngine::default().layout(doc)
}

/// Renders the complete tree as a standalone SVG document.
pub fn export_tree_svg(doc: &TreeDocument) -> String {
    svg_with(doc, ExportOptions::default())
}

fn svg_with(doc: &TreeDocument, opts: ExportOptions) -> String {
    let layout = layout_of(doc);
    let frame = if layout.nodes.is_empty() {
        empty_frame()
    } else {
        Frame::padded(layout.bounds, PADDING)
    };
    build_svg(
        doc,
        &layout,
        frame,
        &format!("font-family=\"{FONT_STACK}\""),
        opts,
    )
}

/// Renders the complete tree as PNG bytes, at [`PNG_SCALE`] pixels per
/// layout unit or less if needed to respect the size caps.
pub fn export_tree_png(doc: &TreeDocument) -> Result<Vec<u8>, ExportError> {
    png_with(doc, ExportOptions::default())
}

fn png_with(doc: &TreeDocument, opts: ExportOptions) -> Result<Vec<u8>, ExportError> {
    let layout = layout_of(doc);
    let frame = if layout.nodes.is_empty() {
        empty_frame()
    } else {
        Frame::padded(layout.bounds, PADDING)
    };
    let tree = parse_svg(&build_svg(doc, &layout, frame, &fonts().attrs, opts))?;
    let (w, h, scale) = png_size(frame.page_w, frame.page_h);
    let mut pixmap = tiny_skia::Pixmap::new(w, h).ok_or(ExportError::Raster(w, h))?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    pixmap
        .encode_png()
        .map_err(|e| ExportError::Png(e.to_string()))
}

/// Renders the complete tree as a single-page vector PDF whose page fits
/// the tree plus a [`PDF_MARGIN_PT`] margin (scaled down if the page would
/// exceed [`PDF_MAX_PAGE_PT`]).
pub fn export_tree_pdf(doc: &TreeDocument) -> Result<Vec<u8>, ExportError> {
    pdf_with(doc, ExportOptions::default())
}

fn pdf_with(doc: &TreeDocument, opts: ExportOptions) -> Result<Vec<u8>, ExportError> {
    let layout = layout_of(doc);
    let frame = if layout.nodes.is_empty() {
        empty_frame()
    } else {
        pdf_frame(layout.bounds)
    };
    let tree = parse_svg(&build_svg(doc, &layout, frame, &fonts().attrs, opts))?;
    svg2pdf::to_pdf(
        &tree,
        svg2pdf::ConversionOptions::default(),
        svg2pdf::PageOptions { dpi: 72.0 },
    )
    .map_err(|e| ExportError::Pdf(e.to_string()))
}

/// Renders `doc` in `format`.
pub fn export_tree(doc: &TreeDocument, format: ExportFormat) -> Result<Vec<u8>, ExportError> {
    export_tree_with(doc, format, ExportOptions::default())
}

/// Renders `doc` in `format` with `opts`.
pub fn export_tree_with(
    doc: &TreeDocument,
    format: ExportFormat,
    opts: ExportOptions,
) -> Result<Vec<u8>, ExportError> {
    match format {
        ExportFormat::Svg => Ok(svg_with(doc, opts).into_bytes()),
        ExportFormat::Png => png_with(doc, opts),
        ExportFormat::Pdf => pdf_with(doc, opts),
    }
}

/// Renders `doc` in the format named by `path`'s extension and writes it
/// atomically (temporary file + rename), so a failed export never leaves
/// a truncated file behind. Returns the format written.
pub fn save_tree_export(doc: &TreeDocument, path: &Path) -> Result<ExportFormat, ExportError> {
    save_tree_export_with(doc, path, ExportOptions::default())
}

/// [`save_tree_export`] with `opts`.
pub fn save_tree_export_with(
    doc: &TreeDocument,
    path: &Path,
    opts: ExportOptions,
) -> Result<ExportFormat, ExportError> {
    let format = ExportFormat::from_path(path).ok_or(ExportError::UnsupportedFormat)?;
    let bytes = export_tree_with(doc, format, opts)?;
    write_atomic(path, &bytes)?;
    Ok(format)
}

fn empty_frame() -> Frame {
    Frame {
        page_w: EMPTY_SIZE.0,
        page_h: EMPTY_SIZE.1,
        scale: 1.0,
        tx: 0.0,
        ty: 0.0,
    }
}

/// Pixel size and scale for a page of `w`×`h` layout units.
fn png_size(w: f32, h: f32) -> (u32, u32, f32) {
    let (w, h) = (f64::from(w.max(1.0)), f64::from(h.max(1.0)));
    let side = f64::from(PNG_MAX_SIDE);
    let scale = f64::from(PNG_SCALE)
        .min(side / w)
        .min(side / h)
        .min((PNG_MAX_PIXELS as f64 / (w * h)).sqrt());
    // Floor (not round) so the caps hold exactly.
    let px = |v: f64| ((v * scale).floor() as u32).clamp(1, PNG_MAX_SIDE);
    (px(w), px(h), scale as f32)
}

fn pdf_frame(bounds: Rect) -> Frame {
    let room = PDF_MAX_PAGE_PT - 2.0 * PDF_MARGIN_PT;
    let scale = 1.0f32
        .min(room / bounds.w.max(1.0))
        .min(room / bounds.h.max(1.0));
    Frame {
        page_w: bounds.w * scale + 2.0 * PDF_MARGIN_PT,
        page_h: bounds.h * scale + 2.0 * PDF_MARGIN_PT,
        scale,
        tx: PDF_MARGIN_PT - bounds.x * scale,
        ty: PDF_MARGIN_PT - bounds.y * scale,
    }
}

/// Font setup shared by the PNG and PDF renderers.
struct Fonts {
    options: usvg::Options<'static>,
    /// `font-family`/`font-weight` attributes selecting the embedded face.
    attrs: String,
    /// The embedded face, used first for every character.
    primary: Option<usvg::fontdb::ID>,
}

/// The embedded face first (so Latin text is identical everywhere), then
/// the system's fonts as per-character fallbacks for other scripts.
fn fonts() -> &'static Fonts {
    static FONTS: OnceLock<Fonts> = OnceLock::new();
    FONTS.get_or_init(|| {
        let mut db = usvg::fontdb::Database::new();
        db.load_font_source(usvg::fontdb::Source::Binary(Arc::new(
            epaint_default_fonts::UBUNTU_LIGHT,
        )));
        let primary = db.faces().next().map(|f| f.id);
        let (family, weight) = db
            .faces()
            .next()
            .and_then(|f| Some((f.families.first()?.0.clone(), f.weight.0)))
            .unwrap_or_else(|| ("Ubuntu".into(), 300));
        db.load_system_fonts();
        db.set_sans_serif_family(family.clone());
        db.set_serif_family(family.clone());
        db.set_monospace_family(family.clone());
        db.set_cursive_family(family.clone());
        db.set_fantasy_family(family.clone());
        let attrs = format!(
            "font-family=\"&apos;{}&apos;\" font-weight=\"{weight}\"",
            xml_escape(&family)
        );
        Fonts {
            options: usvg::Options {
                font_family: family,
                fontdb: Arc::new(db),
                font_resolver: usvg::FontResolver {
                    select_font: usvg::FontResolver::default_font_selector(),
                    select_fallback: Box::new(|c, used, db| {
                        select_fallback(db, c, used, &is_placeholder_font)
                    }),
                },
                ..usvg::Options::default()
            },
            attrs,
            primary,
        }
    })
}

/// Measures card text with the export fonts: the sum of each
/// character's horizontal advance in the face the renderer draws it with
/// (the embedded face, else the same per-character fallback). Kerning
/// only ever tightens Latin text, so this never under-estimates it.
#[derive(Default)]
pub(crate) struct GlyphMeasure {
    /// Advance of each character seen so far, in ems.
    advances: std::collections::HashMap<char, f32>,
}

impl GlyphMeasure {
    pub(crate) fn width(&mut self, text: &str, size: f32) -> f32 {
        text.chars().map(|c| self.advance(c)).sum::<f32>() * size
    }

    fn advance(&mut self, c: char) -> f32 {
        *self.advances.entry(c).or_insert_with(|| {
            let fonts = fonts();
            let db = &fonts.options.fontdb;
            let Some(primary) = fonts.primary else {
                return 0.6; // no fonts at all: a generous guess
            };
            let face = if face_has_char(db, primary, c) {
                primary
            } else {
                select_fallback(db, c, &[primary], &is_placeholder_font).unwrap_or(primary)
            };
            face_advance(db, face, c).unwrap_or(0.6)
        })
    }
}

/// Horizontal advance of `c` (or `.notdef` when the face lacks it) in ems.
fn face_advance(db: &usvg::fontdb::Database, id: usvg::fontdb::ID, c: char) -> Option<f32> {
    db.with_face_data(id, |data, index| {
        let face = ttf_parser::Face::parse(data, index).ok()?;
        let glyph = face.glyph_index(c).unwrap_or(ttf_parser::GlyphId(0));
        let adv = face.glyph_hor_advance(glyph)?;
        Some(f32::from(adv) / f32::from(face.units_per_em()))
    })
    .flatten()
}

fn parse_svg(svg: &str) -> Result<usvg::Tree, ExportError> {
    usvg::Tree::from_str(svg, &fonts().options).map_err(|e| ExportError::Svg(e.to_string()))
}

/// Characters shown on the tree's cards that no available font (embedded
/// or installed) can draw, ascending. PNG and PDF exports show these as
/// empty boxes; the SVG leaves them to the viewer's fonts.
pub fn missing_glyphs(doc: &TreeDocument) -> Vec<char> {
    missing_glyphs_with(doc, ExportOptions::default())
}

/// [`missing_glyphs`] for an export with `opts` (hidden lines do not
/// count).
pub fn missing_glyphs_with(doc: &TreeDocument, opts: ExportOptions) -> Vec<char> {
    let db = &fonts().options.fontdb;
    let mut chars = std::collections::BTreeSet::new();
    for text in card_texts(doc, opts.card) {
        chars.extend(
            text.name
                .chars()
                .chain(text.dates.iter().flat_map(|d| d.chars()))
                .chain(text.subtitle.iter().flat_map(|d| d.chars())),
        );
    }
    chars
        .into_iter()
        .filter(|c| !c.is_whitespace() && !c.is_control())
        .filter(|&c| {
            !db.faces()
                .any(|f| !is_placeholder_font(f) && face_has_char(db, f.id, c))
        })
        .collect()
}

fn face_has_char(db: &usvg::fontdb::Database, id: usvg::fontdb::ID, c: char) -> bool {
    db.with_face_data(id, |data, index| {
        ttf_parser::Face::parse(data, index)
            .ok()
            .and_then(|face| face.glyph_index(c))
            .is_some()
    })
    .unwrap_or(false)
}

/// Per-character fallback for text shaping: the first face, in database
/// order, that is not already in use, is not a placeholder (`skip`), is
/// stylistically compatible with the primary face and has a glyph for `c`.
/// Mirrors usvg's default selector plus the placeholder filter, so the
/// renderer and [`missing_glyphs`] agree on what counts as covered.
fn select_fallback(
    db: &usvg::fontdb::Database,
    c: char,
    used: &[usvg::fontdb::ID],
    skip: &dyn Fn(&usvg::fontdb::FaceInfo) -> bool,
) -> Option<usvg::fontdb::ID> {
    let base = used.first().and_then(|id| db.face(*id));
    db.faces()
        .filter(|f| !used.contains(&f.id) && !skip(f))
        .filter(|f| {
            // Same leniency as usvg: reject only faces differing in all three.
            base.is_none_or(|b| {
                b.style == f.style || b.weight == f.weight || b.stretch == f.stretch
            })
        })
        .find(|f| face_has_char(db, f.id, c))
        .map(|f| f.id)
}

/// Catch-all / hex-box fonts (macOS ".LastResort", GNU "Unifont" and its
/// "Unifont Sample" / regional variants, SIL "Unicode BMP Fallback", and
/// "Adobe Blank") map unassigned code points to placeholder boxes or blank
/// glyphs, so they do not count as covering a character.
fn is_placeholder_font(face: &usvg::fontdb::FaceInfo) -> bool {
    face.families
        .iter()
        .any(|(name, _)| is_placeholder_family(name))
}

fn is_placeholder_family(name: &str) -> bool {
    let n: String = name
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    n == "lastresort"
        || n.starts_with("unifont")
        || n == "unicodebmpfallback"
        || n == "unicodebmpfallbacksil"
        || n == "adobeblank"
}

/// The name and date lines of every card.
fn card_texts(doc: &TreeDocument, features: CardFeatures) -> impl Iterator<Item = CardText> + '_ {
    let w = TreeLayoutEngine::default().config.node_width;
    let mut m = GlyphMeasure::default();
    doc.people()
        .map(move |p| CardText::with_features(p, w, &mut |t, size| m.width(t, size), features))
}

/// Number formatting for SVG geometry: at most two decimals, no `-0`.
fn num(v: f32) -> String {
    num_prec(v, 2)
}

/// Number formatting for transforms, where scales can be tiny: the
/// shortest decimal that round-trips to the same `f32` (Rust's `Display`
/// never uses exponent notation, which SVG number syntax would also allow).
fn num_exact(v: f32) -> String {
    if v == 0.0 {
        "0".to_owned()
    } else {
        format!("{v}")
    }
}

fn num_prec(v: f32, decimals: usize) -> String {
    let s = format!("{:.*}", decimals, f64::from(v));
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" || s.is_empty() {
        "0".to_owned()
    } else {
        s.to_owned()
    }
}

/// Escapes text for XML content and attribute values, dropping characters
/// XML 1.0 cannot represent at all.
fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' | '\n' | '\r' => out.push(' '),
            c if (c as u32) < 0x20 || c == '\u{FFFE}' || c == '\u{FFFF}' => {}
            c => out.push(c),
        }
    }
    out
}

fn line(out: &mut String, (x1, y1): (f32, f32), (x2, y2): (f32, f32)) {
    out.push_str(&format!(
        "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\"/>\n",
        num(x1),
        num(y1),
        num(x2),
        num(y2)
    ));
}

/// `font` is the attribute text selecting the typeface for all text.
fn build_svg(
    doc: &TreeDocument,
    layout: &TreeLayout,
    frame: Frame,
    font: &str,
    opts: ExportOptions,
) -> String {
    let dynasty = opts.card.dynasty;
    let (pw, ph) = (num(frame.page_w), num(frame.page_h));
    let mut s = String::new();
    s.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    s.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" version=\"1.1\" \
         width=\"{pw}\" height=\"{ph}\" viewBox=\"0 0 {pw} {ph}\">\n"
    ));
    s.push_str(&format!(
        "<title>Family tree ({} {})</title>\n",
        doc.len(),
        if doc.len() == 1 { "person" } else { "people" }
    ));
    s.push_str(&format!(
        "<rect x=\"0\" y=\"0\" width=\"{pw}\" height=\"{ph}\" fill=\"{BACKGROUND}\"/>\n"
    ));

    if layout.nodes.is_empty() {
        s.push_str(&format!(
            "<text x=\"{}\" y=\"{}\" {font} font-size=\"16\" \
             fill=\"{DATE_COLOR}\" text-anchor=\"middle\">This tree is empty</text>\n",
            num(frame.page_w / 2.0),
            num(frame.page_h / 2.0 + 5.5)
        ));
        s.push_str("</svg>\n");
        return s;
    }

    s.push_str(&format!(
        "<g id=\"tree\" transform=\"matrix({} 0 0 {} {} {})\">\n",
        num_exact(frame.scale),
        num_exact(frame.scale),
        num_exact(frame.tx),
        num_exact(frame.ty)
    ));

    // Connectors first so cards sit on top of them.
    s.push_str(&format!(
        "<g id=\"partners\" stroke=\"{LINE}\" stroke-width=\"1.5\" stroke-linecap=\"round\" fill=\"none\">\n"
    ));
    for (a, b) in doc.partner_links() {
        let (Some(ra), Some(rb)) = (layout.rect(a), layout.rect(b)) else {
            continue;
        };
        let (l, r) = if ra.center().0 <= rb.center().0 {
            (ra, rb)
        } else {
            (rb, ra)
        };
        if (ra.center().1 - rb.center().1).abs() < 0.5 {
            let y = l.center().1;
            line(&mut s, (l.right(), y), (r.x, y));
        } else {
            line(&mut s, l.center(), r.center());
        }
    }
    s.push_str("</g>\n");

    s.push_str(&format!(
        "<g id=\"descent\" stroke=\"{LINE}\" stroke-width=\"1.5\" stroke-linecap=\"round\" stroke-linejoin=\"round\" fill=\"none\">\n"
    ));
    for j in &layout.junctions {
        let tops: Vec<(f32, f32)> = j
            .children
            .iter()
            .filter_map(|c| layout.rect(*c))
            .map(|r| (r.center().0, r.y))
            .collect();
        let (lo, hi) = j
            .drops
            .iter()
            .chain(&tops)
            .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), p| {
                (lo.min(p.0), hi.max(p.0))
            });
        if !lo.is_finite() {
            continue;
        }
        // One path per connector so overlapping segments join seamlessly.
        let bus = num(j.bus_y);
        let mut d = String::new();
        for &(x, y) in &j.drops {
            d.push_str(&format!("M{} {}V{bus}", num(x), num(y)));
        }
        if hi > lo {
            d.push_str(&format!("M{} {bus}H{}", num(lo), num(hi)));
        }
        for &(x, y) in &tops {
            d.push_str(&format!("M{} {bus}V{}", num(x), num(y)));
        }
        s.push_str(&format!("<path d=\"{d}\"/>\n"));
    }
    s.push_str("</g>\n");

    s.push_str(&format!(
        "<g id=\"people\" {font} text-anchor=\"middle\">\n"
    ));
    let mut measure = GlyphMeasure::default();
    for person in doc.people() {
        let Some(r) = layout.rect(person.id) else {
            continue;
        };
        let (cx, cy) = r.center();
        let id = person.id.0;
        let card = format!(
            "x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" rx=\"8\"",
            num(r.x + 0.5),
            num(r.y + 0.5),
            num(r.w - 1.0),
            num(r.h - 1.0)
        );
        // Text is clipped to the card, so a viewer substituting a wider
        // font for the SVG's font list still never draws outside it.
        s.push_str(&format!(
            "<g id=\"person-{id}\">\n<rect {card} fill=\"{CARD_FILL}\" \
             stroke=\"{CARD_STROKE}\" stroke-width=\"1\"/>\n\
             <clipPath id=\"card-clip-{id}\"><rect {card}/></clipPath>\n\
             <g clip-path=\"url(#card-clip-{id})\">\n"
        ));
        if let Some(i) = house_color_index(&person.data.house).filter(|_| dynasty) {
            s.push_str(&format!(
                "<rect class=\"house-bar\" x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"#{:06x}\"/>\n",
                num(r.x + 0.5),
                num(r.y + 0.5),
                num(HOUSE_BAR_WIDTH),
                num(r.h - 1.0),
                HOUSE_ACCENTS_LIGHT[i]
            ));
        }
        if dynasty && person.data.is_ruler {
            s.push_str(&format!(
                "<g class=\"ruler-crown\" fill=\"#{CROWN_LIGHT:06x}\">\n"
            ));
            for part in crown_parts(r.right(), r.y) {
                let pts: Vec<String> = part
                    .iter()
                    .map(|&(x, y)| format!("{},{}", num(x), num(y)))
                    .collect();
                s.push_str(&format!("<polygon points=\"{}\"/>\n", pts.join(" ")));
            }
            s.push_str("</g>\n");
        }
        let text = CardText::with_features(
            person,
            r.w,
            &mut |t, size| measure.width(t, size),
            opts.card,
        );
        // Baselines placed so each line's x-height is centred on its slot.
        s.push_str(&format!(
            "<text x=\"{}\" y=\"{}\" font-size=\"{}\" fill=\"{NAME_COLOR}\">{}</text>\n",
            num(cx),
            num(cy + text.name_offset() + NAME_SIZE * 0.35),
            num(NAME_SIZE),
            xml_escape(&text.name)
        ));
        if let Some(sub) = &text.subtitle {
            s.push_str(&format!(
                "<text x=\"{}\" y=\"{}\" font-size=\"{}\" fill=\"{DATE_COLOR}\">{}</text>\n",
                num(cx),
                num(cy + text.subtitle_offset() + SUBTITLE_SIZE * 0.35),
                num(SUBTITLE_SIZE),
                xml_escape(sub)
            ));
        }
        for (line, dy) in text.dates.iter().zip(text.date_offsets()) {
            s.push_str(&format!(
                "<text x=\"{}\" y=\"{}\" font-size=\"{}\" fill=\"{DATE_COLOR}\">{}</text>\n",
                num(cx),
                num(cy + dy + DATE_SIZE * 0.35),
                num(DATE_SIZE),
                xml_escape(line)
            ));
        }
        s.push_str("</g>\n</g>\n");
    }
    s.push_str("</g>\n</g>\n</svg>\n");
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::LayoutConfig;
    use crate::model::PersonData;

    fn person(name: &str, birth: &str, death: &str) -> PersonData {
        PersonData {
            name: name.into(),
            birth: birth.into(),
            death: death.into(),
            ..PersonData::default()
        }
    }

    /// Three generations: a couple, two children (one partnered), a grandchild.
    fn family() -> TreeDocument {
        let mut d = TreeDocument::new();
        let a = d
            .add_person(person("Ada <Lovelace> & \"Co\"", "1815", "1852"))
            .unwrap();
        let b = d
            .add_partner(a, person("William 'King'", "1805", ""))
            .unwrap();
        let c = d
            .add_child_with(a, Some(b), person("Byron", "1836", "1862"))
            .unwrap();
        let _ = d
            .add_child_with(a, Some(b), person("Annabella", "1837", ""))
            .unwrap();
        let e = d.add_partner(c, person("Emily", "", "1900")).unwrap();
        d.add_child_with(c, Some(e), person("Grandchild", "", ""))
            .unwrap();
        d
    }

    fn doc_of(n: usize) -> TreeDocument {
        let mut d = TreeDocument::new();
        for i in 0..n {
            d.add_person(PersonData::named(format!("P{i}"))).unwrap();
        }
        d
    }

    fn parses(svg: &str) -> roxml::Document<'_> {
        roxml::Document::parse(svg).unwrap_or_else(|e| panic!("invalid XML: {e}\n{svg}"))
    }

    use usvg::roxmltree as roxml;

    fn png_dims(png: &[u8]) -> (u32, u32) {
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n", "PNG signature");
        assert_eq!(&png[12..16], b"IHDR");
        let be = |i: usize| u32::from_be_bytes(png[i..i + 4].try_into().unwrap());
        (be(16), be(20))
    }

    fn assert_pdf(pdf: &[u8]) {
        assert!(pdf.starts_with(b"%PDF-"), "PDF header");
        let tail = String::from_utf8_lossy(&pdf[pdf.len().saturating_sub(32)..]);
        assert!(tail.trim_end().ends_with("%%EOF"), "PDF trailer: {tail:?}");
    }

    /// The PDF's /MediaBox as (width, height).
    fn media_box(pdf: &[u8]) -> (f32, f32) {
        let text = String::from_utf8_lossy(pdf);
        let i = text.find("/MediaBox").expect("MediaBox");
        let rest = &text[i..];
        let (open, close) = (rest.find('[').unwrap(), rest.find(']').unwrap());
        let v: Vec<f32> = rest[open + 1..close]
            .split_whitespace()
            .map(|n| n.parse().unwrap())
            .collect();
        (v[2] - v[0], v[3] - v[1])
    }

    #[test]
    fn svg_is_valid_xml_with_every_person_and_connector() {
        let d = family();
        let svg = export_tree_svg(&d);
        let xml = parses(&svg);
        let root = xml.root_element();
        assert_eq!(root.tag_name().name(), "svg");
        let w: f32 = root.attribute("width").unwrap().parse().unwrap();
        let h: f32 = root.attribute("height").unwrap().parse().unwrap();
        let bounds = layout_of(&d).bounds;
        assert_eq!(w, bounds.w + 2.0 * PADDING);
        assert_eq!(h, bounds.h + 2.0 * PADDING);

        let cards = xml
            .descendants()
            .filter(|n| n.attribute("id").is_some_and(|i| i.starts_with("person-")))
            .count();
        assert_eq!(cards, d.len());
        let texts: Vec<String> = xml
            .descendants()
            .filter(|n| n.has_tag_name("text"))
            .filter_map(|n| n.text().map(str::to_owned))
            .collect();
        assert!(texts.contains(&"Ada <Lovelace> & \"Co\"".to_string()));
        assert!(texts.contains(&"William 'King'".to_string()));
        assert!(texts.contains(&"1815 – 1852".to_string()));
        assert!(texts.contains(&"b. 1805".to_string()));
        assert!(texts.contains(&"d. 1900".to_string()));

        let group = |id: &str| {
            xml.descendants()
                .find(|n| n.attribute("id") == Some(id))
                .unwrap()
        };
        let partner_lines = group("partners")
            .children()
            .filter(|n| n.has_tag_name("line"))
            .count();
        assert_eq!(partner_lines, 2);
        // One path per junction: (drop + bus + 2 children), and (drop + child)
        // for the lone grandchild centred under its parents (no bus needed).
        let paths: Vec<&str> = group("descent")
            .children()
            .filter(|n| n.has_tag_name("path"))
            .map(|n| n.attribute("d").unwrap())
            .collect();
        assert_eq!(paths.len(), layout_of(&d).junctions.len());
        assert_eq!(paths.len(), 2);
        let moves: usize = paths.iter().map(|p| p.matches('M').count()).sum();
        assert_eq!(moves, 4 + 2);
        // Escaped in the source, not raw.
        assert!(svg.contains("Ada &lt;Lovelace&gt; &amp; &quot;Co&quot;"));
        assert!(svg.contains("William &apos;King&apos;"));
    }

    #[test]
    fn svg_drops_characters_xml_cannot_hold() {
        let mut d = TreeDocument::new();
        d.add_person(person("A\u{0}B\u{1b}C\tD\nE", "", ""))
            .unwrap();
        let svg = export_tree_svg(&d);
        let xml = parses(&svg);
        assert!(xml
            .descendants()
            .any(|n| n.has_tag_name("text") && n.text() == Some("ABC D E")));
        assert_eq!(xml_escape("<&>\"'"), "&lt;&amp;&gt;&quot;&apos;");
    }

    #[test]
    fn long_names_are_truncated_to_fit_the_card() {
        let mut d = TreeDocument::new();
        d.add_person(PersonData::named("x".repeat(200))).unwrap();
        let svg = export_tree_svg(&d);
        let name = parses(&svg)
            .descendants()
            .find(|n| n.has_tag_name("text"))
            .and_then(|n| n.text().map(str::to_owned))
            .unwrap();
        assert!(
            name.ends_with('…') && name.starts_with("xxxxxxxxxx"),
            "{name}"
        );
        let room = crate::card::text_room(LayoutConfig::default().node_width);
        let w = GlyphMeasure::default().width(&name, NAME_SIZE);
        assert!(
            w <= room && w > room - 10.0,
            "{name} is {w} wide, room {room}"
        );
    }

    #[test]
    fn empty_tree_exports_in_every_format() {
        let d = TreeDocument::new();
        let svg = export_tree_svg(&d);
        let xml = parses(&svg);
        assert!(xml
            .descendants()
            .any(|n| n.text() == Some("This tree is empty")));

        let png = export_tree_png(&d).unwrap();
        let (w, h) = png_dims(&png);
        assert_eq!(
            (w, h),
            (
                (EMPTY_SIZE.0 * PNG_SCALE) as u32,
                (EMPTY_SIZE.1 * PNG_SCALE) as u32
            )
        );
        let pdf = export_tree_pdf(&d).unwrap();
        assert_pdf(&pdf);
    }

    #[test]
    fn png_has_signature_and_full_tree_dimensions() {
        let d = family();
        let png = export_tree_png(&d).unwrap();
        let (w, h) = png_dims(&png);
        let b = layout_of(&d).bounds;
        assert_eq!(w, ((b.w + 2.0 * PADDING) * PNG_SCALE) as u32);
        assert_eq!(h, ((b.h + 2.0 * PADDING) * PNG_SCALE) as u32);
        assert!(w > 0 && h > 0);
    }

    #[test]
    fn png_actually_draws_cards_and_text() {
        let tree = parse_svg(&export_tree_svg(&family())).unwrap();
        // Text was shaped with the embedded font rather than silently dropped.
        let mut text_nodes = 0;
        fn walk(g: &usvg::Group, n: &mut usize) {
            for c in g.children() {
                match c {
                    usvg::Node::Group(g) => walk(g, n),
                    usvg::Node::Text(t) => {
                        assert!(!t.flattened().children().is_empty(), "glyphs rendered");
                        *n += 1;
                    }
                    _ => {}
                }
            }
        }
        walk(tree.root(), &mut text_nodes);
        assert!(text_nodes >= 6);

        let size = tree.size().to_int_size();
        let mut pixmap = tiny_skia::Pixmap::new(size.width(), size.height()).unwrap();
        resvg::render(&tree, tiny_skia::Transform::default(), &mut pixmap.as_mut());
        let distinct: std::collections::BTreeSet<[u8; 4]> = pixmap
            .pixels()
            .iter()
            .map(|p| [p.red(), p.green(), p.blue(), p.alpha()])
            .collect();
        assert!(distinct.len() > 4, "more than a blank page");
    }

    #[test]
    fn pdf_has_header_trailer_and_page_with_margins() {
        let d = family();
        let pdf = export_tree_pdf(&d).unwrap();
        assert_pdf(&pdf);
        let b = layout_of(&d).bounds;
        let (w, h) = media_box(&pdf);
        assert!((w - (b.w + 2.0 * PDF_MARGIN_PT)).abs() < 0.5, "{w}");
        assert!((h - (b.h + 2.0 * PDF_MARGIN_PT)).abs() < 0.5, "{h}");
    }

    #[test]
    fn oversized_tree_is_capped() {
        // 2000 unrelated people in one row: ~440k layout units wide.
        let d = doc_of(2000);
        let b = layout_of(&d).bounds;
        assert!(b.w > PNG_MAX_SIDE as f32 * 10.0);

        let (w, h) = png_dims(&export_tree_png(&d).unwrap());
        assert!(w <= PNG_MAX_SIDE && h <= PNG_MAX_SIDE, "{w}×{h}");
        assert!(u64::from(w) * u64::from(h) <= PNG_MAX_PIXELS);
        assert!(w > h && h >= 1);

        let pdf = export_tree_pdf(&d).unwrap();
        assert_pdf(&pdf);
        let (pw, ph) = media_box(&pdf);
        assert!(
            pw <= PDF_MAX_PAGE_PT + 0.5 && ph <= PDF_MAX_PAGE_PT + 0.5,
            "{pw}×{ph}"
        );
    }

    #[test]
    fn png_size_respects_both_caps() {
        assert_eq!(png_size(100.0, 50.0), (200, 100, 2.0));
        let (w, h, _) = png_size(1e6, 10.0);
        assert_eq!(w, PNG_MAX_SIDE);
        assert!(h >= 1);
        let (w, h, _) = png_size(10_000.0, 10_000.0);
        assert!(u64::from(w) * u64::from(h) <= PNG_MAX_PIXELS);
        assert!(w <= PNG_MAX_SIDE && h <= PNG_MAX_SIDE);
        assert_eq!(png_size(0.0, 0.0).0, 2);
    }

    #[test]
    fn format_from_path_is_case_insensitive() {
        assert_eq!(
            ExportFormat::from_path(Path::new("a/Tree.SVG")),
            Some(ExportFormat::Svg)
        );
        assert_eq!(
            ExportFormat::from_path(Path::new("t.png")),
            Some(ExportFormat::Png)
        );
        assert_eq!(
            ExportFormat::from_path(Path::new("t.Pdf")),
            Some(ExportFormat::Pdf)
        );
        assert_eq!(ExportFormat::from_path(Path::new("t.ged")), None);
        assert_eq!(ExportFormat::from_path(Path::new("noext")), None);
    }

    #[test]
    fn save_writes_each_format_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let d = family();
        for f in ExportFormat::ALL {
            let path = dir.path().join(format!("tree.{}", f.extension()));
            assert_eq!(save_tree_export(&d, &path).unwrap(), f);
            let bytes = std::fs::read(&path).unwrap();
            match f {
                ExportFormat::Svg => drop(parses(std::str::from_utf8(&bytes).unwrap())),
                ExportFormat::Png => drop(png_dims(&bytes)),
                ExportFormat::Pdf => assert_pdf(&bytes),
            }
            // Overwriting works and leaves no temporary files behind.
            save_tree_export(&d, &path).unwrap();
        }
        let mut names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["tree.pdf", "tree.png", "tree.svg"]);

        assert!(matches!(
            save_tree_export(&d, &dir.path().join("tree.ged")),
            Err(ExportError::UnsupportedFormat)
        ));
        assert!(matches!(
            save_tree_export(&d, Path::new("/definitely/not/here/t.svg")),
            Err(ExportError::Io(_))
        ));
    }

    #[test]
    fn output_is_deterministic() {
        let d = family();
        assert_eq!(export_tree_svg(&d), export_tree_svg(&d));
        assert_eq!(export_tree_png(&d).unwrap(), export_tree_png(&d).unwrap());
    }

    #[test]
    fn num_formats_compactly() {
        assert_eq!(num(1.0), "1");
        assert_eq!(num(1.5), "1.5");
        assert_eq!(num(-0.001), "0");
        assert_eq!(num(2.126), "2.13");
        assert_eq!(num_exact(0.003256), "0.003256");
        assert_eq!(num_exact(-0.0), "0");
        assert_eq!(num_exact(-1234.5), "-1234.5");
        for v in [
            3.2563e-3f32,
            1.0e-9,
            7.123_457e-4,
            12_345.679,
            -98_765.43,
            0.1,
        ] {
            let s = num_exact(v);
            assert!(!s.contains('e'), "{s}");
            assert_eq!(s.parse::<f32>().unwrap(), v, "{s} round-trips");
        }
    }

    /// Parses the SVG fed to the PDF renderer and returns the page size and
    /// the absolute bounds of the drawn cards.
    fn pdf_svg_geometry(d: &TreeDocument) -> ((f32, f32), usvg::Rect) {
        let layout = layout_of(d);
        let frame = pdf_frame(layout.bounds);
        let svg = build_svg(d, &layout, frame, &fonts().attrs, ExportOptions::default());
        let tree = parse_svg(&svg).unwrap();
        let people = tree.node_by_id("people").expect("people group");
        let b = people.abs_bounding_box();
        ((tree.size().width(), tree.size().height()), b)
    }

    #[test]
    fn oversized_pdf_content_fills_the_page_inside_the_margins() {
        // ~440k units wide: the PDF scale is ~0.03, which two-decimal
        // rounding would distort by several percent.
        let d = doc_of(2000);
        let ((pw, ph), b) = pdf_svg_geometry(&d);
        assert!(pw <= PDF_MAX_PAGE_PT + 0.01, "{pw}");
        let tol = 1.0;
        assert!((b.left() - PDF_MARGIN_PT).abs() < tol, "left {}", b.left());
        assert!((b.top() - PDF_MARGIN_PT).abs() < tol, "top {}", b.top());
        assert!(
            (b.right() - (pw - PDF_MARGIN_PT)).abs() < tol,
            "right {} vs {pw}",
            b.right()
        );
        assert!(
            (b.bottom() - (ph - PDF_MARGIN_PT)).abs() < tol,
            "bottom {} vs {ph}",
            b.bottom()
        );

        // A tree needing a scale below 0.005 keeps every digit of it.
        let layout = layout_of(&doc_of(20_000));
        let frame = pdf_frame(layout.bounds);
        assert!(frame.scale < 0.005, "{}", frame.scale);
        let svg = build_svg(
            &doc_of(20_000),
            &layout,
            frame,
            &fonts().attrs,
            ExportOptions::default(),
        );
        assert!(svg.contains(&format!("matrix({} 0 0", num_exact(frame.scale))));
        assert_eq!(num_exact(frame.scale).parse::<f32>().unwrap(), frame.scale);
        assert_ne!(num_exact(frame.scale), "0");
    }

    /// Two cards 4.4 million layout units apart (scale ≈ 0.0033) and one far
    /// off the origin: the rendered cards must stay inside the margins.
    #[test]
    fn synthetic_huge_layout_stays_inside_pdf_margins() {
        use crate::layout::NodeLayout;
        let mut d = TreeDocument::new();
        let ids: Vec<_> = (0..3)
            .map(|i| d.add_person(PersonData::named(format!("P{i}"))).unwrap())
            .collect();
        let card = |x: f32, y: f32| NodeLayout {
            rect: Rect::new(x, y, 180.0, 64.0),
            generation: 0,
        };
        let mut layout = TreeLayout::default();
        layout.nodes.insert(ids[0], card(-1_234_567.0, 0.0));
        layout.nodes.insert(ids[1], card(3_165_253.0, 154.0));
        layout.nodes.insert(ids[2], card(987_654.3, 77_777.0));
        layout.bounds = layout
            .nodes
            .values()
            .map(|n| n.rect)
            .reduce(|a, b| a.union(&b))
            .unwrap();
        assert!(layout.bounds.w >= 4_400_000.0, "{}", layout.bounds.w);

        let frame = pdf_frame(layout.bounds);
        assert!(frame.scale < 0.005);
        let tree = parse_svg(&build_svg(
            &d,
            &layout,
            frame,
            &fonts().attrs,
            ExportOptions::default(),
        ))
        .unwrap();
        let (pw, ph) = (tree.size().width(), tree.size().height());
        assert!(pw <= PDF_MAX_PAGE_PT + 0.01 && ph <= PDF_MAX_PAGE_PT + 0.01);
        let b = tree.node_by_id("people").unwrap().abs_bounding_box();
        let eps = 0.05;
        assert!(b.left() >= PDF_MARGIN_PT - eps, "left {}", b.left());
        assert!(b.top() >= PDF_MARGIN_PT - eps, "top {}", b.top());
        assert!(
            b.right() <= pw - PDF_MARGIN_PT + eps,
            "right {} / {pw}",
            b.right()
        );
        assert!(
            b.bottom() <= ph - PDF_MARGIN_PT + eps,
            "bottom {} / {ph}",
            b.bottom()
        );
        // ...and actually span the printable width (nothing collapsed).
        assert!(
            (b.width() - (pw - 2.0 * PDF_MARGIN_PT)).abs() < 0.5,
            "{}",
            b.width()
        );

        let pdf = svg2pdf::to_pdf(
            &tree,
            svg2pdf::ConversionOptions::default(),
            svg2pdf::PageOptions { dpi: 72.0 },
        )
        .unwrap();
        assert_pdf(&pdf);
        let (mw, mh) = media_box(&pdf);
        assert!((mw - pw).abs() < 0.5 && (mh - ph).abs() < 0.5);
    }

    #[test]
    fn fallback_skips_placeholder_faces_ordered_first() {
        // Base face, then a "placeholder" copy of Hack, then the real Hack.
        let mut db = usvg::fontdb::Database::new();
        let load = |db: &mut usvg::fontdb::Database, bytes: &'static [u8]| {
            db.load_font_source(usvg::fontdb::Source::Binary(Arc::new(bytes)))[0]
        };
        let base = load(&mut db, epaint_default_fonts::UBUNTU_LIGHT);
        let placeholder = load(&mut db, epaint_default_fonts::HACK_REGULAR);
        let real = load(&mut db, epaint_default_fonts::HACK_REGULAR);
        // A character Hack has and the base face lacks.
        let c = ('\u{2500}'..='\u{25FF}')
            .find(|&c| face_has_char(&db, placeholder, c) && !face_has_char(&db, base, c))
            .expect("Hack covers box drawing beyond Ubuntu");

        let skip_first = |f: &usvg::fontdb::FaceInfo| f.id == placeholder;
        let no_skip = |_: &usvg::fontdb::FaceInfo| false;
        assert_eq!(
            select_fallback(&db, c, &[base], &no_skip),
            Some(placeholder)
        );
        assert_eq!(select_fallback(&db, c, &[base], &skip_first), Some(real));
        assert_eq!(select_fallback(&db, c, &[base, real], &skip_first), None);
        assert_eq!(select_fallback(&db, '\u{378}', &[base], &skip_first), None);

        // The production filter recognises macOS and Linux catch-all / hex-box
        // placeholder families without matching ordinary font names.
        for placeholder in [
            ".LastResort",
            "Last Resort",
            "Unifont",
            "Unifont-JP",
            "Unifont Sample",
            "Unifont Upper",
            "Unifont CSUR",
            "Unicode BMP Fallback",
            "Unicode BMP Fallback SIL",
            "Adobe Blank",
        ] {
            assert!(is_placeholder_family(placeholder), "{placeholder}");
        }
        for real_family in [
            "Hack",
            "Ubuntu",
            "Noto Sans",
            "Uniform",
            "WenQuanYi Zen Hei",
        ] {
            assert!(!is_placeholder_family(real_family), "{real_family}");
        }
    }

    #[test]
    fn multilingual_names_are_escaped_shaped_and_exported() {
        let mut d = TreeDocument::new();
        let a = d
            .add_person(person("山田 太郎 Taro", "1900", "1970"))
            .unwrap();
        d.add_partner(a, person("Zoë Ñúñez & Ἀθηνᾶ", "1905", ""))
            .unwrap();
        d.add_child(a, PersonData::named("김민준 / Иван")).unwrap();

        let svg = export_tree_svg(&d);
        let xml = parses(&svg);
        let texts: Vec<&str> = xml
            .descendants()
            .filter(|n| n.has_tag_name("text"))
            .filter_map(|n| n.text())
            .collect();
        assert!(texts.contains(&"山田 太郎 Taro"));
        assert!(texts.contains(&"Zoë Ñúñez & Ἀθηνᾶ"));
        assert!(texts.contains(&"김민준 / Иван"));

        // Latin, Greek and Cyrillic always come from the embedded font.
        let missing = missing_glyphs(&d);
        for c in "TaroZoëÑúñezἈθηνᾶИван&/".chars() {
            assert!(!missing.contains(&c), "{c:?} must be covered");
        }

        // Every other script is checked on its own: covered scripts render
        // with real glyphs only, uncovered ones are reported and show .notdef.
        for (script, name) in [
            ("Han", "山田太郎"),
            ("Hangul", "김민준"),
            ("Arabic", "محمد"),
            ("Devanagari", "अर्जुन"),
            ("Greek", "Ἀθηνᾶ"),
            ("Cyrillic", "Иван"),
        ] {
            let mut one = TreeDocument::new();
            one.add_person(PersonData::named(name)).unwrap();
            let gaps = missing_glyphs(&one);
            let layout = layout_of(&one);
            let svg = build_svg(
                &one,
                &layout,
                Frame::padded(layout.bounds, PADDING),
                &fonts().attrs,
                ExportOptions::default(),
            );
            let (real, notdef) = glyph_counts(&parse_svg(&svg).unwrap());
            if gaps.is_empty() {
                assert!(real > 0, "{script}: glyphs drawn");
                assert_eq!(notdef, 0, "{script}: covered, so no .notdef boxes");
            } else {
                assert!(gaps.iter().all(|c| name.contains(*c)), "{script}: {gaps:?}");
                assert!(notdef > 0, "{script}: reported gaps are visible boxes");
                assert!(
                    !matches!(script, "Greek" | "Cyrillic"),
                    "{script} is in the embedded font"
                );
            }
        }

        let (w, h) = png_dims(&export_tree_png(&d).unwrap());
        assert!(w > 0 && h > 0);
        assert_pdf(&export_tree_pdf(&d).unwrap());
    }

    /// (real glyphs, .notdef glyphs) across all text in `tree`.
    fn glyph_counts(tree: &usvg::Tree) -> (usize, usize) {
        fn walk(g: &usvg::Group, n: &mut (usize, usize)) {
            for c in g.children() {
                match c {
                    usvg::Node::Group(g) => walk(g, n),
                    usvg::Node::Text(t) => {
                        for span in t.layouted() {
                            for glyph in &span.positioned_glyphs {
                                if glyph.id.0 == 0 {
                                    n.1 += 1;
                                } else {
                                    n.0 += 1;
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut n = (0, 0);
        walk(tree.root(), &mut n);
        n
    }

    /// Text lines of each card in the rendered tree, with the card's
    /// bounds, as shaped by usvg with the PNG/PDF fonts.
    fn rendered_cards(d: &TreeDocument) -> Vec<(usvg::Rect, Vec<usvg::Rect>)> {
        fn texts(g: &usvg::Group, out: &mut Vec<usvg::Rect>) {
            for c in g.children() {
                match c {
                    usvg::Node::Group(g) => texts(g, out),
                    usvg::Node::Text(t) => out.push(t.abs_bounding_box()),
                    _ => {}
                }
            }
        }
        let layout = layout_of(d);
        let frame = Frame::padded(layout.bounds, PADDING);
        let tree = parse_svg(&build_svg(
            d,
            &layout,
            frame,
            &fonts().attrs,
            ExportOptions::default(),
        ))
        .unwrap();
        let Some(usvg::Node::Group(people)) = tree.node_by_id("people") else {
            panic!("people group")
        };
        people
            .children()
            .iter()
            .filter_map(|card| {
                let usvg::Node::Group(card) = card else {
                    return None;
                };
                let rect = card.children().iter().find_map(|c| match c {
                    usvg::Node::Path(p) => Some(p.abs_bounding_box()),
                    _ => None,
                })?;
                let mut lines = Vec::new();
                texts(card, &mut lines);
                Some((rect, lines))
            })
            .collect()
    }

    /// Every line sits inside its card with padding, and none overlap.
    fn assert_text_inside_cards(d: &TreeDocument, expected_lines: usize) {
        let mut checked = 0;
        for (rect, lines) in rendered_cards(d) {
            let pad = 6.0 * rect.width() / LayoutConfig::default().node_width;
            for l in &lines {
                assert!(l.left() >= rect.left() + pad, "{l:?} in {rect:?}");
                assert!(l.right() <= rect.right() - pad, "{l:?} in {rect:?}");
                assert!(l.top() >= rect.top() + pad, "{l:?} in {rect:?}");
                assert!(l.bottom() <= rect.bottom() - pad, "{l:?} in {rect:?}");
            }
            for w in lines.windows(2) {
                assert!(w[0].bottom() <= w[1].top(), "overlap {w:?}");
            }
            checked += lines.len();
        }
        assert_eq!(checked, expected_lines);
    }

    fn svg_texts(svg: &str) -> Vec<String> {
        parses(svg)
            .descendants()
            .filter(|n| n.has_tag_name("text"))
            .filter_map(|n| n.text().map(str::to_owned))
            .collect()
    }

    #[test]
    fn full_birth_and_death_dates_are_not_truncated_in_exports() {
        let mut d = TreeDocument::new();
        let a = d
            .add_person(person("Eleanor", "February 15, 1944", "April 26, 2020"))
            .unwrap();
        d.add_partner(
            a,
            person("Theodore", "September 28, 1939", "September 28, 2020"),
        )
        .unwrap();
        d.add_person(person("Short", "1944", "2020")).unwrap();
        let svg = export_tree_svg(&d);
        let texts = svg_texts(&svg);
        for want in [
            "b. February 15, 1944",
            "d. April 26, 2020",
            "b. September 28, 1939",
            "d. September 28, 2020",
            "1944 – 2020",
        ] {
            assert!(
                texts.iter().any(|t| t == want),
                "{want:?} missing: {texts:?}"
            );
        }
        assert!(!svg.contains('…'), "nothing is truncated:\n{svg}");
        assert_text_inside_cards(&d, 3 + 3 + 2);
    }

    #[test]
    fn wide_latin_and_cjk_text_stays_inside_export_cards() {
        let mut d = TreeDocument::new();
        let w23 = "W".repeat(23);
        d.add_person(person(&w23, &w23, &w23)).unwrap();
        d.add_person(person(&"W".repeat(60), "WWWW 15, 1944", "MMMM 26, 2020"))
            .unwrap();
        d.add_person(person(
            &"山田太郎".repeat(8),
            "一九四四年二月十五日",
            "二〇二〇年四月二十六日",
        ))
        .unwrap();
        d.add_person(person(&"龍".repeat(40), &"龍".repeat(40), ""))
            .unwrap();
        let texts = svg_texts(&export_tree_svg(&d));
        // Wide Latin is cut by measured width, not by a character count.
        assert!(texts
            .iter()
            .any(|t| t.starts_with("WWWW") && t.ends_with('…')));
        assert!(!texts.iter().any(|t| t.contains(&w23)), "{texts:?}");
        // Short CJK dates still fit whole when a font for them exists.
        if missing_glyphs(&d).is_empty() {
            assert!(
                texts.iter().any(|t| t == "b. 一九四四年二月十五日"),
                "{texts:?}"
            );
            assert_text_inside_cards(&d, 3 + 3 + 3 + 2);
        } else {
            // Headless environments without a CJK font drop unrenderable pure-CJK
            // lines from the SVG glyph tree; verify every rendered line still fits.
            let rendered: usize = rendered_cards(&d)
                .iter()
                .map(|(_, lines)| lines.len())
                .sum();
            assert!(
                rendered >= 8,
                "expected at least Latin lines, got {rendered}"
            );
            assert_text_inside_cards(&d, rendered);
        }
    }

    #[test]
    fn card_text_is_clipped_to_the_card() {
        let mut d = TreeDocument::new();
        let id = d.add_person(person("Ann", "1900", "")).unwrap();
        let svg = export_tree_svg(&d);
        let xml = parses(&svg);
        let clip = format!("card-clip-{}", id.0);
        assert!(xml
            .descendants()
            .any(|n| n.has_tag_name("clipPath") && n.attribute("id") == Some(clip.as_str())));
        let clipped = xml
            .descendants()
            .find(|n| n.attribute("clip-path") == Some(format!("url(#{clip})").as_str()))
            .expect("clipped text group");
        assert_eq!(
            clipped
                .children()
                .filter(|n| n.has_tag_name("text"))
                .count(),
            2
        );
    }

    #[test]
    fn missing_glyphs_reports_characters_no_font_has() {
        let mut d = TreeDocument::new();
        // U+0378 is unassigned, so no font can contain it.
        d.add_person(person("Ann\u{378}", "1900", "")).unwrap();
        assert_eq!(missing_glyphs(&d), vec!['\u{378}']);
        // The renderer agrees: the gap is a .notdef box, not a placeholder
        // face's glyph (macOS .LastResort covers every code point).
        let layout = layout_of(&d);
        let svg = build_svg(
            &d,
            &layout,
            Frame::padded(layout.bounds, PADDING),
            &fonts().attrs,
            ExportOptions::default(),
        );
        assert_eq!(glyph_counts(&parse_svg(&svg).unwrap()).1, 1);
        assert!(missing_glyphs(&family()).is_empty());
        assert!(missing_glyphs(&TreeDocument::new()).is_empty());
    }

    fn royal_doc() -> TreeDocument {
        let mut d = TreeDocument::new();
        let king = d
            .add_person(PersonData {
                name: "W".repeat(30),
                birth: "February 15, 1944".into(),
                death: "September 28, 2020".into(),
                title: "King of Somewhere Rather Far Away".into(),
                house: "House of Windsor".into(),
                is_ruler: true,
                ..PersonData::default()
            })
            .unwrap();
        d.add_child(
            king,
            PersonData {
                name: "Prince".into(),
                house: "House of Windsor".into(),
                ..PersonData::default()
            },
        )
        .unwrap();
        d.add_partner(
            king,
            PersonData {
                name: "Consort".into(),
                birth: "1950".into(),
                title: "Queen Consort".into(),
                ..PersonData::default()
            },
        )
        .unwrap();
        d.add_person(person("Commoner", "1900", "")).unwrap();
        d
    }

    #[test]
    fn houses_titles_and_rulers_are_drawn_in_exports() {
        let d = royal_doc();
        let svg = export_tree_svg(&d);
        let xml = parses(&svg);
        let color = format!(
            "#{:06x}",
            HOUSE_ACCENTS_LIGHT[house_color_index("House of Windsor").unwrap()]
        );
        let bars: Vec<_> = xml
            .descendants()
            .filter(|n| n.attribute("class") == Some("house-bar"))
            .collect();
        assert_eq!(bars.len(), 2, "one bar per housed person");
        assert!(bars
            .iter()
            .all(|b| b.attribute("fill") == Some(color.as_str())));
        let crowns: Vec<_> = xml
            .descendants()
            .filter(|n| n.attribute("class") == Some("ruler-crown"))
            .collect();
        assert_eq!(crowns.len(), 1);
        assert_eq!(
            crowns[0]
                .children()
                .filter(|n| n.has_tag_name("polygon"))
                .count(),
            4
        );
        let texts = svg_texts(&svg);
        assert!(texts.iter().any(|t| t == "House of Windsor"));
        assert!(texts.iter().any(|t| t == "Queen Consort"));
        assert!(texts
            .iter()
            .any(|t| t.starts_with("King of") && t.ends_with('…')));
        // Name, subtitle and two dates; name + subtitle; name + subtitle +
        // date; name + date.
        assert_text_inside_cards(&d, 4 + 2 + 3 + 2);
        // PNG and PDF render with the same content.
        assert_pdf(&export_tree_pdf(&d).unwrap());
        assert!(!export_tree_png(&d).unwrap().is_empty());
    }

    #[test]
    fn exports_without_dynasty_visuals_omit_bars_crowns_and_titles() {
        let d = royal_doc();
        let opts = ExportOptions {
            card: CardFeatures::PLAIN,
        };
        let svg =
            String::from_utf8(export_tree_with(&d, ExportFormat::Svg, opts).unwrap()).unwrap();
        parses(&svg);
        assert!(!svg.contains("house-bar"));
        assert!(!svg.contains("ruler-crown"));
        let texts = svg_texts(&svg);
        assert!(!texts.iter().any(|t| t == "House of Windsor"));
        assert!(!texts.iter().any(|t| t == "Queen Consort"));
        // The document is only read: every dynasty field is still there.
        assert!(d.people().any(|p| p.data.is_ruler));
        assert!(d.people().any(|p| p.data.house == "House of Windsor"));
        let full = export_tree_svg(&d);
        assert!(full.contains("house-bar") && full.contains("ruler-crown"));
        assert!(!export_tree_with(&d, ExportFormat::Png, opts)
            .unwrap()
            .is_empty());
        assert!(missing_glyphs_with(&d, opts).len() <= missing_glyphs(&d).len());
    }

    #[test]
    fn plain_trees_export_no_house_or_crown_marks() {
        let svg = export_tree_svg(&family());
        assert!(!svg.contains("house-bar"));
        assert!(!svg.contains("ruler-crown"));
    }

    #[test]
    fn ruler_name_stays_left_of_the_crown_when_rendered() {
        let d = royal_doc();
        let layout = layout_of(&d);
        let king = layout.rect(crate::PersonId(1)).unwrap();
        let crown_left = crown_parts(king.right(), king.y)
            .iter()
            .flatten()
            .map(|p| p.0)
            .fold(f32::INFINITY, f32::min);
        let frame = Frame::padded(layout.bounds, PADDING);
        let (rect, lines) = rendered_cards(&d)
            .into_iter()
            .find(|(r, _)| {
                (r.left() - (king.x + frame.tx)).abs() < 2.0
                    && (r.top() - (king.y + frame.ty)).abs() < 2.0
            })
            .expect("king card");
        let name = lines.first().unwrap();
        let crown_left_px = crown_left + frame.tx;
        assert!(
            name.right() <= crown_left_px,
            "{name:?} vs crown at {crown_left_px} in {rect:?}"
        );
    }

    #[test]
    fn export_house_and_crown_colours_contrast_with_cards() {
        fn lum(rgb: u32) -> f64 {
            let lin = |v: u32| {
                let v = f64::from(v & 0xff) / 255.0;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * lin(rgb >> 16) + 0.7152 * lin(rgb >> 8) + 0.0722 * lin(rgb)
        }
        fn contrast(a: u32, b: u32) -> f64 {
            let (la, lb) = (lum(a), lum(b));
            (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
        }
        let card = u32::from_str_radix(&CARD_FILL[1..], 16).unwrap();
        for c in HOUSE_ACCENTS_LIGHT.iter().chain([&CROWN_LIGHT]) {
            assert!(contrast(*c, card) >= 3.0, "#{c:06x}");
            assert!(contrast(*c, 0xffffff) >= 3.0, "#{c:06x}");
        }
        let unique: std::collections::BTreeSet<_> = HOUSE_ACCENTS_LIGHT.iter().collect();
        assert_eq!(unique.len(), HOUSE_ACCENTS_LIGHT.len());
    }
}
