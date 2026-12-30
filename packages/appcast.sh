#!/bin/sh
# Makes target/packages/appcast.xml, from which Busmix on Macs learns of this version, for the package that's there. Both
# have to be published as a release with the tag v<version>. The key is in the variable SPARKLE_KEY, or in this Mac's
# keychain.
#   packages/appcast.sh
set -eu
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
out="${OUT:-target/packages}"
from="${FROM:-https://github.com/cipi1965/Busmix/releases/download/v$version}"
package="$out/Busmix-$version.pkg"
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
signature=$(sign -p "$package")
cat > "$out/appcast.xml" <<END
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
            <sparkle:minimumSystemVersion>14.2</sparkle:minimumSystemVersion>
            <sparkle:fullReleaseNotesLink>https://github.com/cipi1965/Busmix/releases</sparkle:fullReleaseNotesLink>
            <description><![CDATA[<ul>
$news
</ul>]]></description>
            <enclosure url="$from/Busmix-$version.pkg" length="$(stat -f %z "$package")"
                type="application/octet-stream" sparkle:edSignature="$signature"/>
        </item>
    </channel>
</rss>
END
sign "$out/appcast.xml"
sign --verify "$out/appcast.xml"
echo "$out/appcast.xml"
