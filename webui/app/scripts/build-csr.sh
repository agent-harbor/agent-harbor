#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

# Build CSR static files for Electron integration
# This script builds the client bundle and packages it into dist/client/

echo "🏗️  Building CSR client bundle..."
# For CSR builds, temporarily disable the dashboard's wrapper dashboard.tsx and use dashboard.csr.tsx directly
# This prevents SolidStart from including both CSR and SSR versions in the bundle
# The files are in src/routes/(app)/ directory
ROUTES_DIR="src/routes/(app)"
ENTRY_CLIENT="src/entry-client.tsx"
ENTRY_CLIENT_CSR="src/entry-client-csr.tsx"

WEBUI_BUILD_LOCK="../../scripts/webui-build-lock.sh"

# Serialize against any other exclusive user of this checkout's WebUI tree (most
# importantly the `vinxi dev` server that `just webui-test-e2e` starts). This
# script swaps tracked sources in place below and drives `vinxi build`, which
# recursively deletes `.vinxi/build/<router>`; both are single-writer operations.
# See scripts/webui-build-lock.sh for the full rationale.
bash "$WEBUI_BUILD_LOCK" acquire "build-csr.sh (pid $$)"

release_lock() {
  bash "$WEBUI_BUILD_LOCK" release || true
}

restore_sources() {
  if [ -f "${ROUTES_DIR}/dashboard.tsx.disabled" ]; then
    rm -f "${ROUTES_DIR}/dashboard.tsx"
    mv "${ROUTES_DIR}/dashboard.tsx.disabled" "${ROUTES_DIR}/dashboard.tsx"
  fi
  if [ -f "${ENTRY_CLIENT}.disabled" ]; then
    rm -f "${ENTRY_CLIENT}"
    mv "${ENTRY_CLIENT}.disabled" "${ENTRY_CLIENT}"
  fi
}

trap 'restore_sources; release_lock' EXIT

if [ -f "${ROUTES_DIR}/dashboard.tsx" ]; then
  mv "${ROUTES_DIR}/dashboard.tsx" "${ROUTES_DIR}/dashboard.tsx.disabled"
fi
if [ -f "${ROUTES_DIR}/dashboard.csr.tsx" ]; then
  cp "${ROUTES_DIR}/dashboard.csr.tsx" "${ROUTES_DIR}/dashboard.tsx"
fi
if [ -f "${ENTRY_CLIENT}" ]; then
  mv "${ENTRY_CLIENT}" "${ENTRY_CLIENT}.disabled"
fi
if [ -f "${ENTRY_CLIENT_CSR}" ]; then
  cp "${ENTRY_CLIENT_CSR}" "${ENTRY_CLIENT}"
fi

# Build with SolidStart (client files will be generated even if prerendering fails)
env WEBUI_BUILD_MODE=client yarn build:client 2>&1 | grep -v "createEvent" || true

# Restore the wrapper route and the hydration-based client entry. The static
# package must be built with render()-based CSR, but source checkouts should keep
# the normal SolidStart hydration entry for SSR/dev-server flows.
restore_sources
# Keep holding the lock past source restoration: the snapshot published below is
# copied out of `.vinxi/build/client`, which a concurrent dev-server startup
# would delete.
trap release_lock EXIT

# Check if client build succeeded (ignore prerendering errors)
if [ ! -d ".vinxi/build/client/_build" ]; then
  echo "❌ Client build failed - .vinxi/build/client/_build not found"
  exit 1
fi

echo "✅ Client bundle built successfully"

# Publish a stable snapshot of the freshly built bundle.
#
# `.vinxi/build/client/_build` is NOT safe to read after this point: vinxi
# deletes each router's outDir recursively at the start of *any* subsequent
# `vinxi build` or `vinxi dev` startup in this checkout (see
# scripts/webui-build-lock.sh for the full rationale). Downstream consumers
# (Electron packaging, Rust asset embedding) must read this snapshot instead, so
# that a concurrently starting dev server cannot pull the bundle out from under
# them between recipe steps.
echo "📦 Publishing stable build snapshot to dist/webui-build/_build/..."
rm -rf dist/webui-build
mkdir -p dist/webui-build/_build
cp -r .vinxi/build/client/_build/. dist/webui-build/_build/

