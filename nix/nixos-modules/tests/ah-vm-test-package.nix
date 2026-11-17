# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# The `ah` package the fleet-hub VM tests install: a package providing bin/ah
# (the flake check), or a locally built executable wrapped with the store paths
# of the shared libraries it links against, so the module and the binary under
# review are tested together without a full Nix build of the package.
{
  pkgs,
  ahPackage ? null,
  ahBinary ? null,
  runtimeLibraryPath ? [ ],
  testName,
}:
let
  lib = pkgs.lib;
  runtimeLibrarySearchPath = lib.concatMapStringsSep ":" (path: "${path}/lib") runtimeLibraryPath;
in
if ahPackage != null then
  ahPackage
else if ahBinary != null then
  let
    binary = builtins.path {
      path = ahBinary;
      name = "agent-harbor-${testName}-ah-binary";
    };
  in
  pkgs.runCommand "agent-harbor-${testName}" { nativeBuildInputs = [ pkgs.makeWrapper ]; } ''
    mkdir -p "$out/bin" "$out/libexec"
    cp ${binary} "$out/libexec/ah"
    chmod +x "$out/libexec/ah"
    makeWrapper "$out/libexec/ah" "$out/bin/ah" \
      ${lib.optionalString (
        runtimeLibraryPath != [ ]
      ) "--prefix LD_LIBRARY_PATH : ${runtimeLibrarySearchPath}"}
  ''
else
  throw "${testName}: requires ahBinary or ahPackage"
