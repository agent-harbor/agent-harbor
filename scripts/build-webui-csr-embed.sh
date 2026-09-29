#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Build the WebUI CSR client bundle and make it visible to the Nix flake so it is
# embedded into the `ah` binary (rust-embed). Flakes only see git-tracked files,
# so the build output is force-added to the index (it is otherwise .gitignored).
# Used by the Docker image build, where the embedded webui must exist before the
# Nix build of the image.
set -euo pipefail

if [[ -z "${SSL_CERT_FILE:-}" ]]; then
  if [[ -n "${NIX_SSL_CERT_FILE:-}" ]]; then
    export SSL_CERT_FILE="${NIX_SSL_CERT_FILE}"
  elif [[ -f "/etc/ssl/certs/ca-certificates.crt" ]]; then
    export SSL_CERT_FILE="/etc/ssl/certs/ca-certificates.crt"
  elif [[ -f "/etc/ssl/certs/ca-bundle.crt" ]]; then
    export SSL_CERT_FILE="/etc/ssl/certs/ca-bundle.crt"
  fi
fi

if [[ -z "${NODE_OPTIONS:-}" ]]; then
  export NODE_OPTIONS="--dns-result-order=ipv4first"
elif [[ "${NODE_OPTIONS}" != *"--dns-result-order=ipv4first"* ]]; then
  export NODE_OPTIONS="--dns-result-order=ipv4first ${NODE_OPTIONS}"
fi

(cd webui/app && yarn install --mode=skip-build && bash scripts/build-csr.sh)

# Fail loudly if the CSR build did not produce a usable bundle. Without this the
# build script could exit 0 on a partial/empty `dist/client/`, and the Nix flake
# would then embed nothing, shipping a release image whose `ah` binary silently
# serves the "WebUI not available" 404 page. A missing bundle here is a build
# failure, not a deployment-time surprise.
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
"${SCRIPT_DIR}/verify-webui-embed.sh"

# Make the built assets visible to the Nix flake (flakes only see git-tracked files).
git add --force webui/app/dist/client/
