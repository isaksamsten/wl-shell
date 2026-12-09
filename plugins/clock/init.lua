-- The clock: an analog clock face and the time as its label, with the
-- date in its popup; on the desktop, the time and the date in large type,
-- or the face.
--
-- Standalone, pinned as `@clock` (`wl-dock pin @clock`):
--
--   [widget.clock]
--   name = "Clock"
--
-- Or behind an app, as its label (and with `face = true`, its icon):
--
--   [app.<id>]
--   widget = { plugin = "clock", format = "%H:%M:%S", face = true }
--
-- On the desktop (wl-wallpaper):
--
--   [desktop.clock]
--   anchor = "top-right"
--
--   [desktop.tokyo]
--   plugin = "clock"
--   zone = "Asia/Tokyo"
--   title = "Tokyo"
--   face = true
--
-- `format` is an `os.date` format for the label and the desktop's time
-- (default "%H:%M"); `date` the popup's and the desktop's date (default
-- "%A %e %B"; `false` leaves it out on the desktop). `zone` shows the time
-- in another time zone (an IANA name such as "UTC" or "America/New_York",
-- or a Windows name); `title` is a line above the time on the desktop and
-- in the popup. `face` draws the clock as the icon: the default
-- standalone, but not on an app, whose icon it would replace; on the
-- desktop it draws the face instead of the digits (default false).
-- `popup = false` leaves out the popup (it is off on an app unless
-- `popup = true`).
--
-- Desktop only: `size`, the digits' size in pixels (default 72) or the
-- face's (default 160); `seconds = true` adds a seconds hand to the face,
-- played without Lua but kept as 60 painted frames (about 25 MB for the
-- default size at scale 2); `glass = true` puts it on a frosted card.
-- The text lines up with the side of the screen it is anchored to. It
-- redraws once a minute (once a second with seconds in `format`), and not
-- while it is covered.

local ui, theme = shell.ui, shell.theme
local C = {}
local desktop = shell.host == "wallpaper"
local format, date, face, popup = "%H:%M", "%A %e %B", shell.app == nil and not desktop, shell.app == nil
local zone, title
local size, seconds, glass = nil, false, false

C.popup_on = "click"

-- The time `t` (now by default) in `fmt`, in `zone` if one is set.
local function stamp(fmt, t)
	t = t or os.time()
	if zone then
		local d = shell.tz.date(zone, t)
		if d then
			-- os.date in UTC, moved by the zone's offset.
			return os.date("!" .. fmt, t + d.offset)
		end
	end
	return os.date(fmt, t)
end

-- The hour, minute and second of time `t`.
local function parts(t)
	if zone then
		local d = shell.tz.date(zone, t)
		if d then
			return d
		end
	end
	return os.date("*t", t)
end

-- Whether `fmt` shows seconds.
local function has_seconds(fmt)
	return (fmt:gsub("%%%%", "")):find("%%[STrXc]") ~= nil
end

local function hand(c, angle, len, width, color)
	c:save()
	c:translate(50, 50)
	c:rotate(angle)
	c:line({ x1 = 0, y1 = 8, x2 = 0, y2 = -len, stroke = color, width = width, cap = "round" })
	c:restore()
end

-- The face at time `t` (from parts()); with `sec`, the seconds hand and
-- the minute hand between the minutes.
local function dial(c, t, sec)
	c:circle({ x = 50, y = 50, r = 48, fill = theme.surface })
	for i = 0, 11 do
		local major = i % 3 == 0
		c:save()
		c:translate(50, 50)
		c:rotate(i * math.pi / 6)
		c:line({
			x1 = 0,
			y1 = -42,
			x2 = 0,
			y2 = major and -35 or -39,
			stroke = theme.muted,
			width = major and 2.5 or 1.5,
		})
		c:restore()
	end
	local m = t.min + (sec and t.sec / 60 or 0)
	local h = t.hour % 12 + m / 60
	hand(c, h * math.pi / 6, 24, 4, theme.text)
	hand(c, m * math.pi / 30, 36, 3, theme.text)
	if sec then
		hand(c, t.sec * math.pi / 30, 40, 1.5, theme.accent)
	end
	c:circle({ x = 50, y = 50, r = 3, fill = theme.accent })
end

local function draw(c)
	dial(c, parts(os.time()), true)
end

function C.label()
	return stamp(format)
end

function C.icon(tile)
	if not face then
		return nil
	end
	return ui.canvas({ viewbox = { 100, 100 }, draw = draw })
