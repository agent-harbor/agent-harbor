#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Launch an isolated debug dashboard for manual testing.
# Safe to run alongside the release daily-driver dashboard.
#
# The `--name dev` flag derives all isolation automatically:
#   - Tmux socket: agent-harbor-dev  (separate server)
#   - Tmux session: agent-harbor-dev (distinct name)
#   - Log files: ah-tui-dev.log      (no clobbering)
#
# For advanced use, you can still override individual resources via env vars:
#   AH_TMUX_SOCKET, AH_HOME, AH_SOCKET_DIR, TMUX_TEST_SESSION

set -euo pipefail

cargo run --bin ah -- tui --name dev
