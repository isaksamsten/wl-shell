//! Text with cosmic-text: the title pill and the letter tiles that stand in
//! for missing icons. Everything is rendered at buffer scale into
//! premultiplied ARGB8888 images.
//!
//! cosmic-text shapes with font fallback (CJK, emoji) and rasterizes with
//! swash. It has no ellipsizing, so titles are cut at the longest prefix that
//! still fits with a trailing "…".

use std::ops::Range;

use cosmic_text::{Attrs, Buffer, Color, Family, FontSystem, Metrics, Shaping, SwashCache, Wrap};

use crate::image::Image;

/// Pill padding in logical pixels.
pub const PAD_X: i32 = 12;
pub const PAD_Y: i32 = 6;
/// Titles are cut to the thumbnail's width, but at least this wide (logical).
pub const MIN_PILL_WIDTH: i32 = 160;

/// Title pill appearance.
#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    pub font: String,
    /// Logical pixels.
    pub size: f64,
    /// 0xRRGGBBAA, not premultiplied.
    pub color: u32,
    pub background: u32,
}

/// Line height in logical pixels.
pub fn line_height(font_size: f64) -> i32 {
    (font_size * 1.4).ceil() as i32
}

/// Logical pill height: one line plus padding. Fixed by the font size alone,
/// so the layout can reserve it before any font is loaded.
pub fn pill_height(font_size: f64) -> i32 {
    line_height(font_size) + 2 * PAD_Y
}

/// A rendered title pill.
pub struct Pill {
    /// Logical size.
    pub width: i32,
    pub height: i32,
    /// `width` x `height` times the scale.
    pub image: Image,
}

/// The font system and glyph cache. Loading the system fonts takes a while,
/// so this is created on the worker thread.
pub struct Text {
    pub(crate) fonts: FontSystem,
    pub(crate) glyphs: SwashCache,
}

impl Default for Text {
    fn default() -> Self {
        Self::new()
    }
}

impl Text {
    pub fn new() -> Self {
        Self {
            fonts: FontSystem::new(),
            glyphs: SwashCache::new(),
        }
    }

    /// Shape one line of `text` (physical pixels); returns it and its width.
    fn shape(&mut self, text: &str, font: &str, size: f32, line_h: f32) -> (Buffer, f32) {
        self.shape_spans(&[(text, None)], font, size, line_h)
    }

    /// Shape one line of `spans`, each with its color (None: the color
    /// drawn with); returns it and its width.
    fn shape_spans(
        &mut self,
        spans: &[(&str, Option<u32>)],
        font: &str,
        size: f32,
        line_h: f32,
    ) -> (Buffer, f32) {
        let mut buffer = Buffer::new(&mut self.fonts, Metrics::new(size, line_h));
        buffer.set_wrap(&mut self.fonts, Wrap::None);
        buffer.set_size(&mut self.fonts, None, None);
        let attrs = Attrs::new().family(family(font));
        let rich = spans.iter().map(|(text, color)| {
            let attrs = match color {
                Some(c) => {
                    let [r, g, b, a] = c.to_be_bytes();
                    attrs.clone().color(Color::rgba(r, g, b, a))
                }
                None => attrs.clone(),
            };
            (*text, attrs)
        });
        buffer.set_rich_text(&mut self.fonts, rich, &attrs, Shaping::Advanced, None);
        let width = buffer
            .layout_runs()
            .map(|run| run.line_w)
            .fold(0.0, f32::max);
        (buffer, width)
    }

    /// `text` cleaned and ellipsized to `max` (physical pixels), split at
    /// the `spans` (byte ranges of `text` in other colors), and shaped.
    fn shape_line(
        &mut self,
        text: &str,
        spans: &[(Range<usize>, u32)],
        font: &str,
        size: f32,
        line_h: f32,
        max: f32,
    ) -> (Buffer, f32) {
        let pieces = split(text, spans);
        let full: String = pieces.iter().map(|(t, _)| t.as_str()).collect();
        let mut measure = |t: &str| self.shape(t, font, size, line_h).1;
        let cut = ellipsize(&full, max, &mut measure);
        let pieces = match cut == full {
            true => pieces,
            false => {
                let keep = cut.len() - "…".len();
                let mut out = truncate(pieces, keep);
                out.push(("…".to_string(), None));
                out
            }
        };
        let spans: Vec<(&str, Option<u32>)> =
            pieces.iter().map(|(t, c)| (t.as_str(), *c)).collect();
        self.shape_spans(&spans, font, size, line_h)
    }

