#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Stage a call from a shell: every page open on the call server rings.
#   ./ring.sh [--kind urgent|call_request] [--in SECS]
#             [--talker minicpm|cascade|cascade-bg-piper|cascade-bg-bgtts] [--server URL]
# The server defaults to http://127.0.0.1:8790 (run this on the host that runs it,
# or through an ssh tunnel to it). Standard tools only: curl.
set -euo pipefail
KIND=urgent DELAY=0 TALKER=minicpm SERVER=http://127.0.0.1:8790
while [[ $# -gt 0 ]]; do
  case "$1" in
  --kind)
    KIND="$2"
    shift 2
    ;;
  --in)
    DELAY="${2%s}"
    shift 2
    ;;
  --talker)
    TALKER="$2"
    shift 2
    ;;
  --server)
    SERVER="$2"
    shift 2
    ;;
  *)
    sed -n '5,8p' "$0"
    exit 2
    ;;
  esac
done
[[ "$DELAY" =~ ^[0-9]+$ ]] || {
  echo "--in takes whole seconds" >&2
  exit 2
}
[[ "$KIND" == urgent || "$KIND" == call_request ]] || {
  echo "--kind is urgent or call_request" >&2
  exit 2
}
case "$TALKER" in
minicpm | cascade | cascade-bg-piper | cascade-bg-bgtts) ;;
*)
  echo "--talker is minicpm, cascade, cascade-bg-piper or cascade-bg-bgtts" >&2
  exit 2
  ;;
esac
exec curl -fsS -X POST -H 'Content-Type: application/json' \
  --data "{\"kind\":\"$KIND\",\"delay_s\":$DELAY,\"talker\":\"$TALKER\"}" "$SERVER/call-demo/ring"
