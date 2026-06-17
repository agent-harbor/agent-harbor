#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 scenario: ovh-mock
# Drives the SC13 `ovh-cloud` adapter against mock-cloud wiremock on
# :4572. Verifies the adapter emits POST /cloud/project/<id>/instance
# and carries the BI1 bootstrap blob in `userData` (base64).

SC15_SCENARIO_NAME="ovh-mock"
SCENARIO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck disable=SC1091
source "$SCENARIO_DIR/lib.sh"

scenario_assert_instance_up ah-host
scenario_assert_instance_up mock-cloud
MOCK_IP="$(scenario_get_instance_ip mock-cloud)"
[ -n "$MOCK_IP" ] || { scenario_log "FAIL — mock-cloud has no IP"; exit 1; }

scenario_log "launching create via ovh-cloud adapter against wiremock (wire-shape only)"
INCUS_PROJECT="$PROJECT" timeout 60 incus exec ah-host -- \
  env \
  OVH_APPLICATION_KEY=test-appkey \
  OVH_APPLICATION_SECRET=test-appsecret \
  OVH_CONSUMER_KEY=test-consumer \
  OVH_PROJECT_ID=project-test \
  OVH_REGION=GRA \
  OVH_ENDPOINT="http://$MOCK_IP:4572" \
  TERM=xterm \
  script -qec "stty rows 40 cols 120 2>/dev/null; $AH_BIN codex --sandbox-type vm --vm-orchestrator ovh-cloud 'say hello and exit' --output-format json" /dev/null \
  >/dev/null 2>&1 || true

scenario_assert_wiremock_captured "$MOCK_IP" 4572 POST "/cloud/project/project-test/instance"
scenario_assert_wiremock_carrier "$MOCK_IP" 4572

scenario_log "PASS"
