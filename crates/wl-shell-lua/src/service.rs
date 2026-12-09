//! `bus:own` and `bus:export`: D-Bus services in Lua.
//!
//! ```lua
//! local bus = shell.dbus.session()
//! local obj = bus:export('/org/example/Notes', 'org.example.Notes', {
//!   methods = {
//!     Add = { 's', 'u', function(args, call) return add(args[1]) end },
//!     Slow = { '', 's', function(args, call)
//!       shell.timer(100, function() call:reply('done') end)
//!       return call:later()
//!     end },
//!   },
//!   signals = { Added = 'us' },
//!   properties = { Count = { 'u', get = function() return n end } },
//! })
//! local name = bus:own('org.example.Notes', {
//!   replace = false, allow_replacement = false,
//!   on_acquired = function() end,
//!   on_lost = function(why) end,           -- 'exists', 'taken' or 'error'
//! })
//! obj:signal('Added', { id, text }, { dest = call.sender })  -- dest optional
//! obj:changed('Count')                     -- PropertiesChanged, from the getters
//! name:release(); obj:remove()
//! ```
//!
//! - A method is `{ in_sig, out_sig, fn }`. `fn(args, call)` gets the
//!   arguments as `call` replies give them, and `call.sender`; what it
//!   returns is the reply, converted by `out_sig`. `error('…')` answers
//!   `org.freedesktop.DBus.Error.Failed` with that text, `error({ name =
//!   …, message = … })` any other error. It may return `call:later()` and
//!   answer with `call:reply(…)` or `call:fail(…)` within 25 s, else the
//!   call fails.
//! - The bus thread serves the objects: each method call is a task that
//!   looks the object up in a registry kept per bus (shared with the
//!   plugins' threads, which export into it), queues the call as a job on
//!   the plugin's thread and waits for its answer, so a slow plugin holds
//!   up nobody else. It answers `Introspect`, `Peer` and `Properties`
//!   itself, from the declarations. (Not a zbus `ObjectServer`: its
//!   interfaces are Rust types, one name per type.)
//! - Reloads keep the names: a state dropped for a reload leaves its names
//!   and objects lingering for [`LINGER`]. Calls to a lingering object are
//!   held until the new state exports the same path and interface (then
//!   they go to it), or fail when the time is up and the names are
//!   released. A state that fails or stops releases them at once.
//! - Each state may own [`MAX_NAMES`] names and export [`MAX_OBJECTS`]
//!   objects.

use std::collections::{BTreeSet, HashMap};
use std::str::FromStr;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use futures_lite::StreamExt;
use mlua::{
    Function, IntoLuaMulti, Lua, MultiValue, Table, UserData, UserDataFields, UserDataMethods,
    Value as LuaValue,
};
use wl_shell_log::warn;
use zbus::message::{Flags, Type as MessageType};
use zbus::names::{ErrorName, InterfaceName, MemberName, WellKnownName};
use zbus::zvariant::{
    Array, Dict, ObjectPath, OwnedValue, Signature, Structure, StructureBuilder, Value,
};
use zbus::{Connection, MatchRule, MessageStream};

use crate::channel::InstanceId;
use crate::dbus::{self, BusEvent, BusKind, Command, DBUS, DBUS_PATH, PROPERTIES, QUEUE, bus};
use crate::runtime::{Job, lock};
use crate::state::{BUS, host};

/// How long a reloaded state's names and objects wait for the new one.
pub(crate) const LINGER: Duration = Duration::from_secs(5);
/// How long a method call waits for the plugin's answer.
const REPLY_TIMEOUT: Duration = Duration::from_secs(25);
/// How often a call held for a lingering object looks again.
const HOLD_POLL: Duration = Duration::from_millis(20);
/// Names a state may own.
pub(crate) const MAX_NAMES: usize = 16;
/// Objects a state may export.
pub(crate) const MAX_OBJECTS: usize = 64;

const INTROSPECTABLE: &str = "org.freedesktop.DBus.Introspectable";
const PEER: &str = "org.freedesktop.DBus.Peer";

const FAILED: &str = "org.freedesktop.DBus.Error.Failed";
const NO_REPLY: &str = "org.freedesktop.DBus.Error.NoReply";
const INVALID_ARGS: &str = "org.freedesktop.DBus.Error.InvalidArgs";
const UNKNOWN_OBJECT: &str = "org.freedesktop.DBus.Error.UnknownObject";
const UNKNOWN_INTERFACE: &str = "org.freedesktop.DBus.Error.UnknownInterface";
const UNKNOWN_METHOD: &str = "org.freedesktop.DBus.Error.UnknownMethod";
const UNKNOWN_PROPERTY: &str = "org.freedesktop.DBus.Error.UnknownProperty";
const READ_ONLY: &str = "org.freedesktop.DBus.Error.PropertyReadOnly";
const ACCESS_DENIED: &str = "org.freedesktop.DBus.Error.AccessDenied";

/// Named registry value: `function(f, ...) return table.pack(pcall(f, ...)) end`.
pub(crate) const PCALL: &str = "wl_shell_pcall";

/// `RequestName` flags.
const ALLOW_REPLACEMENT: u32 = 0x1;
const REPLACE_EXISTING: u32 = 0x2;
const DO_NOT_QUEUE: u32 = 0x4;

// -- what an object declares ------------------------------------------------

#[derive(Debug)]
struct Method {
    input: String,
    output: String,
}

#[derive(Debug)]
struct Property {
    sig: Signature,
    get: bool,
    set: bool,
}

/// An exported interface: its members' signatures.
#[derive(Debug, Default)]
pub(crate) struct Decl {
    methods: HashMap<String, Method>,
    signals: HashMap<String, String>,
    properties: HashMap<String, Property>,
}

/// The complete types in `sig` (a list of them, as a method's arguments).
fn types(sig: &str) -> Result<Vec<Signature>, String> {
    let sig = sig.trim();
    if sig.is_empty() {
        return Ok(Vec::new());
    }
    match Signature::from_str(&format!("({sig})")) {
        Ok(Signature::Structure(fields)) => Ok(fields.iter().cloned().collect()),
        _ => Err(format!("bad signature {sig:?}")),
    }
}

/// `sig` as a list of complete types, written out the same way whatever
/// way it was given.
fn normal(sig: &str) -> String {
    (types(sig).unwrap_or_default().iter())
        .map(|s| s.to_string())
        .collect()
}

// -- what goes between the bus thread and a plugin --------------------------

/// A D-Bus error to answer with.
#[derive(Debug)]
pub(crate) struct Fault {
    name: String,
    message: String,
}

