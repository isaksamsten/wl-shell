# Control center plugin for wl-dock

A control center on a dock tile, in the spirit of noctalia's and GNOME's
quick settings. The plugin comes with wl-shell, and does nothing until you add it to your config.

- **The tile** is a small copy of the panel. The Wi-Fi signal, Bluetooth
  (with a dot for each connected device) and the battery's charge are
  drawn at their levels, with the volume and brightness sliders under
  them. A knob slides when its level changes. Wi-Fi pulses while it
  connects, and Bluetooth while it looks for devices. The battery turns
  orange when low, red when nearly empty and green while charging. A
  middle click mutes or unmutes the output.
- **Hovering it** shows the quick toggles in a popup: Wi-Fi, Bluetooth,
  do not disturb, dark style, night light, keep awake, the power mode,
  the microphone, airplane mode, and your own. Under them are the volume
  and brightness sliders. A tile with a chevron opens its section of the
  panel. The battery shows at the top, with buttons that open the panel.
- **A click** opens a panel out of the dock, with four sections:
  - **Network:** the Wi-Fi networks in range. Click one to join it; a
    secured network asks for its password right there. Saved and
    connected networks have **Disconnect** and **Forget**. Also wired
    devices, and your VPN and WireGuard profiles, each with a switch.
  - **Bluetooth:** paired devices, and the devices nearby while the
    section shows. Click a device to connect, disconnect or pair it.
  - **Sound:** the output and input volumes, the default devices, and
    each app's volume.
  - **Power:** the battery, the power mode, and lock, suspend, log out,
    restart and shut down. The last three take a second click.

