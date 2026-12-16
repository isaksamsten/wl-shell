//! The thread pool, the timer thread, and each instance's queue of jobs.
//!
//! An instance is a [`Slot`]: its spec, a queue of jobs, and its Lua
//! state. Pushing a job onto an idle slot puts the slot on the pool's
//! ready queue; a worker takes it, runs a batch of its jobs in order, and
//! puts it back if more are waiting, so a state runs on one thread at a
//! time and a busy one doesn't starve the others. Timers (and restarts)
//! wait on the timer thread, which pushes their jobs when they are due.
//!
//! Each (re)start of a state is a new generation: jobs of an older one
//! (a timer it armed, a line from a process it spawned) are ignored.
//!
//! A shared placement ([`InstanceSpec::shared`]) may have no state of its
//! own: while its plugin table's state is a service, it uses that one.
//! The requests sent to it go to that state (answered in its name), and
//! that state's redraws, spans and failures are told in its name too.

use std::cmp::Reverse;
use std::collections::{BTreeSet, BinaryHeap, HashMap, VecDeque};
use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use wl_shell_log::warn;

use crate::caps::Capabilities;
use crate::channel::{
    Answer, InstanceId, Message, MessageReply, Reply, Request, RequestId, RequestKind, Ticket,
};
use crate::spec::{AppInfo, InstanceSpec, Role};
use crate::state::{LoadError, Outcome, State};

/// Jobs a worker runs of one slot before it lets the others go first.
const BATCH: usize = 16;
/// The first restart's delay; each failure in a row doubles it.
const BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// A state that ran this long before failing starts over at `BACKOFF`.
const HEALTHY: Duration = Duration::from_secs(60);

/// What the runtime tells its host.
#[derive(Debug)]
pub enum Event {
    /// An instance loaded (and was set up); this is what it provides.
    Loaded {
        instance: InstanceId,
        caps: Capabilities,
    },
    /// An instance failed to load or crashed: what it provided is gone
    /// (until it loads again).
    Failed {
        instance: InstanceId,
        error: String,
    },
    Answer(Answer),
    /// The plugin's state changed (`redraw()`): ask again for what it
    /// shows.
    Redraw(InstanceId),
    /// The plugin's items changed (`invalidate()`), for the launcher.
    Invalidate(InstanceId),
    /// A source's `search` emitted results for the query of
    /// `generation` (the request's): they replace what it emitted for
    /// it before. The host drops those of an older query.
    Emit {
        instance: InstanceId,
        source: String,
        generation: u64,
        items: Vec<crate::subject::Item>,
    },
    /// `clipboard(text)`.
    Clipboard {
        instance: InstanceId,
        text: String,
    },
    /// `raise(app, title)`: bring the most recent window of the app
    /// `app` (a Wayland app ID, any case) forward, one whose title
    /// contains `title` (any case) if there is one.
    Raise {
        instance: InstanceId,
        app: String,
        title: Option<String>,
    },
    /// `span(s)` changed the widget's span (after it loaded; before, it
    /// is in the capabilities).
    Span {
        instance: InstanceId,
        span: crate::caps::Spans,
    },
    /// `emit(topic, payload)` or `ask(topic, payload, fn)`: a message for
    /// the plugins that take its topic (`message.from` is the sender's
    /// name). An ask has an id, which the host's
    /// [`RequestKind::Replied`] answers it with.
    Message {
        instance: InstanceId,
        message: Message,
        ask: Option<u64>,
    },
    /// The answer to the ask that came with the request `ask`: the
    /// plugin's reply, or None if there will be none (it cancelled, it
    /// failed, reloaded or stopped, or it doesn't take messages).
    Reply {
        instance: InstanceId,
        ask: RequestId,
        reply: Option<MessageReply>,
    },
    /// `attention{…}` set the attention `key` (Some), or
    /// `attention.clear` cleared it (None); a state that goes clears
    /// its own.
    Attention {
        instance: InstanceId,
        key: String,
        attention: Option<crate::attention::Attention>,
    },
    /// `banner.show{…}` showed (or updated) the banner `key` (Some), or
    /// `banner.close` closed it (None); a state that goes closes its
    /// own.
    Banner {
        instance: InstanceId,
        key: String,
        banner: Option<crate::views::Banner>,
    },
    /// `area.open{…}` opened (or updated) the area `key` (Some), or
    /// `area.close` closed it (None); a state that goes closes its own.
    Area {
        instance: InstanceId,
        key: String,
        area: Option<crate::views::Area>,
    },
    /// `screenshot(opts, fn)`: take a screenshot as asked. The host
    /// answers it as an ask of the plugin's, with
    /// [`RequestKind::Replied`] and the id `ask`: Ok with
    /// [`crate::shot_json`], or Err with why there is none
    /// ([`crate::SHOT_CANCELLED`] when the user cancelled).
    Screenshot {
        instance: InstanceId,
        ask: u64,
        request: crate::screenshot::Screenshot,
    },
}

