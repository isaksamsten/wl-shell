//! The request channel between a host (the dock, later the launcher) and
//! its plugin states. Pure but for the clock; unit tested.
//!
//! The host never waits on Lua: every question is a [`Request`] with an
//! id and a deadline, sent to an instance's queue, and answered with an
//! [`Answer`] carrying the id back. The host keeps one open request per
//! instance and [`Topic`] in [`Pending`]: asking again supersedes (and
//! cancels) the last one, and an answer that comes after its deadline, or
//! for a request no longer open, is dropped. A worker skips requests that
//! were cancelled or are past their deadline before running them.
//!
//! Messages ([`Message`]) are the exception: each one stands alone, so
//! the host doesn't keep them in [`Pending`]. An ask's reply comes later,
//! as [`Event::Reply`](crate::Event::Reply) with the request's id.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::subject::{Choice, Item, Subject};
use crate::ui::Node;
pub use crate::views::View;

/// Which plugin state a request goes to: one per widget placement, one
/// per `[plugin.<name>]` table.
pub type InstanceId = String;

/// A request's id, unique in the process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RequestId(pub u64);

impl RequestId {
    fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        RequestId(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// Which way the dock runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Axis {
    /// A bottom dock.
    Horizontal,
    /// A left or right dock.
    Vertical,
}

impl Axis {
    pub fn name(self) -> &'static str {
        match self {
            Axis::Horizontal => "horizontal",
            Axis::Vertical => "vertical",
        }
    }
}

/// The tile `icon(tile)` draws for: the magnified size in logical pixels
/// (`span` long along the dock), the output's scale, and, for a plugin
/// drawn per output (`per_output = true`), which output it is on.
#[derive(Clone, Debug, PartialEq)]
pub struct Tile {
    pub w: f64,
    pub h: f64,
    pub span: crate::caps::Span,
    pub axis: Axis,
    pub scale: i32,
    /// The output's connector name (`DP-1`), else the dock's name for
    /// it; None for a plugin with one icon for every dock.
    pub output: Option<String>,
}

/// What a desktop widget's `desktop(frame)` draws for: its box in
/// logical pixels (the bound of a size that is the tree's own), the
/// output's scale, which output it is for a plugin drawn per output
/// (`per_output = true`), and the contrast of the wallpaper under it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    pub w: f64,
    pub h: f64,
    pub scale: i32,
    /// The output's connector name (`DP-1`), else the host's name for
    /// it; None for a plugin with one tree for every output.
    pub output: Option<String>,
    /// Where the widget is on the output (`"top-right"`, `"center"`,
    /// …), so a tree can align to it.
    pub anchor: String,
    /// `"dark"` or `"light"`: the wallpaper under the widget, not the
    /// desktop's scheme.
    pub scheme: String,
    /// The wallpaper under the widget, if it is known.
    pub backdrop: Option<Backdrop>,
    /// The outputs the placement shows on, in the order of the outputs
    /// (`frame.outputs`).
    pub outputs: Vec<String>,
    /// The items shown now, by key, each measured under itself
    /// (`frame.items`).
    pub items: BTreeMap<String, ItemFrame>,
    /// The anchored widgets on each output the placement's items are on
    /// (x, y, w, h), in the same space as `ItemFrame::rect`
    /// (`frame.widgets`).
    pub widgets: BTreeMap<String, Vec<[f64; 4]>>,
}

/// What the host measured under an item it shows (`frame.items[key]`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ItemFrame {
    /// The output it is on.
    pub output: String,
    /// `"dark"` or `"light"`: the wallpaper under it.
    pub scheme: String,
    pub backdrop: Option<Backdrop>,
    /// Where it is at rest (x, y, w, h), logical pixels from its area's
    /// top left corner on its output.
    pub rect: [f64; 4],
    /// The size of that area (w, h).
    pub area: [f64; 2],
}

/// The wallpaper under a desktop widget (`frame.backdrop`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Backdrop {
    /// How light it is, 0 (black) to 1 (white).
    pub luminance: f64,
    /// Its average color, 0xRRGGBB.
    pub color: u32,
}

