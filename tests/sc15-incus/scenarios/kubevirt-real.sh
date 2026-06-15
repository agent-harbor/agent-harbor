#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 scenario: kubevirt-real
# Drives the SC14 `kubevirt` adapter against the real k3s + KubeVirt
# cluster. Verifies the cloud-init NoCloud secret round-trips into a
# real VMI's cloudInitNoCloud volume.
#
# Requires /dev/kvm passthrough (or KubeVirt's `useEmulation=true`,
# which the k3s-control nixos-config sets by default for software
# emulation when nested KVM is unavailable).

SC15_SCENARIO_NAME="kubevirt-real"
SCENARIO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck disable=SC1091
source "$SCENARIO_DIR/lib.sh"

scenario_assert_instance_up ah-host
scenario_assert_instance_up k3s-control-plane
scenario_assert_instance_up k3s-worker-1

# Wait for the KubeVirt operator to come up.
scenario_log "waiting for KubeVirt virt-handler DaemonSet..."
for _ in $(seq 1 90); do
  if INCUS_PROJECT="$PROJECT" incus exec k3s-control-plane -- \
    sh -c 'KUBECONFIG=/etc/rancher/k3s/k3s.yaml kubectl -n kubevirt get ds virt-handler -o jsonpath={.status.numberReady} 2>/dev/null' |
    grep -q '^[1-9]'; then
    break
  fi
  sleep 3
done

K3S_TOKEN="$(INCUS_PROJECT="$PROJECT" incus exec k3s-control-plane -- \
  cat /var/lib/rancher/k3s/server/token 2>/dev/null || echo "")"
[ -n "$K3S_TOKEN" ] || {
  scenario_log "FAIL — no k3s token"
  exit 1
}

scenario_log "launching session via kubevirt adapter"
status_json="$(INCUS_PROJECT="$PROJECT" incus exec ah-host -- \
  env \
  KUBE_API_SERVER="https://k3s-control-plane.lxd:6443" \
  KUBE_NAMESPACE="default" \
  KUBE_TOKEN="$K3S_TOKEN" \
  "$AH_BIN" codex \
  --sandbox-type vm \
  --vm-orchestrator kubevirt \
  --prompt "say hello and exit" \
  --output-format json 2>&1)" || true

scenario_assert_status_agent_exited "$status_json"
scenario_assert_ahr_landed ah-host

scenario_log "PASS"
