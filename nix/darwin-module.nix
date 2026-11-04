# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# nix-darwin integration for Nix-managed Agent Harbor installs.
#
# The module performs Nix GC-root orchestration during `darwin-rebuild switch`
# and installs a LaunchAgent for the user daemon. The LaunchAgent intentionally
# does not declare launchd Sockets yet because `ah server start` does not check
# in with launchd to consume inherited descriptors.

{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.agent-harbor;
  users = config.users.users or { };
  configuredPrimaryUser = config.system.primaryUser or null;
  defaultUser = if configuredPrimaryUser == null then "agent-harbor" else configuredPrimaryUser;
  defaultUserConfig = if builtins.hasAttr defaultUser users then users.${defaultUser} else { };
  defaultUserHome = defaultUserConfig.home or "/Users/${defaultUser}";
  daemonGcRoot = "${cfg.gcRootsDir}/daemon-${builtins.baseNameOf "${cfg.package}"}";
  doubleQuote =
    value:
    "\"${
      builtins.replaceStrings
        [
          "\\"
          "\""
          "`"
        ]
        [
          "\\\\"
          "\\\""
          "\\`"
        ]
        value
    }\"";
in
{
  options.services.agent-harbor = {
    enable = lib.mkEnableOption "Agent Harbor";

    package = lib.mkOption {
      type = lib.types.package;
      default = pkgs.agent-harbor or pkgs.ah;
      defaultText = lib.literalExpression "pkgs.agent-harbor or pkgs.ah";
      description = "Agent Harbor package root to install and activate.";
    };

    user = lib.mkOption {
      type = lib.types.str;
      default = defaultUser;
      defaultText = lib.literalExpression "config.system.primaryUser";
      description = "macOS user whose LaunchAgent and activation metadata are managed.";
    };

    group = lib.mkOption {
      type = lib.types.str;
      default = "staff";
      description = "macOS group used for user-owned activation metadata directories.";
    };

    userHome = lib.mkOption {
      type = lib.types.str;
      default = defaultUserHome;
      defaultText = lib.literalExpression ''config.users.users.${defaultUser}.home or "/Users/${defaultUser}"'';
      description = "Home directory for the managed LaunchAgent user.";
    };

    enableLaunchAgent = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Install the Agent Harbor per-user startup service as a launchd LaunchAgent (com.agent-harbor.daemon). It starts the daemon at login only when the user's run-at-startup setting (daemon.autostart) is on.";
    };

    applicationSupportDir = lib.mkOption {
      type = lib.types.str;
      default = "${cfg.userHome}/Library/Application Support/Agent Harbor";
      defaultText = lib.literalExpression ''"${config.services.agent-harbor.userHome}/Library/Application Support/Agent Harbor"'';
      description = "Base Application Support directory used for Agent Harbor activation metadata on macOS.";
    };

    activationStore = lib.mkOption {
      type = lib.types.str;
      default = "${cfg.applicationSupportDir}/activation-store";
      defaultText = lib.literalExpression ''"${config.services.agent-harbor.applicationSupportDir}/activation-store"'';
      description = "Filesystem path for Agent Harbor installed-version activation metadata.";
    };

    gcRootsDir = lib.mkOption {
      type = lib.types.str;
      default = "${cfg.applicationSupportDir}/nix-gcroots";
      defaultText = lib.literalExpression ''"${config.services.agent-harbor.applicationSupportDir}/nix-gcroots"'';
      description = "Directory where the nix-darwin activation hook creates indirect GC-root symlinks for live Agent Harbor runtime roots.";
    };

    pidFile = lib.mkOption {
      type = lib.types.str;
      default = "${cfg.applicationSupportDir}/server.pid";
      defaultText = lib.literalExpression ''"${config.services.agent-harbor.applicationSupportDir}/server.pid"'';
      description = "Server PID file shared by the activation hook and LaunchAgent.";
    };

    logDir = lib.mkOption {
      type = lib.types.str;
      default = "${cfg.userHome}/Library/Logs/Agent Harbor";
      defaultText = lib.literalExpression ''"${config.services.agent-harbor.userHome}/Library/Logs/Agent Harbor"'';
      description = "Directory for LaunchAgent stdout and stderr logs.";
    };

    nixStoreBin = lib.mkOption {
      type = lib.types.str;
      default = "${pkgs.nix}/bin/nix-store";
      defaultText = lib.literalExpression ''"${pkgs.nix}/bin/nix-store"'';
      description = "nix-store executable used to register indirect GC roots for live Agent Harbor package roots.";
    };

    launchAgentAh = lib.mkOption {
      type = lib.types.str;
      default = "/run/current-system/sw/bin/ah";
      description = "Stable ah launcher path used by the LaunchAgent so package store path changes do not rewrite and reload the plist.";
    };
  };

  config = lib.mkIf cfg.enable {
    environment.systemPackages = [ cfg.package ];

    system.activationScripts.launchd.text = lib.mkBefore ''
      mkdir -p ${doubleQuote cfg.activationStore} ${doubleQuote cfg.gcRootsDir} ${doubleQuote cfg.logDir}
      if id -u ${lib.escapeShellArg cfg.user} >/dev/null 2>&1; then
        chown -R ${lib.escapeShellArg cfg.user}:${lib.escapeShellArg cfg.group} ${doubleQuote cfg.activationStore} ${doubleQuote cfg.gcRootsDir} ${doubleQuote cfg.logDir}
      fi
      rm -f ${doubleQuote daemonGcRoot}
      ${lib.escapeShellArg cfg.nixStoreBin} --add-root ${doubleQuote daemonGcRoot} --indirect --realise ${lib.escapeShellArg "${cfg.package}"}
      if id -u ${lib.escapeShellArg cfg.user} >/dev/null 2>&1; then
        chown -h ${lib.escapeShellArg cfg.user}:${lib.escapeShellArg cfg.group} ${doubleQuote daemonGcRoot}
      fi
      export AH_ACTIVATION_STORE=${doubleQuote cfg.activationStore}
      export AH_RUNTIME_ROOT=${lib.escapeShellArg "${cfg.package}"}
      export AH_RUNTIME_ROOT_CHANNEL=nix
      export AH_RUNTIME_GC_ROOT=${doubleQuote daemonGcRoot}
      export AH_NIX_GC_ROOTS_DIR=${doubleQuote cfg.gcRootsDir}
      export AH_NIX_STORE_BIN=${lib.escapeShellArg cfg.nixStoreBin}
      export AH_BIN=${lib.escapeShellArg "${cfg.package}/bin/ah"}
      export AH_DAEMON_PID_FILE=${doubleQuote cfg.pidFile}
      ${lib.escapeShellArg "${cfg.package}/bin/ah"} server activate-installed-version \
        --installed-version-dir ${lib.escapeShellArg "${cfg.package}"} \
        --storage-mode external-immutable \
        --runtime-channel nix \
        --activation-store ${doubleQuote cfg.activationStore} \
        --runtime-pin ${doubleQuote daemonGcRoot} \
        --pid-file ${doubleQuote cfg.pidFile}
    '';

    # The per-user startup service, under the label `ah server autostart` uses
    # (com.agent-harbor.daemon), so launchd holds one job and the CLI's status
    # sees it. `--at-startup` exits 0 unless the user's run-at-startup setting
    # (daemon.autostart) is on, and also exits 0 beside a daemon that is
    # already serving. Every deliberate end is therefore a success, so
    # KeepAlive { SuccessfulExit = false; } restarts the job only after a crash,
    # as the CLI's own plist and the systemd unit's Restart=on-failure do.
    # AH_STARTUP_SERVICE_MANAGER marks the job as this module's: nix-darwin
    # copies the plist into ~/Library/LaunchAgents, where the CLI writes its
    # own, and the marker is what keeps the CLI from rewriting it.
    launchd.user.agents.agent-harbor-daemon = lib.mkIf cfg.enableLaunchAgent {
      serviceConfig = {
        Label = "com.agent-harbor.daemon";
        ProgramArguments = [
          cfg.launchAgentAh
          "server"
          "start"
          "--no-access-point-loop"
          "--at-startup"
          "--pid-file"
          cfg.pidFile
        ];
        RunAtLoad = true;
        KeepAlive = {
          SuccessfulExit = false;
        };
        # launchd has no start limit: a start that fails every time is paced by
        # ThrottleInterval (default 10 s) instead. Same value as the CLI's plist.
        ThrottleInterval = 300;
        ProcessType = "Background";
        StandardOutPath = "${cfg.logDir}/server.out.log";
        StandardErrorPath = "${cfg.logDir}/server.err.log";
        EnvironmentVariables = {
          AH_STARTUP_SERVICE_MANAGER = "nix-darwin";
          AH_ACTIVATION_STORE = cfg.activationStore;
          AH_RUNTIME_ROOT_CHANNEL = "nix";
          AH_NIX_GC_ROOTS_DIR = cfg.gcRootsDir;
          AH_BIN = cfg.launchAgentAh;
          AH_DAEMON_PID_FILE = cfg.pidFile;
        };
      };
    };
  };
}
