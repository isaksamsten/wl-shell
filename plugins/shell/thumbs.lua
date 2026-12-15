-- Thumbnails of files: a library for every host's plugins
-- (`require 'shell.thumbs'`), after the freedesktop.org thumbnail spec.
--
--   local thumbs = require 'shell.thumbs'
--   thumbs.uri('/home/me/a b.png')     --> 'file:///home/me/a%20b.png'
--   thumbs.md5(s)                      --> 32 hex digits
--   thumbs.dir()                       --> '~/.cache/thumbnails', expanded
--   thumbs.flavor(px)                  --> 'normal', 'large', 'x-large', 'xx-large'
--   thumbs.cached(path, flavor)        --> where its thumbnail would be
--
--   local t = thumbs.new({ on_change = function() shell.redraw() end })
--   t:want({ { path = p, mtime = m, mime = 'image/png', size = n }, ... }, 72 * scale)
--   t:get(p, m)                        --> a picture of it to show, or nil
--
-- `want` looks for the files' thumbnails in the cache (`stat`, in the
-- background), at least `px` big, and at least as new as the files. Those
-- it doesn't find are queued with tumbler
-- (`org.freedesktop.thumbnails.Thumbnailer1`), whose `Ready` signal makes
-- it look again; without tumbler (or `tumbler = false`), or where it
-- fails, PNG, JPEG and WebP files under 8 MB are their own picture. Each
-- file is looked up once per mtime. `on_change` hears when pictures were
-- found: `get` says what to show from then on.

local M = {}

local function home()
	return os.getenv("HOME") or ""
end

-- A path's file:// URI, escaped as GLib does (and thumbnailers hash).
function M.uri(path)
	return "file://"
		.. path:gsub("[^%w%-._~/!$&'()*+,;=:@]", function(c)
			return string.format("%%%02X", c:byte())
		end)
end

-- MD5 (RFC 1321), for thumbnail names.
local S = {
	7,
	12,
	17,
	22,
	7,
	12,
	17,
	22,
	7,
	12,
	17,
	22,
	7,
	12,
	17,
	22,
	5,
	9,
	14,
	20,
	5,
	9,
	14,
	20,
	5,
	9,
	14,
	20,
	5,
	9,
	14,
	20,
	4,
	11,
	16,
	23,
	4,
	11,
	16,
	23,
	4,
	11,
	16,
	23,
	4,
	11,
	16,
	23,
	6,
	10,
	15,
	21,
	6,
	10,
	15,
	21,
	6,
	10,
	15,
	21,
	6,
	10,
	15,
	21,
}
local K = {}
for i = 1, 64 do
	K[i] = math.floor(math.abs(math.sin(i)) * 4294967296)
end
local M32 = 0xffffffff

function M.md5(msg)
	local len = #msg
	msg = msg .. "\128" .. string.rep("\0", (55 - len) % 64) .. string.pack("<I8", len * 8)
	local h0, h1, h2, h3 = 0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476
	local m = {}
	for off = 1, #msg, 64 do
		for j = 0, 15 do
			m[j] = string.unpack("<I4", msg, off + j * 4)
		end
		local a, b, c, d = h0, h1, h2, h3
		for i = 0, 63 do
			local f, g
			if i < 16 then
				f, g = (b & c) | (~b & d), i
			elseif i < 32 then
				f, g = (d & b) | (~d & c), (5 * i + 1) % 16
			elseif i < 48 then
				f, g = b ~ c ~ d, (3 * i + 5) % 16
			else
				f, g = c ~ (b | ~d), (7 * i) % 16
			end
			f = (f + a + K[i + 1] + m[g]) & M32
			local s = S[i + 1]
			a, d, c = d, c, b
			b = (b + (((f << s) | (f >> (32 - s))) & M32)) & M32
		end
		h0, h1, h2, h3 = (h0 + a) & M32, (h1 + b) & M32, (h2 + c) & M32, (h3 + d) & M32
	end
	return (
		string.pack("<I4I4I4I4", h0, h1, h2, h3):gsub(".", function(c)
			return string.format("%02x", c:byte())
		end)
	)
end

function M.dir()
	local cache = os.getenv("XDG_CACHE_HOME")
	if not cache or cache:sub(1, 1) ~= "/" then
		cache = home() .. "/.cache"
	end
	return cache .. "/thumbnails"
end