/// Where an item comes from the first time it shows (`from`), or where
/// one goes that is no longer in the list (`ui.items(list, {leaving})`).
#[derive(Clone, Debug, PartialEq)]
pub enum Toward {
    /// Another item's rect (in the last list or this one), scaled to it.
    Item(String),
    /// This far from its own place, logical pixels.
    Offset(f64, f64),
}

/// Where the items of the last list that aren't in this one go
/// (`ui.items(list, { leaving = … })`).
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Leaving {
    /// Back to their `from` if it still shows, else they fade.
    #[default]
    Back,
    /// Somewhere, fading.
    To(Toward),
    /// Gone at once.
    Gone,
}

/// One of the items `desktop(frame)` returned with `ui.items{ ... }`: a
/// tree with a key and a place of its own.
#[derive(Clone, Debug, PartialEq)]
pub struct DesktopItem {
    /// Unique in its list.
    pub key: String,
    /// The output it is on (a plugin with one list for every output).
    pub output: Option<String>,
    /// Where it is, as fractions (0-1) of the room it can move in; None:
    /// placed by the host.
    pub at: Option<(f64, f64)>,
    /// The user may move it with the pointer.
    pub movable: bool,
    pub tree: Arc<Node>,
    /// It springs to a new place or size instead of jumping there.
    pub animate: bool,
    /// Where it comes from the first time it shows (None: it is there).
    pub from: Option<Toward>,
    /// How long it waits before it moves, comes in or leaves, ms.
    pub delay: u32,
    /// The item it is placed on (by `offset` from its top left corner
    /// instead of by `at`), moving with it.
    pub parent: Option<String>,
    /// Where it is on its parent, logical pixels (`at = {x, y}`).
    pub offset: (f64, f64),
    /// With `from` an item's key: its root box grows from that item's
    /// rect (the host paints the box alone while it moves, and its
    /// contents fade in once it is there).
    pub grow: bool,
    /// A drop target: held at its hover while a moved item's center is
    /// over it.
    pub target: bool,
    /// Behind what is near in the wallpaper, if its placement is
    /// (`behind = true` in the config); not for an item on a parent.
    pub behind: bool,
}

impl DesktopItem {
    /// An item with only a key and a tree.
    pub fn new(key: impl Into<String>, tree: Arc<Node>) -> Self {
        DesktopItem {
            key: key.into(),
            output: None,
            at: None,
            movable: false,
            tree,
            animate: false,
            from: None,
            delay: 0,
            parent: None,
            offset: (0.0, 0.0),
            grow: false,
            target: false,
            behind: false,
        }
    }
}

/// The most items one list has; more are left out.
pub const MAX_DESKTOP_ITEMS: usize = 64;
/// The longest `delay` of an item, ms.
pub const MAX_ITEM_DELAY: u32 = 1000;

