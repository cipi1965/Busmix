#!/bin/sh
# Makes target/packages/Busmix-<version>-source.tar.gz of what's committed, with the sources of all libraries: who gets the
# programs has a right to them (GPLv3). It builds without a network.
set -eu
. "$(dirname "$0")/common.sh"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
folder="$work/Busmix-$version"
mkdir "$folder"
git archive HEAD | tar x -C "$folder"
mkdir -p "$folder/.cargo"
(cd "$folder" && cargo vendor --quiet --locked vendor > .cargo/config.toml)
tar -czf "$out/Busmix-$version-source.tar.gz" -C "$work" "Busmix-$version"
echo "$out/Busmix-$version-source.tar.gz"
