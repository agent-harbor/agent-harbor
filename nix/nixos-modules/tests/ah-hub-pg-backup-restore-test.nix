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
# - `hub`: the router to the restored cluster, and psql as the hub connects.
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
# - the restore stops at the point in time: the row committed before the
#   target is there, the one after it is not, and the recovery settings are
#   reset afterwards.
#
# Stand-ins, and why: the barrier hook is a test script that records its runs
# and fails until the test allows it, because the product command
# (`ah server restore-barrier raise`, Durable-HA M20) does not exist yet; the
# assertion that restored replicas start behind the barrier moves to M20's own
# test. The SSH keys are nixpkgs' published test keys and the PKI is
# generated for these VMs (lib/hub-database-test-common.nix).
#
#   nix build .#checks.x86_64-linux.ah-hub-pg-backup-restore-test      (just test-nixos-hub-pg-backup-restore)

{
  pkgs ? import <nixpkgs> { },
  system ? pkgs.stdenv.hostPlatform.system,
}:

let
  inherit (pkgs) lib;
  common = import ./lib/hub-database-test-common.nix { inherit pkgs; };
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

  # The stand-in for `ah server restore-barrier raise` (see the header).
  barrierDir = "/var/lib/barrier-test";
  testBarrier = pkgs.writeShellScriptBin "test-restore-barrier" ''
    set -eu
    d=${barrierDir}
    echo "args=$* id=$AH_RESTORE_ID horizon=$AH_RESTORE_HORIZON" >> $d/runs
    # The hook sees the restored database.
    ${pkgs.postgresql_17}/bin/psql -XAtc 'SELECT 1' >/dev/null
    if [ ! -e $d/allow ]; then
      echo "test-restore-barrier: not allowed yet; failing" >&2
      exit 1
    fi
    touch $d/started
    # Long enough for the test to observe that the router keeps away.
    sleep 20
    touch $d/done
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
        environment.systemPackages = [ pkgs.postgresql_17 ];
      };
  };

  testScript = ''
    import time

    def pg(node, sql, db="agent_harbor"):
        return node.succeed(
            f"runuser -u postgres -- psql -h /run/postgresql -XAt -v ON_ERROR_STOP=1 -d {db} -c \"{sql}\""
        ).strip()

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
        restored.succeed("touch ${barrierDir}/allow")
        allowed_at = time.monotonic()
        restored.wait_until_succeeds("test -e ${barrierDir}/started", timeout=600)
        while restored.execute("test -e ${barrierDir}/done")[0] != 0:
            assert not router_ok(), "the router routed to the node while its barrier hook was running"
            time.sleep(1)
        hub.wait_until_succeeds("${common.hubPsql "SELECT 1"}", timeout=60)
        print(f"restore: the hub reached the restored database {time.monotonic() - allowed_at:.1f} s "
              "after the hook was allowed (one pgBackRest restore and recovery, plus the test hook's 20 s)")
        runs = restored.succeed("cat ${barrierDir}/runs")
        last = runs.strip().splitlines()[-1]
        assert f"--horizon {target}" in last and f"horizon={target}" in last, last
        assert "--restore-id " in last, last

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
  '';
}
