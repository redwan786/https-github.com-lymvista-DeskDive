#!/bin/sh
# Local ad-hoc build. No changes to the installed CLI or MCP settings.
set -eu
cd "$(dirname "$0")/.."
cargo build --locked --release --bin deskdive
out=${CARGO_TARGET_DIR:-target}
mkdir -p "$out/macos"
tmp=$(mktemp -d "$out/macos/build.XXXXXXXX")
trap 'rm -rf "$tmp"' EXIT
contents="$tmp/DeskDive.app/Contents"
mkdir -p "$contents/Helpers" "$contents/MacOS" "$contents/Resources" "$tmp/DeskDive.iconset"
cp "$out/release/deskdive" "$contents/Helpers/deskdive"
codesign --force --sign - "$contents/Helpers/deskdive"
swiftc -O packaging/macos/Launcher.swift -o "$contents/MacOS/DeskDive"
version=$("$out/release/deskdive" --version | awk '{print $2}')
swift packaging/macos/Icon.swift "$tmp"
iconutil -c icns "$tmp/DeskDive.iconset" -o "$contents/Resources/DeskDive.icns"
cp "$tmp"/DeskDiveTemplate*.png "$contents/Resources/"
cat > "$contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>com.github.lymvista.DeskDive.local</string>
<key>CFBundleName</key><string>DeskDive</string>
<key>CFBundleExecutable</key><string>DeskDive</string>
<key>CFBundleIconFile</key><string>DeskDive.icns</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>$version</string>
<key>CFBundleVersion</key><string>$version</string>
<key>LSUIElement</key><true/>
<key>NSHighResolutionCapable</key><true/>
<key>NSInputMonitoringUsageDescription</key><string>Detect physical input so you can interrupt automation.</string>
<key>NSScreenCaptureUsageDescription</key><string>Read the selected display when processing desktop commands.</string>
</dict></plist>
PLIST
plutil -lint "$contents/Info.plist"
codesign --force --sign - "$tmp/DeskDive.app"
codesign --verify --strict "$tmp/DeskDive.app"
app="$out/macos/DeskDive.app"
if [ -e "$app" ]; then mv "$app" "$tmp/previous.app"; fi
if ! mv "$tmp/DeskDive.app" "$app"; then
    if [ -d "$tmp/previous.app" ]; then mv "$tmp/previous.app" "$app"; fi
    exit 1
fi
echo "$app"
