# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Evaluation test: the fleet hub module works when it is the ONLY Agent Harbor
# module a host imports.
#
# infra's macbook-2012 imports `ah-fleet-hub.nix` by path and nothing else, and
# the dotfiles' home-pc imports `nixosModules.ah-fleet-hub` alone. The hub sets
# `services.agent-harbor.postgresql` (the PostgreSQL profile) and reads
# `config.services.agent-harbor.postgresql.package`, options that
# `ah-postgresql.nix` declares. A hub module that leaves that import to its
# consumer fails to evaluate for every consumer that does not happen to import
# both, even with the default sqlite backend, because defining an undeclared
# option is an error whatever `mkIf` guards it. The sibling test
# (ah-fleet-hub-volume-eval-test.nix) imports both modules, so it cannot see
# this; this one imports the hub module and nothing else.
#
# It also imports ah-postgresql.nix beside the hub, the way the sibling test and
# `default.nix` (which lists every module by path) do, to prove the hub's own
# import of it is deduplicated by path rather than declaring the options twice.
# A host that imports the FUNCTION-valued flake export `nixosModules.ah-postgresql`
# beside the hub would still declare them twice: function modules carry no path
# to deduplicate on. No consumer does (infra, the dotfiles' home-pc and the
# in-repo tests were checked), and such a host should import the hub alone.
#
# Without the import, the failure is the module system's own evaluation error
# ("attribute 'postgresql' missing" while it reports the undeclared option),
# which `tryEval` cannot catch: the check then fails with a non-zero exit rather
# than a listed problem.
#
# Stub justification: `package` is a shell script named `ah`; nothing is built
# or run. Only the module system's evaluation is under test.
#
#   nix build .#checks.x86_64-linux.ah-fleet-hub-alone-eval-test
# or, without a Linux builder (an empty string passes):
#   nix eval --raw .#checks.x86_64-linux.ah-fleet-hub-alone-eval-test.EVAL_PROBLEMS

{
  pkgs ? import <nixpkgs> { },
  system ? pkgs.stdenv.hostPlatform.system,
}:

let
  inherit (pkgs) lib;

  stub = pkgs.writeShellScriptBin "ah" "exit 0";

  base = {
    boot.loader.grub.enable = false;
    fileSystems."/" = {
      device = "none";
      fsType = "tmpfs";
    };
    system.stateVersion = "25.05";
    services.agent-harbor.fleet-hub = {
      enable = true;
      package = stub;
      gatewayUrl = "https://hub.example.com:9443";
      fleet.listen = "0.0.0.0:9443";
    };
  };

  # Evaluate with exactly the given modules (plus the base host) as far as the
  # system's derivation path. That forces the module system's check that every
  # defined option is declared, which a lazily read unit would not (and which
  # is the check infra's toplevel evaluation trips over). A string, not the
  # config: deepSeq would walk into the package set.
  evaluate =
    modules:
    builtins.tryEval (
      let
        config =
          (import (pkgs.path + "/nixos/lib/eval-config.nix") {
            inherit system pkgs;
            modules = [ base ] ++ modules;
          }).config;
      in
      builtins.stringLength config.system.build.toplevel.drvPath > 0
    );

  hubAlone = [ ../ah-fleet-hub.nix ];
  postgresProfile = {
    services.agent-harbor.fleet-hub = {
      dataVolume.enable = true;
      database.backend = "postgresql";
    };
  };

  runtimeSelection = {
    services.agent-harbor.fleet-hub = {
      dataVolume.enable = true;
      tls.enable = true;
      runtimeSelection.enable = true;
    };
  };

  check = name: result: lib.optional (!result.success) "${name}: evaluation failed";

  evalProblems =
    check "the hub module imported alone (sqlite)" (evaluate hubAlone)
    ++ check "the hub module imported alone (postgresql profile)" (
      evaluate (hubAlone ++ [ postgresProfile ])
    )
    ++ check "the hub module imported alone (runtime selection)" (
      evaluate (hubAlone ++ [ runtimeSelection ])
    )
    ++ check "the hub module beside ah-postgresql.nix (same path, deduplicated)" (
      evaluate (hubAlone ++ [ ../ah-postgresql.nix ])
    );
in
pkgs.runCommand "ah-fleet-hub-alone-eval-test"
  {
    EVAL_PROBLEMS = lib.concatStringsSep "\n" evalProblems;
  }
  ''
    if [ -n "$EVAL_PROBLEMS" ]; then
      printf '%s\n' "$EVAL_PROBLEMS" >&2
      exit 1
    fi
    touch "$out"
  ''
