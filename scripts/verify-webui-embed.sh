#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Verify that the WebUI CSR client bundle exists and looks usable, so a release
# image can never silently ship without the embedded WebUI.
#
# The Nix flake embeds `webui/app/dist/client/` into the `ah` binary via
# rust-embed *only when that directory exists* (see nix/packages.nix
# `webuiCsrExists`/`webuiAssets` and crates/ah-rest-server/src/webui_assets.rs).
# If the directory is absent or partial, the build still succeeds but the server
# serves a "WebUI not available" 404 page. This guard turns that silent gap into
# a hard failure.
#
# Use it:
#   - automatically, at the end of scripts/build-webui-csr-embed.sh, and
#   - as a release/deploy preflight: `just verify-webui-embed` before building or
#     pinning an `agent-harbor` revision that a deployment will serve.
set -euo pipefail

# Resolve repo root from this script's location so it works from any CWD.
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DIST_DIR="${REPO_ROOT}/webui/app/dist/client"

# Minimum number of files we expect a real CSR bundle to contain. A genuine
# build emits index.html, the manifest, and a set of hashed JS/CSS chunks; a
# stale/partial directory with only a stray file or two is treated as missing.
MIN_FILES="${WEBUI_EMBED_MIN_FILES:-5}"

fail() {
  echo "❌ WebUI embed verification failed: $1" >&2
  echo "   Expected a built CSR bundle at: ${DIST_DIR}" >&2
  echo "   Build it with: just build-webui-csr-embed   (or: cd webui/app && bash scripts/build-csr.sh)" >&2
  exit 1
}

[ -d "${DIST_DIR}" ] || fail "directory does not exist"
[ -f "${DIST_DIR}/index.html" ] || fail "index.html is missing (CSR build did not complete)"

# index.html must reference a hashed module entry; an empty shell is not usable.
grep -q 'type="module"' "${DIST_DIR}/index.html" \
  || fail "index.html has no module entry script (CSR build produced an empty shell)"

file_count="$(find "${DIST_DIR}" -type f | wc -l | tr -d ' ')"
[ "${file_count}" -ge "${MIN_FILES}" ] \
  || fail "only ${file_count} file(s) present, expected at least ${MIN_FILES} (partial build)"

echo "✅ WebUI embed present: ${file_count} files in ${DIST_DIR}"
