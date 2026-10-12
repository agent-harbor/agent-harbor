#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Assemble "Agent Harbor Background Process.app" around an ah-background binary.
#
#   make-app-bundle.sh <ah-background binary> <output dir> <version> [icon.icns]
#
# Writes <output dir>/Agent Harbor Background Process.app, replacing any previous copy.
# Signing is left to the caller: electron-app/build-resources/afterPack.cjs for
# releases, `just background-app` (ad hoc) for development.
set -euo pipefail

if [[ $# -lt 3 || $# -gt 4 ]]; then
  echo "usage: $0 <ah-background binary> <output dir> <version> [icon.icns]" >&2
  exit 2
fi
binary=$1
out_dir=$2
version=$3
icon=${4:-}
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

app="$out_dir/Agent Harbor Background Process.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$binary" "$app/Contents/MacOS/ah-background"
chmod 755 "$app/Contents/MacOS/ah-background"
sed "s/@VERSION@/$version/g" "$here/Info.plist.in" >"$app/Contents/Info.plist"
printf 'APPL????' >"$app/Contents/PkgInfo"
if [[ -n $icon ]]; then
  cp "$icon" "$app/Contents/Resources/icon.icns"
fi
plutil -lint -s "$app/Contents/Info.plist"
echo "$app"
