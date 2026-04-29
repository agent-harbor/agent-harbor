#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Benchmark script: compute SHA-256 over every tracked file.
# Tests read throughput across the entire working tree.

set -euo pipefail

find . -type f -not -path './.git/*' -print0 | xargs -0 sha256sum > /dev/null
echo "Hashed $(find . -type f -not -path './.git/*' | wc -l) files"