/// How the runtime runs.
#[derive(Clone, Debug)]
pub struct Settings {
    /// Worker threads.
    pub threads: usize,
    /// Which host this is, for plugins (`shell.host`): `dock` or
    /// `wallpaper`.
    pub host: &'static str,
    /// Host functions this host doesn't have, left out of the table
    /// (`span`, `banner` and `area` outside the dock).
    pub without: &'static [&'static str],
    /// Bytes of memory per state.
    pub memory: usize,
    /// The search path `require` looks along (as Lua's `package.path`
    /// with `?.lua;?/init.lua`; see [`crate::modules`]), until
    /// [`Runtime::set_dirs`] changes it.
    pub dirs: Vec<std::path::PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        let cpus = std::thread::available_parallelism().map_or(2, |n| n.get());
        Settings {
            threads: cpus.clamp(2, 4),
            host: "dock",
            memory: 64 << 20,
            without: &[],
            dirs: Vec::new(),
        }
    }
}

type Sink = Box<dyn Fn(Event) + Send + Sync>;

pub(crate) struct Shared {
    sink: Sink,
    pub(crate) settings: Settings,
    run: Mutex<RunQueue>,
    run_cv: Condvar,
    timers: Mutex<TimerQueue>,
    timer_cv: Condvar,
    slots: Mutex<HashMap<InstanceId, Arc<Slot>>>,
    /// The shared placements using each plugin table's state, by its
    /// instance.
    shares: Mutex<HashMap<InstanceId, BTreeSet<InstanceId>>>,
    /// The search path for `require` (`Runtime::set_dirs`).
    dirs: Mutex<Arc<[std::path::PathBuf]>>,
}

#[derive(Default)]
struct RunQueue {
    ready: VecDeque<Arc<Slot>>,
    quit: bool,
}

#[derive(Default)]
struct TimerQueue {
    heap: BinaryHeap<Reverse<Timed>>,
    seq: u64,
    quit: bool,
}

/// A job waiting for its time.
struct Timed {
    due: Instant,
    seq: u64,
    slot: Weak<Slot>,
    job: Job,
}

impl PartialEq for Timed {
    fn eq(&self, other: &Self) -> bool {
        (self.due, self.seq) == (other.due, other.seq)
    }
}
impl Eq for Timed {}
impl PartialOrd for Timed {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Timed {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (self.due, self.seq).cmp(&(other.due, other.seq))
    }
}

/// Lock, through a poisoning (a panic in a hook is caught and handled).
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    /// Tell the host; what a state tells of itself it tells in the name
    /// of the shared placements using it too.
    fn emit(&self, event: Event) {
        let instance = match &event {
            Event::Redraw(i)
            | Event::Span { instance: i, .. }
            | Event::Failed { instance: i, .. } => Some(i),
            _ => None,
        };
        let users: Vec<InstanceId> = (instance)
            .and_then(|i| Some(lock(&self.shares).get(i)?.iter().cloned().collect()))
            .unwrap_or_default();
        for user in users {
            (self.sink)(match &event {
                Event::Redraw(_) => Event::Redraw(user),
                Event::Span { span, .. } => Event::Span {
                    instance: user,
                    span: *span,
                },
                Event::Failed { error, .. } => Event::Failed {
                    instance: user,
                    error: error.clone(),
                },
                _ => continue,
            });
        }
        (self.sink)(event);
    }

    /// The plugin table `target`'s state changed: its shared placements
    /// look again at what it serves.
    fn share(&self, target: &Slot) {
        let plugin = lock(&target.spec).plugin.clone();
        let users: Vec<Arc<Slot>> = (lock(&self.slots).values())
            .filter(|s| {
                let spec = lock(&s.spec);
                spec.shared && spec.role == Role::Widget && spec.plugin == plugin
            })
            .cloned()
            .collect();
        for user in users {
            Slot::push(&user, self, Job::Share);
        }
    }

    fn ready(&self, slot: Arc<Slot>) {
        lock(&self.run).ready.push_back(slot);
        self.run_cv.notify_one();
    }

    fn at(&self, due: Instant, slot: Weak<Slot>, job: Job) {
        let mut q = lock(&self.timers);
        q.seq += 1;
        let seq = q.seq;
        q.heap.push(Reverse(Timed {
            due,
            seq,
            slot,
            job,
        }));
        drop(q);
        self.timer_cv.notify_one();
    }
}

