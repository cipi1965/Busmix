#!/bin/sh
# Signs files in place, on the Windows computer SIGN_HOST: signtool only runs there. Without one, they stay unsigned.
#   SIGN_HOST=<ssh name> SIGN_SETTINGS=<file there, in the home folder: see sign.ps1> packages/windows/sign.sh <file>...
set -eu
[ -n "${SIGN_HOST:-}" ] || { echo "Not signed: $*" >&2; exit 0; }
: "${SIGN_SETTINGS:?says how to sign: see sign.ps1}"
here="$(cd "$(dirname "$0")" && pwd)"
place="busmix-sign-$$"
trap 'ssh "$SIGN_HOST" "Remove-Item -Recurse -Force \$HOME\\$place, \$HOME\\$place.ps1 -ErrorAction SilentlyContinue"' EXIT
ssh "$SIGN_HOST" "New-Item -ItemType Directory \$HOME\\$place | Out-Null"
scp -q "$here/sign.ps1" "$SIGN_HOST:$place.ps1"
# NSIS gives the uninstaller a name without .exe, which signtool doesn't know what to do with
n=0
for file in "$@"; do
    n=$((n + 1))
    case "$file" in *.dll) kind=dll ;; *) kind=exe ;; esac
    scp -q "$file" "$SIGN_HOST:$place/$n.$kind"
done
ssh "$SIGN_HOST" "powershell -NoProfile -ExecutionPolicy Bypass -File \$HOME\\$place.ps1 -Settings \"\$HOME\\$SIGN_SETTINGS\" -Folder \$HOME\\$place" >&2
n=0
for file in "$@"; do
    n=$((n + 1))
    case "$file" in *.dll) kind=dll ;; *) kind=exe ;; esac
    scp -q "$SIGN_HOST:$place/$n.$kind" "$file"
done
