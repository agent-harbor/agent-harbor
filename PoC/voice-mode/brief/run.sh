#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The call brief writer and its coverage measurement (VUC-C1; README.md).
#   ./run.sh write preregistration/situations.json S04   one situation's brief and talker summary
#   ./run.sh coverage --export results/<date>-gpu-server-001-brief-coverage
#   ./run.sh regrade --export results/<date>-gpu-server-001-brief-coverage-run2   run 2 (preregistration/run2.md)
#   ./run.sh check results/<export>.json                 recompute the score (plain python3 also works)
#   ./run.sh recount results/<export>.json               recount the token figures with the talker's tokenizer
#   ./run.sh pytest [tests/test_x.py]                    the tests, one file at a time if given
# Uses the prototypes' shell (../flake.nix, ../dev-shell.sh) for uv, and its
# own venv (~/.cache/agent-harbor/voice-poc/brief/venv).
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$HERE/../dev-shell.sh"
voice_poc_dev_shell "$HERE/.." "$0" "$@"
CACHE="${BRIEF_CACHE:-$HOME/.cache/agent-harbor/voice-poc/brief}"
export UV_PROJECT_ENVIRONMENT="$CACHE/venv" PYTHONUNBUFFERED=1
(cd "$HERE" && { uv sync --frozen --quiet 2>/dev/null || uv sync --quiet; })
PY="$CACHE/venv/bin/python"
cd "$HERE"
case "${1:-}" in
write)
  shift
  exec "$PY" writer.py "$@"
  ;;
coverage)
  shift
  exec "$PY" coverage.py "$@"
  ;;
regrade)
  shift
  exec "$PY" regrade.py "$@"
  ;;
check)
  shift
  exec "$PY" check_coverage.py "$@"
  ;;
recount)
  shift
  exec "$PY" tokens.py recount "$@"
  ;;
pytest)
  shift
  exec "$PY" -m pytest -c "$HERE/tests/pytest.ini" "${@:-$HERE/tests}"
  ;;
*)
  sed -n '5,11p' "$0"
  exit 2
  ;;
esac