impl Fault {
    fn new(name: &str, message: impl Into<String>) -> Self {
        Fault {
            name: name.into(),
            message: message.into(),
        }
    }

    fn failed(message: impl Into<String>) -> Self {
        Fault::new(FAILED, message)
    }
}

/// A call's answer: the reply's body, or an error.
type Answer = Result<Option<Structure<'static>>, Fault>;

/// Where a call's answer goes (dropping it answers that there is none).
#[derive(Debug)]
pub(crate) struct Responder(async_channel::Sender<Answer>);

impl Responder {
    fn send(self, answer: Answer) {
        let _ = self.0.try_send(answer);
    }
}

#[derive(Debug)]
pub(crate) enum Request {
    Method {
        member: String,
        args: Vec<OwnedValue>,
        images: dbus::ImageHints,
    },
    Get(String),
    GetAll,
    Set(String, OwnedValue),
}

/// A call for an object, as its plugin gets it.
#[derive(Debug)]
pub(crate) struct Incoming {
    request: Request,
    sender: Option<String>,
    decl: Arc<Decl>,
    answer: Responder,
}

/// What happened to a name a plugin asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NameEvent {
    Acquired,
    /// `'exists'`, `'taken'` or `'error'`.
    Lost(&'static str),
}

/// A signal to send.
pub(crate) struct Emission {
    dest: Option<String>,
    path: String,
    iface: String,
    member: String,
    body: Option<Structure<'static>>,
}

// -- the registry -----------------------------------------------------------

type Deliver<T> = Arc<dyn Fn(T) -> bool + Send + Sync>;

struct Object {
    id: u64,
    instance: InstanceId,
    decl: Arc<Decl>,
    /// None while it lingers.
    deliver: Option<Deliver<Incoming>>,
    until: Option<Instant>,
}

struct Name {
    id: u64,
    /// The id of the `own` that asked the bus for it (it stays when a
    /// reloaded state takes the name over).
    ticket: u64,
    instance: InstanceId,
    deliver: Option<Deliver<NameEvent>>,
    /// The bus gave it to us.
    owned: bool,
    until: Option<Instant>,
}

/// A bus's exported objects (by path and interface) and the names asked
/// for.
#[derive(Default)]
struct Services {
    objects: HashMap<(String, String), Object>,
    names: HashMap<String, Name>,
}

fn services(kind: BusKind) -> &'static Mutex<Services> {
    static SESSION: LazyLock<Mutex<Services>> = LazyLock::new(Mutex::default);
    static SYSTEM: LazyLock<Mutex<Services>> = LazyLock::new(Mutex::default);
    match kind {
        BusKind::Session => &SESSION,
        BusKind::System => &SYSTEM,
    }
}

/// A name or an object a state holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Held {
    pub kind: BusKind,
    pub id: u64,
    pub name: bool,
}

/// A state is gone: what it held goes, or lingers (`linger`, a reload)
/// for the next state of its instance.
pub(crate) fn detach(held: Vec<Held>, linger: bool) {
    for kind in [BusKind::Session, BusKind::System] {
        let mine: Vec<&Held> = held.iter().filter(|h| h.kind == kind).collect();
        if mine.is_empty() {
            continue;
        }
        let until = Instant::now() + LINGER;
        let mut release = Vec::new();
        let mut lingering = false;
        {
            let mut s = lock(services(kind));
            for h in mine {
                if h.name {
                    let Some(key) = (s.names.iter())
                        .find(|(_, n)| n.id == h.id)
                        .map(|(k, _)| k.clone())
                    else {
                        continue;
                    };
                    if linger && let Some(n) = s.names.get_mut(&key) {
                        n.deliver = None;
                        n.until = Some(until);
                        lingering = true;
                    } else if s.names.remove(&key).is_some_and(|n| n.owned) {
                        release.push(key);
                    }
                } else {
                    let Some(key) = (s.objects.iter())
                        .find(|(_, o)| o.id == h.id)
                        .map(|(k, _)| k.clone())
                    else {
                        continue;
                    };
                    if linger && let Some(o) = s.objects.get_mut(&key) {
                        o.deliver = None;
                        o.until = Some(until);
                        lingering = true;
                    } else {
                        s.objects.remove(&key);
                    }
                }
            }
        }
        for name in release {
            bus(kind).send(Command::Release(name));
        }
        if lingering {
            bus(kind).send(Command::Linger(until));
        }
    }
}

/// `instance` failed or stopped: what lingers of it goes now.
pub(crate) fn forget(instance: &str) {
    for kind in [BusKind::Session, BusKind::System] {
        let mut release = Vec::new();
        {
            let mut s = lock(services(kind));
            (s.objects).retain(|_, o| !(o.instance == instance && o.until.is_some()));
            s.names.retain(|name, n| {
                let gone = n.instance == instance && n.until.is_some();
                if gone && n.owned {
                    release.push(name.clone());
                }
                !gone
            });
        }
        for name in release {
            bus(kind).send(Command::Release(name));
        }
    }
}

// -- the bus thread ---------------------------------------------------------

/// Start serving on `conn`: the method calls, and names it loses. The
/// streams are made before this returns, so no call is missed after it.
pub(crate) async fn serve(
    kind: BusKind,
    conn: &Connection,
    spawner: &Arc<async_executor::Executor<'static>>,
) -> Vec<async_executor::Task<()>> {
    let made = async {
        let calls = MatchRule::builder()
            .msg_type(MessageType::MethodCall)
            .build();
        let lost = MatchRule::builder()
            .msg_type(MessageType::Signal)
            .sender(DBUS)?
            .interface(DBUS)?
            .member("NameLost")?
            .build();
        let calls = MessageStream::for_match_rule(calls, conn, Some(QUEUE)).await?;
        let lost = MessageStream::for_match_rule(lost, conn, Some(QUEUE)).await?;
        Ok::<_, zbus::Error>((calls, lost))
    };
    match made.await {
        Ok((calls, lost)) => vec![
            spawner.spawn(dispatch(kind, conn.clone(), calls, spawner.clone())),
            spawner.spawn(lost_names(kind, conn.clone(), lost)),
        ],
        Err(e) => {
            warn!("D-Bus: serving on the {} bus: {e}", kind.name());
            Vec::new()
        }
    }
}

