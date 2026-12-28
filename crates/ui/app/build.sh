#!/bin/sh
# Builds target/Busmix.app for this kind of Mac, or with UNIVERSAL=1 for Apple and Intel Macs. Installs nothing.
#   SIGN="Apple Development: ..." ./build.sh    signs with a certificate instead of ad hoc. macOS then remembers the
#                                               permissions from one build to the next.
set -eu
cd "$(dirname "$0")/../../.."
export MACOSX_DEPLOYMENT_TARGET=14.2
targets="${CARGO_TARGET_DIR:-target}"
host=$(rustc -vV | sed -n 's/^host: //p')
kinds=$host
[ -z "${UNIVERSAL:-}" ] || kinds="aarch64-apple-darwin x86_64-apple-darwin"
for kind in $kinds; do
    # without UNIVERSAL, in the usual place
    [ -z "${UNIVERSAL:-}" ] || export CARGO_BUILD_TARGET="$kind"
    cargo build --quiet --release -p busmix-ui -p busmix-plugin-host
done
app=target/Busmix.app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp crates/ui/app/Info.plist "$app/Contents/"
for program in busmix-ui busmix-plugins; do
    if [ -n "${UNIVERSAL:-}" ]; then
        lipo -create "$targets"/*-apple-darwin/release/$program -output "$app/Contents/MacOS/$program"
    else
        cp "$targets/release/$program" "$app/Contents/MacOS/"
    fi
done
mv "$app/Contents/MacOS/busmix-ui" "$app/Contents/MacOS/Busmix"
strip -x "$app/Contents/MacOS/Busmix" "$app/Contents/MacOS/busmix-plugins"
cp LICENSE "$app/Contents/Resources/"
tools/licences.py "$host" "$app/Contents/Resources/Libraries.txt"
icons=$(mktemp -d)
trap 'rm -rf "$icons"' EXIT
mkdir "$icons/Busmix.iconset"
for size in 16 32 128 256 512; do
    double=$((size * 2))
    sips -z $size $size crates/ui/app/icon.png --out "$icons/Busmix.iconset/icon_${size}x$size.png" >/dev/null
    sips -z $double $double crates/ui/app/icon.png --out "$icons/Busmix.iconset/icon_${size}x$size@2x.png" >/dev/null
done
iconutil -c icns "$icons/Busmix.iconset" -o "$app/Contents/Resources/Busmix.icns"
# only this one may load other companies' code
codesign --force --options runtime --identifier dev.busmix.plugins --entitlements crates/ui/app/plugins.plist \
    --sign "${SIGN:--}" "$app/Contents/MacOS/busmix-plugins"
codesign --force --options runtime --entitlements crates/ui/app/entitlements.plist --sign "${SIGN:--}" "$app"
codesign --verify --strict "$app"
echo "$app"
