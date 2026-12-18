#!/usr/bin/env bash
# Writes latest.json, what the app checks for a newer version, and its
# signature latest.json.sig, beside a release's archives in <dist>:
#
#   script/update-manifest.sh dist 1.2.3
#
# The app downloads releases/latest/download/latest.json, so the newest
# release that is not a prerelease is the one offered. Each platform's
# archive holds one directory, the app; the app checks its SHA-256 and size
# before replacing itself.
#
# The signature is Ed25519 over "nsh-updater-manifest\0" and the manifest's
# bytes, as nsh-updater checks it against nsh.json's updater.publicKey. The
# secret key (base64 of its 32-byte seed) comes from UPDATER_SIGNING_KEY.
set -euo pipefail

dist=${1:?usage: script/update-manifest.sh <dist> <version>}
version=${2:?usage: script/update-manifest.sh <dist> <version>}
: "${UPDATER_SIGNING_KEY:?UPDATER_SIGNING_KEY is not set: the manifest must be signed}"
repo=$(cd "$(dirname "$0")/.." && pwd)
id=$(jq -r .id "$repo/nsh.json")

# nsh-updater's platform names, then the archive the release names for each.
platforms=(
    "macos-aarch64 RevDelta-$version-macos-arm64.zip"
    "linux-x86_64 RevDelta-$version-linux-x86_64.tar.gz"
    "windows-x86_64 RevDelta-$version-windows-x86_64.zip"
)

assets='{}'
for entry in "${platforms[@]}"; do
    read -r platform archive <<<"$entry"
    if [[ ! -f "$dist/$archive" ]]; then
        echo "::error::$dist/$archive is missing: the $platform build did not make it"
        exit 1
    fi
    sha256=$(sha256sum "$dist/$archive" | cut -d' ' -f1)
    size=$(stat -c %s "$dist/$archive")
    assets=$(jq -c --arg p "$platform" --arg url "$archive" --arg sha "$sha256" --argjson size "$size" \
        '. + {($p): {url: $url, sha256: $sha, size: $size}}' <<<"$assets")
done

jq -n --arg id "$id" --arg version "$version" --argjson platforms "$assets" \
    '{id: $id, version: $version, platforms: $platforms}' >"$dist/latest.json"

scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
# The seed as a PKCS#8 key: the fixed DER header of an Ed25519 key, then it.
{
    printf '\x30\x2e\x02\x01\x00\x30\x05\x06\x03\x2b\x65\x70\x04\x22\x04\x20'
    tr -d '[:space:]' <<<"$UPDATER_SIGNING_KEY" | base64 -d
} >"$scratch/key.der"
{
    printf 'nsh-updater-manifest\0'
    cat "$dist/latest.json"
} >"$scratch/framed"
openssl pkeyutl -sign -rawin -inkey "$scratch/key.der" -keyform DER -in "$scratch/framed" \
    | base64 -w0 >"$dist/latest.json.sig"

# The key that signed it must be the one the app trusts.
public=$(openssl pkey -inform DER -in "$scratch/key.der" -pubout -outform DER | tail -c 32 | base64 -w0)
if [[ "$public" != "$(jq -r .updater.publicKey "$repo/nsh.json")" ]]; then
    echo "::error::UPDATER_SIGNING_KEY is not the key of nsh.json's updater.publicKey"
    exit 1
fi
echo "latest.json: $version for ${#platforms[@]} platforms, signed"