/// Ask the bus for `name` for the `own` of `ticket`.
pub(crate) async fn request_name(
    kind: BusKind,
    conn: &Connection,
    name: String,
    ticket: u64,
    flags: u32,
) {
    let reply = conn
        .call_method(
            Some(DBUS),
            DBUS_PATH,
            Some(DBUS),
            "RequestName",
            &(name.as_str(), flags),
        )
        .await;
    let code = reply
        .map_err(dbus::error_text)
        .and_then(|m| (m.body().deserialize::<u32>()).map_err(|e| e.to_string()));
    if settle_name(kind, &name, ticket, code) {
        release_name(conn, &name).await;
    }
}

/// The bus's answer to the `own` of `ticket`: tell its plugin. True if
/// we got a name nobody wants any more.
pub(crate) fn settle_name(
    kind: BusKind,
    name: &str,
    ticket: u64,
    code: Result<u32, String>,
) -> bool {
    let (event, deliver, stale) = {
        let mut s = lock(services(kind));
        let ours = s.names.get(name).map(|n| n.ticket == ticket);
        match (code, ours) {
            // The primary owner, or already it.
            (Ok(1 | 4), Some(true)) => {
                let n = s.names.get_mut(name).expect("the name");
                n.owned = true;
                (Some(NameEvent::Acquired), n.deliver.clone(), false)
            }
            // Released before the bus answered.
            (Ok(1 | 4), None) => (None, None, true),
            (Ok(_), Some(true)) => {
                let n = s.names.remove(name).expect("the name");
                (Some(NameEvent::Lost("exists")), n.deliver, false)
            }
            (Err(e), Some(true)) => {
                warn!("D-Bus: owning {name}: {e}");
                let n = s.names.remove(name).expect("the name");
                (Some(NameEvent::Lost("error")), n.deliver, false)
            }
            _ => (None, None, false),
        }
    };
    if let (Some(event), Some(deliver)) = (event, deliver) {
        deliver(event);
    }
    stale
}

pub(crate) async fn release_name(conn: &Connection, name: &str) {
    let released = conn
        .call_method(Some(DBUS), DBUS_PATH, Some(DBUS), "ReleaseName", &(name,))
        .await;
    if let Err(e) = released {
        warn!("D-Bus: releasing {name}: {}", dbus::error_text(e));
    }
}

/// Once `until` has passed, drop what lingers past it.
pub(crate) async fn expire(kind: BusKind, conn: Connection, until: Instant) {
    async_io::Timer::at(until).await;
    let now = Instant::now();
    let mut release = Vec::new();
    {
        let mut s = lock(services(kind));
        (s.objects).retain(|_, o| o.until.is_none_or(|u| u > now));
        s.names.retain(|name, n| {
            let gone = n.until.is_some_and(|u| u <= now);
            if gone && n.owned {
                release.push(name.clone());
            }
            !gone
        });
    }
    for name in release {
        release_name(&conn, &name).await;
    }
}

pub(crate) async fn emit(conn: Connection, e: Emission) {
    let sent = match &e.body {
        Some(body) => {
            conn.emit_signal(
                e.dest.as_deref(),
                e.path.as_str(),
                e.iface.as_str(),
                e.member.as_str(),
                body,
            )
            .await
        }
        None => {
            conn.emit_signal(
                e.dest.as_deref(),
                e.path.as_str(),
                e.iface.as_str(),
                e.member.as_str(),
                &(),
            )
            .await
        }
    };
    if let Err(err) = sent {
        warn!("D-Bus: signal {}.{}: {err}", e.iface, e.member);
    }
}

/// Names the bus took from us.
async fn lost_names(kind: BusKind, conn: Connection, mut stream: MessageStream) {
    while let Some(msg) = stream.next().await {
        let Ok(msg) = msg else { continue };
        let Ok(name) = msg.body().deserialize::<String>() else {
            continue;
        };
        // A NameLost of a release may come after the name was asked for
        // again (and given).
        let me = conn.unique_name().map(|u| u.to_string());
        if me.is_some() && dbus::name_owner(&conn, &name).await == me {
            continue;
        }
        let deliver = {
            let mut s = lock(services(kind));
            match s.names.get(&name) {
                Some(n) if n.owned => s.names.remove(&name).and_then(|n| n.deliver),
                _ => None,
            }
        };
        if let Some(deliver) = deliver {
            deliver(NameEvent::Lost("taken"));
        }
    }
}

async fn dispatch(
    kind: BusKind,
    conn: Connection,
    mut calls: MessageStream,
    spawner: Arc<async_executor::Executor<'static>>,
) {
    while let Some(msg) = calls.next().await {
        let Ok(msg) = msg else { continue };
        spawner.spawn(answer(kind, conn.clone(), msg)).detach();
    }
}

/// Handle the method call `msg` and send its answer.
async fn answer(kind: BusKind, conn: Connection, msg: zbus::Message) {
    let quiet = (msg.primary_header().flags()).contains(Flags::NoReplyExpected);
    let result = handle(kind, &msg).await;
    if quiet {
        return;
    }
    let hdr = msg.header();
    let reply = match result {
        Ok(Some(body)) => zbus::Message::method_return(&hdr).and_then(|b| b.build(&body)),
        Ok(None) => zbus::Message::method_return(&hdr).and_then(|b| b.build(&())),
        Err(f) => zbus::Message::error(&hdr, f.name.as_str())
            .or_else(|_| zbus::Message::error(&hdr, FAILED))
            .and_then(|b| b.build(&(f.message.as_str(),))),
    };
    let sent = match reply {
        Ok(m) => conn.send(&m).await,
        Err(e) => Err(e),
    };
    if let Err(e) = sent {
        warn!("D-Bus: answering a call: {e}");
    }
}

