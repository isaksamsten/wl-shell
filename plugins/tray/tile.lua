-- tray.tile: the `@tray` tile (the shelf) and an app's badge, on canvases.
--
--   local tile = require("tray.tile")
--   tile.shelf(t, model)   -- the icon tree for tile `t` (P.icon's argument)
--   tile.badge(it)         -- an app's icon with `it`'s in a disc
--
-- `model`: `state` (`"ready"`, `"waiting"` or `"off"`), `shown` (the items
-- in the well, in order), `dots` (one per item, passive and hidden ones
-- too: `"active"`, `"passive"` or `"attention"`), `label` (the first
-- labelled item's text, for an extra-wide tile) and `critical(it)`
-- (whether its attention dot is red).
--
-- The shelf is one canvas with a stable key, a value canvas, so old frames
-- show while new ones paint. Its `t` carries two motions: a change of
-- what is in the well (items sliding to their cells, 350 ms; one that
-- starts needing attention hops out and lands, 600 ms) between two rests,
-- 0 and 0.5, and `hover = 1` above (the icons rise, the highlight
-- brightens). Once a change has played, the frames are drawn again at
-- rest, so hovering from either rest only rises.

local ui, theme = shell.ui, shell.theme

local T = {}

T.KEY = "tray:tile"
T.FRAMES = 48
T.SLIDE, T.HOP = 350, 600
-- The well, dark in both themes, and what is drawn on it.
T.WELL = "#00000059"
T.INK = "#f6f5f4"
T.RED = "#e01b24"
T.DISCS = { "#3584e4", "#2ec27e", "#e5a50a", "#c061cb", "#ff7800", "#986a44", "#1c71d8", "#e01b24" }
-- Ledge dots before they become one capsule with the count.
T.DOTS = 8

-- What the well showed and shows now, the rests between, and the hop:
-- one for each mode (a side dock's square tile holds other items than a
-- bottom dock's extra-wide one, and each moves on its own).
local states = {}

local function state(mode)
	if not states[mode] then
		states[mode] = {
			from = nil,
			to = nil,
			r_old = 0.5,
			rest = 0.5,
			settled = true,
			dur = T.SLIDE,
			at = 0,
			hop = nil,
			event = 0,
			sig = nil,
			attn = {},
		}
	end
	return states[mode]
end

local function clamp(v, lo, hi)
	return math.max(lo, math.min(hi, v))
end

-- The dock's `in-out` easing.
local function ease(p)
	p = clamp(p, 0, 1)
	if p < 0.5 then
		return 4 * p * p * p
	end
	local q = -2 * p + 2
	return 1 - q * q * q / 2
end

local function hash(s)
	local h = 5381
	for i = 1, #s do
		h = (h * 33 + s:byte(i)) % 2147483647
	end
	return h
end

local function white(a)
	return string.format("#ffffff%02x", math.floor(clamp(a, 0, 1) * 255 + 0.5))
end

-- The hop at `u` (0 to 1): how high the icon is, and how squashed (0 to 1).
function T.hop(u)
	local function bump(at, width)
		return math.max(0, 1 - math.abs(u - at) / width)
	end
	local h
	if u < 0.36 then
		local f = u / 0.36
		h = 12 * (1 - (1 - f) * (1 - f))
	elseif u < 0.6 then
		local f = (u - 0.36) / 0.24
		h = 12 * (1 - f * f)
	elseif u < 0.84 then
		h = 3 * math.sin(math.pi * (u - 0.6) / 0.24)
	else
		h = 0
	end
	return h, bump(0.6, 0.07) + 0.4 * bump(0.84, 0.05)
end

-- -- drawing an icon --------------------------------------------------------

-- `ic` (from tray.sni) centred at (`x`, `y`), `s` square.
function T.image(c, ic, x, y, s, opacity)
	local box = { x = x - s / 2, y = y - s / 2, w = s, h = s, opacity = opacity or 1 }
	if ic.pixels then
		box.pixels = ic.pixels
	elseif ic.src then
		box.src = ic.src
	else
		box.icon = ic.icon
		-- Tray icons are made for dark panels.
		if ic.symbolic then
			box.color = T.INK
		end
	end
	c:image(box)
end

-- A letter disc for an item without an icon.
function T.letter(c, name, x, y, s, opacity)
	name = (name and name ~= "") and name or "?"
	local disc = T.DISCS[hash(name:lower()) % #T.DISCS + 1]
	local a = clamp(opacity or 1, 0, 1)
	c:circle({ x = x, y = y, r = s / 2, fill = disc .. string.format("%02x", math.floor(a * 255 + 0.5)) })
	local letter = name:match("[%w\128-\255][\128-\191]*") or "?"
	c:text({ letter:upper(), x = x, y = y, size = s * 0.55, bold = true, align = "center", color = white(a) })
end

-- Item `it` in its cell, `s` square at (`x`, `y`); lit for attention.
function T.item(c, it, x, y, s, opacity, critical)
	local asks = it.status == "NeedsAttention"
	local ic = asks and it.attention or it.icon
	if ic then
		T.image(c, ic, x, y, s, opacity)
	else
		T.letter(c, it.title ~= "" and it.title or it.id, x, y, s, opacity)
	end
	if it.overlay then
		local o = s * 0.45
		T.image(c, it.overlay, x + s / 2 - o / 2, y + s / 2 - o / 2, o, opacity)
	end
	if asks then
		local r = math.max(3.5, s * 0.15)
		c:circle({
			x = x + s / 2 - r * 0.6,
			y = y - s / 2 + r * 0.6,
			r = r,
			fill = critical and T.RED or theme.accent,
			stroke = theme.surface,
			width = 1.5,
		})
	end
end

-- -- where things are ---------------------------------------------------------

-- What the well holds, without its places: the items' keys in order,
-- how many more there are than show, and which ask for attention.
local function contents(model, cap)
	local out = { order = {}, items = {}, more = 0, attn = {} }
	local n = #model.shown
	local fit = n > cap and cap - 1 or n
	for i = 1, fit do
		local it = model.shown[i]
		out.order[#out.order + 1] = it.key
		out.items[it.key] = it
		if it.status == "NeedsAttention" then
			out.attn[it.key] = true
		end
	end
	out.more = n - fit
	return out
end

-- The cells of the well for `count` cells (items and the chip), in a
-- tile `w` wide, as `{ x, y, s }` centres.
function T.cells(count, w, mode, labelled)
	local cx, cy = w / 2, 43
	local out = {}
	if mode == "normal" then
		if count == 1 then
			out[1] = { cx, cy, 40 }
		elseif count == 2 then
			out = { { cx - 17, cy, 30 }, { cx + 17, cy, 30 } }
		elseif count >= 3 then
			out = {
				{ cx - 15, cy - 15, 26 },
				{ cx + 15, cy - 15, 26 },
				{ cx - 15, cy + 15, 26 },
				{ cx + 15, cy + 15, 26 },
			}
			for i = count + 1, 4 do
				out[i] = nil
			end
		end
		return out
	end
	-- A row: of 3 (wide), of 5 (extra-wide; 3 with a label after it).
	local size, step = 30, 38
	if mode == "extra-wide" then
		size, step = 26, 33
	end
	local x0
	if labelled then
		x0 = 12 + 8 + size / 2
	else
		x0 = cx - (count - 1) * step / 2
	end
	for i = 1, count do
		out[i] = { x0 + (i - 1) * step, cy, size }
	end
	return out
end

-- The most cells the well has.
local function capacity(mode, labelled)
	if mode == "normal" then
		return 4
	elseif mode == "wide" or labelled then
		return 3
	end
	return 5
end

-- Where each item of `w` goes: by key, `{ x, y, s }`; and the chip's.
local function places(well, width, mode, labelled)
	local count = #well.order + (well.more > 0 and 1 or 0)
	local cells = T.cells(count, width, mode, labelled)
	local out = {}
	for i, key in ipairs(well.order) do
		out[key] = cells[i]
	end
	return out, well.more > 0 and cells[count] or nil
end

-- -- the shelf ------------------------------------------------------------------

local function slab(c, w)
	c:rect({ x = 4, y = 4, w = w - 8, h = 92, radius = 24, fill = theme.surface, stroke = theme.border })
end

local function well(c, w, rise, muted)
	c:rect({ x = 12, y = 12, w = w - 24, h = 62, radius = 14, fill = muted and theme.track or T.WELL })
	if not muted then
		-- A highlight along its top, inside; brighter under the pointer.
		c:line({ x1 = 24, y1 = 13, x2 = w - 24, y2 = 13, stroke = white(0.12 + 0.18 * rise), width = 1, cap = "round" })
	end
end

-- The ledge: a dot per item, or past `T.DOTS` a capsule with the count;
-- `lit` (while waiting) lights one dot of three in turn.
local function ledge(c, w, dots, lit)
	local y = 85
	if lit then
		for i = 1, 3 do
			c:circle({ x = w / 2 + (i - 2) * 8, y = y, r = 2.5, fill = i == lit and theme.accent or theme.track })
		end
		return
	end
	if #dots > T.DOTS then
		local attention = false
		for _, d in ipairs(dots) do
			attention = attention or d == "attention"
		end
		c:rect({
			x = w / 2 - 14,
			y = y - 5.5,
			w = 28,
			h = 11,
			radius = 5.5,
			fill = attention and theme.accent or theme.track,
		})
		c:text({
			tostring(#dots),
			x = w / 2,
			y = y,
			size = 8,
			bold = true,
			align = "center",
			color = attention and theme.accent_text or theme.text,
		})
		return
	end
	for i, d in ipairs(dots) do
		local ink = d == "attention" and theme.accent or d == "active" and theme.text or theme.track
		c:circle({ x = w / 2 + (i - (#dots + 1) / 2) * 8, y = y, r = 2.5, fill = ink })
	end
end

-- The `+n` chip, as the card stack's; theme colors take no alpha, so it
-- grows in and out instead of fading.
local function chip(c, at, more, opacity)
	local a = clamp(opacity or 1, 0, 1)
	if not at or more <= 0 or a <= 0.05 then
		return
	end
	local r = at[3] * 0.42 * (0.5 + 0.5 * a)
	c:circle({ x = at[1], y = at[2], r = r, fill = theme.muted })
	c:text({ "+" .. more, x = at[1], y = at[2], size = r * 0.95, bold = true, align = "center", color = theme.surface })
end

-- Three faint squares: an empty well.
local function empty(c, w)
	for i = -1, 1 do
		c:rect({ x = w / 2 + i * 20 - 7, y = 36, w = 14, h = 14, radius = 4, fill = theme.track })
	end
end

local function label_text(c, w, text, after)
	if not text or not after then
		return
	end
	if #text > 18 then
		local cut = 17
		while cut > 0 and (text:byte(cut + 1) or 0) & 0xC0 == 0x80 do
			cut = cut - 1
		end
		text = text:sub(1, cut) .. "…"
	end
	c:text({ text, x = after, y = 43, size = 12, bold = true, align = "start", color = T.INK })
end

-- `draw(c, t)` of the shelf `w` wide.
local function draw(S, model, w, mode)
	local labelled = mode == "extra-wide" and model.label ~= nil
	return function(c, t)
		t = t or S.rest
		slab(c, w)
		local p, rise
		if S.settled then
			p = 1
			rise = S.rest < 1 and clamp((t - S.rest) / (1 - S.rest), 0, 1) or 0
		else
			p = S.rest == S.r_old and 1 or clamp((t - S.r_old) / (S.rest - S.r_old), 0, 1)
			rise = t > 0.5 and clamp((t - 0.5) * 2, 0, 1) or 0
		end
		well(c, w, rise, false)
		local slide = ease(math.min(1, p * S.dur / T.SLIDE))
		local to, to_chip = places(S.to, w, mode, labelled)
		local from, from_chip = to, to_chip
		if S.from and p < 1 then
			from, from_chip = places(S.from, w, mode, labelled)
		end
		local lift = -4 * ease(rise)
		if #S.to.order == 0 and S.to.more == 0 then
			empty(c, w)
		end
		-- Those leaving fade where they were.
		if S.from and p < 1 then
			for _, key in ipairs(S.from.order) do
				if not to[key] then
					local at = from[key]
					T.item(
						c,
						S.from.items[key],
						at[1],
						at[2] + lift,
						at[3],
						1 - slide,
						model.critical(S.from.items[key])
					)
				end
			end
			if from_chip and not to_chip then
				chip(c, from_chip, S.from.more, 1 - slide)
			end
		end
		local last_x
		for _, key in ipairs(S.to.order) do
			local b = to[key]
			local a = from[key]
			local x, y, s, alpha = b[1], b[2], b[3], 1
			if a and a ~= b then
				x, y, s = a[1] + (b[1] - a[1]) * slide, a[2] + (b[2] - a[2]) * slide, a[3] + (b[3] - a[3]) * slide
			elseif not a then
				-- Coming in: grows into its cell.
				s, alpha = s * (0.6 + 0.4 * slide), slide
			end
			local it = S.to.items[key]
			if key == S.hop and p < 1 then
				local h, squash = T.hop(p)
				c:save()
				c:translate(x, y + s / 2 - h + lift)
				c:scale(1 + 0.12 * squash, 1 - 0.15 * squash)
				T.item(c, it, 0, -s / 2, s, alpha, model.critical(it))
				c:restore()
			else
				T.item(c, it, x, y + lift, s, alpha, model.critical(it))
			end
			last_x = math.max(last_x or 0, b[1] + b[3] / 2)
		end
		if to_chip then
			local x, y = to_chip[1], to_chip[2]
			if from_chip and p < 1 then
				x, y = from_chip[1] + (x - from_chip[1]) * slide, from_chip[2] + (y - from_chip[2]) * slide
			end
			chip(c, { x, y + lift, to_chip[3] }, S.to.more, from_chip and 1 or slide)
			last_x = math.max(last_x or 0, to_chip[1] + to_chip[3] / 2)
		end
		if labelled then
			label_text(c, w, model.label, (last_x or 12) + 8)
		end
		ledge(c, w, model.dots)
	end
end

-- A change in what the well holds: a new motion from what shows.
local function track(S, well_now)
	local parts = { tostring(well_now.more) }
	for _, key in ipairs(well_now.order) do
		parts[#parts + 1] = key .. (well_now.attn[key] and "!" or "")
	end
	local sig = table.concat(parts, "\n")
	if sig == S.sig then
		-- The same: the items' tables may be newer.
		S.to.items = well_now.items
		return
	end
	S.sig = sig
	if not S.to then
		-- The first: at rest.
		S.to, S.settled = well_now, true
		S.attn = well_now.attn
		return
	end
	-- One that starts asking for attention hops.
	local hop
	for _, key in ipairs(well_now.order) do
		if well_now.attn[key] and not S.attn[key] then
			hop = key
			break
		end
	end
	S.attn = well_now.attn
	S.from, S.to = S.to, well_now
	S.hop = hop
	S.dur = hop and T.HOP or T.SLIDE
	S.r_old = S.rest
	S.rest = S.rest == 0.5 and 0 or 0.5
	S.settled = false
	S.at = shell.now()
	S.event = S.event + 1
	local event = S.event
	-- Drawn again at rest once it has played.
	shell.timer(S.dur + 80, function()
		if S.event == event then
			S.settled, S.from, S.hop = true, nil, nil
			shell.redraw()
		end
	end)
end

-- The tile's mode from `t`: normal, wide or extra-wide (bottom docks only).
local function mode_of(t)
	if t and t.axis == "horizontal" and (t.span == "wide" or t.span == "extra-wide") and (t.h or 0) > 0 then
		return t.span, math.floor(100 * t.w / t.h + 0.5)
	end
	return "normal", 100
end

function T.shelf(t, model)
	local mode, w = mode_of(t)
	if model.state == "waiting" then
		return ui.canvas({
			viewbox = { w, 100 },
			key = T.KEY,
			frames = 24,
			loop = 1.2,
			draw = function(c, u)
				slab(c, w)
				well(c, w, 0, false)
				empty(c, w)
				ledge(c, w, {}, math.floor((u or 0) * 3) % 3 + 1)
			end,
		})
	end
	if model.state == "off" then
		return ui.canvas({
			viewbox = { w, 100 },
			key = T.KEY,
			draw = function(c)
				slab(c, w)
				well(c, w, 0, true)
				local cx = w / 2
				c:line({
					x1 = cx - 18,
					y1 = 25,
					x2 = cx + 18,
					y2 = 61,
					stroke = theme.surface,
					width = 8,
					cap = "round",
				})
				c:line({ x1 = cx - 18, y1 = 25, x2 = cx + 18, y2 = 61, stroke = theme.muted, width = 4, cap = "round" })
			end,
		})
	end
	-- The places depend on the tile; what is in the well doesn't.
	local labelled = mode == "extra-wide" and model.label ~= nil
	local S = state(mode)
	track(S, contents(model, capacity(mode, labelled)))
	return ui.canvas({
		viewbox = { w, 100 },
		key = T.KEY,
		frames = T.FRAMES,
		value = S.rest,
		hover = 1,
		transition = S.dur,
		easing = "linear",
		draw = draw(S, model, w, mode),
	})
end

-- -- an app's badge -------------------------------------------------------------

-- The app's icon, with `it`'s (its attention icon while it asks) in a
-- dark disc at the bottom-left, about 38% of the tile.
function T.badge(it)
	return ui.stack({
		align = "bottom-left",
		ui.app_icon({}),
		ui.canvas({
			width = "38%",
			height = "38%",
			draw = function(c)
				c:circle({ x = 50, y = 50, r = 47, fill = "#000000b3", stroke = white(0.25), width = 3 })
				T.item(c, it, 50, 50, 62, 1, false)
			end,
		}),
	})
end

return T
