-- Urgency: a window that asks for attention (an urgency hint, or an
-- activation the compositor turned down) lights its app's item on the
-- dock, until the compositor says it no longer does (it was focused).
--
--   [plugin.urgency]
--   adapter = "umbriel"   # Reads the compositor's IPC (umbriel, niri, or yours)
--   command = "..."       # The stream to run; default: the adapter's
--   color = "accent"      # A theme color or a CSS color
--   pulses = 3            # Then steady until it is focused; 0: for ever
--   reveal = false        # Also bring a hidden dock back while it waits
--   ignore = ["foot"]     # App IDs never lit
--
-- wlr-foreign-toplevel has no urgent state, so it comes from the
-- compositor's IPC, and nothing here knows any compositor. Either:
--
-- - `command` is a stream printing these lines (a script in front of
--   the IPC, as for `mru-event-stream`):
--     urgent <id> [<app-id>]   the window asks for attention
--     clear <id>               it doesn't (or it closed)
--     focus [<id>]             it has the focus (none: nothing has)
--     reset                    forget every window
-- - or `adapter` is a module returning the stream and what to make of
--   its lines. It is found along the plugin search path as `require`
--   finds modules: `urgency.<name>` (the ones that come with wl-shell,
--   `umbriel` and `niri`, are in this folder), then `<name>` (yours:
--   `mycompositor.lua` in `~/.config/wl-shell/plugins/` is
--   `adapter = "mycompositor"`):
--     return {
--       command = { "umbriel", "subscribe", "windows" },
--       line = function(line, s)   -- each line of its output
--         s:window(id, { app = "foot", urgent = true, focused = false })
--         s:closed(id)             -- forget it
--         s:focus(id)              -- it has the focus now (nil: nothing has)
--         s:all({ { id =, app =, urgent =, focused = }, ... })  -- every window now
--       end,
--     }
--   `s:window` keeps what was known of the fields it leaves out. Saving
--   the file restarts the stream with it.
--
-- The lines also come as messages, from a compositor's hooks or another
-- plugin (a stream's next snapshot overrides them):
--
--   echo "urgent 0x5f2a foot" | wl-dock emit --topic urgency
--
-- A focused window never lights, even if the compositor still calls it
-- urgent. The stream restarts if it exits (1 s, doubling to 30 s), and
-- its lights go meanwhile.

local P = {}

local MAX = 16 -- attentions a plugin may set
local FIRST, LAST, STABLE = 1, 30, 60 -- restart backoff, s

local color, pulses, reveal = "accent", 3, false
local ignored = {}

local adapter_path -- the `adapter` option's file
local command_opt -- the `command` option
local adapter -- { command =, line = }
local gen = 0 -- the stream's generation: an older one's exit is no news
local proc -- the running stream
local restart -- its pending restart
local started -- when it started (shell.now())
local backoff = 0 -- the last wait before a restart, s
local warned = {} -- warnings already printed

local windows = {} -- id -> { app =, urgent =, focused = }
local was = {} -- id -> true: the windows lit at the last sync
local shown = {} -- app ("" for unknown) -> true: the attentions set
local count = 0 -- of `shown`

local function warn(key, text)
	if not warned[key] then
		warned[key] = true
		print(text)
	end
end

local function str(v)
	if type(v) == "string" and v ~= "" then
		return v
	end
	if math.type(v) == "integer" then
		return tostring(v)
	end
end

-- -- the lights ---------------------------------------------------------------

local function key(app)
	return app == "" and "urgent" or "urgent:" .. app
end

local function clear(app)
	shell.attention.clear(key(app))
	shown[app] = nil
	count = count - 1
end

local function light(app)
	if not shown[app] then
		if count >= MAX then
			return warn("max", "more than " .. MAX .. " apps want attention; not lighting the rest")
		end
		count = count + 1
	end
	shown[app] = true
	-- Without an app, the plugin's own items: none, so the whole dock.
	shell.attention({
		key = key(app),
		app = app ~= "" and app or nil,
		color = color,
		pulses = pulses,
		reveal = reveal,
	})
end

-- Light each app with an urgent window that isn't focused, again (pulsing
-- anew) when one more of its windows asks; clear the others.
local function sync()
	local now, apps = {}, {} -- apps: app -> whether one of its windows is new
	for id, w in pairs(windows) do
		local app = w.app or ""
		if w.urgent and not w.focused and not ignored[app] then
			now[id] = true
			apps[app] = apps[app] or not was[id]
		end
	end
	for app in pairs(shown) do
		if apps[app] == nil then
			clear(app)
		end
	end
	for app, fresh in pairs(apps) do
		if fresh or not shown[app] then
			light(app)
		end
	end
	was = now
end

-- -- what the stream tells ----------------------------------------------------

local S = {}

function S:window(id, t)
	id = str(id)
	if not id then
		return
	end
	local w = windows[id] or { urgent = false, focused = false }
	windows[id] = w
	if t.app ~= nil then
		local app = str(t.app)
		w.app = app and #app <= 120 and app or nil -- its key "urgent:<app>" fits in 128 bytes
	end
	if t.urgent ~= nil then
		w.urgent = t.urgent == true
	end
	if t.focused ~= nil then
		w.focused = t.focused == true
	end
