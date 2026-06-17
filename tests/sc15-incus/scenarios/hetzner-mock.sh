#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 scenario: hetzner-mock
# Drives the SC13 `hetzner-cloud` adapter against mock-cloud wiremock on
# :4570. Verifies the adapter emits POST /servers and carries the BI1
# bootstrap blob in `user_data`. Shortest of the cloud lanes — Hetzner's
# API surface is the smallest of the seven public clouds.

SC15_SCENARIO_NAME="hetzner-mock"
SCENARIO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck disable=SC1091
source "$SCENARIO_DIR/lib.sh"

scenario_assert_instance_up ah-host
scenario_assert_instance_up mock-cloud
MOCK_IP="$(scenario_get_instance_ip mock-cloud)"
[ -n "$MOCK_IP" ] || { scenario_log "FAIL — mock-cloud has no IP"; exit 1; }

scenario_log "launching create via hetzner-cloud adapter against wiremock (wire-shape only)"
# PTY via `script` (see aws-mock.sh for rationale).
INCUS_PROJECT="$PROJECT" timeout 60 incus exec ah-host -- \
  env \
  HCLOUD_TOKEN=test-token \
  HCLOUD_LOCATION=fsn1 \
  HCLOUD_ENDPOINT="http://$MOCK_IP:4570/v1" \
  TERM=xterm \
  script -qec "stty rows 40 cols 120 2>/dev/null; $AH_BIN codex --sandbox-type vm --vm-orchestrator hetzner-cloud 'say hello and exit' --output-format json" /dev/null \
  >/dev/null 2>&1 || true

scenario_assert_wiremock_captured "$MOCK_IP" 4570 POST "/servers"
scenario_assert_wiremock_carrier "$MOCK_IP" 4570 "/var/lib/ah/bootstrap.json"

scenario_log "PASS"
