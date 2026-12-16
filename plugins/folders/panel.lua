-- folders: the panel a pin opens into. A glass box (a card without
-- glass) with a header (back, the path, the pages, close) and an empty
-- body the size of a page: the tiles are items of their own, placed over
-- it (`parent = 'panel'`, at their slots), so they can fly. It goes next
-- to its pin, on the side with the most room, clear of the anchored
-- widgets where it can be.

local ui, theme = shell.ui, shell.theme
local tile = require("folders.tile")
local P = {}

local PAD, GAP, HEADER, RADIUS = 16, 6, 48, 18

-- How many columns a page of `n` tiles (of at most `columns`) shows: at
-- least three, for the header's room.
local function columns_for(n, columns)
	return math.max(math.min(columns, 3), math.min(columns, n))
end

-- The panel's size for `o` (`tile`, `columns`, `rows`) showing `on_page`
-- tiles (of `total`): it has as many rows as the page fills.
function P.size(o, on_page, total)
	local cw, ch = tile.size(o.tile)
	local cols = columns_for(total, o.columns)
	local rows = math.max(1, math.min(o.rows, math.ceil(on_page / cols)))
	return PAD * 2 + cols * cw + (cols - 1) * GAP, HEADER + rows * ch + (rows - 1) * GAP + PAD, cols
end

-- Where the `i`th tile of a page (from 1) goes on the panel.
function P.slot(o, i, total)
	local cw, ch = tile.size(o.tile)
	local cols = columns_for(total, o.columns)
	local col, row = (i - 1) % cols, (i - 1) // cols
	return { PAD + col * (cw + GAP), HEADER + row * (ch + GAP) }
end

-- How many tiles a page has.
function P.per_page(o, total)
	return columns_for(total, o.columns) * o.rows
end

-- Whether rects `a` and `b` ({x, y, w, h}) overlap, and by how much.
local function overlap(a, b)
	local w = math.min(a.x + a.w, b.x + b.w) - math.max(a.x, b.x)
	local h = math.min(a.y + a.h, b.y + b.h) - math.max(a.y, b.y)
	return (w > 0 and h > 0) and w * h or 0
end

-- Where a panel `w` x `h` goes next to `pin` (its rect in the area, `area`
-- {w, h} big), `gap` from it: beside or above or below it, on the side
-- with the most room where it fits, clear of `widgets` (rects) where it
-- can be, and kept in the area. Its top left corner.
function P.place(pin, area, w, h, widgets, gap)
	local function clamp(x, y)
		return math.max(0, math.min(x, area.w - w)), math.max(0, math.min(y, area.h - h))
	end
	local sides = {
		{ room = area.w - (pin.x + pin.w), need = w, x = pin.x + pin.w + gap, y = pin.y },
		{ room = pin.x, need = w, x = pin.x - gap - w, y = pin.y },
		{ room = area.h - (pin.y + pin.h), need = h, x = pin.x, y = pin.y + pin.h + gap },
		{ room = pin.y, need = h, x = pin.x, y = pin.y - gap - h },
	}
	local best, score
	for i, s in ipairs(sides) do
		local x, y = clamp(s.x, s.y)
		local r = { x = x, y = y, w = w, h = h }
		local covered = 0
		for _, wr in ipairs(widgets or {}) do
			covered = covered + overlap(r, wr)
		end
		local fits = s.room >= s.need + gap
		-- Fitting first, then clear of the widgets and the pin, then room.
		local this = {
			fits and 0 or 1,
			covered + overlap(r, pin) * 4,
			-s.room,
			i,
		}
		local better = not score
		if score then
			for k = 1, #this do
				if this[k] ~= score[k] then
					better = this[k] < score[k]
					break
				end
			end
		end
		if better then
			best, score = { x, y }, this
		end
	end
	return best[1], best[2]
end

-- A clickable piece of the header.
local function button(key, icon, on_click, enabled, tooltip)
	return ui.button({
		key = key,
		icon = icon,
		variant = "ghost",
		enabled = enabled ~= false,
		tooltip = tooltip,
		on_click = on_click,
	})
end

-- The panel's tree: `o.w`, `o.h`, `o.glass`; `o.crumbs` ({ name, go }, the
-- pin's folder first; one without `go` isn't a button), `o.back` (nil: at
-- the pin's own), `o.page` of `o.pages` and `o.turn(page)`, `o.close`, and
-- `o.note` (shown in the body: "Empty", "Not found").
function P.tree(o)
	local header = { gap = 2, align = "center", height = HEADER - 8 }
	header[#header + 1] = button("back", "go-previous-symbolic", o.back, o.back ~= nil, "Back")
	local path = { gap = 0, align = "center", grow = 1 }
	for i, crumb in ipairs(o.crumbs) do
		if i > 1 then
			path[#path + 1] = ui.text({ "›", color = theme.muted, size = 13 })
		end
		local last = i == #o.crumbs
		local go = not last and crumb.go or nil
		path[#path + 1] = ui.box({
			key = "crumb:" .. i,
			padding = { 3, 6 },
			radius = 6,
			hover = go and { background = theme.hover } or nil,
			on_click = go,
			ui.text({ crumb.name, weight = last and "bold" or nil, max_lines = 1, size = 13 }),
		})
	end
	header[#header + 1] = ui.row(path)
	if o.pages > 1 then
		local dots = { gap = 2, align = "center" }
		for p = 1, o.pages do
			dots[#dots + 1] = ui.box({
				key = "page:" .. p,
				padding = 3,
				radius = 8,
				hover = { background = theme.hover },
				on_click = function()
					o.turn(p)
				end,
				ui.box({
					width = 7,
					height = 7,
					radius = 4,
					background = p == o.page and theme.text or theme.muted,
				}),
			})
		end
		header[#header + 1] = ui.row(dots)
	end
	header[#header + 1] = button("close", "window-close-symbolic", o.close, true, "Close")
	local body = { grow = 1, align = "center", justify = "center" }
	if o.note then
		body[#body + 1] = ui.text({ o.note, color = theme.muted })
	end
	return ui.box({
		variant = o.glass and "glass" or "card",
		radius = RADIUS,
		width = o.w,
		height = o.h,
		padding = { 4, 8, PAD, 8 },
		ui.col({
			grow = 1,
			ui.row(header),
			ui.col(body),
		}),
	})
end

return P

