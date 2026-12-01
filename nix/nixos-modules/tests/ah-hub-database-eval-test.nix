# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Evaluation test (no VM) of the hub database modules (plan FHA-M6): what the
# requirements fix, checked in the evaluated configuration, and the
# configurations the modules refuse.
#
# - ah-hub-database: synchronous mode on and not strict; `hostssl`-only
#   pg_hba with an explicit reject; verify-full between the nodes; TLS on
#   PostgreSQL, the REST API and etcd; WAL archived through the pgBackRest
#   wrapper; the volume check required by Patroni, separate and encrypted
#   volumes by default; the restore bootstrap and the fail-closed barrier
#   command by default.
# - Refusals: no hub network, an open hub network, a repository with its own
#   cipher settings, Patroni timings that break its rule, services.postgresql
#   beside it, a restore without a repository.
# - ah-hub-etcd: TLS and client certificates on both listeners; fewer than
#   three members refused.
# - ah-hub-database-router: follows `GET /primary` over verified TLS, cuts the
#   old primary's sessions, listens on loopback only, resolves the service
#   name to loopback.
# - ah-fleet-hub `database.backend = "postgresql-cluster"`: the router on,
#   the hub's URL through it with verify-full, the password as a credential;
#   refused without its settings.
#
# Stub justification: the hub's `package` is a shell script; nothing is built
# or run. The VM tests (t_hub_pg_failover, t_hub_pg_backup_restore) run the
# real thing.
#
#   nix build .#checks.x86_64-linux.ah-hub-database-eval-test
# or, without a Linux builder (an empty string passes):
#   nix eval --raw .#checks.x86_64-linux.ah-hub-database-eval-test.EVAL_PROBLEMS

{
  pkgs ? import <nixpkgs> { },
  system ? pkgs.stdenv.hostPlatform.system,
}:

