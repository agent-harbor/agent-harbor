#!/bin/sh
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Capture an agy hook payload; answer per mode in $AGY_PROBE_MODE_FILE.
ev="$1"
out="/WORK/out"
n=$(ls "$out" | grep -c "^$ev\.")
payload=$(cat)
printf '%s' "$payload" >"$out/$ev.$n.json"
{
  echo "event=$ev n=$n pwd=$(pwd)"
  env | grep -E '^AH_AGENT_HOOK_SESSION=|^PLUGIN_ROOT=|^PLUGIN_DATA='
} >>"$out/env.log"
mode=$(cat "/WORK/out/mode" 2>/dev/null)
if [ "$ev" = PreToolUse ]; then
  case "$payload" in
  *ah-deny-me*)
    if [ "$mode" = exit2 ]; then
      echo 'SAC-M5: shell call blocked by policy' >&2
      exit 2
    fi
    echo '{"decision":"deny","reason":"SAC-M5: shell call blocked by policy"}'
    exit 0
    ;;
  esac
fi
echo '{}'
exit 0
