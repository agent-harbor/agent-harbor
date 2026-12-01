# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# t_hub_pg_failover (plan FHA-M6; specs/Durable-Execution-State-and-HA.md
# § 10, FHA-AREQ2): the hub's PostgreSQL pair as the NixOS modules configure
# it, losing its primary.
#
# Machines: two database nodes (`services.agent-harbor.hub-database`, each also
# an etcd member), an etcd witness (`services.agent-harbor.hub-etcd` alone) and
# a hub host running only the router (`services.agent-harbor.hub-database-
# router`) and psql, which connects exactly as the hub does: to the service
# name, through the router, with `sslmode=verify-full`.
#
# What it proves:
# - the pair comes up with a leader and a *synchronous* standby;
# - a plain-TCP connection is refused (`hostssl` only), and `pg_hba.conf` has
#   no `host` line;
# - powering the primary off promotes the standby, and a client through the
#   router writes again within 30 s;
# - a row committed before the power-off is present after it (synchronous
#   replication: no committed transaction is lost);
# - with the standby gone the new primary keeps accepting writes
#   (`synchronous_mode_strict` off);
# - the old primary rejoins as the synchronous standby, with every row;
# - Patroni's /metrics exposes the series the alert rules read;
# - sqlx, connecting as the hub does, honours the URL's `sslmode=verify-full`
#   and `sslrootcert` and the `PGPASSWORD` the hub module exports: it
#   connects through the router, and is refused without the password, with a
#   CA that did not sign the nodes, and under a name the certificates do not
#   carry;
# - the volume check refuses a directory on an unencrypted root file system.
#
# Nothing is mocked: real Patroni, etcd, PostgreSQL and HAProxy. The PKI and
# passwords are test material (lib/hub-database-test-common.nix explains why).
#
#   nix build .#checks.x86_64-linux.ah-hub-pg-failover-test      (just test-nixos-hub-pg-failover)

{
  pkgs ? import <nixpkgs> { },
  system ? pkgs.stdenv.hostPlatform.system,
}:

let
  inherit (pkgs) lib;
  common = import ./lib/hub-database-test-common.nix { inherit pkgs; };

  addresses = {
    db1 = "192.168.1.11";
    db2 = "192.168.1.12";
    witness = "192.168.1.13";
    hub = "192.168.1.21";
  };
  dbMembers = {
    inherit (addresses) db1 db2;
  };
  etcdMembers = {
    inherit (addresses) db1 db2 witness;
  };

  pki = common.mkPki addresses;

  # sqlx connecting as the hub does (hub-db-sqlx-probe/src/main.rs): psql
  # proves the database side; only sqlx proves the hub honours the URL's
  # verify-full and sslrootcert and the PGPASSWORD the module exports.
  sqlxProbe = pkgs.rustPlatform.buildRustPackage {
    pname = "hub-db-sqlx-probe";
    version = "0.1.0";
    src = ./hub-db-sqlx-probe;
    cargoLock.lockFile = ./hub-db-sqlx-probe/Cargo.lock;
  };
  hubUrl =
    {
      host ? common.serviceName,
      ca ? "ca.crt",
    }:
    "postgresql://agent_harbor@${host}:5432/agent_harbor?sslmode=verify-full&sslrootcert=${common.secretsDir}/${ca}";

  etcdMember = name: {
    services.agent-harbor.hub-etcd = {
      enable = true;
      inherit name;
      address = addresses.${name};
      members = etcdMembers;
      tls = {
        caFile = "${common.secretsDir}/ca.crt";
        certFile = "${common.secretsDir}/node.crt";
        keyFile = "${common.secretsDir}/etcd.key";
      };
    };
  };

  dbNode =
    name:
    { ... }:
    {
      imports = [
        ../ah-hub-database.nix
        ../ah-hub-etcd.nix
        (common.staticAddress addresses.${name})
        (common.secretsModule { inherit pki name; })
        (common.databaseNode {
          inherit name;
          members = dbMembers;
          etcdEndpoints = lib.mapAttrsToList (_: a: "${a}:2379") etcdMembers;
        })
        (etcdMember name)
      ];
      services.agent-harbor.hub-database = {
        # The test VMs have one unencrypted disk; the check itself is
        # exercised below against that disk, and with LUKS in
        # t_hub_pg_backup_restore.
        volumes.requireMounts = false;
        volumes.requireEncrypted = false;
        # Backups are t_hub_pg_backup_restore's subject.
        backup.enable = false;
      };
    };

  hubPsql = common.hubPsql;
