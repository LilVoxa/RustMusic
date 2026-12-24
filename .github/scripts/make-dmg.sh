#!/usr/bin/env bash
# Builds the macOS release file: a compressed disk image, volume name "RustMusic", holding
# RustMusic.app and a link to /Applications to drag it onto.
#
# Usage: make-dmg.sh <RustMusic.app> <output .dmg>
set -euo pipefail

app=$1
output=$2

content=$(mktemp -d)/RustMusic
mkdir -p "$content"
ditto "$app" "$content/RustMusic.app"
ln -s /Applications "$content/Applications"
rm -f "$output"
# hdiutil now and then fails with "Resource busy" while the system still looks at the new
# files (it stopped a release on an Intel Mac): a moment later the same command
# works, so it is tried a few times.
for attempt in 1 2 3 4 5; do
  if hdiutil create -volname RustMusic -srcfolder "$content" -fs HFS+ -format UDZO -ov "$output"; then
    break
  fi
  if [ "$attempt" = 5 ]; then
    echo "::error::hdiutil could not create the disk image in $attempt tries"
    exit 1
  fi
  echo "hdiutil failed (try $attempt): trying again in 15 seconds"
  sleep 15
  rm -f "$output"
done
hdiutil imageinfo "$output" | grep -E '^Format:|Compressed' || true
ls -l "$output"
