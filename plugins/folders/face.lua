-- folders: the faces of folders and stacks. A pin is a folder with its
-- newest files sticking out of it as papers (their thumbnails, else their
-- type's icon), drawn by one animated canvas: `t` 0 is closed, 0.35
-- hovered (the papers rise and spread a little), 1 open (they rise out
-- and fade as the panel's tiles take over, and the front tips open). A
-- folder in the panel is the same folder, smaller, with plain papers.
--
-- A stack is no folder (it is some of one's files): a pile of its newest
-- files as cards, the newest in front with its count on a badge. Hovered,
-- the cards fan out; opened, they lift off toward the panel.

local ui = shell.ui
local F = {}

-- `hex` ('#rrggbb') at `a` (0-1).
local function alpha(hex, a)
	return hex .. string.format("%02x", math.floor(math.max(0, math.min(1, a)) * 255 + 0.5))
end
F.alpha = alpha

local HOVER = 0.35

-- The folder at `t`, in a 100 x 100 viewbox: `o.color` (a color or a
-- theme name), `o.papers` ({ thumb, icon }, newest first), `o.missing`.
function F.draw(c, t, o)
	t = t or 0
	local hover = math.min(t, HOVER) / HOVER
	local open = math.max(0, t - HOVER) / (1 - HOVER)
	local color = o.missing and "#8a8a8a" or o.color
	local shade = o.missing and 0.3 or 1
	-- The back, with its tab, a little darker.
	c:rect({ x = 8, y = 27, w = 36, h = 14, radius = 4, fill = color })
	c:rect({ x = 8, y = 32, w = 84, h = 58, radius = 7, fill = color })
	c:rect({ x = 8, y = 27, w = 36, h = 14, radius = 4, fill = alpha("#000000", 0.28) })
	c:rect({ x = 8, y = 32, w = 84, h = 58, radius = 7, fill = alpha("#000000", 0.28) })
	-- The papers, the newest on top, rising and spreading.
	local n = #(o.papers or {})
	for i = n, 1, -1 do
		local p = o.papers[i]
		local mid = (n + 1) / 2 - i
		local a = (1 - open) * shade
		if a > 0.01 then
			local w, h = 38, 48
			c:save()
			c:translate(50 + mid * (12 + 7 * hover), 50 - 7 * hover - 32 * open + math.abs(mid) * 2)
			c:rotate(-mid * (0.08 + 0.06 * hover))
			c:rect({ x = -w / 2 + 1, y = -h / 2 + 2, w = w, h = h, radius = 3, fill = alpha("#000000", 0.2 * a) })
			c:rect({ x = -w / 2, y = -h / 2, w = w, h = h, radius = 3, fill = alpha("#ffffff", a) })
			if p.thumb then
				c:image({ src = p.thumb, x = -w / 2 + 3, y = -h / 2 + 3, w = w - 6, h = h - 6, radius = 2, opacity = a })
			elseif p.icon then
				c:image({ icon = p.icon, x = -10, y = -h / 2 + 6, w = 20, h = 20, opacity = a })
			else
				for l = 0, 3 do
					c:line({
						x1 = -w / 2 + 7,
						y1 = -h / 2 + 10 + l * 7,
						x2 = l == 3 and 0 or w / 2 - 7,
						y2 = -h / 2 + 10 + l * 7,
						stroke = alpha("#000000", 0.18 * a),
						width = 2.5,
						cap = "round",
					})
				end
			end
			c:restore()
		end
	end
	-- The front, tipping open.
	local tip = 9 * open
	c:rect({ x = 6 - tip / 3, y = 46 + tip, w = 88 + tip * 2 / 3, h = 44 - tip, radius = 7, fill = color })
	c:rect({ x = 6 - tip / 3, y = 46 + tip, w = 88 + tip * 2 / 3, h = 3, radius = 2, fill = alpha("#ffffff", 0.22) })
	if o.missing then
		c:line({ x1 = 38, y1 = 60, x2 = 62, y2 = 80, stroke = alpha("#ffffff", 0.7), width = 4, cap = "round" })
		c:line({ x1 = 62, y1 = 60, x2 = 38, y2 = 80, stroke = alpha("#ffffff", 0.7), width = 4, cap = "round" })
	end
end

-- A pin's folder, `o.size` big: open (`o.open`), and with a new paper
-- dropping in (`o.fresh`).
function F.pin(o)
	return ui.canvas({
		key = o.key,
		viewbox = { 100, 100 },
		width = o.size,
		height = o.size,
		frames = 60,
		value = o.open and 1 or 0,
		hover = not o.open and HOVER or nil,
		from = o.fresh and HOVER or nil,
		transition = 320,
		draw = function(c, t)
			F.draw(c, t, o)
		end,
	})
end

-- A folder in the panel, `o.size` big, its papers plain: still (the tile
-- around it lights up).
function F.folder(o)
	return ui.canvas({
		viewbox = { 100, 100 },
		width = o.size,
		height = o.size,
		draw = function(c)
			F.draw(c, 0, o)
		end,
	})
end

-- A stack's pile ---------------------------------------------------------------

-- The cards of a pile, the front first: offset and turn at rest.
local PILE = {
	{ dx = 0, dy = 0, a = 0 },
	{ dx = -5, dy = -3, a = -0.09 },
	{ dx = 6, dy = -5, a = 0.11 },
}
local CARD_W, CARD_H, CARD_Y = 54, 66, 56

-- `color` at `a` (0-1): '#rrggbb' and '#rrggbbaa' fade; a theme's name
-- shows until half gone.
local function fade(color, a)
	if type(color) ~= "string" then
		return nil
	end
	if color:match("^#%x%x%x%x%x%x$") then
		return alpha(color, a)
	end
	if color:match("^#%x%x%x%x%x%x%x%x$") then
		return alpha(color:sub(1, 7), tonumber(color:sub(8), 16) / 255 * a)
	end
	return a >= 0.5 and color or nil
end

-- What is on a card at `a`: paper `p`'s picture or icon, else lines.
local function card_face(c, p, w, h, a)
	if p and p.thumb then
		c:image({ src = p.thumb, x = -w / 2 + 3, y = -h / 2 + 3, w = w - 6, h = h - 6, radius = 2, opacity = a })
	elseif p and p.icon then
		c:image({ icon = p.icon, x = -13, y = -13, w = 26, h = 26, opacity = a })
	else
		for l = 0, 4 do
			c:line({
				x1 = -w / 2 + 9,
				y1 = -h / 2 + 13 + l * 8,
				x2 = l == 4 and 0 or w / 2 - 9,
				y2 = -h / 2 + 13 + l * 8,
				stroke = alpha("#000000", 0.16 * a),
				width = 2.5,
				cap = "round",
			})
		end
	end
end

-- The stack at `t`, in a 100 x 100 viewbox: `o.color`, `o.papers` ({
-- thumb, icon }, newest first), `o.count` (its files: the pile's height
-- and the badge), `o.rest` (the files no group took: plain cards, a gray
-- badge), `o.missing`.
function F.draw_stack(c, t, o)
	t = t or 0
	local hover = math.min(t, HOVER) / HOVER
	local open = math.max(0, t - HOVER) / (1 - HOVER)
	local a = (1 - open) * (o.missing and 0.4 or 1)
	if a <= 0.01 then
		return
	end
	local count = o.count or 0
	local accent = (o.missing or o.rest) and "#7a7a7a" or o.color
	local n = math.max(1, math.min(#PILE, count))
	local w, h = CARD_W, CARD_H
	for i = n, 1, -1 do
		local k = PILE[i]
		local p = not o.rest and (o.papers or {})[i] or nil
		c:save()
		-- Fanning out, and lifting off (the back ones further).
		c:translate(
			50 + k.dx * (1 + 2.4 * hover + 1.5 * open),
			CARD_Y + k.dy - (i == 1 and 3 or 1) * hover - (30 + 4 * (i - 1)) * open
		)
		c:rotate(k.a * (1 + 1.6 * hover))
		c:rect({ x = -w / 2 + 1, y = -h / 2 + 2, w = w, h = h, radius = 4, fill = alpha("#000000", 0.22 * a) })
		c:rect({ x = -w / 2, y = -h / 2, w = w, h = h, radius = 4, fill = alpha("#ededed", a) })
		card_face(c, p, w, h, a)
		if i == 1 then
			c:rect({ x = -w / 2, y = -h / 2, w = w, h = h, radius = 4, stroke = fade(accent, a), width = 2.5 })
		end
		c:restore()
	end
	-- The count, on the front card's corner.
	if count > 0 then
		local x = 50 + w / 2 - 3
		local y = CARD_Y - h / 2 + 3 - 3 * hover - 30 * open
		local text = count > 99 and "99+" or tostring(count)
		c:circle({ x = x, y = y, r = 11, fill = fade(accent, a), stroke = alpha("#ffffff", a), width = 2 })
		c:text({
			text,
			x = x,
			y = y,
			size = #text > 2 and 8 or 10,
			bold = true,
			align = "center",
			color = alpha("#ffffff", a),
		})
	end
end

-- A stack's pile, `o.size` big, as F.pin.
function F.stack(o)
	return ui.canvas({
		key = o.key,
		viewbox = { 100, 100 },
		width = o.size,
		height = o.size,
		frames = 60,
		value = o.open and 1 or 0,
		hover = not o.open and HOVER or nil,
		from = o.fresh and HOVER or nil,
		transition = 320,
		draw = function(c, t)
			F.draw_stack(c, t, o)
		end,
	})
end

return F
