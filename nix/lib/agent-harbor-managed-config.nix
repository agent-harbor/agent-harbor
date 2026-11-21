# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Shared by the NixOS user-daemon module and the Home Manager module: the
# options that declare a headless enrollment, the managed configuration file
# they generate, and the checks on the secret file paths they name.
#
# The managed file is the per-account configuration layer a deployment tool
# writes instead of the user's own config.toml (specs/Configuration.md § The
# managed layer). What it declares is Self-Hosted-Fleet.md §3.2.1: a
# `[servers.<name>]` entry with `enroll = true`, `auth_mode = "api_key"` and
# `api_key_file`, plus `[daemon] autostart = true`, which together make the
# standard per-user daemon sign in and stay enrolled with no `ah login`; and,
# with `join_vault = true` (§3.2.2), join the vault the account's other
# machines share, waiting only for the approval on a trusted device.
#
# The file holds paths only. The API key and the vault passphrase stay in the
# files those paths name, which the deployment's secret manager provides
# readable by the account alone, and never in the Nix store.

{ lib, tomlFormat }:
let
  inherit (lib) mkOption types;

  # A secret file path: absolute and outside the store. A string, never a Nix
  # path value, which would copy the secret into the world-readable store; the
  # `str` option type already refuses path values, and these checks refuse a
  # string that names a store path anyway (an interpolated `${./secret}`).
  secretPathProblems =
    path:
    lib.optional (!(lib.hasPrefix "/" path)) "is not an absolute path"
    ++ lib.optional (
      lib.hasPrefix "${builtins.storeDir}/" path || path == builtins.storeDir
    ) "is in the Nix store, which every account can read"
    ++ lib.optional (lib.hasInfix "\n" path) "contains a newline";

  # The vault passphrase file's path also travels in a unit's environment
  # (`Environment=` or an `EnvironmentFile=` line), where whitespace, quotes
  # and backslashes would be re-parsed rather than carried verbatim.
  environmentPathProblems =
    path:
    secretPathProblems path
    ++ lib.optional (
      builtins.match ".*[[:space:]'\"\\].*" path != null
    ) "contains whitespace, a quote or a backslash, which a unit's environment cannot carry verbatim";
