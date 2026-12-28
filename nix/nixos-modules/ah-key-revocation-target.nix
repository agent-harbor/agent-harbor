# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# KBR-M2 and KBR-M9: a target follows the authorities' signed revocation lists
# (`specs/Sandboxing/Key-Broker.md` § "Blocking a computer").
#
# Every minute the fetcher fetches each authority's list, accepts only one
# signed by that authority's list key with a version above the last good
# one, and joins the last good list of every authority into the one file
# `sshd` names as `RevokedKeys`. That file is replaced only by rename, and
# only after `ssh-keygen` has read the new one: `sshd` refuses every key
# when it cannot read `RevokedKeys`.
#
# Before `sshd` starts, an empty file is written if there is none; a file
# that is there is never replaced, since an empty one would lift every
# revocation. Off by default.
{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.agent-harbor.key-revocation-target;
  toml = pkgs.formats.toml { };
  configFile = toml.generate "ah-key-revocation-target.toml" {
    state_dir = cfg.stateDir;
    revoked_keys = cfg.revokedKeys;
    ssh_keygen = "${config.programs.ssh.package}/bin/ssh-keygen";
    journalctl = "${config.systemd.package}/bin/journalctl";
    systemctl = "${config.systemd.package}/bin/systemctl";
    # Only these programs' journal lines count as sshd's logins.
    sshd_programs = [
      "${config.services.openssh.package}/bin/sshd"
      "${config.services.openssh.package}/libexec/sshd-session"
    ];
    authority = lib.mapAttrsToList (
      name: authority:
      {
        inherit name;
        inherit (authority) url;
        ca_key = toString authority.caKey;
      }
      // lib.optionalAttrs (authority.listKey != null) { list_key = authority.listKey; }
      // lib.optionalAttrs (authority.listKeyFile != null) {
        list_key_file = toString authority.listKeyFile;
      }
    ) cfg.authorities;
  };
  fetch = "${cfg.package}/bin/ah-key-revocation-fetch";
  hardening = {
    NoNewPrivileges = true;
    ProtectSystem = "strict";
    ReadWritePaths = [
      cfg.stateDir
      (builtins.dirOf cfg.revokedKeys)
    ];
    ProtectHome = true;
    PrivateTmp = true;
    PrivateDevices = true;
    ProtectKernelTunables = true;
    ProtectKernelModules = true;
    ProtectKernelLogs = true;
    ProtectControlGroups = true;
    ProtectClock = true;
    ProtectHostname = true;
    RestrictAddressFamilies = [
      "AF_UNIX"
      "AF_INET"
      "AF_INET6"
    ];
    LockPersonality = true;
    MemoryDenyWriteExecute = true;
    RestrictRealtime = true;
    RestrictSUIDSGID = true;
    SystemCallArchitectures = "native";
    RestrictNamespaces = true;
    # The disconnect step reads root's sshd processes in /proc.
    ProtectProc = "default";
    ProcSubset = "all";
    SystemCallFilter = [
      "@system-service"
      "~@privileged @resources @debug"
    ];
    SystemCallErrorNumber = "EPERM";
    UMask = "0022";
  };
