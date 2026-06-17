#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 scenario: oci-mock
# Drives the SC13 `oci-compute` adapter against mock-cloud wiremock on
# :4569. Verifies the adapter emits POST /instances and carries the BI1
# bootstrap blob in `metadata.user_data` (base64).

SC15_SCENARIO_NAME="oci-mock"
SCENARIO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck disable=SC1091
source "$SCENARIO_DIR/lib.sh"

scenario_assert_instance_up ah-host
scenario_assert_instance_up mock-cloud
MOCK_IP="$(scenario_get_instance_ip mock-cloud)"
[ -n "$MOCK_IP" ] || { scenario_log "FAIL — mock-cloud has no IP"; exit 1; }

scenario_log "launching create via oci-compute adapter against wiremock (wire-shape only)"
INCUS_PROJECT="$PROJECT" timeout 60 incus exec ah-host -- \
  env \
  OCI_TENANCY_OCID=ocid1.tenancy.oc1..ahmocktenancy \
  OCI_COMPARTMENT_OCID=ocid1.compartment.oc1..ahmockcompartment \
  OCI_REGION=us-ashburn-1 \
  OCI_ENDPOINT="http://$MOCK_IP:4569" \
  TERM=xterm \
  script -qec "stty rows 40 cols 120 2>/dev/null; $AH_BIN codex --sandbox-type vm --vm-orchestrator oci-compute 'say hello and exit' --output-format json" /dev/null \
  >/dev/null 2>&1 || true

scenario_assert_wiremock_captured "$MOCK_IP" 4569 POST "/instances"
scenario_assert_wiremock_carrier "$MOCK_IP" 4569

scenario_log "PASS"