# Create output directory (clean it first to remove stale files)
echo "📦 Cleaning and preparing output directory..."
rm -rf dist/client
mkdir -p dist/client

# Copy client assets
echo "📦 Copying client assets to dist/client/..."
cp -r dist/webui-build/_build/* dist/client/

# The static files of public/ (the web manifest and its icons, the favicon;
# specs/Phone-PWA.md § The Manifest), served at the origin's root as Vite
# serves them in development. Symlinks are copied as the files they point to;
# one that points nowhere (public/favicon.ico links outside this package, which
# the hermetic Nix build does not copy) is skipped with a warning rather than
# failing the build.
echo "📦 Copying public/ to dist/client/..."
for entry in public/* public/.[!.]*; do
  [ -e "$entry" ] || [ -L "$entry" ] || continue
  if [ -e "$entry" ]; then
    cp -rL "$entry" dist/client/
  else
    echo "⚠️  skipped $entry: a link that points nowhere"
  fi
done

# Copy Vite manifest (required for module resolution)
echo "📦 Copying Vite manifest..."
mkdir -p dist/client/.vite
cp dist/webui-build/_build/.vite/manifest.json dist/client/.vite/manifest.json

# Create manifest loader JS file (external file to avoid CSP issues)
# Transform Vite manifest format to match what the client code expects
echo "📝 Generating manifest loader script..."
node <<'NODESCRIPT'
const fs = require('fs');
const viteManifest = JSON.parse(fs.readFileSync('dist/client/.vite/manifest.json', 'utf-8'));

// Transform Vite manifest to the format expected by the client code
// Client expects: { [key]: { output: string (path), assets: [] } }
const clientManifest = {};
for (const [key, entry] of Object.entries(viteManifest)) {
  clientManifest[key] = {
    output: `/${entry.file}`, // Direct path string (NOT an object)
    assets: [] // Empty assets array for CSR build
  };
}

// Write the transformed manifest as JS
const jsContent = `// Vite manifest for module resolution
// This file is automatically generated during the CSR build
window.manifest = ${JSON.stringify(clientManifest, null, 2)};
`;

fs.writeFileSync('dist/client/manifest.js', jsContent, 'utf-8');
console.log('✅ Manifest transformed and written to dist/client/manifest.js');
NODESCRIPT

# Create index.html with correct asset paths from manifest
echo "📝 Generating index.html..."
node <<'NODESCRIPT'
const fs = require('fs');
const viteManifest = JSON.parse(fs.readFileSync('dist/client/.vite/manifest.json', 'utf-8'));

// Find the client entry point and CSS file
const clientEntry = Object.entries(viteManifest).find(([key]) => key === 'virtual:$vinxi/handler/client');
// The global stylesheet is the client entry's own CSS. Route chunks that
// import CSS also carry a `css` list in the manifest (and their key can sort
// first), so taking the first manifest entry with CSS would link a route's
// stylesheet instead of the app's and leave the whole UI unstyled.
const clientCssList = clientEntry && Array.isArray(clientEntry[1].css) ? clientEntry[1].css : [];
const clientJs = clientEntry ? clientEntry[1].file : 'assets/client.js';
const clientCss = clientCssList.length > 0 ? clientCssList[0] : 'assets/client.css';

const html = `<!DOCTYPE html>
<html lang="en">
  <head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover, interactive-widget=resizes-content" />
    <title>Agent Harbor</title>
    <meta name="description" content="Create and manage AI agent coding sessions" />
    <link rel="icon" href="/favicon.ico" />
    <!-- The installable app (specs/Phone-PWA.md § The Manifest) -->
    <link rel="manifest" href="/manifest.webmanifest" />
    <link rel="apple-touch-icon" href="/icons/apple-touch-icon.png" />
    <meta name="theme-color" content="#0A121C" />
    <meta name="apple-mobile-web-app-title" content="Harbor" />
    <link rel="stylesheet" href="/${clientCss}" />
  </head>
  <body>
    <div id="app"></div>
    <!-- Load Vite manifest for module resolution (must load before main script) -->
    <script src="/manifest.js"></script>
    <!-- Initialize SolidJS hydration shim for CSR mode -->
    <!-- This prevents "Cannot read properties of undefined (reading 'done')" errors -->
    <!-- when SolidStart's mount() tries to access _$HY before it's defined -->
    <script>
      globalThis._$HY = {
        done: true,
        completed: new Set(),
        events: [],
        r: {}
      };
    </script>
    <script type="module" src="/${clientJs}"></script>
  </body>
</html>
`;

fs.writeFileSync('dist/client/index.html', html, 'utf-8');
console.log('✅ Generated index.html with correct asset paths');
NODESCRIPT

# The service worker (specs/Phone-PWA.md § The Service Worker): the source in
# pwa/sw.js, preceded by the shell it caches. The version is a hash of every
# shell file's contents, so a new bundle gets a new cache and a new worker,
# and an unchanged bundle keeps both.
echo "📝 Generating sw.js..."
# The worker uploads queued notes with the page's own queue module
# (src/lib/notes/note-queue.ts), bundled as the global AHNotes rather than
# written twice. It is built by Vite with sw-notes.config.ts: the app's source
# aliases and its l10n plugin, which compiles the module's `t` tags; a bare
# esbuild bundle could not resolve @agent-harbor/webui-shared/l10n, and no
# plugin would have rewritten its tags (specs/Localization.md § Message API).
# Through Vite's API under `node`, not `npx vite`: a package's bin launcher
# starts with `#!/usr/bin/env node`, which does not exist in the Nix build
# sandbox (ah-webui-csr failed there with "bad interpreter").
node --input-type=module -e "
import { build } from 'vite';
await build({ configFile: 'sw-notes.config.ts', logLevel: 'warn' });
"
node <<'NODESCRIPT'
const crypto = require('crypto');
const fs = require('fs');
const path = require('path');

const root = 'dist/client';
// The shell: the document, the asset map it loads, and every JS and CSS file
// of the bundle (route chunks included, so an offline launch can open any
// page). Source maps, fonts and images are left to the network.
const assets = ['/index.html', '/manifest.js'];
const assetDir = path.join(root, 'assets');
for (const name of fs.readdirSync(assetDir).sort()) {
  if (/\.(js|css)$/.test(name)) assets.push(`/assets/${name}`);
}
const hash = crypto.createHash('sha256');
for (const asset of assets) {
  hash.update(asset);
  hash.update(fs.readFileSync(path.join(root, asset)));
}
const shell = { version: hash.digest('hex').slice(0, 16), assets };
const notes = fs.readFileSync('dist/sw-notes.js', 'utf-8');
// The notes bundle must define the worker's AHNotes global and hold no
// `t` tag the plugin did not rewrite: the l10n runtime's own `t` throws with this text
// at run time, and is tree-shaken out only when the plugin rewrote every tag
// (specs/Localization.md § Message API).
if (!/^var AHNotes\b/m.test(notes)) {
  console.error('ERROR: dist/sw-notes.js does not define AHNotes');
  process.exit(1);
}
if (notes.includes('the l10n Vite plugin did not rewrite this call')) {
  console.error('ERROR: dist/sw-notes.js carries a t tag the l10n plugin did not rewrite: build it with the l10n plugin (sw-notes.config.ts)');
  process.exit(1);
}
const source = fs.readFileSync('pwa/sw.js', 'utf-8');
fs.writeFileSync(
  path.join(root, 'sw.js'),
  `const AH_SHELL = ${JSON.stringify(shell)};\n${notes}\n${source}`,
  'utf-8',
);
console.log(`✅ Generated sw.js (shell ${shell.version}, ${assets.length} files)`);
NODESCRIPT

echo "✅ CSR build complete in dist/client/"
echo "   Files: $(find dist/client -type f | wc -l | tr -d ' ') files, $(du -sh dist/client | cut -f1) total"
