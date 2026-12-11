-- Levels: the keys for the screen's backlight, the volume, the
-- microphone and the keyboard's backlight. It sets them and shows
-- nothing: the osd plugin shows each change, and the control plugin's
-- sliders follow. A background plugin: it needs only a [plugin.levels]
-- table.
--
--   [plugin.levels]
--   backlight = "intel_backlight"  # Under /sys/class/backlight; default: the
--                                  # first there; false: no brightness
--   brightness_step = 5            # % a key moves the backlight, to the next multiple
--   brightness_min = 1             # % it never goes below (0 lets the screen go black)
--   volume_step = 5                # % a key moves the volume or the microphone
--   max_volume = 1                 # Their top, up to 1.5 for 150%
--   unmute = true                  # A change of volume unmutes
--   keyboard = true                # false: no keyboard backlight (UPower)
--   keyboard_step = 1              # Levels a key moves the keyboard's backlight
--
-- Bind the keys to `wl-dock emit --topic levels.brightness.up` and the
-- like. Topics, and their payloads:
--
--   levels.brightness.up / .down   none, or a step in %
--   levels.brightness.set          a level in %
--   levels.volume.up / .down       none, or a step in %
--   levels.volume.set              a level in %
--   levels.volume.mute             none (flips it), or on or off
--   levels.mic.*                   as levels.volume, for the microphone
--   levels.keyboard.up / .down     none, or a step in levels
--   levels.keyboard.set            a level in %, to the nearest it has
--   levels.keyboard.toggle         off, or back to where it was
--
-- The volume is set with `wpctl` (PipeWire); the backlight through
-- logind (the shell.backlight library); the keyboard's through UPower.

local backlight = require("shell.backlight")

local P = {
	topics = {
		"levels.brightness.up",
		"levels.brightness.down",
		"levels.brightness.set",
		"levels.volume.up",
		"levels.volume.down",
		"levels.volume.set",
		"levels.volume.mute",
		"levels.mic.up",
		"levels.mic.down",
		"levels.mic.set",
		"levels.mic.mute",
		"levels.keyboard.up",
		"levels.keyboard.down",
		"levels.keyboard.set",
		"levels.keyboard.toggle",
	},
}

local opts = {
	brightness_step = 5,
	brightness_min = 1,
	volume_step = 5,
	max_volume = 1,
	unmute = true,
	keyboard_step = 1,
}

local function clamp(v, lo, hi)
	return math.max(lo, math.min(hi, v))
end

local function trim(v)
	if type(v) == "string" then
		v = v:match("^%s*(.-)%s*$")
		return v ~= "" and v or nil
	end
	return v
end

-- "on", true and the like: true; "off", false: false; else nil.
local function wanted(v)
	if v == true or v == "on" or v == "true" or v == 1 or v == "1" then
		return true
	elseif v == false or v == "off" or v == "false" or v == 0 or v == "0" then
		return false
	end
end

-- shell.spawn that says why it failed instead of raising; `on_exit`
-- then hears nil.
local function spawn(argv, on_exit)
	local ok, err = pcall(shell.spawn, argv, { on_exit = on_exit })
	if not ok then
		print(tostring(err))
		if on_exit then
			on_exit(nil)
		end
	end
end

-- -- brightness: shell.backlight ----------------------------------------------------

local light -- unless `backlight = false`

local function brightness(action, n, reply)
	if not light then
		return reply()
	end
	light:ready(function(b)
		if action == "set" then
			if not n then
				print("levels.brightness.set: expected a level in %")
				return reply()
			end
			b:set(n)
		else
			local by = (n and n > 0) and n or opts.brightness_step
			b:step(action == "up" and 1 or -1, by)
		end
		reply(tostring(math.floor((b:level() or 0) + 0.5)))
	end)
	if not light.device and not light.waiting then
		print("levels: no backlight under /sys/class/backlight")
		reply()
	end
end

-- -- volume and microphone: wpctl ---------------------------------------------------

-- One wpctl at a time for each: presses that come meanwhile add up.
local audio = {
	volume = { id = "@DEFAULT_AUDIO_SINK@", delta = 0 },
	mic = { id = "@DEFAULT_AUDIO_SOURCE@", delta = 0 },
}

local function audio_flush(a)
	if a.busy then
		return
	end
	local argv
	local limit = ("%.2f"):format(opts.max_volume)
	if a.mute then
		argv = { "wpctl", "set-mute", a.id, a.mute }
		a.mute = nil
	elseif a.level then
		argv = { "wpctl", "set-volume", "-l", limit, a.id, ("%d%%"):format(a.level) }
		a.level = nil
	elseif a.delta ~= 0 then
		argv = {
			"wpctl",
			"set-volume",
			"-l",
			limit,
			a.id,
			("%d%%%s"):format(math.abs(a.delta), a.delta > 0 and "+" or "-"),
		}
		a.delta = 0
	else
		return
	end
	a.busy = true
	spawn(argv, function(code)
		a.busy = false
		if code ~= 0 then
			print(table.concat(argv, " ") .. ": exited " .. tostring(code))
		end
		audio_flush(a)
	end)
