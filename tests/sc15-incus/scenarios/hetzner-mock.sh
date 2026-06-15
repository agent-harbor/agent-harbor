#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 scenario: hetzner-mock
# Drives the SC13 `hetzner-cloud` adapter against mock-cloud :4570.
# Shortest of the cloud lanes — Hetzner's API surface is the
# smallest of the seven public clouds.

SC15_SCENARIO_NAME="hetzner-mock"
SCENARIO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck disable=SC1091
source "$SCENARIO_DIR/lib.sh"

scenario_assert_instance_up ah-host
scenario_assert_instance_up mock-cloud
MOCK_IP="$(scenario_get_instance_ip mock-cloud)"

scenario_log "launching session via hetzner-cloud adapter"
status_json="$(INCUS_PROJECT="$PROJECT" incus exec ah-host -- \
  env \
  HCLOUD_TOKEN=test-token \
  HCLOUD_LOCATION=fsn1 \
  HCLOUD_ENDPOINT="http://$MOCK_IP:4570/v1" \
  "$AH_BIN" codex \
  --sandbox-type vm \
  --vm-orchestrator hetzner-cloud \
  --prompt "say hello and exit" \
  --output-format json 2>&1)" || true

scenario_assert_status_agent_exited "$status_json"
scenario_assert_ahr_landed ah-host

scenario_log "PASS"