    /// Draw `buffer` at (`x`, `y`) onto `img`, blending over its pixels.
    fn draw(&mut self, buffer: &Buffer, img: &mut Image, x: i32, y: i32, color: u32) {
        let [r, g, b, a] = color.to_be_bytes();
        let (w, h) = (img.width as i32, img.height as i32);
        buffer.draw(
            &mut self.fonts,
            &mut self.glyphs,
            Color::rgba(r, g, b, a),
            |gx, gy, gw, gh, c| {
                let alpha = c.a() as f64 / 255.0;
                if alpha <= 0.0 {
                    return;
                }
                let src = [c.b(), c.g(), c.r()].map(|v| v as f64 * alpha);
                for py in (y + gy).max(0)..(y + gy + gh as i32).min(h) {
                    for px in (x + gx).max(0)..(x + gx + gw as i32).min(w) {
                        let i = ((py * w + px) * 4) as usize;
                        blend(&mut img.data[i..i + 4], src, alpha);
                    }
                }
            },
        );
    }

    /// The title in a fully rounded pill, at most `max_width` logical pixels
    /// wide, rendered at `scale`.
    pub fn pill(&mut self, title: &str, style: &Style, max_width: i32, scale: i32) -> Pill {
        self.pill_spans(title, &[], style, max_width, scale)
    }

    /// A pill whose `spans` (byte ranges of `title`) are in other colors.
    pub fn pill_spans(
        &mut self,
        title: &str,
        spans: &[(Range<usize>, u32)],
        style: &Style,
        max_width: i32,
        scale: i32,
    ) -> Pill {
        let s = scale.max(1);
        let size = (style.size * s as f64) as f32;
        let line_h = (line_height(style.size) * s) as f32;
        let max_text = ((max_width - 2 * PAD_X).max(1) * s) as f32;
        let (buffer, text_w) = self.shape_line(title, spans, &style.font, size, line_h, max_text);

        let width = ((text_w / s as f32).ceil() as i32 + 2 * PAD_X).min(max_width.max(2 * PAD_X));
        let height = pill_height(style.size);
        let mut image = rounded_rect(
            width * s,
            height * s,
            (height * s) as f64 / 2.0,
            style.background,
        );
        let x = ((width * s) as f32 - text_w) / 2.0;
        self.draw(
            &buffer,
            &mut image,
            x.round() as i32,
            PAD_Y * s,
            style.color,
        );
        Pill {
            width,
            height,
            image,
        }
    }

    /// One line of `text` without padding, at most `max_width` logical
    /// pixels wide (ellipsized), as tall as `line_height`, rendered at
    /// `scale`. The background shows only if it isn't transparent.
    pub fn line(&mut self, text: &str, style: &Style, max_width: i32, scale: i32) -> Pill {
        self.line_spans(text, &[], style, max_width, scale)
    }

    /// A line whose `spans` (byte ranges of `text`) are in other colors.
    pub fn line_spans(
        &mut self,
        text: &str,
        spans: &[(Range<usize>, u32)],
        style: &Style,
        max_width: i32,
        scale: i32,
    ) -> Pill {
        let s = scale.max(1);
        let max_width = max_width.max(1);
        let size = (style.size * s as f64) as f32;
        let line_h = (line_height(style.size) * s) as f32;
        let max = (max_width * s) as f32;
        let (buffer, text_w) = self.shape_line(text, spans, &style.font, size, line_h, max);
        let width = ((text_w / s as f32).ceil() as i32).clamp(1, max_width);
        let height = line_height(style.size);
        let (bw, bh) = (width * s, height * s);
        let mut image = match style.background & 0xff {
            0 => Image {
                width: bw as u32,
                height: bh as u32,
                data: vec![0; (bw * bh * 4) as usize],
            },
            _ => rounded_rect(bw, bh, 0.0, style.background),
        };
        self.draw(&buffer, &mut image, 0, 0, style.color);
        Pill {
            width,
            height,
            image,
        }
    }

    /// A rounded tile of `size` pixels with the first letter of `name`,
    /// colored after `name`.
    pub fn letter(&mut self, name: &str, size: u32, font: &str) -> Image {
        let size = size.max(1) as i32;
        let letter: String = name
            .chars()
            .find(|c| c.is_alphanumeric())
            .map_or_else(|| "?".into(), |c| c.to_uppercase().collect());
        let mut image = rounded_rect(size, size, size as f64 * 0.22, tile_color(name));
        let font_size = size as f32 * 0.55;
        let line_h = (font_size * 1.3).ceil();
        let (buffer, w) = self.shape(&letter, font, font_size, line_h);
        let x = ((size as f32 - w) / 2.0).round() as i32;
        let y = ((size as f32 - line_h) / 2.0).round() as i32;
        self.draw(&buffer, &mut image, x, y, 0xffffffff);
        image
    }