| Part              | Comes from                                                                        |
| ----------------- | --------------------------------------------------------------------------------- |
| Wi-Fi, wired, VPN | NetworkManager, over the system bus                                               |
| Bluetooth         | BlueZ, over the system bus (`rfkill` unblocks a soft-blocked adapter)             |
| Sound             | PipeWire: `pw-dump --monitor` through `jq`, and `wpctl` to set things             |
| Brightness        | `/sys/class/backlight`, set through logind (no root, no `brightnessctl`)          |
| Power mode        | power-profiles-daemon                                                             |
| Battery           | UPower                                                                            |
| Session           | logind; logging out asks niri, Hyprland or Sway, else ends the session            |
| Dark style        | The settings portal (`color-scheme`), set with `gsettings`                        |
| Do not disturb    | The included [`notifications`](../../apps/wl-dock/PLUGINS.md#notifications) plugin |
| Keep awake        | `systemd-inhibit --what=idle`                                                     |

A part whose source isn't there leaves its tiles and sections out or
says so. For example, without NetworkManager there is no Wi-Fi tile.

For brightness, volume and keyboard-light keys, add the
[levels plugin](../levels/README.md). The sliders here follow what it
sets, and the [osd plugin](../osd/README.md) shows each change.

## Install

wl-shell's packages install this plugin to `/usr/share/wl-shell/plugins/`,
so with them you only need the config below. From a checkout without
packages, copy it first.

From the root of the wl-shell checkout, copy this folder (its [`init.lua`](init.lua))
next to your wl-dock config, under `plugins/`:

```sh
dock_config="${XDG_CONFIG_HOME:-$HOME/.config}/wl-dock"
mkdir -p "$dock_config/plugins"
cp -ri plugins/control "$dock_config/plugins/"
```

Add a plugin table and a widget table to your config, then pin it:

```toml
[plugin.control]               # The state and the options

[widget.control]               # The tile
name = "Control Center"
```

```sh
wl-dock pin @control
```

The plugin takes messages, so the tile shares the `[plugin.control]`
table's state. Put the options there, not in `[widget.control]`.

## Messages

| Topic            | Payload                               | Does                                           |
| ---------------- | ------------------------------------- | ---------------------------------------------- |
| `control.toggle` | none, or a section                    | Opens the panel (at that section) or closes it |
| `control.open`   | none, or a section                    | Opens it, or goes to that section              |
| `control.close`  | none                                  | Closes it                                      |
| `control.quick`  | a tile's id, optionally `on` or `off` | Flips that quick toggle, or sets it            |

The sections are `network` (or `wifi`), `bluetooth`, `audio` (or
`sound`) and `power`.

```sh
wl-dock emit --topic control.toggle
echo bluetooth | wl-dock emit --topic control.open
echo "wifi off" | wl-dock emit --topic control.quick
echo '{"id": "caffeine", "on": true}' | wl-dock emit --topic control.quick
```

`control.quick` also works for tiles not listed in `quick`. Asked with
`wl-dock ask` (with the topic in `[messages] ask-topics`), it replies
`on` or `off`.

## Options

In the `[plugin.control]` table:

| Option                                            | Default                    | Meaning                                                                                                                                                  |
| ------------------------------------------------- | -------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `quick`                                           | all of them, then your own | The quick tiles, in order: `wifi`, `bluetooth`, `dnd`, `dark_mode`, `night_light`, `caffeine`, `power_profile`, `mic`, `airplane`, and your toggles' ids |
| `toggles`                                         | —                          | Your own toggles, and the presets' commands (below)                                                                                                      |
| `sections`                                        | all four                   | The panel's sections, in order                                                                                                                           |
| `max_volume`                                      | `1`                        | The sliders' top, up to `1.5` for 150%                                                                                                                   |
| `brightness`                                      | the first backlight        | A device under `/sys/class/backlight`, or `false` for no slider                                                                                          |
| `sound`                                           | `true`                     | `false`: don't run `pw-dump` (no sound section, sliders or microphone tile)                                                                              |
| `confirm`                                         | `true`                     | Log out, restart and shut down take a second click                                                                                                       |
| `network_settings`                                | `["nm-connection-editor"]` | What **Network Settings** runs; `false` leaves the button out                                                                                            |
| `bluetooth_settings`                              | —                          | What **Bluetooth Settings** runs, such as `["blueman-manager"]`                                                                                          |
| `audio_settings`                                  | —                          | What **Sound Settings** runs, such as `["pavucontrol"]`                                                                                                  |
| `lock`, `suspend`, `logout`, `reboot`, `poweroff` | logind                     | Commands to run instead, such as `lock = ["swaylock", "-f"]`                                                                                             |
| `span`                                            | `"normal"`                 | `"wide"` or `"extra-wide"`: on a bottom dock, the tile is wider and its sliders longer                                                                   |

Commands are lists of arguments, or a string for `sh -c`.

## Your own toggles

Each `[[plugin.control.toggles]]` table is a tile. It has an `id`, a
`name` and an `icon` (a theme icon name, and `icon_off` for when it is
off), and one way of working:

- **A command toggle** has `on` and `off` commands. `state` is a command
  that says whether it is on: by its exit status (0 is on), or, with
  `on_when`, by whether its output matches that Lua pattern. The state
  is read when the plugin starts, after each change, when the popup
  opens, and every `interval` ms if you set it (at least 1000). Without
  `state`, the tile shows what it last set.
- **A daemon toggle** has a `daemon` command. The toggle is on while the
  process the plugin started runs. Turning it off stops the process and
  its children.
- **A button** has a `run` command. It runs on each click and is never on.

`section` gives the tile a chevron to that section of the panel.

```toml
[[plugin.control.toggles]]
id = "vpn"
name = "Work VPN"
icon = "network-vpn-symbolic"
on = ["nmcli", "connection", "up", "Work"]
off = ["nmcli", "connection", "down", "Work"]
state = ["sh", "-c", "nmcli -t -f NAME connection show --active | grep -qx Work"]
section = "network"

[[plugin.control.toggles]]
id = "recording"
name = "Record"
icon = "media-record-symbolic"
daemon = ["wf-recorder", "-f", "/tmp/recording.mp4"]

[[plugin.control.toggles]]
id = "picker"
name = "Pick Color"
icon = "color-select-symbolic"
run = "hyprpicker -a"

[plugin.control]
quick = ["wifi", "bluetooth", "dnd", "vpn", "recording", "picker"]
```

### The presets

`dark_mode`, `night_light` and `caffeine` are toggles too. A
`[[plugin.control.toggles]]` table with one of these ids changes its
commands, name or icon:

- **`dark_mode`** reads `color-scheme` from the settings portal and
  follows its changes. It sets the style with `gsettings set
org.gnome.desktop.interface color-scheme prefer-dark` (`default` to
  turn it off), which xdg-desktop-portal-gnome and -gtk read and pass
  on to apps. If your setup switches themes another way (darkman, a
  script that also changes your terminal's colors), give your own `on`
  and `off`. Give a `state` too, unless the portal still tells:

  ```toml
  [[plugin.control.toggles]]
  id = "dark_mode"
  on = ["darkman", "set", "dark"]
  off = ["darkman", "set", "light"]
  ```

- **`night_light`** has no command by default, since it depends on the
  tool you use, so its tile only shows once you give it one. Give a
  daemon that tints the screen while it runs:

  ```toml
  [[plugin.control.toggles]]
  id = "night_light"
  daemon = ["wlsunset", "-l", "59.3", "-L", "18.1"]   # or ["hyprsunset", "-t", "4000"]
  ```

- **`caffeine`** (**Keep Awake**) holds an idle inhibitor with
  `systemd-inhibit --what=idle` while it is on. hypridle respects that;
  swayidle doesn't. For swayidle, give your own `on` and `off` that stop
  and start it, or a daemon that inhibits idle through the compositor.

## Wi-Fi

- **Joining** a secured network makes a new NetworkManager profile with
  the password (WPA/WPA2 personal and WPA3). The password goes over
  D-Bus, never on a command line.
- **A saved network** joins with its profile. If its password is wrong
  or missing, the plugin asks again, and the new password replaces the
  profile.
- **Enterprise (802.1X) and WEP networks** need setting up in
  **Network Settings**.
- **Hidden networks** aren't listed; add them with `nmcli` or the
  network settings.
- If another NetworkManager secret agent runs (nm-applet, GNOME Shell),
  it may ask for passwords first.
- The list is refreshed each time the section opens (at most every 10 s)
  and with its refresh button.

## Bluetooth

While the section shows, the plugin looks for devices for up to a
minute. A new device pairs, is trusted (so it can connect by itself
later) and connects in one click. The plugin has no pairing agent, so
devices that need a PIN or passkey (most keyboards) need
`bluetoothctl` or another Bluetooth manager to pair. Headsets, speakers
and mice pair without one.

## Troubleshooting

- **No sound section.** It needs `pw-dump` (PipeWire) and `jq`. The
  dock's log says why the stream stopped.
- **Wi-Fi or Bluetooth switches do nothing.** polkit decides whether
  you may change them. A local, active session normally may. The panel
  shows the error.
- **No do not disturb tile.** It needs the included `notifications`
  plugin (`[plugin.notifications]`).
- **No brightness slider.** There is no backlight under
  `/sys/class/backlight` (a desktop monitor), or `brightness = false`.
