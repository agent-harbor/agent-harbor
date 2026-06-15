#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 scenario: nomad-real
# Drives the SC14 `nomad-job` adapter against the real Nomad
# cluster (1 server + 2 clients). Docker driver by default.

SC15_SCENARIO_NAME="nomad-real"
SCENARIO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck disable=SC1091
source "$SCENARIO_DIR/lib.sh"

scenario_assert_instance_up ah-host
scenario_assert_instance_up nomad-server
scenario_assert_instance_up nomad-client-1

# Wait for Nomad to come up + at least one client to register.
scenario_log "waiting for Nomad cluster..."
for _ in $(seq 1 60); do
  if INCUS_PROJECT="$PROJECT" incus exec nomad-server -- \
    sh -c 'nomad node status -json 2>/dev/null | jq -e "length > 0" >/dev/null'; then
    break
  fi
  sleep 2
done

scenario_log "launching session via nomad-job adapter (docker driver)"
status_json="$(INCUS_PROJECT="$PROJECT" incus exec ah-host -- \
  env \
  NOMAD_ADDR="http://nomad-server.lxd:4646" \
  NOMAD_DC="sc15-dc1" \
  NOMAD_DRIVER="docker" \
  "$AH_BIN" codex \
  --sandbox-type vm \
  --vm-orchestrator nomad-job \
  --prompt "say hello and exit" \
  --output-format json 2>&1)" || true

scenario_assert_status_agent_exited "$status_json"
scenario_assert_ahr_landed ah-host

scenario_log "PASS"
