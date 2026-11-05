# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Home Manager integration for Nix-managed Agent Harbor installs.
#
# On every platform it installs the package and, on each switch, hands the
# user's daemon over to it (`ah server activate-installed-version`, run as the
# user, which is what reaches a per-user daemon). Only the optional systemd
# user unit (`enableDaemon`) is Linux-only: on macOS the daemon is started by
# `ah` itself or by its own LaunchAgent (`ah server autostart`).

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
      description = "Install the Agent Harbor per-user startup service (systemd user unit agent-harbor-daemon.service). It starts the daemon at login only when the user's run-at-startup setting (daemon.autostart) is on.";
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

    # Every platform: on 2026-11-05 a pin rollout handed over on every Linux
    # host and on no Mac, because this step was Linux-only
    # (tests/nix-home-manager-module/activation-hands-over-on-every-platform.sh).
    home.activation.agentHarborActivateInstalledVersion = lib.hm.dag.entryAfter [ "writeBoundary" ] ''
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
      ${
        if pkgs.stdenv.hostPlatform.isDarwin then
          # The successor daemon starts from this command, and every session
          # it launches inherits its PATH. On Linux it takes its predecessor's
          # instead (/proc/<pid>/environ); macOS has no /proc, and Home
          # Manager's activation PATH is a minimal tool set without /usr/bin.
          # So the command alone gets the user's ordinary PATH, Homebrew's
          # casks included (codex, agy); the rest of the activation keeps
          # Home Manager's (specs/Live-Upgrades.md OD-18).
          ''ah_path="$HOME/.nix-profile/bin:/etc/profiles/per-user/$USER/bin:/run/current-system/sw/bin:/nix/var/nix/profiles/default/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin:/opt/homebrew/sbin''${PATH:+:$PATH}"''
        else
          ''ah_path="$PATH"''
      }
      if ! PATH="$ah_path" ${lib.escapeShellArg "${cfg.package}/bin/ah"} server activate-installed-version \
        --installed-version-dir ${lib.escapeShellArg "${cfg.package}"} \
        --storage-mode external-immutable \
        --runtime-channel nix \
        --activation-store ${lib.escapeShellArg activationStore} \
        --runtime-pin ${lib.escapeShellArg daemonGcRoot}; then
        echo "agent-harbor: handing the per-user daemon over to ${cfg.package} failed; the previous daemon keeps serving" >&2
      fi
    '';

    # The per-user startup service (Packaging.md "Installed Services vs.
    # Activated Modes"): the same unit, under the same name, that
    # `ah server autostart` manages, so `ah server autostart status` sees it and
    # the two never install competing jobs. Installing it decides nothing:
    # `--at-startup` reads the user's "run at startup" setting
    # (`daemon.autostart`) and exits 0 when it is off, so nothing starts or
    # enrolls until the user turns it on or runs an `ah` command. Exit 3 means
    # "a daemon is already serving" (CLI/server.md `ah server start`); listing it
    # in SuccessExitStatus keeps Restart=on-failure from restarting the unit in a
    # loop beside that daemon. AH_STARTUP_SERVICE_MANAGER tells the CLI this
    # unit is Home Manager's, so it never rewrites it.
    # The unit lives at the very path `ah server autostart enable` (and
    # onboarding) writes as a regular file when Home Manager does not manage
    # it. Without `force`, a user who registered the service before enabling
    # this module would see `home-manager switch` abort in checkLinkTargets on
    # that file. The paths are the ones Home Manager's systemd module emits for
    # a unit and its `WantedBy=default.target` link; both are AH's own name, so
    # replacing whatever is there replaces AH's earlier registration.
    xdg.configFile = lib.mkIf cfg.enableDaemon {
      "systemd/user/agent-harbor-daemon.service".force = true;
      "systemd/user/default.target.wants/agent-harbor-daemon.service".force = true;
    };

    systemd.user.services.agent-harbor-daemon = lib.mkIf cfg.enableDaemon {
      Unit = {
        Description = "Agent Harbor per-user daemon";
        Documentation = "https://github.com/agent-harbor/agent-harbor";
        X-RestartIfChanged = false;
        # Bound Restart=on-failure explicitly instead of relying on systemd's
        # defaults (5 starts in 10 s, which the host may change), so a start
        # that fails every time stops after a known number of tries. Same
        # values as the CLI's unit.
        StartLimitIntervalSec = 300;
        StartLimitBurst = 5;
      };

      Service = {
        Type = "simple";
        ExecStart = "${cfg.package}/bin/ah server start --no-access-point-loop --at-startup";
        Restart = "on-failure";
        RestartSec = 2;
        SuccessExitStatus = "3";
        Environment = [
          "AH_STARTUP_SERVICE_MANAGER=home-manager"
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
