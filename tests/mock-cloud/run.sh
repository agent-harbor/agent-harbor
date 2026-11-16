#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Host-process cloud-adapter mock harness.
#
# Verifies that every SC13 cloud adapter emits the correct create-VM
# request and carries the BI1 bootstrap blob, by driving `ah <agent>
# --sandbox vm --vm-orchestrator <cloud>` against mock cloud APIs that
# run as plain host processes (Moto for AWS EC2; wiremock for the rest).
# No Incus / NixOS images are involved — that apparatus is reserved for
# the SC15 harness, which exercises real substrates (k3s, Nomad,
# OpenStack-real) that run actual agent sessions.
#
# Usage:
#   tests/mock-cloud/run.sh             # all clouds
#   tests/mock-cloud/run.sh aws gcp     # selected clouds
#   tests/mock-cloud/run.sh --list
#
# Env:
#   AH_BIN   path to the `ah` binary (default: nix build .#agent-harbor,
#            falling back to a pre-built ./target/{debug,release}/ah).
#   MOCK_HOST  interface the mocks bind/are dialed on (default 127.0.0.1).

set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "$HERE/../.." && pwd)"
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO/target}"
MOCK_HOST="${MOCK_HOST:-127.0.0.1}"

log() { printf '[mock-cloud] %s\n' "$*" >&2; }
fail() {
  printf '[mock-cloud:FAIL] %s\n' "$*" >&2
  exit 1
}

# cloud -> port (aws is Moto; the rest are wiremock).
PORT_aws=4566 PORT_gcp=4567 PORT_azure=4568 PORT_oci=4569
PORT_hetzner=4570 PORT_digitalocean=4571 PORT_ovh=4572 PORT_openstack=4573
WIREMOCK_CLOUDS="gcp azure oci hetzner digitalocean ovh openstack"
ALL_CLOUDS="aws $WIREMOCK_CLOUDS"

list_scenarios() { for c in $ALL_CLOUDS; do echo "$c"; done; }

resolve_ah_bin() {
  if [ -n "${AH_BIN:-}" ]; then
    echo "$AH_BIN"
    return
  fi
  for cand in "$TARGET_ROOT/debug/ah" "$TARGET_ROOT/release/ah"; do
    if [ -x "$cand" ]; then
      log "AH_BIN unset; using pre-built $cand" >&2
      echo "$cand"
      return
    fi
  done
  log "building ah via nix (.#agent-harbor)..." >&2
  local store_path build_status
  if store_path=$(nix build "$REPO#agent-harbor" --no-link --print-out-paths); then
    :
  else
    build_status=$?
    log "nix failed to build .#agent-harbor (exit $build_status)"
    return "$build_status"
  fi
  if [[ -z "$store_path" ]]; then
    log "nix returned an empty .#agent-harbor output path"
    return 1
  fi
  printf '%s/bin/ah\n' "$store_path"
}

PIDS=()
WORKDIR=""
cleanup() {
  for p in "${PIDS[@]:-}"; do kill "$p" 2>/dev/null || true; done
  if [ -n "${AH_MOCK_BIN:-}" ] && [ -x "${AH_MOCK_BIN:-}" ]; then
    "$AH_MOCK_BIN" daemon stop 2>/dev/null || true
  fi
  [ -n "$WORKDIR" ] && rm -rf "$WORKDIR" 2>/dev/null || true
}
trap cleanup EXIT

wait_port() { # host port timeout_s
  local h="$1" p="$2" t="${3:-30}"
  for _ in $(seq 1 "$t"); do
    if curl -s -o /dev/null "http://$h:$p/__admin/mappings" 2>/dev/null ||
      curl -s -o /dev/null "http://$h:$p/" 2>/dev/null; then return 0; fi
    sleep 1
  done
  return 1
}