/// A body of the one value `v`.
fn one(v: Value<'static>) -> Result<Option<Structure<'static>>, Fault> {
    (StructureBuilder::new().append_field(v).build())
        .map(Some)
        .map_err(|e| Fault::failed(e.to_string()))
}

async fn handle(kind: BusKind, msg: &zbus::Message) -> Answer {
    let hdr = msg.header();
    let path = hdr.path().map(|p| p.to_string()).unwrap_or_default();
    let iface = hdr.interface().map(|i| i.to_string());
    let member = hdr.member().map(|m| m.to_string()).unwrap_or_default();
    let sender = hdr.sender().map(|s| s.to_string());
    let args = dbus::arguments(msg).map_err(|e| Fault::new(INVALID_ARGS, e))?;
    match iface.as_deref() {
        Some(INTROSPECTABLE) => match member.as_str() {
            "Introspect" => one(Value::from(introspect(kind, &path)?)),
            _ => Err(Fault::new(UNKNOWN_METHOD, member)),
        },
        Some(PEER) => match member.as_str() {
            "Ping" => Ok(None),
            "GetMachineId" => {
                let id = ["/etc/machine-id", "/var/lib/dbus/machine-id"]
                    .iter()
                    .find_map(|p| std::fs::read_to_string(p).ok())
                    .map(|s| s.trim().to_string())
                    .ok_or_else(|| Fault::failed("no machine id"))?;
                one(Value::from(id))
            }
            _ => Err(Fault::new(UNKNOWN_METHOD, member)),
        },
        Some(PROPERTIES) => properties(kind, &path, &member, args, sender).await,
        iface => {
            let (decl, deliver) = find(kind, &path, iface, Some(&member)).await?;
            let Some(m) = decl.methods.get(&member) else {
                return Err(Fault::new(UNKNOWN_METHOD, format!("no method {member}")));
            };
            let got: String = args
                .iter()
                .map(|v| v.value_signature().to_string())
                .collect();
            if got != normal(&m.input) {
                return Err(Fault::new(
                    INVALID_ARGS,
                    format!("{member} takes ({}), not ({got})", m.input),
                ));
            }
            let images = if iface == Some("org.freedesktop.Notifications")
                && member == "Notify"
                && got == "susssasa{sv}i"
            {
                dbus::image_hints(args.get(6))
            } else {
                dbus::ImageHints::new()
            };
            let request = Request::Method {
                member,
                args,
                images,
            };
            ask(deliver, decl, request, sender).await
        }
    }
}

async fn properties(
    kind: BusKind,
    path: &str,
    member: &str,
    args: Vec<OwnedValue>,
    sender: Option<String>,
) -> Answer {
    let text = |i: usize| match args.get(i).map(|v| &**v) {
        Some(Value::Str(s)) => Ok(s.to_string()),
        _ => Err(Fault::new(INVALID_ARGS, format!("{member}: bad arguments"))),
    };
    let iface = text(0)?;
    let (decl, deliver) = find(kind, path, Some(&iface), None).await?;
    let property = |name: &str| {
        (decl.properties.get(name))
            .ok_or_else(|| Fault::new(UNKNOWN_PROPERTY, format!("no property {name}")))
    };
    let request = match member {
        "Get" => {
            let name = text(1)?;
            if !property(&name)?.get {
                return Err(Fault::new(ACCESS_DENIED, format!("{name} is write-only")));
            }
            Request::Get(name)
        }
        "GetAll" => {
            if !decl.properties.values().any(|p| p.get) {
                let empty = Dict::new(&Signature::Str, &Signature::Variant);
                return one(Value::Dict(empty));
            }
            Request::GetAll
        }
        "Set" => {
            let name = text(1)?;
            let p = property(&name)?;
            if !p.set {
                return Err(Fault::new(READ_ONLY, format!("{name} is read-only")));
            }
            let Some(value) = args.into_iter().nth(2) else {
                return Err(Fault::new(INVALID_ARGS, "Set: no value"));
            };
            let inner = match &*value {
                Value::Value(v) => v.value_signature().clone(),
                v => v.value_signature().clone(),
            };
            if inner != p.sig {
                return Err(Fault::new(
                    INVALID_ARGS,
                    format!("{name} is {}, not {inner}", p.sig),
                ));
            }
            Request::Set(name, value)
        }
        _ => return Err(Fault::new(UNKNOWN_METHOD, member.to_string())),
    };
    ask(deliver, decl.clone(), request, sender).await
}

enum Found {
    Live(Arc<Decl>, Deliver<Incoming>),
    Wait(Instant),
}

/// The object at `path` with `iface` (or, without one, with the method
/// `member`); a call to one that lingers waits for the next state.
async fn find(
    kind: BusKind,
    path: &str,
    iface: Option<&str>,
    member: Option<&str>,
) -> Result<(Arc<Decl>, Deliver<Incoming>), Fault> {
    loop {
        let found = {
            let s = lock(services(kind));
            let hit = (s.objects.iter()).find(|((p, i), o)| {
                p == path
                    && match iface {
                        Some(want) => i == want,
                        None => member.is_some_and(|m| o.decl.methods.contains_key(m)),
                    }
            });
            match hit {
                Some((_, o)) => match (&o.deliver, o.until) {
                    (Some(d), _) => Ok(Found::Live(o.decl.clone(), d.clone())),
                    (None, Some(until)) => Ok(Found::Wait(until)),
                    (None, None) => Err(Fault::new(UNKNOWN_OBJECT, path)),
                },
                None if s.objects.keys().any(|(p, _)| p == path) => Err(match iface {
                    Some(i) => Fault::new(UNKNOWN_INTERFACE, format!("no interface {i} at {path}")),
                    None => Fault::new(
                        UNKNOWN_METHOD,
                        format!("no method {} at {path}", member.unwrap_or("")),
                    ),
                }),
                None => Err(Fault::new(UNKNOWN_OBJECT, format!("no object at {path}"))),
            }
        };
        match found? {
            Found::Live(decl, deliver) => return Ok((decl, deliver)),
            Found::Wait(until) if Instant::now() < until => {
                async_io::Timer::after(HOLD_POLL).await;
            }
            Found::Wait(_) => {
                return Err(Fault::new(UNKNOWN_OBJECT, format!("{path} is gone")));
            }
        }
    }
}

/// Hand `request` to the plugin and wait for its answer.
async fn ask(
    deliver: Deliver<Incoming>,
    decl: Arc<Decl>,
    request: Request,
    sender: Option<String>,
) -> Answer {
    let (tx, rx) = async_channel::bounded(1);
    let incoming = Incoming {
        request,
        sender,
        decl,
        answer: Responder(tx),
    };
    if !deliver(incoming) {
        return Err(Fault::new(NO_REPLY, "the plugin is gone"));
    }
    let wait = async {
        (rx.recv().await).unwrap_or_else(|_| Err(Fault::new(NO_REPLY, "the plugin didn't answer")))
    };
    let timeout = async {
        async_io::Timer::after(REPLY_TIMEOUT).await;
        Err(Fault::new(NO_REPLY, "the plugin didn't answer in time"))
    };
    futures_lite::future::or(wait, timeout).await
}

/// The introspection data of `path`.
fn introspect(kind: BusKind, path: &str) -> Result<String, Fault> {
    let s = lock(services(kind));
    let mut here: Vec<(&String, &Arc<Decl>)> = (s.objects.iter())
        .filter(|((p, _), _)| p == path)
        .map(|((_, i), o)| (i, &o.decl))
        .collect();
    here.sort_by_key(|(i, _)| *i);
    let prefix = match path {
        "/" => "/".to_string(),
        p => format!("{p}/"),
    };
    let children: BTreeSet<&str> = (s.objects.keys())
        .filter_map(|(p, _)| p.strip_prefix(prefix.as_str()))
        .filter_map(|rest| rest.split('/').next())
        .filter(|c| !c.is_empty())
        .collect();
    if here.is_empty() && children.is_empty() {
        return Err(Fault::new(UNKNOWN_OBJECT, format!("no object at {path}")));
    }
    let mut xml = String::from(
        "<!DOCTYPE node PUBLIC \"-//freedesktop//DTD D-BUS Object Introspection 1.0//EN\"\n \
         \"http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd\">\n<node>\n",
    );
    xml.push_str(STANDARD);
    let args = |xml: &mut String, sig: &str, direction: Option<&str>| {
        for t in types(sig).unwrap_or_default() {
            match direction {
                Some(d) => xml.push_str(&format!("      <arg type=\"{t}\" direction=\"{d}\"/>\n")),
                None => xml.push_str(&format!("      <arg type=\"{t}\"/>\n")),
            }
        }
    };
    for (iface, decl) in here {
        xml.push_str(&format!("  <interface name=\"{iface}\">\n"));
        let mut methods: Vec<_> = decl.methods.iter().collect();
        methods.sort_by_key(|(n, _)| *n);
        for (name, m) in methods {
            xml.push_str(&format!("    <method name=\"{name}\">\n"));
            args(&mut xml, &m.input, Some("in"));
            args(&mut xml, &m.output, Some("out"));
            xml.push_str("    </method>\n");
        }
        let mut signals: Vec<_> = decl.signals.iter().collect();
        signals.sort();
        for (name, sig) in signals {
            xml.push_str(&format!("    <signal name=\"{name}\">\n"));
            args(&mut xml, sig, None);
            xml.push_str("    </signal>\n");
        }
        let mut props: Vec<_> = decl.properties.iter().collect();
        props.sort_by_key(|(n, _)| *n);
        for (name, p) in props {
            let access = match (p.get, p.set) {
                (true, true) => "readwrite",
                (false, true) => "write",
                _ => "read",
            };
            xml.push_str(&format!(
                "    <property name=\"{name}\" type=\"{}\" access=\"{access}\"/>\n",
                p.sig
            ));
        }
        xml.push_str("  </interface>\n");
    }
    for child in children {
        xml.push_str(&format!("  <node name=\"{child}\"/>\n"));
    }
    xml.push_str("</node>\n");
    Ok(xml)
}

const STANDARD: &str = r#"  <interface name="org.freedesktop.DBus.Introspectable">
    <method name="Introspect">
      <arg type="s" direction="out"/>
    </method>
  </interface>
  <interface name="org.freedesktop.DBus.Peer">
    <method name="Ping"/>
    <method name="GetMachineId">
      <arg type="s" direction="out"/>
    </method>
  </interface>
  <interface name="org.freedesktop.DBus.Properties">
    <method name="Get">
      <arg type="s" direction="in"/>
      <arg type="s" direction="in"/>
      <arg type="v" direction="out"/>
    </method>
    <method name="GetAll">
      <arg type="s" direction="in"/>
      <arg type="a{sv}" direction="out"/>
    </method>
    <method name="Set">
      <arg type="s" direction="in"/>
      <arg type="s" direction="in"/>
      <arg type="v" direction="in"/>
    </method>
    <signal name="PropertiesChanged">
      <arg type="s"/>
      <arg type="a{sv}"/>
      <arg type="as"/>
    </signal>
  </interface>
"#;

// -- the Lua side -----------------------------------------------------------

fn runtime(e: impl std::fmt::Display) -> mlua::Error {
    mlua::Error::runtime(e.to_string())
}

/// `bus:own(name, opts)`.
pub(crate) fn own(
    lua: &Lua,
    kind: BusKind,
    name: String,
    opts: Option<Table>,
) -> mlua::Result<NameHandle> {
    WellKnownName::try_from(name.as_str()).map_err(|e| runtime(format!("own {name:?}: {e}")))?;
    let host = host(lua)?;
    let names = lock(&host.held).iter().filter(|h| h.name).count();
    if names >= MAX_NAMES {
        return Err(runtime(format!(
            "own {name}: a plugin owns at most {MAX_NAMES} names"
        )));
    }
    let flag = |k: &str| -> mlua::Result<bool> {
        Ok(match &opts {
            Some(t) => t.get::<Option<bool>>(k)?.unwrap_or(false),
            None => false,
        })
    };
    let mut flags = DO_NOT_QUEUE;
    if flag("replace")? {
        flags |= REPLACE_EXISTING;
    }
    if flag("allow_replacement")? {
        flags |= ALLOW_REPLACEMENT;
    }
    let entry = lua.create_table()?;
    entry.set("shape", dbus::Shape::Owner.name())?;
    if let Some(t) = &opts {
        entry.set("on_acquired", t.get::<Option<Function>>("on_acquired")?)?;
        entry.set("on_lost", t.get::<Option<Function>>("on_lost")?)?;
    }

    enum Then {
        Request,
        Now(NameEvent),
        Wait,
    }
    let mut s = lock(services(kind));
    if (s.names.get(&name)).is_some_and(|n| n.instance == host.instance && n.until.is_none()) {
        return Err(runtime(format!("own {name}: owned already")));
    }
    let id = dbus::keep(lua, entry)?;
    let (link, epoch) = (host.link.clone(), host.epoch);
    let deliver: Deliver<NameEvent> = Arc::new(move |event| {
        link.push(Job::Bus {
            epoch,
            id,
            event: BusEvent::Owner(event),
        })
    });
    let then = match s.names.get_mut(&name) {
        // The last state of this instance's, kept over its reload.
        Some(n) if n.instance == host.instance => {
            n.id = id;
            n.deliver = Some(deliver.clone());
            n.until = None;
            match n.owned {
                true => Then::Now(NameEvent::Acquired),
                false => Then::Wait,
            }
        }
        // Another plugin of this program has it.
        Some(_) => Then::Now(NameEvent::Lost("exists")),
        None => {
            s.names.insert(
                name.clone(),
                Name {
                    id,
                    ticket: id,
                    instance: host.instance.clone(),
                    deliver: Some(deliver.clone()),
                    owned: false,
                    until: None,
                },
            );
            Then::Request
        }
    };
    drop(s);
    lock(&host.held).push(Held {
        kind,
        id,
        name: true,
    });
    match then {
        Then::Request => bus(kind).send(Command::Own {
            name: name.clone(),
            ticket: id,
            flags,
        }),
        Then::Now(event) => {
            deliver(event);
        }
        Then::Wait => {}
    }
    Ok(NameHandle { kind, id, name })
}

/// What `own` returns.
pub(crate) struct NameHandle {
    kind: BusKind,
    id: u64,
    name: String,
}

impl UserData for NameHandle {
    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("name", |_, this| Ok(this.name.clone()));
    }

    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("release", |lua, this, ()| {
            let host = host(lua)?;
            let held = Held {
                kind: this.kind,
                id: this.id,
                name: true,
            };
            lock(&host.held).retain(|h| *h != held);
            let callbacks: Table = lua.named_registry_value(BUS)?;
            callbacks.set(this.id, LuaValue::Nil)?;
            let owned = {
                let mut s = lock(services(this.kind));
                match s.names.get(&this.name) {
                    Some(n) if n.id == this.id => s.names.remove(&this.name).map(|n| n.owned),
                    _ => None,
                }
            };
            if owned == Some(true) {
                bus(this.kind).send(Command::Release(this.name.clone()));
            }
            Ok(())
        });
        methods.add_meta_method(mlua::MetaMethod::ToString, |_, this, ()| {
            Ok(format!("name {}", this.name))
        });
    }
}

