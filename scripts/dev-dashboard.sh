#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Launch an isolated debug dashboard for manual testing.
# Safe to run alongside the release daily-driver dashboard.
#
# Isolation is achieved via:
#   - TMUX_TEST_SOCKET: puts the dev dashboard on a separate tmux server
#   - TMUX_TEST_SESSION: names the session distinctly
#   - AH_SOCKET_DIR: uses a separate task manager socket directory
#   - AH_HOME: uses a separate home directory for state

set -euo pipefail

DEV_DIR="/tmp/ah-dev-$$"
mkdir -p "${DEV_DIR}/ah_home" "${DEV_DIR}/sockets"
echo "Dev dashboard state: ${DEV_DIR}"

AH_HOME="${DEV_DIR}/ah_home" \
    AH_SOCKET_DIR="${DEV_DIR}/sockets" \
    TMUX_TEST_SESSION="ah-dev" \
    TMUX_TEST_SOCKET="ah-dev" \
    cargo run --bin ah -- tui dashboard 2>"${DEV_DIR}/stderr.log"
