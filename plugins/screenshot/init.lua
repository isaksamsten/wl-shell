-- Screenshots: of a whole display, or of an area you draw, taken by the
-- dock itself (no grim or slurp) and saved as PNG files. Bind keys to its
-- topics, and pin it to keep the latest ones at hand.
--
--   [plugin.screenshot]              # The topics; required
--   # folder = "~/Pictures/Screenshots"
--
--   [widget.screenshot]              # Optional: pinned as @screenshot
--   name = "Screenshots"
--
-- Topics (`wl-dock emit --topic screenshot.draw`):
--
--   screenshot.screen   A display whole, at once. Payload: its name
--                       ("DP-1"); default the focused window's display
--   screenshot.draw     Draw the area to take, on any display: a drag
--                       draws it, its handles and the arrow keys adjust
--                       it, Enter (or a double click, or ✓) saves, Ctrl+C
--                       saves and copies, Escape cancels. A click before
--                       drawing takes that display whole
--
-- Either payload may also be JSON: { "output": "DP-1", "copy": false }.
-- As an ask (the topic in [messages] ask-topics), the reply is the
-- file's path; nothing if the user cancelled.
--
-- Options:
--   folder    Where they go (default $XDG_PICTURES_DIR/Screenshots, else
--             ~/Pictures/Screenshots); made when the first is saved
--   name      os.date format of a file's name, without .png (default
--             "Screenshot %Y-%m-%d %H-%M-%S")
--   copy      Copy each one to the clipboard too (default true)
--   notify    Show a banner with the new one (default true)
--   recent    Screenshots the widget's popup shows (default 6, 0–12)
--   open      argv that opens one, the path added (default ["xdg-open"])
--
-- The widget shows the newest screenshot as its icon (a camera while
-- there is none). A click opens the popup: Screen and Area buttons, the
-- recent screenshots, and the folder. A click on a screenshot opens it,
-- a drag drags the file out (into a chat, a mail, a file manager); a
-- right click, or its ⋯, turns it over to Copy Path, Show in Folder and
-- Move to Trash. A middle click on the widget draws an area at once. The
-- popup's Screen takes the display the dock is on.

local ui, theme = shell.ui, shell.theme
local thumbs = require("shell.thumbs")

local P = {
	api = 1,
	popup_on = "click",
	topics = { "screenshot.screen", "screenshot.draw" },
}

-- Options ----------------------------------------------------------------------

local folder
local name_format = "Screenshot %Y-%m-%d %H-%M-%S"
local copy = true
local notify = true
local recent_count = 6
local open_argv = { "xdg-open" }
local MAX_RECENT = 12 -- the dock keeps 16 decoded images

-- Paths --------------------------------------------------------------------------

local function home()
	return os.getenv("HOME") or ""
end

local function expand(path)
	if path == "~" then
		return home()
	end
	if path:sub(1, 2) == "~/" then
		return home() .. path:sub(2)
	end
	return path
end

