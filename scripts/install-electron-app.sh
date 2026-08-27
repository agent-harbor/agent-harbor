#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Install built Electron app to /Applications

set -e

APP_PATH="$(find electron-app/release -maxdepth 3 -name 'Agent Harbor.app' -type d | head -1)"

if [ -z "$APP_PATH" ]; then
  echo "❌ Could not find built Agent Harbor.app"
  echo "   Expected in: electron-app/release/*/mac/"
  exit 1
fi

echo "Found app at: $APP_PATH"

# electron-builder drops an `extraResources`/`extraFiles` entry whose source is
# missing instead of failing — the config depends on that so both architectures'
# entries can be listed side by side. The cost is that a staging path which stops
# resolving produces a bundle that is quietly incomplete and a build that still
# reports success. `ah` is the payload the app cannot do anything without, so
# check it here rather than let the omission surface as a broken installed app.
if [ ! -f "$APP_PATH/Contents/Resources/cli/ah" ]; then
  echo "❌ Built app is missing Contents/Resources/cli/ah — refusing to install."
  echo "   electron-builder skips extraResources entries whose source is absent,"
  echo "   so the CLI was never staged where electron-builder.yml reads it from"
  echo "   (target/<triple>/release/). Rebuild with: just build-electron-macos"
  exit 1
fi

# `cp -R src /Applications/` copies *into* an existing directory of the same
# name, so a leftover install would become Agent Harbor.app/Agent Harbor.app.
# Replace it outright.
DEST="/Applications/$(basename "$APP_PATH")"
rm -rf "$DEST"
cp -R "$APP_PATH" "$DEST"
echo "✅ Agent Harbor installed to $DEST"
