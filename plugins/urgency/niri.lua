-- An urgency adapter for niri, the module `urgency.niri`:
--
--   [plugin.urgency]
--   adapter = "niri"
--
-- To change it, copy it to `urgency/niri.lua` in
-- ~/.config/wl-shell/plugins/ (earlier on the search path).
--
-- `niri msg -j event-stream` starts with every window, then sends what
-- changes. niri clears a window's urgency when it is focused.

local function window(w)
	return { id = w.id, app = w.app_id, urgent = w.is_urgent == true, focused = w.is_focused == true }
end

return {
	command = { "niri", "msg", "-j", "event-stream" },
	line = function(line, s)
		if not line:find('"Window', 1, true) then -- workspaces, outputs...
			return
		end
		local ok, e = pcall(shell.json.decode, line)
		if not ok or type(e) ~= "table" then
			return
		end
		if type(e.WindowsChanged) == "table" then
			local all = {}
			for _, w in ipairs(e.WindowsChanged.windows or {}) do
				all[#all + 1] = window(w)
			end
			s:all(all)
		elseif type(e.WindowOpenedOrChanged) == "table" then
			local w = window(e.WindowOpenedOrChanged.window or {})
			s:window(w.id, w)
			if w.focused then
				s:focus(w.id)
			end
		elseif type(e.WindowClosed) == "table" then
			s:closed(e.WindowClosed.id)
		elseif type(e.WindowFocusChanged) == "table" then
			s:focus(e.WindowFocusChanged.id)
		elseif type(e.WindowUrgencyChanged) == "table" then
			s:window(e.WindowUrgencyChanged.id, { urgent = e.WindowUrgencyChanged.urgent == true })
		end
	end,
}