in
pkgs.testers.runNixOSTest {
  name = "t_hub_pg_failover";

  nodes = {
    db1 = dbNode "db1";
    db2 = dbNode "db2";

    witness =
      { ... }:
      {
        imports = [
          ../ah-hub-etcd.nix
          (common.staticAddress addresses.witness)
          (common.secretsModule {
            inherit pki;
            name = "witness";
          })
          (etcdMember "witness")
        ];
      };

    hub =
      { pkgs, ... }:
      {
        imports = [
          ../ah-hub-database-router.nix
          (common.staticAddress addresses.hub)
          (common.secretsModule {
            inherit pki;
            name = "hub";
          })
        ];
        services.agent-harbor.hub-database-router = {
          enable = true;
          serviceName = common.serviceName;
          members = lib.mapAttrs (name: address: {
            inherit address;
            tlsName = name;
          }) dbMembers;
          tls.caFile = "${common.secretsDir}/ca.crt";
        };
        environment.systemPackages = [
          pkgs.postgresql_17
          pkgs.curl
          sqlxProbe
        ];
      };
  };

  testScript = ''
    import json
    import time

    dbs = {"db1": db1, "db2": db2}

    def cluster(name):
        status, out = dbs[name].execute(
            f"patronictl -c /etc/patroni-hub-test-{name}.yaml list -f json hub-test 2>/dev/null"
        )
        # Before etcd and Patroni are up the call fails; that is "no members yet".
        return json.loads(out) if status == 0 and out.strip() else []

    def healthy(names):
        """One running leader and every other named member a streaming sync standby."""
        ms = cluster(names[0])
        leaders = [m for m in ms if m["Role"] == "Leader" and m["State"] == "running"]
        syncs = [m for m in ms if m["Role"] == "Sync Standby" and m["State"] == "streaming"]
        return len(leaders) == 1 and len(syncs) == len(names) - 1

    def leader_name(name):
        return next(m["Member"] for m in cluster(name) if m["Role"] == "Leader")

    def as_postgres(node, sql):
        return node.succeed(
            f"runuser -u postgres -- psql -h /run/postgresql -XAt -d agent_harbor -c \"{sql}\""
        ).strip()

    start_all()
    for node in (db1, db2, witness):
        node.wait_for_unit("etcd.service")

    with subtest("the pair has a leader and a synchronous standby"):
        retry(lambda _: healthy(["db1", "db2"]), timeout_seconds=240)
        leader = leader_name("db1")
        primary = dbs[leader]
        assert as_postgres(primary, "SHOW synchronous_standby_names") != "", "synchronous_standby_names is empty"
        assert as_postgres(primary, "SELECT sync_state FROM pg_stat_replication") == "sync"

    with subtest("pg_hba is hostssl-only and plain TCP is refused"):
        hba = primary.succeed(
            "cat $(runuser -u postgres -- psql -h /run/postgresql -XAt -c 'SHOW hba_file')"
        )
        for line in hba.splitlines():
            assert not line.startswith("host "), f"plain-TCP pg_hba line: {line}"
        hub.wait_for_unit("haproxy.service")
        out = hub.fail(
            "PGPASSWORD=test-hub-password psql -XAt "
            "'host=${addresses.db1} dbname=agent_harbor user=agent_harbor sslmode=disable connect_timeout=3' "
            "-c 'SELECT 1' 2>&1"
        )
        assert "no encryption" in out or "reject" in out, out

    with subtest("the hub reaches the primary through the router with verify-full"):
        hub.wait_until_succeeds("${hubPsql "SELECT 1"}", timeout=60)
        hub.succeed("${hubPsql "CREATE TABLE ledger (id serial PRIMARY KEY, note text NOT NULL)"}")
        hub.succeed("${hubPsql "INSERT INTO ledger (note) VALUES ('before-kill')"}")

    with subtest("sqlx connects as the hub does: verify-full through the router, PGPASSWORD"):
        out = hub.succeed("PGPASSWORD=test-hub-password hub-db-sqlx-probe '${hubUrl { }}'")
        assert out.strip() == "agent_harbor ssl=true", out
        # The password comes from PGPASSWORD: without it, authentication fails.
        out = hub.fail("hub-db-sqlx-probe '${hubUrl { }}' 2>&1")
        assert "password" in out, out
        # A CA that did not sign the nodes' certificates is refused.
        out = hub.fail("PGPASSWORD=test-hub-password hub-db-sqlx-probe '${
          hubUrl { ca = "wrong-ca.crt"; }
        }' 2>&1")
        assert "certificate" in out.lower() or "unknownissuer" in out.lower(), out
        # verify-full checks the name: the router's own address is not on the certificate.
        out = hub.fail("PGPASSWORD=test-hub-password hub-db-sqlx-probe '${hubUrl { host = "127.0.0.1"; }}' 2>&1")
        assert "certificate" in out.lower() or "notvalidforname" in out.lower(), out

    with subtest("Patroni exposes the series the alert rules read"):
        metrics = hub.succeed(
            "curl -sf --cacert ${common.secretsDir}/ca.crt https://${addresses.db1}:8008/metrics"
        )
        for series in ("patroni_primary", "patroni_replica", "patroni_sync_standby",
                       "patroni_xlog_location", "patroni_xlog_replayed_location",
                       "patroni_postgres_timeline", "patroni_postgres_running"):
            assert f"\n{series}{{" in metrics, f"{series} missing from /metrics"
        assert 'scope="hub-test"' in metrics and 'name="db1"' in metrics, "the scope/name labels are missing"

    with subtest("powering the primary off promotes the standby within 30 s"):
        survivor_name = "db2" if leader == "db1" else "db1"
        survivor = dbs[survivor_name]
        start = time.monotonic()
        primary.crash()
        recovered = None
        while time.monotonic() - start < 90:
            status, _ = hub.execute("${hubPsql "INSERT INTO ledger (note) VALUES ('after-kill')"}")
            if status == 0:
                recovered = time.monotonic() - start
                break
            time.sleep(0.5)
        assert recovered is not None, "no write through the router succeeded within 90 s"
        print(f"failover: writes resumed {recovered:.1f} s after the power-off")
        assert recovered <= 30, f"failover took {recovered:.1f} s, more than 30 s"
        assert leader_name(survivor_name) == survivor_name

    with subtest("nothing committed before the power-off is lost"):
        notes = hub.succeed("${hubPsql "SELECT note FROM ledger ORDER BY id"}").split()
        assert notes[0] == "before-kill", notes
        assert "after-kill" in notes, notes

    with subtest("without a standby the primary still accepts writes (not strict)"):
        assert not any(m["Role"] == "Sync Standby" for m in cluster(survivor_name))
        hub.succeed("${hubPsql "INSERT INTO ledger (note) VALUES ('alone')"}")

    with subtest("the former primary rejoins as the synchronous standby"):
        primary.start()
        retry(lambda _: healthy([survivor_name, leader]), timeout_seconds=240)
        hub.succeed("${hubPsql "INSERT INTO ledger (note) VALUES ('rejoined')"}")
        primary.wait_until_succeeds(
            "runuser -u postgres -- psql -h /run/postgresql -XAt -d agent_harbor "
            "-c \"SELECT count(*) FROM ledger WHERE note IN ('before-kill', 'after-kill', 'alone', 'rejoined')\" "
            "| grep -qx 4",
            timeout=60,
        )

    with subtest("the volume check refuses an unencrypted root file system"):
        out = db1.fail("ah-hub-db-check-volumes --require-mounts --require-encrypted /var/lib/ah-hub-db 2>&1")
        assert "root file system" in out, out
        out = db1.fail("ah-hub-db-check-volumes --require-encrypted /var/lib/ah-hub-db 2>&1")
        assert "not encrypted" in out, out
  '';
}
