-- OSD: listens for system changes and shows each one in the dock's
-- on-screen display (a banner of kind 'osd'): volume, microphone,
-- brightness, keyboard backlight, lock keys, keyboard layout, media,
-- privacy (microphone, camera, screen sharing), Wi-Fi, Bluetooth and the
-- power profile. It only listens; it sets nothing. A port of noctalia's
-- OSD. A background plugin: it needs only a [plugin.osd] table.
--
--   [plugin.osd]
--   timeout = 1500             # ms an OSD stays after the last change
--   backlight = "intel_backlight"  # Under /sys/class/backlight; default: the first
--   layout = "auto"            # "auto", "niri", "umbriel", "sway", "hyprland",
--                              # false, or a command printing a layout name a line
--   poll = 200                 # ms between looks at the lock keys' LEDs
--
--   [plugin.osd.kinds]         # Each kind on (true, the default) or off
--   volume_output = true
--   volume_input = true
--   brightness = true
--   keyboard_backlight = true
--   lock_keys = true
--   keyboard_layout = true
--   media = true
--   media_volume = true
--   privacy = true
--   wifi = true
--   bluetooth = true
--   power_profile = true
--   custom = true
--
-- Volume, microphone and privacy come from `pw-dump --monitor` through
-- `jq`. Show your own with `osd.show`:
--
--   echo '{"icon": "night-light-symbolic", "text": "Night Light On"}' | wl-dock emit --topic osd.show
--   echo '{"icon": "audio-volume-high-symbolic", "text": "Spotify", "value": 40}' | wl-dock emit --topic osd.show

local ui = shell.ui
local P = { topics = { "osd.show" } }

local KINDS = {
	"volume_output",
	"volume_input",
	"brightness",
	"keyboard_backlight",
	"lock_keys",
	"keyboard_layout",
	"media",
	"media_volume",
	"privacy",
	"wifi",
	"bluetooth",
	"power_profile",
	"custom",
}

local timeout -- nil: the dock's OSD default
local poll = 200
local on = {} -- kind -> enabled
local cur -- what shows: { kind, icon, image, text, value (0–1), inactive }
local system -- the system bus, once asked for

local function clamp(v, lo, hi)
	return math.max(lo, math.min(hi, v))
end

local function percent(v)
	return math.floor(v * 100 + 0.5)
end

local function show(kind, content)
	if not on[kind] then
		return
	end
	content.kind = kind
	cur = content
	shell.banner.show({ key = "osd", kind = "osd", timeout = timeout })
	shell.redraw()
end

-- Run `argv` for as long as the plugin runs, giving `on_line` each line:
-- if it exits it starts again after 1 s, doubling up to 60 s (back to 1 s
-- once it has run a minute). `on_start` is called before each start.
local function stream(name, argv, on_line, on_start)
	local delay = 1
	local function start()
		if on_start then
			on_start()
		end
		local started = shell.now()
		local ok, err = pcall(shell.spawn, argv, {
			on_line = on_line,
			on_exit = function(code)
				if shell.now() - started > 60 then
					delay = 1
				end
				print(("osd: %s exited (%s); again in %d s"):format(name, tostring(code), delay))
				shell.timer(delay * 1000, start)
				delay = math.min(delay * 2, 60)
			end,
		})
		if not ok then
			print("osd: " .. name .. ": " .. tostring(err))
		end
	end
	start()
end

local function decode(line)
	local ok, v = pcall(shell.json.decode, line)
	if ok and type(v) == "table" then
		return v
	end
end

-- -- audio and privacy: PipeWire -------------------------------------------------