pub(crate) enum Job {
    /// (Re)load the state; `fresh` forgets earlier failures.
    Start {
        fresh: bool,
    },
    Stop,
    /// A restart after a failure of generation `epoch`.
    Restart {
        epoch: u64,
    },
    /// A request, answered in the name of the instance given (a shared
    /// placement's), else the slot's.
    Request(Request, Option<InstanceId>),
    /// A shared placement: its plugin table's state changed; use it, or
    /// a state of its own.
    Share,
    Timer {
        epoch: u64,
        id: u64,
        due: Instant,
    },
    Line {
        epoch: u64,
        proc: u64,
        line: String,
    },
    Exit {
        epoch: u64,
        proc: u64,
        code: Option<i32>,
    },
    /// D-Bus news for callback `id`.
    Bus {
        epoch: u64,
        id: u64,
        event: crate::dbus::BusEvent,
    },
    /// Files watched by `id` changed.
    Watch {
        epoch: u64,
        id: u64,
        paths: Vec<String>,
    },
    /// The app is known by other names now.
    App(AppInfo),
}

/// A state's way back to its slot and the runtime, from host functions
/// and the threads reading its processes.
#[derive(Clone)]
pub(crate) struct Link {
    slot: Weak<Slot>,
    shared: Weak<Shared>,
}

impl Link {
    /// Queue `job` for the state; false if it is gone.
    pub(crate) fn push(&self, job: Job) -> bool {
        match (self.slot.upgrade(), self.shared.upgrade()) {
            (Some(slot), Some(shared)) => {
                Slot::push(&slot, &shared, job);
                true
            }
            _ => false,
        }
    }

    /// Queue `job` for the state at `due`.
    pub(crate) fn at(&self, due: Instant, job: Job) {
        if let Some(shared) = self.shared.upgrade() {
            shared.at(due, self.slot.clone(), job);
        }
    }

    pub(crate) fn emit(&self, event: Event) {
        if let Some(shared) = self.shared.upgrade() {
            shared.emit(event);
        }
    }

    /// Whether the slot still exists.
    pub(crate) fn alive(&self) -> bool {
        self.slot.strong_count() > 0
    }
}

pub(crate) struct Slot {
    id: InstanceId,
    spec: Mutex<InstanceSpec>,
    /// What `set_app` learned, over the spec's.
    app: Mutex<Option<AppInfo>>,
    jobs: Mutex<Jobs>,
    life: Mutex<Life>,
    /// What its state serves shared placements.
    status: Mutex<Status>,
    /// A shared placement: the instance whose state it uses, while it
    /// does (or waits for it).
    uses: Mutex<Option<InstanceId>>,
}

/// What a slot's state serves the shared placements of its plugin.
#[derive(Clone, Debug, Default)]
enum Status {
    /// Not loaded, yet or since it failed: they wait.
    #[default]
    Loading,
    /// Loaded, not a service: they run states of their own.
    Plain,
    /// Loaded, a service: they use it, with what it provides.
    Service(Capabilities),
}

#[derive(Default)]
struct Jobs {
    queue: VecDeque<Job>,
    /// On the ready queue, or being run.
    scheduled: bool,
}

#[derive(Default)]
struct Life {
    state: Option<State>,
    epoch: u64,
    /// Failures in a row, for the backoff.
    failures: u32,
    started: Option<Instant>,
    removed: bool,
    /// The last error logged, so a repeating one is said once.
    last_error: Option<String>,
}

impl Slot {
    fn push(slot: &Arc<Slot>, shared: &Shared, job: Job) {
        let mut jobs = lock(&slot.jobs);
        jobs.queue.push_back(job);
        if !jobs.scheduled {
            jobs.scheduled = true;
            drop(jobs);
            shared.ready(slot.clone());
        }
    }

