#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
SC15_SCENARIO_NAME="digitalocean"
# shellcheck disable=SC1091
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
export TERM=xterm DIGITALOCEAN_TOKEN=test-token DO_REGION=nyc3
export DO_ENDPOINT="http://$MOCK_HOST:4571/v2"
scenario_log "create via digitalocean against wiremock (wire-shape only)"
scenario_launch digitalocean
scenario_assert_wiremock_captured 4571 POST "/droplets"
scenario_assert_wiremock_carrier 4571
scenario_log "PASS"
