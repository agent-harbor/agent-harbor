#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Generate every app-icon asset (Electron .icns/.ico/PNGs, the Linux sizes,
# the favicons) from the master in scripts/app_icon/master.json.
#
# The generator is scripts/app_icon/generate.py; it needs only Python and
# Pillow (both in the dev shell) and writes the macOS .icns itself, so this
# runs on Linux too. The palette is BSG-AREQ1 in specs/Brand-Style-Guide.md.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$SCRIPT_DIR/.."
exec python3 -m scripts.app_icon.generate "$@"
