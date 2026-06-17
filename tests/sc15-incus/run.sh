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
#   ./tests/sc15-incus/run.sh --base-family={nixos|ubuntu} ...
#                                          # pick the SC27 base-image family
#                                          # (default: nixos).
#
# Environment variables:
#   AH_SC15_INCUS_PROJECT  Incus project to use (default: ah-sc15).
#   AH_SC15_KEEP_CLUSTER   If set, skip teardown (alias for --no-cleanup).
#   AH_SC15_SKIP_KVM       If set, skip scenarios that require /dev/kvm.
#   AH_SC15_BASE_FAMILY    SC27 base family: nixos | ubuntu (default: nixos).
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
BASE_FAMILY="${AH_SC15_BASE_FAMILY:-nixos}"
# SC29 (§2): AH_BIN is the `ah` path *inside* the role containers
# (scenarios `incus exec ah-host -- "$AH_BIN" …`), not a host path. The
# nixos role images install `ah` system-wide at
# /run/current-system/sw/bin/ah. Override for the ubuntu family / a
# custom layout.
AH_BIN="${AH_BIN:-/run/current-system/sw/bin/ah}"

log() { printf '[sc15] %s\n' "$*" >&2; }
fail() {
  printf '[sc15:FAIL] %s\n' "$*" >&2
  exit 1
}

