-- The screen's backlight: a library for every host's plugins
-- (`require 'shell.backlight'`). It reads /sys/class/backlight/<device>
-- and sets the level through logind (`SetBrightness` on the session), so
-- it needs neither root nor brightnessctl.
--
--   local backlight = require 'shell.backlight'
--   local b = backlight.open({ device = opts.device, min = 1, watch = true }, function(b)
--     -- found, or (with `watch`) its level changed elsewhere
--   end)
--   b.device          -- its name, once found; nil until then, or if none
--   b:level()         -- 0 to 100, or nil while not known
--   b:set(pct)        -- kept to `min`–100
--   b:step(dir, by)   -- up (1) or down (-1) to the next multiple of `by` %
--   b:refresh()       -- read it again
--   b:ready(fn)       -- fn(b) once it is found (now, if it is); never if none
--
-- Without `device`, the first under /sys/class/backlight. `min` (%, 1 by
-- default) is the lowest it is set to: 0 lets the screen go black.
-- `watch` follows writes to its `brightness` file (logind, brightnessctl);
-- changes the firmware makes by itself aren't seen, and `refresh` reads
-- them.

local M = {}

local SYS = "/sys/class/backlight/"
local LOGIND = "org.freedesktop.login1"
local SESSION = "/org/freedesktop/login1/session/auto"
local IFACE = "org.freedesktop.login1.Session"
-- A level set here holds this long (s) before reads replace it: logind
-- may not have written it yet.
local HOLD = 1

local function clamp(v, lo, hi)
	return math.max(lo, math.min(hi, v))
end

local B = {}
B.__index = B

function B:read(file)
	local text = shell.read(SYS .. self.device .. "/" .. file)
	return text and tonumber(text:match("%d+"))
end

function B:changed()
	if self.on_change then
		self.on_change(self)
	end
end

function B:level()
	if not self.device or not self.raw or not self.max or self.max <= 0 then
		return nil
	end
	return clamp(self.raw / self.max * 100, 0, 100)
end

function B:refresh()
	if self.device and shell.now() - self.set_at > HOLD then
		self.max = self:read("max_brightness") or self.max
		self.raw = self:read("brightness") or self.raw
	end
end

-- The raw value for `pct` percent (kept to `min`–100).
function B:value_of(pct)
	local value = math.floor(clamp(pct, self.min, 100) / 100 * self.max + 0.5)
	if self.min > 0 then
		value = math.max(value, 1)
	end
	return value
end

function B:set(pct)
	if not self:level() then
		return
	end
	local value = self:value_of(pct)
	self.raw, self.set_at = value, shell.now()
	self.bus = self.bus or shell.dbus.system()
	self.bus:call({
		dest = LOGIND,
		path = SESSION,
		iface = IFACE,
		method = "SetBrightness",
		signature = "ssu",
		args = { "backlight", self.device, value },
		on_reply = function(_, err)
			if err then
				print("SetBrightness: " .. tostring(err))
				self.set_at = 0
				self:refresh()
				self:changed()
			end
		end,
	})
end

-- One step up (`dir` 1) or down (-1), to the next multiple of `by` that
-- is another raw value: a level read back is rounded (45% of 512 is 230,
-- which is 44.92%), so it may sit just under or over the multiple it was
-- set to. Returns the level set, or nil.
function B:step(dir, by)
	self:refresh()
	local pct = self:level()
	if not pct then
		return nil
	end
	by = clamp(by or 5, 1, 100)
	local n = dir > 0 and math.floor(pct / by) or math.ceil(pct / by)
	local done
	repeat
		n = n + dir
		local value = self:value_of(n * by)
		if dir > 0 then
			done = value > self.raw or n * by >= 100
		else
			done = value < self.raw or n * by <= self.min
		end
	until done
	local to = clamp(n * by, self.min, 100)
	self:set(to)
	return to
end

function B:ready(fn)
	if self.device then
		fn(self)
	elseif self.waiting and #self.waiting < 16 then
		self.waiting[#self.waiting + 1] = fn
	end
end

local function found(b, name)
	b.device = name
	b.max, b.raw = b:read("max_brightness"), b:read("brightness")
	if not b.max or b.max <= 0 or not b.raw then
		print("cannot read " .. SYS .. name)
		b.device = nil
	elseif b.watch then
		local w, err = shell.watch(SYS .. name .. "/brightness", function()
			-- Not while it is being set here: logind may not have caught up.
			if shell.now() - b.set_at > HOLD then
				local raw = b:read("brightness")
				if raw and raw ~= b.raw then
					b.raw = raw
					b:changed()
				end
			end
		end)
		if not w then
			print("cannot watch " .. SYS .. name .. ": " .. tostring(err))
		end
	end
	local waiting = b.waiting or {}
	b.waiting = nil
	if b.device then
		for _, fn in ipairs(waiting) do
			fn(b)
		end
	end
	b:changed()
end

function M.open(opts, on_change)
	opts = opts or {}
	local b = setmetatable({
		min = clamp(tonumber(opts.min) or 1, 0, 100),
		watch = opts.watch == true,
		on_change = on_change,
		set_at = 0,
		waiting = {},
	}, B)
	if type(opts.device) == "string" and opts.device ~= "" then
		found(b, opts.device)
		return b
	end
	local first
	local ok, err = pcall(shell.spawn, { "ls", SYS }, {
		on_line = function(line)
			first = first or (line ~= "" and line or nil)
		end,
		on_exit = function()
			if first then
				found(b, first)
			else
				b.waiting = nil
			end
		end,
	})
	if not ok then
		print(tostring(err))
		b.waiting = nil
	end
	return b
end

return M
