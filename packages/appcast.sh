#!/bin/sh
# Makes the list of updates from which Busmix learns of this version, for the package in target/packages: appcast.xml on
# Macs, appcast-windows.xml on Windows. It has to be published with that package, as a release with the tag v<version>.
# The key is in the variable SPARKLE_KEY, or in this Mac's keychain.
#   packages/appcast.sh mac|windows
set -eu
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
out="${OUT:-target/packages}"
from="${FROM:-https://github.com/cipi1965/Busmix/releases/download/v$version}"
case "${1:-}" in
    mac) package="Busmix-$version.pkg" list=appcast.xml system=14.2 installer= style= ;;
    windows) package="Busmix-$version-setup.exe" list=appcast-windows.xml system=10.0.19041
        installer=' sparkle:installerArguments="/UPDATE"'
        # as in the rest of WinSparkle's window, which leaves the font to the browser. Sparkle sets its own
        style='<style>body { font: 9pt/1.4 "Segoe UI", sans-serif; color: #1a1a1a; margin: 10px 14px }
ul { margin: 0; padding-left: 14px } li { margin-bottom: 6px }</style>
' ;;
    *) echo "For which: mac or windows?" >&2; exit 2 ;;
esac
tools/sparkle.sh
sign() {
    if [ -n "${SPARKLE_KEY:-}" ]; then
        printf %s "$SPARKLE_KEY" | target/sparkle/bin/sign_update --ed-key-file - "$@"
    else
        target/sparkle/bin/sign_update --account busmix "$@"
    fi
}
# what's new: the commits since the version before
before=$(git describe --tags --abbrev=0 --match 'v*' --exclude "v$version" 2>/dev/null || true)
news=$(git log --reverse --format=%s "${before:+$before..}HEAD" | sed 's/&/\&amp;/g; s/</\&lt;/g; s/>/\&gt;/g; s|.*|<li>&</li>|')
signature=$(sign -p "$out/$package")
cat > "$out/$list" <<END
<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0" xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle">
    <channel>
        <title>Busmix</title>
        <sparkle:bundleIdentifier>dev.busmix.app</sparkle:bundleIdentifier>
        <item>
            <title>Busmix $version</title>
            <pubDate>$(LC_ALL=C date -u '+%a, %d %b %Y %H:%M:%S +0000')</pubDate>
            <sparkle:version>$version</sparkle:version>
            <sparkle:shortVersionString>$version</sparkle:shortVersionString>
            <sparkle:minimumSystemVersion>$system</sparkle:minimumSystemVersion>
            <sparkle:fullReleaseNotesLink>https://github.com/cipi1965/Busmix/releases</sparkle:fullReleaseNotesLink>
            <description><![CDATA[$style<ul>
$news
</ul>]]></description>
            <enclosure url="$from/$package" length="$(stat -f %z "$out/$package")"
                type="application/octet-stream" sparkle:edSignature="$signature"$installer/>
        </item>
    </channel>
</rss>
END
# WinSparkle checks only the installer's signature
if [ "$1" = mac ]; then
    sign "$out/$list"
    sign --verify "$out/$list"
fi
echo "$out/$list"
