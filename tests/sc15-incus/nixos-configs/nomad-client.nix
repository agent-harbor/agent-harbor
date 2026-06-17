# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 — NixOS config for `nomad-client-{1,2}` Incus instances.
#
# Role: Nomad clients. Run the docker / raw_exec drivers by default;
# the qemu driver is enabled iff the Incus profile grants
# `security.nesting` + `/dev/kvm`.

{
  config,
  pkgs,
  lib,
  ...
}:

{
  imports = [ ./common.nix ];

  networking.hostName = lib.mkDefault "nomad-client";

  networking.firewall.allowedTCPPorts = [
    22
    4646
    4647
    4648
  ];
  networking.firewall.allowedUDPPorts = [ 4648 ];

  virtualisation.docker.enable = true;

  services.nomad = {
    enable = true;
    package = pkgs.nomad;
    enableDocker = true;
    settings = {
      server.enabled = false;
      client = {
        enabled = true;
        servers = [ "nomad-server.lxd:4647" ];
        # SC26: aarch64 /proc/cpuinfo has no "cpu MHz" entry, so
        # Nomad's fingerprinter computes total_compute=0 and every
        # job placement is rejected with "no available nodes". Pin a
        # generous default so x86_64 and aarch64 behave identically
        # under SC15. Tested against the Tart aarch64 dev VM where
        # the substrate-readiness probe fails without this line.
        cpu_total_compute = 4000;
      };
      bind_addr = "0.0.0.0";
      advertise = {
        http = "{{ GetInterfaceIP \"eth0\" }}";
        rpc = "{{ GetInterfaceIP \"eth0\" }}";
        serf = "{{ GetInterfaceIP \"eth0\" }}";
      };
      datacenter = "sc15-dc1";
      plugin."raw_exec".config = {
        enabled = true;
      };
    };
  };

  # SC29 (§2): the NixOS nomad unit hardens /var/lib (ProtectSystem +
  # StateDirectory=nomad), but the nomad client creates its alloc-mounts
  # dir at /var/lib/alloc_mounts (outside the StateDirectory), which then
  # fails with "read-only file system". Pre-create it and grant the unit
  # write access.
  systemd.tmpfiles.rules = [ "d /var/lib/alloc_mounts 0755 root root -" ];
  systemd.services.nomad.serviceConfig.ReadWritePaths = [ "/var/lib/alloc_mounts" ];

  environment.systemPackages = with pkgs; [
    qemu_kvm
    docker-client
  ];
}
