# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# System-wide NixOS integration for the per-user Agent Harbor daemon.
#
# This module installs a systemd user service definition and a user activation
# hook. The hook performs the Nix-specific GC-root orchestration and then calls
# the package-manager-neutral installed-version activation command.
#
# `accounts.<name>` declares, for one named account, a headless enrollment the
# per-user daemon keeps (Self-Hosted-Fleet.md §3.2.1): the module writes the
# account's managed configuration file /etc/agent-harbor/users/<name>.toml
# (specs/Configuration.md § The managed layer), enables lingering so the
# account's user manager and the daemon start at boot, and, when a vault
# passphrase file is named, writes /etc/agent-harbor/users/<name>.env, which
# the shared unit loads for that account alone (`EnvironmentFile=` with `%u`).

{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.agent-harbor.user-daemon;
  tomlFormat = pkgs.formats.toml { };
  managed = import ../lib/agent-harbor-managed-config.nix { inherit lib tomlFormat; };
  optionPrefix = "services.agent-harbor.user-daemon";
  # The account's per-account files, beside the system file
  # (/etc/agent-harbor/config.toml): the managed layer, and the environment
  # file the unit loads by the user manager's account name (`%u`).
  managedConfigDir = "agent-harbor/users";
  environmentFileUnitPath = "/etc/${managedConfigDir}/%u.env";
  accountSubmodule =
    { name, ... }:
    {
      options = managed.declarationOptions // {
        autostart = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = ''
            Write `[daemon] autostart = true` for ${name}, so the startup service
            runs the daemon (a declared enrollment does not imply it,
            Self-Hosted-Fleet.md §3.2.1).
          '';
        };

        linger = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = ''
            Enable lingering for ${name} (`users.users.${name}.linger`), so the
            account's systemd user manager, and with it the daemon, starts at
            boot rather than at the account's first login. This sets an option
            of `users.users.${name}`, so the account must be declared there;
            turn it off for an account created outside NixOS and run
            `loginctl enable-linger` instead.
          '';
        };
      };
    };
  accountsWithEnvironment = lib.filterAttrs (
    _: account: account.vaultPassphraseFile != null
  ) cfg.accounts;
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

    recoveryTimeoutSecs = lib.mkOption {
      type = lib.types.ints.positive;
      default = 180;
      description = "How long the user activation waits, after a hand-over that failed and left no daemon, for the startup service it starts to bring one up, before it fails and reports that no daemon serves.";
    };

    nixStoreBin = lib.mkOption {
      type = lib.types.str;
      default = "${pkgs.nix}/bin/nix-store";
      defaultText = lib.literalExpression ''"${pkgs.nix}/bin/nix-store"'';
      description = "nix-store executable used to register indirect GC roots for live Agent Harbor package roots.";
    };

    accounts = lib.mkOption {
      type = lib.types.attrsOf (lib.types.submodule accountSubmodule);
      default = { };
      example = lib.literalExpression ''
        {
          alice = {
            servers.hub = {
              url = "https://hub.example.com";
              apiKeyFile = "/run/secrets/agent-harbor-hub.key";
            };
            vaultPassphraseFile = "/run/secrets/agent-harbor-vault-passphrase";
          };
        }
      '';
      description = ''
        Accounts whose per-user daemon this host configures, keyed by login
        name. For each one the module writes the account's managed
        configuration file, `/etc/agent-harbor/users/<name>.toml`, which every
        `ah` the account runs reads and no other account does; it holds paths,
        never secrets. A server with `enroll` keeps the host enrolled with no
        `ah login` (Self-Hosted-Fleet.md §3.2.1).

        The daemon re-reads the declarations on each retry and on every `ah`
        command that pokes it, so a changed server list applies at the next
        `ah` command or daemon start; NixOS does not restart user units on
        switch (`restartIfChanged = false`). A changed `vaultPassphraseFile`
        path applies when the account's daemon next starts
        (`systemctl --user restart agent-harbor-daemon` as the account, or a
        reboot); a new passphrase in the same file needs no restart.
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    environment.systemPackages = [ cfg.package ];

    assertions =
      lib.concatLists (
        lib.mapAttrsToList (
          name: account:
          managed.secretPathAssertions "${optionPrefix}.accounts.${name}" account
          ++ managed.vaultJoinAssertions "${optionPrefix}.accounts.${name}" account
        ) cfg.accounts
      )
      ++ [
        {
          assertion = cfg.accounts == { } || cfg.enableService;
          message = "${optionPrefix}.accounts declares accounts whose daemon the startup service runs; set ${optionPrefix}.enableService = true.";
        }
      ]
      ++ lib.mapAttrsToList (name: _: {
        # The managed file's name is the account's login name; the daemon
        # refuses one that could leave the directory (config-core paths.rs).
        assertion = builtins.match "[A-Za-z0-9_][A-Za-z0-9_.-]*" name != null && name != "..";
        message = "${optionPrefix}.accounts.\"${name}\" is not an account name the managed file can be named after.";
      }) cfg.accounts;

    # The managed layer of each account (holds paths only, so the store and
    # /etc being world-readable is fine), and the environment file that hands
    # that account's daemon, and no other, its vault passphrase file.
    environment.etc =
      lib.mapAttrs' (
        name: account:
        lib.nameValuePair "${managedConfigDir}/${name}.toml" {
          source = tomlFormat.generate "agent-harbor-managed-${name}.toml" (managed.managedSettings account);
        }
      ) cfg.accounts
      // lib.mapAttrs' (
        name: account:
        lib.nameValuePair "${managedConfigDir}/${name}.env" {
          text = "AH_VAULT_PASSPHRASE_FILE='${account.vaultPassphraseFile}'\n";
        }
      ) accountsWithEnvironment;

    users.users = lib.mapAttrs (_: _: { linger = true; }) (
      lib.filterAttrs (_: account: account.linger) cfg.accounts
    );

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

      agent_harbor_activation_status=0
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
            --runtime-pin ${doubleQuote daemonGcRootShell} ||
          agent_harbor_activation_status=$?
      else
        agent_harbor_activate_installed_version || agent_harbor_activation_status=$?
      fi

      # Recovery belongs to this script and comes after the hand-over ended
      # (Daemon-Hot-Upgrades.md § Nix, NixOS). The startup service the switch
      # starts meanwhile exits beside a hand-over in progress, so a hand-over
      # that failed with no daemon left serving is recovered here, once: start
      # the startup service and wait for a daemon. A hand-over and recovery
      # that both fail fail this script, so the switch reports it.
      if [ "$agent_harbor_activation_status" -ne 0 ]; then
        agent_harbor_ah=${lib.escapeShellArg "${cfg.package}/bin/ah"}
        if "$agent_harbor_ah" server status >/dev/null 2>&1; then
          echo "agent-harbor: the installed-version activation failed (exit $agent_harbor_activation_status); a daemon still serves" >&2
          exit "$agent_harbor_activation_status"
        fi
        ${
          if cfg.enableService then
            ''
              if [ -n "''${XDG_RUNTIME_DIR:-}" ] && [ -S "''${XDG_RUNTIME_DIR}/bus" ]; then
                ${lib.escapeShellArg "${pkgs.systemd}/bin/systemctl"} --user start agent-harbor-daemon.service || true
                agent_harbor_waited=0
                while [ "$agent_harbor_waited" -lt ${toString cfg.recoveryTimeoutSecs} ]; do
                  if "$agent_harbor_ah" server status >/dev/null 2>&1; then
                    echo "agent-harbor: warning: the installed-version activation failed (exit $agent_harbor_activation_status) and left no daemon; the startup service started one" >&2
                    exit 0
                  fi
                  sleep 1
                  agent_harbor_waited=$((agent_harbor_waited + 1))
                done
              fi
            ''
          else
            ""
        }
        if ! "$agent_harbor_ah" server autostart status --json 2>/dev/null | grep -q '"run_at_startup": *true'; then
          echo "agent-harbor: the installed-version activation failed (exit $agent_harbor_activation_status) and left no daemon; run at startup is off, so none serves until the next ah command" >&2
          exit 0
        fi
        echo "agent-harbor: error: the installed-version activation failed (exit $agent_harbor_activation_status) and its recovery started no daemon; no Agent Harbor daemon serves" >&2
        exit 1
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

      # The daemon starts host tools by name (git to record what a session
      # changed), and its sessions and hand-over successors inherit its PATH.
      # Without this the unit gets systemd's minimal default, which has no git
      # (specs/Packaging.md, "The per-user startup service"). The user's and
      # the system's profiles come first; git and ssh are there in any case.
      path = [
        "%h/.nix-profile"
        "/etc/profiles/per-user/%u"
        "/run/current-system/sw"
        pkgs.git
        pkgs.openssh
      ];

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
        # The unit is shared by every account, so a setting meant for one
        # account's daemon comes from a file named by the account (`%u`). Only
        # an account declared with a vaultPassphraseFile has one; the `-`
        # makes it optional for everyone else. It holds only
        # AH_VAULT_PASSPHRASE_FILE=<path>, never the passphrase. An
        # environment file rather than a configuration key because both
        # readers of the passphrase, the daemon's vault unlock and the REST
        # server's credential stores, resolve it from the environment, before
        # and apart from configuration.
        EnvironmentFile = "-${environmentFileUnitPath}";
        ExecStart = "${cfg.package}/bin/ah server start --no-access-point-loop --at-startup";
        Restart = "on-failure";
        RestartSec = 2;
        SuccessExitStatus = "3";
        # The daemon's cgroup subtree is its own: it moves into a `daemon`
        # leaf, and a runner it forks creates the session cgroup its agent
        # runs in beside it (specs/Agent-Session-Supervision.md §5, §9.2).
        Delegate = true;
      };
    };
  };
}
