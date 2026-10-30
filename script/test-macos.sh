#!/usr/bin/env bash
# Runs the window's tests on the macOS host: `cargo test` first, then
# App.test.tsx with `nsh test --target macos`, on a small repository made
# here and a store of its own (the user's project list stays untouched).
#
#   script/test-macos.sh [extra nsh test flags]
set -euo pipefail

cd "$(dirname "$0")/.."
command -v nsh >/dev/null || {
	echo "nsh is missing: curl -fsSL https://nsh.dev/install.sh | sh" >&2
	exit 1
}

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
repo="$work/project"
mkdir -p "$repo"
git -C "$repo" init -q -b main
git -C "$repo" config user.name "RevDelta Tests"
git -C "$repo" config user.email "tests@revdelta.invalid"
printf 'one\n' > "$repo/a.txt"
git -C "$repo" add -A && git -C "$repo" commit -q -m "first commit"
printf 'two\n' > "$repo/a.txt"
git -C "$repo" commit -q -am "second commit"
git -C "$repo" tag v0.0.1
git -C "$repo" branch side
printf 'three\n' > "$repo/a.txt"
printf 'say hello\n' > "$repo/notes.md"

export REVDELTA_PROJECT="$repo"
export REVDELTA_STORE="$work/projects.json"
nsh test --target macos "$@"
