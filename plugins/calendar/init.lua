-- calendar: a month calendar with an agenda of the events in Evolution Data
-- Server (EDS): the calendars of GNOME Calendar and Evolution.
--
-- Standalone it draws a calendar page as its icon, shows the date and the
-- next event as its label, and opens a popup on click with the month grid,
-- paging, and an agenda of the selected day and the days after it. Clicking
-- an event expands its details in the agenda, with buttons to open its link,
-- show it in GNOME Calendar and copy it.
--
-- The page is a tear-off pad: when the day changes, yesterday's sheet tears
-- off and falls; under the pointer its corner curls up on tomorrow's date.
--
-- Events' reminders (their alarms) rise out of the dock as banners, with
-- buttons to join the meeting and to snooze, and stay until dismissed or
-- the event is over; the page's corner flicks for a new one.
--
-- The calendars are read over D-Bus, with their names and colours, and
-- followed as they change: an event edited in GNOME Calendar shows here at
-- once. EDS syncs the remote ones (CalDAV, Google, Microsoft 365, webcal);
-- opening the popup asks it to refresh them.
--
-- On the desktop (wl-wallpaper) it is an agenda: today's date, and the
-- events still to come over the next days, a click opening an event's
-- link; optionally above them the month. Reminders are the dock's alone.
--
-- [desktop.agenda]
-- plugin = "calendar"
-- anchor = "top-left"
-- month = true
--
-- [widget.calendar]
-- name = "Calendar"
-- calendars = ["Work", "Family"]
--
-- Options:
--   calendars     Names or EDS UIDs of the calendars to show. Default: the
--                 enabled calendars that are shown in GNOME Calendar.
--   week_start    "monday" (default), "sunday" or "saturday"
--   week_numbers  Show ISO week numbers in the grid (default false)
--   agenda_days   Days the agenda covers from the selected day (default 14, 1-366)
--   format        os.date format of the label's date (default "%A %e %B")
--   time          os.date format of times (default "%H:%M")
--   face          Draw a calendar page as the icon (standalone: on; app: off)
--   label         Show the date and the next event as the label (default true)
--   popup         Show the popup (default true)
--   open          argv run by an event's Open button; default: xdg-open on the
--                 event's link
--   calendar_app  argv run by the Calendar button (default: gnome-calendar
--                 --uuid {event}); false leaves the button out
--   span          "wide" or "extra-wide": on a bottom dock, the tile is wider,
--                 with the next event today beside the page (extra-wide: also
--                 the one after it). Default "normal"; side docks keep it square
--   reminders     Show events' reminders as banners: true, false, or "auto"
--                 (default: unless evolution-alarm-notify runs, which shows
--                 them already)
--   snooze        Minutes the Snooze button puts a reminder off (default 5)
--   attention     Light the dock from the item when a reminder comes (default
--                 true), until the popup opens; the page's corner flicks
--                 either way
--
-- On the desktop, also:
--   agenda_days   As above; default 7
--   max_events    The most events listed (default 8, 1-50)
--   month         Show this month's grid above the agenda (default false)
--   glass         On a frosted card (default true)
--
-- In `open` and `calendar_app`, {title}, {url}, {uid}, {location}, {start}
-- (ISO date-time), {date} (ISO date), {calendar} (the EDS source UID) and
-- {event} (GNOME Calendar's id of the occurrence) are replaced.
--
-- Times with a TZID are read in that zone, by its IANA name, its Windows
-- name (Outlook, Exchange) or libical's, or else by the definition EDS
-- keeps from the invite; UTC times ("...Z") are converted, and a TZID
-- nothing is known of is read as local time. A repeating
-- event keeps its wall-clock time in its zone across DST changes.
-- Recurrences support FREQ DAILY/WEEKLY/MONTHLY/YEARLY with INTERVAL,
-- COUNT, UNTIL, BYDAY, BYMONTHDAY, BYMONTH, BYSETPOS and WKST, plus EXDATE
-- and RECURRENCE-ID.

local ui, theme = shell.ui, shell.theme
local P = { api = 1, popup_on = "click" }

-- Options --------------------------------------------------------------------

local wanted -- calendar names (lower case) and UIDs, or nil
local week_start = 1 -- 0 = Sunday ... 6 = Saturday
local week_numbers = false
local agenda_days = 14
local desk_days, max_events, show_month, glass = 7, 8, false, true
local label_format = "%A %e %B"
local time_format = "%H:%M"
local face = shell.app == nil
local show_label, show_popup = true, true
local open_argv -- list of strings, or nil for xdg-open
local calendar_argv = { "gnome-calendar", "--uuid", "{event}" }
local remind = "auto" -- true, false, or "auto": unless evolution-alarm-notify runs
local snooze = 5 -- minutes
local attention = true

local PALETTE = { theme.accent, "#30d158", "#ff9f0a", "#bf5af2", "#ff453a", "#64d2ff", "#ffd60a" }
-- At most this many events in the agenda, to keep the popup's tree small.
local AGENDA_MAX = 100
-- Events parsed per callback, so a large calendar never runs one over the budget.
local CHUNK = 40

-- Days -----------------------------------------------------------------------
-- A day is an integer: days since 1970-01-01 in the local calendar.

local function days_from_civil(y, m, d)
	if m <= 2 then
		y = y - 1
	end
	local era = y // 400
	local yoe = y - era * 400
	local doy = (153 * ((m + 9) % 12) + 2) // 5 + d - 1
	local doe = yoe * 365 + yoe // 4 - yoe // 100 + doy
	return era * 146097 + doe - 719468
end

local function civil(z)
	z = z + 719468
	local era = z // 146097
	local doe = z - era * 146097
	local yoe = (doe - doe // 1460 + doe // 36524 - doe // 146096) // 365
	local doy = doe - (365 * yoe + yoe // 4 - yoe // 100)
	local mp = (5 * doy + 2) // 153
	local d = doy - (153 * mp + 2) // 5 + 1
	local m = mp < 10 and mp + 3 or mp - 9
	local y = yoe + era * 400
	if m <= 2 then
		y = y + 1
	end
	return y, m, d
end

local function weekday(day)
	return (day + 4) % 7
end -- 0 = Sunday

local function month_len(y, m)
	local ny, nm = y, m + 1
	if nm > 12 then
		ny, nm = y + 1, 1
	end
	return days_from_civil(ny, nm, 1) - days_from_civil(y, m, 1)
end

-- The local time at which `day` starts, or at `h:mi:s` on it.
local function day_start(day, h, mi, s)
	local y, m, d = civil(day)
	return os.time({ year = y, month = m, day = d, hour = h or 0, min = mi or 0, sec = s or 0 })
end

local function day_of(t)
	local d = os.date("*t", math.floor(t))
	return days_from_civil(d.year, d.month, d.day)
end

local function today()
	return day_of(os.time())
end

-- os.date with the padding of %e and friends squeezed out.
local function fdate(format, t)
	return (os.date(format, math.floor(t)):gsub("%s+", " "):gsub("^ ", ""):gsub(" $", ""))
end

local function ftime(t)
	return fdate(time_format, t)
end

-- Time zones -------------------------------------------------------------------

local tz = shell.tz
local system_zone = tz.system()
-- What each TZID stands for: an IANA zone or a POSIX TZ string (for a zone
-- an invite defines, see zones_ready), or false for local
-- time (the system's zone, or one nothing is known of).
local zones = {}
-- The TZIDs of POSIX TZ strings, to show.
local zone_names = {}

-- Whether `tzid` has been worked out, working it out if the database knows it.
local function known_zone(tzid)
	if zones[tzid] ~= nil then
		return true
	end
	local z = tz.find(tzid)
	if z then
		zones[tzid] = z ~= system_zone and z
	end
	return z ~= nil
end

local function zone_of(tzid)
	if not tzid then
		return nil
	end
	if not known_zone(tzid) then
		print("unknown time zone " .. tzid .. ": read as local time")
		zones[tzid] = false
	end
	return zones[tzid] or nil
end

-- The time `h:mi:s` on day `day` (a day number) in `zone`.
local function zone_time(zone, day, h, mi, s)
	local y, m, d = civil(day)
	return tz.time(zone, { year = y, month = m, day = d, hour = h, min = mi, sec = s })
end

-- The day (a day number) time `t` falls on in `zone`.
local function zone_day(zone, t)
	local d = tz.date(zone, t)
	return days_from_civil(d.year, d.month, d.day)
end

-- iCalendar parsing ----------------------------------------------------------

-- A DATE or DATE-TIME value, in time zone `tzid` if it has one: { day = n }
-- or { t = epoch }, with `utc` or the `zone` it was in.
local function parse_dt(v, tzid)
	local y, m, d = v:match("^(%d%d%d%d)(%d%d)(%d%d)")
	if not y then
		return nil
	end
	y, m, d = tonumber(y), tonumber(m), tonumber(d)
	local hh, mi, ss, z = v:match("^%d+T(%d%d)(%d%d)(%d%d)(Z?)")
	if not hh then
		return { day = days_from_civil(y, m, d) }
	end
	hh, mi, ss = tonumber(hh), tonumber(mi), tonumber(ss)
	if z == "Z" then
		return { t = days_from_civil(y, m, d) * 86400 + hh * 3600 + mi * 60 + ss, utc = true }
	end
	local zone = zone_of(tzid)
	if zone then
		local t = tz.time(zone, { year = y, month = m, day = d, hour = hh, min = mi, sec = ss })
		if t then
			return { t = t, zone = zone }
		end
	end
	return { t = os.time({ year = y, month = m, day = d, hour = hh, min = mi, sec = ss }) }
end

-- Seconds in a DURATION such as "PT1H30M" or "-P1D".
local DURATION_UNITS = { W = 604800, D = 86400, H = 3600, M = 60, S = 1 }
local function parse_duration(v)
	local sign, rest = v:match("^([+-]?)P(.*)$")
	if not rest then
		return nil
	end
	local secs = 0
	for n, u in rest:gmatch("(%d+)([WDHMS])") do
		secs = secs + tonumber(n) * DURATION_UNITS[u]
	end
	return sign == "-" and -secs or secs
end

local ESCAPES = { n = "\n", N = "\n" }
local function unescape(s)
	return (s:gsub("\\(.)", function(c)
		return ESCAPES[c] or c
	end))
end

local function ints(v)
	local out = {}
	for n in v:gmatch("[+-]?%d+") do
		out[#out + 1] = math.tointeger(tonumber(n))
	end
	return out
end

local WEEKDAYS = { SU = 0, MO = 1, TU = 2, WE = 3, TH = 4, FR = 5, SA = 6 }
local FREQS = { DAILY = true, WEEKLY = true, MONTHLY = true, YEARLY = true }

-- An RRULE; `tzid` is DTSTART's, which a local UNTIL is in.
local function parse_rrule(v, tzid)
	local r = { interval = 1, wkst = 1 }
	for k, val in v:gmatch("([^;=]+)=([^;]*)") do
		k = k:upper()
		if k == "FREQ" then
			r.freq = val:upper()
		elseif k == "INTERVAL" then
			r.interval = math.max(1, math.tointeger(tonumber(val)) or 1)
		elseif k == "COUNT" then
			r.count = math.tointeger(tonumber(val))
		elseif k == "UNTIL" then
			r.till = parse_dt(val, tzid)
		elseif k == "WKST" then
			r.wkst = WEEKDAYS[val:upper()] or 1
		elseif k == "BYDAY" then
			r.byday = {}
			for n, d in val:gmatch("([+-]?%d*)(%a%a)") do
				local wd = WEEKDAYS[d:upper()]
				if wd then
					r.byday[#r.byday + 1] = { ord = math.tointeger(tonumber(n)) or 0, wd = wd }
				end
			end
			if #r.byday == 0 then
				r.byday = nil
			end
		elseif k == "BYMONTHDAY" then
			r.bymonthday = ints(val)
		elseif k == "BYMONTH" then
			r.bymonth = ints(val)
		elseif k == "BYSETPOS" then
			r.bysetpos = ints(val)
		end
	end
	if not FREQS[r.freq] then
		return nil
	end
	r.plain = not (r.byday or r.bymonthday or r.bymonth or r.bysetpos)
	return r
end

-- A key for EXDATE and RECURRENCE-ID lookups.
local function dt_key(x)
	return x.day and ("d" .. x.day) or ("t" .. x.t)
end

-- Splits a content line into its upper-cased name, its value, and its TZID
-- parameter if it has one.
local function split(line)
	local colon = line:find(":", 1, true)
	if not colon then
		return nil
	end
	local quote = line:find('"', 1, true)
	if quote and quote < colon then
		-- A quoted parameter may hold a colon: take the first one outside quotes.
		local inside = false
		for i = 1, #line do
			local c = line:byte(i)
			if c == 34 then
				inside = not inside
			elseif c == 58 and not inside then
				colon = i
				break
			end
		end
	end
	local head = line:sub(1, colon - 1)
	local semi = head:find(";", 1, true)
	local tzid
	if semi then
		local params = head:sub(semi)
		tzid = params:match(';[Tt][Zz][Ii][Dd]="([^"]*)"') or params:match(";[Tt][Zz][Ii][Dd]=([^;]*)")
	end
	return (semi and head:sub(1, semi - 1) or head):upper(), line:sub(colon + 1), tzid
end

-- Recurrence -----------------------------------------------------------------

-- The days of month `m` of year `y` that rule `r` picks; `default` is the
-- day of the month to use when the rule doesn't say.
local function month_days(y, m, r, default)
	local first, n = days_from_civil(y, m, 1), month_len(y, m)
	local last = first + n - 1
	local out = {}
	if r.bymonthday then
		for _, md in ipairs(r.bymonthday) do
			local d = md > 0 and md or n + md + 1
			if d >= 1 and d <= n then
				local day = first + d - 1
				local ok = not r.byday
				for _, b in ipairs(r.byday or {}) do
					if b.wd == weekday(day) then
						ok = true
					end
				end
				if ok then
					out[#out + 1] = day
				end
			end
		end
	elseif r.byday then
		for _, b in ipairs(r.byday) do
			if b.ord == 0 then
				for d = first + (b.wd - weekday(first)) % 7, last, 7 do
					out[#out + 1] = d
				end
			elseif b.ord > 0 then
				local d = first + (b.wd - weekday(first)) % 7 + (b.ord - 1) * 7
				if d <= last then
					out[#out + 1] = d
				end
			else
				local d = last - (weekday(last) - b.wd) % 7 + (b.ord + 1) * 7
				if d >= first then
					out[#out + 1] = d
				end
			end
		end
	elseif default <= n then
		out[1] = first + default - 1
	end
	return out
end

-- The period (day, week, month or year) that `day` falls in, as an integer.
local function unit_of(r, day)
	if r.freq == "DAILY" then
		return day
	end
	if r.freq == "WEEKLY" then
		return (day + 4 - r.wkst) // 7
	end
	local y, m = civil(day)
	if r.freq == "MONTHLY" then
		return y * 12 + m - 1
	end
	return y
end

-- The days of period `u`, sorted. `st` describes the first occurrence.
local function candidates(r, u, st)
	local out
	if r.plain and r.freq == "DAILY" then
		return { u }
	end
	if r.plain and r.freq == "WEEKLY" then
		return { u * 7 - 4 + r.wkst + (st.wd - r.wkst) % 7 }
	end
	if r.freq == "DAILY" then
		out = { u }
	elseif r.freq == "WEEKLY" then
		local ws = u * 7 - 4 + r.wkst
		out = {}
		for _, b in ipairs(r.byday or { { wd = st.wd } }) do
			out[#out + 1] = ws + (b.wd - r.wkst) % 7
		end
	elseif r.freq == "MONTHLY" then
		out = month_days(u // 12, u % 12 + 1, r, st.d)
	else
		out = {}
		for _, m in ipairs(r.bymonth or { st.m }) do
			if m >= 1 and m <= 12 then
				for _, d in ipairs(month_days(u, m, r, st.d)) do
					out[#out + 1] = d
				end
			end
		end
	end
	table.sort(out)
	local keep = {}
	for i, d in ipairs(out) do
		local ok = i == 1 or d ~= out[i - 1]
		if ok and r.bymonth and r.freq ~= "YEARLY" then
			local _, m = civil(d)
			ok = false
			for _, bm in ipairs(r.bymonth) do
				if bm == m then
					ok = true
				end
			end
		end
		if ok and r.freq == "DAILY" and r.byday then
			ok = false
			for _, b in ipairs(r.byday) do
				if b.wd == weekday(d) then
					ok = true
				end
			end
		end
		if ok and r.freq == "DAILY" and r.bymonthday then
			local y, m, dd = civil(d)
			local n = month_len(y, m)
			ok = false
			for _, md in ipairs(r.bymonthday) do
				if md == dd or n + md + 1 == dd then
					ok = true
				end
			end
		end
		if ok then
			keep[#keep + 1] = d
		end
	end
	if r.bysetpos and #keep > 0 then
		local picked = {}
		for _, pos in ipairs(r.bysetpos) do
			local d = keep[pos > 0 and pos or #keep + pos + 1]
			if d then
				picked[#picked + 1] = d
			end
		end
		table.sort(picked)
		keep = picked
	end
	return keep
end

-- The day of the last occurrence of rule `r` with a COUNT, starting on day
-- `sday`. Worked out once, while the event is read, so that expanding the
-- rule later can skip ahead instead of counting from the start every time.
local function count_end(r, sday)
	local plain = not (r.byday or r.bymonthday or r.bymonth or r.bysetpos)
	if plain and r.freq == "DAILY" then
		return sday + (r.count - 1) * r.interval
	end
	if plain and r.freq == "WEEKLY" then
		return sday + (r.count - 1) * 7 * r.interval
	end
	local _, sm, sd = civil(sday)
	local st = { m = sm, d = sd, wd = weekday(sday) }
	local su, n, last = unit_of(r, sday), 0, sday
	for p = 0, 5000 do
		for _, c in ipairs(candidates(r, su + p * r.interval, st)) do
			if c >= sday then
				n, last = n + 1, c
				if n >= r.count then
					return c
				end
			end
		end
	end
	return last
end

-- Turns a VEVENT's properties into an event, or nil. `source` is its calendar.
-- `e[name .. ";TZID"]` is a property's time zone.
local function make_event(e, source)
	local s = e.DTSTART and parse_dt(e.DTSTART, e["DTSTART;TZID"])
	if not s then
		return nil
	end
	if e.STATUS and e.STATUS:upper() == "CANCELLED" then
		return nil
	end
	local description = e.DESCRIPTION and unescape(e.DESCRIPTION):gsub("^%s+", ""):gsub("%s+$", "")
	if description == "" then
		description = nil
	end
	if description and #description > 4000 then
		description = description:sub(1, 4000) .. "…"
	end
	local title = e.SUMMARY and unescape(e.SUMMARY):gsub("%s+", " ")
	local location = e.LOCATION and unescape(e.LOCATION)
	local ev = {
		title = (title and title ~= "") and title or "(No title)",
		location = location ~= "" and location or nil,
		description = description,
		url = e.URL,
		uid = e.UID,
		rid = e["RECURRENCE-ID"], -- as written, for GNOME Calendar's id
		okey = source.uid .. "\n" .. (e.UID or ""), -- the overrides it shares
		source = source,
		allday = s.day ~= nil,
		utc = s.utc, -- recurs at the same UTC time rather than the same local time
		zone = s.zone, -- recurs at the same time in this zone (nil: local time)
	}
	-- The first day: local, or the day in the zone the event recurs in.
	ev.sday = ev.allday and s.day or s.utc and s.t // 86400 or s.zone and zone_day(s.zone, s.t) or day_of(s.t)
	local en = e.DTEND and parse_dt(e.DTEND, e["DTEND;TZID"])
	local dur = e.DURATION and parse_duration(e.DURATION)
	if ev.allday then
		ev.s = s.day
		if en and en.day and en.day > s.day then
			ev.e = en.day
		elseif dur then
			ev.e = s.day + math.max(1, dur // 86400)
		else
			ev.e = s.day + 1
		end
	else
		ev.s = s.t
		if en and en.t then
			ev.e = math.max(en.t, s.t)
		elseif en and en.day then
			ev.e = math.max(day_start(en.day), s.t)
		elseif dur then
			ev.e = s.t + math.max(0, dur)
		else
			ev.e = s.t
		end
	end
	if e["RECURRENCE-ID"] then
		local r = parse_dt(e["RECURRENCE-ID"], e["RECURRENCE-ID;TZID"])
		ev.recur = r and dt_key(r)
	elseif e.RRULE then
		ev.rule = parse_rrule(e.RRULE, e["DTSTART;TZID"])
		if ev.rule and ev.rule.count then
			ev.rule.last = count_end(ev.rule, ev.sday)
		end
	end
	if e.EXDATE then
		ev.ex = {}
		for _, v in ipairs(e.EXDATE) do
			local x = parse_dt(v[1], v[2])
			if x then
				ev.ex[dt_key(x)] = true
			end
		end
	end
	-- Its reminders: { offset (s), from_end } from its start or end, or
	-- { at } (not for a repeating event), and when one was `ack`nowledged.
	for _, a in ipairs(e.VALARM or {}) do
		local action = (a.ACTION or "DISPLAY"):upper()
		local trigger = a.trigger
		if trigger and (action == "DISPLAY" or action == "AUDIO") then
			local r
			if trigger:match("^[+-]?P") then
				local offset = parse_duration(trigger)
				r = offset and { offset = offset, from_end = a.related_end }
			elseif not ev.rule then
				local at = parse_dt(trigger)
				r = at and at.t and { at = at.t }
			end
			local alarms = ev.alarms or {}
			for _, b in ipairs(alarms) do
				if r and b.offset == r.offset and b.from_end == r.from_end and b.at == r.at then
					r = nil -- the same twice
				end
			end
			if r and #alarms < 8 then
				local ack = a.ACKNOWLEDGED and parse_dt(a.ACKNOWLEDGED)
				r.ack = ack and ack.t
				alarms[#alarms + 1] = r
				ev.alarms = alarms
			end
		end
	end
	return ev
end

-- A line-by-line parser that calls `on_event(props)` with the properties of
-- each VEVENT it reads.
local function new_parser(on_event)
	local pending -- parts of the logical line being unfolded
	local cur, depth -- the VEVENT being read, and nesting inside it
	local alarm -- the VALARM being read in it

	local function handle(line)
		local name, value, tzid = split(line)
		if not name then
			return
		end
		if name == "BEGIN" then
			if cur then
				depth = depth + 1
				if depth == 1 and value:upper() == "VALARM" then
					alarm = {}
				end
			elseif value:upper() == "VEVENT" then
				cur, depth, alarm = {}, 0, nil
			end
		elseif name == "END" then
			if cur then
				if depth > 0 then
					if depth == 1 and alarm then
						local list = cur.VALARM or {}
						list[#list + 1] = alarm
						cur.VALARM = list
						alarm = nil
					end
					depth = depth - 1
				else
					on_event(cur)
					cur = nil
				end
			end
		elseif cur and depth == 0 then
			if name == "EXDATE" then
				local list = cur.EXDATE or {}
				for v in value:gmatch("[^,]+") do
					list[#list + 1] = { v, tzid }
				end
				cur.EXDATE = list
			else
				cur[name] = value
				cur[name .. ";TZID"] = tzid
			end
		elseif alarm and depth == 1 then
			if name == "TRIGGER" then
				-- RELATED is a parameter: in the line's head.
				local head = (line:match("^[^:]*") or ""):upper()
				alarm.trigger, alarm.related_end = value, head:find("RELATED=END", 1, true) ~= nil
			else
				alarm[name] = value
			end
		end
	end

	local parser = {}
	function parser.line(l)
		l = l:gsub("[\r\n]+$", "")
		local c = l:byte(1)
		if (c == 32 or c == 9) and pending then
			pending[#pending + 1] = l:sub(2)
		else
			if pending then
				handle(table.concat(pending))
			end
			pending = { l }
		end
	end
	function parser.done()
		if pending then
			handle(table.concat(pending))
		end
		pending = nil
	end
	return parser
end

local events, overrides = {}, {} -- all events shown; RECURRENCE-ID keys by okey

-- day_start(day), remembered: expanding recurrences asks for the same few
-- days over and over.
local midnights, midnights_n = {}, 0
local function midnight(day)
	local t = midnights[day]
	if not t then
		if midnights_n >= 4096 then
			midnights, midnights_n = {}, 0
		end
		t = day_start(day)
		midnights[day], midnights_n = t, midnights_n + 1
	end
	return t
end

-- Calls emit(s, e, c) for each occurrence of `ev` that starts before day
-- `d1` and may reach day `d0`. All-day events use days, others times. `c`
-- is the local day the occurrence starts on, when it is known.
local function occurrences(ev, d0, d1, emit)
	local r = ev.rule
	if not r then
		emit(ev.s, ev.e)
		return
	end
	-- What doesn't depend on the window, worked out on first use.
	local x = ev.x
	if not x then
		local _, sm, sd = civil(ev.sday)
		local wall = not ev.allday and not ev.utc and (ev.zone and tz.date(ev.zone, ev.s) or os.date("*t", ev.s)) or nil
		local dur = ev.e - ev.s
		x = {
			st = { m = sm, d = sd, wd = weekday(ev.sday) },
			wall = wall,
			tod = wall and wall.hour * 3600 + wall.min * 60 + wall.sec,
			su = unit_of(r, ev.sday),
			dur = dur,
			reach = ev.allday and dur or (dur // 86400 + 1),
		}
		ev.x = x
	end
	local sday, st, wall, tod, su, dur, reach = ev.sday, x.st, x.wall, x.tod, x.su, x.dur, x.reach
	local ex, ov = ev.ex, overrides[ev.okey]
	-- Skip straight to the periods near the window.
	local p = math.max(0, (unit_of(r, d0 - reach - 2) - su) // r.interval - 1)
	local till, last = r.till, r.last
	-- Days in another zone may be a day off the local ones.
	local stop = d1 + ((ev.utc or ev.zone) and 1 or 0)
	for _ = 1, 5000 do
		for _, c in ipairs(candidates(r, su + p * r.interval, st)) do
			if c >= sday then
				if c >= stop or (last and c > last) then
					return
				end
				local s
				if ev.allday then
					s = c
				elseif ev.utc then
					s = c * 86400 + ev.s % 86400
				elseif ev.zone then
					s = zone_time(ev.zone, c, wall.hour, wall.min, wall.sec) or (c * 86400 + tod)
				else
					s = midnight(c)
					-- A day with a DST change isn't 24 hours long: let os.time work it out.
					if midnight(c + 1) - s == 86400 then
						s = s + tod
					else
						s = day_start(c, wall.hour, wall.min, wall.sec)
					end
				end
				if till then
					if till.day and c > till.day then
						return
					end
					if till.t and (ev.allday and midnight(c) or s) > till.t then
						return
					end
				end
				local skip = false
				if ex or ov then
					local kd = "d" .. c
					local kt = not ev.allday and ("t" .. s)
					skip = (ex and (ex[kd] or (kt and ex[kt]))) or (ov and (ov[kd] or (kt and ov[kt]))) or false
				end
				if not skip then
					emit(s, s + dur, (wall and not ev.zone) and c or nil)
				end
			end
		end
		p = p + 1
	end
end

-- Occurrences by day ------------------------------------------------------------

local cache, cached = {}, 0

-- A table from each day in [d0, d1) that has events to its occurrences
-- { ev, s, e, k }, unsorted (see sorted()).
local function query(d0, d1)
	local ck = d0 .. ":" .. d1
	if cache[ck] then
		return cache[ck]
	end
	local days = {}
	local t0, t1 = midnight(d0), midnight(d1)
	for _, ev in ipairs(events) do
		if ev.allday then
			if ev.rule or (ev.s < d1 and ev.e > d0) then
				occurrences(ev, d0, d1, function(s, e)
					-- All-day events sort first.
					local o = { ev = ev, s = s, e = e, k = s - 1e9 }
					for d = math.max(s, d0), math.min(e - 1, d1 - 1) do
						local list = days[d] or {}
						days[d] = list
						list[#list + 1] = o
					end
				end)
			end
		elseif ev.rule or (ev.s < t1 and ev.e >= t0) then
			occurrences(ev, d0, d1, function(s, e, c)
				if s >= t1 or e < t0 or (e == t0 and e > s) then
					return
				end
				local a = c or day_of(s)
				local b = a
				if e > midnight(a + 1) then
					b = day_of(e - 1)
				end
				local o = { ev = ev, s = s, e = e, k = s }
				for d = math.max(a, d0), math.min(b, d1 - 1) do
					local list = days[d] or {}
					days[d] = list
					list[#list + 1] = o
				end
			end)
		end
	end
	if cached >= 32 then
		cache, cached = {}, 0
	end
	cache[ck], cached = days, cached + 1
	return days
end

local function by_start(a, b)
	if a.k ~= b.k then
		return a.k < b.k
	end
	if a.e ~= b.e then
		return a.e < b.e
	end
	return a.ev.title < b.ev.title
end

-- A day's list from query(), sorted: all-day first, then by start. Only the
-- days that are shown get sorted.
local function sorted(list)
	if list and not list.sorted then
		table.sort(list, by_start)
		list.sorted = true
	end
	return list
end

-- Whether occurrence `o` is over at time `now`.
local function is_past(o, now)
	if o.ev.allday then
		return o.e <= day_of(now)
	end
	return o.e < now or (o.e == o.s and o.s < now)
end

-- The timed event happening now or next today, if any.
local function next_event()
	local t, now = today(), os.time()
	for _, o in ipairs(sorted(query(t, t + 1)[t]) or {}) do
		if not o.ev.allday and not is_past(o, now) then
			return o
		end
	end
end

-- Evolution Data Server ----------------------------------------------------------

local bus = shell.dbus.session()
local EDS = "org.gnome.evolution.dataserver."
local SOURCES = EDS .. "Sources5"
local SOURCES_PATH = "/org/gnome/evolution/dataserver/SourceManager"
local SOURCE = EDS .. "Source"
local FACTORY = EDS .. "Calendar8"
local FACTORY_PATH = "/org/gnome/evolution/dataserver/CalendarFactory"
local CALENDAR = EDS .. "Calendar"
local VIEW = EDS .. "CalendarView"
local OBJECT_MANAGER = "org.freedesktop.DBus.ObjectManager"
local PROPERTIES = "org.freedesktop.DBus.Properties"
-- Opening a remote calendar can take a while.
local TIMEOUT = 30000

-- The calendars shown, by EDS source UID: { uid, name, color, bus, path,
-- view, sub, objects, ready, failed }. `objects` holds the events by UID,
-- then RECURRENCE-ID ('' for the event itself).
local calendars = {}
local order = {} -- the same calendars, by name
local registry_loaded -- the source registry has been read
local problem -- why EDS can't be reached, or nil
local signature -- what the label and icon showed last, see tick()
local last_refresh -- os.time() remote calendars were last refreshed
local rescan -- looks for reminders soon; set in Reminders

local function call(dest, path, iface, method, signature_, args, done)
	bus:call({
		dest = dest,
		path = path,
		iface = iface,
		method = method,
		signature = signature_,
		args = args,
		timeout = TIMEOUT,
		on_reply = done or function() end,
	})
end

local function alive(cal)
	return calendars[cal.uid] == cal
end

local function rebuild()
	events, overrides, cache, cached = {}, {}, {}, 0
	for _, cal in ipairs(order) do
		for _, by_rid in pairs(cal.objects) do
			for _, ev in pairs(by_rid) do
				events[#events + 1] = ev
				if ev.recur then
					local o = overrides[ev.okey] or {}
					overrides[ev.okey] = o
					o[ev.recur] = true
				end
			end
		end
	end
	signature = nil
	shell.redraw()
	if rescan then
		rescan()
	end
end

-- Takes in a component from EDS: new, or replacing what it had.
local function put_object(cal, text)
	local parser = new_parser(function(props)
		local uid, rid = props.UID or "", props["RECURRENCE-ID"] or ""
		local by_rid = cal.objects[uid] or {}
		-- nil (cancelled, say) drops what was there.
		by_rid[rid] = make_event(props, cal)
		cal.objects[uid] = next(by_rid) and by_rid or nil
	end)
	for line in text:gmatch("[^\n]+") do
		parser.line(line)
	end
	parser.done()
end

-- Drops a component: `id` is its UID, a newline, and its RECURRENCE-ID
-- (empty for the whole event).
local function remove_object(cal, id)
	local uid, rid = id:match("^([^\n]*)\n?(.*)$")
	local by_rid = cal.objects[uid]
	if not by_rid then
		return
	end
	if rid == "" then
		cal.objects[uid] = nil
		return
	end
	if by_rid[rid] == nil then
		-- The same time written another way.
		local want = parse_dt(rid)
		for k in pairs(by_rid) do
			local x = k ~= "" and parse_dt(k)
			if want and x and dt_key(x) == dt_key(want) then
				rid = k
			end
		end
	end
	by_rid[rid] = nil
	if not next(by_rid) then
		cal.objects[uid] = nil
	end
end

-- Changes from the views, taken in a chunk at a time, in order.
local queue, qhead, qtail = {}, 1, 0
local pumping
local pump

-- Zones invites define (Outlook's "(UTC+01:00) Amsterdam, Berlin, ..."):
-- the TZIDs asked of EDS for their VTIMEZONE.
local asked = {}
local TZID_PATTERNS = { ';TZID="([^"]*)"', ';TZID=([^";:][^;:]*)' }

-- Whether the zones of component `text` are all known. Asks `cal` for the
-- ones that aren't, and goes on with the queue when it answers.
local function zones_ready(cal, text)
	local ready = true
	text = text:gsub("\r?\n[ \t]", "")
	for _, pattern in ipairs(TZID_PATTERNS) do
		for tzid in text:gmatch(pattern) do
			if not known_zone(tzid) then
				ready = false
				if not asked[tzid] then
					asked[tzid] = true
					call(cal.bus, cal.path, CALENDAR, "GetTimezone", "s", { tzid }, function(ret, err)
						local z, why = nil, err
						if ret then
							z, why = tz.vtimezone(ret[1])
						end
						if z then
							zones[tzid], zone_names[z] = z, tzid
						else
							zones[tzid] = false
							print("time zone " .. tzid .. ": " .. tostring(why) .. ": read as local time")
						end
						if not pumping and qhead <= qtail then
							pumping = shell.timer(1, pump)
						end
					end)
				end
			end
		end
	end
	return ready
end

pump = function()
	pumping = nil
	local n = 0
	while n < CHUNK and qhead <= qtail do
		local job = queue[qhead]
		local item = job.items[job.i]
		if item == nil or not alive(job.cal) then
			queue[qhead], qhead = nil, qhead + 1
		elseif job.remove then
			remove_object(job.cal, item)
			job.i, n = job.i + 1, n + 1
		elseif not zones_ready(job.cal, item) then
			-- Waiting for EDS: an answer starts the queue again.
			return
		else
			put_object(job.cal, item)
			job.i, n = job.i + 1, n + 1
		end
	end
	if qhead <= qtail then
		pumping = shell.timer(1, pump)
	else
		rebuild()
	end
end

local function enqueue(cal, remove, items)
	if type(items) ~= "table" or #items == 0 then
		return
	end
	qtail = qtail + 1
	queue[qtail] = { cal = cal, remove = remove, items = items, i = 1 }
	if not pumping then
		pumping = shell.timer(1, pump)
	end
end

local function fail(cal, what, err)
	cal.failed = true
	print(cal.name .. ": " .. what .. ": " .. tostring(err))
	shell.redraw()
end

-- Opens calendar `cal` and a view of all its events, which sends them all
-- and then every change.
local function open_calendar(cal)
	local function start_view()
		call(cal.bus, cal.path, CALENDAR, "GetView", "s", { "#t" }, function(ret, err)
			if ret and not alive(cal) then
				call(cal.bus, ret[1], VIEW, "Dispose")
			end
			if not alive(cal) then
				return
			end
			if not ret then
				return fail(cal, "GetView", err)
			end
			cal.view = ret[1]
			call(cal.bus, cal.view, VIEW, "Start", nil, nil, function(_, e)
				if e and alive(cal) then
					fail(cal, "Start", e)
				end
			end)
			-- In case Complete never comes.
			shell.timer(10000, function()
				if alive(cal) and not cal.ready then
					cal.ready = true
					shell.redraw()
				end
			end)
		end)
	end
	call(FACTORY, FACTORY_PATH, EDS .. "CalendarFactory", "OpenCalendar", "s", { cal.uid }, function(ret, err)
		if not alive(cal) then
			return
		end
		if not ret then
			return fail(cal, "OpenCalendar", err)
		end
		cal.path, cal.bus = ret[1], ret[2]
		-- Listening before the view exists, so its first events aren't missed.
		cal.sub = bus:watch({
			sender = cal.bus,
			iface = VIEW,
			on_signal = function(args, msg)
				if not alive(cal) or msg.path ~= cal.view then
					return
				end
				local m = msg.member
				if m == "ObjectsAdded" or m == "ObjectsModified" then
					enqueue(cal, false, args[1])
				elseif m == "ObjectsRemoved" then
					enqueue(cal, true, args[1])
				elseif m == "Complete" then
					if args[2] and args[2] ~= "" then
						print(cal.name .. ": " .. args[2])
					end
					cal.ready = true
					shell.redraw()
				end
			end,
		})
		call(cal.bus, cal.path, CALENDAR, "Open", nil, nil, function(_, e)
			if not alive(cal) then
				return
			end
			if e then
				return fail(cal, "Open", e)
			end
			start_view()
		end)
	end)
end

-- Stops following `cal`; `gone`: its service went away, so don't tell it.
local function close_calendar(cal, gone)
	calendars[cal.uid] = nil
	if cal.sub then
		cal.sub:cancel()
	end
	-- Not Close: the bus connection is shared with this plugin's other
	-- widgets, and EDS closes a calendar for the whole connection.
	if cal.view and not gone then
		call(cal.bus, cal.view, VIEW, "Dispose")
	end
end

-- The source registry --------------------------------------------------------------

local KEYFILE_ESCAPES = { s = " ", n = "\n", t = "\t", r = "\r", ["\\"] = "\\" }

-- A source's settings, a key file: groups of keys.
local function keyfile(text)
	local groups, g = {}, nil
	for line in (text .. "\n"):gmatch("([^\n]*)\n") do
		local name = line:match("^%[(.+)%]%s*$")
		if name then
			g = groups[name] or {}
			groups[name] = g
		elseif g then
			local k, v = line:match("^([^=#%s][^=]-)%s*=%s*(.-)%s*$")
			if k then
				g[k] = (v:gsub("\\(.)", KEYFILE_ESCAPES))
			end
		end
	end
	return groups
end

-- The locales to look for translated names in, best first.
local LOCALES = {}
do
	local env = os.getenv("LANGUAGE") or os.getenv("LC_ALL") or os.getenv("LC_MESSAGES") or os.getenv("LANG") or ""
	for l in env:gmatch("[^:]+") do
		l = l:gsub("[.@].*$", "")
		if l ~= "" and l ~= "C" and l ~= "POSIX" then
			LOCALES[#LOCALES + 1] = l
			local lang = l:match("^(%a+)_")
			if lang then
				LOCALES[#LOCALES + 1] = lang
			end
		end
	end
end

local function display_name(ds)
	for _, l in ipairs(LOCALES) do
		local n = ds["DisplayName[" .. l .. "]"]
		if n and n ~= "" then
			return n
		end
	end
	return ds.DisplayName ~= "" and ds.DisplayName or nil
end

-- Whether source `uid` and the accounts it belongs to are enabled.
local function enabled(found, uid, depth)
	local s = found[uid]
	if not s or depth > 8 then
		return true
	end
	local ds = s["Data Source"] or {}
	if ds.Enabled == "false" then
		return false
	end
	if ds.Parent and ds.Parent ~= "" then
		return enabled(found, ds.Parent, depth + 1)
	end
	return true
end

-- Follows the registry's sources `found` (key files by UID): opens the
-- calendars to show that aren't open, closes the others.
local function sync_calendars(found)
	registry_loaded, problem = true, nil
	local list = {}
	for uid, groups in pairs(found) do
		local c = groups.Calendar
		if c and enabled(found, uid, 0) then
			local name = display_name(groups["Data Source"] or {}) or uid
			local show
			if wanted then
				show = wanted[uid] or wanted[name:lower()]
			else
				show = c.Selected ~= "false"
			end
			if show then
				list[#list + 1] = { uid = uid, name = name, color = c.Color }
			end
		end
	end
	table.sort(list, function(a, b)
		if a.name ~= b.name then
			return a.name < b.name
		end
		return a.uid < b.uid
	end)
	local keep, new = {}, {}
	order = {}
	for i, c in ipairs(list) do
		local cal = calendars[c.uid]
		if not cal then
			cal = { uid = c.uid, objects = {} }
			calendars[c.uid] = cal
			new[#new + 1] = cal
		end
		cal.name = c.name
		local color = c.color and (c.color:match("^#%x%x%x%x%x%x$") or c.color:match("^#%x%x%x%x%x%x%x%x$"))
		cal.color = color or PALETTE[(i - 1) % #PALETTE + 1]
		keep[c.uid] = true
		order[i] = cal
	end
	for uid, cal in pairs(calendars) do
		if not keep[uid] then
			close_calendar(cal)
		end
	end
	for _, cal in ipairs(new) do
		open_calendar(cal)
	end
	rebuild()
end

local function load_registry()
	call(SOURCES, SOURCES_PATH, OBJECT_MANAGER, "GetManagedObjects", nil, nil, function(ret, err)
		if not ret then
			problem = "Can't reach Evolution Data Server"
			print("GetManagedObjects: " .. tostring(err))
			shell.redraw()
			return
		end
		local found = {}
		for _, ifaces in pairs(ret[1] or {}) do
			local s = ifaces[SOURCE]
			if s and type(s.UID) == "string" and type(s.Data) == "string" then
				found[s.UID] = keyfile(s.Data)
			end
		end
		sync_calendars(found)
	end)
end

-- Reads the registry again soon, once for a burst of changes.
local reload_timer
local function reload_soon(ms)
	if reload_timer then
		reload_timer:cancel()
	end
	reload_timer = shell.timer(ms, function()
		reload_timer = nil
		load_registry()
	end)
end

local function connect()
	-- Sources added, removed or changed (a colour, a name, shown or not).
	bus:watch({
		sender = SOURCES,
		path = SOURCES_PATH,
		iface = OBJECT_MANAGER,
		on_signal = function()
			reload_soon(500)
		end,
	})
	bus:watch({
		sender = SOURCES,
		iface = PROPERTIES,
		member = "PropertiesChanged",
		on_signal = function(args)
			if args[1] == SOURCE and type(args[2]) == "table" and args[2].Data ~= nil then
				reload_soon(500)
			end
		end,
	})
	-- EDS restarted, or a backend went away: open everything again.
	bus:watch_names(EDS, function(name, owner)
		if owner then
			return
		end
		local hit = name == SOURCES or name == FACTORY
		for _, cal in pairs(calendars) do
			hit = hit or cal.bus == name
		end
		if hit then
			for _, cal in pairs(calendars) do
				close_calendar(cal, true)
			end
			order = {}
			rebuild()
			reload_soon(2000)
		end
	end)
	load_registry()
end

-- Asks EDS to sync the remote calendars, at most every few minutes.
local function refresh()
	if last_refresh and os.time() - last_refresh < 300 then
		return
	end
	last_refresh = os.time()
	for _, cal in ipairs(order) do
		-- Local calendars can't: that's fine.
		if cal.path then
			call(cal.bus, cal.path, CALENDAR, "Refresh")
		end
	end
end

local function loading()
	if not registry_loaded then
		return true
	end
	for _, cal in ipairs(order) do
		if not cal.ready and not cal.failed then
			return true
		end
	end
	return false
end

-- Popup state ------------------------------------------------------------------

local view_y, view_m -- the month shown
local selected -- the selected day; the agenda starts there
local detail -- the row_key() of the agenda row that is expanded
local copied -- the row_key() of the row last copied
local is_open, closed_at = false, nil

local function go_today()
	selected = today()
	view_y, view_m = civil(selected)
	detail = nil
	shell.redraw()
end

-- Shows the month `delta` months away, and selects today in the current
-- month or else the month's first day, so the agenda follows the page.
local function page(delta)
	local m = view_y * 12 + view_m - 1 + delta
	view_y, view_m = m // 12, m % 12 + 1
	local t = today()
	local ty, tm = civil(t)
	selected = (ty == view_y and tm == view_m) and t or days_from_civil(view_y, view_m, 1)
	detail = nil
	shell.redraw()
end

local function select_day(d)
	selected = d
	local y, m = civil(d)
	view_y, view_m = y, m
	detail = nil
	shell.redraw()
end

-- Text -------------------------------------------------------------------------

local function day_title(d, t)
	local date = fdate("%A %e %B", day_start(d))
	if d == t then
		return "Today · " .. date
	end
	if d == t + 1 then
		return "Tomorrow · " .. date
	end
	return date
end

-- When occurrence `o` happens, as seen from day `d`.
local function when_on(o, d)
	if o.ev.allday then
		local len = o.e - o.s
		if len > 1 then
			return string.format("All day · day %d of %d", d - o.s + 1, len)
		end
		return "All day"
	end
	local starts, ends = o.s >= day_start(d), o.e <= day_start(d + 1)
	if starts and ends then
		if o.e == o.s then
			return ftime(o.s)
		end
		return ftime(o.s) .. " – " .. ftime(o.e)
	elseif starts then
		return "From " .. ftime(o.s)
	elseif ends then
		return "Until " .. ftime(o.e)
	end
	return "All day"
end

-- When occurrence `o` happens, in full.
local function when_long(o)
	local long = "%A %e %B %Y"
	if o.ev.allday then
		local first = fdate(long, day_start(o.s))
		if o.e - o.s <= 1 then
			return first
		end
		return first .. " – " .. fdate(long, day_start(o.e - 1))
	end
	local first = fdate(long, o.s)
	if o.e == o.s then
		return first .. ", " .. ftime(o.s)
	end
	if day_of(o.s) == day_of(o.e - 1) then
		return first .. ", " .. ftime(o.s) .. " – " .. ftime(o.e)
	end
	return first .. ", " .. ftime(o.s) .. " – " .. fdate(long, o.e) .. ", " .. ftime(o.e)
end

local FREQ_NAMES = { DAILY = "day", WEEKLY = "week", MONTHLY = "month", YEARLY = "year" }

local function repeats(r)
	local unit = FREQ_NAMES[r.freq]
	local text = r.interval == 1 and ("Every " .. unit) or string.format("Every %d %ss", r.interval, unit)
	if r.count then
		text = text .. string.format(", %d times", r.count)
	end
	if r.till then
		local t = r.till.day and day_start(r.till.day) or r.till.t
		text = text .. ", until " .. fdate("%e %B %Y", t)
	end
	return text
end

-- The first web link in `s`.
local function find_link(s)
	if not s then
		return nil
	end
	local url = s:match("https?://[%w%-%._~:/%?#%[%]@!%$&'%(%)%*%+,;=%%]+")
	return url and (url:gsub("[%.,;:!%?%)]+$", ""))
end

local function link_of(ev)
	return ev.url or find_link(ev.location) or find_link(ev.description)
end

-- GNOME Calendar's id of occurrence `o`: the calendar's UID, the event's,
-- and for one occurrence of a recurring event its RECURRENCE-ID.
local function event_id(o)
	local ev = o.ev
	local id = ev.source.uid .. ":" .. (ev.uid or "")
	local rid = ev.rid
	if not rid and ev.rule then
		if ev.allday then
			rid = os.date("%Y%m%d", day_start(o.s))
		elseif ev.utc then
			rid = os.date("!%Y%m%dT%H%M%SZ", o.s)
		elseif ev.zone then
			local d = tz.date(ev.zone, o.s)
			rid = string.format("%04d%02d%02dT%02d%02d%02d", d.year, d.month, d.day, d.hour, d.min, d.sec)
		else
			rid = os.date("%Y%m%dT%H%M%S", o.s)
		end
	end
	return rid and (id .. ":" .. rid) or id
end

-- Runs `argv` with the placeholders filled in for occurrence `o`.
local function run_for(what, argv, o)
	local ev = o.ev
	local start = ev.allday and day_start(o.s) or o.s
	local values = {
		title = ev.title,
		url = link_of(ev) or "",
		uid = ev.uid or "",
		location = ev.location or "",
		start = os.date("%Y-%m-%dT%H:%M:%S", start),
		date = os.date("%Y-%m-%d", start),
		calendar = ev.source.uid,
		event = event_id(o),
	}
	local filled = {}
	for i, a in ipairs(argv) do
		filled[i] = (a:gsub("{(%w+)}", function(k)
			return values[k]
		end))
	end
	local ok, err = shell.run(filled)
	if not ok then
		print(what .. ": " .. tostring(err))
	end
end

local function open_event(o)
	local link = link_of(o.ev)
	if open_argv then
		run_for("open", open_argv, o)
	elseif link then
		run_for("xdg-open", { "xdg-open", link }, o)
	end
end

-- Popup ------------------------------------------------------------------------

local function weekday_name(wd)
	-- 2023-01-01 was a Sunday.
	return fdate("%a", day_start(days_from_civil(2023, 1, 1) + wd))
end

local function header(t)
	local ty, tm = civil(t)
	local away = ty ~= view_y or tm ~= view_m or selected ~= t
	return ui.row({
		align = "center",
		gap = 4,
		ui.text({
			fdate("%B %Y", day_start(days_from_civil(view_y, view_m, 1))),
			style = "title",
			grow = 1,
			max_lines = 1,
		}),
		away and ui.button({ key = "today", label = "Today", variant = "ghost", on_click = go_today }) or nil,
		ui.button({
			key = "prev",
			icon = "go-previous-symbolic",
			variant = "ghost",
			tooltip = "Previous month",
			on_click = function()
				page(-1)
			end,
		}),
		ui.button({
			key = "next",
			icon = "go-next-symbolic",
			variant = "ghost",
			tooltip = "Next month",
			on_click = function()
				page(1)
			end,
		}),
	})
end

local function day_cell(d, list, t)
	local _, m, dd = civil(d)
	local sel, now = d == selected, d == t
	local color = sel and theme.accent_text or now and theme.accent or m == view_m and theme.text or theme.muted
	local dots = { gap = 2, justify = "center", height = 4 }
	for i, o in ipairs(list or {}) do
		if i > 3 then
			break
		end
		dots[#dots + 1] = ui.box({
			width = 4,
			height = 4,
			radius = 2,
			background = sel and theme.accent_text or o.ev.source.color,
		})
	end
	return ui.col({
		key = "day" .. d,
		align = "center",
		gap = 2,
		padding = { 4, 0 },
		radius = 8,
		background = sel and theme.accent or nil,
		border = (now and not sel) and { width = 1, color = theme.accent } or nil,
		hover = not sel and { background = theme.hover } or nil,
		on_click = function()
			select_day(d)
		end,
		ui.text({ dd, color = color, weight = (sel or now) and "bold" or "normal" }),
		ui.row(dots),
	})
end

-- The first day the month grid shows.
local function grid_start()
	local first = days_from_civil(view_y, view_m, 1)
	return first - (weekday(first) - week_start) % 7
end

local function month_grid(t, days)
	local start = grid_start()
	local columns = {}
	if week_numbers then
		columns[1] = "auto"
	end
	for _ = 1, 7 do
		columns[#columns + 1] = "1fr"
	end
	local cells = { columns = columns, gap = 2, row_gap = 2, width = "100%" }
	local function add(n)
		cells[#cells + 1] = n
	end
	if week_numbers then
		add(ui.text({ "", style = "caption" }))
	end
	for i = 0, 6 do
		add(ui.text({
			weekday_name((week_start + i) % 7),
			style = "caption",
			color = theme.muted,
			align = "center",
			max_lines = 1,
		}))
	end
	for w = 0, 5 do
		local ws = start + w * 7
		if week_numbers then
			-- The ISO week of the row's Monday.
			local monday = ws + (1 - week_start) % 7
			add(ui.col({
				align = "center",
				padding = { 4, 0 },
				ui.text({ tonumber(os.date("%V", day_start(monday))), style = "caption", color = theme.muted }),
			}))
		end
		for i = 0, 6 do
			add(day_cell(ws + i, days[ws + i], t))
		end
	end
	return ui.grid(cells)
end

-- Identifies the row of occurrence `o` on day `d` across redraws, which
-- may rebuild the occurrence tables.
local function row_key(o, d)
	return o.ev.okey .. "\n" .. (o.ev.rid or "") .. "\n" .. o.s .. "\n" .. d
end

-- The details of an expanded agenda row, shown below its title.
local function details(o, key)
	local ev = o.ev
	local link = link_of(ev)
	local rows = { gap = 8, padding = { 2, 6, 8, 17 } }
	local function line(lead, text, lines)
		rows[#rows + 1] = ui.row({
			gap = 8,
			align = "start",
			ui.stack({ width = 16, height = 16, lead }),
			ui.text({ text, grow = 1, max_lines = lines }),
		})
	end
	line(ui.box({ width = 10, height = 10, radius = 5, background = ev.source.color }), ev.source.name, 1)
	if ev.location then
		line(ui.icon({ "mark-location-symbolic", size = 16 }), ev.location, 3)
	end
	if ev.rule then
		line(ui.icon({ "media-playlist-repeat-symbolic", size = 16 }), repeats(ev.rule), 2)
	end
	if ev.zone and not ev.allday then
		-- The time where the event is: os.date in UTC, moved by the zone's offset.
		local a, b = tz.date(ev.zone, o.s), tz.date(ev.zone, o.e)
		local text = fdate("!" .. time_format, o.s + a.offset)
		if o.e > o.s then
			text = text .. " – " .. fdate("!" .. time_format, o.e + b.offset)
		end
		text = text .. " " .. a.abbrev .. " · " .. (zone_names[ev.zone] or ev.zone:gsub("_", " "))
		line(ui.icon({ "preferences-system-time-symbolic", size = 16 }), text, 2)
	end
	if ev.description then
		-- Clamped rather than scrolled: the agenda around it already scrolls.
		rows[#rows + 1] = ui.text({ ev.description, style = "muted", max_lines = 8 })
	end
	rows[#rows + 1] = ui.row({
		gap = 8,
		justify = "end",
		ui.button({
			key = "copy",
			icon = "edit-copy-symbolic",
			label = copied == key and "Copied" or "Copy",
			on_click = function()
				local text = ev.title .. "\n" .. when_long(o)
				if ev.location then
					text = text .. "\n" .. ev.location
				end
				if link then
					text = text .. "\n" .. link
				end
				shell.clipboard(text)
				copied = key
				shell.redraw()
			end,
		}),
		calendar_argv and ui.button({
			key = "calendar",
			icon = "x-office-calendar-symbolic",
			tooltip = "Show in Calendar",
			on_click = function()
				run_for("calendar", calendar_argv, o)
			end,
		}) or nil,
		(open_argv or link) and ui.button({
			key = "open",
			label = "Open",
			variant = "filled",
			icon = "send-to-symbolic",
			tooltip = link,
			on_click = function()
				open_event(o)
			end,
		}) or nil,
	})
	return ui.col(rows)
end

-- An agenda row; clicking it expands its details in place, or collapses them.
local function event_row(o, d, i, now)
	local ev = o.ev
	local key = row_key(o, d)
	local open = detail == key
	local sub
	if open then
		sub = when_long(o)
	else
		sub = when_on(o, d)
		if ev.location then
			sub = sub .. " · " .. ev.location
		end
	end
	-- Keys are global to the popup: each row's must be its own.
	local id = "ev" .. d .. "-" .. i
	return ui.col({
		key = id,
		-- Scrolls the agenda to show the details when they open.
		reveal = open,
		radius = 6,
		background = open and theme.inset or nil,
		opacity = not open and is_past(o, now) and 0.5 or nil,
		ui.row({
			key = id .. "-head",
			gap = 8,
			padding = { 4, 6 },
			radius = 6,
			align = "stretch",
			hover = { background = theme.hover },
			on_click = function()
				detail, copied = not open and key or nil, nil
				shell.redraw()
			end,
			ui.box({ width = 3, radius = 2, background = ev.source.color }),
			ui.col({
				grow = 1,
				gap = 1,
				ui.text({ ev.title, max_lines = open and 3 or 1, weight = open and "bold" or "normal" }),
				ui.text({ sub, style = "caption", color = theme.muted, max_lines = open and 2 or 1 }),
			}),
		}),
		open and details(o, key) or nil,
	})
end

local function agenda(t, days)
	local now = os.time()
	local items = { gap = 10 }
	local shown, hidden = 0, 0
	for d = selected, selected + agenda_days - 1 do
		local list = days[d]
		if list and shown >= AGENDA_MAX then
			hidden = hidden + #list
		elseif list then
			sorted(list)
			local col = {
				gap = 2,
				ui.text({
					day_title(d, t),
					style = "caption",
					weight = "bold",
					color = d == t and theme.accent or theme.muted,
					max_lines = 1,
				}),
			}
			for i, o in ipairs(list) do
				if shown >= AGENDA_MAX then
					hidden = hidden + 1
				else
					col[#col + 1] = event_row(o, d, i, now)
					shown = shown + 1
				end
			end
			items[#items + 1] = ui.col(col)
		end
	end
	if hidden > 0 then
		items[#items + 1] = ui.text({ string.format("%d more – pick a later day", hidden), style = "muted" })
	end
	if #items == 0 then
		local text
		if problem then
			text = problem
		elseif loading() and #events == 0 then
			text = "Loading…"
		elseif #order == 0 then
			text = "No calendars. Add one in GNOME Calendar."
		elseif agenda_days == 1 then
			text = "No events"
		else
			text = string.format("No events in the next %d days", agenda_days)
		end
		items[1] = ui.text({ text, style = "muted" })
	end
	-- A fixed height, so the popup keeps its size across days and months.
	return ui.scroll({ key = "agenda", height = 260, ui.col(items) })
end

function P.popup()
	if not show_popup then
		return nil
	end
	local t = today()
	if not selected then
		selected = t
		view_y, view_m = civil(t)
	end
	local width = week_numbers and 330 or 300
	-- One query for the grid and the agenda when they are close together.
	local gs, ae = grid_start(), selected + agenda_days
	local grid_days, list_days
	if selected >= gs - 42 and selected <= gs + 42 then
		grid_days = query(math.min(gs, selected), math.max(gs + 42, ae))
		list_days = grid_days
	else
		grid_days, list_days = query(gs, gs + 42), query(selected, ae)
	end
	return ui.col({
		padding = 14,
		gap = 10,
		width = width,
		header(t),
		month_grid(t, grid_days),
		ui.divider({}),
		agenda(t, list_days),
	})
end

function P.on_open()
	is_open = true
	shell.attention.clear("reminder")
	-- Come back to today after the popup has been closed for a while.
	if not selected or not closed_at or os.time() - closed_at > 120 then
		selected = today()
		view_y, view_m = civil(selected)
		detail = nil
	end
	refresh()
	shell.redraw()
end

function P.on_close()
	is_open, closed_at, copied = false, os.time(), nil
end

-- The calendar page --------------------------------------------------------------

-- A tear-off pad, today's sheet on top. When the day changes, the old
-- sheet tears off and falls (`t` 0 to 0.5); the page rests at 0.5, and
-- under the pointer its corner curls up on tomorrow's date (0.5 to 1). A
-- new reminder flicks the corner instead of the tear.

local PAPER, BAND, INK, PEEK = "#f8f8f8", "#ff3b30", "#1c1c1e", "#8e8e93"
local BACK = "#dcdce0" -- a sheet's back, in the curl
local BAND_PATH = "M 8 34 L 8 26 A 18 18 0 0 1 26 8 L 74 8 A 18 18 0 0 1 92 26 L 92 34 Z"
local BODY_PATH = "M 8 34 L 92 34 L 92 74 A 18 18 0 0 1 74 92 L 26 92 A 18 18 0 0 1 8 74 Z"
-- How far the corner curls under the pointer, along the edges.
local CURL = 32
-- For this long after the day changes (or a reminder comes), a tile that
-- first shows the page still plays it.
local PLAYS_FOR = 60

local last_day -- the day the page showed last
local turned -- { from = the day before, at = when } once the day changed
local flicked = { n = 0, at = 0 } -- reminders that flicked the corner; the last one's time

local function smooth(x)
	x = math.max(0, math.min(1, x))
	return x * x * (3 - 2 * x)
end

-- `color` ("#rrggbb") at opacity `a`.
local function fade(color, a)
	return string.format("%s%02x", color, math.floor(math.max(0, math.min(1, a)) * 255 + 0.5))
end

-- Day `day`'s sheet, its paper at opacity `a` and its ink at `ink`: whole
-- (`band`: with the month), or below the band; with `dots`.
local function sheet(c, day, dots, a, ink, band)
	local _, _, d = civil(day)
	if band then
		c:rect({ x = 8, y = 8, w = 84, h = 84, radius = 18, fill = fade(PAPER, a) })
		c:path({ d = BAND_PATH, fill = fade(BAND, a) })
		local month = fdate("%b", day_start(day)):upper()
		c:text({ month, x = 50, y = 21, size = 14, bold = true, align = "center", color = fade("#ffffff", ink) })
	else
		c:path({ d = BODY_PATH, fill = fade(PAPER, a) })
	end
	c:text({
		d,
		x = 50,
		y = #dots > 0 and 59 or 62,
		size = 38,
		bold = true,
		align = "center",
		color = fade(INK, ink),
	})
	local x = 50 - (#dots - 1) * 5
	for i, color in ipairs(dots) do
		c:circle({ x = x + (i - 1) * 10, y = 82, r = 3, fill = color })
	end
end

-- Day `day`'s sheet tearing off at `u` (0 to 1): it peels away from its
-- top right corner, then falls, turning, and fades. `whole`: the month
-- changed, and its band goes with it.
local function tear(c, day, whole, u)
	local peel, fall = smooth(u / 0.3), math.max(0, (u - 0.3) / 0.7)
	local top = whole and 8 or 34
	c:save()
	c:translate(92 - 8 * fall, top + 72 * fall * fall)
	c:rotate(-math.rad(9 * peel + 24 * fall))
	c:translate(-92, -top)
	local shadow = fade("#000000", 0.2 * peel * (1 - fall))
	c:save()
	c:translate(1.5, 2.5)
	if whole then
		c:rect({ x = 8, y = 8, w = 84, h = 84, radius = 18, fill = shadow })
	else
		c:path({ d = BODY_PATH, fill = shadow })
	end
	c:restore()
	sheet(c, day, {}, 1 - smooth(fall), 1 - smooth(fall * 2), whole)
	c:restore()
end

-- The bottom right corner folded over `d` along the edges, the sheet under
-- it showing date `under` once there is room.
local function curl(c, d, under)
	if d <= 10.6 then
		return -- The fold hasn't reached the rounded corner.
	end
	local f = string.format
	-- What the fold uncovers, and the flap: that mirrored over the fold
	-- (x + y = 184 - d), its ends on the fold staying where they are.
	local reveal, flap
	if d >= 18 then
		local e = 92 - d
		reveal = f("M 92 %.2f L 92 74 A 18 18 0 0 1 74 92 L %.2f 92 Z", e, e)
		flap = f("M 92 %.2f L %.2f %.2f A 18 18 0 0 0 %.2f %.2f L %.2f 92 Z", e, 110 - d, e, e, 110 - d, e)
	else
		-- The fold cuts the rounded corner: where it crosses the arc.
		local k = 36 - d
		local w = math.sqrt(math.max(0, (324 - k * k / 2) / 2))
		local ax, ay, bx, by = 74 + k / 2 + w, 74 + k / 2 - w, 74 + k / 2 - w, 74 + k / 2 + w
		reveal = f("M %.2f %.2f A 18 18 0 0 1 %.2f %.2f Z", ax, ay, bx, by)
		flap = f("M %.2f %.2f A 18 18 0 0 0 %.2f %.2f Z", ax, ay, bx, by)
	end
	c:path({ d = reveal, fill = PAPER })
	if under and d > 22 then
		c:text({
			tostring(under),
			x = 82.5,
			y = 82.5,
			size = 12,
			bold = true,
			align = "center",
			color = fade(PEEK, (d - 22) / 8),
		})
	end
	c:save()
	c:translate(-1.2, -1.2)
	c:path({ d = flap, fill = "#00000030" })
	c:restore()
	c:path({ d = flap, fill = BACK, stroke = "#00000018", width = 0.6 })
end

-- How far the corner is curled `u` (0 to 1) into a flick: up, and a
-- smaller second one.
local function flick(u)
	if u < 0.6 then
		return 30 * math.sin(math.pi * u / 0.6)
	end
	return 10 * math.sin(math.pi * (u - 0.6) / 0.4)
end

-- The page with day `t`'s date, and a dot for each of its events still to
-- come, up to three.
local function page_icon(t)
	local now = os.time()
	if last_day and t ~= last_day then
		turned = { from = last_day, at = now }
	end
	last_day = t
	local dots = {}
	for _, o in ipairs(query(t, t + 1)[t] or {}) do
		if not is_past(o, now) and #dots < 3 then
			dots[#dots + 1] = o.ev.source.color
		end
	end
	-- What plays as the page first shows: the later of the turn and a flick.
	local mode
	if turned and now - turned.at < PLAYS_FOR then
		mode = "turn"
	end
	if flicked.n > 0 and now - flicked.at < PLAYS_FOR and not (mode and turned.at > flicked.at) then
		mode = "flick"
	end
	local from_day = turned and turned.from
	local whole = false
	if from_day then
		local _, fm = civil(from_day)
		local _, tm = civil(t)
		whole = fm ~= tm
	end
	local _, _, next_d = civil(t + 1)
	return ui.canvas({
		-- A new key for each day and flick, so each plays once.
		key = "page:" .. t .. ":" .. flicked.n,
		frames = 60,
		value = 0.5,
		from = mode and 0 or nil,
		hover = 1,
		transition = 800,
		easing = "linear",
		draw = function(c, x)
			x = x or 0.5
			sheet(c, t, dots, 1, 1, true)
			if x < 0.5 and mode == "turn" then
				tear(c, from_day, whole, x * 2)
			elseif x < 0.5 and mode == "flick" then
				curl(c, flick(x * 2))
			elseif x > 0.5 then
				curl(c, CURL * smooth((x - 0.5) * 2), next_d)
			end
		end,
	})
end

-- Icon and label -----------------------------------------------------------------

-- Today's timed events on now or still to come, at most `n`.
local function upcoming(n)
	local t, now = today(), os.time()
	local out = {}
	for _, o in ipairs(sorted(query(t, t + 1)[t]) or {}) do
		if #out >= n then
			break
		end
		if not o.ev.allday and not is_past(o, now) then
			out[#out + 1] = o
		end
	end
	return out
end

local function when(o, now)
	return o.s <= now and "Now" or ftime(o.s)
end

-- A wide tile: the page (or the item's icon) at the start, and beside it
-- the next event today; extra-wide, also the one after it. With nothing
-- left today, the weekday.
local function wide(tile)
	local h = tile.h
	local roomy = tile.span == "extra-wide"
	local t, now = today(), os.time()
	-- As wide as the tile is tall.
	local side = string.format("%.3f%%", 100 * h / tile.w)
	local sq = ui.stack({
		width = side,
		min_width = side,
		height = "100%",
		face and page_icon(t) or ui.app_icon({}),
	})
	local list = upcoming(roomy and 2 or 1)
	local lines = {
		grow = 1,
		min_width = 0,
		gap = h * 0.02,
		padding = { right = h * (roomy and 0.04 or 0.02) },
	}
	local big, small = h * (roomy and 0.15 or 0.13), h * (roomy and 0.13 or 0.12)
	local first = list[1]
	if first then
		lines[#lines + 1] =
			ui.text({ when(first, now), size = big, weight = "bold", color = theme.text, max_lines = 1 })
		lines[#lines + 1] = ui.text({
			first.ev.title,
			size = small,
			color = theme.text,
			max_lines = (roomy and list[2]) and 2 or 3,
		})
		local second = list[2]
		if second then
			lines[#lines + 1] = ui.text({
				when(second, now) .. " " .. second.ev.title,
				size = small,
				color = theme.muted,
				max_lines = 1,
			})
		end
	else
		local day = day_start(t)
		lines[#lines + 1] = ui.text({
			fdate(roomy and "%A" or "%a", day),
			size = big,
			weight = "bold",
			color = theme.text,
			max_lines = 1,
		})
		lines[#lines + 1] = ui.text({
			roomy and "No more events today" or "No events",
			size = small,
			color = theme.muted,
			max_lines = 2,
		})
	end
	return ui.row({
		width = "100%",
		height = "100%",
		align = "center",
		gap = h * (roomy and 0.08 or 0.06),
		sq,
		ui.col(lines),
	})
end

function P.icon(tile)
	if tile and tile.span and tile.span ~= "normal" then
		return wide(tile)
	end
	if not face then
		return nil
	end
	return page_icon(today())
end

function P.label()
	if not show_label then
		return nil
	end
	local now = os.time()
	local text = fdate(label_format, now)
	local o = next_event()
	if o then
		text = text .. " · " .. (o.s <= now and "Now: " or (ftime(o.s) .. " ")) .. o.ev.title
	end
	return text
end

-- Reminders ----------------------------------------------------------------------

-- An event's alarms (VALARM) show as banners that stay until dismissed or
-- snoozed, or the event is over. Each fires once; one missed while the
-- dock wasn't running still fires if its event hasn't begun.

local ALARM_NOTIFY = "org.gnome.Evolution-alarm-notify"
-- How many days ahead alarms are looked for, and how late (s) one may
-- still fire once its event has begun.
local LOOKAHEAD, GRACE = 8, 300
-- The most reminders kept at once.
local MAX_REMINDERS = 16
local MEETINGS = {
	"meet%.google%.com",
	"zoom%.us",
	"teams%.microsoft%.com",
	"teams%.live%.com",
	"webex%.com",
	"meet%.jit%.si",
	"whereby%.com",
}

local alarm_daemon -- evolution-alarm-notify runs; nil until known
local reminders = {} -- by banner key: { o = occurrence, snoozed = until when }
local fired = {} -- the alarms that fired, by key: when their event ends
local scan_timer, rescan_timer

-- Reminders are banners: only where there are banners (the dock).
local function reminding()
	if not shell.banner then
		return false
	end
	if remind == "auto" then
		return alarm_daemon == false
	end
	return remind
end

-- When occurrence `o` begins and ends; one of a moment stays a while.
local function bounds(o)
	if o.ev.allday then
		return midnight(o.s), midnight(o.e)
	end
	return o.s, o.e > o.s and o.e or o.s + 900
end

local function alarm_time(o, a)
	if a.at then
		return a.at
	end
	local ev = o.ev
	local base = a.from_end and o.e or o.s
	return (ev.allday and midnight(base) or base) + a.offset
end

-- Alarm `i` of occurrence `o`'s banner key.
local function reminder_key(o, i)
	local ev = o.ev
	return table.concat({ "r", ev.source.uid, ev.uid or "", ev.rid or "", o.s, i }, ":")
end

-- Light the dock for the reminder of `o`; without one, stop if no
-- reminder shows.
local function attend(o)
	if not shell.attention then
		return
	end
	if not o then
		for _, r in pairs(reminders) do
			if not r.snoozed then
				return
			end
		end
		shell.attention.clear("reminder")
		return
	end
	if face then
		-- The flick is the page's own.
		flicked = { n = flicked.n + 1, at = os.time() }
	end
	if attention then
		shell.attention({ key = "reminder", color = o.ev.source.color, pulses = 1 })
	end
	shell.redraw()
end

local function drop_reminder(key)
	if reminders[key] then
		reminders[key] = nil
		shell.banner.close(key)
	end
end

-- Shows the alarms that are due, closes the reminders of events that are
-- over or gone, and wakes again for the next.
local function scan()
	if scan_timer then
		scan_timer:cancel()
		scan_timer = nil
	end
	local now, t = os.time(), today()
	local on, next_at, latest = reminding(), nil, nil
	local function soon(at)
		next_at = math.min(next_at or at, at)
	end
	local count = 0
	for _ in pairs(reminders) do
		count = count + 1
	end
	local seen, done = {}, {}
	for _, list in pairs(query(t - 1, t + LOOKAHEAD)) do
		for _, o in ipairs(list) do
			-- A multi-day occurrence is on each of its days.
			if o.ev.alarms and not done[o] then
				done[o] = true
				local start, stop = bounds(o)
				for i, a in ipairs(o.ev.alarms) do
					local key = reminder_key(o, i)
					seen[key] = true
					if reminders[key] then
						reminders[key].o = o -- the events may have been rebuilt
					end
					local at = alarm_time(o, a)
					if on and stop > now and not fired[key] and not (a.ack and a.ack >= at) then
						if at > now then
							soon(at)
						elseif (now < start or now - at <= GRACE) and count < MAX_REMINDERS then
							fired[key] = stop
							reminders[key] = { o = o }
							count = count + 1
							shell.banner.show({ key = key, timeout = 0 })
							if not latest or at > latest.at then
								latest = { o = o, at = at }
							end
						end
					end
				end
			end
		end
	end
	for key, r in pairs(reminders) do
		local _, stop = bounds(r.o)
		if not seen[key] or stop <= now then
			drop_reminder(key)
		elseif r.snoozed and r.snoozed <= now then
			r.snoozed = nil
			shell.banner.show({ key = key, timeout = 0 })
			latest = latest or { o = r.o }
			soon(stop)
		else
			soon(r.snoozed or stop)
		end
	end
	for key, stop in pairs(fired) do
		if stop <= now then
			fired[key] = nil
		end
	end
	attend(latest and latest.o)
	if next_at then
		local ms = math.floor(math.min(6 * 3600, math.max(1, next_at - now)) * 1000) + 200
		scan_timer = shell.timer(ms, scan)
	end
end

rescan = function()
	if not rescan_timer then
		rescan_timer = shell.timer(500, function()
			rescan_timer = nil
			scan()
		end)
	end
end

-- How soon occurrence `o` is, as its reminder says.
local function how_soon(o, now)
	local ev, t = o.ev, today()
	local d = ev.allday and o.s or day_of(o.s)
	local lead
	if not ev.allday and o.s <= now then
		lead = "Now"
	elseif not ev.allday and o.s - now < 3600 then
		lead = string.format("In %d min", math.max(1, math.ceil((o.s - now) / 60)))
	elseif d <= t then
		lead = "Today"
	elseif d == t + 1 then
		lead = "Tomorrow"
	else
		lead = fdate("%A %e %B", day_start(d))
	end
	return lead .. " · " .. when_on(o, math.max(d, t))
end

local function is_meeting(link)
	for _, p in ipairs(MEETINGS) do
		if link:match("^https?://[^/]*" .. p) then
			return true
		end
	end
	return false
end

local function reminder_card(key, o)
	local ev = o.ev
	local link = link_of(ev)
	-- Acted on: it has been seen.
	local function done()
		drop_reminder(key)
		attend(nil)
	end
	local buttons = {
		gap = 6,
		width = "100%",
		ui.button({
			key = "snooze",
			icon = "alarm-symbolic",
			label = string.format("Snooze %d min", snooze),
			grow = 1,
			on_click = function()
				local r = reminders[key]
				if r then
					r.snoozed = os.time() + snooze * 60
					shell.banner.close(key)
					attend(nil)
					scan()
				end
			end,
		}),
	}
	if calendar_argv then
		buttons[#buttons + 1] = ui.button({
			key = "calendar",
			icon = "x-office-calendar-symbolic",
			tooltip = "Show in Calendar",
			on_click = function()
				run_for("calendar", calendar_argv, o)
				done()
			end,
		})
	end
	if open_argv or link then
		buttons[#buttons + 1] = ui.button({
			key = "open",
			label = link and is_meeting(link) and "Join" or "Open",
			icon = "send-to-symbolic",
			variant = "filled",
			tooltip = link,
			grow = 1,
			on_click = function()
				open_event(o)
				done()
			end,
		})
	end
	return ui.col({
		gap = 8,
		width = "100%",
		ui.row({
			gap = 6,
			width = "100%",
			ui.icon({ "x-office-calendar-symbolic", size = 16, color = theme.muted }),
			ui.text({ ev.source.name, style = "caption", max_lines = 1, grow = 1 }),
		}),
		ui.row({
			gap = 8,
			align = "stretch",
			width = "100%",
			ui.box({ width = 3, radius = 2, background = ev.source.color }),
			ui.col({
				gap = 2,
				grow = 1,
				min_width = 0,
				ui.text({ ev.title, weight = "bold", max_lines = 2 }),
				ui.text({ how_soon(o, os.time()), style = "caption", color = theme.muted, max_lines = 1 }),
				ev.location and ui.text({ ev.location, style = "caption", color = theme.muted, max_lines = 2 }) or nil,
			}),
		}),
		ui.row(buttons),
	})
end

function P.banner(key)
	local r = reminders[key]
	if r and not r.snoozed then
		return reminder_card(key, r.o)
	end
end

-- Dismissed, or pushed out by too many banners: it has been seen.
function P.on_banner_closed(key)
	reminders[key] = nil
	attend(nil)
end

-- What the label, the icon and the desktop depend on besides the events:
-- the day, the next event, and which of today's events are over, on or
-- still to come.
local function current_signature()
	local t, now = today(), os.time()
	local parts = { t }
	local o = next_event()
	-- Its start too: "Now" replaces its time.
	parts[#parts + 1] = o and (o.s .. (o.s <= now and "n" or "") .. o.ev.title) or ""
	for _, x in ipairs(query(t, t + 1)[t] or {}) do
		parts[#parts + 1] = is_past(x, now) and "p" or (x.s <= now and not x.ev.allday) and "n" or "f"
	end
	return table.concat(parts, ":")
end

local function tick()
	scan()
	local sig = current_signature()
	-- Redraw when something shown changed, every minute while the popup is
	-- open so past events fade, and while reminders say how soon.
	if sig ~= signature or is_open or next(reminders) then
		signature = sig
		shell.redraw()
	end
end

-- Desktop ------------------------------------------------------------------------

-- Today's date, large.
local function desk_header(t)
	local _, _, d = civil(t)
	local day = day_start(t)
	return ui.row({
		gap = 12,
		align = "center",
		ui.text({ d, size = 40, weight = "bold", color = theme.accent }),
		ui.col({
			grow = 1,
			min_width = 0,
			ui.text({ fdate("%A", day), weight = "bold", max_lines = 1 }),
			ui.text({ fdate("%B %Y", day), style = "muted", max_lines = 1 }),
		}),
	})
end

-- This month's grid, today marked and a dot under each day with events;
-- nothing in it takes the pointer.
local function desk_month(t)
	local y, m = civil(t)
	local first = days_from_civil(y, m, 1)
	local start = first - (weekday(first) - week_start) % 7
	local rows = (first + month_len(y, m) - start + 6) // 7
	local days = query(start, start + rows * 7)
	local cells = { columns = { "1fr", "1fr", "1fr", "1fr", "1fr", "1fr", "1fr" }, row_gap = 2, width = "100%" }
	for i = 0, 6 do
		cells[#cells + 1] = ui.text({
			weekday_name((week_start + i) % 7),
			style = "caption",
			color = theme.muted,
			align = "center",
			max_lines = 1,
		})
	end
	for d = start, start + rows * 7 - 1 do
		local _, dm, dd = civil(d)
		local now = d == t
		local color = now and theme.accent_text or dm == m and theme.text or theme.muted
		local dot = days[d] and dm == m and not now
		cells[#cells + 1] = ui.col({
			align = "center",
			gap = 1,
			padding = { 3, 0 },
			radius = 8,
			background = now and theme.accent or nil,
			opacity = dm ~= m and 0.5 or nil,
			ui.text({ dd, style = "caption", color = color, weight = now and "bold" or "normal" }),
			ui.box({ width = 4, height = 4, radius = 2, background = dot and theme.muted or "transparent" }),
		})
	end
	return ui.grid(cells)
end

-- An event in the agenda: its calendar's colour, its title, and when;
-- a click opens its link (or runs `open`).
local function desk_row(o, d, i, t, now)
	local ev = o.ev
	local sub = when_on(o, d)
	if d == t and not ev.allday and o.s <= now then
		sub = "Now · " .. sub
	end
	if ev.location then
		sub = sub .. " · " .. ev.location
	end
	local opens = open_argv or link_of(ev)
	return ui.row({
		key = opens and ("desk" .. d .. "-" .. i) or nil,
		gap = 8,
		padding = { 3, 4 },
		radius = 6,
		align = "stretch",
		hover = opens and { background = theme.hover } or nil,
		on_click = opens and function()
			open_event(o)
		end or nil,
		ui.box({ width = 3, radius = 2, background = ev.source.color }),
		ui.col({
			grow = 1,
			min_width = 0,
			gap = 1,
			ui.text({ ev.title, max_lines = 1 }),
			ui.text({ sub, style = "caption", color = theme.muted, max_lines = 1 }),
		}),
	})
end

-- The events not over yet from today on, by day, at most `max_events`.
local function desk_agenda(t)
	local now = os.time()
	local days = query(t, t + desk_days)
	local items = { gap = 8 }
	local shown = 0
	for d = t, t + desk_days - 1 do
		local col = { gap = 1 }
		for i, o in ipairs(sorted(days[d]) or {}) do
			if shown >= max_events then
				break
			end
			if not is_past(o, now) then
				if #col == 0 then
					col[1] = ui.text({
						day_title(d, t),
						style = "caption",
						weight = "bold",
						color = d == t and theme.accent or theme.muted,
						max_lines = 1,
					})
				end
				col[#col + 1] = desk_row(o, d, i, t, now)
				shown = shown + 1
			end
		end
		if #col > 0 then
			items[#items + 1] = ui.col(col)
		end
	end
	if #items == 0 then
		local text
		if problem then
			text = problem
		elseif loading() and #events == 0 then
			text = "Loading…"
		elseif #order == 0 then
			text = "No calendars. Add one in GNOME Calendar."
		elseif desk_days == 1 then
			text = "No more events today"
		else
			text = string.format("No events in the next %d days", desk_days)
		end
		items[1] = ui.text({ text, style = "muted" })
	end
	return ui.col(items)
end

function P.desktop(frame)
	local t = today()
	-- The card's padding in the box too.
	local width = math.max(200, math.min(300, frame.w - (glass and 36 or 0)))
	local body = ui.col({
		gap = 12,
		width = width,
		desk_header(t),
		show_month and desk_month(t) or nil,
		show_month and ui.divider({}) or nil,
		desk_agenda(t),
	})
	if not glass then
		return body
	end
	return ui.box({ variant = "glass", radius = 20, padding = 18, body })
end

-- Nothing to keep up to date while nobody sees it; when seen again, it
-- catches up at once and asks EDS to sync.
local ticker

function P.on_visible(on)
	if ticker then
		ticker:cancel()
		ticker = nil
	end
	if on then
		refresh()
		tick()
		ticker = shell.every(30 * 1000, tick)
	end
end

-- Setup ----------------------------------------------------------------------------

local WEEK_STARTS = { sunday = 0, monday = 1, saturday = 6 }

-- An argv option: a list of strings, or a string split at spaces.
local function argv_option(v)
	local argv = {}
	if type(v) == "table" then
		for _, a in ipairs(v) do
			argv[#argv + 1] = tostring(a)
		end
	elseif type(v) == "string" then
		for a in v:gmatch("%S+") do
			argv[#argv + 1] = a
		end
	end
	return #argv > 0 and argv or nil
end

function P.setup(opts)
	if type(opts.week_start) == "string" and WEEK_STARTS[opts.week_start:lower()] then
		week_start = WEEK_STARTS[opts.week_start:lower()]
	end
	if type(opts.week_numbers) == "boolean" then
		week_numbers = opts.week_numbers
	end
	if type(opts.agenda_days) == "number" then
		agenda_days = math.max(1, math.min(366, math.floor(opts.agenda_days)))
		desk_days = agenda_days
	end
	if type(opts.max_events) == "number" then
		max_events = math.max(1, math.min(50, math.floor(opts.max_events)))
	end
	if type(opts.month) == "boolean" then
		show_month = opts.month
	end
	if type(opts.glass) == "boolean" then
		glass = opts.glass
	end
	if type(opts.format) == "string" then
		label_format = opts.format
	end
	if type(opts.time) == "string" then
		time_format = opts.time
	end
	if type(opts.face) == "boolean" then
		face = opts.face
	end
	-- Wider along a bottom dock only; a side dock keeps square tiles.
	if shell.span and (opts.span == "wide" or opts.span == "extra-wide") then
		shell.span({ horizontal = opts.span, vertical = "normal" })
	end
	if type(opts.label) == "boolean" then
		show_label = opts.label
	end
	if type(opts.popup) == "boolean" then
		show_popup = opts.popup
	end
	if opts.reminders == true or opts.reminders == false or opts.reminders == "auto" then
		remind = opts.reminders
	end
	if type(opts.snooze) == "number" then
		snooze = math.max(1, math.min(240, math.floor(opts.snooze)))
	end
	if type(opts.attention) == "boolean" then
		attention = opts.attention
	end
	if opts.open ~= nil then
		open_argv = argv_option(opts.open)
	end
	if opts.calendar_app == false then
		calendar_argv = nil
	elseif opts.calendar_app ~= nil then
		calendar_argv = argv_option(opts.calendar_app)
	end
	if opts.sources ~= nil then
		print("`sources` is no longer read: the calendars come from Evolution Data Server")
	end
	local list = opts.calendars
	if type(list) == "string" then
		list = { list }
	end
	if type(list) == "table" and #list > 0 then
		wanted = {}
		for _, n in ipairs(list) do
			n = tostring(n)
			wanted[n], wanted[n:lower()] = true, true
		end
	end

	connect()
	if remind == "auto" and shell.banner then
		-- evolution-alarm-notify shows the reminders already when it runs.
		bus:watch_names(ALARM_NOTIFY, function(name, owner)
			if name == ALARM_NOTIFY then
				alarm_daemon = owner ~= nil
				rescan()
			end
		end)
		local DBUS = "org.freedesktop.DBus"
		call(DBUS, "/org/freedesktop/DBus", DBUS, "NameHasOwner", "s", { ALARM_NOTIFY }, function(ret)
			if alarm_daemon == nil then
				alarm_daemon = ret ~= nil and ret[1] == true
			end
			rescan()
		end)
	end
	ticker = shell.every(30 * 1000, tick)
end

return P