in
rec {
  /**
    The submodule of one `servers.<name>` entry: one hub the account signs in
    to with a long-lived API key, and (with `enroll`) keeps this host enrolled
    with as an executor.
  */
  serverSubmodule =
    { name, ... }:
    {
      options = {
        url = mkOption {
          type = types.str;
          example = "https://hub.example.com";
          description = "The server's base URL (`[servers.${name}] url`).";
        };

        apiKeyFile = mkOption {
          type = types.str;
          example = "/run/secrets/agent-harbor-hub.key";
          description = ''
            Absolute path of the file holding the account's API key for this
            server (`api_key_file`). The daemon re-reads it on every sign-in
            attempt, so a rotated key needs no restart. It must be readable by
            the account and must not be in the Nix store: provide it with a
            secret manager (agenix, sops-nix, systemd credentials).
          '';
        };

        enroll = mkOption {
          type = types.bool;
          default = true;
          description = ''
            Keep this host enrolled with the server as an executor
            (`enroll = true`, Self-Hosted-Fleet.md §3.2.1). When false the entry
            is only a catalog entry that `ah` commands can sign in to.
          '';
        };

        joinVault = mkOption {
          type = types.bool;
          default = false;
          description = ''
            Make this host a device of the vault the account's other machines
            share, through this server's enrollment relay (`join_vault = true`,
            Self-Hosted-Fleet.md §3.2.2). The per-user daemon posts the
            request and shows its fingerprint in `ah login status` and its
            log; approving it on a trusted device
            (`ah credentials device approve <FINGERPRINT>`) is the only manual
            step. At most one server may set it, and it needs
            `vaultPassphraseFile`: the passphrase this device protects its
            vault with.
          '';
        };

        vaultFingerprint = mkOption {
          type = types.nullOr types.str;
          default = null;
          example = "ABCD:EF01:2345:6789";
          description = ''
            The vault fingerprint the grant must carry (`vault_fingerprint`),
            as `ah credentials device list` shows it on a trusted device. A
            grant from another vault is then refused. Only with `joinVault`.
          '';
        };

        deviceName = mkOption {
          type = types.nullOr types.str;
          default = null;
          example = "builder";
          description = ''
            The name this device posts its vault enrollment request with
            (`device_name`); the host name when null. Only with `joinVault`.
          '';
        };

        settings = mkOption {
          type = tomlFormat.type;
          default = { };
          example = {
            fallback_urls = [ "https://hub-backup.example.com" ];
          };
          description = ''
            Further keys of the `[servers.${name}]` entry. The options above
            win over a key of the same name here.
          '';
        };
      };
    };

  /**
    Options shared by a NixOS account and a Home Manager user: `servers`,
    `vaultPassphraseFile` and `settings`. Each caller adds `autostart` with the
    default that fits it.
  */
  declarationOptions = {
    servers = mkOption {
      type = types.attrsOf (types.submodule serverSubmodule);
      default = { };
      description = ''
        Servers declared in the managed configuration file
        (`[servers.<name>]`), each signed in to with an API key file. An entry
        with `enroll` keeps this host enrolled through the per-user daemon
        (Self-Hosted-Fleet.md §3.2.1).
      '';
    };

    vaultPassphraseFile = mkOption {
      type = types.nullOr types.str;
      default = null;
      example = "/run/secrets/agent-harbor-vault-passphrase";
      description = ''
        Absolute path of a file holding the vault passphrase, given to the
        per-user daemon as `AH_VAULT_PASSPHRASE_FILE` so it can open accounts
        sealed for this device without the passphrase in its environment. The
        file must be readable by the account and must not be in the Nix
        store.
      '';
    };

    settings = mkOption {
      type = tomlFormat.type;
      default = { };
      example = {
        daemon.accept-remote-tasks = true;
      };
      description = ''
        Further keys of the managed configuration file. `servers` and
        `autostart` win over the keys they write here.
      '';
    };
  };

  /**
    The managed file's contents for one declaration: the free-form
    `settings`, then `[daemon] autostart` (when not null) and every
    `[servers.<name>]` entry on top.
  */
  managedSettings =
    {
      servers,
      settings,
      autostart,
      ...
    }:
    lib.recursiveUpdate settings (
      lib.optionalAttrs (autostart != null) { daemon.autostart = autostart; }
      // lib.optionalAttrs (servers != { }) {
        servers = lib.mapAttrs (
          _: server:
          lib.recursiveUpdate server.settings (
            {
              inherit (server) url enroll;
              auth_mode = "api_key";
              api_key_file = server.apiKeyFile;
            }
            // lib.optionalAttrs server.joinVault (
              {
                join_vault = true;
              }
              // lib.optionalAttrs (server.vaultFingerprint != null) {
                vault_fingerprint = server.vaultFingerprint;
              }
              // lib.optionalAttrs (server.deviceName != null) {
                device_name = server.deviceName;
              }
            )
          )
        ) servers;
      }
    );

  /**
    Whether a declaration writes anything, i.e. whether a managed file is
    generated at all.
  */
  declaresAnything = declaration: managedSettings declaration != { };

  /**
    The secret file paths of a declaration, as
    `{ option = { path; problems; }; }`, the option's name prefixed with
    `prefix`.
  */
  secretPaths =
    prefix: declaration:
    lib.optionalAttrs (declaration.vaultPassphraseFile != null) {
      "${prefix}.vaultPassphraseFile" = {
        path = declaration.vaultPassphraseFile;
        problems = environmentPathProblems declaration.vaultPassphraseFile;
      };
    }
    // lib.mapAttrs' (
      name: server:
      lib.nameValuePair "${prefix}.servers.${name}.apiKeyFile" {
        path = server.apiKeyFile;
        problems = secretPathProblems server.apiKeyFile;
      }
    ) declaration.servers;

  /**
    The assertions on a declaration's vault join (Self-Hosted-Fleet.md
    §3.2.2), option names prefixed with `prefix`: at most one server joins,
    a join needs the passphrase file, and the pin and device name are only
    meaningful with a join.
  */
  vaultJoinAssertions =
    prefix: declaration:
    let
      joining = lib.attrNames (lib.filterAttrs (_: server: server.joinVault) declaration.servers);
    in
    [
      {
        assertion = builtins.length joining <= 1;
        message = "${prefix}.servers.{${lib.concatStringsSep "," joining}}.joinVault: at most one server may set joinVault; a host joins one vault.";
      }
      {
        assertion = joining == [ ] || declaration.vaultPassphraseFile != null;
        message = "${prefix}.servers.${lib.concatStringsSep "," joining}.joinVault needs ${prefix}.vaultPassphraseFile: the passphrase this device protects the joined vault with.";
      }
    ]
    ++ lib.mapAttrsToList (name: server: {
      assertion = server.joinVault || (server.vaultFingerprint == null && server.deviceName == null);
      message = "${prefix}.servers.${name}.vaultFingerprint and .deviceName apply only with ${prefix}.servers.${name}.joinVault = true.";
    }) declaration.servers;

  /**
    One module assertion per secret path of a declaration: absolute, outside
    the Nix store, one line.
  */
  secretPathAssertions =
    prefix: declaration:
    lib.mapAttrsToList (
      option:
      { path, problems }:
      {
        assertion = problems == [ ];
        message = "${option} = \"${path}\" ${lib.concatStringsSep " and " problems}; it must name a secret file outside the Nix store by its absolute path.";
      }
    ) (secretPaths prefix declaration);
}
