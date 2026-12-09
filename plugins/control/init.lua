-- Control: a control center on a dock tile. The tile is a small copy of
-- the panel: the network, Bluetooth and the battery drawn to their
-- levels, over the volume and brightness sliders. Hovering it shows
-- quick toggles (Wi-Fi, Bluetooth, do not disturb, dark style, night
-- light, keep awake, the power mode, the microphone, airplane mode, and
-- your own) with the volume and brightness sliders. A click opens a
-- panel out of the dock with the Wi-Fi networks, Bluetooth devices,
-- sound devices and apps, and the power and session controls.
--
--   [plugin.control]              # The state and the options; required
--   quick = ["wifi", "bluetooth", "dnd", "dark_mode", "caffeine", "power_profile"]
--
--   [[plugin.control.toggles]]    # Your own toggles, or presets' commands
--   id = "night_light"
--   daemon = ["wlsunset", "-l", "59.3", "-L", "18.1"]
--
--   [widget.control]              # The tile (`wl-dock pin @control`)
--   name = "Control Center"
--
-- See README.md for every option. Messages, for key bindings:
--
--   wl-dock emit --topic control.toggle           # Open or close the panel
--   echo wifi | wl-dock emit --topic control.open # Open it at a section
--   echo dnd | wl-dock emit --topic control.quick # Flip a quick toggle
--
-- Sources: NetworkManager and BlueZ (the system bus), PipeWire
-- (`pw-dump --monitor` through `jq`; `wpctl` sets), the backlight
-- (/sys/class/backlight, set through logind), power-profiles-daemon,
-- UPower, logind, the settings portal (dark style), and the included
-- notifications plugin (do not disturb).

local ui, theme = shell.ui, shell.theme

local P = {
	topics = { "control.toggle", "control.open", "control.close", "control.quick", "notifications.dnd.changed" },
}

local AREA = "control"
local PROPS = "org.freedesktop.DBus.Properties"
-- Constants, in one table: a chunk has at most 200 locals.
local K = {}

local SECTIONS = {
	network = { name = "Network", icon = "network-wireless-symbolic" },
	bluetooth = { name = "Bluetooth", icon = "bluetooth-active-symbolic" },
	audio = { name = "Sound", icon = "audio-volume-high-symbolic" },
	power = { name = "Power", icon = "system-shutdown-symbolic" },
}
local SECTION_ORDER = { "network", "bluetooth", "audio", "power" }
local QUICK_DEFAULT = {
	"wifi",
	"bluetooth",
	"dnd",
	"dark_mode",
	"night_light",
	"caffeine",
	"power_profile",
	"mic",
	"airplane",
}

local opts = {
	quick = nil, -- ids in order; nil: QUICK_DEFAULT, then the custom toggles
	sections = SECTION_ORDER,
	max_volume = 1,
	confirm = true,
	network_settings = { "nm-connection-editor" },
	bluetooth_settings = nil,
	audio_settings = nil,
	commands = {}, -- session action id -> argv, in place of logind
}

local system, session -- the buses

-- The panel.
local area_open = false
local section = "network"
local closed_at = 0 -- when it last closed by itself (a click outside)

-- -- helpers ------------------------------------------------------------------

local function clamp(v, lo, hi)
	return math.max(lo, math.min(hi, v))
end

local function percent(v)
	return math.floor(v * 100 + 0.5)
end

local function merge(t, p)
	for k, v in pairs(p) do
		t[k] = v
	end
end

local function decode(line)
	local ok, v = pcall(shell.json.decode, line)
	if ok and type(v) == "table" then
		return v
	end
end

-- A D-Bus error, short enough to show.
local function short(err)
	local s = tostring(err or "failed")
	s = s:gsub("^[%w%._]+%.Error[%w%._]*:%s*", ""):gsub("^[%w%._]+%.Failed:%s*", "")
	if #s > 140 then
		s = s:sub(1, 137) .. "…"
	end
	return s
end

-- An argv option: a list of strings, or a string for `sh -c`; else nil.
local function argv_opt(v)
	if type(v) == "string" and v ~= "" then
		return v
	end
	if type(v) ~= "table" or #v == 0 then
		return nil
	end
	for _, a in ipairs(v) do
		if type(a) ~= "string" and type(a) ~= "number" then
			return nil
		end
	end
	return v
end

-- shell.spawn that says why it failed instead of raising; `on_exit` then
-- hears nil, after the current call.
local function spawn(argv, on_exit, on_line)
	local ok, h = pcall(shell.spawn, argv, { on_line = on_line, on_exit = on_exit })
	if ok then
		return h
	end
	print(tostring(h))
	if on_exit then
		shell.timer(0, function()
			on_exit(nil)
		end)
	end
end

local function run(argv)
	local ok, err = shell.run(argv)
	if not ok then
		print(tostring(err))
	end
	return ok, err
end

-- Redraw once things settle a little: some sources change in bursts.
local redraw_due = false
local function soon()
	if not redraw_due then
		redraw_due = true
		shell.timer(50, function()
			redraw_due = false
			shell.redraw()
		end)
	end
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
		local h = spawn(argv, function(code)
			if shell.now() - started > 60 then
				delay = 1
			end
			print(("%s exited (%s); again in %d s"):format(name, tostring(code), delay))
			shell.timer(delay * 1000, start)
			delay = math.min(delay * 2, 60)
		end, on_line)
		return h
	end
	start()
end

-- The panel's functions, defined further down.
local open_area, close_area

-- -- network: NetworkManager --------------------------------------------------

K.NM = "org.freedesktop.NetworkManager"
K.NM_PATH = "/org/freedesktop/NetworkManager"
K.NM_DEVICE = K.NM .. ".Device"
K.NM_WIRELESS = K.NM .. ".Device.Wireless"
K.NM_AP = K.NM .. ".AccessPoint"
K.NM_ACTIVE = K.NM .. ".Connection.Active"
K.NM_SETTINGS = K.NM .. ".Settings"
K.NM_SETTINGS_PATH = K.NM_PATH .. "/Settings"
K.NM_CONNECTION = K.NM .. ".Settings.Connection"

K.DEV_ETHERNET, K.DEV_WIFI = 1, 2
K.ST_UNAVAILABLE, K.ST_DISCONNECTED, K.ST_PREPARE, K.ST_ACTIVATED, K.ST_FAILED = 20, 30, 40, 100, 120
K.REASON_NO_SECRETS, K.REASON_SUPPLICANT_DISCONNECT = 7, 8
K.REASONS = {
	[9] = "the network's settings didn't work",
	[10] = "authentication failed",
	[11] = "the network didn't answer",
	[53] = "the network wasn't found",
}
K.AP_PRIVACY = 0x1
K.KEY_PSK, K.KEY_8021X, K.KEY_SAE = 0x100, 0x200, 0x400
K.ACTIVE_ACTIVATED = 2

local net = {
	up = false, -- NetworkManager runs
	wifi = false, -- WirelessEnabled
	hw = true, -- WirelessHardwareEnabled
	devices = {}, -- path -> { path, type, iface, state, active, aps, ap }
	aps = {}, -- path -> { ssid, strength, flags, wpa, rsn }
	conns = {}, -- path -> { path, id, type, uuid, ssid }
	actives = {}, -- path -> { path, id, type, state, conn }
	primary = nil, -- the primary active connection's path
	pending = nil, -- { ssid, device, secure, password, seen }: connecting
	ask = nil, -- the SSID whose password is asked for
	draft = "",
	reveal = false,
	expanded = nil, -- the SSID whose actions show
	error = nil, -- { ssid, text }
	scan_at = 0,
}

local function nm_call(path, iface, method, signature, args, done, timeout)
	system:call({
		dest = K.NM,
		path = path,
		iface = iface,
		method = method,
		signature = signature,
		args = args,
		timeout = timeout,
		on_reply = function(ret, err)
			if done then
				done(ret, err)
			elseif err then
				print(method .. ": " .. tostring(err))
			end
		end,
	})
end

local function ap_apply(a, p)
	a.ssid = p.Ssid or a.ssid
	a.strength = p.Strength or a.strength
	a.flags = p.Flags or a.flags
	a.wpa = p.WpaFlags or a.wpa
	a.rsn = p.RsnFlags or a.rsn
end

local function nm_ap(path)
	if path == "/" or net.aps[path] then
		return
	end
	local a = { ssid = "", strength = 0, flags = 0, wpa = 0, rsn = 0 }
	net.aps[path] = a
	system:get_all(K.NM, path, K.NM_AP, function(p)
		if p and net.aps[path] == a then
			ap_apply(a, p)
			soon()
		end
	end)
end

-- Forget the access points no device lists any more.
local function gc_aps()
	local keep = {}
	for _, d in pairs(net.devices) do
		for _, p in ipairs(d.aps) do
			keep[p] = true
		end
	end
	for p in pairs(net.aps) do
		if not keep[p] then
			net.aps[p] = nil
		end
	end
end

local function dev_apply(d, iface, p)
	if iface == K.NM_DEVICE then
		d.type = p.DeviceType or d.type
		d.iface = p.Interface or d.iface
		d.state = p.State or d.state
		d.active = p.ActiveConnection or d.active
	elseif iface == K.NM_WIRELESS then
		if type(p.AccessPoints) == "table" then
			d.aps = p.AccessPoints
			for _, ap in ipairs(d.aps) do
				nm_ap(ap)
			end
			gc_aps()
		end
		d.ap = p.ActiveAccessPoint or d.ap
	end
end

local function nm_device(path)
	if net.devices[path] then
		return
	end
	local d = { path = path, aps = {} }
	net.devices[path] = d
	system:get_all(K.NM, path, K.NM_DEVICE, function(p)
		if not p or net.devices[path] ~= d then
			return
		end
		dev_apply(d, K.NM_DEVICE, p)
		if d.type == K.DEV_WIFI then
			system:get_all(K.NM, path, K.NM_WIRELESS, function(w)
				if w and net.devices[path] == d then
					dev_apply(d, K.NM_WIRELESS, w)
					soon()
				end
			end)
		end
		soon()
	end)
end

local function nm_connection(path)
	nm_call(path, K.NM_CONNECTION, "GetSettings", nil, nil, function(ret)
		local s = ret and ret[1]
		if type(s) ~= "table" or type(s.connection) ~= "table" then
			return
		end
		local c, w = s.connection, s["802-11-wireless"]
		net.conns[path] = {
			path = path,
			id = c.id or "",
			type = c.type or "",
			uuid = c.uuid or path,
			ssid = type(w) == "table" and w.ssid or nil,
		}
		soon()
	end)
end

local function nm_active(path)
	local a = { path = path }
	net.actives[path] = a
	system:get_all(K.NM, path, K.NM_ACTIVE, function(p)
		if p and net.actives[path] == a then
			a.id, a.type, a.state, a.conn = p.Id, p.Type, p.State, p.Connection
			soon()
		end
	end)
end

local function sync_actives(list)
	local keep = {}
	for _, p in ipairs(list) do
		keep[p] = true
		if not net.actives[p] then
			nm_active(p)
		end
	end
	for p in pairs(net.actives) do
		if not keep[p] then
			net.actives[p] = nil
		end
	end
end

local function root_apply(p)
	if p.WirelessEnabled ~= nil then
		net.wifi = p.WirelessEnabled
	end
	if p.WirelessHardwareEnabled ~= nil then
		net.hw = p.WirelessHardwareEnabled
	end
	if type(p.ActiveConnections) == "table" then
		sync_actives(p.ActiveConnections)
	end
	net.primary = p.PrimaryConnection or net.primary
end

local function nm_clear()
	net.devices, net.aps, net.conns, net.actives = {}, {}, {}, {}
	net.pending, net.primary = nil, nil
end

local function nm_load()
	nm_clear()
	system:get_all(K.NM, K.NM_PATH, K.NM, function(p)
		if p then
			net.up = true
			root_apply(p)
			soon()
		end
	end)
	nm_call(K.NM_PATH, K.NM, "GetDevices", nil, nil, function(ret)
		for _, path in ipairs(ret and ret[1] or {}) do
			nm_device(path)
		end
	end)
	nm_call(K.NM_SETTINGS_PATH, K.NM_SETTINGS, "ListConnections", nil, nil, function(ret)
		for _, path in ipairs(ret and ret[1] or {}) do
			nm_connection(path)
		end
	end)
end

