#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 — entrypoint for the NixOS-in-Incus E2E harness.
#
# Usage:
#   ./tests/sc15-incus/run.sh              # bring up cluster + run every scenario
#   ./tests/sc15-incus/run.sh <scenario>   # run a single scenario
#   ./tests/sc15-incus/run.sh --list       # list scenarios
#   ./tests/sc15-incus/run.sh --no-cleanup # leave cluster up after run
#
# Environment variables:
#   AH_SC15_INCUS_PROJECT  Incus project to use (default: ah-sc15).
#   AH_SC15_KEEP_CLUSTER   If set, skip teardown (alias for --no-cleanup).
#   AH_SC15_SKIP_KVM       If set, skip scenarios that require /dev/kvm.
#   AH_BIN                 Path to the ah binary on the host
#                          (default: $(which ah)).
#
# Idempotency: a re-run after a partial failure cleans up the
# project's instances before bringing things up again.

set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT="${AH_SC15_INCUS_PROJECT:-ah-sc15}"
KEEP_CLUSTER="${AH_SC15_KEEP_CLUSTER:-}"
SKIP_KVM="${AH_SC15_SKIP_KVM:-}"
AH_BIN="${AH_BIN:-$(command -v ah || true)}"

log() { printf '[sc15] %s\n' "$*" >&2; }
fail() {
  printf '[sc15:FAIL] %s\n' "$*" >&2
  exit 1
}

usage() {
  cat <<EOF >&2
Usage: $0 [--list|--no-cleanup|<scenario>]

Scenarios (under tests/sc15-incus/scenarios/):
$(ls "$HERE/scenarios" 2>/dev/null | sed 's/^/  /; s/\.sh$//' || echo "  (none yet)")

Set AH_SC15_KEEP_CLUSTER=1 to skip teardown.
Set AH_SC15_SKIP_KVM=1 to skip kvm-only scenarios.
EOF
}

list_scenarios() {
  ls "$HERE/scenarios" 2>/dev/null | sed 's/\.sh$//'
}

# Probe: is Incus present? If not, fail-skip cleanly so this script
# can be invoked from any platform (macOS dev box → exits with a
# clear message; Linux CI runner → proceeds normally).
probe_incus() {
  if ! command -v incus >/dev/null 2>&1; then
    log "incus binary not found on PATH — SC15 requires a Linux host with Incus installed."
    log "On macOS/Windows, push the change to CI to run the harness (the run-sc15-e2e label triggers it)."
    exit 78 # EX_CONFIG — \"configuration error\" per sysexits(3).
  fi
  if ! incus info >/dev/null 2>&1; then
    fail "incus daemon not reachable. Try 'sudo incus admin init --minimal' first."
  fi
  log "incus daemon reachable; using project '$PROJECT'."
}

probe_kvm() {
  if [ -e /dev/kvm ] && [ -r /dev/kvm ]; then
    log "/dev/kvm available; KubeVirt + Nomad-qemu scenarios will run."
    return 0
  fi
  log "/dev/kvm NOT available; the kubevirt-real + nomad-real-qemu scenarios will be skipped."
  return 1
}

ensure_project() {
  if ! incus project show "$PROJECT" >/dev/null 2>&1; then
    log "creating Incus project '$PROJECT'..."
    incus project create "$PROJECT" \
      -c features.images=true \
      -c features.profiles=true
  fi
  # Subsequent incus commands target the project.
  export INCUS_PROJECT="$PROJECT"
}

