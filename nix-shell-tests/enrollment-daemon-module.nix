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
#   5. Default, VM-specific, and non-/var/lib stateDir values produce matching
#      StateDirectory/ReadWritePaths boundaries without exposing their parent.
#   6. Served workspace directories (Executor-Enrollment.md §6.9): by default
#      the unit names none (the daemon serves the session account's own home,
#      never all of /home); `workspaceRoots` reaches the daemon as
#      AH_EXECUTOR_WORKSPACE_ROOTS and each root is writable, and bound in
#      when ProtectHome hides it.
#   7. Executor-Enrollment.md §2.3.3: the module provisions the `agent`
#      session account, and the unit declares the account it runs the daemon
#      as (AH_ENROLLMENT_SERVICE_USER), also under a `user =` override.
#   8. Self-Hosted-Fleet.md §3.2 declarative enrollments: a
#      `bootstrapTokenFile` enrollment keeps its credential and install flag;
#      an `apiKeyFile` enrollment loads the key as a systemd credential and
#      the provisioning script reads it from $CREDENTIALS_DIRECTORY via
#      `--api-key-file`, so the key's path never reaches ExecStart or the
#      script; an enrollment with both or neither credential fails the
#      module's assertions with a message naming it.
#   9. Login-First-Onboarding M6: each declarative enrollment runs the
#      unattended `ah login --server … --enrollment … --unless-enrolled`,
#      never the retired `ah enroll`.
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

  # VM images deliberately use /var/lib/ah/enrollment-daemon rather than the
  # general host default. Evaluate that production override independently so
  # StateDirectory and ReadWritePaths cannot silently diverge.
  vmEvalConfig = import (pkgsPath + "/nixos/lib/eval-config.nix") {
    system = builtins.currentSystem;
    modules = [
      ../nix/nixos-modules/ah-enrollment-daemon.nix
      (
        { ... }:
        {
          system.stateVersion = "24.11";
          services.agent-harbor.enrollment-daemon = {
            package = stubAh;
            stateDir = "/var/lib/ah/enrollment-daemon";
          };
        }
      )
    ];
  };

  customEvalConfig = import (pkgsPath + "/nixos/lib/eval-config.nix") {
    system = builtins.currentSystem;
    modules = [
      ../nix/nixos-modules/ah-enrollment-daemon.nix
      (
        { ... }:
        {
          system.stateVersion = "24.11";
          services.agent-harbor.enrollment-daemon = {
            package = stubAh;
            stateDir = "/srv/agent-harbor/enrollment-daemon";
          };
        }
      )
    ];
  };

  rootsEvalConfig = import (pkgsPath + "/nixos/lib/eval-config.nix") {
    system = builtins.currentSystem;
    modules = [
      ../nix/nixos-modules/ah-enrollment-daemon.nix
      (
        { ... }:
        {
          system.stateVersion = "24.11";
          services.agent-harbor.enrollment-daemon = {
            package = stubAh;
            workspaceRoots = [
              "/srv/ah-workspaces"
              "/home/build/workspaces"
            ];
          };
        }
      )
    ];
  };

  # A `user =` override: the daemon must still know it is the service
  # (Executor-Enrollment.md §2.3.3), so the unit declares the account.
  userEvalConfig = import (pkgsPath + "/nixos/lib/eval-config.nix") {
    system = builtins.currentSystem;
    modules = [
      ../nix/nixos-modules/ah-enrollment-daemon.nix
      (
        { ... }:
        {
          system.stateVersion = "24.11";
          services.agent-harbor.enrollment-daemon = {
            package = stubAh;
            user = "svc-ah";
          };
        }
      )
    ];
  };

  # Self-Hosted-Fleet.md §3.2: one enrollment of each credential kind, and
  # the two invalid shapes (both set, neither set).
  enrollmentsEval =
    enrollments:
    import (pkgsPath + "/nixos/lib/eval-config.nix") {
      system = builtins.currentSystem;
      modules = [
        ../nix/nixos-modules/ah-enrollment-daemon.nix
        (
          { ... }:
          {
            system.stateVersion = "24.11";
            services.agent-harbor.enrollment-daemon = {
              package = stubAh;
              inherit enrollments;
            };
          }
        )
      ];
    };
  tokenKeyPath = "/run/secrets/example-bootstrap-token";
  apiKeyPath = "/run/secrets/example-enroll-api-key";
  credsConfig =
    (enrollmentsEval {
      hub = {
        remoteServer = "https://hub.example.test:3001";
        fleetUrl = "https://fleet.example.test:4433";
        bootstrapTokenFile = tokenKeyPath;
      };
      edge = {
        remoteServer = "https://edge.example.test:3001";
        apiKeyFile = apiKeyPath;
      };
    }).config;
  bothConfig =
    (enrollmentsEval {
      both = {
        remoteServer = "https://hub.example.test:3001";
        bootstrapTokenFile = tokenKeyPath;
        apiKeyFile = apiKeyPath;
      };
    }).config;
  neitherConfig =
    (enrollmentsEval {
      neither = {
        remoteServer = "https://hub.example.test:3001";
      };
    }).config;
  # This module's failed assertions (the bare test system also fails NixOS's
  # own fileSystems/bootloader assertions, which are not under test here).
  failedAssertions =
    config:
    lib.filter (lib.hasPrefix "services.agent-harbor.enrollment-daemon") (
      map (a: a.message) (lib.filter (a: !a.assertion) config.assertions)
    );

  unit = evalConfig.config.systemd.services.ah-enrollment-daemon;
  rootsUnit = rootsEvalConfig.config.systemd.services.ah-enrollment-daemon;
  vmUnit = vmEvalConfig.config.systemd.services.ah-enrollment-daemon;
  customUnit = customEvalConfig.config.systemd.services.ah-enrollment-daemon;
  userUnit = userEvalConfig.config.systemd.services.ah-enrollment-daemon;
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
      unit.serviceConfig.NoNewPrivileges == false
      && unit.serviceConfig.ProtectSystem == "strict"
      && unit.serviceConfig.ProtectHome == "tmpfs"
    then
      true
    else
      throw "M12 assertion failed: systemd hardening directives (NoNewPrivileges/ProtectSystem/ProtectHome) are not at their expected values";

  assertStateDirectoryMatchesWritableBoundary =
    let
      defaultRw = unit.serviceConfig.ReadWritePaths;
      vmRw = vmUnit.serviceConfig.ReadWritePaths;
      customRw = customUnit.serviceConfig.ReadWritePaths;
    in
    if
      unit.serviceConfig.StateDirectory == "agent-harbor/enrollment-daemon"
      && builtins.elem "/var/lib/agent-harbor/enrollment-daemon" defaultRw
      && !(builtins.elem "/var/lib/agent-harbor" defaultRw)
      && vmUnit.serviceConfig.StateDirectory == "ah/enrollment-daemon"
      && builtins.elem "/var/lib/ah/enrollment-daemon" vmRw
      && !(builtins.elem "/var/lib/ah" vmRw)
      && (customUnit.serviceConfig.StateDirectory or null) == null
      && builtins.elem "/srv/agent-harbor/enrollment-daemon" customRw
      && !(builtins.elem "/srv/agent-harbor" customRw)
    then
      true
    else
      throw "M12 assertion failed: StateDirectory must resolve to the configured stateDir and ReadWritePaths must not expose its parent";

  assertWorkspaceRoots =
    let
      rw = rootsUnit.serviceConfig.ReadWritePaths;
      binds = rootsUnit.serviceConfig.BindPaths;
    in
    if
      !(builtins.hasAttr "AH_EXECUTOR_WORKSPACE_ROOTS" unit.environment)
      && unit.serviceConfig.BindPaths == [ "/home/agent" ]
      && !(builtins.elem "/home" unit.serviceConfig.ReadWritePaths)
      && rootsUnit.environment.AH_EXECUTOR_WORKSPACE_ROOTS == "/srv/ah-workspaces:/home/build/workspaces"
      && builtins.elem "-/srv/ah-workspaces" rw
      && builtins.elem "-/home/build/workspaces" rw
      && builtins.elem "-/home/build/workspaces" binds
      && !(builtins.elem "-/srv/ah-workspaces" binds)
    then
      true
    else
      throw "E1 assertion failed: workspaceRoots must default to none (the daemon then serves only the session account's home) and, when set, reach the daemon as AH_EXECUTOR_WORKSPACE_ROOTS with each root writable and bound in below /home; got default env ${
        builtins.toJSON (unit.environment.AH_EXECUTOR_WORKSPACE_ROOTS or null)
      }, roots env ${
        builtins.toJSON (rootsUnit.environment.AH_EXECUTOR_WORKSPACE_ROOTS or null)
      }, ReadWritePaths ${builtins.toJSON rw}, BindPaths ${builtins.toJSON binds}";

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

  # Executor-Enrollment.md §2.3.3: the daemon's own account is never the
  # identity an agent session runs as, so the module provisions the one
  # sessions do run as.
  assertSessionUserDeclared =
    if
      builtins.hasAttr "agent" users
      && users.agent.isSystemUser == true
      && users.agent.group == "agent"
      && users.agent.home == "/home/agent"
      && builtins.hasAttr "agent" groups
      && builtins.elem "ah-enroll-client" users.agent.extraGroups
    then
      true
    else
      throw "E2 assertion failed: module must declare the agent session user (group agent, home /home/agent, in ah-enroll-client)";

  # The daemon recognises its service account by the account its unit
  # declares, not by the name `ah-enroll` alone, so a `user =` override never
  # makes it a user's own daemon that runs agent sessions as itself.
  assertServiceAccountDeclared =
    if
      unit.environment.AH_ENROLLMENT_SERVICE_USER == "ah-enroll"
      && userUnit.environment.AH_ENROLLMENT_SERVICE_USER == "svc-ah"
      && userUnit.serviceConfig.User == "svc-ah"
    then
      true
    else
      throw "E2 assertion failed: the unit must declare the account it runs the daemon as in AH_ENROLLMENT_SERVICE_USER; got ${
        builtins.toJSON (unit.environment.AH_ENROLLMENT_SERVICE_USER or null)
      } and, with user = svc-ah, ${
        builtins.toJSON (userUnit.environment.AH_ENROLLMENT_SERVICE_USER or null)
      }";

  assertEnrollmentCredentials =
    let
      credsUnit = credsConfig.systemd.services.ah-enrollment-daemon;
      sc = credsUnit.serviceConfig;
      # The provisioning script's text (the `writeShellScript` derivation's
      # `text`, so no build is needed): check the flags it passes and that
      # neither secret path is spelled in it.
      script = builtins.unsafeDiscardStringContext (builtins.head sc.ExecStartPre).text;
      execStart = builtins.unsafeDiscardStringContext sc.ExecStart;
    in
    if
      failedAssertions credsConfig == [ ]
      && builtins.elem "bootstrap-token-hub:${tokenKeyPath}" sc.LoadCredential
      && builtins.elem "api-key-edge:${apiKeyPath}" sc.LoadCredential
      && builtins.length sc.LoadCredential == 2
      && lib.hasInfix "--api-key-file \"$CREDENTIALS_DIRECTORY\"/api-key-edge" script
      && lib.hasInfix "--bootstrap-token-file \"$CREDENTIALS_DIRECTORY\"/bootstrap-token-hub" script
      && !(lib.hasInfix apiKeyPath script)
      && !(lib.hasInfix tokenKeyPath script)
      && !(lib.hasInfix apiKeyPath execStart)
      && !(lib.hasInfix "api-key" execStart)
      && !(builtins.hasAttr "AH_API_KEY" credsUnit.environment)
      && builtins.elem "network-online.target" credsUnit.after
      && !(builtins.elem "network-online.target" unit.after)
    then
      true
    else
      throw "§3.2 assertion failed: each enrollment's secret must reach the unit only as a LoadCredential entry read through $CREDENTIALS_DIRECTORY (--bootstrap-token-file / --api-key-file), never by path in ExecStart or the provisioning script; got LoadCredential ${builtins.toJSON sc.LoadCredential}, failed assertions ${builtins.toJSON (failedAssertions credsConfig)}, script:\n${script}";

  assertExactlyOneEnrollmentCredential =
    let
      both = failedAssertions bothConfig;
      neither = failedAssertions neitherConfig;
      names =
        messages: name:
        lib.any (
          m: lib.hasInfix "exactly one of bootstrapTokenFile and apiKeyFile" m && lib.hasInfix name m
        ) messages;
    in
    if names both "both" && names neither "neither" then
      true
    else
      throw "§3.2 assertion failed: an enrollment with both or neither of bootstrapTokenFile/apiKeyFile must fail the module assertions with a message naming it; got both=${builtins.toJSON both} neither=${builtins.toJSON neither}";

  # Login-First-Onboarding M6: every declarative enrollment is made by the
  # unattended form of `ah login` (CLI/login.md § Unattended enrollment and
  # enrollment management), with the retired `ah enroll` nowhere in it.
  assertEnrollmentsUseLogin =
    let
      sc = credsConfig.systemd.services.ah-enrollment-daemon.serviceConfig;
      # Quoting is the shell's business; compare the words.
      script = lib.replaceStrings [ "'" ] [ "" ] (
        builtins.unsafeDiscardStringContext (builtins.head sc.ExecStartPre).text
      );
      invocations = lib.filter (lib.hasInfix "/bin/ah ") (lib.splitString "\n" script);
      enrolls =
        name: server: credential:
        lib.any (
          line:
          lib.hasInfix "/bin/ah login --state-dir " line
          && lib.hasInfix " --server ${server} --enrollment ${name} " line
          && lib.hasInfix " --identity-provider spiffe --unless-enrolled" line
          && lib.hasInfix credential line
        ) invocations;
    in
    if
      builtins.length invocations == 2
      &&
        enrolls "hub" "https://hub.example.test:3001"
          "--bootstrap-token-file \"$CREDENTIALS_DIRECTORY\"/bootstrap-token-hub"
      &&
        enrolls "edge" "https://edge.example.test:3001"
          "--api-key-file \"$CREDENTIALS_DIRECTORY\"/api-key-edge"
      && !(lib.any (lib.hasInfix "/bin/ah enroll") invocations)
      && !(lib.any (lib.hasInfix " --remote-server ") invocations)
    then
      true
    else
      throw "M6 assertion failed: each declarative enrollment must run `ah login --state-dir … --server <remoteServer> --enrollment <name> --identity-provider spiffe --unless-enrolled` with its credential flag, and never `ah enroll`; script:\n${script}";

  allChecks = [
    assertWantedByEmpty
    assertExecStartContainsSuffix
    assertExecStartReferencesStubAh
    assertUserAndGroup
    assertRestart
    assertRuntimeDirectory
    assertHardening
    assertStateDirectoryMatchesWritableBoundary
    assertWorkspaceRoots
    assertGroupsDeclared
    assertServiceUserDeclared
    assertSessionUserDeclared
    assertServiceAccountDeclared
    assertEnrollmentCredentials
    assertExactlyOneEnrollmentCredential
    assertEnrollmentsUseLogin
  ];

in
if builtins.all (x: x == true) allChecks then
  "ok"
else
  throw "M12 assertion failed: one or more checks returned non-true"
