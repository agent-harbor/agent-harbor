#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
SC15_SCENARIO_NAME="ovh"
# shellcheck disable=SC1091
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
export TERM=xterm OVH_APPLICATION_KEY=test-appkey OVH_APPLICATION_SECRET=test-appsecret OVH_CONSUMER_KEY=test-consumer OVH_PROJECT_ID=project-test OVH_REGION=GRA
export OVH_ENDPOINT="http://$MOCK_HOST:4572"
scenario_log "create via ovh-cloud against wiremock (wire-shape only)"
scenario_launch ovh-cloud
scenario_assert_wiremock_captured 4572 POST "/cloud/project/project-test/instance"
scenario_assert_wiremock_carrier 4572
scenario_log "PASS"