in
{
  options.services.agent-harbor.key-revocation-target = {
    enable = lib.mkEnableOption "following the key broker authorities' revocation lists in sshd's RevokedKeys";

    package = lib.mkOption {
      type = lib.types.package;
      description = "A package providing `bin/ah-key-revocation-fetch`.";
    };

    authorities = lib.mkOption {
      description = "The authorities whose lists this target follows, by the name their lists carry.";
      type = lib.types.attrsOf (
        lib.types.submodule {
          options = {
            url = lib.mkOption {
              type = lib.types.str;
              example = "https://keys.example.org/revocations/authority-a.txt";
              description = "Where the authority's signed list is published (http, https or file URL).";
            };
            caKey = lib.mkOption {
              type = lib.types.either lib.types.path lib.types.str;
              description = "The authority's user CA public key file, the one `TrustedUserCAKeys` lists.";
            };
            listKey = lib.mkOption {
              type = lib.types.nullOr lib.types.str;
              default = null;
              example = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAA...";
              description = "The public key that signs the authority's lists and nothing else.";
            };
            listKeyFile = lib.mkOption {
              type = lib.types.nullOr (lib.types.either lib.types.path lib.types.str);
              default = null;
              description = "A file holding that public key, instead of `listKey`.";
            };
          };
        }
      );
    };

    stateDir = lib.mkOption {
      type = lib.types.str;
      default = "/var/lib/ah-key-broker/target";
      description = "Where the last good list of each authority is kept.";
    };

    revokedKeys = lib.mkOption {
      type = lib.types.str;
      default = "/var/lib/ah-key-broker/target/revoked-keys.krl";
      description = "The file sshd names as `RevokedKeys` (not under /etc, which NixOS generates).";
    };

    account = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "alice";
      description = "The one account whose certificate logins the lists govern. When set, `RevokedKeys` stands in a `Match User` block for it, so a revocation file that does not load shuts out that account only. When null, it applies to every account, root included.";
    };

    trustedUserCAKeys = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Whether sshd takes the account's user CAs from the file the fetcher keeps (`<stateDir>/trusted-user-ca-keys.pub`, as `TrustedUserCAKeys` in the account's `Match User` block). A CA is in it only once a list of its authority, signed under that same CA key, has been accepted, and leaves it when a switch changes the configuration (the init unit runs again), or at the start of the first round after the configuration stops naming it or the CA key changes. Empty until then: sshd accepts no certificate of a CA whose list has not come. Needs `account`.";
    };

    interval = lib.mkOption {
      type = lib.types.str;
      default = "1min";
      description = "How often the lists are fetched. Each round also puts the last good lists back when the revocation file is missing or does not read, which until then shuts the account out, or lets its revoked certificates in: keep it at a minute or less.";
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = cfg.authorities != { };
        message = "services.agent-harbor.key-revocation-target needs at least one authority.";
      }
    ]
    ++ lib.mapAttrsToList (name: authority: {
      assertion = (authority.listKey == null) != (authority.listKeyFile == null);
      message = "services.agent-harbor.key-revocation-target.authorities.${name} needs exactly one of listKey and listKeyFile.";
    }) cfg.authorities
    ++ [
      {
        assertion = cfg.trustedUserCAKeys -> cfg.account != null;
        message = "services.agent-harbor.key-revocation-target.trustedUserCAKeys needs account: the CA file stands in that account's Match User block.";
      }
      {
        assertion = cfg.account != "root";
        message = "services.agent-harbor.key-revocation-target.account must not be root: a revocation file that does not load would shut root out.";
      }
    ];

    # Where readers such as `ah health` find the configuration
    # (ah_key_revocation::target::DEFAULT_CONFIG).
    environment.etc."ah-key-broker/revocation-target.toml".source = configFile;

    # Made at boot, before any unit that names them in ReadWritePaths.
    systemd.tmpfiles.rules = lib.unique [
      "d ${cfg.stateDir} 0755 root root -"
      "d ${builtins.dirOf cfg.revokedKeys} 0755 root root -"
    ];

    # First, so that no Match block of another module holds it; a block of
    # its own is closed again.
    services.openssh.extraConfig = lib.mkBefore (
      if cfg.account == null then
        ''
          RevokedKeys ${cfg.revokedKeys}
        ''
      else
        ''
          Match User ${cfg.account}
            RevokedKeys ${cfg.revokedKeys}
        ''
        # Each indented string loses its own indentation: this line keeps it.
        + lib.optionalString cfg.trustedUserCAKeys "  TrustedUserCAKeys ${cfg.stateDir}/trusted-user-ca-keys.pub\n"
        + ''
          Match all
        ''
    );

    # It also keeps only the trusted CAs in the CA file, and writes an
    # empty one when there is none.
    systemd.services.ah-key-revocation-init = {
      description = "Write the sshd RevokedKeys file if there is none";
      wantedBy = [
        "multi-user.target"
        "sshd.service"
      ];
      before = [ "sshd.service" ];
      serviceConfig = hardening // {
        Type = "oneshot";
        RemainAfterExit = true;
        # No capability at all.
        CapabilityBoundingSet = [ "" ];
        ExecStart = "${fetch} --config ${configFile} --init";
        PrivateNetwork = true;
      };
      # A switch that changes the configuration runs it again, so a CA the
      # configuration no longer names leaves the CA file at once.
      restartTriggers = [ configFile ];
    };

    # With socket activation there is no sshd.service: each connection's
    # sshd@ instance waits for the file instead. (Ordering the init unit
    # before sshd.socket would make a cycle with basic.target.)
    systemd.services."sshd@" = lib.mkIf config.services.openssh.startWhenNeeded {
      wants = [ "ah-key-revocation-init.service" ];
      after = [ "ah-key-revocation-init.service" ];
    };

    systemd.services.ah-key-revocation-fetch = {
      description = "Fetch the key broker authorities' revocation lists";
      wants = [ "network-online.target" ];
      after = [
        "network-online.target"
        "ah-key-revocation-init.service"
      ];
      serviceConfig = hardening // {
        Type = "oneshot";
        ExecStart = "${fetch} --config ${configFile}";
        # Root, for the journal and sshd's processes, with one capability:
        # sshd makes its monitor non-dumpable, so even root needs
        # CAP_SYS_PTRACE to read its /proc/<pid>/exe. The signal goes through
        # a pidfd to a process of root's, which needs no CAP_KILL.
        CapabilityBoundingSet = [ "CAP_SYS_PTRACE" ];
        # A round that hangs (a tool that never answers) is ended, so the
        # timer's next round runs.
        TimeoutStartSec = "5min";
      };
    };

    systemd.timers.ah-key-revocation-fetch = {
      wantedBy = [ "timers.target" ];
      timerConfig = {
        OnBootSec = "30s";
        OnUnitActiveSec = cfg.interval;
        AccuracySec = "5s";
      };
    };
  };
}
