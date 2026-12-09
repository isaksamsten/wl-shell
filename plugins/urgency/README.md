# Urgency plugin for wl-dock

The [`urgency`](../../apps/wl-dock/PLUGINS.md#urgency) plugin
([`init.lua`](init.lua)) lights an app's item on the dock while one of its
windows asks for attention, and this folder has example adapters for it.
The plugin knows no compositor. An adapter runs the compositor's event stream
and tells the plugin which windows are urgent and which one has the focus.

| File                         | Compositor | Stream                      |
| ---------------------------- | ---------- | --------------------------- |
| [`umbriel.lua`](umbriel.lua) | umbriel    | `umbriel subscribe windows` |
| [`niri.lua`](niri.lua)       | niri       | `niri msg -j event-stream`  |

## Install

wl-shell's packages install the plugin and its adapters to
`/usr/share/wl-shell/plugins/urgency/`. Name the adapter for your
compositor:

```toml
[plugin.urgency]
adapter = "umbriel"            # or "niri"
```

`adapter` is a module name, found along the plugin search path as
`require` finds modules: `urgency.<name>` first (the adapters in this
folder), then `<name>`. Your own adapter is a file on the search path,
`~/.config/wl-shell/plugins/mycompositor.lua` for `adapter =
"mycompositor"`. To change one that comes with wl-shell, copy it to
`urgency/<name>.lua` in that folder, which comes before the installed
one:

```sh
mkdir -p ~/.config/wl-shell/plugins/urgency
cp -i plugins/urgency/umbriel.lua ~/.config/wl-shell/plugins/urgency/
```

When you save the file, the plugin loads it again and restarts the stream.
From a checkout without packages, put its `plugins/` on
`$WL_SHELL_PLUGIN_PATH`.

## Writing one

An adapter is a Lua module that returns the command to run and a function
that reads each line the command prints. It runs in the plugin's sandbox,
so `shell.json.decode` and the rest of the [`shell` API](../../apps/wl-dock/PLUGINS.md#the-shell-api)
are there. For sway:

```lua
return {
  command = { 'swaymsg', '-m', '-t', 'subscribe', '["window"]' },
  line = function(line, s)
    local ok, e = pcall(shell.json.decode, line)
    if not ok or type(e) ~= 'table' or type(e.container) ~= 'table' then return end
    local c = e.container
    if e.change == 'close' then
      s:closed(c.id)
    elseif e.change == 'focus' then
      s:focus(c.id)
    elseif e.change == 'urgent' then
      s:window(c.id, { app = c.app_id or (c.window_properties or {}).class, urgent = c.urgent })
    end
  end,
}
```

`s` takes what the stream says about the windows. IDs may be strings or
integers.

| Call                                                 | Means                                                             |
| ---------------------------------------------------- | ----------------------------------------------------------------- |
| `s:window(id, { app =, urgent =, focused = })`       | What is known about one window; fields left out keep their values |
| `s:closed(id)`                                       | The window is gone                                                |
| `s:focus(id)`                                        | It has the focus now, and no other window does (`nil`: none)      |
| `s:all({ { id =, app =, urgent =, focused = }, … })` | Every window there is now, as a snapshot from the stream          |

`app` is the window's app ID as the compositor reports it, which is the
key of the dock's item for its windows. Errors in `line` go to the dock's
log, once each.
