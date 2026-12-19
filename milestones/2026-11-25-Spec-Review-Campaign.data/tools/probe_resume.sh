#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Every 25 minutes try a one-line `--deep-think` review on each ChatGPT profile; when one passes, set every
# stalled round of the pipeline back to `reviewing` (restarts 0) so its review driver restarts. Logs one line per
# round of probes to <state-dir>/probe.log and exits after the first pass. Sends one tiny message per pass only.
set -u
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
state=${1:-$HOME/spec-review-run-pipeline}
ah=${AH_MERGED:-$HOME/spec-review-run/bin/ah-merged}
prompt=$(mktemp)
echo 'Reply with the single word: ready' >"$prompt"
trap 'rm -f "$prompt"' EXIT
while true; do
  for prof in chatgpt-03-21-00-zahary-gmail-com chatgpt-02-19-00-agent-harbor-com chatgpt-02-06-00-zahary-karadjov-metacraft-labs-com; do
    if timeout 330 "$ah" ask --service chatgpt --deep-think --browser-profile "$prof" --incognito=true --timeout 300 \
      --non-interactive --prompt-file "$prompt" >/dev/null 2>&1; then
      (
        cd "$here" && python3 - "$state" <<'PY'
import sys
from pathlib import Path
import org_records as o
p = Path(sys.argv[1]) / "rounds.org"
rs = o.read_file(p)
for r in rs:
    if r.get("stage") == "stalled":
        r["stage"], r["restarts"], r["note"] = "reviewing", "0", "resumed: the Pro mode probe passed"
o.write_file(p, rs)
PY
      )
      echo "$(date +%FT%T) PASSED on $prof: stalled rounds resumed" >>"$state/probe.log"
      exit 0
    fi
  done
  echo "$(date +%FT%T) probe failed on all profiles" >>"$state/probe.log"
  sleep 1500
done
