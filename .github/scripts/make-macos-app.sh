#!/usr/bin/env bash
# Builds RustMusic.app around a built `rustmusic`: the program, the icon in every size iconutil
# knows (up to 1024 pixels), Info.plist, the two licences in Resources, and an ad-hoc
# signature (not a Developer ID, but a valid, complete bundle signature), verified.
#
# Usage: make-macos-app.sh <program> <version> <output RustMusic.app>
# Run from the repository's top folder, with MACOSX_DEPLOYMENT_TARGET set.
set -euo pipefail

program=$1
version=$2
app=$3

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$program" "$app/Contents/MacOS/rustmusic"
chmod 755 "$app/Contents/MacOS/rustmusic"
cp LICENSE "$app/Contents/Resources/LICENSE"
cp assets/fonts/Inter-LICENSE.txt "$app/Contents/Resources/Inter-LICENSE.txt"

iconset=$(mktemp -d)/RustMusic.iconset
mkdir "$iconset"
for size in 16 32 128 256 512; do
  sips -z "$size" "$size" assets/icon-1024.png --out "$iconset/icon_${size}x${size}.png" > /dev/null
  double=$((size * 2))
  sips -z "$double" "$double" assets/icon-1024.png --out "$iconset/icon_${size}x${size}@2x.png" > /dev/null
done
icns="$app/Contents/Resources/RustMusic.icns"
iconutil -c icns "$iconset" -o "$icns"
# What the .icns holds: unpack it again and check the largest size.
check=$(mktemp -d)/RustMusic-check.iconset
iconutil -c iconset "$icns" -o "$check"
for image in "$check"/*.png; do
  echo "$(basename "$image"): $(sips -g pixelWidth -g pixelHeight "$image" | awk '/pixel/ {printf "%s ", $2}')"
done
if ! sips -g pixelWidth "$check/icon_512x512@2x.png" 2>/dev/null | grep -q 'pixelWidth: 1024'; then
  echo "::error::RustMusic.icns has no 1024-pixel image"
  exit 1
fi

cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleDisplayName</key>
  <string>RustMusic</string>
  <key>CFBundleExecutable</key>
  <string>rustmusic</string>
  <key>CFBundleIconFile</key>
  <string>RustMusic</string>
  <key>CFBundleIdentifier</key>
  <string>io.github.notneedles.rustmusic</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>RustMusic</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>$version</string>
  <key>CFBundleVersion</key>
  <string>$version</string>
  <key>LSApplicationCategoryType</key>
  <string>public.app-category.music</string>
  <key>LSMinimumSystemVersion</key>
  <string>$MACOSX_DEPLOYMENT_TARGET</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSHumanReadableCopyright</key>
  <string>Copyright (c) 2023-2026 LilVoxa. MIT License.</string>
</dict>
</plist>
PLIST
plutil -lint "$app/Contents/Info.plist"

codesign --force --sign - --timestamp=none "$app"
codesign --verify --deep --strict --verbose=2 "$app"
codesign --display --verbose=2 "$app" 2>&1 | grep -E 'Identifier|Signature|Format'
