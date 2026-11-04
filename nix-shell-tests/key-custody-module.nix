# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SDS21 verification: evaluate the `services.agent-harbor.key-custody` NixOS
# module with default options and assert the contract the milestone calls out:
#
#   1. The eval succeeds with an empty configuration block.
#   2. The produced systemd unit is *dormant*: `wantedBy = []`.
#   3. The unit's `ExecStart` references `${pkgs.ah}/bin/ah server key-custody`
#      and binds the socket under the runtime directory.
#   4. The unit runs as the service's own `ah-key-custody:ah-key-custody` uid,
#      declared even when `enable = false`.
#   5. The service's own socket runtime directory is created, and the state
#      directory is owned 0700 by the service uid (served user cannot read it).
#   6. The hardening the custody service needs is in place: NoNewPrivileges,
#      ProtectSystem=strict, ProtectHome, MemoryDenyWriteExecute, AF_UNIX only,
#      and CAP_SYS_PTRACE bounded but NOT ambient (the one capability
#      cross-uid peer verification needs, and no more).
#   7. A non-/var/lib stateDir does not expose its parent via StateDirectory.
#
# Run with:
#
#   nix eval -f nix-shell-tests/key-custody-module.nix
#
# Returns "ok" iff every assertion passes; any failure is a Nix evaluation
# error naming the violated contract. No VM and no root required: this is a
# pure module evaluation. The privileged system-uid activation
# (`nixos-rebuild switch`, the elevated installer) is OUTSTANDING and not
# exercised here.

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

  # Stub `ah` so the ExecStart substring assertions have a deterministic
  # /nix/store path to look for, without a real workspace build.
  stubAh = pkgs.writeShellScriptBin "ah" ''
    echo "stub ah binary for nix-shell-tests/key-custody-module.nix"
    exit 0
  '';

  evalWith =
    extra:
    import (pkgsPath + "/nixos/lib/eval-config.nix") {
      system = builtins.currentSystem;
      modules = [
        ../nix/nixos-modules/ah-key-custody.nix
        (
          { ... }:
          {
            system.stateVersion = "24.11";
            services.agent-harbor.key-custody = extra;
            nixpkgs.overlays = [
              (_final: _prev: {
                agent-harbor = stubAh;
                ah = stubAh;
              })
            ];
          }
        )
      ];
    };

  evalConfig = evalWith { };
  customEvalConfig = evalWith {
    package = stubAh;
    stateDir = "/srv/agent-harbor/key-custody";
  };

  unit = evalConfig.config.systemd.services.ah-key-custody;
  customUnit = customEvalConfig.config.systemd.services.ah-key-custody;
  users = evalConfig.config.users.users;
  groups = evalConfig.config.users.groups;

  sc = unit.serviceConfig;

  # --- Assertions ---------------------------------------------------

  assertWantedByEmpty =
    if unit.wantedBy == [ ] then
      true
    else
      throw "SDS21 assertion failed: ah-key-custody.wantedBy must be [] (dormant by default); got ${builtins.toJSON unit.wantedBy}";

  assertExecStart =
    if
      lib.hasInfix "/bin/ah server key-custody" sc.ExecStart
      && lib.hasInfix "/run/ah-key-custody/custody.sock" sc.ExecStart
    then
      true
    else
      throw "SDS21 assertion failed: ExecStart must run '<pkg>/bin/ah server key-custody' binding the runtime socket; got: ${sc.ExecStart}";

  assertExecStartReferencesStubAh =
    let
      needle = builtins.unsafeDiscardStringContext "${stubAh.outPath}/bin/ah";
      haystack = builtins.unsafeDiscardStringContext sc.ExecStart;
    in
    if lib.hasInfix needle haystack then
      true
    else
      throw "SDS21 assertion failed: ExecStart must reference the configured ah package store path; expected '${needle}', got: ${haystack}";

  assertUserAndGroup =
    if sc.User == "ah-key-custody" && sc.Group == "ah-key-custody" then
      true
    else
      throw "SDS21 assertion failed: unit must run as ah-key-custody:ah-key-custody; got User=${sc.User} Group=${sc.Group}";

  assertRuntimeAndState =
    if
      sc.RuntimeDirectory == "ah-key-custody"
      && sc.StateDirectory == "agent-harbor/key-custody"
      && sc.StateDirectoryMode == "0700"
      && builtins.elem "/var/lib/agent-harbor/key-custody" sc.ReadWritePaths
    then
      true
    else
      throw "SDS21 assertion failed: RuntimeDirectory/StateDirectory boundaries are wrong; got RuntimeDirectory=${
        builtins.toJSON (sc.RuntimeDirectory or null)
      } StateDirectory=${builtins.toJSON (sc.StateDirectory or null)}";

  assertCustomStateDirNoParentLeak =
    if
      (customUnit.serviceConfig.StateDirectory or null) == null
      && builtins.elem "/srv/agent-harbor/key-custody" customUnit.serviceConfig.ReadWritePaths
      && !(builtins.elem "/srv/agent-harbor" customUnit.serviceConfig.ReadWritePaths)
    then
      true
    else
      throw "SDS21 assertion failed: a non-/var/lib stateDir must not expose its parent in ReadWritePaths";

  assertHardening =
    if
      sc.NoNewPrivileges == true
      && sc.ProtectSystem == "strict"
      && sc.ProtectHome == true
      && sc.MemoryDenyWriteExecute == true
      && sc.RestrictAddressFamilies == [ "AF_UNIX" ]
    then
      true
    else
      throw "SDS21 assertion failed: the custody service hardening directives are not at their expected values";

  # CAP_SYS_PTRACE is the one capability cross-uid peer verification needs
  # (PTRACE_MODE_READ_FSCREDS to read a client's /proc/<pid>/exe and maps). It
  # is bounded, never ambient.
  assertPtraceBoundedNotAmbient =
    if sc.CapabilityBoundingSet == [ "CAP_SYS_PTRACE" ] && sc.AmbientCapabilities == [ ] then
      true
    else
      throw "SDS21 assertion failed: CAP_SYS_PTRACE must be bounded but not ambient; got bounding=${builtins.toJSON sc.CapabilityBoundingSet} ambient=${builtins.toJSON sc.AmbientCapabilities}";

  assertServiceUserDeclared =
    if
      builtins.hasAttr "ah-key-custody" users
      && users."ah-key-custody".isSystemUser == true
      && users."ah-key-custody".group == "ah-key-custody"
      && builtins.hasAttr "ah-key-custody" groups
    then
      true
    else
      throw "SDS21 assertion failed: module must declare the ah-key-custody system user and group even when enable = false";

  allChecks = [
    assertWantedByEmpty
    assertExecStart
    assertExecStartReferencesStubAh
    assertUserAndGroup
    assertRuntimeAndState
    assertCustomStateDirNoParentLeak
    assertHardening
    assertPtraceBoundedNotAmbient
    assertServiceUserDeclared
  ];

in
if builtins.all (x: x == true) allChecks then
  "ok"
else
  throw "SDS21 assertion failed: one or more checks returned non-true"
