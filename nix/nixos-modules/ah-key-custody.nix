# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# SDS21: NixOS module for the Agent Harbor Tier-1 key-custody service (Linux).
#
# `specs/Sensitive-Store-Key-Custody.md` § Tier 1: "a system service running as
# its own uid. ... The service never releases a key. It answers queries
# (search, fetch) with results that are masked and charged to the caller's read
# budget", and serves a request "only when the peer's executable is a
# root-owned, immutable path (a /nix/store path of a known Agent Harbor
# build)".
#
# This module ships the systemd unit and the service's own system uid/group,
# following the established `ah-enrollment-daemon.nix` pattern. Like that
# module it defaults `enable = false`: having `pkgs.ah` (or this module) in the
# closure does NOT bring the service up. Operators opt in by setting
# `services.agent-harbor.key-custody.enable = true` and rebuilding, or by
# running `ah server key-custody enable` once on the host (the unit is installed
# at a deterministic path so the CLI can find it without searching).
#
# OUTSTANDING (SUDO / privileged activation, deliberately not performed here):
#   * The elevated installer's system-uid activation and `nixos-rebuild switch`
#     are privileged and out of scope for an unprivileged checkout.
#   * The `ah server key-custody` CLI entrypoint that this unit's ExecStart
#     names is not wired yet; the platform-neutral service (ReadKey broker,
#     budget, masking, peer verification) landed in the `ah-key-custody` crate
#     (SDS21), but the `ah server` subcommand that binds the production socket
#     as the service uid is outstanding. The unit is written to the planned
#     entrypoint so the module and the CLI stay in lockstep once it lands.
#   * The Tier-2 BPF-LSM policy and `lsm=bpf` kernel parameter are SDS24.
#
# The module is validated by `nix-shell-tests/key-custody-module.nix`
# (`nix eval`), which asserts the dormant-by-default unit, the service uid, the
# socket runtime directory and the hardening — no VM or root required.

