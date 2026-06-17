#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 scenario: aws-mock
# Drives the SC13 `aws-ec2` adapter against the mock-cloud Moto EC2
# simulator on :4566. Moto is stateful, so this verifies the adapter's
# DescribeImages→RunInstances wire-shape AND that the BI1 bootstrap
# carrier round-trips in the instance UserData. The live-agent path
# (enrollment → agent_exited → AHR) belongs to the k3s/nomad/real-VM
# lanes; here the fake instance never enrolls, so we bound the launch
# and assert on Moto's recorded state.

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
scenario_log "mock-cloud Moto reachable at $MOCK_IP:4566"

# The carrier-bearing create_vm runs before the enrollment wait and the
# temporary-VM cleanup; bound the launch so it is interrupted during the
# (doomed) enrollment wait, leaving the created instance in Moto.
scenario_log "launching create via aws-ec2 adapter against Moto (wire-shape only)"
# `ah <agent>` drives a TUI that needs a PTY; `incus exec` provides none,
# so wrap in `script` with a fixed size (a 0x0 winsize panics the vt100
# grid). The carrier-bearing create_vm fires during session start, before
# the doomed enrollment wait.
INCUS_PROJECT="$PROJECT" timeout 60 incus exec ah-host -- \
  env \
  AWS_ACCESS_KEY_ID=test \
  AWS_SECRET_ACCESS_KEY=test \
  AWS_REGION=us-east-1 \
  AWS_EC2_ENDPOINT="http://$MOCK_IP:4566" \
  TERM=xterm \
  script -qec "stty rows 40 cols 120 2>/dev/null; $AH_BIN codex --sandbox-type vm --vm-orchestrator aws-ec2 'say hello and exit' --output-format json" /dev/null \
  >/dev/null 2>&1 || true

scenario_assert_moto_instance_created "$MOCK_IP" 4566
scenario_assert_moto_carrier_roundtrip "$MOCK_IP" 4566

scenario_log "PASS"