    /// One line of `text` as is (not cut), bold if `bold`, its letters
    /// `spacing` ems apart, as tall as `line_height`, on a transparent
    /// background: a label to set rotated, say.
    pub fn label(
        &mut self,
        text: &str,
        style: &Style,
        bold: bool,
        spacing: f32,
        scale: i32,
    ) -> Pill {
        let s = scale.max(1);
        let size = (style.size * s as f64) as f32;
        let line_h = (line_height(style.size) * s) as f32;
        let mut buffer = Buffer::new(&mut self.fonts, Metrics::new(size, line_h));
        buffer.set_wrap(&mut self.fonts, Wrap::None);
        buffer.set_size(&mut self.fonts, None, None);
        let mut attrs = Attrs::new()
            .family(family(&style.font))
            .letter_spacing(spacing);
        if bold {
            attrs = attrs.weight(cosmic_text::Weight::BOLD);
        }
        let line: String = text
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        buffer.set_text(
            &mut self.fonts,
            line.trim(),
            &attrs,
            Shaping::Advanced,
            None,
        );
        // To the last glyph's end, without spacing after it.
        let w = (buffer.layout_runs())
            .flat_map(|r| r.glyphs.iter().map(|g| g.x + g.w))
            .fold(1.0, f32::max);
        let width = (w / s as f32).ceil() as i32;
        let height = line_height(style.size);
        let mut image = Image {
            width: (width * s) as u32,
            height: (height * s) as u32,
            data: vec![0; (width * s * height * s * 4) as usize],
        };
        self.draw(&buffer, &mut image, 0, 0, style.color);
        Pill {
            width,
            height,
            image,
        }
    }

    /// Shape a field's text on one line.
    fn field_buffer(&mut self, f: &Field) -> Buffer {
        let s = f.scale.max(1);
        let size = (f.style.size * s as f64) as f32;
        let line_h = (line_height(f.style.size) * s) as f32;
        let mut buffer = Buffer::new(&mut self.fonts, Metrics::new(size, line_h));
        buffer.set_wrap(&mut self.fonts, Wrap::None);
        buffer.set_size(&mut self.fonts, None, None);
        let mut attrs = Attrs::new().family(family(&f.style.font));
        if f.bold {
            attrs = attrs.weight(cosmic_text::Weight::BOLD);
        }
        // Control characters can't be typed into a field; shown as spaces.
        let line: String = (f.text.chars())
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        buffer.set_text(&mut self.fonts, &line, &attrs, Shaping::Advanced, None);
        buffer
    }

    /// A one-line text field: `f.text` with a caret at `f.caret` (if
    /// any), scrolled sideways to keep the caret in sight, on a
    /// transparent background.
    pub fn field(&mut self, f: &Field) -> FieldImage {
        let s = f.scale.max(1) as f32;
        let buffer = self.field_buffer(f);
        let edges = caret_edges(&buffer);
        let text_w = edges.last().map_or(0.0, |e| e.1) / s;
        let width = f.width.max(1);
        let caret_pos = f.caret.map(|c| caret_x(&edges, c) / s);
        let room = width as f32 - 2.0;
        let mut scroll = (f.scroll as f32).clamp(0.0, (text_w - room).max(0.0));
        if let Some(x) = caret_pos {
            scroll = scroll.min(x).max(x - room);
        }
        let height = line_height(f.style.size);
        let (bw, bh) = (width * s as i32, height * s as i32);
        let mut image = Image {
            width: bw as u32,
            height: bh as u32,
            data: vec![0; (bw * bh * 4) as usize],
        };
        let x = (-scroll * s).round() as i32;
        if let Some((range, rgba)) = &f.selection {
            let [r, g, b, a] = rgba.to_be_bytes();
            crate::doc::fill_rect(
                &mut image,
                caret_x(&edges, range.start) + x as f32,
                0.0,
                caret_x(&edges, range.end) + x as f32,
                bh as f32,
                Color::rgba(r, g, b, a),
            );
        }
        self.draw(&buffer, &mut image, x, 0, f.style.color);
        if let Some(cx) = caret_pos {
            let px = ((cx - scroll) * s).round() as i32;
            let [r, g, b, a] = f.style.color.to_be_bytes();
            let alpha = a as f64 / 255.0;
            let src = [b, g, r].map(|v| v as f64 * alpha);
            let pad = (bh as f32 * 0.12).round() as i32;
            for py in pad..bh - pad {
                for qx in px.max(0)..(px + s.round() as i32).min(bw) {
                    let i = ((py * bw + qx) * 4) as usize;
                    blend(&mut image.data[i..i + 4], src, alpha);
                }
            }
        }
        FieldImage {
            width,
            height,
            image,
            scroll: scroll as f64,
        }
    }

