//! The tree itself: plain data, `Send`, compared by value, with nothing
//! of Lua in it. Handlers are replaced by node keys before a tree leaves
//! the plugin's thread; `handlers` only says which ones a node has.

use super::canvas::Cmd;
use std::sync::Arc;

use crate::image::Image;
pub use crate::shadow::IconShadow;

/// A color a theme names, so a plugin looks native in light and dark.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ThemeColor {
    /// Body text.
    Text,
    /// Secondary text.
    Muted,
    /// Highlights: a filled button, a slider's fill, a selected day.
    Accent,
    /// Text and icons on the accent.
    AccentText,
    /// The popup's background, and a canvas's face.
    Surface,
    Border,
    /// Under the hovered button.
    Hover,
    /// Under the pressed button.
    Pressed,
    /// A slider's or progress bar's empty track.
    Track,
    /// `ui.divider`.
    Divider,
    /// `ui.box{variant = 'card'}`.
    Card,
    /// `ui.box{variant = 'inset'}`.
    Inset,
    /// `ui.box{variant = 'badge'}`, and its text.
    Badge,
    BadgeText,
}

impl ThemeColor {
    /// Every theme color, with its name in Lua (`shell.theme.<name>`).
    pub const ALL: [(&'static str, ThemeColor); 14] = [
        ("text", ThemeColor::Text),
        ("muted", ThemeColor::Muted),
        ("accent", ThemeColor::Accent),
        ("accent_text", ThemeColor::AccentText),
        ("surface", ThemeColor::Surface),
        ("border", ThemeColor::Border),
        ("hover", ThemeColor::Hover),
        ("pressed", ThemeColor::Pressed),
        ("track", ThemeColor::Track),
        ("divider", ThemeColor::Divider),
        ("card", ThemeColor::Card),
        ("inset", ThemeColor::Inset),
        ("badge", ThemeColor::Badge),
        ("badge_text", ThemeColor::BadgeText),
    ];

    pub fn name(self) -> &'static str {
        (Self::ALL.iter())
            .find(|(_, c)| *c == self)
            .map_or("text", |(n, _)| n)
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().find(|(n, _)| *n == name).map(|(_, c)| *c)
    }
}

/// A color: one of the theme's, or 0xRRGGBBAA (not premultiplied).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Color {
    Rgba(u32),
    Theme(ThemeColor),
}

impl Color {
    /// A theme color's name (`accent`), or a CSS color (`#rrggbb`,
    /// `#rrggbbaa`, `rgb(...)`, `red`, `transparent`).
    pub fn parse(s: &str) -> Result<Color, String> {
        let s = s.trim();
        if let Some(c) = ThemeColor::from_name(s) {
            return Ok(Color::Theme(c));
        }
        let c: svgtypes::Color = s
            .parse()
            .map_err(|_| format!("{s:?} is not a color or a theme color"))?;
        Ok(Color::Rgba(u32::from_be_bytes([
            c.red, c.green, c.blue, c.alpha,
        ])))
    }
}

/// What the tree takes from the host's appearance: its colors, font and
/// sizes. Logical pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    pub font: String,
    /// The body text's size; the other styles are relative to it.
    pub font_size: f32,
    /// Per `ThemeColor`, in its order: 0xRRGGBBAA.
    pub colors: [u32; 14],
    /// Corners of boxes and buttons.
    pub radius: f32,
    /// Padding of cards and buttons.
    pub spacing: f32,
    /// `ui.icon` without a `size`.
    pub icon_size: f32,
    /// The icon theme for `ui.icon` and `ui.app_icon` (None: the
    /// desktop's).
    pub icon_theme: Option<String>,
}

impl Default for Theme {
    /// The dock's dark look.
    fn default() -> Self {
        let mut t = Theme {
            font: "sans-serif".into(),
            font_size: 13.0,
            colors: [0; 14],
            radius: 8.0,
            spacing: 8.0,
            icon_size: 16.0,
            icon_theme: None,
        };
        for (c, rgba) in [
            (ThemeColor::Text, 0xffffffff),
            (ThemeColor::Muted, 0xffffff8c),
            (ThemeColor::Accent, 0x81d0ffff),
            (ThemeColor::AccentText, 0x1f1f1fff),
            (ThemeColor::Surface, 0x262626eb),
            (ThemeColor::Border, 0xffffff1f),
            (ThemeColor::Hover, 0xffffff2e),
            (ThemeColor::Pressed, 0xffffff47),
            (ThemeColor::Track, 0xffffff33),
            (ThemeColor::Divider, 0xffffff26),
            (ThemeColor::Card, 0xffffff14),
            (ThemeColor::Inset, 0x0000004d),
            (ThemeColor::Badge, 0xff3b30ff),
            (ThemeColor::BadgeText, 0xffffffff),
        ] {
            t.set(c, rgba);
        }
        t
    }
}