/// A member's name, checked.
fn member(what: &str, name: &str) -> mlua::Result<()> {
    MemberName::try_from(name)
        .map(|_| ())
        .map_err(|e| runtime(format!("{what} {name:?}: {e}")))
}

/// A list of complete types, checked.
fn signature(what: &str, v: Option<String>) -> mlua::Result<String> {
    let sig = v.unwrap_or_default().trim().to_string();
    types(&sig).map_err(|e| runtime(format!("{what}: {e}")))?;
    Ok(sig)
}

/// Read what `t` (`bus:export`'s table) declares; the functions go into
/// `entry`.
fn declare(lua: &Lua, t: &Table, entry: &Table) -> mlua::Result<Decl> {
    let mut decl = Decl::default();
    let (methods, getters, setters) = (
        lua.create_table()?,
        lua.create_table()?,
        lua.create_table()?,
    );
    if let Some(list) = t.get::<Option<Table>>("methods")? {
        for pair in list.pairs::<String, Table>() {
            let (name, m) = pair.map_err(|e| runtime(format!("methods: {e}")))?;
            member("method", &name)?;
            let what = format!("method {name}");
            let input = signature(&what, m.get(1)?)?;
            let output = signature(&what, m.get(2)?)?;
            let f: Function = (m.get::<Option<Function>>(3)?)
                .ok_or_else(|| runtime(format!("{what}: expected {{ in, out, fn }}")))?;
            methods.set(name.as_str(), f)?;
            decl.methods.insert(name, Method { input, output });
        }
    }
    if let Some(list) = t.get::<Option<Table>>("signals")? {
        for pair in list.pairs::<String, String>() {
            let (name, sig) = pair.map_err(|e| runtime(format!("signals: {e}")))?;
            member("signal", &name)?;
            let sig = signature(&format!("signal {name}"), Some(sig))?;
            decl.signals.insert(name, sig);
        }
    }
    if let Some(list) = t.get::<Option<Table>>("properties")? {
        for pair in list.pairs::<String, Table>() {
            let (name, p) = pair.map_err(|e| runtime(format!("properties: {e}")))?;
            member("property", &name)?;
            let what = format!("property {name}");
            let sig = signature(&what, p.get(1)?)?;
            let sig = match types(&sig).unwrap_or_default().as_slice() {
                [one] => one.clone(),
                _ => return Err(runtime(format!("{what}: expected one type, got {sig:?}"))),
            };
            let get = p.get::<Option<Function>>("get")?;
            let set = p.get::<Option<Function>>("set")?;
            if get.is_none() && set.is_none() {
                return Err(runtime(format!("{what}: give get, set or both")));
            }
            let property = Property {
                sig,
                get: get.is_some(),
                set: set.is_some(),
            };
            getters.set(name.as_str(), get)?;
            setters.set(name.as_str(), set)?;
            decl.properties.insert(name, property);
        }
    }
    entry.set("methods", methods)?;
    entry.set("get", getters)?;
    entry.set("set", setters)?;
    Ok(decl)
}

