#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 scenario: aws-mock
# Drives the SC13 `aws-ec2` adapter against the mock-cloud
# wiremock listening on :4566. Verifies the BI1 base64
# UserData round-trips across the lxdbr0 bridge.

SC15_SCENARIO_NAME="aws-mock"
SCENARIO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck disable=SC1091
source "$SCENARIO_DIR/lib.sh"

scenario_log "preflight: assert ah-host + mock-cloud up"
scenario_assert_instance_up ah-host
scenario_assert_instance_up mock-cloud

MOCK_IP="$(scenario_get_instance_ip mock-cloud)"
[ -n "$MOCK_IP" ] || {
  scenario_log "FAIL — mock-cloud has no IP"
  exit 1
}
scenario_log "mock-cloud reachable at $MOCK_IP:4566"

scenario_log "launching session via aws-ec2 adapter (target wiremock)"
status_json="$(INCUS_PROJECT="$PROJECT" incus exec ah-host -- \
  env \
  AWS_ACCESS_KEY_ID=test \
  AWS_SECRET_ACCESS_KEY=test \
  AWS_REGION=us-east-1 \
  AWS_EC2_ENDPOINT="http://$MOCK_IP:4566" \
  "$AH_BIN" codex \
  --sandbox-type vm \
  --vm-orchestrator aws-ec2 \
  --prompt "say hello and exit" \
  --output-format json 2>&1)" || true

scenario_assert_status_agent_exited "$status_json"
scenario_assert_ahr_landed ah-host

scenario_log "PASS"
