-- folders: folders pinned to the desktop, drawn as folders with their
-- newest files peeking out. A click opens a pin into a glass panel that
-- grows out of it, and its files fly out of the folder into their places;
-- folders open in the same panel, a page at a time. Dragging a file onto
-- a pin or a folder moves it there. A folder can also be shown as stacks:
-- a pin for each group of its files, from its subfolders too, drawn as a
-- pile of them (no folder: they are its files, not one) with how many on
-- a badge and the folder's name under. (wl-wallpaper's PLAN-folders.md
-- and PLAN-stacks.md.)
--
-- [desktop.folders]
-- width = "100%"
-- height = "100%"
-- margin = 0
-- anchor = "top-left"            # where pins never moved flow from
--
-- [[desktop.folders.pins]]
-- path = "~/Downloads"
-- sort = "newest"
-- stacks = true                  # Folders, Images, Videos, Audio, Documents, Archives, Other
--
-- [[desktop.folders.pins]]
-- path = "~/projects/wl-shell"
-- name = "wl-shell"
-- color = "#7aa2f7"
-- git = true
--
-- [[desktop.folders.pins]]
-- path = "~/Documents"
-- depth = 2
-- rest = "Other"
-- stacks = [
--   { name = "Letters to mom", match = "mom_*.pdf", color = "#f7768e" },
--   { name = "Invoices", match = ["invoice*", "*faktura*"], sort = "newest" },
--   { name = "Taxes", match = "taxes/**" },
--   "documents",
--   "images",
-- ]
--
-- The placement's options are every pin's defaults; a pin's own override
-- them (`path` without `pins` is one pin):
--   path           The folder (`~/` expands); required
--   name           The label under the pin and the panel's title (the
--                  folder's name)
--   color          The folder's color (theme.accent)
--   sort           "kind" (folders, then by name), "name", "newest"
--   hidden         Show dotfiles (false)
--   peek           Files sticking out of the closed folder (3, 0-4)
--   git            The branch under the name, and a dot when there are
--                  uncommitted changes (false)
--   output         The output a pin goes to before it is ever moved
--   size           The pin's folder, logical pixels (96)
--   tile           A file's thumbnail in the panel (72)
--   columns, rows  The panel's page (5, 4; at most 30 tiles)
--   glass          A glass panel, else a card (true)
--   close_on_open  Opening a file closes the panel (true)
--   stacks         A pin per group of the folder's files instead of one:
--                  true for the built-in groups, or a list of groups (a
--                  table, or a built-in's name) (false)
--   depth          How many levels of subfolders the stacks take files
--                  from (0, 0-8); without stacks it does nothing
--   rest           The stack of the files no group took ("Other"); false
--                  leaves them out
-- And for the placement only:
--   open           The argv that opens a file, the path after it
--                  ({ "xdg-open" })
--   files          The argv that shows a folder in the file manager
--                  ({ "xdg-open" })
--   tumbler        Ask tumbler for missing thumbnails (true)
--   state          Where the pins' places are kept
--                  ("$XDG_STATE_HOME/wl-shell/folders.json")
--
-- A group (stacks.lua):
--   name           The stack's label; required, unique in the pin
--   match          A pattern or a list of them, any of which matches. One
--                  with a `/` matches the path below the pin, else the
--                  name: `*`, `?`, `[abc]`, `[!abc]`, `**` across folders;
--                  case is ignored
--   kind           folder, image, video, audio, document (spreadsheets and
--                  presentations too), archive, code, font
--   color, sort, peek   The pin's own, for this stack
-- Every key a group sets must match, and a file is in the first group
-- that matches it: in one stack. The built-ins, in this order: "folders",
-- "images", "videos", "audio", "documents", "archives"; each is
-- `{ name = "Images", kind = "image" }` and so on. Folders only go into
-- stacks from the pin's own folder; below it, they are gone into, not
-- shown. An empty stack is hidden; a folder with none to show (missing,
-- or empty) is one pin, as without stacks. The pins count stacks: past
-- 32, the rest are left out.
--
-- A click on a pin opens it (and closes it again), the middle button
-- shows it in the file manager, the right one closes it. A stack opens on
-- its files, flat, each from a subfolder with that folder under its name.
-- In the panel, a file opens with a click, a folder opens in the panel;
-- the header goes back, to a part of the path, to a page, or closes; the
-- wheel turns pages, and the right button goes back (or closes). On a
-- file, the right button (or the ⋯ on it) turns it over to its back:
-- open it, show it in the file manager, copy its path. Pins
-- move with a drag, the panel with them. A file dragged onto a pin or a
-- folder moves there (onto a stack: into its folder, not a subfolder),
-- never over another file (`name (2).ext`); onto another stack of the
-- stack it came from, or anywhere else, it springs back. Nothing is
-- copied, deleted or trashed.
--
-- Lua runs once per click, page, folder or change in a folder: the
-- wallpaper moves everything in between, on springs.

local ui, theme = shell.ui, shell.theme
local list = require("folders.list")
local stacks = require("folders.stacks")
local face = require("folders.face")
local tile = require("folders.tile")
local panel = require("folders.panel")
local thumbs = require("shell.thumbs")

local D = { api = 1 }

-- The most pins (stacks count): pins, the panel and a page of tiles fit
-- in a list's 64.
local MAX_PINS = 32
local PANEL = "panel"
-- How far the panel is from its pin, and how long a motion's way of
-- moving holds for what follows it, seconds.
local PANEL_GAP, MOTION_HOLDS = 12, 1.0

-- The defaults of every pin.
local defaults = {
	color = theme.accent,
	sort = "kind",
	hidden = false,
	peek = 3,
	git = false,
	size = 96,
	tile = 72,
	columns = 5,
	rows = 4,
	glass = true,
	close_on_open = true,
	groups = false,
	depth = 0,
	rest = "Other",
}

-- State ----------------------------------------------------------------------

-- The folders, in config order: their options (`groups` with stacks), and
--   entries, missing, err   the listing (down to `depth` with stacks)
--   branch, dirty           with `git`
--   watch, watching         what is watched for it
--   pins                    what is drawn of it, in order
--   made                    every pin it ever had, by id
local folders = {}
local by_path = {}
-- The pins drawn, in order (MAX_PINS at most), and by key. A pin reads
-- its folder's options and state through it (`p.path`, `p.missing`, ...),
-- and has
--   folder, id, key         its folder; `path` or `path#stack`, `pin:<id>`
--   stack                   its group, nil for the whole folder
--   name, color, sort, peek its own (a stack's over its folder's)
--   entries                 the folder's, or its stack's
--   papers, newest, fresh   its newest files, and whether one came in
local pins, by_key = {}, {}
-- The pins left out (past MAX_PINS), as last said.
local left_out = ""
-- Where the user left each pin, by id: { output, x, y }.
local places = {}
local state_file
local open_argv, files_argv = { "xdg-open" }, { "xdg-open" }
local thumbs_of
local last_frame
-- What is open: { pin, path (the folder shown; at the pin's own path, the
-- pin's entries), entries, err, page, flipped (the files turned over to
-- their backs, by path) }.
local opened = nil
-- Files being moved: not shown meanwhile.
local moving = {}
-- How the next list moves (`set_motion`).
local motion = nil

local function file_key(path)
	return "file:" .. path
end

-- Places ---------------------------------------------------------------------

local function save()
	if not state_file then
		return
	end
	local ok, err = shell.write(state_file, shell.json.encode({ version = 1, pins = places }))
	if not ok then
		print("folders: " .. tostring(err))
	end
end

local function load_places()
	local text = state_file and shell.read(state_file)
	if not text then
		return
	end
	local ok, t = pcall(shell.json.decode, text)
	if not ok or type(t) ~= "table" or t.version ~= 1 then
		print("folders: " .. state_file .. " isn't a folders state file; starting over")
		return
	end
	for id, p in pairs(type(t.pins) == "table" and t.pins or {}) do
		if type(id) == "string" and type(p) == "table" and type(p.x) == "number" and type(p.y) == "number" then
			places[id] = { output = type(p.output) == "string" and p.output or nil, x = p.x, y = p.y }
		end
	end
end

-- Motion ---------------------------------------------------------------------

-- Live changes: new tiles come up from a little below, those that go fade
-- where they are.
local LIVE = { from = { 0, 12 }, leaving = { 0, 0 }, stagger = 0 }

-- The next lists (for a moment) move this way: new tiles come `from`
-- (an item's key, or {dx, dy}), `stagger` ms apart, and those that go
-- leave to `leaving`.
local function set_motion(m)
	m.at = shell.now()
	motion = m
end

local function current_motion()
	if motion and shell.now() - motion.at < MOTION_HOLDS then
		return motion
	end
	return LIVE
end

-- Listing --------------------------------------------------------------------

local function redraw()
	shell.redraw()
end

-- The nearest folder above `path` that exists (to watch while it doesn't).
local function nearest(path)
	local at = path
	for _ = 1, 64 do
		at = list.dirname(at)
		if shell.list(at) then
			return at
		end
		if at == "/" then
			return nil
		end
	end
	return nil
end

-- How far into subfolders `f` is listed.
local function depth_of(f)
	return f.groups and f.depth or 0
end

-- Folder `f`'s pin for stack `g` (nil: the whole folder), the same one
-- each time.
local function pin_for(f, g)
	local id = g and (f.path .. "#" .. g.name) or f.path
	local p = f.made[id]
	if not p then
		p = setmetatable({ folder = f, id = id, key = "pin:" .. id, stack = g }, { __index = f })
		p.name = g and g.name or f.name
		if g then
			p.color, p.sort, p.peek = g.color, g.sort, g.peek
		end
		f.made[id] = p
	end
	return p
end

-- Pin `p` shows `entries`: its newest files (a new one drops in).
local function set_entries(p, entries)
	local was = p.newest
	p.entries = entries
	p.papers = list.newest(entries, p.peek)
	local first = p.papers[1]
	p.newest = first and (first.path .. "@" .. tostring(first.mtime)) or ""
	if was ~= nil and was ~= p.newest and first then
		p.fresh = true
	end
end

-- The pins drawn, from the folders' (in order, MAX_PINS at most).
local function rebuild()
	pins, by_key = {}, {}
	local left = {}
	for _, f in ipairs(folders) do
		for _, p in ipairs(f.pins or {}) do
			if #pins < MAX_PINS then
				pins[#pins + 1] = p
				by_key[p.key] = p
			else
				left[#left + 1] = p.id
			end
		end
	end
	local said = table.concat(left, ", ")
	if said ~= "" and said ~= left_out then
		print("folders: more than " .. MAX_PINS .. " pins and stacks; left out: " .. said)
	end
	left_out = said
end

local refresh_folder, load_opened, drop_opened

-- Whether every one of `paths` is deeper in `f` than its stacks look
-- (where a change changes nothing).
local function too_deep(f, paths)
	local below = f.path == "/" and "/" or (f.path .. "/")
	for _, path in ipairs(paths or {}) do
		if path:sub(1, #below) ~= below then
			return false
		end
		local parts = 0
		for _ in path:sub(#below + 1):gmatch("[^/]+") do
			parts = parts + 1
		end
		if parts <= depth_of(f) + 1 then
			return false
		end
	end
	return paths ~= nil and #paths > 0
end

-- Watch `f`'s folder (with its subfolders, with stacks that look into
-- them), or, while it is missing, the nearest one above it.
local function watch_folder(f)
	local target = f.missing and nearest(f.path) or f.path
	local recursive = not f.missing and depth_of(f) > 0
	local what = target and (target .. (recursive and "/**" or ""))
	if f.watch and f.watching == what then
		return
	end
	if f.watch then
		f.watch:cancel()
	end
	f.watch, f.watching = nil, what
	if not target then
		return
	end
	local w, err = shell.watch(target, function(paths)
		if not f.missing and recursive and too_deep(f, paths) then
			return
		end
		refresh_folder(f)
	end, { recursive = recursive })
	if not w then
		print("folders: watching " .. target .. ": " .. tostring(err))
		return
	end
	f.watch = w
end

-- Read `f`'s folder again: its entries, split into its stacks, whether it
-- is there at all, and its pins.
function refresh_folder(f)
	local entries, err = list.read(f.path, f.sort, f.hidden, depth_of(f))
	f.missing = entries == nil
	f.err = err
	f.entries = entries or {}
	local shown = {}
	if f.groups and not f.missing then
		for _, s in ipairs(stacks.split(f.entries, f.groups, f.rest)) do
			if #s.entries > 0 then
				local p = pin_for(f, s.group)
				if p.sort ~= f.sort then
					list.sort(s.entries, p.sort)
				end
				set_entries(p, s.entries)
				shown[#shown + 1] = p
			end
		end
	end
	if #shown == 0 then
		-- Missing, empty, or without stacks: the whole folder.
		local p = pin_for(f, nil)
		set_entries(p, f.entries)
		shown[1] = p
	end
	f.pins = shown
	watch_folder(f)
	rebuild()
	if opened then
		if by_key[opened.pin.key] ~= opened.pin then
			drop_opened()
		elseif opened.pin.folder == f and opened.path == f.path then
			load_opened()
		end
	end
	redraw()
end

-- With `git`: the branch, and whether anything is uncommitted.
local function git_status(f)
	if f.git_running then
		f.git_again = true
		return
	end
	f.git_running = true
	local branch, dirty = nil, false
	local ok, err = pcall(shell.spawn, { "git", "-C", f.path, "status", "--porcelain=v2", "--branch" }, {
		on_line = function(line)
			local b = line:match("^# branch%.head (.+)$")
			if b then
				branch = b
			elseif not line:match("^#") and line ~= "" then
				dirty = true
			end
		end,
		on_exit = function(code)
			f.git_running = false
			if code == 0 then
				f.branch, f.dirty = branch, dirty
			else
				f.branch, f.dirty = nil, false
			end
			redraw()
			if f.git_again then
				f.git_again = false
				git_status(f)
			end
		end,
	})
	if not ok then
		f.git_running = false
		print("folders: git: " .. tostring(err))
	end
end

-- With `git`: its status again when `.git/HEAD` or `.git/index` changes.
local function watch_git(f)
	local w = shell.watch(f.path .. "/.git", function(paths)
		for _, path in ipairs(paths) do
			local name = list.basename(path)
			if name == "HEAD" or name == "index" or path == f.path .. "/.git" then
				return git_status(f)
			end
		end
	end)
	f.git_watch = w
end

-- The open folder ---------------------------------------------------------------

-- What a pin's panel shows: its options for panel.lua.
local function look(p)
	return { tile = p.tile, columns = p.columns, rows = p.rows }
end

-- The entries the open folder shows (not those being moved away).
local function shown_entries()
	local out = {}
	for _, e in ipairs(opened and opened.entries or {}) do
		if not moving[e.path] then
			out[#out + 1] = e
		end
	end
	return out
end

-- How many pages the open folder has.
local function pages()
	local n = #shown_entries()
	return math.max(1, math.ceil(n / panel.per_page(look(opened.pin), n)))
end

-- Read the open folder again (the pin's own entries, at its path).
function load_opened()
	if not opened then
		return
	end
	local p = opened.pin
	if opened.path == p.path then
		opened.entries, opened.err = p.entries, p.missing and (p.err or "Not found") or nil
	else
		local entries, err = list.read(opened.path, p.sort, p.hidden)
		opened.entries, opened.err = entries or {}, err
	end
	opened.page = math.max(1, math.min(opened.page or 1, pages()))
	redraw()
end

-- Watch the open folder, if it isn't its pin's (which is watched).
local function watch_opened()
	if opened and opened.watch then
		opened.watch:cancel()
		opened.watch = nil
	end
	if not opened or opened.path == opened.pin.path then
		return
	end
	local w = shell.watch(opened.path, function()
		load_opened()
	end)
	opened.watch = w
end

local function close()
	if not opened then
		return
	end
	-- Back into the pin they came out of.
	set_motion({ from = { 0, 12 }, leaving = opened.pin.key, stagger = 0 })
	if opened.watch then
		opened.watch:cancel()
	end
	opened = nil
	redraw()
end

-- Closed as its pin went (an emptied stack): what was in it fades.
function drop_opened()
	set_motion({ from = { 0, 12 }, leaving = { 0, 0 }, stagger = 0 })
	if opened.watch then
		opened.watch:cancel()
	end
	opened = nil
end

local function open_pin(p)
	local before = opened and opened.pin
	if opened and opened.watch then
		opened.watch:cancel()
	end
	opened = { pin = p, path = p.path, page = 1, flipped = {} }
	load_opened()
	-- Out of the folder, one after the other; the other pin's go home.
	set_motion({ from = p.key, leaving = before and before.key or { 0, 0 }, stagger = 20 })
	redraw()
end

-- Show folder `path` in the open panel: `into` it (from its tile), or
-- back up to it.
local function go(path, into)
	if not opened or path == opened.path then
		return
	end
	local from = opened.path
	opened.path, opened.page, opened.flipped = path, 1, {}
	if into then
		set_motion({ from = file_key(path), leaving = { -48, 0 }, stagger = 12 })
	else
		set_motion({ from = { -48, 0 }, leaving = { 48, 0 }, stagger = 12, came_from = from })
	end
	load_opened()
	watch_opened()
end

local function back()
	if opened and opened.path ~= opened.pin.path then
		go(list.dirname(opened.path), false)
		return true
	end
	return false
end

-- Turn to page `n`: the tiles slide by the panel's width.
local function turn(n)
	if not opened then
		return
	end
	n = math.max(1, math.min(n, pages()))
	if n == opened.page then
		return
	end
	local w = panel.size(look(opened.pin), 1, #shown_entries())
	local dir = n > opened.page and 1 or -1
	set_motion({ from = { dir * w, 0 }, leaving = { -dir * w, 0 }, stagger = 8 })
	opened.page, opened.flipped = n, {}
	redraw()
end

-- Opening ----------------------------------------------------------------------

local function run(argv, path)
	local a = {}
	for _, v in ipairs(argv) do
		a[#a + 1] = v
	end
	a[#a + 1] = path
	local ok, err = shell.run(a)
	if not ok then
		print("folders: " .. a[1] .. ": " .. tostring(err))
	end
end

-- Open file `e` from the panel; with `close_on_open`, the panel closes
-- after a moment of its hover.
local function open_file(e)
	run(open_argv, e.path)
	if opened and opened.pin.close_on_open then
		local this = opened
		shell.timer(150, function()
			if opened == this then
				close()
			end
		end)
	end
end

-- What the back of file `e`'s tile does.
local function file_actions(e)
	return {
		{
			key = "open",
			icon = "document-open-symbolic",
			tooltip = "Open",
			on_click = function()
				open_file(e)
			end,
		},
		{
			key = "show",
			icon = "folder-open-symbolic",
			tooltip = "Show in Folder",
			on_click = function()
				run(files_argv, list.dirname(e.path))
			end,
		},
		{
			key = "copy",
			icon = "edit-copy-symbolic",
			tooltip = "Copy Path",
			on_click = function()
				shell.clipboard(e.path)
			end,
		},
	}
end

-- Moving files -------------------------------------------------------------------

-- Whether `path` is there.
local function exists(path)
	local l = shell.list(list.dirname(path))
	for _, e in ipairs(l or {}) do
		if e.name == list.basename(path) then
			return true
		end
	end
	return false
end

-- Read again what shows `dir`: the folders it is in (as deep as their
-- stacks look), and the open folder.
local function reread(dir)
	for _, f in ipairs(folders) do
		local below = f.path .. "/"
		if f.path == dir or (depth_of(f) > 0 and dir:sub(1, #below) == below) then
			refresh_folder(f)
		end
	end
	if opened and opened.path == dir then
		load_opened()
	end
end

-- Move the file at `src` into folder `dir` (shown by item `key`), under a
-- name not taken there; it leaves into `key` at once, and comes back if
-- the move fails.
local function move_file(src, dir, key)
	local there, err = shell.list(dir)
	if not there then
		print("folders: can't move into " .. dir .. ": " .. tostring(err))
		return redraw()
	end
	local taken = {}
	for _, e in ipairs(there) do
		taken[e.name] = true
	end
	local name = list.free_name(list.basename(src), taken)
	if not name then
		print("folders: no free name for " .. list.basename(src) .. " in " .. dir)
		return redraw()
	end
	local dst = dir .. "/" .. name
	moving[src] = true
	set_motion({ from = { 0, 12 }, leaving = key, stagger = 0 })
	redraw()
	local function done(code)
		moving[src] = nil
		if not exists(dst) or exists(src) then
			print(string.format("folders: moving %s to %s failed (mv exited with %s)", src, dst, tostring(code)))
			-- It comes back.
			set_motion({ from = { 0, 12 }, leaving = { 0, 0 }, stagger = 0 })
		end
		reread(list.dirname(src))
		reread(dir)
		redraw()
	end
	local ok, why = pcall(shell.spawn, { "mv", "-n", "--", src, dst }, { on_exit = done })
	if not ok then
		print("folders: mv: " .. tostring(why))
		done(nil)
	end
end

-- Whether (`x`, `y`) is in `r`.
local function inside(r, x, y)
	return r and x >= r.x and x < r.x + r.w and y >= r.y and y < r.y + r.h
end

-- The file `path` was dropped at fractions (`x`, `y`) of its area: onto a
-- folder on the page or a pin (by where their centers are, as the frame
-- said), it moves there (a stack's: into its folder); anywhere else, or
-- onto a stack of the one it is shown in, it springs back to its slot.
local function dropped(path, x, y)
	local f = last_frame or {}
	local items = f.items or {}
	local me = items[file_key(path)]
	local area = me and me.area or { w = f.w or 0, h = f.h or 0 }
	local w, h = tile.size(opened and opened.pin.tile or defaults.tile)
	if me then
		w, h = me.rect.w, me.rect.h
	end
	local cx, cy = x * math.max(0, area.w - w) + w / 2, y * math.max(0, area.h - h) + h / 2
	local target
	-- Tiles are over the pins; the last on top.
	for _, e in ipairs(shown_entries()) do
		local i = items[file_key(e.path)]
		if e.kind == "dir" and e.path ~= path and i and inside(i.rect, cx, cy) then
			target = { dir = e.path, key = file_key(e.path) }
		end
	end
	if not target then
		for k = #pins, 1, -1 do
			local q = pins[k]
			local i = items[q.key]
			if i and inside(i.rect, cx, cy) and not q.missing then
				target = { dir = q.path, key = q.key, pin = q }
				break
			end
		end
	end
	-- Stacks group by name: onto another stack of the folder whose stack
	-- is open, it would land where it is.
	local sibling = target
		and target.pin
		and target.pin.stack
		and opened.pin.folder == target.pin.folder
		and opened.path == opened.pin.path
	if not target or sibling or target.dir == list.dirname(path) then
		-- Back to its slot.
		return redraw()
	end
	move_file(path, target.dir, target.key)
end

-- Drawing ----------------------------------------------------------------------

-- A pin: its folder and its name and how many, and with `git` its branch;
-- or a stack: its pile (how many on its badge), its name, and its folder's
-- under it.
local function pin_tree(p, is_open)
	local papers = {}
	for _, e in ipairs(p.papers or {}) do
		papers[#papers + 1] = { thumb = thumbs_of:get(e.path, e.mtime), icon = e.icon }
	end
	local label = p.name
	if not p.missing and not p.stack then
		label = label .. " · " .. #p.entries
	end
	local under
	if p.missing then
		under = ui.text({ "Not found", size = 11, color = theme.muted, max_lines = 1 })
	elseif p.stack or (p.git and p.branch) then
		local where = p.stack and p.folder.name or nil
		local branch = p.git and p.branch or nil
		local dirty = branch and p.dirty
		under = ui.row({
			gap = 4,
			align = "center",
			ui.text({
				(where and branch) and (where .. " · " .. branch) or where or branch,
				size = 11,
				color = theme.muted,
				max_lines = 1,
			}),
			dirty and ui.box({ key = "dirty", width = 7, height = 7, radius = 4, background = theme.accent }) or nil,
		})
	elseif #p.entries == 0 then
		under = ui.text({ "Empty", size = 11, color = theme.muted, max_lines = 1 })
	end
	local drawn = {
		key = "face:" .. p.id .. ":" .. (p.newest or ""),
		size = p.size,
		color = p.color,
		papers = papers,
		open = is_open,
		fresh = p.fresh,
		missing = p.missing,
	}
	local pic
	if p.stack then
		drawn.count = #p.entries
		drawn.rest = p.stack.rest
		pic = face.stack(drawn)
	else
		pic = face.pin(drawn)
	end
	return ui.col({
		align = "center",
		gap = 2,
		width = p.size + 40,
		opacity = p.missing and 0.6 or nil,
		pic,
		ui.text({ label, size = 12, weight = "medium", max_lines = 1, align = "center" }),
		under,
	})
end

-- The crumbs of the open folder's path, from its pin's: a stack's are its
-- folder's name (not a button: the folder is its stacks) and its own.
local function crumbs()
	local p = opened.pin
	local out = {}
	if p.stack then
		out[1] = { name = p.folder.name }
	end
	out[#out + 1] = { name = p.name, path = p.path }
	local rest = opened.path:sub(#p.path + 2)
	local at = p.path
	for part in rest:gmatch("[^/]+") do
		at = at .. "/" .. part
		out[#out + 1] = { name = part, path = at }
	end
	for _, c in ipairs(out) do
		local path = c.path
		if path then
			c.go = function()
				go(path, false)
			end
		end
	end
	return out
end

-- The papers a folder tile shows: plain, as many as it has files (up to
-- `peek`), as of its mtime.
local counted = {}
local function folder_papers(e, peek)
	local c = counted[e.path]
	if c and c.mtime == e.mtime then
		return c.papers
	end
	local l = shell.list(e.path)
	local n = 0
	for _, f in ipairs(l or {}) do
		if f.kind == "file" and not f.hidden then
			n = n + 1
		end
	end
	local out = {}
	for i = 1, math.min(peek, n) do
		out[i] = {}
	end
	counted[e.path] = { mtime = e.mtime, papers = out }
	return out
end

-- The panel and the tiles of the open page.
local function panel_items(frame, items, m)
	local p = opened.pin
	local o = look(p)
	local key = p.key
	local entries = shown_entries()
	local total = #entries
	local per = panel.per_page(o, total)
	opened.page = math.max(1, math.min(opened.page, pages()))
	local first = (opened.page - 1) * per
	local page = {}
	for i = first + 1, math.min(total, first + per) do
		page[#page + 1] = entries[i]
	end
	local w, h = panel.size(o, #page, total)
	-- Beside the pin, as the frame says where it and the widgets are.
	local pin = frame.items and frame.items[key]
	local at
	if pin then
		local area = pin.area or { w = frame.w, h = frame.h }
		local widgets = (frame.widgets or {})[pin.output] or {}
		local x, y = panel.place(pin.rect, area, w, h, widgets, PANEL_GAP)
		at = { x - pin.rect.x, y - pin.rect.y }
	else
		at = { p.size + 40 + PANEL_GAP, 0 }
	end
	local note
	if opened.err then
		note = "Not found"
	elseif total == 0 then
		note = "Empty"
	end
	items[#items + 1] = {
		key = PANEL,
		parent = key,
		at = at,
		from = key,
		grow = true,
		animate = true,
		tree = panel.tree({
			w = w,
			h = h,
			glass = p.glass,
			crumbs = crumbs(),
			back = opened.path ~= p.path and back or nil,
			page = opened.page,
			pages = pages(),
			turn = turn,
			close = close,
			note = note,
		}),
	}
	-- The tiles, for the panel's scheme: they are on it.
	local under = frame.items and (frame.items[PANEL] or frame.items[key])
	local scheme = under and under.scheme or frame.scheme
	local px = math.ceil(p.tile * (frame.scale or 1))
	local want = {}
	for i, e in ipairs(page) do
		local from = m.from
		if m.came_from == e.path then
			-- The folder we came out of comes back down from the header.
			from = { 0, -24 }
		end
		if e.kind == "file" then
			want[#want + 1] = e
		end
		items[#items + 1] = {
			key = file_key(e.path),
			parent = PANEL,
			at = panel.slot(o, i, total),
			from = from,
			animate = true,
			delay = m.stagger * (i - 1),
			movable = e.kind == "file",
			target = e.kind == "dir",
			tree = tile.tree(e, {
				tile = p.tile,
				scheme = scheme,
				thumb = e.kind == "file" and thumbs_of:get(e.path, e.mtime) or nil,
				color = p.color,
				papers = e.kind == "dir" and folder_papers(e, p.peek) or nil,
				actions = e.kind == "file" and file_actions(e) or nil,
				on_flip = e.kind == "file" and function(on_back)
					if opened then
						opened.flipped[e.path] = on_back or nil
					end
				end or nil,
			}),
		}
	end
	thumbs_of:want(want, px)
end

function D.desktop(frame)
	last_frame = frame
	local m = current_motion()
	local items = {}
	for _, p in ipairs(pins) do
		local place = places[p.id]
		local is_open = opened ~= nil and opened.pin == p
		items[#items + 1] = {
			key = p.key,
			output = place and place.output or p.output,
			x = place and place.x,
			y = place and place.y,
			movable = true,
			target = true,
			animate = true,
			tree = pin_tree(p, is_open),
		}
		-- A stack's front card is bigger than a folder's papers.
		local px = p.size * (p.stack and 0.6 or 0.4) * (frame.scale or 1)
		thumbs_of:want(p.papers or {}, math.ceil(px))
	end
	if opened then
		panel_items(frame, items, m)
	end
	return ui.items(items, { leaving = m.leaving })
end

-- Hooks --------------------------------------------------------------------------

local function pin_of(key)
	return key and by_key[key]
end

local function entry_of(key)
	local path = key and key:match("^file:(.*)$")
	if not path then
		return nil
	end
	for _, e in ipairs(opened and opened.entries or {}) do
		if e.path == path then
			return e
		end
	end
	return nil
end

function D.on_click(button, _, key)
	local p = pin_of(key)
	if p then
		if button == "left" then
			if opened and opened.pin == p then
				close()
			else
				open_pin(p)
			end
		elseif button == "middle" then
			run(files_argv, p.path)
		elseif button == "right" and opened and opened.pin == p then
			close()
		end
		return
	end
	if not opened then
		return
	end
	local e = entry_of(key)
	if e and button == "left" then
		if e.kind == "dir" then
			go(e.path, true)
		elseif not opened.flipped[e.path] then
			-- (On its back, only its buttons do anything.)
			open_file(e)
		end
	elseif e and button == "middle" and e.kind == "dir" then
		run(files_argv, e.path)
	elseif button == "right" and (key == PANEL or e) then
		if not back() then
			close()
		end
	end
end

function D.on_scroll(dir, _, key)
	if not opened or not (key == PANEL or entry_of(key)) then
		return
	end
	if dir == "down" or dir == "right" then
		turn(opened.page + 1)
	elseif dir == "up" or dir == "left" then
		turn(opened.page - 1)
	end
end

function D.on_move(key, x, y, output)
	local p = pin_of(key)
	if p then
		places[p.id] = { output = output, x = x, y = y }
		save()
		-- The panel goes beside it where it is now.
		return redraw()
	end
	local path = key:match("^file:(.*)$")
	if path and opened then
		dropped(path, x, y)
	end
end

-- Setup --------------------------------------------------------------------------

local function num(v, lo, hi, d)
	if type(v) ~= "number" then
		return d
	end
	return math.floor(math.max(lo, math.min(hi, v)))
end

-- A pin's options: its own over `base`; what is wrong is said with
-- `where` before.
local function options(t, base, where)
	local o = {}
	for k, v in pairs(base) do
		o[k] = v
	end
	if type(t.color) == "string" then
		o.color = t.color
	end
	if list.SORTS[t.sort] then
		o.sort = t.sort
	elseif t.sort ~= nil then
		print("folders: " .. where .. "sort: expected kind, name or newest")
	end
	for _, k in ipairs({ "hidden", "git", "glass", "close_on_open" }) do
		if type(t[k]) == "boolean" then
			o[k] = t[k]
		end
	end
	o.peek = num(t.peek, 0, 4, o.peek)
	o.size = num(t.size, 48, 256, o.size)
	o.tile = num(t.tile, 32, 256, o.tile)
	o.columns = num(t.columns, 1, 10, o.columns)
	o.rows = num(t.rows, 1, 10, o.rows)
	-- A page fits in the list with the pins and the panel.
	while o.columns * o.rows > 30 do
		o.rows = o.rows - 1
	end
	if type(t.output) == "string" then
		o.output = t.output
	end
	if t.stacks ~= nil then
		o.groups = stacks.parse(t.stacks, where)
	end
	o.depth = num(t.depth, 0, 8, o.depth)
	if t.rest == false or (type(t.rest) == "string" and t.rest ~= "") then
		o.rest = t.rest
	elseif t.rest ~= nil then
		print("folders: " .. where .. "rest: expected a name or false")
	end
	return o
end

function D.setup(o)
	local base = options(o, defaults, "")
	local wanted = o.pins
	if type(wanted) ~= "table" then
		wanted = type(o.path) == "string" and { { path = o.path, name = o.name } } or {}
	end
	for i, t in ipairs(wanted) do
		local where = "pins[" .. i .. "]: "
		if type(t) ~= "table" or type(t.path) ~= "string" or t.path == "" then
			print("folders: " .. where .. "a path is required")
		else
			local path = list.expand(t.path)
			if by_path[path] then
				print("folders: " .. where .. path .. " is pinned already")
			elseif #folders == MAX_PINS then
				print("folders: more than " .. MAX_PINS .. " pins; " .. path .. " and the rest are left out")
				break
			else
				local f = options(t, base, where)
				f.path = path
				f.name = type(t.name) == "string" and t.name or list.basename(path)
				f.made, f.pins = {}, {}
				for _, g in ipairs(f.groups or {}) do
					if f.rest and g.name == f.rest then
						print("folders: " .. where .. "rest: " .. f.rest .. " is a group's name; the rest are left out")
						f.rest = false
					end
				end
				folders[#folders + 1] = f
				by_path[path] = f
			end
		end
	end
	for name, v in pairs({ open = o.open, files = o.files }) do
		if type(v) == "string" then
			v = { v }
		end
		if type(v) == "table" and #v > 0 then
			if name == "open" then
				open_argv = v
			else
				files_argv = v
			end
		end
	end
	if type(o.state) == "string" then
		state_file = list.expand(o.state)
	else
		local home = os.getenv("XDG_STATE_HOME")
		if not home or home == "" then
			home = os.getenv("HOME") and (os.getenv("HOME") .. "/.local/state")
		end
		state_file = home and (home .. "/wl-shell/folders.json")
	end
	thumbs_of = thumbs.new({ on_change = redraw, tumbler = o.tumbler ~= false })
	load_places()
	for _, f in ipairs(folders) do
		refresh_folder(f)
		if f.git then
			git_status(f)
			watch_git(f)
		end
	end
end

return D

