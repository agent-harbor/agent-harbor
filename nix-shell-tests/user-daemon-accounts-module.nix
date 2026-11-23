# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Evaluate `services.agent-harbor.user-daemon.accounts` (the NixOS module
# nix/nixos-modules/ah-user-daemon.nix) and assert the contract of
# Self-Hosted-Fleet.md §3.2.1, "Configuration delivery":
#
#   1. Each account gets /etc/agent-harbor/users/<account>.toml, the managed
#      configuration layer, whose TOML (read back from the generated file)
#      declares `[daemon] autostart = true` and one
#      `[servers.<name>]` entry with url, auth_mode = "api_key",
#      api_key_file and enroll, plus any free-form settings. It holds paths,
#      never secrets.
#   2. Lingering is enabled for each account (and only with `linger`).
#   3. The shared user unit loads `-/etc/agent-harbor/users/%u.env`, and only
#      an account with a vaultPassphraseFile has that file, holding exactly
#      AH_VAULT_PASSPHRASE_FILE=<path>; the unit's own environment names no
#      account's passphrase file.
#   4. Two accounts do not leak into each other's files.
#   5. A secret path in the Nix store, or a relative one, fails the module's
#      assertions; a clean declaration fails none.
#   6. Without accounts the module writes no per-account file and enables no
#      lingering (an existing host is unchanged).
#   7. A server with joinVault (Self-Hosted-Fleet.md §3.2.2) writes
#      `join_vault = true`, `vault_fingerprint` and `device_name`; a join
#      without vaultPassphraseFile, two joining servers, and a pin without
#      joinVault fail the module's assertions.
#
# Run with (see `just test-user-daemon-module-nix`):
#
#   nix eval --impure --raw -f nix-shell-tests/user-daemon-accounts-module.nix
#
# Prints "ok" iff every assertion passes; a failure is an evaluation error that
# names the violated contract. Reading the generated TOML builds the small
# `pkgs.formats.toml` derivation (import from derivation).

