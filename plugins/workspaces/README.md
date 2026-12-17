# Workspaces plugin for wl-dock

A workspace switcher on a dock tile. The tile shows the workspace you are
on as a little screen, with its windows where they are and their apps'
icons. The workspaces above and below it peek out smaller, and a dot for
each workspace runs down the side. Switching turns the screens like a
wheel. On a scrolling layout (umbriel's, niri's), a strip wider than the
monitor slides along inside its screen, and a bar under it shows where
the view is on the strip.

A click opens a popup with the workspaces of that dock's monitor, each
with a map of its view and a peek at the strip on either side. Drag a
map sideways (or swipe, or tilt the wheel) to pan along the strip; it
glides on when let go, and goes back to the view when the view moves.
Click a workspace to switch to it, or a window on its map to focus that
window (which scrolls the strip to it).

The wheel works on the tile too: up and down switch to the workspace
above or below on that dock's monitor, and sideways (a touchpad, a
tilting wheel) scrolls the strip. umbriel pans the view; niri focuses
the next column. A middle click goes back to the workspace you were on
before.

The plugin comes with wl-shell, and does nothing until you add it to your
config. It follows umbriel and niri out of the box, and other compositors through an [adapter](#adapters).

## Install

wl-shell's packages install this plugin to `/usr/share/wl-shell/plugins/`,
so with them you only need the config below. From a checkout without
packages, copy it first.

From the root of the wl-shell checkout, copy
this folder (its [`init.lua`](init.lua)) next to your wl-dock config, under
`plugins/`:

```sh
dock_config="${XDG_CONFIG_HOME:-$HOME/.config}/wl-dock"
mkdir -p "$dock_config/plugins"
cp -ri plugins/workspaces "$dock_config/plugins/"
```

Add a widget table to your config, then pin it:

```toml
[widget.workspaces]
name = "Workspaces"
```

```sh
wl-dock pin @workspaces
```

Each monitor's dock shows that monitor's workspaces, on the tile and in
the popup.

## Options

| Option       | Default        | Meaning                                                                                                   |
| ------------ | -------------- | --------------------------------------------------------------------------------------------------------- |
| `compositor` | `"auto"`       | `"umbriel"` or `"niri"`; `"auto"` tells them apart by `$UMBRIEL_SOCKET`, `$NIRI_SOCKET` or the desktop    |
| `adapter`    | —              | A module for another compositor (`"sway"`); see [Adapters](#adapters)                                     |
| `command`    | the adapter's  | The event stream to run instead, a shell string or an argv list                                           |
| `wheel`      | `"workspaces"` | What the wheel's up and down do: `"workspaces"`, or `"columns"` to scroll the strip (sideways switches)   |
| `wrap`       | `false`        | The wheel goes round from the last workspace to the first                                                 |
| `span`       | `"normal"`     | On a bottom dock, `"wide"` or `"extra-wide"` puts the workspace's name and window count beside the screen |

Animations follow `[widgets] animations`. When that is `false`, the tile
changes at once.

## How it follows the compositor

| Compositor | Stream                                            | Switch, focus, scroll                                                                                 |
| ---------- | ------------------------------------------------- | ----------------------------------------------------------------------------------------------------- |
| umbriel    | `umbriel subscribe outputs,workspaces,windows`    | `workspace-switch <n> --output <o>`, `window-focus <id>`, `layout-scroll-left/right`                  |
| niri       | `niri msg -j event-stream`, `niri msg -j outputs` | `focus-window --id` (else `focus-monitor` and `focus-workspace`), `focus-column-left/right`           |

umbriel reports where every window is, on every workspace, so the tile
and the map are exact. niri reports where tiles are in the view if it is
recent enough. Otherwise the plugin lays the columns out from their
order and sizes, and moves the view as little as needed to keep the
focused column in it, as niri does.

If the stream exits, the plugin starts it again after 1 s, doubling up
to 30 s, and keeps showing what it last knew.

## Adapters

An adapter is a Lua module that returns the compositor's event stream,
what to make of its lines, and the commands that act on it. It runs in
the plugin's sandbox, so `shell.json.decode`, `shell.spawn` and the rest
of the [`shell` API](../../apps/wl-dock/PLUGINS.md#the-shell-api) are there.
Saving the file reloads it and restarts the stream.

`adapter` names the module, found along the plugin search path as
`require` finds modules: `workspaces.<name>` first, then `<name>`. Save
the sketch below as `~/.config/wl-shell/plugins/sway.lua` (or
`workspaces/sway.lua` there) and set:

```toml
[widget.workspaces]
adapter = "sway"
```

A sketch for sway, which asks for the workspaces on each change (the
windows, with their rects, would come from `get_tree` the same way):

```lua
local function refresh(s)
  local buf = {}
  shell.spawn({ 'swaymsg', '-r', '-t', 'get_workspaces' }, {
    on_line = function(l) buf[#buf + 1] = l end,
    on_exit = function()
      local list = {}
      for _, w in ipairs(shell.json.decode(table.concat(buf, '\n'))) do
        list[#list + 1] = { id = w.id, output = w.output, index = w.num, name = w.name,
                            active = w.visible, focused = w.focused, urgent = w.urgent }
      end
      s:workspaces(list)
    end,
  })
end

return {
  command = { 'swaymsg', '-m', '-t', 'subscribe', '["workspace","window"]' },
  line = function(line, s) refresh(s) end,
  switch = function(ws) return { 'swaymsg', 'workspace', ws.name } end,
  focus = function(w) return { 'swaymsg', '[con_id=' .. w.id .. ']', 'focus' } end,
  last = function() return { 'swaymsg', 'workspace', 'back_and_forth' } end,
}
```

`line(line, s)` tells the plugin what there is through `s`. Each call
replaces what the last one said. IDs may be strings or integers.

| Call                 | Each entry                                                                                                  |
| -------------------- | ----------------------------------------------------------------------------------------------------------- |
| `s:outputs(list)`    | `name`, and `w` and `h`: the monitor's logical size                                                         |
| `s:workspaces(list)` | `id`, `output`, `index` (its place on the output), `name` (a name the user gave it), `active` (shown on its output), `focused`, `urgent` |
| `s:windows(list)`    | `id`, `app` (the app ID), `title`, `workspace` (its ID), `x`, `y`, `w`, `h`, `floating`, `focused` (the workspace's focused window), `urgent`, `hidden` (minimized: left out) |

A window's `x` and `y` are in its workspace's view: `0, 0` is the top
left of the monitor, and a scrolling strip's columns past the right edge
have an `x` past the monitor's width. A window without them gets a place
in a grid on the tile.

The actions are optional. Each returns an argv, a shell string, or a
list of argvs to run one after the other; any other field of a
workspace or window table the adapter made is there for it to use.

| Function           | Runs to                                                                    |
| ------------------ | -------------------------------------------------------------------------- |
| `switch(ws)`       | Show workspace `ws` on its output, and focus it                            |
| `focus(win)`       | Focus window `win`                                                         |
| `scroll(dir, ws)`  | Scroll the strip of `ws`, the focused workspace, `'left'` or `'right'`     |
| `last()`           | Go back to the workspace before (a middle click)                           |

Before `scroll` on a monitor whose workspace doesn't have the focus, the
plugin runs `switch` for it, so the scroll lands there.

