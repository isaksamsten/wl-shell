# Weather plugin for wl-dock and wl-wallpaper

Shows the weather as a card with the sky behind it. The card shows clear
blue, overcast grey, a starry night, a sunset or a snowy field, with the
weather drawn over it: a sun whose rays turn, drifting clouds, falling
rain or snow, lightning. Text on the card is the temperature, what the
weather is, today's high and low, and a few days ahead. Swipe the card
(drag it, swipe sideways on a touchpad, or turn the wheel over it) for
the next 12 hours, the temperature over the next day with the rain under
it, and the wind; dots under it say which card shows. The backdrop
follows the weather and the time of day at the place, including dawn and
dusk. Forecasts come from [Open-Meteo](https://open-meteo.com), which is
free and needs no account or key. The plugin comes with wl-shell, and
does nothing until you add it to your config.

- **On the dock**, the tile is a small sky with the weather and the
  temperature, the label says `3° Clear · Stockholm`, and a click opens
  the card.
- **On the desktop** (wl-wallpaper), it is the card.

## Install

wl-shell's packages install this plugin to `/usr/share/wl-shell/plugins/`,
so with them you only need the config below. From a checkout without
packages, copy it to the folder both programs look in:

```sh
mkdir -p ~/.config/wl-shell/plugins
cp -ri plugins/weather ~/.config/wl-shell/plugins/
```

It needs `curl`.

For the dock, add a widget table to `~/.config/wl-dock/config.toml`,
then pin it:

```toml
[widget.weather]
name = "Weather"
location = "Stockholm"
```

```sh
wl-dock pin @weather
```

For the desktop, add a placement to `~/.config/wl-wallpaper/config.toml`:

```toml
[desktop.weather]
anchor = "top-left"
location = "Stockholm"
dim = 0.15                     # A soft shadow under the card
```

To give both the same options, put them in a `[plugin.weather]` table in
each config.

## Options

| Option                   | Default  | Meaning                                                                                                                      |
| ------------------------ | -------- | ---------------------------------------------------------------------------------------------------------------------------- |
| `location`               | `"auto"` | A place name (`"Paris"`, or `"Paris, US"` to pick by country or region), or `"auto"`: where your IP address is, from ipinfo.io |
| `latitude`, `longitude`  | —        | This place exactly; nothing is looked up. Name it with `title`                                                               |
| `title`                  | the place's name | The name on the card                                                                                                 |
| `units`                  | `"auto"` | `"metric"` (°C) or `"imperial"` (°F); `"auto"` is imperial in a US, Liberian or Burmese locale                              |
| `days`                   | `4`      | Days ahead under the card, 0–7                                                                                               |
| `cards`                  | all      | The cards to swipe between, in order: `"now"`, `"hourly"`, `"temperature"`, `"wind"`. One card: no swiping           |
| `wind`                   | `"auto"` | Wind speed in `"m/s"`, `"km/h"`, `"mph"` or `"kn"`; `"auto"` is mph with imperial units, else km/h                         |
| `interval`               | `20`     | Minutes between updates (at least 10)                                                                                        |
| `animate`                | `true`   | Rain falls, snow drifts, clouds move, the sun turns. Off with `[widgets] animations = false` too                            |
| `size`                   | `320`    | Desktop: the card's width in pixels; everything scales with it                                                               |
| `face`                   | standalone: on; app: off | Draw the sky as the tile's icon                                                                              |

## Notes

- Forecasts are cached in `$XDG_CACHE_HOME/wl-shell/weather/`. The dock
  and the desktop share them, so they don't both ask Open-Meteo, and after
  a restart the last forecast shows at once. When there is no network the
  card keeps showing the last forecast, and the plugin tries again after
  1 minute, then 2, 4… up to `interval`.
- `location = "auto"` sends your IP address to ipinfo.io once, when the
  plugin starts. Set `location`, or `latitude` and `longitude`, to avoid
  that.
- Dawn and dusk are the 45 minutes either side of sunrise and sunset at
  the place.
- To try out the looks offline, `file` reads a forecast as Open-Meteo
  returns it from a JSON file, instead of asking for one.
  `cargo test -p wl-dock --test weather` with `WEATHER_PREVIEW=<folder>`
  writes every kind of sky there as PNGs.