/// What is asked. Widgets ask for their label, icon and popup and tell
/// of interaction; the launcher asks for an action's choices, runs
/// actions, and asks its sources for items.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum RequestKind {
    /// The widget's `label()`.
    Label,
    /// The widget's `icon(tile)`.
    Icon(Tile),
    Popup,
    Interaction {
        key: String,
        event: PopupEvent,
    },
    /// The widget's popup opened (on the dock on `output`, its connector
    /// name) or closed: its `on_open(output)` or `on_close()`.
    Visibility {
        open: bool,
        output: Option<String>,
    },
    /// A standalone widget's item was clicked with this button
    /// (`"left"` or `"middle"`): its `on_click(button)`.
    Click(String),
    /// The wheel turned one step over a standalone widget's item, in
    /// `dir` (`"up"`, `"down"`, `"left"` or `"right"`), on the dock on
    /// `output` (its connector name): its `on_scroll(dir, output)`.
    Scroll {
        dir: String,
        output: Option<String>,
    },
    /// The launcher action `action`'s `choices(subject)`.
    Choices {
        action: String,
        subject: Subject,
    },
    /// The launcher action `action`'s `run(subject, choice)`.
    Run {
        action: String,
        subject: Subject,
        choice: Option<Choice>,
    },
    /// The source `source`'s `items()`.
    Items {
        source: String,
    },
    /// The source `source`'s `search(query, emit)`: what it emits comes
    /// as [`Event::Emit`](crate::Event::Emit) with `generation`.
    Search {
        source: String,
        query: String,
        generation: u64,
    },
    /// The source `source`'s `run(item)`.
    Open {
        source: String,
        item: Item,
    },
    /// A message on a topic the plugin takes: its `on_message(msg,
    /// reply)`. An ask's reply (or that there is none) comes as
    /// [`Event::Reply`](crate::Event::Reply) with this request's id.
    Message(Message),
    /// The asker of the ask with this id (a request's) went away: the
    /// plugin's `on_cancel(id)`, if it hasn't replied.
    Cancel(RequestId),
    /// The plugin's own ask `ask` (`shell.ask`) has its reply, or none
    /// (Err: why).
    Replied {
        ask: u64,
        reply: Result<MessageReply, String>,
    },
    /// The tree of a banner or an area the plugin opened: its
    /// `banner(key)` or `area(key)`, answered as a [`Reply::Popup`].
    Tree(View),
    /// Something happened to a node of a banner's or an area's tree.
    ViewInteraction {
        view: View,
        key: String,
        event: PopupEvent,
    },
    /// A banner or an area closed by itself (`why`: `'timeout'`,
    /// `'dismissed'`, `'replaced'`, `'closed'`): its
    /// `on_banner_closed(key, why)` or `on_area_closed(key, why)`.
    Closed {
        view: View,
        why: String,
    },
    /// A desktop widget's `desktop(frame)`, answered as a
    /// [`Reply::Desktop`].
    Desktop(Frame),
    /// Something happened to node `key` of a desktop widget's tree: the
    /// one drawn for `output` (its `frame.output`: None for a plugin
    /// with one tree for every output), or, with `item`, that item's
    /// tree in the list drawn for it.
    DesktopInteraction {
        output: Option<String>,
        item: Option<String>,
        key: String,
        event: PopupEvent,
    },
    /// A desktop widget was clicked outside any of its nodes' handlers,
    /// with `button` (`"left"`, `"middle"` or `"right"`), on `output`
    /// (its connector name), on its item `item` if it has items: its
    /// `on_click(button, output, item)`.
    DesktopClick {
        button: String,
        output: Option<String>,
        item: Option<String>,
    },
    /// The wheel turned a step over a desktop widget outside its nodes'
    /// (in `dir`), on `output`, on its item `item` if it has items: its
    /// `on_scroll(dir, output, item)`.
    DesktopScroll {
        dir: String,
        output: Option<String>,
        item: Option<String>,
    },
    /// The user moved the desktop item `key` (to `x`, `y`: fractions of
    /// the room it can move in, on `output`): its `on_move(key, x, y,
    /// output)`.
    DesktopMove {
        key: String,
        x: f64,
        y: f64,
        output: String,
    },
    /// A desktop widget became visible (`on`) or hidden: its frame
    /// callbacks came again, or stopped. For the tree drawn for `output`
    /// (None: a plugin with one tree for every output, seen on any of
    /// them): its `on_visible(on, output)`.
    DesktopVisible {
        on: bool,
        output: Option<String>,
    },
}

/// The longest topic.
pub const MAX_TOPIC: usize = 128;

/// Whether `topic` can name a topic: letters, digits, `.`, `-` and `_`.
pub fn topic_ok(topic: &str) -> bool {
    !topic.is_empty()
        && topic.len() <= MAX_TOPIC
        && (topic.chars()).all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

/// A message for the plugins that take its topic, from the host's
/// socket or another plugin. The runtime only carries it.
#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub topic: String,
    /// What came with it: JSON as it was decoded, else a string; Null
    /// for nothing. Lua gets it as a value (`msg.payload`).
    pub payload: serde_json::Value,
    /// Strings the sender set, to tell callers apart (`msg.meta`).
    pub meta: BTreeMap<String, String>,
    /// `"socket"`, or the sending plugin's name (`msg.from`).
    pub from: String,
    /// An ask: the plugin gets a `reply` for it.
    pub ask: bool,
    /// How many messages led to this one, each sent while a plugin
    /// handled the last: a loop between plugins stops at
    /// [`MAX_HOPS`].
    pub hops: u8,
}

