#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Local talker (LFM2.5-Audio-1.5B, 8-bit MLX) on ws://127.0.0.1:8770/v1/realtime.
#   ./run.sh                       start the server (any server.py flag works, e.g. --port 8771)
#   ./run.sh test [URL] [flags]    silent end-to-end check (test_client.py; default URL: local server)
#   ./run.sh setup                 create the venv and download the model (~1.5 GB)
# Everything heavy lives under ~/.cache/agent-harbor/voice-poc/talker/ (venv/, hf/, test/).
# uv and Python come from ../flake.nix (../.envrc); the script enters it via direnv.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if ! command -v uv >/dev/null || [[ -z "${UV_PYTHON:-}" ]]; then
  exec direnv exec "$HERE/.." "$0" "$@"
fi
CACHE="$HOME/.cache/agent-harbor/voice-poc/talker"
export UV_PROJECT_ENVIRONMENT="$CACHE/venv" UV_CACHE_DIR="$CACHE/uv-cache" HF_HOME="$CACHE/hf"
export HF_HUB_DISABLE_TELEMETRY=1 PYTHONUNBUFFERED=1
cd "$HERE"
uv sync --frozen --quiet
PY="$UV_PROJECT_ENVIRONMENT/bin/python"
case "${1:-}" in
setup)
  "$PY" -c 'from huggingface_hub import snapshot_download as d; print(d("mlx-community/LFM2.5-Audio-1.5B-8bit"))'
  ;;
test)
  shift
  exec "$PY" test_client.py "$@"
  ;;
*)
  # Downloaded once by `setup` (or the first start); offline afterwards.
  if [[ -d "$HF_HOME/hub/models--mlx-community--LFM2.5-Audio-1.5B-8bit" ]]; then export HF_HUB_OFFLINE=1; fi
  exec "$PY" server.py --backend lfm-mlx "$@"
  ;;
esac
