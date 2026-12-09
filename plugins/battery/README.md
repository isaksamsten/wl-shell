# Battery plugin for wl-dock

Shows the battery as a ring on a dock tile. The ring moves smoothly when
the charge changes, a glint runs along it while charging, and it pulses
red when the battery is critically low. The plugin also sends a warning
when the battery runs low. It reads UPower's display device over D-Bus,
so it updates only when the battery changes. The plugin comes with wl-shell, and does nothing until you add it to your config.

## Install

wl-shell's packages install this plugin to `/usr/share/wl-shell/plugins/`,
so with them you only need the config below. From a checkout without
packages, copy it first.

From the root of the wl-shell checkout, copy this folder (its [`init.lua`](init.lua))
next to your wl-dock config, under `plugins/`:

```sh
dock_config="${XDG_CONFIG_HOME:-$HOME/.config}/wl-dock"
mkdir -p "$dock_config/plugins"
cp -ri plugins/battery "$dock_config/plugins/"
```

Add a widget table to your config, then pin it:

```toml
[widget.battery]
name = "Battery"
```

```sh
wl-dock pin @battery
```

## Options

| Option        | Default    | Meaning                                                                    |
| ------------- | ---------- | -------------------------------------------------------------------------- |
| `low`         | `20`       | % at which the ring turns orange and a warning is sent                     |
| `critical`    | `10`       | % at which the ring turns red and pulses, and a critical warning is sent   |
| `span`        | `"normal"` | Tile width on a bottom dock: `"normal"`, `"wide"` or `"extra-wide"`        |
| `notify`      | `true`     | Send the low and critical warnings while the battery is discharging        |
| `notify_full` | `false`    | Also send a short notification when the battery is fully charged           |

A wide tile shows the remaining time in large text next to the ring. Side
docks always use square tiles. The popup shows the status, the remaining
time, the power draw and the energy.

## Notifications

Warnings go to the included [`notifications`](../../apps/wl-dock/PLUGINS.md#notifications)
plugin, so enable it with a `[plugin.notifications]` table. Each warning
is sent once per discharge. The critical one replaces the low one, gets
through do not disturb, and stays until the charger is plugged in.
Plugging in closes the warning.

Without the notifications plugin, the dock pulses instead: three times
when the battery is low. When it is critical, the dock keeps pulsing until
you plug in, and a hidden dock comes back.

Animations follow `[widgets] animations`. When that is `false`, the ring
stands still.

