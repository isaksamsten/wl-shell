-- Battery: UPower's display device as a ring that eases to the charge, with
-- a glint running along it while charging and a pulse while critical, and
-- warnings as notifications when it runs low.
--
--   [widget.battery]
--   name = "Battery"
--   low = 20             # % at which the ring turns orange, and a warning
--   critical = 10        # % at which it turns red and pulses, and a critical one
--   span = "extra-wide"  # Tile width on a bottom dock: normal, wide or extra-wide
--   notify = true        # Warn at `low` and `critical` while discharging
--   notify_full = false  # Say when it is fully charged
--
-- The warnings go to the `notifications` plugin, and close when the charger
-- is plugged in. Without it, the dock pulses instead: three times when low,
-- and until it is plugged in when critical.

local ui, theme = dock.ui, dock.theme
local P = {}
local DEST = "org.freedesktop.UPower"
local PATH = "/org/freedesktop/UPower/devices/DisplayDevice"
local IFACE = "org.freedesktop.UPower.Device"
-- UPower's State values.
local CHARGING, DISCHARGING, EMPTY, FULL = 1, 2, 3, 4
local STATES = { "Charging", "Discharging", "Empty", "Fully charged", "Not charging", "Discharging" }
local GREEN, ORANGE, RED = "#30d158", "#ff9f0a", "#ff453a"
local TOP, TAU = -math.pi / 2, 2 * math.pi
local RANK = { low = 1, critical = 2 }

local low, critical = 20, 10
local notify, notify_full = true, false
local b = {} -- the device's properties, by their UPower names

local warned -- the level last warned of ("low", "critical"), while it lasts
local note_id -- the notification of it, once the server has answered
local wanted = false -- whether that notification should still show
local was -- the State before the latest change
local pulses = 0 -- fallback pulses started, to end only the latest

local function clamp(v, lo, hi)
	return math.max(lo, math.min(hi, v))
end

local function percent()
	return clamp(b.Percentage or 0, 0, 100)
end

-- `hex` ('#rrggbb') at opacity `a`.
local function alpha(hex, a)
	return string.format("%s%02x", hex, math.floor(clamp(a, 0, 1) * 255 + 0.5))
end

local function color()
	local pct = b.Percentage or 0
	if b.State == CHARGING then
		return GREEN
	end
	if pct <= critical then
		return RED
	end
	if pct <= low then
		return ORANGE
	end
	return theme.accent
end

-- "low" or "critical" while discharging that far, else nil.
local function level()
	if not b.Percentage or b.IsPresent == false then
		return nil
	end
	if b.State ~= DISCHARGING and b.State ~= EMPTY then
		return nil
	end
	if b.Percentage <= critical then
		return "critical"
	end
	if b.Percentage <= low then
		return "low"
	end
end

