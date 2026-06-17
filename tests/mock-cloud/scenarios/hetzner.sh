#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
SC15_SCENARIO_NAME="hetzner"
# shellcheck disable=SC1091
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
export TERM=xterm HCLOUD_TOKEN=test-token HCLOUD_LOCATION=fsn1
export HCLOUD_ENDPOINT="http://$MOCK_HOST:4570/v1"
scenario_log "create via hetzner-cloud against wiremock (wire-shape only)"
scenario_launch hetzner-cloud
scenario_assert_wiremock_captured 4570 POST "/servers"
scenario_assert_wiremock_carrier 4570
scenario_log "PASS"
