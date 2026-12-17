-- The weather: the sky as it is outside, drawn. A card whose backdrop is
-- the sky (clear blue, overcast grey, a starry night, a sunset), with the
-- weather drawn on it, the temperature, and a few days ahead. Swipe it
-- (or turn the wheel over it) for more cards: the next hours, the
-- temperature over the next day, and the wind. From Open-Meteo
-- (https://open-meteo.com): free, no account and no key.
--
-- Standalone on the dock, pinned as `@weather` (`wl-dock pin @weather`);
-- the tile is a small sky with the temperature, the label says the
-- weather, and a click opens the card:
--
--   [widget.weather]
--   name = "Weather"
--   location = "Stockholm"
--
-- On the desktop (wl-wallpaper):
--
--   [desktop.weather]
--   anchor = "top-left"
--   location = "Stockholm"
--
-- Options (all optional):
--
--   location = "auto"      # A place name ("Paris", or "Paris, US" to pick
--                          # among places of that name by country or
--                          # region), or "auto": where your IP address is
--                          # (from ipinfo.io)
--   latitude = 59.33       # With longitude: this place, without looking
--   longitude = 18.07      # anything up (name it with `title`)
--   title = "Home"         # The name shown; default: the place's
--   units = "auto"         # "metric" (°C), "imperial" (°F), or "auto":
--                          # imperial in a US, Liberian or Burmese locale,
--                          # else metric
--   days = 4               # Days ahead shown under it, 0–7 (0: none)
--   cards = ["now", "hourly", "temperature", "wind"]
--                          # The cards to swipe between, in order
--   wind = "auto"          # "m/s", "km/h", "mph" or "kn"; "auto": mph
--                          # with imperial units, else km/h
--   interval = 20          # Minutes between updates, at least 10
--   animate = true         # The weather moves: rain falls, clouds drift
--   size = 320             # Desktop: the card's width in pixels
--   face = true            # Draw the sky as the icon (on an app: off)
--
-- It needs `curl`. Forecasts are kept in $XDG_CACHE_HOME/wl-shell/weather/,
-- so the dock and the desktop share one, and a restart shows the last one
-- at once. `file` reads an Open-Meteo forecast (JSON) from a file
-- instead of asking, for trying out looks offline.

local ui = shell.ui
local P = { api = 1, popup_on = "click" }

-- Options --------------------------------------------------------------------

local location = "auto"
local lat, lon, title
local units = "metric"
local days = 4
local cards = { "now", "hourly", "temperature", "wind" }
local wind_unit = "km/h"
local interval = 20 * 60
local animate = true
local size = 320
local face = shell.app == nil
local file

-- State ----------------------------------------------------------------------

local place -- { name =, lat =, lon = }
local data -- the decoded forecast
local fetched -- when (os.time()) it came
local err -- why the last update failed
local fetching, failures, timer = false, 0, nil
-- The card showing, from 1 (the cards are its pages).
local page = 1

-- Colors ---------------------------------------------------------------------

local function rgb(hex)
	hex = hex:gsub("^#", "")
	return tonumber(hex:sub(1, 2), 16), tonumber(hex:sub(3, 4), 16), tonumber(hex:sub(5, 6), 16)
end

local function hex(r, g, b, a)
	local function c(v)
		return math.max(0, math.min(255, math.floor(v + 0.5)))
	end
	local s = string.format("#%02X%02X%02X", c(r), c(g), c(b))
	if a then
		s = s .. string.format("%02X", c(a * 255))
	end
	return s
end

-- `a` toward `b` by `t` (0–1).
local function mix(a, b, t)
	local r1, g1, b1 = rgb(a)
	local r2, g2, b2 = rgb(b)
	return hex(r1 + (r2 - r1) * t, g1 + (g2 - g1) * t, b1 + (b2 - b1) * t)
end

-- `color` at opacity `a`.
local function alpha(color, a)
	local r, g, b = rgb(color)
	return hex(r, g, b, math.max(0, math.min(1, a)))
end

local function luminance(color)
	local r, g, b = rgb(color)
	return (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255
end

-- Conditions -------------------------------------------------------------------

-- WMO weather codes: the kind of sky, its name, and how heavy (1–3).
local CODES = {
	[0] = { "clear", "Clear", 0 },
	[1] = { "clear", "Mostly clear", 0 },
	[2] = { "partly", "Partly cloudy", 0 },
	[3] = { "cloudy", "Overcast", 0 },
	[45] = { "fog", "Fog", 0 },
	[48] = { "fog", "Freezing fog", 0 },
	[51] = { "drizzle", "Light drizzle", 1 },
	[53] = { "drizzle", "Drizzle", 2 },
	[55] = { "drizzle", "Heavy drizzle", 3 },
	[56] = { "drizzle", "Freezing drizzle", 1 },
	[57] = { "drizzle", "Freezing drizzle", 2 },
	[61] = { "rain", "Light rain", 1 },
	[63] = { "rain", "Rain", 2 },
	[65] = { "rain", "Heavy rain", 3 },
	[66] = { "sleet", "Freezing rain", 1 },
	[67] = { "sleet", "Freezing rain", 2 },
	[71] = { "snow", "Light snow", 1 },
	[73] = { "snow", "Snow", 2 },
	[75] = { "snow", "Heavy snow", 3 },
	[77] = { "snow", "Snow grains", 1 },
	[80] = { "rain", "Light showers", 1 },
	[81] = { "rain", "Showers", 2 },
	[82] = { "rain", "Heavy showers", 3 },
	[85] = { "snow", "Snow showers", 2 },
	[86] = { "snow", "Heavy snow showers", 3 },
	[95] = { "storm", "Thunderstorm", 2 },
	[96] = { "storm", "Thunderstorm, hail", 3 },
	[99] = { "storm", "Thunderstorm, hail", 3 },
}

local function condition(code)
	local c = type(code) == "number" and CODES[math.floor(code)]
	if c then
		return c[1], c[2], c[3]
	end
	return "cloudy", "Unknown", 0
end

-- The sky's gradient (top, bottom) for a kind at a time of day.
local SKY = {
	day = {
		clear = { "#2B79D6", "#8DCBFF" },
		partly = { "#3A7FCC", "#A6CEF0" },
		cloudy = { "#677D96", "#B0BFCE" },
		fog = { "#7D8A99", "#C6CED7" },
		drizzle = { "#516B88", "#91A6BC" },
		rain = { "#3F536B", "#7A8FA6" },
		sleet = { "#4F6580", "#9AACBF" },
		snow = { "#6F8CAE", "#D6E2EE" },
		storm = { "#272C42", "#585B76" },
	},
	night = {
		clear = { "#060E22", "#1F3566" },
		partly = { "#0B1630", "#283A61" },
		cloudy = { "#161D2A", "#343F51" },
		fog = { "#1F2631", "#454E5C" },
		drizzle = { "#111926", "#314156" },
		rain = { "#0E1520", "#2C3A4E" },
		sleet = { "#131C2B", "#38475D" },
		snow = { "#1B2740", "#4A5C7D" },
		storm = { "#0B0C18", "#2A2842" },
	},
	dawn = {
		clear = { "#36488A", "#F3A675" },
		partly = { "#40508A", "#E5A487" },
	},
	dusk = {
		clear = { "#262E68", "#EE8656" },
		partly = { "#33396F", "#D9876F" },
	},
}

local function sky(kind, phase)
	local s = SKY[phase] and SKY[phase][kind]
	if s then
		return s[1], s[2]
	end
	-- Twilight under clouds: between day and night.
	local d, n = SKY.day[kind] or SKY.day.cloudy, SKY.night[kind] or SKY.night.cloudy
	return mix(d[1], n[1], 0.45), mix(d[2], n[2], 0.35)
end

-- "2026-12-17T08:41" (the place's own time) as a number to compare with
-- others like it.
local function stamp(s)
	local y, m, d, H, M = tostring(s or ""):match("(%d+)-(%d+)-(%d+)T?(%d*):?(%d*)")
	if not y then
		return nil
	end
	return os.time({
		year = tonumber(y),
		month = tonumber(m),
		day = tonumber(d),
		hour = tonumber(H) or 12,
		min = tonumber(M) or 0,
	})
end

-- What the sky looks like now: { kind, name, heavy, phase, light, top,
-- bottom, fg, muted, temp, high, low }.
local function now()
	if not data then
		return nil
	end
	local cur, daily = data.current or {}, data.daily or {}
	local kind, name, heavy = condition(cur.weather_code)
	local light = cur.is_day ~= 0
	local phase = light and "day" or "night"
	local t = stamp(cur.time)
	local rise = stamp(daily.sunrise and daily.sunrise[1])
	local set = stamp(daily.sunset and daily.sunset[1])
	if t and rise and math.abs(t - rise) <= 45 * 60 then
		phase = "dawn"
	elseif t and set and math.abs(t - set) <= 45 * 60 then
		phase = "dusk"
	end
	local top, bottom = sky(kind, phase)
	local dark = luminance(mix(top, bottom, 0.3)) > 0.62
	return {
		kind = kind,
		name = name,
		heavy = heavy,
		phase = phase,
		light = light,
		top = top,
		bottom = bottom,
		fg = dark and "#1C2633" or "#FFFFFF",
		muted = dark and "#1C2633A6" or "#FFFFFFB8",
		temp = cur.temperature_2m,
		high = daily.temperature_2m_max and daily.temperature_2m_max[1],
		low = daily.temperature_2m_min and daily.temperature_2m_min[1],
	}
end

local function degrees(v)
	if type(v) ~= "number" then
		return "–"
	end
	local n = math.floor(v + 0.5)
	if n < 0 then
		return "−" .. -n .. "°"
	end
	return n .. "°"
end

-- Shapes -------------------------------------------------------------------------

-- How far in from the side a rounded rect `h` high with corners `r` is at `y`.
local function inset(y, h, r)
	local d
	if y < r then
		d = r - y
	elseif y > h - r then
		d = y - (h - r)
	else
		return 0
	end
	return r - math.sqrt(math.max(0, r * r - d * d))
end

local function polygon(c, pts, fill)
	local d = { string.format("M %.2f %.2f", pts[1][1], pts[1][2]) }
	for i = 2, #pts do
		d[#d + 1] = string.format("L %.2f %.2f", pts[i][1], pts[i][2])
	end
	d[#d + 1] = "Z"
	c:path({ d = table.concat(d, " "), fill = fill })
end

-- The rounded rect's edges between `y0` and `y1`: the left side going up
-- and the right going down, appended to `pts`.
local function sides(pts, w, h, r, y0, y1)
	local ys = { y0 }
	if r > 0 then
		for y = math.ceil(y0), math.floor(y1) do
			if y > y0 and y < y1 and (y < r or y > h - r) then
				ys[#ys + 1] = y
			end
		end
	end
	ys[#ys + 1] = y1
	for i = 1, #ys do
		pts[#pts + 1] = { w - inset(ys[i], h, r), ys[i] }
	end
	for i = #ys, 1, -1 do
		pts[#pts + 1] = { inset(ys[i], h, r), ys[i] }
	end
end

-- A vertical gradient filling a `w`×`h` rect with corners `r`, in bands
-- (a canvas has no gradients), each a little over the next so no seam
-- shows.
local function gradient(c, w, h, r, top, bottom)
	local n = 72
	for i = 0, n - 1 do
		local y0, y1 = h * i / n, math.min(h, h * (i + 1) / n + 0.8)
		local t = ((i + 0.5) / n) ^ 1.15
		local pts = {}
		sides(pts, w, h, r, y0, y1)
		polygon(c, pts, mix(top, bottom, t))
	end
end

-- A hill along the bottom, its top at `base`·h, waving by `amp`.
local function hill(c, w, h, r, base, amp, freq, shift, fill)
	local function top(x)
		return h * base + amp * math.sin((x / w) * freq * 2 * math.pi + shift)
	end
	local pts = {}
	for i = 0, 24 do
		local x = w * i / 24
		local y = top(x)
		local e = inset(y, h, r)
		pts[#pts + 1] = { math.min(math.max(x, e), w - e), y }
	end
	for y = math.ceil(top(w)), h do
		pts[#pts + 1] = { w - inset(y, h, r), y }
	end
	for y = h, math.ceil(top(0)), -1 do
		pts[#pts + 1] = { inset(y, h, r), y }
	end
	polygon(c, pts, fill)
end

-- A disc at (`x`, `y`), `rad` across, cut to the rounded rect.
local function glow(c, x, y, rad, w, h, r, fill)
	local right, left = {}, {}
	local y0, y1 = math.max(0, y - rad), math.min(h, y + rad)
	local n = math.max(8, math.min(48, math.ceil((y1 - y0) / 3)))
	for i = 0, n do
		local yy = y0 + (y1 - y0) * i / n
		local hw = math.sqrt(math.max(0, rad * rad - (yy - y) * (yy - y)))
		local e = inset(yy, h, r)
		local a, b = math.max(x - hw, e), math.min(x + hw, w - e)
		if b > a then
			right[#right + 1] = { b, yy }
			left[#left + 1] = { a, yy }
		end
	end
	if #right < 2 then
		return
	end
	for i = #left, 1, -1 do
		right[#right + 1] = left[i]
	end
	polygon(c, right, fill)
end

-- A soft light at (`x`, `y`) fading out to `rad`: discs over discs.
local function halo(c, x, y, rad, w, h, r, color, strength)
	local n = 28
	for i = 1, n do
		glow(c, x, y, rad * (1 - (i - 1) / n) ^ 1.3, w, h, r, alpha(color, strength / n))
	end
end

-- A soft full-width strip of mist from `y`, `t` thick.
local function mist(c, w, h, r, y, t, a)
	for i = 1, 4 do
		local grow = t * (1 - (i - 1) / 4)
		local y0 = math.max(0, y + (t - grow) / 2)
		local pts = {}
		sides(pts, w, h, r, y0, math.min(h, y0 + grow))
		polygon(c, pts, alpha("#FFFFFF", a / 4))
	end
end

-- A little pseudo-random generator, so the stars stay where they are.
local function random(seed)
	local s = seed
	return function()
		s = (s * 1103515245 + 12345) % 2147483648
		return s / 2147483648
	end
end

-- The sky behind a card (or a tile): its gradient, light, and ground.
local function backdrop(c, w, h, r, look)
	gradient(c, w, h, r, look.top, look.bottom)
	local kind, phase = look.kind, look.phase
	local open = kind == "clear" or kind == "partly"
	local m = math.min(w, h)
	if phase == "night" and open then
		local rnd = random(7)
		for _ = 1, math.floor(w * h / 1800) do
			local x, y = r + rnd() * (w - 2 * r), r * 0.6 + rnd() * h * 0.55
			local big = rnd()
			-- Fainter behind the text, on the left.
			local a = (0.25 + big * 0.6) * (x < w * 0.5 and 0.45 or 1)
			c:circle({ x = x, y = y, r = 0.5 + big * 0.9 * m / 200, fill = alpha("#FFFFFF", a) })
		end
	elseif phase == "day" and open then
		-- The sun's warmth, from the top right.
		halo(c, w * 0.82, h * 0.1, m * 0.75, w, h, r, "#FFF4CC", 0.32)
	elseif phase == "dawn" or phase == "dusk" then
		-- The sun low, behind the hills.
		local x = w * (phase == "dawn" and 0.25 or 0.75)
		halo(c, x, h * 0.86, m * 0.85, w, h, r, "#FFD9A0", 0.45)
	end
	if kind == "fog" then
		for i = 0, 3 do
			mist(c, w, h, r, h * (0.22 + i * 0.18), m * 0.09, 0.14)
		end
	elseif kind == "rain" or kind == "storm" or kind == "drizzle" or kind == "sleet" then
		local rnd = random(3)
		local n = kind == "drizzle" and 14 or 26
		for _ = 1, n do
			local x, y = r + rnd() * (w - 2 * r), rnd() * h * 0.75 + r * 0.5
			local l = m * (0.05 + rnd() * 0.06)
			c:line({ x1 = x, y1 = y, x2 = x - l * 0.3, y2 = y + l, stroke = alpha("#FFFFFF", 0.1), width = m / 160 })
		end
	elseif kind == "snow" then
		local rnd = random(5)
		for _ = 1, 22 do
			c:circle({
				x = r + rnd() * (w - 2 * r),
				y = r * 0.5 + rnd() * h * 0.75,
				r = m * (0.006 + rnd() * 0.01),
				fill = alpha("#FFFFFF", 0.35),
			})
		end
	end
	-- The ground: snowy under snow, else a shade of the sky.
	local ground = (kind == "snow") and "#F2F6FA" or (phase == "night" and "#05080F" or "#1A2433")
	local amount = (kind == "snow") and 0.3 or 0.16
	hill(c, w, h, r, 0.84, h * 0.035, 1.3, 0.6, mix(look.bottom, ground, amount))
	hill(c, w, h, r, 0.91, h * 0.03, 0.8, 2.4, mix(look.bottom, ground, amount * 1.9))
end

-- The weather, drawn in a 100×100 box. `t` (0–1) is where in its loop it is.

local function sun(c, x, y, r, t)
	c:circle({ x = x, y = y, r = r * 1.95, fill = "#FFD54A1A" })
	c:circle({ x = x, y = y, r = r * 1.5, fill = "#FFD54A2B" })
	c:save()
	c:translate(x, y)
	c:rotate(t * math.pi / 4)
	for i = 0, 7 do
		c:save()
		c:rotate(i * math.pi / 4)
		c:line({ x1 = 0, y1 = -r * 1.3, x2 = 0, y2 = -r * 1.62, stroke = "#FFC63A", width = r * 0.17, cap = "round" })
		c:restore()
	end
	c:restore()
	c:circle({ x = x, y = y, r = r, fill = "#FFAE2E" })
	c:circle({ x = x - r * 0.1, y = y - r * 0.1, r = r * 0.86, fill = "#FFC940" })
	c:circle({ x = x - r * 0.32, y = y - r * 0.32, r = r * 0.36, fill = "#FFE38A" })
end

-- A four-pointed twinkle.
local function sparkle(c, x, y, s, a)
	local d = string.format(
		"M %f %f Q %f %f %f %f Q %f %f %f %f Q %f %f %f %f Q %f %f %f %f Z",
		x,
		y - s,
		x,
		y,
		x + s,
		y,
		x,
		y,
		x,
		y + s,
		x,
		y,
		x - s,
		y,
		x,
		y,
		x,
		y - s
	)
	c:path({ d = d, fill = alpha("#FFF6D8", a) })
end

local function moon(c, x, y, r, t)
	c:circle({ x = x, y = y, r = r * 1.8, fill = "#E8F0FF12" })
	c:circle({ x = x, y = y, r = r * 1.4, fill = "#E8F0FF1C" })
	-- A crescent: the disc less one like it, up and to the right.
	local th, d = -math.pi / 4, r * 0.95
	local a0 = math.acos(d / (2 * r))
	local ix, iy = x + d * math.cos(th), y + d * math.sin(th)
	local pts = {}
	for i = 0, 28 do
		local a = th + a0 + (2 * math.pi - 2 * a0) * i / 28
		pts[#pts + 1] = { x + r * math.cos(a), y + r * math.sin(a) }
	end
	for i = 0, 20 do
		local a = th + math.pi + a0 - 2 * a0 * i / 20
		pts[#pts + 1] = { ix + r * math.cos(a), iy + r * math.sin(a) }
	end
	polygon(c, pts, "#F4ECD2")
	c:circle({ x = x - r * 0.45, y = y + r * 0.2, r = r * 0.12, fill = "#E2D7B8" })
	c:circle({ x = x - r * 0.2, y = y + r * 0.55, r = r * 0.08, fill = "#E2D7B8" })
	local tw = 0.5 + 0.5 * math.sin(t * 2 * math.pi)
	sparkle(c, x + r * 1.25, y - r * 0.2, r * 0.22, 0.4 + 0.6 * tw)
	sparkle(c, x + r * 0.7, y + r * 1.05, r * 0.15, 1 - 0.6 * tw)
end

local function cloud(c, x, y, s, fill, shade)
	local function blob(dy, col)
		c:rect({ x = x - 30 * s, y = y - 2 * s + dy, w = 60 * s, h = 18 * s, radius = 9 * s, fill = col })
		c:circle({ x = x - 14 * s, y = y + 1 * s + dy, r = 13 * s, fill = col })
		c:circle({ x = x + 3 * s, y = y - 8 * s + dy, r = 18 * s, fill = col })
		c:circle({ x = x + 19 * s, y = y + 3 * s + dy, r = 11 * s, fill = col })
	end
	blob(3 * s, shade)
	blob(0, fill)
	-- Light on its top.
	c:circle({ x = x - 1 * s, y = y - 13 * s, r = 9 * s, fill = alpha("#FFFFFF", 0.35) })
end

-- Clouds' colors: light by day, moonlit by night, dark in a storm.
local function cloud_ink(kind, light, back)
	local fill, shade = "#F7F9FC", "#CED8E3"
	if kind == "rain" or kind == "sleet" then
		fill, shade = "#D6DEE7", "#A6B2C0"
	elseif kind == "storm" then
		fill, shade = "#99A3B3", "#6C7586"
	elseif kind == "cloudy" or kind == "fog" or kind == "drizzle" then
		fill, shade = "#E9EEF3", "#BCC7D2"
	end
	if back then
		fill, shade = mix(fill, "#8C99AA", 0.3), mix(shade, "#8C99AA", 0.3)
	end
	if not light then
		fill, shade = mix(fill, "#6F7F9A", 0.3), mix(shade, "#4E5D78", 0.3)
	end
	return fill, shade
end

-- What falls: `n` of them under the cloud, from y0 to y1.
local function falling(c, kind, n, x0, x1, y0, y1, t)
	for i = 1, n do
		local p = (t + (i * 0.618) % 1) % 1
		local x = x0 + (x1 - x0) * ((i - 0.5) / n) + ((i % 2) * 2 - 1) * 2
		local y = y0 + (y1 - y0) * p
		local fade = math.min(1, (1 - p) * 3, p * 6 + 0.2)
		local flake = kind == "snow" or (kind == "sleet" and i % 2 == 0)
		if flake then
			local sway = math.sin((p + i * 0.3) * 2 * math.pi) * 2.5
			c:circle({ x = x + sway, y = y, r = 2.6, fill = alpha("#FFFFFF", 0.95 * fade) })
		else
			local l = kind == "drizzle" and 4 or 8
			c:line({
				x1 = x + 1.6,
				y1 = y - l / 2,
				x2 = x - 1.6,
				y2 = y + l / 2,
				stroke = alpha("#86CCFF", fade),
				width = kind == "drizzle" and 2.2 or 2.8,
				cap = "round",
			})
		end
	end
end

local BOLT = "M 53 56 L 41 75 L 50 75 L 44 94 L 63 69 L 53 69 L 59 56 Z"

local function glyph(c, look, t)
	t = t or 0.15
	local kind, light = look.kind, look.light
	local drift = math.sin(t * 2 * math.pi) * 1.6
	if kind == "clear" then
		if light then
			sun(c, 50, 50, 21, t)
		else
			moon(c, 48, 52, 24, t)
		end
	elseif kind == "partly" then
		if light then
			sun(c, 36, 36, 16, t)
		else
			moon(c, 36, 38, 17, t)
		end
		local f, s = cloud_ink(kind, light)
		cloud(c, 57 + drift, 63, 0.92, f, s)
	elseif kind == "cloudy" or kind == "fog" then
		local f, s = cloud_ink(kind, light, true)
		cloud(c, 38 - drift, 44, 0.72, f, s)
		f, s = cloud_ink(kind, light)
		cloud(c, 57 + drift, kind == "fog" and 54 or 60, 0.95, f, s)
		if kind == "fog" then
			for i, y in ipairs({ 76, 85, 94 }) do
				local dx = math.sin((t + i * 0.3) * 2 * math.pi) * 4
				local w = 54 - i * 6
				c:rect({
					x = 50 - w / 2 + dx,
					y = y - 2.2,
					w = w,
					h = 4.4,
					radius = 2.2,
					fill = alpha("#EEF2F6", 0.9 - i * 0.15),
				})
			end
		end
	else
		local n = ({ drizzle = 4, rain = 5, sleet = 6, snow = 6, storm = 4 })[kind] or 5
		if look.heavy >= 3 then
			n = n + 2
		elseif look.heavy <= 1 then
			n = n - 1
		end
		local fall_t = kind == "snow" and t or (t * 2) % 1
		falling(c, kind, n, 26, 74, 62, 98, fall_t)
		local f, s = cloud_ink(kind, light)
		cloud(c, 50 + drift * 0.5, 42, 0.98, f, s)
		if kind == "storm" then
			local flash = (t > 0.55 and t < 0.65) and 1 or 0
			if flash > 0 then
				c:circle({ x = 52, y = 74, r = 20, fill = "#FFE9803A" })
			end
			c:path({ d = BOLT, fill = "#FFD23F" })
		end
	end
end

-- How fast each kind moves: seconds per loop.
local LOOP = { clear = 12, partly = 10, cloudy = 10, fog = 10, drizzle = 3, rain = 2.4, sleet = 3, snow = 6, storm = 3 }

-- The weather as a node `d` pixels across, moving if `animate`.
local function picture(look, d, moving)
	local node = { viewbox = { 100, 100 }, width = d, height = d }
	if moving and animate then
		node.key = "glyph:" .. look.kind .. (look.light and ":day" or ":night") .. ":" .. d
		node.frames = 30
		node.loop = LOOP[look.kind] or 8
		node.draw = function(c, t)
			glyph(c, look, t)
		end
	else
		node.draw = function(c)
			glyph(c, look, nil)
		end
	end
	return ui.canvas(node)
end

-- The card --------------------------------------------------------------------------

local function ahead(look, k)
	local daily = data.daily or {}
	local row = { justify = "between", align = "end" }
	local times = daily.time or {}
	for i = 2, math.min(#times, days + 1) do
		local kind, _, heavy = condition(daily.weather_code and daily.weather_code[i])
		local t = stamp(times[i])
		row[#row + 1] = ui.col({
			align = "center",
			gap = math.floor(2 * k),
			width = math.floor(52 * k),
			ui.text({ t and os.date("%a", t) or "", size = 12 * k, weight = "medium", color = look.muted }),
			picture({ kind = kind, light = true, heavy = heavy }, math.floor(30 * k), false),
			ui.row({
				gap = math.floor(5 * k),
				ui.text({
					degrees(daily.temperature_2m_max and daily.temperature_2m_max[i]),
					size = 12.5 * k,
					weight = "medium",
					color = look.fg,
				}),
				ui.text({
					degrees(daily.temperature_2m_min and daily.temperature_2m_min[i]),
					size = 12.5 * k,
					color = look.muted,
				}),
			}),
		})
	end
	return ui.row(row)
end

-- The hours ahead -------------------------------------------------------------------

local function at(list, i)
	local v = type(list) == "table" and list[i]
	return type(v) == "number" and v or nil
end

-- The hours from the one it is now in, at most `n`: { t, temp, kind,
-- heavy, light, rain (chance, %), mm, wind, gusts, dir }.
local function hours(n)
	local h = data and data.hourly
	if type(h) ~= "table" or type(h.time) ~= "table" then
		return {}
	end
	local cur = stamp(data.current and data.current.time) or os.time()
	local first = 1
	for i, s in ipairs(h.time) do
		local t = stamp(s)
		if t and t <= cur then
			first = i
		end
	end
	local out = {}
	for i = first, math.min(#h.time, first + n - 1) do
		local kind, _, heavy = condition(h.weather_code and h.weather_code[i])
		out[#out + 1] = {
			t = stamp(h.time[i]),
			temp = at(h.temperature_2m, i),
			kind = kind,
			heavy = heavy,
			light = at(h.is_day, i) ~= 0,
			rain = at(h.precipitation_probability, i),
			mm = at(h.precipitation, i),
			wind = at(h.wind_speed_10m, i),
			gusts = at(h.wind_gusts_10m, i),
			dir = at(h.wind_direction_10m, i),
		}
	end
	return out
end

-- An hour as the place says it: "14", or "2pm".
local function hour(t)
	if not t then
		return ""
	end
	if units == "imperial" then
		return (os.date("%I%p", t):gsub("^0", ""):lower())
	end
	return os.date("%H", t)
end

-- Wind: the unit's name, and its speed in m/s (for how strong it is).
local WIND = {
	["m/s"] = { param = "ms", per = 1 },
	["km/h"] = { param = "kmh", per = 1 / 3.6 },
	mph = { param = "mph", per = 0.44704 },
	kn = { param = "kn", per = 0.514444 },
}

local function speed(v)
	if type(v) ~= "number" then
		return "–"
	end
	return tostring(math.floor(v + 0.5))
end

-- The Beaufort scale's names, by their least speed in m/s.
local BEAUFORT = {
	{ 32.7, "Hurricane-force wind" },
	{ 28.5, "Violent storm" },
	{ 24.5, "Storm" },
	{ 20.8, "Strong gale" },
	{ 17.2, "Gale" },
	{ 13.9, "Near gale" },
	{ 10.8, "Strong breeze" },
	{ 8.0, "Fresh breeze" },
	{ 5.5, "Moderate breeze" },
	{ 3.4, "Gentle breeze" },
	{ 1.6, "Light breeze" },
	{ 0.5, "Light air" },
}

local function strength(v)
	local ms = (v or 0) * WIND[wind_unit].per
	for _, b in ipairs(BEAUFORT) do
		if ms >= b[1] then
			return b[2]
		end
	end
	return "Calm"
end

local COMPASS = { "north", "northeast", "east", "southeast", "south", "southwest", "west", "northwest" }

local function compass(dir)
	return COMPASS[math.floor(((dir or 0) % 360 + 22.5) / 45) % 8 + 1]
end

-- An arrow `d` across pointing the way wind from `dir` (degrees) blows.
local function arrow(dir, d, color)
	return ui.canvas({
		viewbox = { 100, 100 },
		width = d,
		height = d,
		draw = function(c)
			if not dir then
				return
			end
			c:save()
			c:translate(50, 50)
			c:rotate(math.rad(dir + 180))
			c:path({ d = "M 0 -40 L 22 2 L 6 -4 L 6 38 L -6 38 L -6 -4 L -22 2 Z", fill = color })
			c:restore()
		end,
	})
end

-- The card --------------------------------------------------------------------------

-- The pages there are, in the order `cards` asks for: those with what
-- they need in the forecast.
local function pages_shown()
	local has_hours = #hours(2) > 0
	local out = {}
	for _, name in ipairs(cards) do
		if name == "now" or has_hours then
			out[#out + 1] = name
		end
	end
	return out
end

-- A page's top line: the place, and what the page shows.
local function header(look, k, what)
	local name = title or (place and place.name) or ""
	return ui.row({
		align = "center",
		ui.text({ name, size = 15 * k, weight = "bold", color = look.fg, max_lines = 1, grow = 1 }),
		ui.text({ what, size = 13 * k, weight = "medium", color = look.muted, max_lines = 1 }),
	})
end

-- The sky now: the temperature, the weather, and the days ahead.
local function now_page(look, k, s)
	local name = title or (place and place.name) or ""
	local col = {
		ui.row({
			align = "start",
			ui.col({
				grow = 1,
				gap = 0,
				name ~= "" and ui.text({ name, size = 15 * k, weight = "bold", color = look.fg, max_lines = 1 })
					or false,
				ui.text({ degrees(look.temp), size = 58 * k, weight = "light", color = look.fg, max_lines = 1 }),
			}),
			picture(look, math.floor(88 * k), s.moving),
		}),
		ui.text({ look.name, size = 14 * k, weight = "medium", color = look.fg, max_lines = 1 }),
		ui.text({
			"H " .. degrees(look.high) .. "  L " .. degrees(look.low),
			size = 13 * k,
			color = look.muted,
			max_lines = 1,
		}),
	}
	if s.rows then
		col[#col + 1] = ui.spacer({})
		col[#col + 1] = ahead(look, k)
	end
	return col
end

-- One hour: its time, its weather, its temperature, and the chance of
-- rain if there is one.
local function hour_cell(look, k, h, first, d)
	local rain = h.rain and h.rain >= 10 and (math.floor(h.rain / 10 + 0.5) * 10 .. "%") or " "
	return ui.col({
		align = "center",
		gap = math.floor(2 * k),
		width = math.floor(46 * k),
		ui.text({ first and "Now" or hour(h.t), size = 12 * k, weight = "medium", color = look.muted }),
		picture({ kind = h.kind, light = h.light, heavy = h.heavy }, d, false),
		ui.text({ degrees(h.temp), size = 13 * k, weight = "medium", color = look.fg }),
		ui.text({ rain, size = 11 * k, weight = "bold", color = look.muted }),
	})
end

-- The next hours: a row of six, every hour on two rows if there is
-- room, else every other.
local function hourly_page(look, k, s)
	local two = s.room >= 160 * k
	local list = hours(12)
	local function row(from, step)
		local r = { justify = "between", align = "end" }
		for i = from, from + 5 * step, step do
			if list[i] then
				r[#r + 1] = hour_cell(look, k, list[i], i == 1, math.floor((two and 24 or 30) * k))
			end
		end
		return ui.row(r)
	end
	if two then
		return { header(look, k, "Next 12 hours"), ui.spacer({}), row(1, 1), ui.spacer({}), row(7, 1) }
	end
	return { header(look, k, "Next 12 hours"), ui.spacer({}), row(1, 2) }
end

-- The temperature over the next day, with the rain under it.
local function temperature_page(look, k, s)
	local list = hours(25)
	local feels = data.current and data.current.apparent_temperature
	local gw, gh = s.inner, math.max(40, math.floor(s.room - 26 * k))
	local graph = ui.canvas({
		viewbox = { gw, gh },
		width = gw,
		height = gh,
		draw = function(c)
			local temps = {}
			for i, h in ipairs(list) do
				if h.temp then
					temps[#temps + 1] = { i, h.temp }
				end
			end
			if #temps < 2 then
				return
			end
			local lo, hi = math.huge, -math.huge
			for _, p in ipairs(temps) do
				lo, hi = math.min(lo, p[2]), math.max(hi, p[2])
			end
			if hi - lo < 4 then
				local mid = (hi + lo) / 2
				lo, hi = mid - 2, mid + 2
			end
			local size = 11 * k
			local top, bottom, side = size * 1.6, size * 1.8, 6 * k
			local function x(i)
				return side + (gw - 2 * side) * (i - 1) / (#list - 1)
			end
			local function y(v)
				return top + (gh - top - bottom) * (1 - (v - lo) / (hi - lo))
			end
			local base = gh - bottom
			-- The rain: a bar an hour, full at 4 mm.
			local bar = math.max(2, (gw - 2 * side) / #list - 2)
			for i, h in ipairs(list) do
				if h.mm and h.mm > 0 then
					local bh = (gh - top - bottom) * 0.35 * math.min(1, h.mm / 4) + 2
					c:rect({ x = x(i) - bar / 2, y = base - bh, w = bar, h = bh, radius = 1.5, fill = "#86CCFF80" })
				end
			end
			-- Under the line, then the line.
			local d = { string.format("M %.2f %.2f", x(temps[1][1]), base) }
			local line = {}
			for j, p in ipairs(temps) do
				local seg = string.format("%.2f %.2f", x(p[1]), y(p[2]))
				d[#d + 1] = "L " .. seg
				line[#line + 1] = (j == 1 and "M " or "L ") .. seg
			end
			d[#d + 1] = string.format("L %.2f %.2f Z", x(temps[#temps][1]), base)
			c:path({ d = table.concat(d, " "), fill = alpha(look.fg, 0.14) })
			c:path({ d = table.concat(line, " "), stroke = look.fg, width = 2.2 * k, cap = "round" })
			-- The highest and the lowest, marked.
			local hi_at, lo_at = temps[1], temps[1]
			for _, p in ipairs(temps) do
				if p[2] > hi_at[2] then
					hi_at = p
				end
				if p[2] < lo_at[2] then
					lo_at = p
				end
			end
			for _, p in ipairs({ hi_at, lo_at }) do
				local px, py = x(p[1]), y(p[2])
				c:circle({ x = px, y = py, r = 3 * k, fill = look.fg })
				-- The highest over it; the lowest under it, if that
				-- clears the hours.
				local under = p == lo_at and py + size * 2 < base
				local ty = under and py + size * 0.95 or py - size * 0.95
				local align = px < gw * 0.15 and "left" or (px > gw * 0.85 and "right" or "center")
				c:text({ degrees(p[2]), x = px, y = ty, size = size, bold = true, color = look.fg, align = align })
			end
			-- The hours, every sixth.
			for i = 1, #list, 6 do
				local align = i == 1 and "left" or (i == #list and "right" or "center")
				local label = i == 1 and "Now" or hour(list[i].t)
				c:text({ label, x = x(i), y = gh - size * 0.6, size = size, color = look.muted, align = align })
			end
		end,
	})
	local what = type(feels) == "number" and ("Feels like " .. degrees(feels)) or "Next 24 hours"
	return { header(look, k, what), ui.spacer({}), graph }
end

-- The wind now: how strong, from where, its gusts, and the hours ahead.
local function wind_page(look, k, s)
	local cur = data.current or {}
	local v, dir, gusts = cur.wind_speed_10m, cur.wind_direction_10m, cur.wind_gusts_10m
	local rose = ui.canvas({
		viewbox = { 100, 100 },
		width = math.floor(78 * k),
		height = math.floor(78 * k),
		draw = function(c)
			c:circle({ x = 50, y = 50, r = 40, stroke = alpha(look.fg, 0.4), width = 2 })
			for i = 0, 7 do
				c:save()
				c:translate(50, 50)
				c:rotate(i * math.pi / 4)
				c:line({
					x1 = 0,
					y1 = -40,
					x2 = 0,
					y2 = i % 2 == 0 and -33 or -36,
					stroke = alpha(look.fg, 0.6),
					width = 2,
				})
				c:restore()
			end
			c:text({ "N", x = 50, y = 4, size = 11, bold = true, color = look.fg, align = "center" })
			if type(dir) == "number" then
				c:save()
				c:translate(50, 50)
				c:rotate(math.rad(dir + 180))
				c:path({ d = "M 0 -30 L 13 0 L 4 -3 L 4 26 L -4 26 L -4 -3 L -13 0 Z", fill = look.fg })
				c:restore()
			end
		end,
	})
	-- Where from, and the gusts: on a line each where there is room.
	local tall = s.room >= 150 * k
	local from_line = type(dir) == "number" and ("From the " .. compass(dir)) or ""
	local gust_line = type(gusts) == "number" and ("Gusts " .. speed(gusts) .. " " .. wind_unit) or nil
	if not tall and gust_line then
		from_line = from_line ~= "" and (from_line .. ", g" .. gust_line:sub(2)) or gust_line
		gust_line = nil
	end
	local col = {
		header(look, k, "Wind"),
		ui.row({
			align = "center",
			ui.col({
				grow = 1,
				gap = 0,
				ui.row({
					align = "end",
					gap = math.floor(6 * k),
					ui.text({ speed(v), size = 48 * k, weight = "light", color = look.fg, max_lines = 1 }),
					ui.text({ wind_unit, size = 16 * k, weight = "medium", color = look.muted, max_lines = 1 }),
				}),
				ui.text({ strength(v), size = 14 * k, weight = "medium", color = look.fg, max_lines = 1 }),
				ui.text({ from_line, size = 13 * k, color = look.muted, max_lines = 1 }),
				gust_line and ui.text({ gust_line, size = 13 * k, color = look.muted, max_lines = 1 }) or false,
			}),
			rose,
		}),
	}
	-- The hours ahead, if there is room: every other.
	if tall then
		local list = hours(13)
		local r = { justify = "between", align = "end" }
		for i = 3, 13, 2 do
			local h = list[i]
			if h then
				r[#r + 1] = ui.col({
					align = "center",
					gap = math.floor(3 * k),
					width = math.floor(46 * k),
					ui.text({ hour(h.t), size = 12 * k, weight = "medium", color = look.muted }),
					arrow(h.dir, math.floor(20 * k), look.fg),
					ui.text({ speed(h.wind), size = 13 * k, weight = "medium", color = look.fg }),
				})
			end
		end
		col[#col + 1] = ui.spacer({})
		col[#col + 1] = ui.row(r)
	end
	return col
end

local PAGES = { now = now_page, hourly = hourly_page, temperature = temperature_page, wind = wind_page }

-- The card: the sky, and over it its pages, side by side; a swipe (or
-- the wheel) goes from one to the next, with dots for where it is.
local function card(width)
	local look = now()
	if not look then
		return nil
	end
	local shown = pages_shown()
	local many = #shown > 1
	local k = width / 320
	local w = math.floor(width)
	local rows = (days > 0 and data.daily and #(data.daily.time or {}) > 1)
	-- Room under the pages for the dots.
	local dots = many and 14 or 0
	local h = math.floor((rows and 228 or 156) * k) + dots
	local r = 24 * k
	local pad = { math.floor(16 * k), math.floor(20 * k), math.floor(14 * k) + dots, math.floor(20 * k) }
	local s = {
		rows = rows,
		-- The weather on the first page moves only while it shows.
		moving = not many or page == 1,
		inner = w - pad[2] - pad[4],
		room = h - pad[1] - pad[3],
	}
	local function page_of(name)
		local col = PAGES[name](look, k, s)
		col.width, col.height, col.padding = w, h, pad
		return ui.col(col)
	end
	local body
	if many then
		body = {
			key = "weather:pages",
			horizontal = true,
			snap = true,
			width = w,
			height = h,
			dots = look.fg,
			on_page = function(n)
				page = n
				shell.redraw()
			end,
		}
		for _, name in ipairs(shown) do
			body[#body + 1] = page_of(name)
		end
		body = ui.scroll(body)
	else
		body = page_of(shown[1] or "now")
	end
	return ui.stack({
		key = "weather",
		width = w,
		height = h,
		align = "top-left",
		ui.canvas({
			viewbox = { w, h },
			width = w,
			height = h,
			draw = function(c)
				backdrop(c, w, h, r, look)
			end,
		}),
		body,
	})
end

-- Waiting, or what went wrong, before there is anything to show.
local function waiting(width)
	local text = err and ("Weather: " .. err) or "Looking at the sky…"
	return ui.col({
		padding = 16,
		gap = 6,
		width = width,
		ui.text({ "Weather", style = "title" }),
		ui.text({ text, style = "muted" }),
	})
end

-- Hooks ------------------------------------------------------------------------------

function P.label()
	local look = now()
	if not look then
		return err and ("Weather: " .. err) or nil
	end
	local s = degrees(look.temp) .. " " .. look.name
	local name = title or (place and place.name)
	if name and name ~= "" then
		s = s .. " · " .. name
	end
	return s
end

-- The tile: a small sky with the temperature, and over it the weather,
-- on a canvas of its own so only that is drawn for each frame.
local function tile(look, temp)
	local sky = ui.canvas({
		viewbox = { 100, 100 },
		draw = function(c)
			c:save()
			c:translate(4, 4)
			backdrop(c, 92, 92, 22, look)
			c:restore()
			if temp then
				c:text({ temp, x = 50, y = 78, size = 22, bold = true, color = look.fg, align = "center" })
			end
		end,
	})
	local top = temp and 7 or 14
	local weather = {
		viewbox = { 100, 100 },
		draw = function(c, t)
			c:save()
			c:translate(20, top)
			c:scale(0.6)
			glyph(c, look, t)
			c:restore()
		end,
	}
	if animate and temp then
		weather.key = "tile:" .. look.kind .. (look.light and ":day" or ":night")
		weather.frames = 30
		weather.loop = LOOP[look.kind] or 8
	end
	return ui.stack({ align = "stretch", sky, ui.canvas(weather) })
end

function P.icon()
	if not face then
		return nil
	end
	local look = now()
	if not look then
		-- A grey sky, waiting.
		return tile({ kind = "cloudy", light = true, heavy = 0, phase = "day", top = "#5B6B80", bottom = "#8A9AAE" })
	end
	return tile(look, degrees(look.temp))
end

function P.popup()
	return card(320) or waiting(260)
end

function P.desktop(frame)
	local w = math.max(160, math.min(size, frame.w))
	return card(w) or nil
end

-- Updating ----------------------------------------------------------------------------

local function encode(s)
	return (s:gsub("[^%w%-%._~]", function(ch)
		return string.format("%%%02X", ch:byte())
	end))
end

-- GET `url`, then `fn(json)` or `fn(nil, why)`.
local function get(url, fn)
	local out = {}
	local ok, e = pcall(shell.spawn, { "curl", "-fsSL", "--max-time", "20", url }, {
		on_line = function(line)
			out[#out + 1] = line
		end,
		on_exit = function(code)
			if code ~= 0 then
				return fn(nil, code == 6 and "offline" or ("curl failed (" .. tostring(code) .. ")"))
			end
			local okj, v = pcall(shell.json.decode, table.concat(out, "\n"))
			if not okj or type(v) ~= "table" then
				return fn(nil, "a reply that isn't JSON")
			end
			fn(v)
		end,
	})
	if not ok then
		fn(nil, "curl is needed (" .. tostring(e) .. ")")
	end
end

local function lower(s)
	return tostring(s or ""):lower()
end

-- Where to look: `fn({ name, lat, lon })` or `fn(nil, why)`.
local function locate(fn)
	if lat and lon then
		return fn({ name = title or (location ~= "auto" and location) or "", lat = lat, lon = lon })
	end
	if location == "auto" then
		return get("https://ipinfo.io/json", function(v, e)
			local a, b = v and tostring(v.loc or ""):match("^(%-?[%d.]+),(%-?[%d.]+)$")
			if not a then
				return fn(nil, e or "couldn't tell where you are; set `location`")
			end
			fn({ name = v.city or "", lat = tonumber(a), lon = tonumber(b) })
		end)
	end
	local name, within = location:match("^%s*([^,]-)%s*,%s*(.-)%s*$")
	name = name or location
	local url = "https://geocoding-api.open-meteo.com/v1/search?format=json&count=10&name=" .. encode(name)
	get(url, function(v, e)
		if not v then
			return fn(nil, e)
		end
		local pick
		for _, p in ipairs(v.results or {}) do
			if not within or within == "" then
				pick = p
				break
			end
			local w = lower(within)
			if
				lower(p.country_code) == w
				or lower(p.country):find(w, 1, true) == 1
				or lower(p.admin1):find(w, 1, true) == 1
			then
				pick = p
				break
			end
		end
		if not pick then
			return fn(nil, "no place called " .. location)
		end
		fn({ name = pick.name, lat = pick.latitude, lon = pick.longitude })
	end)
end

local function forecast_url(p)
	local url = string.format(
		"https://api.open-meteo.com/v1/forecast?latitude=%.4f&longitude=%.4f"
			.. "&current=temperature_2m,apparent_temperature,weather_code,is_day"
			.. ",wind_speed_10m,wind_direction_10m,wind_gusts_10m"
			.. "&hourly=temperature_2m,weather_code,is_day,precipitation_probability,precipitation"
			.. ",wind_speed_10m,wind_direction_10m,wind_gusts_10m"
			.. "&daily=weather_code,temperature_2m_max,temperature_2m_min,sunrise,sunset"
			.. "&timezone=auto&forecast_days=%d&wind_speed_unit=%s",
		p.lat,
		p.lon,
		-- A day more than shown: the next 24 hours go past midnight.
		math.max(2, days + 1),
		WIND[wind_unit].param
	)
	if units == "imperial" then
		url = url .. "&temperature_unit=fahrenheit"
	end
	return url
end

-- The cache, shared by every placement asking for the same.
local function cache_path()
	if not (shell.md5 and shell.write) then
		return nil
	end
	local base = os.getenv("XDG_CACHE_HOME")
	if not base or base == "" then
		base = (os.getenv("HOME") or "") .. "/.cache"
	end
	local key =
		table.concat({ location, tostring(lat), tostring(lon), units, tostring(days), "hourly", wind_unit }, "|")
	return base .. "/wl-shell/weather/" .. shell.md5(key) .. ".json"
end

local function save()
	local path = cache_path()
	if path and data then
		shell.write(path, shell.json.encode({ at = fetched, place = place, data = data }))
	end
end

local function load()
	local path = cache_path()
	local text = path and shell.read(path)
	if not text then
		return
	end
	local ok, v = pcall(shell.json.decode, text)
	if ok and type(v) == "table" and type(v.data) == "table" and type(v.at) == "number" then
		data, fetched, place = v.data, v.at, v.place
	end
end

local refresh

local function schedule(seconds)
	if timer then
		timer:cancel()
	end
	timer = shell.timer(math.floor(math.max(1, seconds) * 1000), function()
		timer = nil
		refresh()
	end)
end

refresh = function()
	if fetching then
		return
	end
	if file then
		local text, e = shell.read(file)
		local ok, v = pcall(shell.json.decode, text or "")
		if text and ok and type(v) == "table" then
			data, fetched, err = v, os.time(), nil
			place = place or { name = title or (location ~= "auto" and location) or "" }
		else
			err = e or "the file isn't a forecast"
		end
		shell.redraw()
		return
	end
	fetching = true
	local function done(e)
		fetching = false
		if e then
			err = e
			failures = failures + 1
			print(e)
			schedule(math.min(interval, 60 * 2 ^ (failures - 1)))
		else
			err, failures = nil, 0
			schedule(interval)
		end
		shell.redraw()
	end
	local function ask(p)
		get(forecast_url(p), function(v, e)
			if not v then
				return done(e)
			end
			if type(v.current) ~= "table" or type(v.daily) ~= "table" then
				return done(tostring(v.reason or "no forecast in the reply"))
			end
			data, fetched = v, os.time()
			save()
			done()
		end)
	end
	if place and place.lat then
		ask(place)
	else
		locate(function(p, e)
			if not p then
				return done(e)
			end
			place = p
			ask(p)
		end)
	end
end

-- Back in sight after a long while: look again.
function P.on_visible(on)
	if on and not file and (not fetched or os.time() - fetched >= interval) then
		refresh()
	end
end

-- A new popup shows the first card.
function P.on_close()
	page = 1
end

local function guess_units()
	local loc = os.getenv("LC_ALL")
	if not loc or loc == "" then
		loc = os.getenv("LC_MEASUREMENT")
	end
	if not loc or loc == "" then
		loc = os.getenv("LANG") or ""
	end
	local region = loc:match("^%a+_(%a%a)")
	if region == "US" or region == "LR" or region == "MM" then
		return "imperial"
	end
	return "metric"
end

function P.setup(opts)
	if type(opts.location) == "string" and opts.location ~= "" then
		location = opts.location
	end
	if type(opts.latitude) == "number" and type(opts.longitude) == "number" then
		lat, lon = opts.latitude, opts.longitude
	end
	if type(opts.title) == "string" and opts.title ~= "" then
		title = opts.title
	end
	units = (opts.units == "metric" or opts.units == "imperial") and opts.units or guess_units()
	if type(opts.days) == "number" then
		days = math.max(0, math.min(7, math.floor(opts.days)))
	end
	if type(opts.cards) == "table" then
		local list, seen = {}, {}
		for _, name in ipairs(opts.cards) do
			if not PAGES[name] then
				print("weather: no card called " .. tostring(name))
			elseif not seen[name] then
				list[#list + 1], seen[name] = name, true
			end
		end
		if #list > 0 then
			cards = list
		end
	end
	if WIND[opts.wind] then
		wind_unit = opts.wind
	elseif units == "imperial" then
		wind_unit = "mph"
	end
	if type(opts.interval) == "number" then
		interval = math.max(10, opts.interval) * 60
	end
	if type(opts.animate) == "boolean" then
		animate = opts.animate
	end
	if type(opts.size) == "number" and opts.size >= 160 then
		size = opts.size
	end
	if type(opts.face) == "boolean" then
		face = opts.face
	end
	if type(opts.file) == "string" then
		file = opts.file
	end
	if file then
		refresh()
		return
	end
	load()
	local age = fetched and (os.time() - fetched) or math.huge
	if age < interval then
		schedule(interval - age)
	else
		refresh()
	end
end

return P
