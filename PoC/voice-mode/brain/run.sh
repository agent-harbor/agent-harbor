#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Start the voice brain: one warm agent session on http://127.0.0.1:8787/v1.
#   ./run.sh                     # Claude Code, read-only tools, cwd ~/ah/dev
#   ./run.sh --agent codex       # or gemini, opencode, goose
#   ./run.sh --allow-all         # let it edit files and run commands
# The repository's dev shell provides the agents' ACP adapters.
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd "$here/../../.." && pwd)
exec direnv exec "$repo" python3 "$here/brain.py" "$@"
