-- Notifications: a notification server (org.freedesktop.Notifications,
-- in place of mako, dunst or swaync) whose notifications rise out of the
-- dock as banners and are kept in a history that opens out of the dock.
--
--   [plugin.notifications]        # The server; required
--
--   [widget.notifications]        # The card stack (`wl-dock pin @notifications`)
--   name = "Notifications"
--
-- The tile is a tray with a card for each app with unread notifications
-- (its icon on the top one, a count on those with more than one, red for
-- critical ones); a new one drops onto the pile, and the pile fans out
-- under the pointer. Under do not disturb a frosted sheet covers it.
--
-- A left click on the tile opens or closes the history, a middle click
-- turns do not disturb on or off. So do these, for key bindings:
--
--   wl-dock emit --topic notifications.toggle
--   wl-dock emit --topic notifications.dnd
--
-- `notifications.dnd` also takes `on`, `off`, or `status` (no change);
-- each change is emitted as `notifications.dnd.changed` (`on`/`off`).
--
-- It implements the Desktop Notifications spec 1.2: markup and links in
-- the body (a link opens with xdg-open), images (`image-data`,
-- `image-path`, the app icon, `desktop-entry`'s icon), actions (the
-- `default` one is a click on the notification), action icons,
-- `urgency` (critical ones never time out, show under do not disturb and
-- have a red edge), `transient` (no history), `resident` (stays after an
-- action), `x-canonical-private-synchronous` and `replaces_id` (updated in
-- place), `value` (a progress bar), and sounds (`sound-file`,
-- `sound-name`, with canberra-gtk-play if it is installed).
--
-- Other plugins post with `shell.emit('notifications.post', {...})` or
-- `shell.ask` (its reply is the ID); see PLUGINS.md.
--
-- Options:
--   timeout    ms a banner shows when the sender asks for the default
--              (default 5000)
--   history    Notifications kept (default 100; 0 keeps none)
--   persist    Keep the history across restarts, in
--              $XDG_STATE_HOME/wl-dock/notifications.json (default false)
--   color      Attention color (default "accent")
--   critical   Critical notifications' color (default "#e01b24")
--   sounds     Play the sounds notifications ask for (default true)
--   attention  Light the dock while something is unread (default true),
--              until the history opens: the senders' apps (their desktop
--              entries), else the tile; a new one's card drops onto the
--              stack either way
--   rules      Per app name or desktop entry, any of banner, sound and
--              history set to false:
--              rules = { Spotify = { banner = false, sound = false } }

local ui, theme = shell.ui, shell.theme

local NAME = "org.freedesktop.Notifications"
local PATH = "/org/freedesktop/Notifications"
local CAPS = {
	"actions",
	"action-icons",
	"body",
	"body-hyperlinks",
	"body-images",
	"body-markup",
	"icon-static",
	"persistence",
	"sound",
}
-- NotificationClosed's reasons.
local EXPIRED, DISMISSED, CLOSED, OTHER = 1, 2, 3, 4
local LOW, NORMAL, CRITICAL = 0, 1, 2
-- The history's key, and the most a group shows folded.
local HISTORY, FOLDED = "history", 3
-- The longest summary and body kept.
local MAX_SUMMARY, MAX_BODY = 400, 4000

local P = {
	services = { NAME },
	topics = { "notifications.post", "notifications.close", "notifications.toggle", "notifications.dnd" },
}

local opts = {
	timeout = 5000,
	history = 100,
	persist = false,
	color = "accent",
	critical = "#e01b24",
	sounds = true,
	attention = true,
}
local rules = {} -- by lowercased app name or desktop entry

local bus = shell.dbus.session()
local obj -- the exported object
local name -- the owned name's handle
local owner -- "acquired", "exists", "taken", "error"; nil while asking
local other -- the program that has the name instead, if known

local list = {} -- the notifications, oldest first
local by_id = {}
local next_id = 1
local dnd = false
local open = false -- the history shows
local closed_at = 0 -- when it was last closed by a click outside
local expanded = {} -- groups shown whole, by key
local canberra = true -- canberra-gtk-play may be there
local saving -- the timer that saves the history
-- Set when a notification arrives (`attend(true)`), cleared once the
-- next tile is drawn: only then does the top card drop in.
local fresh = false
local state_file

-- -- helpers -----------------------------------------------------------------

-- `v` if it is a whole number.
local function int(v)
	return type(v) == "number" and math.tointeger(v) or nil
end

local function str(v, max)
	if type(v) == "number" then
		v = tostring(v)
	end
	if type(v) ~= "string" then
		return nil
	end
	if max and #v > max then
		-- Not inside a UTF-8 sequence.
		local cut = max
		while cut > 0 and (v:byte(cut + 1) or 0) & 0xC0 == 0x80 do
			cut = cut - 1
		end
		v = v:sub(1, cut) .. "…"
	end
	return v
end

local function nonempty(v, max)
	v = str(v, max)
	if v and v:match("%S") then
		return v
	end
end

local function bool(v)
	return v == true or v == 1