impl Theme {
    pub fn get(&self, c: ThemeColor) -> u32 {
        self.colors[Self::index(c)]
    }

    pub fn set(&mut self, c: ThemeColor, rgba: u32) {
        self.colors[Self::index(c)] = rgba;
    }

    fn index(c: ThemeColor) -> usize {
        (ThemeColor::ALL.iter())
            .position(|(_, k)| *k == c)
            .unwrap_or(0)
    }

    /// `c` as 0xRRGGBBAA.
    pub fn rgba(&self, c: Color) -> u32 {
        match c {
            Color::Rgba(rgba) => rgba,
            Color::Theme(t) => self.get(t),
        }
    }
}

/// A size: logical pixels, or a share of the parent's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Length {
    Px(f32),
    Percent(f32),
}

/// Space on each side, logical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Edges {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl Edges {
    pub fn all(v: f32) -> Self {
        Edges {
            top: v,
            right: v,
            bottom: v,
            left: v,
        }
    }

    /// `v` above and below, `h` on the sides.
    pub fn sym(v: f32, h: f32) -> Self {
        Edges {
            top: v,
            right: h,
            bottom: v,
            left: h,
        }
    }
}

/// Where children go across a row or column, or in a stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Start,
    Center,
    End,
    Stretch,
}

/// How children are spread along a row or column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Justify {
    Start,
    Center,
    End,
    Between,
    Around,
    Evenly,
}

/// Where a stack puts its layers: across (`x`) and down (`y`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub x: Align,
    pub y: Align,
}

impl Default for Place {
    fn default() -> Self {
        Place {
            x: Align::Center,
            y: Align::Center,
        }
    }
}

/// A grid column's width.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Track {
    Px(f32),
    /// A share of what is left.
    Fr(f32),
    /// As wide as its widest cell.
    Auto,
}

/// Size and flex properties, any node.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub width: Option<Length>,
    pub height: Option<Length>,
    pub min_width: Option<Length>,
    pub min_height: Option<Length>,
    pub max_width: Option<Length>,
    pub max_height: Option<Length>,
    /// Takes this share of the room left along its parent's row or
    /// column.
    pub grow: f32,
    /// Between children (between grid columns).
    pub gap: Option<f32>,
    /// Between grid rows; default: `gap`.
    pub row_gap: Option<f32>,
    pub padding: Option<Edges>,
    /// Children across a row or column.
    pub align: Option<Align>,
    /// Children along it.
    pub justify: Option<Justify>,
}

/// A border inside the node's edge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Border {
    pub width: f32,
    pub color: Color,
}

/// How a node is painted under its content: any node; and what changes
/// while it is hovered (`Node::hover`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Look {
    pub background: Option<Color>,
    pub radius: Option<f32>,
    pub border: Option<Border>,
    /// 0 to 1, for the node and everything in it.
    pub opacity: Option<f32>,
}

