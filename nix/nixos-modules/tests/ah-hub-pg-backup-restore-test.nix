# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# t_hub_pg_backup_restore (plan FHA-M6; specs/Durable-Execution-State-and-HA.md
# § 10, FHA-AREQ6 and FHA-AREQ12): continuous backups of the hub database and a
# point-in-time restore onto a fresh node, behind the restore-barrier hook.
#
# Machines:
# - `etcd`: the cluster store (one member, plain services.etcd with TLS; the
#   three-member quorum is t_hub_pg_failover's subject).
# - `backup`: an SFTP-only host holding the pgBackRest repository, off the
#   database hosts as FHA-AREQ12 requires.
# - `db1`: a database node with the module's defaults for the volumes: its
#   data, WAL and staging directories are on a LUKS volume, and the node
#   would refuse to start otherwise (FHA-AREQ6, FHA-AG7).
# - `restored`: a fresh node (also on LUKS) that bootstraps a new cluster from
#   the repository, to a point in time read from a file at restore time.
# - `hub`: the router to the restored cluster, psql as the hub connects, and
#   an `ah` hub that starts on the restored database.
#
# What it proves:
# - the WAL is archived continuously and a full backup lands in the
#   repository, encrypted (`pgbackrest info` reports the cipher, and the
#   repository does not open with a wrong passphrase);
# - the restore drill restores the latest backup into a scratch copy and
#   reports success in its metric;
# - the restore refuses to guess when its target file is missing;
# - a failing barrier hook keeps the restored node out of the router;
# - while the hook runs, the router does not route to the node; once it
#   succeeds, it does, and the hook saw the restore id and the horizon;
# - the hook is the product's `ah server restore-barrier raise`: it applies the
#   hub's migrations to a backup taken before the hub ever ran (once in an
#   attempt that then fails and is discarded, and again in the retry), and every
#   object it creates is owned by the hub's role, not by the superuser the
#   hook connects as (Durable-HA M20; the module's AH_HUB_POSTGRES_URL sets the
#   role);
# - restored_replicas_start_behind_the_restore_barrier: a hub started on the
#   restored database creates but deletes nothing until an operator approves
#   the reconciled restore with `ah server restore-barrier approve`; the
#   restore is reconciled only once the operator excludes `nomad-job`, which
#   resolves to its default endpoint where no Nomad runs. The hub
#   here is a single-owner hub, which keeps the VM small; the barrier gates
#   the same claim in both modes, and db-claimed replicas are covered by the
#   Rust test restore_barrier_holds_a_replica_started_mid_restore
#   (crates/ah-cli/tests/reconciler_m3.rs);
# - the restore stops at the point in time: the row committed before the
#   target is there, the one after it is not, and the recovery settings are
#   reset afterwards.
#
# Stand-ins, and why: the barrier hook is a wrapper that records its runs and
# fails until the test allows it, then runs the real `ah server
# restore-barrier raise` with the arguments and environment the module gave
# it; without the wrapper the test could not make a hook fail on demand or see
# that the router keeps away while it runs. The hub's queued operations are
# rows the test inserts, because a hub with no provider account has nothing
# to create or delete of its own; the operations worker that claims them is
# the product's. The SSH keys are nixpkgs' published test keys and the PKI is
# generated for these VMs (lib/hub-database-test-common.nix).
#
# Run it against a locally built `ah` with `just test-nixos-hub-pg-backup-restore`
# (tests/nix-nixos-hub-pg-backup-restore/run-hub-pg-backup-restore-test.sh), or
# against the packaged one with
# `nix build .#checks.x86_64-linux.ah-hub-pg-backup-restore-test`.

{
  repo ? ../../..,
  system ? builtins.currentSystem,
  pkgs ? (builtins.getFlake "git+file://${toString repo}").inputs.nixpkgs.legacyPackages.${system},
  # A locally built `ah` executable (the runner script)…
  ahBinary ? null,
  # … or a package providing bin/ah (the flake check).
  ahPackage ? null,
  # Store paths of the shared libraries `ahBinary` links against.
  runtimeLibraryPath ? [ ],
}:

