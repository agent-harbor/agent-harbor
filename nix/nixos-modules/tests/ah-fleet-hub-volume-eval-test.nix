# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Evaluation test of the fleet hub's appliance mode
# (services.agent-harbor.fleet-hub.dataVolume / database.backend / bootstrap;
# specs/One-Click-Cloud-Launchers.md § Appliance Architecture & Persistent
# Volume Layout, milestone M1).
#
# It evaluates the module in a set of NixOS configurations and checks, without
# booting a VM or building anything:
#
#   1. the `/var/lib/ah` hierarchy (config/, identity/, bootstrap/, api-keys/,
#      db/, recordings/, vault/, acme/ and their sub-directories) is declared
#      with the specified modes and the hub's account as owner;
#   2. every unit that touches the volume (hub, first boot, SQLite snapshot,
#      PostgreSQL) carries `RequiresMountsFor=/var/lib/ah`, and the hub runs the
#      layout/mount enforcement as root before it starts;
#   3. the sqlite profile keeps the database in `db/`, snapshots it hourly and
#      leaves PostgreSQL off; the postgresql profile enables
#      `services.agent-harbor.postgresql` with its data under
#      `/var/lib/ah/postgresql/16`, orders the hub after it and drops the
#      snapshot job;
#   4. the first-boot unit generates the bootstrap token before the hub and the
#      hub requires it; the hub's environment names the state directory and the
#      tmpfs directory of the plaintext token;
#   5. a device makes the module declare the `ext4` mount with `nosuid,nodev`;
#   6. without `dataVolume.enable` nothing of the above appears: the classic
#      layout and units are unchanged;
#   7. the evaluation-time refusals;
#   8. runtime selection (`runtimeSelection.enable`, the hub-side half of
#      specs/One-Click-Cloud-Launchers.md § Runtime Selection of TLS Mode and
#      Database, stage 2): off by default, so every configuration above is
#      untouched; on, the selection oneshot exists, is ordered after the
#      volume mount and cloud-init's config stage, and every unit that depends
#      on the choice requires it, is ordered after it and is gated on its
#      tmpfs marker, so a refused selection stops them. Stage 3 adds the
#      runtime load balancer mode and `ah-hub-tls-slot.service` (the stable
#      place nginx reads its certificate from whatever mode was selected):
#      nginx, the token unit and the hub follow the selection but are not
#      gated on a TLS marker, the internal CA's directory and `acme/` are not
#      created by the boot-time rules (the operator's certificate creates
#      neither), and no ACME unit exists (stage 5 adds them, gated on `tls-acme`). Stage 4a makes PostgreSQL a runtime
#      choice: with selection on, the PostgreSQL units (data directory unit,
#      the service and its setup unit) exist whatever the build-time
#      `database.backend` says and are gated on `db-postgresql`, the SQLite
#      snapshot units on `db-sqlite`, the hub follows both databases (it is
#      gated on neither marker) and requires the PostgreSQL units, takes
#      `AH_HUB_POSTGRES_URL` from the selector's `hub.env` only, and the
#      boot-time rules create no `postgresql/` directory.
#
# Stub justification: `package` is a shell script named `ah`; nothing is built
# or run. What is under test is the module's rendering. The binary's own
# behaviour is covered elsewhere: `ah server bootstrap-token` and the redemption
# route by crates/ah-rest-server/tests/oss_bootstrap_token.rs and
# crates/ah-cli/tests/login_bootstrap_token_e2e.rs, and the unit scripts' effect
# on a booted system by the fleet-hub VM test (ah-fleet-hub-test.nix).
#
# Run this test with:
#   nix build .#checks.x86_64-linux.ah-fleet-hub-volume-eval-test
# or, without a Linux builder, evaluate its findings (an empty string passes):
#   nix eval --raw .#checks.x86_64-linux.ah-fleet-hub-volume-eval-test.EVAL_PROBLEMS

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

  evaluate =
    module:
    (import (pkgs.path + "/nixos/lib/eval-config.nix") {
      inherit system pkgs;
      modules = [
        ../ah-fleet-hub.nix
        base
        module
      ];
    }).config;

  failedAssertions = config: map (a: a.message) (lib.filter (a: !a.assertion) config.assertions);

  set = attrs: { services.agent-harbor.fleet-hub = attrs; };

  check = name: ok: lib.optional (!ok) name;

  # -- Configurations ------------------------------------------------------

  sqliteConfig = evaluate (set {
    dataVolume.enable = true;
    rest.host = "0.0.0.0";
  });
  withDevice = evaluate (set {
    dataVolume = {
      enable = true;
      device = "/dev/disk/by-label/ah-data";
    };
  });
  postgresConfig = evaluate (set {
    dataVolume.enable = true;
    database.backend = "postgresql";
  });
  classicConfig = evaluate { };
  # The build-time TLS configuration of an operator (nothing to do with runtime
  # selection) and the same configuration with runtime selection on.
  tlsBuildConfig = evaluate (set {
    dataVolume.enable = true;
    tls.enable = true;
  });
  selectionConfig = evaluate (set {
    dataVolume.enable = true;
    tls.enable = true;
    runtimeSelection.enable = true;
  });

  # Runtime selection next to a build-time PostgreSQL backend: the document
  # chooses, so the option is ignored and must not be refused (stage 4a).
  selectionPostgresBackendConfig = evaluate (set {
    dataVolume.enable = true;
    tls.enable = true;
    database.backend = "postgresql";
    runtimeSelection.enable = true;
  });

  hub = config: config.systemd.services.ah-fleet-hub;
  mountsFor = unit: unit.unitConfig.RequiresMountsFor or [ ];
  rules = config: config.systemd.tmpfiles.rules;
  hasRule = config: rule: lib.elem rule (rules config);
  hasAny = config: prefix: lib.any (lib.hasPrefix prefix) (rules config);

  # -- 1: the hierarchy ------------------------------------------------------

  hierarchy = {
    "config" = "0700";
    "identity" = "0700";
    "identity/tls-internal" = "0700";
    "bootstrap" = "0700";
    "api-keys" = "0700";
    "db" = "0700";
    "db/backups" = "0700";
    "recordings" = "0750";
    "vault" = "0700";
    "vault/blobs" = "0700";
    "acme" = "0700";
  };

  hierarchyProblems =
    lib.concatLists (
      lib.mapAttrsToList (
        dir: mode:
        check "hierarchy: /var/lib/ah/${dir} is not declared ${mode} ah:ah" (
          hasRule sqliteConfig "d /var/lib/ah/${dir} ${mode} ah ah -"
        )
      ) hierarchy
    )
    ++ check "hierarchy: the root of the volume is not 0700 ah:ah" (
      hasRule sqliteConfig "d /var/lib/ah 0700 ah ah -"
    )
    ++ check "hierarchy: the service account is not `ah`" (
      sqliteConfig.users.users ? ah && sqliteConfig.users.groups ? ah
    )
    ++ check "hierarchy: the state directory is not the volume" (
      sqliteConfig.services.agent-harbor.fleet-hub.stateDir == "/var/lib/ah"
    )
    ++ check "hierarchy: the identity files are not named as the spec names them" (
      let
        identity = sqliteConfig.services.agent-harbor.fleet-hub.identity;
      in
      identity.caCertPath == "/var/lib/ah/identity/ca.crt"
      && identity.caKeyPath == "/var/lib/ah/identity/ca.key"
      && identity.tokenKeyPath == "/var/lib/ah/identity/token.key"
    );

  # -- 2: the mount dependency ------------------------------------------------

  mountProblems =
    check "hub: RequiresMountsFor does not name /var/lib/ah" (
      lib.elem "/var/lib/ah" (mountsFor (hub sqliteConfig))
    )
    ++ check "hub: does not enforce the layout as root before it starts" (
      let
        pre = (hub sqliteConfig).serviceConfig.ExecStartPre;
      in
      lib.length pre == 1 && lib.hasPrefix "+" (lib.head pre)
    )
    ++ check "first boot: RequiresMountsFor does not name /var/lib/ah" (
      lib.elem "/var/lib/ah" (mountsFor sqliteConfig.systemd.services.ah-hub-first-boot)
    )
    ++ check "snapshot: RequiresMountsFor does not name /var/lib/ah" (
      lib.elem "/var/lib/ah" (mountsFor sqliteConfig.systemd.services.ah-hub-sqlite-backup)
    )
    ++ check "postgresql: RequiresMountsFor does not name /var/lib/ah" (
      lib.elem "/var/lib/ah" (mountsFor postgresConfig.systemd.services.postgresql)
    )
    ++ check "hub: the volume's state directory is not StateDirectory=ah" (
      (hub sqliteConfig).serviceConfig.StateDirectory == "ah"
    );

  # -- 3: the database profiles -------------------------------------------------

  databaseProblems =
    check "sqlite: the database is not db/daemon.sqlite" (
      (hub sqliteConfig).environment.AH_DAEMON_DB_PATH == "/var/lib/ah/db/daemon.sqlite"
    )
    ++ check "sqlite: no hourly snapshot timer" (
      sqliteConfig.systemd.timers.ah-hub-sqlite-backup.timerConfig.OnCalendar == "hourly"
      && lib.elem "timers.target" sqliteConfig.systemd.timers.ah-hub-sqlite-backup.wantedBy
    )
    ++ check "sqlite: the snapshot job is not a oneshot as the hub's account" (
      let
        sc = sqliteConfig.systemd.services.ah-hub-sqlite-backup.serviceConfig;
      in
      sc.Type == "oneshot" && sc.User == "ah"
    )
    ++
      check
        "sqlite: the snapshot job does not see the hub's database and home (the daemon key's loader reads them)"
        (
          let
            env = sqliteConfig.systemd.services.ah-hub-sqlite-backup.environment;
          in
          env.AH_DAEMON_DB_PATH == "/var/lib/ah/db/daemon.sqlite"
          && env.AH_HOME == (hub sqliteConfig).environment.AH_HOME
          && env.HOME == (hub sqliteConfig).environment.HOME
        )
    ++ check "sqlite: the snapshot job may write outside db/backups" (
      sqliteConfig.systemd.services.ah-hub-sqlite-backup.serviceConfig.ReadWritePaths == [
        "/var/lib/ah/db/backups"
      ]
    )
    ++ check "sqlite: PostgreSQL is enabled" (!sqliteConfig.services.postgresql.enable)
    ++ check "postgresql: services.agent-harbor.postgresql is not enabled" (
      postgresConfig.services.agent-harbor.postgresql.enable
    )
    ++ check "postgresql: the data directory is not /var/lib/ah/postgresql/16" (
      postgresConfig.services.postgresql.dataDir == "/run/ah-postgresql/16"
      && lib.elem "/var/lib/ah/postgresql:/run/ah-postgresql" postgresConfig.systemd.services.postgresql.serviceConfig.BindPaths
    )
    ++ check "postgresql: /var/lib/ah/postgresql is not owned by postgres" (
      hasRule postgresConfig "d /var/lib/ah/postgresql 0700 postgres postgres -"
    )
    ++ check "postgresql: the hub does not start after PostgreSQL" (
      lib.elem "postgresql.service" (hub postgresConfig).after
    )
    ++ check "postgresql: the sqlite snapshot job is still scheduled" (
      !(postgresConfig.systemd.timers ? ah-hub-sqlite-backup)
    )
    ++ check "sqlite: the PostgreSQL parent directory is declared" (
      !(hasAny sqliteConfig "d /var/lib/ah/postgresql")
    )
    # Single-owner PostgreSQL mode (specs/One-Click-Cloud-Launchers.md): the
    # profile selects it through the hub unit's environment, over the local
    # socket as the hub's own role, and no other profile does.
    ++
      check "postgresql: the hub is not pointed at its database over the local socket as its own role"
        (
          (hub postgresConfig).environment.AH_HUB_POSTGRES_URL or ""
          == "postgresql:///ah?host=/run/postgresql&port=5432&user=ah"
        )
    ++ check "sqlite: the hub selects single-owner PostgreSQL mode" (
      !((hub sqliteConfig).environment ? AH_HUB_POSTGRES_URL)
    )
    ++ check "postgresql: the hub's role is not set to authenticate by peer" (
      postgresConfig.services.agent-harbor.postgresql.database.peerAuthUsers == [ "ah" ]
      && lib.hasInfix "local   ah  ah  peer" postgresConfig.services.postgresql.authentication
    )
    ++ check "postgresql: the hub's role does not own a database of its own" (
      postgresConfig.services.postgresql.ensureDatabases == [ "ah" ]
      && (lib.head postgresConfig.services.postgresql.ensureUsers).name == "ah"
      && (lib.head postgresConfig.services.postgresql.ensureUsers).ensureDBOwnership
    );

  # -- 4: first boot -------------------------------------------------------------

  firstBoot = sqliteConfig.systemd.services.ah-hub-first-boot;

  firstBootProblems =
    check "first boot: does not run `ah server bootstrap-token --init`" (
      lib.hasSuffix "/bin/ah server bootstrap-token --init" firstBoot.serviceConfig.ExecStart
    )
    ++ check "first boot: is not a oneshot that stays active" (
      firstBoot.serviceConfig.Type == "oneshot" && firstBoot.serviceConfig.RemainAfterExit
    )
    ++ check "first boot: is not ordered before the hub" (
      lib.elem "ah-fleet-hub.service" firstBoot.before
    )
    ++ check "first boot: the hub does not require it" (
      lib.elem "ah-hub-first-boot.service" (hub sqliteConfig).requires
      && lib.elem "ah-hub-first-boot.service" (hub sqliteConfig).after
    )
    ++ check "first boot: the plaintext directory is removed with the unit" (
      firstBoot.serviceConfig.RuntimeDirectoryPreserve == "yes"
      && firstBoot.serviceConfig.RuntimeDirectory == "ah-bootstrap"
      && firstBoot.serviceConfig.RuntimeDirectoryMode == "0700"
    )
    ++ check "hub: the environment does not name the state directory and the tmpfs directory" (
      let
        env = (hub sqliteConfig).environment;
      in
      env.AH_HUB_STATE_DIR == "/var/lib/ah" && env.AH_BOOTSTRAP_RUNTIME_DIR == "/run/ah-bootstrap"
    )
    ++ check "hub: cannot unlink the plaintext token (its directory is read-only)" (
      lib.elem "-/run/ah-bootstrap" (hub sqliteConfig).serviceConfig.ReadWritePaths
    )
    ++
      check
        "appliance: the evaluation is refused (a non-loopback hub needs no API key with a bootstrap token)"
        (failedAssertions sqliteConfig == [ ]);

  # -- 5: the device -------------------------------------------------------------

  deviceProblems =
    check "device: the volume is not mounted ext4 at /var/lib/ah" (
      withDevice.fileSystems."/var/lib/ah".fsType == "ext4"
      && withDevice.fileSystems."/var/lib/ah".device == "/dev/disk/by-label/ah-data"
    )
    ++ check "device: the mount is not nosuid,nodev" (
      lib.all (opt: lib.elem opt withDevice.fileSystems."/var/lib/ah".options) [
        "nosuid"
        "nodev"
      ]
    )
    ++ check "device: no mount is declared without a device" (
      !(sqliteConfig.fileSystems ? "/var/lib/ah")
    );

  # -- 6: the classic layout is untouched -------------------------------------

  classicProblems =
    check "classic: the state directory changed" (
      classicConfig.services.agent-harbor.fleet-hub.stateDir == "/var/lib/agent-harbor-hub"
    )
    ++ check "classic: the account changed" (classicConfig.users.users ? ah-hub)
    ++ check "classic: a first-boot unit appeared" (
      !(classicConfig.systemd.services ? ah-hub-first-boot)
    )
    ++ check "classic: a snapshot timer appeared" (
      !(classicConfig.systemd.timers ? ah-hub-sqlite-backup)
    )
    ++ check "classic: the hub requires a mount" (mountsFor (hub classicConfig) == [ ])
    ++ check "classic: the hub enforces a layout" (
      (hub classicConfig).serviceConfig.ExecStartPre == [ ]
    )
    ++ check "classic: the identity file names changed" (
      classicConfig.services.agent-harbor.fleet-hub.identity.caCertPath
      == "/var/lib/agent-harbor-hub/identity/executor-ca.crt"
    )
    ++ check "classic: the database moved" (
      !((hub classicConfig).environment ? AH_DAEMON_DB_PATH)
      && !((hub classicConfig).environment ? AH_HUB_STATE_DIR)
    );

  # -- 7: refusals ---------------------------------------------------------------

  expectFailure =
    name: module: needle:
    let
      failed = failedAssertions (evaluate module);
    in
    check "refusal: ${name} was accepted" (lib.any (m: lib.hasInfix needle m) failed);

  refusalProblems =
    expectFailure "a state directory other than the volume" (set {
      dataVolume.enable = true;
      stateDir = "/var/lib/elsewhere";
    }) "stateDir must be dataVolume.path"
    ++ expectFailure "the bootstrap token without the data volume" (set {
      bootstrap.enable = true;
    }) "enable dataVolume as well"
    ++ expectFailure "a non-loopback REST listener with no credential and no bootstrap token" (set {
      rest.host = "0.0.0.0";
    }) "requires apiKeyFile, apiKeyFiles or bootstrap.enable"
    ++ expectFailure "a relative volume path" (set {
      dataVolume = {
        enable = true;
        path = "var/lib/ah";
      };
      stateDir = "var/lib/ah";
    }) "absolute path";

  # -- 8: runtime selection ------------------------------------------------------

  selectionDir = "/run/ah-hub/selection";
  selectionUnit = "ah-hub-selection.service";
  services = config: config.systemd.services;
  conditions = unit: lib.toList (unit.unitConfig.ConditionPathExists or [ ]);
  # Requires= and After= the selection unit: a failed selection stops the unit,
  # and the unit never runs before it.
  followsSelection =
    unit: lib.elem selectionUnit (unit.requires or [ ]) && lib.elem selectionUnit (unit.after or [ ]);
  gatedOn =
    markers: unit:
    followsSelection unit && lib.all (m: lib.elem "${selectionDir}/${m}" (conditions unit)) markers;
  withSelection =
    name: unit: markers:
    check "selection: ${name} is not gated on ${toString markers}" (gatedOn markers unit);
  selection = (services selectionConfig).ah-hub-selection or { };
  slot = (services selectionConfig).ah-hub-tls-slot or { };
  selectionExec = selection.serviceConfig.ExecStart or "";

  selectionProblems =
    check "selection: runtimeSelection.enable does not default to false" (
      !sqliteConfig.services.agent-harbor.fleet-hub.runtimeSelection.enable
      && !tlsBuildConfig.services.agent-harbor.fleet-hub.runtimeSelection.enable
    )
    # Off: the build-time configurations are untouched.
    ++ check "selection (off): the selection unit exists" (
      !((services tlsBuildConfig) ? ah-hub-selection)
    )
    ++ check "selection (off): a unit became conditional on a marker or requires the selector" (
      lib.all
        (
          name:
          let
            unit = (services tlsBuildConfig).${name};
          in
          !(lib.any (lib.hasPrefix selectionDir) (conditions unit)) && !(followsSelection unit)
        )
        [
          "ah-fleet-hub"
          "ah-hub-first-boot"
          "ah-hub-tls-internal"
          "ah-hub-sqlite-backup"
          "nginx"
        ]
    )
    ++ check "selection (off): the hub reads the selection's environment file" (
      !(lib.elem "-${selectionDir}/hub.env" (
        (services tlsBuildConfig).ah-fleet-hub.serviceConfig.EnvironmentFile or [ ]
      ))
    )
    # On: the unit.
    ++ check "selection: the selection unit does not exist" (
      (services selectionConfig) ? ah-hub-selection
    )
    ++ check "selection: not a root oneshot that stays active" (
      selection.serviceConfig.Type == "oneshot"
      && selection.serviceConfig.RemainAfterExit
      && !(selection.serviceConfig ? User)
    )
    ++ check "selection: does not run `ah server hub-select` for the hub's account" (
      lib.hasInfix "/bin/ah server hub-select" selectionExec
      && lib.hasInfix "--owner ah" selectionExec
      && lib.hasInfix "--state-dir /var/lib/ah" selectionExec
      && lib.hasInfix "--postgres-url" selectionExec
    )
    ++ check "selection: does not require the /var/lib/ah mount" (
      lib.elem "/var/lib/ah" (mountsFor selection)
    )
    ++ check "selection: is not ordered after the volume mount and cloud-init's config stage" (
      lib.all (u: lib.elem u selection.after) [
        "ah-hub-volume-mount.service"
        "cloud-init.service"
        "cloud-config.service"
      ]
    )
    ++ check "selection: is not started by multi-user.target" (
      lib.elem "multi-user.target" selection.wantedBy
    )
    ++ check "selection: its message does not reach the journal and the console" (
      selection.serviceConfig.StandardOutput == "journal+console"
      && selection.serviceConfig.StandardError == "journal+console"
    )
    ++ check "selection: may write outside config/ and /run/ah-hub" (
      lib.sort lib.lessThan selection.serviceConfig.ReadWritePaths == [
        "-/var/lib/ah/config"
        "/run/ah-hub"
      ]
      && selection.serviceConfig.ProtectSystem == "strict"
    )
    ++ check "selection: /run/ah-hub does not outlive the oneshot" (
      selection.serviceConfig.RuntimeDirectory == "ah-hub"
      && selection.serviceConfig.RuntimeDirectoryPreserve == "yes"
      && selection.serviceConfig.RuntimeDirectoryMode == "0755"
    )
    ++ check "selection: does not create config/ as root (after refusing an unmounted volume)" (
      lib.length selection.serviceConfig.ExecStartPre == 1
      && lib.hasPrefix "+" (lib.head selection.serviceConfig.ExecStartPre)
    )
    # On: the gated units.
    ++ withSelection "the internal CA" (services selectionConfig).ah-hub-tls-internal [
      "tls-internal-ca"
    ]
    ++
      withSelection "the internal CA renewal service" (services selectionConfig).ah-hub-tls-internal-renew
        [
          "tls-internal-ca"
        ]
    ++
      withSelection "the internal CA renewal timer"
        selectionConfig.systemd.timers.ah-hub-tls-internal-renew
        [
          "tls-internal-ca"
        ]
    ++ withSelection "the SQLite snapshot service" (services selectionConfig).ah-hub-sqlite-backup [
      "db-sqlite"
    ]
    ++ withSelection "the SQLite snapshot timer" selectionConfig.systemd.timers.ah-hub-sqlite-backup [
      "db-sqlite"
    ]
    # Stage 3: nginx and the first-boot token serve and follow EVERY realised
    # TLS mode (internal CA and operator certificate), so neither is gated on
    # a TLS marker; the hub is gated on the database it runs on only.
    ++ withSelection "nginx" (services selectionConfig).nginx [ ]
    ++ withSelection "the first-boot token" (services selectionConfig).ah-hub-first-boot [ ]
    # Stage 4a: the hub runs on either database, so it follows the selection
    # and is gated on no database marker (a ConditionPathExists list is a
    # conjunction, there is no "either"); the selection unit's post-check
    # guarantees that one of the two exists.
    ++ withSelection "the hub" (hub selectionConfig) [ ]
    ++ check "selection: the hub is still gated on a database marker" (
      !(lib.any (lib.hasPrefix "${selectionDir}/db-") (conditions (hub selectionConfig)))
    )
    ++
      withSelection "the PostgreSQL data directory unit" (services selectionConfig).ah-hub-postgres-dir
        [ "db-postgresql" ]
    ++ withSelection "postgresql" (services selectionConfig).postgresql [ "db-postgresql" ]
    ++ withSelection "postgresql-setup" (services selectionConfig).postgresql-setup [ "db-postgresql" ]
    ++ check "postgresql: services.agent-harbor.postgresql is not provisioned by runtime selection" (
      selectionConfig.services.agent-harbor.postgresql.enable
      && selectionConfig.services.postgresql.dataDir == "/run/ah-postgresql/16"
      && lib.elem "/var/lib/ah/postgresql:/run/ah-postgresql" (services selectionConfig)
      .postgresql.serviceConfig.BindPaths
    )
    ++ check "postgresql: the database and the hub's role are not set up for the choice" (
      selectionConfig.services.postgresql.ensureDatabases == [ "ah" ]
      && (lib.head selectionConfig.services.postgresql.ensureUsers).name == "ah"
      && (lib.head selectionConfig.services.postgresql.ensureUsers).ensureDBOwnership
    )
    ++ check "postgresql: the data directory unit does not run before PostgreSQL after the mount" (
      lib.elem "postgresql.service" (services selectionConfig).ah-hub-postgres-dir.before
      && lib.elem "/var/lib/ah" (mountsFor (services selectionConfig).ah-hub-postgres-dir)
      && lib.elem "ah-hub-postgres-dir.service" (services selectionConfig).postgresql.requires
    )
    ++ check "postgresql: the hub does not require and follow PostgreSQL and its setup" (
      lib.all (u: lib.elem u (hub selectionConfig).requires && lib.elem u (hub selectionConfig).after) [
        "postgresql.service"
        "postgresql-setup.service"
      ]
    )
    ++ check "postgresql: AH_HUB_POSTGRES_URL is in the hub's unit (only hub.env may carry it)" (
      !((hub selectionConfig).environment ? AH_HUB_POSTGRES_URL)
    )
    ++ check "postgresql: a boot-time rule creates postgresql/ (sqlite must leave it absent)" (
      !(hasAny selectionConfig "d /var/lib/ah/postgresql")
    )
    ++ check "postgresql: the build-time backend is not ignored (the sqlite snapshot is gone)" (
      (services selectionPostgresBackendConfig) ? ah-hub-sqlite-backup
      &&
        (services selectionPostgresBackendConfig).postgresql.unitConfig.ConditionPathExists or ""
        == "${selectionDir}/db-postgresql"
    )
    ++ check "postgresql (off): a unit became conditional on a database marker" (
      !(lib.any (lib.hasPrefix "${selectionDir}/db-") (
        conditions (services postgresConfig).postgresql
        ++ conditions (services postgresConfig).ah-hub-postgres-dir
        ++ conditions (hub postgresConfig)
      ))
      && !(followsSelection (services postgresConfig).postgresql)
    )
    ++
      lib.concatMap
        (
          pair:
          check "selection: ${pair.name} is still gated on a TLS marker (it must run in every mode)" (
            !(lib.any (lib.hasPrefix "${selectionDir}/tls-") (conditions pair.unit))
          )
        )
        [
          {
            name = "nginx";
            unit = (services selectionConfig).nginx;
          }
          {
            name = "the first-boot token";
            unit = (services selectionConfig).ah-hub-first-boot;
          }
          {
            name = "the hub";
            unit = hub selectionConfig;
          }
          {
            name = "the TLS slot";
            unit = (services selectionConfig).ah-hub-tls-slot or { };
          }
        ]
    ++ check "selection: the SQLite snapshot no longer waits for the database file" (
      lib.elem "/var/lib/ah/db/daemon.sqlite" (conditions (services selectionConfig).ah-hub-sqlite-backup)
    )
    ++ check "selection: the first-boot token lost its claimed-hub condition" (
      lib.elem "!/var/lib/ah/bootstrap/redeemed.marker" (
        conditions (services selectionConfig).ah-hub-first-boot
      )
    )
    ++ check "selection: the token no longer waits for the internal CA" (
      lib.elem "ah-hub-tls-internal.service" (services selectionConfig).ah-hub-first-boot.after
      && lib.elem "ah-hub-tls-internal.service" (services selectionConfig).ah-hub-first-boot.requires
    )
    ++ check "selection: the hub does not read the selection's environment file" (
      lib.elem "-${selectionDir}/hub.env" (hub selectionConfig).serviceConfig.EnvironmentFile
    )
    # -- Stage 3: the TLS slot, the runtime load balancer, custom mode --------
    ++ check "slot: the TLS slot unit does not exist" ((services selectionConfig) ? ah-hub-tls-slot)
    ++ check "slot (off): the TLS slot unit exists without runtime selection" (
      !((services tlsBuildConfig) ? ah-hub-tls-slot)
    )
    ++ check "slot: not a root oneshot that stays active" (
      slot.serviceConfig.Type == "oneshot"
      && slot.serviceConfig.RemainAfterExit
      && !(slot.serviceConfig ? User)
    )
    ++ check "slot: does not require and follow the selection" (followsSelection slot)
    ++ check "slot: does not follow the internal CA unit (the certificate must exist first)" (
      lib.elem "ah-hub-tls-internal.service" slot.after
      && lib.elem "ah-hub-tls-internal.service" slot.requires
    )
    ++
      check "slot: nginx does not require and follow the slot, so it never starts without a certificate"
        (
          lib.elem "ah-hub-tls-slot.service" (services selectionConfig).nginx.requires
          && lib.elem "ah-hub-tls-slot.service" (services selectionConfig).nginx.after
        )
    ++ check "slot: not ordered before nginx" (lib.elem "nginx.service" slot.before)
    ++ check "slot: does not read the selection's environment file" (
      lib.elem "${selectionDir}/selection.env" (lib.toList (slot.serviceConfig.EnvironmentFile or [ ]))
    )
    ++ check "slot: may write outside /run/ah-hub" (
      slot.serviceConfig.ProtectSystem == "strict"
      && slot.serviceConfig.ReadWritePaths == [ "/run/ah-hub" ]
    )
    ++ check "slot: does not require the /var/lib/ah mount" (lib.elem "/var/lib/ah" (mountsFor slot))
    ++ check "lb: the load balancer is not in the runtime mode" (
      selectionConfig.services.agent-harbor.load-balancer.tls.mode == "runtime"
      &&
        selectionConfig.services.agent-harbor.load-balancer.tls.runtime.provisionUnit
        == "ah-hub-tls-slot.service"
    )
    ++ check "lb (off): the build-time front end changed mode" (
      tlsBuildConfig.services.agent-harbor.load-balancer.tls.mode == "internal-ca"
    )
    # Custom creates neither the internal CA's directory nor `acme/`
    # (spec section 2): the boot-time rules and the unit that runs per start
    # create them for a build-time configuration only. The internal CA's own
    # unit creates its directory when it is selected.
    ++ check "directories: a boot-time rule creates identity/tls-internal under runtime selection" (
      !(hasAny selectionConfig "d /var/lib/ah/identity/tls-internal")
    )
    ++ check "directories: a boot-time rule creates acme/ under runtime selection" (
      !(hasAny selectionConfig "d /var/lib/ah/acme")
    )
    ++ check "directories (off): the build-time hierarchy lost identity/tls-internal or acme" (
      hasAny tlsBuildConfig "d /var/lib/ah/identity/tls-internal"
      && hasAny tlsBuildConfig "d /var/lib/ah/acme"
    )
    # No boot-time rule touches the volume under runtime selection, not even
    # its root: tmpfiles can run after the `nofail` mount, and a `d` rule
    # would create the tree on, or re-own the root of, a retained volume in a
    # boot whose selection is then refused (spec § Runtime Selection,
    # section 6). The gated units create the hierarchy after a successful
    # selection (`layoutScript`), which the boot test checks.
    ++ check "directories: a boot-time rule names the data volume under runtime selection" (
      !(lib.any (rule: builtins.match "[^ ]+ +/var/lib/ah(/[^ ]*)?( .*)?" rule != null) (
        rules selectionConfig
      ))
    )
    # NixOS's `security.acme` is not used on the image: its certificates are
    # fixed at evaluation time. The appliance's ACME client is the hub
    # module's own pair of units (stage 5), gated on the `tls-acme` marker, and
    # only a runtime-selection configuration has them.
    ++ check "acme: a certificate is requested from NixOS's ACME module" (
      selectionConfig.security.acme.certs == { }
    )
    ++ check "acme: a NixOS security.acme unit exists" (
      lib.all (name: !(lib.hasPrefix "acme-" name)) (lib.attrNames (services selectionConfig))
      && lib.all (name: !(lib.hasPrefix "acme-" name)) (lib.attrNames selectionConfig.systemd.timers)
    )
    ++ check "acme: the ACME service and timer are missing under runtime selection" (
      (services selectionConfig) ? ah-hub-acme && selectionConfig.systemd.timers ? ah-hub-acme
    )
    ++ check "acme: the ACME units are not gated on the tls-acme marker" (
      (services selectionConfig).ah-hub-acme.unitConfig.ConditionPathExists
      == "/run/ah-hub/selection/tls-acme"
      &&
        selectionConfig.systemd.timers.ah-hub-acme.unitConfig.ConditionPathExists
        == "/run/ah-hub/selection/tls-acme"
    )
    ++ check "acme (off): a build-time configuration grew the runtime ACME units" (
      !((services tlsBuildConfig) ? ah-hub-acme) && !(tlsBuildConfig.systemd.timers ? ah-hub-acme)
    )
    # The image realises the internal CA, the operator's certificate and SQLite;
    # a build-time choice next to runtime selection, or another database, is
    # refused at evaluation (stage 4a lifted the database one, stage 5 the ACME one).
    ++ expectFailure "runtime selection without the data volume" (set {
      runtimeSelection.enable = true;
    }) "runtimeSelection"
    ++ expectFailure "runtime selection without the TLS front end" (set {
      dataVolume.enable = true;
      runtimeSelection.enable = true;
    }) "runtimeSelection"
    ++
      check
        "refusal: runtime selection beside a build-time PostgreSQL backend is refused (the document chooses; it must be accepted)"
        (failedAssertions selectionPostgresBackendConfig == [ ])
    ++ expectFailure "runtime selection with a build-time public domain" (set {
      dataVolume.enable = true;
      tls.enable = true;
      tls.publicDomain = "hub.example.com";
      tls.acmeEmail = "ops@example.com";
      runtimeSelection.enable = true;
    }) "runtimeSelection";

  evalProblems =
    hierarchyProblems
    ++ mountProblems
    ++ databaseProblems
    ++ firstBootProblems
    ++ deviceProblems
    ++ classicProblems
    ++ refusalProblems
    ++ selectionProblems;
in
pkgs.runCommand "ah-fleet-hub-volume-eval-test"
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
