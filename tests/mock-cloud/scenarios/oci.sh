#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
SC15_SCENARIO_NAME="oci"
# shellcheck disable=SC1091
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
export TERM=xterm OCI_TENANCY_OCID=ocid1.tenancy.oc1..ahmock OCI_COMPARTMENT_OCID=ocid1.compartment.oc1..ahmock OCI_REGION=us-ashburn-1
export OCI_ENDPOINT="http://$MOCK_HOST:4569"
scenario_log "create via oci-compute against wiremock (wire-shape only)"
scenario_launch oci-compute
scenario_assert_wiremock_captured 4569 POST "/instances"
scenario_assert_wiremock_carrier 4569
scenario_log "PASS"
