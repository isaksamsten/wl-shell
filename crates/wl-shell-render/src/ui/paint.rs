//! Painting a laid-out tree with tiny-skia, at the output's scale, in the
//! theme's colors and font. Text is shaped and drawn with cosmic-text,
//! icons and images come from the caller (`Resources`: the worker's icon
//! and image caches).
//!
//! The look of each kind, beyond its `background`, `radius`, `border`
//! and `opacity`:
//!
//! - Text in its style (`title` larger and bold, `muted` dimmer,
//!   `caption` smaller), in the color it is given, else the one it is
//!   on (the theme's text; the accent's text on a filled button).
//! - Icons scaled into their box; `-symbolic` ones (and any given a
//!   `color`) take the text's color.
//! - Boxes in their variant's colors; buttons with hover, pressed,
//!   selected and disabled looks; sliders, toggles and progress bars as
//!   tracks, fills and knobs in the accent.
//! - A scroll area's content is cut to it, moved by its offset. A node
//!   that starts asking to be revealed (`Node::reveal`, not in
//!   `State::revealed`) moves the offset of the innermost area it is in
//!   as little as shows it whole (its top, if it is taller than the area).
//!   An area with an `offset` it didn't ask for when last painted
//!   (`State::placed`) goes there first.
//! - An input is an inset field with its text (`State::inputs`, else its
//!   value; bullets if secret), or its placeholder, muted, while empty.
//!   The focused one (`State::focus`) has an accent border, its
//!   selection, and its caret while that shows; it is scrolled sideways
//!   to keep the caret in sight, and is left out of an image painted
//!   `apart` (a live part), so typing repaints only it. Where a caret can
//!   go in each input painted is in `Rendered::fields`, for the host's
//!   clicks.
//!
//! - A glass box is the picture behind the tree (`Request::glass`: the
//!   blurred wallpaper under a desktop widget) cut to its rect and
//!   corners, with the theme's `surface` over it at 60% of its alpha, so
//!   text on it reads, and a thin light rim inside its edge, brightest at
//!   the top, so it stands off the wallpaper (unless it has a `border`);
//!   without a picture, it is a card.
//! - A flip shows its front, or its back (cut to its rect) once it has
//!   turned (`State::flips`). Turning, the side showing is painted on a
//!   layer squeezed sideways toward its middle (the front for the first
//!   half, the back growing out after), shaded on the narrowing side,
//!   and only the flip itself has a hit.
//! - A node shown on hover (`Shown::Hover`) is painted, and hit, only
//!   while its nearest tracked ancestor's key is in `State::inside`.
//!
//! The result is an image and, per node the host tracks (interactive
//! ones, and keyed ones with a `hover` look), its key and rect.

use std::sync::Arc;

use cosmic_text::{Align as TAlign, Attrs, Buffer, Metrics, Shaping, Weight, Wrap};
use resvg::tiny_skia::{
    BlendMode, Color as SkColor, FillRule, FilterQuality, GradientStop, LinearGradient, Mask,
    Paint, PathBuilder, Pattern, Pixmap, PixmapPaint, Point, Rect as SkRect, SpreadMode, Stroke,
    Transform,
};

use super::canvas::{self, pixmap_of};
use super::layout::{self, Bounds, Laid, Rect};
use super::tree::{
    BoxVariant, ButtonVariant, Color, Fit, IconShadow, Kind, Live, Node, Shown, TextAlign,
    TextStyle, Theme, ThemeColor,
};
use super::{markup, time};
use crate::image::Image;
use crate::text::{Text, family};

/// What the painter takes from outside: decoded icons and images.
pub trait Resources {
    /// `app`'s icon, about `px` pixels.
    fn app_icon(&mut self, app: &str, px: u32) -> Option<Arc<Image>>;
    /// A theme icon (or a file), about `px` pixels.
    fn icon(&mut self, name: &str, px: u32) -> Option<Arc<Image>>;
    /// An image file, as it is.
    fn image(&mut self, src: &str) -> Option<Arc<Image>>;
}

/// Resources that have nothing.
pub struct NoResources;

impl Resources for NoResources {
    fn app_icon(&mut self, _: &str, _: u32) -> Option<Arc<Image>> {
        None
    }
    fn icon(&mut self, _: &str, _: u32) -> Option<Arc<Image>> {
        None
    }
    fn image(&mut self, _: &str) -> Option<Arc<Image>> {
        None
    }
}

/// What the host tracks of the pointer, by node key.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    pub hovered: Option<String>,
    pub pressed: Option<String>,
    /// Scroll areas' offsets, logical pixels.
    pub scroll: Vec<(String, f32)>,
    /// The keys of the nodes that asked to be revealed when last painted
    /// (`Rendered::revealed`): only the others scroll their area.
    pub revealed: Vec<String>,
    /// The scroll areas that asked for an offset (`Node::offset`) when
    /// last painted, and the offsets (`Rendered::placed`): only another
    /// one moves them.
    pub placed: Vec<(String, f32)>,
    /// Sliders being dragged: their values.
    pub sliders: Vec<(String, f64)>,
    /// Values shown instead of the nodes' own, by key: an easing slider's
    /// or progress bar's value, an indeterminate bar's phase (0 to 1).
    pub values: Vec<(String, f64)>,
    /// For live values (`Live::at`'s clock); 0: show them as given.
    pub now: f64,
    /// The inputs' texts as the host has them, by key (else their
    /// values show).
    pub inputs: Vec<(String, String)>,
    /// The input with the caret.
    pub focus: Option<Caret>,
    /// The keys of every tracked node under the pointer, outermost first
    /// (`hovered` is only the topmost): their `Shown::Hover` nodes show.
    pub inside: Vec<String>,
    /// Flips turned or turning, by key: 0 the front, 1 the back, and
    /// between, how far it has turned.
    pub flips: Vec<(String, f32)>,
}

/// The caret in an input: where it is, what is selected, and how far
/// the input is scrolled sideways.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Caret {
    pub key: String,
    /// Byte indices of its text: the caret, and the selection's other
    /// end (the caret's, if nothing is selected).
    pub caret: usize,
    pub anchor: usize,
    /// Logical pixels: the last `FieldInfo::scroll`.
    pub scroll: f32,
    /// The caret is drawn (it blinks).
    pub shown: bool,
}

/// Where a caret can go in an input, as painted.
#[derive(Clone, Debug, PartialEq)]
pub struct FieldInfo {
    pub key: String,
    /// How far its text is scrolled sideways, logical pixels.
    pub scroll: f32,
    /// Byte indices of its text and their x, logical pixels from the
    /// text's start (unscrolled), in order, its end included. The text
    /// starts `layout::input_padding().0` into the input's rect.
    pub edges: Vec<(usize, f32)>,
}

impl FieldInfo {
    /// The byte index nearest `x`, logical pixels from the input's left
    /// edge, with the text `pad` in.
    pub fn index_at(&self, x: f32, pad: f32) -> usize {
        let at = x - pad + self.scroll;
        (self.edges.iter())
            .min_by(|a, b| (a.1 - at).abs().total_cmp(&(b.1 - at).abs()))
            .map_or(0, |e| e.0)
    }
}

/// The picture behind a tree, for its glass boxes: a blurred wallpaper,
/// covering the output the tree is on.
#[derive(Clone)]
pub struct Glass {
    /// Premultiplied BGRA, as big as it is (it is scaled to `size`).
    pub image: Arc<Image>,
    /// The output's size, logical pixels: what `image` covers.
    pub size: (f32, f32),
    /// Where the tree is on the output, whatever size it is laid out:
    /// its top left is `at` less its size times `align` (per axis, 0: `at`
    /// is its left or top edge, 0.5: its middle, 1: its right or bottom
    /// edge), rounded. Logical pixels.
    pub at: (f32, f32),
    pub align: (f32, f32),
}

impl Glass {
    /// The top left of a tree `size` big (logical pixels, rounded up to
    /// whole ones, as the host places it), on the output.
    pub fn origin(&self, size: (f32, f32)) -> (f32, f32) {
        (
            (self.at.0 - size.0.ceil() * self.align.0).round(),
            (self.at.1 - size.1.ceil() * self.align.1).round(),
        )
    }
}

/// The same picture (by identity: comparing pixels costs too much), in
/// the same place.
impl PartialEq for Glass {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.image, &other.image)
            && self.size == other.size
            && self.at == other.at
            && self.align == other.align
    }
}

impl std::fmt::Debug for Glass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Glass")
            .field("image", &(self.image.width, self.image.height))
            .field("size", &self.size)
            .field("at", &self.at)
            .field("align", &self.align)
            .finish()
    }
}

/// What to paint.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub tree: Arc<Node>,
    pub bounds: Bounds,
    pub scale: i32,
    pub theme: Arc<Theme>,
    /// The widget's app, for `ui.app_icon{}`.
    pub app: Option<String>,
    pub state: State,
    /// The image's corners are cut round to this radius (a popup's
    /// bubble); 0: square.
    pub radius: f32,
    /// Live and animated nodes (outside scroll areas) are left out of
    /// the image and listed in `Rendered::live`, so the host can paint
    /// them on their own as they move (`Request::part`). So are the still
    /// leaves painted after one and over it: the host layers the parts in
    /// their order over the image, so a stack keeps its order.
    pub apart: bool,
    /// With `apart`: only animated canvases (and leaves over them) are
    /// left out (a dock tile, whose canvases play as frame sheets; the
    /// rest is painted still).
    pub sheets_only: bool,
    /// The picture behind the tree, for its glass boxes (else they are
    /// cards).
    pub glass: Option<Glass>,
}