let
  inherit (pkgs) lib;
  common = import ./lib/hub-database-test-common.nix { inherit pkgs; };
  ahPkg = import ./ah-vm-test-package.nix {
    inherit
      pkgs
      ahPackage
      ahBinary
      runtimeLibraryPath
      ;
    testName = "hub-pg-backup-restore-test";
  };
  sshKeys = import (pkgs.path + "/nixos/tests/ssh-keys.nix") pkgs;

  addresses = {
    db1 = "192.168.1.11";
    restored = "192.168.1.12";
    etcd = "192.168.1.13";
    backup = "192.168.1.31";
    hub = "192.168.1.21";
  };
  pki = common.mkPki addresses;

  knownHosts = pkgs.writeText "backup-known-hosts" ''
    ${addresses.backup} ${sshKeys.snakeOilPublicKey}
  '';

  luksKey = pkgs.writeText "test-luks-key" "test-volume-key";

  # The deployment's encrypted volume, as a deployment would provide it: a
  # LUKS2 device on the second disk, opened and mounted before the database
  # units start.
  luksVolume =
    { pkgs, ... }:
    {
      virtualisation.emptyDiskImages = [ 2048 ];
      boot.kernelModules = [ "dm_crypt" ];
      environment.systemPackages = [ pkgs.cryptsetup ];
      systemd.services.test-luks-volume = {
        description = "Test: the deployment's encrypted volume for the hub database";
        before = [ "ah-hub-db-volumes.service" ];
        requiredBy = [ "ah-hub-db-volumes.service" ];
        path = [
          pkgs.cryptsetup
          pkgs.e2fsprogs
          pkgs.util-linux
        ];
        serviceConfig = {
          Type = "oneshot";
          RemainAfterExit = true;
        };
        script = ''
          set -eu
          if ! cryptsetup isLuks /dev/vdb; then
            cryptsetup luksFormat --batch-mode --type luks2 --pbkdf pbkdf2 \
              --pbkdf-force-iterations 1000 --key-file ${luksKey} /dev/vdb
          fi
          [ -e /dev/mapper/hubdb ] || cryptsetup open --key-file ${luksKey} /dev/vdb hubdb
          blkid /dev/mapper/hubdb >/dev/null || mkfs.ext4 -q /dev/mapper/hubdb
          mkdir -p /var/lib/ah-hub-db
          mountpoint -q /var/lib/ah-hub-db || mount /dev/mapper/hubdb /var/lib/ah-hub-db
        '';
      };
    };

  # The wrapper around `ah server restore-barrier raise` (see the header). It
  # runs the real command with the module's arguments and environment.
  barrierDir = "/var/lib/barrier-test";
  testBarrier = pkgs.writeShellScriptBin "test-restore-barrier" ''
    set -eu
    d=${barrierDir}
    echo "args=$* id=$AH_RESTORE_ID horizon=$AH_RESTORE_HORIZON" >> $d/runs
    if [ ! -e $d/allow ]; then
      echo "test-restore-barrier: not allowed yet; failing" >&2
      exit 1
    fi
    touch $d/started
    ${ahPkg}/bin/ah server restore-barrier raise "$@"
    # Once, on request: fail after the real raise, so the attempt has applied
    # the migrations and written its row before Patroni discards it.
    if [ -e $d/fail-after-raise ]; then
      rm -f $d/fail-after-raise
      echo "test-restore-barrier: failing once after the raise" >&2
      exit 1
    fi
    # Long enough for the test to observe that the router keeps away.
    sleep 20
    touch $d/done
  '';

  # The hub's connection, through the router as `common.hubPsql` connects.
  hubDatabaseUrl =
    "postgresql://agent_harbor:test-hub-password@${common.serviceName}:5432/agent_harbor"
    + "?sslmode=verify-full&sslrootcert=${common.secretsDir}/ca.crt";
  hubState = "/var/lib/test-ah-hub";

  # Objects in the hub's schemas that the hub's role does not own, of every
  # owned kind: tables, sequences, views and indexes (pg_class), types
  # (pg_type), functions (pg_proc), text search dictionaries (pg_ts_dict) and
  # configurations (pg_ts_config), which the history-index migration creates,
  # collations (pg_collation), operators (pg_operator), and the schemas
  # themselves (pg_namespace). A schema, and only a schema, may also be owned
  # by pg_database_owner, which stands for the database's owner (PostgreSQL 15
  # and later give `public` to it); `assert_hub_owns_everything` checks that the
  # database's owner is the hub's role, so that allowance hides no other owner.
  # Exempt, and nothing else: the objects pg_depend records as extension members
  # (deptype 'e'), and the array types of member types (matched through
  # typelem). A trusted extension's script runs as the bootstrap superuser,
  # which owns what it creates
  # (https://www.postgresql.org/docs/17/sql-createextension.html).
  foreignOwnedSql = ''
    SELECT o.kind || ' ' || n.nspname || '.' || o.name || ' owned by ' || o.owner::regrole
      FROM (SELECT 'class' AS kind, 'pg_class'::regclass AS cls, oid, relnamespace AS ns,
                   relname::text AS name, relowner AS owner, 0::oid AS elem FROM pg_class
            UNION ALL
            SELECT 'type', 'pg_type'::regclass, oid, typnamespace, typname::text, typowner,
                   CASE WHEN typcategory = 'A' THEN typelem ELSE 0::oid END FROM pg_type
            UNION ALL
            SELECT 'function', 'pg_proc'::regclass, oid, pronamespace, proname::text, proowner,
                   0::oid FROM pg_proc
            UNION ALL
            SELECT 'text search dictionary', 'pg_ts_dict'::regclass, oid, dictnamespace,
                   dictname::text, dictowner, 0::oid FROM pg_ts_dict
            UNION ALL
            SELECT 'text search configuration', 'pg_ts_config'::regclass, oid, cfgnamespace,
                   cfgname::text, cfgowner, 0::oid FROM pg_ts_config
            UNION ALL
            SELECT 'collation', 'pg_collation'::regclass, oid, collnamespace, collname::text,
                   collowner, 0::oid FROM pg_collation
            UNION ALL
            SELECT 'operator', 'pg_operator'::regclass, oid, oprnamespace, oprname::text,
                   oprowner, 0::oid FROM pg_operator
            UNION ALL
            SELECT 'schema', 'pg_namespace'::regclass, oid, oid, nspname::text, nspowner,
                   0::oid FROM pg_namespace) o
      JOIN pg_namespace n ON n.oid = o.ns
     WHERE n.nspname NOT IN ('pg_catalog', 'information_schema')
       AND n.nspname NOT LIKE 'pg_toast%' AND n.nspname NOT LIKE 'pg_temp%'
       AND o.owner <> 'agent_harbor'::regrole
       AND NOT (o.kind = 'schema' AND o.owner = 'pg_database_owner'::regrole)
       AND NOT EXISTS (SELECT 1 FROM pg_depend d
                        WHERE d.classid = o.cls AND d.objid = o.oid AND d.deptype = 'e')
       AND NOT EXISTS (SELECT 1 FROM pg_depend d
                        WHERE d.classid = 'pg_type'::regclass AND d.objid = o.elem
                          AND d.deptype = 'e')
     ORDER BY 1
  '';

  dbNode =
    {
      name,
      scope,
      extra ? { },
    }:
    { ... }:
    {
      imports = [
        ../ah-hub-database.nix
        luksVolume
        (common.staticAddress addresses.${name})
        (common.secretsModule {
          inherit pki name;
          extraFiles."backup-ssh-key" = {
            source = sshKeys.snakeOilPrivateKey;
            owner = "postgres";
            group = "postgres";
            mode = "0600";
          };
        })
        (common.databaseNode {
          inherit name scope;
          members.${name} = addresses.${name};
          etcdEndpoints = [ "${addresses.etcd}:2379" ];
        })
        extra
      ];
      services.agent-harbor.hub-database = {
        # The volumes keep the module's defaults: separate and encrypted.
        backup.cipherPassFile = "${common.secretsDir}/cipher-pass";
        backup.repository = {
          type = "sftp";
          path = "/srv/pgbackrest/hub";
          sftp-host = addresses.backup;
          sftp-host-user = "pgbackrest";
          sftp-private-key-file = "${common.secretsDir}/backup-ssh-key";
          sftp-host-key-check-type = "strict";
          # Required by pgBackRest even with known-hosts checking.
          sftp-host-key-hash-type = "sha256";
          sftp-known-host = "${knownHosts}";
        };
        # A single-node cluster drills on its primary.
        restoreDrill.runOn = "any";
      };
      virtualisation.memorySize = 1536;
    };
