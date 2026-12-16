-- folders: listing a folder (`shell.list`), sorting it, and what kind each
-- file is (a MIME type for tumbler, an icon, a group for stacks) by its
-- name.

local L = {}

-- By extension: { MIME type, icon, group }. The groups are what a stack's
-- `kind` says (folders are `folder`).
local KINDS = {
	png = { "image/png", "image-x-generic", "image" },
	jpg = { "image/jpeg", "image-x-generic", "image" },
	jpeg = { "image/jpeg", "image-x-generic", "image" },
	webp = { "image/webp", "image-x-generic", "image" },
	gif = { "image/gif", "image-x-generic", "image" },
	svg = { "image/svg+xml", "image-x-generic", "image" },
	bmp = { "image/bmp", "image-x-generic", "image" },
	tif = { "image/tiff", "image-x-generic", "image" },
	tiff = { "image/tiff", "image-x-generic", "image" },
	heic = { "image/heic", "image-x-generic", "image" },
	avif = { "image/avif", "image-x-generic", "image" },
	jxl = { "image/jxl", "image-x-generic", "image" },
	mp4 = { "video/mp4", "video-x-generic", "video" },
	mkv = { "video/x-matroska", "video-x-generic", "video" },
	webm = { "video/webm", "video-x-generic", "video" },
	mov = { "video/quicktime", "video-x-generic", "video" },
	avi = { "video/x-msvideo", "video-x-generic", "video" },
	mp3 = { "audio/mpeg", "audio-x-generic", "audio" },
	flac = { "audio/flac", "audio-x-generic", "audio" },
	ogg = { "audio/ogg", "audio-x-generic", "audio" },
	opus = { "audio/ogg", "audio-x-generic", "audio" },
	wav = { "audio/x-wav", "audio-x-generic", "audio" },
	m4a = { "audio/mp4", "audio-x-generic", "audio" },
	pdf = { "application/pdf", "x-office-document", "document" },
	epub = { "application/epub+zip", "x-office-document", "document" },
	odt = { "application/vnd.oasis.opendocument.text", "x-office-document", "document" },
	doc = { "application/msword", "x-office-document", "document" },
	docx = {
		"application/vnd.openxmlformats-officedocument.wordprocessingml.document",
		"x-office-document",
		"document",
	},
	rtf = { "application/rtf", "x-office-document", "document" },
	ods = { "application/vnd.oasis.opendocument.spreadsheet", "x-office-spreadsheet", "document" },
	xls = { "application/vnd.ms-excel", "x-office-spreadsheet", "document" },
	xlsx = { "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", "x-office-spreadsheet", "document" },
	csv = { "text/csv", "x-office-spreadsheet", "document" },
	odp = { "application/vnd.oasis.opendocument.presentation", "x-office-presentation", "document" },
	ppt = { "application/vnd.ms-powerpoint", "x-office-presentation", "document" },
	pptx = {
		"application/vnd.openxmlformats-officedocument.presentationml.presentation",
		"x-office-presentation",
		"document",
	},
	txt = { "text/plain", "text-x-generic", "document" },
	md = { "text/markdown", "text-x-generic", "document" },
	zip = { "application/zip", "package-x-generic", "archive" },
	tar = { "application/x-tar", "package-x-generic", "archive" },
	gz = { "application/gzip", "package-x-generic", "archive" },
	xz = { "application/x-xz", "package-x-generic", "archive" },
	zst = { "application/zstd", "package-x-generic", "archive" },
	bz2 = { "application/x-bzip2", "package-x-generic", "archive" },
	["7z"] = { "application/x-7z-compressed", "package-x-generic", "archive" },
	rar = { "application/vnd.rar", "package-x-generic", "archive" },
	deb = { "application/vnd.debian.binary-package", "package-x-generic", "archive" },
	rpm = { "application/x-rpm", "package-x-generic", "archive" },
	iso = { "application/x-cd-image", "media-optical", "archive" },
	html = { "text/html", "text-html", "code" },
	htm = { "text/html", "text-html", "code" },
	css = { "text/css", "text-x-script", "code" },
	sh = { "application/x-shellscript", "text-x-script", "code" },
	py = { "text/x-python", "text-x-script", "code" },
	lua = { "text/x-lua", "text-x-script", "code" },
	rs = { "text/rust", "text-x-script", "code" },
	js = { "application/javascript", "text-x-script", "code" },
	ts = { "text/x-typescript", "text-x-script", "code" },
	c = { "text/x-csrc", "text-x-script", "code" },
	h = { "text/x-chdr", "text-x-script", "code" },
	cpp = { "text/x-c++src", "text-x-script", "code" },
	go = { "text/x-go", "text-x-script", "code" },
	json = { "application/json", "text-x-script", "code" },
	toml = { "application/toml", "text-x-script", "code" },
	yaml = { "application/yaml", "text-x-script", "code" },
	yml = { "application/yaml", "text-x-script", "code" },
	ttf = { "font/ttf", "font-x-generic", "font" },
	otf = { "font/otf", "font-x-generic", "font" },
	woff = { "font/woff", "font-x-generic", "font" },
	woff2 = { "font/woff2", "font-x-generic", "font" },
	desktop = { "application/x-desktop", "application-x-executable" },
	appimage = { "application/vnd.appimage", "application-x-executable" },
}