let
  inherit (pkgs) lib;

  base = {
    boot.loader.grub.enable = false;
    fileSystems."/" = {
      device = "none";
      fsType = "tmpfs";
    };
    system.stateVersion = "25.05";
  };

  eval =
    modules:
    (import (pkgs.path + "/nixos/lib/eval-config.nix") {
      inherit system pkgs;
      modules = [ base ] ++ modules;
    }).config;

  failedAssertions = config: map (a: a.message) (builtins.filter (a: !a.assertion) config.assertions);

  secret = name: "/run/secrets/hub-db/${name}";

  database = {
    imports = [ ../ah-hub-database.nix ];
    services.agent-harbor.hub-database = {
      enable = true;
      name = "db-a";
      members = {
        db-a.address = "10.0.0.11";
        db-b.address = "10.0.0.12";
      };
      hub.clientNetworks = [
        "10.0.1.21/32"
        "10.0.1.22/32"
      ];
      hub.passwordFile = secret "hub-password";
      secrets = {
        replicationPasswordFile = secret "replication-password";
        rewindPasswordFile = secret "rewind-password";
        restApiPasswordFile = secret "restapi-password";
      };
      tls = {
        caFile = secret "ca.crt";
        certFile = secret "node.crt";
        keyFile = secret "node.key";
      };
      etcd = {
        endpoints = [
          "10.0.0.11:2379"
          "10.0.0.12:2379"
          "10.0.0.13:2379"
        ];
        tls = {
          caFile = secret "ca.crt";
          certFile = secret "node.crt";
          keyFile = secret "node.key";
        };
      };
      backup = {
        cipherPassFile = secret "cipher-pass";
        repository = {
          type = "s3";
          path = "/hub";
          s3-bucket = "backups";
          s3-endpoint = "s3.example.com";
          s3-region = "eu-1";
        };
      };
    };
  };

  db = eval [ database ];
  hubDb = db.services.agent-harbor.hub-database;
  patroni = db.services.patroni.settings;
  hba = patroni.postgresql.pg_hba;

  refusal =
    name: extra: needle:
    let
      messages = failedAssertions (eval [
        database
        extra
      ]);
    in
    lib.optional (
      !lib.any (lib.hasInfix needle) messages
    ) "${name}: expected an assertion mentioning '${needle}', got ${builtins.toJSON messages}";

  restoreDb = eval [
    database
    { services.agent-harbor.hub-database.restore.fromBackup.enable = true; }
  ];
  restorePatroni = restoreDb.services.patroni.settings;

  etcdModule = members: {
    imports = [ ../ah-hub-etcd.nix ];
    services.agent-harbor.hub-etcd = {
      enable = true;
      name = "db-a";
      address = "10.0.0.11";
      inherit members;
      tls = {
        caFile = secret "ca.crt";
        certFile = secret "node.crt";
        keyFile = secret "etcd.key";
      };
    };
  };
  etcd = eval [
    (etcdModule {
      db-a = "10.0.0.11";
      db-b = "10.0.0.12";
      witness = "10.0.0.13";
    })
  ];

  router = eval [
    {
      imports = [ ../ah-hub-database-router.nix ];
      services.agent-harbor.hub-database-router = {
        enable = true;
        serviceName = "hub-db.example.internal";
        members = {
          db-a = {
            address = "10.0.0.11";
            tlsName = "db-a.example.internal";
          };
          db-b.address = "10.0.0.12";
        };
        tls.caFile = secret "ca.crt";
      };
    }
  ];
  haproxy = router.services.haproxy.config;

  stub = pkgs.writeShellScriptBin "ah" "exit 0";
  hubCluster = extra: {
    imports = [ ../ah-fleet-hub.nix ];
    services.agent-harbor.fleet-hub = lib.recursiveUpdate {
      enable = true;
      package = stub;
      gatewayUrl = "https://hub.example.com:9443";
      fleet.listen = "0.0.0.0:9443";
      database.backend = "postgresql-cluster";
      database.cluster = {
        serviceName = "hub-db.example.internal";
        members = {
          db-a.address = "10.0.0.11";
          db-b.address = "10.0.0.12";
        };
        passwordFile = secret "hub-password";
        caFile = secret "ca.crt";
      };
    } extra;
  };
  hub = eval [ (hubCluster { }) ];
  hubUnit = hub.systemd.services.ah-fleet-hub;

  check = name: ok: lib.optional (!ok) name;

  evalProblems =
    # --- the database node ---------------------------------------------------
    check "no assertion fails on the reference configuration" (failedAssertions db == [ ])
    ++ check "PostgreSQL 17" (lib.hasPrefix "17" hubDb.package.version)
    ++ check "synchronous_mode on" (patroni.bootstrap.dcs.synchronous_mode == true)
    ++ check "synchronous_mode_strict off" (patroni.bootstrap.dcs.synchronous_mode_strict == false)
    ++ check "the Patroni timings keep a failover within 30 s" (
      patroni.bootstrap.dcs.ttl <= 20 && patroni.bootstrap.dcs.loop_wait <= 5
    )
    ++ check "pg_hba: no plain-TCP line" (
      builtins.all (l: !(lib.hasPrefix "host " l)) hba
      && builtins.all (
        l: lib.hasPrefix "local " l || lib.hasPrefix "hostssl " l || lib.hasSuffix " reject" l
      ) hba
    )
    ++ check "pg_hba: plain TCP explicitly rejected" (lib.elem "hostnossl all all 0.0.0.0/0 reject" hba)
    ++ check "pg_hba: one hostssl line per hub network" (
      lib.elem "hostssl agent_harbor agent_harbor 10.0.1.21/32 scram-sha-256" hba
      && lib.elem "hostssl agent_harbor agent_harbor 10.0.1.22/32 scram-sha-256" hba
    )
    ++ check "pg_hba: replication only from the members" (
      lib.elem "hostssl replication replicator 10.0.0.12/32 scram-sha-256" hba
      && builtins.length (builtins.filter (lib.hasInfix " replication replicator ") hba) == 2
    )
    ++ check "verify-full between the nodes" (
      patroni.postgresql.authentication.replication.sslmode == "verify-full"
      && patroni.postgresql.authentication.rewind.sslmode == "verify-full"
    )
    ++ check "PostgreSQL TLS on" (patroni.postgresql.parameters.ssl == "on")
    ++ check "REST API TLS" (patroni.restapi.certfile == secret "node.crt")
    ++ check "etcd over TLS with a client certificate" (
      patroni.etcd3.protocol == "https" && patroni.etcd3.cert == secret "node.crt"
    )
    ++ check "WAL archived through the pgBackRest wrapper" (
      patroni.postgresql.parameters.archive_mode == "on"
      && lib.hasInfix "ah-hub-pgbackrest archive-push %p" patroni.postgresql.parameters.archive_command
    )
    ++ check "WAL on its own directory" (
      lib.elem { waldir = "/var/lib/ah-hub-db/wal/17"; } patroni.bootstrap.initdb
    )
    ++ check "volumes separate and encrypted by default" (
      hubDb.volumes.requireMounts && hubDb.volumes.requireEncrypted
    )
    ++ check "Patroni requires the volume check" (
      lib.elem "patroni.service" db.systemd.services.ah-hub-db-volumes.requiredBy
    )
    ++ check "backups, the stanza, the archive metrics and the drill are scheduled" (
      db.systemd.timers ? ah-hub-db-backup-full
      && db.systemd.timers ? ah-hub-db-backup-incr
      && db.systemd.timers.ah-hub-db-restore-drill.timerConfig.OnCalendar == "monthly"
      && db.systemd.services ? ah-hub-db-backup-stanza
      && db.systemd.timers ? ah-hub-db-archive-metrics
    )
    ++ check "the replication password reaches Patroni from a file, not the store" (
      db.services.patroni.environmentFiles.PATRONI_REPLICATION_PASSWORD == secret "replication-password"
    )
    ++ check "the alert rules are exported" (
      lib.hasSuffix ".rules.yml" (toString hubDb.monitoring.rulesFile)
    )
    # --- restore -------------------------------------------------------------
    ++ check "restore: pgBackRest bootstrap keeping its recovery settings" (
      restorePatroni.bootstrap.method == "pgbackrest"
      && restorePatroni.bootstrap.pgbackrest.keep_existing_recovery_conf == true
    )
    ++ check "restore: the barrier command defaults to the product command" (
      restoreDb.services.agent-harbor.hub-database.restore.fromBackup.barrierCommand
      == "ah server restore-barrier raise"
    )
    ++ check "a fresh cluster uses initdb" (!(patroni.bootstrap ? method))
    # --- refusals ------------------------------------------------------------
    ++ refusal "no hub network" {
      services.agent-harbor.hub-database.hub.clientNetworks = lib.mkForce [ ];
    } "clientNetworks is empty"
    ++ refusal "an open hub network" {
      services.agent-harbor.hub-database.hub.clientNetworks = lib.mkForce [ "0.0.0.0/0" ];
    } "not every address"
    ++ refusal "a repository with its own cipher" {
      services.agent-harbor.hub-database.backup.repository.cipher-type = "none";
    } "always encrypted"
    ++ refusal "Patroni timings" {
      services.agent-harbor.hub-database.timing.ttl = 10;
    } "loopWait + 2 * retryTimeout <= ttl"
    ++ refusal "services.postgresql beside it" {
      services.postgresql.enable = true;
    } "must stay off"
    ++ refusal "a restore without a repository" {
      services.agent-harbor.hub-database.backup.enable = false;
      services.agent-harbor.hub-database.restore.fromBackup.enable = true;
    } "needs backup.enable"
    ++ refusal "a data directory straight in /var/lib" {
      services.agent-harbor.hub-database.volumes.dataDir = "/var/lib/pgdata";
    } "directory of their own"
    ++ refusal "a node that is not a member" {
      services.agent-harbor.hub-database.name = lib.mkForce "db-c";
    } "is not a key of"
    # --- etcd ----------------------------------------------------------------
    ++ check "etcd: TLS on both listeners, client certificates required" (
      etcd.services.etcd.clientCertAuth
      && etcd.services.etcd.peerClientCertAuth
      && etcd.services.etcd.listenClientUrls == [ "https://10.0.0.11:2379" ]
      && builtins.all (lib.hasInfix "=https://") etcd.services.etcd.initialCluster
    )
    ++ check "etcd: fewer than three members refused" (
      lib.any (lib.hasInfix "at least three members") (
        failedAssertions (eval [
          (etcdModule {
            db-a = "10.0.0.11";
            db-b = "10.0.0.12";
          })
        ])
      )
    )
    # --- the router ----------------------------------------------------------
    ++ check "router: follows GET /primary" (
      lib.hasInfix "option httpchk GET /primary" haproxy
      && lib.hasInfix "http-check expect status 200" haproxy
    )
    ++ check "router: the health check verifies the REST API's certificate" (
      lib.hasInfix "check-ssl verify required ca-file ${secret "ca.crt"} check-sni db-a.example.internal verifyhost db-a.example.internal" haproxy
    )
    ++ check "router: tlsName defaults to the address" (
      lib.hasInfix "server db-b 10.0.0.12:5432 check port 8008 check-ssl verify required ca-file ${secret "ca.crt"} check-sni 10.0.0.12 verifyhost 10.0.0.12" haproxy
    )
    ++ check "router: cuts the old primary's sessions" (
      lib.hasInfix "on-marked-down shutdown-sessions" haproxy
    )
    ++ check "router: loopback only" (lib.hasInfix "bind 127.0.0.1:5432" haproxy)
    ++ check "router: the service name resolves to loopback" (
      lib.elem "hub-db.example.internal" router.networking.hosts."127.0.0.1"
    )
    # --- the hub's replica role ----------------------------------------------
    ++ check "hub: no assertion fails with postgresql-cluster" (failedAssertions hub == [ ])
    ++ check "hub: the router is on" hub.services.agent-harbor.hub-database-router.enable
    ++ check "hub: connects through the router with verify-full" (
      hubUnit.environment.AH_HUB_POSTGRES_URL
      == "postgresql://agent_harbor@hub-db.example.internal:5432/agent_harbor?sslmode=verify-full&sslrootcert=${secret "ca.crt"}"
    )
    ++ check "hub: the password is a credential, not in the URL or the environment" (
      lib.elem "hub-db-password:${secret "hub-password"}" hubUnit.serviceConfig.LoadCredential
      && !(hubUnit.environment ? PGPASSWORD)
    )
    ++ check "hub: starts after the router" (lib.elem "haproxy.service" hubUnit.after)
    ++ check "hub: no local PostgreSQL" (!hub.services.postgresql.enable)
    ++ check "hub: postgresql-cluster without its settings is refused" (
      lib.any (lib.hasInfix "needs database.cluster.serviceName") (
        failedAssertions (eval [ (hubCluster { database.cluster.passwordFile = null; }) ])
      )
    );
in
pkgs.runCommand "ah-hub-database-eval-test"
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