{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.agent-harbor.key-custody;
  decisions = cfg.approvalDecisions.enable;

  # The systemd unit name. Keep in lockstep with `ah server key-custody enable`,
  # which would `systemctl enable ${unitName}` and expects the unit at
  # `/etc/systemd/system/${unitName}`.
  unitName = "ah-key-custody.service";

  # StateDirectory= paths are relative to /var/lib. Derive the relative segment
  # from the configured absolute state path, as the enrollment-daemon module
  # does, so a non-/var/lib stateDir does not silently expose its parent.
  stateDirectory =
    let
      path = toString cfg.stateDir;
    in
    if lib.hasPrefix "/var/lib/" path then lib.removePrefix "/var/lib/" path else null;
in
{
  options.services.agent-harbor.key-custody = {
    enable = lib.mkOption {
      type = lib.types.bool;
      default = false;
      example = true;
      description = ''
        Bring up the Agent Harbor key-custody systemd unit at boot.

        Even when `false` (the default), the module still installs the unit file
        at `/etc/systemd/system/ah-key-custody.service` and provisions the
        service user and group, so `ah server key-custody enable` can start the
        service at runtime without a `nixos-rebuild switch`. Set this to `true`
        only to start the service unconditionally at every boot.
      '';
    };

    package = lib.mkOption {
      type = lib.types.package;
      default = pkgs.agent-harbor or pkgs.ah;
      defaultText = lib.literalExpression "pkgs.agent-harbor or pkgs.ah";
      description = ''
        Agent Harbor package providing the `ah` binary. The unit's `ExecStart`
        references `${"\${cfg.package}"}/bin/ah server key-custody`.
      '';
    };

    user = lib.mkOption {
      type = lib.types.str;
      default = "ah-key-custody";
      description = ''
        The service's own system user. The custody service runs as this uid,
        separate from the user whose processes it serves, so the served user
        cannot read the broker's key at rest, signal or replace it, read its
        environment, or `ptrace` it (`specs/Sensitive-Store-Key-Custody.md`
        § Tier 1). The module creates it idempotently as a system user.
      '';
    };

    servedUser = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "alice";
      description = ''
        The user whose processes this custody service serves (the broker's
        `served_uid`). Reading a client's `/proc/<pid>/exe` across uids needs
        `CAP_SYS_PTRACE`, which this unit grants (bounded, not ambient). When
        null, the service serves the local interactive user resolved at
        runtime.
      '';
    };

    stateDir = lib.mkOption {
      type = lib.types.path;
      default = "/var/lib/agent-harbor/key-custody";
      description = ''
        Persistent state directory for the custody service: its at-rest key
        material, owned `0700 ${"\${cfg.user}"}:${"\${cfg.user}"}`. Only the
        service uid can read it; the served user never can.
      '';
    };

    runtimeDir = lib.mkOption {
      type = lib.types.str;
      default = "ah-key-custody";
      description = ''
        The `RuntimeDirectory=` name under /run for the custody service's Unix
        socket. systemd creates `/run/${"\${runtimeDir}"}` on start and removes
        it on stop; the service binds `custody.sock` inside it (mode 0600).
        `ah health` looks for the socket at `/run/ah-key-custody/custody.sock`.
      '';
    };

    approvalDecisions.enable = lib.mkOption {
      type = lib.types.bool;
      default = false;
      example = true;
      description = ''
        Hold approval front-ends' decision keys on this host
        (`specs/Interactive-Login-Requests.md` APR-AREQ12 to APR-AREQ15): the
        broker creates each key in the TPM and signs a decision only after
        polkit has authenticated the person for
        `dev.agentharbor.approvals.decide`.

        Turning it on starts the broker at boot with `--decision-keys`, lets it
        reach `/dev/tpmrm0` (and nothing else of /dev) through the `tss`
        group, puts the served person's user in `tss` (APR-AREQ13), turns on
        the host's TPM support and polkit, and lets the broker's uid alone ask
        polkit about another process. Needs `servedUser`. Each host turns it
        on in its own configuration (APR-AREQ15).
      '';
    };

    socketMode = lib.mkOption {
      type = lib.types.str;
      default = "0600";
      description = ''
        The mode of the custody socket. 0600 so only the served user (which the
        unit arranges to own the socket) can connect; peer verification by
        SO_PEERCRED + pidfd + /nix/store pinning is the real gate, this is
        defence in depth.
      '';
    };
  };

  config = {
    assertions = [
      {
        assertion = lib.hasPrefix "/" (toString cfg.stateDir);
        message = "services.agent-harbor.key-custody.stateDir must be an absolute path";
      }
      {
        assertion = !decisions || cfg.servedUser != null;
        message = "services.agent-harbor.key-custody.approvalDecisions needs servedUser: the person whose decisions the broker signs, and who is put in the tss group (APR-AREQ13)";
      }
    ];

    # Provision the service user + group even when `enable = false`, so the
    # dormant-package contract holds (as for the enrollment daemon).
    users.users = lib.mkMerge [
      {
        ${cfg.user} = {
          isSystemUser = true;
          group = cfg.user;
          description = "Agent Harbor key-custody service user";
          home = cfg.stateDir;
          createHome = false;
          shell = "/sbin/nologin";
          # APR-AREQ14: the broker opens the TPM resource manager itself.
          extraGroups = lib.optional decisions "tss";
        };
      }
      # APR-AREQ13: the person's user reaches /dev/tpmrm0 through tss. NixOS's
      # TPM support makes the resource manager `root:tss 0660`.
      (lib.mkIf (decisions && cfg.servedUser != null) {
        ${cfg.servedUser}.extraGroups = [ "tss" ];
      })
    ];
    users.groups.${cfg.user} = { };

    security.tpm2.enable = lib.mkIf decisions true;

    # APR-AREQ14: the broker asks polkit to authenticate the person, with the
    # front-end's process as the subject. polkit lets a caller ask about a
    # process of another user only with this authorization, granted here to
    # the broker's uid alone.
    security.polkit.enable = lib.mkIf decisions true;
    security.polkit.extraConfig = lib.mkIf decisions ''
      // Agent Harbor key custody (APR-AREQ14): the broker asks about the
      // front-end process that requests a decision signature.
      polkit.addRule(function(action, subject) {
        if (action.id == "org.freedesktop.policykit.check-authorization" &&
            subject.user == "${cfg.user}") {
          return polkit.Result.YES;
        }
      });
    '';

    # Make `ah` available system-wide so `ah server key-custody enable` resolves
    # without a separate `environment.systemPackages` entry.
    environment.systemPackages = [ cfg.package ];

    # Ensure the state-dir root exists, owned by the service uid only.
    systemd.tmpfiles.rules = [
      "d ${toString cfg.stateDir} 0700 ${cfg.user} ${cfg.user} -"
    ];

    systemd.services.ah-key-custody = {
      description = "Agent Harbor Tier-1 key-custody service";
      documentation = [
        "https://github.com/agent-harbor/agent-harbor"
      ];

      # Dormant by default: `ah server key-custody enable` flips this at runtime
      # via `systemctl enable --now ${unitName}`.
      wantedBy = lib.optional (cfg.enable || decisions) "multi-user.target";

      after = [ "local-fs.target" ];

      serviceConfig = {
        Type = "simple";
        ExecStart =
          "${cfg.package}/bin/ah server key-custody"
          + " --state-dir ${toString cfg.stateDir}"
          + " --socket /run/${cfg.runtimeDir}/custody.sock"
          + " --socket-mode ${cfg.socketMode}"
          + lib.optionalString (cfg.servedUser != null) " --served-user ${cfg.servedUser}"
          + lib.optionalString decisions " --decision-keys";

        User = cfg.user;
        Group = cfg.user;

        RuntimeDirectory = cfg.runtimeDir;
        RuntimeDirectoryMode = "0710";

        StateDirectory = stateDirectory;
        StateDirectoryMode = "0700";
        WorkingDirectory = cfg.stateDir;

        Restart = "always";
        RestartSec = 2;

        # Hardening. The service holds keys and must be unreachable to the
        # served user's own processes except over its socket, so it is locked
        # down tightly. CAP_SYS_PTRACE is bounded (never ambient) because
        # reading a cross-uid client's /proc/<pid>/exe and maps needs
        # PTRACE_MODE_READ_FSCREDS; it is the one capability peer verification
        # requires and nothing more.
        NoNewPrivileges = true;
        PrivateTmp = true;
        # With decision keys, /dev/tpmrm0 alone (APR-AREQ14); otherwise no
        # device at all.
        PrivateDevices = !decisions;
        DevicePolicy = lib.mkIf decisions "closed";
        DeviceAllow = lib.mkIf decisions [ "/dev/tpmrm0 rw" ];
        SupplementaryGroups = lib.optional decisions "tss";
        ProtectSystem = "strict";
        ProtectHome = true;
        ProtectKernelTunables = true;
        ProtectKernelModules = true;
        ProtectControlGroups = true;
        ProtectClock = true;
        ProtectHostname = true;
        ProtectProc = "invisible";
        MemoryDenyWriteExecute = true;
        LockPersonality = true;
        RestrictRealtime = true;
        RestrictSUIDSGID = true;
        RestrictNamespaces = true;

        ReadWritePaths = [ cfg.stateDir ];

        RestrictAddressFamilies = [ "AF_UNIX" ];

        CapabilityBoundingSet = [ "CAP_SYS_PTRACE" ];
        AmbientCapabilities = [ ];

        SystemCallFilter = [
          "@system-service"
          "~@resources"
          "~@privileged"
        ];
        SystemCallErrorNumber = "EPERM";

        LimitNOFILE = 4096;
        TasksMax = 64;

        StandardOutput = "journal";
        StandardError = "journal";
        SyslogIdentifier = "ah-key-custody";
      };

      environment = {
        RUST_LOG = lib.mkDefault "info";
      };
    };
  };
}