end

local function volume(which, action, p)
	local a = audio[which]
	local n = tonumber(p)
	if action == "mute" then
		local want = wanted(p)
		a.mute = want == nil and "toggle" or want and "1" or "0"
	elseif action == "set" then
		if not n then
			print("levels." .. which .. ".set: expected a level in %")
			return
		end
		a.level, a.delta = math.floor(clamp(n, 0, opts.max_volume * 100) + 0.5), 0
	else
		local by = (n and n > 0) and math.floor(n + 0.5) or opts.volume_step
		a.delta = a.delta + (action == "up" and by or -by)
	end
	if action ~= "mute" and opts.unmute then
		a.mute = "0"
	end
	audio_flush(a)
end

-- -- keyboard backlight: UPower -----------------------------------------------------

local UPOWER = "org.freedesktop.UPower"
local KBD = "org.freedesktop.UPower.KbdBacklight"

local system -- the system bus
local kbds = {} -- path -> { path, max, level, last }

local function kbd_call(path, method, signature, args, done)
	system:call({
		dest = UPOWER,
		path = path,
		iface = KBD,
		method = method,
		signature = signature,
		args = args,
		on_reply = function(ret, err)
			if err then
				print(method .. ": " .. tostring(err))
			elseif done then
				done(ret)
			end
		end,
	})
end

local function kbd_device(path)
	kbd_call(path, "GetMaxBrightness", nil, nil, function(ret)
		local max = ret and tonumber(ret[1])
		if not max or max <= 0 then
			return
		end
		local d = { path = path, max = max }
		kbds[path] = d
		kbd_call(path, "GetBrightness", nil, nil, function(r)
			d.level = d.level or (r and tonumber(r[1]))
		end)
		-- Fn keys the firmware handles change it too.
		system:watch({
			sender = UPOWER,
			path = path,
			iface = KBD,
			member = "BrightnessChanged",
			on_signal = function(args)
				d.level = tonumber(args[1]) or d.level
			end,
		})
	end)
end

local function kbd_start()
	system:call({
		dest = UPOWER,
		path = "/org/freedesktop/UPower",
		iface = UPOWER,
		method = "EnumerateKbdBacklights",
		on_reply = function(ret)
			if ret and type(ret[1]) == "table" then
				for _, path in ipairs(ret[1]) do
					kbd_device(path)
				end
			else -- UPower before 1.90.5: one, at a fixed path
				kbd_device("/org/freedesktop/UPower/KbdBacklight")
			end
		end,
	})
end

local function kbd_set(d, v)
	v = clamp(math.floor(v + 0.5), 0, d.max)
	if v > 0 then
		d.last = v
	end
	d.level = v
	kbd_call(d.path, "SetBrightness", "i", { v })
end

local function keyboard(action, n)
	local any = false
	for _, d in pairs(kbds) do
		if d.level then
			any = true
			if action == "toggle" then
				if d.level > 0 then
					d.last = d.level
					kbd_set(d, 0)
				else
					kbd_set(d, d.last or d.max)
				end
			elseif action == "set" then
				if n then
					kbd_set(d, clamp(n, 0, 100) / 100 * d.max)
				end
			else
				local by = (n and n > 0) and n or opts.keyboard_step
				kbd_set(d, d.level + (action == "up" and by or -by))
			end
		end
	end
	if action == "set" and not n then
		print("levels.keyboard.set: expected a level in %")
	elseif not any then
		print("levels: no keyboard backlight (UPower)")
	end
end

-- -- messages and setup ------------------------------------------------------------

function P.on_message(msg, reply)
	local what, action = msg.topic:match("^levels%.(%w+)%.(%w+)$")
	local p = trim(msg.payload)
	local n = tonumber(p)
	local replied = false
	local function done(out)
		if reply and not replied then
			replied = true
			reply(out)
		end
	end
	if what == "brightness" then
		brightness(action, n, done)
	elseif what == "volume" or what == "mic" then
		volume(what, action, p)
	elseif what == "keyboard" then
		keyboard(action, n)
	end
	done()
end

function P.setup(o)
	for k, v in pairs(opts) do
		if type(o[k]) == type(v) then
			opts[k] = o[k]
		end
	end
	opts.brightness_step = clamp(opts.brightness_step, 1, 50)
	opts.brightness_min = clamp(opts.brightness_min, 0, 100)
	opts.volume_step = clamp(math.floor(opts.volume_step + 0.5), 1, 50)
	opts.max_volume = clamp(opts.max_volume, 0.1, 1.5)
	opts.keyboard_step = clamp(math.floor(opts.keyboard_step + 0.5), 1, 10)

	if o.backlight ~= false then
		local device = type(o.backlight) == "string" and o.backlight or nil
		light = backlight.open({ device = device, min = opts.brightness_min })
	end
	if o.keyboard ~= false then
		system = shell.dbus.system()
		kbd_start()
	end
end

return P
