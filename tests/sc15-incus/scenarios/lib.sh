#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Shared helpers for SC15 scenarios.
# Sourced by every tests/sc15-incus/scenarios/*.sh script.

set -euo pipefail

AH_BIN="${AH_BIN:-ah}"
PROJECT="${INCUS_PROJECT:-ah-sc15}"

scenario_log() {
  printf '[sc15:%s] %s\n' "$SC15_SCENARIO_NAME" "$*" >&2
}

scenario_assert_instance_up() {
  local inst="$1"
  if ! INCUS_PROJECT="$PROJECT" incus info "$inst" >/dev/null 2>&1; then
    scenario_log "SKIP — instance '$inst' not up"
    exit 77 # EX_NOPERM-ish; matches nextest's "skipped" convention.
  fi
}

scenario_get_instance_ip() {
  local inst="$1"
  INCUS_PROJECT="$PROJECT" incus list "$inst" --format csv -c 4 |
    awk '{print $1}' |
    head -n1
}

scenario_assert_status_agent_exited() {
  local status_json="$1"
  if ! echo "$status_json" | jq -e '.status == "agent_exited"' >/dev/null 2>&1; then
    scenario_log "FAIL — expected status=agent_exited; got: $status_json"
    exit 1
  fi
  scenario_log "ok: status=agent_exited"
}

scenario_assert_ahr_landed() {
  local ah_host_inst="${1:-ah-host}"
  local count
  count="$(INCUS_PROJECT="$PROJECT" incus exec "$ah_host_inst" -- \
    sh -c 'find /var/lib/ah/recordings -name "*.ahr" -mmin -5 2>/dev/null | wc -l' || echo 0)"
  if [ "${count:-0}" -lt 1 ]; then
    scenario_log "FAIL — no AHR file landed on ah-host's recordings_index/ in the last 5 minutes"
    exit 1
  fi
  scenario_log "ok: $count AHR file(s) landed on ah-host"
}
