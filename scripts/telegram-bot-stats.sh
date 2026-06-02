#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Fetch per-bot observability stats from the local daemon's
# /api/v1/manager/bots/stats endpoint.

set -euo pipefail

BASE_URL="${AH_REST_BASE_URL:-http://127.0.0.1:3001}"
ENDPOINT="${BASE_URL%/}/api/v1/manager/bots/stats"

if ! command -v curl >/dev/null 2>&1; then
  echo "curl is required." >&2
  exit 1
fi

if command -v jq >/dev/null 2>&1; then
  curl -sS "$ENDPOINT" | jq '.'
else
  curl -sS "$ENDPOINT"
  echo
fi
