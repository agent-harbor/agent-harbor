# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Pure product-boundary verification for the restricted Admin API serving
# process. Run with:
#
#   nix eval --impure --raw -f nix-shell-tests/admin-api-credential-boundary.nix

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
  adminPackage = pkgs.writeShellScriptBin "ah-admin-api" "exit 0";

  baseModule = {
    system.stateVersion = "24.11";
    boot.isContainer = true;
    services.agent-harbor.admin-api = {
      enable = true;
      package = adminPackage;
      servingSecretsFile = "/run/credentials/agent-harbor-admin.env";
      settings = {
        bindAddress = "0.0.0.0";
        port = 3001;
      };
    };
  };
  evaluate =
    extra:
    import (pkgsPath + "/nixos/lib/eval-config.nix") {
      system = builtins.currentSystem;
      modules = [
        ../nix/nixos-modules/ah-admin-api.nix
        (lib.recursiveUpdate baseModule extra)
      ];
    };
  evaluated = evaluate { };
  storedCredential = evaluate {
    services.agent-harbor.admin-api.servingSecretsFile = "${builtins.storeDir}/admin-serving.env";
  };
  relativeCredential = evaluate {
    services.agent-harbor.admin-api.servingSecretsFile = "admin-serving.env";
  };
  missingCredential = evaluate {
    services.agent-harbor.admin-api.servingSecretsFile = null;
  };
  assertionFailsWith =
    result: fragment:
    builtins.any (
      assertion: !assertion.assertion && lib.hasInfix fragment assertion.message
    ) result.config.assertions;

  cfg = evaluated.config;
  serving = cfg.systemd.services.agent-harbor-admin-api;
  execStart = serving.serviceConfig.ExecStart;
  rendered = builtins.toJSON {
    inherit execStart;
    environment = serving.environment;
  };
  assertionsPass = builtins.all (assertion: assertion.assertion) cfg.assertions;
  has = lib.hasInfix;

  checkAssertions =
    if assertionsPass then true else throw "Admin API credential-boundary assertions failed";
  checkRuntimeEnvironmentFile =
    if serving.serviceConfig.EnvironmentFile == "/run/credentials/agent-harbor-admin.env" then
      true
    else
      throw "Admin API does not consume the exact runtime serving EnvironmentFile";
  checkExactArguments =
    if
      has "/bin/ah-admin-api" execStart
      && has "--bind 0.0.0.0" execStart
      && has "--port 3001" execStart
      && !(has "0.0.0.0:3001" execStart)
      && !(has "--database-url" execStart)
    then
      true
    else
      throw "Admin API host/port arguments do not match the binary contract";
  checkNoCredentialInterpolation =
    if
      !(has "postgresql://" rendered)
      && !(has "DATABASE_URL" rendered)
      && !(has "ORG_CONTEXT_HMAC_KEY" rendered)
      && !(has "BEARER_TOKENS" rendered)
      && !(has "SESSION_TOKENS" rendered)
      && !(has "AH_ADMIN_" rendered)
    then
      true
    else
      throw "Admin API rendered unit contains a credential value or stale variable";
  checkNegativeAssertions =
    if
      assertionFailsWith storedCredential "outside the Nix store"
      && assertionFailsWith relativeCredential "absolute runtime path"
      && assertionFailsWith missingCredential "requires servingSecretsFile"
    then
      true
    else
      throw "Admin API accepted an invalid serving credential path";
in
assert checkAssertions;
assert checkRuntimeEnvironmentFile;
assert checkExactArguments;
assert checkNoCredentialInterpolation;
assert checkNegativeAssertions;
"ok"