local function tilde(path)
	local h = home()
	if h ~= "" and (path == h or path:sub(1, #h + 1) == h .. "/") then
		return "~" .. path:sub(#h + 1)
	end
	return path
end

-- $XDG_PICTURES_DIR from user-dirs.dirs, else ~/Pictures.
local function pictures()
	local config = os.getenv("XDG_CONFIG_HOME")
	if not config or config:sub(1, 1) ~= "/" then
		config = home() .. "/.config"
	end
	local text = shell.read(config .. "/user-dirs.dirs") or ""
	local dir = text:match('\nXDG_PICTURES_DIR="([^"\n]*)"') or text:match('^XDG_PICTURES_DIR="([^"\n]*)"')
	if dir then
		dir = dir:gsub("^%$HOME", home())
		if dir:sub(1, 1) == "/" and dir ~= home() and dir ~= home() .. "/" then
			return (dir:gsub("/+$", ""))
		end
	end
	return home() .. "/Pictures"
end

local function uri(path)
	return thumbs.uri(path)
end

local function basename(path)
	return path:match("([^/]*)$")
end

-- Times --------------------------------------------------------------------------

-- "Just now", "5 min ago", "14:05", "Yesterday", "Tuesday", "3 Mar".
-- t is a file's mtime, which has a fraction; os.date wants an integer.
local function ago(t)
	t = math.floor(t)
	local now = os.time()
	local s = now - t
	if s < 60 then
		return "Just now"
	end
	if s < 3600 then
		return (s // 60) .. " min ago"
	end
	local today, then_ = os.date("*t", now), os.date("*t", t)
	if today.year == then_.year and today.yday == then_.yday then
		return os.date("%H:%M", t)
	end
	local days = (
		os.time({ year = today.year, month = today.month, day = today.day, hour = 12 })
		- os.time({ year = then_.year, month = then_.month, day = then_.day, hour = 12 })
	) // 86400
	if days == 1 then
		return "Yesterday"
	end
	if days < 7 then
		return os.date("%A", t)
	end
	return (os.date(then_.year == today.year and "%e %b" or "%e %b %Y", t):gsub("^%s+", ""))
end

-- The folder's screenshots -------------------------------------------------------

local IMAGES = { png = "image/png", jpg = "image/jpeg", jpeg = "image/jpeg", webp = "image/webp" }

-- The newest first: { path, name, mtime, size, mime }.
local shots = {}
local names = {} -- every file name in the folder, for free names
local watching

local pics = thumbs.new({
	on_change = function()
		shell.redraw()
	end,
})

-- What shows for `s`: its thumbnail, else the file itself.
local function picture(s)
	return pics:get(s.path, s.mtime) or s.path
end

local function rescan()
	local entries = shell.list(folder)
	local list = {}
	names = {}
	for _, e in ipairs(entries or {}) do
		names[e.name] = true
		local ext = (e.name:match("%.([^.]+)$") or ""):lower()
		if e.kind == "file" and not e.hidden and IMAGES[ext] then
			list[#list + 1] = {
				path = folder .. "/" .. e.name,
				name = e.name,
				mtime = e.mtime or 0,
				size = e.size or 0,
				mime = IMAGES[ext],
			}
		end
	end
	table.sort(list, function(a, b)
		if a.mtime ~= b.mtime then
			return a.mtime > b.mtime
		end
		return a.name > b.name
	end)
	shots = {}
	for i = 1, math.min(#list, math.max(recent_count, 1)) do
		shots[i] = list[i]
	end
	pics:want(shots, 256)
	shell.redraw()
end

-- Watch the folder once it exists (it is made with the first screenshot).
local function watch()
	if watching then
		return
	end
	watching = shell.watch(folder, rescan)
end

-- A free path for a screenshot taken now.
local function free_path()
	local base = os.date(name_format):gsub("/", "-")
	if base == "" then
		base = "Screenshot"
	end
	local name, n = base .. ".png", 2
	while names[name] do
		name = base .. " (" .. n .. ").png"
		n = n + 1
	end
	names[name] = true
	return folder .. "/" .. name
end

-- Opening ------------------------------------------------------------------------

local function run(argv)
	local ok, err = shell.run(argv)
	if not ok then
		print(tostring(argv[1]) .. ": " .. tostring(err))
	end
end

local function open(path)
	local argv = {}
	for i, a in ipairs(open_argv) do
		argv[i] = a
	end
	argv[#argv + 1] = path
	run(argv)
end

-- Show `path` selected in the file manager, else open its folder.
local function show(path)
	local ok = pcall(function()
		shell.dbus.session():call({
			dest = "org.freedesktop.FileManager1",
			path = "/org/freedesktop/FileManager1",
			iface = "org.freedesktop.FileManager1",
			method = "ShowItems",
			signature = "ass",
			args = { { uri(path) }, "" },
			on_reply = function(_, e)
				if e then
					run({ "xdg-open", folder })
				end
			end,
		})
	end)
	if not ok then
		run({ "xdg-open", folder })
	end
end

-- Taking -------------------------------------------------------------------------

-- The newest one taken here, for the banner and the icon's entrance.
local last -- { path, name, width, height, copied }
local popup_output -- the dock the popup is open on

-- Take one: `mode` 'screen' or 'area'; `opts.output`, `opts.copy`;
-- `done(path)` or `done(nil, why)`.
local function take(mode, opts, done)
	opts = opts or {}
	done = done or function() end
	if not shell.screenshot then
		return done(nil, "this host takes no screenshots")
	end
	rescan()
	local path = free_path()
	local copying = copy
	if opts.copy ~= nil then
		copying = opts.copy == true
	end
	shell.screenshot({ mode = mode, output = opts.output, path = path, copy = copying }, function(shot, why)
		if not shot then
			names[basename(path)] = nil
			if why ~= "cancelled" then
				print("screenshot: " .. tostring(why))
			end
			return done(nil, why)
		end
		last = {
			path = shot.path,
			name = basename(shot.path),
			width = shot.width,
			height = shot.height,
			copied = copying,
		}
		watch()
		rescan()
		if notify and shell.banner then
			shell.banner.show({ key = "shot", timeout = 6000 })
		end
		done(shot.path)
	end)
end

-- Messages ------------------------------------------------------------------------

local function trim(s)
	s = s:match("^%s*(.-)%s*$")
	return s ~= "" and s or nil
end

function P.on_message(msg, reply)
	local opts = {}
	local p = msg.payload
	if type(p) == "table" then
		opts.output = type(p.output) == "string" and trim(p.output) or nil
		if type(p.copy) == "boolean" then
			opts.copy = p.copy
		end
	elseif type(p) == "string" then
		opts.output = trim(p)
	end
	local mode = msg.topic == "screenshot.screen" and "screen" or "area"
	if mode == "area" then
		opts.output = nil
	end
	take(mode, opts, function(path, why)
		if not reply then
			return
		end
		if path then
			reply(path)
		elseif why == "cancelled" then
			reply.cancel()
		else
			reply(nil, { exit = 1, stderr = "screenshot: " .. tostring(why) })
		end
	end)
end

-- The banner ----------------------------------------------------------------------

function P.banner()
	if not last then
		return nil
	end
	local details = last.width .. " × " .. last.height
	if last.copied then
		details = details .. " · Copied"
	end
	return ui.button({
		key = "card",
		variant = "ghost",
		-- The card pads the tree already.
		padding = 4,
		on_click = function()
			open(last.path)
			shell.banner.close("shot")
		end,
		ui.row({
			gap = 12,
			align = "center",
			ui.image({ src = last.path, width = 96, height = 60, fit = "cover", radius = 6 }),
			ui.col({
				grow = 1,
				gap = 2,
				ui.text({ "Screenshot saved", weight = "medium" }),
				ui.text({ last.name, style = "caption", color = theme.muted, max_lines = 1 }),
				ui.text({ details, style = "caption", color = theme.muted }),
			}),
			ui.button({
				key = "folder",
				icon = "folder-symbolic",
				variant = "ghost",
				tooltip = "Show in folder",
				on_click = function()
					show(last.path)
					shell.banner.close("shot")
				end,
			}),
		}),
	})
end

-- The widget -----------------------------------------------------------------------

local function camera(c, x, y, s, body, lens)
	-- A camera `s` wide at (x, y), its top left.
	local h = s * 0.68
	c:rect({ x = x + s * 0.3, y = y, w = s * 0.32, h = s * 0.16, radius = s * 0.05, fill = body })
	c:rect({ x = x, y = y + s * 0.1, w = s, h = h, radius = s * 0.14, fill = body })
	local cx, cy = x + s / 2, y + s * 0.1 + h / 2
	c:circle({ x = cx, y = cy, r = s * 0.25, fill = lens })
	c:circle({ x = cx, y = cy, r = s * 0.16, fill = body })
	c:circle({ x = cx - s * 0.05, y = cy - s * 0.05, r = s * 0.045, fill = "#ffffffaa" })
	c:circle({ x = x + s * 0.84, y = y + s * 0.26, r = s * 0.045, fill = theme.accent })
end

local function hex2(v)
	return string.format("%02x", math.floor(math.max(0, math.min(1, v)) * 255 + 0.5))
end

function P.icon()
	if shell.app then
		return nil
	end
	local newest = shots[1]
	if not newest then
		return ui.canvas({
			draw = function(c)
				camera(c, 12, 20, 76, "#3d3d45", "#d8d8dc")
			end,
		})
	end
	local src = picture(newest)
	-- A new one drops in with a flash.
	return ui.canvas({
		key = "shot:" .. newest.name .. ":" .. newest.mtime,
		frames = 24,
		value = 1,
		from = (last and last.path == newest.path) and 0 or nil,
		transition = 700,
		draw = function(c, t)
			local grow = 1 + 0.35 * (1 - t) ^ 2
			c:save()
			c:translate(48, 46)
			c:scale(grow)
			c:rotate(-0.08 * t)
			c:rect({ x = -40, y = -29, w = 80, h = 58, radius = 5, fill = "#ffffff", stroke = "#c7c7cc", width = 1 })
			c:image({ src = src, x = -36, y = -25, w = 72, h = 50, radius = 3 })
			if t < 1 then
				c:rect({ x = -40, y = -29, w = 80, h = 58, radius = 5, fill = "#ffffff" .. hex2((1 - t) ^ 1.5) })
			end
			c:restore()
			c:circle({ x = 78, y = 76, r = 17, fill = theme.accent })
			camera(c, 67, 67, 22, "#ffffff", theme.accent)
		end,
	})
end

function P.label()
	if shell.app then
		return nil
	end
	local newest = shots[1]
	return newest and ("Screenshots · " .. ago(newest.mtime)) or "Screenshots"
end

function P.on_open(output)
	popup_output = output
	rescan()
end

function P.on_click(button)
	if button == "middle" then
		take("area")
	end
end

-- Move `s` to the Trash; the folder's watch rescans.
local function trash(s)
	run({ "gio", "trash", "--", s.path })
end

-- A recent screenshot: its front opens it (a click) or drags the file out
-- (a drag); a right click, or the ⋯ that shows on hover, turns it over to
-- its actions.
local function shot_cell(s)
	return ui.flip({
		key = "shot:" .. s.name,
		ui.col({
			key = "front:" .. s.name,
			gap = 3,
			padding = 3,
			radius = 6,
			hover = { background = theme.hover },
			on_click = function()
				open(s.path)
			end,
			drag = { path = s.path },
			ui.stack({
				align = "top-right",
				ui.image({ src = picture(s), fit = "cover", width = "100%", height = 58, radius = 4 }),
				ui.button({
					key = "more:" .. s.name,
					shown = "hover",
					flip = true,
					icon = "view-more-symbolic",
					variant = "overlay",
					padding = 2,
					tooltip = "More",
				}),
			}),
			ui.text({ ago(s.mtime), style = "caption", color = theme.muted, max_lines = 1, align = "center" }),
		}),
		-- The back: the actions, in the front's size.
		ui.grid({
			columns = 2,
			gap = 2,
			padding = 3,
			align = "center",
			ui.button({
				key = "copy:" .. s.name,
				icon = "edit-copy-symbolic",
				tooltip = "Copy Path",
				on_click = function()
					shell.clipboard(s.path)
				end,
			}),
			ui.button({
				key = "show:" .. s.name,
				icon = "folder-symbolic",
				tooltip = "Show in Folder",
				on_click = function()
					show(s.path)
				end,
			}),
			ui.button({
				key = "trash:" .. s.name,
				icon = "user-trash-symbolic",
				tooltip = "Move to Trash",
				on_click = function()
					trash(s)
				end,
			}),
			ui.button({
				key = "back:" .. s.name,
				icon = "go-previous-symbolic",
				tooltip = "Back",
				flip = true,
			}),
		}),
	})
end

function P.popup()
	local body = {
		padding = 12,
		gap = 10,
		width = 320,
		ui.row({
			gap = 8,
			ui.button({
				key = "screen",
				icon = "video-display-symbolic",
				label = "Screen",
				variant = "filled",
				grow = 1,
				on_click = function()
					take("screen", { output = popup_output })
				end,
			}),
			ui.button({
				key = "area",
				icon = "edit-select-all-symbolic",
				label = "Area",
				grow = 1,
				on_click = function()
					take("area")
				end,
			}),
		}),
	}
	if recent_count > 0 then
		if #shots == 0 then
			body[#body + 1] = ui.text({ "No screenshots yet", style = "muted", align = "center" })
		else
			local grid = { columns = { "1fr", "1fr", "1fr" }, gap = 4, row_gap = 4, width = "100%" }
			for i, s in ipairs(shots) do
				if i > recent_count then
					break
				end
				grid[#grid + 1] = shot_cell(s)
			end
			body[#body + 1] = ui.grid(grid)
		end
	end
	body[#body + 1] = ui.row({
		gap = 8,
		align = "center",
		ui.text({ tilde(folder), style = "caption", color = theme.muted, max_lines = 1, grow = 1 }),
		ui.button({
			key = "folder",
			icon = "folder-symbolic",
			label = "Open folder",
			variant = "ghost",
			on_click = function()
				run({ "xdg-open", folder })
			end,
		}),
	})
	return ui.col(body)
end

-- Setup ------------------------------------------------------------------------------

function P.setup(opts)
	if type(opts.folder) == "string" and opts.folder ~= "" then
		folder = expand(opts.folder):gsub("/+$", "")
		if folder:sub(1, 1) ~= "/" then
			print("folder: expected an absolute path or ~/…; using the default")
			folder = nil
		end
	end
	folder = folder or (pictures() .. "/Screenshots")
	if type(opts.name) == "string" and opts.name ~= "" then
		name_format = opts.name
	end
	if type(opts.copy) == "boolean" then
		copy = opts.copy
	end
	if type(opts.notify) == "boolean" then
		notify = opts.notify
	end
	if type(opts.recent) == "number" then
		recent_count = math.max(0, math.min(MAX_RECENT, math.floor(opts.recent)))
	end
	if type(opts.open) == "string" and opts.open ~= "" then
		open_argv = { opts.open }
	elseif type(opts.open) == "table" and #opts.open > 0 then
		open_argv = {}
		for _, a in ipairs(opts.open) do
			open_argv[#open_argv + 1] = tostring(a)
		end
	end
	watch()
	rescan()
	-- The label says how long ago the newest was taken.
	shell.every(60 * 1000, shell.redraw)
end

return P
