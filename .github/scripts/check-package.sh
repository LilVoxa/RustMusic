#!/usr/bin/env bash
# Checks a release file: its name, its kind (the bytes it starts with, and its layout), a
# sane size, and that the program in it answers the release's version.
#
# Usage: check-package.sh <file> <version>
set -euo pipefail

file=$1
version=$2
name=$(basename "$file")
case "$name" in
  "RustMusic-$version-windows-x64.exe") kind=exe ;;
  "RustMusic-$version-linux-x64.AppImage" | "RustMusic-$version-linux-arm64.AppImage") kind=appimage ;;
  "RustMusic-$version-macos-arm64.dmg" | "RustMusic-$version-macos-x64.dmg") kind=dmg ;;
  *)
    echo "::error::$name is not the name of a release file of $version"
    exit 1
    ;;
esac

# At most 500 MB: the player refuses to download a file larger than 512 MiB, so a larger
# release could not be installed by its updater.
size=$(wc -c < "$file" | tr -d ' ')
echo "$name: $size bytes"
if [ "$size" -lt 3000000 ] || [ "$size" -gt 500000000 ]; then
  echo "::error::$name has $size bytes, outside 3 MB to 500 MB"
  exit 1
fi

# The first bytes, in hexadecimal.
start() { od -A n -t x1 -N "$2" "$1" | tr -d ' \n'; }

case "$kind" in
  exe)
    if [ "$(start "$file" 2)" != "4d5a" ]; then
      echo "::error::$name is not a Windows program (no MZ header)"
      exit 1
    fi
    answer=$("$file" --version | tr -d '\r')
    ;;
  appimage)
    head=$(start "$file" 11)
    if [ "${head:0:8}" != "7f454c46" ] || [ "${head:16:6}" != "414902" ]; then
      echo "::error::$name is not an AppImage of type 2 (starts with $head)"
      exit 1
    fi
    file -b "$file"
    case "$name:$(file -b "$file")" in
      *linux-x64.AppImage:*x86-64*) ;;
      *linux-arm64.AppImage:*aarch64*) ;;
      *) echo "::error::$name is not built for its architecture"; exit 1 ;;
    esac
    answer=$(APPIMAGE_EXTRACT_AND_RUN=1 "$file" --version)
    ;;
  dmg)
    format=$(hdiutil imageinfo "$file" | sed -n 's/^Format: //p')
    echo "disk image format: $format"
    if [ "$format" != "UDZO" ]; then
      echo "::error::$name is not a compressed disk image (format $format)"
      exit 1
    fi
    mount=$(mktemp -d)/mount
    mkdir "$mount"
    hdiutil attach -readonly -nobrowse -noautoopen -mountpoint "$mount" "$file" > /dev/null
    trap 'hdiutil detach "$mount" > /dev/null || hdiutil detach -force "$mount" > /dev/null || true' EXIT
    ls -la "$mount"
    program="$mount/RustMusic.app/Contents/MacOS/rustmusic"
    if [ ! -x "$program" ] || [ "$(readlink "$mount/Applications")" != /Applications ]; then
      echo "::error::$name does not hold RustMusic.app and a link to /Applications"
      exit 1
    fi
    archs=$(lipo -archs "$program")
    echo "architectures: $archs"
    case "$name:$archs" in
      *macos-arm64.dmg:arm64) ;;
      *macos-x64.dmg:x86_64) ;;
      *) echo "::error::$name holds a program for $archs"; exit 1 ;;
    esac
    answer=$("$program" --version)
    ;;
esac
echo "the program answers: $answer"
if [ "$answer" != "rustmusic $version" ]; then
  echo "::error::the program in $name answers \"$answer\" instead of \"rustmusic $version\""
  exit 1
fi
echo "$name is a good release file"