/// `bus:export(path, iface, decl)`.
pub(crate) fn export(
    lua: &Lua,
    kind: BusKind,
    path: String,
    iface: String,
    t: Table,
) -> mlua::Result<ObjectHandle> {
    ObjectPath::try_from(path.as_str())
        .map_err(|_| runtime(format!("export: bad path {path:?}")))?;
    InterfaceName::try_from(iface.as_str())
        .map_err(|e| runtime(format!("export: interface {iface:?}: {e}")))?;
    if [INTROSPECTABLE, PEER, PROPERTIES].contains(&iface.as_str()) {
        return Err(runtime(format!("export: {iface} is the bus thread's")));
    }
    let host = host(lua)?;
    let objects = lock(&host.held).iter().filter(|h| !h.name).count();
    if objects >= MAX_OBJECTS {
        return Err(runtime(format!(
            "export: a plugin exports at most {MAX_OBJECTS} objects"
        )));
    }
    let entry = lua.create_table()?;
    entry.set("shape", dbus::Shape::Object.name())?;
    let decl = Arc::new(
        declare(lua, &t, &entry).map_err(|e| runtime(format!("export {path} {iface}: {e}")))?,
    );

    let key = (path.clone(), iface.clone());
    let mut s = lock(services(kind));
    match s.objects.get(&key) {
        Some(o) if o.instance == host.instance && o.until.is_some() => {}
        Some(o) if o.instance == host.instance => {
            return Err(runtime(format!(
                "export: {path} {iface} is exported already"
            )));
        }
        Some(o) => {
            return Err(runtime(format!(
                "export: {path} {iface} is exported by {}",
                o.instance
            )));
        }
        None => {}
    }
    let id = dbus::keep(lua, entry)?;
    let (link, epoch) = (host.link.clone(), host.epoch);
    let deliver: Deliver<Incoming> = Arc::new(move |incoming| {
        link.push(Job::Bus {
            epoch,
            id,
            event: BusEvent::Call(incoming),
        })
    });
    // Over what lingers of the last state, whose held calls go here now.
    s.objects.insert(
        key,
        Object {
            id,
            instance: host.instance.clone(),
            decl: decl.clone(),
            deliver: Some(deliver),
            until: None,
        },
    );
    drop(s);
    lock(&host.held).push(Held {
        kind,
        id,
        name: false,
    });
    bus(kind).send(Command::Serve);
    Ok(ObjectHandle {
        kind,
        id,
        path,
        iface,
        decl,
    })
}

