#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The Question Kit's browser checks (milestones/2026-12-16-Shared-UI-Kit.milestones.org,
# UIK-M2: "feedback kit templates render unchanged", "open form follows a
# theme switch", "a stored form with an old name still renders", "a question
# form's own script still runs"): starts a Storybook dev server on its own
# port, runs webui/app/scripts/question-kit-visual-check.ts against it, and
# stops the server it started (only that process tree).
#
# Arguments are passed to the check (e.g. --update-baseline to pin this
# tree's template captures after reviewing the report).
#
# Environment (optional):
#   AH_UI_KIT_STORYBOOK_URL  use an already running Storybook instead
#   AH_QUESTION_KIT_VISUAL_OUT
#                            where the captures, the report and the log go
#                            (default: target/question-kit-visual/<timestamp>)
#   QUESTION_KIT_BEFORE_REV  the kit to compare the templates with
#                            (default: 231c4850df, before UIK-M2)

set -euo pipefail
root_dir="$(cd "$(dirname "$0")/.." && pwd)"
out="${AH_QUESTION_KIT_VISUAL_OUT:-${root_dir}/target/question-kit-visual/$(date +%Y%m%dT%H%M%S)}"
mkdir -p "$out"
sb_log="$out/storybook.log"
sb_pid=""

cleanup() {
  if [[ -n "$sb_pid" ]] && kill -0 "$sb_pid" 2>/dev/null; then
    # The server runs in its own process group (setsid): stop that group only.
    kill -TERM -- "-$sb_pid" 2>/dev/null || kill -TERM "$sb_pid" 2>/dev/null || true
    wait "$sb_pid" 2>/dev/null || true
  fi
}
trap cleanup EXIT INT TERM

url="${AH_UI_KIT_STORYBOOK_URL:-}"
if [[ -z "$url" ]]; then
  port=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')
  url="http://127.0.0.1:${port}"
  echo "Starting Storybook on ${url} (log: ${sb_log})"
  (cd "$root_dir/webui/app" && exec setsid "$root_dir/node_modules/.bin/storybook" dev --ci --no-open \
    --host 127.0.0.1 --port "$port") >"$sb_log" 2>&1 &
  sb_pid=$!
  for _ in $(seq 1 600); do
    if curl -sf --max-time 2 "${url}/index.json" >/dev/null 2>&1; then break; fi
    if ! kill -0 "$sb_pid" 2>/dev/null; then
      echo "Storybook exited; log: ${sb_log} ($(wc -c <"$sb_log") bytes)" >&2
      exit 1
    fi
    sleep 1
  done
  curl -sf --max-time 5 "${url}/index.json" >/dev/null || {
    echo "Storybook did not start in 600 s; log: ${sb_log}" >&2
    exit 1
  }
fi

cd "$root_dir/webui/app"
"$root_dir/node_modules/.bin/tsx" scripts/question-kit-visual-check.ts --storybook-url "$url" --out "$out" "$@"