end

function S:closed(id)
	id = str(id)
	if id then
		windows[id] = nil
	end
end

function S:focus(id)
	id = str(id)
	for wid, w in pairs(windows) do
		w.focused = wid == id
	end
	if id and not windows[id] then
		self:window(id, { focused = true })
	end
end

function S:all(list)
	windows = {}
	for _, t in ipairs(list) do
		self:window(t.id, t)
	end
end

-- The lines `command` prints without an adapter, and messages.
local function lines(line, s)
	local verb, id, app = line:match("^%s*(%S+)%s*(%S*)%s*(%S*)")
	id = id ~= "" and id or nil
	if verb == "urgent" and id then
		s:window(id, { urgent = true, app = app ~= "" and app or nil })
	elseif verb == "clear" and id then
		s:closed(id)
	elseif verb == "focus" then
		s:focus(id)
	elseif verb == "reset" then
		s:all({})
	end
end

-- -- the stream ---------------------------------------------------------------

local start

-- Forget the stream's windows, and so its lights.
local function forget()
	windows = {}
	sync()
end

local function stopped(why)
	proc = nil
	forget()
	local ran = started and shell.now() - started or 0
	backoff = (backoff == 0 or ran >= STABLE) and FIRST or math.min(backoff * 2, LAST)
	print(why .. "; restarting in " .. backoff .. " s")
	restart = shell.timer(backoff * 1000, start)
end

start = function()
	restart = nil
	gen = gen + 1
	local mine = gen
	started = shell.now()
	local command = command_opt or adapter.command
	local ok, handle = pcall(shell.spawn, command, {
		on_line = function(line)
			local fine, err = pcall(adapter.line, line, S)
			if not fine then
				warn("line:" .. tostring(err), "adapter: " .. tostring(err))
			end
			sync()
		end,
		on_exit = function(code)
			if mine == gen then
				stopped("the stream exited" .. (code and " (" .. code .. ")" or ""))
			end
		end,
	})
	if ok then
		proc = handle
	else
		started = nil
		stopped(tostring(handle))
	end
end

-- Stop the stream, if it runs, and run it again from scratch.
local function rerun()
	gen = gen + 1
	if proc then
		proc:kill()
		proc = nil
	end
	if restart then
		restart:cancel()
		restart = nil
	end
	forget()
	backoff = 0
	start()
end

-- The file of the adapter `name`: the module `urgency.<name>` along the
-- search path, else `<name>`; or nil and why not.
local function find_adapter(name)
	if name:find("[/~]") or name:find("%.lua$") then
		return nil,
			"adapter = " .. string.format("%q", name)
				.. ": adapters are module names now: put the file on the plugin search path"
				.. " (~/.config/wl-shell/plugins/) and name it without `.lua`"
	end
	local path = not name:find(".", 1, true) and shell.searchpath("urgency." .. name)
	if path then
		return path
	end
	local why
	path, why = shell.searchpath(name)
	if not path then
		return nil, "adapter: " .. tostring(why)
	end
	return path
end

-- The adapter in `path`, or nil and why not.
local function load_adapter(path)
	local text, err = shell.read(path)
	if not text then
		return nil, "adapter: " .. tostring(err)
	end
	local chunk, e = load(text, "@" .. path, "t")
	if not chunk then
		return nil, "adapter: " .. tostring(e)
	end
	local ok, m = pcall(chunk)
	if not ok then
		return nil, "adapter: " .. tostring(m)
	end
	if type(m) ~= "table" or type(m.line) ~= "function" then
		return nil, "adapter " .. path .. ": must return { command =, line = function(line, s) }"
	end
	if command_opt == nil and type(m.command) ~= "string" and type(m.command) ~= "table" then
		return nil, "adapter " .. path .. ": no command"
	end
	return m
end

-- Load the adapter again after it was saved; keep the old one if the new
-- one is broken.
local function reload()
	local m, err = load_adapter(adapter_path)
	if not m then
		return print(err)
	end
	adapter = m
	rerun()
end

function P.setup(opts)
	if type(opts.color) == "string" then
		color = opts.color
	end
	if math.type(opts.pulses) == "integer" and opts.pulses >= 0 then
		pulses = opts.pulses
	end
	reveal = opts.reveal == true
	if type(opts.ignore) == "table" then
		for _, app in ipairs(opts.ignore) do
			if type(app) == "string" then
				ignored[app] = true
			end
		end
	end
	if type(opts.command) == "string" or type(opts.command) == "table" then
		command_opt = opts.command
	end
	if type(opts.adapter) == "string" then
		local err
		adapter_path, err = find_adapter(opts.adapter)
		if not adapter_path then
			return print(err)
		end
		adapter, err = load_adapter(adapter_path)
		shell.watch(adapter_path, reload)
		if not adapter then
			return print(err)
		end
	elseif command_opt then
		adapter = { line = lines }
	else
		return -- messages only
	end
	start()
end

P.topics = { "urgency" }

function P.on_message(msg, reply)
	if type(msg.payload) == "string" then
		for line in msg.payload:gmatch("[^\n]+") do
			lines(line, S)
		end
		sync()
	end
	if reply then
		reply.cancel()
	end
end

return P
