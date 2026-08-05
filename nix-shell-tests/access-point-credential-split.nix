# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Product boundary verification for the hosted migration/serving credential
# split. Run with:
#
#   nix eval --impure --raw -f nix-shell-tests/access-point-credential-split.nix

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
  servingPackage = pkgs.writeShellScriptBin "ah-rest-server" "exit 0";
  migratePackage = pkgs.writeShellScriptBin "ah-migrate" "exit 0";

  baseModule = {
    system.stateVersion = "24.11";
    # Keep this a module-logic evaluation rather than a boot-loader/disk
    # configuration test; container mode removes those unrelated asserts.
    boot.isContainer = true;
    services.agent-harbor.access-point = {
      enable = true;
      package = servingPackage;
      inherit migratePackage;
      migrationSecretsFile = "/run/agent-harbor/migration.env";
      servingSecretsFile = "/run/agent-harbor/serving.env";
      migrationPhase = "schema-only-expansion";
      settings = {
        deploymentMode = "multi-tenant";
        jwtIssuer = "https://issuer.example.test";
        jwtAudience = "agent-harbor-api";
        platform.enable = true;
        execution.allowedWorkspacePrefixes = [ "/var/lib/agent-harbor/workspaces/" ];
      };
    };
  };
  evaluate =
    extra:
    import (pkgsPath + "/nixos/lib/eval-config.nix") {
      system = builtins.currentSystem;
      modules = [
        ../nix/nixos-modules/ah-access-point.nix
        (lib.recursiveUpdate baseModule extra)
      ];
    };
  evaluated = evaluate { };
  aliased = evaluate {
    services.agent-harbor.access-point.migrationSecretsFile = "/run/agent-harbor/serving.env";
  };
  implicitPhase = evaluate {
    services.agent-harbor.access-point.migrationPhase = null;
  };
  storedCredential = evaluate {
    services.agent-harbor.access-point.migrationSecretsFile = "${builtins.storeDir}/hosted-migration.env";
  };
  legacyCombined = evaluate {
    services.agent-harbor.access-point.secretsFile = "/run/agent-harbor/combined.env";
  };
  nixDsn = evaluate {
    services.agent-harbor.access-point.settings = {
      databaseUrl = "postgresql://owner:credential-value@db/app";
      servingDatabaseUrl = "postgresql://request:credential-value@db/app";
    };
  };
  assertionFailsWith =
    result: fragment:
    builtins.any (
      assertion: !assertion.assertion && has fragment assertion.message
    ) result.config.assertions;

  cfg = evaluated.config;
  preflight = cfg.systemd.services.agent-harbor-access-point-preflight;
  migration = cfg.systemd.services.agent-harbor-migrate;
  serving = cfg.systemd.services.agent-harbor-access-point;
  assertionsPass = builtins.all (assertion: assertion.assertion) cfg.assertions;
  has = lib.hasInfix;

  checkAssertions =
    if assertionsPass then true else throw "hosted credential-split module assertions failed";
  checkDisjointFiles =
    if
      migration.serviceConfig.EnvironmentFile == "/run/agent-harbor/migration.env"
      && serving.serviceConfig.EnvironmentFile == "/run/agent-harbor/serving.env"
      && migration.serviceConfig.EnvironmentFile != serving.serviceConfig.EnvironmentFile
    then
      true
    else
      throw "migration and serving EnvironmentFiles are not strictly disjoint";
  checkPreflight =
    if
      has "/bin/ah-migrate preflight" preflight.serviceConfig.ExecStart
      && has "--migration-environment-file /run/agent-harbor/migration.env" preflight.serviceConfig.ExecStart
      && has "--serving-environment-file /run/agent-harbor/serving.env" preflight.serviceConfig.ExecStart
      && builtins.elem "agent-harbor-access-point-preflight.service" migration.requires
    then
      true
    else
      throw "credential preflight is not a required migration dependency";
  checkMigrationPhase =
    if
      has "/bin/ah-migrate run --phase schema-only-expansion" migration.serviceConfig.ExecStart
      && !(has "AH_SERVING_DATABASE_URL" migration.serviceConfig.ExecStart)
      && !(has "AH_MIGRATION_DATABASE_URL" migration.serviceConfig.ExecStart)
    then
      true
    else
      throw "migration phase is not explicit or a DSN leaked into ExecStart";
  checkReleaseBlocking =
    if
      builtins.elem "agent-harbor-access-point-preflight.service" serving.requires
      && builtins.elem "agent-harbor-migrate.service" serving.requires
      && builtins.elem "agent-harbor-access-point-preflight.service" serving.after
      && builtins.elem "agent-harbor-migrate.service" serving.after
    then
      true
    else
      throw "preflight/migration failure is not release-blocking for serving";
  checkRuntimeSecretPathsStayRuntimeOnly =
    let
      triggers = builtins.toJSON {
        preflight = preflight.restartTriggers;
        migration = migration.restartTriggers;
      };
    in
    if
      !(has "/run/agent-harbor/migration.env" triggers) && !(has "/run/agent-harbor/serving.env" triggers)
    then
      true
    else
      throw "runtime EnvironmentFile path entered restartTriggers";
  checkNoDsnInDerivations =
    let
      rendered = builtins.toJSON {
        preflight = preflight.serviceConfig.ExecStart;
        migration = migration.serviceConfig.ExecStart;
        serving = serving.serviceConfig.ExecStart;
        servingEnvironment = serving.environment;
      };
    in
    if
      !(has "postgresql://" rendered)
      && !(has "DATABASE_URL=" rendered)
      && !(has "credential-value" rendered)
    then
      true
    else
      throw "credential-bearing DSN entered a rendered unit/derivation";
  checkNegativeAssertions =
    if
      assertionFailsWith aliased "must be distinct"
      && assertionFailsWith implicitPhase "explicit migrationPhase"
      && assertionFailsWith storedCredential "outside the Nix store"
      && assertionFailsWith legacyCombined "forbids the legacy combined secretsFile"
      && assertionFailsWith nixDsn "must remain at its non-secret default"
      && assertionFailsWith nixDsn "must come from servingSecretsFile"
    then
      true
    else
      throw "an invalid hosted credential topology was not rejected by module assertions";
in
assert checkAssertions;
assert checkDisjointFiles;
assert checkPreflight;
assert checkMigrationPhase;
assert checkReleaseBlocking;
assert checkRuntimeSecretPathsStayRuntimeOnly;
assert checkNoDsnInDerivations;
assert checkNegativeAssertions;
"ok"
