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
- `reload` reads the config and the overrides again.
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

## How it works

Each output gets a background layer surface with no input. It shows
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