-- The flavors, smallest first, and their sizes.
M.FLAVORS = { "normal", "large", "x-large", "xx-large" }
local SIZES = { normal = 128, large = 256, ["x-large"] = 512, ["xx-large"] = 1024 }

-- The smallest flavor at least `px` big.
function M.flavor(px)
	for _, f in ipairs(M.FLAVORS) do
		if SIZES[f] >= (px or 0) then
			return f
		end
	end
	return M.FLAVORS[#M.FLAVORS]
end

function M.cached(path, flavor)
	return M.dir() .. "/" .. flavor .. "/" .. M.md5(M.uri(path)) .. ".png"
end

-- Images that are their own picture without tumbler, and how big at most.
M.SELF = { ["image/png"] = true, ["image/jpeg"] = true, ["image/webp"] = true }
M.SELF_MAX = 8 << 20

local TUMBLER = "org.freedesktop.thumbnails.Thumbnailer1"
local TUMBLER_PATH = "/org/freedesktop/thumbnails/Thumbnailer1"

local T = {}
T.__index = T

-- A lookup of thumbnails. `opts.on_change()` hears when pictures were
-- found; `opts.tumbler = false` never asks tumbler.
function M.new(opts)
	opts = opts or {}
	return setmetatable({
		on_change = opts.on_change or function() end,
		use_tumbler = opts.tumbler ~= false,
		-- By path: { mtime, state = 'looking' | 'queued' | 'done', thumb }.
		files = {},
		-- What `want` asked for while a lookup ran.
		waiting = {},
		looking = false,
		-- Tumbler's handles, and the files each is for.
		handles = {},
		bus = nil,
		-- nil: not known yet; false: there is none.
		tumbler = nil,
	}, T)
end

-- The picture to show for `path` at `mtime`, if one was found.
function T:get(path, mtime)
	local f = self.files[path]
	if f and f.mtime == mtime then
		return f.thumb
	end
	return nil
end

-- Its own picture, if it may be one.
local function itself(e)
	if M.SELF[e.mime or ""] and (e.size or 0) < M.SELF_MAX then
		return e.path
	end
	return nil
end

-- Found (or not) for good: `thumb` may be nil.
function T:found(e, thumb)
	local f = self.files[e.path]
	if not f or f.mtime ~= e.mtime then
		return false
	end
	local changed = f.thumb ~= thumb or f.state ~= "done"
	f.state, f.thumb = "done", thumb
	return changed and thumb ~= nil
end

-- Look for `entries` ({ path, mtime, mime, size }) in the cache, at
-- least `px` big; those not there are queued with tumbler.
function T:want(entries, px)
	local flavor = M.flavor(px)
	local todo = {}
	for _, e in ipairs(entries) do
		local f = self.files[e.path]
		if not f or f.mtime ~= e.mtime then
			self.files[e.path] = { mtime = e.mtime, state = "looking", flavor = flavor }
			todo[#todo + 1] = e
		end
	end
	if #todo == 0 then
		return
	end
	self:look(todo, flavor)
end

-- Ask `stat` how new the cached thumbnails of `todo` are (this flavor and
-- the bigger ones); those not there are queued with tumbler, unless
-- `again` (tumbler said they are ready).
function T:look(todo, flavor, again)
	if self.looking then
		for _, e in ipairs(todo) do
			self.waiting[#self.waiting + 1] = { e = e, flavor = flavor, again = again }
		end
		return
	end
	local flavors, from = {}, false
	for _, f in ipairs(M.FLAVORS) do
		from = from or f == flavor
		if from then
			flavors[#flavors + 1] = f
		end
	end
	local argv = { "sh", "-c", 'stat -L -c "%Y %n" -- "$@" 2>/dev/null', "sh" }
	local names = {}
	for _, e in ipairs(todo) do
		local name = M.md5(M.uri(e.path)) .. ".png"
		names[e.path] = name
		for _, f in ipairs(flavors) do
			argv[#argv + 1] = M.dir() .. "/" .. f .. "/" .. name
		end
	end
	local mtimes = {}
	local function done()
		self.looking = false
		local changed, queue = false, {}
		for _, e in ipairs(todo) do
			local thumb
			for _, f in ipairs(flavors) do
				local p = M.dir() .. "/" .. f .. "/" .. names[e.path]
				if mtimes[p] and mtimes[p] >= math.floor(e.mtime or 0) then
					thumb = p
					break
				end
			end
			if thumb then
				changed = self:found(e, thumb) or changed
			elseif not again and self.use_tumbler and self.tumbler ~= false and e.mime then
				queue[#queue + 1] = e
			else
				changed = self:found(e, itself(e)) or changed
			end
		end
		if #queue > 0 then
			self:queue(queue, flavor)
		end
		if changed then
			self.on_change()
		end
		if #self.waiting > 0 then
			local waiting = self.waiting
			self.waiting = {}
			-- One lookup for what waited: those of the first kind now,
			-- the others after it.
			local first, rest = {}, {}
			for _, w in ipairs(waiting) do
				if w.flavor == waiting[1].flavor and w.again == waiting[1].again then
					first[#first + 1] = w.e
				else
					rest[#rest + 1] = w
				end
			end
			self:look(first, waiting[1].flavor, waiting[1].again)
			for _, w in ipairs(rest) do
				self.waiting[#self.waiting + 1] = w
			end
		end
	end
	self.looking = true
	local ok, err = pcall(shell.spawn, argv, {
		on_line = function(line)
			local t, name = line:match("^(%d+) (.*)$")
			if t then
				mtimes[name] = tonumber(t)
			end
		end,
		on_exit = done,
	})
	if not ok then
		print("thumbnails: stat: " .. tostring(err))
		done()
	end
end

-- Watch tumbler's signals, once.
function T:listen()
	if self.bus then
		return
	end
	local ok, bus = pcall(shell.dbus.session)
	if not ok or not bus then
		self.tumbler = false
		return
	end
	self.bus = bus
	local function handle(args, fn)
		local h = self.handles[args[1]]
		if h then
			fn(h)
		end
	end
	bus:watch({
		sender = TUMBLER,
		path = TUMBLER_PATH,
		iface = TUMBLER,
		member = "Ready",
		on_signal = function(args)
			handle(args, function(h)
				-- Look again: it is in the cache now.
				local again = {}
				for _, uri in ipairs(type(args[2]) == "table" and args[2] or {}) do
					local e = h.by_uri[uri]
					if e and self.files[e.path] and self.files[e.path].mtime == e.mtime then
						self.files[e.path].state = "looking"
						again[#again + 1] = e
					end
				end
				if #again > 0 then
					self:look(again, h.flavor, true)
				end
			end)
		end,
	})
	bus:watch({
		sender = TUMBLER,
		path = TUMBLER_PATH,
		iface = TUMBLER,
		member = "Error",
		on_signal = function(args)
			handle(args, function(h)
				local changed = false
				for _, uri in ipairs(type(args[2]) == "table" and args[2] or {}) do
					local e = h.by_uri[uri]
					if e then
						changed = self:found(e, itself(e)) or changed
					end
				end
				if changed then
					self.on_change()
				end
			end)
		end,
	})
	bus:watch({
		sender = TUMBLER,
		path = TUMBLER_PATH,
		iface = TUMBLER,
		member = "Finished",
		on_signal = function(args)
			self.handles[args[1]] = nil
		end,
	})
end

-- Ask tumbler for `entries`' thumbnails; where it can't, they are their
-- own picture (or none).
function T:queue(entries, flavor)
	self:listen()
	local function fallback()
		local changed = false
		for _, e in ipairs(entries) do
			changed = self:found(e, itself(e)) or changed
		end
		if changed then
			self.on_change()
		end
	end
	if not self.bus then
		return fallback()
	end
	local uris, mimes, by_uri = {}, {}, {}
	for _, e in ipairs(entries) do
		local uri = M.uri(e.path)
		uris[#uris + 1], mimes[#mimes + 1], by_uri[uri] = uri, e.mime, e
		self.files[e.path].state = "queued"
	end
	self.bus:call({
		dest = TUMBLER,
		path = TUMBLER_PATH,
		iface = TUMBLER,
		method = "Queue",
		signature = "asasssu",
		args = { uris, mimes, flavor, "default", 0 },
		on_reply = function(ret, err)
			if not ret then
				-- No tumbler: not asked again.
				self.tumbler = false
				print("thumbnails: tumbler: " .. tostring(err))
				return fallback()
			end
			self.tumbler = true
			self.handles[ret[1]] = { by_uri = by_uri, flavor = flavor }
		end,
	})
end

return M