    /// The byte index in `f.text` nearest `x` logical pixels into the
    /// field, scrolled by `f.scroll`.
    pub fn field_index(&mut self, f: &Field, x: f64) -> usize {
        let s = f.scale.max(1) as f32;
        let buffer = self.field_buffer(f);
        let at = (x + f.scroll) as f32 * s;
        let edges = caret_edges(&buffer);
        (edges.iter())
            .min_by(|a, b| (a.1 - at).abs().total_cmp(&(b.1 - at).abs()))
            .map_or(0, |e| e.0)
            .min(f.text.len())
    }
}

/// A one-line text field to draw.
#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub text: String,
    /// A byte index of `text`; None: no caret.
    pub caret: Option<usize>,
    pub selection: Option<(std::ops::Range<usize>, u32)>,
    /// The background is left out.
    pub style: Style,
    pub bold: bool,
    /// Logical pixels.
    pub width: i32,
    /// How far it was scrolled sideways, logical pixels.
    pub scroll: f64,
    pub scale: i32,
}

/// A drawn field.
pub struct FieldImage {
    /// Logical size.
    pub width: i32,
    pub height: i32,
    pub image: Image,
    /// How far it is scrolled now: the next `Field::scroll`.
    pub scroll: f64,
}

/// Where a caret can be on a shaped line: (byte index, x in buffer
/// pixels), in order, the end included.
pub(crate) fn caret_edges(buffer: &Buffer) -> Vec<(usize, f32)> {
    let mut out = Vec::new();
    let mut end = (0, 0.0);
    for run in buffer.layout_runs() {
        for g in run.glyphs {
            out.push((g.start, g.x));
            if g.end >= end.0 {
                end = (g.end, g.x + g.w);
            }
        }
    }
    out.push(end);
    out.sort_by_key(|e| e.0);
    out.dedup_by(|a, b| a.0 == b.0);
    out
}

/// The x of a caret at byte `at`: before the first glyph from it on.
fn caret_x(edges: &[(usize, f32)], at: usize) -> f32 {
    (edges.iter())
        .find(|e| e.0 >= at)
        .or(edges.last())
        .map_or(0.0, |e| e.1)
}

/// CSS generic family names, or a family name.
pub(crate) fn family(name: &str) -> Family<'_> {
    match name {
        "sans-serif" | "sans" => Family::SansSerif,
        "serif" => Family::Serif,
        "monospace" => Family::Monospace,
        "cursive" => Family::Cursive,
        "fantasy" => Family::Fantasy,
        _ => Family::Name(name),
    }
}

/// Premultiplied `src` (B, G, R, 0-255) with `alpha` over a BGRA pixel.
pub(crate) fn blend(dst: &mut [u8], src: [f64; 3], alpha: f64) {
    let keep = 1.0 - alpha;
    for k in 0..3 {
        dst[k] = (src[k] + dst[k] as f64 * keep).round().min(255.0) as u8;
    }
    dst[3] = (alpha * 255.0 + dst[3] as f64 * keep).round().min(255.0) as u8;
}

/// One line: control characters (newlines, tabs) become spaces.
#[cfg(test)]
fn clean(title: &str) -> String {
    split(title, &[]).into_iter().map(|(t, _)| t).collect()
}

/// `text` cleaned (one line, trimmed) in pieces of one color each: the
/// `spans` (byte ranges of `text`) in theirs, the rest in None.
fn split(text: &str, spans: &[(Range<usize>, u32)]) -> Vec<(String, Option<u32>)> {
    let chars: Vec<(char, Option<u32>)> = text
        .char_indices()
        .map(|(i, c)| {
            let c = if c.is_control() { ' ' } else { c };
            let color = spans.iter().find(|(r, _)| r.contains(&i)).map(|(_, c)| *c);
            (c, color)
        })
        .collect();
    let start = chars.iter().position(|(c, _)| !c.is_whitespace());
    let end = chars.iter().rposition(|(c, _)| !c.is_whitespace());
    let (Some(start), Some(end)) = (start, end) else {
        return Vec::new();
    };
    let mut pieces: Vec<(String, Option<u32>)> = Vec::new();
    for &(c, color) in &chars[start..=end] {
        match pieces.last_mut() {
            Some((t, last)) if *last == color => t.push(c),
            _ => pieces.push((c.to_string(), color)),
        }
    }
    pieces
}

