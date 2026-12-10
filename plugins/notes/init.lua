-- notes: wl-note's notes on the desktop, as sheets of paper.
--
-- A note is on the desktop while it is archived and says `desktop = true`
-- in its frontmatter. `wl-note desktop NOTE` does both; the small `+` here
-- does it for a note picked from the archive. The sheets can't be edited:
-- a click unarchives the note and opens it in wl-note's column. Archiving
-- it there puts it back on the desktop. Hovering a sheet's tape peels it;
-- a click there rips it off, and the note goes back to the archive
-- without opening.
--
-- [desktop.notes]
-- anchor = "top-left"
-- width = "50%"
--
-- Options:
--   sheet_width   A sheet's width in pixels (default 220)
--   sheet_height  A sheet's height in pixels (default 200)
--   columns       The most sheets in a row (default 4); fewer when the
--                 widget's box is narrower
--   gap           Between sheets (default 28)
--   tilt          The most a sheet turns, in degrees (default 1.5; 0: straight)
--   tape          A strip of tape at the top of each sheet (default true)
--   plus          Show the `+` that picks notes from the archive (default true)
--   font_size     The text's size (default 14; the title is 1.25 times it)
--   default_color The paper of notes without a `color` (default "yellow",
--                 as wl-note's `sheet.default-color`)
--   colors        Paper and text per preset, as wl-note's [appearance]:
--                 { blue = { "#cfe5ff", "#1f3349" }, ... }
--   command       wl-note's argv (default { "wl-note" })
--
-- The text is the note's Markdown, lightly styled: the heading on its
-- first line as the title, checklists, bullets, **bold**, *italic*, links
-- (a click opens them) and images on their own line. What doesn't fit on
-- the sheet is cut off. A note past its `due` has a red edge.
--
-- It follows the notes folder and wl-note's archive as they change, and
-- doesn't run anything while nothing changes.

local ui, theme = shell.ui, shell.theme
local N = { api = 1 }

-- Options --------------------------------------------------------------------

local SW, SH = 220, 200
local columns, gap = 4, 28
local tilt = 1.5
local tape, plus = true, true
local font = 14
local default_color = "yellow"
local wlnote = { "wl-note" }

-- wl-note's paper presets: paper, then text.
local PAPER = {
	yellow = { "#fff2a8", "#3d3420" },
	orange = { "#ffd6a5", "#4a3218" },
	pink = { "#ffcfe0", "#4a2433" },
	purple = { "#e4d4f7", "#34264a" },
	blue = { "#cfe5ff", "#1f3349" },
	green = { "#d5f0c4", "#263d1f" },
	gray = { "#e4e4e0", "#333333" },
	white = { "#fafaf7", "#2b2b2b" },
}
local OVERDUE = "#d64541"
-- Paper is a little dimmer over a dark wallpaper, as wl-note's `dark-dim`.
local DARK_DIM = 0.9

-- State ----------------------------------------------------------------------

local dir -- the notes folder, absolute
local desk = {} -- the notes on the desktop: { path, title, color, overdue, blocks }
local archive = {} -- the other archived notes: { path, title, color }
local picking = false -- the `+` card is open
local listing, again = nil, false

-- Colors ---------------------------------------------------------------------

local function rgb(hex)
	return tonumber(hex:sub(2, 3), 16), tonumber(hex:sub(4, 5), 16), tonumber(hex:sub(6, 7), 16)
end

local function hex(r, g, b)
	local function c(v)
		return math.max(0, math.min(255, math.floor(v + 0.5)))
	end
	return string.format("#%02x%02x%02x", c(r), c(g), c(b))
end

-- A note's paper and text colors, dimmed over a dark wallpaper.
local function paper(color, dark)
	local p = PAPER[color or default_color] or PAPER[default_color] or PAPER.yellow
	local bg, fg = p[1], p[2]
	if not PAPER[color or ""] and type(color) == "string" and color:match("^#%x%x%x%x%x%x$") then
		bg = color
		local r, g, b = rgb(color)
		fg = (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255 > 0.55 and "#2b2b2b" or "#f5f5f2"
	end
	if dark then
		local r, g, b = rgb(bg)
		bg = hex(r * DARK_DIM, g * DARK_DIM, b * DARK_DIM)
	end
	return bg, fg
end

-- With alpha `a` (0-1).
local function alpha(hex6, a)
	return hex6 .. string.format("%02x", math.floor(a * 255 + 0.5))
end

-- Markdown -------------------------------------------------------------------

local function escape(s)
	return (s:gsub("&", "&amp;"):gsub("<", "&lt;"):gsub(">", "&gt;"))
end

-- One line's inline Markdown as markup. Links are set aside first, so
-- that `_` and `*` in URLs stay as they are.
local function inline(s)
	local links = {}
	local function link(label, url)
		local href = escape(url):gsub('"', "&quot;")
		links[#links + 1] = string.format('<a href="%s">%s</a>', href, escape(label ~= "" and label or url))
		return "\1" .. #links .. "\2"
	end
	s = s:gsub("%[([^%]]*)%]%(([^%)%s]+)%)", link)
	s = s:gsub("%f[%w](https?://[^%s%)%]\1\2]+)", function(url)
		return link(url, url)
	end)
	s = escape(s)
	s = s:gsub("`([^`]+)`", "%1")
	s = s:gsub("%*%*(.-)%*%*", "<b>%1</b>")
	s = s:gsub("__(.-)__", "<b>%1</b>")
	s = s:gsub("%*([^%*%s][^%*]-)%*", "<i>%1</i>")
	s = s:gsub("%f[%w_]_([^_%s][^_]-)_%f[^%w_]", "<i>%1</i>")
	s = s:gsub("\1(%d+)\2", function(i)
		return links[tonumber(i)]
	end)
	return s
end

-- The folder of the note at `path`, for relative image links.
local function folder(path)
	local sub = path:match("^(.*)/[^/]*$")
	return sub and (dir .. "/" .. sub) or dir
end

-- The body of a note file: its blocks.
--   { kind = "title" | "text" | "check" | "bullet" | "code" | "image" | "gap", ... }
local function parse(text, path)
	local body = text:gsub("^\239\187\191", "")
	if body:match("^%+%+%+[ \t]*\r?\n") then
		local close = body:find("\n%+%+%+[ \t]*\r?\n") or body:find("\n%+%+%+[ \t]*$")
		if close then
			body = body:sub(close + 1):gsub("^%+%+%+[^\n]*\n?", "")
		end
	end
	local blocks, code, first = {}, false, true
	for line in (body .. "\n"):gmatch("(.-)\r?\n") do
		if line:match("^%s*```") then
			code = not code
		elseif code then
			blocks[#blocks + 1] = { kind = "code", text = line }
		elseif line:match("^%s*$") then
			if #blocks > 0 and blocks[#blocks].kind ~= "gap" then
				blocks[#blocks + 1] = { kind = "gap" }
			end
		else
			local indent = #(line:match("^(%s*)"):gsub("\t", "  ")) // 2
			local head = line:match("^%s?%s?%s?#+%s+(.-)%s*#*%s*$")
			local box, rest = line:match("^%s*[-*+]%s+%[([ xX])%]%s?(.*)$")
			local item = line:match("^%s*[-*+]%s+(.*)$") or line:match("^%s*%d+[.)]%s+(.*)$")
			local alt, src = line:match("^%s*!%[([^%]]*)%]%(([^%)%s]+)%)%s*$")
			if head and first then
				blocks[#blocks + 1] = { kind = "title", text = head }
			elseif head then
				blocks[#blocks + 1] = { kind = "text", text = "<b>" .. inline(head) .. "</b>" }
			elseif box then
				blocks[#blocks + 1] = { kind = "check", done = box ~= " ", text = inline(rest), indent = indent }
			elseif item then
				blocks[#blocks + 1] = { kind = "bullet", text = inline(item), indent = indent }
			elseif src then
				if not src:match("^%a+://") or src:match("^file://") then
					src = src:gsub("^file://", ""):gsub("%%20", " ")
					if not src:match("^[/~]") then
						src = folder(path) .. "/" .. src
					end
					blocks[#blocks + 1] = { kind = "image", src = src, alt = alt }
				end
			else
				blocks[#blocks + 1] = { kind = "text", text = inline(line:gsub("^%s+", "")) }
			end
		end
		first = first and line:match("^%s*$") ~= nil
	end
	while #blocks > 0 and blocks[#blocks].kind == "gap" do
		blocks[#blocks] = nil
	end
	return blocks
end

-- Reading --------------------------------------------------------------------

local function run(args)
	local argv = {}
	for _, a in ipairs(wlnote) do
		argv[#argv + 1] = a
	end
	for _, a in ipairs(args) do
		argv[#argv + 1] = a
	end
	return argv
end

-- The notes, again: which are on the desktop, which archived.
local function refresh()
	if not dir then
		return
	end
	if listing then
		again = true
		return
	end
	local out = {}
	listing = shell.spawn(run({ "list", "--archived", "--json" }), {
		on_line = function(line)
			out[#out + 1] = line
		end,
		on_exit = function(code)
			listing = nil
			if code == 0 then
				local ok, notes = pcall(shell.json.decode, table.concat(out, "\n"))
				if ok and type(notes) == "table" then
					local d, a = {}, {}
					for _, n in ipairs(notes) do
						if n.desktop then
							local text = shell.read(dir .. "/" .. n.path) or ""
							n.blocks = parse(text, n.path)
							d[#d + 1] = n
						else
							a[#a + 1] = n
						end
					end
					desk, archive = d, a
					shell.redraw()
				end
			else
				print("wl-note list exited with " .. tostring(code))
			end
			if again then
				again = false
				refresh()
			end
		end,
	})
end

local function wl_note(args)
	local ok, err = shell.run(run(args))
	if not ok then
		print("wl-note: " .. tostring(err))
	end
end

-- Leave the desktop for the column, to edit it.
local function edit(n)
	for i, m in ipairs(desk) do
		if m.path == n.path then
			table.remove(desk, i)
			break
		end
	end
	shell.redraw()
	wl_note({ "unarchive", "--focus", n.path })
end

-- Rip it off the desktop: it stays in the archive, unopened.
local function rip(n)
	for i, m in ipairs(desk) do
		if m.path == n.path then
			table.remove(desk, i)
			break
		end
	end
	shell.redraw()
	wl_note({ "desktop", "--off", n.path })
end

local function open_link(url)
	if url:match("^https?://") or url:match("^mailto:") then
		shell.run({ "xdg-open", url })
	elseif not url:match("^%a+:") then
		-- A link to a file or another note, relative to the notes folder.
		shell.run({ "xdg-open", url:match("^[/~]") and url or (dir .. "/" .. url) })
	end
end

-- Drawing --------------------------------------------------------------------

-- A number in [-1, 1] that is always the same for `s`.
local function wobble(s)
	local h = 5381
	for i = 1, #s do
		h = (h * 33 + s:byte(i)) % 2147483647
	end
	return (h % 2001) / 1000 - 1
end

-- Where the tape sits, from the sheet's middle before it is turned.
local function tape_spot(n)
	return wobble(n.path .. "tape") * 20, -SH / 2 + 9
end

-- The sheet's paper: a soft shadow, the paper turned by `angle` and an
-- overdue edge. `t` (0-1) lifts it off the wallpaper. The tape is a
-- canvas of its own (`draw_tape`), so that it hovers by itself.
local function draw_paper(c, n, bg, angle, t)
	t = t or 0
	local w, h = SW, SH
	c:save()
	c:translate(w / 2, h / 2)
	c:rotate(angle)
	-- Lifted, it straightens a little, turning about its tape so that it
	-- stays under it, and its shadow spreads.
	local tx, ty = 0, 0
	if tape then
		tx, ty = tape_spot(n)
	end
	c:translate(tx, ty)
	c:rotate(-0.5 * t * angle)
	c:translate(-tx, -ty)
	local spread, drop = 2 + 4 * t, 3 + 5 * t
	for i = 4, 1, -1 do
		local g = spread * i / 2
		c:rect({
			x = -w / 2 + 8 - g,
			y = -h / 2 + 8 - g + drop,
			w = w - 16 + 2 * g,
			h = h - 16 + 2 * g,
			radius = 4 + g,
			fill = alpha("#000000", 0.05 + 0.015 * t),
		})
	end
	c:rect({ x = -w / 2 + 8, y = -h / 2 + 8, w = w - 16, h = h - 16, radius = 3, fill = bg })
	-- A faint fold of light along the top, as paper catches it.
	c:rect({ x = -w / 2 + 8, y = -h / 2 + 8, w = w - 16, h = 18, radius = 3, fill = alpha("#ffffff", 0.12) })
	if n.overdue then
		c:rect({ x = -w / 2 + 8, y = -h / 2 + 8, w = 5, h = h - 16, fill = OVERDUE })
	end
	c:restore()
end

-- The tape's canvas: its size, and where the tape's middle is in it.
-- Room on the right and below for the peeled end; it stays above the
-- sheet's text, so that clicks there still open the note.
local TAPE_W, TAPE_H, TAPE_X = 68, 30, 34

-- A strip of tape at (`x`, `y`), turned by `turn`. `t` (0-1) peels its
-- right end off the paper.
local function draw_tape(c, x, y, turn, t)
	local peel = 26 * t
	c:save()
	c:translate(x, y)
	c:rotate(turn)
	-- What still sticks.
	c:rect({ x = -30, y = -9, w = 60 - peel, h = 18, radius = 1, fill = alpha("#ffffff", 0.45) })
	c:rect({ x = -30, y = -9, w = 60 - peel, h = 18, radius = 1, stroke = alpha("#ffffff", 0.25), width = 0.5 })
	if peel > 0.5 then
		-- The free end, its shadow on the paper, drooping as it comes
		-- off; its sticky side catches more light.
		c:save()
		c:translate(30 - peel, -9)
		c:rect({ x = 1 + 2 * t, y = 2 + 3 * t, w = peel, h = 18, radius = 1, fill = alpha("#000000", 0.1 * t) })
		c:rotate(0.3 * t)
		c:rect({ x = 0, y = 0, w = peel, h = 18, radius = 1, fill = alpha("#ffffff", 0.45 + 0.25 * t) })
		c:rect({ x = 0, y = 0, w = peel, h = 18, radius = 1, stroke = alpha("#ffffff", 0.35), width = 0.5 })
		c:line({ x1 = 0, y1 = 0, x2 = 0, y2 = 18, stroke = alpha("#000000", 0.12 * t), width = 1 })
		c:restore()
	end
	c:restore()
end

-- The text on a sheet: as many blocks as fit.
local function content(n, fg)
	local col = { gap = 3 }
	local muted = alpha(fg, 0.55)
	local line = math.ceil(font * 1.45)
	local room = SH - 16 - 2 * 18 - (tape and 6 or 0)
	local function add(node, height)
		if room < height then
			return false
		end
		room = room - height - 3
		col[#col + 1] = node
		return true
	end
	local title = n.title
	local blocks = n.blocks or {}
	if blocks[1] and blocks[1].kind == "title" then
		title = blocks[1].text
	end
	add(
		ui.text({ title, size = math.floor(font * 1.25 + 0.5), weight = "bold", color = fg, max_lines = 2 }),
		math.ceil(font * 1.25 * 1.4)
	)
	local chars = math.floor((SW - 16 - 2 * 18) / (font * 0.52))
	for _, b in ipairs(blocks) do
		local ok = true
		local lines = function(s)
			local plain = s:gsub("<[^>]+>", "")
			return math.max(1, math.min(3, math.ceil(#plain / chars)))
		end
		if b.kind == "title" then
		-- Shown above.
		elseif b.kind == "gap" then
			ok = add(ui.spacer({ size = 4 }), 4)
		elseif b.kind == "image" then
			ok = add(ui.image({ src = b.src, fit = "cover", height = 72, width = "100%", radius = 2 }), 72)
		elseif b.kind == "code" then
			ok = add(ui.text({ b.text, style = "code", size = font - 1, color = fg, max_lines = 1 }), line)
		else
			local n_lines = lines(b.text)
			local listed = b.kind == "check" or b.kind == "bullet"
			local text = ui.text({
				b.text,
				markup = true,
				on_link = open_link,
				size = font,
				color = (b.kind == "check" and b.done) and muted or fg,
				max_lines = n_lines,
				grow = listed or nil,
			})
			if listed then
				local mark = b.kind == "bullet" and "•" or (b.done and "☑" or "☐")
				text = ui.row({
					gap = 6,
					align = "start",
					padding = { left = (b.indent or 0) * 14 },
					ui.text({ mark, size = font, color = b.kind == "bullet" and muted or fg }),
					text,
				})
			end
			ok = add(text, line * n_lines)
		end
		if not ok then
			col[#col + 1] = ui.text({ "…", size = font, color = muted })
			break
		end
	end
	return ui.col(col)
end

-- The tape over a sheet turned by `angle`, in a canvas of its own: it
-- peels on hover, and a click rips the note off the desktop.
local function tape_strip(n, angle)
	local tx, ty = tape_spot(n)
	local px = SW / 2 + tx * math.cos(angle) - ty * math.sin(angle)
	local py = SH / 2 + tx * math.sin(angle) + ty * math.cos(angle)
	local left, top = math.max(0, px - TAPE_X), math.max(0, py - 9)
	local x, y = px - left, py - top
	local turn = wobble(n.path .. "tilt") * 0.06
	return ui.box({
		padding = { top = top, left = left },
		ui.canvas({
			key = "tape:" .. n.path,
			viewbox = { TAPE_W, TAPE_H },
			width = TAPE_W,
			height = TAPE_H,
			frames = 12,
			value = 0,
			hover = 1,
			transition = 220,
			on_click = function()
				rip(n)
			end,
			draw = function(c, t)
				draw_tape(c, x, y, turn, t)
			end,
		}),
	})
end

local function sheet(n, dark)
	local bg, fg = paper(n.color, dark)
	local angle = math.rad(tilt) * wobble(n.path)
	return ui.stack({
		key = "note:" .. n.path,
		width = SW,
		height = SH,
		align = "top-left",
		on_click = function()
			edit(n)
		end,
		ui.canvas({
			key = "paper:" .. n.path,
			viewbox = { SW, SH },
			width = SW,
			height = SH,
			frames = 8,
			value = 0,
			hover = 1,
			transition = 160,
			draw = function(c, t)
				draw_paper(c, n, bg, angle, t)
			end,
		}),
		ui.col({
			width = SW,
			height = SH,
			padding = { 8 + 18 + (tape and 6 or 0), 8 + 18, 8 + 16, 8 + 18 + (n.overdue and 4 or 0) },
			content(n, fg),
		}),
		tape and tape_strip(n, angle) or nil,
	})
end

-- One row of the `+` card.
local function pick_row(n, dark, on, action)
	local bg = paper(n.color, dark)
	return ui.row({
		key = (on and "on:" or "off:") .. n.path,
		gap = 10,
		align = "center",
		padding = { 6, 8 },
		radius = 8,
		hover = { background = theme.hover },
		on_click = not on and action or nil,
		ui.box({ width = 12, height = 12, radius = 3, background = bg }),
		ui.text({ n.title, max_lines = 1, grow = true }),
		on and ui.button({
			key = "off-btn:" .. n.path,
			icon = "window-close-symbolic",
			variant = "ghost",
			tooltip = "Take it off the desktop",
			on_click = action,
		}) or nil,
	})
end

local function caption(s, style)
	return ui.box({ padding = { 4, 8 }, ui.text({ s, style = style or "caption", color = theme.muted }) })
end

local function picker(dark)
	local rows = { gap = 2 }
	if #desk > 0 then
		rows[#rows + 1] = caption("On the desktop")
		for _, n in ipairs(desk) do
			rows[#rows + 1] = pick_row(n, dark, true, function()
				wl_note({ "desktop", "--off", n.path })
			end)
		end
	end
	rows[#rows + 1] = caption("From the archive")
	if #archive == 0 then
		rows[#rows + 1] = caption("Nothing else is archived", "muted")
	end
	for _, n in ipairs(archive) do
		rows[#rows + 1] = pick_row(n, dark, false, function()
			wl_note({ "desktop", n.path })
		end)
	end
	return ui.box({
		variant = "glass",
		radius = 16,
		padding = 10,
		width = 280,
		ui.col({
			gap = 6,
			ui.row({
				align = "center",
				padding = { 0, 0, 0, 8 },
				ui.text({ "Notes on the desktop", weight = "bold", grow = true }),
				ui.button({
					key = "close",
					icon = "window-close-symbolic",
					variant = "ghost",
					on_click = function()
						picking = false
						shell.redraw()
					end,
				}),
			}),
			ui.scroll({ key = "picks", max_height = 320, ui.col(rows) }),
		}),
	})
end

local function plus_button()
	return ui.box({
		key = "plus",
		width = 32,
		height = 32,
		radius = 16,
		opacity = picking and 1 or 0.35,
		hover = { opacity = 1, background = theme.hover },
		on_click = function()
			picking = not picking
			if picking then
				refresh()
			end
			shell.redraw()
		end,
		ui.stack({ width = 32, height = 32, ui.icon({ "list-add-symbolic", size = 18 }) }),
	})
end

-- How a row lines up at `anchor`'s side of the screen.
local function side(anchor)
	if anchor and anchor:find("left$") then
		return "start"
	elseif anchor and anchor:find("right$") then
		return "end"
	end
	return "center"
end

function N.desktop(frame)
	local dark = frame.scheme == "dark"
	local align = side(frame.anchor)
	local per_row = math.max(1, math.min(columns, (frame.w + gap) // (SW + gap)))
	local col = { gap = gap - 8, align = align }
	local row
	for i, n in ipairs(desk) do
		if (i - 1) % per_row == 0 then
			row = { gap = gap - 16, align = "start" }
			col[#col + 1] = row
		end
		-- A little up or down, so they don't line up like tiles.
		row[#row + 1] = ui.col({ padding = { top = 6 + math.floor(wobble(n.path .. "y") * 6) }, sheet(n, dark) })
	end
	for i, r in ipairs(col) do
		col[i] = ui.row(r)
	end
	if plus then
		col[#col + 1] = picking and picker(dark) or plus_button()
	end
	if #col == 0 then
		return nil
	end
	return ui.col(col)
end

-- Setup ----------------------------------------------------------------------

local function watch(path, opts)
	local w, err = shell.watch(path, function()
		refresh()
	end, opts)
	if not w then
		print("watching " .. path .. ": " .. tostring(err) .. "; polling instead")
		shell.every(10000, refresh)
	end
end

function N.on_visible(on)
	if on then
		refresh() -- `overdue` may have changed meanwhile
	end
end

-- The notes folder from `wl-note path`, and wl-note's state folder (the
-- archive) from the environment, then watch both.
local function start()
	local out
	shell.spawn(run({ "path" }), {
		on_line = function(line)
			out = out or line
		end,
		on_exit = function(code)
			if code ~= 0 or not out or out == "" then
				print("wl-note path failed; is wl-note installed?")
				return
			end
			dir = out:gsub("/+$", "")
			watch(dir, { recursive = true })
			local state
			shell.spawn({ "sh", "-c", 'printf "%s/wl-note\\n" "${XDG_STATE_HOME:-$HOME/.local/state}"' }, {
				on_line = function(line)
					state = state or line
				end,
				on_exit = function()
					if state then
						watch(state)
					end
				end,
			})
			refresh()
		end,
	})
end

function N.setup(o)
	local function num(v, lo, hi, d)
		return type(v) == "number" and math.max(lo, math.min(hi, v)) or d
	end
	SW = math.floor(num(o.sheet_width, 120, 600, SW))
	SH = math.floor(num(o.sheet_height, 100, 800, SH))
	columns = math.floor(num(o.columns, 1, 12, columns))
	gap = num(o.gap, 0, 200, gap)
	tilt = num(o.tilt, 0, 10, tilt)
	font = num(o.font_size, 8, 32, font)
	if type(o.tape) == "boolean" then
		tape = o.tape
	end
	if type(o.plus) == "boolean" then
		plus = o.plus
	end
	if type(o.default_color) == "string" then
		default_color = o.default_color
	end
	if type(o.colors) == "table" then
		for name, pair in pairs(o.colors) do
			if type(pair) == "table" and type(pair[1]) == "string" and type(pair[2]) == "string" then
				PAPER[name] = { pair[1], pair[2] }
			end
		end
	end
	if type(o.command) == "string" then
		wlnote = { o.command }
	elseif type(o.command) == "table" and #o.command > 0 then
		wlnote = o.command
	end
	start()
end

return N