start_mocks() {
  log "building mock tools (nix-build mocks.nix)..."
  local tools
  tools="$(nix-build --no-out-link "$HERE/mocks.nix")" || fail "could not build mock tools"
  # Reuse the mock env's python (stdlib only) for the PTY launcher.
  export PTY_PYTHON="$tools/bin/moto-python"
  WORKDIR="$(mktemp -d)"

  # Moto (AWS EC2) on :$PORT_aws.
  log "starting Moto on :$PORT_aws"
  "$tools/bin/moto-python" -m moto.server -p "$PORT_aws" -H "$MOCK_HOST" \
    >"$WORKDIR/moto.log" 2>&1 &
  PIDS+=("$!")

  # wiremock per cloud, each seeded with its mapping corpus.
  local c port
  for c in $WIREMOCK_CLOUDS; do
    eval "port=\$PORT_$c"
    mkdir -p "$WORKDIR/$c/mappings"
    if [ -d "$HERE/mappings/$c" ]; then
      cp "$HERE/mappings/$c"/*.json "$WORKDIR/$c/mappings/" 2>/dev/null || true
    fi
    log "starting wiremock for $c on :$port"
    "$tools/bin/wiremock-java" -Xmx64m -jar "$tools/share/wiremock-standalone.jar" \
      --port "$port" --root-dir "$WORKDIR/$c" >"$WORKDIR/$c.log" 2>&1 &
    PIDS+=("$!")
  done

  # Readiness.
  wait_port "$MOCK_HOST" "$PORT_aws" 30 || fail "Moto did not come up"
  for c in $WIREMOCK_CLOUDS; do
    eval "port=\$PORT_$c"
    wait_port "$MOCK_HOST" "$port" 30 || fail "wiremock for $c (:$port) did not come up"
  done

  # Seed Moto with a tagged AH base AMI so the adapter's DescribeImages
  # base-image resolution returns a concrete ami-…. It carries the tags the
  # launcher selects by, and an EC2 architecture, which the launcher checks
  # too (specs/Cloud-VM-Adapters.md § "Base image lookup"). Moto's
  # RegisterImage keeps no architecture, so the AMI is made the way a real
  # one is: CreateImage from an instance of one of Moto's x86_64 AMIs. That
  # instance is terminated and carries no `ah-vm-id` tag, which the
  # scenarios' assertions filter on, so it is never taken for the launch.
  local auth='Authorization: AWS4-HMAC-SHA256 Credential=test/20260101/us-east-1/ec2/aws4_request'
  local moto="http://$MOCK_HOST:$PORT_aws/"
  local base seed ami
  base="$(curl -s -X POST "$moto" -H "$auth" \
    --data 'Action=DescribeImages&Version=2016-11-15&Owner.1=amazon&Filter.1.Name=architecture&Filter.1.Value.1=x86_64' |
    sed -n 's/.*<imageId>\(ami-[0-9a-f]*\)<.*/\1/p' | sed -n 1p)"
  [ -n "$base" ] || fail "Moto lists no x86_64 AMI to build the seed AMI from"
  seed="$(curl -s -X POST "$moto" -H "$auth" \
    --data "Action=RunInstances&Version=2016-11-15&ImageId=$base&MinCount=1&MaxCount=1" |
    grep -oE '<instanceId>i-[0-9a-f]+' | head -n1 | sed 's/<instanceId>//')"
  [ -n "$seed" ] || fail "could not start the seed instance in Moto"
  ami="$(curl -s -X POST "$moto" -H "$auth" \
    --data "Action=CreateImage&Version=2016-11-15&InstanceId=$seed&Name=agent-harbor-base-x86_64-2026.11.15" |
    grep -oE 'ami-[0-9a-f]+' | head -n1)"
  [ -n "$ami" ] || fail "could not create the seed AMI in Moto"
  curl -sf -o /dev/null -X POST "$moto" -H "$auth" \
    --data "Action=TerminateInstances&Version=2016-11-15&InstanceId.1=$seed"
  curl -sf -o /dev/null -X POST "$moto" -H "$auth" \
    --data "Action=CreateTags&Version=2016-11-15&ResourceId.1=$ami&Tag.1.Key=ah-name&Tag.1.Value=agent-harbor-base-x86_64&Tag.2.Key=ah-channel&Tag.2.Value=stable&Tag.3.Key=ah-arch&Tag.3.Value=x86_64&Tag.4.Key=ah-version&Tag.4.Value=2026.11.15"
  log "Moto seeded with AH base AMI $ami"
}