/// What `export` returns.
pub(crate) struct ObjectHandle {
    kind: BusKind,
    id: u64,
    path: String,
    iface: String,
    decl: Arc<Decl>,
}

impl ObjectHandle {
    /// Whether it is still exported.
    fn live(&self) -> bool {
        let s = lock(services(self.kind));
        (s.objects.get(&(self.path.clone(), self.iface.clone())))
            .is_some_and(|o| o.id == self.id && o.deliver.is_some())
    }
}

impl UserData for ObjectHandle {
    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("path", |_, this| Ok(this.path.clone()));
        fields.add_field_method_get("iface", |_, this| Ok(this.iface.clone()));
    }

    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method(
            "signal",
            |_, this, (name, args, opts): (String, Option<Table>, Option<Table>)| {
                let sig = (this.decl.signals.get(&name))
                    .ok_or_else(|| runtime(format!("signal {name}: not declared")))?;
                if !this.live() {
                    return Err(runtime(format!("signal {name}: the object was removed")));
                }
                let body = dbus::body(Some(sig), args.as_ref())
                    .map_err(|e| runtime(format!("signal {name}: {e}")))?;
                let dest = match &opts {
                    Some(t) => t.get::<Option<String>>("dest")?,
                    None => None,
                };
                bus(this.kind).send(Command::Emit(Emission {
                    dest,
                    path: this.path.clone(),
                    iface: this.iface.clone(),
                    member: name,
                    body,
                }));
                Ok(())
            },
        );
        methods.add_method("changed", |lua, this, names: LuaValue| {
            let names: Vec<String> = match names {
                LuaValue::String(s) => vec![s.to_str()?.to_string()],
                LuaValue::Table(t) => t.sequence_values::<String>().collect::<mlua::Result<_>>()?,
                v => {
                    return Err(runtime(format!(
                        "changed: expected a name or a list of names, got {}",
                        v.type_name()
                    )));
                }
            };
            if !this.live() {
                return Err(runtime("changed: the object was removed"));
            }
            let callbacks: Table = lua.named_registry_value(BUS)?;
            let entry: Table = callbacks.get(this.id)?;
            let getters: Table = entry.get("get")?;
            let mut changed = Dict::new(&Signature::Str, &Signature::Variant);
            let mut invalidated = Array::new(&Signature::Str);
            for name in names {
                let p = (this.decl.properties.get(&name))
                    .ok_or_else(|| runtime(format!("changed: no property {name}")))?;
                let dbus_err = |e: zbus::zvariant::Error| runtime(e.to_string());
                match getters.get::<Option<Function>>(name.as_str())? {
                    Some(get) => {
                        let v: LuaValue = get.call(())?;
                        let v = dbus::to_dbus(&v, &p.sig)
                            .map_err(|e| runtime(format!("changed: {name}: {e}")))?;
                        (changed.append(Value::from(name), Value::Value(Box::new(v))))
                            .map_err(dbus_err)?;
                    }
                    None => invalidated.append(Value::from(name)).map_err(dbus_err)?,
                }
            }
            let body = StructureBuilder::new()
                .add_field(this.iface.clone())
                .append_field(Value::Dict(changed))
                .append_field(Value::Array(invalidated))
                .build()
                .map_err(runtime)?;
            bus(this.kind).send(Command::Emit(Emission {
                dest: None,
                path: this.path.clone(),
                iface: PROPERTIES.into(),
                member: "PropertiesChanged".into(),
                body: Some(body),
            }));
            Ok(())
        });
        methods.add_method("remove", |lua, this, ()| {
            let host = host(lua)?;
            let held = Held {
                kind: this.kind,
                id: this.id,
                name: false,
            };
            lock(&host.held).retain(|h| *h != held);
            let callbacks: Table = lua.named_registry_value(BUS)?;
            callbacks.set(this.id, LuaValue::Nil)?;
            let mut s = lock(services(this.kind));
            let key = (this.path.clone(), this.iface.clone());
            if s.objects.get(&key).is_some_and(|o| o.id == this.id) {
                s.objects.remove(&key);
            }
            Ok(())
        });
        methods.add_meta_method(mlua::MetaMethod::ToString, |_, this, ()| {
            Ok(format!("object {} {}", this.path, this.iface))
        });
    }
}

/// A method call's `call`.
struct CallHandle {
    answer: Arc<Mutex<Option<Responder>>>,
    output: String,
    sender: Option<String>,
    member: String,
}

/// What `call:later()` returns: the answer comes later.
struct Later;

impl UserData for Later {}

/// Answer through `slot`, if it wasn't answered; false if it was.
fn respond(slot: &Mutex<Option<Responder>>, answer: Answer) -> bool {
    match lock(slot).take() {
        Some(r) => {
            r.send(answer);
            true
        }
        None => false,
    }
}

/// The error `v` (what `error(…)` raised) as a D-Bus error.
fn fault(v: Option<&LuaValue>) -> Fault {
    match v {
        Some(LuaValue::Table(t)) => {
            let name = (t.get::<Option<String>>("name").ok().flatten())
                .filter(|n| ErrorName::try_from(n.as_str()).is_ok())
                .unwrap_or_else(|| FAILED.into());
            let message = (t.get::<Option<String>>("message").ok().flatten()).unwrap_or_default();
            Fault { name, message }
        }
        Some(LuaValue::String(s)) => Fault::failed(s.to_string_lossy()),
        Some(LuaValue::Error(e)) => Fault::failed(e.to_string()),
        Some(v) => Fault::failed(v.to_string().unwrap_or_else(|_| v.type_name().into())),
        None => Fault::failed("error"),
    }
}

/// The values a reply of `output` gives, as its body.
fn reply_body(output: &str, values: &[LuaValue]) -> Result<Option<Structure<'static>>, String> {
    match output.is_empty() {
        true => Ok(None),
        false => dbus::body_of(output, values),
    }
}

impl UserData for CallHandle {
    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("sender", |_, this| Ok(this.sender.clone()));
        fields.add_field_method_get("member", |_, this| Ok(this.member.clone()));
    }

    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("later", |_, _, ()| Ok(Later));
        methods.add_method("reply", |_, this, values: MultiValue| {
            let values: Vec<LuaValue> = values.into_vec();
            let body = reply_body(&this.output, &values)
                .map_err(|e| runtime(format!("reply {}: {e}", this.member)))?;
            match respond(&this.answer, Ok(body)) {
                true => Ok(()),
                false => Err(runtime(format!("reply {}: answered already", this.member))),
            }
        });
        methods.add_method("fail", |_, this, v: LuaValue| {
            match respond(&this.answer, Err(fault(Some(&v)))) {
                true => Ok(()),
                false => Err(runtime(format!("fail {}: answered already", this.member))),
            }
        });
    }
}