/// The most messages that lead to one another.
pub const MAX_HOPS: u8 = 8;

impl Message {
    /// A message on `topic` with `payload`, from `from`.
    pub fn new(
        topic: impl Into<String>,
        payload: serde_json::Value,
        from: impl Into<String>,
    ) -> Self {
        Message {
            topic: topic.into(),
            payload,
            meta: BTreeMap::new(),
            from: from.into(),
            ask: false,
            hops: 0,
        }
    }
}

/// A plugin's reply to an ask: `reply(out, { exit = n, stderr = s })`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MessageReply {
    /// What it replied, as JSON (a string stays a string); Null for nil.
    pub out: serde_json::Value,
    /// The exit code a client of the socket ends with.
    pub exit: u8,
    /// Text for that client's stderr.
    pub stderr: Option<String>,
}

impl MessageReply {
    /// What a client of the socket prints: a string as it is, anything
    /// else as JSON, followed by a newline; nothing for Null.
    pub fn stdout(&self) -> String {
        match &self.out {
            serde_json::Value::Null => String::new(),
            serde_json::Value::String(s) => format!("{s}\n"),
            v => format!("{v}\n"),
        }
    }
}

pub use wl_shell_render::ui::{PopupEvent, Swipe};

impl RequestKind {
    pub fn topic(&self) -> Topic {
        match self {
            RequestKind::Label => Topic::Label,
            RequestKind::Icon(_) => Topic::Icon,
            RequestKind::Popup => Topic::Popup,
            RequestKind::Interaction { .. }
            | RequestKind::Visibility { .. }
            | RequestKind::Click(_)
            | RequestKind::Scroll { .. }
            | RequestKind::DesktopInteraction { .. }
            | RequestKind::DesktopClick { .. }
            | RequestKind::DesktopScroll { .. }
            | RequestKind::DesktopMove { .. }
            | RequestKind::DesktopVisible { .. } => Topic::Interaction,
            RequestKind::Choices { .. } => Topic::Choices,
            RequestKind::Run { .. } | RequestKind::Open { .. } => Topic::Run,
            RequestKind::Items { .. } => Topic::Items,
            RequestKind::Search { .. } => Topic::Search,
            RequestKind::Message(_) | RequestKind::Cancel(_) | RequestKind::Replied { .. } => {
                Topic::Message
            }
            RequestKind::Tree(_)
            | RequestKind::ViewInteraction { .. }
            | RequestKind::Closed { .. } => Topic::View,
            RequestKind::Desktop(_) => Topic::Desktop,
        }
    }
}

/// What a request is about: a newer request of the same topic for the
/// same instance supersedes an older one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Topic {
    Label,
    Icon,
    Popup,
    Interaction,
    /// An action's choices: a level waits for them.
    Choices,
    /// Running an action or an item: nobody waits for it.
    Run,
    /// A source's items: its scope waits for them.
    Items,
    /// A source's search for a query: a newer one supersedes it.
    Search,
    /// A message, a cancelled ask or a reply to the plugin's own: each
    /// stands alone (none is kept in [`Pending`]).
    Message,
    /// A banner's or an area's: there may be many, so none is kept in
    /// [`Pending`]; the host matches the answers itself.
    View,
    /// A desktop widget's tree: one per output for a plugin drawn per
    /// output, so the host matches the answers itself.
    Desktop,
}

/// An answer's payload.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Reply {
    /// None: the default label.
    Label(Option<String>),
    /// None: the app's own icon.
    Icon(Option<Arc<Node>>),
    Popup(Option<Arc<Node>>),
    /// An action's choices, in order.
    Choices(Vec<Choice>),
    /// A source's items, in order.
    Items(Vec<Item>),
    /// A desktop widget's tree; None: nothing shows.
    Desktop(Option<Arc<Node>>),
    /// A desktop widget's items (`ui.items{ ... }`), in order: later
    /// ones above earlier ones; and where those of the last list that
    /// aren't in it go.
    DesktopItems(Arc<[DesktopItem]>, Leaving),
    Done,
}

