# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# System-wide nix-darwin integration for the per-user Agent Harbor daemon
# handoff; the macOS counterpart of nixos-modules/ah-user-daemon.nix
# (specs/Packaging.md "Activation Procedure", specs/Daemon-Hot-Upgrades.md "Nix").
#
# WHY A USER AGENT. `darwin-rebuild switch` runs as root, and a root process can
# never hand a user's daemon over: the daemon, its activation store and its GUI
# session (macOS charges a daemon's Local Network access to the session that
# started it) are the user's. So the root activation only prepares what needs
# root (the activation-store directories and the Nix GC root, owned by the
# user), and the handoff itself is a run-once LaunchAgent in the user's own
# session.
#
# HOW IT RUNS. nix-darwin installs `launchd.user.agents` into the primary
# user's ~/Library/LaunchAgents and, only when the plist changed, loads it with
# `launchctl asuser <uid> sudo --user=<user> -- launchctl load -w`
# (nix-darwin modules/system/launchd.nix, `userLaunchdActivation`). The agent's
# arguments name the package root, so a new pin changes the plist, nix-darwin
# reloads the agent, and `RunAtLoad` runs the handoff, as the user, in the GUI
# session. A switch that changes nothing in the plist reloads nothing. (Any
# other plist change, such as the nix-store path, reloads it too, and the
# handoff then finds its own version current.) Because the agent lives in the
# user's LaunchAgents directory, `RunAtLoad` also runs it at every login; the
# handoff keeps a daemon that already runs the version and store it is given
# (`daemon_runs_installed_version`), and that is what makes this idempotent.
#
# KNOWN RISK, to be checked on a Mac: nix-darwin's `userLaunchdActivation` does
# not guard the `launchctl asuser ... load` with `|| true`, and its activation
# script runs under `set -e`, so a switch with no GUI session for the user may
# abort there; the plist is already installed, so the next switch skips the load
# and succeeds, and the agent runs at the user's next login.
#
# Only the primary user is served: nix-darwin manages no other user's agents.
#
# The agent sets AbandonProcessGroup: launchd kills what a finished job leaves
# in its process group, and the handoff's successor daemon is exactly that. It
# raises the open-file limit because macOS's soft default of 256 let a handed-over
# daemon die with "Too many open files".
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.agent-harbor.user-daemon;
  user = config.system.primaryUser;
  gcRoot = "${cfg.gcRootsDir}/daemon-${builtins.baseNameOf "${cfg.package}"}";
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
  options.services.agent-harbor.user-daemon = {
    enable = lib.mkEnableOption "the Agent Harbor per-user daemon handoff on `darwin-rebuild switch`";

    package = lib.mkOption {
      type = lib.types.package;
      default = pkgs.agent-harbor or pkgs.ah;
      defaultText = lib.literalExpression "pkgs.agent-harbor or pkgs.ah";
      description = "Agent Harbor package root to install and hand the primary user's daemon over to.";
    };

    group = lib.mkOption {
      type = lib.types.str;
      default = "staff";
      description = "macOS group that owns the activation metadata directories.";
    };

    userHome = lib.mkOption {
      type = lib.types.str;
      default = config.users.users.${user}.home or "/Users/${user}";
      defaultText = lib.literalExpression "config.users.users.\${config.system.primaryUser}.home";
      description = "Home directory of the primary user.";
    };

    applicationSupportDir = lib.mkOption {
      type = lib.types.str;
      default = "${cfg.userHome}/Library/Application Support/Agent Harbor";
      defaultText = lib.literalExpression ''"''${userHome}/Library/Application Support/Agent Harbor"'';
      description = "Base Application Support directory for Agent Harbor activation metadata.";
    };

    activationStore = lib.mkOption {
      type = lib.types.str;
      default = "${cfg.applicationSupportDir}/activation-store";
      defaultText = lib.literalExpression ''"''${applicationSupportDir}/activation-store"'';
      description = "Filesystem path for installed-version activation metadata.";
    };

    gcRootsDir = lib.mkOption {
      type = lib.types.str;
      default = "${cfg.applicationSupportDir}/nix-gcroots";
      defaultText = lib.literalExpression ''"''${applicationSupportDir}/nix-gcroots"'';
      description = "Directory for the indirect GC roots of live Agent Harbor runtime roots.";
    };

    pidFile = lib.mkOption {
      type = lib.types.str;
      default = "${cfg.applicationSupportDir}/server.pid";
      defaultText = lib.literalExpression ''"''${applicationSupportDir}/server.pid"'';
      description = "Daemon PID file the handoff finds the live daemon by.";
    };

    logDir = lib.mkOption {
      type = lib.types.str;
      default = "${cfg.userHome}/Library/Logs/Agent Harbor";
      defaultText = lib.literalExpression ''"''${userHome}/Library/Logs/Agent Harbor"'';
      description = "Directory for the handoff agent's stdout and stderr logs.";
    };

    nixStoreBin = lib.mkOption {
      type = lib.types.str;
      default = "${pkgs.nix}/bin/nix-store";
      defaultText = lib.literalExpression ''"''${pkgs.nix}/bin/nix-store"'';
      description = "nix-store executable used to register the indirect GC root.";
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = user != null;
        message = "services.agent-harbor.user-daemon needs system.primaryUser: nix-darwin loads user agents for that user only.";
      }
    ];

    environment.systemPackages = [ cfg.package ];

    # The root half: what the user cannot do for themselves. The GC root must
    # exist before the agent runs, and `launchd` is nix-darwin's activation
    # fragment that runs before the user agents are loaded.
    system.activationScripts.launchd.text = lib.mkBefore ''
      mkdir -p ${doubleQuote cfg.activationStore} ${doubleQuote cfg.gcRootsDir} ${doubleQuote cfg.logDir}
      if id -u ${lib.escapeShellArg user} >/dev/null 2>&1; then
        chown -R ${lib.escapeShellArg user}:${lib.escapeShellArg cfg.group} ${doubleQuote cfg.activationStore} ${doubleQuote cfg.gcRootsDir} ${doubleQuote cfg.logDir}
      fi
      rm -f ${doubleQuote gcRoot}
      ${lib.escapeShellArg cfg.nixStoreBin} --add-root ${doubleQuote gcRoot} --indirect --realise ${lib.escapeShellArg "${cfg.package}"}
      if id -u ${lib.escapeShellArg user} >/dev/null 2>&1; then
        chown -h ${lib.escapeShellArg user}:${lib.escapeShellArg cfg.group} ${doubleQuote gcRoot}
      fi
    '';

    launchd.user.agents.agent-harbor-activate-installed-version.serviceConfig = {
      Label = "com.agent-harbor.activate-installed-version";
      ProgramArguments = [
        "${cfg.package}/bin/ah"
        "server"
        "activate-installed-version"
        "--installed-version-dir"
        "${cfg.package}"
        "--storage-mode"
        "external-immutable"
        "--runtime-channel"
        "nix"
        "--activation-store"
        cfg.activationStore
        "--runtime-pin"
        gcRoot
        "--pid-file"
        cfg.pidFile
      ];
      RunAtLoad = true;
      AbandonProcessGroup = true;
      ProcessType = "Background";
      SoftResourceLimits.NumberOfFiles = 4096;
      StandardOutPath = "${cfg.logDir}/activate.out.log";
      StandardErrorPath = "${cfg.logDir}/activate.err.log";
      EnvironmentVariables = {
        AH_ACTIVATION_STORE = cfg.activationStore;
        AH_RUNTIME_ROOT = "${cfg.package}";
        AH_RUNTIME_ROOT_CHANNEL = "nix";
        AH_RUNTIME_GC_ROOT = gcRoot;
        AH_NIX_GC_ROOTS_DIR = cfg.gcRootsDir;
        AH_NIX_STORE_BIN = cfg.nixStoreBin;
        AH_BIN = "${cfg.package}/bin/ah";
        AH_DAEMON_PID_FILE = cfg.pidFile;
      };
    };
  };
}