apply_profiles() {
  log "applying Incus profiles..."
  for f in "$HERE"/incus-profiles/*.yaml; do
    local name
    name="$(basename "$f" .yaml)"
    if incus profile show "$name" >/dev/null 2>&1; then
      incus profile edit "$name" <"$f"
    else
      incus profile create "$name" <"$f"
    fi
  done
}

launch_instance() {
  local name="$1"
  local profile="$2"
  # SC19: the Linux Containers simplestreams remote no longer publishes
  # a `nixos/unstable/cloud` variant — the plain `nixos/unstable` image
  # is the canonical alias. Operators can still override with arg $3.
  local image="${3:-images:nixos/unstable}"
  if incus list --format csv -c n | grep -qx "$name"; then
    log "instance '$name' already exists; skipping launch."
    return 0
  fi
  log "launching '$name' from '$image' with profile '$profile'..."
  incus launch "$image" "$name" --profile default --profile "$profile"
  # Wait for boot.
  for _ in $(seq 1 60); do
    if incus exec "$name" -- true >/dev/null 2>&1; then
      return 0
    fi
    sleep 1
  done
  fail "instance '$name' did not become ready within 60s"
}

bring_up_cluster() {
  ensure_project
  apply_profiles

  log "launching core cluster..."
  launch_instance ah-host ah-host
  launch_instance ah-executor-1 ah-executor
  launch_instance ah-executor-2 ah-executor
  # SC19: the per-role profile basenames in incus-profiles/ are
  # `mock-cloud.yaml`, `k3s.yaml`, and `nomad.yaml` (no `ah-cv-`
  # prefix). The earlier draft of this script used the longer names
  # that never made it into the profile files — pin the names here so
  # `apply_profiles`'s installed set matches what `launch_instance`
  # asks for.
  launch_instance mock-cloud mock-cloud

  log "launching k3s cluster..."
  launch_instance k3s-control-plane k3s
  launch_instance k3s-worker-1 k3s
  launch_instance k3s-worker-2 k3s

  log "launching Nomad cluster..."
  launch_instance nomad-server nomad
  launch_instance nomad-client-1 nomad
  launch_instance nomad-client-2 nomad

  log "cluster up; current instances:"
  incus list -c ns4
}

run_scenario() {
  local name="$1"
  local script="$HERE/scenarios/$name.sh"
  if [ ! -f "$script" ]; then
    fail "scenario '$name' not found at $script"
  fi
  log "running scenario: $name"
  set +e
  AH_BIN="$AH_BIN" INCUS_PROJECT="$PROJECT" bash "$script"
  local rc=$?
  set -e
  case "$rc" in
  0)
    printf 'PASS sc15:%s\n' "$name"
    return 0
    ;;
  77)
    # POSIX SKIP convention (Autotest, sysexits(3)).  Per
    # SC15 scenario contract: a scenario emits `exit 77`
    # together with a one-line "SKIP — <reason>" prefix to
    # the log when a host-side prerequisite (docker daemon,
    # /dev/kvm, etc.) is absent.  We treat the run as
    # non-failing so the rest of the suite continues.
    printf 'SKIP sc15:%s\n' "$name"
    return 0
    ;;
  *)
    printf 'FAIL sc15:%s (exit %d)\n' "$name" "$rc"
    return 1
    ;;
  esac
}

run_all_scenarios() {
  local rc=0
  local has_kvm=0
  probe_kvm && has_kvm=1
  for s in $(list_scenarios); do
    case "$s" in
    kubevirt-real | nomad-real-qemu)
      if [ -n "$SKIP_KVM" ] || [ "$has_kvm" -ne 1 ]; then
        printf 'SKIP sc15:%s (no /dev/kvm)\n' "$s"
        continue
      fi
      ;;
    esac
    if ! run_scenario "$s"; then
      rc=1
    fi
  done
  return "$rc"
}

teardown() {
  if [ -n "$KEEP_CLUSTER" ]; then
    log "AH_SC15_KEEP_CLUSTER set; leaving cluster up."
    return 0
  fi
  log "tearing down cluster..."
  bash "$HERE/cleanup.sh" || true
}

main() {
  if [ "$#" -gt 0 ] && [ "$1" = "--list" ]; then
    list_scenarios
    exit 0
  fi
  if [ "$#" -gt 0 ] && [ "$1" = "--no-cleanup" ]; then
    KEEP_CLUSTER=1
    shift
  fi
  if [ -z "$AH_BIN" ] || [ ! -x "$AH_BIN" ]; then
    fail "ah binary not found; set AH_BIN= or add 'ah' to PATH"
  fi
  probe_incus
  trap teardown EXIT

  bring_up_cluster

  if [ "$#" -eq 0 ]; then
    run_all_scenarios
  else
    run_scenario "$1"
  fi
}

if [ "${BASH_SOURCE[0]}" = "${0}" ]; then
  main "$@"
fi
