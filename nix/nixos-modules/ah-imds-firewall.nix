# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# The IMDS leak guard of the NixOS session image (Family A,
# nix/ah-linux-nixos-base.nix): specs/Cloud-VM-Bootstrap-Wire.md §6.
#
# It runs the script the Ubuntu session images run
# (packaging/sc27-base-images/ubuntu/install-imds-firewall.sh), so both
# families reject the cloud instance metadata service the same way: for every
# account but root and the ah-enroll and spire-agent service accounts. Root is
# exempt because cloud-init reads the instance's metadata as root.
#
# The guard has no Condition*= (a failed condition skips a unit silently and
# the sessions would start without it). The script finds iptables, or nft, by
# command lookup; here that is the system profile (/run/current-system/sw/bin),
# which this module puts the firewall package in. The enrollment daemon, which
# starts every session, is bound to the guard (bindsTo) and verifies it before
# it starts (ExecStartPre=+... --verify), so no session starts while the guard
# is not active.

{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.agent-harbor.imds-firewall;

  # The repository's script, in the store under its own name: root-owned and
  # read-only, and pinned by the unit that runs it.
  imdsFirewall = pkgs.writeTextFile {
    name = "ah-imds-firewall";
    destination = "/bin/install-imds-firewall.sh";
    executable = true;
    text = builtins.readFile ../../packaging/sc27-base-images/ubuntu/install-imds-firewall.sh;
  };
in
{
  options.services.agent-harbor.imds-firewall = {
    enable = lib.mkEnableOption ''
      the IMDS leak guard: reject the cloud instance metadata service for
      every account but root and the ah-enroll and spire-agent service
      accounts, and run the enrollment daemon only while the guard is active
    '';
  };

  config = lib.mkIf cfg.enable {
    # Where the script's command lookup finds the tool: iptables (nft when
    # networking.nftables is enabled), also when the firewall is disabled.
    environment.systemPackages = [ config.networking.firewall.package ];

    systemd.services.ah-imds-firewall = {
      description = "Agent Harbor IMDS-leak firewall (iptables or nft, owner match)";
      documentation = [ "https://github.com/agent-harbor/agent-harbor" ];
      wantedBy = [ "sysinit.target" ];
      wants = [ "network-pre.target" ];
      # Installed before the network comes up, so no account ever reaches the
      # metadata service unfiltered.
      before = [
        "network-pre.target"
        "ah-enrollment-daemon.service"
      ];
      # After the services that replace a whole ruleset at boot: the NixOS
      # firewall, and nftables (which flushes the ruleset when it is enabled).
      after = [
        "local-fs.target"
        "firewall.service"
        "nftables.service"
      ];
      # Early boot, as for the NixOS firewall; retry a transient failure a few
      # times, then fail for good, which keeps the enrollment daemon down.
      unitConfig.DefaultDependencies = false;
      startLimitIntervalSec = 60;
      startLimitBurst = 5;
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
        # bash by absolute path, not through the script's `#!/usr/bin/env bash`.
        ExecStart = "${pkgs.bash}/bin/bash ${imdsFirewall}/bin/install-imds-firewall.sh";
        Restart = "on-failure";
        RestartSec = "3s";
        SyslogIdentifier = "ah-imds-firewall";
      };
    };

    # The enrollment daemon starts every session, so it runs only while the
    # guard is up: bindsTo with after starts it only once the guard has
    # succeeded and stops it when the guard stops. The ExecStartPre check reads
    # the rules in the kernel (a flushed ruleset fails it). `+`: as root and
    # outside the daemon's sandbox (iptables needs both); no `-`, so a failed
    # check fails the start. bash by absolute path: the daemon's PATH starts
    # with directories the agent account can write.
    systemd.services.ah-enrollment-daemon.bindsTo = [ "ah-imds-firewall.service" ];
    systemd.services.ah-enrollment-daemon.after = [ "ah-imds-firewall.service" ];
    systemd.services.ah-enrollment-daemon.serviceConfig.ExecStartPre = lib.mkBefore [
      "+${pkgs.bash}/bin/bash ${imdsFirewall}/bin/install-imds-firewall.sh --verify"
    ];
  };
}
