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

( cd webui/app && yarn install && bash scripts/build-csr.sh )

# Make the built assets visible to the Nix flake (flakes only see git-tracked files).
git add --force webui/app/dist/client/
