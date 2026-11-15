#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Shared helpers for the host-process cloud-adapter mock lanes.
# Sourced by every tests/mock-cloud/scenarios/*.sh script.
#
# These lanes verify, against mock cloud APIs running as ordinary host
# processes (Moto for AWS EC2, wiremock for the rest), that each SC13
# adapter emits the correct create-VM request and carries the BI1
# bootstrap blob. No real VM is created and no Incus container is
# involved — the live-agent path (enrollment → agent_exited → AHR) is
# the job of the SC15 Incus harness, which is reserved for real
# substrates (k3s, Nomad, OpenStack-real).

set -euo pipefail

# Path to the `ah` binary under test, and the host the mocks listen on.
# NB: do NOT name this `AH_BIN` — `ah` itself reads the `AH_BIN`
# environment variable and re-execs through it (agent launcher / sandbox
# / multiplexer), so leaking it into ah's environment makes ah re-invoke
# itself with argv[0] as a subcommand ("unrecognized subcommand …/ah").
AH_MOCK_BIN="${AH_MOCK_BIN:?AH_MOCK_BIN must point to the ah binary}"
MOCK_HOST="${MOCK_HOST:-127.0.0.1}"
SC15_SCENARIO_NAME="${SC15_SCENARIO_NAME:-?}"
LAUNCH_TIMEOUT="${MOCK_LAUNCH_TIMEOUT:-15}"

scenario_log() {
  printf '[mock:%s] %s\n' "$SC15_SCENARIO_NAME" "$*" >&2
}

# python3 (stdlib only) + the PTY launcher next to this file.
PTY_PYTHON="${PTY_PYTHON:-python3}"
PTYRUN="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/ptyrun.py"

# Launch `ah codex --sandbox vm --vm-orchestrator <orch>` attached to a
# fixed-size PTY (the TUI needs a real terminal; a 0x0 winsize panics
# the vt100 grid), bounded so the doomed enrollment wait can't hang.
# argv is passed verbatim through ptyrun.py — no shell re-parsing. The
# carrier-bearing create_vm fires during session start, before the
# enrollment wait + temporary-VM cleanup, so the request lands at the
# mock regardless of the (expected) non-zero exit. Caller sets the
# per-cloud env vars before invoking.
scenario_launch() {
  local orch="$1"
  local logfile="${MOCK_WORKDIR:-/tmp}/ah-$orch.log"
  if [ -n "${MOCK_DEBUG:-}" ]; then
    timeout "$LAUNCH_TIMEOUT" "$PTY_PYTHON" "$PTYRUN" \
      "$AH_MOCK_BIN" codex --sandbox-type vm --vm-orchestrator "$orch" \
      "say hello and exit" --output-format json || true
  else
    timeout "$LAUNCH_TIMEOUT" "$PTY_PYTHON" "$PTYRUN" \
      "$AH_MOCK_BIN" codex --sandbox-type vm --vm-orchestrator "$orch" \
      "say hello and exit" --output-format json >"$logfile" 2>&1 || true
  fi
}

# Dummy SigV4-shaped header; Moto ignores the signature but wants the form.
_MOCK_AWS_AUTH='Authorization: AWS4-HMAC-SHA256 Credential=test/20260101/us-east-1/ec2/aws4_request'

# AWS / Moto: assert RunInstances created at least one instance.
scenario_assert_moto_instance_created() {
  local port="${1:-4566}"
  local resp
  # Only instances an AH launch tagged (`ah-vm-id`), so the seed instance the
  # harness made its AMI from never counts.
  resp="$(curl -s -X POST "http://$MOCK_HOST:$port/" -H "$_MOCK_AWS_AUTH" \
    --data 'Action=DescribeInstances&Version=2016-11-15&Filter.1.Name=tag-key&Filter.1.Value.1=ah-vm-id')"
  if ! echo "$resp" | grep -qE '<instanceId>i-'; then
    scenario_log "FAIL — Moto has no instances; RunInstances wire-shape not received"
    local logfile="${MOCK_WORKDIR:-/tmp}/ah-aws-ec2.log"
    if [ -f "$logfile" ]; then
      scenario_log "--- ah output ($logfile) ---"
      tail -n 30 "$logfile" >&2 || true
      scenario_log "----------------------------"
    fi
    exit 1
  fi
  scenario_log "ok: Moto recorded a created instance (RunInstances wire-shape received)"
}

# AWS / Moto: assert the created instance's UserData carries the BI1
# bootstrap (base64 → #cloud-config → /var/lib/ah/bootstrap.json).
scenario_assert_moto_carrier_roundtrip() {
  local port="${1:-4566}"
  local iid ud decoded
  iid="$(curl -s -X POST "http://$MOCK_HOST:$port/" -H "$_MOCK_AWS_AUTH" \
    --data 'Action=DescribeInstances&Version=2016-11-15&Filter.1.Name=tag-key&Filter.1.Value.1=ah-vm-id' |
    grep -oE '<instanceId>i-[0-9a-f]+' | head -n1 | sed 's/<instanceId>//')"
  if [ -z "$iid" ]; then
    scenario_log "FAIL — no instance id to inspect for carrier"
    exit 1
  fi
  ud="$(curl -s -X POST "http://$MOCK_HOST:$port/" -H "$_MOCK_AWS_AUTH" \
    --data "Action=DescribeInstanceAttribute&Version=2016-11-15&InstanceId=$iid&Attribute=userData" |
    grep -oE '<value>[^<]+' | head -n1 | sed 's/<value>//')"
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
# Args: port method path_substring
scenario_assert_wiremock_captured() {
  local port="$1" method="$2" path_substr="$3"
  local reqs
  reqs="$(curl -s "http://$MOCK_HOST:$port/__admin/requests")"
  if ! echo "$reqs" | jq -e --arg m "$method" --arg p "$path_substr" \
    '.requests[] | select(.request.method == $m and (.request.url | contains($p)))' \
    >/dev/null 2>&1; then
    scenario_log "FAIL — wiremock :$port captured no $method request to *$path_substr*"
    local logfile="${MOCK_WORKDIR:-/tmp}/ah-$SC15_SCENARIO_NAME.log"
    if [ -f "$logfile" ]; then
      scenario_log "--- ah output ($logfile) ---"
      tail -n 30 "$logfile" >&2 || true
      scenario_log "----------------------------"
    fi
    scenario_log "--- wiremock requests ($port) ---"
    echo "$reqs" >&2
    scenario_log "--------------------------------"
    exit 1
  fi
  scenario_log "ok: wiremock :$port captured $method *$path_substr* (create wire-shape received)"
}

# wiremock clouds: assert a captured create request carried the BI1
# blob, sent either as a raw cloud-config (contains the
# `/var/lib/ah/bootstrap.json` write_files path) or base64-encoded
# (begins with `I2Nsb3VkLWNvbmZ`, the base64 of "#cloud-config").
scenario_assert_wiremock_carrier() {
  local port="$1"
  local bodies
  bodies="$(curl -s "http://$MOCK_HOST:$port/__admin/requests" |
    jq -r '.requests[].request.body // empty' 2>/dev/null)"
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
