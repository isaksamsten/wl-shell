#!/usr/bin/env bash
# Builds the Debian packages into target/debian/, all at one version
# (packaging/version.sh):
#
#   wl-dock, wl-wallpaper, wl-depth, wl-expose, wl-switcher, wl-note
#       one per program, by cargo-deb (each crate's [package.metadata.deb]);
#       their library dependencies found by dpkg-shlibdeps; wl-wallpaper
#       recommends wl-depth, whose model isn't packaged (the user
#       downloads it with `wl-depth fetch-model`)
#   wl-shell-plugins (all)
#       plugins/ in /usr/share/wl-shell/plugins, where the programs look
#       last; wl-dock and wl-wallpaper recommend it
#   wl-shell (all)
#       every one of the above, at this version
#
# Needs cargo-deb (`cargo install cargo-deb`) and dpkg-dev.
#
#   packaging/build-debs.sh            everything
#   packaging/build-debs.sh wl-dock    the named packages only
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

apps=(wl-dock wl-wallpaper wl-depth wl-expose wl-switcher wl-note)
all=("${apps[@]}" wl-shell-plugins wl-shell)
want=("$@")
[ ${#want[@]} -gt 0 ] || want=("${all[@]}")
for p in "${want[@]}"; do
    [[ " ${all[*]} " == *" $p "* ]] || { echo "unknown package: $p (one of: ${all[*]})" >&2; exit 2; }
done
wanted() { [[ " ${want[*]} " == *" $1 "* ]]; }

version=$(packaging/version.sh)
export WL_SHELL_VERSION=$version
out=target/debian
mkdir -p "$out"
maintainer="Isak Samsten <isak@samsten.se>"
homepage="https://github.com/isaksamsten/wl-shell"
echo "wl-shell $version"

# The programs.
build=()
for app in "${apps[@]}"; do
    wanted "$app" && build+=(-p "$app")
done
if [ ${#build[@]} -gt 0 ]; then
    command -v cargo-deb >/dev/null || cargo deb --version >/dev/null 2>&1 || {
        echo "needs cargo-deb: cargo install cargo-deb" >&2
        exit 1
    }
    cargo build --release --locked "${build[@]}"
    for app in "${apps[@]}"; do
        wanted "$app" || continue
        cargo deb --no-build -p "$app" --deb-version "$version" --output "$out/" >/dev/null
    done
fi

# A package of files only: arch_all <name> <staging dir> <control fields…>
arch_all() {
    local name=$1 dir=$2
    shift 2
    install -d "$dir/DEBIAN" "$dir/usr/share/doc/$name"
    cat >"$dir/usr/share/doc/$name/copyright" <<EOF
Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/
Upstream-Name: wl-shell
Source: $homepage

Files: *
Copyright: Isak Samsten
License: MIT
EOF
    find "$dir" -type d -exec chmod 755 {} +
    find "$dir" -type f -exec chmod 644 {} +
    {
        echo "Package: $name"
        echo "Version: $version"
        echo "Architecture: all"
        echo "Maintainer: $maintainer"
        echo "Installed-Size: $(du -sk --exclude=DEBIAN "$dir" | cut -f1)"
        echo "Section: x11"
        echo "Priority: optional"
        echo "Homepage: $homepage"
        printf '%s\n' "$@"
    } >"$dir/DEBIAN/control"
    dpkg-deb --root-owner-group -Zxz --build "$dir" "$out/${name}_${version}_all.deb"
}

staging=$(mktemp -d)
trap 'rm -rf "$staging"' EXIT

if wanted wl-shell-plugins; then
    dir=$staging/wl-shell-plugins
    install -d "$dir/usr/share/wl-shell"
    cp -r plugins "$dir/usr/share/wl-shell/plugins"
    arch_all wl-shell-plugins "$dir" \
        "Enhances: wl-dock, wl-wallpaper" \
        "Description: Lua plugins for wl-dock and wl-wallpaper" \
        " The plugins wl-shell's programs find in /usr/share/wl-shell/plugins:" \
        " a clock, a calendar and a media player for the dock and the desktop," \
        " notifications, the launcher's calculator and converter, OSDs, and more," \
        " with the modules they share. A plugin of the same name in" \
        " ~/.config/wl-shell/plugins, or next to a program's config, replaces one."
fi

if wanted wl-shell; then
    deps=()
    for p in "${apps[@]}" wl-shell-plugins; do
        deps+=("$p (= $version)")
    done
    arch_all wl-shell "$staging/wl-shell" \
        "Depends: $(IFS=,; echo "${deps[*]}" | sed 's/,/, /g')" \
        "Description: Wayland shell utilities (all of them)" \
        " Installs every wl-shell program: wl-dock, wl-wallpaper, wl-depth," \
        " wl-expose, wl-switcher and wl-note, with the plugins."
fi

ls -1 "$out"/*"_${version}_"*.deb

