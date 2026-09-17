#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Ensure the internal `platform` submodule is checked out. CI normally clones it
# via `submodules: recursive`, but local/standalone builds may not have it yet.
# Kept as a script (not an inline Justfile recipe) so the multi-line shell parses
# identically on Linux and on the Windows DIY shell — an embedded `if … fi` with
# line continuations gets mangled when passed through a Windows shell to bash.
set -euo pipefail

if [ ! -f platform/package.json ]; then
  echo "Initializing platform submodule..."
  git submodule update --init platform
fi
