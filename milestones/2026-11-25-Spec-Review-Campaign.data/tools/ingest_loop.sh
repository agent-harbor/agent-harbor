#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Record the operator's fleet-ask answers into the campaign's question files every few minutes (ingest_fleet_answers.py),
# so the pipeline can launch the spec-edit session for each answered question.
#
#   ingest_loop.sh [seconds-between-passes]
set -u
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
data=$(cd "$here/.." && pwd)
every=${1:-300}
while true; do
  out=$(python3 "$here/ingest_fleet_answers.py" --questions "$data/questions" 2>&1)
  case "$out" in written\ 0,*) ;; *) echo "$(date +%FT%T) $out" >>"$HOME/spec-review-run-pipeline/ingest.log" ;; esac
  sleep "$every"
done
