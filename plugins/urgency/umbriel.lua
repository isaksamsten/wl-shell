-- An urgency adapter for umbriel, the module `urgency.umbriel`:
--
--   [plugin.urgency]
--   adapter = "umbriel"
--
-- To change it, copy it to `urgency/umbriel.lua` in
-- ~/.config/wl-shell/plugins/ (earlier on the search path).
--
-- `umbriel subscribe windows` sends every window on any change. `urgent`
-- is umbriel's own (it clears it when the window is focused); `active` is
-- the focused window (`focused` is each workspace's remembered focus).

return {
	command = { "umbriel", "subscribe", "windows" },
	line = function(line, s)
		local ok, e = pcall(shell.json.decode, line)
		if not ok or type(e) ~= "table" or e.event ~= "windows" or type(e.data) ~= "table" then
			return
		end
		local all = {}
		for _, w in ipairs(e.data) do
			all[#all + 1] = { id = w.id, app = w.app_id, urgent = w.urgent == true, focused = w.active == true }
		end
		s:all(all)
	end,
}