in
pkgs.testers.runNixOSTest {
  name = "t_hub_pg_backup_restore";

  nodes = {
    etcd =
      { ... }:
      {
        imports = [
          (common.staticAddress addresses.etcd)
          (common.secretsModule {
            inherit pki;
            name = "etcd";
          })
        ];
        services.etcd = {
          enable = true;
          name = "etcd";
          listenClientUrls = [ "https://${addresses.etcd}:2379" ];
          advertiseClientUrls = [ "https://${addresses.etcd}:2379" ];
          listenPeerUrls = [ "https://${addresses.etcd}:2380" ];
          initialAdvertisePeerUrls = [ "https://${addresses.etcd}:2380" ];
          initialCluster = [ "etcd=https://${addresses.etcd}:2380" ];
          trustedCaFile = "${common.secretsDir}/ca.crt";
          certFile = "${common.secretsDir}/node.crt";
          keyFile = "${common.secretsDir}/etcd.key";
          clientCertAuth = true;
          peerTrustedCaFile = "${common.secretsDir}/ca.crt";
          peerCertFile = "${common.secretsDir}/node.crt";
          peerKeyFile = "${common.secretsDir}/etcd.key";
        };
      };

    backup =
      { ... }:
      {
        imports = [ (common.staticAddress addresses.backup) ];
        environment.etc."ssh/ssh_host_ecdsa_key" = {
          source = sshKeys.snakeOilPrivateKey;
          mode = "0600";
        };
        services.openssh = {
          enable = true;
          hostKeys = [
            {
              path = "/etc/ssh/ssh_host_ecdsa_key";
              type = "ecdsa";
            }
          ];
          extraConfig = ''
            Match User pgbackrest
              ForceCommand internal-sftp
              AllowTcpForwarding no
          '';
        };
        users.users.pgbackrest = {
          isNormalUser = true;
          home = "/srv/pgbackrest";
          openssh.authorizedKeys.keys = [ sshKeys.snakeOilPublicKey ];
        };
        systemd.tmpfiles.rules = [ "d /srv/pgbackrest/hub 0700 pgbackrest users -" ];
      };

    db1 = dbNode {
      name = "db1";
      scope = "hub-test";
    };

    restored = dbNode {
      name = "restored";
      scope = "hub-test-restored";
      extra = {
        services.agent-harbor.hub-database.restore.fromBackup = {
          enable = true;
          targetTimeFile = "/var/lib/restore-target";
          barrierCommand = "test-restore-barrier";
          barrierPackages = [ testBarrier ];
        };
        systemd.tmpfiles.rules = [ "d ${barrierDir} 0755 postgres postgres -" ];
      };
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
          members.restored = {
            address = addresses.restored;
            tlsName = "restored";
          };
          tls.caFile = "${common.secretsDir}/ca.crt";
        };
        environment.systemPackages = [
          pkgs.postgresql_17
          ahPkg
        ];
        # A single-owner hub on the restored database, started by the test.
        # Short intervals, so a test waits seconds for the reconciler and the
        # operations worker.
        systemd.services.test-ah-hub = {
          description = "Test: an ah hub on the restored database";
          after = [ "haproxy.service" ];
          environment = {
            HOME = hubState;
            AH_HOME = hubState;
            XDG_STATE_HOME = "${hubState}/state";
            AH_DAEMON_PID_FILE = "${hubState}/server.pid";
            AH_DAEMON_CONTROL_SOCK = "${hubState}/control.sock";
            AH_DAEMON_DB_PATH = "${hubState}/server.sqlite";
            AH_SOCKET_DIR = "${hubState}/sockets";
            AH_PREWARM_ENABLED = "false";
            AH_HUB_POSTGRES_URL = hubDatabaseUrl;
            AH_RECONCILE_INTERVAL_SECS = "2";
            AH_OPERATIONS_WORKER_INTERVAL_SECS = "1";
          };
          serviceConfig = {
            StateDirectory = "test-ah-hub";
            ExecStartPre = "${pkgs.coreutils}/bin/mkdir -p ${hubState}/state ${hubState}/sockets";
            ExecStart = lib.escapeShellArgs [
              "${ahPkg}/bin/ah"
              "--log-level"
              "info"
              "server"
              "start"
              "--rest-port"
              "3001"
              "--db-path"
              "${hubState}/server.sqlite"
              "--acp-standard-agents=false"
              "--acp-agent-cmd"
              "${pkgs.coreutils}/bin/echo"
              "--acp-uds"
              "${hubState}/acp.sock"
            ];
          };
        };
        virtualisation.memorySize = 2048;
      };
  };

  testScript = ''
    import re
    import time

    def pg(node, sql, db="agent_harbor"):
        return node.succeed(
            f"runuser -u postgres -- psql -h /run/postgresql -XAt -v ON_ERROR_STOP=1 -d {db} -c \"{sql}\""
        ).strip()

    FOREIGN_OWNED = """${foreignOwnedSql}"""

    def assert_hub_owns_everything(node):
        # The premise of the one allowance (a schema owned by
        # pg_database_owner): the database itself is the hub's role's.
        dba = pg(node, "SELECT datdba::regrole FROM pg_database WHERE datname = current_database()")
        assert dba == "agent_harbor", f"the hub's database is owned by {dba!r}, not the hub's role"
        foreign = pg(node, FOREIGN_OWNED)
        assert foreign == "", f"objects in the hub's schemas the hub's role does not own:\n{foreign}"
        # Not vacuous: the hook's migrations ran, and created the barrier table.
        owner = pg(node, "SELECT relowner::regrole FROM pg_class WHERE relname = 'restore_barriers'")
        assert owner == "agent_harbor", f"restore_barriers is owned by {owner!r}"

    def barrier_cli(args):
        return hub.execute(
            "AH_HUB_POSTGRES_URL='${hubDatabaseUrl}' ah server restore-barrier " + args + " 2>&1"
        )

    def hub_journal():
        # The unit's journal, and the reconciler's lines from the hub's log
        # file (the server logs to a file under its home).
        return hub.execute(
            "journalctl -u test-ah-hub --no-pager | tail -n 100; "
            "grep -ah 'M20\\|M8d\\|M3:' ${hubState}/.local/share/agent-harbor/*.log | tail -n 100"
        )[1]

    def pgbackrest(node, args):
        return node.succeed(f"runuser -u postgres -- ah-hub-pgbackrest {args}")

    def router_ok():
        status, _ = hub.execute("${common.hubPsql "SELECT 1"}")
        return status == 0

    etcd.start()
    backup.start()
    db1.start()
    hub.start()
    etcd.wait_for_unit("etcd.service")
    backup.wait_for_unit("sshd.service")

    with subtest("the database volumes are the deployment's encrypted volume"):
        db1.wait_for_unit("ah-hub-db-volumes.service")
        out = db1.succeed("ah-hub-db-check-volumes --require-mounts --require-encrypted /var/lib/ah-hub-db/data 2>&1")
        assert "/dev/mapper/hubdb" in out, out

    with subtest("the primary archives WAL into the encrypted off-host repository"):
        db1.wait_until_succeeds("runuser -u postgres -- psql -h /run/postgresql -XAt -c 'SELECT pg_is_in_recovery()' | grep -qx f", timeout=240)
        db1.wait_for_unit("ah-hub-db-hub-role.service")
        db1.wait_for_unit("ah-hub-db-backup-stanza.service")
        pg(db1, "CREATE TABLE ledger (id serial PRIMARY KEY, note text NOT NULL)")
        # The hub owns its tables (its migrations run as its own role).
        pg(db1, "ALTER TABLE ledger OWNER TO agent_harbor")
        pgbackrest(db1, "check")
        db1.succeed("systemctl start ah-hub-db-backup-full.service")
        info = pgbackrest(db1, "info")
        print(info)
        assert "status: ok" in info and "full backup" in info, info
        assert "cipher: aes-256-cbc" in info, info
        db1.succeed("grep -q 'ah_hub_db_backup_last_success_timestamp_seconds{scope=\"hub-test\",type=\"full\"}' /var/lib/ah-hub-db/metrics/backup-full.prom")
        # The repository is unreadable without the passphrase.
        db1.fail(
            "runuser -u postgres -- env PGBACKREST_REPO1_CIPHER_PASS=wrong-passphrase "
            "PGBACKREST_CONFIG=$(sed -n 's/^export PGBACKREST_CONFIG=//p' $(readlink -f $(command -v ah-hub-pgbackrest))) "
            "${pkgs.pgbackrest}/bin/pgbackrest --stanza=hub info --output=json | grep -q '\"status\":{\"code\":0'"
        )

    with subtest("the WAL archive metrics report a recent archive"):
        db1.succeed("systemctl start ah-hub-db-archive-metrics.service")
        db1.succeed("grep -E '^ah_hub_db_wal_last_archived_timestamp_seconds\\{scope=\"hub-test\"\\} [1-9]' /var/lib/ah-hub-db/metrics/wal-archive.prom")

    with subtest("the restore drill restores the latest backup and reports success"):
        db1.succeed("systemctl start ah-hub-db-restore-drill.service")
        db1.succeed("grep -qx 'ah_hub_db_restore_drill_last_run_ok{scope=\"hub-test\"} 1' /var/lib/ah-hub-db/metrics/restore-drill-run.prom")
        db1.succeed("test ! -e /var/lib/ah-hub-db/staging/restore-drill")

    with subtest("rows on both sides of a point in time"):
        pg(db1, "INSERT INTO ledger (note) VALUES ('before-target')")
        time.sleep(2)
        target = pg(db1, "SELECT now()::text")
        time.sleep(2)
        pg(db1, "INSERT INTO ledger (note) VALUES ('after-target')")
        # `check` switches the WAL segment and waits until it is archived.
        pgbackrest(db1, "check")
        # The cluster is lost.
        db1.crash()

    restored.start()

    with subtest("the restore refuses to start without its target"):
        restored.wait_until_succeeds(
            "journalctl -u patroni | grep -q 'refusing to guess a recovery target'", timeout=240
        )
        assert not router_ok()

    with subtest("a failing barrier hook keeps the restored node out of the router"):
        restored.succeed(f"echo '{target}' > /var/lib/restore-target")
        # Twice: Patroni discards the failed restore, and the next attempt
        # must restore again and call the hook again (a regression of
        # 2026-12-01: the retry died before the hook because Patroni had
        # renamed the WAL directory aside).
        restored.wait_until_succeeds("test $(wc -l < ${barrierDir}/runs) -ge 2", timeout=300)
        # Patroni discards the failed bootstrap and tries again; it never
        # becomes the leader, so the router never routes to it.
        deadline = time.monotonic() + 45
        while time.monotonic() < deadline:
            assert not router_ok(), "the router routed to a node whose barrier hook failed"
            time.sleep(1)
        restored.succeed("test ! -e ${barrierDir}/started")

    with subtest("the router routes to the node only after the hook has succeeded"):
        # The first allowed attempt fails after its raise (migrations applied,
        # row written); Patroni discards that cluster and restores again, and
        # the next attempt raises on the fresh restore.
        runs_before = int(restored.succeed("wc -l < ${barrierDir}/runs").strip())
        restored.succeed("touch ${barrierDir}/fail-after-raise ${barrierDir}/allow")
        allowed_at = time.monotonic()
        restored.wait_until_succeeds("test -e ${barrierDir}/started", timeout=600)
        # Bounded: a hook that fails after `started` (the real command
        # refusing) never writes `done`, and Patroni retries it forever.
        hook_deadline = time.monotonic() + 600
        while restored.execute("test -e ${barrierDir}/done")[0] != 0:
            assert time.monotonic() < hook_deadline, (
                "the barrier hook did not finish:\n"
                + restored.execute("journalctl -u patroni --no-pager | grep -a 'restore barrier\\|Error' | tail -n 20")[1]
            )
            assert not router_ok(), "the router routed to the node while its barrier hook was running"
            time.sleep(1)
        hub.wait_until_succeeds("${common.hubPsql "SELECT 1"}", timeout=60)
        print(f"restore: the hub reached the restored database {time.monotonic() - allowed_at:.1f} s "
              "after the hook was allowed (one pgBackRest restore and recovery, plus the test hook's 20 s)")
        runs = restored.succeed("cat ${barrierDir}/runs")
        last = runs.strip().splitlines()[-1]
        assert f"--horizon {target}" in last and f"horizon={target}" in last, last
        assert "--restore-id " in last, last
        # The attempt that failed after its raise was retried: two allowed
        # attempts, each with its own restore id (the hook mints one per
        # attempt), and the failure was used up.
        restored.succeed("test ! -e ${barrierDir}/fail-after-raise")
        allowed = runs.strip().splitlines()[runs_before:]
        matches = [re.search(r"--restore-id (\S+)", line) for line in allowed]
        ids = [m.group(1) for m in matches if m is not None]
        assert len(allowed) >= 2 and len(ids) == len(allowed), allowed
        assert ids[-1] != ids[-2], allowed
        # Patroni discarded the failed attempt's cluster, its row with it: the
        # restored database holds exactly one row, the successful attempt's.
        rows = pg(restored, "SELECT restore_id FROM restore_barriers")
        assert rows == ids[-1], f"restore_barriers rows: {rows!r}, attempts: {allowed}"
        # The backup predates the hub (db1 held only the ledger), so the
        # successful attempt's `raise` applied every hub migration, after an
        # attempt that had applied them and failed; every object is still the
        # hub's.
        assert_hub_owns_everything(restored)

    with subtest("the restore stopped at the point in time"):
        notes = hub.succeed("${common.hubPsql "SELECT note FROM ledger ORDER BY id"}").split()
        assert notes == ["before-target"], notes
        # The recovery settings pgBackRest wrote are gone from every
        # configuration file, so neither the next start nor this node
        # rejoining as a standby stops at the old target. (SHOW still
        # reports the value the server started with: recovery_target_* take
        # effect only at server start.)
        leftover = pg(restored,
                      "SELECT count(*) FROM pg_file_settings WHERE name LIKE 'recovery_target%'",
                      db="postgres")
        assert leftover == "0", f"recovery_target settings outlived the restore: {leftover}"
        hub.succeed("${common.hubPsql "INSERT INTO ledger (note) VALUES ('after-restore')"}")

    with subtest("restored_replicas_start_behind_the_restore_barrier"):
        found = re.search(r"--restore-id (\S+)", last)
        assert found is not None, last
        restore_id = found.group(1)
        status, out = barrier_cli("status")
        assert status == 4 and restore_id in out, f"status of the raised restore: {status} {out}"
        # Queued before any hub runs: a create and a delete.
        hub.succeed("${
          common.hubPsql (
            "INSERT INTO operations (operation_id, cell_id, shard_id, org_id, shard_epoch, op_type, "
            + "provider_idempotency_key, state, created_at, updated_at) VALUES "
            + "('vm-create', 'vm-cell', 'vm-shard', 'vm-org', 1, 'create', 'vm-create-key', 'queued', now()::text, now()::text), "
            + "('vm-delete', 'vm-cell', 'vm-shard', 'vm-org', 1, 'delete', 'vm-delete-key', 'queued', now()::text, now()::text)"
          )
        }")
        hub.succeed("systemctl start test-ah-hub.service")
        try:
            # The worker runs: the create is claimed under the closed barrier.
            hub.wait_until_succeeds(
                "${common.hubPsql "SELECT attempt > 0 FROM operations WHERE operation_id = 'vm-create'"} | grep -qx t",
                timeout=180,
            )
            # The reconciler ran the restore. The only account it resolves is
            # `nomad-job`, on its built-in default endpoint where no Nomad
            # runs: the restore inventories it anyway (a restored database
            # lacks the leases that would excuse it), so it is deferred.
            hub.wait_until_succeeds(
                "${
                  common.hubPsql (
                    "SELECT string_agg(e.key, ',' ORDER BY e.key) FROM restore_barriers b, "
                    + "json_each(b.inventory_progress::json) e WHERE e.value->>'state' = 'deferred'"
                  )
                } | grep -qx nomad-job",
                timeout=60,
            )
            status, out = barrier_cli("status")
            assert status == 4 and "nomad-job: deferred" in out and "restore-barrier exclude" in out, (
                f"status shows the deferral and its remedy: {status} {out}"
            )
            # Approval is refused while it is deferred.
            status, out = barrier_cli(f"approve --restore-id {restore_id} --operator vm-test")
            assert status == 3, f"approval of an unreconciled restore: {status} {out}"
            # The operator knows this deployment runs no Nomad.
            status, out = barrier_cli(
                f"exclude --restore-id {restore_id} --account nomad-job --operator vm-test "
                "--note 'no Nomad in this deployment'"
            )
            assert status == 0, f"exclusion of nomad-job: {status} {out}"
            # The reconciler's next pass counts the exclusion.
            hub.wait_until_succeeds(
                "${common.hubPsql "SELECT reconciled_at IS NOT NULL FROM restore_barriers"} | grep -qx t",
                timeout=60,
            )
        except Exception:
            print(hub_journal())
            raise
        # Ten more worker passes: the delete stays queued, never claimed.
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            held = hub.succeed(
                "${common.hubPsql "SELECT state || ' ' || attempt FROM operations WHERE operation_id = 'vm-delete'"}"
            ).strip()
            assert held == "queued 0", f"the delete was claimed behind a closed barrier: {held}"
            time.sleep(1)
        status, out = barrier_cli(f"approve --restore-id {restore_id} --operator vm-test --note 'vm test'")
        assert status == 0, f"approval of the reconciled restore: {status} {out}"
        hub.wait_until_succeeds(
            "${common.hubPsql "SELECT attempt > 0 FROM operations WHERE operation_id = 'vm-delete'"} | grep -qx t",
            timeout=60,
        )
        status, out = barrier_cli("status")
        assert status == 0, f"status once approved: {status} {out}"
  '';
}
