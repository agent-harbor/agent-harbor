# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The IMDS-leak guard of a session image (specs/Cloud-VM-Bootstrap-Wire.md
# § 6, step 2), the NixOS counterpart of
# packaging/systemd/ah-imds-firewall.service. At boot it runs
# scripts/install-imds-firewall.sh, which installs the iptables/ip6tables
# chain AH_IMDS_GUARD: packets to the instance-metadata service
# (169.254.169.254, fd00:ec2::254) from the accounts in `allowedUsers` pass,
# every other UID's are rejected.
#
# The unit is ordered like the packaged one and like NixOS's own
# `firewall.service`: in sysinit, before network-pre.target, so no interface
# is configured before the chain exists, and before the bootstrap oneshot and
# the enrollment daemon.
#
# The default exemptions are the spec's: the enrollment daemon's account and,
# when this image runs it, the SPIRE agent's (`spire` by default in
# ./spire-agent.nix; `spire-agent` with nixpkgs' own SPIRE agent module, in
# the releases that have one). Root is not exempted: cloud-init reads this
# image's carriers from a NoCloud seed, not from the metadata service. An
# image that boots on a cloud whose user data or DNS server is the metadata
# address (GCE, OCI) must add root and `systemd-resolve` to `allowedUsers`.
#
# Packet filtering stops only non-root processes: root can remove the
# chain. The sandbox's own refusal of the metadata destinations
# (specs/Sandboxing/Local-Sandboxing-on-Linux.md § 7) does not depend on it.

{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.agent-harbor.imds-firewall;

  # Declared by ./spire-agent.nix when it is imported, with a `user` option
  # (`spire` by default), or by nixpkgs' own SPIRE agent module in the
  # releases that have one, which runs the agent as `spire-agent` and has no
  # such option.
  spireAgent =
    config.services.spire.agent or {
      enable = false;
    };
  spireAgentUser = spireAgent.user or "spire-agent";

  installer = pkgs.writeShellScript "install-imds-firewall" (
    builtins.readFile ../../scripts/install-imds-firewall.sh
  );
in
{
  options.services.agent-harbor.imds-firewall = {
    enable = lib.mkEnableOption "the Agent Harbor IMDS-leak firewall (AH_IMDS_GUARD)";

    allowedUsers = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [
        (config.services.agent-harbor.enrollment-daemon.user or "ah-enroll")
      ]
      ++ lib.optional spireAgent.enable spireAgentUser;
      defaultText = lib.literalExpression ''
        [ config.services.agent-harbor.enrollment-daemon.user ]
        ++ lib.optional config.services.spire.agent.enable
          (config.services.spire.agent.user or "spire-agent")
      '';
      description = ''
        Accounts whose packets may reach the instance-metadata service; every
        other UID's are rejected. Passed to the installer as
        `AH_IMDS_ALLOWED_USERS`. Each must be declared in `users.users`: an
        account the installer cannot find is not exempted.
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = lib.all (user: lib.hasAttr user config.users.users) cfg.allowedUsers;
        message = "services.agent-harbor.imds-firewall.allowedUsers must name accounts declared in users.users (got: ${lib.concatStringsSep ", " cfg.allowedUsers})";
      }
    ];

    systemd.services.ah-imds-firewall = {
      description = "Agent Harbor IMDS-leak firewall (iptables + ip6tables OWNER-match)";
      documentation = [ "https://github.com/agent-harbor/agent-harbor" ];

      wantedBy = [ "sysinit.target" ];
      wants = [ "network-pre.target" ];
      after = [
        "systemd-modules-load.service"
        # The accounts exist before the installer looks up their UIDs.
        "systemd-sysusers.service"
        "userborn.service"
        # No iptables run concurrent with NixOS's own firewall.
        "firewall.service"
      ];
      before = [
        "network-pre.target"
        "ah-bootstrap-from-carrier.service"
        "ah-enrollment-daemon.service"
        "shutdown.target"
      ];
      conflicts = [ "shutdown.target" ];

      path = [ pkgs.iptables ];
      environment.AH_IMDS_ALLOWED_USERS = lib.concatStringsSep " " cfg.allowedUsers;

      unitConfig = {
        DefaultDependencies = false;
        # As NixOS's firewall: a container without CAP_NET_ADMIN skips it.
        ConditionCapability = "CAP_NET_ADMIN";
      };

      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
        # Idempotent: a re-run (a configuration switch restarts the unit)
        # detaches the OUTPUT jump, then rebuilds the chain.
        ExecStart = "${installer}";
        SyslogIdentifier = "ah-imds-firewall";
      };
    };
  };
}
