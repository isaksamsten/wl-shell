Wayland shell utilities:

- [`wl-expose`](apps/wl-expose): a window overview (exposé)
- [`wl-switcher`](apps/wl-switcher): an application and window switcher
- [`wl-dock`](apps/wl-dock): a dock and launcher in one
- [`wl-note`](apps/wl-note): sticky notes along the screen edge that follow the
  focused app
- [`wl-wallpaper`](apps/wl-wallpaper): a wallpaper daemon that follows the
  desktop's dark and light scheme with a crossfade
- [`wl-depth`](apps/wl-depth): makes depth maps of wallpapers, so wl-wallpaper's
  widgets can go behind what is near in them

## Debian packages

```sh
cargo install cargo-deb      # once
packaging/build-debs.sh      # or name some: packaging/build-debs.sh wl-dock wl-shell-plugins
sudo apt install ./target/debian/*.deb
```

To release: set `version` in `Cargo.toml`'s `[workspace.package]`, commit, and
tag `v<version>`.

## From source

```sh
cargo install --path apps/wl-expose
cargo install --path apps/wl-switcher
cargo install --path apps/wl-dock
cargo install --path apps/wl-note
cargo install --path apps/wl-wallpaper
cargo install --path apps/wl-depth       # optional
```

Programs installed this way find plugins in `~/.config/wl-shell/plugins`
(copy the ones you want from `plugins/`), or along `$WL_SHELL_PLUGIN_PATH`.
