#!/bin/sh
# Builds target/Busmix.app for this kind of Mac. Installs nothing.
#   SIGN="Apple Development: ..." ./build.sh    signs with a certificate instead of ad hoc. macOS then remembers the
#                                               permissions from one build to the next.
set -eu
cd "$(dirname "$0")/../../.."
export MACOSX_DEPLOYMENT_TARGET=14.2
targets="${CARGO_TARGET_DIR:-target}"
cargo build --quiet --release -p busmix-ui
app=target/Busmix.app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp crates/ui/app/Info.plist "$app/Contents/"
cp "$targets/release/busmix-ui" "$app/Contents/MacOS/Busmix"
strip -x "$app/Contents/MacOS/Busmix"
icons=$(mktemp -d)
trap 'rm -rf "$icons"' EXIT
mkdir "$icons/Busmix.iconset"
for size in 16 32 128 256 512; do
    double=$((size * 2))
    sips -z $size $size crates/ui/app/icon.png --out "$icons/Busmix.iconset/icon_${size}x$size.png" >/dev/null
    sips -z $double $double crates/ui/app/icon.png --out "$icons/Busmix.iconset/icon_${size}x$size@2x.png" >/dev/null
done
iconutil -c icns "$icons/Busmix.iconset" -o "$app/Contents/Resources/Busmix.icns"
codesign --force --options runtime --entitlements crates/ui/app/entitlements.plist --sign "${SIGN:--}" "$app"
codesign --verify --strict "$app"
echo "$app"
