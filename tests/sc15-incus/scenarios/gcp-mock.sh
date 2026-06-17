#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 scenario: gcp-mock
# Drives the SC13 `gcp-compute` adapter against the mock-cloud wiremock
# on :4567. Verifies the adapter emits the correct instances.insert
# request and carries the BI1 bootstrap blob in the instance metadata
# (`user-data`). The live-agent path belongs to the real-VM lanes.

SC15_SCENARIO_NAME="gcp-mock"
SCENARIO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck disable=SC1091
source "$SCENARIO_DIR/lib.sh"

scenario_assert_instance_up ah-host
scenario_assert_instance_up mock-cloud
MOCK_IP="$(scenario_get_instance_ip mock-cloud)"
[ -n "$MOCK_IP" ] || { scenario_log "FAIL — mock-cloud has no IP"; exit 1; }

scenario_log "launching create via gcp-compute adapter against wiremock (wire-shape only)"
# PTY via `script` (see aws-mock.sh for rationale).
INCUS_PROJECT="$PROJECT" timeout 60 incus exec ah-host -- \
  env \
  GOOGLE_CLOUD_PROJECT=ah-test-project \
  GCP_ZONE=us-central1-a \
  GOOGLE_APPLICATION_CREDENTIALS=/etc/ah/gcp-fake-creds.json \
  GCP_COMPUTE_ENDPOINT="http://$MOCK_IP:4567" \
  TERM=xterm \
  script -qec "stty rows 40 cols 120 2>/dev/null; $AH_BIN codex --sandbox-type vm --vm-orchestrator gcp-compute 'say hello and exit' --output-format json" /dev/null \
  >/dev/null 2>&1 || true

scenario_assert_wiremock_captured "$MOCK_IP" 4567 POST "/instances"
scenario_assert_wiremock_carrier "$MOCK_IP" 4567 "/var/lib/ah/bootstrap.json"

scenario_log "PASS"
