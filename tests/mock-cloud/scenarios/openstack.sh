#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
SC15_SCENARIO_NAME="openstack"
# shellcheck disable=SC1091
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
export TERM=xterm OS_PROJECT_NAME=ah-mock OS_USERNAME=ah-mock OS_PASSWORD=ah-mock OS_REGION_NAME=RegionOne
export OS_AUTH_URL="http://$MOCK_HOST:4573/v3" OS_NOVA_ENDPOINT="http://$MOCK_HOST:4573"
scenario_log "create via openstack against wiremock (Keystone token -> Nova; wire-shape only)"
scenario_launch openstack
scenario_assert_wiremock_captured 4573 POST "/servers"
scenario_assert_wiremock_carrier 4573
scenario_log "PASS"