/// A one-shot activation request scoped to the user's input that called a hook.
pub struct Activation(Box<dyn FnOnce(Option<String>) -> Option<String> + Send>);

impl Activation {
    pub fn new(f: impl FnOnce(Option<String>) -> Option<String> + Send + 'static) -> Self {
        Self(Box::new(f))
    }

    pub(crate) fn token(self, app_id: Option<String>) -> Option<String> {
        (self.0)(app_id).filter(|token| !token.is_empty())
    }
}

impl std::fmt::Debug for Activation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Activation(..)")
    }
}

/// A request as the worker sees it.
#[derive(Debug)]
pub struct Request {
    pub id: RequestId,
    pub kind: RequestKind,
    pub deadline: Instant,
    pub activation: Option<Activation>,
    cancelled: Arc<AtomicBool>,
}

impl Request {
    /// A request for `kind` that is due in `timeout`, and the host's
    /// handle on it.
    pub fn new(kind: RequestKind, timeout: Duration) -> (Request, Ticket) {
        let id = RequestId::next();
        let deadline = Instant::now() + timeout;
        let cancelled = Arc::new(AtomicBool::new(false));
        let ticket = Ticket {
            id,
            topic: kind.topic(),
            deadline,
            cancelled: cancelled.clone(),
        };
        let request = Request {
            id,
            kind,
            deadline,
            activation: None,
            cancelled,
        };
        (request, ticket)
    }

    /// Still worth running at `now`: not cancelled, not past its deadline.
    pub fn live(&self, now: Instant) -> bool {
        !self.cancelled.load(Ordering::Relaxed) && now <= self.deadline
    }
}

/// The host's handle on a request it sent.
#[derive(Clone, Debug)]
pub struct Ticket {
    pub id: RequestId,
    pub topic: Topic,
    pub deadline: Instant,
    cancelled: Arc<AtomicBool>,
}

impl Ticket {
    /// Tell the worker not to bother.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

/// An answer to a request, from the instance it went to.
#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    pub instance: InstanceId,
    pub id: RequestId,
    /// Err: the hook failed, or the instance isn't running.
    pub result: Result<Reply, String>,
}

/// The host's open requests: at most one per instance and topic.
#[derive(Debug, Default)]
pub struct Pending {
    open: HashMap<(InstanceId, Topic), Ticket>,
}

impl Pending {
    /// Keep `ticket` open for `instance`; the request it supersedes is
    /// cancelled.
    pub fn insert(&mut self, instance: &str, ticket: Ticket) {
        if let Some(old) = self
            .open
            .insert((instance.to_string(), ticket.topic), ticket)
        {
            old.cancel();
        }
    }

    /// The answer, if its request is open and the answer is on time at
    /// `now`; else None (late, superseded or cancelled: dropped). Either
    /// way the request is closed.
    pub fn accept(&mut self, answer: Answer, now: Instant) -> Option<Answer> {
        self.accept_topic(answer, now).map(|(_, a)| a)
    }

    /// As `accept`, with the topic the request was about.
    pub fn accept_topic(&mut self, answer: Answer, now: Instant) -> Option<(Topic, Answer)> {
        let key = (self.open.iter())
            .find(|((instance, _), t)| *instance == answer.instance && t.id == answer.id)
            .map(|(k, _)| k.clone())?;
        let ticket = self.open.remove(&key)?;
        (now <= ticket.deadline).then_some((key.1, answer))
    }

    /// Whether a request of `topic` is open for `instance`.
    pub fn is_open(&self, instance: &str, topic: Topic) -> bool {
        self.open.contains_key(&(instance.to_string(), topic))
    }

    /// Cancel and forget the requests of instances `keep` says no to.
    pub fn retain(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.open.retain(|(instance, _), t| {
            let kept = keep(instance);
            if !kept {
                t.cancel();
            }
            kept
        });
    }