impl Request {
    /// A request for `tree` in `bounds`: every other field the default.
    pub fn new(tree: Arc<Node>, bounds: Bounds, scale: i32, theme: Arc<Theme>) -> Self {
        Request {
            tree,
            bounds,
            scale,
            theme,
            app: None,
            state: State::default(),
            radius: 0.0,
            apart: false,
            sheets_only: false,
            glass: None,
        }
    }

    /// The request painting just `part` of this one's tree, as big as
    /// its rect, with this one's state.
    pub fn part(&self, part: &LivePart) -> Request {
        let mut node = part.node.clone();
        node.layout = Default::default();
        node.look.opacity = Some(part.alpha);
        Request {
            tree: Arc::new(node),
            bounds: Bounds::Exact(part.rect.w.max(1.0), part.rect.h.max(1.0)),
            radius: 0.0,
            apart: false,
            sheets_only: false,
            ..self.clone()
        }
    }
}

/// A live node left out of an image painted `apart`.
#[derive(Clone, Debug, PartialEq)]
pub struct LivePart {
    /// Its index in the tree's walk.
    pub index: usize,
    /// Where it goes on the image, logical pixels.
    pub rect: Rect,
    /// Its own and its ancestors' opacity.
    pub alpha: f32,
    /// The node, without children (live nodes have none).
    pub node: Node,
}

/// A node the host tracks: where it is, as painted.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub key: String,
    /// The kind's name (`button`, `slider`, ...).
    pub kind: &'static str,
    pub rect: Rect,
    pub enabled: bool,
    /// A scroll area's content height (width, if `horizontal`).
    pub content: f32,
    /// A snapping scroll area's stops: the offsets that put each of its
    /// children at its top (left edge, if `horizontal`); empty if it
    /// doesn't snap.
    pub snaps: Vec<f32>,
    /// A scroll area that scrolls sideways.
    pub horizontal: bool,
    /// An actual link glyph region or a node with a swipe handler.
    pub link: Option<Arc<str>>,
    pub swipe: bool,
    /// A node with `on_scroll`: the wheel sideways over it, or up and
    /// down outside any scroll area, goes to it.
    pub wheel: bool,
    /// Tracks a press independently of its hover or swipe handlers.
    pub press: bool,
    /// It can be dragged out (`Node::drag`).
    pub drag: bool,
    /// A button's `flip`.
    pub flip: Option<bool>,
    /// The innermost flip it is in (a flip's own key, for a flip).
    pub flip_of: Option<String>,
    /// It is on `flip_of`'s back.
    pub back: bool,
}

/// A painted tree.
#[derive(Clone, Debug, PartialEq)]
pub struct Rendered {
    /// Logical size.
    pub width: f32,
    pub height: f32,
    /// `width` x `height` times the scale (rounded up).
    pub image: Image,
    /// Front to back: a later hit is on top.
    pub hits: Vec<Hit>,
    /// The live nodes left out (`Request::apart`), in tree order.
    pub live: Vec<LivePart>,
    /// The scroll areas whose offsets revealing moved, at their new
    /// offsets: the host keeps them in `State::scroll`.
    pub scroll: Vec<(String, f32)>,
    /// The keys of the nodes asking to be revealed, for `State::revealed`.
    pub revealed: Vec<String>,
    /// The scroll areas asking for an offset, for `State::placed`.
    pub placed: Vec<(String, f32)>,
    /// Unix second when the first visible timestamp needs updating.
    pub time_due: Option<i64>,
    /// The inputs painted, in tree order.
    pub fields: Vec<FieldInfo>,
}

/// Lay `req.tree` out and paint it.
pub fn render(req: &Request, text: &mut Text, res: &mut dyn Resources) -> Rendered {
    let theme = &req.theme;
    let mut time_size = None;
    let laid = layout::layout(&req.tree, req.bounds, theme, &mut |n, max| {
        if matches!(n.kind, Kind::Time { .. }) {
            // A stable footprint lets the host replace just the label.
            let (w, h) = *time_size.get_or_insert_with(|| measure_time(text, theme));
            (max.map_or(w, |max| w.min(max)), h)
        } else {
            measure(text, theme, n, max)
        }
    });
    let (w, h) = laid.size();
    let s = req.scale.max(1) as f32;
    let (pw, ph) = (
        ((w * s).ceil() as u32).max(1),
        ((h * s).ceil() as u32).max(1),
    );
    let mut pixmap = Pixmap::new(pw, ph).unwrap_or_else(|| Pixmap::new(1, 1).expect("1x1"));
    let nodes = req.tree.walk();
    let glass = (req.glass.as_ref()).map(|g| (g, g.origin((w, h))));
    let mut p = Painter {
        s,
        theme,
        text,
        res,
        laid: &laid,
        state: &req.state,
        app: req.app.as_deref(),
        hits: Vec::new(),
        nodes: &nodes,
        apart: req.apart,
        sheets_only: req.sheets_only,
        scrolled: 0,
        dx: 0.0,
        live: Vec::new(),
        scroll: Vec::new(),
        wall: std::cell::OnceCell::new(),
        time_due: None,
        fields: Vec::new(),
        glass,
        visible: Rect {
            x: 0.0,
            y: 0.0,
            w,
            h,
        },
        revealed: true,
        flip: None,
    };
    let mut index = 0;
    let fg = theme.get(ThemeColor::Text);
    p.node(&mut pixmap, &mut index, 0.0, fg, 1.0, true);
    let hits = std::mem::take(&mut p.hits);
    let live = std::mem::take(&mut p.live);
    let scroll = std::mem::take(&mut p.scroll);
    let revealed = (nodes.iter())
        .filter(|n| n.reveal)
        .filter_map(|n| n.key.clone())
        .collect();
    let placed = (nodes.iter())
        .filter_map(|n| Some((n.key.clone()?, n.offset?)))
        .collect();
    let radius = req.radius.min(w.min(h) / 2.0);
    if radius > 0.0
        && let Some(mut mask) = Mask::new(pw, ph)
        && let Some(path) = crate::doc::rounded(0.0, 0.0, w * s, h * s, radius * s)
    {
        mask.fill_path(&path, FillRule::Winding, true, Transform::identity());
        pixmap.apply_mask(&mask);
    }
    Rendered {
        width: w,
        height: h,
        image: crate::doc::bgra(&pixmap),
        hits,
        live,
        scroll,
        revealed,
        placed,
        time_due: p.time_due,
        fields: std::mem::take(&mut p.fields),
    }
}

// -- text ------------------------------------------------------------------

/// A text node's font size, weight and color (None: the color it is on).
fn text_spec(theme: &Theme, n: &Node) -> Option<(f32, u16, Option<u32>)> {
    let Kind::Text {
        style,
        weight,
        color,
        size,
        ..
    } = &n.kind
    else {
        return None;
    };
    let base = theme.font_size;
    let (s, w, c) = match style {
        TextStyle::Title => (base * 1.25, 700, None),
        TextStyle::Body | TextStyle::Code => (base, 400, None),
        TextStyle::Muted => (base, 400, Some(theme.get(ThemeColor::Muted))),
        TextStyle::Caption => (base * 0.85, 400, None),
    };
    let c = color.map(|c| theme.rgba(c)).or(c);
    Some((size.unwrap_or(s).max(1.0), weight.unwrap_or(w), c))
}

/// One line's height for a font size.
pub(super) fn line_height(size: f32) -> f32 {
    (size * 1.3).ceil()
}

