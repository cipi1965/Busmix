#!/bin/sh
# Builds target/Busmix.app for this kind of Mac. Installs nothing.
#   SIGN="Apple Development: ..." ./build.sh    signs with a certificate instead of ad hoc. macOS then remembers the
#                                               permissions from one build to the next.
set -eu
cd "$(dirname "$0")/../../.."
export MACOSX_DEPLOYMENT_TARGET=14.2
targets="${CARGO_TARGET_DIR:-target}"
cargo build --quiet --release -p busmix-ui -p busmix-plugin-host
app=target/Busmix.app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp crates/ui/app/Info.plist "$app/Contents/"
cp "$targets/release/busmix-ui" "$app/Contents/MacOS/Busmix"
cp "$targets/release/busmix-plugins" "$app/Contents/MacOS/"
strip -x "$app/Contents/MacOS/Busmix" "$app/Contents/MacOS/busmix-plugins"
cp LICENSE "$app/Contents/Resources/"
tools/licences.py "$(rustc -vV | sed -n 's/^host: //p')" "$app/Contents/Resources/Libraries.txt"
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