    /// Forget the requests past their deadline at `now` (their answers
    /// would be dropped anyway).
    pub fn expire(&mut self, now: Instant) {
        self.open.retain(|_, t| now <= t.deadline);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn label(instance: &str, id: RequestId, text: &str) -> Answer {
        Answer {
            instance: instance.into(),
            id,
            result: Ok(Reply::Label(Some(text.into()))),
        }
    }

    #[test]
    fn an_answer_on_time_is_accepted_once() {
        let mut p = Pending::default();
        let (req, ticket) = Request::new(RequestKind::Label, Duration::from_secs(1));
        p.insert("a", ticket);
        assert!(p.is_open("a", Topic::Label));
        let now = Instant::now();
        assert!(req.live(now));
        assert!(p.accept(label("a", req.id, "x"), now).is_some());
        assert!(!p.is_open("a", Topic::Label));
        // Closed: a second answer is dropped.
        assert!(p.accept(label("a", req.id, "x"), now).is_none());
    }

    #[test]
    fn a_late_answer_is_dropped() {
        let mut p = Pending::default();
        let (req, ticket) = Request::new(RequestKind::Label, Duration::from_millis(10));
        p.insert("a", ticket);
        let late = req.deadline + Duration::from_millis(1);
        assert!(!req.live(late));
        assert!(p.accept(label("a", req.id, "x"), late).is_none());
        // And the request is closed.
        assert!(!p.is_open("a", Topic::Label));
    }

    #[test]
    fn asking_again_supersedes_and_cancels() {
        let mut p = Pending::default();
        let timeout = Duration::from_secs(1);
        let (old, t1) = Request::new(RequestKind::Label, timeout);
        p.insert("a", t1);
        let (new, t2) = Request::new(RequestKind::Label, timeout);
        p.insert("a", t2);
        let now = Instant::now();
        assert!(!old.live(now), "the worker skips the superseded request");
        assert!(p.accept(label("a", old.id, "old"), now).is_none());
        assert_eq!(
            p.accept(label("a", new.id, "new"), now).map(|a| a.result),
            Some(Ok(Reply::Label(Some("new".into()))))
        );
    }

    #[test]
    fn instances_are_apart() {
        let mut p = Pending::default();
        let timeout = Duration::from_secs(1);
        let (a, ta) = Request::new(RequestKind::Label, timeout);
        let (b, tb) = Request::new(RequestKind::Label, timeout);
        p.insert("a", ta);
        p.insert("b", tb);
        let now = Instant::now();
        // The id must match the instance it was sent to.
        assert!(p.accept(label("b", a.id, "x"), now).is_none());
        assert!(p.accept(label("a", a.id, "x"), now).is_some());
        p.retain(|i| i != "b");
        assert!(!b.live(now));
        assert!(p.accept(label("b", b.id, "x"), now).is_none());
    }

    #[test]
    fn expiring() {
        let mut p = Pending::default();
        let (req, ticket) = Request::new(RequestKind::Label, Duration::from_millis(5));
        p.insert("a", ticket);
        p.expire(req.deadline + Duration::from_millis(1));
        assert!(!p.is_open("a", Topic::Label));
    }

    #[test]
    fn topics() {
        for ok in ["agent.permission", "a", "notifications-v2_x"] {
            assert!(topic_ok(ok), "{ok}");
        }
        for bad in ["", "a b", "a/b", "ä", &"x".repeat(MAX_TOPIC + 1)] {
            assert!(!topic_ok(bad), "{bad}");
        }
        let m = Message::new("t", serde_json::Value::Null, "socket");
        assert_eq!(RequestKind::Message(m).topic(), Topic::Message);
    }

    #[test]
    fn what_a_reply_prints() {
        let out = |v: serde_json::Value| {
            MessageReply {
                out: v,
                ..Default::default()
            }
            .stdout()
        };
        assert_eq!(out(serde_json::Value::Null), "");
        assert_eq!(out("a\nb".into()), "a\nb\n");
        assert_eq!(out(serde_json::json!({ "a": [1] })), "{\"a\":[1]}\n");
    }
}
