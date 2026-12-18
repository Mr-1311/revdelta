#!/usr/bin/env bash
# Builds a release binary (AppKit, through NSH) and wraps it in
# dist/RevDelta.app. NSH's AppKit host needs macOS 14 or later.
#
#   script/bundle-macos.sh            # build and bundle
#   script/bundle-macos.sh --install  # also copy to /Applications
set -euo pipefail

cd "$(dirname "$0")/.."

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
# The bundle's versions are numbers only: 1.2.3 for 1.2.3-rc.1 too.
bundle_version=${version%%-*}
app="dist/RevDelta.app"

cargo build --release --locked

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp target/release/revdelta "$app/Contents/MacOS/RevDelta"

# The icon is built from assets/revdelta-icon-red-green.png. After changing
# that image, regenerate it:
#   swift script/make-icon.swift assets/revdelta-icon-red-green.png /tmp/RevDelta.iconset
#   iconutil -c icns /tmp/RevDelta.iconset -o assets/RevDelta.icns
cp assets/RevDelta.icns "$app/Contents/Resources/RevDelta.icns"
# What the updater reads: where updates come from, and this version.
script/updater-files.sh "$app/Contents/Resources/nsh"

cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>RevDelta</string>
    <key>CFBundleDisplayName</key>
    <string>RevDelta</string>
    <key>CFBundleIdentifier</key>
    <string>dev.revdelta.RevDelta</string>
    <key>CFBundleExecutable</key>
    <string>RevDelta</string>
    <key>CFBundleIconFile</key>
    <string>RevDelta</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>${bundle_version}</string>
    <key>CFBundleVersion</key>
    <string>${bundle_version}</string>
    <key>LSMinimumSystemVersion</key>
    <string>14.0</string>
    <key>LSApplicationCategoryType</key>
    <string>public.app-category.developer-tools</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSSupportsAutomaticGraphicsSwitching</key>
    <true/>
</dict>
</plist>
PLIST

# Ad-hoc signature: enough to run on this Mac. Distributing to others needs
# a Developer ID signature and notarization.
codesign --force --sign - "$app"

echo "Built $app ($(du -sh "$app" | cut -f1))"

if [[ "${1:-}" == "--install" ]]; then
    rm -rf /Applications/RevDelta.app
    cp -R "$app" /Applications/RevDelta.app
    echo "Installed to /Applications/RevDelta.app"
fi