let
  pkgsPath =
    if (builtins.tryEval <nixpkgs>).success then
      <nixpkgs>
    else
      builtins.fetchTarball {
        url = "https://github.com/NixOS/nixpkgs/archive/nixos-unstable.tar.gz";
      };

  pkgs = import pkgsPath { system = builtins.currentSystem; };
  lib = pkgs.lib;

  stubAh = pkgs.writeShellScriptBin "ah" ''
    echo "stub ah binary for nix-shell-tests/user-daemon-accounts-module.nix"
    exit 0
  '';

  evalWith =
    userDaemon:
    (import (pkgsPath + "/nixos/lib/eval-config.nix") {
      system = builtins.currentSystem;
      modules = [
        ../nix/nixos-modules/ah-user-daemon.nix
        (
          { ... }:
          {
            system.stateVersion = "24.11";
            users.users.alice.isNormalUser = true;
            users.users.bob.isNormalUser = true;
            services.agent-harbor.user-daemon = {
              enable = true;
              package = stubAh;
            }
            // userDaemon;
          }
        )
      ];
    }).config;

  aliceKey = "/run/secrets/alice-hub.key";
  alicePassphrase = "/run/secrets/alice-vault-passphrase";
  bobKey = "/var/lib/secrets/bob-edge.key";

  config = evalWith {
    accounts = {
      alice = {
        servers.hub = {
          url = "https://hub.example.test";
          apiKeyFile = aliceKey;
          settings.fallback_urls = [ "https://hub-backup.example.test" ];
        };
        vaultPassphraseFile = alicePassphrase;
      };
      bob = {
        servers.edge = {
          url = "https://edge.example.test";
          apiKeyFile = bobKey;
          enroll = false;
        };
        autostart = false;
        linger = false;
        settings.daemon.accept-remote-tasks = false;
      };
    };
  };
  # Self-Hosted-Fleet.md §3.2.2: a declared vault join.
  joinConfig = evalWith {
    accounts.alice = {
      servers.hub = {
        url = "https://hub.example.test";
        apiKeyFile = aliceKey;
        joinVault = true;
        vaultFingerprint = "ABCD:EF01:2345:6789";
        deviceName = "builder";
      };
      vaultPassphraseFile = alicePassphrase;
    };
  };
  joinWithoutPassphrase = evalWith {
    accounts.alice.servers.hub = {
      url = "https://hub.example.test";
      apiKeyFile = aliceKey;
      joinVault = true;
    };
  };
  joinTwice = evalWith {
    accounts.alice = {
      servers.hub = {
        url = "https://hub.example.test";
        apiKeyFile = aliceKey;
        joinVault = true;
      };
      servers.edge = {
        url = "https://edge.example.test";
        apiKeyFile = aliceKey;
        joinVault = true;
      };
      vaultPassphraseFile = alicePassphrase;
    };
  };
  pinWithoutJoin = evalWith {
    accounts.alice = {
      servers.hub = {
        url = "https://hub.example.test";
        apiKeyFile = aliceKey;
        vaultFingerprint = "ABCD:EF01:2345:6789";
      };
      vaultPassphraseFile = alicePassphrase;
    };
  };
  emptyConfig = evalWith { };
  storeConfig = evalWith {
    accounts.alice = {
      servers.hub = {
        url = "https://hub.example.test";
        apiKeyFile = "${builtins.storeDir}/0000000000000000000000000000000-hub.key";
      };
      vaultPassphraseFile = "secrets/vault-passphrase";
    };
  };

  # This module's failed assertions (the bare test system also fails NixOS's
  # own fileSystems/bootloader assertions, which are not under test here).
  failedAssertions =
    cfg:
    lib.filter (lib.hasPrefix "services.agent-harbor.user-daemon") (
      map (a: a.message) (lib.filter (a: !a.assertion) cfg.assertions)
    );

  etc = config.environment.etc;
  readToml = name: builtins.fromTOML (builtins.readFile etc."agent-harbor/users/${name}.toml".source);
  unit = config.systemd.user.services.agent-harbor-daemon;

  check =
    what: ok: detail:
    if ok then true else throw "user-daemon accounts assertion failed: ${what}; got ${detail}";

  checks = [
    (check "alice's managed file declares autostart and one enrolled API-key server" (
      readToml "alice" == {
        daemon.autostart = true;
        servers.hub = {
          url = "https://hub.example.test";
          auth_mode = "api_key";
          api_key_file = aliceKey;
          enroll = true;
          fallback_urls = [ "https://hub-backup.example.test" ];
        };
      }
    ) (builtins.toJSON (readToml "alice")))
    (check "bob's managed file carries his own declaration and settings" (
      readToml "bob" == {
        daemon = {
          autostart = false;
          accept-remote-tasks = false;
        };
        servers.edge = {
          url = "https://edge.example.test";
          auth_mode = "api_key";
          api_key_file = bobKey;
          enroll = false;
        };
      }
    ) (builtins.toJSON (readToml "bob")))
    (check "the managed files name no other account's server or secret" (
      !(lib.hasInfix bobKey (builtins.readFile etc."agent-harbor/users/alice.toml".source))
      && !(lib.hasInfix aliceKey (builtins.readFile etc."agent-harbor/users/bob.toml".source))
      && !(lib.hasInfix alicePassphrase (builtins.readFile etc."agent-harbor/users/alice.toml".source))
    ) "a file naming another account's path")
    (check "lingering follows each account's linger option"
      (config.users.users.alice.linger == true && config.users.users.bob.linger != true)
      "alice ${builtins.toJSON config.users.users.alice.linger}, bob ${builtins.toJSON config.users.users.bob.linger}"
    )
    (check "only an account with a vaultPassphraseFile has an environment file, holding only that path"
      (
        etc."agent-harbor/users/alice.env".text == "AH_VAULT_PASSPHRASE_FILE='${alicePassphrase}'\n"
        && !(etc ? "agent-harbor/users/bob.env")
      )
      (builtins.toJSON (lib.filterAttrs (n: _: lib.hasSuffix ".env" n) etc))
    )
    (check "the shared unit loads the account's environment file by %u, optionally" (
      unit.serviceConfig.EnvironmentFile == "-/etc/agent-harbor/users/%u.env"
    ) (builtins.toJSON (unit.serviceConfig.EnvironmentFile or null)))
    (check "the shared unit's own environment names no account's passphrase file or managed file" (
      !(unit.environment ? AH_VAULT_PASSPHRASE_FILE)
      && !(unit.environment ? AH_VAULT_PASSPHRASE)
      && !(unit.environment ? AH_MANAGED_CONFIG)
    ) (builtins.toJSON (builtins.attrNames unit.environment)))
    (check "a clean declaration fails none of the module's assertions" (
      failedAssertions config == [ ]
    ) (builtins.toJSON (failedAssertions config)))
    (check "a store-path key file and a relative passphrase file fail the module's assertions" (
      let
        failed = failedAssertions storeConfig;
      in
      builtins.length failed == 2
      && lib.any (
        m: lib.hasInfix "accounts.alice.servers.hub.apiKeyFile" m && lib.hasInfix "Nix store" m
      ) failed
      && lib.any (
        m: lib.hasInfix "accounts.alice.vaultPassphraseFile" m && lib.hasInfix "not an absolute path" m
      ) failed
    ) (builtins.toJSON (failedAssertions storeConfig)))
    (check "a declared vault join writes join_vault, the pin and the device name, and passes" (
      let
        toml = builtins.fromTOML (
          builtins.readFile joinConfig.environment.etc."agent-harbor/users/alice.toml".source
        );
      in
      toml.servers.hub.join_vault == true
      && toml.servers.hub.vault_fingerprint == "ABCD:EF01:2345:6789"
      && toml.servers.hub.device_name == "builder"
      && toml.servers.hub.enroll == true
      && failedAssertions joinConfig == [ ]
    ) (builtins.toJSON (failedAssertions joinConfig)))
    (check "a server without joinVault writes no join keys" (
      !((readToml "alice").servers.hub ? join_vault) && !((readToml "bob").servers.edge ? join_vault)
    ) (builtins.toJSON (readToml "alice")))
    (check "a vault join without vaultPassphraseFile fails the module's assertions"
      (lib.any (
        m: lib.hasInfix "joinVault needs" m && lib.hasInfix "accounts.alice.vaultPassphraseFile" m
      ) (failedAssertions joinWithoutPassphrase))
      (builtins.toJSON (failedAssertions joinWithoutPassphrase))
    )
    (check "two servers joining a vault fail the module's assertions" (lib.any (
      m: lib.hasInfix "at most one server may set joinVault" m
    ) (failedAssertions joinTwice)) (builtins.toJSON (failedAssertions joinTwice)))
    (check "a vault pin without joinVault fails the module's assertions" (lib.any (
      m: lib.hasInfix "apply only with" m && lib.hasInfix "accounts.alice.servers.hub.joinVault" m
    ) (failedAssertions pinWithoutJoin)) (builtins.toJSON (failedAssertions pinWithoutJoin)))
    (check "without accounts no per-account file is written and no account lingers" (
      !(lib.any (lib.hasPrefix "agent-harbor/users/") (builtins.attrNames emptyConfig.environment.etc))
      && emptyConfig.users.users.alice.linger != true
      && failedAssertions emptyConfig == [ ]
    ) (builtins.toJSON (builtins.attrNames emptyConfig.environment.etc)))
  ];
in
if builtins.all (x: x == true) checks then "ok" else throw "unreachable"
