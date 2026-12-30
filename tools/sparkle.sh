#!/bin/sh
# Gets Sparkle, which updates the Mac app, into target/sparkle, unless it's there: the framework, its licence, and the
# tools that sign updates.
set -eu
cd "$(dirname "$0")/.."
version=2.11.2
sum=5bf1bedbee125ed4de7fa2499969976ba5bd8e2a5bd0c2e3a6ad8757178ac528
[ ! -f "target/sparkle/$version" ] || exit 0
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
curl --fail --silent --show-error --location --retry 3 --output "$work/sparkle.tar.xz" \
    "https://github.com/sparkle-project/Sparkle/releases/download/$version/Sparkle-$version.tar.xz"
echo "$sum  $work/sparkle.tar.xz" | shasum -a 256 --check --quiet
mkdir "$work/sparkle"
tar -xf "$work/sparkle.tar.xz" -C "$work/sparkle" ./Sparkle.framework ./LICENSE ./bin
touch "$work/sparkle/$version"
mkdir -p target
rm -rf target/sparkle
mv "$work/sparkle" target/sparkle
