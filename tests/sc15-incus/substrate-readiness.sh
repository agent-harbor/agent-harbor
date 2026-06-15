#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC19 — SC15 substrate-readiness probe.
#
# Runs three minimal-workload smoke checks against the Linux substrates
# the SC15 harness depends on:
#
#   1. Incus  — launches a stock ubuntu/24.04 container, execs a
#                hello-world inside it, deletes the instance.
#   2. K3s    — kubectl-runs a busybox Pod with `restartPolicy=Never`,
#                waits for `phase=Succeeded`, prints the captured log
#                line, deletes the Pod.
#   3. Nomad  — submits a `raw_exec` batch job with explicit minimal
#                resources, waits for the allocation to complete,
#                prints its stdout, purges the job.
#
# This is the precondition for the full `run.sh <scenario>` runs:
# if the three checks pass on a fresh Linux host, the SC15 scenarios
# can drive `ah codex --sandbox-type {vm,devcontainer}` against real
# Incus / k3s / Nomad backends (the SC14 + SC10 adapters).
#
# Why this script exists separately from `run.sh`:
# - `run.sh` brings up the full 9-instance NixOS-in-Incus cluster and
#   then drives `ah codex` against it.  Both halves require a built
#   `ah` binary for the cluster's target arch, NixOS Incus images,
#   and a working profile/network layout.
# - This script depends only on the three substrate daemons being
#   installed (`incus`, `k3s`/`kubectl`, `nomad`) — exactly what an
#   operator gets from following the SC19 contributor setup.
# - Failures here are upstream-of-`run.sh`; passing them is a
#   prerequisite for any of `run.sh`'s scenarios to make sense.

set -euo pipefail

log() { printf '[sc15:substrate] %s\n' "$*" >&2; }
fail() {
  printf '[sc15:substrate:FAIL] %s\n' "$*" >&2
  exit 1
}

if [ "$(id -u)" = "0" ]; then
  SUDO=""
else
  SUDO=sudo
fi

require() {
  command -v "$1" >/dev/null 2>&1 || fail "missing tool: $1"
}

probe_incus() {
  require incus
  log "INCUS — launching sc19-incus-test (images:ubuntu/24.04)"
  $SUDO incus launch images:ubuntu/24.04 sc19-incus-test --quiet
  # Container userspace may take a beat to come up after `launch` returns.
  for _ in $(seq 1 30); do
    if $SUDO incus exec sc19-incus-test -- true >/dev/null 2>&1; then break; fi
    sleep 1
  done
  local out
  out="$($SUDO incus exec sc19-incus-test -- sh -c 'echo hello-from-incus; uname -m' 2>&1)"
  $SUDO incus delete -f sc19-incus-test >/dev/null
  echo "$out" | grep -q hello-from-incus || fail "incus exec did not emit greeting"
  log "INCUS — OK ($(echo "$out" | tr '\n' ' '))"
}

probe_k3s() {
  require kubectl
  log "K3S — running sc19-k3s-pod (busybox)"
  $SUDO kubectl run sc19-k3s-pod \
    --image=docker.io/library/busybox:1.36 \
    --restart=Never \
    --command -- sh -c 'echo hello-from-k3s; uname -m' >/dev/null
  local phase=""
  for _ in $(seq 1 60); do
    phase="$($SUDO kubectl get pod sc19-k3s-pod -o jsonpath='{.status.phase}' 2>/dev/null || true)"
    [ "$phase" = "Succeeded" ] && break
    [ "$phase" = "Failed" ] && break
    sleep 2
  done
  local logs
  logs="$($SUDO kubectl logs sc19-k3s-pod 2>&1 || true)"
  $SUDO kubectl delete pod sc19-k3s-pod --now >/dev/null
  [ "$phase" = "Succeeded" ] || fail "k3s pod did not reach Succeeded (phase=$phase)"
  echo "$logs" | grep -q hello-from-k3s || fail "k3s pod logs missing greeting"
  log "K3S — OK ($(echo "$logs" | tr '\n' ' '))"
}

probe_nomad() {
  require nomad
  log "NOMAD — submitting sc19-test raw_exec batch job"
  local tmpfile
  tmpfile="$(mktemp)"
  cat >"$tmpfile" <<'EOF'
job "sc19-test" {
  type = "batch"
  group "g" {
    task "echo" {
      driver = "raw_exec"
      config {
        command = "sh"
        args    = ["-c", "echo hello-from-nomad; uname -m"]
      }
      resources {
        cpu    = 100
        memory = 32
      }
    }
  }
}
EOF
  local run_out
  run_out="$($SUDO nomad job run "$tmpfile" 2>&1)" || {
    rm -f "$tmpfile"
    printf '[sc15:substrate:diag] nomad job run output:\n%s\n' "$run_out" >&2
    fail "nomad job run failed — see diag block above. Common causes on a stock Linux host: (a) raw_exec driver disabled (add plugin \"raw_exec\" { config { enabled = true } } to /etc/nomad.d/), (b) CPU exhausted on aarch64 where /proc/cpuinfo lacks 'cpu MHz' (add client { cpu_total_compute = 4000 } to /etc/nomad.d/), (c) systemctl start nomad never run."
  }
  rm -f "$tmpfile"
  # SC26: the eval-finished message can arrive before the alloc
  # appears in `nomad job allocs`; also surface a placement-failure
  # diagnostic by looking at `nomad job status sc19-test` if no alloc
  # shows up within budget.
  local alloc=""
  for _ in $(seq 1 30); do
    alloc="$(nomad job allocs -json sc19-test 2>/dev/null | jq -r '.[0].ID' 2>/dev/null || true)"
    [ -n "$alloc" ] && [ "$alloc" != "null" ] && break
    sleep 1
  done
  if [ -z "$alloc" ] || [ "$alloc" = "null" ]; then
    printf '[sc15:substrate:diag] nomad job status sc19-test:\n%s\n' \
      "$(nomad job status sc19-test 2>&1 || true)" >&2
    fail "nomad alloc never appeared — see job status above; likely 'missing drivers' (raw_exec disabled) or 'CPU exhausted' (cpu_total_compute=0)."
  fi
  local logs
  logs="$(nomad alloc logs "$alloc" 2>&1 || true)"
  $SUDO nomad job stop -purge sc19-test >/dev/null 2>&1 || true
  echo "$logs" | grep -q hello-from-nomad || fail "nomad alloc logs missing greeting"
  log "NOMAD — OK ($(echo "$logs" | tr '\n' ' '))"
}

probe_incus
probe_k3s
probe_nomad
log "ALL SUBSTRATES READY"
