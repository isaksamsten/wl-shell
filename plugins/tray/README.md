# Tray plugin for wl-dock

A tray for StatusNotifierItems: the icons apps hide to when their windows
are closed (Discord, Slack, Steam, Nextcloud, KeePassXC, nm-applet,
blueman…), with their menus. The plugin is the session's
`org.kde.StatusNotifierWatcher`, which those apps register with, and the
host that shows them, so you need no waybar or snixembed for it. It
comes with wl-shell, and does nothing until you add it to your config.

## Install

wl-shell's packages install this plugin to `/usr/share/wl-shell/plugins/`,
so with them you only need the config below. From a checkout without
packages, copy it first:

```sh
mkdir -p ~/.config/wl-shell/plugins
cp -r plugins/tray ~/.config/wl-shell/plugins/
```

Add the plugin table, and pin the shelf if you want it:

```toml
[plugin.tray]                  # The watcher and host; required

[widget.tray]                  # The shelf (`wl-dock pin @tray`)
name = "Tray"

[app.discord]
widget = "tray"                # The app's own tray item, on its tile
```

```sh
wl-dock pin @tray
wl-dock emit --topic tray.toggle            # Open or close the panel
echo discord | wl-dock emit --topic tray.open
```

## Where things are

| Where               | Shows                                                        | Clicks                                                                     |
| ------------------- | ------------------------------------------------------------ | -------------------------------------------------------------------------- |
| `@tray` tile        | The shelf (below)                                            | Left: the panel; middle: the item needing attention, else nothing          |
| `@tray` label       | `Tray · 5 apps`, `Tray · Slack needs attention`              |                                                                            |
| The panel           | A rail of the items' icons; the selected one's **menu, only here** beside it | An icon: selects it; **Open**: `Activate`; a menu entry: the entry   |
| An app's tile       | The app's icon with the item's in a disc at the bottom-left  | The app's own; the popup has **Open**, and **Menu** opens the panel at it  |

An item that says it is only a menu (`ItemIsMenu`), or that has a menu and
no `Activate`, opens the panel at its menu instead of activating, from an
app's popup; in the panel it has no **Open**.

**The shelf** is a dark well holding the items that show (not passive,
not on an app's tile, not hidden by `rules`): one large, two side by
side, a grid of four, or three and a `+n` chip. Under it, a ledge has a
dot for every item, passive ones faint, ones needing attention in the
accent color (past eight, one capsule with the count). An item that
starts needing attention hops out of the well and lands, with a dot at
its corner (red for chat apps); items slide to their places as they come
and go, and rise under the pointer. While the bus answers, the ledge's
dots light in turn; with no session bus, the well is crossed out. On a
bottom dock, `span = "wide"` holds a row of three, `"extra-wide"` a row
of five (three, and the first item's text label after them, when one
has a label).

**The panel** has a rail down its left side: the items' icons in a well,
the ones needing attention first, with a dot at their corner (red for
chat apps), and a name on hover. Passive items are left out unless
**Show hidden** (the eye at the rail's foot) is on; then they follow a
line, faint. Beside the rail is the selected item, when the panel opens
the one needing attention, else the one selected before, else the first:
its icon, name and tooltip, **Open**, and its menu with separators,
check marks, radio items, icons and shortcuts. A submenu replaces the
rows, with a row back out at the top. A plain entry closes the panel, as
a menu would; a check mark or radio item keeps it open to show its new
state. The app gets an activation token, so it can bring its window
forward.

**On an app**, the plugin finds the app's item: by the `item` option,
else by the item's `Id`, then its title (Electron apps' `Id` is
`chrome_status_icon_1`, their title the app's name), then the systemd
scope its process runs in (`app-<desktop-id>-….scope`), then the
process's name. Case and punctuation don't count. The tile then shows the
item's icon (its attention icon while it asks) in a disc on the app's,
the label its tooltip, and the hover popup **Open** and **Menu**. An item
needing attention lights the app's item. With `dedupe` (the default), an
item shown on its app's tile leaves the shelf.

## Another watcher

If another program owns `org.kde.StatusNotifierWatcher` (waybar, KDE's
kded, snixembed), the plugin hosts its items instead: it registers as a
host there (as `org.kde.StatusNotifierHost-wl-dock`), reads its list and
follows its signals, so the tray works either way. The label says
`Tray · hosted by waybar`. When that program stops, the plugin takes the
name, and the apps register their items with it again.

XEmbed tray icons (old X11 apps) need `xembedsniproxy` or `snixembed`
running alongside, with this plugin as the watcher.

## Messages

| Topic           | Does                                                                                                   |
| --------------- | ------------------------------------------------------------------------------------------------------ |
| `tray.toggle`   | Opens or closes the panel (`open`/`true`, `close`/`false`, or nothing to switch); an ask's reply is `open` or `closed` |
| `tray.open`     | `<id>`: opens the panel with that item selected, its menu shown                                        |
| `tray.activate` | `<id>`: activates the item (or opens its menu, for one that is only a menu)                            |
| `tray.list`     | An ask: `[{ id, title, status, category }]` as JSON                                                    |
| `tray.claim`    | From app placements: `{ id =, key =, app = }`, every 20 s, or `{ key =, gone = true }`                 |

An `<id>` is the item's `Id` (case ignored), else a part of its title.

## Options

| Option      | Default    | Meaning                                                                                        |
| ----------- | ---------- | ---------------------------------------------------------------------------------------------- |
| `order`     | —          | Ids in the order they show; the rest after them                                                |
| `rules`     | —          | By `Id` (or title): `{ ["nm-applet"] = { hide = true }, steam = { attention = false } }`       |
| `dedupe`    | `true`     | Items shown on an app's tile leave the shelf                                                   |
| `attention` | `true`     | Light the dock when an item needs attention                                                    |
| `color`     | `"accent"` | Attention color                                                                                |
| `item`      | —          | On an app: a pattern on the item's `Id` (a trailing `*` matches any rest), instead of matching |
| `persist`   | `false`    | Keep **Show hidden** in `$XDG_STATE_HOME/wl-dock/tray.json`                                    |
| `span`      | `"normal"` | `"wide"` or `"extra-wide"`: a longer shelf on a bottom dock. Side docks keep square tiles       |

In TOML, `rules` is a table of tables:

```toml
[plugin.tray.rules]
nm-applet = { hide = true }
steam = { attention = false }
```

## Not done

- Menus in the app's right-click menu: only the panel has them.
- `SecondaryActivate` (a middle click on an item) and `Scroll` (the wheel
  over one): the panel's rail is a scrolling list, which keeps the
  wheel, and nodes only hear the left button.
- `IconThemePath`: an icon named from the app's own folder isn't looked up
  there; the item's pixmap shows instead, as most apps that use one send
  both.
- `icon-data` in menus, `Activate(x, y)` with real coordinates (there are
  none: `0, 0`), and dragging items to reorder them (`order` instead).