-- What kind of file `name` is: its MIME type (nil if unknown), icon and
-- group (nil if none). Folders are `folder`.
function L.kind(name, kind)
	if kind == "dir" then
		return "inode/directory", "folder", nil
	end
	local ext = name:match("%.([^.]+)$")
	local k = ext and KINDS[ext:lower()]
	if k then
		return k[1], k[2], k[3]
	end
	return nil, "text-x-generic", nil
end

-- `name` for comparing: lower case, numbers padded so "2" comes before
-- "10".
local function collate(name)
	return (name:lower():gsub("%d+", function(d)
		return string.format("%012d", tonumber(d) or 0)
	end))
end

-- The ways to sort.
L.SORTS = { kind = true, name = true, newest = true }

-- `entries` sorted: `kind` (folders first, then by name), `name`, or
-- `newest` (the last changed first).
function L.sort(entries, how)
	local keys = {}
	for _, e in ipairs(entries) do
		keys[e] = collate(e.name)
	end
	local function by_name(a, b)
		if keys[a] ~= keys[b] then
			return keys[a] < keys[b]
		end
		if a.name ~= b.name then
			return a.name < b.name
		end
		return a.path < b.path
	end
	table.sort(entries, function(a, b)
		if how == "newest" then
			if a.mtime ~= b.mtime then
				return a.mtime > b.mtime
			end
			return by_name(a, b)
		end
		if how == "kind" and (a.kind == "dir") ~= (b.kind == "dir") then
			return a.kind == "dir"
		end
		return by_name(a, b)
	end)
	return entries
end

-- The folder at `path` (absolute), sorted `how`, with dotfiles if
-- `hidden`, and the files of its subfolders down to `depth` (0 by
-- default; their folders are gone into, not listed): a list of { name,
-- path, dir (the folder below `path`, "" in it), depth, kind, size,
-- mtime, link, mime, icon, group }, with `truncated`; or nil and the
-- error.
function L.read(path, how, hidden, depth)
	depth = depth or 0
	local list, err = shell.list(path, { depth = depth, hidden = hidden == true })
	if not list then
		return nil, err
	end
	local out = { truncated = list.truncated }
	local base = path == "/" and "" or path
	for _, e in ipairs(list) do
		e.dir, e.depth = e.dir or "", e.depth or 0
		if (hidden or not e.hidden) and (e.depth == 0 or e.kind ~= "dir") then
			e.path = base .. "/" .. (e.dir ~= "" and e.dir .. "/" or "") .. e.name
			e.mime, e.icon, e.group = L.kind(e.name, e.kind)
			out[#out + 1] = e
		end
	end
	return L.sort(out, how), nil
end

-- The `n` newest files (not folders) of `entries`, newest first.
function L.newest(entries, n)
	local files = {}
	for _, e in ipairs(entries) do
		if e.kind == "file" then
			files[#files + 1] = e
		end
	end
	table.sort(files, function(a, b)
		if a.mtime ~= b.mtime then
			return a.mtime > b.mtime
		end
		return a.name < b.name
	end)
	local out = {}
	for i = 1, math.min(n, #files) do
		out[i] = files[i]
	end
	return out
end

-- `path` without a trailing slash, `~/` expanded.
function L.expand(path)
	if path:sub(1, 2) == "~/" or path == "~" then
		path = (os.getenv("HOME") or "") .. path:sub(2)
	end
	if #path > 1 then
		path = path:gsub("/+$", "")
	end
	return path
end

-- The last part of `path`.
function L.basename(path)
	return path:match("([^/]+)/*$") or path
end

-- The folder `path` is in.
function L.dirname(path)
	local d = path:match("^(.*)/[^/]*$")
	if not d or d == "" then
		return "/"
	end
	return d
end

-- A name not among `taken` (a set): `name`, else `name (2).ext`, and so
-- on.
function L.free_name(name, taken)
	if not taken[name] then
		return name
	end
	local stem, ext = name:match("^(.+)(%.[^.]+)$")
	if not stem then
		stem, ext = name, ""
	end
	for i = 2, 9999 do
		local candidate = string.format("%s (%d)%s", stem, i, ext)
		if not taken[candidate] then
			return candidate
		end
	end
	return nil
end

return L
