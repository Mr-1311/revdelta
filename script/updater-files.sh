#!/usr/bin/env bash
# Writes the files NSH's updater looks for inside an installed app into
# <dir>, the app's `nsh` directory (RevDelta.app/Contents/Resources/nsh on
# macOS, beside the executable elsewhere):
#
#   <dir>/app.json                  the app's id and version
#   <dir>/assets/nsh-updater.json   where updates come from (nsh.json's
#                                   "updater"), and the version running
#
# An app without them (a cargo run, a test) checks for nothing. The bytes
# matter: the updater replaces only an app whose nsh-updater.json is the
# one it read, so every build writes it here, the same way.
#
#   script/updater-files.sh dist/RevDelta.app/Contents/Resources/nsh
set -euo pipefail

dir=${1:?usage: script/updater-files.sh <dir>}
repo=$(cd "$(dirname "$0")/.." && pwd)

# A Windows checkout may end lines with CRLF: no \r in the version, or the
# updater cannot read it.
version=$(sed -n 's/^version = "\([^"]*\)".*/\1/p' "$repo/Cargo.toml" | head -1 | tr -d '\r')
: "${version:?no version in Cargo.toml}"
mkdir -p "$dir/assets"
jq -c --arg version "$version" '{id, name, version: $version}' "$repo/nsh.json" >"$dir/app.json"
jq -c --arg version "$version" '{id, version: $version, name} + .updater' "$repo/nsh.json" \
    >"$dir/assets/nsh-updater.json"
