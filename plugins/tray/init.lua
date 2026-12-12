-- Tray: StatusNotifierItems (the icons apps hide to: Discord, Slack,
-- Steam, Nextcloud, KeePassXC, nm-applet…) in the dock, with their menus.
--
--   [plugin.tray]                 # The watcher and host; required
--
--   [widget.tray]                 # The shelf (`wl-dock pin @tray`)
--   name = "Tray"
--
--   [app.discord]
--   widget = "tray"               # The app's own tray item, on its tile
--
-- `[plugin.tray]` is the session's `org.kde.StatusNotifierWatcher`, which
-- apps register their items with, and the host that shows them. If
-- another program is the watcher (waybar, kded, snixembed), it hosts
-- that one's items instead, and takes the name once it goes.
--
-- The `@tray` tile is a shelf: a dark well with the items' icons (one, two,
-- a grid of four, or three and a `+n` chip), a dot for each item on the
-- ledge under it, and the one that needs attention hopping out of the
-- well. A left click opens the panel: a rail of the items' icons, and
-- the selected one's name, **Open** and menu beside it; a middle click
-- activates the item that needs attention.
--
-- On an app, the app's icon gets its item's in a disc at the bottom-left,
-- its label the item's tooltip, its popup **Open** and **Menu**; and with
-- `dedupe` the item leaves the shelf.
--
--   wl-dock emit --topic tray.toggle            # Open or close the panel
--   echo discord | wl-dock emit --topic tray.open
--   echo discord | wl-dock emit --topic tray.activate
--   wl-dock ask --topic tray.list               # [{ id, title, status, category }]
--
-- An `<id>` is the item's `Id` (case ignored), else a part of its title.
--
-- Options:
--   order      Ids in the order they show; the rest after them
--   rules      By Id (or title): { ["nm-applet"] = { hide = true },
--              steam = { attention = false } }
--   dedupe     Items shown on an app's tile leave the shelf (default true)
--   attention  Light the dock when an item needs attention (default true)
--   color      Attention color (default "accent")
--   item       On an app: a pattern on the item's Id (a trailing `*`
--              matches any rest), instead of matching the app
--   persist    Keep **Show hidden** in $XDG_STATE_HOME/wl-dock/tray.json
--              (default false)
--   span       "wide" or "extra-wide": a longer shelf on a bottom dock

local ui, theme = shell.ui, shell.theme
local sni = require("tray.sni")
local menu = require("tray.menu")
local tile = require("tray.tile")
local match = require("tray.match")

local AREA = "tray"
-- A rail button's side, and the panel's width.
local RAIL, WIDTH = 40, 380
local RANK = { NeedsAttention = 1, Active = 2, Passive = 3 }
-- How long a claim from an app holds without being made again, seconds.
local CLAIM_FOR = 60

local P = {
	services = { sni.WATCHER, sni.HOST },
	topics = { "tray.toggle", "tray.open", "tray.activate", "tray.list", "tray.claim" },
}

local opts = {
	order = {},
	rules = {},
	dedupe = true,
	attention = true,
	color = "accent",
	item = nil,
	persist = false,
	span = "normal",
}

local bus = shell.dbus.session()

-- The service's state (`[plugin.tray]`, and `@tray`).
local svc = {
	w = nil, -- tray.sni's watcher
	open = false, -- the panel shows
	closed_at = 0, -- when it last closed by a click outside
	show_hidden = false,
	selected = nil, -- the key of the item selected in the rail
	menu = nil, -- its tray.menu
	claims = {}, -- by item key: { app =, expires = }
	lit = {}, -- the keys the attention is for
	on = false, -- the attention is set
	state_file = nil,
}

-- An app's state (`[app.x] widget = "tray"`).
local app = {
	c = nil, -- tray.sni's client
	it = nil, -- the app's item
	claimed = nil, -- the key claimed last
	lit = false,
}

-- -- items ------------------------------------------------------------------------

local Items = {}

function Items.rule(it)
	local r = opts.rules[(it.id or ""):lower()] or opts.rules[(it.title or ""):lower()]
	return type(r) == "table" and r or {}
end

function Items.registry()
	if svc.w then
		return svc.w.registry
	end
	return app.c and app.c.registry
end

