# OSD plugin for wl-dock

Shows system changes in the dock's on-screen display: a small card with an
icon, a bar and a value, just above the dock (beside a side dock), that goes
by itself a moment after the last change. It listens and shows. It doesn't
change anything, so your keys keep doing what they already do (`wpctl`,
`brightnessctl`, the compositor, the firmware). It ports
[noctalia](https://github.com/noctalia-dev/noctalia)'s OSD. The plugin comes with wl-shell, and does nothing until you add it to your config.

| Kind                 | Shows                                                       | Comes from                                              |
| -------------------- | ----------------------------------------------------------- | ------------------------------------------------------- |
| `volume_output`      | The default output's volume and mute, its name when it changes | PipeWire (`pw-dump --monitor`, through `jq`)          |
| `volume_input`       | The same for the default microphone                         | PipeWire                                                |
| `brightness`         | The backlight's level                                       | `/sys/class/backlight/<device>/brightness` (inotify)    |
| `keyboard_backlight` | The keyboard backlight's level                              | UPower (`KbdBacklight`)                                 |
| `lock_keys`          | Caps, Num and Scroll Lock on or off                         | `/sys/class/leds/*::capslock` and the rest, polled      |
| `keyboard_layout`    | The layout's name when it changes                           | The compositor: niri, umbriel, sway or Hyprland         |
| `media`              | The track, with its cover, when the playing player's changes | MPRIS (the `shell.mpris` library)                     |
| `media_volume`       | A player's own volume                                       | MPRIS                                                   |
| `privacy`            | A microphone, camera or screen capture starting or stopping | PipeWire links, and the camera's privacy LED            |
| `wifi`               | Wi-Fi on or off                                             | NetworkManager (`WirelessEnabled`)                      |
| `bluetooth`          | Bluetooth on or off                                         | BlueZ (each adapter's `Powered`)                        |
| `power_profile`      | The power profile                                           | power-profiles-daemon (`ActiveProfile`)                 |
| `custom`             | What you send it                                            | The `osd.show` topic                                    |

Only changes show: what each source says when the plugin starts (or when
PipeWire restarts) is the baseline. One OSD shows at a time. A newer one
takes the place of the old one.

## Install

wl-shell's packages install this plugin to `/usr/share/wl-shell/plugins/`,
so with them you only need the config below. From a checkout without
packages, copy it first.

You need `pw-dump` (part of PipeWire) and `jq` for volume and privacy. Copy
this folder (its [`init.lua`](init.lua)) next to your wl-dock config, under `plugins/`:

```sh
dock_config="${XDG_CONFIG_HOME:-$HOME/.config}/wl-dock"
mkdir -p "$dock_config/plugins"
cp -ri plugins/osd "$dock_config/plugins/"
```

and add its table to your config:

```toml
[plugin.osd]
```

It is a background plugin. It needs no tile and nothing to pin.

To change the levels from your keys, pair it with the
[levels plugin](../levels/README.md). It sets them, and this plugin
shows them.

## Options

In the `[plugin.osd]` table:

| Option      | Default        | Meaning                                                                                                        |
| ----------- | -------------- | -------------------------------------------------------------------------------------------------------------- |
| `timeout`   | `1500`         | ms an OSD stays after the last change                                                                          |
| `backlight` | the first one  | The backlight under `/sys/class/backlight` to follow, such as `"intel_backlight"`                              |
| `layout`    | `"auto"`       | Where the keyboard layout comes from: `"auto"`, `"niri"`, `"umbriel"`, `"sway"`, `"hyprland"`, `false`, or a command (below) |
| `poll`      | `200`          | ms between looks at the lock keys' LEDs (50–5000)                                                              |
| `kinds`     | all on         | A table turning kinds on or off                                                                                |

```toml
[plugin.osd]
timeout = 2000

[plugin.osd.kinds]
media = false
lock_keys = false
```

A kind that is off doesn't start its source either: with `volume_output`,
`volume_input` and `privacy` off, `pw-dump` doesn't run.

`layout = "auto"` picks the compositor from the environment (`NIRI_SOCKET`,
`HYPRLAND_INSTANCE_SIGNATURE`, `SWAYSOCK`, or `umbriel` in
`XDG_CURRENT_DESKTOP`). Hyprland's needs `socat`. For another compositor,
give a command (a shell string or an argv list) that prints the layout's
name each time it changes, one per line.

Beside a left or right dock, levels rise from the icon toward the
percentage. Text-only messages and all OSDs above a bottom dock stay
horizontal. The OSD follows `[banners] output`; see
[Banners](../../apps/wl-dock/PLUGINS.md#banners).

```toml
[osd]
length = 260      # Height of a vertical level, px
width = 260       # Width of a horizontal card, px
align = "center"  # Along a side panel: "start", "center" or "end"
```

## Your own

`osd.show` shows anything: for night light, an idle inhibitor or do not
disturb, from the script that turns them on. The payload is text, or JSON
with `icon` (an icon name), `text`, `value` (0–100, for a bar), `image`
(a path or URL in place of the icon) and `inactive` (dimmed):

```sh
echo "Hello" | wl-dock emit --topic osd.show
echo '{"icon": "night-light-symbolic", "text": "Night Light On"}' | wl-dock emit --topic osd.show
echo '{"icon": "audio-volume-high-symbolic", "text": "60%", "value": 60}' | wl-dock emit --topic osd.show
```

Other plugins can send it with `shell.emit('osd.show', { … })`.

## How it decides

- **Volume.** The default output's volume or mute changed: its level. The
  default output changed (headphones plugged in): its name. The
  microphone's OSD waits for half a second after the output's, as both
  change together when a headset comes or goes. The level is the cube root
  of PipeWire's, as `wpctl` shows it.
- **Privacy.** A microphone capture is a link from an `Audio/Source` to a
  recording stream (not a loopback, a passive node or a monitor). A camera
  capture is a link from a `Video/Source` to a video stream, or the
  camera's `*::privacy_led` lit (which also catches apps that open the
  camera without PipeWire). A screen capture is a video source whose name
  looks like a screen cast (`xdpw-stream`, `screen…`, `webrtc…`, as
  noctalia guesses). A change shows once it has held for half a second,
  since browsers open every camera for a moment when they look for one.
- **Media.** The followed player is the one playing, else the one that
  changed last. Its track shows once it has held for 0.4 s (seeking
  republishes the metadata) and only while it plays. A player followed
  anew doesn't show its current track.
- **Brightness.** A write to the backlight's `brightness` file (logind,
  `brightnessctl`, the levels plugin) shows. A change the firmware
  makes by itself doesn't, since sysfs only tells inotify about writes.

## Troubleshooting

The dock's log (`wl-dock: plugin osd:`) says when a source can't start or
exits; each one starts again after 1 s, doubling up to a minute.

- **No volume.** `pw-dump` or `jq` is missing. Try
  `pw-dump --monitor --no-colors | jq -c '.[] | .id'` in a terminal.
- **No brightness.** Set `backlight` when there are several devices.
- **No keyboard layout.** Set `layout` to your compositor, or to a command.
- **No lock keys.** Your keyboard has no LEDs in `/sys/class/leds`. LEDs
  of a keyboard plugged in later are found within 30 s.
- **Not shown in noctalia's kinds:** caffeine, night light and do not
  disturb belong to noctalia itself; send them with `osd.show`.

