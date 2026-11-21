# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# cspell:words rels

# Pester 5, the PowerShell test framework, for the Windows install script's
# unit tests (tests/install-script-windows, `just test-install-script-windows-unit`),
# which run under the dev shell's pwsh on Linux.
#
# nixpkgs does not package Pester, and PowerShell 7 does not bundle it, so
# this is the PowerShell Gallery's .nupkg at a fixed version and hash. A
# .nupkg is a zip whose root is the module directory (Pester.psd1 beside
# Pester.psm1); the NuGet metadata beside it is dropped. Fetching it here,
# rather than with `Install-Module` at test time, keeps the tests offline and
# the module the one this hash names.
#   https://www.powershellgallery.com/packages/Pester/5.7.1
{ pkgs }:
let
  version = "5.7.1";
  nupkg = pkgs.fetchurl {
    name = "pester-${version}.nupkg";
    url = "https://www.powershellgallery.com/api/v2/package/Pester/${version}";
    hash = "sha256-SieQTGgUpfvkdY+OSYYfahmUrud7cRZaXEPANxumxYA=";
  };
in
pkgs.runCommand "pester-${version}"
  {
    nativeBuildInputs = [ pkgs.unzip ];
    meta = {
      description = "Pester ${version}, the PowerShell test framework (module directory)";
      homepage = "https://pester.dev";
      license = pkgs.lib.licenses.asl20;
    };
  }
  ''
    mkdir -p "$out"
    unzip -q ${nupkg} -d "$out"
    rm -rf "$out/_rels" "$out/package" "$out/[Content_Types].xml" "$out/Pester.nuspec"
    test -f "$out/Pester.psd1"
  ''