-- Every item read, by status, then `order`, then when it came.
function Items.all()
	local reg = Items.registry()
	local list = reg and reg:list() or {}
	table.sort(list, function(a, b)
		local ra, rb = RANK[a.status] or 2, RANK[b.status] or 2
		if ra ~= rb then
			return ra < rb
		end
		local oa = opts.order[(a.id or ""):lower()] or math.huge
		local ob = opts.order[(b.id or ""):lower()] or math.huge
		if oa ~= ob then
			return oa < ob
		end
		return a.seq < b.seq
	end)
	return list
end

-- Whether an app's tile shows `it` (and so the shelf doesn't).
function Items.claimed(it)
	local c = svc.claims[it.key]
	return opts.dedupe and c ~= nil and c.expires > shell.now()
end

function Items.hidden(it)
	return it.status == "Passive" or Items.rule(it).hide == true
end

-- The items on the shelf.
function Items.shown()
	local out = {}
	for _, it in ipairs(Items.all()) do
		if not Items.hidden(it) and not Items.claimed(it) then
			out[#out + 1] = it
		end
	end
	return out
end

-- The item `s` names: its key, its Id (case ignored), else a part of
-- its title.
function Items.find(s)
	if type(s) ~= "string" then
		return nil
	end
	s = s:match("^%s*(.-)%s*$")
	if s == "" then
		return nil
	end
	local all = Items.all()
	local low = s:lower()
	for _, it in ipairs(all) do
		if it.key == s then
			return it
		end
	end
	for _, it in ipairs(all) do
		if (it.id or ""):lower() == low then
			return it
		end
	end
	for _, it in ipairs(all) do
		if sni.name(it):lower():find(low, 1, true) then
			return it
		end
	end
end

-- Whether `it`'s attention dot is red.
function Items.critical(it)
	return it.category == "Communications"
end

-- -- trees shared by both ------------------------------------------------------

local V = {}

-- `it`'s icon as a node, `size` square.
function V.icon(it, size)
	local ic = it.status == "NeedsAttention" and it.attention or it.icon
	if ic and ic.pixels then
		return ui.image({ pixels = ic.pixels, width = size, height = size, fit = "contain" })
	elseif ic and ic.src then
		return ui.image({ src = ic.src, width = size, height = size, fit = "contain" })
	elseif ic and ic.icon then
		return ui.icon({ ic.icon, size = size })
	end
	local name = sni.name(it)
	local letter = name:match("[%w\128-\255][\128-\191]*") or "?"
	local h = 5381
	for i = 1, #name do
		h = (h * 33 + name:lower():byte(i)) % 2147483647
	end
	return ui.row({
		width = size,
		height = size,
		radius = size / 2,
		background = tile.DISCS[h % #tile.DISCS + 1],
		justify = "center",
		align = "center",
		ui.text({ letter:upper(), color = "#ffffff", weight = "bold", size = size * 0.5 }),
	})
end

-- The line under its name: its tooltip (its title, if not the name, and
-- its body, which may be markup).
function V.tip(it)
	local t = it.tooltip
	if not t then
		return nil
	end
	local parts = {}
	if t.title ~= "" and t.title ~= sni.name(it) then
		parts[#parts + 1] = t.title
	end
	if t.body ~= "" then
		parts[#parts + 1] = t.body
	end
	return #parts > 0 and table.concat(parts, " · ") or nil
end

-- Its name, and its tooltip under it.
function V.head(it, size)
	local tip = V.tip(it)
	return ui.row({
		gap = 10,
		align = "center",
		grow = 1,
		min_width = 0,
		V.icon(it, size),
		ui.col({
			grow = 1,
			min_width = 0,
			gap = 2,
			ui.text({ sni.name(it), weight = "bold", max_lines = 1 }),
			tip and ui.text({ tip, style = "muted", size = 12, max_lines = 2, markup = true }) or nil,
		}),
	})
end

-- -- the service: attention, the panel, the menu -------------------------------

local Svc = {}

-- Light the dock when an item starts needing attention; stop once none does.
function Svc.attend()
	local now, any = {}, false
	for _, it in ipairs(Items.all()) do
		if it.status == "NeedsAttention" and not Items.claimed(it) and Items.rule(it).attention ~= false then
			now[it.key] = true
			any = true
		end
	end
	local new = false
	for key in pairs(now) do
		new = new or not svc.lit[key]
	end
	svc.lit = now
	if not any or not opts.attention then
		if svc.on then
			shell.attention.clear("tray")
			svc.on = false
		end
	elseif new then
		shell.attention({ key = "tray", color = opts.color, pulses = 1 })
		svc.on = true
	end
end

function Svc.fold()
	if svc.menu then
		svc.menu:close()
	end
	svc.menu = nil
end

-- The item selected, while it exists.
function Svc.current()
	return svc.selected and svc.w and svc.w.registry:get(svc.selected) or nil
end

-- Select `it` in the rail: its menu shows beside it.
function Svc.select(it)
	if svc.selected == it.key and (svc.menu or not it.menu) then
		return
	end
	Svc.fold()
	svc.selected = it.key
	if it.menu then
		svc.menu = menu.open(bus, it.service, it.menu, shell.redraw)
	end
end

-- The rail's items: the ones that show, and the hidden ones.
function Svc.rail()
	local shown, hidden = {}, {}
	for _, it in ipairs(Items.all()) do
		if Items.hidden(it) then
			hidden[#hidden + 1] = it
		else
			shown[#shown + 1] = it
		end
	end
	return shown, hidden
end

-- Keep an item selected while the panel shows: the one selected, else
-- the first. `fresh` (the panel opening): one needing attention first.
function Svc.settle(fresh)
	local shown, hidden = Svc.rail()
	local first = shown[1] or (svc.show_hidden and hidden[1]) or nil
	local it = Svc.current()
	if not it or (fresh and first and first.status == "NeedsAttention") then
		it = first
	end
	if it then
		Svc.select(it)
	else
		Svc.fold()
		svc.selected = nil
	end
end

function Svc.changed()
	if svc.open then
		Svc.settle()
	end
	Svc.attend()
	shell.redraw()
end

-- Open (at `at`, if given) or close the panel.
function Svc.toggle(want, at)
	if want == nil then
		want = not svc.open
	end
	if want == svc.open then
		return
	end
	if want then
		-- The click that closed it (outside it, on the tile) reopens nothing.
		if shell.now() - svc.closed_at < 0.4 then
			return
		end
		svc.open = true
		if at then
			Svc.select(at)
		else
			Svc.settle(true)
		end
		shell.area.open({ key = AREA, kind = "panel" })
	else
		svc.open = false
		Svc.fold()
		shell.area.close(AREA)
	end
	shell.redraw()
end

-- The panel, with `it` selected.
function Svc.open_at(it)
	if svc.open then
		if it then
			Svc.select(it)
		end
	else
		svc.closed_at = 0
		Svc.toggle(true, it)
	end
	shell.redraw()
end

-- A click on `it`: Activate, or its menu if that is what it is.
function Svc.activate(it, token)
	if sni.menu_first(it) then
		Svc.open_at(it)
		return
	end
	sni.activate(bus, it, token, function()
		if it.menu then
			Svc.open_at(it)
		end
	end)
end

function Svc.menu_click(it, n, stays)
	sni.token(bus, it, shell.activation_token())
	if svc.menu then
		svc.menu:click(n.id)
	end
	if not stays then
		-- As a real menu would: it closes.
		Svc.toggle(false)
	end
	shell.redraw()
end

function Svc.save()
	if not svc.state_file then
		return
	end
	local ok, err = shell.write(svc.state_file, shell.json.encode({ version = 1, show_hidden = svc.show_hidden }))
	if not ok then
		print("not saved: " .. tostring(err))
	end
end

function Svc.load()
	local text = svc.state_file and shell.read(svc.state_file)
	if not text then
		return
	end
	local ok, data = pcall(shell.json.decode, text)
	if ok and type(data) == "table" then
		svc.show_hidden = data.show_hidden == true
	end
end

function Svc.claim(p)
	if type(p) ~= "table" then
		return
	end
	local key = type(p.key) == "string" and p.key or nil
	if not key and type(p.id) == "string" then
		local it = Items.find(p.id)
		key = it and it.key
	end
	if not key then
		return
	end
	if p.gone == true then
		svc.claims[key] = nil
	else
		svc.claims[key] = { app = type(p.app) == "string" and p.app or nil, expires = shell.now() + CLAIM_FOR }
	end
	Svc.changed()
end

-- Claims not made again in time lapse.
function Svc.expire()
	local now, gone = shell.now(), false
	for key, c in pairs(svc.claims) do
		if c.expires <= now then
			svc.claims[key] = nil
			gone = true
		end
	end
	if gone then
		Svc.changed()
	end
end

function Svc.model()
	local shown = Items.shown()
	local dots, label = {}, nil
	for _, it in ipairs(Items.all()) do
		if it.status == "NeedsAttention" and not Items.hidden(it) then
			dots[#dots + 1] = "attention"
		elseif Items.hidden(it) or Items.claimed(it) then
			dots[#dots + 1] = "passive"
		else
			dots[#dots + 1] = "active"
		end
	end
	for _, it in ipairs(shown) do
		if it.label then
			label = it.label
			break
		end
	end
	local st = svc.w and svc.w.state or "off"
	local state = "ready"
	if st == "off" then
		state = "off"
	elseif st == "waiting" then
		state = "waiting"
	end
	return { state = state, shown = shown, dots = dots, label = label, critical = Items.critical }
end

-- -- the service's trees ------------------------------------------------------

-- `it` in the rail: its icon, with a dot while it needs attention (red
-- for chat apps); a click selects it. Plain buttons, as the control
-- panel's tabs: no tile but the selected one's, which is soft rather
-- than the accent, under the apps' own colors.
function Svc.rail_item(it, selected)
	local asks = it.status == "NeedsAttention"
	return ui.button({
		key = "i:" .. it.key,
		background = selected and theme.card or nil,
		tooltip = sni.name(it),
		width = RAIL,
		height = RAIL,
		padding = 0,
		justify = "center",
		opacity = Items.hidden(it) and not selected and 0.5 or nil,
		reveal = selected,
		on_click = function()
			Svc.select(it)
			shell.redraw()
		end,
		ui.stack({
			align = "top-right",
			V.icon(it, 26),
			asks and ui.box({
				width = 10,
				height = 10,
				radius = 5,
				background = Items.critical(it) and tile.RED or opts.color,
				border = { width = 2, color = theme.surface },
			}) or nil,
		}),
	})
end

-- The rail: the items that show, then (with Show hidden, or one of them
-- selected) the hidden ones, faint, and the switch for them at the bottom.
function Svc.rail_tree(shown, hidden, cur)
	local list = { key = "rail", gap = 4, grow = 1, min_height = 0 }
	for _, it in ipairs(shown) do
		list[#list + 1] = Svc.rail_item(it, cur ~= nil and cur.key == it.key)
	end
	if #hidden > 0 and (svc.show_hidden or (cur and Items.hidden(cur))) then
		if #shown > 0 then
			list[#list + 1] = ui.box({ height = 1, background = theme.divider })
		end
		for _, it in ipairs(hidden) do
			list[#list + 1] = Svc.rail_item(it, cur ~= nil and cur.key == it.key)
		end
	end
	return ui.col({
		gap = 4,
		ui.scroll(list),
		#hidden > 0 and ui.button({
			key = "show-hidden",
			width = RAIL,
			height = 28,
			padding = 0,
			justify = "center",
			icon = svc.show_hidden and "view-conceal-symbolic" or "view-reveal-symbolic",
			tooltip = (svc.show_hidden and "Hide passive items" or "Show hidden") .. " (" .. #hidden .. ")",
			on_click = function()
				svc.show_hidden = not svc.show_hidden
				Svc.save()
				shell.redraw()
			end,
		}) or nil,
	})
end

-- The selected item: its icon, name and tooltip, **Open**, and its menu.
function Svc.pane(it)
	if not it then
		return ui.col({
			grow = 1,
			justify = "center",
			align = "center",
			gap = 8,
			ui.icon({ "view-reveal-symbolic", size = 32, color = theme.muted }),
			ui.text({ "Only hidden items", style = "muted" }),
		})
	end
	local k = "i:" .. it.key
	local asks = it.status == "NeedsAttention"
	local head = ui.row({
		gap = 8,
		align = "center",
		width = "100%",
		padding = { 2, 4 },
		V.head(it, 36),
		not sni.menu_first(it) and ui.button({
			key = k .. ":open",
			label = "Open",
			variant = it.menu and "ghost" or "filled",
			on_click = function()
				Svc.toggle(false)
				Svc.activate(it, shell.activation_token())
			end,
		}) or nil,
	})
	local body
	if svc.menu then
		local rows = { width = "100%", gap = 2 }
		for _, r in
			ipairs(menu.rows(svc.menu, {
				key = k .. ":m:",
				clicked = function(n, stays)
					Svc.menu_click(it, n, stays)
				end,
			}))
		do
			rows[#rows + 1] = r
		end
		body = ui.scroll({ key = k .. ":menu", grow = 1, min_height = 0, ui.col(rows) })
	else
		body = ui.col({
			grow = 1,
			justify = "center",
			align = "center",
			ui.text({ "No menu", style = "muted" }),
		})
	end
	return ui.col({
		grow = 1,
		min_width = 0,
		gap = 8,
		head,
		asks and ui.text({ "Needs attention", style = "caption", color = opts.color }) or nil,
		ui.divider({}),
		body,
	})
end

function Svc.area()
	local shown, hidden = Svc.rail()
	local note
	local st = svc.w and svc.w.state
	if st == "host" then
		note = (svc.w.other or "Another program") .. " is the tray's watcher; the dock shows its items."
	elseif st == "off" then
		note = "No session bus: the tray can't run."
	end
	note = note and ui.text({ note, style = "muted", size = 12 }) or nil
	if #shown + #hidden == 0 then
		return ui.col({
			width = WIDTH,
			gap = 12,
			padding = 24,
			align = "center",
			ui.icon({ "view-app-grid-symbolic", size = 48, color = theme.muted }),
			ui.text({ "No apps in the tray", style = "muted" }),
			note,
		})
	end
	local cur = Svc.current()
	return ui.col({
		width = WIDTH,
		gap = 10,
		ui.row({
			width = "100%",
			gap = 16,
			align = "stretch",
			min_height = 240,
			max_height = 460,
			Svc.rail_tree(shown, hidden, cur),
			Svc.pane(cur),
		}),
		note,
	})
end

function Svc.label()
	local st = svc.w and svc.w.state
	if st == "off" then
		return "Tray: no session bus"
	end
	if st == "host" then
		return "Tray · hosted by " .. (svc.w.other or "another program")
	end
	local all = Items.all()
	for _, it in ipairs(all) do
		if it.status == "NeedsAttention" and not Items.hidden(it) then
			return "Tray · " .. sni.name(it) .. " needs attention"
		end
	end
	if #all == 0 then
		return "Tray"
	end
	return "Tray · " .. #all .. (#all == 1 and " app" or " apps")
end

function Svc.list()
	local out = {}
	for _, it in ipairs(Items.all()) do
		out[#out + 1] = { id = it.id, title = sni.name(it), status = it.status, category = it.category }
	end
	if #out == 0 then
		return "[]"
	end
	return out
end

function Svc.setup()
	if opts.persist then
		local base = os.getenv("XDG_STATE_HOME")
		if not base or base == "" then
			base = (os.getenv("HOME") or "") .. "/.local/state"
		end
		svc.state_file = base .. "/wl-dock/tray.json"
		Svc.load()
	end
	shell.span({ horizontal = opts.span, vertical = "normal" })
	svc.w = sni.watcher(bus, Svc.changed)
	shell.every(10000, Svc.expire)
end

-- -- an app's own item ------------------------------------------------------------

local App = {}

function App.claim()
	local it = app.it
	if it then
		shell.emit("tray.claim", { id = it.id, key = it.key, app = shell.app and shell.app.id })
		app.claimed = it.key
	end
end

function App.changed()
	local items = app.c.registry:list()
	match.forget(items)
	local it = match.find(items, shell.app, opts.item)
	if (it and it.key) ~= app.claimed then
		if app.claimed then
			shell.emit("tray.claim", { key = app.claimed, gone = true })
			app.claimed = nil
		end
		app.it = it
		App.claim()
	end
	app.it = it
	local asks = it and it.status == "NeedsAttention" and opts.attention and Items.rule(it).attention ~= false
	if asks and not app.lit then
		shell.attention({ key = "tray", color = opts.color, pulses = 1 })
	elseif not asks and app.lit then
		shell.attention.clear("tray")
	end
	app.lit = asks == true
	shell.redraw()
end

function App.setup()
	app.c = sni.items(bus, App.changed)
	shell.every(20000, App.claim)
end

function App.icon()
	local it = app.it
	if not it or it.status == "Passive" then
		return nil
	end
	return tile.badge(it)
end

function App.label()
	local it = app.it
	if not it then
		return nil
	end
	if it.tooltip and it.tooltip.title ~= "" then
		return it.tooltip.title
	end
	return sni.name(it)
end

function App.popup()
	local it = app.it
	if not it then
		return nil
	end
	return ui.col({
		padding = 12,
		gap = 10,
		width = 280,
		ui.row({ width = "100%", V.head(it, 32) }),
		ui.row({
			gap = 6,
			justify = "end",
			width = "100%",
			it.menu and ui.button({
				key = "menu",
				label = "Menu",
				on_click = function()
					shell.emit("tray.open", it.key)
				end,
			}) or nil,
			ui.button({
				key = "open",
				label = "Open",
				variant = "filled",
				on_click = function()
					if sni.menu_first(it) then
						shell.emit("tray.open", it.key)
						return
					end
					local token = shell.activation_token(shell.app and shell.app.desktop or nil)
					sni.activate(bus, it, token, function()
						if it.menu then
							shell.emit("tray.open", it.key)
						end
					end)
				end,
			}),
		}),
	})
end

-- -- hooks ------------------------------------------------------------------------

function P.setup(o)
	if type(o.order) == "table" then
		for i, id in ipairs(o.order) do
			if type(id) == "string" then
				opts.order[id:lower()] = opts.order[id:lower()] or i
			end
		end
	end
	if type(o.rules) == "table" then
		for id, r in pairs(o.rules) do
			if type(id) == "string" and type(r) == "table" then
				opts.rules[id:lower()] = r
			end
		end
	end
	for _, k in ipairs({ "dedupe", "attention", "persist" }) do
		if type(o[k]) == "boolean" then
			opts[k] = o[k]
		end
	end
	if type(o.color) == "string" then
		opts.color = o.color
	end
	if type(o.item) == "string" and o.item ~= "" then
		opts.item = o.item
	end
	if o.span == "wide" or o.span == "extra-wide" then
		opts.span = o.span
	end
	if shell.host and shell.host ~= "dock" then
		return
	end
	if shell.app then
		App.setup()
	else
		Svc.setup()
	end
end

function P.on_app()
	if app.c then
		App.changed()
	end
end

function P.icon(t)
	if shell.app then
		return App.icon()
	end
	return tile.shelf(t, Svc.model())
end

function P.label()
	if shell.app then
		return App.label()
	end
	return Svc.label()
end

function P.popup()
	if shell.app then
		return App.popup()
	end
	return nil
end

function P.area(key)
	if key == AREA and not shell.app then
		return Svc.area()
	end
end

function P.on_area_closed(key)
	if key == AREA then
		svc.open = false
		svc.closed_at = shell.now()
		Svc.fold()
		shell.redraw()
	end
end

function P.on_click(button)
	if shell.app then
		return
	end
	if button == "middle" then
		for _, it in ipairs(Items.shown()) do
			if it.status == "NeedsAttention" then
				Svc.activate(it, shell.activation_token())
				return
			end
		end
		return
	end
	Svc.toggle()
end

function P.on_message(msg, reply)
	local p = msg.payload
	local out
	if msg.topic == "tray.toggle" then
		if p == true or p == "open" then
			Svc.toggle(true)
		elseif p == false or p == "close" then
			Svc.toggle(false)
		else
			Svc.toggle()
		end
		out = svc.open and "open" or "closed"
	elseif msg.topic == "tray.open" then
		local it = Items.find(type(p) == "table" and (p.key or p.id) or p)
		Svc.open_at(it)
		out = it and it.id or nil
	elseif msg.topic == "tray.activate" then
		local it = Items.find(type(p) == "table" and (p.key or p.id) or p)
		if it then
			Svc.activate(it, nil)
		end
		out = it and it.id or nil
	elseif msg.topic == "tray.list" then
		out = Svc.list()
	elseif msg.topic == "tray.claim" then
		Svc.claim(p)
	end
	if reply then
		reply(out)
	end
end

return P
