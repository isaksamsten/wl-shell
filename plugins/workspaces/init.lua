-- Workspaces: the dock's output's workspaces as a little wheel of screens,
-- each with its windows where they are and their apps' icons. Switching
-- turns the wheel, and a scrolling layout's strip slides along in its
-- screen, with a bar under it showing where the view is on the strip.
-- The popup lists the workspaces of the dock's output, each with a map
-- of its whole strip; a click switches to one, a click on an app focuses
-- its window, and the wheel sideways over a card pans its map along the
-- strip.
--
--   [widget.workspaces]
--   name = "Workspaces"
--   # compositor = "auto"  # "umbriel" or "niri"; auto: from the environment
--   # adapter = "sway"     # Any other compositor: a module (see below)
--   # command = "..."      # The event stream to run; default: the adapter's
--   # wheel = "workspaces" # What the wheel's up and down do: "workspaces" or "columns"
--   # wrap = false         # The wheel goes round from the last workspace to the first
--   # span = "normal"      # On a bottom dock, "wide" or "extra-wide" adds the name
--
-- The wheel over the tile switches to the workspace above or below on
-- that dock's monitor; sideways (a touchpad, a tilting wheel) it scrolls
-- the strip: umbriel pans the view, niri focuses the next column. A
-- middle click goes back to the workspace before. With `wheel =
-- "columns"`, up and down scroll the strip and sideways switches.
--
-- An adapter is a module returning the compositor's event stream and
-- what to make of it (see the README for the full interface). It is
-- found along the plugin search path as `require` finds modules:
-- `workspaces.<name>`, then `<name>` (`sway.lua` in
-- `~/.config/wl-shell/plugins/` is `adapter = "sway"`):
--
--   return {
--     command = { "umbriel", "subscribe", "outputs,workspaces,windows" },
--     line = function(line, s)        -- each line it prints
--       s:outputs({ { name =, w =, h = } })                      -- logical sizes
--       s:workspaces({ { id =, output =, index =, name =, active =, focused =, urgent = } })
--       s:windows({ { id =, app =, title =, workspace =, x =, y =, w =, h =,
--                     floating =, focused =, urgent =, hidden = } })
--     end,
--     switch = function(ws) return argv end,          -- show this workspace
--     focus = function(win) return argv end,          -- focus this window
--     scroll = function(dir, ws) return argv end,     -- 'left' or 'right' on the focused one
--     last = function() return argv end,             -- the workspace before
--   }
--
-- A window's x and y are in its workspace's view: 0, 0 is the top left
-- of its monitor, and a scrolling strip's columns past the right edge
-- have an x past the monitor's width. An argv can also be a list of
-- argvs, run one after the other.

local ui, theme = shell.ui, shell.theme
local P = { per_output = true, popup_on = "click" }

local DUR = 420 -- ms a change takes on the tile
local FRAMES = 30
local URGENT = "#e5a50a"
local MAX_WINDOWS = 24 -- drawn per workspace
local FIRST, LAST, STABLE = 1, 30, 60 -- the stream's restart backoff, s

-- options
local wheel = "workspaces"
local wrap = false
local command_opt, adapter_path

local adapter -- { command =, line =, switch =, focus =, scroll =, last = }
local problem -- why there is nothing to show
local warned = {}

-- what the adapter said
local outputs = {} -- name -> { w =, h = }
local spaces = {} -- workspaces, as the adapter gave them
local wins = {} -- windows, as the adapter gave them
local heard = false -- it has said something

-- what is shown
local M = {} -- output -> its workspaces in order: { ws =, windows = }
local scenes = {} -- output -> { cur =, prev =, at =, gen =, sig = }
local label_text
local popup_open = false
local popup_output -- the output of the dock the popup opened on
local flush_timer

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
	if type(v) == "number" then
		return string.format("%.0f", v)
	end
end

local function num(v)
	return type(v) == "number" and v == v and v or nil
end

local function clamp(v, lo, hi)
	return math.max(lo, math.min(hi, v))
end

local function ease(t)
	t = clamp(t, 0, 1)
	return 1 - (1 - t) ^ 3
end

-- -- names --------------------------------------------------------------------

-- "com.mitchellh.ghostty" -> "Ghostty", "firefox_firefox" -> "Firefox".
local function app_name(id)
	if type(id) ~= "string" or id == "" then
		return "Window"
	end
	local s = id:match("([^.]+)$") or id
	s = s:gsub("_.*$", "")
	return (s:gsub("^%l", string.upper))
end

local function ws_title(ws)
	if type(ws.name) == "string" and ws.name ~= "" then
		return ws.name
	end
	return "Workspace " .. tostring(ws.index or "?")
end

-- What an empty workspace's screen says: a short name, else its number.
local function ws_short(ws)
	if type(ws.name) == "string" and ws.name ~= "" and utf8.len(ws.name) and utf8.len(ws.name) <= 3 then
		return ws.name
	end
	return tostring(ws.index or "")
end

-- -- the model ----------------------------------------------------------------

