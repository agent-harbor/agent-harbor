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

  environment.systemPackages = with pkgs; [
    qemu_kvm
    docker-client
  ];
}
