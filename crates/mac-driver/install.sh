#!/bin/sh
# Installs or removes the virtual devices. All sound on the Mac stops for a second or two.
#   sudo ./install.sh
#   sudo ./install.sh remove
set -eu
here="$(cd "$(dirname "$0")" && pwd)"
installed=/Library/Audio/Plug-Ins/HAL/Busmix.driver
[ "$(id -u)" = 0 ] || { echo "Run this with sudo" >&2; exit 1; }
if [ "${1:-}" = remove ]; then
    rm -rf "$installed"
else
    built="$here/../../target/Busmix.driver"
    [ -d "$built" ] || { echo "Run build.sh first (without sudo)" >&2; exit 1; }
    rm -rf "$installed"
    cp -R "$built" "$installed"
    chown -R root:wheel "$installed"
fi
killall coreaudiod
echo "Done. Core Audio is restarting."