run_scenario() {
  local name="$1"
  local script="$HERE/scenarios/$name.sh"
  [ -f "$script" ] || fail "scenario '$name' not found"
  log "running scenario: $name"
  set +e
  AH_MOCK_BIN="$AH_MOCK_BIN" MOCK_HOST="$MOCK_HOST" PTY_PYTHON="$PTY_PYTHON" MOCK_WORKDIR="$WORKDIR" bash "$script"
  local rc=$?
  set -e
  case "$rc" in
  0)
    printf 'PASS mock-cloud:%s\n' "$name"
    return 0
    ;;
  *)
    printf 'FAIL mock-cloud:%s (exit %d)\n' "$name" "$rc"
    return 1
    ;;
  esac
}

main() {
  case "${1:-}" in
  --list)
    list_scenarios
    exit 0
    ;;
  --help | -h)
    sed -n '2,30p' "$0"
    exit 0
    ;;
  esac

  command -v nix >/dev/null 2>&1 || fail "nix not on PATH"
  command -v jq >/dev/null 2>&1 || fail "jq not on PATH"

  local resolve_status
  if AH_MOCK_BIN="$(resolve_ah_bin)"; then
    :
  else
    resolve_status=$?
    log "could not resolve ah binary (exit $resolve_status)"
    return "$resolve_status"
  fi
  [ -x "$AH_MOCK_BIN" ] || fail "ah binary '$AH_MOCK_BIN' is not executable"
  log "ah binary: $AH_MOCK_BIN"
  # `ah` reads the `AH_BIN` env var and re-execs through it; keep it out
  # of the scenario/ah environment (we pass the path as AH_MOCK_BIN).
  unset AH_BIN

  # Isolate ah state from the developer's real config/daemon.
  export AH_HOME="$(mktemp -d)"
  trap 'cleanup; rm -rf "$AH_HOME" 2>/dev/null || true' EXIT

  # Export mock cloud endpoints and credentials so any background daemon
  # spawned during the test run inherits all mock cloud configurations.
  export TERM=xterm
  export AH_VM_ENROLLMENT_TIMEOUT_MS=3000
  export JAVA_TOOL_OPTIONS="-Xmx64m"
  export AWS_ACCESS_KEY_ID=test AWS_SECRET_ACCESS_KEY=test AWS_REGION=us-east-1
  export AWS_EC2_ENDPOINT="http://$MOCK_HOST:$PORT_aws"
  export GOOGLE_CLOUD_PROJECT=ah-test-project GCP_ZONE=us-central1-a
  export GCP_COMPUTE_ENDPOINT="http://$MOCK_HOST:$PORT_gcp"
  export AZURE_SUBSCRIPTION_ID=00000000-0000-0000-0000-000000000000
  export AZURE_RESOURCE_GROUP=ah-rg AZURE_LOCATION=eastus AZURE_ACCESS_TOKEN=ah-mock-token
  export AZURE_ENDPOINT="http://$MOCK_HOST:$PORT_azure"
  export OCI_TENANCY_OCID=ocid1.tenancy.oc1..ahmock OCI_COMPARTMENT_OCID=ocid1.compartment.oc1..ahmock OCI_REGION=us-ashburn-1
  export OCI_ENDPOINT="http://$MOCK_HOST:$PORT_oci"
  export HCLOUD_TOKEN=test-token HCLOUD_LOCATION=fsn1
  export HCLOUD_ENDPOINT="http://$MOCK_HOST:$PORT_hetzner/v1"
  export DIGITALOCEAN_TOKEN=test-token DO_REGION=nyc3
  export DO_ENDPOINT="http://$MOCK_HOST:$PORT_digitalocean/v2"
  export OVH_APPLICATION_KEY=test-appkey OVH_APPLICATION_SECRET=test-appsecret OVH_CONSUMER_KEY=test-consumer OVH_PROJECT_ID=project-test OVH_REGION=GRA
  export OVH_ENDPOINT="http://$MOCK_HOST:$PORT_ovh"
  export OS_PROJECT_NAME=ah-mock OS_USERNAME=ah-mock OS_PASSWORD=ah-mock OS_REGION_NAME=RegionOne
  export OS_AUTH_URL="http://$MOCK_HOST:$PORT_openstack/v3" OS_NOVA_ENDPOINT="http://$MOCK_HOST:$PORT_openstack"

  start_mocks

  local targets="$ALL_CLOUDS"
  [ "$#" -gt 0 ] && targets="$*"

  local rc=0
  for c in $targets; do
    run_scenario "$c" || rc=1
  done
  log "done (rc=$rc)"
  return "$rc"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  main "$@"
fi
