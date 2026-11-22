# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# The Home Manager module's declared enrollment (Self-Hosted-Fleet.md §3.2.1,
# "Configuration delivery"), evaluated through eval.nix:
#
#   1. `servers` and `vaultPassphraseFile` produce the managed file
#      $XDG_CONFIG_HOME/agent-harbor/managed.toml, whose TOML declares
#      `[daemon] autostart = true` and the `[servers.<name>]` entry with url,
#      auth_mode = "api_key", api_key_file and enroll; it holds no secret and
#      the module never writes the user's config.toml.
#   2. AH_MANAGED_CONFIG names that file in both the daemon unit's Environment
#      and home.sessionVariables; AH_VAULT_PASSPHRASE_FILE is in the unit's
#      Environment exactly when vaultPassphraseFile is set.
#   3. Without a declaration nothing of this is generated (an existing
#      installation is unchanged).
#   4. A key file in the Nix store, a declaration on Darwin, and an enrollment
#      with enableDaemon off fail the module's assertions.
#   5. A server with joinVault (Self-Hosted-Fleet.md §3.2.2) writes
#      `join_vault` and its pin and turns autostart on; a join without
#      vaultPassphraseFile, two joining servers, and a device name without
#      joinVault fail the assertions.
#
# Run by managed-config-declares-enrollment.sh; returns "ok" or throws naming
# the violated contract.
{
  lib,
  formats,
  package,
  nixStoreBin,
  home,
}:
let
  evalWith =
    isLinux: agentHarbor:
    import ./eval.nix {
      inherit
        lib
        formats
        package
        nixStoreBin
        home
        isLinux
        agentHarbor
        ;
    };

  keyFile = "/run/secrets/hub.key";
  passphraseFile = "/run/secrets/vault-passphrase";
  managedPath = "${home}/.config/agent-harbor/managed.toml";
  hub = {
    url = "https://hub.example.test";
    apiKeyFile = keyFile;
  };

  declared = evalWith true {
    enableDaemon = true;
    servers.hub = hub;
    vaultPassphraseFile = passphraseFile;
  };
  withoutPassphrase = evalWith true {
    enableDaemon = true;
    servers.hub = hub;
  };
  plain = evalWith true { enableDaemon = true; };
  inStore = evalWith true {
    enableDaemon = true;
    servers.hub = hub // {
      apiKeyFile = "${builtins.storeDir}/0000000000000000000000000000000-hub.key";
    };
  };
  # Self-Hosted-Fleet.md §3.2.2: a declared vault join.
  joining = evalWith true {
    enableDaemon = true;
    servers.hub = hub // {
      enroll = false;
      joinVault = true;
      vaultFingerprint = "ABCD:EF01:2345:6789";
    };
    vaultPassphraseFile = passphraseFile;
  };
  joiningWithoutPassphrase = evalWith true {
    enableDaemon = true;
    servers.hub = hub // {
      joinVault = true;
    };
  };
  joiningTwice = evalWith true {
    enableDaemon = true;
    servers.hub = hub // {
      joinVault = true;
    };
    servers.edge = hub // {
      joinVault = true;
    };
    vaultPassphraseFile = passphraseFile;
  };
  pinWithoutJoin = evalWith true {
    enableDaemon = true;
    servers.hub = hub // {
      deviceName = "builder";
    };
    vaultPassphraseFile = passphraseFile;
  };
  onDarwin = evalWith false { servers.hub = hub; };
  noDaemon = evalWith true {
    enableDaemon = false;
    servers.hub = hub;
  };

  hasEnv = result: entry: builtins.elem entry result.unitEnvironment;
  hasEnvNamed = result: name: lib.any (lib.hasPrefix "${name}=") result.unitEnvironment;

  check =
    what: ok: detail:
    if ok then true else throw "home-manager managed config assertion failed: ${what}; got ${detail}";

  checks = [
    (check "the managed file declares autostart and one enrolled API-key server" (
      declared.managedConfig != null
      &&
        declared.managedConfig.parsed == {
          daemon.autostart = true;
          servers.hub = {
            url = "https://hub.example.test";
            auth_mode = "api_key";
            api_key_file = keyFile;
            enroll = true;
          };
        }
    ) (builtins.toJSON declared.managedConfig))
    (check "the managed file holds no passphrase path and config.toml is not written" (
      !(lib.hasInfix passphraseFile declared.managedConfig.text)
      && !(builtins.elem "agent-harbor/config.toml" declared.configFiles)
      && builtins.elem "agent-harbor/managed.toml" declared.configFiles
    ) (builtins.toJSON declared.configFiles))
    # The module builds xdg.configFile from the daemon unit's entries and the
    # managed file with `//`: with both enableDaemon and a declaration, neither
    # set may drop the other.
    (check "the managed file sits beside, not in place of, the daemon unit's force-written entries" (
      builtins.all (name: builtins.elem name declared.configFiles) [
        "agent-harbor/managed.toml"
        "systemd/user/agent-harbor-daemon.service"
        "systemd/user/default.target.wants/agent-harbor-daemon.service"
      ]
      && builtins.elem "systemd/user/agent-harbor-daemon.service" plain.configFiles
      && !(builtins.elem "agent-harbor/managed.toml" plain.configFiles)
    ) "declared ${builtins.toJSON declared.configFiles}, plain ${builtins.toJSON plain.configFiles}")
    (check "AH_MANAGED_CONFIG names the managed file in the unit and the session"
      (
        hasEnv declared "AH_MANAGED_CONFIG=${managedPath}"
        && (declared.sessionVariables.AH_MANAGED_CONFIG or null) == managedPath
      )
      "unit ${builtins.toJSON declared.unitEnvironment}, session ${
        builtins.toJSON (declared.sessionVariables.AH_MANAGED_CONFIG or null)
      }"
    )
    (check "AH_VAULT_PASSPHRASE_FILE is in the unit exactly when vaultPassphraseFile is set"
      (
        hasEnv declared "AH_VAULT_PASSPHRASE_FILE=${passphraseFile}"
        && !(hasEnvNamed withoutPassphrase "AH_VAULT_PASSPHRASE_FILE")
        && hasEnv withoutPassphrase "AH_MANAGED_CONFIG=${managedPath}"
        && !(declared.sessionVariables ? AH_VAULT_PASSPHRASE_FILE)
      )
      "with ${builtins.toJSON declared.unitEnvironment}, without ${builtins.toJSON withoutPassphrase.unitEnvironment}"
    )
    (check "a clean declaration fails no assertion" (
      declared.failedAssertions == [ ] && withoutPassphrase.failedAssertions == [ ]
    ) (builtins.toJSON (declared.failedAssertions ++ withoutPassphrase.failedAssertions)))
    (check "without a declaration no managed file and no AH_MANAGED_CONFIG" (
      plain.managedConfig == null
      && !(hasEnvNamed plain "AH_MANAGED_CONFIG")
      && !(hasEnvNamed plain "AH_VAULT_PASSPHRASE_FILE")
      && !(plain.sessionVariables ? AH_MANAGED_CONFIG)
      && plain.failedAssertions == [ ]
    ) "unit ${builtins.toJSON plain.unitEnvironment}, files ${builtins.toJSON plain.configFiles}")
    (check "a key file in the Nix store fails the module's assertions" (lib.any (
      m: lib.hasInfix "programs.agent-harbor.servers.hub.apiKeyFile" m && lib.hasInfix "Nix store" m
    ) inStore.failedAssertions) (builtins.toJSON inStore.failedAssertions))
    (check "a declared vault join writes join_vault and the pin, and runs the daemon at startup"
      (
        joining.managedConfig != null
        &&
          joining.managedConfig.parsed == {
            daemon.autostart = true;
            servers.hub = {
              url = "https://hub.example.test";
              auth_mode = "api_key";
              api_key_file = keyFile;
              enroll = false;
              join_vault = true;
              vault_fingerprint = "ABCD:EF01:2345:6789";
            };
          }
        && hasEnv joining "AH_VAULT_PASSPHRASE_FILE=${passphraseFile}"
        && joining.failedAssertions == [ ]
      )
      (
        builtins.toJSON [
          joining.managedConfig
          joining.failedAssertions
        ]
      )
    )
    (check "a vault join without vaultPassphraseFile fails the module's assertions" (lib.any
      (m: lib.hasInfix "joinVault needs programs.agent-harbor.vaultPassphraseFile" m)
      joiningWithoutPassphrase.failedAssertions
    ) (builtins.toJSON joiningWithoutPassphrase.failedAssertions))
    (check "two servers joining a vault fail the module's assertions" (lib.any (
      m: lib.hasInfix "at most one server may set joinVault" m
    ) joiningTwice.failedAssertions) (builtins.toJSON joiningTwice.failedAssertions))
    (check "a device name without joinVault fails the module's assertions" (lib.any (
      m: lib.hasInfix "apply only with programs.agent-harbor.servers.hub.joinVault" m
    ) pinWithoutJoin.failedAssertions) (builtins.toJSON pinWithoutJoin.failedAssertions))
    (check "a declaration on Darwin fails the module's assertions"
      (lib.any (lib.hasInfix "Linux/systemd-user only: on Darwin") onDarwin.failedAssertions)
      (builtins.toJSON onDarwin.failedAssertions)
    )
    (check "an enrollment without the module's daemon unit fails the module's assertions"
      (lib.any (lib.hasInfix "set programs.agent-harbor.enableDaemon = true") noDaemon.failedAssertions)
      (builtins.toJSON noDaemon.failedAssertions)
    )
  ];
in
if builtins.all (x: x == true) checks then "ok" else throw "unreachable"