/// The first `keep` bytes of `pieces`.
fn truncate(pieces: Vec<(String, Option<u32>)>, mut keep: usize) -> Vec<(String, Option<u32>)> {
    let mut out = Vec::new();
    for (mut t, color) in pieces {
        if keep == 0 {
            break;
        }
        if t.len() > keep {
            t.truncate(keep);
        }
        keep -= t.len();
        out.push((t, color));
    }
    out
}

/// `text`, or its longest prefix with "…" appended whose `measure` fits in
/// `max`. At least the ellipsis.
pub fn ellipsize(text: &str, max: f32, measure: &mut dyn FnMut(&str) -> f32) -> String {
    if measure(text) <= max {
        return text.to_string();
    }
    let ends: Vec<usize> = text.char_indices().map(|(i, _)| i).skip(1).collect();
    let with_ellipsis = |end: usize| format!("{}…", text[..end].trim_end());
    // Width grows with the prefix; find the last end that fits.
    let (mut lo, mut hi) = (0, ends.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if measure(&with_ellipsis(ends[mid - 1])) <= max {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    match lo {
        0 => "…".to_string(),
        n => with_ellipsis(ends[n - 1]),
    }
}

/// A `w`x`h` image of an antialiased rounded rect with corner radius `r`,
/// filled with `color` (0xRRGGBBAA, not premultiplied).
pub fn rounded_rect(w: i32, h: i32, r: f64, color: u32) -> Image {
    let (w, h) = (w.max(1), h.max(1));
    let r = r.clamp(0.0, w.min(h) as f64 / 2.0);
    let [cr, cg, cb, ca] = color.to_be_bytes().map(|c| c as f64 / 255.0);
    let (hw, hh) = (w as f64 / 2.0, h as f64 / 2.0);
    let mut data = Vec::with_capacity((w * h * 4) as usize);
    let c = |v: f64, a: f64| (v * a * 255.0).round() as u8;
    let solid = [c(cb, ca), c(cg, ca), c(cr, ca), c(1.0, ca)];
    for y in 0..h {
        let dy = ((y as f64 + 0.5 - hh).abs() - (hh - r)).max(0.0);
        for x in 0..w {
            // Signed distance from the pixel center to the rounded rect.
            let dx = ((x as f64 + 0.5 - hw).abs() - (hw - r)).max(0.0);
            if dx == 0.0 && dy == 0.0 && r >= 0.5 {
                data.extend_from_slice(&solid); // outside the corners
                continue;
            }
            let d = (dx * dx + dy * dy).sqrt() - r;
            let a = ca * (0.5 - d).clamp(0.0, 1.0);
            data.extend_from_slice(&[c(cb, a), c(cg, a), c(cr, a), c(1.0, a)]);
        }
    }
    Image {
        width: w as u32,
        height: h as u32,
        data,
    }
}

/// A muted color picked by hashing `name` (0xRRGGBBAA).
fn tile_color(name: &str) -> u32 {
    let hash = name.bytes().fold(0x811c_9dc5_u32, |h, b| {
        (h ^ b as u32).wrapping_mul(0x0100_0193)
    });
    let hue = (hash % 360) as f64;
    let (s, l) = (0.45, 0.45);
    // HSL to RGB.
    let c = (1.0 - (2.0 * l - 1.0_f64).abs()) * s;
    let x = c * (1.0 - ((hue / 60.0) % 2.0 - 1.0).abs());
    let (r, g, b) = match hue as u32 / 60 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    let byte = |v: f64| ((v + m) * 255.0).round() as u32;
    byte(r) << 24 | byte(g) << 16 | byte(b) << 8 | 0xff
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every char is 10 wide.
    fn measure(s: &str) -> f32 {
        s.chars().count() as f32 * 10.0
    }

    #[test]
    fn ellipsis() {
        let e = |t: &str, max: f32| ellipsize(t, max, &mut measure);
        assert_eq!(e("hello", 50.0), "hello");
        assert_eq!(e("hello world", 50.0), "hell…");
        // Trailing spaces before the ellipsis are dropped.
        assert_eq!(e("ab cdef", 40.0), "ab…");
        assert_eq!(e("hello", 5.0), "…");
        assert_eq!(e("日本語のタイトル", 40.0), "日本語…");
        for max in 0..200 {
            let max = max as f32;
            let out = e("The quick brown fox jumps", max);
            assert!(measure(&out) <= max.max(10.0), "{max}: {out}");
        }
    }

    #[test]
    fn cleaned() {
        assert_eq!(clean(" a\tb\nc "), "a b c");
    }

    #[test]
    fn colored_pieces() {
        let piece = |t: &str, c: Option<u32>| (t.to_string(), c);
        // Byte ranges of the text as given, though it is trimmed.
        let spans = [(1..2, 7), (3..5, 7)];
        assert_eq!(
            split(" Firé\tx ", &spans),
            [
                piece("F", Some(7)),
                piece("i", None),
                piece("ré", Some(7)),
                piece(" x", None)
            ]
        );
        assert!(split("  ", &spans).is_empty());
        let pieces = split("abcd", &[(1..3, 7)]);
        assert_eq!(
            truncate(pieces.clone(), 2),
            [piece("a", None), piece("b", Some(7))]
        );
        assert_eq!(truncate(pieces.clone(), 4), pieces);
        assert!(truncate(pieces, 0).is_empty());
    }

    #[test]
    fn pill_rect() {
        let img = rounded_rect(40, 20, 10.0, 0xff0000ff);
        assert_eq!(img.data.len(), 40 * 20 * 4);
        let px = |x: u32, y: u32| &img.data[((y * 40 + x) * 4) as usize..][..4];
        // Center is opaque red (B, G, R, A), corners are clear, ends are round.
        assert_eq!(px(20, 10), [0, 0, 255, 255]);
        assert_eq!(px(0, 0)[3], 0);
        assert_eq!(px(39, 19)[3], 0);
        assert!(px(0, 10)[3] > 100);
        // Symmetric.
        for y in 0..20 {
            for x in 0..40 {
                assert_eq!(px(x, y), px(39 - x, y));
                assert_eq!(px(x, y), px(x, 19 - y));
            }
        }
    }

    #[test]
    fn colors() {
        assert_eq!(tile_color("firefox"), tile_color("firefox"));
        assert_eq!(tile_color("x") & 0xff, 0xff);
        let mut dst = [0, 0, 0, 0];
        blend(&mut dst, [255.0, 0.0, 0.0], 1.0);
        assert_eq!(dst, [255, 0, 0, 255]);
        let mut dst = [0, 0, 200, 200];
        blend(&mut dst, [0.0, 0.0, 0.0], 0.5);
        assert_eq!(dst, [0, 0, 100, 228]);
    }

    #[test]
    fn heights() {
        assert_eq!(line_height(14.0), 20);
        assert_eq!(pill_height(14.0), 32);
    }

    #[test]
    fn carets() {
        let edges = [(0, 0.0), (1, 10.0), (3, 20.0), (4, 30.0)];
        assert_eq!(caret_x(&edges, 0), 0.0);
        assert_eq!(caret_x(&edges, 2), 20.0);
        assert_eq!(caret_x(&edges, 4), 30.0);
        assert_eq!(caret_x(&edges, 9), 30.0);
        assert_eq!(caret_x(&[], 0), 0.0);
    }

    #[test]
    fn fields_scroll_to_the_caret() {
        let mut text = Text::new();
        let style = Style {
            font: "sans-serif".into(),
            size: 13.0,
            color: 0x000000ff,
            background: 0,
        };
        let mut f = Field {
            text: "A long title that does not fit in the field".into(),
            caret: Some(0),
            selection: None,
            style,
            bold: true,
            width: 60,
            scroll: 0.0,
            scale: 2,
        };
        let start = text.field(&f);
        assert_eq!((start.width, start.image.width), (60, 120));
        assert_eq!(start.scroll, 0.0);
        f.caret = Some(f.text.len());
        let end = text.field(&f);
        assert!(end.scroll > 100.0, "{}", end.scroll);
        // Clicks find the caret positions back.
        f.scroll = end.scroll;
        assert_eq!(text.field_index(&f, 59.0), f.text.len());
        f.scroll = 0.0;
        assert_eq!(text.field_index(&f, -5.0), 0);
        let label = text.label("HOLD", &f.style, true, 0.12, 2);
        assert_eq!(label.image.width as i32, label.width * 2);
        assert!(label.width > 20 && label.width < 80, "{}", label.width);
    }
}
