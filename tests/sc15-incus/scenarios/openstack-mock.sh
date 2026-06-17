#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 scenario: openstack-mock
# Drives the SC13 `openstack` adapter against mock-cloud wiremock on
# :4573. Two-step: Keystone POST /v3/auth/tokens (the stub returns an
# X-Subject-Token header) then Nova POST /servers. `OS_NOVA_ENDPOINT`
# pins Nova at the mock so the catalog isn't required. Verifies the
# Nova create wire-shape + BI1 carrier in `user_data` (base64).

SC15_SCENARIO_NAME="openstack-mock"
SCENARIO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck disable=SC1091
source "$SCENARIO_DIR/lib.sh"

scenario_assert_instance_up ah-host
scenario_assert_instance_up mock-cloud
MOCK_IP="$(scenario_get_instance_ip mock-cloud)"
[ -n "$MOCK_IP" ] || { scenario_log "FAIL — mock-cloud has no IP"; exit 1; }

scenario_log "launching create via openstack adapter against wiremock (wire-shape only)"
INCUS_PROJECT="$PROJECT" timeout 60 incus exec ah-host -- \
  env \
  OS_AUTH_URL="http://$MOCK_IP:4573/v3" \
  OS_PROJECT_NAME=ah-mock \
  OS_USERNAME=ah-mock \
  OS_PASSWORD=ah-mock \
  OS_REGION_NAME=RegionOne \
  OS_NOVA_ENDPOINT="http://$MOCK_IP:4573" \
  TERM=xterm \
  script -qec "stty rows 40 cols 120 2>/dev/null; $AH_BIN codex --sandbox-type vm --vm-orchestrator openstack 'say hello and exit' --output-format json" /dev/null \
  >/dev/null 2>&1 || true

scenario_assert_wiremock_captured "$MOCK_IP" 4573 POST "/servers"
scenario_assert_wiremock_carrier "$MOCK_IP" 4573

scenario_log "PASS"
