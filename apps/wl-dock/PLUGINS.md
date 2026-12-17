# wl-dock widgets and plugins

A **widget** is a Lua 5.4 plugin that draws part of the dock. It can sit
behind an app's item, where it can replace the app's label (the name shown on
hover) and icon, make the tile longer and add a popup. It can also be an item
of its own (a _standalone_ widget) that you pin, drag and remove like an app.

This document covers [using widgets](#using-widgets), the
[included plugins](#included-plugins), and
[writing your own](#writing-a-plugin), followed by a
[reference](#reference) for the hooks, the `shell` API, UI trees and D-Bus.

- [Using widgets](#using-widgets)
- [Included plugins](#included-plugins)
- [Optional plugins](#optional-plugins)
- [Writing a plugin](#writing-a-plugin)
- [How a plugin runs](#how-a-plugin-runs)
- [Reference](#reference)
  - [Hooks](#hooks)
  - [Launcher actions](#launcher-actions-1)
  - [Launcher sources](#launcher-sources-1)
  - [The `shell` API](#the-shell-api)
  - [UI trees](#ui-trees)
  - [Canvas](#canvas)
  - [D-Bus](#d-bus)
  - [The `mpris` module](#the-mpris-module)
- [Examples](#examples)
- [Tips and troubleshooting](#tips-and-troubleshooting)

## Using widgets

### On an app

Give an `[app.<id>]` table a `widget`, either a plugin name or a table with
`plugin` and that placement's options:

```toml
[app.foot]
widget = "clock"
# or: widget = { plugin = "clock", format = "%H:%M:%S", face = true }
popup-delay = 400              # ms of hover before the popup; default: [widgets]
```

Clicking the item still launches or activates the app, and its menu, windows
and indicator stay the same. So on an app, a plugin's popup always opens on
hover, even if the plugin asks for `popup_on = 'click'`. If the plugin fails,
the app gets its own name, icon and size back.

### Standalone

Create a `[widget.<name>]` table and pin `@<name>`:

```toml
[widget.clock]
# plugin = "clock"             # Default: the table's name
name = "Clock"                 # Label and menu title; default: the table's name
popup-delay = 600
# format = "%H:%M"             # Every other key is an option for the plugin
```

```sh
wl-dock pin @clock
```

The widget goes at the end of the pinned apps. You can drag it anywhere
among the apps, or past the separator among the folders, up to just before
the Trash. The pins file (`$XDG_STATE_HOME/wl-dock/pinned`) holds it as an
`@clock` line. A `---` line in that file stands for the separator, and
`@name` lines after it sit among the folders.

Standalone widgets have no windows and no indicator. A left click opens or
closes the popup if the plugin has `popup_on = 'click'`. Otherwise the click
calls the plugin's `on_click('left')`, or opens or closes the popup if the
plugin has no `on_click`. A middle click calls `on_click('middle')`, and the
wheel calls `on_scroll(dir, output)` if the plugin has it. The
right-click menu has **Remove from Dock**, and dropping the widget on the
Trash does the same. Removing it deletes the `@clock` line but keeps
`[widget.clock]`, so you can pin it again later. Until the plugin draws an
icon, or while it is failing, the item shows a placeholder.

### Plugin tables and global settings

```toml
[plugin.clock]                 # Defaults for every placement of this plugin
# plugin = "clock"             # The module it runs; default: the table's name
format = "%H:%M"

[widgets]
enabled = true                 # false: no plugin runs
popup-delay = 300              # ms
budget = 1000000               # Lua instructions per hook call; 10000–1000000000
```

A plugin is a Lua module: the plugin `name` is the file `require('name')`
would load. wl-dock looks it up in this order:

1. `<name>.lua`, else `<name>/init.lua`, in the first folder of the
   search path that has either:
   1. each folder in `$WL_SHELL_PLUGIN_PATH` (separated by `:`): for
      development, a checkout's plugins over the ones installed
   2. `plugins/` next to the config file, usually
      `~/.config/wl-dock/plugins/`: for plugins only the dock should load
   3. `$XDG_CONFIG_HOME/wl-shell/plugins/`, usually
      `~/.config/wl-shell/plugins/`: the folder every wl-shell program
      that runs plugins looks in (wl-dock, and wl-wallpaper's desktop
      widgets)
   4. `wl-shell/plugins/` in `$XDG_DATA_HOME` (`~/.local/share`), then in
      each folder of `$XDG_DATA_DIRS` (`/usr/local/share`, `/usr/share`):
      where packages install plugins

No plugin is built into the dock: the [included plugins](#included-plugins)
are files that wl-shell's packages install to
`/usr/share/wl-shell/plugins/`. A file found earlier replaces one found
later, even if you create (or remove) it while the dock is running: a file
in `wl-dock/plugins/` replaces a shared one of the same name, which
replaces an installed one. Plugin names use letters, digits, `-` and `_`,
and `shell` is taken (by the [libraries](#modules)).

A plugin with helpers of its own is a folder: `<name>/init.lua` is the
plugin, and it loads the rest with its full name, as in Lua
(`require('name.lib.colors')` loads `<name>/lib/colors.lua`). See
[Modules](#modules).

To work on plugins from a checkout, put its folders first:

```sh
WL_SHELL_PLUGIN_PATH=$PWD/plugins wl-dock
```

Then every plugin in them, and the libraries, load from your copy, and a
plugin reloads when you save it. Without packages installed, this is also
how the dock finds the included plugins at all.

A shared plugin can serve both programs from one file: the dock asks for
`icon`, `label` and `popup`, wl-wallpaper for `desktop`. A plugin missing
the hooks one program asks for isn't an error there; it just shows nothing.
`shell.host` says which program runs it (`'dock'` or `'wallpaper'`).

A placement gets the options of its plugin table, with its own options
applied key by key on top. A plugin table also adds the plugin's
[launcher actions](#launcher-actions) and
[launcher sources](#launcher-sources), if it has any; its `setup(opts)`
gets the table's options.

A plugin table's name is the name it runs under; its `plugin` key picks
the module, found as above (default: the table's name). So one module can
run twice, with different options:

```toml
[plugin.light]
plugin = "osd"
key = "light"

[plugin.volume]
plugin = "osd"
key = "volume"
```

A placement names a plugin table the same way (`widget = "light"`), and
gets its module and options. There is no `path` key: to load a plugin
from elsewhere, put its folder on `$WL_SHELL_PLUGIN_PATH`.

## Included plugins

### `clock`

Shows an analog clock face as the icon, the time as the label and the date
in the popup. On an app it only sets the label by default, so the app keeps
its icon.

| Option   | Default                  | Meaning                                   |
| -------- | ------------------------ | ----------------------------------------- |
| `format` | `"%H:%M"`                | `os.date` format of the label             |
| `date`   | `"%A %e %B"`             | `os.date` format of the date in the popup |
| `face`   | standalone: on; app: off | Draw the clock face as the icon           |
| `popup`  | standalone: on; app: off | Show the popup                            |

### `player`

Shows what an MPRIS media player is playing: the cover art as the icon,
`title – artist` as the label, and a popup that can play, pause, skip and
seek.

On an app, it follows that app's own player. A player matches when its
`DesktopEntry`, or its bus name without the prefix and any `.instanceN`
suffix (`org.mpris.MediaPlayer2.spotify` becomes `spotify`), is one of the
app's ID, desktop entry or `StartupWMClass`, ignoring case. As a standalone
widget it follows whichever player is playing, or else the one that changed
last. Clicking the title in its popup raises that player's app.

```toml
[app.spotify]
widget = "player"

[app.firefox]
widget = { plugin = "player", player = "firefox" }

[widget.nowplaying]
plugin = "player"
name = "Now Playing"
span = "extra-wide"    # On a bottom dock: the title and artist beside the cover
```

| Option   | Default    | Meaning                                                                                                                                                                                   |
| -------- | ---------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `player` | —          | Pick the player by its bus name suffix instead of matching the app; a trailing `*` matches any rest (`"chromium*"`)                                                                       |
| `cover`  | `true`     | `false` keeps the item's icon                                                                                                                                                             |
| `label`  | `true`     | `false` keeps the item's name                                                                                                                                                             |
| `span`   | `"normal"` | `"wide"` or `"extra-wide"`: while there is a player, the tile is wider on a bottom dock, with the title (when extra-wide, also the artist) beside the cover. Side docks keep square tiles |

### `convert`

A [launcher action](#launcher-actions) rather than a widget: Tab on an image
in the launcher's file search offers **Convert image…**, whose choices are
the formats to convert to (not the image's own). The copy is written next
to the original with ImageMagick, as `photo.webp`, or `photo-2.webp` if that
name is taken, and `notify-send` says when it is done or what went wrong.

```toml
[plugin.convert]
```

| Option    | Default                                 | Meaning                                                                                                                    |
| --------- | --------------------------------------- | -------------------------------------------------------------------------------------------------------------------------- |
| `formats` | `["png", "jpg", "webp", "avif", "gif"]` | The formats offered, in order, as file extensions                                                                          |
| `command` | `["magick"]`                            | The converter, run as `command… <input> <output>`: `["convert"]` for ImageMagick 6, or anything taking those two arguments |
| `notify`  | `true`                                  | Tell with `notify-send` (if installed) when a conversion is done or fails; errors also go to the dock's stderr             |

### `calc`

A [launcher source](#launcher-sources): type `=` in the empty launcher, then
an expression. The result is in front as you type, and Enter copies it.

```toml
[plugin.calc]
```

| You type                                                    | You get                                                  |
| ----------------------------------------------------------- | -------------------------------------------------------- |
| `2^10`, `2**10`, `7 // 2`, `7 mod 2`, `5!`                  | 1024, 1024, 3, 1, 120                                    |
| `2(3 + 4)`, `2pi`, `-2^2`, `2^3^2`                          | 14, 6.28318530718, −4, 512                               |
| `sqrt 2`, `√16`, `sin(30°)`, `sin 30 deg`                   | 1.41421356237, 4, 0.5, 0.5                               |
| `log(8, 2)`, `ln e`, `round(pi, 3)`                         | 3, 1, 3.142                                              |
| `15% of 80`, `80 + 15%`, `80 - 25%`, `50%`                  | 12, 92, 60, 0.5                                          |
| `0xff`, `0b1010`, `0o17`, `1_000_000`                       | Hexadecimal, binary, octal, separators                   |
| `0xf0 & 0x3c`, `1 << 10`, `5 xor 3`, `~0`                   | 48, 1024, 6, −1: bit operations on integers (and `\|`)   |
| `255 in hex`, `0xff in bin`, `8 to oct`                     | 0xFF, 0b1111 1111, 0o10                                  |
| `0.75 in frac`, `1999 in roman`, `1e5 as sci`               | 3/4, MCMXCIX, 1 × 10⁵                                    |
| `10 km in mi`, `100°F to C`, `65 mph in km/h`               | 6.21371192237 mi, 37.7777777778 °C, 104.60736 km/h       |
| `1 GiB in MB`, `90 min in h`, `3 cups in ml`, `2 m² in ft²` | 1073.741824 MB, 1.5 h, 709.7647095 ml, 21.5278208334 ft² |
| `5 ft`                                                      | Its usual conversions, the most readable first           |
| `x = 6 * 7`, then `2x`                                      | Enter keeps `x`; then 84                                 |
| `ans + 1`                                                   | The last result copied, plus one                         |

- **Functions:** `sqrt`, `cbrt`, `abs`, `sign`, `floor`, `ceil`, `trunc`,
  `round(x, digits)`, `exp`, `ln`, `log(x, base)` (base 10 by default),
  `log2`, `log10`, `sin`, `cos`, `tan`, `asin`, `acos`, `atan(y, x)`,
  `atan2`, `sinh`, `cosh`, `tanh`, `asinh`, `acosh`, `atanh`, `hypot`,
  `min`, `max`, `sum`, `avg`, `gcd`, `lcm`, `fact`, `gamma`, `ncr`, `npr`,
  `deg(rad)` and `rad(deg)`. Without parentheses a function takes what
  follows up to the next operator: `sqrt 4 * 2` is 4.
- **Constants:** `pi` (`π`), `tau`, `e`, `phi`, `inf`, and `deg` (`°`),
  one degree in the angle unit, so `sin(30°)` works in either mode.
- **Units:** length, mass, time, temperature, data (`B`, `kB`, `MB`…,
  `KiB`, `MiB`…, and bits: `b`, `Kb`, `Mb`, `Gb`, `bit`), speed, area,
  volume, angle, energy, pressure and power, by symbol or name (`km`,
  `miles`, `°C`, `fahrenheit`, `GiB`, `km/h`, `cups`, `kWh`, `psi`, `hp`).
  Convert with `in`, `to` or `as`.
- **Extras:** an integer from hexadecimal, binary or bit operations, or of
  256 or more, also shows in hexadecimal and binary; a fraction that is
  exact (`0.1 + 0.2` is 3/10); a quantity, its conversions. Each row copies
  its own value, without grouping or units.
- **While typing:** a half-typed expression (`2 * (3 +`) keeps the last
  result shown until it makes sense again; a mistake shows nothing.
- **History:** the empty query lists the results copied before, for as
  long as the plugin runs.

| Option      | Default | Meaning                                                               |
| ----------- | ------- | --------------------------------------------------------------------- |
| `precision` | `12`    | Significant digits shown and copied (1–17)                            |
| `angle`     | `"rad"` | `"deg"`: `sin`, `cos` and `tan` take degrees and `asin`… give degrees |
| `grouping`  | `true`  | Group long numbers with commas (1,234,567); copies are never grouped  |
| `extras`    | `true`  | `false` shows only the result                                         |
| `history`   | `20`    | Results the empty query lists                                         |

### `calendar`

Shows a month calendar with an agenda of the events in Evolution Data Server
(EDS), the calendars of GNOME Calendar and Evolution. As a standalone widget
it draws a calendar page with today's date as its icon. Its label shows the
date and the event that is on now or comes next today. A left click opens
the popup. The popup has the month grid, buttons to page through months,
and an agenda that starts at the selected day. Days with events get a dot
for each event, up to three, in the colour of its calendar. Clicking a day
selects it, and paging to another month selects that month's first day, or
today in the current month. Clicking an event shows its time, place,
calendar, recurrence and description, with **Copy**, **Calendar** (show it
in GNOME Calendar) and **Open** buttons. **Open** runs `xdg-open` on the
event's `URL`, or on the first web link in its location or description,
such as a meeting link.

The page is a tear-off pad. When the day changes, yesterday's sheet peels
off and falls (with the band, at the turn of a month), and resting the
pointer on the tile curls its corner up on tomorrow's date. Events'
reminders (their alarms, as set in GNOME Calendar) rise out of the dock as
[banners](#banners) with the event's time and place, **Snooze**,
**Calendar** and **Join** (**Open** for a link that isn't a meeting)
buttons. A reminder stays until it is dismissed or the event is over; each
fires once, and one missed while the dock wasn't running still fires if
its event hasn't begun. A new one flicks the page's corner, and a hidden
dock glows until the popup opens. By default reminders are left to
`evolution-alarm-notify` when it runs, as it shows them already.

The plugin talks to EDS over D-Bus and needs it running (GNOME starts it).
By default it shows the enabled calendars that are shown in GNOME Calendar,
with their names and colours, and follows changes as they happen: an event
added in GNOME Calendar, or a calendar hidden there, shows at once. EDS
syncs the remote calendars (CalDAV, Google, Microsoft 365, webcal); opening
the popup asks it to refresh them, at most every five minutes. To add a
calendar, add it in GNOME Calendar or Evolution.

```toml
[widget.calendar]
name = "Calendar"
calendars = ["Work", "Family"]   # optional: only these
```

```sh
wl-dock pin @calendar
```

The plugin is [`plugins/calendar/init.lua`](../../plugins/calendar/init.lua).
If your dock doesn't find it by name, copy its folder to
`~/.config/wl-shell/plugins/` or put wl-shell's `plugins/` on
`$WL_SHELL_PLUGIN_PATH`.

| Option         | Default                                   | Meaning                                                                                                                                                                                                             |
| -------------- | ----------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `calendars`    | those shown in GNOME Calendar             | Names or EDS source UIDs of the calendars to show (enabled ones, shown in GNOME Calendar or not)                                                                                                                    |
| `week_start`   | `"monday"`                                | `"monday"`, `"sunday"` or `"saturday"`                                                                                                                                                                              |
| `week_numbers` | `false`                                   | Show ISO week numbers in the grid                                                                                                                                                                                   |
| `agenda_days`  | `14`                                      | Days the agenda covers from the selected day (1–366)                                                                                                                                                                |
| `format`       | `"%A %e %B"`                              | `os.date` format of the label's date                                                                                                                                                                                |
| `time`         | `"%H:%M"`                                 | `os.date` format of times                                                                                                                                                                                           |
| `face`         | standalone: on; app: off                  | Draw the calendar page as the icon                                                                                                                                                                                  |
| `label`        | `true`                                    | `false` keeps the item's name                                                                                                                                                                                       |
| `popup`        | `true`                                    | Show the popup                                                                                                                                                                                                      |
| `open`         | —                                         | argv for **Open**, e.g. `["gnome-calendar", "--date", "{date}"]`                                                                                                                                                    |
| `calendar_app` | `["gnome-calendar", "--uuid", "{event}"]` | argv for **Calendar**; `false` leaves the button out                                                                                                                                                                |
| `span`         | `"normal"`                                | `"wide"` or `"extra-wide"`: on a bottom dock, the tile is wider, with the next event today (when extra-wide, also the one after it) beside the page, or the weekday when none is left. Side docks keep square tiles |
| `reminders`    | `"auto"`                                  | Show events' reminders as banners: `true`, `false`, or `"auto"` (unless `evolution-alarm-notify` runs). Alarms up to a week ahead are seen                                                                          |
| `snooze`       | `5`                                       | Minutes **Snooze** puts a reminder off (1–240)                                                                                                                                                                      |
| `attention`    | `true`                                    | Light the dock from the item when a reminder comes, until the popup opens. The page's corner flicks either way                                                                                                      |

In `open` and `calendar_app`, `{title}`, `{url}`, `{uid}`, `{location}`,
`{start}`, `{date}`, `{calendar}` (the EDS source UID) and `{event}` (GNOME
Calendar's id of the occurrence) are replaced.

Recurring events support `FREQ` `DAILY`, `WEEKLY`, `MONTHLY` and `YEARLY`
with `INTERVAL`, `COUNT`, `UNTIL`, `BYDAY`, `BYMONTHDAY`, `BYMONTH`,
`BYSETPOS` and `WKST`, plus `EXDATE` and moved or changed occurrences
(`RECURRENCE-ID`). Cancelled events are left out. Times are shown in local
time. A time with a `TZID` is read in that zone, whether it is an IANA name,
a Windows name as Outlook and Exchange write it, or libical's, and a
repeating event keeps its time of day in its zone across DST changes. A zone
the time zone database doesn't know, such as Outlook's "(UTC+01:00)
Amsterdam, Berlin, ...", is asked of EDS, which keeps the definitions that
came with the invites. The event's details show its time in its zone when
that isn't local time. A `TZID` that nothing is known of is read as local
time. The agenda
lists at most 100 events and counts the rest.

### `recent`

Lists the files an app opened last, like the dock menus on macOS. Put it on
an app, and hovering the app's item shows a popup with its recent files,
newest first. Each file has its thumbnail (or an icon for its type), its
folder, and when it was opened. Clicking a file opens it in that app again.

```toml
[app."org.gnome.Papers"]
widget = "recent"

[app.libreoffice-writer]
widget = { plugin = "recent", apps = ["soffice"] }

[widget.recent]                # Standalone: every app's recent files
name = "Recent Documents"
```

The list comes from `~/.local/share/recently-used.xbel`. GTK apps, and
others that use the same file, record there each file they open and which
app opened it. The plugin watches the file, so the list updates as apps
open files. Files that no longer exist are left out. Thumbnails come from
the freedesktop thumbnail cache (`~/.cache/thumbnails`), as the file
manager made them. An image without a thumbnail shows itself.

An app records itself by a name and a command, such as `Document Viewer`
and `papers`. A file is the app's if either one matches one of the dock's
names for the app: its ID, desktop entry, `StartupWMClass` or name. Case,
spaces and punctuation don't count, and a reverse-DNS ID also matches by
its last part, so `org.gnome.Papers` matches `papers`. A file manager
records the files it opens in other apps under its own name, so those
files show on both items. If an app's files don't show, check the
`bookmark:application` names in the file and add them to `apps`.

As a standalone widget, a left click opens the popup, which lists the
recent files of every app. With `apps` set, it lists only those apps'
files. Each file opens in the app that used it last.

| Option       | Default                             | Meaning                                                                                                                      |
| ------------ | ----------------------------------- | ---------------------------------------------------------------------------------------------------------------------------- |
| `count`      | `10`                                | Files shown (1–12)                                                                                                           |
| `apps`       | —                                   | More names the app records files under, e.g. `["soffice"]`. Standalone: list only these apps' files                          |
| `thumbnails` | `true`                              | `false` shows type icons only                                                                                                |
| `open`       | `"app"`                             | `"app"`: the command the app recorded, else `xdg-open`; `"default"`: always `xdg-open`; or an argv with `{path}` and `{uri}` |
| `file`       | `$XDG_DATA_HOME/recently-used.xbel` | The bookmark file to read                                                                                                    |

### `downloads`

Shows a browser's downloads in progress as a disc at the bottom-right
corner of its icon (or a bar along its bottom), and lists them in a popup.
It watches the download folder with `shell.watch`. Firefox writes a download
to `name.part` and Chromium-based browsers to `name.crdownload`, and the file
gets its real name when it is done. A partial file doesn't say how big the
download will be, so the disc shows an arc that turns while data arrives
(the bar, a segment sweeping back and forth). If the browser also publishes
its progress over Unity LauncherEntry, as Chromium does, the disc fills to
that instead, easing to each new value. A download that hasn't grown for a
few seconds is _waiting_: the arc stands still, in grey. When the last
download finishes, the disc fills with a check mark for a moment. With
several downloads at once, a badge at the top-right corner counts them. The
app's icon itself is left as it is.

The label shows the file name, its size so far and the speed, or _Waiting_
in the speed's place. A download whose name the browser doesn't know yet is
_Starting…_. In the popup, a download in progress has a bar (filling, or
sweeping while its size is unknown) and a click opens its folder; a finished
one opens on a click, and its folder button shows it selected in the file
manager (`org.freedesktop.FileManager1`, else it opens the folder). **Clear**
empties the list of finished downloads, not the folder.

```toml
[app.firefox]
widget = "downloads"

[app.chromium]
widget = { plugin = "downloads", style = "bar" }

[widget.downloads]             # Standalone: every browser's downloads
name = "Downloads"
```

On an app, the plugin only follows that browser's kind of file, guessed
from the app's names (Firefox, LibreWolf, Zen… or Chromium, Chrome, Brave,
Vivaldi, Edge…). While nothing is downloading and nothing has finished
since the plugin started, the browser keeps its own icon, label and no
popup. A finished download leaves the list when its file is moved or
deleted. A cancelled download doesn't show up in the list.

| Option     | Default                                     | Meaning                                                                                |
| ---------- | ------------------------------------------- | -------------------------------------------------------------------------------------- |
| `folders`  | The XDG download folder, else `~/Downloads` | Folders to watch: a string or a list                                                   |
| `browser`  | Guessed from the app; standalone `"all"`    | `"firefox"` (`.part`), `"chromium"` (`.crdownload`) or `"all"`                         |
| `style`    | `"ring"`                                    | `"ring"`: a disc at the icon's corner; `"bar"`: a pill along its bottom                |
| `keep`     | `5`                                         | Finished downloads listed (0–20)                                                       |
| `open`     | `["xdg-open"]`                              | argv that opens a finished download, with its path added at the end                    |
| `interval` | `1000`                                      | The shortest time in ms between looks at the folders while files change (at least 250) |

### `notifications`

A notification server, in place of mako, dunst or swaync: it owns
`org.freedesktop.Notifications` on the session bus, so `notify-send` and
every app's notifications come to the dock. A new one rises out of the
dock as a [banner](#banners), and the history opens out of the dock as an
[area](#areas): grouped by app, the newest first, each with its time and
actions, and a swipe or `×` to dismiss it, with **Clear all** and a do
not disturb switch at the top. Pinned as `@notifications`, the tile is a
tray with a card for each app with notifications that came since the
history was last open: the newest app's on top with its icon, a count on
the cards of apps with more than one, critical ones red, and at most
five, the bottom one saying how many more there are. A new one's card
drops onto the pile; under the pointer, the top three fan out; under do
not disturb, a frosted sheet covers the tray. A click on it opens the
history, a middle click turns do not disturb on or off.

```toml
[plugin.notifications]         # The server; required

[widget.notifications]         # The card stack, shown while `@notifications` is pinned
name = "Notifications"
```

```sh
wl-dock emit --topic notifications.toggle   # Open or close the history
wl-dock emit --topic notifications.dnd      # Do not disturb on or off
```

Another notification server owns the name until it stops, and the tile
and its label say which one does (`mako is the notification server`);
once it stops, the plugin takes the name. Stop it, and keep it from
starting: remove it from your compositor's autostart, and mask its
service (`systemctl --user mask mako`), since D-Bus starts a server whose
`.service` file is installed when a notification comes while nothing owns
the name. The plugin implements the
[Desktop Notifications spec 1.2](https://specifications.freedesktop.org/notification-spec/latest/):

- **Body:** markup (`<b>`, `<i>`, `<u>`), links, which open with
  `xdg-open` (`http`, `https` and `mailto` only), and `<img>` as its alt
  text.
- **Images:** `image-data`, `image-path`, the app icon, else the icon of
  the `desktop-entry` hint's app.
- **Actions:** buttons; `default` is a click on the notification itself.
  Without one, a click brings the `desktop-entry` app's window forward.
  `action-icons` shows icons instead of labels. The app gets an
  activation token (`ActivationToken`) to raise its window with.
- **Hints:** `urgency` (critical: never times out, has a red edge, uses
  the `critical` color, and shows under do not disturb), `transient` (no
  history), `resident` (stays after an action),
  `x-canonical-private-synchronous` and `replaces_id` (updated in place),
  `value` (a progress bar), `sound-file`, `sound-name` and
  `suppress-sound` (played with `canberra-gtk-play`, if installed).
- **Closing:** a banner that times out leaves the notification in the
  history (`persistence`); it closes when it is dismissed there, cleared,
  its action runs, the app closes it, or it falls off the end of the
  history. Transient ones close when their banner goes.
- **Do not disturb:** no banners, sounds or attention, but for critical
  notifications; everything still goes into the history.

A new notification's card drops onto the stack, and the dock lights up
from the stack while something is unread, until the history opens (the
`attention` option).

| Option      | Default     | Meaning                                                                                                                             |
| ----------- | ----------- | ----------------------------------------------------------------------------------------------------------------------------------- |
| `timeout`   | `5000`      | ms a banner shows when the sender asks for the default                                                                              |
| `history`   | `100`       | Notifications kept (up to 1000); `0` keeps none                                                                                     |
| `persist`   | `false`     | Keep the history across restarts, in `$XDG_STATE_HOME/wl-dock/notifications.json` (without images and actions)                      |
| `color`     | `"accent"`  | Attention color                                                                                                                     |
| `critical`  | `"#e01b24"` | Critical notifications' color                                                                                                       |
| `sounds`    | `true`      | Play the sounds notifications ask for                                                                                               |
| `attention` | `true`      | Light the dock from the stack while something is unread (see [Attention](#attention)); the new card drops onto the stack either way |
| `rules`     | —           | Per app name or desktop entry: `{ Spotify = { banner = false, sound = false, history = false } }`, any of the three                 |

Other plugins post through [messages](#messages) rather than D-Bus:

```lua
shell.ask('notifications.post', {
  app = 'Builds', summary = 'Build done', body = 'wl-shell <i>main</i>',
  icon = 'emblem-ok-symbolic', urgency = 'normal', timeout = -1,
  actions = { { key = 'default', label = 'Show' } }, tag = 'build:42',
}, function(id) end)
```

- **`notifications.post`:** `app` (default: the plugin's name),
  `summary`, `body` (markup: escape `&`, `<` and `>` in plain text),
  `icon` (an icon name or a path), `image` (a path), `urgency` (`'low'`,
  `'normal'`, `'critical'`), `timeout` (ms; `-1` the default, `0` never),
  `category`, `desktop` (a desktop entry, for the icon and a click),
  `transient`, `resident`, `value` (0–100), `sound` (a sound name),
  `replaces` (an ID to update), `actions` and `tag`; `quiet = true` puts
  it in the history without a banner, sound or attention. An ask's reply
  is the ID. When one of its actions runs, the plugin emits
  `notifications.action` with `{ id =, key =, tag = }`.
- **`notifications.close`:** the ID, or `{ id = }`.
- **`notifications.toggle`:** opens or closes the history (`true` or
  `'open'` opens it, `false` or `'close'` closes it); an ask's reply is
  `open` or `closed`.
- **`notifications.dnd`:** turns do not disturb on or off (`true`,
  `'on'`, `false`, `'off'`, or nothing to switch it); `'status'` leaves
  it as it is. An ask's reply is `on` or `off`. Whenever it changes, and
  when the plugin starts, it emits `notifications.dnd.changed` with `on`
  or `off`, for a control center's toggle.

### `urgency`

Lights an app's item while one of its windows asks for attention, until
the compositor says it no longer does (usually because the window was
focused). A window asks with an urgency hint, or when the compositor
turns down its request to take the focus. It is a background plugin: no
tile, only a `[plugin.urgency]` table.

wlr-foreign-toplevel has no urgent state, so it comes from the
compositor's IPC, and the plugin knows no compositor. Give it either a
`command` that prints these lines (a script in front of the IPC, as for
`mru-event-stream`):

```text
urgent <id> [<app-id>]   the window asks for attention
clear <id>               it no longer asks, or it closed
focus [<id>]             it has the focus (no ID: nothing has)
reset                    forget every window
```

or an `adapter`: a module that returns the stream to run and what to
make of its lines, found along the search path as `urgency.<name>`, then
`<name>`. wl-shell comes with adapters for umbriel and niri; yours is a
file on the search path (`mycompositor.lua` for `adapter =
"mycompositor"`). [`plugins/urgency/`](../../plugins/urgency/README.md)
shows how to write one:

```toml
[plugin.urgency]
adapter = "umbriel"             # or "niri", or yours
```

The same lines also come as messages on the `urgency` topic, for a
compositor that runs hooks rather than offering a stream:

```sh
echo "urgent 0x5f2a foot" | wl-dock emit --topic urgency
```

- **Which item.** The window's app ID as the compositor reports it,
  which is the key of the dock's item for its windows. A window whose app
  isn't on the dock (or isn't known) lights the whole dock.
- **One light per app.** It pulses again when another of the app's
  windows asks, and goes once none of them does. A focused window never
  lights, even if the compositor still calls it urgent.
- **The stream.** If it exits, its lights go out and it restarts after
  1 s, doubling up to 30 s. Saving the adapter restarts it with the new
  file. Messages need no stream, but a stream's next snapshot replaces
  what they said.

| Option    | Default       | Meaning                                                                                   |
| --------- | ------------- | ----------------------------------------------------------------------------------------- |
| `adapter` | —             | A module (`urgency.<name>`, else `<name>`) returning `{ command =, line = function(line, s) }` |
| `command` | The adapter's | The stream to run, a shell string or an argv list; without an adapter it prints the lines |
| `color`   | `"accent"`    | A theme color or a CSS color                                                              |
| `pulses`  | `3`           | Pulses before the light stays on; `0`: until the window is focused                        |
| `reveal`  | `false`       | Also bring a hidden dock back while a window waits                                        |
| `ignore`  | —             | App IDs never to light, e.g. `["foot"]`                                                   |

## Optional plugins

wl-shell's [`plugins/`](../../plugins) folder also has plugins that do
nothing until you set them up, each a folder with its `init.lua` and a
README on setting it up. They are installed with the others; add its table
to use one. Without packages, copy the folder to
`~/.config/wl-shell/plugins/` first:

```sh
mkdir -p ~/.config/wl-shell/plugins
cp -r plugins/workspaces ~/.config/wl-shell/plugins/
```

| Plugin                                                | Does                                                                                                         |
| ----------------------------------------------------- | ------------------------------------------------------------------------------------------------------------ |
| [`workspaces`](../../plugins/workspaces/README.md)    | A workspace switcher for umbriel and niri (others by an adapter): a wheel of screens with the apps' icons; a popup of every workspace's strip; the wheel switches and scrolls |
| [`control`](../../plugins/control/README.md)          | A control center: Wi-Fi, Bluetooth, sound, brightness and toggles                                            |
| [`battery`](../../plugins/battery/README.md)          | The battery as a ring, with low-battery warnings                                                             |
| [`levels`](../../plugins/levels/README.md)            | Brightness, volume, microphone and keyboard-light keys                                                       |
| [`osd`](../../plugins/osd/README.md)                  | System changes (volume, brightness…) in the on-screen display                                                |
| [`agent`](../../plugins/agent/README.md)              | Claude Code and Codex permission prompts                                                                     |
| [`tray`](../../plugins/tray/README.md)                | A system tray (StatusNotifierItem): the watcher, a shelf of the apps' icons, their menus in a panel, and each app's item on its own tile |
| [`screenshot`](../../plugins/screenshot/README.md)    | Screenshots without grim or slurp: topics to take a display or draw an area, and a tile with the recent ones |
| [`weather`](../../plugins/weather/README.md)          | The weather from Open-Meteo: a sky that matches the weather and the time of day, the temperature, and a few days ahead; also a desktop card |

The plugins in [`plugins/`](../../plugins) are good starting points for
your own.

## Writing a plugin

### A first plugin

Create `~/.config/wl-dock/plugins/hello.lua`:

```lua
local P = {}
local started = os.time()

function P.setup(opts)
  -- Update once a minute.
  shell.every(60 * 1000, shell.redraw)
end

function P.label()
  local minutes = (os.time() - started) // 60
  return 'Up for ' .. minutes .. ' min'
end

return P
```

Then put it behind an app:

```toml
[app.foot]
widget = "hello"
```

Hover over the item to see the label. The dock watches plugin files, so
saving `hello.lua` reloads the plugin right away. Errors and `print` output
go to the dock's stderr, prefixed with `wl-dock: plugin hello:`. Run
`wl-dock` from a terminal while you develop.

### Adding an icon and a popup

```lua
local ui, theme = shell.ui, shell.theme
local P = {}
local count = 0

function P.icon(tile)
  -- The app's icon with a badge in its corner.
  return ui.stack{ align = 'top-right',
    ui.app_icon{},
    count > 0 and ui.box{ variant = 'badge',
      ui.text{ tostring(count), style = 'caption' } } or nil,
  }
end

function P.popup()
  return ui.col{ padding = 16, gap = 8, width = 220,
    ui.text{ 'Counter', style = 'title' },
    ui.text{ count .. ' clicks', style = 'muted' },
    ui.row{ gap = 8,
      ui.button{ key = 'add', label = 'Add', variant = 'filled',
        on_click = function() count = count + 1; shell.redraw() end },
      ui.button{ key = 'reset', label = 'Reset', enabled = count > 0,
        on_click = function() count = 0; shell.redraw() end },
    },
  }
end

return P
```

The idea is the same for every widget: the plugin keeps its own state, and
`icon`, `label` and `popup` describe what that state looks like now. When the
state changes, call `shell.redraw()` and the dock asks the hooks again. The
dock only repaints what changed.

### Options

`setup(opts)` receives the placement's options as a Lua table, converted
from TOML: strings, numbers, booleans, arrays as lists and tables as tables.
Check the types yourself, because the user can write anything:

```lua
local interval = 5000

function P.setup(opts)
  if type(opts.interval) == 'number' and opts.interval >= 1000 then
    interval = opts.interval
  end
  shell.every(interval, refresh)
end
```

Document the options in a comment at the top of the plugin, as the included
plugins do.

### Standalone or on an app

`shell.app` is `nil` for a standalone widget. On an app, it is a table with
the names the dock knows the app by:

| Field      | Meaning                                            |
| ---------- | -------------------------------------------------- |
| `id`       | The dock's app ID: the `[app.<id>]` key            |
| `desktop`  | The desktop entry it matched, without `.desktop`   |
| `wm_class` | That entry's `StartupWMClass`                      |
| `name`     | The configured name, else the entry's, else the ID |

The desktop entry is looked up after the plugin starts. When the lookup
finishes, the dock updates the same `shell.app` table in place, calls the
plugin's `on_app()` hook and asks the hooks again. If the plugin matches
something by app name, as `player` does, it should check again in `on_app`.

A plugin that works in both places usually picks different defaults. The
clock, for example, only draws its face when it is standalone:

```lua
local face = shell.app == nil
```

When a hook returns `nil`, the item keeps its own label, icon or popup. On
an app that means the app's own; on a standalone widget it means the
`name` from the config, a placeholder icon, and no popup.

### Launcher actions

A plugin can add rows to what Tab shows on a launcher match: a file, an app
or a window. Give it an `actions` list and a `[plugin.<name>]` table, since
the launcher only takes actions from plugin tables (not from each widget
placement):

```lua
return {
  actions = {
    { id = 'shrink', name = 'Shrink image', icon = 'image-x-generic',
      when = { kind = 'file', mime = 'image/*' },
      choices = function(s) return { { id = '50', name = '50%' }, { id = '25', name = '25%' } } end,
      run = function(s, choice)
        shell.run{ 'magick', s.path, '-resize', choice.id .. '%', s.path .. '.small.png' }
      end },
    { id = 'logs', name = 'Follow logs', icon = 'utilities-terminal',
      when = { kind = 'app', running = true },
      run = function(s) shell.run{ 'foot', 'journalctl', '--user', '-f', '-t', s.id } end },
  },
}
```

```toml
[plugin.tools]                 # plugins/tools.lua
```

The plugin's rows come after the launcher's own, in the order the plugin
lists them (plugins by name). An action without `choices` runs when you
press Enter on it, and the launcher closes. One with `choices` is a level of
its own, like Open with…: Tab or Enter enters it, it shows _Loading…_ until
`choices(s)` answers, and Enter on a choice runs `run(s, choice)`. If the
plugin doesn't answer within 0.5 s, or fails, the level shows _No choices_
and you can go back as usual. See the [reference](#launcher-actions-1) for
the subject tables and `when`.

### Launcher sources

A plugin can also add a search of its own to the launcher, entered by typing
its trigger first, as `'` enters the file search and `@` the window search.
Give it a `sources` list and, as for actions, a `[plugin.<name>]` table:

```lua
local function hosts()
  local out = {}
  for host in ('\n' .. (shell.read('~/.ssh/config') or '')):gmatch('\nHost%s+([^%s*]+)') do
    out[#out + 1] = { id = host, title = host, icon = 'network-server' }
  end
  return out
end

return {
  sources = {
    { id = 'ssh', name = 'SSH', trigger = '>', icon = 'network-server',
      items = hosts,                                 -- a fixed list; the launcher ranks it
      run = function(item) shell.run{ 'foot', 'ssh', item.id } end },
    { id = 'calc', name = 'Calculator', trigger = '=', icon = 'accessories-calculator',
      search = function(query, emit)                 -- live results for each query
        local f = load('return ' .. query, 'calc', 't', { math = math })
        local ok, v = pcall(f or error)
        if ok and v then emit{ { id = 'result', title = tostring(v), subtitle = query } } end
      end,
      run = function(item) shell.clipboard(item.title) end },
  },
}
```

Typing `>` in the empty launcher shows the source's name in the bar and its
icon in front; what you type after it searches the source. Backspace on the
empty query, or Shift+Tab, goes back to the apps.

- **`items()`** returns the whole list. The launcher asks for it once, when
  the source is first entered, keeps it, and ranks it itself for every
  query (by title, then subtitle), so typing never waits for the plugin.
  Call `shell.invalidate()` when the list has changed (for example from a
  `shell.watch` callback); it is asked for again. Until it arrives the bar
  says _Loading…_.
- **`search(query, emit)`** is called for each query, once typing pauses
  for 80 ms (at once for an empty query). Call `emit(list)` with the
  results, while `search` runs or later (from a timer, or a process's
  `on_line`); each `emit` replaces the results shown. Results for an older
  query are dropped, however late they come, and the results shown stay
  until the new query's arrive. `search` may also return the list instead
  of emitting it.
- **Enter** calls `run(item)` with the item's table, as the plugin made it.
  Without `run`, Enter opens a file item or an app item (below), and does
  nothing on other items.
- **Tab** on a file item (`kind = 'file'`, with a `path`) offers the file's
  usual actions, Open with… and the rest; on an app item (`kind = 'app'`,
  with the app's desktop ID as `app`) the app's. Other items get the
  [launcher actions](#launcher-actions) whose `when` names their source:
  `when = { kind = 'item', source = 'ssh' }`.

A trigger already taken (by `'`, `@`, the web search's `!`, or an earlier
source; plugins by name) is ignored. See the
[reference](#launcher-sources-1) for the item tables.
The included [`calc`](#calc) is a source too, and its file a fuller example.

### Messages

A plugin can take messages from outside the dock (a script, an agent's
hook) and from other plugins. List the topics it takes in `topics`, give
it a `[plugin.<name>]` table, and answer them in `on_message`:

```lua
return {
  topics = { 'build.done', 'build.confirm' },
  on_message = function(msg, reply)
    if msg.topic == 'build.done' then          -- an emit: no reply
      last = msg.payload.status
      shell.redraw()
    else                                       -- an ask: answer it, now or later
      pending = reply
      shell.redraw()                            -- e.g. a popup with Yes and No
    end
  end,
  on_cancel = function(id) pending = nil end,  -- the asker went away
}
```

```toml
[plugin.build]

[messages]
ask-topics = ["build.confirm"]                 # Topics a client may wait on
```

```sh
echo '{"status": "ok"}' | wl-dock emit --topic build.done
wl-dock ask --topic build.confirm --set project=wl-shell < request.json
```

- **`msg`** has the `topic`; the `payload`, decoded if it was JSON, else a
  string (`nil` without one); `meta`, the strings the sender set
  (`--set key=value`, to tell callers apart); and `from`, `'socket'` or the
  sending plugin's name.
- **`reply`** is `nil` for an emit. For an ask, `reply(out, opts)` answers
  once: `out` is a string, printed as it is, or a table, printed as JSON,
  followed by a newline (`nil` prints nothing); `opts.exit` is the client's
  exit code and `opts.stderr` text for its stderr. `reply.cancel()` answers
  that there is no answer. Answering twice is an error. Keep `reply` to
  answer later, from a timer or a popup's button; `reply.id` is what
  `on_cancel(id)` gets if the client goes away first (Ctrl+C).
- **Without a reply, `wl-dock ask` prints nothing and exits 0**: when the
  dock isn't running, no plugin takes the topic, the plugin cancels, fails
  or reloads, or `--timeout` (300 s) runs out. Hook protocols read that as
  "no answer", never as approval: deny by replying a denial in your caller's
  format.
- An emit goes to every plugin that takes its topic, an ask to the first
  (by plugin name). Only topics in `[messages] ask-topics` may be asked over
  the socket; `emit` takes any.
- Plugins message each other with `shell.emit(topic, payload)` and
  `shell.ask(topic, payload, fn)`: `fn(out, nil)` gets the reply as it was
  given (a table stays a table), `fn(nil, why)` that there is none. A
  message doesn't come back to the state that sent it; an app's
  placement of a plugin can message the plugin's `[plugin.<name>]`
  state.

A plugin that takes messages (or owns bus names) and is also a standalone
widget runs once: its pinned `@name` uses the `[plugin.<name>]` table's
state (and options) instead of starting another, so the widget shows what
the messages did.

### Attention

A plugin draws the eye with `shell.attention{…}`, and stops with
`shell.attention.clear(key)`:

```lua
shell.attention{
  color = 'accent',    -- A theme color or a CSS color ('#e5a50a')
  app = 'foot',        -- Light these apps' items: an app ID, or a list of them
  plugin = 'agent',    -- Light these plugins' items: a plugin's name, or a list
  pulses = 3,          -- Pulses before it stays lit; 0: for ever
  reveal = false,      -- Also bring a hidden dock back, and hold it
  key = 'build',       -- One attention per key; a new one replaces it
}
shell.attention.clear('build')   -- Without a key: all of the plugin's
```

- **The light** rises from the screen edge where the dock sits (sideways
  from a side dock), in the color. It is the same whether the dock is
  hidden or shown: a shown dock lies in front of it, so it shows around
  and above the panel. It takes no clicks; resting the pointer on the
  edge reveals a hidden dock as before. It says _who_; the banner or
  prompt that goes with it says _what_.
- **From an item**: centered on it, `width` wide and reaching `height`
  out from the edge. It follows the item as the row moves. The items are
  those of `app` (matched as the dock matches its items) and of `plugin`
  (every running instance of it: an app's widget lights the app, a
  standalone widget its `@name`), together. With neither, the plugin's
  own: its standalone widget's, or on an app, the app's. A plugin can
  light any app, or another plugin; one that starts later picks up the
  light.
- **From the whole dock**, when none of its items is in that dock: along
  the dock, falling off past each end.
- It swells to `height` at full strength and sinks back, about 1.2 s a
  pulse, `pulses` times, then stays lit (dimmer, and a little lower, but
  still past a shown panel) until the plugin clears it. Showing the dock
  doesn't clear it: plugins decide when (`notifications` when its
  history opens, `calendar` when its popup does).
- **Several at once**: each item gets its own light, and lights that
  overlap blend. Two on one item: the latest one's color shows there;
  several from the whole dock: the latest one's. A whole-dock light next
  to item lights shows at half strength. At most 8 show on a dock (the
  latest).
- Clearing fades the light out. Every attention ends with the state that
  set it: when the plugin fails, reloads or stops. At most 16 are set at
  once per plugin. Unknown keys (such as an old `style`) are ignored.

```toml
[attention]
width = 120             # The light along the edge from one item, px; 16–512
height = 120            # How far it reaches out from the screen edge, px; 16–256
strength = 0.6          # Its peak opacity; 0–1 (0: no light)
reduce-motion = false   # No pulses: the light is just on
```

### Banners

Banners are short-lived cards that rise out of the dock and stack above
its panel (beside a side dock), without taking the keyboard. A
notification is one; so is a finished build.

```lua
shell.banner.show{
  key = 'n-17',            -- One banner per key; shown again, it is updated in place
  kind = 'card',           -- 'card' or 'osd' (an on-screen display, below)
  timeout = 5000,          -- ms; 0: until closed. Hovering pauses it
  priority = 'normal',     -- 'low', 'normal' or 'critical' (goes first, never times out)
  countdown = true,        -- A bar shows the time left; nil: [banners] countdown
}
shell.banner.close('n-17')  -- Without a key: all of the plugin's

function P.banner(key)     -- Its tree, asked for again after shell.redraw()
  return ui.row{ gap = 8, ui.icon{ name = 'dialog-information' }, ui.text(key) }
end

function P.on_banner_closed(key, why)   -- 'timeout', 'dismissed' or 'replaced'
end
```

- **Where.** Above the dock's panel, the newest nearest it; at most
  `max` show, the others wait (a `+3` badge says how many) and show as
  the stack shrinks. Critical ones go first, low ones last. Beside a
  side dock, `[banners] align` places the stack along the panel: at its
  top, centered on it (the default), or at its bottom. A hidden dock
  stays hidden: they rise from the screen edge. While an area is open,
  they move out of its way.
- **Motion.** A banner slides out of the dock and fades in; the others
  move up. Closing slides it back into the dock. Beside a side dock, a
  banner slides in from the dock's edge in its place, as an OSD does,
  and the stack springs to stay aligned.
- **Countdown.** A banner that times out shows a thin bar along its
  bottom that shrinks from both ends toward the middle as its time runs,
  and stops while it is paused. `countdown = false` (or `[banners]
countdown = false`) leaves it out.
- **Closing.** Hovering a banner shows a `×` at its corner; a click on it
  or a swipe away from the dock (or along a bottom dock) dismisses it.
  `on_banner_closed` hears a timeout, a dismissal, or that it was
  `replaced` (more than 64 waited). Closing it yourself says nothing.
- Its tree's buttons, sliders and handlers work as in popups; a banner's
  are its own (two banners can both have a `close` key). A click on the
  card outside any node does nothing: wrap the tree in a plain
  `ui.button` for that (a notification's default action).
- Banners end with the state that showed them. At most 32 per plugin.
- `banner(key, ctx)` receives `ctx.position` (`'bottom'`, `'left'` or
  `'right'`) and `ctx.vertical` (true on either side). The dock can ask
  for one tree per distinct edge across outputs. The key stays first;
  hooks that don't need the context can ignore it.
- **OSD.** `kind = 'osd'` makes an on-screen display, for a brightness
  or volume key: it shows at once in a slot of its own, the first in the
  stack's column (centered above a bottom dock or alongside a side dock).
  On a side dock, `align` places the slot at the panel's top, center or
  bottom. Cards stack below a `start` slot and above the other two.
  An OSD containing a vertical progress bar uses its tree's width and
  `[osd] length` for its height, including padding. Other OSDs use
  `[osd] width`. It never counts toward `max` and never waits. One shows
  at a time: an OSD with another key (from any plugin) takes the slot,
  changing only the tree, and the old one hears `'replaced'`. Shown again
  with its key, its tree changes and its time starts over; nothing moves.
  Its timeout is 1500 ms by default; `priority` and `countdown` are
  errors. It slides in from the dock and fades out in place, with no
  `×`, swipe, countdown or `+N`. It takes the pointer only if its tree
  has handlers (a slider, a button), and then pauses while hovered; a
  plain level indicator lets clicks through. It never reveals the dock.

```lua
shell.banner.show{ key = 'brightness', kind = 'osd' }

function P.banner(key, ctx)
  if ctx.vertical then
    return ui.col{ align = 'center', gap = 10,
      ui.text(string.format('%.0f%%', level * 100)),
      ui.progress{ orientation = 'vertical', value = level, grow = true },
      ui.icon{ name = 'display-brightness-symbolic' } }
  end
  return ui.row{ gap = 10, ui.icon{ name = 'display-brightness-symbolic' },
    ui.progress{ value = level } }
end
```

```toml
[banners]
max = 3                 # Shown at once; 1–10
width = 360             # px; 160–1200
output = "focused"      # "focused" (the focused output's dock), "all", or an output pattern
countdown = true        # A bar shows a banner's time left (unless it says otherwise)
align = "center"        # Side docks: the stack at the panel's "start", "center" or "end"

[osd]
width = 260             # Horizontal card width, px; 120–800
length = 260            # Vertical card height, px; 160–800
align = "center"        # Side docks: "start", "center" or "end"
```

### Areas

An area is the dock's panel grown into a surface that shows a plugin's
tree: a notification history, a permission prompt. It opens out of the
dock's panel (the icons shrink into it, as for the launcher) and runs back
into it when it closes: up from a bottom dock, out sideways from a side
dock.

```lua
local a = shell.area.open{
  key = 'perm-42',
  kind = 'prompt',                    -- 'prompt' or 'panel'
  priority = 'high',                  -- Prompts: 'high' go before 'normal' ones
  attention = { color = '#e5a50a' },  -- Shown while it waits in the queue (shell.attention{}'s keys)
}
a:close()                             -- Or shell.area.close('perm-42')

function P.area(key)   -- Its tree, as popup(); asked for again after shell.redraw()
end
function P.on_area_closed(key, why)   -- 'dismissed' or 'replaced'
end
```

| Kind     | Opened by                                  | Keyboard                      | Closes                                                 |
| -------- | ------------------------------------------ | ----------------------------- | ------------------------------------------------------ |
| `prompt` | Something outside (an agent waiting)       | On a click, or `area --focus` | Only by the plugin, or Escape once it has the keyboard |
| `panel`  | The user (a click, a key binding, a topic) | Its own while open            | A click outside, Escape, or the plugin                 |

- **One at a time.** Prompts queue (high first, then oldest), and the one
  that shows says `1 of 3`; the waiting ones' attentions stay on. A panel
  opened while a prompt shows waits behind it; a prompt that comes while
  a panel shows replaces it (`on_area_closed(key, 'replaced')`; open it
  again later). The launcher goes first: an area waits while it is open.
- **It holds the dock.** A hidden dock comes back while the area shows.
- **Prompts are safe.** They never take the keyboard by themselves, so a
  stray Enter typed in a terminal does nothing; bind `wl-dock area
--focus` to a key to answer from the keyboard. For `arm` ms after it
  opens, a prompt's buttons are dimmed and take no clicks, so a click
  meant for the dock doesn't land on Allow.
- **Answering an ask.** The dock doesn't know which ask a prompt is for:
  in `on_area_closed`, call `reply.cancel()` (or reply) yourself.
- An area ends with the state that opened it. At most 16 per plugin.

```toml
[area]
max-width = 0.5         # Of the output's width; 0.1–1
max-height = 0.6        # Of its height
arm = 400               # ms a prompt's buttons wait; 0–5000
```

```sh
wl-dock area --focus     # Give the area the keyboard (Escape then closes it)
wl-dock area --dismiss   # Close it, as Escape does
```

### Screenshots

A plugin asks the dock for a screenshot, and hears where it went:

```lua
shell.screenshot({
  mode = 'area',               -- 'area': the user draws it; 'screen': a display whole, at once
  output = 'DP-1',             -- 'screen': which display; default the focused window's, else the first
  path = '~/Pictures/a.png',   -- Required: where the PNG goes (folders are made, the file replaced)
  copy = false,                -- Also put it on the clipboard (image/png)
}, function(shot, why)
  -- shot: { path =, width =, height =, output = } (pixels; the display's name)
  -- why:  'cancelled' (the user did), or what went wrong
end)
```

- **Taking it.** The dock's popups and the launcher close first, and
  once they are gone the displays are captured, without the pointer.
  `'screen'` saves that display's frame at once. `'area'` freezes every
  display under an overlay: a drag draws the area (Shift: a square), its
  handles and the arrow keys adjust it, and Enter, a double click in it
  or **✓ Save** takes it; Ctrl+C takes and copies it; a click before
  drawing takes that display whole; Escape, the right button or **×**
  cancels. The overlay has the keyboard while it is up.
- **One at a time**, for the whole dock: asking while one is taken
  answers at once that one is.
- **The callback** comes once the file is written (on a thread, so the
  dock doesn't wait for it), or with why there is none: the compositor
  can't capture (it needs `ext_output_image_capture_source_manager_v1`),
  the display isn't there, the file couldn't be written. A state that
  went meanwhile hears nothing.
- Errors in the request (an unknown `mode`, a relative `path`) are Lua
  errors. `shell.screenshot` is `nil` in hosts that don't take them
  (wl-wallpaper's desktop widgets).

The [`screenshot`](../../plugins/screenshot/README.md) plugin is one such
plugin: its topics take one into a folder, and its tile keeps the recent
ones.

## How a plugin runs

- **One state per placement.** Each `[app.*]` widget and each pinned
  `[widget.*]` gets its own Lua state. Two placements of the same plugin
  share nothing, not even globals. A `[plugin.*]` table whose plugin has
  launcher `actions` or `sources`, takes messages (`topics`) or owns bus
  names (`services`) gets one more state for them; a pinned `[widget.*]`
  of a plugin that takes messages or owns bus names uses that state
  instead of its own. So does a _background_ plugin, one with a `setup`
  and no widget hooks, like [`urgency`](#urgency): its `[plugin.*]` table
  is all it needs to run.
- **Threads.** States run on a small thread pool. A state never runs on two
  threads at once, so a plugin needs no locking. Nothing in the API blocks:
  processes, timers and D-Bus calls all report back through callbacks on the
  plugin's thread.
- **Loading.** The file runs once and must return a table. If `setup(opts)`
  exists, it is called next. Hooks can be at the top level of the table or
  under a `widget` subtable.
- **Budget.** Each call into the plugin (a hook, a timer, a callback) may run
  `[widgets] budget` Lua instructions, 1,000,000 by default. A state may use
  64 MiB of memory. Going over either limit stops the state, and `pcall`
  can't catch it.
- **Errors.**
  - A hook that raises an error is logged (a repeated error only once), its
    answer is dropped, and the plugin keeps running.
  - A syntax error, or a file that doesn't return a table, leaves the
    plugin stopped until you save the file again.
  - A failing `setup`, an exceeded budget or running out of memory restarts
    the plugin after a backoff: 1 s, doubling to at most 60 s, and back to
    1 s once it has run for a minute.
  - While a plugin is down, its app shows its own name and icon, and a
    standalone widget shows a placeholder.
- **Deadlines.** `label()` must answer within 0.5 s and `icon()` or `popup()`
  within 1 s, or the answer is thrown away. A launcher action's `choices(s)`
  has 0.5 s, a source's `items()` 2 s, and `search` 2 s to run (what it
  emits later counts as long as its query is the latest). A message must
  reach `on_message` within 10 s; an ask's reply may come any time later.
  Do slow work, such as running commands or reading the network, ahead of
  time in timers or callbacks, and have the hooks only return what is
  already known.
- **Reloading.** Saving the plugin file starts a fresh state: timers stop,
  processes are killed, D-Bus and file watches are cancelled, and open asks
  are answered "no answer". Bus names and exported objects wait up to 5 s
  for the new state (see [D-Bus services](#d-bus-services)). Modules loaded
  with `require` are not watched, so save the plugin file to pick up
  changes to them. Changes to the config apply too.
- **When hooks run.** The dock calls `label()` and `icon()` when the plugin
  loads and after each `shell.redraw()`. It also calls `icon()` when the tile
  changes size. `popup()` runs when the popup opens and after each
  `shell.redraw()` while it is open.

## Reference

### Hooks

All hooks are optional. A plugin needs at least one of `icon`, `label`,
`popup` or `on_click` to be a widget.

| Hook                         | Called                                                          | Returns / gets                                                             |
| ---------------------------- | --------------------------------------------------------------- | -------------------------------------------------------------------------- |
| `setup(opts)`                | Once, after the file loads                                      | `opts`: the placement's options                                            |
| `label()`                    | On load and after `shell.redraw()`                               | A string (trimmed, at most 200 characters), or `nil` for the item's own    |
| `icon(tile)`                 | On load, after `shell.redraw()`, on tile changes                 | A [UI tree](#ui-trees), or `nil` for the item's own                        |
| `popup()`                    | When the popup opens and after `shell.redraw()` while it is open | A UI tree, or `nil` for no popup                                           |
| `on_open(output)`            | When the popup opens                                            | `output`: the connector of the dock it opens on (`'DP-1'`), as in `tile.output` |
| `on_close()`                 | When the popup closes                                           |                                                                            |
| `on_click(btn)`              | A standalone widget's item is clicked (left: see `popup_on`)    | `btn`: `'left'` or `'middle'`                                              |
| `on_scroll(dir, output)`     | The wheel over a standalone widget's item, once per notch       | `dir`: `'up'`, `'down'`, `'left'` or `'right'`; `output`: the dock's connector (`'DP-1'`) |
| `on_app()`                   | `shell.app` gained names (see above)                             |                                                                            |
| `on_message(msg, reply)`     | A message on one of its `topics` (see [Messages](#messages))    | `msg`: `topic`, `payload`, `meta`, `from`; `reply`: for an ask, else `nil` |
| `on_cancel(id)`              | The client of an ask it hasn't answered went away               | `id`: the ask's `reply.id`                                                 |
| `banner(key, ctx)`           | When a banner shows, and after `shell.redraw()`                  | Its tree (see [Banners](#banners)); `nil`: it doesn't show yet             |
| `area(key)`                  | When an area opens, and after `shell.redraw()`                   | Its tree (see [Areas](#areas))                                             |
| `on_banner_closed(key, why)` | A banner went by itself                                         | `why`: `'timeout'`, `'dismissed'` or `'replaced'` (an OSD: `'timeout'` or `'replaced'`) |
| `on_area_closed(key, why)`   | An area went by itself                                          | `why`: `'dismissed'` or `'replaced'`                                       |

The plugin table also takes these keys:

| Key          | Meaning                                                                                                                                                                                                                                     |
| ------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `span`       | The tile's length along the dock: `'normal'` (square, the default), `'wide'` (1.5 icons) or `'extra-wide'` (2 icons), or per dock direction `{ horizontal = 'extra-wide', vertical = 'normal' }`. Change it at run time with `shell.span()`. |
| `popup_on`   | What opens the popup: `'hover'` (default) or `'click'`. See [`popup()`](#popup). On an app's item the popup always opens on hover.                                                                                                          |
| `per_output` | `true`: `icon(tile)` is asked once for each dock, with that dock's tile and `tile.output`, and each dock shows its own tree. See [`icon(tile)`](#icontile).                                                                                 |
| `api`        | The API version the plugin was written for. If given, it must be `1`.                                                                                                                                                                       |
| `topics`     | The message topics it takes (letters, digits, `.`, `-` and `_`), with a `[plugin.<name>]` table. See [Messages](#messages).                                                                                                                 |
| `services`   | The D-Bus names it owns with `bus:own`, with a `[plugin.<name>]` table. See [D-Bus services](#d-bus-services).                                                                                                                              |

`actions` adds [launcher actions](#launcher-actions), and `sources`
[launcher sources](#launcher-sources).

#### `icon(tile)`

`tile` describes the space the icon gets:

| Field    | Meaning                                                                                                                  |
| -------- | ------------------------------------------------------------------------------------------------------------------------ |
| `w`,`h`  | The magnified size, in logical pixels (`w` is longer with a span)                                                        |
| `span`   | The tile's span: `'normal'`, `'wide'` or `'extra-wide'`                                                                  |
| `axis`   | `'horizontal'` (bottom dock) or `'vertical'` (side dock)                                                                 |
| `scale`  | The output's scale factor                                                                                                |
| `output` | With `per_output = true`: the dock's output, by its connector name (`'DP-1'`, as niri and sway call it); otherwise `nil` |

The dock lays the tree out again for each dock's size when it paints, so one
tree works on every output. Use `tile` for proportions, such as a corner
radius of `math.min(tile.w, tile.h) * 0.2`, not for absolute sizes. Icon
trees are only drawn: clicks on an item go to the item, so handlers in an
icon tree are never called.

A plugin that shows something different on each monitor, such as that
monitor's workspaces, sets `per_output = true`. Then `icon(tile)` is called
once for every dock, after each `shell.redraw()` and whenever the docks
change, with that dock's own tile and its `output`. Each dock shows the tree
it got. Keep each call cheap: it runs once per monitor.

```lua
return {
  per_output = true,
  icon = function(tile)
    local ws = active[tile.output]   -- kept up to date from the compositor's IPC
    return ui.text{ ws and ws.name or '?', style = 'title', align = 'center' }
  end,
}
```

#### `popup()`

By default the popup opens after the item has been hovered for its
`popup-delay`, and the item's label doesn't show: hovering shows the popup
or the label, never both. If `popup()` returns `nil`, the label shows
instead, until the pointer moves to another item and back.

With `popup_on = 'click'`, a standalone widget shows its label on hover, and
a left click opens or closes the popup instead of calling `on_click`. The
popup stays open while the pointer moves over items without a hover popup,
and closes when the pointer leaves the dock and the popup, on another click,
or when it hands over to another widget's hover popup. On an app's item,
clicks belong to the app, so its popup opens on hover anyway.

No label shows while a popup is open. The popup is shown in a speech bubble
pointing at the item, like the menu. When the pointer moves from one open
popup to another widget, the next popup opens at once. The dock handles
hover and pressed looks, slider drags, scrolling and typing itself. It
calls the plugin's handlers as described in [Interaction](#interaction). A
popup with an input can take the keyboard, see [Text input](#text-input).

#### `on_scroll(dir, output)`

The wheel over a standalone widget's item calls `on_scroll` once per
notch, with `'up'` or `'down'`, and `'left'` or `'right'` for a tilting
wheel. A touchpad calls it once per 50 pixels of scrolling, in its main
direction only. `output` is the connector of the dock it happened on, as
in `tile.output`, so a [`per_output`](#icontile) widget can act on that
monitor. Without the hook the wheel does nothing there. On an app's item
the wheel stays the app's (its `scroll-up` and `scroll-down` commands).

### Launcher actions

`actions` is a list of tables, each with these keys:

| Key       | Meaning                                                                                       |
| --------- | --------------------------------------------------------------------------------------------- |
| `id`      | Required, unique in the plugin                                                                |
| `name`    | The row's name; default: the `id`                                                             |
| `icon`    | A theme icon name; default: a generic one                                                     |
| `when`    | Which subjects it applies to (below); default: all                                            |
| `choices` | Optional `function(s)`: a list of choices, each `{ id =, name =, icon = }` plus any fields    |
| `run`     | Required `function(s, choice)`: does the action; `choice` is `nil` for an action without them |

A choice needs an `id` or a `name`; either stands in for the other, and a
choice without an `icon` gets the action's. `run` gets the choice table back
as `choices` made it, with its other fields (but not functions), so a choice
can carry data: `{ id = 'half', name = '50%', factor = 0.5 }`. At most 500
choices are shown, and a repeated `id` only once.

The subject `s` is a plain table:

| `kind`     | Fields                                                                                                                          |
| ---------- | ------------------------------------------------------------------------------------------------------------------------------- |
| `'file'`   | `path`, `name`, `dir` (a folder), `mime` (the type and its parents, nearest first: `{'image/png', 'application/octet-stream'}`) |
| `'app'`    | `id` (desktop ID), `name`, `running` (has windows), `pinned`, `windows` (a list of `{ id =, title = }`, most recent first)      |
| `'window'` | `id`, `title`, `app_id`, `app_name`                                                                                             |
| `'item'`   | `source` (its source's `id`), `id`, `title`, `data` (the item's table, as the plugin made it)                                   |

`when` is checked by the dock, so building the Tab level never waits for a
plugin. Every key given must hold:

| Key       | Holds for                                                             |
| --------- | --------------------------------------------------------------------- |
| `kind`    | Subjects of this kind, or of one in a list: `{ 'app', 'window' }`     |
| `mime`    | Files whose type or one of its parents matches the glob (`'image/*'`) |
| `path`    | Files whose path matches the glob (`'~/notes/*.md'`; `~/` expands)    |
| `dir`     | Folders (`true`) or files (`false`)                                   |
| `app`     | Apps whose desktop ID, or windows whose app ID, match the glob        |
| `running` | Apps with windows (`true`) or without (`false`); windows always run   |
| `source`  | Items of the source with this `id` (a plugin source's)                |

In globs `*` matches any run of characters, `/` included, and `?` one
character; `mime` and `app` ignore case. A key that doesn't apply to the
subject, such as `mime` on an app, doesn't hold. An unknown key is an error
when the plugin loads.

### Launcher sources

`sources` is a list of tables, each with these keys:

| Key       | Meaning                                                                                       |
| --------- | --------------------------------------------------------------------------------------------- |
| `id`      | Required, unique in the plugin; what `when.source` names                                      |
| `name`    | Shown in the bar while nothing is typed; default: the `id`                                    |
| `icon`    | A theme icon name: the front's while nothing matches, and the items' without one of their own |
| `trigger` | Required: the one character that enters the source when typed first (not a space)             |
| `items`   | `function()`: the list of items. Give this or `search`                                        |
| `search`  | `function(query, emit)`: calls `emit(list)` with the query's results. Give this or `items`    |
| `run`     | Optional `function(item)`: what Enter does                                                    |

An item is a table with these keys, plus any fields of the plugin's own
(`run` and the actions' `s.data` get them back, without functions):

| Key        | Meaning                                                                            |
| ---------- | ---------------------------------------------------------------------------------- |
| `id`       | Unique in the list; an `id` or a `title` is required, each stands in for the other |
| `title`    | Its name in the launcher                                                           |
| `subtitle` | Shown dimmed after the title, and searched too                                     |
| `icon`     | A theme icon name or a path; default: the source's                                 |
| `kind`     | `'item'` (default), `'file'` or `'app'`                                            |
| `path`     | A file item's path (`~/` expands); its icon is the file's thumbnail or type        |
| `app`      | An app item's desktop ID (`'org.gnome.Nautilus'`); its icon is the app's           |

`items()` keeps at most 10,000 items, and each `emit` 500; a repeated `id`
counts once. A bad item (no `id` or `title`, a file without `path`) is an
error in `items()`, or in the `emit` call.

### The `shell` API

The same table is also the global `shell`, the name to use in a plugin
meant for other wl-shell hosts too, and `shell.host` says which host
runs it: `'dock'` here.

| Function                           | Does                                                                                                                                                                |
| ---------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `shell.redraw()`                    | Ask the hooks again (once the current call returns)                                                                                                                 |
| `shell.invalidate()`                | Say a [launcher source](#launcher-sources)'s `items()` changed: they are asked for again (a search source searches again)                                           |
| `shell.timer(ms, fn)`               | Call `fn()` once after `ms`. Returns a handle with `:cancel()`                                                                                                      |
| `shell.every(ms, fn)`               | Call `fn()` every `ms` (at least 10). Returns a handle with `:cancel()`                                                                                             |
| `shell.spawn(argv, opts)`           | Run a process. `opts.on_line(line)` gets each line of its stdout, `opts.on_exit(code)` its exit code (`nil` if killed by a signal). Returns a handle with `:kill()` |
| `shell.run(argv)`                   | Start a detached process. Returns `true`, or `nil, err`                                                                                                             |
| `shell.read(path)`                  | A file's text (`~/` expands, at most 16 MiB). Returns `text`, or `nil, err`                                                                                         |
| `shell.list(path, opts)`            | A folder's entries (`~/` expands, at most 10,000), with its subfolders' down to `opts.depth`: a list of `{ name, dir, depth, kind, size, mtime, hidden, link }` with `truncated`. Returns the list, or `nil, err`. See [Listing folders](#listing-folders) |
| `shell.md5(s)`                      | The MD5 of `s`'s bytes, as 32 lowercase hex digits (as thumbnail names are made)                                                                                    |
| `shell.watch(path, fn, opts)`       | Call `fn(paths)` when a file, or anything in a folder, changes. Returns a handle with `:cancel()`, or `nil, err`. See [Watching files](#watching-files)             |
| `shell.searchpath(name)`            | The file module `name` is in along the search path, as `require` finds it, without loading it. Returns the path, or `nil, why` (where it looked). See [Modules](#modules) |
| `shell.json.decode(s)`              | JSON to Lua (`null` becomes `nil`). Raises an error on bad JSON                                                                                                     |
| `shell.json.encode(v)`              | Lua to JSON                                                                                                                                                         |
| `shell.clipboard(text)`             | Copy `text` to the clipboard                                                                                                                                        |
| `shell.span(s)`                     | Set the tile's span: `'normal'`, `'wide'`, `'extra-wide'` or `{ horizontal =, vertical = }`                                                                         |
| `shell.now()`                       | Unix time in seconds, with a fraction. This is the clock `live.at` uses                                                                                             |
| `shell.app`                         | The app behind the widget, or `nil` (see [above](#standalone-or-on-an-app))                                                                                         |
| `shell.ui.*`                        | [UI constructors](#ui-trees)                                                                                                                                        |
| `shell.theme.*`                     | [Theme color names](#colors)                                                                                                                                        |
| `shell.dbus.session()`, `.system()` | [D-Bus clients](#d-bus)                                                                                                                                             |
| `shell.tz.*`                        | `os.time` and `os.date` in any time zone. See [Time zones](#time-zones)                                                                                             |
| `shell.emit(topic, payload)`        | Send a message to the other plugins that take `topic`. See [Messages](#messages)                                                                                    |
| `shell.ask(topic, payload, fn)`     | Ask the first other plugin that takes `topic`: `fn(out, nil)` gets its reply, `fn(nil, why)` that there is none                                                     |
| `shell.attention{…}`                | Draw the eye: a light rising from the screen edge, from the plugin's items, apps' or other plugins'. See [Attention](#attention)                                    |
| `shell.attention.clear(key)`        | Clear the attention `key`; without one, all of the plugin's                                                                                                         |
| `shell.banner.show{…}`              | Show (or update) a banner; its tree comes from `banner(key)`. See [Banners](#banners)                                                                               |
| `shell.banner.close(key)`           | Close the banner `key`; without one, all of the plugin's                                                                                                            |
| `shell.area.open{…}`                | Open (or update) an area; returns a handle with `key` and `close()`. See [Areas](#areas)                                                                            |
| `shell.area.close(key)`             | Close the area `key`; without one, all of the plugin's                                                                                                              |
| `shell.screenshot(opts, fn)`        | Take a screenshot (a display, or an area the user draws) into a PNG file; `fn(shot)` or `fn(nil, why)`. See [Screenshots](#screenshots)                             |

`argv` is either a list of arguments (`{'notmuch', 'count', 'tag:unread'}`),
which is safe for arbitrary values, or a single string run with `sh -c`.
`shell.spawn` connects stdin to `/dev/null` and sends stderr to the dock's
stderr. Processes started with `spawn` are killed when the plugin stops;
`shell.run` processes are not.

#### The sandbox

Plugins have Lua's `string`, `table`, `math`, `utf8` and `coroutine`
libraries, plus `os.time`, `os.date`, `os.clock`, `os.difftime` and
`os.getenv`. They don't have `io`, `debug`, `package`, `os.execute`,
`dofile`, `loadfile` or `string.dump`, and `load` only accepts source text.
Read files with `shell.read` and run commands with `shell.spawn` or `shell.run`.

`print(...)` writes to the dock's log.

#### Watching files

```lua
local w, err = shell.watch('~/.calendars', function(paths)
  -- paths: a list of the files and folders that changed, each once
end, { recursive = true })
w:cancel()
```

`shell.watch` calls `fn` when the file at `path` changes, or when anything in
the folder at `path` does. `~/` expands. With `opts.recursive`, a folder's
subfolders are watched too, including ones made later, except those starting
with `.` and symlinked ones.

A file is watched through its folder, so it is still seen when it is
replaced by a rename (how most editors and Evolution save), removed, or
created later. Its folder must exist; if it doesn't, `shell.watch` returns
`nil` and the error, so fall back to a timer. Changes are gathered for 200
ms from the first one and delivered as one call. If the system drops events,
`fn` gets the watched path itself.

A plugin can have at most 256 watches at a time. They end when the plugin
reloads or stops, or when you call `:cancel()`.

#### Listing folders

```lua
local entries, err = shell.list('~/Documents', { depth = 2, hidden = false })
-- { { name = 'a.pdf', dir = 'taxes/2025', depth = 2, kind = 'file', size = 1234,
--     mtime = 1765800000, hidden = false, link = false }, ..., truncated = false }
```

`kind` is `file`, `dir` or `other` (a broken link, a socket, ...); links
are followed for their kind, size and time, and `link` says one was.
`hidden` is a name starting with `.`. Entries are sorted by `dir` (the
folder below `path` they are in, `""` in it), then by name, as bytes.

`opts.depth` (0 by default, at most 8) is how many levels of subfolders
to list as well; `depth` is how far down an entry is. Dot folders are
not gone into unless `opts.hidden` (their entries are listed either
way; leave out those with `hidden` yourself), nor are symlinked folders,
to stay out of cycles. A subfolder that can't be read is skipped. At most
10,000 entries are listed in all, then `truncated` is true. Without
`opts`, it lists the folder alone, every entry with `dir = ""` and
`depth = 0`.

#### Modules

`require('name')` works as in Lua with `package.path` set to
`?.lua;?/init.lua`: dots in the name are folders, and it loads `name.lua`,
else `name/init.lua`, from the first folder of the
[search path](#plugin-tables-and-global-settings) that has either
(`require('mine.lib.util')` loads `mine/lib/util.lua`). It doesn't look
in the plugin's own folder first, so a plugin in a folder names its helpers
in full. Nothing is built in.

The libraries that come with wl-shell are under `shell.`:
[`shell.mpris`](#the-mpris-module), `shell.anim` (spinners, rings,
pulses and bars for animated canvases), `shell.thumbs` (files'
thumbnails from the freedesktop.org cache, named with `shell.md5`, and
tumbler) and `shell.backlight` (the
screen's backlight, read from sysfs and set through logind; see the top
of its file). They are files in
`wl-shell/plugins/shell/`, installed with the plugins, and the same in
every wl-shell program that runs plugins. A file of yours earlier on the
search path replaces one (`~/.config/wl-shell/plugins/shell/anim.lua`
replaces `shell.anim` and nothing else).

`shell.searchpath(name)` says which file `require(name)` would load,
without loading it: for a plugin that loads a file itself, to reload it
when it is saved (`shell.watch`), as `urgency` and `workspaces` do with
their adapters.

Libraries that several plugins share are modules like any other: put
`colors.lua` (or `colors/init.lua`) in a folder of the search path and
`require('colors')`. Each plugin loads its own copy, so plugins share code
but not state; to share state, send [messages](#messages). Editing a
module doesn't reload the plugins that use it: save a plugin's own file to
reload it.

#### Time zones

`os.time` and `os.date` only know local time and UTC. `shell.tz` reads the
system's time zone database:

```lua
shell.tz.find('W. Europe Standard Time')  --> 'Europe/Berlin' (nil if unknown)
shell.tz.system()                         --> 'Europe/Stockholm'
local t = shell.tz.time('America/New_York', { year = 2026, month = 7, day = 1, hour = 9 })
local d = shell.tz.date('Asia/Tokyo', t)  --> { year, month, day, hour, min, sec,
                                         --     wday, yday, isdst, offset, abbrev }
local z = shell.tz.vtimezone(text)        --> '<+01>-1<+02>,M3.5.0/2,M10.5.0/3'
```

A zone is an IANA name (`Europe/Stockholm`, `UTC`), a Windows name as
Outlook and Exchange write them (`W. Europe Standard Time`), or either after
a prefix as libical writes them (`/freeassociation.sourceforge.net/Europe/Oslo`),
or a POSIX TZ string (`CET-1CEST,M3.5.0,M10.5.0/3`). `find` returns the IANA
name, or a POSIX string itself. In `time` and `date`, `nil` or `'local'` is
the system's zone.

`time` turns a wall-clock time into Unix seconds. `hour`, `min` and `sec`
default to 0, and nothing is normalized, so the 32nd of a month is an error.
A time skipped by a change to summer time is moved forward by the change,
and a time that happens twice is the first one, as RFC 5545 and `os.time` do
it. `date` is `os.date('*t')` in a zone (`wday` 1 is Sunday), plus `offset`
(seconds east of UTC) and `abbrev` (`CEST`). Both return `nil, err` for an
unknown zone or an invalid time. To format a time in a zone, shift it by the
offset and format it as UTC: `os.date('!%H:%M', t + d.offset)`.

`vtimezone` turns an iCalendar `VTIMEZONE` into a POSIX TZ string, for zones
that only an invite defines, such as Outlook's "(UTC+01:00) Amsterdam,
Berlin, ...". It takes the rules in effect now (the latest `STANDARD` and
`DAYLIGHT` parts, with yearly rules by weekday), so times from before the
rules last changed may be off. It returns `nil, err` for rules POSIX can't
express.

### UI trees

Build trees with the `shell.ui` constructors. Each one takes a single table:
named keys are props, and positional values are children. `nil` and `false`
children are skipped, so `cond and ui.x{} or nil` works:

```lua
local ui = shell.ui
ui.col{ gap = 8, padding = 12,
  ui.text{ 'Title', style = 'title' },
  show_more and ui.text{ 'More' } or nil,
}
```

The dock checks the tree when the hook returns. An error names the node and
prop at fault, as in `col[1].text.color: "nope" is not a color or a theme
color`. A tree may have at most 5000 nodes and be at most 64 levels deep.

#### Constructors

| Constructor            | Props                                                                                                                                                                                                                                             |
| ---------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ui.col{}`             | Children top to bottom. `gap`, `padding`, `align`, `justify`                                                                                                                                                                                      |
| `ui.row{}`             | Children left to right. Same props as `col`                                                                                                                                                                                                       |
| `ui.grid{}`            | `columns`: a count (1–64) or a list of widths: pixels, `'1fr'`, `'auto'`. `gap`, `row_gap`                                                                                                                                                        |
| `ui.stack{}`           | Layers its children; the first is at the bottom. `align`: `center` (default), `stretch`, `top`, `bottom`, `left`, `right`, `top-left`, `top-right`, `bottom-left`, `bottom-right`                                                                 |
| `ui.box{}`             | A container. `variant`: `card`, `inset`, `badge`, `glass` (the blurred wallpaper under it, on wl-wallpaper's desktop; a card here)                                                                                                                |
| `ui.scroll{}`          | Scrolls its content vertically when it is taller than the box. Limit it with `height` or `max_height`. `snap = true`: it shows whole children only, and the wheel moves it one child at a time. `horizontal = true`: a row that scrolls sideways past its `width` (give it one; its children keep their widths, so `width = '100%'` makes pages). A drag or a touchpad's sideways swipe moves it with the pointer and it glides on when let go; with `snap`, it settles with a child at its left edge (a flick goes one on), and a tilting wheel (or the wheel, where nothing scrolls up and down) moves it a child at a time. Give it a `key` to keep its place across redraws. `offset = px` places it: where it starts, and where it goes again each time the tree asks for another offset (the user moves it on from there; it is clamped to how far it scrolls). Sideways with `snap`, its children are pages: `dots = true` (or a color; default: the text color) draws a dot for each over its bottom edge, the one it is on following it as it moves (leave 14 px for them), and `on_page(n)` hears the page (from 1) it settles on when that changes; a new popup starts on the first, untold                                                    |
| `ui.spacer{}`          | Fixed space with `size`, or without `size` it takes up the free space in a row or column                                                                                                                                                          |
| `ui.divider{}`         | A thin line                                                                                                                                                                                                                                       |
| `ui.text{'…'}`         | `style`: `body` (default), `title`, `muted`, `caption`. `weight`: `normal`, `light`, `medium`, `bold` or 100–900. `color`, `size`, `align` (`start`/`left`, `center`, `end`/`right`), `max_lines`. Numbers become text. At most 10,000 characters |
| `ui.icon{'name'}`      | An icon from the icon theme (also `name =`). `size`, `color`. `shadow`. `-symbolic` icons take the text color by default                                                                                                                          |
| `ui.app_icon{}`        | An app's icon. `app`: an app ID (default: the widget's app). `size`, `shadow`                                                                                                                                                                     |
| `ui.image{src = …}`    | A file path (`~/` expands), a `file://` URL or an `http(s)://` URL. `fit`: `cover`, `contain`, `fill`. `radius`, `blur` (0–100), `opacity`, `shadow`. Supports PNG, JPEG, WebP and SVG                                                            |
| `ui.canvas{draw = fn}` | Vector drawing, see [Canvas](#canvas). `viewbox = {w, h}` (default `{100, 100}`)                                                                                                                                                                  |
| `ui.button{}`          | `label`, `icon`, `variant` (`plain` (default), `filled`, `ghost`, `overlay`: a translucent `surface`, for over a picture), `enabled`, `selected`, `tooltip`, `on_click`, `flip` (in a `ui.flip`). Children go after the icon and label |
| `ui.slider{}`          | `value`, `min` (0), `max` (1), `enabled`, `live`, `on_change`, `on_commit`                                                                                                                                                                        |
| `ui.toggle{}`          | `value` (boolean), `enabled`, `on_change`                                                                                                                                                                                                         |
| `ui.progress{}`        | `value`, `max` (1), `live`, `transition` (ms), `indeterminate`, `orientation` (`'horizontal'` by default, or `'vertical'` to fill from the bottom) |
| `ui.input{}`           | A one-line text field. `value`, `placeholder`, `secret` (bullets, never copied), `enabled`, `autofocus`, `on_change`, `on_submit`. See [Text input](#text-input)                                                                                   |
| `ui.flip{}`            | An item with a back: `key` and two children, its front and its back. `flipped`, `on_flip`. See [Interaction](#interaction)                                                                                                                         |

Values for the layout props:

- `padding`: `8`, `{v, h}`, `{t, r, b, l}` or `{ top =, right =, bottom =, left = }`
- `align` (col, row): how children sit across the axis: `start`, `center`,
  `end`, `stretch`
- `justify`: how children spread along the axis: `start`, `center`, `end`,
  `between`, `around`, `evenly`
- `shadow` (icon, app_icon, image): a drop shadow under the shape, so a
  light icon reads on a light card: `true`, or
  `{ color = '#00000066', blur = 3, offset = {0, 1} }` (any left out: these)

#### Code, notification text, and timestamps

- `ui.text{ 'cmd', style = 'code' }` uses the monospace font.
  `ui.code{ lines = { 'context', { '+ added', color = 'accent', background = 'card' } }, line_numbers = true }`
  draws a block of single lines; `line_numbers` defaults to `false`.
- `ui.text{ body, markup = true, on_link = fn }` supports `<b>`, `<i>`,
  `<u>`, `<a href="…">`, and `<img alt="…"/>` (only its alt text).
  Other tags are literal text. Clicking the text of a link calls `fn(url)`;
  the dock never opens the URL itself. For untrusted notification text,
  validate the URL in the handler before opening it.
- `ui.image{ src = 'dialog-information' }` resolves an icon theme name
  like `ui.icon`. `ui.image{ pixels = hints['image-data'] }` uses the image
  handle from a D-Bus `org.freedesktop.Notifications.Notify` call. The
  `image-data`, `image_data` and `icon_data` hints arrive as handles, or are
  omitted if invalid. `pixels` can also be a tuple
  `{width, height, stride, has_alpha, bits, channels, bytes}` with RGB(A)8
  data in a Lua byte string. Raw pixels take precedence over `src`.
- `shell.ui.argb(pixmaps, size)` turns a StatusNotifierItem's
  `IconPixmap` (as D-Bus gives it: a list of `{ w, h, bytes }` in ARGB32,
  network byte order, or one of them) into an image handle for `pixels`
  (in `ui.image` and `c:image`), of the smallest that is at least `size`
  pixels on its longer side, else the biggest. It returns `nil` when no
  entry is sound (bytes not `w * h * 4` long, sides not 1–1024), and
  never raises on data from the bus.
- `ui.time{ at = t }` takes Unix seconds (such as `shell.now()`) and shows
  `now`, `2 min`, a local time, `Yesterday`, or a date. The dock updates it
  without calling the plugin or requiring `shell.redraw()`.

#### Props every node takes

| Prop                                                 | Meaning                                                                                       |
| ---------------------------------------------------- | --------------------------------------------------------------------------------------------- |
| `width`, `height`                                    | Pixels, or a share of the parent as `'50%'`                                                   |
| `min_width`, `min_height`, `max_width`, `max_height` | Same units                                                                                    |
| `grow`                                               | Share of the free space in a row or column (`true` is `1`)                                    |
| `background`                                         | A [color](#colors)                                                                            |
| `radius`                                             | Corner radius                                                                                 |
| `border`                                             | A width (`1`), a color (`'accent'`), or `{ width =, color = }`. The default color is `border` |
| `opacity`                                            | 0–1                                                                                           |
| `hover`                                              | `background`, `radius`, `border` and `opacity` to use while hovered                           |
| `key`                                                | A stable name for the node (see below)                                                        |
| `reveal`                                             | `true`: scroll the `ui.scroll` it is in to show it whole, when it becomes `true` (see below)  |
| `shown`                                              | `'always'` (default), or `'hover'`: only while the pointer is in its tracked ancestor (below) |
| `drag`                                               | `{ path = '~/a.png', on_done = fn }`: dragging the node drags the file out (below)            |

Sizes are logical pixels. Images and icons are rendered at the output's
scale.

#### Colors

A color is either one of the theme's names or a CSS color: `'#rrggbb'`,
`'#rrggbbaa'`, `'rgb(…)'`, `'red'`, `'transparent'`. The theme's names are
also available as `shell.theme.<name>`, which catches typos as Lua errors:

`text`, `muted`, `accent`, `accent_text`, `surface`, `border`, `hover`,
`pressed`, `track`, `divider`, `card`, `inset`, `badge`, `badge_text`.

Theme colors follow the dock's appearance in both light and dark mode, and
they are resolved when the tree is painted. Use them unless you need a
specific color, and a theme change won't need a new tree.

#### Interaction

Interactive nodes respond in popups, banners and areas, and in
wl-wallpaper's desktop widgets (see its
[README](../wl-wallpaper/README.md#desktop-widgets)).

| Node     | Handler            | Called                                    |
| -------- | ------------------ | ----------------------------------------- |
| `button` | `on_click()`       | On click, if `enabled`                    |
| `slider` | `on_change(value)` | While dragging, at most 30 times a second |
| `slider` | `on_commit(value)` | On release                                |
| `toggle` | `on_change(on)`    | When flipped                              |
| `input`  | `on_change(text)`  | As it is typed, at most 30 times a second |
| `input`  | `on_submit(text)`  | On Enter                                  |
| `flip`   | `on_flip(back)`    | When it turns: `true` to its back         |
| `scroll` | `on_page(n)`       | A sideways snapping one goes to page `n` (from 1) |

Any node can have an `on_click`, which makes it clickable.

In a focused area, `ui.button{ shortcut = 'Ctrl+Return', … }` calls the
same `on_click` as the pointer. Use an xkb keysym name, optionally with
`Ctrl+` and/or `Shift+`. Repeated key events are ignored; an unhandled
Escape closes the area. Disabled buttons don't fire. In prompts a button
also waits for the arm delay unless it sets `armed = false`.

Set `swipe = function(dir) … end` on a list row or the banner root to
handle a pointer drag (`left`, `right`, `up`, `down`). A recognized swipe
does not click. A banner without a handler keeps its default swipe-to-dismiss;
with a handler, the plugin decides whether to close it.

Any node can have an `on_scroll(dir)`, which hears the wheel over it once
per notch (or 50 pixels of touchpad travel, in its main direction only):
`left` and `right` always, and `up` and `down` where no `ui.scroll` under
the pointer takes them. A node inside a scroll area thus gets only the
sideways wheel, and the area keeps scrolling up and down.

`shell.activation_token([app_id])` requests one Wayland activation token
from a user click, link click, toggle, or area shortcut handler. It returns
`nil` outside those handlers, after the first request, or if the compositor
can't provide a token. Pass the token to the app that should receive focus
(for example, in the notification service's `ActivationToken` signal).

Handlers run on the plugin's thread like other callbacks. Update your state
in them and call `shell.redraw()`. The dock shows hover, pressed and drag
feedback without waiting for the plugin.

**Keys.** The dock tells nodes apart across rebuilds by key, which is how it
finds a node's handlers and keeps its state, such as a slider being dragged
or a scroll position. A node without a `key` gets one from its position in
the tree. Give interactive and scrolling nodes an explicit `key` whenever
the tree's shape can change, for example when nodes before them appear and
disappear. Keys must be unique within a tree.

**Revealing.** A node with `reveal = true` scrolls the innermost `ui.scroll`
it is in as little as needed to show it whole (its top, if it is taller than
the area). It does so once, when the node starts asking (by its key), so the
user can scroll it away again. For example, an expanding row sets
`reveal = expanded` to bring its new content into view.

**Flipping items over.** `ui.flip{ key = …, front, back }` is an item
with a back: a second side with more actions, in the same place. It needs
a `key` and exactly two children. The front sizes it, and the back is laid
out in the front's size and cut to it, so turning never moves anything
around it. A **right click** on the front turns it over (on the back, it
turns back), and so does a click on a button with `flip = true` inside it,
which needs no `on_click`. A click on any other button on the back runs
its `on_click` and turns the item back; a button that should leave it
showing says `flip = false`. It also turns back when the pointer has been
off it for 400 ms, when another flip turns over (one back at a time), on
Escape in a popup with the keyboard, and when the popup closes. The dock
turns it without waiting for the plugin (240 ms, or at once with
animations off). `flipped = true` turns it from Lua when the value
changes (a new item can start on its back), and `on_flip(back)` hears
each turn.

**Shown on hover.** `shown = 'hover'` shows a node only while the
pointer is inside its nearest tracked ancestor: a keyed node with a
handler, a `hover` look, an interactive one, or a `ui.flip`. Without one
it is an error. It keeps its room while hidden, and takes no clicks or
shortcuts. Put it on a layer of a `ui.stack` to lay it over something:

```lua
ui.flip{ key = 'shot:' .. s.name,
  ui.col{ key = 'front:' .. s.name, on_click = function() open(s.path) end,
    drag = { path = s.path },
    ui.stack{ align = 'top-right',
      ui.image{ src = s.path, fit = 'cover', width = '100%', height = 58 },
      ui.button{ key = 'more:' .. s.name, icon = 'view-more-symbolic',
        shown = 'hover', flip = true, variant = 'filled' } } },
  ui.grid{ columns = 2,
    ui.button{ key = 'copy:' .. s.name, icon = 'edit-copy-symbolic',
      on_click = function() shell.clipboard(s.path) end },
    ui.button{ key = 'back:' .. s.name, icon = 'go-previous-symbolic', flip = true } } }
```

**Dragging files out.** A node with `drag = { path = … }` (absolute, or
`~/…`) can be dragged out of a widget's popup into another app, a dock
folder or the Trash: a left press that moves `drag-threshold` before its
release drags the file (copy or move), shown as the node is drawn, and is
no click. A file that doesn't exist isn't dragged. The popup fades but
stays until the drop. `on_done(action)` hears how it ended: `'copy'`,
`'move'`, or `nil` if it was cancelled. A node can't have both `drag` and
`swipe`; a `drag` node in a swipe row takes the press. Banners, areas and
desktop widgets don't drag out yet.
**Live sliders and progress bars.** A seek bar for a playing track would
otherwise need a redraw every frame. Instead, give it
`live = { rate = 1, at = t }`: it moves on its own from `value` at time `at`
(a `shell.now()` time) at `rate` units per second. The dock paints it on its
own layer, only as often as it moves by a pixel. Set `live = nil` (or
`false`) when it should stop. The `player` plugin uses this:

```lua
ui.slider{ key = 'seek', value = p.position, max = p.length,
  live = p.playing and { rate = p.rate, at = p.at } or nil,
  on_commit = function(v) p:set_position(v) end }
```

#### Text input

`ui.input{}` is a one-line text field. The dock does the editing, so typing
never waits for the plugin: a click puts the caret (a double click selects a
word, a drag selects), and the usual keys work: the arrows (by words with
Ctrl, selecting with Shift), Home, End, Backspace and Delete (a word with
Ctrl), Ctrl+A, Ctrl+U, and Ctrl+C, Ctrl+X and Ctrl+V with the clipboard.
`on_change(text)` hears the text as it changes, at most 30 times a second
(the last change always arrives), and `on_submit(text)` hears Enter. An
input without `on_submit` leaves Enter to the buttons' shortcuts.

```lua
local draft = ''
ui.input{ key = 'todo', value = draft, placeholder = 'Add a task…',
  on_change = function(s) draft = s end,
  on_submit = function(s) add(s); draft = ''; shell.redraw() end }
```

`value` replaces what was typed only when it differs from the value the
plugin gave last, and isn't what `on_change` was just told. So a redraw
from a timer never clobbers the text, keeping the draft in `on_change` (as
above) is safe, and setting it to `''` after a submit clears the input.

Inputs take keys where the dock has the keyboard:

- In a widget's popup. A popup that opens on click (`popup_on = 'click'`)
  grabs the keyboard when its tree has an input. A hover popup takes it
  with the first click into an input: it opens again in place, grabbing,
  with the caret where the click was. Either way, it then stays open when
  the pointer leaves it, and closes on a click elsewhere or Escape.
- In a panel area, and in a prompt once it has the keyboard (a click on
  it, or `wl-dock area --focus`).

With `autofocus = true`, an input takes the caret when its popup or area
gets the keyboard and no input has it. `secret = true` shows bullets and
never puts the text on the clipboard. Banners don't take keys.

### Canvas

`ui.canvas{ viewbox = {w, h}, draw = fn }` calls `draw(c)` while the tree is
built and records the drawing commands. The drawing is then scaled from the
viewbox to the node's size. As an icon, a canvas fills the tile; in a popup,
give it a `width` and `height`. Coordinates are in viewbox units with y
pointing down. Angles are in radians, clockwise. A canvas can hold at most
20,000 commands.

| Method                                                               | Draws                                                                                                                                                                                                                                                                        |
| -------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `c:line{x1, y1, x2, y2}`                                             | A line                                                                                                                                                                                                                                                                       |
| `c:rect{x, y, w, h, radius}`                                         | A rectangle, optionally rounded                                                                                                                                                                                                                                              |
| `c:circle{x, y, r}`                                                  | A circle                                                                                                                                                                                                                                                                     |
| `c:arc{x, y, r, from, to, pie}`                                      | An arc from `from` to `to` (radians from 3 o'clock); with `pie = true`, closed through the center                                                                                                                                                                            |
| `c:path{d = 'M 0 0 L 10 10 Z'}`                                      | SVG path data (relative commands and arcs too)                                                                                                                                                                                                                               |
| `c:text{'12', x, y, size, color, bold, align}`                       | One line of text. Its `align` edge and vertical middle are at (`x`, `y`). `size` defaults to 12. It moves and scales with the transform but doesn't rotate                                                                                                                   |
| `c:image{app \| icon \| src \| pixels, x, y, w, h, radius, opacity}` | An image in the box, all of it showing and turned with the transform: `app`, a desktop entry's icon; `icon`, a theme icon (a `-symbolic` one in the text color, or in `color`); `src`, a local file (not a URL: a canvas is painted once); `pixels`, a D-Bus image. Exactly one of the four |
| `c:save()`, `c:restore()`                                            | Push and pop the transform                                                                                                                                                                                                                                                   |
| `c:translate(x, y)`, `c:rotate(a)`, `c:scale(x[, y])`                | Transform what comes next                                                                                                                                                                                                                                                    |

Shapes take `fill` and `stroke` colors, a stroke `width` (default 1, in
viewbox units so it scales with the canvas) and a `cap` (`butt`, `round`,
`square`). Note that these are named fields, so call `c:line{ x1 = 0, … }`
rather than passing positional numbers.

`rotate` turns around the current origin, so translate to the center first.
A line drawn along −y (12 o'clock) and then rotated by `a` turns clockwise,
like a clock hand:

```lua
c:save()
c:translate(50, 50)
c:rotate(minutes * math.pi / 30)
c:line{ x1 = 0, y1 = 0, x2 = 0, y2 = -40, stroke = shell.theme.text, width = 3, cap = 'round' }
c:restore()
```

#### Animation

With `frames = n` (2 to 60), `draw(c, t)` is called `n` times while the
tree is built, with `t` from 0 to 1, and the dock plays those frames (each
painted once): a frame costs no Lua and no paint. Give the canvas a `key`
so it keeps playing across new trees. What drives `t` is one of:

| Props                                                     | `t`                                                                                                                       |
| --------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------- |
| `loop = seconds`, `mirror`                                | Runs from 0 to 1 every `loop` seconds, for as long as the canvas shows; with `mirror = true`, back to 0 over another loop |
| `value = v`, `transition = ms`, `easing`, `from`, `hover` | Is `v`, eased from the value shown to a new one over `transition` ms                                                      |
| `value = v`, `live = { rate, at }`                        | Moves on its own: `v` at `at` (`shell.now()`), `rate` a second, wrapping at 1                                              |

A value canvas's ease is `easing = 'out'` (the default: fast, then
slowing), `'linear'` (steady: for a `draw` that brings its own motion,
such as gravity and a bounce) or `'in-out'`. The first time its key
shows, it shows `value` at once; with `from = v`, it eases there from `v`
instead, so a new key plays an entrance once. With `hover = v`, it eases
to `v` while the pointer is on it (on a dock tile: on the tile) and back
when the pointer leaves. Neither goes with `loop` or `live`. One `t` can
carry two motions: the `notifications` card stack drops a card in over
0 to 0.5, rests at `value = 0.5`, and fans out over 0.5 to 1 with
`hover = 1`:

```lua
ui.canvas{ key = 'stack:' .. newest_id, frames = 60, value = 0.5,
  from = fresh and 0 or nil, hover = 1, transition = 700, easing = 'linear',
  draw = function(c, t) --[[ t < 0.5: the drop; t > 0.5: the fan ]] end }
```

With `[widgets] animations = false`, values jump and loops stand still.

### D-Bus

`shell.dbus.session()` and `shell.dbus.system()` return clients for the
session and system bus. Every call is asynchronous, and replies and signals
arrive as callbacks on the plugin's thread.

```lua
local bus = shell.dbus.session()

bus:call{ dest = 'org.mpris.MediaPlayer2.spotify', path = '/org/mpris/MediaPlayer2',
  iface = 'org.mpris.MediaPlayer2.Player', method = 'SetPosition',
  signature = 'ox', args = { track, us }, timeout = 5000,
  on_reply = function(ret, err) end }        -- ret: the reply's arguments, as a list

bus:get(dest, path, iface, name, function(value, err) end)
bus:get_all(dest, path, iface, function(props, err) end)
bus:set(dest, path, iface, name, signature, value, function(err) end)

local sub = bus:watch{ sender = dest, path = path, iface = iface, member = 'Seeked',
  arg0 = nil, on_signal = function(args, msg) end }   -- msg: sender, path, iface, member
bus:watch_props(dest, path, iface, function(changed, invalidated) end)
bus:watch_names('org.mpris.MediaPlayer2.', function(name, owner) end)  -- owner nil: gone
sub:cancel()
```

- **From D-Bus:** variants are unwrapped. Integers (including `x` and `t`)
  become Lua integers and doubles become numbers. `a{..}` becomes a table
  keyed by the dict key, and other arrays and structs become lists. Object
  paths and signatures become strings, and so does `ay`.
- **To D-Bus:** `signature` gives the arguments' types, and a value that
  doesn't fit is an error on the call. For `v`, the type is guessed:
  booleans are `b`, integers `x`, numbers `d` and strings `s`; lists are
  `as`, `ax`, `ad`, `ab` or `av`; other tables are `a{sv}`. File descriptors
  (`h`) aren't supported.
- **Failures:** a call that fails or times out (after 5 s by default, at
  most 120 s) answers `on_reply(nil, err)`. If the bus can't be reached, the
  client keeps trying to connect again.
- **Watches** with a well-known `sender` only receive signals from that
  name's current owner. `watch_names(prefix, fn)` reports the names that
  already exist and each later change. All watches end when the plugin
  reloads or stops.

### D-Bus services

A plugin can also be a D-Bus service: own a well-known name and export
objects whose methods, signals and properties are Lua. List the names in
`services` and give the plugin a `[plugin.<name>]` table, so it runs once,
from the dock's start:

```lua
local bus = shell.dbus.session()
local notes, obj, pending = {}, nil, nil

return {
  services = { 'org.example.Notes' },
  setup = function()
    obj = bus:export('/org/example/Notes', 'org.example.Notes', {
      methods = {
        -- { argument types, reply types, fn(args, call) }
        Add = { 's', 'u', function(args, call)
          notes[#notes + 1] = args[1]
          obj:signal('Added', { #notes, args[1] })
          return #notes                          -- the reply, by the reply types
        end },
        Remove = { 'u', '', function(args)
          if not notes[args[1]] then
            error({ name = 'org.example.Error.NoSuchNote', message = 'no such note' })
          end
          table.remove(notes, args[1])
        end },
        Ask = { 's', 'b', function(args, call)   -- answered later, from a popup
          pending = call
          shell.redraw()
          return call:later()                    -- then call:reply(true) or call:fail('why')
        end },
      },
      signals = { Added = 'us' },
      properties = {
        Count = { 'u', get = function() return #notes end },
      },
    })
    -- Export first, then own the name, so no call finds nothing.
    bus:own('org.example.Notes', {
      on_acquired = function() end,
      on_lost = function(why) print('lost the name: ' .. why) end,
    })
  end,
}
```

- **Methods.** `fn(args, call)` gets the arguments as a list, converted as
  [call replies](#d-bus) are, and `call.sender`, the caller's unique name.
  What it returns is the reply, converted by the reply types. `error('…')`
  answers `org.freedesktop.DBus.Error.Failed` with that text, and
  `error({ name = …, message = … })` any D-Bus error. A call with the wrong
  argument types is refused before it reaches the plugin.
- **Later replies.** Return `call:later()` and answer with
  `call:reply(…)` or `call:fail(…)` within 25 s; after that, the caller gets
  an error. Each call is answered once.
- **Signals** are declared with their types; `obj:signal(name, args, {
dest = sender })` sends one, to everyone or to `dest`.
- **Properties** are `{ type, get = fn, set = fn }`; `get()` returns the
  value and `set(value)` takes a new one (leave either out for read-only or
  write-only). `obj:changed(name)` (or a list of names) sends
  `PropertiesChanged` with the getters' values.
- **Names.** `bus:own(name, opts)` asks for the name and doesn't queue for
  it: `on_acquired()` once it is ours, `on_lost(why)` with `'exists'`
  (another program owns it and won't let go), `'taken'` (another program
  replaced us) or `'error'`. `replace = true` asks to replace the current
  owner, if it allows that; `allow_replacement = true` lets others replace
  this plugin.
- The dock answers `Introspect`, `Peer` and the `Properties` methods
  itself, from the declarations, so `busctl` and `gdbus introspect` show
  the objects.
- `name:release()` and `obj:remove()` undo them. A plugin owns at most 16
  names and exports at most 64 objects.
- **Reloading keeps the names.** Saving the file keeps the plugin's names
  for up to 5 s, and calls that come meanwhile wait: they go to the new
  state once it exports the same path and interface, and fail if it
  doesn't in time, when the names are released too. A plugin that fails
  or is removed from the config releases its names at once.

### The `mpris` module

`require('shell.mpris')` provides the MPRIS logic that `player` uses, for plugins
that want to show a player their own way:

```lua
local mpris = require('shell.mpris')
local w = mpris.watch({ app = shell.app, player = opts.player }, function(p)
  -- p: the chosen player, or nil. Called again when the choice or the player changes.
end)
w:refresh()   -- choose again (call it in on_app)
w:sync()      -- ask the player for its position now
w:cancel()
mpris.players()  -- every player, by bus name
```

Players are chosen as described for [`player`](#player). A player has:

- **Fields:** `name` (the bus name), `id` (the suffix), `identity`,
  `desktop`, `status` (`'Playing'`, `'Paused'` or `'Stopped'`), `playing`,
  `title`, `artist`, `album`, `art` (a URL), `length` and `position` (in
  seconds, with `position` measured at `at`, a `shell.now()` time), `rate`,
  `track`, `volume`, and the flags `can_play`, `can_pause`, `can_seek`,
  `can_next`, `can_previous`, `can_control` and `can_raise`.
- **Methods:** `p:now()` returns the current position. `play_pause`,
  `play`, `pause`, `stop`, `next`, `previous`, `set_position(seconds)`,
  `seek(seconds)` and `raise` control the player.

## Examples

### Unread count from a command

This plugin puts a badge with the number of unread mails on a mail app. It
runs the command in the background, and `icon()` only reads the result.

```lua
-- [app.thunderbird]
-- widget = { plugin = "unread", command = "notmuch count tag:unread", interval = 60000 }
local ui = shell.ui
local P = {}
local command, interval, unread = 'notmuch count tag:unread', 60000, 0
local running

local function refresh()
  if running then return end
  running = shell.spawn(command, {
    on_line = function(line) unread = tonumber(line) or unread end,
    on_exit = function() running = nil; shell.redraw() end,
  })
end

function P.setup(opts)
  if type(opts.command) == 'string' then command = opts.command end
  if type(opts.interval) == 'number' then interval = math.max(opts.interval, 1000) end
  refresh()
  shell.every(interval, refresh)
end

function P.icon()
  if unread == 0 then return nil end           -- the app's own icon
  return ui.stack{ align = 'top-right',
    ui.app_icon{},
    ui.box{ variant = 'badge', ui.text{ unread > 99 and '99+' or unread, style = 'caption' } },
  }
end

function P.label()
  return unread > 0 and (shell.app.name .. ' — ' .. unread .. ' unread') or nil
end

return P
```

### CPU meter

This standalone widget reads `/proc/stat` and draws a ring as its icon, with
a progress bar in its popup.

```lua
-- [widget.cpu]
-- name = "CPU"
local ui, theme = shell.ui, shell.theme
local P = {}
local last, usage = nil, 0

local function sample()
  local text = shell.read('/proc/stat')
  if not text then return end
  local nums = {}
  for n in text:match('^cpu%s+([^\n]+)'):gmatch('%d+') do nums[#nums + 1] = tonumber(n) end
  local idle = nums[4] + (nums[5] or 0)
  local total = 0
  for _, n in ipairs(nums) do total = total + n end
  if last and total > last.total then
    usage = 1 - (idle - last.idle) / (total - last.total)
  end
  last = { idle = idle, total = total }
  shell.redraw()
end

function P.setup()
  sample()
  shell.every(2000, sample)
end

function P.label()
  return string.format('CPU %d%%', math.floor(usage * 100 + 0.5))
end

function P.icon()
  return ui.canvas{ draw = function(c)
    c:circle{ x = 50, y = 50, r = 46, fill = theme.surface }
    c:arc{ x = 50, y = 50, r = 34, from = 0, to = 2 * math.pi, stroke = theme.track, width = 10 }
    c:arc{ x = 50, y = 50, r = 34, from = -math.pi / 2,
      to = -math.pi / 2 + usage * 2 * math.pi, stroke = theme.accent, width = 10, cap = 'round' }
    c:text{ math.floor(usage * 100 + 0.5), x = 50, y = 50, size = 24, bold = true,
      align = 'center', color = theme.text }
  end }
end

function P.popup()
  return ui.col{ padding = 16, gap = 8, width = 200,
    ui.text{ 'Processor', style = 'title' },
    ui.progress{ value = usage, max = 1 },
    ui.text{ string.format('%.1f%% busy', usage * 100), style = 'muted' },
  }
end

return P
```

### Volume slider

This popup controls PipeWire's default sink with `wpctl`. The slider keeps
its own value while you drag it, and the plugin only sets the volume when
you release it.

```lua
-- [app.pavucontrol]
-- widget = "volume"
local ui = shell.ui
local P = {}
local volume, muted = 0, false

local function read()
  shell.spawn({ 'wpctl', 'get-volume', '@DEFAULT_AUDIO_SINK@' }, {
    on_line = function(line)              -- "Volume: 0.45 [MUTED]"
      volume = tonumber(line:match('[%d.]+')) or volume
      muted = line:find('MUTED') ~= nil
    end,
    on_exit = function() shell.redraw() end,
  })
end

P.on_open = read

function P.label()
  return string.format('Volume %d%%%s', math.floor(volume * 100 + 0.5), muted and ' (muted)' or '')
end

function P.popup()
  return ui.col{ padding = 16, gap = 10, width = 240,
    ui.row{ align = 'center', justify = 'between',
      ui.text{ 'Output', style = 'title' },
      ui.toggle{ key = 'mute', value = not muted, on_change = function(on)
        muted = not on
        shell.run({ 'wpctl', 'set-mute', '@DEFAULT_AUDIO_SINK@', muted and '1' or '0' })
        shell.redraw()
      end },
    },
    ui.slider{ key = 'volume', value = volume, max = 1.5, enabled = not muted,
      on_commit = function(v)
        volume = v
        shell.run({ 'wpctl', 'set-volume', '@DEFAULT_AUDIO_SINK@', string.format('%.2f', v) })
        shell.redraw()
      end },
  }
end

function P.setup() read() end

return P
```

### Battery over D-Bus

This standalone widget watches UPower's display device on the system bus, so
it updates only when the battery changes instead of polling. Its icon is a
ring drawn on a canvas, with the charge in the middle and the remaining time
below it. The ring is green while charging, orange when the battery is low
and red when it is critical. The label shows the remaining time, and the
popup adds the status, power draw and energy.

The `span` option makes the tile wider on a bottom dock: `"wide"` or
`"extra-wide"`. A wider tile shows the remaining time in large text next to
the ring. Side docks always use the normal size. The icon has one canvas
whose viewbox is as wide as the tile, so it scales to every dock's icon size.

```lua
-- [widget.battery]
-- name = "Battery"
-- low = 20          # % below which the ring turns orange
-- critical = 10     # % below which it turns red
-- span = "extra-wide"  # Tile width on a bottom dock: normal, wide or extra-wide
local ui, theme = shell.ui, shell.theme
local P = {}
local DEST = 'org.freedesktop.UPower'
local PATH = '/org/freedesktop/UPower/devices/DisplayDevice'
local IFACE = 'org.freedesktop.UPower.Device'
-- UPower's State values.
local CHARGING, DISCHARGING, FULL = 1, 2, 4
local STATES = { 'Charging', 'Discharging', 'Empty', 'Fully charged', 'Not charging', 'Discharging' }
local low, critical = 20, 10
local b = {}   -- the device's properties, by their UPower names

local function apply(props)
  for k, v in pairs(props) do b[k] = v end
  shell.redraw()
end

function P.setup(opts)
  if type(opts.low) == 'number' then low = opts.low end
  if type(opts.critical) == 'number' then critical = opts.critical end
  -- Wider along a bottom dock only; a side dock keeps square tiles.
  local span = (opts.span == 'wide' or opts.span == 'extra-wide') and opts.span or 'normal'
  shell.span({ horizontal = span, vertical = 'normal' })
  local bus = shell.dbus.system()
  bus:get_all(DEST, PATH, IFACE, function(props, err)
    if props then apply(props) else print(err) end
  end)
  bus:watch_props(DEST, PATH, IFACE, apply)
end

local function color()
  local pct = b.Percentage or 0
  if b.State == CHARGING then return '#30d158' end
  if pct <= critical then return '#ff453a' end
  if pct <= low then return '#ff9f0a' end
  return theme.accent
end

-- Seconds until full or empty, if UPower knows (0 means it doesn't).
local function remaining()
  if b.State == CHARGING and (b.TimeToFull or 0) > 0 then return b.TimeToFull end
  if b.State == DISCHARGING and (b.TimeToEmpty or 0) > 0 then return b.TimeToEmpty end
end

local function short(s)   -- "2:05"
  local m = s // 60
  return string.format('%d:%02d', m // 60, m % 60)
end

local function long(s)    -- "2 h 5 min"
  local m = (s + 30) // 60
  if m < 60 then return m .. ' min' end
  return string.format('%d h %d min', m // 60, m % 60)
end

-- The ring, in the 100 x 100 square at the viewbox's left. `time`: show the
-- remaining time inside it.
local function ring(c, time)
  local pct = math.max(0, math.min(100, b.Percentage or 0))
  c:circle{ x = 50, y = 50, r = 48, fill = theme.surface }
  c:circle{ x = 50, y = 50, r = 38, stroke = theme.track, width = 10 }
  if pct > 0 then
    c:arc{ x = 50, y = 50, r = 38, from = -math.pi / 2,
      to = -math.pi / 2 + pct / 100 * 2 * math.pi,
      stroke = color(), width = 10, cap = 'round' }
  end
  if b.State == CHARGING then   -- a bolt above the number
    c:path{ d = 'M 52 22 L 45 31 L 50 31 L 48 37 L 55 28 L 50 28 Z', fill = color() }
  end
  c:text{ math.floor(pct + 0.5) .. '%', x = 50, y = 50, size = 20, bold = true,
    align = 'center', color = theme.text }
  local s = remaining()
  if time and s then
    c:text{ short(s), x = 50, y = 68, size = 11, align = 'center', color = theme.muted }
  end
end

-- The ring with the time inside: the square icon, and the popup's.
local function draw(c) ring(c, true) end

function P.icon(tile)
  if not b.Percentage or b.IsPresent == false then return nil end   -- the placeholder
  if tile.span == 'normal' then
    return ui.canvas{ draw = draw }
  end
  -- Wide: the ring, and the time beside it, in a viewbox as wide as the tile.
  local extra = 100 * (tile.w / tile.h - 1)
  return ui.canvas{ viewbox = { 100 + extra, 100 }, draw = function(c)
    ring(c, false)
    local s = remaining()
    local x, size = 100 + extra / 2, math.min(30, extra * 0.4)
    local main = s and short(s) or (b.State == FULL and 'Full' or '–')
    local sub = s and (b.State == CHARGING and 'to full' or 'left')
    c:text{ main, x = x, y = sub and 42 or 50, size = size, bold = true,
      align = 'center', color = b.State == CHARGING and color() or theme.text }
    if sub then
      c:text{ sub, x = x, y = 42 + size, size = size * 0.6, align = 'center', color = theme.muted }
    end
  end }
end

function P.label()
  if not b.Percentage then return nil end
  local text = math.floor(b.Percentage + 0.5) .. '%'
  local s = remaining()
  if s then
    return text .. ' · ' .. long(s) .. (b.State == CHARGING and ' until full' or ' left')
  end
  if b.State == FULL then return text .. ' · Fully charged' end
  return text
end

-- Shown on hover, after the widget's popup-delay.
function P.popup()
  if not b.Percentage or b.IsPresent == false then
    return ui.col{ padding = 16, ui.text{ 'No battery found', style = 'muted' } }
  end
  local rows = { columns = { 'auto', '1fr' }, gap = 16, row_gap = 6, width = '100%' }
  local function add(name, value)
    rows[#rows + 1] = ui.text{ name, style = 'muted' }
    rows[#rows + 1] = ui.text{ value, align = 'end' }
  end
  add('Status', STATES[b.State] or 'Unknown')
  local s = remaining()
  if s then add(b.State == CHARGING and 'Full in' or 'Remaining', long(s)) end
  if (b.EnergyRate or 0) > 0 then
    add(b.State == CHARGING and 'Charging at' or 'Using', string.format('%.1f W', b.EnergyRate))
  end
  if (b.EnergyFull or 0) > 0 then
    add('Energy', string.format('%.1f / %.1f Wh', b.Energy or 0, b.EnergyFull))
  end
  return ui.col{ padding = 16, gap = 12, width = 260, align = 'center',
    ui.text{ 'Battery', style = 'title' },
    ui.canvas{ width = 120, height = 120, draw = draw },
    ui.grid(rows),
  }
end

return P
```

## Tips and troubleshooting

- **Watch the log.** Run `wl-dock` in a terminal. Load errors, hook errors,
  budget overruns, restarts and `print` output all appear there.
- **Start from an included plugin.** Copy one from
  [`plugins/`](../../plugins) to `~/.config/wl-dock/plugins/` under the
  same name to replace it, or under a
  new name to start your own. [`tests/plugins/kitchen-sink.lua`](tests/plugins/kitchen-sink.lua)
  uses every UI component.
- **Keep hooks cheap and pure.** They should describe the current state, not
  fetch it. Start commands and requests in `setup`, timers or `on_open`, and
  store the results.
- **Call `shell.redraw()` after changing state.** Calling it several times in
  one callback costs no more than calling it once, and the dock repaints
  only what changed.
- **Stop work nobody sees.** For example, only tick a popup's clock between
  `on_open` and `on_close`, as `player` does.
- **Use theme colors** so the widget looks right in light and dark mode.
- **Prefer argv lists to shell strings** when the command includes values
  from options or data.
- **Nothing on screen?** Check that `[widgets] enabled` isn't `false`, that
  the plugin name only uses letters, digits, `-` and `_`, that a standalone
  widget has both its `[widget.<name>]` table and its `@name` pin, and that
  the hook returned a node from `shell.ui` rather than a plain table.