usage() {
  cat <<EOF >&2
Usage: $0 [--list|--no-cleanup|--base-family={nixos|ubuntu}|<scenario>]

Scenarios (under tests/sc15-incus/scenarios/):
$(ls "$HERE/scenarios" 2>/dev/null | sed 's/^/  /; s/\.sh$//' || echo "  (none yet)")

Set AH_SC15_KEEP_CLUSTER=1 to skip teardown.
Set AH_SC15_SKIP_KVM=1 to skip kvm-only scenarios.
Set AH_SC15_BASE_FAMILY={nixos|ubuntu} to pick the SC27 base image
family that the launched cluster boots from. Default: nixos.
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

# SC29 (§2): host-side prerequisites for running k3s/Nomad inside Incus
# containers + DHCP on the harness bridge. Best-effort via sudo; each is
# idempotent and a warning is logged (not a hard fail) if sudo is
# unavailable, so the harness still runs on a host where these are
# already provided declaratively (e.g. NixOS `boot.kernel.sysctl` +
# `networking.firewall.trustedInterfaces`).
#
#   - kubelet's ContainerManager aborts if it cannot WRITE these sysctls
#     (read-only /proc/sys in the container). Presetting them on the host
#     to kubelet's desired values makes kubelet read-match-skip the write.
#   - the NixOS host firewall drops DHCP on the `lxdbr0` bridge unless the
#     interface is trusted; without a lease the instances get no IPv4.
#   - flannel needs the `vxlan` module loaded on the host (modules are not
#     namespaced, so the container cannot load it itself).
host_prep() {
  local sudo=""
  command -v sudo >/dev/null 2>&1 && sudo -n true 2>/dev/null && sudo="sudo"
  if [ -z "$sudo" ]; then
    log "host_prep: passwordless sudo unavailable — assuming the host already provides the k3s sysctls, lxdbr0 firewall trust, and vxlan module."
    return 0
  fi
  $sudo sysctl -q -w vm.overcommit_memory=1 kernel.panic=10 kernel.panic_on_oops=1 2>/dev/null || \
    log "host_prep: could not set kubelet sysctls (k3s kubelet may fail to start)"
  $sudo modprobe vxlan 2>/dev/null || true
  if command -v nft >/dev/null 2>&1; then
    $sudo nft list chain inet nixos-fw input 2>/dev/null | grep -q 'iifname "lxdbr0"' || \
      $sudo nft insert rule inet nixos-fw input iifname '"lxdbr0"' accept 2>/dev/null || \
      log "host_prep: could not add lxdbr0 firewall trust (instances may not get DHCP leases)"
  fi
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

# SC29 (§2): the role profiles attach `eth0` to `lxdbr0` (the legacy LXD
# default). `incus admin init` creates `incusbr0` instead, so create
# `lxdbr0` on demand if it is missing. Networks are project-agnostic, so
# create it in the default project.
ensure_bridge() {
  local bridge="lxdbr0"
  if ! incus network show "$bridge" --project default >/dev/null 2>&1; then
    log "creating Incus bridge '$bridge'..."
    # Explicit subnet: `ipv4.address=auto` can hang probing for a free
    # range on some hosts.
    incus network create "$bridge" --project default \
      ipv4.address="${AH_SC15_BRIDGE_CIDR:-10.99.0.1/24}" ipv4.nat=true ipv6.address=none
  fi
  # The role configs/profiles refer to peers as `<host>.lxd` (e.g.
  # nomad clients join `nomad-server.lxd:4647`). Incus's managed bridge
  # serves DNS under the `.incus` domain by default, so pin `.lxd` here
  # or those names never resolve and cross-node join fails.
  incus network set "$bridge" --project default dns.domain lxd 2>/dev/null || true
}

apply_profiles() {
  # SC27: apply ONLY the active base-family's profile variants so
  # the per-instance --profile arg resolves to a freshly synced YAML.
  # The inactive family's profiles are left in place from a prior
  # run; cleanup.sh garbage-collects them.
  log "applying Incus profiles for base-family '$BASE_FAMILY'..."
  for f in "$HERE"/incus-profiles/*-"$BASE_FAMILY".yaml; do
    [ -f "$f" ] || continue
    local name
    name="$(basename "$f" .yaml)"
    if incus profile show "$name" >/dev/null 2>&1; then
      incus profile edit "$name" <"$f"
    else
      incus profile create "$name" <"$f"
    fi
  done
}

# SC27: resolve the image alias for the active family. The SC15
# build-base-images.sh wrapper imports the per-family images under
# these aliases. Operators can override on a per-instance basis via
# launch_instance's third arg.
default_image_for_family() {
  case "$BASE_FAMILY" in
  nixos) printf '%s\n' "ah-linux-nixos-base" ;;
  ubuntu) printf '%s\n' "ah-linux-ubuntu-base" ;;
  *) fail "unsupported --base-family: $BASE_FAMILY (expected nixos|ubuntu)" ;;
  esac
}

# Fallback image used when the family-specific alias is not present
# locally (i.e. operator skipped build-base-images.sh and wants the
# legacy 'stock NixOS unstable' container for pure substrate-readiness
# debugging). The fallback exists ONLY for the nixos family because
# the ubuntu family has no stock equivalent that ships `ah`.
fallback_image_for_family() {
  case "$BASE_FAMILY" in
  nixos) printf '%s\n' "images:nixos/unstable" ;;
  ubuntu) printf '%s\n' "images:ubuntu/24.04" ;;
  *) printf '%s\n' "" ;;
  esac
}

launch_instance() {
  local name="$1"
  local role="$2"
  local profile="${role}-${BASE_FAMILY}"
  local image="${3:-}"
  if [ -z "$image" ]; then
    # SC29 (§2): prefer the per-role image `sc15-<role>` built by
    # scripts/build-role-images.sh (carries the role's services —
    # k3s / nomad / wiremock / ah server). Fall back to the family
    # base image, then the stock distro image so substrate-readiness
    # probes still run without any pre-built AH image.
    local role_alias="sc15-${role}"
    local preferred
    preferred="$(default_image_for_family)"
    if incus image list --format csv -c l 2>/dev/null | grep -qx "$role_alias"; then
      image="$role_alias"
    elif incus image list --format csv -c l 2>/dev/null | grep -qx "$preferred"; then
      image="$preferred"
      log "per-role image '$role_alias' not found — using base image '$image' (role services will be absent; run scripts/build-role-images.sh)"
    else
      image="$(fallback_image_for_family)"
      log "image alias '$role_alias'/'$preferred' not found locally — falling back to '$image' (run scripts/build-role-images.sh)"
    fi
  fi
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
  ensure_bridge
  apply_profiles

  # SC29 (§2): pass the explicit per-config `sc15-<config>` image to
  # each instance — the instance/profile name ("k3s", "nomad") is not
  # 1:1 with the role config (k3s-control vs k3s-worker, nomad-server
  # vs nomad-client), so the image cannot be derived from the role arg
  # alone.
  log "launching core cluster (base-family=$BASE_FAMILY)..."
  launch_instance ah-host ah-host sc15-ah-host
  launch_instance ah-executor-1 ah-executor sc15-ah-executor
  launch_instance ah-executor-2 ah-executor sc15-ah-executor
  launch_instance mock-cloud mock-cloud sc15-mock-cloud

  log "launching k3s cluster..."
  launch_instance k3s-control-plane k3s sc15-k3s-control
  launch_instance k3s-worker-1 k3s sc15-k3s-worker
  launch_instance k3s-worker-2 k3s sc15-k3s-worker

  log "launching Nomad cluster..."
  launch_instance nomad-server nomad sc15-nomad-server
  launch_instance nomad-client-1 nomad sc15-nomad-client
  launch_instance nomad-client-2 nomad sc15-nomad-client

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
  # Parse early flags. We loop so the order of --no-cleanup,
  # --base-family, --list is not significant.
  while [ "$#" -gt 0 ]; do
    case "$1" in
    --list)
      list_scenarios
      exit 0
      ;;
    --no-cleanup)
      KEEP_CLUSTER=1
      shift
      ;;
    --base-family=*)
      BASE_FAMILY="${1#--base-family=}"
      shift
      ;;
    --base-family)
      BASE_FAMILY="$2"
      shift 2
      ;;
    --help | -h)
      usage
      exit 0
      ;;
    *)
      break
      ;;
    esac
  done

  case "$BASE_FAMILY" in
  nixos | ubuntu) ;;
  *) fail "unsupported --base-family: $BASE_FAMILY (expected nixos|ubuntu)" ;;
  esac
  log "SC27 base-family: $BASE_FAMILY"

  # AH_BIN is validated inside the container after bring-up (it is an
  # in-container path), not on the host.
  if [ -z "$AH_BIN" ]; then
    fail "AH_BIN is empty; set AH_BIN to the in-container ah path"
  fi
  probe_incus
  host_prep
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
