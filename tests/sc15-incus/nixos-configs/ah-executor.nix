# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 — NixOS config for `ah-executor-{1,2}` Incus instances.
#
# Role: enrolled executors that the host's `vm-sessions/launch`
# dispatches to via the SC9 executor router. Each executor runs
# `ah server enrollment-agent` against the host's fleet QUIC port
# and stays online for the duration of the scenario.

{
  config,
  pkgs,
  lib,
  ...
}:

{
  imports = [ ./common.nix ];

  networking.hostName = lib.mkDefault "ah-executor";

  # The enrollment agent reaches out to the host; no inbound
  # ports needed beyond SSH for harness debugging.
  networking.firewall.allowedTCPPorts = [ 22 ];

  systemd.tmpfiles.rules = [
    "d /var/lib/ah  0700 ahexecutor ahexecutor -"
  ];

  users.users.ahexecutor = {
    isSystemUser = true;
    group = "ahexecutor";
    home = "/var/lib/ah";
    createHome = true;
  };
  users.groups.ahexecutor = { };

  # The harness's run.sh writes /etc/ah/executor.env with the
  # enrollment token + fleet URL before starting this unit.
  systemd.services.ah-executor = {
    description = "Agent Harbor executor (SC15 harness)";
    after = [ "network.target" ];
    wantedBy = [ "multi-user.target" ];
    serviceConfig = {
      User = "ahexecutor";
      Group = "ahexecutor";
      WorkingDirectory = "/var/lib/ah";
      EnvironmentFile = "/etc/ah/executor.env";
      ExecStart = "${pkgs.ah}/bin/ah server enrollment-agent --fleet $AH_FLEET_URL --token-file /etc/ah/enrollment-token";
      Restart = "on-failure";
      RestartSec = 2;
    };
    environment = {
      AH_DATA_DIR = "/var/lib/ah";
      RUST_LOG = "info";
    };
  };
}
