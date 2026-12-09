# Brightness plugin for wl-dock

Sets the screen's backlight from your brightness keys and shows the level
in an on-screen display: a small card with a sun, a bar and the
percentage, just above the dock (beside a side dock). It shows at once,
updates in place while a key is held, and goes by itself a moment after
the last press. It doesn't catch the pointer. It can also be pinned as a
tile with a slider in its popup. The plugin comes with wl-shell, and does nothing until you add it to your config.

It sets the level through logind (`SetBrightness` on your session), so it
needs neither root nor `brightnessctl`. It reads the level from
`/sys/class/backlight/<device>`.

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
cp -ri plugins/brightness "$dock_config/plugins/"
```

Add a plugin table to your config, so that it takes messages:

```toml
[plugin.brightness]
```

Then bind your compositor's brightness keys to it. For niri:

```kdl
binds {
    XF86MonBrightnessUp allow-when-locked=true { spawn "wl-dock" "emit" "--topic" "brightness.up"; }
    XF86MonBrightnessDown allow-when-locked=true { spawn "wl-dock" "emit" "--topic" "brightness.down"; }
}
```

For Sway or Hyprland:

```sh
# sway
bindsym XF86MonBrightnessUp exec wl-dock emit --topic brightness.up
bindsym XF86MonBrightnessDown exec wl-dock emit --topic brightness.down
# hyprland
binde = , XF86MonBrightnessUp, exec, wl-dock emit --topic brightness.up
binde = , XF86MonBrightnessDown, exec, wl-dock emit --topic brightness.down
```

## Messages

| Topic             | Payload                    | Does                                                    |
| ----------------- | -------------------------- | ------------------------------------------------------- |
| `brightness.up`   | none, or a step in %       | Up to the next multiple of the step (`step` by default) |
| `brightness.down` | none, or a step in %       | Down to the previous multiple, no lower than `min`      |
| `brightness.set`  | a level in %               | Sets it                                                 |

```sh
wl-dock emit --topic brightness.up
echo 10 | wl-dock emit --topic brightness.down   # A 10% step
echo 40 | wl-dock emit --topic brightness.set
```

Each one shows the OSD. Levels go to multiples of the step, so pressing
up and down always lands on the same levels (5%, 10%, 15% and so on).

## Options

In the `[plugin.brightness]` table:

| Option    | Default        | Meaning                                                                  |
| --------- | -------------- | ------------------------------------------------------------------------ |
| `device`  | the first one  | The backlight under `/sys/class/backlight`, such as `"intel_backlight"`  |
| `step`    | `5`            | % a key press moves it; 1–50                                              |
| `min`     | `1`            | % it never goes below; `0` lets the screen go black                       |
| `osd`     | `true`         | Show the OSD on each message                                              |
| `timeout` | `1500`         | ms the OSD stays after the last press                                     |

The OSD is `[osd] width` wide (260 px by default); see
[Banners](../../apps/wl-dock/PLUGINS.md#banners). It shows on the
outputs that show banners (`[banners] output`).

## A tile

To also have a tile, add a widget table and pin it. It shares the
plugin's state, so the keys and the slider move the same level:

```toml
[widget.brightness]
name = "Brightness"
```

```sh
wl-dock pin @brightness
```

The tile is a ring around a sun that both grow with the level. Its popup
has a slider, which sets the level as you drag (without the OSD).

## Troubleshooting

- **Nothing happens.** The dock's log says why: no backlight under
  `/sys/class/backlight`, or logind refused. logind only sets the
  brightness for the session that is active on its seat, so the dock has
  to run in your graphical session.
- **The wrong device.** With several backlights (a laptop with a
  discrete GPU may have two), set `device` to the one that works.
- **The level jumps back.** Another tool (a daemon that dims the screen)
  set it too. The plugin reads the level again before each change, so the
  next press starts from where that tool left it.