    fn link(self: &Arc<Self>, shared: &Arc<Shared>) -> Link {
        Link {
            slot: Arc::downgrade(self),
            shared: Arc::downgrade(shared),
        }
    }

    fn run(self: &Arc<Self>, shared: &Arc<Shared>, job: Job) {
        let mut life = lock(&self.life);
        let life = &mut *life;
        match job {
            Job::Start { fresh } => {
                if fresh {
                    life.failures = 0;
                    life.last_error = None;
                }
                if !self.join(life, shared) {
                    self.start(life, shared);
                }
            }
            Job::Restart { epoch } => {
                if life.epoch == epoch && life.state.is_none() && !life.removed {
                    self.start(life, shared);
                }
            }
            Job::Share => {
                if !life.removed && !self.join(life, shared) && life.state.is_none() {
                    self.start(life, shared);
                }
            }
            Job::Stop => {
                life.removed = true;
                life.state = None;
                life.epoch += 1;
                crate::service::forget(&self.id);
                self.leave(shared);
                *lock(&self.status) = Status::Loading;
                // Its shared placements run their own states now.
                if lock(&self.spec).role == Role::Plugin {
                    shared.share(self);
                }
            }
            Job::Request(request, answer_as) => {
                if !request.live(Instant::now()) {
                    self.unanswered(shared, &request);
                    return;
                }
                let result = match &life.state {
                    None => {
                        self.unanswered(shared, &request);
                        Err("not running".to_string())
                    }
                    Some(state) => match request.kind {
                        RequestKind::Label => {
                            let outcome = state.label();
                            self.settle(life, shared, outcome).map(Reply::Label)
                        }
                        RequestKind::Icon(tile) => {
                            let outcome = state.icon(&tile);
                            (self.settle(life, shared, outcome))
                                .map(|tree| Reply::Icon(tree.map(Arc::new)))
                        }
                        RequestKind::Popup => {
                            let outcome = state.popup();
                            self.settle(life, shared, outcome)
                                .map(|tree| Reply::Popup(tree.map(Arc::new)))
                        }
                        RequestKind::Interaction { key, event } => {
                            let outcome = state.interaction(&key, event, request.activation);
                            self.settle(life, shared, outcome).map(|()| Reply::Done)
                        }
                        RequestKind::Visibility { open, output } => {
                            let outcome = state.visibility(open, output.as_deref());
                            self.settle(life, shared, outcome).map(|()| Reply::Done)
                        }
                        RequestKind::Click(button) => {
                            let outcome = state.click(&button, None, None);
                            self.settle(life, shared, outcome).map(|()| Reply::Done)
                        }
                        RequestKind::DesktopClick {
                            button,
                            output,
                            item,
                        } => {
                            let outcome = state.click(&button, output.as_deref(), item.as_deref());
                            self.settle(life, shared, outcome).map(|()| Reply::Done)
                        }
                        RequestKind::DesktopVisible { on, output } => {
                            let outcome = state.visible(on, output.as_deref());
                            self.settle(life, shared, outcome).map(|()| Reply::Done)
                        }
                        RequestKind::DesktopInteraction {
                            output,
                            item,
                            key,
                            event,
                        } => {
                            let outcome = state.desktop_interaction(
                                output.as_deref(),
                                item.as_deref(),
                                &key,
                                event,
                                request.activation,
                            );
                            self.settle(life, shared, outcome).map(|()| Reply::Done)
                        }
                        RequestKind::Scroll { dir, output } => {
                            let outcome = state.scroll(&dir, output.as_deref(), None);
                            self.settle(life, shared, outcome).map(|()| Reply::Done)
                        }
                        RequestKind::DesktopScroll { dir, output, item } => {
                            let outcome = state.scroll(&dir, output.as_deref(), item.as_deref());
                            self.settle(life, shared, outcome).map(|()| Reply::Done)
                        }
                        RequestKind::DesktopMove { key, x, y, output } => {
                            let outcome = state.moved(&key, x, y, &output);
                            self.settle(life, shared, outcome).map(|()| Reply::Done)
                        }
                        RequestKind::Choices { action, subject } => {
                            let outcome = state.choices(&action, &subject);
                            self.settle(life, shared, outcome).map(Reply::Choices)
                        }
                        RequestKind::Run {
                            action,
                            subject,
                            choice,
                        } => {
                            let outcome = state.run(&action, &subject, choice.as_ref());
                            self.settle(life, shared, outcome).map(|()| Reply::Done)
                        }
                        RequestKind::Items { source } => {
                            let outcome = state.items(&source);
                            self.settle(life, shared, outcome).map(Reply::Items)
                        }
                        RequestKind::Search {
                            source,
                            query,
                            generation,
                        } => {
                            let outcome = state.search(&source, &query, generation);
                            self.settle(life, shared, outcome).map(|()| Reply::Done)
                        }
                        RequestKind::Open { source, item } => {
                            let outcome = state.open(&source, &item);
                            self.settle(life, shared, outcome).map(|()| Reply::Done)
                        }
                        RequestKind::Message(message) => {
                            let outcome = state.message(request.id, &message);
                            self.settle(life, shared, outcome).map(|()| Reply::Done)
                        }
                        RequestKind::Cancel(id) => {
                            let outcome = state.cancel(id);
                            self.settle(life, shared, outcome).map(|()| Reply::Done)
                        }
                        RequestKind::Replied { ask, reply } => {
                            let outcome = state.replied(ask, reply);
                            self.settle(life, shared, outcome).map(|()| Reply::Done)
                        }
                        RequestKind::Tree(view) => {
                            let outcome = state.tree(&view);
                            self.settle(life, shared, outcome)
                                .map(|tree| Reply::Popup(tree.map(Arc::new)))
                        }
                        RequestKind::ViewInteraction { view, key, event } => {
                            let outcome =
                                state.view_interaction(&view, &key, event, request.activation);
                            self.settle(life, shared, outcome).map(|()| Reply::Done)
                        }
                        RequestKind::Closed { view, why } => {
                            let outcome = state.closed(&view, &why);
                            self.settle(life, shared, outcome).map(|()| Reply::Done)
                        }
                        RequestKind::Desktop(frame) => {
                            let outcome = state.desktop(&frame);
                            self.settle(life, shared, outcome).map(|drawn| match drawn {
                                crate::state::Drawn::Tree(tree) => {
                                    Reply::Desktop(tree.map(Arc::from))
                                }
                                crate::state::Drawn::Items(items, leaving) => {
                                    Reply::DesktopItems(items.into(), leaving)
                                }
                            })
                        }
                    },
                };
                shared.emit(Event::Answer(Answer {
                    instance: answer_as.unwrap_or_else(|| self.id.clone()),
                    id: request.id,
                    result,
                }));
            }
            Job::Timer { epoch, id, due } => {
                if let Some(state) = life.state.as_ref().filter(|_| life.epoch == epoch) {
                    let outcome = state.timer(id, due);
                    let _ = self.settle(life, shared, outcome);
                }
            }
            Job::Line { epoch, proc, line } => {
                if let Some(state) = life.state.as_ref().filter(|_| life.epoch == epoch) {
                    let outcome = state.line(proc, line);
                    let _ = self.settle(life, shared, outcome);
                }
            }
            Job::Exit { epoch, proc, code } => {
                if let Some(state) = life.state.as_ref().filter(|_| life.epoch == epoch) {
                    let outcome = state.exit(proc, code);
                    let _ = self.settle(life, shared, outcome);
                }
            }
            Job::Bus { epoch, id, event } => {
                if let Some(state) = life.state.as_ref().filter(|_| life.epoch == epoch) {
                    let outcome = state.bus(id, event);
                    let _ = self.settle(life, shared, outcome);
                }
            }
            Job::Watch { epoch, id, paths } => {
                if let Some(state) = life.state.as_ref().filter(|_| life.epoch == epoch) {
                    let outcome = state.watch(id, paths);
                    let _ = self.settle(life, shared, outcome);
                }
            }
            Job::App(app) => {
                if let Some(state) = &life.state {
                    let outcome = state.set_app(&app);
                    let _ = self.settle(life, shared, outcome);
                }
            }
        }
        if life.state.as_ref().is_some_and(State::take_redraw) {
            shared.emit(Event::Redraw(self.id.clone()));
        }
    }

