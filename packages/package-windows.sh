#!/bin/sh
# Makes target/packages/Busmix-<version>-setup.exe on the Mac, with NSIS. Installs nothing.
#   SIGN_HOST=<ssh name of a Windows computer> SIGN_SETTINGS=<file there> packages/package-windows.sh
# signs there: see windows/sign.ps1. Without these, nothing is signed.
set -eu
. "$(dirname "$0")/common.sh"
export REMAP="$REMAP -C link-arg=/PDBALTPATH:%_PDB%"
# the official installer, which has to be the one this was tried with
usbip=0.9.8.1
usbip_setup="${CACHE:-$HOME/Library/Caches/busmix}/USBip-$usbip-x64.exe"
if [ ! -f "$usbip_setup" ]; then
    mkdir -p "$(dirname "$usbip_setup")"
    curl --fail --silent --location --output "$usbip_setup.new" \
        "https://github.com/vadimgrn/usbip-win2/releases/download/v.$usbip/USBip-$usbip-x64.exe"
    mv "$usbip_setup.new" "$usbip_setup"
fi
echo "38cad6d4432b52d5bb9409d9ad03b72fdffc4ada4cd3a48fbeca1a2752a8518a  $usbip_setup" | shasum -a 256 --check --quiet
./build-windows.sh build --quiet --release -p busmix -p busmix-ui -p busmix-plugin-host -p busmix-asio-driver
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
for file in busmix-ui.exe busmix.exe busmix-plugins.exe busmix_asio.dll; do
    cp "$CARGO_TARGET_DIR/x86_64-pc-windows-msvc/release/$file" "$work/"
done
no_paths "$work"/*
tools/winsparkle.sh
cp target/winsparkle/WinSparkle.dll "$work/"
packages/windows/sign.sh "$work"/*.exe "$work"/*.dll
cp LICENSE "$work/LICENSE.txt"
cp packages/windows/usbip-win2-LICENSE.txt "$work/"
tools/licences.py x86_64-pc-windows-msvc "$work/Libraries.txt"
{
    printf '\n%s\n\nWinSparkle\n\n' "--------------------------------------------------------------------------------"
    cat target/winsparkle/COPYING
} >> "$work/Libraries.txt"
cp crates/ui/app/icon.ico "$work/busmix.ico"
setup="$out/Busmix-$version-setup.exe"
makensis -V2 -WX -NOCD "-DVERSION=$version" "-DFILES=$work" "-DOUT=$setup" "-DUSBIP_SETUP=$usbip_setup" "-DUSBIP_VERSION=$usbip" "-DSIGN=$PWD/packages/windows/sign.sh" \
    packages/windows/busmix.nsi
packages/windows/sign.sh "$setup"
echo "$setup"
