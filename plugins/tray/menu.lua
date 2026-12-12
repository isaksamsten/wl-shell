-- tray.menu: an item's menu (com.canonical.dbusmenu), and its rows in
-- the panel.
--
--   local menu = require("tray.menu")
--   local m = menu.open(bus, service, path, on_change)  -- AboutToShow(0), GetLayout
--   menu.rows(m, { key = "m:", clicked = function(node, stays) end })
--   m:click(id)            -- Event(id, "clicked", "", 0)
--   m:enter(id), m:back()  -- into a submenu, and out of it
--   m:close()              -- stop following it
--
-- While open it follows LayoutUpdated and ItemsPropertiesUpdated with a
-- new GetLayout, at most every 100 ms. A submenu replaces the rows, after
-- AboutToShow(id), with a row back to its parent at the top.

local ui, theme = shell.ui, shell.theme

local M = {}

local IFACE = "com.canonical.dbusmenu"
-- The deepest a layout is read, and the most entries kept.
local DEEPEST, MOST = 12, 2000
-- The least time between two reads of the layout, seconds.
local EVERY = 0.1
local KEYS = { Control = "Ctrl", Super = "Super", Alt = "Alt", Shift = "Shift" }

local function nonempty(v)
	if type(v) == "string" and v:match("%S") then
		return v
	end
end

-- A label without its mnemonics: `_File` is `File`, `__` is `_`.
function M.label(s)
	if type(s) ~= "string" then
		return ""
	end
	return (s:gsub("__", "\0"):gsub("_", ""):gsub("%z", "_"))
end