-- Seconds until full or empty, if UPower knows (0 means it doesn't).
local function remaining()
	if b.State == CHARGING and (b.TimeToFull or 0) > 0 then
		return b.TimeToFull
	end
	if b.State == DISCHARGING and (b.TimeToEmpty or 0) > 0 then
		return b.TimeToEmpty
	end
end

local function short(s) -- "2:05"
	local m = s // 60
	return string.format("%d:%02d", m // 60, m % 60)
end

local function long(s) -- "2 h 5 min"
	local m = (s + 30) // 60
	if m < 60 then
		return m .. " min"
	end
	return string.format("%d h %d min", m // 60, m % 60)
end

-- -- notifications -------------------------------------------------------------

local function close_note()
	wanted = false
	if note_id then
		dock.emit("notifications.close", note_id)
		note_id = nil
	end
	dock.attention.clear("battery")
end

-- Post `p`, in place of the one showing. `fallback()` runs if no plugin
-- takes notifications.
local function post(p, fallback)
	p.app, p.category, p.tag = "Battery", "device", "battery"
	p.replaces = note_id
	wanted = true
	dock.ask("notifications.post", p, function(id)
		if not id then
			if fallback then
				fallback()
			end
			return
		end
		note_id = id
		-- Plugged in while the server was answering.
		if not wanted then
			close_note()
		end
	end)
end

local function warn(lv)
	local pct = math.floor(percent() + 0.5)
	local s = remaining()
	local body = pct .. "%" .. (s and (" · " .. long(s) .. " left") or "")
	if lv == "critical" then
		post({
			summary = "Battery critically low",
			body = body .. ". Plug in the charger.",
			icon = "battery-caution-symbolic",
			urgency = "critical",
			timeout = 0, -- until it is plugged in
			value = pct,
			sound = "battery-caution",
		}, function()
			dock.attention({ key = "battery", style = "pulse", color = RED, pulses = 0, reveal = true })
		end)
	else
		post({
			summary = "Battery low",
			body = body,
			icon = "battery-low-symbolic",
			urgency = "normal",
			value = pct,
			sound = "battery-low",
		}, function()
			dock.attention({ key = "battery", style = "pulse", color = ORANGE, pulses = 3 })
			pulses = pulses + 1
			local mine = pulses
			dock.timer(6000, function()
				if mine == pulses and warned == "low" then
					dock.attention.clear("battery")
				end
			end)
		end)
	end
end

-- After every change: warn of a new, worse level; take the warning back
-- once it is over; and say when charging is done.
local function check()
	local lv = level()
	if lv and (not warned or RANK[lv] > RANK[warned]) then
		warned = lv
		if notify then
			warn(lv)
		end
	elseif not lv and warned then
		warned = nil
		close_note()
	end
	if notify_full and b.State == FULL and was == CHARGING then
		post({
			summary = "Battery fully charged",
			body = "You can unplug the charger.",
			icon = "battery-full-charged-symbolic",
			urgency = "low",
			transient = true,
		})
	end
	was = b.State
end

local function apply(props)
	for k, v in pairs(props) do
		b[k] = v
	end
	check()
	dock.redraw()
end

function P.setup(opts)
	if type(opts.low) == "number" then
		low = opts.low
	end
	if type(opts.critical) == "number" then
		critical = opts.critical
	end
	if type(opts.notify) == "boolean" then
		notify = opts.notify
	end
	if type(opts.notify_full) == "boolean" then
		notify_full = opts.notify_full
	end
	-- Wider along a bottom dock only; a side dock keeps square tiles.
	local span = (opts.span == "wide" or opts.span == "extra-wide") and opts.span or "normal"
	dock.span({ horizontal = span, vertical = "normal" })
	local bus = dock.dbus.system()
	bus:get_all(DEST, PATH, IFACE, function(props, err)
		if props then
			apply(props)
		else
			print(err)
		end
	end)
	bus:watch_props(DEST, PATH, IFACE, apply)
end

-- -- drawing ---------------------------------------------------------------------
-- The ring is in the 100 x 100 square at the viewbox's left, in layers: the
-- dial, eased to the charge; what moves on it; and the text, still.

-- The disc, the track, and the arc around `t` of the ring.
local function dial(c, t)
	t = t or 0
	c:circle({ x = 50, y = 50, r = 48, fill = theme.surface })
	c:circle({ x = 50, y = 50, r = 38, stroke = theme.track, width = 10 })
	if t > 0.005 then
		c:arc({ x = 50, y = 50, r = 38, from = TOP, to = TOP + t * TAU, stroke = color(), width = 10, cap = "round" })
	end
end

-- Charging, once a loop: a glint runs along the arc, and the bolt swells.
local function charging(c, t)
	t = t or 0
	local a = math.sin(math.pi * t) -- 0 at both ends of the loop
	local sweep = percent() / 100 * TAU
	if sweep > 0.1 then
		local len = math.min(0.7, sweep)
		local from = TOP + (sweep - len) * t
		c:arc({
			x = 50,
			y = 50,
			r = 38,
			from = from,
			to = from + len,
			stroke = alpha("#ffffff", 0.5 * a),
			width = 5,
			cap = "round",
		})
	end
	c:save()
	c:translate(50, 29.5)
	c:scale(1 + 0.15 * a)
	c:translate(-50, -29.5)
	c:path({ d = "M 52 22 L 45 31 L 50 31 L 48 37 L 55 28 L 50 28 Z", fill = alpha(GREEN, 0.6 + 0.4 * a) })
	c:restore()
end

-- Critical, there and back: the empty track and the disc's edge glow red.
local function alert(c, t)
	t = t or 0
	local sweep = percent() / 100 * TAU
	c:arc({
		x = 50,
		y = 50,
		r = 38,
		from = TOP + sweep,
		to = TOP + TAU,
		stroke = alpha(RED, 0.1 + 0.35 * t),
		width = 10,
	})
	c:circle({ x = 50, y = 50, r = 47, stroke = alpha(RED, 0.9 * t), width = 2 })
end

-- The charge, and with `time`, the remaining time under it.
local function numbers(c, time)
	c:text({
		math.floor(percent() + 0.5) .. "%",
		x = 50,
		y = 50,
		size = 20,
		bold = true,
		align = "center",
		color = theme.text,
	})
	local s = remaining()
	if time and s then
		c:text({ short(s), x = 50, y = 68, size = 11, align = "center", color = theme.muted })
	end
end

-- The ring's layers in a stack (`props`), in a viewbox `w` wide. `over(c)`
-- draws the text.
local function ring(props, w, over)
	local vb = { w, 100 }
	props[#props + 1] = ui.canvas({
		key = "dial",
		viewbox = vb,
		frames = 60,
		value = percent() / 100,
		from = 0, -- fills up the first time it shows
		transition = 900,
		easing = "in-out",
		draw = dial,
	})
	if b.State == CHARGING then
		props[#props + 1] = ui.canvas({ key = "charging", viewbox = vb, frames = 40, loop = 2.4, draw = charging })
	elseif level() == "critical" then
		props[#props + 1] =
			ui.canvas({ key = "alert", viewbox = vb, frames = 16, loop = 0.9, mirror = true, draw = alert })
	end
	props[#props + 1] = ui.canvas({ viewbox = vb, draw = over })
	return ui.stack(props)
end

local function with_time(c)
	numbers(c, true)
end

function P.icon(tile)
	if not b.Percentage or b.IsPresent == false then
		return nil
	end -- the placeholder
	if tile.span == "normal" then
		return ring({}, 100, with_time)
	end
	local span = tile.span == "wide" and 1.5 or 2
	local extra = 100 * (span - 1)
	return ring({}, 100 + extra, function(c)
		numbers(c, false)
		local s = remaining()
		local x, size = 100 + extra / 2, math.min(30, extra * 0.4)
		local main = s and short(s) or (b.State == FULL and "Full" or "–")
		local sub = s and (b.State == CHARGING and "to full" or "left")
		c:text({
			main,
			x = x,
			y = sub and 42 or 50,
			size = size,
			bold = true,
			align = "center",
			color = b.State == CHARGING and color() or theme.text,
		})
		if sub then
			c:text({ sub, x = x, y = 42 + size, size = size * 0.6, align = "center", color = theme.muted })
		end
	end)
end

function P.label()
	if not b.Percentage then
		return nil
	end
	local text = math.floor(b.Percentage + 0.5) .. "%"
	local s = remaining()
	if s then
		return text .. " · " .. long(s) .. (b.State == CHARGING and " until full" or " left")
	end
	if b.State == FULL then
		return text .. " · Fully charged"
	end
	return text
end

-- Shown on hover, after the widget's popup-delay.
function P.popup()
	if not b.Percentage or b.IsPresent == false then
		return ui.col({ padding = 16, ui.text({ "No battery found", style = "muted" }) })
	end
	local rows = { columns = { "auto", "1fr" }, gap = 16, row_gap = 6, width = "100%" }
	local function add(name, value, tint)
		rows[#rows + 1] = ui.text({ name, style = "muted" })
		rows[#rows + 1] = ui.text({ value, align = "end", color = tint })
	end
	local lv = level()
	add("Status", STATES[b.State] or "Unknown", lv == "critical" and RED or lv == "low" and ORANGE or nil)
	local s = remaining()
	if s then
		add(b.State == CHARGING and "Full in" or "Remaining", long(s))
	end
	if (b.EnergyRate or 0) > 0 then
		add(b.State == CHARGING and "Charging at" or "Using", string.format("%.1f W", b.EnergyRate))
	end
	if (b.EnergyFull or 0) > 0 then
		add("Energy", string.format("%.1f / %.1f Wh", b.Energy or 0, b.EnergyFull))
	end
	return ui.col({
		padding = 16,
		gap = 12,
		width = 260,
		align = "center",
		ui.text({ "Battery", style = "title" }),
		ring({ width = 120, height = 120 }, 100, with_time),
		ui.grid(rows),
	})
end

return P
