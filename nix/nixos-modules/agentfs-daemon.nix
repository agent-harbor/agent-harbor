# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# SC31: NixOS module for the in-VM AgentFS daemon.
#
# The agentfs-daemon is a small Rust binary (`crates/agentfs-daemon/`)
# that exposes the AgentFS control-plane over a Unix socket. When baked
# into a Layer-2 VM/devcontainer base image and started at boot, the
# in-VM `ah server enrollment-agent` can connect to it from
# `InVmLocalServices::execute_agent` and obtain a copy-on-write branch
# for each `ExecuteAgent` invocation — closing the SC30 "in-VM AgentFS
# gap" documented in `docs/Component-Architecture.md` §9.
#
# By default this module is **disabled**. Layer-2 base images that need
# in-VM AgentFS opt in by setting
# `services.agentfs-daemon.enable = true`, which:
#
#   1. Adds the `agentfs-daemon` binary (and `fuse3` runtime) to the
#      system closure.
#   2. Enables the FUSE kernel module + `boot.supportedFilesystems`.
#   3. Installs a long-lived systemd unit that runs the daemon as root
#      and listens on `/var/lib/agentfs-daemon/agentfs.sock`.
#
# See `specs/Public/AgentFS/AgentFS-FUSE-Adapter.md` for the Linux
# adapter spec and `specs/Public/SC8-In-VM-Recording.md` for the in-VM
# recording stack this slots into.

{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.agentfs-daemon;
  unitName = "agentfs-daemon.service";
in
{
  options.services.agentfs-daemon = {
    enable = lib.mkEnableOption "the in-VM AgentFS control-plane daemon (SC31)";

    package = lib.mkOption {
      type = lib.types.package;
      default =
        pkgs.agentfs-daemon
          or (throw "services.agentfs-daemon.package requires a package providing bin/agentfs-daemon");
      defaultText = lib.literalExpression "pkgs.agentfs-daemon";
      description = ''
        Package providing the `agentfs-daemon` binary. The systemd
        unit's `ExecStart` references
        `${"\${cfg.package}"}/bin/agentfs-daemon`.
      '';
    };

    socketPath = lib.mkOption {
      type = lib.types.path;
      default = "/var/lib/agentfs-daemon/agentfs.sock";
      description = ''
        Unix socket path the daemon binds for control-plane requests.
        `InVmLocalServices::execute_agent` reads this from the
        `AGENTFS_INTERPOSE_SOCKET` env var (set by the systemd unit's
        `Environment=` line on the in-VM dispatcher).
      '';
    };

    socketGroup = lib.mkOption {
      type = lib.types.str;
      default = "ah-enroll-client";
      description = ''
        Unix group that can connect to the daemon socket. The socket
        directory is setgid and the service uses a cooperative umask so
        sockets created by the root daemon inherit this group and remain
        writable by the in-VM enrollment client group.
      '';
    };

    backstoreRoot = lib.mkOption {
      type = lib.types.path;
      default = "/var/lib/agentfs-daemon/backstore";
      description = ''
        Host-FS backstore root for copy-up entries. Per
        `AgentFS-Backing-Storage-Lifecycle.md`, the backstore holds the
        upper layer for every CoW branch. Default lives under
        `/var/lib/agentfs-daemon/` so backstore files persist across
        daemon restarts inside the VM.
      '';
    };

    backstoreMode = lib.mkOption {
      type = lib.types.enum [
        "InMemory"
        "HostFs"
        "RamDisk"
      ];
      default = "HostFs";
      description = ''
        Backstore strategy passed to `agentfs-daemon --backstore-mode`.
        Defaults to `HostFs` (persistent under `${"\${cfg.backstoreRoot}"}`);
        switch to `RamDisk` for ephemeral VMs that don't need recovery
        across reboots.
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    # FUSE kernel module + filesystem support for the AgentFS FUSE adapter.
    boot.supportedFilesystems = [ "fuse" ];
    boot.kernelModules = [ "fuse" ];

    # Runtime userland for the FUSE adapter (fusermount3 helper +
    # libfuse3.so). agentfs-daemon links libfuse3 transitively via the
    # agentfs-fuse-host crate; fusermount3 is invoked by the mount/umount
    # path inside the daemon.
    environment.systemPackages = [
      cfg.package
      pkgs.fuse3
    ];

    users.groups = lib.optionalAttrs (cfg.socketGroup != "root") {
      ${cfg.socketGroup} = { };
    };

    systemd.tmpfiles.rules = [
      "d /var/lib/agentfs-daemon                 2750 root ${cfg.socketGroup} -"
      "d ${cfg.backstoreRoot}                    0750 root root -"
    ];

    systemd.services."agentfs-daemon" = {
      description = "AgentFS control-plane daemon (SC31, in-VM)";
      documentation = [
        "https://github.com/blocksense-network/agent-harbor"
      ];

      wantedBy = [ "multi-user.target" ];
      after = [ "local-fs.target" ];
      unitConfig.ConditionPathIsExecutable = "${cfg.package}/bin/agentfs-daemon";

      serviceConfig = {
        Type = "simple";
        ExecStartPre = [
          "${pkgs.coreutils}/bin/install -d -o root -g ${cfg.socketGroup} -m 2750 /var/lib/agentfs-daemon"
          "${pkgs.coreutils}/bin/install -d -o root -g root -m 0750 ${cfg.backstoreRoot}"
          "-${pkgs.coreutils}/bin/rm -f ${cfg.socketPath}"
        ];
        ExecStart = lib.concatStringsSep " " [
          "${cfg.package}/bin/agentfs-daemon"
          (toString cfg.socketPath)
          "--backstore-mode"
          cfg.backstoreMode
          "--backstore-root"
          (toString cfg.backstoreRoot)
        ];
        Restart = "on-failure";
        RestartSec = 5;
        UMask = "0007";

        # The daemon needs to issue mount(2) (FUSE adapter) and create
        # branch sockets readable by every UID that may host an agent
        # process — run as root in the VM and let the daemon perform
        # the chown/chmod plumbing itself.
        User = "root";

        # FUSE mount requires CAP_SYS_ADMIN; do NOT add NoNewPrivileges.
        # Other sandbox knobs are kept loose because the daemon must be
        # able to read the workspace tree under any agent uid.
        ProtectSystem = "strict";
        ProtectHome = false;
        PrivateTmp = false;
        ReadWritePaths = [
          "/var/lib/agentfs-daemon"
          "/run"
        ];

        StandardOutput = "journal";
        StandardError = "journal";
        SyslogIdentifier = "agentfs-daemon";
      };
    };

    # Surface the socket path to other in-VM services (the
    # enrollment-agent reads this env var when wiring `AgentFsProvider`).
    environment.variables = {
      AGENTFS_INTERPOSE_SOCKET = toString cfg.socketPath;
    };
  };
}
