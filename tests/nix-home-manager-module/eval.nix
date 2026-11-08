# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Evaluate nix/home-manager-module.nix for one platform, without Home Manager.
#
# The module is evaluated with nixpkgs' module system and stub declarations of
# the Home Manager options it sets (`home.*`, `systemd.user.services`,
# `assertions`, `xdg.stateHome`, `xdg.configFile`), plus `lib.hm.dag.entryAfter`. That is enough
# to read what it generates: the activation step's script and whether it
# declares a systemd user unit. A stub, not Home Manager itself, because the
# question asked of it is only "what does the module generate for this
# platform", which the module system answers without building anything.
#
# Usage: nix eval --impure --json --expr \
#   'import ./tests/nix-home-manager-module/eval.nix { lib = …; isLinux = false; package = …; nixStoreBin = …; }'
{
  lib,
  isLinux,
  # The package root and nix-store the generated script runs: a test passes
  # stubs that record how they were called.
  package,
  nixStoreBin,
  # The user's home directory the generated script works under.
  home,
}:
let
  hmLib = lib.extend (
    _: _: {
      hm.dag.entryAfter = after: data: { inherit after data; };
    }
  );
  stubOptions = {
    options = {
      assertions = lib.mkOption {
        type = lib.types.listOf lib.types.attrs;
        default = [ ];
      };
      home.packages = lib.mkOption {
        type = lib.types.listOf lib.types.anything;
        default = [ ];
      };
      home.sessionVariables = lib.mkOption {
        type = lib.types.attrsOf lib.types.anything;
        default = { };
      };
      home.activation = lib.mkOption {
        type = lib.types.attrsOf lib.types.anything;
        default = { };
      };
      home.homeDirectory = lib.mkOption {
        type = lib.types.str;
        default = home;
      };
      systemd.user.services = lib.mkOption {
        type = lib.types.attrsOf lib.types.anything;
        default = { };
      };
      xdg.configFile = lib.mkOption {
        type = lib.types.attrsOf lib.types.anything;
        default = { };
      };
      xdg.stateHome = lib.mkOption {
        type = lib.types.str;
        default = home + "/.local/state";
      };
    };
  };
  # Only what the module reads from `pkgs`.
  pkgs = {
    stdenv.hostPlatform = {
      inherit isLinux;
      isDarwin = !isLinux;
    };
    nix = builtins.dirOf (builtins.dirOf nixStoreBin);
  };
  evaluated = hmLib.evalModules {
    specialArgs = { inherit pkgs; };
    modules = [
      stubOptions
      ../../nix/home-manager-module.nix
      {
        programs.agent-harbor = {
          enable = true;
          # Derivation-shaped, as `types.package` requires; it interpolates
          # to the stub directory.
          package = {
            type = "derivation";
            name = "agent-harbor-stub";
            outPath = package;
          };
          inherit nixStoreBin;
          enableDaemon = false;
        };
      }
    ];
  };
  config = evaluated.config;
in
{
  activation = config.home.activation.agentHarborActivateInstalledVersion.data;
  systemdUnits = builtins.attrNames config.systemd.user.services;
  failedAssertions = map (assertion: assertion.message) (
    builtins.filter (assertion: !assertion.assertion) config.assertions
  );
}