end

local function escape(s)
	return (s:gsub("&", "&amp;"):gsub("<", "&lt;"):gsub(">", "&gt;"))
end

local function rule_of(n)
	return rules[(n.app or ""):lower()] or rules[(n.desktop or ""):lower()] or {}
end

-- Groups in the history: by desktop entry, else app name.
local function group_key(n)
	return (n.desktop or n.app or ""):lower()
end

-- How many are unread, whether any is critical, and the desktop entries
-- of their senders, newest first (at most 16, as `shell.attention` takes).
local function unread()
	local count, critical, apps, seen = 0, false, {}, {}
	for i = #list, 1, -1 do
		local n = list[i]
		if n.unread then
			count = count + 1
			critical = critical or n.urgency == CRITICAL
			if n.desktop and not seen[n.desktop] and #apps < 16 then
				seen[n.desktop] = true
				apps[#apps + 1] = n.desktop
			end
		end
	end
	return count, critical, apps
end

-- -- saving --------------------------------------------------------------------

local function write()
	saving = nil
	if not state_file then
		return
	end
	local kept = {}
	for _, n in ipairs(list) do
		if n.kept then
			kept[#kept + 1] = {
				id = n.id,
				app = n.app,
				desktop = n.desktop,
				icon = n.icon,
				image = n.image,
				summary = n.summary,
				body = n.body,
				urgency = n.urgency,
				category = n.category,
				at = n.at,
				unread = n.unread or nil,
			}
		end
	end
	local ok, err = shell.write(state_file, shell.json.encode({ version = 1, dnd = dnd, notifications = kept }))
	if not ok then
		print("not saved: " .. tostring(err))
	end
end

local function save()
	if state_file and not saving then
		saving = shell.timer(1000, write)
	end
end

local function load()
	local text = shell.read(state_file)
	if not text then
		return
	end
	local ok, data = pcall(shell.json.decode, text)
	if not ok or type(data) ~= "table" or type(data.notifications) ~= "table" then
		print(state_file .. ": not a saved history")
		return
	end
	dnd = data.dnd == true
	for _, s in ipairs(data.notifications) do
		local id = type(s) == "table" and int(s.id)
		if id and id > 0 and not by_id[id] then
			local n = {
				id = id,
				app = str(s.app, 200) or "",
				desktop = nonempty(s.desktop, 200),
				icon = nonempty(s.icon, 1000),
				image = nonempty(s.image, 1000),
				summary = str(s.summary, MAX_SUMMARY) or "",
				body = str(s.body, MAX_BODY) or "",
				urgency = int(s.urgency) or NORMAL,
				category = nonempty(s.category, 200),
				at = int(s.at) or os.time(),
				actions = {},
				kept = true,
				unread = s.unread == true,
			}
			list[#list + 1] = n
			by_id[id] = n
			next_id = math.max(next_id, id + 1)
		end
	end
	table.sort(list, function(a, b)
		return a.at < b.at
	end)
end

-- -- attention -----------------------------------------------------------------

-- Light the dock for what is unread (`new`: one just came, and its card
-- drops onto the stack), or stop: on the senders' apps, or the tile when
-- none says which it is.
local function attend(new)
	local count, critical, apps = unread()
	if new then
		-- The drop is the stack's own.
		fresh = true
	end
	if count == 0 or not opts.attention then
		shell.attention.clear("unread")
	elseif new then
		shell.attention({
			key = "unread",
			color = critical and opts.critical or opts.color,
			app = #apps > 0 and apps or nil,
			pulses = 1,
		})
	end
end

-- -- closing -----------------------------------------------------------------

local function signal(member, args)
	if obj then
		obj:signal(member, args)
	end
end

local function banner_key(n)
	return "n" .. n.id
end

-- Close `n` for `reason`: it leaves the screen and the history, and its
-- sender hears it.
local function close(n, reason)
	if by_id[n.id] ~= n then
		return
	end
	by_id[n.id] = nil
	for i, m in ipairs(list) do
		if m == n then
			table.remove(list, i)
			break
		end
	end
	if n.banner then
		n.banner = false
		shell.banner.close(banner_key(n))
	end
	if n.sender then
		signal("NotificationClosed", { n.id, reason })
	end
	if n.kept then
		save()
	end
	attend(false)
	shell.redraw()
end

-- Keep at most `opts.history` in the history; those past it close.
local function trim()
	local kept = 0
	for _, n in ipairs(list) do
		if n.kept then
			kept = kept + 1
		end
	end
	local i = 1
	while kept > opts.history and i <= #list do
		local n = list[i]
		if n.kept and not n.banner then
			close(n, OTHER)
			kept = kept - 1
		else
			i = i + 1
		end
	end
end

-- -- posting -----------------------------------------------------------------

local function play(n)
	if not (opts.sounds and canberra) or n.silent then
		return
	end
	local argv
	if n.sound_file then
		argv = { "canberra-gtk-play", "-f", (n.sound_file:gsub("^file://", "")) }
	elseif n.sound_name then
		argv = { "canberra-gtk-play", "-i", n.sound_name }
	else
		return
	end
	if not shell.run(argv) then
		canberra = false
	end
end

-- The notification that `n` replaces, if any: by ID, or by the
-- synchronous tag of the same app.
local function replaced(n)
	if n.replaces and by_id[n.replaces] then
		return by_id[n.replaces]
	end
	if n.sync then
		for _, m in ipairs(list) do
			if m.sync == n.sync and m.app == n.app then
				return m
			end
		end
	end
end

-- Show and keep `n` (a table of its fields); its ID.
local function post(n)
	local old = replaced(n)
	if old then
		n.id = old.id
		for i, m in ipairs(list) do
			if m == old then
				table.remove(list, i)
				break
			end
		end
	else
		n.id = next_id
		next_id = next_id + 1
	end
	n.at = os.time()
	local rule = rule_of(n)
	local loud = (not dnd or n.urgency == CRITICAL) and not n.quiet
	n.kept = not n.transient and opts.history > 0 and rule.history ~= false
	n.unread = n.kept and not open and not n.quiet
	list[#list + 1] = n
	by_id[n.id] = n
	if loud and rule.banner ~= false then
		n.banner = true
		shell.banner.show({
			key = banner_key(n),
			timeout = n.urgency == CRITICAL and 0 or math.min(n.expire, 86400000),
			priority = n.urgency == CRITICAL and "critical" or n.urgency == LOW and "low" or "normal",
		})
	elseif old and old.banner then
		shell.banner.close(banner_key(n))
	end
	if loud and rule.sound ~= false then
		play(n)
	end
	if n.unread and loud then
		attend(true)
	end
	trim()
	if n.kept or (old and old.kept) then
		save()
	end
	-- Neither shown nor kept: gone at once (once the sender knows its ID).
	if not n.kept and not n.banner then
		shell.timer(0, function()
			close(n, EXPIRED)
		end)
	end
	shell.redraw()
	return n.id
end

-- An image hint: a decoded image (a handle), or nothing.
local function pixels(v)
	if type(v) == "userdata" then
		return v
	end
end

-- From a Notify call's arguments.
local function from_dbus(a, sender)
	local hints = type(a[7]) == "table" and a[7] or {}
	local actions, raw = {}, type(a[6]) == "table" and a[6] or {}
	for i = 1, #raw - 1, 2 do
		local key, label = str(raw[i], 200), str(raw[i + 1], 200)
		if key and label then
			actions[#actions + 1] = { key = key, label = label }
		end
	end
	local expire = int(a[8]) or -1
	local value = int(hints.value)
	return {
		sender = sender or "",
		app = str(a[1], 200) or "",
		replaces = int(a[2]) ~= 0 and int(a[2]) or nil,
		icon = nonempty(a[3], 1000),
		summary = str(a[4], MAX_SUMMARY) or "",
		body = str(a[5], MAX_BODY) or "",
		actions = actions,
		action_icons = bool(hints["action-icons"]),
		urgency = int(hints.urgency) or NORMAL,
		category = nonempty(hints.category, 200),
		desktop = nonempty(hints["desktop-entry"], 200),
		pixels = pixels(hints["image-data"]) or pixels(hints["image_data"]),
		image = nonempty(hints["image-path"], 1000) or nonempty(hints["image_path"], 1000),
		icon_pixels = pixels(hints["icon_data"]),
		transient = bool(hints.transient),
		resident = bool(hints.resident),
		sync = nonempty(hints["x-canonical-private-synchronous"], 200),
		value = value and math.max(0, math.min(100, value)) or nil,
		sound_file = nonempty(hints["sound-file"], 1000),
		sound_name = nonempty(hints["sound-name"], 200),
		silent = bool(hints["suppress-sound"]),
		expire = expire < 0 and opts.timeout or expire,
	}
end

local URGENCIES = { low = LOW, normal = NORMAL, critical = CRITICAL }

-- From a `notifications.post` payload, sent by the plugin `from`.
local function from_plugin(p, from)
	local actions = {}
	for _, a in ipairs(type(p.actions) == "table" and p.actions or {}) do
		local key = type(a) == "table" and str(a.key or a[1], 200)
		local label = type(a) == "table" and str(a.label or a[2], 200)
		if key and label then
			actions[#actions + 1] = { key = key, label = label }
		end
	end
	local urgency = URGENCIES[p.urgency] or int(p.urgency) or NORMAL
	local timeout = int(p.timeout) or -1
	local value = int(p.value)
	return {
		from = from,
		tag = str(p.tag, 200),
		app = str(p.app or p.app_name, 200) or from,
		replaces = int(p.replaces or p.id),
		icon = nonempty(p.icon, 1000),
		image = nonempty(p.image, 1000),
		summary = str(p.summary, MAX_SUMMARY) or "",
		body = str(p.body, MAX_BODY) or "",
		actions = actions,
		urgency = math.max(LOW, math.min(CRITICAL, urgency)),
		category = nonempty(p.category, 200),
		desktop = nonempty(p.desktop, 200),
		transient = p.transient == true,
		resident = p.resident == true,
		quiet = p.quiet == true,
		value = value and math.max(0, math.min(100, value)) or nil,
		sound_name = nonempty(p.sound, 200),
		expire = timeout < 0 and opts.timeout or timeout,
	}
end

-- -- what the user does ------------------------------------------------------

-- Tell other plugins (a control center's toggle) whether it is on.
local function tell_dnd()
	shell.emit("notifications.dnd.changed", dnd and "on" or "off")
end

local function set_dnd(on)
	if on ~= dnd then
		dnd = on
		save()
		tell_dnd()
		shell.redraw()
	end
end

local function mark_read()
	for _, n in ipairs(list) do
		n.unread = false
	end
	attend(false)
	save()
end

local function toggle(want)
	if want == nil then
		want = not open
	end
	if want == open then
		return
	end
	if want then
		-- The click that closed it (outside it, on the tile) reopens nothing.
		if shell.now() - closed_at < 0.4 then
			return
		end
		open = true
		shell.area.open({ key = HISTORY, kind = "panel" })
		mark_read()
	else
		open = false
		shell.area.close(HISTORY)
	end
	shell.redraw()
end

-- The action `key` of `n` was chosen (`default`: `n` was clicked).
local function invoke(n, key)
	-- Only from the click's handler: the app may raise its window with it.
	local token = shell.activation_token(n.desktop)
	if n.sender then
		if token then
			signal("ActivationToken", { n.id, token })
		end
		signal("ActionInvoked", { n.id, key })
	elseif n.from then
		shell.emit("notifications.action", { id = n.id, key = key, tag = n.tag })
	end
	if open and key == "default" then
		toggle(false)
	end
	if n.resident then
		n.unread = false
		if n.banner then
			n.banner = false
			shell.banner.close(banner_key(n))
		end
		attend(false)
		shell.redraw()
	else
		close(n, DISMISSED)
	end
end

local function has_default(n)
	for _, a in ipairs(n.actions) do
		if a.key == "default" then
			return true
		end
	end
	return false
end

-- A click on `n` itself: its default action, else its app comes forward.
local function clicked(n)
	if has_default(n) then
		return invoke(n, "default")
	end
	if n.desktop then
		shell.raise(n.desktop)
	end
	if open then
		toggle(false)
	end
	n.unread = false
	if n.banner then
		n.banner = false
		shell.banner.close(banner_key(n))
	end
	if not n.kept then
		close(n, DISMISSED)
	end
	attend(false)
	shell.redraw()
end

local function open_link(url)
	if type(url) == "string" and (url:match("^https?://") or url:match("^mailto:")) then
		shell.run({ "xdg-open", url })
	end
end

local function clear(group)
	local gone = {}
	for _, n in ipairs(list) do
		if n.kept and (group == nil or group_key(n) == group) then
			gone[#gone + 1] = n
		end
	end
	for _, n in ipairs(gone) do
		close(n, DISMISSED)
	end
	if group then
		expanded[group] = nil
	else
		expanded = {}
	end
end

-- -- the server --------------------------------------------------------------

-- Who has the name instead of us, for the label.
local function find_owner()
	bus:call({
		dest = "org.freedesktop.DBus",
		path = "/org/freedesktop/DBus",
		iface = "org.freedesktop.DBus",
		method = "GetConnectionUnixProcessID",
		signature = "s",
		args = { NAME },
		on_reply = function(ret)
			local pid = ret and int(ret[1])
			local comm = pid and shell.read("/proc/" .. pid .. "/comm")
			other = comm and comm:match("^%s*(.-)%s*$") or nil
			if other then
				print(other .. " is the notification server: stop it to use this one")
			end
			shell.redraw()
		end,
	})
end

local function take()
	owner, other = nil, nil
	name = bus:own(NAME, {
		on_acquired = function()
			owner = "acquired"
			shell.redraw()
		end,
		on_lost = function(why)
			owner = why
			-- Asked for again once the other one goes.
			if name then
				name:release()
				name = nil
			end
			if why == "error" then
				print("can't own " .. NAME)
			else
				find_owner()
			end
			shell.redraw()
		end,
	})
end

local function serve()
	obj = bus:export(PATH, NAME, {
		methods = {
			Notify = {
				"susssasa{sv}i",
				"u",
				function(a, call)
					return post(from_dbus(a, call.sender))
				end,
			},
			CloseNotification = {
				"u",
				"",
				function(a)
					local n = by_id[a[1]]
					if n then
						close(n, CLOSED)
					end
				end,
			},
			GetCapabilities = {
				"",
				"as",
				function()
					return CAPS
				end,
			},
			GetServerInformation = {
				"",
				"ssss",
				function()
					return "wl-dock", "wl-shell", "1.0", "1.2"
				end,
			},
		},
		signals = {
			NotificationClosed = "uu",
			ActionInvoked = "us",
			ActivationToken = "us",
		},
	})
	take()
	-- The other server stopped: ours now.
	bus:watch_names(NAME, function(n, who)
		if n == NAME and who == nil and not name then
			take()
		end
	end)
end

-- -- hooks -------------------------------------------------------------------

function P.setup(o)
	if int(o.timeout) and o.timeout >= 0 then
		opts.timeout = o.timeout
	end
	if int(o.history) and o.history >= 0 then
		opts.history = math.min(o.history, 1000)
	end
	for _, k in ipairs({ "color", "critical" }) do
		if type(o[k]) == "string" then
			opts[k] = o[k]
		end
	end
	if o.sounds == false then
		opts.sounds = false
	end
	if type(o.attention) == "boolean" then
		opts.attention = o.attention
	end
	if type(o.rules) == "table" then
		for app, r in pairs(o.rules) do
			if type(app) == "string" and type(r) == "table" then
				rules[app:lower()] = r
			end
		end
	end
	if o.persist == true then
		local base = os.getenv("XDG_STATE_HOME")
		if not base or base == "" then
			base = (os.getenv("HOME") or "") .. "/.local/state"
		end
		state_file = base .. "/wl-dock/notifications.json"
		load()
		trim()
	end
	serve()
	attend(true)
	tell_dnd()
end

function P.on_message(msg, reply)
	local p = msg.payload
	local out
	if msg.topic == "notifications.post" then
		if type(p) == "string" then
			p = { summary = p }
		end
		if type(p) == "table" then
			out = post(from_plugin(p, msg.from))
		end
	elseif msg.topic == "notifications.close" then
		local id = int(type(p) == "table" and p.id or p)
		if id and by_id[id] then
			close(by_id[id], CLOSED)
		end
	elseif msg.topic == "notifications.toggle" then
		if p == true or p == "open" then
			toggle(true)
		elseif p == false or p == "close" then
			toggle(false)
		else
			toggle()
		end
		out = open and "open" or "closed"
	elseif msg.topic == "notifications.dnd" then
		if p == true or p == "on" then
			set_dnd(true)
		elseif p == false or p == "off" then
			set_dnd(false)
		elseif p ~= "status" then
			set_dnd(not dnd)
		end
		out = dnd and "on" or "off"
	end
	if reply then
		reply(out)
	end
end

function P.on_click(button)
	if button == "middle" then
		set_dnd(not dnd)
	else
		toggle()
	end
end

function P.on_banner_closed(key, why)
	local n = by_id[tonumber(key:match("^n(%d+)$")) or -1]
	if not n then
		return
	end
	n.banner = false
	if not n.kept then
		close(n, why == "dismissed" and DISMISSED or EXPIRED)
		return
	end
	-- Kept: it stays in the history; dismissed, it was seen.
	if why == "dismissed" then
		n.unread = false
		attend(false)
		save()
	end
	shell.redraw()
end

function P.on_area_closed(key)
	if key == HISTORY then
		open = false
		closed_at = shell.now()
		shell.redraw()
	end
end

function P.label()
	if owner == "exists" or owner == "taken" then
		return (other or "Another program") .. " is the notification server"
	end
	if owner == "error" then
		return "Notifications: no session bus"
	end
	local count = unread()
	local text = dnd and "Do not disturb" or "Notifications"
	if count > 0 then
		text = text .. " · " .. count .. " new"
	end
	return text
end

-- -- the card stack ----------------------------------------------------------

-- The tile is a tray; each sender with unread notifications is a card in
-- it, the newest on top. A new one drops in (`t` 0 to 0.5), the pile
-- rests at 0.5, and fans out under the pointer (0.5 to 1).

local CARD_W, CARD_H = 50, 36
-- The most cards drawn, how far apart they lie, and the fan's pivot.
local PILE, STEP = 5, 7
local PIVOT_X, PIVOT_Y = 50, 84
local FAN = { { 0 }, { -10, 10 }, { -18, 0, 18 } }
local PAPER, EDGE = "#f6f5f4", "#0000002e"
-- Letter discs' colors, picked by the app's name.
local DISCS = { "#3584e4", "#2ec27e", "#e5a50a", "#c061cb", "#ff7800", "#986a44", "#1c71d8", "#e01b24" }
-- The unread notifications by sender (`group_key`), as cards, the one
-- with the newest notification last.
local function stack_cards()
	local by, order = {}, {}
	for i, n in ipairs(list) do
		if n.unread then
			local key = group_key(n)
			local c = by[key]
			if not c then
				c = { key = key, count = 0, critical = false }
				by[key] = c
				order[#order + 1] = c
			end
			c.count = c.count + 1
			c.critical = c.critical or n.urgency == CRITICAL
			-- The group's newest notification gives the icon.
			c.app, c.desktop, c.icon = n.app, n.desktop, n.icon
			c.pixels = n.icon_pixels or n.pixels
			c.newest, c.last = n.id, i
		end
	end
	table.sort(order, function(a, b)
		return a.last < b.last
	end)
	return order
end

-- A small number from `s`, the same every time.
local function hash(s)
	local h = 5381
	for i = 1, #s do
		h = (h * 33 + s:byte(i)) % 2147483647
	end
	return h
end

local function smooth(x)
	x = math.max(0, math.min(1, x))
	return x * x * (3 - 2 * x)
end

-- The drop at `u` (0 to 1): how high the card is above its place, and
-- how much it is squashed (0 to 1) as it lands.
local IMPACT, SECOND = 0.55, 0.82
local function drop(u)
	local function bump(at, width)
		return math.max(0, 1 - math.abs(u - at) / width)
	end
	local height
	if u < IMPACT then
		-- Falling with gravity.
		local f = u / IMPACT
		height = 64 * (1 - f * f)
	elseif u < SECOND then
		-- One bounce.
		height = 7 * math.sin(math.pi * (u - IMPACT) / (SECOND - IMPACT))
	else
		height = 0
	end
	return height, bump(IMPACT, 0.08) + 0.35 * bump(SECOND, 0.06)
end

local function looks_like_file(s)
	return s:match("^/") or s:match("^~") or s:match("^file://")
end

-- Card `card`'s icon in the box at (`x`, `y`), `size` square.
local function card_icon(c, card, x, y, size)
	local box = { x = x, y = y, w = size, h = size }
	local function with(t)
		for k, v in pairs(box) do
			t[k] = v
		end
		return t
	end
	if card.desktop then
		c:image(with({ app = card.desktop }))
	elseif card.icon and looks_like_file(card.icon) then
		c:image(with({ src = card.icon }))
	elseif card.icon and not card.icon:match("://") then
		c:image(with({ icon = card.icon }))
	elseif card.pixels then
		c:image(with({ pixels = card.pixels, radius = size / 5 }))
	else
		local name = card.app ~= "" and card.app or "?"
		local disc = DISCS[hash(name:lower()) % #DISCS + 1]
		c:circle({ x = x + size / 2, y = y + size / 2, r = size / 2, fill = disc })
		local letter = name:match("[%w\128-\255][\128-\191]*") or "?"
		c:text({
			letter:upper(),
			x = x + size / 2,
			y = y + size / 2,
			size = size * 0.6,
			bold = true,
			align = "center",
			color = "#ffffff",
		})
	end
end

local function chip(c, x, y, text, fill, ink)
	local r = #text > 2 and 10 or 8
	c:circle({ x = x, y = y, r = r, fill = fill, stroke = EDGE, width = 1 })
	c:text({ text, x = x, y = y, size = #text > 2 and 9 or 11, bold = true, align = "center", color = ink })
end

-- Card `card` with its bottom centre at (`x`, `y`) after the turns,
-- squashed by `squash` around its bottom edge. `face`: with its icon
-- and count; `more`: how many cards aren't drawn under it.
local function draw_card(c, card, place, face, more)
	c:save()
	c:translate(place.pivot_x, place.pivot_y)
	c:rotate(place.turn)
	c:translate(place.x, place.y)
	c:rotate(place.tilt)
	c:scale(1, 1 - 0.1 * place.squash)
	local fill = card.critical and opts.critical or PAPER
	c:rect({ x = -CARD_W / 2, y = -CARD_H, w = CARD_W, h = CARD_H, radius = 6, fill = fill, stroke = EDGE, width = 1 })
	if face then
		card_icon(c, card, -13, -CARD_H / 2 - 13, 26)
	end
	if face and card.count > 1 then
		local text = card.count > 99 and "99+" or tostring(card.count)
		if card.critical then
			chip(c, CARD_W / 2 - 3, -CARD_H + 3, text, "#ffffff", opts.critical)
		else
			chip(c, CARD_W / 2 - 3, -CARD_H + 3, text, theme.badge, theme.badge_text)
		end
	end
	if more > 0 then
		chip(c, -CARD_W / 2 + 3, -CARD_H + 3, "+" .. more, theme.muted, theme.surface)
	end
	c:restore()
end

-- The tray, behind the cards and in front of them.
local function tray_back(c, off)
	c:rect({ x = 2, y = 2, w = 96, h = 96, radius = 22, fill = theme.surface })
	c:rect({ x = 14, y = 60, w = 72, h = 26, radius = 6, fill = off and theme.track or theme.inset })
end

local LIP = "M 8 72 L 92 72 L 86 90 Q 85 92 82 92 L 18 92 Q 15 92 14 90 Z"

local function tray_front(c, off)
	c:path({ d = LIP, fill = theme.surface })
	c:path({ d = LIP, fill = off and theme.hover or theme.track, stroke = theme.border, width = 1 })
end

-- Do not disturb: a frosted sheet over the tray, with a small moon.
local function frost(c)
	c:rect({ x = 6, y = 18, w = 88, h = 76, radius = 14, fill = theme.surface, stroke = theme.border, width = 1 })
	c:line({ x1 = 18, y1 = 52, x2 = 40, y2 = 30, stroke = theme.hover, width = 4, cap = "round" })
	c:line({ x1 = 26, y1 = 60, x2 = 52, y2 = 34, stroke = theme.hover, width = 2, cap = "round" })
	c:path({ d = "M 70 34 A 12 12 0 1 0 82 52 A 9.5 9.5 0 1 1 70 34 Z", fill = theme.accent })
end

-- `draw(c, t)` of the stack of `cards`, as `state` says (`dnd`, `off`).
local function draw_stack(cards, state)
	local shown = {}
	for i = math.max(1, #cards - PILE + 1), #cards do
		shown[#shown + 1] = cards[i]
	end
	local hidden = #cards - #shown
	return function(c, t)
		t = t or 0.5
		tray_back(c, state.off)
		local height, squash, f = 0, 0, 0
		if t < 0.5 then
			height, squash = drop(t * 2)
		else
			f = smooth((t - 0.5) * 2)
		end
		local dip = squash * 0.1 * CARD_H / 3
		local fan = FAN[math.min(3, #shown)] or {}
		-- The fanned cards, newest at the centre of three: by place
		-- from the top, their angle.
		local order = #fan == 3 and { 2, 1, 3 } or { 1, 2 }
		for i, card in ipairs(shown) do
			local from_top = #shown - i + 1
			local h = hash(card.key)
			local place = {
				pivot_x = PIVOT_X,
				pivot_y = PIVOT_Y,
				turn = 0,
				x = (h % 7) - 3,
				y = -(i - 1) * STEP,
				tilt = math.rad((h % 401) / 100 - 2),
				squash = 0,
			}
			local top = from_top == 1
			if top then
				place.y = place.y - height
				place.squash = squash
			else
				place.y = place.y + dip
			end
			local fanned = from_top <= #fan and f > 0
			if fanned then
				local k = #fan == 1 and 1 or order[from_top]
				place.turn = math.rad(f * fan[k])
				place.y = place.y - f * 8
				place.x = place.x * (1 - f)
				place.tilt = place.tilt * (1 - f)
			end
			draw_card(c, card, place, top or (fanned and f > 0.3), i == 1 and hidden or 0)
		end
		tray_front(c, state.off)
		if state.dnd then
			frost(c)
		end
		if state.off then
			c:line({ x1 = 22, y1 = 22, x2 = 78, y2 = 82, stroke = theme.muted, width = 6, cap = "round" })
		end
	end
end

function P.icon()
	local cards = stack_cards()
	local top = cards[#cards]
	local off = owner == "exists" or owner == "taken" or owner == "error"
	local tree = ui.canvas({
		key = "stack:" .. (top and top.newest or 0),
		frames = 60,
		value = 0.5,
		from = fresh and #cards > 0 and 0 or nil,
		hover = #cards > 0 and 1 or nil,
		transition = 700,
		easing = "linear",
		draw = draw_stack(cards, { dnd = dnd, off = off }),
	})
	fresh = false
	return tree
end

-- -- trees -------------------------------------------------------------------

-- Apps' icons are drawn for dark docks; a shadow keeps the light ones
-- readable on a light card.
local ICON_SHADOW = { color = "#00000033", blur = 3, offset = { 0, 1 } }

local function app_icon(n, size)
	if n.icon_pixels then
		return ui.image({ pixels = n.icon_pixels, width = size, height = size, fit = "contain", shadow = ICON_SHADOW })
	end
	if n.icon then
		return ui.image({ src = n.icon, width = size, height = size, fit = "contain", shadow = ICON_SHADOW })
	end
	if n.desktop then
		return ui.app_icon({ app = n.desktop, size = size, shadow = ICON_SHADOW })
	end
	return ui.icon({ "preferences-system-notifications-symbolic", size = size, color = theme.muted })
end

local function picture(n, size)
	if n.pixels then
		return ui.image({ pixels = n.pixels, width = size, height = size, fit = "cover", radius = 8 })
	end
	if n.image then
		return ui.image({ src = n.image, width = size, height = size, fit = "cover", radius = 8 })
	end
end

-- `n` as a card, in a banner or the history (`k` prefixes its keys).
local function card(n, k, banner)
	local buttons = { gap = 6, width = "100%" }
	for _, a in ipairs(n.actions) do
		if a.key ~= "default" then
			buttons[#buttons + 1] = ui.button({
				key = k .. "a:" .. a.key,
				label = not n.action_icons and a.label or nil,
				icon = n.action_icons and a.label or nil,
				tooltip = n.action_icons and a.key or nil,
				grow = 1,
				on_click = function()
					invoke(n, a.key)
				end,
			})
		end
	end
	local head = ui.row({
		gap = 6,
		width = "100%",
		app_icon(n, 16),
		ui.text({ n.app ~= "" and n.app or "Notification", style = "caption", max_lines = 1, grow = 1 }),
		ui.time({ at = n.at }),
		not banner and ui.button({
			key = k .. "x",
			icon = "window-close-symbolic",
			variant = "ghost",
			tooltip = "Dismiss",
			padding = 2,
			on_click = function()
				close(n, DISMISSED)
			end,
		}) or nil,
	})
	local text = ui.col({
		gap = 2,
		grow = 1,
		min_width = 0,
		n.summary ~= "" and ui.text({ n.summary, weight = "bold", max_lines = 2 }) or nil,
		n.body ~= "" and ui.text({ n.body, markup = true, on_link = open_link, max_lines = banner and 4 or 10 }) or nil,
		n.value and ui.progress({ value = n.value, max = 100 }) or nil,
	})
	local content = ui.col({
		gap = 6,
		grow = 1,
		min_width = 0,
		head,
		ui.row({ gap = 10, align = "start", width = "100%", text, picture(n, banner and 48 or 40) }),
		#buttons > 0 and ui.row(buttons) or nil,
	})
	local inner = ui.row({
		gap = 8,
		align = "stretch",
		width = "100%",
		-- Critical: a red edge.
		n.urgency == CRITICAL and ui.box({ width = 3, radius = 2, background = opts.critical }) or nil,
		content,
	})
	local clickable = has_default(n) or n.desktop ~= nil
	-- Action buttons give their own hover; a lit card around them flickers
	-- as the pointer crosses between the two, so the card stays still.
	local lit = clickable and #buttons == 0
	if banner then
		if not clickable then
			return inner
		end
		local function open()
			clicked(n)
		end
		if not lit then
			return ui.box({ key = "open", padding = 4, width = "100%", on_click = open, inner })
		end
		-- The card pads the tree already.
		return ui.button({
			key = "open",
			variant = "ghost",
			padding = 4,
			width = "100%",
			justify = "start",
			on_click = open,
			inner,
		})
	end
	return ui.box({
		key = k .. "card",
		variant = "card",
		padding = 10,
		radius = 10,
		hover = lit and { background = theme.hover } or nil,
		on_click = clickable and function()
			clicked(n)
		end or nil,
		swipe = function()
			close(n, DISMISSED)
		end,
		inner,
	})
end

function P.banner(key)
	local n = by_id[tonumber(key:match("^n(%d+)$")) or -1]
	if n then
		return card(n, "", true)
	end
end

-- The history's groups: by app, the newest first, each newest first.
local function groups()
	local order, by = {}, {}
	for i = #list, 1, -1 do
		local n = list[i]
		if n.kept then
			local key = group_key(n)
			local g = by[key]
			if not g then
				g = { key = key, first = n, items = {} }
				by[key] = g
				order[#order + 1] = g
			end
			g.items[#g.items + 1] = n
		end
	end
	return order
end

local function group(g)
	local whole = expanded[g.key] or #g.items <= FOLDED
	local col = { gap = 6, width = "100%" }
	col[1] = ui.row({
		gap = 8,
		width = "100%",
		app_icon(g.first, 18),
		ui.text({ g.first.app ~= "" and g.first.app or "Notifications", weight = "bold", max_lines = 1, grow = 1 }),
		#g.items > FOLDED and ui.button({
			key = "g:" .. g.key .. ":more",
			variant = "ghost",
			label = whole and "Show less" or ("Show all " .. #g.items),
			on_click = function()
				expanded[g.key] = not expanded[g.key] or nil
				shell.redraw()
			end,
		}) or nil,
		ui.button({
			key = "g:" .. g.key .. ":clear",
			icon = "edit-clear-all-symbolic",
			variant = "ghost",
			tooltip = "Clear",
			on_click = function()
				clear(g.key)
			end,
		}),
	})
	for i, n in ipairs(g.items) do
		if not whole and i > FOLDED then
			break
		end
		col[#col + 1] = card(n, "h" .. n.id .. ":", false)
	end
	return ui.col(col)
end

function P.area(key)
	if key ~= HISTORY then
		return nil
	end
	local gs = groups()
	local header = ui.row({
		gap = 8,
		width = "100%",
		ui.text({ "Notifications", style = "title", grow = 1 }),
		ui.text({ "Do not disturb", style = "muted" }),
		ui.toggle({ key = "dnd", value = dnd, on_change = set_dnd }),
		ui.button({
			key = "clear",
			label = "Clear all",
			enabled = #gs > 0,
			on_click = function()
				clear(nil)
			end,
		}),
	})
	local body
	if #gs == 0 then
		body = ui.col({
			padding = 32,
			gap = 8,
			align = "center",
			ui.icon({ "preferences-system-notifications-symbolic", size = 48, color = theme.muted }),
			ui.text({ "No notifications", style = "muted" }),
		})
	else
		local rows = { gap = 16, width = "100%" }
		for _, g in ipairs(gs) do
			rows[#rows + 1] = group(g)
		end
		body = ui.scroll({ key = "list", max_height = 480, ui.col(rows) })
	end
	local note
	if owner == "exists" or owner == "taken" then
		note = ui.text({
			(other or "Another program") .. " is the notification server: stop it to see new notifications here.",
			style = "muted",
		})
	end
	return ui.col({ width = 420, gap = 12, header, note, body })
end

return P
