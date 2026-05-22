#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail
root_dir="$(cd "$(dirname "$0")/.." && pwd)"
pidfile="${root_dir}/.storybook.pid"
# Check for an existing live instance
if [[ -f "$pidfile" ]]; then
  read -r pid port <"$pidfile"
  if kill -0 "$pid" 2>/dev/null; then
    echo "Storybook already running (pid $pid) at http://localhost:$port"
    open "http://localhost:$port" 2>/dev/null || xdg-open "http://localhost:$port" 2>/dev/null || true
    exit 0
  fi
  rm -f "$pidfile"
fi
# Pick a free port
port=$(python3 -c 'import socket; s=socket.socket(); s.bind(("",0)); print(s.getsockname()[1]); s.close()')
echo "Starting Storybook on port $port …"
# Launch in background, record PID
yarn workspace ah-webui-ssr-sidecar exec storybook dev --port "$port" --no-open &
sb_pid=$!
echo "$sb_pid $port" >"$pidfile"
# Clean up PID file on exit
trap 'rm -f "$pidfile"' EXIT
# Wait for Storybook to be ready, then open browser
for i in $(seq 1 60); do
  if curl -s -o /dev/null "http://localhost:$port" 2>/dev/null; then
    echo "Storybook is ready at http://localhost:$port"
    open "http://localhost:$port" 2>/dev/null || xdg-open "http://localhost:$port" 2>/dev/null || true
    break
  fi
  sleep 1
done
# Keep running in foreground so Ctrl-C stops it
wait "$sb_pid"
