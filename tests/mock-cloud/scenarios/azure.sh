#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
SC15_SCENARIO_NAME="azure"
# shellcheck disable=SC1091
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
export TERM=xterm AZURE_SUBSCRIPTION_ID=00000000-0000-0000-0000-000000000000
export AZURE_RESOURCE_GROUP=ah-rg AZURE_LOCATION=eastus AZURE_ACCESS_TOKEN=ah-mock-token
export AZURE_ENDPOINT="http://$MOCK_HOST:4568"
scenario_log "create via azure-vm against wiremock (wire-shape only)"
scenario_launch azure-vm
scenario_assert_wiremock_captured 4568 PUT "/virtualMachines/"
scenario_assert_wiremock_carrier 4568
scenario_log "PASS"
