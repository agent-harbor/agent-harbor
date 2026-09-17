#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# e2e_linux_click_scroll_drag_roundtrip
# ------------------------------------------------
# Hard-failing M2.b2 regression wrapper. The production lifecycle harness owns
# its managed Sway session, fixture, pointer actions, assertions, and cleanup.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
if [[ "$(uname -s)" != "Linux" ]]; then
  echo "FAIL: e2e_linux_click_scroll_drag_roundtrip requires Linux" >&2
  exit 1
fi

export AH_COMPUTER_USE_POINTER_ROUNDTRIP=1
exec "$SCRIPT_DIR/e2e_linux_zero_touch_session_bootstrap.sh"