local function build()
	local by_id, out = {}, {}
	for _, ws in ipairs(spaces) do
		local e = { ws = ws, windows = {} }
		by_id[ws.id] = e
		local list = out[ws.output] or {}
		out[ws.output] = list
		list[#list + 1] = e
	end
	local HUGE = math.huge
	for i, w in ipairs(wins) do
		local e = by_id[w.workspace]
		if e then
			w.order = i
			w.kx = num(w.x) and math.floor(w.x + 0.5) or HUGE
			w.ky = num(w.y) and math.floor(w.y + 0.5) or HUGE
			e.windows[#e.windows + 1] = w
		end
	end
	-- Each workspace's windows as they lie: tiled ones left to right, top
	-- to bottom, then floating ones.
	for _, e in pairs(by_id) do
		table.sort(e.windows, function(a, b)
			local fa, fb = a.floating == true, b.floating == true
			if fa ~= fb then
				return fb
			end
			if a.kx ~= b.kx then
				return a.kx < b.kx
			end
			if a.ky ~= b.ky then
				return a.ky < b.ky
			end
			return a.order < b.order
		end)
	end
	for _, list in pairs(out) do
		for i, e in ipairs(list) do
			e.order = i
		end
		table.sort(list, function(a, b)
			local ia, ib = num(a.ws.index) or 0, num(b.ws.index) or 0
			if ia ~= ib then
				return ia < ib
			end
			return a.order < b.order
		end)
	end
	return out
end

local function focused_output()
	for _, ws in ipairs(spaces) do
		if ws.focused then
			return ws.output
		end
	end
	local best
	for o in pairs(M) do
		if not best or o < best then
			best = o
		end
	end
	return best
end

-- The output a dock on `name` shows: its own, else the focused one's.
local function pick(name)
	if name and M[name] then
		return name
	end
	return focused_output()
end

local function view_of(o)
	return outputs[o] or { w = 1920, h = 1080 }
end

local function active_index(list)
	for i, e in ipairs(list) do
		if e.ws.active then
			return i
		end
	end
	for i, e in ipairs(list) do
		if e.ws.focused then
			return i
		end
	end
	return 1
end

-- A window's rect in its workspace's view; without one from the
-- compositor, a slot in a grid on the screen.
local function rect_of(w, n, view)
	local x, y, ww, hh = num(w.x), num(w.y), num(w.w), num(w.h)
	if x and y and ww and hh and ww > 0 and hh > 0 then
		return x, y, ww, hh
	end
	local cols = 3
	local cw, ch = view.w / cols, view.h / 2
	local i = (n - 1) % 6
	ww, hh = ww or cw * 0.9, hh or ch * 0.9
	return (i % cols) * cw + (cw - math.min(ww, cw)) / 2, (i // cols) * ch, math.min(ww, cw), math.min(hh, ch)
end

-- -- scenes: what the tile shows, and the motion between two ---------------------

local function scene_of(o)
	local list = M[o]
	if not list then
		return nil
	end
	local view = view_of(o)
	local sc = { vw = view.w, vh = view.h, pos = active_index(list), list = {} }
	for i, e in ipairs(list) do
		local ws = e.ws
		local entry = {
			id = ws.id,
			short = ws_short(ws),
			title = ws_title(ws),
			focused = ws.focused == true,
			urgent = ws.urgent == true,
			count = #e.windows,
			wins = {},
			l = 0,
			r = view.w,
		}
		local n = 0
		for _, w in ipairs(e.windows) do
			if n >= MAX_WINDOWS then
				break
			end
			if not w.hidden then
				n = n + 1
				local x, y, ww, hh = rect_of(w, n, view)
				entry.wins[n] = {
					id = w.id,
					app = w.app,
					x = x,
					y = y,
					w = ww,
					h = hh,
					focused = w.focused == true,
					urgent = w.urgent == true,
					floating = w.floating == true,
					k = 1,
					n = n,
				}
				if not w.floating then
					entry.l = math.min(entry.l, x)
					entry.r = math.max(entry.r, x + ww)
				end
				entry.urgent = entry.urgent or w.urgent == true
			end
		end
		-- Tiled first, floating over them, the focused one on top.
		table.sort(entry.wins, function(a, b)
			local ka = (a.floating and 2 or 0) + (a.focused and 1 or 0)
			local kb = (b.floating and 2 or 0) + (b.focused and 1 or 0)
			if ka ~= kb then
				return ka < kb
			end
			return a.n < b.n
		end)
		sc.list[i] = entry
	end
	return sc
end

local function signature(sc)
	local parts = { sc.vw, sc.vh, sc.pos }
	for _, e in ipairs(sc.list) do
		parts[#parts + 1] = table.concat({ e.id, e.short, tostring(e.focused), tostring(e.urgent), e.count }, ":")
		for _, w in ipairs(e.wins) do
			parts[#parts + 1] = string.format(
				"%s:%s:%d:%d:%d:%d:%s:%s",
				w.id,
				w.app or "",
				math.floor(w.x + 0.5),
				math.floor(w.y + 0.5),
				math.floor(w.w + 0.5),
				math.floor(w.h + 0.5),
				tostring(w.focused),
				tostring(w.urgent)
			)
		end
	end
	return table.concat(parts, "|")
end

local function mix(a, b, t)
	return a + (b - a) * t
end

-- The scene `t` of the way from `a` to `b`: the wheel turns from where
-- `a`'s active workspace now is in `b`, each window moves from where it
-- was, and new ones grow where they are.
local function lerp(a, b, t)
	if not a or t >= 1 then
		return b
	end
	local where = {}
	for j, e in ipairs(b.list) do
		where[e.id] = j
	end
	local i0 = math.floor(a.pos)
	local f = a.pos - i0
	local e0, e1 = a.list[i0], a.list[i0 + 1]
	local j0 = e0 and where[e0.id]
	local j1 = e1 and where[e1.id] or j0
	local from = j0 and mix(j0, j1 or j0, f) or b.pos
	local old = {}
	for _, e in ipairs(a.list) do
		old[e.id] = e
	end
	local sc = { vw = b.vw, vh = b.vh, pos = mix(from, b.pos, t), list = {} }
	for i, e in ipairs(b.list) do
		local was = old[e.id]
		local before = {}
		if was then
			for _, w in ipairs(was.wins) do
				before[w.id] = w
			end
		end
		local entry = {
			id = e.id,
			short = e.short,
			title = e.title,
			focused = e.focused,
			urgent = e.urgent,
			count = e.count,
			l = was and mix(was.l, e.l, t) or e.l,
			r = was and mix(was.r, e.r, t) or e.r,
			wins = {},
		}
		for n, w in ipairs(e.wins) do
			local p = before[w.id]
			entry.wins[n] = {
				id = w.id,
				app = w.app,
				x = p and mix(p.x, w.x, t) or w.x,
				y = p and mix(p.y, w.y, t) or w.y,
				w = p and mix(p.w, w.w, t) or w.w,
				h = p and mix(p.h, w.h, t) or w.h,
				k = p and mix(p.k, w.k, t) or t,
				focused = w.focused,
				urgent = w.urgent,
				floating = w.floating,
				n = w.n,
			}
		end
		sc.list[i] = entry
	end
	return sc
end

-- -- drawing the tile ----------------------------------------------------------
-- A 100 x 100 square (wider with a span): the active workspace's screen in
-- the middle, its neighbours smaller above and below, and a dot for each
-- workspace at the right.

local SW = 68 -- the active screen's width
local CX = 47 -- its centre

-- A window `w` in a screen at x0, y0 of `sw` x `sh` showing a view of
-- `vw` x `vh`, cut to the view.
local function draw_window(c, w, x0, y0, sw, sh, vw, vh, s)
	local fx, fy = sw / vw, sh / vh
	local l, t = math.max(w.x, 0), math.max(w.y, 0)
	local r, b = math.min(w.x + w.w, vw), math.min(w.y + w.h, vh)
	if r - l < 1 or b - t < 1 then
		return
	end
	local x, y = x0 + l * fx, y0 + t * fy
	local ww, hh = (r - l) * fx, (b - t) * fy
	if w.k < 1 then -- growing in
		local k = math.max(w.k, 0.05)
		x, y = x + ww * (1 - k) / 2, y + hh * (1 - k) / 2
		ww, hh = ww * k, hh * k
	end
	local pad = 0.9 * s
	x, y, ww, hh = x + pad, y + pad, ww - 2 * pad, hh - 2 * pad
	if ww < 1 or hh < 1 then
		return
	end
	c:rect({
		x = x,
		y = y,
		w = ww,
		h = hh,
		radius = math.min(2.5 * s, ww / 3, hh / 3),
		fill = theme.card,
		stroke = w.urgent and URGENT or (w.focused and theme.accent or theme.border),
		width = (w.focused and 1 or 0.6) * math.max(s, 0.5),
	})
	local size = math.min(ww, hh) * 0.66
	size = math.min(size, 22 * s)
	if size >= 4 and w.app then
		c:image({ app = w.app, x = x + (ww - size) / 2, y = y + (hh - size) / 2, w = size, h = size })
	end
end

local function draw_screen(c, sc, e, cx, cy, sw, sh, s)
	local x0, y0 = cx - sw / 2, cy - sh / 2
	c:rect({
		x = x0,
		y = y0,
		w = sw,
		h = sh,
		radius = 5 * s,
		fill = theme.inset,
		stroke = e.urgent and URGENT or (e.focused and theme.accent or theme.border),
		width = (e.focused and 1.6 or 1) * math.max(s, 0.5),
	})
	if #e.wins == 0 then
		if s > 0.3 then
			c:text({ e.short, x = cx, y = cy, size = 16 * s, align = "center", bold = true, color = theme.muted })
		end
		return
	end
	for _, w in ipairs(e.wins) do
		draw_window(c, w, x0, y0, sw, sh, sc.vw, sc.vh, s)
	end
	-- A strip wider than the view: a bar along the bottom, with the view on it.
	local span = e.r - e.l
	if s > 0.6 and span > sc.vw + 2 then
		local tx, tw = x0 + 6 * s, sw - 12 * s
		local ty, th = y0 + sh - 3.4 * s, 1.8 * s
		c:rect({ x = tx, y = ty, w = tw, h = th, radius = th / 2, fill = theme.track })
		local a, b = (0 - e.l) / span, (sc.vw - e.l) / span
		c:rect({ x = tx + a * tw, y = ty, w = math.max((b - a) * tw, th), h = th, radius = th / 2, fill = theme.accent })
	end
end

local function draw_tile(c, sc, W)
	c:rect({ x = 2, y = 2, w = 96, h = 96, radius = 22, fill = theme.surface })
	local sh = clamp(SW * sc.vh / sc.vw, 30, 44)
	local small = 0.4
	local y1 = sh / 2 + 3 + sh * small / 2 -- a neighbour's centre, from the middle
	-- Farthest first, so the active screen lies on top.
	local order = {}
	for i in ipairs(sc.list) do
		order[#order + 1] = i
	end
	table.sort(order, function(a, b)
		return math.abs(a - sc.pos) > math.abs(b - sc.pos)
	end)
	for _, i in ipairs(order) do
		local d = i - sc.pos
		local ad = math.abs(d)
		local s, off
		if ad <= 1 then
			s, off = 1 - (1 - small) * ad, y1 * ad
		else
			s, off = small * math.max(0, 1 - (ad - 1) / 0.6), y1 + (ad - 1) * 8
		end
		if s > 0.03 then
			local sign = d < 0 and -1 or 1
			draw_screen(c, sc, sc.list[i], CX, 50 + sign * off, SW * s, sh * s, s)
		end
	end
	-- The dots, and a pill at the active one.
	local n = #sc.list
	if n >= 2 then
		local gap = math.min(8, 64 / (n - 1))
		local top = 50 - gap * (n - 1) / 2
		for i, e in ipairs(sc.list) do
			c:circle({ x = 90, y = top + (i - 1) * gap, r = 1.5, fill = e.urgent and URGENT or theme.track })
		end
		local y = top + (sc.pos - 1) * gap
		c:rect({ x = 88.4, y = y - 3, w = 3.2, h = 6, radius = 1.6, fill = theme.accent })
	end
	-- A wider tile: the workspace's name and its windows beside it.
	if W > 100 then
		local e = sc.list[math.floor(sc.pos + 0.5)]
		if e then
			local x = 100 + (W - 100) / 2
			local size = math.min(18, (W - 100) * 0.2)
			c:text({ e.title, x = x, y = 42, size = size, bold = true, align = "center", color = theme.text })
			local what = e.count == 0 and "Empty" or (e.count == 1 and "1 window" or (e.count .. " windows"))
			c:text({ what, x = x, y = 42 + size * 1.3, size = size * 0.7, align = "center", color = theme.muted })
		end
	end
end

-- -- updating ------------------------------------------------------------------

local function make_label()
	local e
	for _, list in pairs(M) do
		for _, x in ipairs(list) do
			if x.ws.focused then
				e = x
			end
		end
	end
	if not e then
		local list = M[focused_output() or ""]
		e = list and list[active_index(list)]
	end
	if not e then
		return nil
	end
	local names, seen = {}, {}
	for _, w in ipairs(e.windows) do
		local n = app_name(w.app)
		if not seen[n] and #names < 4 then
			seen[n] = true
			names[#names + 1] = n
		end
	end
	local rest = #names > 0 and table.concat(names, ", ") or "Empty"
	return ws_title(e.ws) .. " · " .. rest
end

local function update()
	flush_timer = nil
	M = build()
	local now = shell.now()
	local changed = false
	for o in pairs(M) do
		local sc = scene_of(o)
		local sig = signature(sc)
		local st = scenes[o]
		if not st then
			scenes[o] = { cur = sc, sig = sig, gen = 1, at = now }
			changed = true
		elseif st.sig ~= sig then
			-- From where the last change has got to, if it still runs.
			local p = (now - st.at) * 1000 / DUR
			local start = (st.prev and p < 1) and lerp(st.prev, st.cur, ease(math.max(p, 0))) or st.cur
			st.prev, st.cur, st.sig, st.at, st.gen = start, sc, sig, now, st.gen + 1
			changed = true
		end
	end
	for o in pairs(scenes) do
		if not M[o] then
			scenes[o] = nil
			changed = true
		end
	end
	local l = make_label()
	if l ~= label_text then
		label_text = l
		changed = true
	end
	if changed or popup_open then
		shell.redraw()
	end
end

-- Update once what the adapter says now has been said (a line can say
-- several things, and a burst of lines comes at once).
local function soon()
	heard = true
	if not flush_timer then
		flush_timer = shell.timer(0, update)
	end
end

-- -- what the adapter tells ------------------------------------------------------

local S = {}

function S:outputs(list)
	outputs = {}
	for _, o in ipairs(type(list) == "table" and list or {}) do
		local name, w, h = str(o.name), num(o.w), num(o.h)
		if name and w and h and w > 0 and h > 0 then
			outputs[name] = { w = w, h = h }
		end
	end
	soon()
end

function S:workspaces(list)
	spaces = {}
	for _, ws in ipairs(type(list) == "table" and list or {}) do
		if type(ws) == "table" and str(ws.id) then
			ws.id = str(ws.id)
			ws.output = str(ws.output) or ""
			ws.active, ws.focused, ws.urgent = ws.active == true, ws.focused == true, ws.urgent == true
			spaces[#spaces + 1] = ws
		end
	end
	soon()
end

function S:windows(list)
	wins = {}
	for _, w in ipairs(type(list) == "table" and list or {}) do
		if type(w) == "table" and str(w.id) and str(w.workspace) then
			w.id, w.workspace = str(w.id), str(w.workspace)
			w.app = type(w.app) == "string" and w.app ~= "" and w.app or nil
			wins[#wins + 1] = w
		end
	end
	soon()
end

-- -- actions -------------------------------------------------------------------

-- Run an argv, or a list of argvs one after the other.
local function run(cmd)
	if type(cmd) ~= "table" and type(cmd) ~= "string" then
		return
	end
	local seq = (type(cmd) == "table" and type(cmd[1]) == "table") and cmd or { cmd }
	local i = 0
	local function step()
		i = i + 1
		if seq[i] then
			local ok, err = pcall(shell.spawn, seq[i], { on_exit = step })
			if not ok then
				warn("run:" .. tostring(err), tostring(err))
			end
		end
	end
	step()
end

-- What the adapter's `name` says to run for these arguments.
local function ask(name, ...)
	if not adapter or type(adapter[name]) ~= "function" then
		return nil
	end
	local ok, cmd = pcall(adapter[name], ...)
	if not ok then
		warn(name .. ":" .. tostring(cmd), "adapter: " .. tostring(cmd))
		return nil
	end
	return cmd
end

local function switch(ws)
	if not ws then
		return
	end
	run(ask("switch", ws))
	-- Show it at once; the stream says so soon after.
	for _, other in ipairs(spaces) do
		if other.output == ws.output then
			other.active = other == ws
		end
		other.focused = other == ws
	end
	update()
end

local function focus(w)
	run(ask("focus", w))
end

-- Scroll the strip of `o`'s active workspace, focusing it first.
local function pan(o, dir)
	local list = M[o]
	if not list then
		return
	end
	local e = list[active_index(list)]
	local cmd = ask("scroll", dir, e.ws)
	if not cmd then
		return
	end
	if not e.ws.focused then
		local first = ask("switch", e.ws)
		if first then
			local seq = {}
			for _, c in ipairs(type(first[1]) == "table" and first or { first }) do
				seq[#seq + 1] = c
			end
			for _, c in ipairs(type(cmd[1]) == "table" and cmd or { cmd }) do
				seq[#seq + 1] = c
			end
			cmd = seq
		end
	end
	run(cmd)
end

-- -- adapters ------------------------------------------------------------------

local function umbriel()
	local origin = {} -- output -> { x =, y = }
	local ws_output = {} -- workspace -> output
	local raw = {} -- the windows as umbriel said them

	local function windows(s)
		local list = {}
		for _, w in ipairs(raw) do
			local ws = str(w.workspace)
			-- In no workspace: a hidden scratchpad. A hidden tab: its group's
			-- visible tab stands for it.
			if ws and not w.tab_hidden then
				local o = origin[ws_output[ws] or w.output] or { x = 0, y = 0 }
				list[#list + 1] = {
					id = w.id,
					app = w.app_id,
					title = w.title,
					workspace = ws,
					x = num(w.x) and w.x - o.x,
					y = num(w.y) and w.y - o.y,
					w = w.w,
					h = w.h,
					floating = w.floating == true,
					focused = w.focused == true, -- the workspace's focus
					urgent = w.urgent == true,
					hidden = w.minimized == true,
				}
			end
		end
		s:windows(list)
	end

	return {
		command = { "umbriel", "subscribe", "outputs,workspaces,windows" },
		line = function(line, s)
			local ok, e = pcall(shell.json.decode, line)
			if not ok or type(e) ~= "table" or type(e.data) ~= "table" then
				return
			end
			if e.event == "outputs" then
				origin = {}
				local list = {}
				for _, o in ipairs(e.data) do
					if type(o.name) == "string" and o.enabled ~= false then
						local pos, size = o.position or {}, o.logical_size or {}
						origin[o.name] = { x = num(pos.x) or 0, y = num(pos.y) or 0 }
						list[#list + 1] = { name = o.name, w = size.width, h = size.height }
					end
				end
				s:outputs(list)
				windows(s)
			elseif e.event == "workspaces" then
				ws_output = {}
				local list = {}
				for _, w in ipairs(e.data) do
					ws_output[w.id] = w.output
					list[#list + 1] = {
						id = w.id,
						output = w.output,
						index = w.index,
						name = w.named and w.name or nil,
						active = w.active,
						focused = w.focused,
						urgent = w.urgent,
					}
				end
				s:workspaces(list)
				windows(s)
			elseif e.event == "windows" then
				raw = e.data
				windows(s)
			end
		end,
		switch = function(ws)
			return { "umbriel", "msg", "workspace-switch", tostring(ws.index), "--output", ws.output }
		end,
		focus = function(w)
			return { "umbriel", "msg", "window-focus", w.id }
		end,
		scroll = function(dir)
			return { "umbriel", "msg", "layout-scroll-" .. dir }
		end,
		last = function()
			return { "umbriel", "msg", "workspace-focus-last" }
		end,
	}
end

local function niri()
	local GAP = 16 -- between columns, when niri doesn't say where tiles are
	local wss, raw, sizes = {}, {}, {} -- by ID; output -> { w =, h = }
	local offsets = {} -- workspace -> the view's guessed scroll
	local asking, asked = false, nil -- a query runs; when the last began

	local push

	-- niri's event stream has no outputs: ask for their sizes.
	local function ask_outputs(s)
		-- At most every 5 s: an output niri doesn't list stays unknown.
		if asking or (asked and shell.now() - asked < 5) then
			return
		end
		asking, asked = true, shell.now()
		local buf = {}
		shell.spawn({ "niri", "msg", "-j", "outputs" }, {
			on_line = function(l)
				buf[#buf + 1] = l
			end,
			on_exit = function()
				asking = false
				local ok, t = pcall(shell.json.decode, table.concat(buf, "\n"))
				if ok and type(t) == "table" then
					sizes = {}
					for name, o in pairs(t) do
						local l = type(o) == "table" and o.logical
						if type(l) == "table" then
							sizes[name] = { w = l.width, h = l.height }
						end
					end
					push(s)
				end
			end,
		})
	end

	push = function(s)
		local list, outs = {}, {}
		for _, w in pairs(wss) do
			list[#list + 1] = {
				id = w.id,
				output = w.output,
				index = w.idx,
				name = w.name,
				active = w.is_active,
				focused = w.is_focused,
				urgent = w.is_urgent,
				active_window = w.active_window_id,
			}
			if w.output and not sizes[w.output] then
				ask_outputs(s)
			end
		end
		for name, o in pairs(sizes) do
			outs[#outs + 1] = { name = name, w = o.w, h = o.h }
		end
		s:outputs(outs)
		s:workspaces(list)
		-- Tiles niri doesn't place, by workspace and column.
		local columns = {}
		local out = {}
		for _, w in pairs(raw) do
			local L = type(w.layout) == "table" and w.layout or {}
			local ws = wss[w.workspace_id]
			local size = type(L.tile_size) == "table" and L.tile_size or {}
			local item = {
				id = w.id,
				app = w.app_id,
				title = w.title,
				workspace = w.workspace_id,
				floating = w.is_floating == true,
				focused = ws ~= nil and ws.active_window_id == w.id,
				urgent = w.is_urgent == true,
				w = num(size[1]),
				h = num(size[2]),
			}
			local at = L.tile_pos_in_workspace_view
			local pos = L.pos_in_scrolling_layout
			if type(at) == "table" then
				item.x, item.y = num(at[1]), num(at[2])
			elseif type(pos) == "table" and ws then
				local cols = columns[ws.id] or {}
				columns[ws.id] = cols
				local col = cols[pos[1]] or { tiles = {} }
				cols[pos[1]] = col
				col.tiles[#col.tiles + 1] = { row = pos[2], item = item }
			end
			out[#out + 1] = item
		end
		for id, cols in pairs(columns) do
			local idx = {}
			for i in pairs(cols) do
				idx[#idx + 1] = i
			end
			table.sort(idx)
			local x, focus_l, focus_r = GAP, nil, nil
			local ws = wss[id]
			for _, i in ipairs(idx) do
				local col = cols[i]
				table.sort(col.tiles, function(a, b)
					return a.row < b.row
				end)
				local width, y = 0, GAP
				for _, t in ipairs(col.tiles) do
					t.item.x, t.item.y = x, y
					y = y + (t.item.h or 0) + GAP
					width = math.max(width, t.item.w or 0)
					if t.item.focused then
						focus_l, focus_r = x, x + (t.item.w or 0)
					end
				end
				x = x + width + GAP
			end
			-- Keep the active column in the view, moving it as little as
			-- needed, as niri does.
			local view = sizes[ws.output] or { w = 1920 }
			local off = offsets[id] or 0
			if focus_l then
				if focus_l - GAP < off then
					off = focus_l - GAP
				elseif focus_r + GAP > off + view.w then
					off = focus_r + GAP - view.w
				end
			end
			offsets[id] = off
			for _, col in pairs(cols) do
				for _, t in ipairs(col.tiles) do
					t.item.x = t.item.x - off
				end
			end
		end
		s:windows(out)
	end

	return {
		command = { "niri", "msg", "-j", "event-stream" },
		line = function(line, s)
			local ok, e = pcall(shell.json.decode, line)
			if not ok or type(e) ~= "table" then
				return
			end
			local k, v = next(e)
			if type(v) ~= "table" then
				return
			end
			if k == "WorkspacesChanged" then
				wss = {}
				for _, w in ipairs(v.workspaces or {}) do
					wss[w.id] = w
				end
			elseif k == "WorkspaceActivated" then
				local t = wss[v.id]
				if not t then
					return
				end
				for _, w in pairs(wss) do
					if w.output == t.output then
						w.is_active = w.id == v.id
					end
					if v.focused then
						w.is_focused = w.id == v.id
					end
				end
			elseif k == "WorkspaceActiveWindowChanged" then
				local t = wss[v.workspace_id]
				if t then
					t.active_window_id = v.active_window_id
				end
			elseif k == "WorkspaceUrgencyChanged" then
				local t = wss[v.id]
				if t then
					t.is_urgent = v.urgent
				end
			elseif k == "WindowsChanged" then
				raw = {}
				for _, w in ipairs(v.windows or {}) do
					raw[w.id] = w
				end
			elseif k == "WindowOpenedOrChanged" and type(v.window) == "table" then
				raw[v.window.id] = v.window
			elseif k == "WindowClosed" then
				raw[v.id] = nil
			elseif k == "WindowUrgencyChanged" then
				local w = raw[v.id]
				if w then
					w.is_urgent = v.urgent
				end
			elseif k == "WindowLayoutsChanged" then
				for _, pair in ipairs(v.changes or {}) do
					local w = type(pair) == "table" and raw[pair[1]]
					if w then
						w.layout = pair[2]
					end
				end
			else
				return
			end
			push(s)
		end,
		switch = function(ws)
			if ws.active_window then
				return { "niri", "msg", "action", "focus-window", "--id", tostring(ws.active_window) }
			end
			return {
				{ "niri", "msg", "action", "focus-monitor", ws.output },
				{ "niri", "msg", "action", "focus-workspace", ws.name or tostring(ws.index) },
			}
		end,
		focus = function(w)
			return { "niri", "msg", "action", "focus-window", "--id", w.id }
		end,
		scroll = function(dir)
			return { "niri", "msg", "action", "focus-column-" .. dir }
		end,
		last = function()
			return { "niri", "msg", "action", "focus-workspace-previous" }
		end,
	}
end

local BUILTIN = { umbriel = umbriel, niri = niri }

-- -- the stream ------------------------------------------------------------------

local gen = 0 -- the stream's generation: an older one's exit is no news
local proc, restart, started
local backoff = 0
local start

local function forget()
	outputs, spaces, wins = {}, {}, {}
	update()
end

local function stopped(why)
	proc = nil
	local ran = started and shell.now() - started or 0
	backoff = (backoff == 0 or ran >= STABLE) and FIRST or math.min(backoff * 2, LAST)
	warn("stopped:" .. why, why .. "; restarting in " .. backoff .. " s")
	restart = shell.timer(backoff * 1000, start)
end

start = function()
	restart = nil
	gen = gen + 1
	local mine = gen
	started = shell.now()
	local ok, handle = pcall(shell.spawn, command_opt or adapter.command, {
		on_line = function(line)
			if mine ~= gen then
				return
			end
			local fine, err = pcall(adapter.line, line, S)
			if not fine then
				warn("line:" .. tostring(err), "adapter: " .. tostring(err))
			end
		end,
		on_exit = function(code)
			if mine == gen then
				stopped("the event stream exited" .. (code and " (" .. code .. ")" or ""))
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

-- The file of the adapter `name`: the module `workspaces.<name>` along
-- the search path, else `<name>`; or nil and why not.
local function find_adapter(name)
	if name:find("[/~]") or name:find("%.lua$") then
		return nil,
			"adapter = " .. string.format("%q", name)
				.. ": adapters are module names now: put the file on the plugin search path"
				.. " (~/.config/wl-shell/plugins/) and name it without `.lua`"
	end
	local path = not name:find(".", 1, true) and shell.searchpath("workspaces." .. name)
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

local function detect()
	if os.getenv("UMBRIEL_SOCKET") then
		return "umbriel"
	end
	if os.getenv("NIRI_SOCKET") then
		return "niri"
	end
	local desktop = (os.getenv("XDG_CURRENT_DESKTOP") or ""):lower()
	for name in pairs(BUILTIN) do
		if desktop:find(name, 1, true) then
			return name
		end
	end
end

function P.setup(opts)
	if opts.wheel == "columns" or opts.wheel == "workspaces" then
		wheel = opts.wheel
	end
	wrap = opts.wrap == true
	local span = (opts.span == "wide" or opts.span == "extra-wide") and opts.span or "normal"
	shell.span({ horizontal = span, vertical = "normal" })
	if type(opts.command) == "string" or type(opts.command) == "table" then
		command_opt = opts.command
	end
	if type(opts.adapter) == "string" then
		adapter_path, problem = find_adapter(opts.adapter)
		if not adapter_path then
			print(problem)
			return
		end
		adapter, problem = load_adapter(adapter_path)
		shell.watch(adapter_path, function()
			local m, err = load_adapter(adapter_path)
			if not m then
				return print(err)
			end
			adapter, problem = m, nil
			rerun()
		end)
		if not adapter then
			print(problem)
			return
		end
	else
		local name = opts.compositor
		if name == nil or name == "auto" then
			name = detect()
		end
		if not BUILTIN[name] then
			problem = name and ("No workspaces for " .. tostring(name) .. ": set `adapter`")
				or "Unknown compositor: set `compositor` or `adapter`"
			print(problem)
			return
		end
		adapter = BUILTIN[name]()
	end
	start()
end

-- -- hooks ---------------------------------------------------------------------

function P.icon(tile)
	local o = pick(tile.output)
	local st = o and scenes[o]
	if not st then
		return nil -- the placeholder
	end
	local W = tile.span == "wide" and 150 or (tile.span == "extra-wide" and 200 or 100)
	local a, b = st.prev, st.cur
	-- Always animated, even before any change: the host shows a canvas's
	-- frames on a layer of its own, and holds the old one's there until a
	-- change's new frames are painted; a still one would go blank.
	return ui.canvas({
		key = "ws:" .. o .. ":" .. st.gen,
		viewbox = { W, 100 },
		frames = a and FRAMES or 2,
		value = 1,
		from = a and 0 or nil, -- a new key: plays the change once
		transition = a and DUR or nil,
		easing = "linear",
		draw = function(c, t)
			draw_tile(c, lerp(a, b, ease(t or 1)), W)
		end,
	})
end

function P.label()
	return label_text or (problem and "Workspaces: " .. problem) or nil
end

-- -- the popup ------------------------------------------------------------------

-- Each card's view is VIEW_W wide (less on a tall monitor, to stay within
-- MAX_H), with PEEK of the strip beside it on either side. The peek takes
-- the place of the card's side padding: the view lines up with the card's
-- title, and the strip runs out to the card's edges.
local VIEW_W, MAX_H = 200, 150
local PEEK = 14 -- px of the strip shown on each side of the view
local MAP_W = VIEW_W + 2 * PEEK
local BORDER = 2 -- the card's outline
local PAD = 8 -- around the list
local POPUP_W = MAP_W + 2 * BORDER + 2 * PAD

-- How far the map of each workspace is panned along its strip, in the
-- monitor's pixels (by ID; the wheel sideways over a card), and how far
-- it can go: { lo, hi, step }. Back to the view each time the popup opens.
local pans, pan_range = {}, {}

-- Workspace `e`'s view, scaled to fit the map, with a peek at the strip on
-- either side of it; the wheel sideways pans it along the strip. Each
-- window on it is a button that focuses it.
local function strip_map(e, o)
	local view = view_of(o)
	local l, r = 0, view.w
	local placed = {}
	local n = 0
	for _, w in ipairs(e.windows) do
		if not w.hidden and n < MAX_WINDOWS then
			n = n + 1
			local x, y, ww, hh = rect_of(w, n, view)
			placed[n] = {
				x = x,
				y = y,
				w = ww,
				h = hh,
				app = w.app,
				win = w,
				focused = w.focused,
				urgent = w.urgent,
				floating = w.floating,
			}
			if not w.floating then
				l, r = math.min(l, x), math.max(r, x + ww)
			end
		end
	end
	table.sort(placed, function(a, b)
		local ka = (a.floating and 2 or 0) + (a.focused and 1 or 0)
		local kb = (b.floating and 2 or 0) + (b.focused and 1 or 0)
		return ka < kb
	end)
	-- Scaled to the view, not the strip: a lone window fills the map, and
	-- every card's view lines up with the others' and with its title. The
	-- map is always MAP_W wide; a tall monitor's narrower view is centred.
	local f = math.min(MAX_H / view.h, VIEW_W / view.w)
	local W, H = MAP_W, view.h * f
	local side = (MAP_W - view.w * f) / 2 -- the view's left edge on the map
	-- Panned this far along the strip, within it.
	local lo, hi = math.min(0, l), math.max(0, r - view.w)
	pan_range[e.ws.id] = { lo, hi, view.w / 2 }
	local pan = clamp(pans[e.ws.id] or 0, lo, hi)
	pans[e.ws.id] = pan ~= 0 and pan or nil
	-- The part of the strip shown: the panned view and what is beside it.
	local x_lo = side + math.max((l - pan) * f, -side)
	local x_hi = side + math.min((r - pan) * f, view.w * f + side)
	local wider = r - l > view.w + 2
	-- The view on the map, as much of it as is shown.
	local v_lo = clamp(side - pan * f, x_lo, x_hi)
	local v_hi = clamp(side + (view.w - pan) * f, x_lo, x_hi)
	-- Each tile's rect on the map, cut off at the ends of what is shown.
	for _, p in ipairs(placed) do
		local x0 = clamp(side + (p.x - pan) * f + 1, x_lo, x_hi)
		local x1 = clamp(side + (p.x + p.w - pan) * f - 1, x_lo, x_hi)
		local y0 = clamp(clamp(p.y, 0, view.h) * f + 1, 0, H)
		local y1 = clamp(y0 + math.min(p.h, view.h) * f - 2, 0, H)
		p.rect = { x = x0, y = y0, w = x1 - x0, h = y1 - y0 }
	end
	local layers = {
		align = "top-left",
		width = W,
		height = H,
		ui.canvas({
			width = W,
			height = H,
			viewbox = { W, H },
			draw = function(c)
				c:rect({ x = x_lo, y = 0, w = x_hi - x_lo, h = H, radius = 6, fill = theme.inset })
				if wider and v_hi - v_lo > 1 then -- the view's part of the strip, lit
					c:rect({ x = v_lo, y = 0, w = v_hi - v_lo, h = H, radius = 6, fill = theme.track })
				end
				for _, p in ipairs(placed) do
					local q = p.rect
					if q.w > 1 and q.h > 1 then
						c:rect({
							x = q.x,
							y = q.y,
							w = q.w,
							h = q.h,
							radius = math.min(4, q.w / 3, q.h / 3),
							fill = theme.card,
							-- Accent is the focused workspace's card alone; the
							-- focused window gets the text grey, the view muted.
							stroke = p.urgent and URGENT or (p.focused and theme.text or theme.border),
							width = p.focused and 1.5 or 1,
						})
						local size = math.min(q.w, q.h, 32) * 0.7
						if size >= 6 and p.app then
							c:image({
								app = p.app,
								x = q.x + (q.w - size) / 2,
								y = q.y + (q.h - size) / 2,
								w = size,
								h = size,
							})
						end
					end
				end
				if wider and v_hi - v_lo > 1.5 then -- the view, on a strip wider than it
					c:rect({
						x = v_lo + 0.75,
						y = 0.75,
						w = v_hi - v_lo - 1.5,
						h = H - 1.5,
						radius = 6,
						stroke = theme.muted,
						width = 1.5,
					})
				end
			end,
		}),
	}
	for _, p in ipairs(placed) do
		local q = p.rect
		if q.w > 1 and q.h > 1 then
			local w = p.win
			layers[#layers + 1] = ui.col({
				align = "start",
				padding = { top = q.y, left = q.x },
				ui.button({
					key = "w:" .. w.id,
					variant = "plain",
					padding = 0,
					width = q.w,
					height = q.h,
					radius = math.min(4, q.w / 3, q.h / 3),
					tooltip = (type(w.title) == "string" and w.title ~= "") and w.title or app_name(w.app),
					on_click = function()
						focus(w)
					end,
				}),
			})
		end
	end
	return ui.stack(layers)
end

local function card(e, o)
	local ws = e.ws
	local map = strip_map(e, o)
	local count = #e.windows
	local head = {
		align = "center",
		gap = 6,
		-- Inset as far as the view, so the title lines up with it.
		padding = { 0, PEEK },
		ui.text({ ws_title(ws), weight = "bold", max_lines = 1 }),
		ws.urgent and ui.box({ width = 8, height = 8, radius = 4, background = URGENT }) or nil,
		ui.spacer({}),
	}
	local what = count == 0 and "Empty" or (count == 1 and "1 window" or count .. " windows")
	-- Every card is as tall as the next, so the scroll area, which snaps
	-- to them, shows whole ones wherever it stops.
	head[#head + 1] = ui.text({ what, style = "caption", max_lines = 1 })
	-- Every card on an output is as tall as the next: the map's height
	-- follows only the monitor's shape.
	local body = {
		gap = 6,
		width = MAP_W,
		ui.row(head),
		map,
	}
	-- A box with a click rather than a button: a button lights up under the
	-- pointer, and would flicker as the pointer crosses the window tiles.
	return ui.box({
		key = "ws:" .. ws.id,
		-- No side padding: the map's peek at the strip runs out to the edges.
		padding = { top = 8, bottom = 12, left = 0, right = 0 },
		radius = 8,
		background = not ws.active and theme.card or nil,
		-- The one with the focus is outlined; the others shown now are plain.
		-- Each has a border, so the outline doesn't make one taller.
		border = { width = BORDER, color = ws.focused and theme.accent or "transparent" },
		-- The list follows the focus to it.
		reveal = ws.focused == true,
		on_click = function()
			switch(ws)
		end,
		-- Sideways, the wheel pans the map along the strip.
		on_scroll = function(dir)
			local range = pan_range[ws.id]
			if not range or (dir ~= "left" and dir ~= "right") then
				return
			end
			local lo, hi, step = range[1], range[2], range[3]
			local at = clamp(pans[ws.id] or 0, lo, hi)
			local to = clamp(at + (dir == "right" and step or -step), lo, hi)
			if to ~= at then
				pans[ws.id] = to
				shell.redraw()
			end
		end,
		ui.col(body),
	})
end

function P.popup()
	if problem then
		return ui.col({ padding = 16, width = POPUP_W, ui.text({ problem, style = "muted" }) })
	end
	if not heard then
		return ui.col({ padding = 16, width = POPUP_W, ui.text({ "Waiting for the compositor…", style = "muted" }) })
	end
	-- The workspaces of the dock's output, the one the popup opened on.
	local o = pick(popup_output)
	-- Each card a child of the scroll area, which snaps to them.
	local list = { key = "list", snap = true, max_height = 520, gap = 6 }
	for _, e in ipairs(o and M[o] or {}) do
		list[#list + 1] = card(e, o)
	end
	if #list == 0 then
		list[#list + 1] = ui.text({ "No workspaces", style = "muted" })
	end
	return ui.col({
		padding = PAD,
		width = POPUP_W,
		ui.scroll(list),
	})
end

function P.on_open(output)
	popup_open = true
	popup_output = output
	pans = {}
end

function P.on_close()
	popup_open = false
	popup_output = nil
	pans = {}
end

function P.on_click(button)
	if button == "middle" then
		run(ask("last"))
	end
end

function P.on_scroll(dir, output)
	if wheel == "columns" then
		dir = ({ up = "left", down = "right", left = "up", right = "down" })[dir]
	end
	local o = pick(output)
	if not o then
		return
	end
	if dir == "left" or dir == "right" then
		return pan(o, dir)
	end
	local list = M[o]
	local j = active_index(list) + (dir == "down" and 1 or -1)
	if wrap then
		j = (j - 1) % #list + 1
	end
	if list[j] then
		switch(list[j].ws)
	end
end

return P
