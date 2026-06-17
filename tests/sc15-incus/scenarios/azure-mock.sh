#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 scenario: azure-mock
# Drives the SC13 `azure-vm` adapter against mock-cloud wiremock on
# :4568. Azure VM creation is a single ARM PUT (no dependent calls), so
# a request-recording stub is sufficient for the wire-shape + carrier
# check; the carrier rides in `customData` (base64). Verifies the PUT
# to Microsoft.Compute/virtualMachines and the BI1 blob.

SC15_SCENARIO_NAME="azure-mock"
SCENARIO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck disable=SC1091
source "$SCENARIO_DIR/lib.sh"

scenario_assert_instance_up ah-host
scenario_assert_instance_up mock-cloud
MOCK_IP="$(scenario_get_instance_ip mock-cloud)"
[ -n "$MOCK_IP" ] || { scenario_log "FAIL — mock-cloud has no IP"; exit 1; }

scenario_log "launching create via azure-vm adapter against wiremock (wire-shape only)"
INCUS_PROJECT="$PROJECT" timeout 60 incus exec ah-host -- \
  env \
  AZURE_SUBSCRIPTION_ID=00000000-0000-0000-0000-000000000000 \
  AZURE_RESOURCE_GROUP=ah-rg \
  AZURE_LOCATION=eastus \
  AZURE_ACCESS_TOKEN=ah-mock-token \
  AZURE_ENDPOINT="http://$MOCK_IP:4568" \
  TERM=xterm \
  script -qec "stty rows 40 cols 120 2>/dev/null; $AH_BIN codex --sandbox-type vm --vm-orchestrator azure-vm 'say hello and exit' --output-format json" /dev/null \
  >/dev/null 2>&1 || true

scenario_assert_wiremock_captured "$MOCK_IP" 4568 PUT "/virtualMachines/"
scenario_assert_wiremock_carrier "$MOCK_IP" 4568

scenario_log "PASS"
