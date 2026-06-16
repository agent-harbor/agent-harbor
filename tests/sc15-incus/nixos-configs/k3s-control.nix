# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 — NixOS config for `k3s-control-plane` Incus instance.
#
# Role: k3s server (master). On first boot, applies the KubeVirt
# operator + CR so the `kubevirt` adapter has a working target.

{
  config,
  pkgs,
  lib,
  ...
}:

let
  kubevirtVersion = "v1.5.0";
in
{
  imports = [ ./common.nix ];

  networking.hostName = "k3s-control-plane";

  # k3s server: API on :6443, supervisor on :9345, metrics on :10250.
  # Harness scenarios connect to :6443 via the lxdbr0 bridge.
  networking.firewall.allowedTCPPorts = [
    22
    6443
    9345
    10250
  ];
  networking.firewall.allowedUDPPorts = [ 8472 ]; # flannel VXLAN

  # k3s wants cgroupv2 + iptables. Incus' default profile handles
  # cgroupv2; we enable iptables here.
  networking.firewall.checkReversePath = false;

  services.k3s = {
    enable = true;
    role = "server";
    extraFlags = lib.concatStringsSep " " [
      "--write-kubeconfig-mode=644"
      "--write-kubeconfig=/etc/rancher/k3s/k3s.yaml"
      # Disable embedded LB so KubeVirt's services use the bridge IP.
      "--disable=servicelb"
      "--disable=traefik"
    ];
  };

  # Install KubeVirt operator + CR after k3s comes up. The harness
  # waits for `virt-handler` DaemonSet to be Ready before launching
  # any `kubevirt-real` scenario.
  systemd.services.install-kubevirt = {
    description = "Install KubeVirt operator + CR (SC15)";
    after = [ "k3s.service" ];
    wantedBy = [ "multi-user.target" ];
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      ExecStart = pkgs.writeShellScript "install-kubevirt" ''
        set -euo pipefail
        export KUBECONFIG=/etc/rancher/k3s/k3s.yaml
        ${pkgs.kubectl}/bin/kubectl wait --for=condition=Ready node --all --timeout=120s
        ${pkgs.kubectl}/bin/kubectl apply -f https://github.com/kubevirt/kubevirt/releases/download/${kubevirtVersion}/kubevirt-operator.yaml
        ${pkgs.kubectl}/bin/kubectl apply -f https://github.com/kubevirt/kubevirt/releases/download/${kubevirtVersion}/kubevirt-cr.yaml
        # Allow software emulation when nested KVM isn't available.
        ${pkgs.kubectl}/bin/kubectl -n kubevirt patch kubevirt kubevirt --type=merge -p '{"spec":{"configuration":{"developerConfiguration":{"useEmulation":true}}}}'
      '';
    };
  };

  environment.systemPackages = with pkgs; [ kubectl ];
}
