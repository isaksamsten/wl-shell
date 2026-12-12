-- tray.sni: StatusNotifierItems, and the watcher they register with.
--
--   local sni = require("tray.sni")
--   local w = sni.watcher(bus, on_change)   -- own the watcher, else host another's
--   local c = sni.items(bus, on_change)     -- only follow whichever watcher there is
--   for _, it in ipairs(w.registry:list()) do ... end
--
-- An item is `service .. path`, as the watcher's property lists it
-- (`:1.42/org/ayatana/NotificationItem/nm_applet`,
-- `org.kde.StatusNotifierItem-1234-1/StatusNotifierItem`). Each one is
-- read with GetAll and kept up to date by its signals (a burst is one
-- read, 50 ms later), and goes when its connection does.
--
-- An item's fields: `key`, `service`, `path`, `seq` (the order they
-- came in), `id`, `title`, `category`, `status` (`Passive`, `Active`,
-- `NeedsAttention`), `tooltip` (`{ title =, body = }`, or nil), `label`,
-- `menu` (its dbusmenu path, or nil), `item_is_menu`, `pid`, and the
-- icons `icon`, `attention` and `overlay`: each `{ icon = name }`,
-- `{ src = path }` or `{ pixels = handle }` (what `c:image` and
-- `ui.image` take), or nil.

local M = {}

M.WATCHER = "org.kde.StatusNotifierWatcher"
M.WATCHER_PATH = "/StatusNotifierWatcher"
M.ITEM = "org.kde.StatusNotifierItem"
M.ITEM_PATH = "/StatusNotifierItem"
-- The name we are a host by.
M.HOST = "org.kde.StatusNotifierHost-wl-dock"

local DBUS, DBUS_PATH = "org.freedesktop.DBus", "/org/freedesktop/DBus"
-- The pixmaps' side picked for the icons: tiles and cards are smaller.
local PIXMAP = 64
-- How many failed reads an item that never answered gets.
local TRIES = 3

local function nonempty(v)
	if type(v) == "string" and v:match("%S") then
		return v
	end
end

local function int(v)
	return type(v) == "number" and math.tointeger(v) or nil
end

-- The service and path of a registration's argument: a bus name (the
-- path is then the usual one), an object path (the service is then the
-- caller, `sender`), or `service/path`, as watchers list them.
function M.parse(s, sender)
	if type(s) ~= "string" or s == "" then
		return nil
	end
	if s:sub(1, 1) == "/" then
		if not nonempty(sender) then
			return nil
		end
		return sender, s
	end
	local slash = s:find("/", 1, true)
	if slash then
		return s:sub(1, slash - 1), s:sub(slash)
	end
	return s, M.ITEM_PATH
end

-- An icon from its name and pixmaps: a file, a theme icon, the pixmap,
-- or nil. A name from the item's own theme folder (`theme_path`) isn't
-- in the icon theme, so its pixmap goes first there.
function M.icon(name, pixmap, theme_path)
	name = nonempty(name)
	local px
	if type(pixmap) == "table" and #pixmap > 0 then
		px = shell.ui.argb(pixmap, PIXMAP)
	end
	if name and name:sub(1, 1) == "/" then
		return { src = name }
	end
	if name and not (theme_path and px) then
		return { icon = name, symbolic = name:match("%-symbolic$") ~= nil }
	end
	if px then
		return { pixels = px }
	end
	if name then
		return { icon = name, symbolic = name:match("%-symbolic$") ~= nil }
	end
end

-- `it`'s fields from its properties.
function M.fill(it, p)
	it.id = nonempty(p.Id) or it.service
	it.title = type(p.Title) == "string" and p.Title or ""
	it.category = nonempty(p.Category) or "ApplicationStatus"
	local status = nonempty(p.Status)
	it.status = (status == "Passive" or status == "NeedsAttention") and status or "Active"
	local tip = p.ToolTip -- (sa(iiay)ss): icon name, pixmaps, title, body
	if type(tip) == "table" and (nonempty(tip[3]) or nonempty(tip[4])) then
		it.tooltip = { title = nonempty(tip[3]) or "", body = nonempty(tip[4]) or "" }
	else
		it.tooltip = nil
	end
	it.label = nonempty(p.XAyatanaLabel)
	local menu = nonempty(p.Menu)
	it.menu = menu ~= "/" and menu or nil
	it.item_is_menu = p.ItemIsMenu == true
	it.theme_path = nonempty(p.IconThemePath)
	it.icon = M.icon(p.IconName, p.IconPixmap, it.theme_path)
	it.attention = M.icon(p.AttentionIconName, p.AttentionIconPixmap, it.theme_path)
	it.overlay = M.icon(p.OverlayIconName, p.OverlayIconPixmap, it.theme_path)
