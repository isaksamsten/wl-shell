-- Brightness: the screen's backlight, set through logind, with an
-- on-screen display (a banner of kind 'osd') each time a key changes it,
-- and optionally a tile with a slider in its popup.
--
--   [plugin.brightness]
--   device = "intel_backlight"  # Under /sys/class/backlight; default: the first there
--   step = 5                    # % a key press moves it, to the next multiple
--   min = 1                     # % it never goes below (0 lets the screen go black)
--   osd = true                  # Show the level on each message
--   timeout = 1500              # ms the OSD stays after the last press
--
-- Bind the keys to `wl-dock emit --topic brightness.up` (`.down`), or set
-- a level with `echo 40 | wl-dock emit --topic brightness.set`. A number
-- with `up` or `down` is the step for that press.

local ui, theme = shell.ui, shell.theme
local P = { topics = { "brightness.up", "brightness.down", "brightness.set" } }
local LOGIND = "org.freedesktop.login1"
local SESSION = "/org/freedesktop/login1/session/auto"
local IFACE = "org.freedesktop.login1.Session"
local SYS = "/sys/class/backlight/"
local ICON = "display-brightness-symbolic"
local TOP, TAU = -math.pi / 2, 2 * math.pi

local step, min, osd, timeout = 5, 1, true, nil
local device -- its name under /sys/class/backlight, once found
local max -- its max_brightness
local raw -- its brightness, as last read or set
local set_at = 0 -- when it was last set here (shell.now())
local searching = false -- looking for a device
local waiting = {} -- messages that came while it looked
local bus

local function clamp(v, lo, hi)
	return math.max(lo, math.min(hi, v))
end

local function number(name)
	local text = shell.read(SYS .. device .. "/" .. name)
	return text and tonumber(text:match("%d+"))
end

-- The level, 0 to 100, or nil while it isn't known.
local function percent()
	if not raw or not max or max <= 0 then
		return nil
	end
	return clamp(raw / max * 100, 0, 100)
end

local function rounded()
	return math.floor((percent() or 0) + 0.5)
end

-- Read it again (something else may have changed it), unless it was set
-- here a moment ago and logind may not have caught up yet.
local function refresh()
	if device and shell.now() - set_at > 1 then
		max = number("max_brightness") or max
		raw = number("brightness") or raw
	end
end

-- The raw value for `pct` percent (kept to `min`–100).
local function value_of(pct)
	local value = math.floor(clamp(pct, min, 100) / 100 * max + 0.5)
	if min > 0 then
		value = math.max(value, 1)
	end
	return value
end

-- Set it to `pct` percent (kept to `min`–100); with `show`, in the OSD.
local function set(pct, show)
	if not device or not max or max <= 0 then
		return
	end
	local value = value_of(pct)
	raw, set_at = value, shell.now()
	bus:call({
		dest = LOGIND,
		path = SESSION,
		iface = IFACE,
		method = "SetBrightness",
		signature = "ssu",
		args = { "backlight", device, value },
		on_reply = function(_, err)
			if err then
				print("brightness: " .. tostring(err))
				set_at = 0
				refresh()
				shell.redraw()
			end
		end,
	})
	if show and osd then
		shell.banner.show({ key = "brightness", kind = "osd", timeout = timeout })
	end
	shell.redraw()
end

-- One step up (`dir` 1) or down (-1), to the next multiple of `by` that
-- is another raw value: a level read back from the device is rounded
-- (45% of 512 is 230, which is 44.92%), so it may sit just under or over
-- the multiple it was set to.
local function move(dir, by)
	local pct = percent()
	if not pct then
		return
	end
	local n = dir > 0 and math.floor(pct / by) or math.ceil(pct / by)
	local done
	repeat
		n = n + dir
		local value = value_of(n * by)
		if dir > 0 then
			done = value > raw or n * by >= 100
		else
			done = value < raw or n * by <= min
		end
	until done
	set(n * by, true)
end

local function handle(msg)
	refresh()
	local n = msg.payload ~= nil and tonumber(msg.payload) or nil
	if msg.topic == "brightness.set" then
		if n then
			set(n, true)
		else
			print("brightness.set: expected a level in %, got " .. tostring(msg.payload))
		end
	else
		local by = (n and n > 0) and n or step
		move(msg.topic == "brightness.up" and 1 or -1, by)
	end
