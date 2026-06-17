# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 — NixOS config for the `ah-host` Incus instance.
#
# Role: runs `ah server start` (REST API on :3000, executor fleet
# QUIC on :4433). Accepts launch requests from the harness driver
# and collects AHR uploads from agent executors.
#
# Imported by tests/sc15-incus/cluster.nix; consumed by the Incus
# nixos image build (`nix build .#sc15-images.ah-host`).

{
  config,
  pkgs,
  lib,
  ...
}:

{
  imports = [ ./common.nix ];

  networking.hostName = "ah-host";

  # Open the REST + QUIC ports; the cluster runs on the lxdbr0
  # bridge so anything else stays internal.
  networking.firewall.allowedTCPPorts = [
    22
    3000
  ];
  networking.firewall.allowedUDPPorts = [ 4433 ];

  # Persist AHR uploads + the server state outside /nix/store.
  systemd.tmpfiles.rules = [
    "d /var/lib/ah                 0700 ahserver ahserver -"
    "d /var/lib/ah/recordings      0700 ahserver ahserver -"
    "d /var/lib/ah/sessions        0700 ahserver ahserver -"
  ];

  users.users.ahserver = {
    isSystemUser = true;
    group = "ahserver";
    home = "/var/lib/ah";
    createHome = true;
  };
  users.groups.ahserver = { };

  # The `ah` binary is staged onto the instance via the Incus image
  # build (we don't fetch from the network at boot). `cluster.nix`
  # passes it in as a path.
  systemd.services.ah-server = {
    description = "Agent Harbor server (SC15 harness)";
    after = [ "network.target" ];
    wantedBy = [ "multi-user.target" ];
    serviceConfig = {
      User = "ahserver";
      Group = "ahserver";
      WorkingDirectory = "/var/lib/ah";
      ExecStart = "${pkgs.ah}/bin/ah server start --rest-host 0.0.0.0 --rest-port 3000 --fleet-listen 0.0.0.0:4433 --acp-standard-agents true";
      Restart = "on-failure";
      RestartSec = 2;
    };
    environment = {
      AH_DATA_DIR = "/var/lib/ah";
      RUST_LOG = "info,ah_rest_server=debug";
    };
  };
}