impl Look {
    /// `self` with what `over` sets over it.
    pub fn with(self, over: &Look) -> Look {
        Look {
            background: over.background.or(self.background),
            radius: over.radius.or(self.radius),
            border: over.border.or(self.border),
            opacity: over.opacity.or(self.opacity),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoxVariant {
    /// A raised panel: the card color, rounded, padded.
    Card,
    /// A sunken one.
    Inset,
    /// A small pill for counts, in the badge colors.
    Badge,
    /// A frosted panel: the blurred picture under it (`Request::glass`)
    /// with a tint, rounded, padded as a card; a card where there is no
    /// picture (in wl-dock).
    Glass,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextStyle {
    /// Larger and bold.
    Title,
    #[default]
    Body,
    /// The body's size, in the muted color.
    Muted,
    /// Smaller.
    Caption,
    /// Monospaced body text.
    Code,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextAlign {
    #[default]
    Start,
    Center,
    End,
}

/// How an image fills its box.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Fit {
    /// All of it, cut to the box.
    #[default]
    Cover,
    /// All of the image, inside the box.
    Contain,
    /// Stretched to the box.
    Fill,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ButtonVariant {
    /// No background but while hovered or pressed.
    #[default]
    Plain,
    /// The accent.
    Filled,
    /// A faint background always.
    Ghost,
    /// A translucent `surface` always: no accent, and it reads over a
    /// picture in either scheme.
    Overlay,
}

/// A value that moves on its own (a playing track's position): `value`
/// at `at` (seconds, the host's clock), changing by `rate` per second.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Live {
    pub rate: f64,
    pub at: f64,
}

/// How an eased value moves from where it is to where it goes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Easing {
    /// Fast, then slowing (cubic).
    #[default]
    Out,
    /// At a steady rate.
    Linear,
    /// Slow, fast, slow (cubic).
    InOut,
}

impl Easing {
    /// Every easing, with its name in Lua.
    pub const ALL: [(&'static str, Easing); 3] = [
        ("out", Easing::Out),
        ("linear", Easing::Linear),
        ("in-out", Easing::InOut),
    ];

    /// How far along (0 to 1) it is a share `p` of the way in time.
    pub fn at(self, p: f64) -> f64 {
        let p = p.clamp(0.0, 1.0);
        match self {
            Easing::Out => {
                let q = 1.0 - p;
                1.0 - q * q * q
            }
            Easing::Linear => p,
            Easing::InOut => match p < 0.5 {
                true => 4.0 * p * p * p,
                false => {
                    let q = -2.0 * p + 2.0;
                    1.0 - q * q * q / 2.0
                }
            },
        }
    }
}

/// What plays an animated canvas: what its parameter `t` is when.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Drive {
    /// `t` runs from 0 to 1 every `period` seconds, for as long as the
    /// canvas shows; with `mirror`, back to 0 over another `period`.
    Loop { period: f32, mirror: bool },
    /// `t` is `value` (0 to 1), eased from the value shown to a new one
    /// over `transition` ms; with `live`, it moves on its own (wrapping
    /// at 1).
    Value {
        value: f64,
        transition: f32,
        live: Option<Live>,
        /// The first time its key shows, it eases from this to `value`
        /// (else it shows `value` at once).
        from: Option<f64>,
        /// While hovered, it eases to this instead of `value`.
        hover: Option<f64>,
        easing: Easing,
    },
}

impl Drive {
    /// A value drive with nothing but its value and transition.
    pub fn value(value: f64, transition: f32) -> Self {
        Drive::Value {
            value,
            transition,
            live: None,
            from: None,
            hover: None,
            easing: Easing::Out,
        }
    }
}

impl Drive {
    /// Whether `t` wraps around at 1 (a loop's or a live value's), so
    /// frames are sampled at `i / n`, not `i / (n - 1)`.
    pub fn wraps(&self) -> bool {
        matches!(
            self,
            Drive::Loop { mirror: false, .. } | Drive::Value { live: Some(_), .. }
        )
    }
}

/// An animated canvas's frames: `draw(c, t)` sampled at `n` values of
/// `t`, and what plays them.
#[derive(Clone, Debug, PartialEq)]
pub struct Frames {
    pub frames: Vec<Vec<Cmd>>,
    pub drive: Drive,
}

impl Frames {
    /// The `t` frame `i` was drawn at.
    pub fn t(&self, i: usize) -> f64 {
        sample(i, self.frames.len(), self.drive.wraps())
    }

    /// The frame showing `t` (0 to 1; wrapping ones may go past).
    pub fn index(&self, t: f64) -> usize {
        frame_at(t, self.frames.len(), self.drive.wraps())
    }
}

/// The `t` of frame `i` of `n`: `i / n` if `t` wraps, else `i / (n - 1)`
/// (so both 0 and 1 have a frame).
pub fn sample(i: usize, n: usize, wraps: bool) -> f64 {
    match (wraps, n) {
        (_, 0 | 1) => 0.0,
        (true, n) => i as f64 / n as f64,
        (false, n) => i as f64 / (n - 1) as f64,
    }
}

/// The frame of `n` nearest to `t`.
pub fn frame_at(t: f64, n: usize, wraps: bool) -> usize {
    if n <= 1 || !t.is_finite() {
        return 0;
    }
    match wraps {
        true => ((t.rem_euclid(1.0) * n as f64).round() as usize) % n,
        false => (t.clamp(0.0, 1.0) * (n - 1) as f64).round() as usize,
    }
}

/// The handlers a node has (kept in its Lua state, by the node's key).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Handlers {
    pub click: bool,
    pub change: bool,
    pub commit: bool,
    pub link: bool,
    pub swipe: bool,
    pub submit: bool,
    /// `on_scroll`: hears the wheel over it (see `Hit::wheel`).
    pub scroll: bool,
    /// A flip's `on_flip`: hears it turn.
    pub flip: bool,
    /// It can be dragged out (`Node::drag`).
    pub drag: bool,
    /// A sideways snapping scroll area's `on_page`: hears the page it
    /// goes to.
    pub page: bool,
}

impl Handlers {
    pub fn any(&self) -> bool {
        self.click
            || self.change
            || self.commit
            || self.link
            || self.swipe
            || self.submit
            || self.scroll
            || self.flip
            || self.drag
            || self.page
    }
}

/// What a node is, with what only that kind has.
#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    /// A flex column.
    Col,
    /// A flex row.
    Row,
    Grid {
        columns: Vec<Track>,
    },
    /// Children layered, the first at the bottom.
    Stack {
        place: Place,
    },
    /// A styled container (a column).
    Box {
        variant: Option<BoxVariant>,
    },
    /// A column that scrolls vertically past `max_height`; the host owns
    /// the offset. With `snap`, it is cut to the children that fit whole,
    /// and the wheel moves it a child at a time. `horizontal`: a row
    /// that scrolls sideways past its width instead (its children keep
    /// their widths), which a drag or a touchpad pans; with `snap`, it
    /// settles with a child at its left edge (pages).
    Scroll {
        snap: bool,
        horizontal: bool,
    },
    /// Flexible space; `size` fixes its length.
    Spacer {
        size: Option<f32>,
    },
    /// A thin line across its parent.
    Divider,
    Text {
        text: String,
        style: TextStyle,
        /// 100 to 900; default: the style's.
        weight: Option<u16>,
        color: Option<Color>,
        /// Logical pixels; default: the style's.
        size: Option<f32>,
        align: TextAlign,
        /// Cut with an ellipsis after this many lines.
        max_lines: Option<u32>,
        /// Interpret the notification spec's text markup.
        markup: bool,
    },
    /// Local time or a relative age, from Unix seconds.
    Time {
        at: i64,
    },
    /// A theme icon by name, or a file.
    Icon {
        name: String,
        size: Option<f32>,
        /// Recolors it (symbolic icons are, with the text's color).
        color: Option<Color>,
        /// Drawn under its shape, so it reads on any background.
        shadow: Option<IconShadow>,
    },
    /// An app's icon, as the dock draws it; None: the widget's app.
    AppIcon {
        app: Option<String>,
        size: Option<f32>,
        shadow: Option<IconShadow>,
    },
    Image {
        /// A file path, a file or HTTP(S) URL, or an icon name.
        src: String,
        pixels: Option<Arc<Image>>,
        fit: Fit,
        radius: f32,
        /// Gaussian blur radius, logical pixels.
        blur: f32,
        opacity: f32,
        shadow: Option<IconShadow>,
    },
    /// Vector drawing in viewbox units, scaled to the node's box.
    /// `commands` is what shows when it doesn't move: an animated one's
    /// first frame (a loop's), or the frame of its value.
    Canvas {
        viewbox: (f32, f32),
        commands: Vec<Cmd>,
        /// Its frames, if it is animated (`frames = n`).
        anim: Option<Box<Frames>>,
    },
    /// Its content is its children (the builder turns `label` and `icon`
    /// into children).
    Button {
        variant: ButtonVariant,
        enabled: bool,
        selected: bool,
        tooltip: Option<String>,
        /// Defaults to true in prompts; false opts out of the arm delay.
        armed: bool,
        shortcut: Option<String>,
    },
    Slider {
        value: f64,
        min: f64,
        max: f64,
        enabled: bool,
        live: Option<Live>,
        /// Ms a new value takes to ease in (never while dragged).
        transition: f32,
    },
    Toggle {
        value: bool,
        enabled: bool,
    },
    Progress {
        vertical: bool,
        value: f64,
        max: f64,
        live: Option<Live>,
        /// A segment sweeps along the track instead of a value.
        indeterminate: bool,
        /// Ms a new value takes to ease in.
        transition: f32,
    },
    /// A one-line text field. The host edits its text: `value` replaces
    /// what is typed only when it differs from the value given last.
    Input {
        value: String,
        /// Shown, muted, while it is empty.
        placeholder: Option<String>,
        /// Drawn as bullets, and never copied.
        secret: bool,
        enabled: bool,
        /// Takes the caret when its surface gets the keyboard.
        autofocus: bool,
    },
    /// An item with a front and a back (its two children), turning over
    /// to show the other; the front sizes it, the back is laid out in
    /// the front's rect and cut to it. The host keeps which side shows,
    /// by its key; `flipped`, when it changes, turns it from the plugin.
    Flip {
        flipped: Option<bool>,
    },
}

impl Kind {
    /// The builder's name for it (`ui.<name>`).
    pub fn name(&self) -> &'static str {
        match self {
            Kind::Col => "col",
            Kind::Row => "row",
            Kind::Grid { .. } => "grid",
            Kind::Stack { .. } => "stack",
            Kind::Box { .. } => "box",
            Kind::Scroll { .. } => "scroll",
            Kind::Spacer { .. } => "spacer",
            Kind::Divider => "divider",
            Kind::Text { .. } => "text",
            Kind::Time { .. } => "time",
            Kind::Icon { .. } => "icon",
            Kind::AppIcon { .. } => "app_icon",
            Kind::Image { .. } => "image",
            Kind::Canvas { .. } => "canvas",
            Kind::Button { .. } => "button",
            Kind::Slider { .. } => "slider",
            Kind::Toggle { .. } => "toggle",
            Kind::Progress { .. } => "progress",
            Kind::Input { .. } => "input",
            Kind::Flip { .. } => "flip",
        }
    }

