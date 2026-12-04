#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 1 ]; then
  echo "Usage: bash scripts/check-macos-dmg.sh <bundle-directory>" >&2
  exit 1
fi

bundle_dir=$1
shopt -s nullglob
set -- "$bundle_dir"/*.dmg
if [ "$#" -ne 1 ] || [ ! -f "$1" ]; then
  echo "Expected exactly one macOS disk image in $bundle_dir" >&2
  exit 1
fi

mount_dir=$(mktemp -d)
if ! hdiutil attach -nobrowse -readonly -mountpoint "$mount_dir" "$1"; then
  rmdir "$mount_dir"
  exit 1
fi
trap 'hdiutil detach "$mount_dir"; rmdir "$mount_dir"' EXIT

app="$mount_dir/Kivio Desktop.app"
node "$(dirname "$0")/check-desktop-package.mjs" \
  --resources-dir "$app/Contents/Resources" --macos-app "$app"
