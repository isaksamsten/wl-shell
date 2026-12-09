-- Agent: approve or deny a coding agent's tool calls (Claude Code, Codex)
-- from a prompt that opens out of the dock, with a preview of what the
-- tool would do, and its notifications as the dock's.
--
-- Copy this folder to plugins/agent/ next to your wl-dock config.
-- See plugins/agent/README.md in the wl-shell repository for setup.
--
--   [plugin.agent]
--   terminal = "foot"           # The terminal the agents run in
--
--   [messages]
--   ask-topics = ["agent.permission"]
--
-- The agents' hooks run `wl-dock ask --topic agent.permission --set
-- agent=claude` (or `agent=codex`) and `wl-dock emit --topic agent.notify
-- --set agent=claude`.
--
-- A prompt never takes the keyboard by itself: click it, or bind
-- `wl-dock area --focus`, then Return allows and Escape denies.
-- **Terminal** answers nothing and raises the agent's terminal, where the
-- agent then asks as it would without the hook. So does a prompt that
-- closes without an answer, an agent this plugin doesn't know, and a
-- dock that isn't running: silence is never approval.
--
-- Options:
--   color          Attention color while a prompt waits (default "#e5a50a")
--   notify         Attention color for agent.notify without the
--                  notifications plugin (default "accent")
--   terminal       App ID of the terminal the agents run in, for
--                  **Terminal** (default: no such button)
--   preview_lines  Lines of a preview before it is cut (default 40)
--   log            Decisions go into the notification history (default true)

local ui, theme = shell.ui, shell.theme

local HOME = os.getenv("HOME") or ""
local ADD, DEL = "#2ea04340", "#f8514940"
-- Lines of context around a change.
local CONTEXT = 2

local opts = {
	color = "#e5a50a",
	notify = "accent",
	terminal = nil,
	preview_lines = 40,
	log = true,
}

-- What each agent's hook wants to read back. `decide(allow, why)` is the
-- reply to its PermissionRequest hook.
local function decide(allow, why)
	return {
		hookSpecificOutput = {
			hookEventName = "PermissionRequest",
			decision = allow and { behavior = "allow" } or { behavior = "deny", message = why },
		},
	}
end

local AGENTS = {
	claude = { name = "Claude Code", decide = decide },
	-- The same shape; Codex fails closed on updatedInput, so never that.
	codex = { name = "Codex", decide = decide },
}

local P = { topics = { "agent.permission", "agent.notify", "notifications.action" } }

local prompts = {} -- by area key
local count = 0 -- prompts opened, for their keys
local MAX_PROMPTS = 16

-- -- text ----------------------------------------------------------------------

local function str(v)
	if type(v) == "string" then
		return v
	end
	if type(v) == "number" then
		return tostring(v)
	end
end

local function escape(s)
	return (s:gsub("&", "&amp;"):gsub("<", "&lt;"):gsub(">", "&gt;"))
end

local function tilde(path)
	if not path then
		return nil
	end
	if HOME ~= "" and (path == HOME or path:sub(1, #HOME + 1) == HOME .. "/") then
		return "~" .. path:sub(#HOME + 1)
	end
	return path
end

local function basename(path)
	return path and path:match("([^/]+)/*$") or nil
end

local function split(s)
	local lines = {}
	s = (str(s) or ""):gsub("\t", "    ")
	for line in (s .. "\n"):gmatch("(.-)\r?\n") do
		lines[#lines + 1] = line
	end
	if #lines > 1 and lines[#lines] == "" then
		lines[#lines] = nil
	end
	return lines
end

local function first_line(s, max)
	s = str(s)
	if not s then
		return nil
	end
	s = s:match("^%s*(.-)%s*$"):match("^[^\n]*")
	if #s > max then
		local cut = max
		while cut > 0 and (s:byte(cut + 1) or 0) & 0xC0 == 0x80 do
			cut = cut - 1
		end
		s = s:sub(1, cut) .. "…"
	end
	return s ~= "" and s or nil
end

-- `v` as indented JSON, a line each, at most `max` lines.
local function json_lines(v, max)
	local lines = {}
	local function put(text)
		if #lines < max then
			lines[#lines + 1] = text
		end
	end
	local function walk(v, ind, lead, tail)
		if #lines >= max then
			return
		end
		if type(v) ~= "table" then
			put(ind .. lead .. (type(v) == "string" and shell.json.encode(v) or tostring(v)) .. tail)
			return
		end
		local array = #v > 0 or next(v) == nil
		local keys = {}
		if not array then
			for k in pairs(v) do
				keys[#keys + 1] = k
			end
			table.sort(keys, function(a, b)
				return tostring(a) < tostring(b)
			end)
		end
		local n = array and #v or #keys
		if n == 0 then
			put(ind .. lead .. (array and "[]" or "{}") .. tail)
			return
		end
		put(ind .. lead .. (array and "[" or "{"))
		for i = 1, n do
			local sep = i < n and "," or ""
			if array then
				walk(v[i], ind .. "  ", "", sep)
			else
				walk(v[keys[i]], ind .. "  ", shell.json.encode(tostring(keys[i])) .. ": ", sep)
			end
		end
		put(ind .. (array and "]" or "}") .. tail)
	end
	walk(v, "", "", "")
	return lines
end

-- -- previews ------------------------------------------------------------------

-- Lines of `old` → `new`: what changed, with a little context.
local function diff(old, new, out)
	local a, b = split(old), split(new)
	local pre = 0
	while pre < #a and pre < #b and a[pre + 1] == b[pre + 1] do
		pre = pre + 1
	end
	local suf = 0
	while suf < #a - pre and suf < #b - pre and a[#a - suf] == b[#b - suf] do
		suf = suf + 1
	end
	if pre > CONTEXT then
		out[#out + 1] = { "  …", color = theme.muted }
	end
	for i = math.max(1, pre - CONTEXT + 1), pre do
		out[#out + 1] = "  " .. a[i]
	end
	for i = pre + 1, #a - suf do
		out[#out + 1] = { "- " .. a[i], background = DEL }
	end
	for i = pre + 1, #b - suf do
		out[#out + 1] = { "+ " .. b[i], background = ADD }
	end
	for i = #a - suf + 1, math.min(#a, #a - suf + CONTEXT) do
		out[#out + 1] = "  " .. a[i]
	end
	if suf > CONTEXT then
		out[#out + 1] = { "  …", color = theme.muted }
	end
end

-- A patch's lines, colored.
local function patch(text, out)
	for _, line in ipairs(split(text)) do
		if line:match("^%*%*%*") or line:match("^@@") then
			out[#out + 1] = { line, color = theme.accent }
		elseif line:match("^%+") then
			out[#out + 1] = { line, background = ADD }
		elseif line:match("^%-") then
			out[#out + 1] = { line, background = DEL }
		else
			out[#out + 1] = line
		end
	end
end

-- A command: a string, or an argv (`bash -lc '…'` shows the script).
local function command(c)
	if type(c) == "table" then
		if #c == 3 and (c[2] == "-c" or c[2] == "-lc") then
			return str(c[3]) or ""
		end
		local parts = {}
		for _, a in ipairs(c) do
			parts[#parts + 1] = str(a) or ""
		end
		return table.concat(parts, " ")
	end
	return str(c) or ""
end

-- What the agent wants to do, as a phrase: "run a command".
local function what(tool, input)
	local file = basename(str(input.file_path) or str(input.path)) or "a file"
	if tool == "Bash" or tool == "exec_command" or tool == "shell" then
		return "run a command"
	elseif tool == "Edit" or tool == "MultiEdit" or tool == "NotebookEdit" then
		return "edit " .. file
	elseif tool == "Write" then
		return "write " .. file
	elseif tool == "Read" then
		return "read " .. file
	elseif tool == "apply_patch" then
		return "apply a patch"
	elseif tool == "WebFetch" then
		return "fetch a page"
	elseif tool == "WebSearch" then
		return "search the web"
	end
	local server, name = tool:match("^mcp__(.-)__(.+)$")
	if server then
		return "use " .. name .. " (" .. server .. ")"
	end
	return "use " .. tool
end

-- One line saying what the call is, for the history.
local function gist(tool, input)
	if tool == "Bash" or tool == "exec_command" or tool == "shell" then
		return first_line(command(input.command), 200)
	end
	return tilde(str(input.file_path) or str(input.path))
		or str(input.url)
		or str(input.query)
		or (tool == "apply_patch" and first_line(command(input.command or input.patch), 200))
		or nil
end

-- The preview's nodes: a text or two, and lines of code.
local function preview(tool, input)
	local texts, lines = {}, {}
	local function text(t, style)
		if t and t ~= "" then
			texts[#texts + 1] = ui.text({ t, style = style, max_lines = 3 })
		end
	end
	if tool == "Bash" or tool == "exec_command" or tool == "shell" then
		text(str(input.description) or str(input.justification), "muted")
		for _, l in ipairs(split(command(input.command or input.cmd))) do
			lines[#lines + 1] = l
		end
	elseif tool == "Edit" then
		text(tilde(str(input.file_path)), "code")
		if input.replace_all == true then
			text("Every occurrence", "muted")
		end
		diff(input.old_string, input.new_string, lines)
	elseif tool == "MultiEdit" then
		text(tilde(str(input.file_path)), "code")
		for i, e in ipairs(type(input.edits) == "table" and input.edits or {}) do
			if i > 1 then
				lines[#lines + 1] = { "", background = theme.divider }
			end
			if type(e) == "table" then
				diff(e.old_string, e.new_string, lines)
			end
		end
	elseif tool == "Write" then
		text(tilde(str(input.file_path)), "code")
		for _, l in ipairs(split(input.content)) do
			lines[#lines + 1] = l
		end
	elseif tool == "apply_patch" then
		patch(command(input.command or input.patch or input.input), lines)
	elseif tool == "WebFetch" then
		text(str(input.url), "code")
		text(str(input.prompt), "muted")
	elseif tool == "WebSearch" then
		text(str(input.query), "code")
	else
		lines = json_lines(input, opts.preview_lines + 1)
	end
	local more = math.max(0, #lines - opts.preview_lines)
	while #lines > opts.preview_lines do
		lines[#lines] = nil
	end
	local nodes = { gap = 6, width = "100%" }
	for _, t in ipairs(texts) do
		nodes[#nodes + 1] = t
	end
	if #lines > 0 then
		nodes[#nodes + 1] = ui.box({
			variant = "inset",
			width = "100%",
			ui.scroll({ key = "preview", max_height = 320, ui.code({ lines = lines }) }),
		})
	end
	if more > 0 then
		nodes[#nodes + 1] = ui.text({ "+" .. more .. (more == 1 and " more line" or " more lines"), style = "caption" })
	end
	return ui.col(nodes)
end

-- -- prompts -------------------------------------------------------------------

local function log(p, verb)
	if not opts.log then
		return
	end
	local where = p.project and (" in " .. p.project) or ""
	shell.emit("notifications.post", {
		app = p.who,
		summary = verb .. " " .. p.tool .. where,
		body = escape(gist(p.tool, p.input) or ""),
		icon = "utilities-terminal-symbolic",
		quiet = true,
	})
end

local function finish(p)
	prompts[p.key] = nil
	shell.area.close(p.key)
end

local function answer(p, allow)
	if not prompts[p.key] then
		return
	end
	finish(p)
	local why = "The user denied this " .. p.tool .. " call from the dock."
	p.reply(AGENTS[p.agent].decide(allow, why))
	log(p, allow and "Allowed" or "Denied")
end

-- No answer: the agent asks in its terminal, which comes forward.
local function to_terminal(p)
	if not prompts[p.key] then
		return
	end
	finish(p)
	p.reply.cancel()
	if opts.terminal then
		shell.raise(opts.terminal, p.name)
	end
end

local function ask(msg, reply)
	local agent = AGENTS[msg.meta.agent or ""]
	local payload = msg.payload
	local tool = type(payload) == "table" and str(payload.tool_name)
	local n = 0
	for _ in pairs(prompts) do
		n = n + 1
	end
	if not agent or not tool or n >= MAX_PROMPTS then
		reply.cancel()
		return
	end
	count = count + 1
	local cwd = str(payload.cwd)
	local p = {
		key = "perm-" .. count,
		reply = reply,
		agent = msg.meta.agent,
		who = agent.name,
		tool = tool,
		input = type(payload.tool_input) == "table" and payload.tool_input or { value = payload.tool_input },
		project = tilde(cwd),
		name = basename(cwd),
		at = os.time(),
	}
	prompts[p.key] = p
	shell.area.open({
		key = p.key,
		kind = "prompt",
		-- From the terminal's item; without one, the agent's own (or the whole dock).
		attention = { color = opts.color, pulses = 3, app = opts.terminal },
	})
end

local function notify(msg)
	local p = msg.payload
	if type(p) ~= "table" then
		p = { message = str(p) }
	end
	local agent = AGENTS[msg.meta.agent or ""]
	local who = agent and agent.name or str(msg.meta.agent) or "Agent"
	local event = str(p.hook_event_name)
	local summary, body
	if event == "Stop" or event == "SubagentStop" then
		summary = who .. " is done"
		body = first_line(p.last_assistant_message, 300)
	else
		summary = first_line(p.title, 200) or who
		body = first_line(p.message, 300)
	end
	local cwd = str(p.cwd)
	local lines = {}
	if body then
		lines[#lines + 1] = escape(body)
	end
	if cwd then
		lines[#lines + 1] = "<i>" .. escape(tilde(cwd)) .. "</i>"
	end
	local post = {
		app = who,
		summary = summary,
		body = table.concat(lines, "\n"),
		icon = "utilities-terminal-symbolic",
		tag = "agent:" .. (basename(cwd) or ""),
		actions = opts.terminal and { { key = "default", label = "Show" } } or nil,
	}
	shell.ask("notifications.post", post, function(id)
		if id then
			return
		end
		-- No notifications plugin: the dock lights up for a moment.
		shell.attention({ key = "notify", color = opts.notify, pulses = 3, app = opts.terminal })
		shell.timer(6000, function()
			shell.attention.clear("notify")
		end)
	end)
end

-- -- hooks ---------------------------------------------------------------------

function P.setup(o)
	for _, k in ipairs({ "color", "notify", "terminal" }) do
		if type(o[k]) == "string" and o[k] ~= "" then
			opts[k] = o[k]
		end
	end
	if type(o.preview_lines) == "number" and o.preview_lines >= 1 then
		opts.preview_lines = math.min(math.floor(o.preview_lines), 1000)
	end
	if o.log == false then
		opts.log = false
	end
end

function P.on_message(msg, reply)
	if msg.topic == "agent.permission" then
		if reply then
			ask(msg, reply)
		end
	elseif msg.topic == "agent.notify" then
		notify(msg)
		if reply then
			reply(nil)
		end
	elseif msg.topic == "notifications.action" then
		-- A click on one of ours: its terminal comes forward.
		local p = msg.payload
		local tag = type(p) == "table" and str(p.tag)
		local name = tag and tag:match("^agent:(.*)$")
		if name and opts.terminal then
			shell.raise(opts.terminal, name ~= "" and name or nil)
		end
	end
end

-- The agent went away (interrupted, or answered in its terminal).
function P.on_cancel(id)
	for _, p in pairs(prompts) do
		if p.reply.id == id then
			finish(p)
			return
		end
	end
end

-- Closed without an answer (`wl-dock area --dismiss`): no answer.
function P.on_area_closed(key)
	local p = prompts[key]
	if p then
		prompts[key] = nil
		p.reply.cancel()
	end
end

function P.area(key)
	local p = prompts[key]
	if not p then
		return nil
	end
	return ui.col({
		width = 560,
		gap = 12,
		ui.row({
			gap = 10,
			width = "100%",
			ui.icon({ "dialog-password-symbolic", size = 28, color = opts.color }),
			ui.col({
				gap = 2,
				grow = 1,
				min_width = 0,
				ui.text({ p.who .. " wants to " .. what(p.tool, p.input), style = "title", max_lines = 2 }),
				p.project and ui.text({ p.project, style = "muted", max_lines = 1 }) or nil,
			}),
			ui.time({ at = p.at }),
		}),
		preview(p.tool, p.input),
		ui.row({
			gap = 8,
			width = "100%",
			opts.terminal and ui.button({
				key = "terminal",
				label = "Terminal",
				icon = "utilities-terminal-symbolic",
				variant = "ghost",
				tooltip = "Answer in the terminal",
				-- It approves nothing.
				armed = false,
				on_click = function()
					to_terminal(p)
				end,
			}) or nil,
			ui.spacer({}),
			ui.button({
				key = "deny",
				label = "Deny",
				shortcut = "Escape",
				on_click = function()
					answer(p, false)
				end,
			}),
			ui.button({
				key = "allow",
				label = "Allow",
				variant = "filled",
				shortcut = "Return",
				on_click = function()
					answer(p, true)
				end,
			}),
		}),
	})
end

return P
