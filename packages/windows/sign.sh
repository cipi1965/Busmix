#!/bin/sh
# Signs files in place, with Azure Artifact Signing. Without one of these, they stay unsigned.
# On the Windows computer SIGN_HOST, with signtool, which only runs there:
#   SIGN_HOST=<ssh name> SIGN_SETTINGS=<file there, in the home folder: see sign.ps1> packages/windows/sign.sh <file>...
# Or here, with jsign: AZURE_TENANT_ID, AZURE_CLIENT_ID, AZURE_CLIENT_SECRET, WIN_SIGN_ENDPOINT, WIN_SIGN_ACCOUNT and
# WIN_SIGN_PROFILE in the environment.
set -eu
if [ -n "${AZURE_CLIENT_SECRET:-}" ]; then
    # through stdin and the environment, where other programs don't see them
    JSIGN_TOKEN=$(printf 'data-urlencode = "%s"\n' "grant_type=client_credentials" "client_id=$AZURE_CLIENT_ID" \
        "client_secret=$AZURE_CLIENT_SECRET" "scope=https://codesigning.azure.net/.default" |
        curl --fail --silent --show-error --config - "https://login.microsoftonline.com/$AZURE_TENANT_ID/oauth2/v2.0/token" |
        python3 -c 'import json, sys; print(json.load(sys.stdin)["access_token"])')
    export JSIGN_TOKEN
    # certificates last for three days: the time stamp keeps the signatures valid
    jsign --storetype TRUSTEDSIGNING --keystore "${WIN_SIGN_ENDPOINT#https://}" --storepass env:JSIGN_TOKEN \
        --alias "$WIN_SIGN_ACCOUNT/$WIN_SIGN_PROFILE" --alg SHA-256 \
        --tsaurl http://timestamp.acs.microsoft.com --tsmode RFC3161 "$@" >&2
    exit
fi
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