end

function P.on_message(msg)
	if device then
		handle(msg)
	elseif searching and #waiting < 16 then
		waiting[#waiting + 1] = msg
	end
end

-- The backlight `name`: read it, and answer what came meanwhile.
local function found(name)
	device = name
	max, raw = number("max_brightness"), number("brightness")
	if not max or not raw then
		print("brightness: cannot read " .. SYS .. name)
		device = nil
	end
	local queued = waiting
	waiting = {}
	if device then
		for _, msg in ipairs(queued) do
			handle(msg)
		end
	end
	shell.redraw()
end

function P.setup(opts)
	if type(opts.step) == "number" and opts.step > 0 then
		step = clamp(opts.step, 1, 50)
	end
	if type(opts.min) == "number" then
		min = clamp(opts.min, 0, 100)
	end
	if type(opts.osd) == "boolean" then
		osd = opts.osd
	end
	if type(opts.timeout) == "number" then
		timeout = opts.timeout
	end
	bus = shell.dbus.system()
	if type(opts.device) == "string" and opts.device ~= "" then
		found(opts.device)
		return
	end
	searching = true
	shell.spawn({ "ls", SYS }, {
		on_line = function(line)
			if not device and line ~= "" then
				found(line)
			end
		end,
		on_exit = function()
			searching = false
			waiting = {}
			if not device then
				print("brightness: no backlight under " .. SYS)
			end
		end,
	})
end

-- -- drawing ---------------------------------------------------------------------

-- The OSD: a sun, the level as a bar, and as a number.
function P.banner()
	local pct = percent() or 0
	return ui.row({
		gap = 12,
		align = "center",
		width = "100%",
		ui.icon({ name = ICON, size = 20 }),
		ui.progress({ key = "level", value = pct / 100, transition = 120, grow = true }),
		ui.text({ rounded() .. "%", width = 40, align = "end" }),
	})
end

-- The tile: a ring around a sun that grows with the level.
local function dial(c)
	local t = (percent() or 0) / 100
	c:circle({ x = 50, y = 50, r = 48, fill = theme.surface })
	c:circle({ x = 50, y = 50, r = 38, stroke = theme.track, width = 10 })
	if t > 0.005 then
		c:arc({
			x = 50,
			y = 50,
			r = 38,
			from = TOP,
			to = TOP + t * TAU,
			stroke = theme.accent,
			width = 10,
			cap = "round",
		})
	end
	local r = 7 + 3 * t
	c:circle({ x = 50, y = 50, r = r, fill = theme.text })
	for i = 0, 7 do
		local a = i * TAU / 8
		local cos, sin = math.cos(a), math.sin(a)
		c:line({
			x1 = 50 + cos * (r + 4),
			y1 = 50 + sin * (r + 4),
			x2 = 50 + cos * (r + 8 + 3 * t),
			y2 = 50 + sin * (r + 8 + 3 * t),
			stroke = theme.text,
			width = 3,
			cap = "round",
		})
	end
end

function P.icon()
	if not device then
		return nil
	end
	return ui.canvas({ viewbox = { 100, 100 }, draw = dial })
end

function P.label()
	if not device then
		return "Brightness"
	end
	return "Brightness " .. rounded() .. "%"
end

function P.on_open()
	refresh()
	shell.redraw()
end

function P.popup()
	if not device then
		return ui.col({ padding = 16, ui.text({ "No backlight found", style = "muted" }) })
	end
	return ui.col({
		padding = 16,
		gap = 12,
		width = 260,
		ui.row({
			align = "center",
			justify = "between",
			ui.text({ "Brightness", style = "title" }),
			ui.text({ rounded() .. "%", style = "muted" }),
		}),
		ui.row({
			gap = 10,
			align = "center",
			ui.icon({ name = ICON, size = 16 }),
			ui.slider({
				key = "level",
				value = percent() or 0,
				min = min,
				max = 100,
				grow = true,
				on_change = function(v)
					set(v, false)
				end,
			}),
		}),
	})
end

return P