/// `text` with only `\n` for line breaks and no other control characters.
fn clean(text: &str) -> String {
    text.replace("\r\n", "\n")
        .chars()
        .map(|c| match c {
            '\n' => '\n',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect()
}

/// `text` shaped at `size` (pixels), wrapped at `width`, and cut with an
/// ellipsis after `max_lines`.
#[allow(clippy::too_many_arguments)]
fn shape(
    t: &mut Text,
    text: &str,
    font: &str,
    size: f32,
    weight: u16,
    width: Option<f32>,
    align: TextAlign,
    max_lines: Option<u32>,
) -> Buffer {
    let line_h = line_height(size);
    let attrs = Attrs::new().family(family(font)).weight(Weight(weight));
    let align = match align {
        TextAlign::Start => None,
        TextAlign::Center => Some(TAlign::Center),
        TextAlign::End => Some(TAlign::End),
    };
    let build = |t: &mut Text, s: &str, width: Option<f32>| {
        let mut b = Buffer::new(&mut t.fonts, Metrics::new(size, line_h));
        b.set_wrap(&mut t.fonts, Wrap::WordOrGlyph);
        b.set_size(&mut t.fonts, width, None);
        b.set_text(&mut t.fonts, s, &attrs, Shaping::Advanced, align);
        b
    };
    limit(t, &clean(text), width, max_lines, build)
}

fn limit(
    t: &mut Text,
    text: &str,
    width: Option<f32>,
    max_lines: Option<u32>,
    build: impl Fn(&mut Text, &str, Option<f32>) -> Buffer,
) -> Buffer {
    let buffer = build(t, text, width);
    let Some(max) = max_lines.filter(|&m| m > 0) else {
        return buffer;
    };
    let runs: Vec<(usize, usize)> = (buffer.layout_runs())
        .map(|r| {
            (
                r.line_i,
                r.glyphs.iter().map(|g| g.start).min().unwrap_or(0),
            )
        })
        .collect();
    if runs.len() <= max as usize {
        return buffer;
    }
    // Where each paragraph starts in `text`.
    let mut starts = vec![0];
    starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
    let (line, start) = runs[max as usize - 1];
    let cut = starts.get(line).copied().unwrap_or(0) + start;
    let keep = &text[..cut.min(text.len())];
    let rest: String = text[cut.min(text.len())..].replace('\n', " ");
    let room = width.unwrap_or(f32::MAX);
    let mut measure = |s: &str| {
        let b = build(t, s, None);
        b.layout_runs().map(|r| r.line_w).fold(0.0, f32::max)
    };
    let last = crate::text::ellipsize(rest.trim(), room, &mut measure);
    build(t, &format!("{keep}{last}"), width)
}

/// A buffer's size: its widest line and its lines' height.
fn extent(b: &Buffer) -> (f32, f32) {
    let (mut w, mut h) = (0.0f32, 0.0f32);
    for r in b.layout_runs() {
        w = w.max(r.line_w);
        h = h.max(r.line_top + r.line_height);
    }
    (w, h)
}

/// The size of text node `n` wrapped at `max` (logical pixels).
fn measure(t: &mut Text, theme: &Theme, n: &Node, max: Option<f32>) -> (f32, f32) {
    let Some((b, _)) = shape_node(t, theme, n, max, 1.0, None) else {
        return (0.0, 0.0);
    };
    let (w, h) = extent(&b);
    (w.ceil(), h.ceil())
}

fn measure_time(t: &mut Text, theme: &Theme) -> (f32, f32) {
    let size = theme.font_size.max(1.0);
    let w = ["Yesterday", "8888-88-88"]
        .into_iter()
        .map(|s| {
            extent(&shape(
                t,
                s,
                &theme.font,
                size,
                400,
                None,
                TextAlign::Start,
                None,
            ))
            .0
        })
        .fold(0.0, f32::max);
    (w.ceil() + 2.0, line_height(size))
}

/// Shape plain or marked-up text. Rich styles survive wrapping and clipping.
fn shape_node(
    t: &mut Text,
    theme: &Theme,
    n: &Node,
    width: Option<f32>,
    s: f32,
    link_color: Option<u32>,
) -> Option<(Buffer, Option<markup::Markup>)> {
    let Kind::Text {
        text,
        style,
        align,
        max_lines,
        markup,
        ..
    } = &n.kind
    else {
        return None;
    };
    let (size, weight, _) = text_spec(theme, n)?;
    let size = size * s;
    let font = if *style == TextStyle::Code {
        "monospace"
    } else {
        &theme.font
    };
    if !markup {
        let text = if *style == TextStyle::Code {
            std::borrow::Cow::Owned(text.replace('\t', "    "))
        } else {
            std::borrow::Cow::Borrowed(text.as_str())
        };
        return Some((
            shape(t, &text, font, size, weight, width, *align, *max_lines),
            None,
        ));
    }
    let m = markup::parse(&clean(text));
    let attrs = Attrs::new().family(family(font)).weight(Weight(weight));
    let align = match align {
        TextAlign::Start => None,
        TextAlign::Center => Some(TAlign::Center),
        TextAlign::End => Some(TAlign::End),
    };
    let build = |t: &mut Text, input: &str, width| {
        let mut b = Buffer::new(&mut t.fonts, Metrics::new(size, line_height(size)));
        b.set_wrap(&mut t.fonts, Wrap::WordOrGlyph);
        b.set_size(&mut t.fonts, width, None);
        // A truncated buffer differs at its last line. Keep the styling of
        // the unchanged prefix; the synthetic ellipsis is not itself a link.
        let common = input
            .bytes()
            .zip(m.text.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        // (`floor_char_boundary`, before Rust 1.91.)
        let common = (0..=common.min(input.len()))
            .rev()
            .find(|&i| input.is_char_boundary(i))
            .unwrap_or(0);
        let spans = m
            .spans
            .iter()
            .enumerate()
            .take_while(|(_, (r, _))| r.start < common)
            .map(|(i, (r, style))| {
                let mut a = attrs.clone().metadata(i + 1);
                if style.bold {
                    a = a.weight(Weight(700));
                }
                if style.italic {
                    a = a.style(cosmic_text::Style::Italic);
                }
                if style.link != 0
                    && let Some(color) = link_color
                {
                    let [r, g, b, a8] = color.to_be_bytes();
                    a = a.color(cosmic_text::Color::rgba(r, g, b, a8));
                }
                (&input[r.start..r.end.min(common)], a)
            })
            .chain(std::iter::once((&input[common..], attrs.clone())));
        b.set_rich_text(&mut t.fonts, spans, &attrs, Shaping::Advanced, align);
        b
    };
    let b = limit(t, &m.text, width, *max_lines, build);
    Some((b, Some(m)))
}

pub(super) fn icon_source(src: &str) -> bool {
    let src = src.trim();
    !src.is_empty()
        && !src.starts_with(['.', '~'])
        && !src.contains(['/', ':'])
        && !src.rsplit_once('.').is_some_and(|(_, ext)| {
            ["png", "jpeg", "jpg", "webp", "gif"]
                .iter()
                .any(|e| ext.eq_ignore_ascii_case(e))
        })
}

/// Draw `buffer` with its top left at (`x`, `y`) pixels.
fn draw_text(t: &mut Text, pm: &mut Pixmap, buffer: &Buffer, x: f32, y: f32, rgba: u32) {
    let [r, g, b, a] = rgba.to_be_bytes();
    let (w, h) = (pm.width() as i32, pm.height() as i32);
    let (x, y) = (x.round() as i32, y.round() as i32);
    let data = pm.data_mut();
    buffer.draw(
        &mut t.fonts,
        &mut t.glyphs,
        cosmic_text::Color::rgba(r, g, b, a),
        |gx, gy, gw, gh, c| {
            let alpha = c.a() as f32 / 255.0;
            if alpha <= 0.0 {
                return;
            }
            let src = [c.r(), c.g(), c.b()].map(|v| v as f32 * alpha);
            for py in (y + gy).max(0)..(y + gy + gh as i32).min(h) {
                for px in (x + gx).max(0)..(x + gx + gw as i32).min(w) {
                    let i = ((py * w + px) * 4) as usize;
                    let d = &mut data[i..i + 4];
                    let keep = 1.0 - alpha;
                    for k in 0..3 {
                        d[k] = (src[k] + d[k] as f32 * keep).round().min(255.0) as u8;
                    }
                    d[3] = (alpha * 255.0 + d[3] as f32 * keep).round().min(255.0) as u8;
                }
            }
        },
    );
}

// -- shapes and images -----------------------------------------------------

/// A sideways scroll area's page dots (`Node::dots`): how big, how far
/// apart (center to center) and above its bottom edge, logical pixels;
/// and how faint the pages it isn't on are.
const DOT: f32 = 6.0;
const DOT_PITCH: f32 = 12.0;
const DOT_INSET: f32 = 8.0;
const DOT_DIM: f32 = 0.35;

/// `rgba` with its alpha times `f`.
fn fade(rgba: u32, f: f32) -> u32 {
    crate::doc::fade(rgba, f as f64)
}

fn fill_rounded(pm: &mut Pixmap, r: (f32, f32, f32, f32), radius: f32, rgba: u32) {
    if rgba & 0xff == 0 {
        return;
    }
    let path = crate::doc::rounded(r.0, r.1, r.2, r.3, radius);
    crate::doc::fill(pm, path.as_ref(), rgba);
}

fn stroke_rounded(pm: &mut Pixmap, r: (f32, f32, f32, f32), radius: f32, width: f32, rgba: u32) {
    if rgba & 0xff == 0 || width <= 0.0 {
        return;
    }
    let h = width / 2.0;
    let path = crate::doc::rounded(r.0 + h, r.1 + h, r.2 - width, r.3 - width, radius - h);
    if let Some(path) = path {
        let stroke = Stroke {
            width,
            ..Stroke::default()
        };
        let paint = crate::doc::solid(rgba);
        pm.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

/// The rim of a glass box: white, this alpha at its top and its bottom.
const GLASS_RIM: (f32, f32) = (0.32, 0.08);

/// A glass box's rim: a `width` stroke inside the rounded rect `r`, white,
/// fading from `GLASS_RIM.0` at the top to `GLASS_RIM.1` at the bottom,
/// times `alpha`.
fn glass_rim(pm: &mut Pixmap, r: (f32, f32, f32, f32), radius: f32, width: f32, alpha: f32) {
    if alpha <= 0.0 || width <= 0.0 || r.2 <= width * 2.0 || r.3 <= width * 2.0 {
        return;
    }
    let h = width / 2.0;
    let Some(path) = crate::doc::rounded(r.0 + h, r.1 + h, r.2 - width, r.3 - width, radius - h)
    else {
        return;
    };
    let white = |a: f32| SkColor::from_rgba(1.0, 1.0, 1.0, (a * alpha).clamp(0.0, 1.0));
    let (Some(top), Some(bottom)) = (white(GLASS_RIM.0), white(GLASS_RIM.1)) else {
        return;
    };
    let Some(shader) = LinearGradient::new(
        Point::from_xy(r.0, r.1),
        Point::from_xy(r.0, r.1 + r.3),
        vec![GradientStop::new(0.0, top), GradientStop::new(1.0, bottom)],
        SpreadMode::Pad,
        Transform::identity(),
    ) else {
        return;
    };
    let paint = Paint {
        shader,
        anti_alias: true,
        ..Paint::default()
    };
    let stroke = Stroke {
        width,
        ..Stroke::default()
    };
    pm.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

/// Draw `src` into the box `r` (pixels) as `fit` says, cut to a rounded
/// rect of `radius`.
fn draw_pixmap(
    pm: &mut Pixmap,
    src: &Pixmap,
    r: (f32, f32, f32, f32),
    fit: Fit,
    radius: f32,
    opacity: f32,
) {
    let (iw, ih) = (src.width() as f32, src.height() as f32);
    if iw <= 0.0 || ih <= 0.0 || r.2 <= 0.0 || r.3 <= 0.0 {
        return;
    }
    let (kx, ky) = match fit {
        Fit::Cover => {
            let k = (r.2 / iw).max(r.3 / ih);
            (k, k)
        }
        Fit::Contain => {
            let k = (r.2 / iw).min(r.3 / ih);
            (k, k)
        }
        Fit::Fill => (r.2 / iw, r.3 / ih),
    };
    let (dw, dh) = (iw * kx, ih * ky);
    let (dx, dy) = (r.0 + (r.2 - dw) / 2.0, r.1 + (r.3 - dh) / 2.0);
    // What shows: the box, or the image inside it.
    let shown = match fit {
        Fit::Contain => (dx, dy, dw, dh),
        _ => r,
    };
    let Some(path) = crate::doc::rounded(shown.0, shown.1, shown.2, shown.3, radius) else {
        return;
    };
    let shader = Pattern::new(
        src.as_ref(),
        SpreadMode::Pad,
        FilterQuality::Bicubic,
        opacity.clamp(0.0, 1.0),
        Transform::from_row(kx, 0.0, 0.0, ky, dx, dy),
    );
    let paint = Paint {
        shader,
        anti_alias: true,
        ..Paint::default()
    };
    pm.fill_path(
        &path,
        &paint,
        FillRule::Winding,
        Transform::identity(),
        None,
    );
}

/// How much of the theme's `surface` alpha tints a glass box.
const GLASS_TINT: f32 = 0.6;
/// How much of the theme's `surface` alpha an overlay button's
/// background has.
const OVERLAY_TINT: f32 = 0.55;

/// Paint the part of `g`'s picture under the rect `r` (pixels) of a tree
/// whose top left is at `origin` on the output (logical pixels), at scale
/// `s`, cut to a rounded rect of `radius`, with `alpha`.
fn draw_glass(
    pm: &mut Pixmap,
    g: &Glass,
    origin: (f32, f32),
    r: (f32, f32, f32, f32),
    s: f32,
    radius: f32,
    alpha: f32,
) {
    let img = &g.image;
    if r.2 <= 0.0 || r.3 <= 0.0 || img.width == 0 || img.height == 0 {
        return;
    }
    // Picture pixels per logical pixel.
    let kx = img.width as f32 / g.size.0.max(1.0);
    let ky = img.height as f32 / g.size.1.max(1.0);
    // The part under `r`, with a margin for the filter, cut out.
    let (lx, ly) = (origin.0 + r.0 / s, origin.1 + r.1 / s);
    let clamp = |v: f32, max: u32| (v.max(0.0) as u32).min(max);
    let x0 = clamp((lx * kx).floor() - 2.0, img.width - 1);
    let y0 = clamp((ly * ky).floor() - 2.0, img.height - 1);
    let x1 = clamp(((lx + r.2 / s) * kx).ceil() + 2.0, img.width).max(x0 + 1);
    let y1 = clamp(((ly + r.3 / s) * ky).ceil() + 2.0, img.height).max(y0 + 1);
    let (cw, ch) = (x1 - x0, y1 - y0);
    let Some(mut crop) = Pixmap::new(cw, ch) else {
        return;
    };
    let stride = img.width as usize * 4;
    for (row, out) in crop
        .data_mut()
        .chunks_exact_mut(cw as usize * 4)
        .enumerate()
    {
        let from = (y0 as usize + row) * stride + x0 as usize * 4;
        let line = &img.data[from..from + cw as usize * 4];
        for (o, p) in (out.as_chunks_mut::<4>().0.iter_mut()).zip(line.as_chunks::<4>().0) {
            *o = [p[2], p[1], p[0], p[3]];
        }
    }
    let Some(path) = crate::doc::rounded(r.0, r.1, r.2, r.3, radius) else {
        return;
    };
    // Picture pixels of the crop to the tree's pixels.
    let at = Transform::from_row(
        s / kx,
        0.0,
        0.0,
        s / ky,
        (x0 as f32 / kx - origin.0) * s,
        (y0 as f32 / ky - origin.1) * s,
    );
    let shader = Pattern::new(
        crop.as_ref(),
        SpreadMode::Pad,
        FilterQuality::Bicubic,
        alpha.clamp(0.0, 1.0),
        at,
    );
    let paint = Paint {
        shader,
        anti_alias: true,
        ..Paint::default()
    };
    pm.fill_path(
        &path,
        &paint,
        FillRule::Winding,
        Transform::identity(),
        None,
    );
}

/// `src` drawn to cover a `w` x `h` pixmap, blurred with `sigma`. Drawn
/// larger first, so the edges don't fade.
fn blurred(src: &Pixmap, w: u32, h: u32, sigma: f32) -> Option<Pixmap> {
    let m = (3.0 * sigma).ceil() as u32;
    let (bw, bh) = (w + 2 * m, h + 2 * m);
    let mut big = Pixmap::new(bw, bh)?;
    draw_pixmap(
        &mut big,
        src,
        (0.0, 0.0, bw as f32, bh as f32),
        Fit::Cover,
        0.0,
        1.0,
    );
    let (bwu, bhu) = (bw as usize, bh as usize);
    let mut planes = vec![vec![0f32; bwu * bhu]; 4];
    for (i, px) in big.data().as_chunks::<4>().0.iter().enumerate() {
        for k in 0..4 {
            planes[k][i] = px[k] as f32;
        }
    }
    for plane in &mut planes {
        for r in crate::shadow::box_radii(sigma as f64) {
            crate::shadow::box_blur(plane, bwu, bhu, r, true);
            crate::shadow::box_blur(plane, bwu, bhu, r, false);
        }
    }
    let mut out = Pixmap::new(w, h)?;
    let data = out.data_mut();
    for y in 0..h as usize {
        for x in 0..w as usize {
            let i = (y + m as usize) * bwu + x + m as usize;
            let o = (y * w as usize + x) * 4;
            let a = planes[3][i].round().clamp(0.0, 255.0);
            data[o + 3] = a as u8;
            for k in 0..3 {
                data[o + k] = planes[k][i].round().clamp(0.0, a) as u8;
            }
        }
    }
    Some(out)
}

/// `sh` under `src` as `draw_pixmap` would draw it into `r`: its shape's
/// alpha, blurred, moved and filled with the shadow's color. `s` is the
/// scale; the shadow is in logical pixels.
#[allow(clippy::too_many_arguments)]
fn draw_shadow(
    pm: &mut Pixmap,
    src: &Pixmap,
    r: (f32, f32, f32, f32),
    fit: Fit,
    radius: f32,
    opacity: f32,
    sh: &IconShadow,
    s: f32,
) {
    if sh.color & 0xff == 0 || r.2 <= 0.0 || r.3 <= 0.0 {
        return;
    }
    let pad = (sh.pad() as f32 * s).ceil();
    let (w, h) = (
        (r.2 + 2.0 * pad).ceil() as u32,
        (r.3 + 2.0 * pad).ceil() as u32,
    );
    let Some(mut shape) = Pixmap::new(w, h) else {
        return;
    };
    draw_pixmap(&mut shape, src, (pad, pad, r.2, r.3), fit, radius, 1.0);
    let (wu, hu) = (w as usize, h as usize);
    let mut alpha: Vec<f32> = (shape.data().as_chunks::<4>().0.iter())
        .map(|px| px[3] as f32 / 255.0)
        .collect();
    for r in crate::shadow::box_radii(sh.softness as f64 / 2.0 * s as f64) {
        crate::shadow::box_blur(&mut alpha, wu, hu, r, true);
        crate::shadow::box_blur(&mut alpha, wu, hu, r, false);
    }
    let [cr, cg, cb, ca] = sh.color.to_be_bytes().map(|c| c as f32 / 255.0);
    let color = [cr * ca, cg * ca, cb * ca, ca];
    for (px, a) in shape
        .data_mut()
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(alpha)
    {
        for k in 0..4 {
            px[k] = (color[k] * a * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
    let paint = PixmapPaint {
        opacity: opacity.clamp(0.0, 1.0),
        quality: FilterQuality::Bilinear,
        ..PixmapPaint::default()
    };
    let at = Transform::from_translate(
        r.0 - pad + sh.offset.0 as f32 * s,
        r.1 - pad + sh.offset.1 as f32 * s,
    );
    pm.draw_pixmap(0, 0, shape.as_ref(), &paint, at, None);
}

// -- the painter -----------------------------------------------------------

struct Painter<'a> {
    s: f32,
    theme: &'a Theme,
    text: &'a mut Text,
    res: &'a mut dyn Resources,
    laid: &'a Laid,
    state: &'a State,
    app: Option<&'a str>,
    hits: Vec<Hit>,
    nodes: &'a [&'a Node],
    /// Leave live nodes out, into `live`.
    apart: bool,
    /// Only animated canvases.
    sheets_only: bool,
    /// How many scroll areas (or flips painted on a layer) the node
    /// being painted is in.
    scrolled: u32,
    /// How far the node being painted is scrolled left (by sideways
    /// scroll areas it is in), logical pixels; `dy` is up.
    dx: f32,
    live: Vec<LivePart>,
    /// Scroll areas revealing moved, and their offsets.
    scroll: Vec<(String, f32)>,
    wall: std::cell::OnceCell<jiff::ZonedDateTime>,
    time_due: Option<i64>,
    fields: Vec<FieldInfo>,
    /// The picture behind the tree, and where the tree is on it.
    glass: Option<(&'a Glass, (f32, f32))>,
    visible: Rect,
    /// The node being painted shows: it isn't shown on hover, or the
    /// pointer is inside its nearest tracked ancestor.
    revealed: bool,
    /// The innermost flip the node being painted is in, and whether on
    /// its back.
    flip: Option<(String, bool)>,
}

impl Painter<'_> {
    fn rgba(&self, c: Color) -> u32 {
        self.theme.rgba(c)
    }

    /// Node `index`'s rect, moved up by `dy` and left by `dx`
    /// (scrolling), in pixels.
    fn px(&self, r: Rect, dy: f32) -> (f32, f32, f32, f32) {
        let s = self.s;
        ((r.x - self.dx) * s, (r.y - dy) * s, r.w * s, r.h * s)
    }

    /// `r` moved up by `dy` and left by `dx` (scrolling), logical.
    fn moved(&self, r: Rect, dy: f32) -> Rect {
        Rect {
            x: r.x - self.dx,
            y: r.y - dy,
            ..r
        }
    }

    fn scroll_of(&self, key: Option<&str>) -> f32 {
        let key = key.unwrap_or("");
        (self.state.scroll.iter())
            .find(|(k, _)| k == key)
            .map_or(0.0, |(_, v)| *v)
    }

    /// The value the host shows for node `key` instead of its own.
    fn value_of(&self, key: Option<&str>) -> Option<f64> {
        let key = key?;
        (self.state.values.iter())
            .find(|(k, _)| k == key)
            .map(|(_, v)| *v)
    }

    /// The caret, if `n` is the input that has it.
    fn caret_of(&self, n: &Node) -> Option<&Caret> {
        let c = self.state.focus.as_ref()?;
        (matches!(n.kind, Kind::Input { enabled: true, .. }) && n.key.as_ref() == Some(&c.key))
            .then_some(c)
    }

    fn focused(&self, n: &Node) -> bool {
        self.caret_of(n).is_some()
    }

    /// Paint input `n` in `r` (pixels; `rect`, logical), its corners
    /// `rad` round, over its background: its text and, if it has the
    /// caret, its selection, caret and accent border.
    #[allow(clippy::too_many_arguments)]
    fn input(
        &mut self,
        pm: &mut Pixmap,
        n: &Node,
        rect: Rect,
        r: (f32, f32, f32, f32),
        rad: f32,
        fg: u32,
        alpha: f32,
    ) {
        let Kind::Input {
            value,
            placeholder,
            secret,
            ..
        } = &n.kind
        else {
            return;
        };
        let (s, theme) = (self.s, self.theme);
        let caret = self.caret_of(n).cloned();
        let key = n.key.as_deref();
        let text = (self.state.inputs.iter())
            .find(|(k, _)| Some(k.as_str()) == key)
            .map_or(value.as_str(), |(_, t)| t.as_str());
        let (shown, starts) = shown_text(text, *secret);
        let size = theme.font_size.max(1.0) * s;
        let line_h = line_height(size);
        let buffer = shape(
            self.text,
            &shown,
            &theme.font,
            size,
            400,
            None,
            TextAlign::Start,
            None,
        );
        // Where a caret can go, in the text's bytes, logical pixels.
        let edges: Vec<(usize, f32)> = (crate::text::caret_edges(&buffer).into_iter())
            .map(|(i, x)| (real_index(&starts, i, text.len()), x / s))
            .collect();
        let (pad, _) = layout::input_padding(theme);
        let room = (rect.w - 2.0 * pad - 1.0).max(0.0);
        let text_w = edges.last().map_or(0.0, |e| e.1);
        let scroll = match &caret {
            Some(c) => {
                let cx = x_at(&edges, c.caret);
                c.scroll.min(cx).max(cx - room)
            }
            None => 0.0,
        }
        .clamp(0.0, (text_w - room).max(0.0));
        if let Some(key) = key {
            self.fields.push(FieldInfo {
                key: key.to_string(),
                scroll,
                edges: edges.clone(),
            });
        }
        // The text is cut to the field, inside its padding.
        let (ix, iw) = ((r.0 + pad * s).round(), (r.2 - 2.0 * pad * s).ceil());
        let Some(mut layer) = Pixmap::new(iw.max(1.0) as u32, r.3.ceil().max(1.0) as u32) else {
            return;
        };
        let x0 = -scroll * s;
        let y0 = ((r.3 - line_h) / 2.0).round();
        if let Some(c) = &caret
            && c.anchor != c.caret
        {
            let (a, b) = (x_at(&edges, c.anchor), x_at(&edges, c.caret));
            let sel = (x0 + a.min(b) * s, y0, (a - b).abs() * s, line_h);
            let tint = (theme.get(ThemeColor::Accent) & !0xff) | 0x66;
            fill_rounded(&mut layer, sel, 0.0, fade(tint, alpha));
        }
        let (b, x, rgba) = match placeholder {
            Some(p) if text.is_empty() => {
                let b = shape(
                    self.text,
                    p,
                    &theme.font,
                    size,
                    400,
                    None,
                    TextAlign::Start,
                    None,
                );
                (b, 0.0, theme.get(ThemeColor::Muted))
            }
            _ => (buffer, x0, fg),
        };
        // cosmic-text draws glyphs without their color's alpha: drawn
        // opaque on a layer of their own, which brings the alpha.
        if let Some(mut glyphs) = Pixmap::new(layer.width(), layer.height()) {
            draw_text(self.text, &mut glyphs, &b, x, y0, rgba | 0xff);
            let paint = PixmapPaint {
                opacity: (rgba & 0xff) as f32 / 255.0 * alpha,
                ..PixmapPaint::default()
            };
            layer.draw_pixmap(0, 0, glyphs.as_ref(), &paint, Transform::identity(), None);
        }
        if let Some(c) = &caret
            && c.shown
        {
            let x = (x0 + x_at(&edges, c.caret) * s).round();
            let bar = (x, y0, s.round().max(1.0), line_h);
            fill_rounded(&mut layer, bar, 0.0, fade(fg, alpha));
        }
        pm.draw_pixmap(
            ix as i32,
            r.1.round() as i32,
            layer.as_ref(),
            &PixmapPaint::default(),
            Transform::identity(),
            None,
        );
        if caret.is_some() {
            let accent = fade(theme.get(ThemeColor::Accent), alpha);
            stroke_rounded(pm, r, rad, 1.5 * s, accent);
        } else if n.look.border.is_none() {
            let border = fade(theme.get(ThemeColor::Border), alpha);
            stroke_rounded(pm, r, rad, s, border);
        }
    }

    /// Scroll area `i`'s (`rect`) offset `offset`, moved to show the
    /// nodes in it that start asking to be revealed. Those in a scroll
    /// area inside it are that area's to show.
    fn reveal(&self, i: usize, rect: Rect, mut offset: f32, horizontal: bool) -> f32 {
        let end = i + self.nodes[i].count();
        let mut j = i + 1;
        while j < end {
            let n = self.nodes[j];
            if let Kind::Scroll { .. } = n.kind {
                j += n.count();
                continue;
            }
            if n.reveal
                && let Some(key) = &n.key
                && !self.state.revealed.contains(key)
            {
                let r = self.laid.rects[j];
                let (top, len, room) = match horizontal {
                    false => (r.y - rect.y, r.h, rect.h),
                    true => (r.x - rect.x, r.w, rect.w),
                };
                if top + len > offset + room {
                    offset = top + len - room;
                }
                if top < offset {
                    offset = top;
                }
            }
            j += 1;
        }
        offset
    }

    /// Paint node `*index` (and its children) onto `pm`, scrolled up by
    /// `dy`, on a background whose text color is `fg`, with every alpha
    /// times `alpha`. `live` is false for nodes the pointer can't reach
    /// (cut off by a scroll area).
    fn node(
        &mut self,
        pm: &mut Pixmap,
        index: &mut usize,
        dy: f32,
        fg: u32,
        alpha: f32,
        live: bool,
    ) {
        let i = *index;
        let n = self.nodes[i];
        *index += 1;
        let rect = self.laid.rects[i];
        let r = self.px(rect, dy);
        let key = n.key.as_deref();
        let hovered = key.is_some() && self.state.hovered.as_deref() == key;
        let pressed = key.is_some() && self.state.pressed.as_deref() == key;
        let mut look = n.look;
        if hovered && let Some(h) = &n.hover {
            look = look.with(h);
        }
        let alpha = alpha * look.opacity.unwrap_or(1.0).clamp(0.0, 1.0);
        let hidden = n.shown == Shown::Hover && !self.revealed;
        if alpha <= 0.0 || rect.w <= 0.0 || rect.h <= 0.0 || hidden {
            return self.skip_children(index, n);
        }
        let enabled = match n.kind {
            Kind::Button { enabled, .. }
            | Kind::Slider { enabled, .. }
            | Kind::Toggle { enabled, .. }
            | Kind::Input { enabled, .. } => enabled,
            _ => true,
        };
        if live
            && let Some(key) = key
            && n.tracked()
            && let Some(visible) = intersect(self.visible, self.moved(rect, dy))
        {
            let mut snaps = Vec::new();
            let mut horizontal = false;
            if let Kind::Scroll {
                snap,
                horizontal: h,
            } = n.kind
            {
                horizontal = h;
                let mut j = i + 1;
                for c in n.children.iter().filter(|_| snap) {
                    let (at, first) = (self.laid.rects[j], self.laid.rects[i + 1]);
                    snaps.push(match h {
                        false => at.y - first.y,
                        true => at.x - first.x,
                    });
                    j += c.count();
                }
            }
            let (flip_of, back) = match n.kind {
                Kind::Flip { .. } => (Some(key.to_string()), false),
                _ => match &self.flip {
                    Some((k, back)) => (Some(k.clone()), *back),
                    None => (None, false),
                },
            };
            self.hits.push(Hit {
                key: key.to_string(),
                kind: n.kind.name(),
                rect: visible,
                enabled,
                content: self.laid.content[i],
                snaps,
                horizontal,
                link: None,
                swipe: n.handlers.swipe,
                wheel: n.handlers.scroll,
                press: n.handlers.click
                    || n.drag.is_some()
                    || matches!(
                        n.kind,
                        Kind::Button { .. }
                            | Kind::Slider { .. }
                            | Kind::Toggle { .. }
                            | Kind::Input { .. }
                    ),
                drag: n.drag.is_some(),
                flip: n.flip,
                flip_of,
                back,
            });
        }
        // Painted on its own by the host, as it moves.
        let moves = match self.sheets_only {
            true => matches!(n.kind, Kind::Canvas { anim: Some(_), .. }),
            false => {
                n.kind.moves()
                    || matches!(n.kind, Kind::Time { .. } if n.children.is_empty())
                    || self.focused(n)
            }
        };
        // A still leaf over one left out goes on a layer of its own too,
        // above it: painted into the image, it would end up under it.
        // Not glass, which is painted from the picture behind the whole
        // tree: it stays under what moves.
        let glass = matches!(
            n.kind,
            Kind::Box {
                variant: Some(BoxVariant::Glass)
            }
        );
        let over = n.children.is_empty()
            && !glass
            && (self.live.iter()).any(|p| intersect(p.rect, rect).is_some());
        if self.apart && self.scrolled == 0 && (moves || over) {
            self.live.push(LivePart {
                index: i,
                rect,
                alpha,
                node: Node {
                    children: Vec::new(),
                    ..n.clone()
                },
            });
            return self.skip_children(index, n);
        }
        let s = self.s;
        let theme = self.theme;
        let mut fg = fg;
        // Kinds with a look of their own.
        let mut radius = look.radius.map(|v| v * s);
        let mut background = look.background.map(|c| self.rgba(c));
        match &n.kind {
            Kind::Box {
                variant: Some(variant),
            } => {
                let (bg, rad) = match variant {
                    BoxVariant::Glass if self.glass.is_some() => {
                        // The tint over the picture.
                        let surface = theme.get(ThemeColor::Surface);
                        let a = ((surface & 0xff) as f32 * GLASS_TINT).round() as u32;
                        background = background.or(Some((surface & !0xff) | a));
                        (ThemeColor::Surface, theme.radius * s)
                    }
                    BoxVariant::Card | BoxVariant::Glass => (ThemeColor::Card, theme.radius * s),
                    BoxVariant::Inset => (ThemeColor::Inset, theme.radius * s),
                    BoxVariant::Badge => (ThemeColor::Badge, r.3 / 2.0),
                };
                background = background.or(Some(theme.get(bg)));
                radius = radius.or(Some(rad));
                if *variant == BoxVariant::Badge {
                    fg = theme.get(ThemeColor::BadgeText);
                }
            }
            Kind::Button {
                variant, selected, ..
            } => {
                radius = radius.or(Some(theme.radius * s));
                let filled = *variant == ButtonVariant::Filled || *selected;
                let base = match (filled, variant) {
                    (true, _) => Some(theme.get(ThemeColor::Accent)),
                    (false, ButtonVariant::Ghost) => Some(theme.get(ThemeColor::Card)),
                    (false, ButtonVariant::Overlay) => {
                        let surface = theme.get(ThemeColor::Surface);
                        let a = ((surface & 0xff) as f32 * OVERLAY_TINT).round() as u32;
                        Some((surface & !0xff) | a)
                    }
                    _ => None,
                };
                background = background.or(base);
                if filled {
                    fg = theme.get(ThemeColor::AccentText);
                }
            }
            Kind::Input { .. } => {
                background = background.or(Some(theme.get(ThemeColor::Inset)));
                radius = radius.or(Some(theme.radius * 0.75 * s));
            }
            _ => {}
        }
        let rad = radius.unwrap_or(0.0);
        if glass && let Some((g, origin)) = self.glass {
            draw_glass(pm, g, origin, r, s, rad, alpha);
        }
        if let Some(bg) = background {
            fill_rounded(pm, r, rad, fade(bg, alpha));
        }
        // Buttons light up under the pointer.
        if let Kind::Button { .. } = n.kind
            && enabled
            && (hovered || pressed)
        {
            let c = match pressed {
                true => ThemeColor::Pressed,
                false => ThemeColor::Hover,
            };
            fill_rounded(pm, r, rad, fade(theme.get(c), alpha));
        }
        if let Some(b) = look.border {
            stroke_rounded(pm, r, rad, b.width * s, fade(self.rgba(b.color), alpha));
        } else if glass && self.glass.is_some() {
            glass_rim(pm, r, rad, s, alpha);
        }
        let alpha = match enabled {
            true => alpha,
            false => alpha * 0.4,
        };
        match &n.kind {
            Kind::Divider => {
                fill_rounded(pm, r, 0.0, fade(theme.get(ThemeColor::Divider), alpha));
            }
            Kind::Text { .. } => {
                if let Some((_, _, color)) = text_spec(theme, n) {
                    let link = fade(theme.get(ThemeColor::Accent), alpha);
                    let (b, markup) =
                        shape_node(self.text, theme, n, Some(r.2 + 0.5), s, Some(link)).unwrap();
                    let color = fade(color.unwrap_or(fg), alpha);
                    draw_text(self.text, pm, &b, r.0, r.1, color);
                    if let Some(markup) = markup {
                        self.decorations(pm, n, &b, &markup, r, color, link, live);
                    }
                }
            }
            Kind::Time { at } => {
                let (label, next) = time::label(*at, self.wall.get_or_init(time::local_now));
                if intersect(self.visible, self.moved(rect, dy)).is_some() {
                    self.time_due = self.time_due.into_iter().chain(next).min();
                }
                let b = shape(
                    self.text,
                    &label,
                    &theme.font,
                    theme.font_size * s,
                    400,
                    Some(r.2 + 0.5),
                    TextAlign::Start,
                    Some(1),
                );
                draw_text(
                    self.text,
                    pm,
                    &b,
                    r.0,
                    r.1,
                    fade(theme.get(ThemeColor::Muted), alpha),
                );
            }
            Kind::Icon {
                name,
                color,
                shadow,
                ..
            } => {
                let px = r.2.max(r.3).round().max(1.0) as u32;
                let tint = match color {
                    Some(c) => Some(self.rgba(*c)),
                    None => name.ends_with("-symbolic").then_some(fg),
                };
                if let Some(img) = self.res.icon(name, px)
                    && let Some(src) = pixmap_of(&img, tint)
                {
                    if let Some(sh) = shadow {
                        draw_shadow(pm, &src, r, Fit::Contain, 0.0, alpha, sh, s);
                    }
                    draw_pixmap(pm, &src, r, Fit::Contain, 0.0, alpha);
                }
            }
            Kind::AppIcon { app, shadow, .. } => {
                let px = r.2.min(r.3).round().max(1.0) as u32;
                let app = app.as_deref().or(self.app);
                if let Some(img) = app.and_then(|a| self.res.app_icon(a, px))
                    && let Some(src) = pixmap_of(&img, None)
                {
                    if let Some(sh) = shadow {
                        draw_shadow(pm, &src, r, Fit::Contain, 0.0, alpha, sh, s);
                    }
                    draw_pixmap(pm, &src, r, Fit::Contain, 0.0, alpha);
                }
            }
            Kind::Image {
                src,
                pixels,
                fit,
                radius,
                blur,
                opacity,
                shadow,
            } => {
                let mut tint = None;
                let img = pixels.clone().or_else(|| {
                    let name = src.trim();
                    if icon_source(name)
                        && let Some(icon) =
                            self.res.icon(name, r.2.max(r.3).round().max(1.0) as u32)
                    {
                        tint = name.ends_with("-symbolic").then_some(fg);
                        return Some(icon);
                    }
                    self.res.image(src)
                });
                let src = img.as_deref().and_then(|i| pixmap_of(i, tint));
                let a = alpha * opacity.clamp(0.0, 1.0);
                match src {
                    Some(src) if *blur > 0.0 => {
                        let (w, h) = (r.2.ceil() as u32, r.3.ceil() as u32);
                        if let Some(b) = blurred(&src, w.max(1), h.max(1), blur * s / 2.0) {
                            if let Some(sh) = shadow {
                                draw_shadow(pm, &b, r, Fit::Fill, radius * s, a, sh, s);
                            }
                            draw_pixmap(pm, &b, r, Fit::Fill, radius * s, a);
                        }
                    }
                    Some(src) => {
                        if let Some(sh) = shadow {
                            draw_shadow(pm, &src, r, *fit, radius * s, a, sh, s);
                        }
                        draw_pixmap(pm, &src, r, *fit, radius * s, a)
                    }
                    None => {}
                }
            }
            Kind::Canvas {
                viewbox, commands, ..
            } => {
                let (vw, vh) = (viewbox.0.max(1e-3), viewbox.1.max(1e-3));
                let base = Transform::from_row(r.2 / vw, 0.0, 0.0, r.3 / vh, r.0, r.1);
                let t = &mut *self.text;
                let res = &mut *self.res;
                let font = &theme.font;
                let mut text = |pm: &mut Pixmap, l: canvas::Label| {
                    let size = l.size.max(1.0);
                    let weight = if l.bold { 700 } else { 400 };
                    let b = shape(t, l.text, font, size, weight, None, TextAlign::Start, None);
                    let (w, _) = extent(&b);
                    let x = match l.align {
                        TextAlign::Start => l.x,
                        TextAlign::Center => l.x - w / 2.0,
                        TextAlign::End => l.x - w,
                    };
                    draw_text(t, pm, &b, x, l.y - line_height(size) / 2.0, l.rgba);
                };
                let mut image = |source: &canvas::ImageSource, px: u32| match source {
                    canvas::ImageSource::App(app) => res.app_icon(app, px),
                    canvas::ImageSource::Icon(name) => res.icon(name, px),
                    canvas::ImageSource::File(src) => res.image(src),
                    canvas::ImageSource::Pixels(p) => Some(p.clone()),
                };
                canvas::paint(commands, pm, base, theme, alpha, &mut text, &mut image);
            }
            Kind::Slider {
                value,
                min,
                max,
                live: lv,
                ..
            } => {
                let dragged = (self.state.sliders.iter())
                    .find(|(k, _)| Some(k.as_str()) == key)
                    .map(|(_, v)| *v);
                let v = (dragged.or_else(|| self.value_of(key)))
                    .unwrap_or_else(|| live_value(*value, *lv, self.state.now));
                let f = fraction(v, *min, *max);
                let knob = (r.3 / 2.0 - 2.0 * s).max(2.0 * s);
                let knob = if (hovered || pressed) && enabled {
                    knob + s
                } else {
                    knob
                };
                let th = 4.0 * s;
                let (x0, x1) = (r.0 + knob, r.0 + r.2 - knob);
                let cy = r.1 + r.3 / 2.0;
                let track = (x0, cy - th / 2.0, (x1 - x0).max(0.0), th);
                fill_rounded(
                    pm,
                    track,
                    th / 2.0,
                    fade(theme.get(ThemeColor::Track), alpha),
                );
                let at = x0 + (x1 - x0) * f;
                let done = (x0, cy - th / 2.0, at - x0, th);
                fill_rounded(
                    pm,
                    done,
                    th / 2.0,
                    fade(theme.get(ThemeColor::Accent), alpha),
                );
                let dot = PathBuilder::from_circle(at, cy, knob);
                crate::doc::fill(pm, dot.as_ref(), fade(0xffffffff, alpha));
            }
            Kind::Toggle { value, .. } => {
                let track = match value {
                    true => ThemeColor::Accent,
                    false => ThemeColor::Track,
                };
                fill_rounded(pm, r, r.3 / 2.0, fade(theme.get(track), alpha));
                let k = r.3 / 2.0 - 2.0 * s;
                let cx = match value {
                    true => r.0 + r.2 - r.3 / 2.0,
                    false => r.0 + r.3 / 2.0,
                };
                let dot = PathBuilder::from_circle(cx, r.1 + r.3 / 2.0, k.max(1.0));
                crate::doc::fill(pm, dot.as_ref(), fade(0xffffffff, alpha));
            }
            Kind::Progress {
                vertical,
                value,
                max,
                live: lv,
                indeterminate,
                ..
            } => {
                let (length, thickness) = if *vertical { (r.3, r.2) } else { (r.2, r.3) };
                let radius = thickness / 2.0;
                fill_rounded(pm, r, radius, fade(theme.get(ThemeColor::Track), alpha));
                let accent = fade(theme.get(ThemeColor::Accent), alpha);
                let (share, phase) = if *indeterminate {
                    // A third of the track, at its phase along it.
                    let phase = self.value_of(key).unwrap_or(0.0).clamp(0.0, 1.0) as f32;
                    (1.0 / 3.0, phase)
                } else {
                    let v = (self.value_of(key))
                        .unwrap_or_else(|| live_value(*value, *lv, self.state.now));
                    (fraction(v, 0.0, *max), 0.0)
                };
                if share > 0.0 {
                    let filled = (length * share).max(thickness).min(length);
                    let offset = (length - filled) * phase;
                    let done = if *vertical {
                        (r.0, r.1 + length - offset - filled, thickness, filled)
                    } else {
                        (r.0 + offset, r.1, filled, thickness)
                    };
                    fill_rounded(pm, done, radius, accent);
                }
            }
            Kind::Input { .. } => self.input(pm, n, rect, r, rad, fg, alpha),
            _ => {}
        }
        // What shows on hover in it, from here on: whether the pointer is
        // inside this node, if it is tracked.
        let revealed = self.revealed;
        if n.tracked() {
            self.revealed = key.is_some_and(|k| self.state.inside.iter().any(|i| i == k));
        }
        // The children; a scroll area's on a layer of their own, cut to
        // it and moved by its offset; a flip's side showing.
        if let Kind::Flip { .. } = n.kind {
            self.flip_sides(pm, index, n, rect, r, dy, fg, alpha, live);
        } else if let Kind::Scroll { horizontal, .. } = n.kind {
            let content = self.laid.content[i];
            let room = if horizontal { rect.w } else { rect.h };
            let max = (content - room).max(0.0);
            let was = self.scroll_of(key).clamp(0.0, max);
            // A new offset asked for, then what starts asking to be shown.
            let asked = match (n.offset, key) {
                (Some(at), Some(k))
                    if !(self.state.placed.iter()).any(|(p, v)| p == k && (v - at).abs() < 0.5) =>
                {
                    at.clamp(0.0, max)
                }
                _ => was,
            };
            let offset = self.reveal(i, rect, asked, horizontal).clamp(0.0, max);
            if offset != was
                && let Some(key) = key
            {
                self.scroll.push((key.to_string(), offset));
            }
            let mut layer = Pixmap::new(pm.width(), pm.height());
            let mask = clip(pm, r);
            match (&mut layer, mask) {
                (Some(layer), Some(mask)) => {
                    self.scrolled += 1;
                    let visible = self.visible;
                    self.visible = intersect(visible, self.moved(rect, dy)).unwrap_or_default();
                    let (dx, dy) = match horizontal {
                        true => (self.dx + offset, dy),
                        false => (self.dx, dy + offset),
                    };
                    let outer = std::mem::replace(&mut self.dx, dx);
                    for _ in 0..n.children.len() {
                        self.node(layer, index, dy, fg, alpha, live);
                    }
                    self.dx = outer;
                    self.visible = visible;
                    self.scrolled -= 1;
                    pm.draw_pixmap(
                        0,
                        0,
                        layer.as_ref(),
                        &PixmapPaint::default(),
                        Transform::identity(),
                        Some(&mask),
                    );
                }
                _ => self.skip_children(index, n),
            }
            if horizontal && let Some(color) = n.dots {
                let color = color.map_or(fg, |c| self.rgba(c));
                self.page_dots(pm, i, n, rect, dy, max, offset, fade(color, alpha));
            }
        } else {
            for _ in 0..n.children.len() {
                self.node(pm, index, dy, fg, alpha, live);
            }
        }
        self.revealed = revealed;
    }

    /// Sideways scroll area `n`'s (node `i`, at `rect`) page dots, over
    /// its bottom edge: one a page (`layout::snap_stops`), and over
    /// them the one it is on at `offset`, between two as it moves.
    #[allow(clippy::too_many_arguments)]
    fn page_dots(
        &self,
        pm: &mut Pixmap,
        i: usize,
        n: &Node,
        rect: Rect,
        dy: f32,
        max: f32,
        offset: f32,
        color: u32,
    ) {
        let first = self.laid.rects.get(i + 1).map_or(rect.x, |r| r.x);
        let mut snaps = Vec::with_capacity(n.children.len());
        let mut j = i + 1;
        for c in &n.children {
            snaps.push(self.laid.rects[j].x - first);
            j += c.count();
        }
        let stops = layout::snap_stops(&snaps, max);
        if stops.len() < 2 {
            return;
        }
        let s = self.s;
        let r = self.px(rect, dy);
        let (size, pitch, inset) = (DOT * s, DOT_PITCH * s, DOT_INSET * s);
        let cy = r.1 + r.3 - inset - size / 2.0;
        let x0 = r.0 + r.2 / 2.0 - pitch * (stops.len() - 1) as f32 / 2.0;
        for k in 0..stops.len() {
            let dot = PathBuilder::from_circle(x0 + pitch * k as f32, cy, size / 2.0);
            crate::doc::fill(pm, dot.as_ref(), fade(color, DOT_DIM));
        }
        let at = layout::snap_position(&stops, offset);
        let dot = PathBuilder::from_circle(x0 + pitch * at, cy, size / 2.0);
        crate::doc::fill(pm, dot.as_ref(), color);
    }

    /// Paint flip `n`'s side showing (`rect`; `r`, in pixels): its front
    /// as it is; its back, or either while it turns, on a layer cut to
    /// its rect (squeezed sideways, turning). Only a settled side's nodes
    /// have hits.
    #[allow(clippy::too_many_arguments)]
    fn flip_sides(
        &mut self,
        pm: &mut Pixmap,
        index: &mut usize,
        n: &Node,
        rect: Rect,
        r: (f32, f32, f32, f32),
        dy: f32,
        fg: u32,
        alpha: f32,
        live: bool,
    ) {
        let key = n.key.clone();
        let t = (self.state.flips.iter())
            .find(|(k, _)| Some(k) == key.as_ref())
            .map_or(0.0, |(_, t)| t.clamp(0.0, 1.0));
        let (Some(front), Some(back)) = (n.children.first(), n.children.get(1)) else {
            // Not a front and a back: whatever it has, as a column.
            for _ in 0..n.children.len() {
                self.node(pm, index, dy, fg, alpha, live);
            }
            return;
        };
        let on_back = t >= 0.5;
        let outer = std::mem::replace(&mut self.flip, key.map(|k| (k, on_back)));
        if t <= 0.0 {
            self.node(pm, index, dy, fg, alpha, live);
            *index += back.count();
        } else {
            let settled = t >= 1.0;
            if on_back {
                *index += front.count();
            }
            let mut layer = Pixmap::new(pm.width(), pm.height());
            match (&mut layer, clip(pm, r)) {
                (Some(layer), Some(mask)) => {
                    self.scrolled += 1;
                    let visible = self.visible;
                    let cut = self.moved(rect, dy);
                    self.visible = intersect(visible, cut).unwrap_or_default();
                    self.node(layer, index, dy, fg, alpha, live && settled);
                    self.visible = visible;
                    self.scrolled -= 1;
                    // Squeezed toward its middle: the front from whole to
                    // nothing in the first half, the back back out after.
                    let sx = (std::f32::consts::PI * t).cos().abs();
                    if settled || sx > 0.01 {
                        let sx = if settled { 1.0 } else { sx };
                        if !settled {
                            shade(layer, r, 1.0 - sx, !on_back);
                        }
                        let cx = r.0 + r.2 / 2.0;
                        let xf = Transform::from_row(sx, 0.0, 0.0, 1.0, cx * (1.0 - sx), 0.0);
                        let paint = PixmapPaint {
                            quality: FilterQuality::Bilinear,
                            ..PixmapPaint::default()
                        };
                        pm.draw_pixmap(0, 0, layer.as_ref(), &paint, xf, Some(&mask));
                    }
                }
                _ => match on_back {
                    true => *index += back.count(),
                    false => *index += front.count(),
                },
            }
            if !on_back {
                *index += back.count();
            }
        }
        // Anything after a front and a back isn't shown.
        for c in &n.children[2..] {
            *index += c.count();
        }
        self.flip = outer;
    }

    #[allow(clippy::too_many_arguments)]
    fn decorations(
        &mut self,
        pm: &mut Pixmap,
        n: &Node,
        b: &Buffer,
        markup: &markup::Markup,
        r: (f32, f32, f32, f32),
        fg: u32,
        accent: u32,
        interactive: bool,
    ) {
        let urls: Vec<Arc<str>> = markup.links.iter().map(|s| Arc::from(s.as_str())).collect();
        for line in b.layout_runs() {
            for g in line.glyphs {
                let Some((_, style)) = g.metadata.checked_sub(1).and_then(|i| markup.spans.get(i))
                else {
                    continue;
                };
                let left = g.x.max(0.0);
                let right = (g.x + g.w).min(r.2);
                let bottom = (line.line_top + line.line_height).min(r.3);
                if right <= left || bottom <= line.line_top {
                    continue;
                }
                if style.underline {
                    fill_rounded(
                        pm,
                        (
                            r.0 + left,
                            r.1 + (line.line_y + self.s).min(bottom - 1.0),
                            right - left,
                            self.s,
                        ),
                        0.0,
                        if style.link != 0 { accent } else { fg },
                    );
                }
                let hit = Rect {
                    x: (r.0 + left) / self.s,
                    y: (r.1 + line.line_top) / self.s,
                    w: (right - left) / self.s,
                    h: (bottom - line.line_top) / self.s,
                };
                if interactive
                    && n.handlers.link
                    && let Some(key) = &n.key
                    && let Some(url) = style.link.checked_sub(1).and_then(|i| urls.get(i))
                    && let Some(rect) = intersect(self.visible, hit)
                {
                    let (flip_of, back) = match &self.flip {
                        Some((k, back)) => (Some(k.clone()), *back),
                        None => (None, false),
                    };
                    self.hits.push(Hit {
                        key: key.clone(),
                        kind: "link",
                        enabled: true,
                        content: 0.0,
                        snaps: Vec::new(),
                        horizontal: false,
                        rect,
                        link: Some(url.clone()),
                        swipe: false,
                        wheel: false,
                        press: true,
                        drag: false,
                        flip: None,
                        flip_of,
                        back,
                    });
                }
            }
        }
    }

    fn skip_children(&self, index: &mut usize, n: &Node) {
        *index += n.count() - 1;
    }
}

fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    let w = (a.x + a.w).min(b.x + b.w) - x;
    let h = (a.y + a.h).min(b.y + b.h) - y;
    (w > 0.0 && h > 0.0).then_some(Rect { x, y, w, h })
}

/// A mask of rect `r` (pixels) on `pm`.
fn clip(pm: &Pixmap, r: (f32, f32, f32, f32)) -> Option<Mask> {
    let mut mask = Mask::new(pm.width(), pm.height())?;
    let path = crate::doc::rounded(r.0, r.1, r.2, r.3, 0.0)?;
    mask.fill_path(&path, FillRule::Winding, false, Transform::identity());
    Some(mask)
}

/// How dark a turning flip's narrowing edge gets, at most.
const FLIP_SHADE: f32 = 0.15;

/// Darken what is painted on `layer` in rect `r` (pixels), as a side
/// turning away: from nothing at one edge to `FLIP_SHADE` times `depth`
/// (0 to 1) at the other, the right one if `right`.
fn shade(layer: &mut Pixmap, r: (f32, f32, f32, f32), depth: f32, right: bool) {
    let a = (FLIP_SHADE * depth.clamp(0.0, 1.0)).clamp(0.0, 1.0);
    let (Some(clear), Some(dark), Some(rect)) = (
        SkColor::from_rgba(0.0, 0.0, 0.0, 0.0),
        SkColor::from_rgba(0.0, 0.0, 0.0, a),
        SkRect::from_xywh(r.0, r.1, r.2.max(1.0), r.3.max(1.0)),
    ) else {
        return;
    };
    let (from, to) = match right {
        true => (clear, dark),
        false => (dark, clear),
    };
    let Some(shader) = LinearGradient::new(
        Point::from_xy(r.0, r.1),
        Point::from_xy(r.0 + r.2, r.1),
        vec![GradientStop::new(0.0, from), GradientStop::new(1.0, to)],
        SpreadMode::Pad,
        Transform::identity(),
    ) else {
        return;
    };
    let paint = Paint {
        shader,
        anti_alias: false,
        // Only over what is there.
        blend_mode: BlendMode::SourceAtop,
        ..Paint::default()
    };
    layer.fill_rect(rect, &paint, Transform::identity(), None);
}

/// An input's `text` as shown: on one line (control characters as
/// spaces), or bullets if `secret`; and per char shown, where it starts
/// in what is shown and in `text`.
fn shown_text(text: &str, secret: bool) -> (String, Vec<(usize, usize)>) {
    let mut shown = String::with_capacity(text.len());
    let mut starts = Vec::with_capacity(text.len() + 1);
    for (i, c) in text.char_indices() {
        starts.push((shown.len(), i));
        shown.push(match c {
            _ if secret => '•',
            c if c.is_control() => ' ',
            c => c,
        });
    }
    (shown, starts)
}

/// Byte `i` of a shown text in the text it shows (`len` long).
fn real_index(starts: &[(usize, usize)], i: usize, len: usize) -> usize {
    match starts.binary_search_by_key(&i, |s| s.0) {
        Ok(k) => starts[k].1,
        Err(k) => starts.get(k).map_or(len, |s| s.1),
    }
}

/// The x of a caret at byte `at` (`edges` from `FieldInfo`).
fn x_at(edges: &[(usize, f32)], at: usize) -> f32 {
    (edges.iter())
        .find(|e| e.0 >= at)
        .or(edges.last())
        .map_or(0.0, |e| e.1)
}

/// `v` between `min` and `max`, 0 to 1.
fn fraction(v: f64, min: f64, max: f64) -> f32 {
    if max <= min || max.is_nan() || min.is_nan() || !v.is_finite() {
        return 0.0;
    }
    ((v - min) / (max - min)).clamp(0.0, 1.0) as f32
}

/// A live value at `now` (0: as given).
pub fn live_value(value: f64, live: Option<Live>, now: f64) -> f64 {
    match live {
        Some(l) if now > 0.0 && l.rate.is_finite() => value + l.rate * (now - l.at).max(0.0),
        _ => value,
    }
}
