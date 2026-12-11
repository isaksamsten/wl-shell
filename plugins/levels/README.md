# Levels plugin for wl-dock

The keys for the screen's backlight, the volume, the microphone and the
keyboard's backlight. Bind your compositor's keys to its messages. It
sets the levels and shows nothing itself:

- The [osd plugin](../osd/README.md) shows each change in the on-screen
  display.
- The [control plugin](../control/README.md)'s sliders follow.

Each plugin works without the others. The plugin comes with wl-shell, and
does nothing until you add it to your config.

| Level             | Set with                                                                   |
| ----------------- | -------------------------------------------------------------------------- |
| Screen backlight  | logind (`SetBrightness` on your session): no root, no `brightnessctl`      |
| Volume, microphone | `wpctl` (PipeWire), on the default output and input                       |
| Keyboard backlight | UPower (`KbdBacklight`)                                                   |

It runs no process and keeps no stream open. A key press reads the level
and sets it (the volume through one `wpctl` call).

## Install

wl-shell's packages install this plugin to `/usr/share/wl-shell/plugins/`,
so with them you only need the config below. From a checkout without
packages, first copy this folder and the `shell` library folder next to
your wl-dock config, under `plugins/`:

```sh
dock_config="${XDG_CONFIG_HOME:-$HOME/.config}/wl-dock"
mkdir -p "$dock_config/plugins"
cp -ri plugins/levels plugins/shell "$dock_config/plugins/"
```

Add its table to your config, and the osd plugin's for the on-screen
display:

```toml
[plugin.levels]
[plugin.osd]
```

Then bind the keys. For niri:

```kdl
binds {
    XF86MonBrightnessUp allow-when-locked=true { spawn "wl-dock" "emit" "--topic" "levels.brightness.up"; }
    XF86MonBrightnessDown allow-when-locked=true { spawn "wl-dock" "emit" "--topic" "levels.brightness.down"; }
    XF86AudioRaiseVolume allow-when-locked=true { spawn "wl-dock" "emit" "--topic" "levels.volume.up"; }
    XF86AudioLowerVolume allow-when-locked=true { spawn "wl-dock" "emit" "--topic" "levels.volume.down"; }
    XF86AudioMute allow-when-locked=true { spawn "wl-dock" "emit" "--topic" "levels.volume.mute"; }
    XF86AudioMicMute allow-when-locked=true { spawn "wl-dock" "emit" "--topic" "levels.mic.mute"; }
    XF86KbdBrightnessUp allow-when-locked=true { spawn "wl-dock" "emit" "--topic" "levels.keyboard.up"; }
    XF86KbdBrightnessDown allow-when-locked=true { spawn "wl-dock" "emit" "--topic" "levels.keyboard.down"; }
    XF86KbdLightOnOff allow-when-locked=true { spawn "wl-dock" "emit" "--topic" "levels.keyboard.toggle"; }
}
```

For Sway or Hyprland:

```sh
# sway
bindsym --locked XF86MonBrightnessUp exec wl-dock emit --topic levels.brightness.up
bindsym --locked XF86AudioRaiseVolume exec wl-dock emit --topic levels.volume.up
bindsym --locked XF86AudioMute exec wl-dock emit --topic levels.volume.mute
# hyprland
bindel = , XF86MonBrightnessUp, exec, wl-dock emit --topic levels.brightness.up
bindel = , XF86AudioRaiseVolume, exec, wl-dock emit --topic levels.volume.up
bindl = , XF86AudioMute, exec, wl-dock emit --topic levels.volume.mute
```

## Messages

| Topic                                     | Payload                    | Does                                                         |
| ----------------------------------------- | -------------------------- | ------------------------------------------------------------ |
| `levels.brightness.up`, `.down`           | none, or a step in %       | To the next multiple of the step, no lower than `brightness_min` |
| `levels.brightness.set`                   | a level in %               | Sets it                                                      |
| `levels.volume.up`, `.down`               | none, or a step in %       | Up or down by the step, no higher than `max_volume`          |
| `levels.volume.set`                       | a level in %               | Sets it                                                      |
| `levels.volume.mute`                      | none, or `on` or `off`     | Flips the mute, or sets it                                   |
| `levels.mic.up`, `.down`, `.set`, `.mute` | as for the volume          | The same, for the default input                              |
| `levels.keyboard.up`, `.down`             | none, or a step in levels  | Up or down by the step                                       |
| `levels.keyboard.set`                     | a level in %               | To the nearest level it has                                  |
| `levels.keyboard.toggle`                  | none                       | Off, or back to the level it had                             |

```sh
wl-dock emit --topic levels.brightness.up
echo 10 | wl-dock emit --topic levels.brightness.down   # A 10% step
echo 40 | wl-dock emit --topic levels.brightness.set
echo off | wl-dock emit --topic levels.mic.mute
```

Brightness levels go to multiples of the step, so pressing up and down
always lands on the same levels (5%, 10%, 15% and so on). With
`wl-dock ask` (the topic in `[messages] ask-topics`), the brightness
topics reply with the new level in %.

Presses that come while `wpctl` still runs add up into the next call. A
held key doesn't start a pile of processes.

## Options

In the `[plugin.levels]` table:

| Option            | Default       | Meaning                                                                          |
| ----------------- | ------------- | -------------------------------------------------------------------------------- |
| `backlight`       | the first one | The backlight under `/sys/class/backlight`, such as `"intel_backlight"`; `false` for none |
| `brightness_step` | `5`           | % a key moves the backlight; 1–50                                                |
| `brightness_min`  | `1`           | % it never goes below; `0` lets the screen go black                              |
| `volume_step`     | `5`           | % a key moves the volume or the microphone; 1–50                                 |
| `max_volume`      | `1`           | The top, up to `1.5` for 150% (`wpctl set-volume -l`)                            |
| `unmute`          | `true`        | A change of the volume (or the microphone's) unmutes it                          |
| `keyboard`        | `true`        | `false`: no keyboard backlight (UPower isn't asked)                              |
| `keyboard_step`   | `1`           | Levels a key moves the keyboard's backlight; 1–10                                |

## Troubleshooting

The dock's log (`wl-dock: plugin levels:`) says why a key did nothing.

- **Brightness.** There is no backlight under `/sys/class/backlight` (a
  desktop monitor), or logind refused. logind only sets the brightness for
  the session that is active on its seat, so the dock has to run in your
  graphical session. With several backlights (a laptop with a discrete
  GPU may have two), set `backlight` to the one that works.
- **The level jumps back.** Another tool (a daemon that dims the screen)
  set it too. The plugin reads the level again before each press, so the
  next press starts from where that tool left it.
- **Volume.** `wpctl` is missing, or PipeWire (WirePlumber) doesn't run.
- **Keyboard.** UPower finds no keyboard backlight. Some laptops change it
  in the firmware, so the key never reaches the compositor; then there
  is nothing to bind.

