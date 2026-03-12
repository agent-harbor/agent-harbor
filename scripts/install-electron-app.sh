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
cp -R "$APP_PATH" /Applications/
echo "✅ Agent Harbor installed to /Applications"
