# wl-wallpaper

A wallpaper daemon for Wayland. It puts an image (or a plain color) behind
every output, and switches between a dark and a light wallpaper when the
desktop's color scheme changes, with a crossfade. A script can pick a
wallpaper with `wl-wallpaper set`, and the choice survives a restart.

It is a separate program from wl-dock, so it keeps running while the dock
restarts or reloads.

## Requirements

The compositor must support:

- `wlr-layer-shell-unstable-v1`
- `viewporter`
- `ext-foreign-toplevel-list-v1`, `ext-foreign-toplevel-image-capture-source-v1`
  and `ext-image-copy-capture-v1` (shared with the other wl-shell programs;
  wl-wallpaper doesn't use them)

`alpha-modifier-v1` enables the crossfade; without it, the image changes
without a transition. `single-pixel-buffer-v1` is used for colors if the
compositor has it.

The desktop's color scheme is read from the settings portal (with `gdbus`),
or from `gsettings`.

## Build and install

```sh
cargo build --release
install -Dm755 target/release/wl-wallpaper ~/.local/bin/wl-wallpaper
```

For widgets behind parts of the wallpaper (see [Depth](#depth)), install
[wl-depth](../wl-depth/README.md) next to it, or anywhere in `$PATH`.

## Setup (niri)

Start the daemon with the compositor:

```kdl
spawn-at-startup "wl-wallpaper" "--daemon"
```

The surfaces use the namespace `wl-wallpaper`. To show the wallpaper in
niri's overview backdrop too:

```kdl
layer-rule {
    match namespace="^wl-wallpaper$"
    place-within-backdrop true
}
```

Or, for a blurred wallpaper in the overview and the sharp one on the
workspaces, set `backdrop` in the config (see below) and put only the
backdrop surfaces there:

```kdl
layer-rule {
    match namespace="^wl-wallpaper-backdrop$"
    place-within-backdrop true
}
```

## Config

`~/.config/wl-wallpaper/config.toml` (or `--config PATH`). Every key is
optional; without a config, every output is black. The file is reloaded
when it changes.

```toml
# "all", or an output pattern: only the outputs it matches.
output = "all"

[appearance]
image = "~/Pictures/wall-dark.jpg"
color = "000000"               # behind/around the image, and before it loads
fit = "cover"                  # cover | contain | fill | center | tile
transition = 400               # crossfade in ms; 0 disables it

[appearance.light]
image = "~/Pictures/wall-light.jpg"
color = "f0f0f0"

[outputs."DP-1"]
image = "~/Pictures/ultrawide-dark.jpg"
light-image = "~/Pictures/ultrawide-light.jpg"

[outputs.eDP-1]
enabled = false
```

| Key          | Default    | Meaning                                          |
| ------------ | ---------- | ------------------------------------------------ |
| `image`      | none       | an image file; without it, the output shows `color` |
| `color`      | `"000000"` | RRGGBB; around `contain` and `center`, and at start |
| `fit`        | `"cover"`  | see below                                        |
| `transition` | `400`      | crossfade in ms                                  |
| `mode`       | `"auto"`   | `auto` follows the desktop; `dark` or `light` forces one |

`[appearance.dark]` and `[appearance.light]` override the keys of
`[appearance]` in that scheme.

At the top level:

| Key        | Default | Meaning                                              |
| ---------- | ------- | ---------------------------------------------------- |
| `output`   | `"all"` | `"all"`, or a pattern: only the outputs it matches   |
| `backdrop` | none    | `{ blur = 24, tint = "00000040" }`: a second, blurred surface per output, in the namespace `wl-wallpaper-backdrop` |
| `preload`  | `false` | keep the other scheme's wallpapers loaded too, for an instant switch, at twice the memory |

`~/` is expanded in paths, and relative paths are relative to the config
file. PNG, JPEG, WebP and GIF (the first frame) work; JPEG and WebP
orientation tags are applied.

| `fit`     | The image…                                                     |
| --------- | -------------------------------------------------------------- |
| `cover`   | fills the output, cropping the overflowing axis, centered       |
| `contain` | fits inside, centered, with `color` around it                  |
| `fill`    | is stretched to the output, ignoring its aspect ratio          |
| `center`  | is shown at one image pixel per pixel, centered                |
| `tile`    | is repeated from the top left at one image pixel per pixel     |

### Per output

`[outputs.<pattern>]` tables apply to the outputs the pattern matches: a
connector name (`DP-1`), a description or `<make> <model>`, exactly, or a
glob over those (`"Dell*"`). `wl-wallpaper outputs` lists what each output
can be called. When several tables match, the more specific ones win, key
by key.

| Key           | Meaning                                                |
| ------------- | ------------------------------------------------------ |
| `enabled`     | `false`: no wallpaper on this output                   |
| `image`       | the image (in the light scheme too, unless `light-image`) |
| `light-image` | the image in the light scheme                          |
| `color`       | the color (in the light scheme too, unless `light-color`) |
| `light-color` | the color in the light scheme                          |
| `fit`         | in both schemes                                        |

A per-output `image` wins over `[appearance.light]`'s: an output with only
`image` shows it in both schemes.

## Commands

```
wl-wallpaper --daemon [--config PATH]
wl-wallpaper set [--output PATTERN] [--scheme dark|light] PATH|COLOR
wl-wallpaper reset [--output PATTERN] [--scheme dark|light]
wl-wallpaper get [--output PATTERN]
wl-wallpaper reload
wl-wallpaper dashboard [--output PATTERN] [toggle|on|off]
wl-wallpaper outputs
```

- `set` shows an image file or a `#RRGGBB` color. Without `--output`, on
  every output (replacing what was set for single outputs); without
  `--scheme`, in the scheme in use, or in both if the config shows the same
  in both.
- `reset` removes what `set` chose: for one pattern with `--output`, or
  all; in one scheme with `--scheme`, or both.
- `get` prints `<output>\t<path or #RRGGBB>` for each output that has a
  wallpaper.
- `reload` reads the config and the overrides again, and retries images
  and depth maps that failed.
- `dashboard` brings the dashboard in over the windows, sends it away, or
  (by default) toggles it: on every output, or those `--output` matches
  (see [Dashboard](#dashboard)).
- `outputs` lists the outputs, the `[outputs.…]` tables that match them, and
  their wallpapers in either scheme. It doesn't need the daemon.

All but `outputs` need the daemon, and exit 1 without it.

### Overrides

What `set` chooses is an override, kept in
`$XDG_STATE_HOME/wl-wallpaper/state.toml` (default
`~/.local/state/wl-wallpaper/state.toml`). Overrides win over the config,
until `reset`. Editing the config doesn't clear them; `get` and `outputs`
show what is in effect (`outputs` marks overrides with `set`).

The file is watched, so it can be edited by hand:

```toml
[dark]
"*" = "/home/me/Pictures/night.jpg"
DP-1 = "#202020"

[light]
"*" = "/home/me/Pictures/day.jpg"
```

Keys are output patterns (`"*"` is every output; the most specific match
wins), values an image path or a `#RRGGBB` color.

## Desktop widgets

Widgets on the wallpaper, in front of the image and behind every window:
Lua plugins on the same runtime as wl-dock's widgets, with the same `ui`
trees and `theme` colors (see wl-dock's
[PLUGINS.md](../wl-dock/PLUGINS.md)). A plugin draws a desktop widget with
a `desktop(frame)` hook that returns a tree:

```lua
-- ~/.config/wl-wallpaper/plugins/clock.lua
local ui = shell.ui
local C = {}
function C.setup(opts)
  C.format = opts.format or "%H:%M"
  shell.every(1000, shell.redraw)
end
function C.desktop(frame)
  return ui.col {
    align = "end",
    ui.text { os.date(C.format), size = 64, weight = "bold" },
    ui.text { (os.date("%A %e %B"):gsub("%s+", " ")), style = "muted" },
  }
end
return C
```

```toml
[desktop.clock]
anchor = "top-right"           # top-left | top | top-right | left | center | right
                               # | bottom-left | bottom | bottom-right
margin = [48, 64]              # from the anchored edges: n, [v, h] or [t, r, b, l]
format = "%H:%M"               # every other key is an option for the plugin
```

| Key       | Default       | Meaning                                                    |
| --------- | ------------- | ---------------------------------------------------------- |
| `plugin`  | the name      | the plugin it shows                                        |
| `output`  | `"all"`       | `"all"`, or an output pattern                              |
| `anchor`  | `"top-right"` | where on the output                                        |
| `margin`  | `48`          | logical pixels from the anchored edges                     |
| `width`   | `"auto"`      | pixels, a percent (`"30%"`) of the output, or `"auto"`: the tree's own, up to the output's |
| `height`  | `"auto"`      | likewise                                                   |
| `behind`  | `false`       | behind what is near in the wallpaper (see [Depth](#depth)) |
| `dim`     | `0`           | 0–1: darken the wallpaper behind it (lighten, where it is light), feathered |
| `show`    | `"desktop"`   | `desktop`, `dashboard` or `both` (see [Dashboard](#dashboard)) |

`[desktop.<name>.dark]` and `[desktop.<name>.light]` override `anchor`,
`margin` and `behind` (nothing else) in that scheme, so a widget can sit
where each wallpaper has room for it. It moves as the new wallpaper starts
to fade in:

```toml
[desktop.clock]
anchor = "bottom"

[desktop.clock.light]
anchor = "top-right"
```

Plugins are looked up as in wl-dock: `<name>.lua` or `<name>/init.lua` in
the first folder that has it of
`$WL_SHELL_PLUGIN_PATH`, `plugins/` next to the config
(`~/.config/wl-wallpaper/plugins/`, for this program only),
`~/.config/wl-shell/plugins/` (the folder wl-dock looks in too), and
`/usr/share/wl-shell/plugins/` (with the other `$XDG_DATA_DIRS`), where
packages install them. `require` looks in the same folders. One file can
give the dock an icon and a popup and the desktop a widget; a plugin
without a `desktop` hook just shows nothing here. A `[plugin.<name>]`
table's keys are options for every placement that names it, under the
placement's own; its `plugin` key picks the module it runs (default: the
table's name), so `[plugin.utc] plugin = "clock"` with `zone = "UTC"`
lets placements say `plugin = "utc"`. Widgets at one
anchor stack away from its edge in the
order of the file. A widget is kept on its output: a large margin on a
small output shrinks it. Outputs without a wallpaper
(`[outputs.<p>] enabled = false`) have no widgets.

`frame` has the widget's box (`w`, `h`, logical pixels; the bound of an
`"auto"` size), the output's `scale`, `output` (with `per_output = true`,
the plugin draws a tree per output), its `anchor` (as in the config, so a
tree can line up with its side of the screen), `scheme` and `backdrop`.
The host functions are under `shell`; `shell.host` is `"wallpaper"`, and
`span`, `banner`, `area`, `clipboard`, `raise` and `attention` are the
dock's alone (a shared plugin checks, as in `if shell.banner then`). A
plugin is reloaded when its file is saved; one that fails shows nothing,
and never makes the wallpaper flash.

**The plugins that come with it.** `clock`, `player`, `calendar` and
`weather` (in the checkout's `plugins/`, installed to
`/usr/share/wl-shell/plugins/`) draw on the desktop as well as on the
dock, and `notes` and `folders` only here:
```toml
[desktop.clock]                # The time and the date, in large type
anchor = "top-right"
# format = "%H:%M"  date = "%A %e %B"  size = 72  glass = false

[desktop.tokyo]                # A face, in another zone
plugin = "clock"
anchor = "top-right"
zone = "Asia/Tokyo"
title = "Tokyo"
face = true                    # size = 160; seconds = true adds a seconds hand (60 painted frames)

[desktop.player]               # What plays, on glass; nothing while nothing does
anchor = "bottom-left"
# player = "spotify"  size = 96  glass = true

[desktop.agenda]               # Today, and the events to come (from Evolution Data Server)
plugin = "calendar"
anchor = "top-left"
month = true                   # The month above them
# agenda_days = 7  max_events = 8  calendars = ["Work"]  glass = true

[desktop.weather]              # The sky as it is outside, the temperature, days ahead
anchor = "top-left"
location = "Stockholm"         # Or "auto"; see plugins/weather/README.md
# days = 4  size = 320  units = "auto"

[desktop.notes]                # wl-note's notes, as sheets of paper, anywhere
width = "100%"
height = "100%"
margin = 0
# sheet_width = 220  sheet_height = 200  tilt = 1.5  tape = true

[desktop.folders]              # Folders pinned to the desktop
width = "100%"
height = "100%"
margin = 0

[[desktop.folders.pins]]
path = "~/projects/wl-shell"
git = true                     # The branch, and a dot while anything is uncommitted

[[desktop.folders.pins]]
path = "~/Downloads"
sort = "newest"
stacks = true                  # A pin per kind of file
```

The clock redraws once a minute (once a second with seconds in its
`format`), the player only when the track or its state changes (its seek
bar moves by itself), the agenda when an event starts or ends; none of
them while covered. A click on the player's cover raises the player, and
one on an event with a link opens it. Reminders stay the dock's. Each
plugin's file starts with all of its options.

`notes` shows the [wl-note](../wl-note/README.md) notes that are archived
and say `desktop = true`: `wl-note desktop NOTE` puts one there, and the
small `+` in the anchor's corner picks one from the archive (or takes
one off). The sheets can't be edited: a click brings the note back to
wl-note's column and opens it, and archiving it there puts it back on
the desktop. Each sheet is an item (see **Items** below): drag it
anywhere in the placement's box and it stays there, across wallpaper
changes, restarts and edits; those never moved flow from the anchor
around the other widgets. Where they are is kept in
`$XDG_STATE_HOME/wl-shell/notes.json` (a note keeps its place while it
is off the desktop, and loses it once wl-note no longer lists it). They
change as the notes do, and draw nothing while nothing changes.

`folders` pins folders to the desktop, each a small folder with its
newest files sticking out of it, its name and how many it holds. A click
opens it into a glass panel beside it, and its files fly out into their
places, a page at a time (the wheel turns them); folders open in the
same panel, and the header goes back up. A file opens with a click, and
dragging one onto a pin or a folder moves it there (never over another
file: `name (2).ext`); nothing is copied or deleted. Pins move with a
drag, and where they are is kept in `$XDG_STATE_HOME/wl-shell/folders.json`.

With `stacks`, a folder is a pin per group of its files instead: `true`
for the built-in groups (`folders`, `images`, `videos`, `audio`,
`documents`, `archives`, in that order, and `Other` for the rest), or a
list of groups of your own. Each file is in the first group that
matches it, empty stacks are hidden, and `depth` takes files from that
many levels of subfolders too (their folders are gone into, not shown).
A stack is drawn as a pile of its newest files, not as a folder, with
how many on a badge and the folder's name under its own. It opens on
its files, flat; dropping a file on one moves it into the stack's
folder, where it lands in whichever stack it matches.

```toml
[[desktop.folders.pins]]
path = "~/Documents"
depth = 2                      # 0-8
rest = "Other"                 # the files no group took; false hides them
stacks = [
  { name = "Letters to mom", match = "mom_*.pdf", color = "#f7768e" },
  { name = "Invoices", match = ["invoice*", "*faktura*"], sort = "newest" },
  { name = "Taxes", match = "taxes/**" },
  "documents",                 # a built-in, by name
  "images",
]
```

A group has a `name`, and matches by `match` (a pattern or a list of
them: one with a `/` matches the path below the pin, else the name;
`*`, `?`, `[abc]`, `**` across folders; case is ignored) and `kind`
(`folder`, `image`, `video`, `audio`, `document`, `archive`, `code`,
`font`), both if it has both; `color`, `sort` and `peek` are the pin's
own, for its stack. The top of `plugins/folders/init.lua` has every
option.

**Contrast.** Each widget's colors follow the wallpaper under it, not the
desktop's scheme: over a dark area, its theme is `[appearance.dark]`'s,
over a light one `[appearance.light]`'s (`frame.scheme` says which, and
`frame.backdrop` gives the area's `luminance`, 0–1, and average `color`).
When the wallpaper changes, the widgets are drawn for the new one first,
and change colors with the first frame of its crossfade. The theme keys
go in `[appearance]` (and its `dark` and `light` tables): `font`,
`font-size`, `icon-theme`, and the colors `text`, `muted`, `accent`,
`accent-text`, `surface`, `border`, `hover`, `pressed`, `track`,
`divider`, `card`, `inset`, `badge` and `badge-text` (RRGGBB[AA]); by
default white text on dark, dark text on light.

**Glass.** `ui.box{ variant = 'glass' }` is a frosted panel: the
wallpaper under it, blurred (dims included), with the theme's `surface`
over it at 60% of its alpha, rounded and padded as a card, and a thin
light rim inside its edge, brightest at the top (a `border` replaces
it). It is painted into the widget's own buffer, so it costs nothing per
frame, and changes with the wallpaper's crossfade. The blurred copy (a
quarter of the wallpaper's size) is only made for outputs with a widget
that has glass. A little `dim` on its placement gives it a soft shadow.
In wl-dock, a glass box is a card.

```lua
function C.desktop(frame)
  return ui.box { variant = 'glass', radius = 16, padding = 16,
    ui.text { os.date('%H:%M'), size = 48, weight = 'bold' } }
end
```

**Interaction.** Buttons, sliders, toggles, links, scroll areas and
`hover` work as in wl-dock's popups, and their handlers (`on_click`,
`on_change`, `on_commit`, `on_scroll`, …) run in the plugin; with
`per_output = true`, each output's tree has its own. A click on the
widget outside them goes to `on_click(button, output)` (`'left'`,
`'middle'` or `'right'`, released on the widget it was pressed on), and
the wheel to `on_scroll(dir, output)`, a step at a time. Only widgets
that take the pointer (a node that does or hovers, or one of those two
hooks) take it, and only where they are: a click beside them, or on a
clock that has neither, is the compositor's. `ui.input` is drawn but
takes no keys yet.

```lua
local function playerctl(...) shell.run { 'playerctl', ... } end
function C.desktop(frame)
  return ui.box { variant = 'glass', radius = 16, padding = 12,
    ui.row { gap = 8,
      ui.button { icon = 'media-skip-backward', on_click = function() playerctl('previous') end },
      ui.button { icon = 'media-playback-start', on_click = function() playerctl('play-pause') end },
      ui.button { icon = 'media-skip-forward', on_click = function() playerctl('next') end },
    } }
end
function C.on_scroll(dir) playerctl('volume', dir == 'up' and '0.05+' or '0.05-') end
```

**Animation.** `ui.time`, live sliders and progress bars (`live = {
rate, at }`), values easing in (`transition`) and animated canvases
(`frames`) play as in wl-dock's popups: live nodes are painted alone as
they move, and canvases once into a sheet of frames that is then played
without Lua or painting. They are paced by each widget's own frame
callbacks, so a widget the compositor stops sending them to (one under
a window, on an output that is off) stops, and costs nothing. Its
plugin hears `on_visible(false, output)` 2 s after they stopped, and
`on_visible(true, output)` once they come again, to stop and start its
own timers; `output` is the output's connector with `per_output =
true`, else `nil`, and a widget on several outputs is seen while it is
seen on any. `[widgets] animations = false` stands every animation
still.

```lua
local seen = true
function C.on_visible(on) seen = on; if on then shell.redraw() end end
```

**Items.** Instead of one tree, `desktop(frame)` may return
`ui.items{ ... }`: trees with a key and a place of their own, each shown,
hit, measured and painted on its own. The placement's box is then the
area they live in (`"auto"` sizes: all the margins leave); it takes no
room where widgets stack, takes no clicks itself (a click between items
is the compositor's), and has no `dim`. Items are below every widget, but
for those behind part of the wallpaper (see [Depth](#depth)).

```lua
function N.desktop(frame)
  local list = {}
  for _, n in ipairs(notes) do
    local at = places[n.id]                 -- the plugin's own state
    local i = frame.items[n.id]             -- what is under it, once shown
    list[#list + 1] = {
      key = n.id,                           -- required, unique in the list
      output = at and at.output,            -- optional
      x = at and at.x, y = at and at.y,     -- 0-1, or nil: placed by the host
      movable = true,
      tree = card(n, i and i.scheme or frame.scheme),
    }
  end
  return ui.items(list)
end
function N.on_move(key, x, y, output) places[key] = { output = output, x = x, y = y } end
```

- `x`, `y` are fractions of the room the item can move in: 0 puts its
  left (top) edge on the area's, 1 its right (bottom) edge on the
  area's, so an item in a corner stays there whatever the sizes, and no
  place is outside the area. Items without one are placed by the host,
  flowing from the anchor (rows away from its edge; columns at `left`
  and `right`), `[widgets] gap` apart, around the items placed already
  and the widgets.
- `output`: with `per_output = true` the list is that output's; else an
  item goes to its `output` if the placement shows there, else to the
  first output it does (placed by the host).
- Later items are above earlier ones; at most 64 per list.
- `behind = true` puts an item behind what is near in the wallpaper, if
  its placement has `behind = true` too (see [Depth](#depth)).
- `frame.outputs` lists the outputs the placement shows on, and
  `frame.items[key]` the `output`, `scheme` and `backdrop` under each
  item shown; the plugin is asked again when they change.
- A left press on a `movable` item, where none of its nodes keeps
  presses (buttons, sliders, toggles, links, inputs, `swipe` nodes,
  scroll areas), moves it once the pointer goes 6 px: its click is off,
  it goes on top, and it follows the pointer, kept in its area, without
  Lua or painting. On release it stays there, and the plugin hears
  `on_move(key, x, y, output)` once, until its next list says otherwise
  (a plugin that doesn't keep the place sends it back). The pointer
  leaving without a release, the plugin reloading or the item going from
  the list end the move where it is, without `on_move`.
- `on_click(button, output, key)` and `on_scroll(dir, output, key)` say
  which item they were on.

```toml
[widgets]
enabled = true                 # false: no widgets anywhere
budget = 1000000               # Lua instructions per hook call
gap = 16                       # between widgets stacked at one anchor
glass-blur = 24                # how much glass blurs the wallpaper, logical pixels
animations = true              # false: animations stand still
```

Without `[desktop.*]` tables, no plugin runtime runs: no threads and no
Lua.

## Depth

A widget can sit inside the wallpaper's scene: a clock behind a ridge,
with the ridge drawn over its lower half.

```toml
[depth]
enabled = true                 # default: false

[desktop.clock]
anchor = "bottom"
behind = true                  # default: false

[desktop.clock.light]
anchor = "top-right"
```

This needs a depth map of each wallpaper, which
[wl-depth](../wl-depth/README.md) makes: install it, and run `wl-depth
fetch-model` once. The daemon then runs it at the lowest priority for
wallpapers without a map, those of the other scheme too. A map takes
about 5 s and is kept in `$XDG_CACHE_HOME/wl-shell/depth/`. Until it is
there the widget is in front; then the wallpaper fades in over it. If
wl-depth or its model was missing, run `wl-wallpaper reload` once it is
installed.

You pick the place, and the depth is found for each image: between what
is far and what is near under the widget's box. Where that wouldn't look
right, the widget stays in front, and the log says why:

- nothing stands out under it, or what is near is too close to the rest;
- the edges under it are soft;
- less than 5 % of its box would be covered, or more than half of what it
  paints.

Another anchor, margin or size often helps. The depth is chosen once for
each wallpaper and place, so a clock doesn't jump as its digits change.

- A widget with glass is always in front, as is every widget on the
  dashboard, and any widget over a color or a `tile` wallpaper.
- Items are in front unless they say `behind = true` themselves, so a
  plugin can put its digits behind the ridge and its date before it. An
  item on a `parent`, or in motion, is in front.
- Widgets behind something are below the items and the other widgets. They
  still take the pointer in their whole box.
- A `dim` darkens the wallpaper in front of the widget too.
- The widget's colors follow only the part of the wallpaper that doesn't
  cover it.

```lua
function C.desktop(frame)
  return ui.items {
    { key = 'time', x = 0.5, y = 0.9, behind = true,
      tree = ui.text { os.date('%H:%M'), size = 200, weight = 'bold' } },
    { key = 'date', x = 0.5, y = 0.6, tree = ui.text { os.date('%A'), size = 40 } },
  }
end
```

## Dashboard

As macOS's Dashboard was: the wallpaper, blurred, comes in over every
window, and the widgets zoom in in front of it. Bind the toggle to a key
(niri):

```kdl
binds {
    Mod+F12 { spawn "wl-wallpaper" "dashboard"; }
}
```

Escape, or a click beside the widgets, sends it away. Which widgets show
on it is each placement's `show`:

```toml
[desktop.clock]
show = "both"                  # desktop (default) | dashboard | both

[desktop.agenda]
plugin = "calendar"
anchor = "top-left"
show = "dashboard"             # only there

[dashboard]
layer = "overlay"              # overlay: over everything, the dock too | top: under fullscreen windows
transition = 300               # ms to come in (and go); 0: at once
zoom = 1.08                    # how much larger the widgets start, 0.5-2
tint = "00000040"              # RRGGBBAA over the blurred wallpaper
```

There is a dashboard if there is a `[dashboard]` table or a widget with
`show = "dashboard"` or `"both"`; `wl-wallpaper dashboard` says so if
not. A widget on both is in the same place on both: while the dashboard
is open it is on the dashboard, and back on the desktop once it has
gone. Widgets only on the dashboard stack after the desktop's at their
anchor, take no room on the desktop and dim nothing there, and while it
is closed their plugins hear `on_visible(false)`.

The blur is the one glass boxes are painted from (`[widgets]
glass-blur`), so glass on the dashboard matches what is around it;
while there is a dashboard, every output's wallpaper has it (a quarter
of the wallpaper's size). The dashboard's surface (namespace
`wl-wallpaper-dashboard`) is opaque; a compositor rule can make it
translucent, e.g. niri's

```kdl
layer-rule {
    match namespace="^wl-wallpaper-dashboard$"
    opacity 0.9
}
```

It takes the keyboard while it is open, and is made when it is asked
for and dropped once it has gone, so a closed dashboard costs nothing.
Without `alpha-modifier-v1`, it comes and goes at once.

## How it works

Each output gets a background layer surface that takes no input but at
its widgets. It shows
`color` at once, then the image as soon as it is decoded and scaled,
without a transition. Images are decoded and scaled on a worker thread, so
the daemon never blocks, to the output's mode in pixels, so the compositor
doesn't scale them at any scale, fractional or not; outputs showing the
same image at the same size share one buffer. A 4K buffer takes 33 MB of
shared memory, and is the only copy kept. When the image changes (the scheme
flips, the config or the overrides change, or the image file is written),
the old image stays until the new one is ready, then the new one fades in
over it. When idle, the daemon draws nothing and wakes for nothing.

The image files in use are watched: saving over one shows the new version.

[wl-expose](../wl-expose/README.md) asks the daemon for a picture of an
output as it opens (the `snapshot` request on its socket): the wallpaper
as shown, with the widgets drawn over it where they are, at the
wallpaper's buffer size. It is made only when asked, in a sealed memfd
that goes with the answer, and not again while nothing on the output
changed since the picture the client has. For it, the daemon keeps the
wallpaper's and the widgets' buffers mapped: their own memory, not a
copy.

