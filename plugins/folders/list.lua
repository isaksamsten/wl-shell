-- folders: listing a folder (`shell.list`), sorting it, and what kind each
-- file is (a MIME type for tumbler, an icon) by its name.

local L = {}

-- By extension: { MIME type, icon }.
local KINDS = {
	png = { "image/png", "image-x-generic" },
	jpg = { "image/jpeg", "image-x-generic" },
	jpeg = { "image/jpeg", "image-x-generic" },
	webp = { "image/webp", "image-x-generic" },
	gif = { "image/gif", "image-x-generic" },
	svg = { "image/svg+xml", "image-x-generic" },
	bmp = { "image/bmp", "image-x-generic" },
	tif = { "image/tiff", "image-x-generic" },
	tiff = { "image/tiff", "image-x-generic" },
	heic = { "image/heic", "image-x-generic" },
	avif = { "image/avif", "image-x-generic" },
	jxl = { "image/jxl", "image-x-generic" },
	mp4 = { "video/mp4", "video-x-generic" },
	mkv = { "video/x-matroska", "video-x-generic" },
	webm = { "video/webm", "video-x-generic" },
	mov = { "video/quicktime", "video-x-generic" },
	avi = { "video/x-msvideo", "video-x-generic" },
	mp3 = { "audio/mpeg", "audio-x-generic" },
	flac = { "audio/flac", "audio-x-generic" },
	ogg = { "audio/ogg", "audio-x-generic" },
	opus = { "audio/ogg", "audio-x-generic" },
	wav = { "audio/x-wav", "audio-x-generic" },
	m4a = { "audio/mp4", "audio-x-generic" },
	pdf = { "application/pdf", "x-office-document" },
	epub = { "application/epub+zip", "x-office-document" },
	odt = { "application/vnd.oasis.opendocument.text", "x-office-document" },
	doc = { "application/msword", "x-office-document" },
	docx = { "application/vnd.openxmlformats-officedocument.wordprocessingml.document", "x-office-document" },
	rtf = { "application/rtf", "x-office-document" },
	ods = { "application/vnd.oasis.opendocument.spreadsheet", "x-office-spreadsheet" },
	xls = { "application/vnd.ms-excel", "x-office-spreadsheet" },
	xlsx = { "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", "x-office-spreadsheet" },
	csv = { "text/csv", "x-office-spreadsheet" },
	odp = { "application/vnd.oasis.opendocument.presentation", "x-office-presentation" },
	ppt = { "application/vnd.ms-powerpoint", "x-office-presentation" },
	pptx = { "application/vnd.openxmlformats-officedocument.presentationml.presentation", "x-office-presentation" },
	zip = { "application/zip", "package-x-generic" },
	tar = { "application/x-tar", "package-x-generic" },
	gz = { "application/gzip", "package-x-generic" },
	xz = { "application/x-xz", "package-x-generic" },
	zst = { "application/zstd", "package-x-generic" },
	bz2 = { "application/x-bzip2", "package-x-generic" },
	["7z"] = { "application/x-7z-compressed", "package-x-generic" },
	rar = { "application/vnd.rar", "package-x-generic" },
	deb = { "application/vnd.debian.binary-package", "package-x-generic" },
	rpm = { "application/x-rpm", "package-x-generic" },
	iso = { "application/x-cd-image", "media-optical" },
	html = { "text/html", "text-html" },
	htm = { "text/html", "text-html" },
	sh = { "application/x-shellscript", "text-x-script" },
	py = { "text/x-python", "text-x-script" },
	lua = { "text/x-lua", "text-x-script" },
	rs = { "text/rust", "text-x-script" },
	js = { "application/javascript", "text-x-script" },
	ttf = { "font/ttf", "font-x-generic" },
	otf = { "font/otf", "font-x-generic" },
	woff2 = { "font/woff2", "font-x-generic" },
	txt = { "text/plain", "text-x-generic" },
	md = { "text/markdown", "text-x-generic" },
	desktop = { "application/x-desktop", "application-x-executable" },
	appimage = { "application/vnd.appimage", "application-x-executable" },
}

-- What kind of file `name` is: its MIME type (nil if unknown) and icon.
-- Folders are `folder`.
function L.kind(name, kind)
	if kind == "dir" then
		return "inode/directory", "folder"
	end
	local ext = name:match("%.([^.]+)$")
	local k = ext and KINDS[ext:lower()]
	if k then
		return k[1], k[2]
	end
	return nil, "text-x-generic"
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
		return a.name < b.name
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
-- `hidden`: a list of { name, path, kind, size, mtime, link, mime, icon },
-- with `truncated`; or nil and the error.
function L.read(path, how, hidden)
	local list, err = shell.list(path)
	if not list then
		return nil, err
	end
	local out = { truncated = list.truncated }
	for _, e in ipairs(list) do
		if hidden or not e.hidden then
			e.path = (path == "/" and "" or path) .. "/" .. e.name
			e.mime, e.icon = L.kind(e.name, e.kind)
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
