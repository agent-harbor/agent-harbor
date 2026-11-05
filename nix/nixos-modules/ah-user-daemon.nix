# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# System-wide NixOS integration for the per-user Agent Harbor daemon.
#
# This module installs a systemd user service definition and a user activation
# hook. The hook performs the Nix-specific GC-root orchestration and then calls
# the package-manager-neutral installed-version activation command.

{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.agent-harbor.user-daemon;
  activationStore = cfg.activationStore;
  gcRootsDir = cfg.gcRootsDir;
  daemonGcRoot = "${gcRootsDir}/daemon-${builtins.baseNameOf "${cfg.package}"}";
  userSpecifierToShell =
    value:
    builtins.replaceStrings
      [
        "%h"
        "%u"
      ]
      [
        "$HOME"
        "$USER"
      ]
      value;
  activationStoreShell = userSpecifierToShell activationStore;
  gcRootsDirShell = userSpecifierToShell gcRootsDir;
  daemonGcRootShell = userSpecifierToShell daemonGcRoot;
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
    enable = lib.mkEnableOption "the Agent Harbor per-user daemon managed by NixOS";

    package = lib.mkOption {
      type = lib.types.package;
      default = pkgs.agent-harbor or pkgs.ah;
      defaultText = lib.literalExpression "pkgs.agent-harbor or pkgs.ah";
      description = "Agent Harbor package root to install and activate for NixOS-managed user daemons.";
    };

    enableService = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Install the Agent Harbor per-user startup service as a system-wide systemd user unit (agent-harbor-daemon.service). It starts the daemon at login only for users whose run-at-startup setting (daemon.autostart) is on.";
    };

    activationStore = lib.mkOption {
      type = lib.types.str;
      default = "%h/.local/state/agent-harbor/activation-store";
      description = "Per-user path for Agent Harbor installed-version activation metadata. systemd user specifiers such as %h and %u are supported.";
    };

    gcRootsDir = lib.mkOption {
      type = lib.types.str;
      default = "%h/.local/state/agent-harbor/nix-gcroots";
      description = "Per-user directory where the NixOS user activation hook creates indirect GC-root symlinks for live Agent Harbor runtime roots.";
    };

    nixStoreBin = lib.mkOption {
      type = lib.types.str;
      default = "${pkgs.nix}/bin/nix-store";
      defaultText = lib.literalExpression ''"${pkgs.nix}/bin/nix-store"'';
      description = "nix-store executable used to register indirect GC roots for live Agent Harbor package roots.";
    };
  };

  config = lib.mkIf cfg.enable {
    environment.systemPackages = [ cfg.package ];

    system.userActivationScripts.agentHarborActivateInstalledVersion.text = ''
      mkdir -p ${doubleQuote activationStoreShell} ${doubleQuote gcRootsDirShell}
      rm -f ${doubleQuote daemonGcRootShell}
      ${lib.escapeShellArg cfg.nixStoreBin} --add-root ${doubleQuote daemonGcRootShell} --indirect --realise ${lib.escapeShellArg "${cfg.package}"}
      export AH_ACTIVATION_STORE=${doubleQuote activationStoreShell}
      export AH_RUNTIME_ROOT=${lib.escapeShellArg "${cfg.package}"}
      export AH_RUNTIME_ROOT_CHANNEL=nix
      export AH_RUNTIME_GC_ROOT=${doubleQuote daemonGcRootShell}
      export AH_NIX_GC_ROOTS_DIR=${doubleQuote gcRootsDirShell}
      export AH_NIX_STORE_BIN=${lib.escapeShellArg cfg.nixStoreBin}
      export AH_BIN=${lib.escapeShellArg "${cfg.package}/bin/ah"}

      agent_harbor_activate_installed_version() {
        ${lib.escapeShellArg "${cfg.package}/bin/ah"} server activate-installed-version \
          --installed-version-dir ${lib.escapeShellArg "${cfg.package}"} \
          --storage-mode external-immutable \
          --runtime-channel nix \
          --activation-store ${doubleQuote activationStoreShell} \
          --runtime-pin ${doubleQuote daemonGcRootShell}
      }

      if [ -n "''${XDG_RUNTIME_DIR:-}" ] && [ -S "''${XDG_RUNTIME_DIR}/bus" ]; then
        ${lib.escapeShellArg "${pkgs.systemd}/bin/systemd-run"} \
          --user \
          --scope \
          --quiet \
          --collect \
          --unit="agent-harbor-activate-installed-version-$$" \
          ${lib.escapeShellArg "${cfg.package}/bin/ah"} server activate-installed-version \
            --installed-version-dir ${lib.escapeShellArg "${cfg.package}"} \
            --storage-mode external-immutable \
            --runtime-channel nix \
            --activation-store ${doubleQuote activationStoreShell} \
            --runtime-pin ${doubleQuote daemonGcRootShell}
      else
        agent_harbor_activate_installed_version
      fi
    '';

    # The per-user startup service, as a system-wide user unit under the name
    # `ah server autostart` uses (agent-harbor-daemon.service), so the two are
    # one unit. `--at-startup` exits 0 unless the user's run-at-startup setting
    # (daemon.autostart) is on; exit 3 ("a daemon is already serving") counts
    # as success so Restart=on-failure does not loop beside a running daemon.
    # AH_STARTUP_SERVICE_MANAGER marks the unit as this module's.
    systemd.user.services.agent-harbor-daemon = lib.mkIf cfg.enableService {
      description = "Agent Harbor per-user daemon";
      documentation = [ "https://github.com/agent-harbor/agent-harbor" ];
      wantedBy = [ "default.target" ];
      restartIfChanged = false;

      # Bound Restart=on-failure explicitly instead of relying on systemd's
      # defaults (5 starts in 10 s, which the host may change), so a start
      # that fails every time stops after a known number of tries. Same
      # values as the CLI's unit.
      unitConfig = {
        StartLimitIntervalSec = 300;
        StartLimitBurst = 5;
      };

      environment = {
        AH_STARTUP_SERVICE_MANAGER = "nixos";
        AH_ACTIVATION_STORE = activationStore;
        AH_RUNTIME_ROOT = "${cfg.package}";
        AH_RUNTIME_ROOT_CHANNEL = "nix";
        AH_RUNTIME_GC_ROOT = daemonGcRoot;
        AH_NIX_GC_ROOTS_DIR = gcRootsDir;
        AH_NIX_STORE_BIN = cfg.nixStoreBin;
        AH_BIN = "${cfg.package}/bin/ah";
      };

      serviceConfig = {
        Type = "simple";
        ExecStart = "${cfg.package}/bin/ah server start --no-access-point-loop --at-startup";
        Restart = "on-failure";
        RestartSec = 2;
        SuccessExitStatus = "3";
      };
    };
  };
}
