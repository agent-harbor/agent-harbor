#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 scenario: gcp-mock
# Drives the SC13 `gcp-compute` adapter against the mock-cloud
# wiremock listening on :4567. Exercises GCP IID enrollment
# server-side as a side-effect.

SC15_SCENARIO_NAME="gcp-mock"
SCENARIO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck disable=SC1091
source "$SCENARIO_DIR/lib.sh"

scenario_assert_instance_up ah-host
scenario_assert_instance_up mock-cloud
MOCK_IP="$(scenario_get_instance_ip mock-cloud)"

scenario_log "launching session via gcp-compute adapter"
status_json="$(INCUS_PROJECT="$PROJECT" incus exec ah-host -- \
  env \
  GOOGLE_CLOUD_PROJECT=ah-test-project \
  GCP_ZONE=us-central1-a \
  GOOGLE_APPLICATION_CREDENTIALS=/etc/ah/gcp-fake-creds.json \
  GCP_COMPUTE_ENDPOINT="http://$MOCK_IP:4567" \
  "$AH_BIN" codex \
  --sandbox-type vm \
  --vm-orchestrator gcp-compute \
  --prompt "say hello and exit" \
  --output-format json 2>&1)" || true

scenario_assert_status_agent_exited "$status_json"
scenario_assert_ahr_landed ah-host

scenario_log "PASS"
