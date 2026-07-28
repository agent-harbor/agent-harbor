#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Generate index.html for Electron from WebUI build manifest
#
# The WebUI build (SolidStart/vinxi) produces a Vite manifest.json but no index.html.
# This script parses the manifest to find the client entry point and CSS, then
# generates a minimal index.html that loads the app correctly.
#
# Usage: ./scripts/generate-electron-index.sh
#
# Expects:
#   - webui/app/dist/webui-build/_build/.vite/manifest.json (stable snapshot
#     published by webui/app/scripts/build-csr.sh; never read `.vinxi/build`
#     directly — vinxi wipes it on any concurrent build/dev-server startup)
#   - Output: electron-app/resources/webui-static/index.html

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

MANIFEST_PATH="$PROJECT_ROOT/webui/app/dist/webui-build/_build/.vite/manifest.json"
OUTPUT_DIR="$PROJECT_ROOT/electron-app/resources/webui-static"
OUTPUT_FILE="$OUTPUT_DIR/index.html"

if [[ ! -f "$MANIFEST_PATH" ]]; then
  echo "Error: Manifest not found at $MANIFEST_PATH" >&2
  echo "Run 'just electron-build-webui' first to build the WebUI" >&2
  exit 1
fi

# Extract the client entry point file and CSS from manifest
# The entry point is under "virtual:$vinxi/handler/client"
CLIENT_JS=$(jq -r '.["virtual:$vinxi/handler/client"].file // empty' "$MANIFEST_PATH")
CLIENT_CSS=$(jq -r '.["virtual:$vinxi/handler/client"].css[0] // empty' "$MANIFEST_PATH")

if [[ -z "$CLIENT_JS" ]]; then
  echo "Error: Could not find client entry point in manifest" >&2
  exit 1
fi

echo "Found client entry: $CLIENT_JS"
echo "Found CSS: ${CLIENT_CSS:-"(none)"}"

# Generate index.html
mkdir -p "$OUTPUT_DIR"
cat >"$OUTPUT_FILE" <<EOF
<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="UTF-8">
  <meta name="viewport" content="width=device-width, initial-scale=1.0">
  <meta http-equiv="Content-Security-Policy" content="default-src 'self' 'unsafe-inline' 'unsafe-eval' data: blob:; connect-src 'self' http://localhost:* ws://localhost:*;">
  <title>Agent Harbor</title>
EOF

# Add CSS link if present
if [[ -n "$CLIENT_CSS" ]]; then
  cat >>"$OUTPUT_FILE" <<EOF
  <link rel="stylesheet" href="/_build/$CLIENT_CSS">
EOF
fi

cat >>"$OUTPUT_FILE" <<EOF
</head>
<body>
  <div id="app"></div>
  <script type="module" src="/_build/$CLIENT_JS"></script>
</body>
</html>
EOF

echo "Generated: $OUTPUT_FILE"

# Also copy the _build directory content to the right structure
# The manifest references assets as "assets/..." but they're in "_build/assets/..."
# We need the server to serve /_build/assets/* from the assets directory
ASSETS_SRC="$PROJECT_ROOT/webui/app/dist/webui-build/_build"
ASSETS_DEST="$OUTPUT_DIR/_build"

if [[ -d "$ASSETS_SRC" ]]; then
  rm -rf "$ASSETS_DEST"
  cp -r "$ASSETS_SRC" "$ASSETS_DEST"
  echo "Copied assets to: $ASSETS_DEST"
fi

echo "Done!"