end

-- The name it goes by: its title, else its tooltip's, else its id.
function M.name(it)
	return nonempty(it.title) or (it.tooltip and nonempty(it.tooltip.title)) or it.id or "?"
end

-- -- the items ----------------------------------------------------------------

local Registry = {}
Registry.__index = Registry

-- The items registered, kept up to date. `on_change()` hears every change
-- (a redraw); `on_add(it)` and `on_remove(it)` hear registrations.
function M.registry(bus, on_change)
	return setmetatable({ bus = bus, on_change = on_change or function() end, by_key = {}, seq = 0 }, Registry)
end

function Registry:get(key)
	return self.by_key[key]
end

-- Every item, read or not, in the order they came: their keys.
function Registry:keys()
	local out = {}
	for _, it in ipairs(self:all()) do
		out[#out + 1] = it.key
	end
	return out
end

function Registry:all()
	local out = {}
	for _, it in pairs(self.by_key) do
		out[#out + 1] = it
	end
	table.sort(out, function(a, b)
		return a.seq < b.seq
	end)
	return out
end

-- The items read at least once, in the order they came.
function Registry:list()
	local out = {}
	for _, it in ipairs(self:all()) do
		if it.ready then
			out[#out + 1] = it
		end
	end
	return out
end

function Registry:read(it)
	self.bus:get_all(it.service, it.path, M.ITEM, function(props, err)
		if self.by_key[it.key] ~= it then
			return
		end
		if type(props) ~= "table" then
			it.failed = (it.failed or 0) + 1
			local gone = type(err) == "string"
				and (err:match("ServiceUnknown") or err:match("NameHasNoOwner") or err:match("UnknownObject"))
			if gone or (not it.ready and it.failed >= TRIES) then
				self:remove(it.key)
			elseif not it.ready then
				shell.timer(1000, function()
					if self.by_key[it.key] == it then
						self:read(it)
					end
				end)
			end
			return
		end
		it.failed = 0
		M.fill(it, props)
		local first = not it.ready
		it.ready = true
		if first and self.on_ready then
			self.on_ready(it)
		end
		self.on_change(it)
	end)
end

-- Read `it` again, once for a burst of signals.
function Registry:soon(it)
	if it.due then
		return
	end
	it.due = true
	shell.timer(50, function()
		it.due = false
		if self.by_key[it.key] == it then
			self:read(it)
		end
	end)
end

local CHANGES = {
	NewIcon = true,
	NewAttentionIcon = true,
	NewOverlayIcon = true,
	NewTitle = true,
	NewToolTip = true,
	NewStatus = true,
	NewMenu = true,
	NewIconThemePath = true,
	XAyatanaNewLabel = true,
}

-- Add the item at `service`, `path`; it, if it is new.
function Registry:add(service, path)
	local key = service .. path
	if self.by_key[key] then
		return nil
	end
	self.seq = self.seq + 1
	local it = {
		key = key,
		service = service,
		path = path,
		seq = self.seq,
		at = shell.now(),
		id = service,
		title = "",
		category = "ApplicationStatus",
		status = "Active",
		ready = false,
		subs = {},
	}
	self.by_key[key] = it
	local bus = self.bus
	-- Its connection going takes it away (watch_names skips unique names).
	it.subs[#it.subs + 1] = bus:watch({
		sender = DBUS,
		path = DBUS_PATH,
		iface = DBUS,
		member = "NameOwnerChanged",
		arg0 = service,
		on_signal = function(a)
			if a[3] == nil or a[3] == "" then
				self:remove(key)
			elseif self.by_key[key] == it then
				-- Another program took the name: read it anew.
				self:read(it)
			end
		end,
	})
	it.subs[#it.subs + 1] = bus:watch({
		sender = service,
		path = path,
		iface = M.ITEM,
		on_signal = function(a, msg)
			if self.by_key[key] ~= it or not CHANGES[msg.member] then
				return
			end
			if msg.member == "NewStatus" and type(a[1]) == "string" and it.ready then
				it.status = (a[1] == "Passive" or a[1] == "NeedsAttention") and a[1] or "Active"
				self.on_change(it)
			end
			self:soon(it)
		end,
	})
	bus:call({
		dest = DBUS,
		path = DBUS_PATH,
		iface = DBUS,
		method = "GetConnectionUnixProcessID",
		signature = "s",
		args = { service },
		on_reply = function(ret)
			if self.by_key[key] == it then
				it.pid = ret and int(ret[1]) or nil
				if it.ready then
					self.on_change(it)
				end
			end
		end,
	})
	self:read(it)
	if self.on_add then
		self.on_add(it)
	end
	return it
end

function Registry:remove(key)
	local it = self.by_key[key]
	if not it then
		return
	end
	self.by_key[key] = nil
	for _, s in ipairs(it.subs) do
		s:cancel()
	end
	if self.on_remove then
		self.on_remove(it)
	end
	self.on_change(it)
end

-- -- following a watcher ------------------------------------------------------

-- Keep `reg` to the items of whichever program is the watcher: its
-- property, then its signals, read again whenever its owner changes.
-- With `opts.host`, register as a host by that name with each owner.
local function follow(bus, reg, opts)
	local f = { subs = {}, owner = nil, known = false }
	local function sync()
		bus:get(M.WATCHER, M.WATCHER_PATH, M.WATCHER, "RegisteredStatusNotifierItems", function(list)
			if f.cancelled then
				return
			end
			f.known = true
			if type(list) == "table" then
				for _, s in ipairs(list) do
					local service, path = M.parse(s)
					if service then
						reg:add(service, path)
					end
				end
			end
			reg.on_change()
		end)
	end
	f.subs[#f.subs + 1] = bus:watch({
		sender = M.WATCHER,
		path = M.WATCHER_PATH,
		iface = M.WATCHER,
		on_signal = function(a, msg)
			local service, path = M.parse(a[1])
			if not service then
				return
			end
			if msg.member == "StatusNotifierItemRegistered" then
				reg:add(service, path)
			elseif msg.member == "StatusNotifierItemUnregistered" then
				reg:remove(service .. path)
			end
		end,
	})
	f.subs[#f.subs + 1] = bus:watch_names(M.WATCHER, function(n, who)
		if n ~= M.WATCHER or f.cancelled then
			return
		end
		f.owner = who
		if who then
			if opts.host then
				bus:call({
					dest = M.WATCHER,
					path = M.WATCHER_PATH,
					iface = M.WATCHER,
					method = "RegisterStatusNotifierHost",
					signature = "s",
					args = { opts.host },
				})
			end
			sync()
		else
			-- Items register again with the next one; until then they stay.
			reg.on_change()
		end
	end)
	function f.cancel()
		f.cancelled = true
		for _, s in ipairs(f.subs) do
			s:cancel()
		end
		f.subs = {}
	end
	return f
