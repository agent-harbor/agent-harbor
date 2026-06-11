# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# M12 verification (Executor-Enrollment.plan.org): evaluate the
# `services.agent-harbor.enrollment-daemon` NixOS module with default
# options and assert the contract the spec calls out:
#
#   1. The eval succeeds with an empty configuration block
#      (`services.agent-harbor.enrollment-daemon = {};`).
#   2. The produced systemd unit is *dormant*: `wantedBy = []`.
#   3. The unit's `ExecStart` references the configured `ah` package
#      via `${pkgs.ah}/bin/ah server enrollment-agent`.
#   4. The unit is configured to run as `ah-enroll:ah-enroll` and the
#      three Unix groups (`ah-enroll`, `ah-enroll-admin`,
#      `ah-enroll-client`) are declared even though `enable = false`.
#
# Run with:
#
#   nix eval -f nix-shell-tests/enrollment-daemon-module.nix
#
# The expression returns the string "ok" iff every assertion passes;
# any failure surfaces as a Nix evaluation error with a clear message
# that identifies which contract was violated.

let
  # Pull nixpkgs from the system channel; fallback to the path stored
  # by the workspace's flake. This keeps the test self-contained for
  # `nix eval -f` while still working inside the `nix develop` shell.
  pkgsPath =
    if (builtins.tryEval <nixpkgs>).success then
      <nixpkgs>
    else
      builtins.fetchTarball {
        url = "https://github.com/NixOS/nixpkgs/archive/nixos-unstable.tar.gz";
      };

  pkgs = import pkgsPath { system = builtins.currentSystem; };
  lib = pkgs.lib;

  # Stub `ah` package — the eval test does not need a real build; it
  # just needs a derivation whose `outPath` is a Nix-store-shaped
  # string so the `ExecStart` substring assertion has something
  # deterministic to look for. Using `pkgs.writeShellScriptBin` keeps
  # the test light (no `cargoBuildPhase`) while still producing a
  # `/nix/store/...-ah/bin/ah` path.
  stubAh = pkgs.writeShellScriptBin "ah" ''
    echo "stub ah binary for nix-shell-tests/enrollment-daemon-module.nix"
    exit 0
  '';

  # Evaluate a minimal NixOS configuration that imports our module.
  evalConfig = import (pkgsPath + "/nixos/lib/eval-config.nix") {
    system = builtins.currentSystem;
    modules = [
      ../nix/nixos-modules/ah-enrollment-daemon.nix
      (
        { ... }:
        {
          # Required to make `nixos/lib/eval-config.nix` accept a
          # configuration that doesn't define a full system (no
          # bootloader, no fileSystems). `system.stateVersion` is the
          # only assertion we need to satisfy.
          system.stateVersion = "24.11";
          # M12 spec: the test imports the module with an empty
          # configuration block. The whole point is that defaults
          # produce a dormant-but-installed unit.
          services.agent-harbor.enrollment-daemon = { };
          # Inject the stub `ah` so the option default
          # (`pkgs.agent-harbor or pkgs.ah`) resolves without forcing
          # a real workspace build during eval.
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

  unit = evalConfig.config.systemd.services.ah-enrollment-daemon;
  users = evalConfig.config.users.users;
  groups = evalConfig.config.users.groups;

  # --- Assertions ---------------------------------------------------

  assertWantedByEmpty =
    if unit.wantedBy == [ ] then
      true
    else
      throw "M12 assertion failed: systemd.services.ah-enrollment-daemon.wantedBy must be [] (dormant by default); got ${builtins.toJSON unit.wantedBy}";

  execStart = unit.serviceConfig.ExecStart;

  # We check the ExecStart contains the literal suffix `/bin/ah server
  # enrollment-agent`. The store path on the left of `/bin/ah` is
  # contributed by the `${stubAh}` Nix-string interpolation; checking
  # the suffix avoids putting an unrealized store path into the regex
  # pattern (Nix's evaluator rejects such regexes in pure mode). The
  # presence of the package's store path is verified separately by
  # `assertExecStartReferencesStubAh` below using prefix-aware
  # `lib.hasInfix` whose pattern is built from `stubAh.outPath`.
  assertExecStartContainsSuffix =
    if lib.hasInfix "/bin/ah server enrollment-agent" execStart then
      true
    else
      throw "M12 assertion failed: ExecStart must invoke '<pkg>/bin/ah server enrollment-agent'; got: ${execStart}";

  # Separate check that the store path of the configured `ah` package
  # appears literally in the ExecStart. Build the needle with the
  # store-path string context stripped so the resulting regex string
  # is "context-free" — Nix's pure evaluator only rejects regex
  # arguments whose string context references unbuilt derivations.
  # The haystack (execStart) still carries context; `builtins.match`
  # accepts that since the second argument is the input to match.
  assertExecStartReferencesStubAh =
    let
      needle = builtins.unsafeDiscardStringContext "${stubAh.outPath}/bin/ah";
      haystack = builtins.unsafeDiscardStringContext execStart;
    in
    if lib.hasInfix needle haystack then
      true
    else
      throw "M12 assertion failed: ExecStart must reference the configured ah package's store path; expected to find '${needle}', got: ${haystack}";

  assertUserAndGroup =
    if unit.serviceConfig.User == "ah-enroll" && unit.serviceConfig.Group == "ah-enroll" then
      true
    else
      throw "M12 assertion failed: unit must run as ah-enroll:ah-enroll; got User=${unit.serviceConfig.User} Group=${unit.serviceConfig.Group}";

  assertRestart =
    if unit.serviceConfig.Restart == "always" then
      true
    else
      throw "M12 assertion failed: Restart must be 'always'; got ${unit.serviceConfig.Restart}";

  assertRuntimeDirectory =
    if unit.serviceConfig.RuntimeDirectory == "agent-harbor" then
      true
    else
      throw "M12 assertion failed: RuntimeDirectory must be 'agent-harbor'; got ${unit.serviceConfig.RuntimeDirectory}";

  assertHardening =
    if
      unit.serviceConfig.NoNewPrivileges == true
      && unit.serviceConfig.ProtectSystem == "strict"
      && unit.serviceConfig.ProtectHome == true
    then
      true
    else
      throw "M12 assertion failed: systemd hardening directives (NoNewPrivileges/ProtectSystem/ProtectHome) are not at their expected values";

  assertGroupsDeclared =
    let
      have = name: builtins.hasAttr name groups;
    in
    if have "ah-enroll" && have "ah-enroll-admin" && have "ah-enroll-client" then
      true
    else
      throw "M12 assertion failed: module must declare ah-enroll, ah-enroll-admin, ah-enroll-client groups";

  assertServiceUserDeclared =
    if
      builtins.hasAttr "ah-enroll" users
      && users."ah-enroll".isSystemUser == true
      && users."ah-enroll".group == "ah-enroll"
    then
      true
    else
      throw "M12 assertion failed: module must declare the ah-enroll system user with group ah-enroll";

  allChecks = [
    assertWantedByEmpty
    assertExecStartContainsSuffix
    assertExecStartReferencesStubAh
    assertUserAndGroup
    assertRestart
    assertRuntimeDirectory
    assertHardening
    assertGroupsDeclared
    assertServiceUserDeclared
  ];

in
if builtins.all (x: x == true) allChecks then
  "ok"
else
  throw "M12 assertion failed: one or more checks returned non-true"
