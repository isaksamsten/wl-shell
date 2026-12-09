#!/bin/sh
# Prints this checkout's version, for the packages and `--version`
# (`WL_SHELL_VERSION`), from git:
#
#   at tag v0.2.0                     0.2.0
#   at tag v0.2.0-rc1                 0.2.0~rc1      (before 0.2.0)
#   12 commits after v0.2.0           0.2.0+12.g6c0c63c
#   no tag yet, Cargo.toml says 0.1.0 0.1.0~git45.g6c0c63c  (before 0.1.0)
#
# with `.dirty` after it when the tree has uncommitted changes. Each sorts
# after the ones before it in dpkg's order, so packages upgrade in step
# with the history. A release: set `version` in Cargo.toml's
# [workspace.package], commit, and tag `v<version>`.
set -eu
cd "$(dirname "$0")/.."

cargo_version=$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version *= *"\(.*\)"/\1/p' Cargo.toml)
sha=$(git rev-parse --short=7 HEAD)

if desc=$(git describe --tags --long --match 'v[0-9]*' 2>/dev/null); then
    # v0.2.0-12-g6c0c63c (the tag itself may have dashes: v0.2.0-rc1-0-g…)
    rest=${desc%-g*}
    commits=${rest##*-}
    tag=${rest%-*}
    # A dash would start a Debian revision; a pre-release sorts first.
    base=$(printf '%s' "${tag#v}" | tr - '~')
    if [ "$commits" = 0 ]; then
        version=$base
        if [ "${tag#v}" != "$cargo_version" ]; then
            echo "version.sh: tag $tag, but Cargo.toml says $cargo_version" >&2
        fi
    else
        version="$base+$commits.g$sha"
    fi
else
    version="$cargo_version~git$(git rev-list --count HEAD).g$sha"
fi

git update-index -q --refresh >/dev/null 2>&1 || true
if ! git diff-index --quiet HEAD --; then
    version="$version.dirty"
fi

printf '%s\n' "$version"

