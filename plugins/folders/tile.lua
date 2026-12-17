-- folders: a file (or folder) in the panel, as a tile of its own: its
-- thumbnail (rounded, with a shadow) or its type's icon, a folder's face
-- for a folder, and its name under it on two lines at most (one, over the
-- subfolder it is in, for a stack's file from one). Drawn for the panel's
-- scheme, which it is on, not for the wallpaper under it. A file's tile
-- has a back with its actions: a right click, or the ⋯ that shows on
-- hover, turns it over.

local ui = shell.ui
local face = require("folders.face")
local T = {}

-- Colors for a scheme: text, muted text, and under a hovered tile.
T.PALETTES = {
	dark = { text = "#ffffff", muted = "#ffffff99", hover = "#ffffff2e" },
	light = { text = "#1f1f1f", muted = "#1f1f1f99", hover = "#0000001f" },
}

-- Its size: `tile` the picture's, with room for the name.
function T.size(tile)
	return tile + 28, tile + 48
end

-- The tile of entry `e` (from list.lua): `o.tile`, `o.scheme`, `o.thumb`
-- (a picture of it, if any), `o.color` and `o.papers` for a folder; with
-- `e.dir` (not ""), the subfolder it is in under its name. With
-- `o.actions` (a list of { key, icon, tooltip, on_click }), it has a back
-- with them, and `o.on_flip(back)` hears it turn.
function T.tree(e, o)
	local front = T.front(e, o)
	if not o.actions then
		return front
	end
	return ui.flip({ key = "flip", on_flip = o.on_flip, front, T.back(e, o) })
end

-- Its front: the picture and the name.
function T.front(e, o)
	local w, h = T.size(o.tile)
	local pal = T.PALETTES[o.scheme] or T.PALETTES.dark
	local where = e.dir ~= nil and e.dir ~= "" and e.dir or nil
	local picture
	if e.kind == "dir" then
		picture = face.folder({ size = o.tile, color = o.color, papers = o.papers })
	elseif o.thumb then
		picture =
			ui.image({ src = o.thumb, fit = "contain", radius = 6, width = o.tile, height = o.tile, shadow = true })
	else
		picture = ui.icon({ e.icon or "text-x-generic", size = math.floor(o.tile * 0.7) })
	end
	return ui.box({
		key = "tile",
		width = w,
		height = h,
		radius = 10,
		hover = { background = pal.hover },
		ui.col({
			align = "center",
			gap = 4,
			padding = { 6, 4, 4, 4 },
			ui.stack({
				width = o.tile,
				height = o.tile,
				align = "top-right",
				-- The picture centered (the stack's top-right is the ⋯'s).
				ui.col({ width = o.tile, height = o.tile, align = "center", justify = "center", picture }),
				o.actions and ui.button({
					key = "more",
					shown = "hover",
					flip = true,
					variant = "overlay",
					icon = "view-more-symbolic",
					padding = 2,
					tooltip = "More",
				}) or nil,
			}),
			ui.text({
				e.name,
				size = 12,
				max_lines = where and 1 or 2,
				align = "center",
				color = pal.text,
				width = w - 8,
			}),
			where and ui.text({
				where,
				size = 10,
				max_lines = 1,
				align = "center",
				color = pal.muted,
				width = w - 8,
			}) or nil,
		}),
	})
end

-- Its back, in the front's size: its name (with room for it) over its
-- actions, two to a row, and a button that turns it back.
function T.back(e, o)
	local w, h = T.size(o.tile)
	local pal = T.PALETTES[o.scheme] or T.PALETTES.dark
	local buttons = {}
	for _, a in ipairs(o.actions) do
		buttons[#buttons + 1] = ui.button({ key = a.key, icon = a.icon, tooltip = a.tooltip, on_click = a.on_click })
	end
	buttons[#buttons + 1] = ui.button({ key = "back", icon = "go-previous-symbolic", tooltip = "Back", flip = true })
	buttons.columns, buttons.gap = 2, 2
	return ui.box({
		width = w,
		height = h,
		radius = 10,
		background = pal.hover,
		ui.col({
			align = "center",
			justify = "center",
			gap = 4,
			padding = 4,
			width = w,
			height = h,
			o.tile >= 56 and ui.text({
				e.name,
				size = 11,
				max_lines = 1,
				align = "center",
				color = pal.text,
				width = w - 8,
			}) or nil,
			ui.grid(buttons),
		}),
	})
end

return T
