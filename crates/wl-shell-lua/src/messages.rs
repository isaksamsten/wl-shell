//! Messages: topics a plugin takes, from the host's socket and from other
//! plugins. The runtime carries them and knows nothing of what is in
//! them; which plugins take a topic is the host's business (it routes by
//! [`Capabilities::topics`](crate::Capabilities::topics)).
//!
//! A plugin declares `topics = { … }` and gets each message on one of
//! them in `on_message(msg, reply)`:
//!
//! - `msg.topic`; `msg.payload`, a value (what came as JSON arrives
//!   decoded, anything else as a string, nothing as nil); `msg.meta`, a
//!   table of strings the sender set (a socket client's `--set`); and
//!   `msg.from`, `'socket'` or the sending plugin's name.
//! - `reply` is nil for an `emit`. For an `ask` it answers once:
//!   `reply(out, { exit = n, stderr = s })` (`out` a string, a table, or
//!   nil), or `reply.cancel()` for "no answer". Calling it again is an
//!   error. `reply.id` is the ask's id, which `on_cancel(id)` gets when
//!   the asker went away first. It may be kept and answered later (from
//!   a timer, a popup's button); an ask still open when the state goes
//!   (it fails, reloads or stops) is answered "no answer".
//!
//! | Function                  | Does                                                                  |
//! | ------------------------- | --------------------------------------------------------------------- |
//! | `emit(topic, payload)`    | Sends a message to every other plugin that takes `topic`.             |
//! | `ask(topic, payload, fn)` | Asks the first other plugin that takes `topic`; `fn(out, nil)` gets its reply, `fn(nil, why)` that there is none. |
//!
//! A message sent while handling another counts one hop more; past
//! [`MAX_HOPS`] sending fails, so plugins can't bounce one forever.

use std::sync::atomic::{AtomicU64, Ordering};

use mlua::serde::DeserializeOptions;
use mlua::{
    Function, Lua, LuaSerdeExt, MetaMethod, Table, UserData, UserDataFields, UserDataMethods, Value,
};

use crate::channel::{MAX_HOPS, Message, MessageReply, topic_ok};
use crate::host::to_lua;
use crate::runtime::Event;
use crate::state::host;

/// Named registry table: the callbacks of the plugin's own asks (and of
/// its screenshots, which the host answers the same way), by id.
pub(crate) const ASKS: &str = "wl_shell_asks";

/// A new id for an ask's callback in [`ASKS`]: unique in the process, so
/// a reply meant for an older state of the plugin finds nothing in a
/// newer one.
pub(crate) fn next_ask() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The longest text for a client's stderr.
const MAX_STDERR: usize = 64 << 10;

/// Add `emit` and `ask` to `ns`.
pub(crate) fn install(lua: &Lua, ns: &Table) -> mlua::Result<()> {
    ns.set(
        "emit",
        lua.create_function(|lua, (topic, payload): (String, Value)| {
            send(lua, "emit", topic, payload, None)
        })?,
    )?;
    ns.set(
        "ask",
        lua.create_function(|lua, (topic, payload, f): (String, Value, Function)| {
            let id = next_ask();
            let asks: Table = lua.named_registry_value(ASKS)?;
            asks.set(id, f)?;
            let sent = send(lua, "ask", topic, payload, Some(id));
            if sent.is_err() {
                asks.set(id, Value::Nil)?;
            }
            sent
        })?,
    )?;
    Ok(())
}

/// `v` as JSON, as `json.encode` sees it (functions and such are left
/// out).
pub(crate) fn to_json(lua: &Lua, v: Value) -> mlua::Result<serde_json::Value> {
    lua.from_value_with(v, DeserializeOptions::new().deny_unsupported_types(false))
}

fn send(
    lua: &Lua,
    what: &str,
    topic: String,
    payload: Value,
    ask: Option<u64>,
) -> mlua::Result<()> {
    if !topic_ok(&topic) {
        return Err(mlua::Error::runtime(format!(
            "{what}: bad topic {topic:?} (letters, digits, ., - and _)"
        )));
    }
    let host = host(lua)?;
    let hops = host.hops.load(Ordering::Relaxed);
    if hops > MAX_HOPS {
        return Err(mlua::Error::runtime(format!(
            "{what} {topic}: more than {MAX_HOPS} messages led to this one"
        )));
    }
    let payload = (to_json(lua, payload))
        .map_err(|e| mlua::Error::runtime(format!("{what} {topic}: payload: {e}")))?;
    let message = Message {
        ask: ask.is_some(),
        hops,
        ..Message::new(topic, payload, host.plugin.clone())
    };
    host.link.emit(Event::Message {
        instance: host.instance.clone(),
        message,
        ask,
    });
    Ok(())
}

/// `msg`, as `on_message` gets it.
pub(crate) fn table(lua: &Lua, msg: &Message) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    t.set("topic", msg.topic.as_str())?;
    t.set("payload", to_lua(lua, &msg.payload)?)?;
    let meta = lua.create_table()?;
    for (k, v) in &msg.meta {
        meta.set(k.as_str(), v.as_str())?;
    }
    t.set("meta", meta)?;
    t.set("from", msg.from.as_str())?;
    Ok(t)
}

/// The `reply` of the ask `id`.
pub(crate) fn reply(lua: &Lua, id: u64) -> mlua::Result<Value> {
    lua.create_userdata(ReplyHandle(id)).map(Value::UserData)
}

/// An ask's `reply`.
struct ReplyHandle(u64);

/// Answer the ask `id`; an error if it was.
fn answer(lua: &Lua, id: u64, reply: Option<MessageReply>) -> mlua::Result<()> {
    match host(lua)?.answer(id, reply) {
        true => Ok(()),
        false => Err(mlua::Error::runtime("reply: answered already")),
    }
}

impl UserData for ReplyHandle {
    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("id", |_, this| Ok(this.0));
        // `reply.cancel()`, without a self.
        fields.add_field_method_get("cancel", |lua, this| {
            let id = this.0;
            lua.create_function(move |lua, _: mlua::MultiValue| answer(lua, id, None))
        });
    }

    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_meta_method(
            MetaMethod::Call,
            |lua, this, (out, opts): (Value, Option<Table>)| {
                let mut reply = MessageReply {
                    out: (to_json(lua, out))
                        .map_err(|e| mlua::Error::runtime(format!("reply: {e}")))?,
                    ..MessageReply::default()
                };
                if let Some(opts) = opts {
                    reply.exit = match opts.get::<Value>("exit")? {
                        Value::Nil => 0,
                        Value::Integer(n @ 0..=255) => n as u8,
                        Value::Integer(n) => {
                            return Err(mlua::Error::runtime(format!(
                                "reply: exit: expected 0 to 255, got {n}"
                            )));
                        }
                        v => {
                            return Err(mlua::Error::runtime(format!(
                                "reply: exit: expected an integer, got {}",
                                v.type_name()
                            )));
                        }
                    };
                    reply.stderr = match opts.get::<Value>("stderr")? {
                        Value::Nil => None,
                        Value::String(s) => {
                            Some(s.to_string_lossy().chars().take(MAX_STDERR).collect())
                        }
                        v => {
                            return Err(mlua::Error::runtime(format!(
                                "reply: stderr: expected a string, got {}",
                                v.type_name()
                            )));
                        }
                    };
                }
                answer(lua, this.0, Some(reply))
            },
        );
        methods.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            Ok(format!("reply {}", this.0))
        });
    }
}