    /// Whether the pointer does something to it (the host tracks its
    /// hover and pressed states).
    pub fn interactive(&self) -> bool {
        matches!(
            self,
            Kind::Button { .. }
                | Kind::Slider { .. }
                | Kind::Toggle { .. }
                | Kind::Scroll { .. }
                | Kind::Input { .. }
                | Kind::Flip { .. }
        )
    }

    /// Whether it moves without a new tree: an animated canvas, an
    /// indeterminate progress bar, or a value that eases in.
    pub fn animated(&self) -> bool {
        match self {
            Kind::Canvas { anim, .. } => anim.is_some(),
            Kind::Progress {
                indeterminate,
                transition,
                ..
            } => *indeterminate || *transition > 0.0,
            Kind::Slider { transition, .. } => *transition > 0.0,
            _ => false,
        }
    }

    /// Whether it moves when hovered: a value canvas with `hover`.
    pub fn hovers(&self) -> bool {
        matches!(self, Kind::Canvas { anim: Some(a), .. }
            if matches!(a.drive, Drive::Value { hover: Some(_), .. }))
    }

    /// Whether it changes as time passes: animated, or live.
    pub fn moves(&self) -> bool {
        self.animated()
            || matches!(
                self,
                Kind::Slider { live: Some(_), .. } | Kind::Progress { live: Some(_), .. }
            )
    }
}

