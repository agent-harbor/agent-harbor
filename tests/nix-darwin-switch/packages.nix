# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Test-only packages for the nix-darwin switch-flow integration proof.
#
# The guest first builds the real Darwin `ah` package from this repository and
# then asks this file for two distinct Nix package roots that wrap that real
# executable with the same Nix-aware wrapper snippet used by production
# packages. This keeps the runtime proof focused on Darwin activation and
# launchd behavior while still exercising the production wrapper contract.

{
  repo ? ../..,
  system ? builtins.currentSystem,
  # The remote harness copies the checkout without `.git`, so use a path flake
  # instead of `git+file:` here.
  flake ? builtins.getFlake "path:${toString repo}",
  pkgs ? flake.inputs.nixpkgs.legacyPackages.${system},
  ahPackage,
}:

let
  wrapperSnippet = import ../../nix/lib/agent-harbor-wrapper.nix;
  nixDarwin = flake.inputs.nixos-modules.inputs.nix-darwin or null;
  darwinRebuildPackage =
    if
      nixDarwin != null
      && nixDarwin ? packages
      && builtins.hasAttr system nixDarwin.packages
      && builtins.hasAttr "darwin-rebuild" nixDarwin.packages.${system}
    then
      nixDarwin.packages.${system}."darwin-rebuild"
    else
      null;

  mkAgentHarborPackage =
    suffix:
    pkgs.runCommand "agent-harbor-darwin-switch-${suffix}" { } ''
      mkdir -p "$out/bin" "$out/libexec" "$out/share/agent-harbor/ah-lib"
      cp ${ahPackage}/bin/ah "$out/libexec/ah-real"
      chmod +x "$out/libexec/ah-real"
      printf '%s\n' ${pkgs.lib.escapeShellArg suffix} > "$out/share/agent-harbor/darwin-switch-version"

      ${wrapperSnippet {
        inherit pkgs;
        ahExecutable = "$out/libexec/ah-real";
        sandboxToolsDir = ahPackage;
      }}
    '';

  testTools = pkgs.symlinkJoin {
    name = "agent-harbor-darwin-switch-test-tools";
    paths = [
      pkgs.bash
      pkgs.coreutils
      pkgs.findutils
      pkgs.gawk
      pkgs.gnugrep
      pkgs.gnused
      pkgs.jq
      pkgs.nix
    ]
    ++ pkgs.lib.optionals (darwinRebuildPackage != null) [ darwinRebuildPackage ];
  };
in
{
  versionN = mkAgentHarborPackage "n";
  versionNPlusOne = mkAgentHarborPackage "n-plus-one";
  inherit testTools;
}
