#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 scenario: do-mock
# Drives the SC13 `digitalocean` adapter against mock-cloud wiremock on
# :4571. Verifies the adapter emits POST /droplets and carries the BI1
# bootstrap blob in `user_data`.

SC15_SCENARIO_NAME="do-mock"
SCENARIO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck disable=SC1091
source "$SCENARIO_DIR/lib.sh"

scenario_assert_instance_up ah-host
scenario_assert_instance_up mock-cloud
MOCK_IP="$(scenario_get_instance_ip mock-cloud)"
[ -n "$MOCK_IP" ] || { scenario_log "FAIL — mock-cloud has no IP"; exit 1; }

scenario_log "launching create via digitalocean adapter against wiremock (wire-shape only)"
INCUS_PROJECT="$PROJECT" timeout 60 incus exec ah-host -- \
  env \
  DIGITALOCEAN_TOKEN=test-token \
  DO_REGION=nyc3 \
  DO_ENDPOINT="http://$MOCK_IP:4571/v2" \
  TERM=xterm \
  script -qec "stty rows 40 cols 120 2>/dev/null; $AH_BIN codex --sandbox-type vm --vm-orchestrator digitalocean 'say hello and exit' --output-format json" /dev/null \
  >/dev/null 2>&1 || true

scenario_assert_wiremock_captured "$MOCK_IP" 4571 POST "/droplets"
scenario_assert_wiremock_carrier "$MOCK_IP" 4571

scenario_log "PASS"