/// When a node shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Shown {
    #[default]
    Always,
    /// Only while the pointer is inside its nearest tracked ancestor (a
    /// keyed node that takes the pointer). It still takes its room.
    Hover,
}

/// What dragging a node out offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DragSpec {
    /// A file, its `~` expanded.
    pub path: std::path::PathBuf,
    /// The plugin hears how it ended (`drag.on_done`).
    pub notify: bool,
}

/// One node of a tree.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub kind: Kind,
    pub layout: Layout,
    pub look: Look,
    /// Over `look` while the pointer is on it.
    pub hover: Option<Look>,
    /// Stable identity, for state and handlers: given, or generated for
    /// interactive nodes and nodes with handlers.
    pub key: Option<String>,
    pub handlers: Handlers,
    /// Scroll the scroll area it is in to show it when it starts asking
    /// (`State::revealed`), by its key (generated if none is given).
    pub reveal: bool,
    /// When it shows.
    pub shown: Shown,
    /// A button's `flip`: true turns its flip over when clicked; false
    /// keeps the flip's back showing when it is clicked there (else a
    /// click on the back turns it back).
    pub flip: Option<bool>,
    /// It can be dragged out, offering this.
    pub drag: Option<DragSpec>,
    /// A sideways snapping scroll area's page dots, in this color (the
    /// text color if None), over its bottom edge.
    pub dots: Option<Option<Color>>,
    /// A scroll area's offset to show, logical pixels: it goes there
    /// when it starts asking, or asks for another (`State::placed`), by
    /// its key; the user moves it on from there.
    pub offset: Option<f32>,
    pub children: Vec<Node>,
}

