-- tray.match: which tray item is an app's.
--
--   local match = require("tray.match")
--   local it = match.find(items, shell.app, pattern)
--
-- The first that holds, case and punctuation ignored, against the app's
-- `id`, `desktop`, `wm_class` and `name` (and a reverse-DNS name's last
-- part, so `org.keepassxc.KeePassXC` is also `keepassxc`):
--
--   1. `pattern` (the `item` option) on the item's `Id`: the whole of it,
--      or with a trailing `*` its start
--   2. the item's `Id`, then its `Title` (Electron's `Id` is
--      `chrome_status_icon_1`, its `Title` the app's name)
--   3. the item's process's systemd scope, from `/proc/<pid>/cgroup`
--      (`app-<desktop-id>-….scope`, `app-flatpak-<id>-….scope`)
--   4. its process's name, `/proc/<pid>/comm`

local M = {}

local function norm(s)
	if type(s) ~= "string" then
		return ""
	end
	return (s:lower():gsub("[^%w\128-\255]", ""))
end

-- The app's names, normalized, as a set.
function M.names(app)
	local out = {}
	if type(app) ~= "table" then
		return out
	end
	for _, k in ipairs({ "id", "desktop", "wm_class", "name" }) do
		local v = app[k]
		if type(v) == "string" and v ~= "" then
			local n = norm(v)
			if n ~= "" then
				out[n] = true
			end
			-- A reverse-DNS name's last part.
			local last = v:match("^[%w_-]+%.[%w_.-]+%.([%w_-]+)$")
			if last and norm(last) ~= "" then
				out[norm(last)] = true
			end
		end
	end
	return out
end

-- Whether `id` matches `pattern`: whole, or with a trailing `*` its start.
function M.pattern(pattern, id)
	if type(pattern) ~= "string" or type(id) ~= "string" then
		return false
	end
	pattern, id = pattern:lower(), id:lower()
	if pattern:sub(-1) == "*" then
		return id:sub(1, #pattern - 1) == pattern:sub(1, -2)
	end
	return id == pattern
end

-- What is known of a process, by pid: its scope's app and its name.
local procs = {}

local function unescape(s)
	return (s:gsub("\\x(%x%x)", function(h)
		return string.char(tonumber(h, 16))
	end))
end

-- The candidates for an app's desktop ID in a scope or service unit's
-- name (`app-gnome-org.gnome.Nautilus-1234.scope`,
-- `app-flatpak-org.mozilla.firefox-5678.scope`,
-- `app-org.kde.konsole@a1b2.service`): every tail of its dash-separated
-- parts, as launchers put their own name first.
function M.scope_names(cgroup)
	local out = {}
	if type(cgroup) ~= "string" then
		return out
	end
	for unit in cgroup:gmatch("/(app%-[^/\n]+)") do
		local rest = unit:match("^app%-(.+)%.scope$") or unit:match("^app%-(.+)%.service$")
		if rest then
			-- Without the instance: `@…`, or a trailing `-<number>`/`-<hex>`.
			rest = rest:gsub("@.*$", "")
			rest = rest:gsub("%-%x+$", "")
			local parts = {}
			for p in rest:gmatch("[^-]+") do
				parts[#parts + 1] = unescape(p)
			end
			for i = 1, #parts do
				out[#out + 1] = table.concat(parts, "-", i)
			end
		end
	end
	return out
end

function M.proc(pid)
	if not pid then
		return nil
	end
	local p = procs[pid]
	if not p then
		local cgroup = shell.read("/proc/" .. pid .. "/cgroup")
		local comm = shell.read("/proc/" .. pid .. "/comm")
		p = { scopes = M.scope_names(cgroup), comm = comm and comm:match("^%s*(.-)%s*$") or nil }
		procs[pid] = p
	end
	return p
end

-- Forget what was read of processes that are gone.
function M.forget(items)
	local live = {}
	for _, it in ipairs(items) do
		if it.pid then
			live[it.pid] = true
		end
	end
	for pid in pairs(procs) do
		if not live[pid] then
			procs[pid] = nil
		end
	end
end

local function named(names, s)
	local n = norm(s)
	if n == "" then
		return false
	end
	if names[n] then
		return true
	end
	-- `org.foo.Bar` as `bar` too.
	local last = type(s) == "string" and s:match("^[%w_-]+%.[%w_.-]+%.([%w_-]+)$")
	return last ~= nil and names[norm(last)] == true
end

-- The item of `items` that is `app`'s, or nil; with `pattern`, only by it.
function M.find(items, app, pattern)
	if pattern then
		for _, it in ipairs(items) do
			if M.pattern(pattern, it.id) then
				return it
			end
		end
		return nil
	end
	local names = M.names(app)
	if next(names) == nil then
		return nil
	end
	for _, field in ipairs({ "id", "title" }) do
		for _, it in ipairs(items) do
			if named(names, it[field]) then
				return it
			end
		end
	end
	for _, it in ipairs(items) do
		local p = M.proc(it.pid)
		for _, s in ipairs(p and p.scopes or {}) do
			if named(names, s) then
				return it
			end
		end
	end
	for _, it in ipairs(items) do
		local p = M.proc(it.pid)
		if p and named(names, p.comm) then
			return it
		end
	end
	return nil
end

return M
