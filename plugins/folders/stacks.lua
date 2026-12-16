-- folders: stacks. A pinned folder with `stacks` is drawn as a pin per
-- group of its files: the groups from the config (a table, or the name of
-- a built-in one), and the files no group took in one of their own. Each
-- file is in the first group that matches it, so it is in one stack.
--
-- A group: `name` (required, unique), `match` (a glob or a list of them,
-- any of which matches: one with a `/` matches the path below the pin,
-- else the name; `*`, `?`, `[abc]`, `[!abc]`, `**` across folders; case
-- is ignored), `kind` (list.lua's groups, and `folder`), and the pin's
-- `color`, `sort` and `peek` for its stack. Every key it sets must match.

local list = require("folders.list")

local S = {}

-- What `kind` may say.
S.KINDS = {
	folder = true,
	image = true,
	video = true,
	audio = true,
	document = true,
	archive = true,
	code = true,
	font = true,
}

-- The built-in groups, in their order (`stacks = true`).
S.BUILTINS = {
	{ id = "folders", name = "Folders", kind = "folder" },
	{ id = "images", name = "Images", kind = "image" },
	{ id = "videos", name = "Videos", kind = "video" },
	{ id = "audio", name = "Audio", kind = "audio" },
	{ id = "documents", name = "Documents", kind = "document" },
	{ id = "archives", name = "Archives", kind = "archive" },
}
local builtin = {}
for _, b in ipairs(S.BUILTINS) do
	builtin[b.id] = b
end

-- The most Lua patterns one glob becomes (each `**/` doubles them).
local MAX_ALTS = 16

-- The Lua patterns glob `glob` is, any of which matches: lower case,
-- anchored; `*` and `?` within a folder, `**` across them, and `**/` also
-- no folder at all (a second pattern without it). Or nil and why.
function S.compile(glob)
	if type(glob) ~= "string" or glob == "" then
		return nil, "a pattern is a non-empty string"
	end
	glob = glob:lower():gsub("^/+", "")
	local alts = { "" }
	local function add(piece)
		for k = 1, #alts do
			alts[k] = alts[k] .. piece
		end
	end
	local i, n = 1, #glob
	while i <= n do
		local c = glob:sub(i, i)
		if c == "*" and glob:sub(i + 1, i + 1) == "*" then
			if glob:sub(i + 2, i + 2) == "/" then
				-- Any folders, or none (past the cap: some).
				local more = {}
				for _, a in ipairs(alts) do
					more[#more + 1] = a .. ".*/"
					if #alts * 2 <= MAX_ALTS then
						more[#more + 1] = a
					end
				end
				alts = more
				i = i + 3
			else
				add(".*")
				i = i + 2
			end
		elseif c == "*" then
			add("[^/]*")
			i = i + 1
		elseif c == "?" then
			add("[^/]")
			i = i + 1
		elseif c == "[" and glob:find("]", i + 2, true) then
			local close = glob:find("]", i + 2, true)
			local body = glob:sub(i + 1, close - 1)
			local negated = body:sub(1, 1) == "!" or body:sub(1, 1) == "^"
			if negated then
				body = body:sub(2)
			end
			-- Ranges stay; what Lua's sets would read otherwise is escaped.
			body = body:gsub("[%%%[%]%^]", "%%%0")
			add(negated and ("[^/" .. body .. "]") or ("[" .. body .. "]"))
			i = close + 1
		else
			add((c:gsub("%p", "%%%0")))
			i = i + 1
		end
	end
	for k = 1, #alts do
		alts[k] = "^" .. alts[k] .. "$"
	end
	return alts
end

-- `v` (`match`): a glob or a list of them, compiled: { path, lua }.
local function patterns(v)
	if type(v) == "string" then
		v = { v }
	end
	if type(v) ~= "table" or #v == 0 then
		return nil, "match: expected a pattern or a list of them"
	end
	local out = {}
	for _, glob in ipairs(v) do
		local lua, err = S.compile(glob)
		if not lua then
			return nil, "match: " .. err
		end
		out[#out + 1] = { path = glob:find("/", 1, true) ~= nil, lua = lua }
	end
	return out
end

-- The group `g` says (a table, or a built-in's name), or nil and why.
function S.group(g)
	if type(g) == "string" then
		local b = builtin[g:lower()]
		if not b then
			local names = {}
			for _, x in ipairs(S.BUILTINS) do
				names[#names + 1] = x.id
			end
			return nil, "no built-in group " .. g .. " (" .. table.concat(names, ", ") .. ")"
		end
		return { name = b.name, kind = b.kind }
	end
	if type(g) ~= "table" then
		return nil, "expected a table or a built-in group's name"
	end
	if type(g.name) ~= "string" or g.name == "" then
		return nil, "a name is required"
	end
	local out = { name = g.name }
	if g.match ~= nil then
		local p, err = patterns(g.match)
		if not p then
			return nil, err
		end
		out.patterns = p
	end
	if g.kind ~= nil then
		if not S.KINDS[g.kind] then
			return nil, "kind: expected folder, image, video, audio, document, archive, code or font"
		end
		out.kind = g.kind
	end
	if g.color ~= nil then
		if type(g.color) ~= "string" then
			return nil, "color: expected a color"
		end
		out.color = g.color
	end
	if g.sort ~= nil then
		if not list.SORTS[g.sort] then
			return nil, "sort: expected kind, name or newest"
		end
		out.sort = g.sort
	end
	if g.peek ~= nil then
		if type(g.peek) ~= "number" then
			return nil, "peek: expected a number"
		end
		out.peek = math.floor(math.max(0, math.min(4, g.peek)))
	end
	return out
end

-- The groups `v` (`stacks`) says: true for the built-ins, a list of
-- groups; false (or nil) for none. Those that are wrong are left out,
-- said with `where` before.
function S.parse(v, where)
	if v == nil or v == false then
		return false
	end
	if v == true then
		v = {}
		for _, b in ipairs(S.BUILTINS) do
			v[#v + 1] = b.id
		end
	end
	if type(v) ~= "table" then
		print("folders: " .. where .. "stacks: expected true or a list of groups")
		return false
	end
	local out, names = {}, {}
	for i, g in ipairs(v) do
		local group, why = S.group(g)
		local at = "folders: " .. where .. "stacks[" .. i .. "]: "
		if not group then
			print(at .. why)
		elseif names[group.name] then
			print(at .. group.name .. " is a group already; left out")
		else
			names[group.name] = true
			out[#out + 1] = group
		end
	end
	return out
end

-- Whether group `g` takes entry `e` (from list.lua), whose `name` and
-- path below the pin are `name` and `rel`, lower case.
local function takes(g, e, name, rel)
	if g.kind and g.kind ~= e.group then
		return false
	end
	if not g.patterns then
		return true
	end
	for _, p in ipairs(g.patterns) do
		local s = p.path and rel or name
		for _, lua in ipairs(p.lua) do
			if s:find(lua) then
				return true
			end
		end
	end
	return false
end

-- `entries` (in their order) split by `groups`: a list of { group,
-- entries }, a stack per group in order, and, with `rest` (a name), one
-- for what no group took last (its group `{ name = rest, rest = true }`).
-- Empty ones are in it too.
function S.split(entries, groups, rest)
	local out = {}
	for i, g in ipairs(groups) do
		out[i] = { group = g, entries = {} }
	end
	local other = rest and { group = { name = rest, rest = true }, entries = {} }
	for _, e in ipairs(entries) do
		local name = e.name:lower()
		local rel = (e.dir and e.dir ~= "") and (e.dir:lower() .. "/" .. name) or name
		local into = other
		for i, g in ipairs(groups) do
			if takes(g, e, name, rel) then
				into = out[i]
				break
			end
		end
		if into then
			into.entries[#into.entries + 1] = e
		end
	end
	if other then
		out[#out + 1] = other
	end
	return out
end

return S

