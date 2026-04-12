#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Generate index.html and manifest.js for the embedded webui
# (served by the Rust binary via rust-embed)
#
# The rust-embed crate embeds files from webui/app/dist/client/ at compile time.
# The Vinxi build output lives under _build/ and the SolidStart runtime expects
# chunks at /_build/assets/... (hardcoded baseURL in the client bundle).
#
# This script generates:
#   1. manifest.js  — sets window.manifest with /_build/-prefixed output paths
#   2. index.html   — loads CSS, manifest.js, hydration shim, and client entry point
#
# Usage: ./scripts/generate-embedded-webui-index.sh
#
# Expects:
#   - webui/app/dist/client/_build/.vite/manifest.json (copied from vinxi build)

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

DIST_DIR="$PROJECT_ROOT/webui/app/dist/client"
MANIFEST="$DIST_DIR/_build/.vite/manifest.json"

if command -v cygpath >/dev/null 2>&1; then
  NODE_DIST_DIR="$(cygpath -m "$DIST_DIR")"
  NODE_MANIFEST="$(cygpath -m "$MANIFEST")"
else
  NODE_DIST_DIR="$DIST_DIR"
  NODE_MANIFEST="$MANIFEST"
fi

if [[ ! -f "$MANIFEST" ]]; then
  echo "Error: Manifest not found at $MANIFEST" >&2
  echo "Run 'just electron-build-webui' first to build the WebUI" >&2
  exit 1
fi

CLIENT_JS=$(jq -r '.["virtual:$vinxi/handler/client"].file // empty' "$MANIFEST")
CLIENT_CSS=$(jq -r '.["virtual:$vinxi/handler/client"].css[0] // empty' "$MANIFEST")

if [[ -z "$CLIENT_JS" ]]; then
  echo "Error: Could not find client entry point in manifest" >&2
  exit 1
fi

# Generate manifest.js — transforms Vite manifest into the format expected by
# the SolidStart client runtime (globalThis.MANIFEST proxy reads window.manifest).
# Paths are prefixed with /_build/ to match the Vinxi baseURL convention.
node -e "
const fs = require('fs');
const path = require('path');
const viteManifest = JSON.parse(fs.readFileSync('$NODE_MANIFEST', 'utf-8'));
const clientManifest = {};
for (const [key, entry] of Object.entries(viteManifest)) {
  clientManifest[key] = {
    output: '/_build/' + entry.file,
    assets: []
  };
}
const js = '// Auto-generated — maps Vite chunks to output paths for dynamic imports\n'
  + 'window.manifest = ' + JSON.stringify(clientManifest, null, 2) + ';\n';
const outputPath = path.join('$NODE_DIST_DIR', 'manifest.js');
fs.writeFileSync(outputPath, js);
console.log('Generated ' + outputPath);
"

CSS_LINK=""
if [[ -n "$CLIENT_CSS" ]]; then
  CSS_LINK="  <link rel=\"stylesheet\" href=\"/_build/$CLIENT_CSS\">"
fi

cat >"$DIST_DIR/index.html" <<EOF
<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>Agent Harbor</title>
${CSS_LINK}
</head>
<body>
  <div id="app"></div>
  <!-- Vite manifest for dynamic import resolution (must load before client entry) -->
  <script src="/manifest.js"></script>
  <!-- SolidStart hydration shim for CSR mode -->
  <script>
    globalThis._\$HY = {
      done: true,
      completed: new Set(),
      events: [],
      r: {}
    };
  </script>
  <script type="module" src="/_build/$CLIENT_JS"></script>
</body>
</html>
EOF

echo "Generated $DIST_DIR/index.html (entry: /_build/$CLIENT_JS)"