-- A device's state changed: see how a connection we started went.
local function device_state(path, new, reason)
	local d = net.devices[path]
	if d then
		d.state = new
	end
	local p = net.pending
	if p and p.device == path then
		if new == K.ST_ACTIVATED then
			net.pending, net.ask, net.error = nil, nil, nil
			if net.expanded == p.ssid then
				net.expanded = nil
			end
		elseif new == K.ST_FAILED then
			net.pending = nil
			if p.secure and (reason == K.REASON_NO_SECRETS or reason == K.REASON_SUPPLICANT_DISCONNECT) then
				net.ask, net.expanded, net.draft = p.ssid, p.ssid, ""
				net.error = { ssid = p.ssid, text = p.password and "Wrong password" or "Password required" }
			else
				local why = K.REASONS[reason]
				net.error = { ssid = p.ssid, text = "Couldn't connect" .. (why and ": " .. why or "") }
			end
		elseif new > K.ST_DISCONNECTED and new < K.ST_ACTIVATED then
			p.seen = true
		elseif new <= K.ST_DISCONNECTED and p.seen then
			net.pending = nil -- given up without failing (another connection took over)
		end
	end
	soon()
end

local function nm_start()
	system:watch_names(K.NM, function(name, owner)
		if name ~= K.NM then
			return
		end
		if owner then
			nm_load()
		else
			net.up = false
			nm_clear()
			soon()
		end
	end)
	-- One watch for the properties of every object NetworkManager has.
	system:watch({
		sender = K.NM,
		iface = PROPS,
		member = "PropertiesChanged",
		on_signal = function(args, msg)
			local iface, changed, path = args[1], args[2], msg.path
			if type(changed) ~= "table" then
				return
			end
			if iface == K.NM and path == K.NM_PATH then
				root_apply(changed)
			elseif iface == K.NM_DEVICE or iface == K.NM_WIRELESS then
				local d = net.devices[path]
				if d then
					dev_apply(d, iface, changed)
				end
			elseif iface == K.NM_AP then
				local a = net.aps[path]
				if a then
					ap_apply(a, changed)
				end
			elseif iface == K.NM_ACTIVE then
				local a = net.actives[path]
				if a then
					a.state = changed.State or a.state
				end
			else
				return
			end
			soon()
		end,
	})
	system:watch({
		sender = K.NM,
		iface = K.NM_DEVICE,
		member = "StateChanged",
		on_signal = function(args, msg)
			device_state(msg.path, args[1], args[3])
		end,
	})
	system:watch({
		sender = K.NM,
		path = K.NM_PATH,
		iface = K.NM,
		member = "DeviceAdded",
		on_signal = function(args)
			nm_device(args[1])
		end,
	})
	system:watch({
		sender = K.NM,
		path = K.NM_PATH,
		iface = K.NM,
		member = "DeviceRemoved",
		on_signal = function(args)
			net.devices[args[1]] = nil
			gc_aps()
			soon()
		end,
	})
	system:watch({
		sender = K.NM,
		path = K.NM_SETTINGS_PATH,
		iface = K.NM_SETTINGS,
		member = "NewConnection",
		on_signal = function(args)
			nm_connection(args[1])
		end,
	})
	system:watch({
		sender = K.NM,
		path = K.NM_SETTINGS_PATH,
		iface = K.NM_SETTINGS,
		member = "ConnectionRemoved",
		on_signal = function(args)
			net.conns[args[1]] = nil
			soon()
		end,
	})
	system:watch({
		sender = K.NM,
		iface = K.NM_CONNECTION,
		member = "Updated",
		on_signal = function(_, msg)
			nm_connection(msg.path)
		end,
	})
end

-- The Wi-Fi device: the one furthest along, if there are several.
local function wifi_device()
	local best
	for _, d in pairs(net.devices) do
		if d.type == K.DEV_WIFI and (not best or (d.state or 0) > (best.state or 0)) then
			best = d
		end
	end
	return best
end

