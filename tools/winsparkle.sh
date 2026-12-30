#!/bin/sh
# Gets WinSparkle, which updates Busmix on Windows, into target/winsparkle, unless it's there: the library and its
# licence.
set -eu
cd "$(dirname "$0")/.."
version=0.9.4
sum=6037df37fc263bd1650a1c4949681a9d40ffe991d01f35892a406cb5d103c976
[ ! -f "target/winsparkle/$version" ] || exit 0
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
curl --fail --silent --show-error --location --retry 3 --output "$work/winsparkle.zip" \
    "https://github.com/vslavik/winsparkle/releases/download/v$version/WinSparkle-$version.zip"
echo "$sum  $work/winsparkle.zip" | shasum -a 256 --check --quiet
mkdir "$work/winsparkle"
unzip -q -j "$work/winsparkle.zip" "WinSparkle-$version/x64/Release/WinSparkle.dll" "WinSparkle-$version/COPYING" \
    -d "$work/winsparkle"
touch "$work/winsparkle/$version"
mkdir -p target
rm -rf target/winsparkle
mv "$work/winsparkle" target/winsparkle
