#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
SC15_SCENARIO_NAME="gcp"
# shellcheck disable=SC1091
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
export TERM=xterm GOOGLE_CLOUD_PROJECT=ah-test-project GCP_ZONE=us-central1-a
export GCP_COMPUTE_ENDPOINT="http://$MOCK_HOST:4567"
scenario_log "create via gcp-compute against wiremock (wire-shape only)"
scenario_launch gcp-compute
scenario_assert_wiremock_captured 4567 POST "/instances"
scenario_assert_wiremock_carrier 4567
scenario_log "PASS"
