#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Reproduce: drive REAL amp against the POC backend and capture every frame.
#
#   repro exec . -- bash crates/amp-poc-backend/run.sh
#
set -u
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"
PORT="${PORT:-8802}"
WORK=/tmp/amp-poc
mkdir -p "$WORK"
AMP="$(repro exec "$ROOT" -- sh -c 'command -v amp')" || exit $?

cargo build -p amp-poc-backend
rm -f "$WORK"/framelog.jsonl "$WORK"/marker "$WORK"/server.log "$WORK"/amp-internal.log "$WORK"/amp.cap

AMP_POC_FRAMELOG="$WORK/framelog.jsonl" AMP_POC_MARKER="$WORK/marker" \
  ./target/debug/amp-poc-backend --addr 127.0.0.1:"$PORT" >"$WORK/server.log" 2>&1 &
SRV=$!
sleep 1

AMP_BIN="$AMP" AMP_URL="http://127.0.0.1:$PORT" AMP_DRIVE_SECS="${SECS:-52}" \
  python3 crates/amp-poc-backend/drive_amp.py >"$WORK/drive.out" 2>&1

kill -9 "$SRV" 2>/dev/null
echo "server.log: $WORK/server.log   framelog: $WORK/framelog.jsonl"
echo "amp screen (stripped):"
python3 - <<'PY'
import re
d=open('/tmp/amp-poc/amp.cap','rb').read().decode('utf-8','replace')
for p in [r'\x1b\[[0-9;?]*[A-Za-z]',r'\x1b\][0-9;]*[^\x07\x1b]*[\x07]?',r'\x1b[()][AB0]',r'\x1bP[^\\]*\\',r'[\x00-\x08\x0b-\x1f]']: d=re.sub(p,'',d)
for kw in ['Approval Required','Allow Once','Connecting']:
    print(kw, '=>', 'YES' if kw in d else 'no')
PY
