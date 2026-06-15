# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 — NixOS config for `nomad-server` Incus instance.
#
# Role: Nomad server (HTTP API on :4646). The `nomad-job` adapter
# in `ah-cloud-vm` POSTs to this endpoint via the lxdbr0 bridge.

{
  config,
  pkgs,
  lib,
  ...
}:

{
  imports = [ ./common.nix ];

  networking.hostName = "nomad-server";

  # HTTP API + RPC + Serf.
  networking.firewall.allowedTCPPorts = [
    22
    4646
    4647
    4648
  ];
  networking.firewall.allowedUDPPorts = [ 4648 ];

  services.nomad = {
    enable = true;
    package = pkgs.nomad;
    enableDocker = false; # server-only
    settings = {
      server = {
        enabled = true;
        bootstrap_expect = 1;
      };
      client.enabled = false;
      bind_addr = "0.0.0.0";
      advertise = {
        http = "{{ GetInterfaceIP \"eth0\" }}";
        rpc = "{{ GetInterfaceIP \"eth0\" }}";
        serf = "{{ GetInterfaceIP \"eth0\" }}";
      };
      datacenter = "sc15-dc1";
    };
  };
}
