# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Home Manager integration for Nix-managed Agent Harbor installs.
#
# This module is intentionally Linux-focused for daemon management because the
# service contract uses systemd user units. Darwin users may still install the
# package through `home.packages`; LaunchAgent/socket activation needs a
# separate module before it can claim interruption-free daemon handoff.

{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.programs.agent-harbor;
  stateHome = config.xdg.stateHome or "${config.home.homeDirectory}/.local/state";
  activationStore = cfg.activationStore;
  gcRootsDir = cfg.gcRootsDir;
  nixStoreBin = cfg.nixStoreBin;
  daemonGcRoot = "${gcRootsDir}/daemon-${builtins.baseNameOf "${cfg.package}"}";
in
{
  options.programs.agent-harbor = {
    enable = lib.mkEnableOption "Agent Harbor";

    package = lib.mkOption {
      type = lib.types.package;
      default = pkgs.agent-harbor or pkgs.ah;
      defaultText = lib.literalExpression "pkgs.agent-harbor or pkgs.ah";
      description = "Agent Harbor package root to install and activate.";
    };

    enableDaemon = lib.mkOption {
      type = lib.types.bool;
      default = pkgs.stdenv.hostPlatform.isLinux;
      defaultText = lib.literalExpression "pkgs.stdenv.hostPlatform.isLinux";
      description = "Manage the Agent Harbor per-user daemon with systemd user services.";
    };

    activationStore = lib.mkOption {
      type = lib.types.str;
      default = "${stateHome}/agent-harbor/activation-store";
      defaultText = lib.literalExpression ''"${config.xdg.stateHome}/agent-harbor/activation-store"'';
      description = "Filesystem path for Agent Harbor hot-upgrade activation metadata.";
    };

    gcRootsDir = lib.mkOption {
      type = lib.types.str;
      default = "${stateHome}/agent-harbor/nix-gcroots";
      defaultText = lib.literalExpression ''"${config.xdg.stateHome}/agent-harbor/nix-gcroots"'';
      description = "Directory where the Nix integration creates indirect GC-root symlinks for live Agent Harbor runtime roots.";
    };

    nixStoreBin = lib.mkOption {
      type = lib.types.str;
      default = "${pkgs.nix}/bin/nix-store";
      defaultText = lib.literalExpression ''"${pkgs.nix}/bin/nix-store"'';
      description = "nix-store executable used to register indirect GC roots for live Agent Harbor package roots.";
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = pkgs.stdenv.hostPlatform.isLinux || !cfg.enableDaemon;
        message = "programs.agent-harbor.enableDaemon is currently Linux/systemd-user only; Darwin LaunchAgent support is not implemented by this module.";
      }
    ];

    home.packages = [ cfg.package ];
    home.sessionVariables = {
      AH_ACTIVATION_STORE = activationStore;
      AH_RUNTIME_ROOT = "${cfg.package}";
      AH_RUNTIME_ROOT_CHANNEL = "nix";
      AH_NIX_GC_ROOTS_DIR = gcRootsDir;
      AH_NIX_STORE_BIN = nixStoreBin;
      AH_BIN = "${cfg.package}/bin/ah";
    };

    home.activation.agentHarborActivateInstalledVersion = lib.hm.dag.entryAfter [ "writeBoundary" ] ''
      if [ "${if pkgs.stdenv.hostPlatform.isLinux then "1" else "0"}" = "1" ]; then
        mkdir -p ${lib.escapeShellArg activationStore} ${lib.escapeShellArg gcRootsDir}
        rm -f ${lib.escapeShellArg daemonGcRoot}
        ${lib.escapeShellArg nixStoreBin} --add-root ${lib.escapeShellArg daemonGcRoot} --indirect --realise ${lib.escapeShellArg "${cfg.package}"}
        export AH_ACTIVATION_STORE=${lib.escapeShellArg activationStore}
        export AH_RUNTIME_ROOT=${lib.escapeShellArg "${cfg.package}"}
        export AH_RUNTIME_ROOT_CHANNEL=nix
        export AH_RUNTIME_GC_ROOT=${lib.escapeShellArg daemonGcRoot}
        export AH_NIX_GC_ROOTS_DIR=${lib.escapeShellArg gcRootsDir}
        export AH_NIX_STORE_BIN=${lib.escapeShellArg nixStoreBin}
        export AH_BIN=${lib.escapeShellArg "${cfg.package}/bin/ah"}
        # A failed hand-over rolls back and leaves the previous daemon serving
        # (specs/Daemon-Hot-Upgrades.md), so it is reported, not allowed to
        # abort the rest of the switch: the new package is installed either
        # way, and the next activation retries.
        if ! ${lib.escapeShellArg "${cfg.package}/bin/ah"} server activate-installed-version \
          --installed-version-dir ${lib.escapeShellArg "${cfg.package}"} \
          --storage-mode external-immutable \
          --runtime-channel nix \
          --activation-store ${lib.escapeShellArg activationStore} \
          --runtime-pin ${lib.escapeShellArg daemonGcRoot}; then
          echo "agent-harbor: handing the per-user daemon over to ${cfg.package} failed; the previous daemon keeps serving" >&2
        fi
      fi
    '';

    systemd.user.services.agent-harbor = lib.mkIf cfg.enableDaemon {
      Unit = {
        Description = "Agent Harbor user daemon";
        Documentation = "https://github.com/agent-harbor/agent-harbor";
        X-RestartIfChanged = false;
      };

      Service = {
        Type = "simple";
        ExecStart = "${cfg.package}/bin/ah server start --no-access-point-loop";
        Restart = "on-failure";
        RestartSec = 2;
        Environment = [
          "AH_ACTIVATION_STORE=${activationStore}"
          "AH_RUNTIME_ROOT=${cfg.package}"
          "AH_RUNTIME_ROOT_CHANNEL=nix"
          "AH_RUNTIME_GC_ROOT=${daemonGcRoot}"
          "AH_NIX_GC_ROOTS_DIR=${gcRootsDir}"
          "AH_NIX_STORE_BIN=${nixStoreBin}"
          "AH_BIN=${cfg.package}/bin/ah"
        ];
      };

      Install = {
        WantedBy = [ "default.target" ];
      };
    };
  };
}