end

function C.popup()
	if not popup then
		return nil
	end
	return ui.col({
		padding = 16,
		gap = 8,
		align = "center",
		title and ui.text({ title, style = "caption", color = theme.muted }) or nil,
		ui.canvas({ viewbox = { 100, 100 }, width = 160, height = 160, draw = draw }),
		ui.text({ stamp(format), style = "title" }),
		date and ui.text({ (stamp(date):gsub("%s+", " ")), style = "muted" }) or nil,
	})
end

-- Desktop ------------------------------------------------------------------

-- How a column lines up at `anchor`'s side of the screen.
local function side(anchor)
	if anchor and anchor:find("left$") then
		return "start"
	elseif anchor and anchor:find("right$") then
		return "end"
	end
	return "center"
end

-- The face on the desktop, `d` pixels across: the hours and minutes
-- drawn once a minute, and with `seconds`, a seconds hand over them
-- that ticks on its own.
local function desk_face(d)
	local now = shell.now()
	local t = parts(math.floor(now))
	local still = ui.canvas({
		viewbox = { 100, 100 },
		width = d,
		height = d,
		draw = function(c)
			dial(c, t, false)
		end,
	})
	if not seconds then
		return still
	end
	return ui.stack({
		width = d,
		height = d,
		still,
		ui.canvas({
			key = "seconds",
			viewbox = { 100, 100 },
			width = d,
			height = d,
			frames = 60,
			value = (t.sec + now - math.floor(now)) / 60,
			live = { rate = 1 / 60, at = now },
			draw = function(c, x)
				hand(c, (x or 0) * 2 * math.pi, 40, 1.5, theme.accent)
				c:circle({ x = 50, y = 50, r = 3, fill = theme.accent })
			end,
		}),
	})
end

function C.desktop(frame)
	local align = side(frame.anchor)
	local col = { align = align, gap = 4 }
	local function add(n)
		col[#col + 1] = n
	end
	local big = size or (face and 160 or 72)
	-- Never wider than the widget's box.
	big = math.max(8, math.min(big, frame.w))
	local small = math.max(13, math.floor(big * (face and 0.1 or 0.26)))
	if title then
		add(ui.text({ title, size = small, weight = "bold", color = theme.muted, max_lines = 1, align = align }))
	end
	if face then
		add(desk_face(big))
	else
		add(ui.text({ stamp(format), size = big, weight = "bold", max_lines = 1, align = align }))
	end
	if date then
		add(
			ui.text({ (stamp(date):gsub("%s+", " ")), size = small, color = theme.muted, max_lines = 1, align = align })
		)
	end
	if glass then
		return ui.box({ variant = "glass", radius = 20, padding = { 16, 24 }, ui.col(col) })
	end
	return ui.col(col)
end

-- Desktop redraws: on the minute (on the second with seconds in the
-- digits), and not while nobody sees it.
local timer

local function schedule()
	if timer then
		timer:cancel()
	end
	local per = (not face and has_seconds(format)) and 1 or 60
	local now = shell.now()
	local ms = math.floor((per - now % per) * 1000) + 20
	timer = shell.timer(ms, function()
		timer = nil
		shell.redraw()
		schedule()
	end)
end

function C.on_visible(on)
	if on then
		shell.redraw()
		schedule()
	elseif timer then
		timer:cancel()
		timer = nil
	end
end

function C.setup(opts)
	if type(opts.format) == "string" then
		format = opts.format
	end
	if type(opts.date) == "string" then
		date = opts.date
	elseif opts.date == false then
		date = nil
	end
	if type(opts.face) == "boolean" then
		face = opts.face
	end
	if type(opts.popup) == "boolean" then
		popup = opts.popup
	end
	if type(opts.title) == "string" and opts.title ~= "" then
		title = opts.title
	end
	if type(opts.zone) == "string" then
		local z = shell.tz.find(opts.zone) or opts.zone
		local _, err = shell.tz.date(z, os.time())
		if err then
			print("zone " .. opts.zone .. ": " .. tostring(err))
		else
			zone = z
		end
	end
	if type(opts.size) == "number" and opts.size > 0 then
		size = opts.size
	end
	if type(opts.seconds) == "boolean" then
		seconds = opts.seconds
	end
	if type(opts.glass) == "boolean" then
		glass = opts.glass
	end
	if desktop then
		schedule()
	else
		-- The dock only redraws what changed.
		shell.every(1000, shell.redraw)
	end
end

return C