local function known_conns(ssid)
	local out = {}
	for _, c in pairs(net.conns) do
		if c.type == "802-11-wireless" and c.ssid == ssid then
			out[#out + 1] = c
		end
	end
	return out
end

-- The networks in range, one per SSID (its strongest access point):
-- the connected one first, then the one connecting, the saved ones, and
-- by strength.
local function networks()
	local d = wifi_device()
	if not d then
		return {}
	end
	local cur = d.state == K.ST_ACTIVATED and net.aps[d.ap or ""]
	local active = cur and cur.ssid
	local by, list = {}, {}
	for _, path in ipairs(d.aps) do
		local a = net.aps[path]
		if a and a.ssid ~= "" then
			local n = by[a.ssid]
			if not n then
				n = { ssid = a.ssid, strength = -1 }
				by[a.ssid], list[#list + 1] = n, n
			end
			if a.strength > n.strength then
				local keys = a.wpa | a.rsn
				n.strength, n.ap = a.strength, path
				n.secure = (a.flags & K.AP_PRIVACY) ~= 0 or keys ~= 0
				n.enterprise = (keys & K.KEY_8021X) ~= 0
				n.sae = (keys & K.KEY_SAE) ~= 0 and (keys & K.KEY_PSK) == 0
				n.wep = n.secure and keys == 0
			end
		end
	end
	for _, n in ipairs(list) do
		n.known = #known_conns(n.ssid) > 0
		n.active = n.ssid == active
		n.connecting = net.pending ~= nil and net.pending.ssid == n.ssid
	end
	table.sort(list, function(a, b)
		if a.active ~= b.active then
			return a.active
		elseif a.connecting ~= b.connecting then
			return a.connecting
		elseif a.known ~= b.known then
			return a.known
		elseif a.strength ~= b.strength then
			return a.strength > b.strength
		end
		return a.ssid < b.ssid
	end)
	return list, d
end

local function signal_icon(s)
	if s >= 80 then
		return "network-wireless-signal-excellent-symbolic"
	elseif s >= 55 then
		return "network-wireless-signal-good-symbolic"
	elseif s >= 30 then
		return "network-wireless-signal-ok-symbolic"
	elseif s >= 5 then
		return "network-wireless-signal-weak-symbolic"
	end
	return "network-wireless-signal-none-symbolic"
end

-- What the network is: { icon, text, wifi (a Wi-Fi device exists), kind
-- (`wired`, `unplugged`, `off`, `wifi`, `connecting` or `offline`),
-- strength (0 to 100, on Wi-Fi) }, or nil without NetworkManager.
local function net_status()
	if not net.up then
		return nil
	end
	local prim = net.actives[net.primary or ""]
	local d = wifi_device()
	if prim and prim.type == "802-3-ethernet" then
		return { icon = "network-wired-symbolic", text = "Wired", wifi = d ~= nil, kind = "wired" }
	end
	if d then
		if not net.wifi or not net.hw then
			return { icon = "network-wireless-disabled-symbolic", text = "Off", wifi = true, kind = "off" }
		elseif d.state == K.ST_ACTIVATED then
			local a = net.aps[d.ap or ""]
			local s = a and a.strength or 0
			return {
				icon = signal_icon(s),
				text = a and a.ssid or "Connected",
				wifi = true,
				kind = "wifi",
				strength = s,
			}
		elseif d.state and d.state >= K.ST_PREPARE and d.state < K.ST_ACTIVATED then
			return {
				icon = "network-wireless-acquiring-symbolic",
				text = "Connecting…",
				wifi = true,
				kind = "connecting",
			}
		end
		return { icon = "network-wireless-offline-symbolic", text = "Not connected", wifi = true, kind = "offline" }
	end
	for _, dev in pairs(net.devices) do
		if dev.type == K.DEV_ETHERNET and dev.state == K.ST_ACTIVATED then
			return { icon = "network-wired-symbolic", text = "Wired", kind = "wired" }
		end
	end
	return { icon = "network-wired-disconnected-symbolic", text = "Offline", kind = "unplugged" }
end

local function wifi_set(on)
	net.wifi = on
	system:set(K.NM, K.NM_PATH, K.NM, "WirelessEnabled", "b", on, function(err)
		if err then
			net.error = { text = short(err) }
			system:get(K.NM, K.NM_PATH, K.NM, "WirelessEnabled", function(v)
				if v ~= nil then
					net.wifi = v
				end
				soon()
			end)
		end
	end)
	shell.redraw()
end

-- Ask the Wi-Fi devices to look for networks (at most every 10 s unless
-- `force`d).
local function wifi_scan(force)
	local now = shell.now()
	if not force and now - net.scan_at < 10 then
		return
	end
	net.scan_at = now
	for path, d in pairs(net.devices) do
		if d.type == K.DEV_WIFI then
			nm_call(path, K.NM_WIRELESS, "RequestScan", "a{sv}", { {} }, function() end)
		end
	end
end

local function wifi_failed(ssid, err)
	net.pending = nil
	net.error = { ssid = ssid, text = short(err) }
	soon()
end

-- A new profile for `n`, with `password` if it has one; NetworkManager
-- fills in the rest from the access point.
local function add_and_activate(n, d, password)
	local settings = {}
	if password then
		settings["802-11-wireless-security"] = { ["key-mgmt"] = n.sae and "sae" or "wpa-psk", psk = password }
	end
	nm_call(K.NM_PATH, K.NM, "AddAndActivateConnection", "a{sa{sv}}oo", { settings, d.path, n.ap }, function(_, err)
		if err then
			wifi_failed(n.ssid, err)
		end
	end)
end

-- Connect to the network `n`: with its saved profile, or a new one (with
-- `password`). A secured network without either asks for the password.
local function wifi_connect(n, password)
	local d = wifi_device()
	if not d or not n.ap then
		return
	end
	net.error = nil
	if n.enterprise or n.wep then
		net.expanded = n.ssid
		net.error = { ssid = n.ssid, text = "Set this network up in the network settings" }
		shell.redraw()
		return
	end
	local known = known_conns(n.ssid)
	if n.secure and not password and #known == 0 then
		net.ask, net.expanded, net.draft = n.ssid, n.ssid, ""
		shell.redraw()
		return
	end
	net.ask = nil
	net.pending = { ssid = n.ssid, device = d.path, secure = n.secure, password = password ~= nil }
	local pending = net.pending
	shell.timer(90000, function()
		if net.pending == pending then
			net.pending = nil
			shell.redraw()
		end
	end)
	if password and #known > 0 then
		-- A new password: the saved profiles go, and a new one comes.
		local left = #known
		for _, c in ipairs(known) do
			nm_call(c.path, K.NM_CONNECTION, "Delete", nil, nil, function()
				left = left - 1
				if left == 0 then
					add_and_activate(n, d, password)
				end
			end)
		end
	elseif #known > 0 then
		nm_call(K.NM_PATH, K.NM, "ActivateConnection", "ooo", { known[1].path, d.path, n.ap }, function(_, err)
			if err then
				wifi_failed(n.ssid, err)
			end
		end)
	else
		add_and_activate(n, d, password)
	end
	shell.redraw()
end

local function wifi_submit(n, password)
	if password == "" or (not n.sae and #password < 8) then
		net.error = { ssid = n.ssid, text = "A Wi-Fi password has at least 8 characters" }
		shell.redraw()
		return
	end
	net.draft = ""
	wifi_connect(n, password)
end

local function wifi_disconnect()
	local d = wifi_device()
	if d then
		nm_call(d.path, K.NM_DEVICE, "Disconnect")
	end
end

local function wifi_forget(ssid)
	for _, c in ipairs(known_conns(ssid)) do
		nm_call(c.path, K.NM_CONNECTION, "Delete")
	end
	if net.expanded == ssid then
		net.expanded = nil
	end
	shell.redraw()
end

-- The VPN and WireGuard profiles, by name, with their active connection.
local function vpns()
	local out = {}
	for _, c in pairs(net.conns) do
		if c.type == "vpn" or c.type == "wireguard" then
			local active
			for _, a in pairs(net.actives) do
				if a.conn == c.path then
					active = a
				end
			end
			out[#out + 1] = { conn = c, active = active }
		end
	end
	table.sort(out, function(a, b)
		return a.conn.id < b.conn.id
	end)
	return out
end

local function vpn_set(v, on)
	if on then
		nm_call(K.NM_PATH, K.NM, "ActivateConnection", "ooo", { v.conn.path, "/", "/" }, function(_, err)
			if err then
				net.error = { text = v.conn.id .. ": " .. short(err) }
				soon()
			end
		end)
	elseif v.active then
		nm_call(K.NM_PATH, K.NM, "DeactivateConnection", "o", { v.active.path })
	end
end

-- -- Bluetooth: BlueZ -----------------------------------------------------------

K.BLUEZ = "org.bluez"
K.ADAPTER, K.DEVICE, K.BATTERY = "org.bluez.Adapter1", "org.bluez.Device1", "org.bluez.Battery1"
K.OBJECTS = "org.freedesktop.DBus.ObjectManager"

K.BT_ICONS = {
	["audio-headset"] = "audio-headset-symbolic",
	["audio-headphones"] = "audio-headphones-symbolic",
	["audio-card"] = "audio-speakers-symbolic",
	["input-keyboard"] = "input-keyboard-symbolic",
	["input-mouse"] = "input-mouse-symbolic",
	["input-gaming"] = "input-gaming-symbolic",
	["input-tablet"] = "input-tablet-symbolic",
	["video-display"] = "video-display-symbolic",
	["multimedia-player"] = "multimedia-player-symbolic",
	phone = "phone-symbolic",
	computer = "computer-symbolic",
}

local bt = {
	up = false, -- bluetoothd runs
	adapters = {}, -- path -> Adapter1's properties, and path
	devices = {}, -- path -> Device1's properties, path, and Battery (%)
	busy = {}, -- path -> what is being done ("Connecting…")
	error = nil, -- { path, text }
	expanded = nil, -- the path of the device whose actions show
	scanning = false, -- we asked for discovery
	scan_timer = nil,
}

local function bt_apply(path, ifaces)
	if type(ifaces) ~= "table" then
		return
	end
	if type(ifaces[K.ADAPTER]) == "table" then
		bt.adapters[path] = bt.adapters[path] or { path = path }
		merge(bt.adapters[path], ifaces[K.ADAPTER])
	end
	if type(ifaces[K.DEVICE]) == "table" then
		bt.devices[path] = bt.devices[path] or { path = path }
		merge(bt.devices[path], ifaces[K.DEVICE])
	end
	if type(ifaces[K.BATTERY]) == "table" and bt.devices[path] then
		bt.devices[path].Battery = ifaces[K.BATTERY].Percentage
	end
end

local function bt_load()
	bt.adapters, bt.devices, bt.busy = {}, {}, {}
	system:call({
		dest = K.BLUEZ,
		path = "/",
		iface = K.OBJECTS,
		method = "GetManagedObjects",
		on_reply = function(ret)
			if not ret then
				return
			end
			bt.up = true
			for path, ifaces in pairs(ret[1] or {}) do
				bt_apply(path, ifaces)
			end
			soon()
		end,
	})
end

local function bt_start()
	system:watch_names(K.BLUEZ, function(name, owner)
		if name ~= K.BLUEZ then
			return
		end
		if owner then
			bt_load()
		else
			bt.up, bt.scanning = false, false
			bt.adapters, bt.devices, bt.busy = {}, {}, {}
			soon()
		end
	end)
	system:watch({
		sender = K.BLUEZ,
		path = "/",
		iface = K.OBJECTS,
		member = "InterfacesAdded",
		on_signal = function(args)
			bt_apply(args[1], args[2])
			soon()
		end,
	})
	system:watch({
		sender = K.BLUEZ,
		path = "/",
		iface = K.OBJECTS,
		member = "InterfacesRemoved",
		on_signal = function(args)
			local path = args[1]
			for _, i in ipairs(type(args[2]) == "table" and args[2] or {}) do
				if i == K.ADAPTER then
					bt.adapters[path] = nil
				elseif i == K.DEVICE then
					bt.devices[path], bt.busy[path] = nil, nil
				elseif i == K.BATTERY and bt.devices[path] then
					bt.devices[path].Battery = nil
				end
			end
			soon()
		end,
	})
	system:watch({
		sender = K.BLUEZ,
		iface = PROPS,
		member = "PropertiesChanged",
		on_signal = function(args, msg)
			local iface, changed, gone = args[1], args[2], args[3]
			if type(changed) ~= "table" then
				return
			end
			if iface == K.BATTERY then
				local d = bt.devices[msg.path]
				if d and changed.Percentage then
					d.Battery = changed.Percentage
					soon()
				end
				return
			end
			local t = iface == K.ADAPTER and bt.adapters[msg.path] or iface == K.DEVICE and bt.devices[msg.path]
			if not t then
				return
			end
			merge(t, changed)
			for _, k in ipairs(type(gone) == "table" and gone or {}) do
				t[k] = nil
			end
			soon()
		end,
	})
end

local function bt_has()
	return bt.up and next(bt.adapters) ~= nil
end

local function bt_powered()
	for _, a in pairs(bt.adapters) do
		if a.Powered then
			return true
		end
	end
	return false
end

local function bt_name(d)
	return d.Alias or d.Name or d.Address or "Device"
end

-- The paired devices by name, and the others that have a name, nearest
-- first.
local function bt_lists()
	local paired, nearby = {}, {}
	for _, d in pairs(bt.devices) do
		if d.Paired then
			paired[#paired + 1] = d
		elseif d.Name and d.Name ~= "" then
			nearby[#nearby + 1] = d
		end
	end
	table.sort(paired, function(a, b)
		if (a.Connected == true) ~= (b.Connected == true) then
			return a.Connected == true
		end
		return bt_name(a):lower() < bt_name(b):lower()
	end)
	table.sort(nearby, function(a, b)
		local ra, rb = a.RSSI or -999, b.RSSI or -999
		if ra ~= rb then
			return ra > rb
		end
		return bt_name(a):lower() < bt_name(b):lower()
	end)
	return paired, nearby
end

local function bt_connected()
	local out = {}
	for _, d in pairs(bt.devices) do
		if d.Connected then
			out[#out + 1] = d
		end
	end
	table.sort(out, function(a, b)
		return bt_name(a) < bt_name(b)
	end)
	return out
end

local function bt_power(on, retried)
	for path, a in pairs(bt.adapters) do
		a.Powered = on
		system:set(K.BLUEZ, path, K.ADAPTER, "Powered", "b", on, function(err)
			if not err then
				return
			end
			if on and not retried and tostring(err):find("Blocked") then
				-- Soft-blocked by rfkill: unblock it, then try again.
				spawn({ "rfkill", "unblock", "bluetooth" }, function()
					shell.timer(500, function()
						bt_power(true, true)
					end)
				end)
				return
			end
			bt.error = { text = short(err) }
			system:get(K.BLUEZ, path, K.ADAPTER, "Powered", function(v)
				if v ~= nil and bt.adapters[path] then
					bt.adapters[path].Powered = v
				end
				soon()
			end)
		end)
	end
	shell.redraw()
end

-- Look for devices for a minute (`on`), or stop looking.
local function bt_discover(on)
	if bt.scan_timer then
		bt.scan_timer:cancel()
		bt.scan_timer = nil
	end
	if not on and not bt.scanning then
		return
	end
	for path, a in pairs(bt.adapters) do
		if (on and a.Powered and not a.Discovering) or (not on and a.Discovering) then
			system:call({
				dest = K.BLUEZ,
				path = path,
				iface = K.ADAPTER,
				method = on and "StartDiscovery" or "StopDiscovery",
				on_reply = function() end,
			})
		end
	end
	bt.scanning = on
	if on then
		bt.scan_timer = shell.timer(60000, function()
			bt.scan_timer = nil
			bt_discover(false)
		end)
	end
	shell.redraw()
end

local function bt_searching()
	for _, a in pairs(bt.adapters) do
		if a.Discovering then
			return true
		end
	end
	return false
end

-- Call `method` on device `d`, saying `busy` meanwhile; then `done()`.
local function bt_device_call(d, method, busy, timeout, done)
	bt.busy[d.path] = busy
	bt.error = nil
	system:call({
		dest = K.BLUEZ,
		path = d.path,
		iface = K.DEVICE,
		method = method,
		timeout = timeout or 30000,
		on_reply = function(_, err)
			bt.busy[d.path] = nil
			if err and not tostring(err):find("AlreadyConnected") then
				bt.error = { path = d.path, text = short(err) }
			elseif done then
				done()
			end
			soon()
		end,
	})
	shell.redraw()
end

local function bt_connect(d)
	bt_device_call(d, "Connect", "Connecting…")
end

local function bt_disconnect(d)
	bt_device_call(d, "Disconnect", "Disconnecting…")
end

-- Pair, trust (so it may connect by itself later), then connect.
local function bt_pair(d)
	bt_device_call(d, "Pair", "Pairing…", 90000, function()
		system:set(K.BLUEZ, d.path, K.DEVICE, "Trusted", "b", true, function() end)
		bt_connect(d)
	end)
end

local function bt_forget(d)
	local adapter = d.Adapter or next(bt.adapters)
	if not adapter then
		return
	end
	system:call({
		dest = K.BLUEZ,
		path = adapter,
		iface = K.ADAPTER,
		method = "RemoveDevice",
		signature = "o",
		args = { d.path },
		on_reply = function(_, err)
			if err then
				bt.error = { path = d.path, text = short(err) }
				soon()
			end
		end,
	})
	if bt.expanded == d.path then
		bt.expanded = nil
	end
	shell.redraw()
end

local function bt_click(d)
	if bt.busy[d.path] then
		return
	elseif d.Connected then
		bt_disconnect(d)
	elseif d.Paired then
		bt_connect(d)
	else
		bt_pair(d)
	end
end

-- -- sound: PipeWire ------------------------------------------------------------

-- pw-dump prints the graph and then each change as JSON arrays of
-- objects; jq keeps one line for each object this plugin cares about.
K.JQ = [[
.[] | if .type == null then {gone: .id}
elif .type == "PipeWire:Interface:Node" then
  (.info.props // {}) as $p | ($p["media.class"] // "") as $c
  | select($c == "Audio/Sink" or $c == "Audio/Source" or $c == "Stream/Output/Audio")
  | ([.info.params.Props[]? | select(.channelVolumes != null)] | first) as $v
  | {node: .id, class: $c, name: $p["node.name"], desc: ($p["node.description"] // $p["node.nick"]),
     app: $p["application.name"], icon: $p["application.icon-name"],
     binary: $p["application.process.binary"], media: $p["media.name"],
     volume: ($v.channelVolumes // [] | max), mute: $v.mute}
  | with_entries(select(.value != null))
elif .type == "PipeWire:Interface:Metadata" and .props["metadata.name"] == "default" then
  {defaults: ([.metadata[]? | select(.key == "default.audio.sink" or .key == "default.audio.source")
    | {key: .key, value: .value.name?}] | from_entries)}
else empty end
]]

K.SINK, K.SOURCE, K.STREAM = "Audio/Sink", "Audio/Source", "Stream/Output/Audio"

local audio = {
	up = false, -- pw-dump has said something
	nodes = {}, -- id -> { node, class, name, desc, app, icon, binary, media, volume, mute }
	defaults = {}, -- "default.audio.sink" -> node name
}

local function audio_line(line)
	local o = decode(line)
	if not o then
		return
	end
	if o.gone then
		audio.nodes[o.gone] = nil
	elseif o.node then
		-- An update without the volume keeps the one known.
		local n = audio.nodes[o.node]
		if n and n.class == o.class then
			merge(n, o)
		else
			audio.nodes[o.node] = o
		end
	elseif o.defaults then
		merge(audio.defaults, o.defaults)
	end
	audio.up = true
	soon()
end

local function audio_list(class)
	local out = {}
	for _, n in pairs(audio.nodes) do
		if n.class == class then
			out[#out + 1] = n
		end
	end
	table.sort(out, function(a, b)
		local x, y = a.app or a.desc or a.name or "", b.app or b.desc or b.name or ""
		if x ~= y then
			return x < y
		end
		return a.node < b.node
	end)
	return out
end

local function default_node(class)
	local name = audio.defaults[class == K.SINK and "default.audio.sink" or "default.audio.source"]
	if not name then
		return nil
	end
	for _, n in pairs(audio.nodes) do
		if n.class == class and n.name == name then
			return n
		end
	end
end

-- The volume as wpctl and the sliders have it (cubic).
local function level(n)
	return n and n.volume and n.volume ^ (1 / 3) or 0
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

local function device_icon(n)
	local s = ((n.name or "") .. " " .. (n.desc or "")):lower()
	if s:find("bluez", 1, true) or s:find("headset", 1, true) then
		return "audio-headset-symbolic"
	elseif s:find("headphone", 1, true) then
		return "audio-headphones-symbolic"
	elseif s:find("hdmi", 1, true) or s:find("displayport", 1, true) then
		return "video-display-symbolic"
	elseif n.class == K.SOURCE then
		return "audio-input-microphone-symbolic"
	end
	return "audio-speakers-symbolic"
end

-- One wpctl at a time per node, with the latest volume a slider asked for.
local setting = {} -- node id -> { busy, want }

local function set_volume(n, v)
	n.volume = clamp(v, 0, 1.5) ^ 3
	local s = setting[n.node] or {}
	setting[n.node] = s
	s.want = v
	if s.busy then
		return
	end
	local function go()
		local want = s.want
		s.want, s.busy = nil, true
		spawn({ "wpctl", "set-volume", tostring(n.node), ("%.3f"):format(want) }, function()
			s.busy = false
			if s.want then
				go()
			end
		end)
	end
	go()
end

local function set_mute(n, muted)
	n.mute = muted
	spawn({ "wpctl", "set-mute", tostring(n.node), muted and "1" or "0" })
	shell.redraw()
end

local function set_default(n)
	audio.defaults[n.class == K.SINK and "default.audio.sink" or "default.audio.source"] = n.name
	spawn({ "wpctl", "set-default", tostring(n.node) })
	shell.redraw()
end

local function audio_start()
	stream(
		"pw-dump",
		{ "sh", "-c", 'pw-dump --monitor --no-colors | jq --unbuffered -c "$0"', K.JQ },
		audio_line,
		function()
			audio.nodes, audio.defaults = {}, {}
		end
	)
end

-- -- brightness: /sys/class/backlight, set through logind ------------------------

K.LOGIND = "org.freedesktop.login1"
K.LOGIND_PATH = "/org/freedesktop/login1"
K.MANAGER = "org.freedesktop.login1.Manager"
K.SESSION = "/org/freedesktop/login1/session/auto"
K.SESSION_IFACE = "org.freedesktop.login1.Session"
K.SYS = "/sys/class/backlight/"

local light = { device = nil, max = nil, raw = nil, set_at = 0 }

local function light_number(file)
	local text = shell.read(K.SYS .. light.device .. "/" .. file)
	return text and tonumber(text:match("%d+"))
end

local function light_found(name)
	light.device = name
	light.max, light.raw = light_number("max_brightness"), light_number("brightness")
	if not light.max or light.max <= 0 or not light.raw then
		print("cannot read " .. K.SYS .. name)
		light.device = nil
		return
	end
	shell.watch(K.SYS .. name .. "/brightness", function()
		-- Not while it is being set here: logind may not have caught up.
		if shell.now() - light.set_at > 1 then
			light.raw = light_number("brightness") or light.raw
			soon()
		end
	end)
	soon()
end

local function light_start(opt)
	if opt == false then
		return
	elseif type(opt) == "string" and opt ~= "" then
		light_found(opt)
		return
	end
	local first
	spawn({ "ls", K.SYS }, function()
		if first then
			light_found(first)
		end
	end, function(line)
		first = first or (line ~= "" and line or nil)
	end)
end

-- The level, 0 to 1.
local function light_level()
	return light.device and clamp(light.raw / light.max, 0, 1) or 0
end

local function light_set(v)
	if not light.device then
		return
	end
	local value = math.max(1, math.floor(clamp(v, 0.01, 1) * light.max + 0.5))
	light.raw, light.set_at = value, shell.now()
	system:call({
		dest = K.LOGIND,
		path = K.SESSION,
		iface = K.SESSION_IFACE,
		method = "SetBrightness",
		signature = "ssu",
		args = { "backlight", light.device, value },
		on_reply = function(_, err)
			if err then
				print("SetBrightness: " .. tostring(err))
			end
		end,
	})
end

-- -- power profiles: power-profiles-daemon --------------------------------------

K.PPD = {
	{ "org.freedesktop.UPower.PowerProfiles", "/org/freedesktop/UPower/PowerProfiles" },
	{ "net.hadess.PowerProfiles", "/net/hadess/PowerProfiles" },
}
K.PROFILES = {
	{ id = "power-saver", name = "Power Saver", icon = "power-profile-power-saver-symbolic" },
	{ id = "balanced", name = "Balanced", icon = "power-profile-balanced-symbolic" },
	{ id = "performance", name = "Performance", icon = "power-profile-performance-symbolic" },
}

local ppd = { up = false, dest = nil, path = nil, active = nil, has = {} }

local function profile_of(id)
	for _, p in ipairs(K.PROFILES) do
		if p.id == id then
			return p
		end
	end
	return { id = id or "", name = id or "Unknown", icon = "power-profile-balanced-symbolic" }
end

-- Try the daemon's names in turn; the first that answers is used.
local function ppd_start(i)
	i = i or 1
	local s = K.PPD[i]
	if not s or ppd.up then
		return
	end
	system:get_all(s[1], s[2], s[1], function(p)
		if not p then
			ppd_start(i + 1)
			return
		end
		ppd.up, ppd.dest, ppd.path, ppd.active = true, s[1], s[2], p.ActiveProfile
		for _, pr in ipairs(p.Profiles or {}) do
			if type(pr) == "table" and pr.Profile then
				ppd.has[pr.Profile] = true
			end
		end
		system:watch_props(s[1], s[2], s[1], function(c)
			if c.ActiveProfile then
				ppd.active = c.ActiveProfile
				soon()
			end
		end)
		soon()
	end)
end

-- The profiles the daemon has, in order.
local function ppd_profiles()
	local out = {}
	for _, p in ipairs(K.PROFILES) do
		if ppd.has[p.id] then
			out[#out + 1] = p
		end
	end
	return out
end

local function ppd_set(id)
	if not ppd.up then
		return
	end
	ppd.active = id
	system:set(ppd.dest, ppd.path, ppd.dest, "ActiveProfile", "s", id, function(err)
		if err then
			print("ActiveProfile: " .. tostring(err))
		end
	end)
	shell.redraw()
end

local function ppd_next()
	local list = ppd_profiles()
	for i, p in ipairs(list) do
		if p.id == ppd.active then
			ppd_set(list[i % #list + 1].id)
			return
		end
	end
	if list[1] then
		ppd_set(list[1].id)
	end
end

-- -- battery: UPower --------------------------------------------------------------

K.UPOWER = "org.freedesktop.UPower"
K.DISPLAY = "/org/freedesktop/UPower/devices/DisplayDevice"
K.UPOWER_DEVICE = "org.freedesktop.UPower.Device"
K.CHARGING, K.DISCHARGING, K.FULL, K.PENDING_CHARGE = 1, 2, 4, 5

local bat = {} -- the display device's properties

local function bat_start()
	system:get_all(K.UPOWER, K.DISPLAY, K.UPOWER_DEVICE, function(p)
		if p then
			merge(bat, p)
			soon()
		end
	end)
	system:watch_props(K.UPOWER, K.DISPLAY, K.UPOWER_DEVICE, function(c)
		merge(bat, c)
		soon()
	end)
end

local function bat_present()
	return bat.IsPresent == true and bat.Percentage ~= nil
end

local function bat_icon()
	local name = bat.IconName
	return type(name) == "string" and name ~= "" and name or "battery-full-symbolic"
end

local function duration(s)
	local m = (s + 30) // 60
	if m < 60 then
		return m .. " min"
	end
	return ("%d h %d min"):format(m // 60, m % 60)
end

-- "Charging · 1 h 5 min until full", or the like.
local function bat_text()
	if bat.State == K.CHARGING then
		local t = bat.TimeToFull or 0
		return t > 0 and "Charging · " .. duration(t) .. " until full" or "Charging"
	elseif bat.State == K.DISCHARGING then
		local t = bat.TimeToEmpty or 0
		return t > 0 and duration(t) .. " left" or "On battery"
	elseif bat.State == K.FULL then
		return "Fully charged"
	elseif bat.State == K.PENDING_CHARGE then
		return "Not charging"
	end
	return ""
end

-- -- session: logind ----------------------------------------------------------------

local SESSION_ACTIONS = {
	{ id = "lock", name = "Lock", icon = "system-lock-screen-symbolic" },
	{ id = "suspend", name = "Suspend", icon = "media-playback-pause-symbolic" },
	{ id = "logout", name = "Log Out", icon = "system-log-out-symbolic", confirm = true },
	{ id = "reboot", name = "Restart", icon = "system-reboot-symbolic", confirm = true },
	{ id = "poweroff", name = "Shut Down", icon = "system-shutdown-symbolic", confirm = true },
}

local confirming -- the action waiting for its second click
local confirm_timer

local function logind(path, iface, method, signature, args)
	system:call({
		dest = K.LOGIND,
		path = path,
		iface = iface,
		method = method,
		signature = signature,
		args = args,
		on_reply = function(_, err)
			if err then
				print(method .. ": " .. tostring(err))
			end
		end,
	})
end

-- How to leave the compositor, if it is one we know.
local function logout_argv()
	if os.getenv("NIRI_SOCKET") then
		return { "niri", "msg", "action", "quit", "--skip-confirmation" }
	elseif os.getenv("HYPRLAND_INSTANCE_SIGNATURE") then
		return { "hyprctl", "dispatch", "exit" }
	elseif os.getenv("SWAYSOCK") then
		return { "swaymsg", "exit" }
	end
end

local function session_do(id)
	local argv = opts.commands[id]
	if argv then
		run(argv)
	elseif id == "lock" then
		logind(K.SESSION, K.SESSION_IFACE, "Lock")
	elseif id == "suspend" then
		logind(K.LOGIND_PATH, K.MANAGER, "Suspend", "b", { true })
	elseif id == "reboot" then
		logind(K.LOGIND_PATH, K.MANAGER, "Reboot", "b", { true })
	elseif id == "poweroff" then
		logind(K.LOGIND_PATH, K.MANAGER, "PowerOff", "b", { true })
	elseif id == "logout" then
		local a = logout_argv()
		if a then
			run(a)
		else
			logind(K.SESSION, K.SESSION_IFACE, "Terminate")
		end
	end
end

-- The first click on an action that needs confirming arms it for 4 s.
local function session_click(a)
	if a.confirm and opts.confirm and confirming ~= a.id then
		confirming = a.id
		if confirm_timer then
			confirm_timer:cancel()
		end
		confirm_timer = shell.timer(4000, function()
			confirming, confirm_timer = nil, nil
			shell.redraw()
		end)
		shell.redraw()
		return
	end
	confirming = nil
	close_area()
	session_do(a.id)
end

-- -- toggles: commands, daemons, and the dark style ------------------------------

-- A toggle is one of:
--   command  `on` and `off` set it; `state` (exit 0, or stdout matching
--            `on_when`) reads it, after each change, when the popup
--            opens, and every `interval` ms if given
--   daemon   on while the `daemon` process it started runs
--   dark     the dark style: read from the settings portal, set with
--            `on` and `off`
--   button   `run` runs on each click; never on

-- Keep awake: an idle inhibitor held while `tail` runs, which ends with
-- systemd-inhibit (its $$, as the wrapper execs it) even if that is
-- killed outright.
K.CAFFEINE =
	{ "sh", "-c", 'exec systemd-inhibit --what=idle --who=wl-dock "--why=Keep awake" tail -f /dev/null --pid=$$' }

K.PRESETS = {
	dark_mode = {
		name = "Dark Style",
		icon = "weather-clear-night-symbolic",
		portal = true,
		on = { "gsettings", "set", "org.gnome.desktop.interface", "color-scheme", "prefer-dark" },
		off = { "gsettings", "set", "org.gnome.desktop.interface", "color-scheme", "default" },
	},
	night_light = { name = "Night Light", icon = "night-light-symbolic", icon_off = "night-light-disabled-symbolic" },
	caffeine = { name = "Keep Awake", icon = "preferences-desktop-screensaver-symbolic", daemon = K.CAFFEINE },
}

local toggles = {} -- id -> toggle
local toggle_order = {} -- the ids of the custom (not preset) toggles, in order

-- Prints its PID, then becomes the daemon with stdout closed, so the
-- plugin hears when it ends.
K.WRAP = 'echo $$; exec "$@" >/dev/null'

local function daemon_start(t)
	if t.proc then
		return
	end
	local argv = { "sh", "-c", K.WRAP, "sh" }
	if type(t.daemon) == "string" then
		for _, a in ipairs({ "sh", "-c", t.daemon }) do
			argv[#argv + 1] = a
		end
	else
		for _, a in ipairs(t.daemon) do
			argv[#argv + 1] = tostring(a)
		end
	end
	local started = shell.now()
	t.value, t.stopping, t.error = true, false, nil
	t.proc = spawn(argv, function(code)
		t.proc, t.pid, t.value = nil, nil, false
		if not t.stopping and shell.now() - started < 3 then
			t.error = "Stopped at once (" .. tostring(code) .. ")"
		end
		shell.redraw()
	end, function(line)
		t.pid = t.pid or tonumber(line)
	end)
	shell.redraw()
end

local function daemon_stop(t)
	if not t.proc then
		return
	end
	t.stopping, t.value = true, false
	if t.pid then
		-- Its children too (a daemon run through a shell).
		run({ "sh", "-c", 'pkill -TERM -P "$1"; kill -TERM "$1"', "sh", tostring(t.pid) })
	else
		t.proc:kill()
	end
	shell.redraw()
end

local function refresh_toggle(t)
	if t.kind ~= "command" or not t.state or t.checking then
		return
	end
	t.checking = true
	local out = {}
	spawn(t.state, function(code)
		t.checking = false
		local before = t.value
		if t.on_when then
			t.value = table.concat(out, "\n"):find(t.on_when) ~= nil
		else
			t.value = code == 0
		end
		if t.value ~= before then
			shell.redraw()
		end
	end, function(line)
		if #out < 64 then
			out[#out + 1] = line
		end
	end)
end

-- The dark style, from the settings portal: color-scheme 1 is dark.
K.PORTAL = "org.freedesktop.portal.Desktop"
K.PORTAL_PATH = "/org/freedesktop/portal/desktop"
K.PORTAL_SETTINGS = "org.freedesktop.portal.Settings"
K.APPEARANCE = "org.freedesktop.appearance"

local function portal_read(t)
	local function seen(v)
		if type(v) == "number" then
			t.value = v == 1
			shell.redraw()
		end
	end
	session:call({
		dest = K.PORTAL,
		path = K.PORTAL_PATH,
		iface = K.PORTAL_SETTINGS,
		method = "ReadOne",
		signature = "ss",
		args = { K.APPEARANCE, "color-scheme" },
		on_reply = function(ret)
			if ret then
				seen(ret[1])
				return
			end
			-- Portals before ReadOne.
			session:call({
				dest = K.PORTAL,
				path = K.PORTAL_PATH,
				iface = K.PORTAL_SETTINGS,
				method = "Read",
				signature = "ss",
				args = { K.APPEARANCE, "color-scheme" },
				on_reply = function(r)
					seen(r and r[1])
				end,
			})
		end,
	})
end

local function portal_start(t)
	portal_read(t)
	session:watch({
		sender = K.PORTAL,
		path = K.PORTAL_PATH,
		iface = K.PORTAL_SETTINGS,
		member = "SettingChanged",
		on_signal = function(args)
			if args[1] == K.APPEARANCE and args[2] == "color-scheme" and type(args[3]) == "number" then
				t.value = args[3] == 1
				shell.redraw()
			end
		end,
	})
end

local function set_toggle(t, on)
	if t.kind == "daemon" then
		if on then
			daemon_start(t)
		else
			daemon_stop(t)
		end
	elseif t.kind == "button" then
		run(t.run)
	elseif t.kind == "command" or t.kind == "dark" then
		local argv = on and t.on or t.off
		if not argv then
			return
		end
		t.value, t.error = on, nil
		spawn(argv, function(code)
			if code ~= 0 then
				t.error = "Failed (" .. tostring(code) .. ")"
			end
			if t.kind == "dark" then
				portal_read(t)
			else
				refresh_toggle(t)
			end
			shell.redraw()
		end)
	end
	shell.redraw()
end

-- A toggle from its table in `toggles`, on top of `base` (a preset's).
local function make_toggle(id, spec, base)
	local t = { id = id }
	merge(t, base or {})
	for _, k in ipairs({ "name", "icon", "icon_off", "on_when", "section" }) do
		local v = spec[k] or spec[k:gsub("_", "-")]
		if type(v) == "string" and v ~= "" then
			t[k] = v
		end
	end
	-- The way of working given replaces the preset's: a daemon its
	-- commands, and commands or a button its daemon. The dark style keeps
	-- reading the portal with new commands, unless a `state` is given.
	local given = {}
	for _, k in ipairs({ "on", "off", "state", "daemon", "run" }) do
		given[k] = argv_opt(spec[k])
	end
	if given.daemon then
		t.on, t.off, t.state, t.run, t.portal = nil, nil, nil, nil, false
	elseif given.on or given.off or given.run then
		t.daemon = nil
	end
	if given.state then
		t.portal = false
	end
	for k, v in pairs(given) do
		t[k] = v
	end
	if type(spec.interval) == "number" and spec.interval >= 1000 then
		t.interval = spec.interval
	end
	if t.daemon then
		t.kind = "daemon"
	elseif t.portal then
		t.kind = "dark"
	elseif t.on and t.off then
		t.kind = "command"
	elseif t.run then
		t.kind = "button"
	end
	t.name = t.name or id
	t.icon = t.icon or "emblem-system-symbolic"
	t.value = false
	return t
end

local function toggles_setup(list)
	local specs = {}
	for _, spec in ipairs(type(list) == "table" and list or {}) do
		if type(spec) == "table" and type(spec.id) == "string" and spec.id ~= "" then
			specs[spec.id] = spec
			if not K.PRESETS[spec.id] then
				toggle_order[#toggle_order + 1] = spec.id
			end
		else
			print("toggles: each one needs an id")
		end
	end
	for id, base in pairs(K.PRESETS) do
		toggles[id] = make_toggle(id, specs[id] or {}, base)
	end
	for _, id in ipairs(toggle_order) do
		toggles[id] = make_toggle(id, specs[id], nil)
		if not toggles[id].kind then
			print("toggle " .. id .. ": needs on and off, a daemon, or run")
		end
	end
	for _, t in pairs(toggles) do
		if t.kind == "command" then
			refresh_toggle(t)
			if t.interval then
				shell.every(t.interval, function()
					refresh_toggle(t)
				end)
			end
		elseif t.kind == "dark" then
			portal_start(t)
		end
	end
end

-- -- do not disturb: the notifications plugin -------------------------------------

local dnd = { known = false, on = false }

local function dnd_query(tries)
	shell.ask("notifications.dnd", "status", function(out)
		if out == "on" or out == "off" then
			dnd.known, dnd.on = true, out == "on"
			shell.redraw()
		elseif tries < 5 then
			shell.timer(3000, function()
				dnd_query(tries + 1)
			end)
		end
	end)
end

local function dnd_set(on)
	dnd.on = on
	shell.ask("notifications.dnd", on and "on" or "off", function(out)
		if out == "on" or out == "off" then
			dnd.on = out == "on"
		end
		shell.redraw()
	end)
	shell.redraw()
end

-- -- quick tiles ----------------------------------------------------------------

-- Each makes a tile, or nil when what it controls isn't there:
-- { id, name, sub, icon, on, set = fn(on) (nil: a click opens the
-- section), section }.
local airplane_saved -- the radios' states before airplane mode

local function on_off(v)
	return v and "On" or "Off"
end

local QUICK = {}

function QUICK.wifi()
	local s = net_status()
	if not s then
		return nil
	end
	if not s.wifi then
		return {
			id = "wifi",
			name = "Network",
			sub = s.text,
			icon = s.icon,
			on = s.text == "Wired",
			section = "network",
		}
	end
	return {
		id = "wifi",
		name = "Wi-Fi",
		sub = s.text,
		icon = s.icon,
		on = net.wifi and net.hw,
		set = net.hw and wifi_set or nil,
		section = "network",
	}
end

function QUICK.bluetooth()
	if not bt_has() then
		return nil
	end
	local on = bt_powered()
	local sub = on_off(on)
	local conn = bt_connected()
	if on and #conn == 1 then
		sub = bt_name(conn[1])
	elseif on and #conn > 1 then
		sub = #conn .. " devices"
	end
	return {
		id = "bluetooth",
		name = "Bluetooth",
		sub = sub,
		icon = on and "bluetooth-active-symbolic" or "bluetooth-disabled-symbolic",
		on = on,
		set = bt_power,
		section = "bluetooth",
	}
end

function QUICK.dnd()
	if not dnd.known then
		return nil
	end
	return {
		id = "dnd",
		name = "Do Not Disturb",
		sub = on_off(dnd.on),
		icon = dnd.on and "notifications-disabled-symbolic" or "preferences-system-notifications-symbolic",
		on = dnd.on,
		set = dnd_set,
	}
end

function QUICK.power_profile()
	if not ppd.up then
		return nil
	end
	local p = profile_of(ppd.active)
	return {
		id = "power_profile",
		name = "Power Mode",
		sub = p.name,
		icon = p.icon,
		on = ppd.active ~= "balanced",
		set = function()
			ppd_next()
		end,
		section = "power",
	}
end

function QUICK.mic()
	local n = default_node(K.SOURCE)
	if not n then
		return nil
	end
	return {
		id = "mic",
		name = "Microphone",
		sub = n.mute and "Muted" or "On",
		icon = n.mute and "microphone-disabled-symbolic" or "audio-input-microphone-symbolic",
		on = not n.mute,
		set = function(on)
			set_mute(n, not on)
		end,
		section = "audio",
	}
end

function QUICK.airplane()
	local wifi = net.up and wifi_device() ~= nil
	if not wifi and not bt_has() then
		return nil
	end
	local on = not (wifi and net.wifi) and not bt_powered()
	return {
		id = "airplane",
		name = "Airplane Mode",
		sub = on_off(on),
		icon = on and "airplane-mode-symbolic" or "airplane-mode-disabled-symbolic",
		on = on,
		set = function(want)
			if want then
				airplane_saved = { wifi = net.wifi, bt = bt_powered() }
				if wifi and net.wifi then
					wifi_set(false)
				end
				if bt_powered() then
					bt_power(false)
				end
			else
				local s = airplane_saved or { wifi = true, bt = false }
				airplane_saved = nil
				if wifi and s.wifi ~= false then
					wifi_set(true)
				end
				if s.bt and bt_has() then
					bt_power(true)
				end
			end
		end,
	}
end

local function toggle_tile(id)
	local t = toggles[id]
	if not t or not t.kind then
		return nil
	end
	local sub = t.kind ~= "button" and on_off(t.value) or nil
	return {
		id = id,
		name = t.name,
		sub = t.error or sub,
		icon = (not t.value and t.icon_off) or t.icon,
		on = t.kind ~= "button" and t.value,
		set = function(on)
			set_toggle(t, on)
		end,
		section = t.section and SECTIONS[t.section] and t.section or nil,
	}
end

local function quick_tile(id)
	if QUICK[id] then
		return QUICK[id]()
	end
	return toggle_tile(id)
end

local function quick_ids()
	if opts.quick then
		return opts.quick
	end
	local ids = {}
	for _, id in ipairs(QUICK_DEFAULT) do
		ids[#ids + 1] = id
	end
	for _, id in ipairs(toggle_order) do
		ids[#ids + 1] = id
	end
	return ids
end

local function quick_tiles()
	local out = {}
	for _, id in ipairs(quick_ids()) do
		local q = quick_tile(id)
		if q then
			out[#out + 1] = q
		end
	end
	return out
end

-- A click on tile `q`: flip it, or open its section.
local function quick_click(q)
	if q.set then
		q.set(not q.on)
	elseif q.section then
		open_area(q.section, true)
	end
end

-- -- the panel ------------------------------------------------------------------

-- What a section does while it shows: look for networks or devices.
local function section_shown(id)
	if id == "network" then
		wifi_scan(false)
	elseif id == "bluetooth" and bt_powered() then
		bt_discover(true)
	end
end

local function set_section(id)
	if id == section then
		return
	end
	if section == "bluetooth" then
		bt_discover(false)
	end
	section = id
	if area_open then
		section_shown(id)
	end
	shell.redraw()
end

local function has_section(id)
	for _, s in ipairs(opts.sections) do
		if s == id then
			return true
		end
	end
	return false
end

-- Open the panel (at section `sec`). A click right after the panel closed
-- by a click outside (on the tile) reopens nothing, unless `force`d.
function open_area(sec, force)
	if sec == "wifi" then
		sec = "network"
	elseif sec == "sound" then
		sec = "audio"
	end
	if type(sec) == "string" and SECTIONS[sec] and has_section(sec) then
		set_section(sec)
	end
	if not has_section(section) then
		section = opts.sections[1]
	end
	if area_open then
		return
	end
	if not force and shell.now() - closed_at < 0.4 then
		return
	end
	area_open = true
	-- Old errors don't come back with it.
	net.error, bt.error = nil, nil
	shell.area.open({ key = AREA, kind = "panel" })
	section_shown(section)
	shell.redraw()
end

function close_area()
	if not area_open then
		return
	end
	area_open = false
	shell.area.close(AREA)
	bt_discover(false)
	shell.redraw()
end

-- -- trees: the popup -------------------------------------------------------------

-- A quick tile: the toggle, and a chevron to its section.
local function tile(q)
	local main = ui.button({
		key = "q:" .. q.id,
		variant = "ghost",
		selected = q.on == true,
		grow = true,
		min_height = 48,
		padding = { 6, 10 },
		on_click = function()
			quick_click(q)
		end,
		ui.icon({ q.icon, size = 18 }),
		ui.col({
			grow = true,
			gap = 1,
			ui.text({ q.name, weight = "medium", max_lines = 1 }),
			ui.text({ (q.sub and q.sub ~= "") and q.sub or " ", size = 11, opacity = 0.75, max_lines = 1 }),
		}),
	})
	if not q.section or not q.set or not has_section(q.section) then
		return ui.row({ main })
	end
	return ui.row({
		gap = 2,
		main,
		ui.button({
			key = "q:" .. q.id .. ":more",
			variant = "ghost",
			selected = q.on == true,
			min_height = 48,
			padding = { 6, 6 },
			tooltip = SECTIONS[q.section].name,
			on_click = function()
				open_area(q.section, true)
			end,
			ui.icon({ "go-next-symbolic", size = 14 }),
		}),
	})
end

-- A volume slider for node `n`, with its mute button and level.
local function volume_row(n, key, input)
	local v = level(n)
	return ui.row({
		gap = 6,
		align = "center",
		width = "100%",
		ui.button({
			key = key .. ":mute",
			icon = volume_icon(v, n.mute, input),
			tooltip = n.mute and "Unmute" or "Mute",
			on_click = function()
				set_mute(n, not n.mute)
			end,
		}),
		ui.slider({
			key = key,
			value = math.min(v, opts.max_volume),
			max = opts.max_volume,
			grow = true,
			opacity = n.mute and 0.5 or nil,
			on_change = function(x)
				set_volume(n, x)
			end,
		}),
		ui.text({ percent(v) .. "%", width = 40, align = "end", style = "muted" }),
	})
end

local function brightness_row()
	return ui.row({
		gap = 6,
		align = "center",
		width = "100%",
		-- A button without a handler: the same size as the mute button.
		ui.button({ key = "light:icon", icon = "display-brightness-symbolic" }),
		ui.slider({
			key = "light",
			value = light_level(),
			min = 0.01,
			max = 1,
			grow = true,
			on_change = light_set,
		}),
		ui.text({ percent(light_level()) .. "%", width = 40, align = "end", style = "muted" }),
	})
end

local function popup_header()
	local left
	if bat_present() then
		local text = bat_text()
		left = ui.row({
			gap = 6,
			align = "center",
			grow = true,
			ui.icon({ bat_icon(), size = 16 }),
			ui.text({ math.floor(bat.Percentage + 0.5) .. "%", weight = "medium" }),
			text ~= "" and ui.text({ text, style = "muted", size = 12, max_lines = 1 }) or nil,
		})
	else
		left = ui.text({ "Quick Settings", style = "title", grow = true })
	end
	return ui.row({
		gap = 4,
		align = "center",
		width = "100%",
		left,
		ui.button({
			key = "head:panel",
			icon = "emblem-system-symbolic",
			tooltip = "Settings",
			on_click = function()
				open_area(nil, true)
			end,
		}),
		has_section("power") and ui.button({
			key = "head:power",
			icon = "system-shutdown-symbolic",
			tooltip = "Power",
			on_click = function()
				open_area("power", true)
			end,
		}) or nil,
	})
end

function P.popup()
	local tiles = quick_tiles()
	local grid
	if #tiles > 0 then
		grid = { columns = { "1fr", "1fr" }, gap = 8, row_gap = 8 }
		for _, q in ipairs(tiles) do
			grid[#grid + 1] = tile(q)
		end
		grid = ui.grid(grid)
	end
	local out = default_node(K.SINK)
	return ui.col({
		padding = 14,
		gap = 12,
		width = 360,
		popup_header(),
		grid,
		(out or light.device) and ui.col({
			gap = 4,
			out and volume_row(out, "vol", false) or nil,
			light.device and brightness_row() or nil,
		}) or nil,
	})
end

function P.on_open()
	for _, t in pairs(toggles) do
		refresh_toggle(t)
	end
	if light.device and shell.now() - light.set_at > 1 then
		light.raw = light_number("brightness") or light.raw
	end
	shell.redraw()
end

-- -- trees: the tile and the label ------------------------------------------------

-- The tile is a small copy of the panel: the network, Bluetooth and the
-- battery drawn to their levels, and under them the volume and
-- brightness bars. When a level changes, it slides there; while Wi-Fi
-- connects or Bluetooth looks for devices, they pulse. Its glyphs are
-- drawn on a 24 by 24 grid. (One table: a chunk has at most 200 locals.)
--
-- The canvas keeps one key, so the dock shows its old frames while it
-- paints new ones (a new key would show nothing meanwhile: a flicker).
-- A slide eases `t` from where it is (`t0`) to the end farther from it
-- (`target`, 0 or 1), and the frames map that stretch
-- onto the levels `from` to `to`. Eased in and out, its first moments,
-- still on the old frames, barely move.
local Tile = {
	RED = "#e01b24",
	ORANGE = "#ff7800",
	GREEN = "#2ec27e",
	KEY = "control:tile",
	SLIDE = 0.35, -- seconds
	FRAMES = 40,
	LEVELS = { "vol", "light", "bat", "signal" },
	key = nil, -- the levels, as text, to notice a change
	from = nil,
	to = nil,
	t0 = 0,
	target = 1,
	at = 0,
}

-- What the tile shows; `levels` are 0 to 1.
function Tile.state()
	local s = { net = net_status() }
	if bt_has() then
		s.bt = { on = bt_powered(), devices = #bt_connected(), searching = bt_searching() }
	end
	s.airplane = s.net and s.net.kind == "off" and not (s.bt and s.bt.on)
	local out = default_node(K.SINK)
	s.mute = out and out.mute
	if bat_present() then
		s.charging = bat.State == K.CHARGING
		s.full = bat.State == K.FULL
	end
	s.levels = {
		vol = out and clamp(level(out) / opts.max_volume, 0, 1) or nil,
		light = light.device and light_level() or nil,
		bat = bat_present() and clamp(bat.Percentage / 100, 0, 1) or nil,
		signal = s.net and s.net.strength and clamp(s.net.strength / 100, 0, 1) or nil,
	}
	s.pulse = (s.net and s.net.kind == "connecting") or (s.bt and s.bt.on and s.bt.searching) or false
	return s
end

function Tile.mix(a, b, p)
	if a == nil or b == nil then
		return b
	end
	return a + (b - a) * p
end

-- The levels `from` to `to` at `p` (0 to 1).
function Tile.between(from, to, p)
	local out = {}
	for _, k in ipairs(Tile.LEVELS) do
		out[k] = Tile.mix(from[k], to[k], p)
	end
	return out
end

-- The dock's `in-out` easing.
function Tile.ease(p)
	p = clamp(p, 0, 1)
	if p < 0.5 then
		return 4 * p * p * p
	end
	local q = -2 * p + 2
	return 1 - q * q * q / 2
end

-- The levels the frame at `t` shows.
function Tile.levels_at(t)
	local span = Tile.target - Tile.t0
	local p = span == 0 and 1 or clamp((t - Tile.t0) / span, 0, 1)
	return Tile.between(Tile.from, Tile.to, p)
end

-- The `t` the dock shows now, as near as we can tell.
function Tile.shown()
	local p = (shell.now() - Tile.at) / Tile.SLIDE
	return Tile.t0 + (Tile.target - Tile.t0) * Tile.ease(p)
end

-- A new slide, from where the tile is, when `levels` changed.
function Tile.track(levels)
	local parts = {}
	for _, k in ipairs(Tile.LEVELS) do
		parts[#parts + 1] = levels[k] and tostring(math.floor(levels[k] * 1000 + 0.5)) or "-"
	end
	local key = table.concat(parts, ":")
	if key == Tile.key then
		return
	end
	Tile.key = key
	if not Tile.to then
		-- The first: shown at once, at rest.
		Tile.from, Tile.to, Tile.t0, Tile.target = levels, levels, 0, 1
		return
	end
	local t = Tile.shown()
	Tile.from = Tile.levels_at(t)
	Tile.to, Tile.t0, Tile.at = levels, t, shell.now()
	Tile.target = t < 0.5 and 1 or 0
end

-- Draw `fn(c)` on the 24 grid, `size` square, centred at (`cx`, `cy`).
function Tile.place(c, cx, cy, size, fn)
	c:save()
	c:translate(cx - size / 2, cy - size / 2)
	c:scale(size / 24)
	fn(c)
	c:restore()
end

-- A slash across a glyph that is off.
function Tile.slash(c)
	c:line({ x1 = 4, y1 = 4, x2 = 20, y2 = 20, stroke = theme.surface, width = 5, cap = "round" })
	c:line({ x1 = 4, y1 = 4, x2 = 20, y2 = 20, stroke = theme.muted, width = 2.4, cap = "round" })
end

-- Wi-Fi: the arcs lit to the signal; while connecting (`pulse`), lit
-- in turn.
function Tile.wifi(c, kind, signal, pulse)
	local lit = 0
	if kind == "wifi" then
		signal = signal or 0
		lit = signal >= 0.8 and 3 or signal >= 0.55 and 2 or signal >= 0.3 and 1 or 0
	elseif kind == "connecting" and pulse then
		lit = math.floor(pulse * 4) % 4
	end
	local on = kind == "wifi" or kind == "connecting"
	local ink = kind == "connecting" and theme.accent or theme.text
	for i = 1, 3 do
		c:arc({
			x = 12,
			y = 19,
			r = 1 + 5 * i,
			from = -3 * math.pi / 4,
			to = -math.pi / 4,
			stroke = i <= lit and ink or theme.track,
			width = 2.6,
			cap = "round",
		})
	end
	c:circle({ x = 12, y = 19, r = 2.2, fill = on and ink or theme.muted })
	if kind == "off" then
		Tile.slash(c)
	end
end

-- A wired network: a box above two, joined.
function Tile.wired(c, plugged)
	local ink = plugged and theme.text or theme.muted
	c:rect({ x = 8.5, y = 2.5, w = 7, h = 6, radius = 1.5, fill = ink })
	c:path({ d = "M 12 8.5 L 12 12.5 M 5 16 L 5 12.5 L 19 12.5 L 19 16", stroke = ink, width = 2, cap = "round" })
	c:rect({ x = 1.5, y = 15.5, w = 7, h = 6, radius = 1.5, fill = ink })
	c:rect({ x = 15.5, y = 15.5, w = 7, h = 6, radius = 1.5, fill = ink })
	if not plugged then
		Tile.slash(c)
	end
end

function Tile.plane(c)
	c:path({
		d = "M 21 16 L 21 14 L 13 9 L 13 3.5 Q 11.5 0.5 10 3.5 L 10 9 L 2 14 L 2 16 L 10 13.5 L 10 19 "
			.. "L 8 20.5 L 8 22 L 11.5 21 L 15 22 L 15 20.5 L 13 19 L 13 13.5 Z",
		fill = theme.accent,
	})
end

-- Bluetooth: the rune, with a dot for each connected device; while
-- looking for devices (`pulse`), three dots lit in turn.
function Tile.bluetooth(c, b, pulse)
	local ink = b.on and theme.text or theme.muted
	c:path({ d = "M 4 7.5 L 14 16.5 L 9 21 L 9 3 L 14 7.5 L 4 16.5", stroke = ink, width = 2.2, cap = "round" })
	if not b.on then
		Tile.slash(c)
		return
	end
	local n = math.min(b.devices, 3)
	local lit
	if b.searching and pulse then
		n, lit = 3, math.floor(pulse * 3) % 3 + 1
	end
	for i = 1, n do
		local on = lit == nil or lit == i
		c:circle({ x = 20.5, y = 12 + (i - (n + 1) / 2) * 6, r = 1.9, fill = on and theme.accent or theme.track })
	end
end

-- The battery, filled to `v`: green charging or full, orange when low,
-- red when nearly empty; a bolt while charging.
function Tile.battery(c, v, s)
	local ink, fill = theme.text, theme.text
	if s.charging or s.full then
		fill = Tile.GREEN
	elseif v <= 0.15 then
		ink, fill = Tile.RED, Tile.RED
	elseif v <= 0.3 then
		fill = Tile.ORANGE
	end
	c:rect({ x = 1.5, y = 6.5, w = 19, h = 11, radius = 3, stroke = ink, width = 1.8 })
	c:rect({ x = 21, y = 9.5, w = 2, h = 5, radius = 1, fill = ink })
	if v > 0 then
		c:rect({ x = 3.3, y = 8.3, w = math.max(1.5, 15.4 * v), h = 7.4, radius = 1.4, fill = fill })
	end
	if s.charging then
		c:path({
			d = "M 13 3.5 L 7 13 L 11 13 L 9.5 20.5 L 15.5 11 L 11.5 11 Z",
			fill = theme.text,
			stroke = theme.surface,
			width = 1.2,
		})
	end
end

function Tile.speaker(c, muted, ink)
	c:path({ d = "M 2 9 L 6 9 L 11 4.5 L 11 19.5 L 6 15 L 2 15 Z", fill = ink })
	if muted then
		c:path({ d = "M 15 9 L 21 15 M 21 9 L 15 15", stroke = ink, width = 2, cap = "round" })
	else
		for _, r in ipairs({ 5, 9.5 }) do
			c:arc({
				x = 12,
				y = 12,
				r = r,
				from = -math.pi / 4,
				to = math.pi / 4,
				stroke = ink,
				width = 2,
				cap = "round",
			})
		end
	end
end

function Tile.sun(c, _, ink)
	c:circle({ x = 12, y = 12, r = 4.5, fill = ink })
	for i = 0, 7 do
		local a = i * math.pi / 4
		local x, y = math.cos(a), math.sin(a)
		c:line({
			x1 = 12 + 7.5 * x,
			y1 = 12 + 7.5 * y,
			x2 = 12 + 10.5 * x,
			y2 = 12 + 10.5 * y,
			stroke = ink,
			width = 2,
			cap = "round",
		})
	end
end

-- A level bar from `x0` to `x1`, `h` high, centred at height `y`: a
-- capsule filled from the left to `v`, with `glyph(c, dim, ink)` in the
-- fill's round start and a faint sheen along its top.
function Tile.bar(c, x0, x1, y, h, v, glyph, dim)
	local top, r = y - h / 2, h / 2
	c:rect({ x = x0, y = top, w = x1 - x0, h = h, radius = r, fill = theme.track })
	local fw = h + (x1 - x0 - h) * clamp(v, 0, 1)
	c:rect({ x = x0, y = top, w = fw, h = h, radius = r, fill = dim and theme.muted or theme.accent })
	if fw > h + 2 then
		c:rect({
			x = x0 + r * 0.6,
			y = top + h * 0.12,
			w = fw - r * 1.2,
			h = h * 0.32,
			radius = h * 0.16,
			fill = "#ffffff26",
		})
	end
	Tile.place(c, x0 + r, y, h * 0.8, function(g)
		glyph(g, dim, dim and theme.surface or theme.accent_text)
	end)
end

-- `draw(c, t)` of the tile `w` wide in state `s`: `t` slides the levels
-- (see `Tile.levels_at`), or with `s.pulse` it is the pulse.
function Tile.draw(s, w, wide)
	return function(c, t)
		local pulse = s.pulse and t or nil
		local v = s.pulse and s.levels or Tile.levels_at(t or Tile.target)
		local g = {}
		if s.airplane then
			g[#g + 1] = Tile.plane
		elseif s.net then
			local kind = s.net.kind
			if kind == "wired" or kind == "unplugged" then
				g[#g + 1] = function(cc)
					Tile.wired(cc, kind == "wired")
				end
			else
				g[#g + 1] = function(cc)
					Tile.wifi(cc, kind, v.signal, pulse)
				end
			end
		end
		if s.bt then
			g[#g + 1] = function(cc)
				Tile.bluetooth(cc, s.bt, pulse)
			end
		end
		if v.bat then
			g[#g + 1] = function(cc)
				Tile.battery(cc, v.bat, s)
			end
		end
		local bars = {}
		if v.vol then
			bars[#bars + 1] = { v.vol, Tile.speaker, s.mute }
		end
		if v.light then
			bars[#bars + 1] = { v.light, Tile.sun, false }
		end

		c:rect({ x = 4, y = 4, w = w - 8, h = 92, radius = 24, fill = theme.surface, stroke = theme.border })
		if #g == 0 and #bars == 0 then
			c:image({ icon = "emblem-system-symbolic", x = 28, y = 28, w = 44, h = 44 })
			return
		end
		local function row(x0, x1, y, size, gap)
			for i, fn in ipairs(g) do
				Tile.place(c, (x0 + x1) / 2 + (i - (#g + 1) / 2) * (size + gap), y, size, fn)
			end
		end
		local function stack(ys, h)
			for i, b in ipairs(bars) do
				Tile.bar(c, 14, w - 14, ys[i], h, b[1], b[2], b[3])
			end
		end
		local two = #bars == 2
		-- The glyphs in a row; the level bars under them, as wide as the tile.
		if #bars == 0 then
			row(4, w - 4, 50, 30, wide and 10 or 4)
		elseif #g == 0 then
			stack(two and { 39, 61 } or { 50 }, two and 14 or 17)
		else
			row(4, w - 4, two and 33 or 38, 24, wide and 10 or 2)
			stack(two and { 63, 79 } or { 70 }, two and 11 or 13)
		end
	end
end

function P.icon(t)
	local s = Tile.state()
	Tile.track(s.levels)
	local wide = t.axis == "horizontal" and t.span ~= "normal" and t.h > 0
	local w = wide and math.floor(100 * t.w / t.h + 0.5) or 100
	if s.pulse then
		-- No slide while pulsing; the levels are where they are going.
		Tile.from, Tile.t0 = Tile.to, 1 - Tile.target
		return ui.canvas({
			viewbox = { w, 100 },
			key = Tile.KEY,
			frames = 24,
			loop = 1.2,
			draw = Tile.draw(s, w, wide),
		})
	end
	-- Always animated, so it stays on its own layer and keeps its frames
	-- between slides.
	return ui.canvas({
		viewbox = { w, 100 },
		key = Tile.KEY,
		frames = Tile.FRAMES,
		value = Tile.target,
		transition = math.floor(Tile.SLIDE * 1000),
		easing = "in-out",
		draw = Tile.draw(s, w, wide),
	})
end

function P.label()
	local parts = {}
	local s = net_status()
	if s then
		parts[#parts + 1] = s.text == "Off" and "Wi-Fi off" or s.text
	end
	local out = default_node(K.SINK)
	if out then
		parts[#parts + 1] = out.mute and "Muted" or ("Volume " .. percent(level(out)) .. "%")
	end
	if bat_present() then
		parts[#parts + 1] = "Battery " .. math.floor(bat.Percentage + 0.5) .. "%"
	end
	return #parts > 0 and table.concat(parts, " · ") or "Control Center"
end

-- -- trees: the panel's sections ------------------------------------------------

local function muted(text)
	return ui.text({ text, style = "muted" })
end

local function heading(text)
	return ui.text({ text, weight = "bold", size = 13 })
end

local function error_text(text)
	return ui.text({ text, color = "#e01b24", size = 12 })
end

-- A section's title, with its controls at the end.
local function title_row(text, ...)
	local row = { gap = 8, align = "center", width = "100%", ui.text({ text, style = "title", grow = true }) }
	for i = 1, select("#", ...) do
		local v = select(i, ...)
		if v then
			row[#row + 1] = v
		end
	end
	return ui.row(row)
end

local function settings_button(key, label, argv)
	if not argv then
		return nil
	end
	return ui.row({
		justify = "end",
		width = "100%",
		ui.button({
			key = key,
			variant = "ghost",
			label = label,
			on_click = function()
				close_area()
				run(argv)
			end,
		}),
	})
end

-- The "more" button that shows and hides a row's actions.
local function more_button(key, open, on_click)
	return ui.button({
		key = key,
		icon = open and "pan-up-symbolic" or "view-more-symbolic",
		tooltip = open and "Less" or "More",
		on_click = on_click,
	})
end

local function network_row(n)
	local k = "w:" .. n.ssid
	local open = net.expanded == n.ssid
	local status = n.active and "Connected" or n.connecting and "Connecting…" or n.known and "Saved" or nil
	local function expand()
		net.expanded = (not open) and n.ssid or nil
		if open and net.ask == n.ssid then
			net.ask = nil
		end
		shell.redraw()
	end
	local col = {
		gap = 6,
		width = "100%",
		ui.row({
			gap = 4,
			width = "100%",
			ui.button({
				key = k,
				grow = true,
				reveal = open,
				on_click = function()
					if n.active or n.connecting then
						expand()
					else
						wifi_connect(n)
					end
				end,
				ui.icon({ signal_icon(n.strength), size = 16 }),
				ui.text({ n.ssid, grow = true, max_lines = 1 }),
				status and ui.text({ status, style = "muted", size = 12 }) or nil,
				n.secure and ui.icon({ "network-wireless-encrypted-symbolic", size = 14, opacity = 0.6 }) or nil,
				n.active and ui.icon({ "object-select-symbolic", size = 16, color = theme.accent }) or nil,
			}),
			(n.known or n.active or open) and more_button(k .. ":more", open, expand) or nil,
		}),
	}
	if open and net.ask == n.ssid then
		local function submit()
			wifi_submit(n, net.draft)
		end
		col[#col + 1] = ui.row({
			gap = 6,
			width = "100%",
			ui.input({
				key = k .. ":password",
				value = net.draft,
				placeholder = "Password",
				secret = not net.reveal,
				autofocus = true,
				grow = true,
				on_change = function(s)
					net.draft = s
				end,
				on_submit = function(s)
					net.draft = s
					submit()
				end,
			}),
			ui.button({
				key = k .. ":reveal",
				icon = net.reveal and "view-conceal-symbolic" or "view-reveal-symbolic",
				tooltip = net.reveal and "Hide" or "Show",
				on_click = function()
					net.reveal = not net.reveal
					shell.redraw()
				end,
			}),
			ui.button({ key = k .. ":join", label = "Connect", variant = "filled", on_click = submit }),
		})
	elseif open then
		local actions = { gap = 8, justify = "end", width = "100%" }
		if n.active or n.connecting then
			actions[#actions + 1] = ui.button({
				key = k .. ":off",
				label = n.active and "Disconnect" or "Stop",
				variant = "ghost",
				on_click = wifi_disconnect,
			})
		elseif n.known then
			actions[#actions + 1] = ui.button({
				key = k .. ":on",
				label = "Connect",
				variant = "ghost",
				on_click = function()
					wifi_connect(n)
				end,
			})
		end
		if n.known then
			actions[#actions + 1] = ui.button({
				key = k .. ":forget",
				label = "Forget",
				variant = "ghost",
				on_click = function()
					wifi_forget(n.ssid)
				end,
			})
		end
		col[#col + 1] = ui.row(actions)
	end
	if net.error and net.error.ssid == n.ssid then
		col[#col + 1] = error_text(net.error.text)
	end
	return ui.col(col)
end

K.WIRED_STATES = {
	[K.ST_ACTIVATED] = "Connected",
	[K.ST_UNAVAILABLE] = "Cable unplugged",
	[K.ST_DISCONNECTED] = "Disconnected",
}

-- A fixed-height scrolling list, so the area keeps its size as the
-- networks or devices come and go.
K.LIST_HEIGHT = 280

local function list_box(key, rows)
	rows.gap, rows.width = rows.gap or 2, "100%"
	return ui.scroll({ key = key, height = K.LIST_HEIGHT, width = "100%", ui.col(rows) })
end

local function network_body()
	if not net.up then
		return { title_row("Network"), muted("NetworkManager isn't running.") }
	end
	local list, d = networks()
	local scanning = d and net.wifi and shell.now() - net.scan_at < 4
	local out = {
		title_row("Wi-Fi", d and net.wifi and net.hw and ui.button({
			key = "wifi:scan",
			icon = "view-refresh-symbolic",
			tooltip = "Look for networks",
			enabled = not scanning,
			on_click = function()
				wifi_scan(true)
				shell.redraw()
				shell.timer(4100, shell.redraw)
			end,
		}), d and ui.toggle({ key = "wifi:on", value = net.wifi and net.hw, enabled = net.hw, on_change = wifi_set })),
	}
	if not d then
		out[#out + 1] = muted("No Wi-Fi adapter.")
	elseif not net.hw then
		out[#out + 1] = muted("Wi-Fi is turned off by a switch or key.")
	elseif not net.wifi then
		out[#out + 1] = muted("Wi-Fi is off.")
	elseif #list == 0 then
		out[#out + 1] = list_box("wifi:list", { muted("Looking for networks…") })
	else
		local rows = {}
		for i, n in ipairs(list) do
			if i > 40 then
				break
			end
			rows[#rows + 1] = network_row(n)
		end
		out[#out + 1] = list_box("wifi:list", rows)
	end
	if net.error and not net.error.ssid then
		out[#out + 1] = error_text(net.error.text)
	end
	-- Wired.
	local wired = {}
	for _, dev in pairs(net.devices) do
		if dev.type == K.DEV_ETHERNET then
			wired[#wired + 1] = dev
		end
	end
	table.sort(wired, function(a, b)
		return (a.iface or "") < (b.iface or "")
	end)
	if #wired > 0 then
		out[#out + 1] = heading("Wired")
		for _, dev in ipairs(wired) do
			local st = dev.state or 0
			local text = K.WIRED_STATES[st]
				or (st > K.ST_DISCONNECTED and st < K.ST_ACTIVATED and "Connecting…")
				or "Unavailable"
			out[#out + 1] = ui.row({
				gap = 8,
				align = "center",
				width = "100%",
				padding = { 0, 8 },
				ui.icon({
					st == K.ST_ACTIVATED and "network-wired-symbolic" or "network-wired-disconnected-symbolic",
					size = 16,
				}),
				ui.text({ dev.iface or "Ethernet", grow = true }),
				muted(text),
			})
		end
	end
	-- VPN.
	local vs = vpns()
	if #vs > 0 then
		out[#out + 1] = heading("VPN")
		for _, v in ipairs(vs) do
			local on = v.active ~= nil
			local up = on and v.active.state == K.ACTIVE_ACTIVATED
			out[#out + 1] = ui.row({
				gap = 8,
				align = "center",
				width = "100%",
				padding = { 0, 8 },
				ui.icon({ up and "network-vpn-symbolic" or "network-vpn-disconnected-symbolic", size = 16 }),
				ui.text({ v.conn.id, grow = true, max_lines = 1 }),
				on and not up and muted("Connecting…") or nil,
				ui.toggle({
					key = "vpn:" .. v.conn.uuid,
					value = on,
					on_change = function(want)
						vpn_set(v, want)
					end,
				}),
			})
		end
	end
	out[#out + 1] = settings_button("net:settings", "Network Settings", opts.network_settings)
	return out
end

local function device_row(d)
	local k = "bt:" .. d.path
	local open = bt.expanded == d.path
	local sub = bt.busy[d.path] or (d.Connected and "Connected") or (d.Paired and "Not connected") or nil
	if d.Connected and d.Battery then
		sub = sub .. " · " .. d.Battery .. "%"
	end
	local col = {
		gap = 6,
		width = "100%",
		ui.row({
			gap = 4,
			width = "100%",
			ui.button({
				key = k,
				grow = true,
				reveal = open,
				on_click = function()
					bt_click(d)
				end,
				ui.icon({ K.BT_ICONS[d.Icon or ""] or "bluetooth-symbolic", size = 16 }),
				ui.col({
					grow = true,
					gap = 1,
					ui.text({ bt_name(d), max_lines = 1 }),
					sub and ui.text({ sub, style = "muted", size = 12 }) or nil,
				}),
				d.Connected and ui.icon({ "object-select-symbolic", size = 16, color = theme.accent }) or nil,
			}),
			d.Paired and more_button(k .. ":more", open, function()
				bt.expanded = (not open) and d.path or nil
				shell.redraw()
			end) or nil,
		}),
	}
	if open then
		col[#col + 1] = ui.row({
			gap = 8,
			justify = "end",
			width = "100%",
			ui.button({
				key = k .. ":conn",
				label = d.Connected and "Disconnect" or "Connect",
				variant = "ghost",
				enabled = not bt.busy[d.path],
				on_click = function()
					if d.Connected then
						bt_disconnect(d)
					else
						bt_connect(d)
					end
				end,
			}),
			ui.button({
				key = k .. ":forget",
				label = "Forget",
				variant = "ghost",
				on_click = function()
					bt_forget(d)
				end,
			}),
		})
	end
	if bt.error and bt.error.path == d.path then
		col[#col + 1] = error_text(bt.error.text)
	end
	return ui.col(col)
end

local function bluetooth_body()
	if not bt_has() then
		return {
			title_row("Bluetooth"),
			muted(bt.up and "No Bluetooth adapter." or "Bluetooth isn't running."),
		}
	end
	local on = bt_powered()
	local searching = bt_searching()
	local out = {
		title_row(
			"Bluetooth",
			on
				and (
					searching and muted("Searching…")
					or ui.button({
						key = "bt:scan",
						icon = "view-refresh-symbolic",
						tooltip = "Look for devices",
						on_click = function()
							bt_discover(true)
						end,
					})
				),
			ui.toggle({
				key = "bt:on",
				value = on,
				on_change = function(want)
					bt_power(want)
					if want and area_open and section == "bluetooth" then
						shell.timer(1500, function()
							bt_discover(true)
						end)
					end
				end,
			})
		),
	}
	if not on then
		out[#out + 1] = muted("Bluetooth is off.")
	else
		local paired, nearby = bt_lists()
		local list = { gap = 12 }
		if #paired > 0 then
			list[#list + 1] = heading("Devices")
			local rows = { gap = 2, width = "100%" }
			for _, d in ipairs(paired) do
				rows[#rows + 1] = device_row(d)
			end
			list[#list + 1] = ui.col(rows)
		end
		list[#list + 1] = heading("Nearby")
		if #nearby == 0 then
			list[#list + 1] = muted(searching and "Looking for devices…" or "No devices found.")
		else
			local rows = { gap = 2, width = "100%" }
			for i, d in ipairs(nearby) do
				if i > 30 then
					break
				end
				rows[#rows + 1] = device_row(d)
			end
			list[#list + 1] = ui.col(rows)
		end
		out[#out + 1] = list_box("bt:list", list)
	end
	if bt.error and not bt.error.path then
		out[#out + 1] = error_text(bt.error.text)
	end
	out[#out + 1] = settings_button("bt:settings", "Bluetooth Settings", opts.bluetooth_settings)
	return out
end

-- The devices of `class` to choose the default from (when there are
-- several).
local function device_choices(class, out)
	local list = audio_list(class)
	if #list < 2 then
		return
	end
	local cur = default_node(class)
	local rows = { gap = 2, width = "100%" }
	for _, n in ipairs(list) do
		local is = cur ~= nil and cur.node == n.node
		rows[#rows + 1] = ui.button({
			key = "dev:" .. n.node,
			width = "100%",
			on_click = function()
				set_default(n)
			end,
			ui.icon({ device_icon(n), size = 16 }),
			ui.text({ n.desc or n.name or ("Node " .. n.node), grow = true, max_lines = 1 }),
			is and ui.icon({ "object-select-symbolic", size = 16, color = theme.accent }) or nil,
		})
	end
	out[#out + 1] = ui.col(rows)
end

local function audio_body()
	if not audio.up then
		return { title_row("Sound"), muted("PipeWire isn't running, or pw-dump or jq is missing.") }
	end
	local out = { title_row("Sound") }
	local sink, source = default_node(K.SINK), default_node(K.SOURCE)
	out[#out + 1] = heading("Output")
	if sink then
		out[#out + 1] = volume_row(sink, "a:out", false)
	else
		out[#out + 1] = muted("No output device.")
	end
	device_choices(K.SINK, out)
	out[#out + 1] = heading("Input")
	if source then
		out[#out + 1] = volume_row(source, "a:in", true)
	else
		out[#out + 1] = muted("No input device.")
	end
	device_choices(K.SOURCE, out)
	local streams = audio_list(K.STREAM)
	if #streams > 0 then
		out[#out + 1] = heading("Applications")
		for _, n in ipairs(streams) do
			local name = n.app or n.binary or n.name or "Application"
			out[#out + 1] = ui.col({
				gap = 2,
				width = "100%",
				ui.row({
					gap = 8,
					align = "center",
					width = "100%",
					padding = { 0, 8 },
					ui.icon({ n.icon or n.binary or "audio-x-generic-symbolic", size = 18 }),
					ui.text({ name, weight = "medium", max_lines = 1 }),
					n.media
							and n.media ~= ""
							and n.media ~= name
							and ui.text({ n.media, style = "muted", size = 12, max_lines = 1, grow = true })
						or nil,
				}),
				volume_row(n, "a:s" .. n.node, false),
			})
		end
	end
	out[#out + 1] = settings_button("a:settings", "Sound Settings", opts.audio_settings)
	return out
end

local function power_body()
	local out = { title_row("Power") }
	if bat_present() then
		local pct = bat.Percentage or 0
		out[#out + 1] = ui.box({
			variant = "card",
			width = "100%",
			ui.col({
				gap = 8,
				ui.row({
					gap = 8,
					align = "center",
					ui.icon({ bat_icon(), size = 20 }),
					ui.text({ "Battery " .. math.floor(pct + 0.5) .. "%", weight = "medium", grow = true }),
					muted(bat_text()),
				}),
				ui.progress({ key = "bat", value = pct / 100 }),
			}),
		})
	end
	if ppd.up then
		out[#out + 1] = heading("Power Mode")
		local row = { gap = 8, width = "100%" }
		for _, p in ipairs(ppd_profiles()) do
			row[#row + 1] = ui.button({
				key = "ppd:" .. p.id,
				icon = p.icon,
				label = p.name,
				variant = "ghost",
				selected = ppd.active == p.id,
				grow = true,
				on_click = function()
					ppd_set(p.id)
				end,
			})
		end
		out[#out + 1] = ui.row(row)
	end
	out[#out + 1] = heading("Session")
	local grid = { columns = { "1fr", "1fr", "1fr" }, gap = 8, row_gap = 8 }
	for _, a in ipairs(SESSION_ACTIONS) do
		local armed = confirming == a.id
		grid[#grid + 1] = ui.button({
			key = "s:" .. a.id,
			variant = "ghost",
			selected = armed,
			min_height = 64,
			tooltip = a.confirm and opts.confirm and not armed and "Click twice" or nil,
			on_click = function()
				session_click(a)
			end,
			ui.col({
				gap = 6,
				align = "center",
				ui.icon({ a.icon, size = 20 }),
				ui.text({ armed and (a.name .. "?") or a.name, size = 12 }),
			}),
		})
	end
	out[#out + 1] = ui.grid(grid)
	return out
end

local BODIES = {
	network = network_body,
	bluetooth = bluetooth_body,
	audio = audio_body,
	power = power_body,
}

function P.area(key)
	if key ~= AREA then
		return nil
	end
	local tabs = { gap = 4, width = 160 }
	for _, id in ipairs(opts.sections) do
		local s = SECTIONS[id]
		tabs[#tabs + 1] = ui.button({
			key = "tab:" .. id,
			icon = s.icon,
			label = s.name,
			selected = section == id,
			width = "100%",
			on_click = function()
				set_section(id)
			end,
			ui.spacer({}),
		})
	end
	local body = BODIES[section]()
	local head = table.remove(body, 1)
	body.gap, body.width = 12, "100%"
	return ui.row({
		gap = 16,
		align = "start",
		width = 640,
		ui.col(tabs),
		ui.col({
			grow = true,
			gap = 12,
			head,
			ui.scroll({ key = "scroll:" .. section, max_height = 460, ui.col(body) }),
		}),
	})
end

function P.on_area_closed(key)
	if key == AREA then
		area_open = false
		closed_at = shell.now()
		bt_discover(false)
		shell.redraw()
	end
end

-- -- hooks ------------------------------------------------------------------------

function P.on_click(button)
	if button == "middle" then
		local out = default_node(K.SINK)
		if out then
			set_mute(out, not out.mute)
		end
	elseif area_open then
		close_area()
	else
		open_area(nil, false)
	end
end

-- "on", true and the like: true; "off", false: false; else nil.
local function wanted(v)
	if v == true or v == "on" or v == "true" or v == 1 then
		return true
	elseif v == false or v == "off" or v == "false" or v == 0 then
		return false
	end
end

local function trim(v)
	if type(v) == "string" then
		v = v:match("^%s*(.-)%s*$")
		return v ~= "" and v or nil
	end
	return v
end

function P.on_message(msg, reply)
	local p = trim(msg.payload)
	local out
	if msg.topic == "notifications.dnd.changed" then
		dnd.known, dnd.on = true, p == "on"
		shell.redraw()
	elseif msg.topic == "control.toggle" then
		local sec = type(p) == "table" and p.section or p
		if area_open and (sec == nil or sec == section) then
			close_area()
		else
			open_area(sec, true)
		end
		out = area_open and "open" or "closed"
	elseif msg.topic == "control.open" then
		open_area(type(p) == "table" and p.section or p, true)
		out = area_open and "open" or "closed"
	elseif msg.topic == "control.close" then
		close_area()
		out = "closed"
	elseif msg.topic == "control.quick" then
		local id, want = p, nil
		if type(p) == "table" then
			id, want = p.id, wanted(p.on)
		elseif type(p) == "string" then
			-- "wifi" or "wifi on"
			local a, b = p:match("^(%S+)%s+(%S+)$")
			if a then
				id, want = a, wanted(b)
			end
		end
		local q = type(id) == "string" and quick_tile(id)
		if not q then
			if reply then
				reply(nil, { exit = 1, stderr = "no quick toggle " .. tostring(id) .. " here" })
			end
			return
		end
		if q.set then
			if want == nil then
				want = not q.on
			end
			if want ~= q.on or q.on == nil then
				q.set(want)
			end
			out = want and "on" or "off"
		else
			quick_click(q)
		end
	end
	if reply then
		reply(out)
	end
end

function P.setup(o)
	if type(o.quick) == "table" then
		local ids = {}
		for _, id in ipairs(o.quick) do
			if type(id) == "string" then
				ids[#ids + 1] = id
			end
		end
		opts.quick = ids
	end
	if type(o.sections) == "table" then
		local ids = {}
		for _, id in ipairs(o.sections) do
			if SECTIONS[id] then
				ids[#ids + 1] = id
			else
				print("sections: no section " .. tostring(id))
			end
		end
		if #ids > 0 then
			opts.sections = ids
		end
	end
	section = opts.sections[1]
	if type(o.max_volume) == "number" then
		opts.max_volume = clamp(o.max_volume, 0.1, 1.5)
	end
	if type(o.confirm) == "boolean" then
		opts.confirm = o.confirm
	end
	for _, k in ipairs({ "network_settings", "bluetooth_settings", "audio_settings" }) do
		if o[k] == false then
			opts[k] = nil
		elseif o[k] ~= nil then
			opts[k] = argv_opt(o[k]) or opts[k]
		end
	end
	for _, a in ipairs(SESSION_ACTIONS) do
		opts.commands[a.id] = argv_opt(o[a.id])
	end
	local span = (o.span == "wide" or o.span == "extra-wide") and o.span or "normal"
	shell.span({ horizontal = span, vertical = "normal" })

	system, session = shell.dbus.system(), shell.dbus.session()
	nm_start()
	bt_start()
	ppd_start()
	bat_start()
	light_start(o.brightness)
	if o.sound ~= false then
		audio_start()
	end
	toggles_setup(o.toggles)
	dnd_query(0)
end

return P