    /// `request` won't reach the state: if it brought an ask, that has
    /// no answer.
    fn unanswered(&self, shared: &Shared, request: &Request) {
        if let RequestKind::Message(m) = &request.kind
            && m.ask
        {
            shared.emit(Event::Reply {
                instance: self.id.clone(),
                ask: request.id,
                reply: None,
            });
        }
    }

    /// For a shared placement, its plugin's plugin table.
    fn target(&self, shared: &Shared) -> Option<Arc<Slot>> {
        let (shared_spec, role, plugin) = {
            let spec = lock(&self.spec);
            (spec.shared, spec.role, spec.plugin.clone())
        };
        if !shared_spec || role != Role::Widget {
            return None;
        }
        (lock(&shared.slots).values())
            .find(|s| {
                let spec = lock(&s.spec);
                spec.role == Role::Plugin && spec.plugin == plugin
            })
            .cloned()
    }

    /// A shared placement: use its plugin table's state if it is a
    /// service, or wait for it while it loads (true); false if it runs a
    /// state of its own (not shared, no such table, or not a service).
    fn join(self: &Arc<Self>, life: &mut Life, shared: &Arc<Shared>) -> bool {
        let target = self.target(shared);
        let status = target.as_ref().map(|t| lock(&t.status).clone());
        let (target, caps) = match (target, status) {
            (Some(t), Some(Status::Service(caps))) => (t, Some(caps)),
            (Some(t), Some(Status::Loading)) => (t, None),
            _ => {
                self.leave(shared);
                return false;
            }
        };
        // Its own state (and what it armed) goes.
        life.state = None;
        life.epoch += 1;
        *lock(&self.uses) = Some(target.id.clone());
        (lock(&shared.shares).entry(target.id.clone()))
            .or_default()
            .insert(self.id.clone());
        if let Some(caps) = caps {
            shared.emit(Event::Loaded {
                instance: self.id.clone(),
                caps,
            });
        }
        true
    }

