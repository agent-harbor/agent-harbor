#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Shared helpers for SC15 scenarios.
# Sourced by every tests/sc15-incus/scenarios/*.sh script.

set -euo pipefail

AH_BIN="${AH_BIN:-ah}"
PROJECT="${INCUS_PROJECT:-ah-sc15}"

scenario_log() {
  printf '[sc15:%s] %s\n' "$SC15_SCENARIO_NAME" "$*" >&2
}

scenario_assert_instance_up() {
  local inst="$1"
  if ! INCUS_PROJECT="$PROJECT" incus info "$inst" >/dev/null 2>&1; then
    scenario_log "SKIP — instance '$inst' not up"
    exit 77 # EX_NOPERM-ish; matches nextest's "skipped" convention.
  fi
}

scenario_get_instance_ip() {
  local inst="$1"
  INCUS_PROJECT="$PROJECT" incus list "$inst" --format csv -c 4 |
    awk '{print $1}' |
    head -n1
}

scenario_assert_status_agent_exited() {
  local status_json="$1"
  if ! echo "$status_json" | jq -e '.status == "agent_exited"' >/dev/null 2>&1; then
    scenario_log "FAIL — expected status=agent_exited; got: $status_json"
    exit 1
  fi
  scenario_log "ok: status=agent_exited"
}

scenario_assert_ahr_landed() {
  local ah_host_inst="${1:-ah-host}"
  local count
  count="$(INCUS_PROJECT="$PROJECT" incus exec "$ah_host_inst" -- \
    sh -c 'find /var/lib/ah/recordings -name "*.ahr" -mmin -5 2>/dev/null | wc -l' || echo 0)"
  if [ "${count:-0}" -lt 1 ]; then
    scenario_log "FAIL — no AHR file landed on ah-host's recordings_index/ in the last 5 minutes"
    exit 1
  fi
  scenario_log "ok: $count AHR file(s) landed on ah-host"
}

# ---------------------------------------------------------------------------
# Mock-lane (wire-shape + BI1 carrier) assertions.
#
# A cloud mock returns a fake instance — no real VM ever boots — so the
# mock lane verifies that the SC13 adapter (a) emitted the correct
# create-VM request against the cloud API and (b) carried the BI1
# bootstrap blob across the wire. The live-agent assertions
# (agent_exited / AHR) live in the k3s / nomad / real-VM lanes, where an
# executor actually runs. The carrier renders as a `#cloud-config`
# document writing `/var/lib/ah/bootstrap.json` (see
# ah-cloud-bootstrap::render_cloud_init_yaml).
# ---------------------------------------------------------------------------

# Dummy SigV4-shaped header; Moto ignores the signature but wants the form.
_SC15_AWS_AUTH='Authorization: AWS4-HMAC-SHA256 Credential=test/20260101/us-east-1/ec2/aws4_request'

# AWS / Moto: assert RunInstances created at least one instance.
scenario_assert_moto_instance_created() {
  local mock_ip="$1" port="${2:-4566}"
  local resp
  resp="$(curl -s -X POST "http://$mock_ip:$port/" -H "$_SC15_AWS_AUTH" \
    --data 'Action=DescribeInstances&Version=2016-11-15')"
  if ! echo "$resp" | grep -qE '<instanceId>i-'; then
    scenario_log "FAIL — Moto has no instances; RunInstances wire-shape not received"
    exit 1
  fi
  scenario_log "ok: Moto recorded a created instance (RunInstances wire-shape received)"
}

# AWS / Moto: assert the created instance's UserData carries the BI1
# bootstrap (base64 → #cloud-config → /var/lib/ah/bootstrap.json).
scenario_assert_moto_carrier_roundtrip() {
  local mock_ip="$1" port="${2:-4566}"
  local iid ud decoded
  iid="$(curl -s -X POST "http://$mock_ip:$port/" -H "$_SC15_AWS_AUTH" \
    --data 'Action=DescribeInstances&Version=2016-11-15' \
    | grep -oE '<instanceId>i-[0-9a-f]+' | head -n1 | sed 's/<instanceId>//')"
  if [ -z "$iid" ]; then
    scenario_log "FAIL — no instance id to inspect for carrier"
    exit 1
  fi
  ud="$(curl -s -X POST "http://$mock_ip:$port/" -H "$_SC15_AWS_AUTH" \
    --data "Action=DescribeInstanceAttribute&Version=2016-11-15&InstanceId=$iid&Attribute=userData" \
    | grep -oE '<value>[^<]+' | head -n1 | sed 's/<value>//')"
  if [ -z "$ud" ]; then
    scenario_log "FAIL — instance $iid has no UserData; BI1 carrier not transmitted"
    exit 1
  fi
  decoded="$(printf '%s' "$ud" | base64 -d 2>/dev/null || true)"
  if ! printf '%s' "$decoded" | grep -q '/var/lib/ah/bootstrap.json'; then
    scenario_log "FAIL — UserData did not decode to a BI1 cloud-config carrier"
    exit 1
  fi
  scenario_log "ok: BI1 carrier round-tripped in UserData of $iid"
}

# wiremock clouds: assert the adapter's create-VM request was captured.
# Args: mock_ip port method path_substring
scenario_assert_wiremock_captured() {
  local mock_ip="$1" port="$2" method="$3" path_substr="$4"
  local reqs
  reqs="$(curl -s "http://$mock_ip:$port/__admin/requests")"
  if ! echo "$reqs" | jq -e --arg m "$method" --arg p "$path_substr" \
        '.requests[] | select(.request.method == $m and (.request.url | contains($p)))' \
        >/dev/null 2>&1; then
    scenario_log "FAIL — wiremock :$port captured no $method request to *$path_substr*"
    exit 1
  fi
  scenario_log "ok: wiremock :$port captured $method *$path_substr* (create wire-shape received)"
}

# wiremock clouds: assert a captured create request carried the BI1
# blob. Adapters send the carrier either as a raw cloud-config
# (contains the `/var/lib/ah/bootstrap.json` write_files path) or
# base64-encoded (which begins with `I2Nsb3VkLWNvbmZ`, the base64 of
# "#cloud-config"). Accept either form so the check is cloud-agnostic.
scenario_assert_wiremock_carrier() {
  local mock_ip="$1" port="$2"
  local bodies
  bodies="$(curl -s "http://$mock_ip:$port/__admin/requests" \
    | jq -r '.requests[].request.body // empty' 2>/dev/null)"
  if printf '%s' "$bodies" | grep -q '/var/lib/ah/bootstrap.json'; then
    scenario_log "ok: captured request carried the BI1 cloud-config carrier (raw)"
    return 0
  fi
  if printf '%s' "$bodies" | grep -q 'I2Nsb3VkLWNvbmZ'; then
    scenario_log "ok: captured request carried the BI1 cloud-config carrier (base64)"
    return 0
  fi
  scenario_log "FAIL — no captured request body carried the BI1 carrier"
  exit 1
}