-- A `shortcut` (`aas`: `{ { "Control", "q" } }`) as text: its first.
function M.shortcut(v)
	if type(v) ~= "table" or type(v[1]) ~= "table" or #v[1] == 0 then
		return nil
	end
	local keys = {}
	for _, k in ipairs(v[1]) do
		if type(k) == "string" then
			keys[#keys + 1] = KEYS[k] or (#k == 1 and k:upper() or k)
		end
	end
	return #keys > 0 and table.concat(keys, "+") or nil
end

-- A layout node from GetLayout's `(ia{sv}av)`, with its children.
local function node(t, depth, count)
	if type(t) ~= "table" or depth > DEEPEST or count.n >= MOST then
		return nil
	end
	count.n = count.n + 1
	local id = type(t[1]) == "number" and math.tointeger(t[1]) or nil
	if not id then
		return nil
	end
	local n = { id = id, props = type(t[2]) == "table" and t[2] or {}, children = {} }
	for _, c in ipairs(type(t[3]) == "table" and t[3] or {}) do
		local k = node(c, depth + 1, count)
		if k then
			n.children[#n.children + 1] = k
		end
	end
	return n
end

local Menu = {}
Menu.__index = Menu

function M.open(bus, service, path, on_change)
	local m = setmetatable({
		bus = bus,
		service = service,
		path = path,
		on_change = on_change or function() end,
		loading = true,
		trail = {}, -- the ids of the submenus entered
		subs = {},
		last = 0,
	}, Menu)
	m.subs[1] = bus:watch({
		sender = service,
		path = path,
		iface = IFACE,
		on_signal = function(_, msg)
			if msg.member == "LayoutUpdated" or msg.member == "ItemsPropertiesUpdated" then
				m:soon()
			end
		end,
	})
	m:about(0, function()
		m:refresh()
	end)
	return m
end

function Menu:call(method, signature, args, cb)
	self.bus:call({
		dest = self.service,
		path = self.path,
		iface = IFACE,
		method = method,
		signature = signature,
		args = args,
		on_reply = cb,
	})
end

-- AboutToShow(`id`), then `after()` whatever it answers.
function Menu:about(id, after)
	self:call("AboutToShow", "i", { id }, function()
		if after and not self.closed then
			after()
		end
	end)
end

function Menu:refresh()
	if self.closed then
		return
	end
	self.last = shell.now()
	self:call("GetLayout", "iias", { 0, -1, {} }, function(ret, err)
		if self.closed then
			return
		end
		self.loading = false
		if type(ret) ~= "table" then
			self.error = err or "no menu"
		else
			self.error = nil
			self.revision = ret[1]
			self.root = node(ret[2], 0, { n = 0 })
		end
		self.on_change()
	end)
end

-- Read the layout again, at most every 100 ms.
function Menu:soon()
	if self.due or self.closed then
		return
	end
	self.due = true
	local wait = math.max(0, EVERY - (shell.now() - self.last))
	shell.timer(math.floor(wait * 1000), function()
		self.due = false
		self:refresh()
	end)
end

-- Into a submenu: its rows replace its parent's.
function Menu:enter(id)
	self.trail[#self.trail + 1] = id
	self.loading = true
	self.on_change()
	self:about(id, function()
		self:refresh()
	end)
end

-- Back to the parent of the submenu shown.
function Menu:back()
	if #self.trail > 0 then
		table.remove(self.trail)
		self.on_change()
	end
end

-- The node whose rows show: the last of `trail` that still exists.
function Menu:current()
	local n = self.root
	for i, id in ipairs(self.trail) do
		local found
		for _, c in ipairs(n.children) do
			if c.id == id then
				found = c
				break
			end
		end
		if not found then
			for j = #self.trail, i, -1 do
				self.trail[j] = nil
			end
			break
		end
		n = found
	end
	return n
end

function Menu:click(id)
	self:call("Event", "isvu", { id, "clicked", "", 0 })
end

function Menu:close()
	self.closed = true
	for _, s in ipairs(self.subs) do
		s:cancel()
	end
	self.subs = {}
end

-- -- rows -------------------------------------------------------------------

local function muted(text)
	return ui.text({ text, style = "muted", size = 12 })
end

-- The space a row's icon takes: a check, a radio's dot, its icon, or
-- nothing.
local function lead(p, kind, on)
	if kind == "radio" then
		return ui.row({
			width = 16,
			height = 16,
			justify = "center",
			align = "center",
			ui.box({ width = 8, height = 8, radius = 4, background = on and theme.accent or theme.track }),
		})
	elseif kind == "check" then
		if on then
			return ui.icon({ "object-select-symbolic", size = 16, color = theme.accent })
		end
		return ui.spacer({ size = 16 })
	end
	local icon = nonempty(p["icon-name"])
	if icon then
		return ui.icon({ icon, size = 16 })
	end
	return ui.spacer({ size = 16 })
end

local function row(m, c, opts)
	local p = c.props
	local toggle = p["toggle-type"]
	local check, radio = toggle == "checkmark", toggle == "radio"
	local sub = p["children-display"] == "submenu" or #c.children > 0
	local keys = M.shortcut(p.shortcut)
	return ui.button({
		key = opts.key .. c.id,
		enabled = p.enabled ~= false,
		width = "100%",
		justify = "start",
		padding = { 6, 8 },
		on_click = function()
			if sub then
				m:enter(c.id)
			else
				opts.clicked(c, check or radio)
			end
		end,
		lead(p, check and "check" or radio and "radio" or nil, p["toggle-state"] == 1),
		ui.text({ M.label(p.label), grow = 1, max_lines = 1 }),
		keys and muted(keys) or nil,
		sub and ui.icon({ "go-next-symbolic", size = 14, color = theme.muted }) or nil,
	})
end

local function add(m, out, n, opts)
	for _, c in ipairs(n.children) do
		local p = c.props
		if p.visible ~= false then
			if p.type == "separator" then
				-- Not first, nor two in a row.
				if #out > 0 and not out.seps[out[#out]] then
					local d = ui.divider({})
					out.seps[d] = true
					out[#out + 1] = d
				end
			else
				out[#out + 1] = row(m, c, opts)
			end
		end
	end
end

-- The rows of the menu, or of the submenu entered, as a list of nodes:
-- `opts.key` prefixes their keys (`<key>back` for the row back out),
-- `opts.clicked(node, stays)` hears an entry chosen (`stays`: a
-- checkmark or radio, which keeps the menu open).
function M.rows(m, opts)
	local at = m.root and m:current()
	local items = { seps = {} }
	if at then
		add(m, items, at, opts)
		-- None at the end.
		while items[#items] and items.seps[items[#items]] do
			table.remove(items)
		end
	end
	items.seps = nil
	if #items == 0 then
		local why = "The menu is empty."
		if m.loading then
			why = "Loading…"
		elseif m.error then
			why = "The menu didn't answer."
		end
		items[1] = ui.row({ padding = { 6, 8 }, muted(why) })
	end
	if not at or at == m.root then
		return items
	end
	local out = {
		ui.button({
			key = opts.key .. "back",
			width = "100%",
			justify = "start",
			padding = { 6, 8 },
			on_click = function()
				m:back()
			end,
			ui.icon({ "go-previous-symbolic", size = 16 }),
			ui.text({ M.label(at.props.label), weight = "bold", grow = 1, max_lines = 1 }),
		}),
		ui.divider({}),
	}
	for _, r in ipairs(items) do
		out[#out + 1] = r
	end
	return out
end

return M