    /// A shared placement stops using another's state.
    fn leave(&self, shared: &Shared) {
        let Some(target) = lock(&self.uses).take() else {
            return;
        };
        let mut shares = lock(&shared.shares);
        if let Some(users) = shares.get_mut(&target) {
            users.remove(&self.id);
            if users.is_empty() {
                shares.remove(&target);
            }
        }
    }

    /// Load the state anew (dropping the old one, whose bus names and
    /// objects wait for the new one).
    fn start(self: &Arc<Self>, life: &mut Life, shared: &Arc<Shared>) {
        if let Some(old) = life.state.take() {
            old.linger();
        }
        life.epoch += 1;
        *lock(&self.status) = Status::Loading;
        if life.removed {
            return;
        }
        let spec = lock(&self.spec).clone();
        let app = lock(&self.app).clone().or_else(|| spec.app.clone());
        let dirs = lock(&shared.dirs).clone();
        match State::load(
            &spec,
            app.as_ref(),
            life.epoch,
            self.link(shared),
            &shared.settings,
            dirs,
        ) {
            Ok((state, mut caps)) => {
                life.started = Some(Instant::now());
                // `span(s)` during setup is the widget's span.
                if let (Some(w), Some(span)) = (caps.widget.as_mut(), state.span()) {
                    w.span = span;
                }
                // A plugin table's state is only for the launcher,
                // messages, bus names and background plugins.
                if spec.role == Role::Widget || caps.kept() {
                    life.state = Some(state);
                }
                *lock(&self.status) = match caps.service() {
                    true => Status::Service(caps.clone()),
                    false => Status::Plain,
                };
                shared.emit(Event::Loaded {
                    instance: self.id.clone(),
                    caps,
                });
                if spec.role == Role::Plugin {
                    shared.share(self);
                }
            }
            Err(LoadError { message, retry }) => {
                let instance = self.id.clone();
                match retry {
                    true => self.crashed(life, shared, &spec, message),
                    false => {
                        warn!("plugin {}: {message}", spec.plugin);
                        shared.emit(Event::Failed {
                            instance,
                            error: message,
                        });
                    }
                }
            }
        }
    }

    /// The result of a call into the state; a fatal error drops it.
    fn settle<T>(
        self: &Arc<Self>,
        life: &mut Life,
        shared: &Arc<Shared>,
        outcome: Outcome<T>,
    ) -> Result<T, String> {
        match outcome {
            Outcome::Ok(v) => {
                life.last_error = None;
                Ok(v)
            }
            Outcome::Error(e) => {
                if life.last_error.as_ref() != Some(&e) {
                    warn!("plugin {}: {e}", lock(&self.spec).plugin);
                    life.last_error = Some(e.clone());
                }
                Err(e)
            }
            Outcome::Fatal(e) => {
                let spec = lock(&self.spec).clone();
                self.crashed(life, shared, &spec, e.clone());
                Err(e)
            }
        }
    }