-- pw-dump prints the graph and then each change as JSON arrays of
-- objects, thousands of lines a change; jq keeps one line for each object
-- this plugin cares about.
local JQ = [[
.[] | if .type == null then {gone: .id}
elif .type == "PipeWire:Interface:Node" then
  (.info.props // {}) as $p | ($p["media.class"] // "") as $c
  | select($c == "Audio/Sink" or $c == "Audio/Source" or $c == "Stream/Input/Audio" or ($c | test("Video")))
  | ([.info.params.Props[]? | select(.channelVolumes != null)] | first) as $v
  | {node: .id, class: $c, name: $p["node.name"], desc: ($p["node.description"] // $p["node.nick"]),
     media: $p["media.name"], title: $p["media.title"], link_group: $p["node.link-group"],
     passive: $p["node.passive"], capture_sink: $p["stream.capture.sink"],
     volume: ($v.channelVolumes // [] | max), mute: $v.mute}
  | with_entries(select(.value != null))
elif .type == "PipeWire:Interface:Link" then
  {link: .id, from: .info["output-node-id"], to: .info["input-node-id"]}
elif .type == "PipeWire:Interface:Metadata" and .props["metadata.name"] == "default" then
  {defaults: ([.metadata[]? | select(.key == "default.audio.sink" or .key == "default.audio.source")
    | {key: .key, value: .value.name?}] | from_entries)}
else empty end
]]

-- Devices and defaults arrive over several updates after connecting (and
-- reconnecting); they set the baseline.
local SETTLE = 2
-- The microphone's OSD waits this long after the output's, as both change
-- together when a headset comes or goes.
local INPUT_AFTER_OUTPUT = 0.5
-- A capture must start or stop for this long before it shows: browsers
-- open and close every camera when they look for one.
local PRIVACY_HOLD = 0.5
local EPSILON = 0.003

local nodes, links, defaults = {}, {}, {}
local quiet_until = 0
local input_after = 0
local last_out, last_in -- { id, volume, mute }, or { id = 0 } when there is none
local pending -- an evaluation is due

-- Privacy, from PipeWire and from the camera's privacy LED.
local captures = { mic = false, camera = false, screen = false }
local camera_led = false
local shown_privacy -- what was last shown (or the baseline)
local privacy_timer

local SCREEN_PREFIXES = {
	"xdpw-stream",
	"xdph-streaming",
	"gsr-default",
	"game capture",
	"screen",
	"desktop",
	"display",
	"cast",
	"webrtc",
}
local SCREEN_FRAGMENTS = {
	"screen-cast",
	"screen-capture",
	"desktop-capture",
	"monitor-capture",
	"window-capture",
	"game-capture",
}

local function screen_name(name, weak)
	if type(name) ~= "string" or name == "" then
		return false
	end
	local s = name:lower()
	for _, p in ipairs(SCREEN_PREFIXES) do
		if s:sub(1, #p) == p then
			return true
		end
	end
	if weak and s:sub(1, 4) == "v4l2" then
		return true
	end
	for _, f in ipairs(SCREEN_FRAGMENTS) do
		if s:find(f, 1, true) then
			return true
		end
	end
	return false
end

local function is_screen(n)
	if not n.class:find("Video", 1, true) or n.class:find("Audio", 1, true) then
		return false
	end
	if screen_name(n.media, true) or screen_name(n.title, false) then
		return true
	end
	return screen_name(n.name, n.class ~= "Video/Source")
end

local function truthy(v)
	return v == true or v == "true"
end

local function by_name(name, class)
	if not name then
		return nil
	end
	for _, n in pairs(nodes) do
		if n.name == name and n.class == class then
			return n
		end
	end
end

local function volume_icon(v, muted, input)
	if input then
		if muted or v <= 0 then
			return "microphone-sensitivity-muted-symbolic"
		end
		return v < 0.34 and "microphone-sensitivity-low-symbolic"
			or v < 0.67 and "microphone-sensitivity-medium-symbolic"
			or "microphone-sensitivity-high-symbolic"
	end
	if muted or v <= 0 then
		return "audio-volume-muted-symbolic"
	end
	return v > 1.005 and "audio-volume-overamplified-symbolic"
		or v < 0.34 and "audio-volume-low-symbolic"
		or v < 0.67 and "audio-volume-medium-symbolic"
		or "audio-volume-high-symbolic"
end

-- A device as { id, volume (linear, nil if not known yet), mute, label }.
local function device(n)
	if not n then
		return { id = 0 }
	end
	return {
		id = n.node,
		volume = n.volume and n.volume ^ (1 / 3),
		mute = n.mute == true,
		label = n.desc or n.name or "",
	}
end

local function level(kind, d, input)
	local v = d.volume or 0
	show(kind, {
		icon = volume_icon(v, d.mute, input),
		text = percent(v) .. "%",
		value = clamp(v, 0, 1),
		inactive = d.mute,
	})
end

local function named(kind, d, input)
	show(kind, { icon = volume_icon(1, d.mute, input), text = d.label, inactive = d.mute })
end

local function changed(a, b)
	return a.volume and b.volume and math.abs(a.volume - b.volume) > EPSILON or a.mute ~= b.mute
end

local function check_volume()
	local now = shell.now()
	local out = device(by_name(defaults["default.audio.sink"], "Audio/Sink"))
	local inp = device(by_name(defaults["default.audio.source"], "Audio/Source"))
	if now >= quiet_until and last_out and last_in then
		if out.id ~= 0 and out.id ~= last_out.id then
			input_after = now + INPUT_AFTER_OUTPUT
			named("volume_output", out, false)
		elseif out.id ~= 0 and changed(out, last_out) then
			input_after = now + INPUT_AFTER_OUTPUT
			level("volume_output", out, false)
		elseif now >= input_after and inp.id ~= 0 and inp.id ~= last_in.id then
			named("volume_input", inp, true)
		elseif now >= input_after and inp.id ~= 0 and changed(inp, last_in) then
			level("volume_input", inp, true)
		end
	end
	-- A device whose volume isn't known yet keeps the last one known.
	if last_out and out.id == last_out.id and not out.volume then
		out.volume = last_out.volume
	end
	if last_in and inp.id == last_in.id and not inp.volume then
		inp.volume = last_in.volume
	end
	last_out, last_in = out, inp
end

local PRIVACY = {
	{
		"mic",
		"microphone-sensitivity-high-symbolic",
		"microphone-disabled-symbolic",
		"Microphone Active",
		"Microphone Stopped",
	},
	{ "camera", "camera-web-symbolic", "camera-disabled-symbolic", "Camera Active", "Camera Stopped" },
	{ "screen", "screen-shared-symbolic", "screen-shared-symbolic", "Screen Sharing Active", "Screen Sharing Stopped" },
}

local function privacy_now()
	return { mic = captures.mic, camera = captures.camera or camera_led, screen = captures.screen }
end

-- Show what changed and held for PRIVACY_HOLD.
local function settle_privacy()
	privacy_timer = nil
	local now = privacy_now()
	if not shown_privacy then
		shown_privacy = now
		return
	end
	for _, p in ipairs(PRIVACY) do
		local key = p[1]
		if now[key] ~= shown_privacy[key] then
			show("privacy", {
				icon = now[key] and p[2] or p[3],
				text = now[key] and p[4] or p[5],
				inactive = not now[key],
			})
		end
	end
	shown_privacy = now
end

local function privacy_changed()
	if not shown_privacy then
		return
	end
	if privacy_timer then
		privacy_timer:cancel()
	end
	privacy_timer = shell.timer(PRIVACY_HOLD * 1000, settle_privacy)
end

local function check_privacy()
	local c = { mic = false, camera = false, screen = false }
	for _, l in pairs(links) do
		local a, b = nodes[l.from], nodes[l.to]
		if a and b then
			if
				a.class == "Audio/Source"
				and b.class == "Stream/Input/Audio"
				and not b.link_group
				and not truthy(b.passive)
				and not truthy(b.capture_sink)
			then
				c.mic = true
			elseif b.class == "Stream/Input/Video" then
				if is_screen(a) then
					c.screen = true
				elseif a.class == "Video/Source" then
					c.camera = true
				end
			end
		end
	end
	local before = captures
	captures = c
	if shell.now() < quiet_until then
		shown_privacy = privacy_now()
	elseif c.mic ~= before.mic or c.camera ~= before.camera or c.screen ~= before.screen then
		privacy_changed()
	end
end

local function evaluate()
	pending = false
	check_volume()
	check_privacy()
end

local function audio_line(line)
	local o = decode(line)
	if not o then
		return
	end
	if o.gone then
		nodes[o.gone], links[o.gone] = nil, nil
	elseif o.node then
		nodes[o.node] = o
	elseif o.link then
		links[o.link] = o
	elseif o.defaults then
		for k, v in pairs(o.defaults) do
			defaults[k] = v
		end
	end
	if not pending then
		pending = true
		shell.timer(30, evaluate)
	end
end

local function audio_start()
	nodes, links, defaults = {}, {}, {}
	last_out, last_in = nil, nil
	quiet_until = shell.now() + SETTLE
	-- Read the baseline once the graph has settled.
	shell.timer(SETTLE * 1000 + 50, function()
		check_volume()
		check_privacy()
	end)
end

-- -- brightness: /sys/class/backlight ---------------------------------------------

local SYS = "/sys/class/backlight/"
local bright_last

local function backlight(name)
	local dir = SYS .. name .. "/"
	local function number(file)
		local text = shell.read(dir .. file)
		return text and tonumber(text:match("%d+"))
	end
	local max = number("max_brightness")
	if not max or max <= 0 then
		print("osd: cannot read " .. dir)
		return
	end
	bright_last = number("brightness")
	-- logind's SetBrightness and brightnessctl write the file, which
	-- inotify sees; a change the firmware makes itself isn't seen.
	local w, err = shell.watch(dir .. "brightness", function()
		local raw = number("brightness")
		if raw and raw ~= bright_last then
			bright_last = raw
			local v = clamp(raw / max, 0, 1)
			show("brightness", { icon = "display-brightness-symbolic", text = percent(v) .. "%", value = v })
		end
	end)
	if not w then
		print("osd: cannot watch " .. dir .. ": " .. tostring(err))
	end
end

-- -- keyboard backlight: UPower ----------------------------------------------------

local UPOWER = "org.freedesktop.UPower"
local KBD = "org.freedesktop.UPower.KbdBacklight"

local function kbd_device(path)
	system:call({
		dest = UPOWER,
		path = path,
		iface = KBD,
		method = "GetMaxBrightness",
		on_reply = function(ret)
			local max = ret and ret[1]
			if not max or max <= 0 then
				return
			end
			system:watch({
				sender = UPOWER,
				path = path,
				iface = KBD,
				member = "BrightnessChanged",
				on_signal = function(args)
					local v = clamp((args[1] or 0) / max, 0, 1)
					show("keyboard_backlight", {
						icon = "keyboard-brightness-symbolic",
						text = percent(v) .. "%",
						value = v,
						inactive = v <= 0,
					})
				end,
			})
		end,
	})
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

-- -- lock keys and the camera LED: /sys/class/leds ---------------------------------

local LEDS = "/sys/class/leds/"
local LOCKS = {
	{ "capslock", "Caps Lock" },
	{ "numlock", "Num Lock" },
	{ "scrolllock", "Scroll Lock" },
}
local leds -- kind -> list of LED names, once listed
local lock_state -- kind -> on, once read

local function led_on(names)
	for _, name in ipairs(names) do
		local text = shell.read(LEDS .. name .. "/brightness")
		local n = text and tonumber(text:match("%d+"))
		if n and n > 0 then
			return true
		end
	end
	return false
end

local function find_leds()
	local found = {}
	shell.spawn({ "ls", LEDS }, {
		on_line = function(name)
			local kind = name:match("::(%w+)$") or name:match("::(%w+_led)$")
			if kind then
				found[kind] = found[kind] or {}
				table.insert(found[kind], name)
			end
		end,
		on_exit = function()
			leds = found
		end,
	})
end

local function read_leds()
	if not leds then
		return
	end
	if on.lock_keys then
		local now = {}
		for _, l in ipairs(LOCKS) do
			now[l[1]] = leds[l[1]] and led_on(leds[l[1]]) or false
		end
		if lock_state then
			-- One at a time: the first that changed.
			for _, l in ipairs(LOCKS) do
				local kind, name = l[1], l[2]
				if now[kind] ~= lock_state[kind] then
					show("lock_keys", {
						icon = "input-keyboard-symbolic",
						text = name .. (now[kind] and " On" or " Off"),
						inactive = not now[kind],
						center = true,
					})
					break
				end
			end
		end
		lock_state = now
	end
	if on.privacy and leds.privacy_led then
		local lit = led_on(leds.privacy_led)
		if lit ~= camera_led then
			camera_led = lit
			privacy_changed()
		end
	end
end

-- -- keyboard layout: the compositor ------------------------------------------------

local layout_name

local function layout_is(name)
	if type(name) ~= "string" or name == "" then
		return
	end
	if layout_name and name ~= layout_name then
		show("keyboard_layout", { icon = "input-keyboard-symbolic", text = name })
	end
	layout_name = name
end

local niri_names = {}

-- What each compositor runs, and what to make of its lines.
local LAYOUTS = {
	niri = {
		argv = { "niri", "msg", "--json", "event-stream" },
		line = function(line)
			if not line:find("KeyboardLayout", 1, true) then
				return
			end
			local e = decode(line)
			if not e then
				return
			elseif e.KeyboardLayoutsChanged then
				local k = e.KeyboardLayoutsChanged.keyboard_layouts or {}
				niri_names = k.names or {}
				layout_is(niri_names[(k.current_idx or 0) + 1])
			elseif e.KeyboardLayoutSwitched then
				layout_is(niri_names[(e.KeyboardLayoutSwitched.idx or 0) + 1])
			end
		end,
	},
	umbriel = {
		argv = { "umbriel", "subscribe", "keyboard_layout" },
		line = function(line)
			local e = decode(line)
			if e and e.event == "keyboard_layout" and type(e.data) == "table" then
				layout_is((e.data.names or {})[(e.data.current_index or 0) + 1])
			end
		end,
	},
	sway = {
		argv = { "swaymsg", "--raw", "--monitor", "--type", "subscribe", '["input"]' },
		line = function(line)
			local e = decode(line)
			if e and e.change == "xkb_layout" and type(e.input) == "table" then
				layout_is(e.input.xkb_active_layout_name)
			end
		end,
	},
	hyprland = {
		argv = 'exec socat -U - "UNIX-CONNECT:$XDG_RUNTIME_DIR/hypr/$HYPRLAND_INSTANCE_SIGNATURE/.socket2.sock"',
		line = function(line)
			local name = line:match("^activelayout>>[^,]*,(.+)$")
			layout_is(name)
		end,
	},
}

local function layout_auto()
	if os.getenv("NIRI_SOCKET") then
		return "niri"
	elseif os.getenv("HYPRLAND_INSTANCE_SIGNATURE") then
		return "hyprland"
	elseif os.getenv("SWAYSOCK") then
		return "sway"
	elseif (os.getenv("XDG_CURRENT_DESKTOP") or ""):lower():find("umbriel", 1, true) then
		return "umbriel"
	end
end

local function layout_start(opt)
	if opt == false then
		return
	end
	local name = (opt == nil or opt == "auto") and layout_auto() or opt
	local l = type(name) == "string" and LAYOUTS[name]
	if l then
		stream(name, l.argv, l.line)
	elseif type(opt) == "table" or type(opt) == "string" and opt ~= "auto" then
		-- A command printing the layout's name on each change.
		stream("layout", opt, layout_is)
	end
end

-- -- media: MPRIS -------------------------------------------------------------------

-- Seeking or buffering makes players publish metadata several times; a
-- track shows once it has held still this long.
local TRACK_SETTLE = 0.4
local players = {} -- bus name -> { sig, volume }
local chosen -- the bus name of the player followed last
local track_timer, track_pending

local function media_start()
	local ok, mpris = pcall(require, "shell.mpris")
	if not ok then
		print("osd: " .. tostring(mpris))
		return
	end
	mpris.watch({}, function(p)
		if not p then
			return
		end
		local s = players[p.name]
		local switched = p.name ~= chosen
		chosen = p.name
		if not s then
			s = { volume = p.volume }
			players[p.name] = s
		elseif p.volume and s.volume and math.abs(p.volume - s.volume) > EPSILON then
			local who = p.identity or p.id or ""
			local text = percent(p.volume) .. "%"
			show("media_volume", {
				icon = volume_icon(p.volume, false, false),
				text = who ~= "" and who .. " – " .. text or text,
			})
		end
		s.volume = p.volume or s.volume
		if not p.title or p.title == "" then
			return -- loading or seeking, not a track
		end
		local sig = p.title .. "\0" .. (p.artist or "") .. "\0" .. (p.album or "")
		if not s.sig or switched then
			-- The first track seen, and a player followed anew, set the baseline.
			s.sig = sig
		elseif s.sig == sig then
			if track_timer and track_pending.name == p.name then
				track_timer:cancel()
				track_timer = nil
			end
		elseif p.playing and not (track_timer and track_pending.sig == sig) then
			if track_timer then
				track_timer:cancel()
			end
			local artist = p.artist or ""
			track_pending = {
				name = p.name,
				sig = sig,
				text = artist ~= "" and p.title .. " – " .. artist or p.title,
				art = p.art,
			}
			track_timer = shell.timer(TRACK_SETTLE * 1000, function()
				track_timer = nil
				local t = track_pending
				if players[t.name] then
					players[t.name].sig = t.sig
					show("media", { icon = "media-playback-start-symbolic", image = t.art, text = t.text })
				end
			end)
		end
	end)
end

-- -- Wi-Fi, Bluetooth and power profiles: D-Bus ------------------------------------

-- Show `kind` when the boolean or string property changes from what it
-- was (not when it is first seen).
local function watch_prop(bus, dest, path, iface, prop, on_change)
	local last
	local function seen(v)
		if v == nil then
			return
		end
		if last ~= nil and v ~= last then
			on_change(v)
		end
		last = v
	end
	bus:get(dest, path, iface, prop, function(v)
		if last == nil then
			last = v
		end
	end)
	bus:watch_props(dest, path, iface, function(props)
		seen(props[prop])
	end)
end

local function wifi_start()
	watch_prop(
		system,
		"org.freedesktop.NetworkManager",
		"/org/freedesktop/NetworkManager",
		"org.freedesktop.NetworkManager",
		"WirelessEnabled",
		function(enabled)
			show("wifi", {
				icon = enabled and "network-wireless-symbolic" or "network-wireless-disabled-symbolic",
				text = enabled and "Wi-Fi On" or "Wi-Fi Off",
				inactive = not enabled,
			})
		end
	)
end

local BLUEZ = "org.bluez"
local ADAPTER = "org.bluez.Adapter1"
local adapters = {} -- object paths watched

local function bt_adapter(path)
	if adapters[path] then
		return
	end
	adapters[path] = true
	watch_prop(system, BLUEZ, path, ADAPTER, "Powered", function(powered)
		show("bluetooth", {
			icon = powered and "bluetooth-active-symbolic" or "bluetooth-disabled-symbolic",
			text = powered and "Bluetooth On" or "Bluetooth Off",
			inactive = not powered,
		})
	end)
end

local function bt_start()
	local function enumerate()
		system:call({
			dest = BLUEZ,
			path = "/",
			iface = "org.freedesktop.DBus.ObjectManager",
			method = "GetManagedObjects",
			on_reply = function(ret)
				for path, ifaces in pairs(ret and ret[1] or {}) do
					if type(ifaces) == "table" and ifaces[ADAPTER] then
						bt_adapter(path)
					end
				end
			end,
		})
	end
	-- bluetoothd may start after the dock, and adapters come and go.
	system:watch_names(BLUEZ, function(name, owner)
		if name == BLUEZ and owner then
			enumerate()
		end
	end)
	system:watch({
		sender = BLUEZ,
		path = "/",
		iface = "org.freedesktop.DBus.ObjectManager",
		member = "InterfacesAdded",
		on_signal = function(args)
			if type(args[2]) == "table" and args[2][ADAPTER] then
				bt_adapter(args[1])
			end
		end,
	})
end

local PROFILES = {
	["performance"] = { "power-profile-performance-symbolic", "Performance" },
	["balanced"] = { "power-profile-balanced-symbolic", "Balanced" },
	["power-saver"] = { "power-profile-power-saver-symbolic", "Power Saver" },
}
local profile_last

local function profile_start()
	local function changed(v)
		if v == profile_last then
			return
		end
		profile_last = v
		local p = PROFILES[v] or { "power-profile-balanced-symbolic", v }
		show("power_profile", { icon = p[1], text = p[2] })
	end
	-- power-profiles-daemon has both names (the old one for older clients);
	-- the same change from both shows once.
	for _, s in ipairs({
		{ "org.freedesktop.UPower.PowerProfiles", "/org/freedesktop/UPower/PowerProfiles" },
		{ "net.hadess.PowerProfiles", "/net/hadess/PowerProfiles" },
	}) do
		system:get(s[1], s[2], s[1], "ActiveProfile", function(v)
			if v and profile_last == nil then
				profile_last = v
			end
		end)
		system:watch_props(s[1], s[2], s[1], function(props)
			if props.ActiveProfile and profile_last ~= nil then
				changed(props.ActiveProfile)
			elseif props.ActiveProfile then
				profile_last = props.ActiveProfile
			end
		end)
	end
end

-- -- custom: messages -----------------------------------------------------------------

function P.on_message(msg)
	local p = msg.payload
	if type(p) == "string" then
		p = { text = p:gsub("%s+$", "") }
	end
	if type(p) ~= "table" then
		print("osd.show: expected text or { icon, text, value }")
		return
	end
	local value = tonumber(p.value)
	show("custom", {
		icon = type(p.icon) == "string" and p.icon or "dialog-information-symbolic",
		image = type(p.image) == "string" and p.image or nil,
		text = p.text ~= nil and tostring(p.text) or (value and percent(value / 100) .. "%" or ""),
		value = value and clamp(value / 100, 0, 1) or nil,
		inactive = p.inactive == true,
	})
end

-- -- setup ----------------------------------------------------------------------------

function P.setup(opts)
	for _, k in ipairs(KINDS) do
		on[k] = true
	end
	if type(opts.kinds) == "table" then
		for k, v in pairs(opts.kinds) do
			if on[k] == nil then
				print("osd: no such kind " .. tostring(k))
			elseif type(v) == "boolean" then
				on[k] = v
			end
		end
	end
	if type(opts.timeout) == "number" then
		timeout = math.max(0, opts.timeout)
	end
	if type(opts.poll) == "number" then
		poll = clamp(opts.poll, 50, 5000)
	end

	if on.volume_output or on.volume_input or on.privacy then
		stream(
			"pw-dump",
			{ "sh", "-c", 'pw-dump --monitor --no-colors | jq --unbuffered -c "$0"', JQ },
			audio_line,
			audio_start
		)
	end
	if on.brightness then
		if type(opts.backlight) == "string" and opts.backlight ~= "" then
			backlight(opts.backlight)
		else
			local first
			shell.spawn({ "ls", SYS }, {
				on_line = function(line)
					first = first or (line ~= "" and line or nil)
				end,
				on_exit = function()
					if first then
						backlight(first)
					end
				end,
			})
		end
	end
	if on.lock_keys or on.privacy then
		find_leds()
		shell.every(poll, read_leds)
		shell.every(30000, find_leds) -- keyboards plugged in later
	end
	if on.privacy then
		-- The baseline, for the camera's LED if PipeWire doesn't give one.
		shell.timer(SETTLE * 1000 + 100, function()
			shown_privacy = shown_privacy or privacy_now()
		end)
	end
	if on.keyboard_layout then
		layout_start(opts.layout)
	end
	if on.media or on.media_volume then
		media_start()
	end
	if on.keyboard_backlight or on.wifi or on.bluetooth or on.power_profile then
		system = shell.dbus.system()
	end
	if on.keyboard_backlight then
		kbd_start()
	end
	if on.wifi then
		wifi_start()
	end
	if on.bluetooth then
		bt_start()
	end
	if on.power_profile then
		profile_start()
	end
end

-- -- drawing --------------------------------------------------------------------------

function P.banner(_, ctx)
	if not cur then
		return nil
	end
	local dim = cur.inactive and 0.45 or nil
	local icon = cur.image and ui.image({ src = cur.image, width = 28, height = 28, radius = 4, fit = "cover" })
		or ui.icon({ name = cur.icon, size = 20, opacity = dim })
	if cur.value then
		if ctx and ctx.vertical then
			return ui.col({
				align = "center",
				gap = 10,
				ui.text({ cur.text, width = 48, align = "center", max_lines = 1 }),
				ui.progress({
					key = "level:" .. cur.kind,
					orientation = "vertical",
					value = cur.value,
					transition = 120,
					grow = true,
					width = 12,
					opacity = dim,
				}),
				icon,
			})
		end
		return ui.row({
			gap = 12,
			align = "center",
			width = "100%",
			icon,
			ui.progress({ key = "level:" .. cur.kind, value = cur.value, transition = 120, grow = true, opacity = dim }),
			ui.text({ cur.text, width = 44, align = "end" }),
		})
	end
	if cur.center then
		-- The icon and the text together, in the middle of the card.
		return ui.row({
			gap = 10,
			align = "center",
			justify = "center",
			width = "100%",
			icon,
			ui.text({ cur.text, max_lines = 1 }),
		})
	end
	return ui.row({
		gap = 12,
		align = "center",
		width = "100%",
		icon,
		ui.text({ cur.text, max_lines = 1, grow = true }),
	})
end

return P