impl Node {
    pub fn new(kind: Kind) -> Self {
        Node {
            kind,
            layout: Layout::default(),
            look: Look::default(),
            hover: None,
            key: None,
            handlers: Handlers::default(),
            reveal: false,
            shown: Shown::Always,
            flip: None,
            drag: None,
            dots: None,
            offset: None,
            children: Vec::new(),
        }
    }

    pub fn with_children(mut self, children: Vec<Node>) -> Self {
        self.children = children;
        self
    }

    /// Whether the host tracks it (it gets a hit when painted): it has a
    /// key and takes the pointer, has a handler or a hover look, or moves
    /// when hovered.
    pub fn tracked(&self) -> bool {
        self.key.is_some()
            && (self.kind.interactive()
                || self.handlers.any()
                || self.hover.is_some()
                || self.kind.hovers())
    }

    /// Whether any node in it shows only on hover (`Shown::Hover`).
    pub fn reveals(&self) -> bool {
        self.shown == Shown::Hover || self.children.iter().any(Node::reveals)
    }

    /// Whether any node in it can be dragged out.
    pub fn drags(&self) -> bool {
        self.drag.is_some() || self.children.iter().any(Node::drags)
    }

    /// The nodes in it, itself included.
    pub fn count(&self) -> usize {
        1 + self.children.iter().map(Node::count).sum::<usize>()
    }

    /// The node and its descendants, depth first, itself first: the
    /// order `Laid::rects` is in.
    pub fn walk(&self) -> Vec<&Node> {
        fn go<'a>(n: &'a Node, out: &mut Vec<&'a Node>) {
            out.push(n);
            for c in &n.children {
                go(c, out);
            }
        }
        let mut out = Vec::with_capacity(self.count());
        go(self, &mut out);
        out
    }

    /// Whether the tree has an image of `src` (so it is painted again
    /// when a fetch brings it).
    pub fn shows_image(&self, src: &str) -> bool {
        matches!(&self.kind, Kind::Image { src: s, .. } if s == src)
            || self.children.iter().any(|c| c.shows_image(src))
    }

    /// Only this node's own box, `w` x `h`: its kind and look (fill,
    /// glass, rim, border, radius), without children, padding, hover,
    /// key or handlers. Painted where the whole node would be, it is
    /// exactly what is under its contents: wl-wallpaper paints a growing
    /// item's box this way on every frame while it grows.
    pub fn alone(&self, w: f32, h: f32) -> Node {
        let mut n = Node::new(self.kind.clone());
        n.look = self.look;
        n.layout.width = Some(Length::Px(w.max(1.0)));
        n.layout.height = Some(Length::Px(h.max(1.0)));
        n
    }

    pub fn text(text: impl Into<String>) -> Self {
        Node::new(Kind::Text {
            text: text.into(),
            style: TextStyle::Body,
            weight: None,
            color: None,
            size: None,
            align: TextAlign::Start,
            max_lines: None,
            markup: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors() {
        assert_eq!(Color::parse("accent"), Ok(Color::Theme(ThemeColor::Accent)));
        assert_eq!(Color::parse("#ff0000"), Ok(Color::Rgba(0xff0000ff)));
        assert_eq!(Color::parse("#00ff0080"), Ok(Color::Rgba(0x00ff0080)));
        assert_eq!(Color::parse("white"), Ok(Color::Rgba(0xffffffff)));
        assert_eq!(Color::parse("transparent"), Ok(Color::Rgba(0)));
        assert!(Color::parse("nope").is_err());
        let t = Theme::default();
        assert_eq!(t.rgba(Color::Theme(ThemeColor::Text)), 0xffffffff);
        for (name, c) in ThemeColor::ALL {
            assert_eq!(c.name(), name);
        }
    }

    #[test]
    fn walking() {
        let tree = Node::new(Kind::Col).with_children(vec![
            Node::new(Kind::Row).with_children(vec![Node::text("a")]),
            Node::text("b"),
        ]);
        assert_eq!(tree.count(), 4);
        let kinds: Vec<&str> = tree.walk().iter().map(|n| n.kind.name()).collect();
        assert_eq!(kinds, ["col", "row", "text", "text"]);
    }
}