    /// Drop the state and start it again after the backoff.
    fn crashed(
        self: &Arc<Self>,
        life: &mut Life,
        shared: &Arc<Shared>,
        spec: &InstanceSpec,
        error: String,
    ) {
        life.state = None;
        // What lingers of a state before it goes too.
        crate::service::forget(&self.id);
        *lock(&self.status) = Status::Loading;
        if life.started.is_some_and(|t| t.elapsed() >= HEALTHY) {
            life.failures = 0;
        }
        life.started = None;
        let delay = BACKOFF
            .saturating_mul(1 << life.failures.min(16))
            .min(MAX_BACKOFF);
        life.failures += 1;
        warn!(
            "plugin {}: {error}; restarting in {}s",
            spec.plugin,
            delay.as_secs()
        );
        shared.at(
            Instant::now() + delay,
            Arc::downgrade(self),
            Job::Restart { epoch: life.epoch },
        );
        shared.emit(Event::Failed {
            instance: self.id.clone(),
            error,
        });
    }
}

/// Lua states on a thread pool.
pub struct Runtime {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

impl Runtime {
    /// Start the threads; events go to `sink` (from any of them).
    pub fn new(
        settings: Settings,
        sink: impl Fn(Event) + Send + Sync + 'static,
    ) -> std::io::Result<Self> {
        let workers = settings.threads.max(1);
        let shared = Arc::new(Shared {
            sink: Box::new(sink),
            dirs: Mutex::new(Arc::from(settings.dirs.clone())),
            settings,
            run: Mutex::default(),
            run_cv: Condvar::new(),
            timers: Mutex::default(),
            timer_cv: Condvar::new(),
            slots: Mutex::default(),
            shares: Mutex::default(),
        });
        let mut runtime = Runtime {
            shared: shared.clone(),
            threads: Vec::new(),
        };
        for i in 0..workers {
            let shared = shared.clone();
            let thread = std::thread::Builder::new()
                .name(format!("lua-{i}"))
                .spawn(move || work(shared))?;
            runtime.threads.push(thread);
        }
        let thread = std::thread::Builder::new()
            .name("lua-timers".into())
            .spawn(move || tick(shared))?;
        runtime.threads.push(thread);
        Ok(runtime)
    }

    /// Run exactly these instances: new ones start, changed ones
    /// restart, the others stop.
    pub fn configure(&self, specs: Vec<InstanceSpec>) {
        let shared = &self.shared;
        let mut slots = lock(&shared.slots);
        slots.retain(|id, slot| {
            let keep = specs.iter().any(|s| s.id == *id);
            if !keep {
                Slot::push(slot, shared, Job::Stop);
            }
            keep
        });
        for spec in specs {
            match slots.get(&spec.id) {
                Some(slot) => {
                    let mut current = lock(&slot.spec);
                    if *current != spec {
                        *current = spec;
                        drop(current);
                        Slot::push(slot, shared, Job::Start { fresh: true });
                    }
                }
                None => {
                    let slot = Arc::new(Slot {
                        id: spec.id.clone(),
                        spec: Mutex::new(spec.clone()),
                        app: Mutex::default(),
                        jobs: Mutex::default(),
                        life: Mutex::default(),
                        status: Mutex::default(),
                        uses: Mutex::default(),
                    });
                    Slot::push(&slot, shared, Job::Start { fresh: true });
                    slots.insert(spec.id, slot);
                }
            }
        }
    }

    /// The file at `path` changed: restart the instances running it.
    pub fn reload(&self, path: &Path) {
        let slots = lock(&self.shared.slots);
        for slot in slots.values() {
            if lock(&slot.spec).source.path() == Some(path) {
                Slot::push(slot, &self.shared, Job::Start { fresh: true });
            }
        }
    }

    /// `require` looks along `dirs` now: if that changed, every instance
    /// restarts (what its modules are may have).
    pub fn set_dirs(&self, dirs: Vec<std::path::PathBuf>) {
        {
            let mut current = lock(&self.shared.dirs);
            if **current == *dirs {
                return;
            }
            *current = Arc::from(dirs);
        }
        let slots = lock(&self.shared.slots);
        for slot in slots.values() {
            Slot::push(slot, &self.shared, Job::Start { fresh: true });
        }
    }

