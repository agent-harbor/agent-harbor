#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# NSP10: validate the AWS session base image template offline.
#
# Builds Packer and its Amazon plugin from pinned sources (tools.nix; this
# step may download sources into the Nix store the first time), then runs
# test_packer_template_validates_offline.py, which runs every Packer command
# without network access.
#
# Usage: tests/packer-session-image/run.sh

set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

tools="$(nix-build "$HERE/tools.nix" --no-out-link)"
exec python3 -I "$HERE/test_packer_template_validates_offline.py" "$tools"
