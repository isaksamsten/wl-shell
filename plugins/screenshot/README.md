# Screenshot plugin for wl-dock

Screenshots of a whole display, or of an area you draw, saved as PNG
files. Bind keys to its two topics; pin it to keep the latest ones at
hand.

The dock takes them itself, with the compositor's
`ext-image-copy-capture` protocol (the one wl-note's screenshots use):
no `grim`, `slurp` or `wl-copy`. The compositor must offer
`ext_output_image_capture_source_manager_v1`; without it, the dock's
log says so. The plugin comes with wl-shell, and does nothing until you
add it to your config.

## Install

wl-shell's packages install this plugin to `/usr/share/wl-shell/plugins/`,
so with them you only need the config below. From a checkout without
packages, first copy this folder and the `shell` library folder next to
your wl-dock config, under `plugins/`:

```sh
dock_config="${XDG_CONFIG_HOME:-$HOME/.config}/wl-dock"
mkdir -p "$dock_config/plugins"
cp -ri plugins/screenshot plugins/shell "$dock_config/plugins/"
```

Add its table to your config, and the widget's if you want it on the
dock:

```toml
[plugin.screenshot]
# folder = "~/Pictures/Screenshots"

[widget.screenshot]              # Optional
name = "Screenshots"
```

```sh
wl-dock pin @screenshot
```

Then bind the keys. For niri:

```kdl
binds {
    Print { spawn "wl-dock" "emit" "--topic" "screenshot.draw"; }
    Ctrl+Print { spawn "wl-dock" "emit" "--topic" "screenshot.screen"; }
}
```

For Sway or Hyprland:

```sh
# sway
bindsym Print exec wl-dock emit --topic screenshot.draw
bindsym Ctrl+Print exec wl-dock emit --topic screenshot.screen
# hyprland
bind = , Print, exec, wl-dock emit --topic screenshot.draw
bind = CTRL, Print, exec, wl-dock emit --topic screenshot.screen
```

## Taking one

- **`screenshot.screen`** takes a display whole, at once: the one the
  payload names (`DP-1`), else the one the focused window is on (as the
  `output-event-stream` says), else the first.
- **`screenshot.draw`** freezes every display and lets you draw the
  area to take, on any of them:
  - a drag draws it (Shift: a square), and once it is drawn, its handles
    resize it, a drag inside moves it, and the arrow keys nudge it
    (Shift: by ten pixels);
  - Enter, a double click inside it, or **✓ Save** saves it; Ctrl+C saves
    and copies it, whatever `copy` says;
  - a click before anything is drawn takes that display whole;
  - Escape, the right button or **×** cancels.

The dock's popups and the launcher close first, so they aren't in the
picture. A new screenshot is saved as `Screenshot 2026-12-16 12-19-02.png`
in the folder (`… (2).png` if that is taken), copied to the clipboard,
and shown in a banner: a click on it opens the file, its folder button
shows it in the file manager.

```sh
wl-dock emit --topic screenshot.draw
echo HDMI-A-1 | wl-dock emit --topic screenshot.screen
echo '{"output": "DP-1", "copy": false}' | wl-dock emit --topic screenshot.screen
```

| Topic               | Payload                                             | Does                                   |
| ------------------- | --------------------------------------------------- | -------------------------------------- |
| `screenshot.screen` | none, a display's name, or `{ "output", "copy" }`   | Takes a display whole                  |
| `screenshot.draw`   | none, or `{ "copy" }`                               | Lets you draw the area, then takes it  |

With the topics in `[messages] ask-topics`, `wl-dock ask` waits for the
screenshot and prints its path; nothing (exit 0) if you cancelled, and
the error (exit 1) if it failed:

```toml
[messages]
ask-topics = ["screenshot.screen", "screenshot.draw"]
```

```sh
path=$(wl-dock ask --topic screenshot.draw) && [ -n "$path" ] && satty -f "$path"
```

## The widget

Pinned as `@screenshot`, the tile shows the newest screenshot in a
frame (a camera while there is none); a new one drops in with a flash.
The label says when it was taken. A click opens the popup:

- **Screen** takes the display the dock is on, **Area** lets you draw
  one;
- the recent screenshots, newest first: a click opens one, and a drag
  drags the file out of the popup, into a chat, a mail, a file manager,
  a dock folder or the Trash (the popup stays until you drop it);
- the folder, and **Open folder**.

Each screenshot has a back. A right click on it, or the **⋯** that shows
while the pointer is on it, turns it over to **Copy Path**, **Show in
Folder** (the file manager's `ShowItems`, else the folder opened),
**Move to Trash** (`gio trash`) and **Back**. Picking one turns it back,
and so does moving the pointer off it, another one turning over, or
Escape.

A middle click on the tile draws an area at once. The list follows the
folder, so screenshots taken by other tools into it show too (PNG,
JPEG and WebP files). Their thumbnails come from the thumbnail cache
(made by tumbler, if it runs), else the files themselves.

## Options

In the `[plugin.screenshot]` table (the widget uses the same):

| Option   | Default                                                   | Meaning                                                    |
| -------- | --------------------------------------------------------- | ---------------------------------------------------------- |
| `folder` | `$XDG_PICTURES_DIR/Screenshots`, else `~/Pictures/Screenshots` | Where they go; made when the first is saved           |
| `name`   | `"Screenshot %Y-%m-%d %H-%M-%S"`                          | `os.date` format of a file's name, without `.png`          |
| `copy`   | `true`                                                    | Copy each one to the clipboard too (as `image/png`)        |
| `notify` | `true`                                                    | Show a banner with the new one                             |
| `recent` | `6`                                                       | Screenshots the popup shows; 0–12 (0: none)                |
| `open`   | `["xdg-open"]`                                            | argv that opens one, with its path added at the end        |

## For plugin authors

The plugin is a thin layer over the dock's `shell.screenshot`, which any
plugin can call (see [PLUGINS.md](../../apps/wl-dock/PLUGINS.md#screenshots)):

```lua
shell.screenshot({ mode = 'area', path = '~/Pictures/a.png', copy = true }, function(shot, why)
  if shot then print(shot.path, shot.width, shot.height, shot.output) else print(why) end
end)
```

## Troubleshooting

The dock's log (`wl-dock: plugin screenshot:` and `screenshot:`) says
why nothing was taken.

- **"the compositor can't capture the screen"**: it doesn't offer
  `ext_output_image_capture_source_manager_v1`.
- **"a screenshot is being taken already"**: one at a time; finish or
  cancel the one on screen.
- **Nothing on the clipboard after `screenshot.screen`**: some
  compositors only let the client that last had input set the
  clipboard. With `screenshot.draw` the overlay has the keyboard when
  the screenshot is copied, so that copies.

