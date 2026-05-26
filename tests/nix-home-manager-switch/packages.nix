# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Test-only packages for the Home Manager switch-flow integration test.
#
# These derivations deliberately wrap the same already-built `ah` executable as
# two distinct Nix package roots. The wrapper builder is shared with the
# production Nix package, so the test exercises the real runtime-root and
# runner-GC-root logic without rebuilding the full Rust workspace in Docker.

{
  repo ? ../..,
  system ? builtins.currentSystem,
  ahBinary,
}:

let
  flake = builtins.getFlake "git+file://${toString repo}";
  pkgs = flake.inputs.nixpkgs.legacyPackages.${system};
  wrapperSnippet = import ../../nix/lib/agent-harbor-wrapper.nix;
  ahBinarySource = builtins.path {
    path = ahBinary;
    name = "agent-harbor-current-ah-binary";
  };

  mkAgentHarborPackage =
    suffix:
    pkgs.runCommand "agent-harbor-hm-switch-${suffix}" { } ''
      mkdir -p "$out/bin" "$out/libexec" "$out/share/agent-harbor/ah-lib"
      cp ${ahBinarySource} "$out/libexec/ah-real"
      chmod +x "$out/libexec/ah-real"
      printf '%s\n' ${pkgs.lib.escapeShellArg suffix} > "$out/share/agent-harbor/hm-switch-version"

      ${wrapperSnippet {
        inherit pkgs;
        ahExecutable = "$out/libexec/ah-real";
        sandboxToolsDir = "$out";
      }}
    '';

  testTools = pkgs.symlinkJoin {
    name = "agent-harbor-hm-switch-test-tools";
    paths = [
      pkgs.bash
      pkgs.coreutils
      pkgs.findutils
      pkgs.gawk
      pkgs.gnugrep
      pkgs.gnused
      pkgs.home-manager
      pkgs.jq
      pkgs.nix
      pkgs.procps
      pkgs.util-linux
    ];
  };

  nixpkgsSource = pkgs.runCommand "agent-harbor-hm-switch-nixpkgs-source" { } ''
    ln -s ${flake.inputs.nixpkgs.outPath} "$out"
  '';
in
{
  versionN = mkAgentHarborPackage "n";
  versionNPlusOne = mkAgentHarborPackage "n-plus-one";
  inherit nixpkgsSource testTools;
  homeManager = pkgs.home-manager;
}
