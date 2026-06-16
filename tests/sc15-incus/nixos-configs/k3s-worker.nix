# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 — NixOS config for `k3s-worker-{1,2}` Incus instances.
#
# Role: k3s agents. Where Pods (for `kube-pod`) and VMIs (for
# `kubevirt`) actually land. The instance needs `security.nesting`
# in its Incus profile so KubeVirt's `virt-launcher` pod can spawn
# its inner KVM process.

{
  config,
  pkgs,
  lib,
  ...
}:

{
  imports = [ ./common.nix ];

  networking.hostName = lib.mkDefault "k3s-worker";

  networking.firewall.allowedTCPPorts = [
    22
    10250
  ];
  networking.firewall.allowedUDPPorts = [ 8472 ]; # flannel VXLAN
  networking.firewall.checkReversePath = false;

  # The harness writes /etc/rancher/k3s/agent.env with the join
  # URL + node-token before starting the unit.
  services.k3s = {
    enable = true;
    role = "agent";
    serverAddr = "https://k3s-control-plane.lxd:6443";
    tokenFile = "/etc/rancher/k3s/node-token";
    extraFlags = lib.concatStringsSep " " [
      "--node-label=ah.harness/role=worker"
    ];
  };

  # KubeVirt needs /dev/kvm (or `useEmulation=true` which we set on
  # the control plane). Either way we expose libvirt-friendly host
  # tooling for the harness's debug shell.
  environment.systemPackages = with pkgs; [
    qemu_kvm
    kubectl
  ];
}