/// Call `f` with `args` in a `pcall`: what it returned, or the error it
/// raised as a D-Bus error. (An exceeded budget still escapes.)
fn protected(
    lua: &Lua,
    f: Function,
    args: impl IntoLuaMulti,
) -> mlua::Result<Result<Vec<LuaValue>, Fault>> {
    let pcall: Function = lua.named_registry_value(PCALL)?;
    let mut all = args.into_lua_multi(lua)?;
    all.push_front(LuaValue::Function(f));
    let packed: Table = pcall.call(all)?;
    let ok: bool = packed.get(1)?;
    let n: usize = packed.get("n")?;
    let values = (2..=n)
        .map(|i| packed.get::<LuaValue>(i))
        .collect::<mlua::Result<Vec<_>>>()?;
    Ok(match ok {
        true => Ok(values),
        false => Err(fault(values.first())),
    })
}

/// The getter of `name` in `entry`, as a value of its type.
fn read(
    lua: &Lua,
    entry: &Table,
    decl: &Decl,
    name: &str,
) -> mlua::Result<Result<Value<'static>, Fault>> {
    let p = &decl.properties[name];
    let get: Function = entry.get::<Table>("get")?.get(name)?;
    Ok(match protected(lua, get, ())? {
        Ok(values) => {
            let v = values.into_iter().next().unwrap_or(LuaValue::Nil);
            match dbus::to_dbus(&v, &p.sig) {
                Ok(v) => Ok(v),
                Err(e) => {
                    warn!("plugin {}: property {name}: {e}", host(lua)?.plugin);
                    Err(Fault::failed(format!("{name}: {e}")))
                }
            }
        }
        Err(f) => Err(f),
    })
}

/// A call for an object, on its plugin's thread (`entry` is what
/// `export` kept).
pub(crate) fn call(lua: &Lua, entry: &Table, incoming: Incoming) -> mlua::Result<()> {
    let Incoming {
        request,
        sender,
        decl,
        answer,
    } = incoming;
    let slot = Arc::new(Mutex::new(Some(answer)));
    match request {
        Request::Method {
            member,
            args,
            images,
        } => {
            let Some(m) = decl.methods.get(&member) else {
                respond(&slot, Err(Fault::new(UNKNOWN_METHOD, member)));
                return Ok(());
            };
            let f: Function = entry.get::<Table>("methods")?.get(member.as_str())?;
            let handle = lua.create_userdata(CallHandle {
                answer: slot.clone(),
                output: m.output.clone(),
                sender,
                member: member.clone(),
            })?;
            let values = match protected(
                lua,
                f,
                (dbus::method_args_list(lua, &args, &images)?, handle),
            )? {
                Ok(values) => values,
                Err(fault) => {
                    respond(&slot, Err(fault));
                    return Ok(());
                }
            };
            let later = matches!(values.first(), Some(LuaValue::UserData(u)) if u.is::<Later>());
            if later || lock(&slot).is_none() {
                return Ok(());
            }
            match reply_body(&m.output, &values) {
                Ok(body) => {
                    respond(&slot, Ok(body));
                }
                Err(e) => {
                    respond(&slot, Err(Fault::failed(format!("{member}: {e}"))));
                    return Err(runtime(format!("{member}: the reply: {e}")));
                }
            }
        }
        Request::Get(name) => {
            let answer =
                read(lua, entry, &decl, &name)?.and_then(|v| one(Value::Value(Box::new(v))));
            respond(&slot, answer);
        }
        Request::GetAll => {
            let mut names: Vec<&String> = (decl.properties.iter())
                .filter(|(_, p)| p.get)
                .map(|(n, _)| n)
                .collect();
            names.sort();
            let mut all = Dict::new(&Signature::Str, &Signature::Variant);
            for name in names {
                match read(lua, entry, &decl, name)? {
                    Ok(v) => {
                        if let Err(e) =
                            all.append(Value::from(name.clone()), Value::Value(Box::new(v)))
                        {
                            respond(&slot, Err(Fault::failed(e.to_string())));
                            return Ok(());
                        }
                    }
                    Err(f) => {
                        respond(&slot, Err(f));
                        return Ok(());
                    }
                }
            }
            respond(&slot, one(Value::Dict(all)));
        }
        Request::Set(name, value) => {
            let set: Function = entry.get::<Table>("set")?.get(name.as_str())?;
            let v = dbus::to_lua(lua, &value)?;
            let answer = protected(lua, set, v)?.map(|_| None);
            respond(&slot, answer);
        }
    }
    Ok(())
}

/// News of a name, on its plugin's thread.
pub(crate) fn owner(entry: &Table, event: NameEvent) -> mlua::Result<()> {
    match event {
        NameEvent::Acquired => match entry.get::<Option<Function>>("on_acquired")? {
            Some(f) => f.call(()),
            None => Ok(()),
        },
        NameEvent::Lost(why) => match entry.get::<Option<Function>>("on_lost")? {
            Some(f) => f.call(why),
            None => Ok(()),
        },
    }
}

/// Make the `pcall` helper the calls use.
pub(crate) fn install(lua: &Lua) -> mlua::Result<()> {
    let f: Function = lua
        .load("local pcall, pack = pcall, table.pack\nreturn function(f, ...) return pack(pcall(f, ...)) end")
        .set_name("=pcall")
        .eval()?;
    lua.set_named_registry_value(PCALL, f)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signatures_are_written_out_the_same() {
        assert_eq!(normal("susssasa{sv}i"), "susssasa{sv}i");
        assert_eq!(normal(" (si) "), "(si)");
        assert_eq!(normal(""), "");
        assert!(types("a{").is_err());
        assert_eq!(types("ssv").unwrap().len(), 3);
    }

    #[test]
    fn errors_from_lua() {
        let lua = Lua::new();
        let v = |code: &str| lua.load(code).eval::<LuaValue>().unwrap();
        let f = fault(Some(&v(
            "{ name = 'org.example.Error.Nope', message = 'no' }",
        )));
        assert_eq!(
            (f.name.as_str(), f.message.as_str()),
            ("org.example.Error.Nope", "no")
        );
        let f = fault(Some(&v("{ name = 'not a name', message = 'x' }")));
        assert_eq!(f.name, FAILED);
        let f = fault(Some(&v("'broken'")));
        assert_eq!((f.name.as_str(), f.message.as_str()), (FAILED, "broken"));
    }
}