    /// Ask `instance` for `kind`, due in `timeout`; None if there is no
    /// such instance. A shared placement's request goes to the state it
    /// uses, which answers it in its name.
    pub fn request(&self, instance: &str, kind: RequestKind, timeout: Duration) -> Option<Ticket> {
        self.request_with_activation(instance, kind, timeout, None)
    }

    pub fn request_with_activation(
        &self,
        instance: &str,
        kind: RequestKind,
        timeout: Duration,
        activation: Option<crate::channel::Activation>,
    ) -> Option<Ticket> {
        let (slot, uses) = {
            let slots = lock(&self.shared.slots);
            let slot = slots.get(instance).cloned()?;
            let uses = lock(&slot.uses).clone();
            let target = uses.and_then(|t| slots.get(&t).cloned());
            (slot, target)
        };
        let (mut request, ticket) = Request::new(kind, timeout);
        request.activation = activation;
        match uses {
            Some(target) => {
                let job = Job::Request(request, Some(slot.id.clone()));
                Slot::push(&target, &self.shared, job);
            }
            None => Slot::push(&slot, &self.shared, Job::Request(request, None)),
        }
        Some(ticket)
    }

    /// `instance`'s app is known by these names now (`shell.app`); a
    /// running state hears of it, and a (re)started one starts with it.
    pub fn set_app(&self, instance: &str, app: AppInfo) {
        let Some(slot) = lock(&self.shared.slots).get(instance).cloned() else {
            return;
        };
        let mut known = lock(&slot.app);
        let current = known.clone().or_else(|| lock(&slot.spec).app.clone());
        if current.as_ref() == Some(&app) {
            return;
        }
        *known = Some(app.clone());
        drop(known);
        Slot::push(&slot, &self.shared, Job::App(app));
    }

    /// The instances configured.
    pub fn instances(&self) -> Vec<InstanceId> {
        lock(&self.shared.slots).keys().cloned().collect()
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        lock(&self.shared.run).quit = true;
        self.shared.run_cv.notify_all();
        lock(&self.shared.timers).quit = true;
        self.shared.timer_cv.notify_all();
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
        // The states go (and kill their processes).
        let slots: Vec<_> = lock(&self.shared.slots).drain().map(|(_, s)| s).collect();
        for slot in slots {
            lock(&slot.life).state = None;
        }
        lock(&self.shared.run).ready.clear();
        lock(&self.shared.timers).heap.clear();
    }
}

/// A worker: run the ready slots' jobs.
fn work(shared: Arc<Shared>) {
    loop {
        let slot = {
            let mut q = lock(&shared.run);
            loop {
                if q.quit {
                    return;
                }
                if let Some(slot) = q.ready.pop_front() {
                    break slot;
                }
                q = shared.run_cv.wait(q).unwrap_or_else(|e| e.into_inner());
            }
        };
        for _ in 0..BATCH {
            let Some(job) = lock(&slot.jobs).queue.pop_front() else {
                break;
            };
            let ran = std::panic::catch_unwind(AssertUnwindSafe(|| slot.run(&shared, job)));
            if ran.is_err() {
                // The state may be broken: start over, as after a crash.
                let mut life = lock(&slot.life);
                let spec = lock(&slot.spec).clone();
                slot.crashed(&mut life, &shared, &spec, "panicked".into());
            }
        }
        let mut jobs = lock(&slot.jobs);
        match jobs.queue.is_empty() {
            true => jobs.scheduled = false,
            false => {
                drop(jobs);
                shared.ready(slot);
            }
        }
    }
}

/// The timer thread: push the jobs that are due.
fn tick(shared: Arc<Shared>) {
    let mut q = lock(&shared.timers);
    loop {
        if q.quit {
            return;
        }
        let now = Instant::now();
        match q.heap.peek().map(|Reverse(t)| t.due) {
            Some(due) if due <= now => {
                let Some(Reverse(t)) = q.heap.pop() else {
                    continue;
                };
                drop(q);
                if let Some(slot) = t.slot.upgrade() {
                    Slot::push(&slot, &shared, t.job);
                }
                q = lock(&shared.timers);
            }
            Some(due) => {
                q = (shared.timer_cv.wait_timeout(q, due - now))
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
            None => q = shared.timer_cv.wait(q).unwrap_or_else(|e| e.into_inner()),
        }
    }
}