end

-- A client of whichever watcher there is: `c.registry`, and `c.state`,
-- `"waiting"` until the first answer, then `"follow"` (there is one) or
-- `"none"`.
function M.items(bus, on_change)
	local c = {}
	c.registry = M.registry(bus, on_change)
	c.follower = follow(bus, c.registry, {})
	-- No word of a watcher in a second: there is none, for now.
	shell.timer(1000, function()
		if not c.follower.known then
			c.follower.known = true
			c.registry.on_change()
		end
	end)
	function c.state()
		if c.follower.owner then
			return "follow"
		end
		return c.follower.known and "none" or "waiting"
	end
	function c.cancel()
		c.follower.cancel()
	end
	return c
end

-- -- being the watcher ----------------------------------------------------------

-- The watcher and host: export the watcher, then own its name; while
-- another program has it, host its items instead, and take the name
-- once it goes. `w.registry` holds the items either way; `w.state` is
-- `"waiting"`, `"owner"`, `"host"` (another has the name: `w.other` is
-- its `comm`, once known) or `"off"` (no bus).
function M.watcher(bus, on_change)
	local w = { state = "waiting", other = nil }
	on_change = on_change or function() end
	local reg = M.registry(bus, on_change)
	w.registry = reg
	local obj, name, follower

	local function signal(member, args)
		if obj and w.state == "owner" then
			obj:signal(member, args)
		end
	end
	local function listed()
		if obj and w.state == "owner" then
			obj:changed("RegisteredStatusNotifierItems")
		end
	end
	reg.on_add = function(it)
		signal("StatusNotifierItemRegistered", { it.key })
		listed()
	end
	reg.on_remove = function(it)
		signal("StatusNotifierItemUnregistered", { it.key })
		listed()
	end

	-- Who has the name instead of us, for the label.
	local function find_owner()
		bus:call({
			dest = DBUS,
			path = DBUS_PATH,
			iface = DBUS,
			method = "GetConnectionUnixProcessID",
			signature = "s",
			args = { M.WATCHER },
			on_reply = function(ret)
				local pid = ret and int(ret[1])
				local comm = pid and shell.read("/proc/" .. pid .. "/comm")
				w.other = comm and comm:match("^%s*(.-)%s*$") or nil
				on_change()
			end,
		})
	end

	local function host()
		if not follower then
			follower = follow(bus, reg, { host = M.HOST })
		end
	end

	local function take()
		w.state, w.other = "waiting", nil
		name = bus:own(M.WATCHER, {
			on_acquired = function()
				w.state, w.other = "owner", nil
				if follower then
					-- What it hosted stays; the items register again with us.
					follower.cancel()
					follower = nil
				end
				signal("StatusNotifierHostRegistered", {})
				listed()
				on_change()
			end,
			on_lost = function(why)
				-- Asked for again once the other one goes.
				if name then
					name:release()
					name = nil
				end
				if why == "error" then
					w.state = "off"
				else
					w.state = "host"
					find_owner()
					host()
				end
				on_change()
			end,
		})
	end

	obj = bus:export(M.WATCHER_PATH, M.WATCHER, {
		methods = {
			RegisterStatusNotifierItem = {
				"s",
				"",
				function(a, call)
					local service, path = M.parse(a[1], call.sender)
					if not service then
						error({
							name = "org.freedesktop.DBus.Error.InvalidArgs",
							message = "expected a bus name or an object path",
						})
					end
					-- Again: not an error, and nothing changes.
					reg:add(service, path)
				end,
			},
			RegisterStatusNotifierHost = {
				"s",
				"",
				function()
					signal("StatusNotifierHostRegistered", {})
				end,
			},
		},
		signals = {
			StatusNotifierItemRegistered = "s",
			StatusNotifierItemUnregistered = "s",
			StatusNotifierHostRegistered = "",
			StatusNotifierHostUnregistered = "",
		},
		properties = {
			RegisteredStatusNotifierItems = {
				"as",
				get = function()
					return reg:keys()
				end,
			},
			IsStatusNotifierHostRegistered = {
				"b",
				get = function()
					return true
				end,
			},
			ProtocolVersion = {
				"i",
				get = function()
					return 0
				end,
			},
		},
	})
	bus:own(M.HOST, {})
	take()
	-- The other watcher stopped: ours now.
	w.names = bus:watch_names(M.WATCHER, function(n, who)
		if n == M.WATCHER and who == nil and not name and w.state ~= "owner" then
			take()
		end
	end)
	return w
end

-- -- what the user does -------------------------------------------------------

local function item_call(bus, it, method, signature, args, cb)
	bus:call({
		dest = it.service,
		path = it.path,
		iface = M.ITEM,
		method = method,
		signature = signature,
		args = args,
		on_reply = cb,
	})
end

-- Give `it` an activation token first, so it can raise its window
-- (KDE's extension; an error is ignored).
function M.token(bus, it, token)
	if token then
		item_call(bus, it, "ProvideXdgActivationToken", "s", { token })
	end
end

-- Activate `it`; `on_unknown()` if it has no Activate (show its menu).
function M.activate(bus, it, token, on_unknown)
	M.token(bus, it, token)
	item_call(bus, it, "Activate", "ii", { 0, 0 }, function(_, err)
		if type(err) == "string" and err:match("UnknownMethod") then
			it.no_activate = true
			if on_unknown then
				on_unknown()
			end
		end
	end)
end

function M.secondary(bus, it, token)
	M.token(bus, it, token)
	item_call(bus, it, "SecondaryActivate", "ii", { 0, 0 })
end

-- Whether a click on `it` should show its menu rather than activate it.
function M.menu_first(it)
	return it.menu ~= nil and (it.item_is_menu or it.no_activate == true)
end

return M
