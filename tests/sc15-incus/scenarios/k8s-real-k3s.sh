#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 scenario: k8s-real-k3s
# Drives the SC14 `kube-pod` adapter against the real k3s cluster
# on k3s-control-plane.lxd. Verifies the BI1 AH_BOOTSTRAP_PAYLOAD
# env carrier round-trips into a real init container.

SC15_SCENARIO_NAME="k8s-real-k3s"
SCENARIO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck disable=SC1091
source "$SCENARIO_DIR/lib.sh"

scenario_assert_instance_up ah-host
scenario_assert_instance_up k3s-control-plane
scenario_assert_instance_up k3s-worker-1

# Wait for the k3s API to come up; idempotent retry.
scenario_log "waiting for k3s API on k3s-control-plane:6443..."
for _ in $(seq 1 60); do
  if INCUS_PROJECT="$PROJECT" incus exec ah-host -- \
    curl -sk --max-time 2 https://k3s-control-plane.lxd:6443/healthz \
    >/dev/null 2>&1; then
    break
  fi
  sleep 2
done

# Extract the kubeconfig from the control-plane node.
K3S_TOKEN="$(INCUS_PROJECT="$PROJECT" incus exec k3s-control-plane -- \
  cat /var/lib/rancher/k3s/server/token 2>/dev/null || echo "")"
[ -n "$K3S_TOKEN" ] || {
  scenario_log "FAIL — no k3s token"
  exit 1
}

scenario_log "launching session via kube-pod adapter"
status_json="$(INCUS_PROJECT="$PROJECT" incus exec ah-host -- \
  env \
  KUBE_API_SERVER="https://k3s-control-plane.lxd:6443" \
  KUBE_NAMESPACE="default" \
  KUBE_TOKEN="$K3S_TOKEN" \
  "$AH_BIN" codex \
  --sandbox-type vm \
  --vm-orchestrator kube-pod \
  --prompt "say hello and exit" \
  --output-format json 2>&1)" || true

scenario_assert_status_agent_exited "$status_json"
scenario_assert_ahr_landed ah-host

scenario_log "PASS"
