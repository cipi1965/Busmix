#!/bin/sh
# Makes target/packages/Busmix-<version>.pkg, with the app and the virtual devices' driver for Apple and Intel Macs, and
# Busmix-<version>-uninstall.pkg. Installs nothing.
#   SIGN="Developer ID Application: ..." SIGN_PACKAGE="Developer ID Installer: ..." NOTARY=<notarytool profile> \
#       packages/package-mac.sh
# With NOTARY, both are uploaded to Apple, which has to check them before other Macs open them.
set -eu
. "$(dirname "$0")/common.sh"
export RUSTFLAGS="$REMAP" UNIVERSAL=1 SIGN="${SIGN:--}"
crates/ui/app/build.sh
crates/mac-driver/build.sh
no_paths target/Busmix.app/Contents/MacOS/* target/Busmix.driver/Contents/MacOS/*

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
# <name> <place> <bundle>
component() {
    mkdir -p "$work/$1"
    ditto "$3" "$work/$1/$(basename "$3")"
    pkgbuild --quiet --analyze --root "$work/$1" "$work/$1.plist"
    # always to the same place and also over a newer one, not to wherever a copy is
    plutil -replace 0.BundleIsRelocatable -bool NO "$work/$1.plist"
    plutil -replace 0.BundleIsVersionChecked -bool NO "$work/$1.plist"
    [ ! -d "packages/mac/$1" ] || set -- "$@" --scripts "packages/mac/$1"
    name=$1 place=$2
    shift 3
    pkgbuild --quiet --root "$work/$name" --component-plist "$work/$name.plist" --install-location "$place" \
        --identifier "dev.busmix.pkg.$name" --version "$version" "$@" "$work/$name.pkg"
}
component app /Applications target/Busmix.app
component driver /Library/Audio/Plug-Ins/HAL target/Busmix.driver
pkgbuild --quiet --nopayload --scripts packages/mac/uninstall --identifier dev.busmix.pkg.uninstall --version "$version" \
    "$work/uninstall.pkg"

# <distribution> <package>
product() {
    sed "s/VERSION/$version/g" "packages/mac/$1.xml" > "$work/$1.xml"
    productbuild --quiet --distribution "$work/$1.xml" --package-path "$work" \
        ${SIGN_PACKAGE:+--sign "$SIGN_PACKAGE" --timestamp} "$2"
    if [ -n "${NOTARY:-}" ]; then
        xcrun notarytool submit "$2" --keychain-profile "$NOTARY" --wait
        xcrun stapler staple "$2"
        spctl --assess --verbose --type install "$2"
    fi
    echo "$2"
}
product install "$out/Busmix-$version.pkg"
product remove "$out/Busmix-$version-uninstall.pkg"
