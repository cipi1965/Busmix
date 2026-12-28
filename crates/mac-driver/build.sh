#!/bin/sh
# Builds target/Busmix.driver for Apple and Intel Macs. Installs nothing: see install.sh.
#   SIGN="Developer ID Application: ..." ./build.sh    signs with a certificate instead of ad hoc
set -eu
cd "$(dirname "$0")/../.."
export MACOSX_DEPLOYMENT_TARGET=14.2
library=libbusmix_mac_driver.dylib libraries="" targets="${CARGO_TARGET_DIR:-target}"
for target in aarch64-apple-darwin x86_64-apple-darwin; do
    if rustup target list --installed | grep -qx "$target"; then
        cargo build --quiet --release -p busmix-mac-driver --target "$target"
        libraries="$libraries $targets/$target/release/$library"
    else
        echo "Skipping $target: run 'rustup target add $target' to include it" >&2
    fi
done
bundle=target/Busmix.driver
rm -rf "$bundle"
mkdir -p "$bundle/Contents/MacOS"
cp crates/mac-driver/Info.plist "$bundle/Contents/"
# shellcheck disable=SC2086
lipo -create $libraries -output "$bundle/Contents/MacOS/Busmix"
strip -x "$bundle/Contents/MacOS/Busmix"
install_name_tool -id @rpath/Busmix "$bundle/Contents/MacOS/Busmix" 2>/dev/null
codesign --force --options runtime --sign "${SIGN:--}" "$bundle"
codesign --verify --strict "$bundle"
echo "$bundle"
