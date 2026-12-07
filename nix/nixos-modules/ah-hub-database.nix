# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# One node of the hub's PostgreSQL pair: PostgreSQL 17 under Patroni, with etcd
# as the cluster store, pgBackRest for continuous off-host backups, and a
# monthly restore drill (specs/Durable-Execution-State-and-HA.md § 10,
# FHA-AREQ2, FHA-AREQ6 and FHA-AREQ12; plan
# milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org, FHA-M6).
#
# The module is product-generic: every host name, address, network and secret
# is the deployment's. What it fixes, because the requirements fix it:
#
# - Replication is synchronous while the standby is connected and asynchronous
#   while it is not: Patroni's `synchronous_mode` on, `synchronous_mode_strict`
#   off (FHA-AREQ2). Patroni promotes only the synchronous standby, so no
#   transaction a client saw committed is lost in a failover.
# - Every TCP connection is TLS: `pg_hba` has `hostssl` lines only, and the
#   replication and rewind connections between the nodes verify the peer with
#   `sslmode=verify-full`. The local socket is used by `postgres` itself
#   (Patroni, pgBackRest, the operator) with peer authentication.
# - The Patroni REST API, which the routers on the hub hosts poll, and the
#   etcd connection are TLS too.
# - Backups are encrypted by pgBackRest (`repo1-cipher-type=aes-256-cbc`) with
#   a key separate from the volume key, and the WAL is archived continuously
#   (FHA-AREQ6, FHA-AREQ12). The repository itself (SFTP, S3, a mounted
#   path, ...) is the deployment's choice.
# - The data directory, the WAL and the backup staging live on volumes the
#   deployment provides. By default the node refuses to start unless each of
#   them is a separate mount and is encrypted (dm-crypt/LUKS, or a ZFS dataset
#   with encryption), which is FHA-AREQ6's "disk encryption under the data
#   directory, the WAL and the backup staging".
#
# A node can instead bootstrap a new cluster from a backup
# (`restore.fromBackup`): Patroni restores it with pgBackRest, to a point in
# time or to the end of the archive, and then runs the restore-barrier hook
# (`restore.barrierCommand`) before it takes the leader key. The routers send
# traffic only to the leader, so no hub reaches a restored database before the
# hook has succeeded, and a hook that fails keeps the node out of service
# (spec § 3, "Database restore is a special, dangerous case").
#
# Upstream documentation the settings follow:
# - Patroni: https://patroni.readthedocs.io/en/latest/yaml_configuration.html,
#   https://patroni.readthedocs.io/en/latest/replication_modes.html,
#   https://patroni.readthedocs.io/en/latest/replica_bootstrap.html
# - pgBackRest: https://pgbackrest.org/configuration.html,
#   https://pgbackrest.org/command.html#command-restore
# - PostgreSQL: https://www.postgresql.org/docs/17/auth-pg-hba-conf.html,
#   https://www.postgresql.org/docs/17/libpq-ssl.html

{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.agent-harbor.hub-database;

  pg = cfg.package;
  psql = "${pg}/bin/psql";
  socketDir = "/run/postgresql";

  # The other database nodes and this one, for pg_hba and the alert rules.
  allMembers = cfg.members;

  # `address/32` for an IPv4 address, `address/128` for IPv6. A host name has
  # no CIDR form: set `hbaAddress` for it explicitly.
  defaultHbaAddress = address: if lib.hasInfix ":" address then "${address}/128" else "${address}/32";

  memberType = lib.types.submodule (
    { config, ... }:
    {
      options = {
        address = lib.mkOption {
          type = lib.types.str;
          example = "10.0.0.11";
          description = ''
            The address the node is reached at, by its peers and by the
            routers. Its PostgreSQL and REST API certificate names it.
          '';
        };
        hbaAddress = lib.mkOption {
          type = lib.types.str;
          default = defaultHbaAddress config.address;
          defaultText = lib.literalExpression ''"<address>/32"'';
          example = "10.0.0.11/32";
          description = ''
            The `pg_hba` address the node's replication and rewind connections
            come from. The default is the address as a single-host CIDR; set
            it when `address` is a host name.
          '';
        };
      };
    }
  );

  me = allMembers.${cfg.name};

  # ---------------------------------------------------------------------------
  # pgBackRest
  # ---------------------------------------------------------------------------

  backupEnabled = cfg.backup.enable;
  stanza = cfg.backup.stanza;

  renderPgbackrestValue = v: if builtins.isBool v then (if v then "y" else "n") else toString v;

  pgbackrestConfig = pkgs.writeText "ah-hub-pgbackrest.conf" (
    ''
      [global]
    ''
    + lib.concatStrings (
      lib.mapAttrsToList (k: v: "repo1-${k}=${renderPgbackrestValue v}\n") cfg.backup.repository
    )
    + ''
      repo1-cipher-type=aes-256-cbc
      repo1-retention-full=${toString cfg.backup.retentionFull}
      repo1-retention-diff=${toString cfg.backup.retentionDiff}
      compress-type=zst
      start-fast=y
      archive-async=y
      spool-path=${cfg.volumes.stagingDir}/pgbackrest-spool
      lock-path=/run/ah-hub-pgbackrest
      log-path=/var/log/pgbackrest
      log-level-console=info
      log-level-file=detail
      process-max=${toString cfg.backup.processMax}

      [${stanza}]
      pg1-path=${cfg.volumes.dataDir}
      pg1-port=${toString cfg.port}
      pg1-socket-path=${socketDir}
      pg1-user=postgres
    ''
  );

  # Every pgBackRest invocation goes through this wrapper: the archive and
  # restore commands PostgreSQL runs, the backup and drill units, and the
  # operator. It hands pgBackRest the configuration and reads the secrets at
  # the moment of the call, so no secret is in the Nix store, in a unit's
  # environment or on a command line. pgBackRest reads `repo1-cipher-pass` and
  # the repository credentials from PGBACKREST_* variables
  # (https://pgbackrest.org/configuration.html#introduction).
  pgbackrestWrapper = pkgs.writeShellScriptBin "ah-hub-pgbackrest" ''
    set -eu
    export PGBACKREST_CONFIG=${pgbackrestConfig}
    PGBACKREST_REPO1_CIPHER_PASS="$(${pkgs.coreutils}/bin/cat ${lib.escapeShellArg cfg.backup.cipherPassFile})"
    export PGBACKREST_REPO1_CIPHER_PASS
    ${lib.optionalString (cfg.backup.environmentFile != null) ''
      set -a
      . ${lib.escapeShellArg cfg.backup.environmentFile}
      set +a
    ''}
    exec ${pkgs.pgbackrest}/bin/pgbackrest --stanza=${stanza} "$@"
  '';
  pgbackrestBin = "${pgbackrestWrapper}/bin/ah-hub-pgbackrest";

  # ---------------------------------------------------------------------------
  # Metrics for the alert rules (node_exporter's textfile collector)
  # ---------------------------------------------------------------------------

  metricsDir = cfg.monitoring.textfileDir;

  # writeMetric <file stem> <metric lines on stdin>: an atomic replace, so the
  # collector never reads half a file.
  metricsLib = ''
    write_metric() {
      ${pkgs.coreutils}/bin/install -d -m 0755 ${lib.escapeShellArg metricsDir}
      tmp="$(${pkgs.coreutils}/bin/mktemp ${lib.escapeShellArg metricsDir}/.$1.XXXXXX)"
      ${pkgs.coreutils}/bin/cat > "$tmp"
      ${pkgs.coreutils}/bin/chmod 0644 "$tmp"
      ${pkgs.coreutils}/bin/mv -f "$tmp" ${lib.escapeShellArg metricsDir}/"$1".prom
    }
  '';

  # Pasted inside double-quoted shell strings below, so its quotes are
  # escaped for the shell: the metric reads `{scope="<scope>"}`.
  scopeLabel = ''scope=\"${cfg.scope}\"'';

  # Whether this node is the primary: PostgreSQL answers and is not in
  # recovery. Prints `primary`, `replica` or `down`.
  # This node's role as Patroni sees it, from its REST API: `GET /primary`
  # answers 200 only on the leader, and `GET /replica` only on a running
  # replica (https://patroni.readthedocs.io/en/latest/rest_api.html#health-check-endpoints).
  # Not `pg_is_in_recovery()`: during a bootstrap PostgreSQL is up and out of
  # recovery before post_bootstrap has run, and a unit that took that for
  # "primary" raced post_bootstrap to create the hub's database, failing the
  # bootstrap. Patroni takes the leader key only after post_bootstrap.
  roleLib = ''
    node_role() {
      rest=https://${me.address}:${toString cfg.restApiPort}
      if ${pkgs.curl}/bin/curl -sf -o /dev/null --max-time 5 --cacert ${lib.escapeShellArg cfg.tls.caFile} "$rest/primary"; then
        echo primary
      elif ${pkgs.curl}/bin/curl -sf -o /dev/null --max-time 5 --cacert ${lib.escapeShellArg cfg.tls.caFile} "$rest/replica"; then
        echo replica
      else
        echo down
      fi
    }
  '';

  # ---------------------------------------------------------------------------
  # The hub's role and database
  # ---------------------------------------------------------------------------

  # A SQL string literal (single quotes doubled). lib.escapeShellArg is not
  # one: it leaves a "safe" string unquoted.
  sqlLiteral = s: "'" + lib.replaceStrings [ "'" ] [ "''" ] s + "'";
  sqlIdentifier = s: ''"'' + lib.replaceStrings [ ''"'' ] [ ''""'' ] s + ''"'';

  # Creates the hub's login role and database, or sets the role's password to
  # the delivered one. Idempotent. The password is read by psql itself (a
  # backtick in `\set`), so it never appears on a command line.
  ensureHubRole = pkgs.writeShellScript "ah-hub-db-ensure-hub-role" ''
    set -eu
    ${psql} -h ${socketDir} -p ${toString cfg.port} -U postgres -d postgres -X -v ON_ERROR_STOP=1 <<'SQL'
    \set hub_password `${pkgs.coreutils}/bin/cat ${lib.escapeShellArg cfg.hub.passwordFile}`
    SELECT format('CREATE ROLE %I LOGIN', ${sqlLiteral cfg.hub.user})
      WHERE NOT EXISTS (SELECT FROM pg_roles WHERE rolname = ${sqlLiteral cfg.hub.user})\gexec
    ALTER ROLE ${sqlIdentifier cfg.hub.user} WITH LOGIN PASSWORD :'hub_password';
    SELECT format('CREATE DATABASE %I OWNER %I', ${sqlLiteral cfg.hub.database}, ${sqlLiteral cfg.hub.user})
      WHERE NOT EXISTS (SELECT FROM pg_database WHERE datname = ${sqlLiteral cfg.hub.database})\gexec
    SQL
  '';

  # ---------------------------------------------------------------------------
  # Restore from a backup (a new cluster bootstrapped by pgBackRest)
  # ---------------------------------------------------------------------------

  restoreCfg = cfg.restore.fromBackup;
  restoreStateDir = "/run/patroni";

  # Patroni calls the bootstrap command with `--scope=<scope>` and
  # `--datadir=<dir>` (https://patroni.readthedocs.io/en/latest/replica_bootstrap.html#bootstrap).
  # pgBackRest restores the files and writes the recovery target into
  # postgresql.auto.conf with recovery.signal; Patroni keeps them
  # (`keep_existing_recovery_conf`) and starts PostgreSQL, which recovers to the
  # target and promotes. The target is read here, at restore time, from
  # `targetTimeFile` when it is set (an operator picks the point in time during
  # the incident), else from `targetTime`, else the end of the archive. The
  # resolved horizon is left for `post_bootstrap`, which hands it to the
  # barrier hook.
  restoreBootstrap = pkgs.writeShellScript "ah-hub-db-restore-bootstrap" ''
    set -eu
    datadir=""
    for arg in "$@"; do
      case "$arg" in
        --datadir=*) datadir="''${arg#--datadir=}" ;;
      esac
    done
    if [ -z "$datadir" ]; then
      echo "ah-hub-db-restore-bootstrap: Patroni passed no --datadir" >&2
      exit 2
    fi
    target=${lib.escapeShellArg (if restoreCfg.targetTime == null then "" else restoreCfg.targetTime)}
    ${lib.optionalString (restoreCfg.targetTimeFile != null) ''
      if [ ! -s ${lib.escapeShellArg restoreCfg.targetTimeFile} ]; then
        echo "ah-hub-db-restore-bootstrap: ${restoreCfg.targetTimeFile} is missing or empty; refusing to guess a recovery target" >&2
        exit 2
      fi
      target="$(${pkgs.coreutils}/bin/head -n1 ${lib.escapeShellArg restoreCfg.targetTimeFile})"
    ''}
    # The WAL directory must exist and be empty: a leftover from an earlier
    # attempt would mix two timelines, and after a failed attempt Patroni has
    # renamed it aside (`<walDir>.failed`), so it may not exist at all.
    ${pkgs.coreutils}/bin/install -d -m 0700 ${lib.escapeShellArg cfg.volumes.walDir}
    ${pkgs.findutils}/bin/find ${lib.escapeShellArg cfg.volumes.walDir} -mindepth 1 -delete
    if [ -n "$target" ]; then
      horizon="$target"
      set -- --type=time --target="$target" --target-action=promote --target-timeline=latest
    else
      horizon=latest
      set -- --type=default --target-action=promote --target-timeline=latest
    fi
    ${pgbackrestBin} --pg1-path="$datadir" \
      --link-map=pg_wal=${lib.escapeShellArg cfg.volumes.walDir} \
      --recovery-option=restore_command='${pgbackrestBin} archive-get %f "%p"' \
      "$@" restore
    printf '%s\n' "$horizon" > ${restoreStateDir}/ah-restore-horizon
  '';

  # The recovery settings pgBackRest wrote into postgresql.auto.conf outlive
  # the restore and would stop this node at the same target if it ever became
  # a standby; `post_bootstrap` removes them once the cluster is promoted.
  resetRecoverySql = ''
    ALTER SYSTEM RESET restore_command;
    ALTER SYSTEM RESET recovery_target_time;
    ALTER SYSTEM RESET recovery_target_action;
    ALTER SYSTEM RESET recovery_target_timeline;
    SELECT pg_reload_conf();
  '';

  # Patroni runs `post_bootstrap` once the new cluster is up and promoted, and
  # takes the leader key only if it exits 0; on failure it discards the
  # cluster and the initialize key (Patroni's `Bootstrap.post_bootstrap`). Only
  # the leader is routed to, so this is the point that keeps every hub away
  # from a restored database until the restore barrier is raised.
  postBootstrap = pkgs.writeShellScript "ah-hub-db-post-bootstrap" (
    if restoreCfg.enable then
      ''
        set -eu
        restore_id="$(${pkgs.coreutils}/bin/cat /proc/sys/kernel/random/uuid)"
        horizon="$(${pkgs.coreutils}/bin/cat ${restoreStateDir}/ah-restore-horizon)"
        ${psql} -h ${socketDir} -p ${toString cfg.port} -U postgres -d postgres -X -v ON_ERROR_STOP=1 <<'SQL'
        ${resetRecoverySql}
        SQL
        echo "ah-hub-db: restored cluster ${cfg.scope} to $horizon; raising the restore barrier (restore_id $restore_id)" >&2
        export PGHOST=${socketDir} PGPORT=${toString cfg.port} PGUSER=postgres PGDATABASE=${lib.escapeShellArg cfg.hub.database}
        # The URL logs in as postgres (peer authentication on the socket) and
        # acts as the hub's role (`-c role=…`, percent-encoded), so the hub's
        # migrations, which `raise` applies first, create objects the hub owns.
        export AH_HUB_POSTGRES_URL=${lib.escapeShellArg "postgresql:///${lib.escapeURL cfg.hub.database}?host=${socketDir}&port=${toString cfg.port}&user=postgres&options=-c%20role%3D${lib.escapeURL cfg.hub.user}"}
        export AH_RESTORE_ID="$restore_id" AH_RESTORE_HORIZON="$horizon"
        export PATH=${lib.makeBinPath (restoreCfg.barrierPackages ++ [ pkgs.coreutils ])}:$PATH
        # Fail closed: any non-zero exit, including "command not found" while
        # the product has no implementation, keeps the node out of service.
        ${restoreCfg.barrierCommand} --restore-id "$restore_id" --horizon "$horizon"
      ''
    else
      ''
        set -eu
        ${ensureHubRole}
      ''
  );

  # ---------------------------------------------------------------------------
  # Patroni
  # ---------------------------------------------------------------------------

  tlsParams = {
    ssl = "on";
    ssl_cert_file = cfg.tls.certFile;
    ssl_key_file = cfg.tls.keyFile;
    ssl_ca_file = cfg.tls.caFile;
    ssl_min_protocol_version = "TLSv1.2";
  };

  # `hostssl` only: a plain TCP connection matches no line, and the final
  # `hostnossl ... reject` makes the refusal explicit in the server log.
  pgHba = [
    "local all postgres peer"
    "local replication postgres peer"
  ]
  ++ lib.concatLists (
    lib.mapAttrsToList (_: m: [
      "hostssl replication ${cfg.replicationUser} ${m.hbaAddress} scram-sha-256"
      "hostssl postgres ${cfg.rewindUser} ${m.hbaAddress} scram-sha-256"
    ]) allMembers
  )
  ++ map (
    net: "hostssl ${cfg.hub.database} ${cfg.hub.user} ${net} scram-sha-256"
  ) cfg.hub.clientNetworks
  ++ [
    "hostnossl all all 0.0.0.0/0 reject"
    "hostnossl all all ::/0 reject"
  ];

  peerTls = {
    sslmode = "verify-full";
    sslrootcert = cfg.tls.caFile;
  };

  patroniSettings = {
    restapi = {
      certfile = cfg.tls.certFile;
      keyfile = cfg.tls.keyFile;
      cafile = cfg.tls.caFile;
      # Unsafe endpoints (switchover, restart, reinitialize) need the
      # credentials, which reach Patroni as PATRONI_RESTAPI_USERNAME and
      # PATRONI_RESTAPI_PASSWORD (environmentFiles below); the health checks
      # the routers poll do not. Neither is in this file: patronictl reads it
      # too, and fails to load a username without its password.
    };
    # Used by patronictl and by Patroni itself for the REST calls it makes to
    # the other members.
    ctl = {
      cacert = cfg.tls.caFile;
    };
    etcd3 = {
      hosts = cfg.etcd.endpoints;
      protocol = "https";
      cacert = cfg.etcd.tls.caFile;
      cert = cfg.etcd.tls.certFile;
      key = cfg.etcd.tls.keyFile;
    };
    bootstrap = {
      dcs = {
        inherit (cfg.timing) ttl;
        loop_wait = cfg.timing.loopWait;
        retry_timeout = cfg.timing.retryTimeout;
        maximum_lag_on_failover = 1048576;
        # FHA-AREQ2: synchronous while the standby is connected, asynchronous
        # while it is not. Only a synchronous standby is promoted.
        synchronous_mode = true;
        synchronous_mode_strict = false;
        postgresql = {
          use_pg_rewind = true;
          use_slots = true;
          parameters = {
            wal_level = "replica";
            wal_log_hints = "on";
            hot_standby = "on";
            hot_standby_feedback = "on";
            max_wal_senders = 10;
            max_replication_slots = 10;
            password_encryption = "scram-sha-256";
          }
          // cfg.parameters;
        };
      };
      initdb = [
        { encoding = "UTF8"; }
        { locale = "C.UTF-8"; }
        "data-checksums"
        { waldir = cfg.volumes.walDir; }
      ];
      post_bootstrap = "${postBootstrap}";
    }
    // lib.optionalAttrs restoreCfg.enable {
      method = "pgbackrest";
      pgbackrest = {
        command = "${restoreBootstrap}";
        keep_existing_recovery_conf = true;
        no_params = false;
      };
    };
    postgresql = {
      use_unix_socket = true;
      authentication = {
        superuser.username = "postgres";
        replication = {
          username = cfg.replicationUser;
        }
        // peerTls;
        rewind = {
          username = cfg.rewindUser;
        }
        // peerTls;
      };
      parameters = {
        unix_socket_directories = socketDir;
      }
      // tlsParams
      // lib.optionalAttrs backupEnabled {
        archive_mode = "on";
        archive_command = "${pgbackrestBin} archive-push %p";
        archive_timeout = cfg.backup.archiveTimeout;
      };
      pg_hba = pgHba;
      # A standby that falls behind its primary's retained WAL catches up from
      # the archive.
      recovery_conf = lib.optionalAttrs backupEnabled {
        restore_command = "${pgbackrestBin} archive-get %f \"%p\"";
      };
      basebackup = [
        { waldir = cfg.volumes.walDir; }
        { checkpoint = "fast"; }
      ];
    };
  };

  # ---------------------------------------------------------------------------
  # The volume check
  # ---------------------------------------------------------------------------

  # ah-hub-db-check-volumes [--require-mounts] [--require-encrypted] <dir>...:
  # for each directory, the nearest existing ancestor must be on a file system
  # other than the root one (a separate mount), and that file system must be
  # encrypted: a dm-crypt device somewhere under its source (LUKS), or a ZFS
  # dataset whose `encryption` is not `off`. A standalone package, so the VM
  # tests can run it against an unencrypted path and see it refuse.
  checkVolumes = pkgs.writeShellApplication {
    name = "ah-hub-db-check-volumes";
    runtimeInputs = [
      pkgs.util-linux
      pkgs.coreutils
      pkgs.gnugrep
    ]
    ++ lib.optional (config.boot.supportedFilesystems.zfs or false) config.boot.zfs.package;
    text = ''
      require_mounts=0
      require_encrypted=0
      status=0
      while [ $# -gt 0 ]; do
        case "$1" in
          --require-mounts) require_mounts=1; shift ;;
          --require-encrypted) require_encrypted=1; shift ;;
          *) break ;;
        esac
      done
      for dir in "$@"; do
        probe="$dir"
        while [ ! -e "$probe" ]; do probe="$(dirname "$probe")"; done
        target="$(findmnt -n -o TARGET --target "$probe")"
        source="$(findmnt -n -o SOURCE --target "$probe")"
        fstype="$(findmnt -n -o FSTYPE --target "$probe")"
        if [ "$require_mounts" = 1 ] && [ "$target" = / ]; then
          echo "ah-hub-db: $dir is on the root file system; the deployment must mount a separate volume for it" >&2
          status=1
          continue
        fi
        if [ "$require_encrypted" = 1 ]; then
          encrypted=0
          if [ "$fstype" = zfs ]; then
            if command -v zfs >/dev/null; then
              enc="$(zfs get -H -o value encryption "$source" 2>/dev/null || echo off)"
              [ "$enc" != off ] && [ -n "$enc" ] && encrypted=1
            fi
          elif [ -b "$source" ]; then
            if lsblk -s -n -o TYPE "$source" | grep -qx crypt; then encrypted=1; fi
          fi
          if [ "$encrypted" != 1 ]; then
            echo "ah-hub-db: $dir is on $source ($fstype, mounted at $target), which is not encrypted (FHA-AREQ6 requires dm-crypt/LUKS or an encrypted ZFS dataset)" >&2
            status=1
            continue
          fi
        fi
        echo "ah-hub-db: $dir: $source ($fstype) at $target: ok"
      done
      exit "$status"
    '';
  };

  # The parents of the data and WAL directories, which postgres must own
  # (see ah-hub-db-volumes).
  ownedParents = lib.unique [
    (builtins.dirOf cfg.volumes.dataDir)
    (builtins.dirOf cfg.volumes.walDir)
  ];
  sharedSystemDirs = [
    "/"
    "/var"
    "/var/lib"
    "/srv"
    "/mnt"
    "/data"
    "/home"
  ];

  volumeDirs = [
    cfg.volumes.dataDir
    cfg.volumes.walDir
    cfg.volumes.stagingDir
  ];

  # ---------------------------------------------------------------------------
  # Backup, metrics and restore drill units
  # ---------------------------------------------------------------------------

  backupUnit = type: {
    description = "Hub database: pgBackRest ${type} backup (primary only)";
    after = [ "patroni.service" ];
    path = [ pkgs.coreutils ];
    serviceConfig = {
      Type = "oneshot";
      User = "postgres";
      Group = "postgres";
    };
    script = ''
      set -eu
      ${roleLib}
      ${metricsLib}
      role="$(node_role)"
      if [ "$role" != primary ]; then
        echo "ah-hub-db: this node is $role, not the primary; the primary takes the backup"
        exit 0
      fi
      # Idempotent, and the first backup's precondition.
      ${pgbackrestBin} stanza-create
      ${pgbackrestBin} --type=${type} backup
      printf '%s\n' \
        '# HELP ah_hub_db_backup_last_success_timestamp_seconds When the last backup of this type completed.' \
        '# TYPE ah_hub_db_backup_last_success_timestamp_seconds gauge' \
        "ah_hub_db_backup_last_success_timestamp_seconds{${scopeLabel},type=\"${type}\"} $(date +%s)" \
        | write_metric backup-${type}
    '';
  };

  backupTimer = schedule: {
    wantedBy = [ "timers.target" ];
    timerConfig = {
      OnCalendar = schedule;
      Persistent = true;
      RandomizedDelaySec = "5m";
    };
  };

  # The WAL archive's health, which no backup unit sees: pg_stat_archiver on
  # the primary, every minute.
  archiveMetrics = pkgs.writeShellScript "ah-hub-db-archive-metrics" ''
    set -eu
    ${roleLib}
    ${metricsLib}
    [ "$(node_role)" = primary ] || exit 0
    row="$(${psql} -h ${socketDir} -p ${toString cfg.port} -U postgres -d postgres -XAtF ' ' -c \
      "SELECT archived_count, failed_count, coalesce(extract(epoch FROM last_archived_time)::bigint, 0), coalesce(extract(epoch FROM last_failed_time)::bigint, 0) FROM pg_stat_archiver")"
    set -- $row
    printf '%s\n' \
      '# HELP ah_hub_db_wal_archived_total WAL segments archived since the statistics reset.' \
      '# TYPE ah_hub_db_wal_archived_total counter' \
      "ah_hub_db_wal_archived_total{${scopeLabel}} $1" \
      '# HELP ah_hub_db_wal_archive_failed_total Failed WAL archive attempts since the statistics reset.' \
      '# TYPE ah_hub_db_wal_archive_failed_total counter' \
      "ah_hub_db_wal_archive_failed_total{${scopeLabel}} $2" \
      '# HELP ah_hub_db_wal_last_archived_timestamp_seconds When the last WAL segment was archived.' \
      '# TYPE ah_hub_db_wal_last_archived_timestamp_seconds gauge' \
      "ah_hub_db_wal_last_archived_timestamp_seconds{${scopeLabel}} $3" \
      '# HELP ah_hub_db_wal_last_failed_timestamp_seconds When the last WAL archive attempt failed.' \
      '# TYPE ah_hub_db_wal_last_failed_timestamp_seconds gauge' \
      "ah_hub_db_wal_last_failed_timestamp_seconds{${scopeLabel}} $4" \
      | write_metric wal-archive
  '';

  drillDir = "${cfg.volumes.stagingDir}/restore-drill";
  drillPort = 55432;
  drillHba = pkgs.writeText "ah-hub-db-drill-hba.conf" ''
    local all postgres peer
  '';

  # The restore drill: restore the latest backup and its WAL into a scratch
  # directory on the staging volume, start it on a private socket (no TCP, no
  # archiving, no TLS), wait for recovery to finish, run the check query, and
  # discard it. Its result is a metric, so a drill that has not succeeded for
  # a while alerts.
  restoreDrill = pkgs.writeShellScript "ah-hub-db-restore-drill" ''
    set -eu
    ${roleLib}
    ${metricsLib}
    role="$(node_role)"
    ${lib.optionalString (cfg.restoreDrill.runOn == "replica") ''
      if [ "$role" != replica ]; then
        echo "ah-hub-db: this node is $role; the restore drill runs on a replica"
        exit 0
      fi
    ''}
    started="$(date +%s)"
    report() {
      printf '%s\n' \
        '# HELP ah_hub_db_restore_drill_last_run_ok Whether the last restore drill succeeded (1) or failed (0).' \
        '# TYPE ah_hub_db_restore_drill_last_run_ok gauge' \
        "ah_hub_db_restore_drill_last_run_ok{${scopeLabel}} $1" \
        '# HELP ah_hub_db_restore_drill_last_run_timestamp_seconds When the last restore drill finished.' \
        '# TYPE ah_hub_db_restore_drill_last_run_timestamp_seconds gauge' \
        "ah_hub_db_restore_drill_last_run_timestamp_seconds{${scopeLabel}} $(date +%s)" \
        '# HELP ah_hub_db_restore_drill_duration_seconds How long the last restore drill took.' \
        '# TYPE ah_hub_db_restore_drill_duration_seconds gauge' \
        "ah_hub_db_restore_drill_duration_seconds{${scopeLabel}} $(( $(date +%s) - started ))" \
        | write_metric restore-drill-run
      if [ "$1" = 1 ]; then
        printf '%s\n' \
          '# HELP ah_hub_db_restore_drill_last_success_timestamp_seconds When a restore drill last succeeded.' \
          '# TYPE ah_hub_db_restore_drill_last_success_timestamp_seconds gauge' \
          "ah_hub_db_restore_drill_last_success_timestamp_seconds{${scopeLabel}} $(date +%s)" \
          | write_metric restore-drill-success
      fi
    }
    cleanup() {
      ${pg}/bin/pg_ctl -D ${drillDir}/data -m immediate stop >/dev/null 2>&1 || true
      rm -rf ${drillDir}
    }
    fail() {
      echo "ah-hub-db: restore drill failed: $1" >&2
      report 0
      cleanup
      exit 1
    }
    trap 'fail "interrupted"' INT TERM
    cleanup
    install -d -m 0700 ${drillDir} ${drillDir}/data ${drillDir}/run
    # `--archive-mode=off`: the scratch copy must never push WAL into the
    # cluster's repository.
    ${pgbackrestBin} --pg1-path=${drillDir}/data --archive-mode=off --type=default \
      --recovery-option=restore_command='${pgbackrestBin} --pg1-path=${drillDir}/data archive-get %f "%p"' \
      restore || fail "pgbackrest restore"
    # pgBackRest restores links as plain directories unless told otherwise;
    # a pg_wal link here would point into the live cluster's WAL directory.
    if [ -L ${drillDir}/data/pg_wal ]; then
      fail "pg_wal was restored as a link to $(readlink ${drillDir}/data/pg_wal); refusing to start the copy"
    fi
    rm -f ${drillDir}/data/standby.signal
    ${pg}/bin/pg_ctl -D ${drillDir}/data -l ${drillDir}/postgres.log -w -t ${toString cfg.restoreDrill.timeoutSeconds} \
      -o "-c listen_addresses= -c port=${toString drillPort} -c unix_socket_directories=${drillDir}/run -c ssl=off -c hba_file=${drillHba} -c archive_mode=off -c synchronous_standby_names= -c hot_standby=on -c cluster_name=ah-hub-db-restore-drill" \
      start || { cat ${drillDir}/postgres.log >&2 || true; fail "the restored cluster did not start"; }
    deadline=$(( $(date +%s) + ${toString cfg.restoreDrill.timeoutSeconds} ))
    until [ "$(${psql} -h ${drillDir}/run -p ${toString drillPort} -U postgres -d postgres -XAtc 'SELECT pg_is_in_recovery()' 2>/dev/null || true)" = f ]; do
      [ "$(date +%s)" -lt "$deadline" ] || fail "recovery did not finish in ${toString cfg.restoreDrill.timeoutSeconds} s"
      sleep 2
    done
    out="$(${psql} -h ${drillDir}/run -p ${toString drillPort} -U postgres -d postgres -XAt -v ON_ERROR_STOP=1 -c ${lib.escapeShellArg cfg.restoreDrill.checkSql})" \
      || fail "the check query failed"
    if [ "$out" != ${lib.escapeShellArg cfg.restoreDrill.expectedResult} ]; then
      fail "the check query returned '$out', expected '${cfg.restoreDrill.expectedResult}'"
    fi
    trap - INT TERM
    cleanup
    report 1
    echo "ah-hub-db: restore drill succeeded in $(( $(date +%s) - started )) s"
  '';

  alertRules = import ./hub-database/alert-rules.nix {
    inherit lib pkgs;
    inherit (cfg) scope;
    members = builtins.length (builtins.attrNames cfg.members);
    volumeMountpoints = cfg.monitoring.volumeMountpoints;
    inherit (cfg.monitoring) thresholds;
  };
in
{
  options.services.agent-harbor.hub-database = {
    enable = lib.mkEnableOption "a node of the hub's PostgreSQL pair (Patroni, pgBackRest)";

    package = lib.mkOption {
      type = lib.types.package;
      default = pkgs.postgresql_17;
      defaultText = lib.literalExpression "pkgs.postgresql_17";
      description = "The PostgreSQL server. Every node of a cluster must run the same major version.";
    };

    scope = lib.mkOption {
      type = lib.types.str;
      default = "agent-harbor-hub";
      description = ''
        The Patroni cluster name (its key in etcd). A cluster restored from a
        backup next to the old one takes a new scope.
      '';
    };

    name = lib.mkOption {
      type = lib.types.str;
      example = "db-a";
      description = "This node's name in the cluster. It must be a key of `members`.";
    };

    members = lib.mkOption {
      type = lib.types.attrsOf memberType;
      example = lib.literalExpression ''
        {
          db-a.address = "10.0.0.11";
          db-b.address = "10.0.0.12";
        }
      '';
      description = ''
        Every database node of the cluster, this one included. Their addresses
        are allowed to replicate and to rewind; nothing else is.
      '';
    };

    port = lib.mkOption {
      type = lib.types.port;
      default = 5432;
      description = "The PostgreSQL port, on `members.<name>.address`.";
    };

    restApiPort = lib.mkOption {
      type = lib.types.port;
      default = 8008;
      description = "Patroni's REST API port (TLS). The routers poll `GET /primary` here.";
    };

    replicationUser = lib.mkOption {
      type = lib.types.str;
      default = "replicator";
      description = "The role the standby streams WAL as.";
    };

    rewindUser = lib.mkOption {
      type = lib.types.str;
      default = "rewind";
      description = "The role `pg_rewind` connects as, when a former primary rejoins.";
    };

    secrets = {
      replicationPasswordFile = lib.mkOption {
        type = lib.types.path;
        description = "The replication role's password, readable by `postgres`. The same on every node.";
      };
      rewindPasswordFile = lib.mkOption {
        type = lib.types.path;
        description = "The rewind role's password, readable by `postgres`. The same on every node.";
      };
      restApiPasswordFile = lib.mkOption {
        type = lib.types.path;
        description = ''
          The password of Patroni's REST API user `patroni`, which the unsafe
          endpoints (switchover, restart, reinitialize) require. Readable by
          `postgres`.
        '';
      };
    };

    tls = {
      caFile = lib.mkOption {
        type = lib.types.path;
        description = ''
          The CA that signed every node's certificate. Clients verify the
          server against it (`sslmode=verify-full`), and so do the nodes when
          they connect to each other.
        '';
      };
      certFile = lib.mkOption {
        type = lib.types.path;
        description = ''
          This node's certificate, for PostgreSQL and for the REST API. Its
          subject alternative names include the node's address and the name
          the hubs connect to through their router (the router module's
          `serviceName`).
        '';
      };
      keyFile = lib.mkOption {
        type = lib.types.path;
        description = "This node's private key, owned by `postgres`, mode 0600. Delivered by the deployment.";
      };
    };

    etcd = {
      endpoints = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        example = [
          "db-a.example.internal:2379"
          "db-b.example.internal:2379"
          "witness.example.internal:2379"
        ];
        description = "The etcd members' client endpoints, `host:port` (TLS).";
      };
      tls = {
        caFile = lib.mkOption {
          type = lib.types.path;
          description = "The CA of the etcd members' certificates.";
        };
        certFile = lib.mkOption {
          type = lib.types.path;
          description = "Patroni's etcd client certificate.";
        };
        keyFile = lib.mkOption {
          type = lib.types.path;
          description = "Patroni's etcd client key, readable by `postgres`.";
        };
      };
    };

    timing = {
      ttl = lib.mkOption {
        type = lib.types.ints.positive;
        default = 20;
        description = ''
          The leader key's time to live in seconds. A primary that stops
          renewing it is replaced after at most this long, which with the
          defaults keeps a failover within FHA-AREQ2's 30 s. Patroni requires
          `loopWait + 2 * retryTimeout <= ttl`. Like the other `bootstrap.dcs`
          settings, it applies when the cluster is created; change a running
          cluster with `patronictl edit-config`.
        '';
      };
      loopWait = lib.mkOption {
        type = lib.types.ints.positive;
        default = 5;
        description = "Seconds between Patroni's HA loop iterations.";
      };
      retryTimeout = lib.mkOption {
        type = lib.types.ints.positive;
        default = 5;
        description = "Seconds Patroni retries etcd and PostgreSQL before it demotes.";
      };
    };

    parameters = lib.mkOption {
      type = lib.types.attrsOf (
        lib.types.oneOf [
          lib.types.str
          lib.types.int
          lib.types.bool
        ]
      );
      default = {
        max_connections = 200;
      };
      example = {
        max_connections = 400;
        shared_buffers = "8GB";
        effective_cache_size = "24GB";
      };
      description = ''
        PostgreSQL parameters for the whole cluster (Patroni's
        `bootstrap.dcs.postgresql.parameters`, applied when the cluster is
        created). Size them for the hosts.
      '';
    };

    hub = {
      database = lib.mkOption {
        type = lib.types.str;
        default = "agent_harbor";
        description = "The hub's database, created with the cluster.";
      };
      user = lib.mkOption {
        type = lib.types.str;
        default = "agent_harbor";
        description = "The hub's login role, owner of its database.";
      };
      passwordFile = lib.mkOption {
        type = lib.types.path;
        description = ''
          The hub role's password, readable by `postgres`. The hubs hold the
          same password. `ah-hub-db-hub-role.service` sets it on the primary at
          every boot, so a rotated file takes effect on the next start.
        '';
      };
      clientNetworks = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        example = [
          "10.0.1.21/32"
          "10.0.1.22/32"
        ];
        description = ''
          The addresses the hub replicas connect from (CIDRs). Each gets one
          `hostssl` line for the hub's database and role; no other network may
          connect.
        '';
      };
    };

    volumes = {
      dataDir = lib.mkOption {
        type = lib.types.str;
        default = "/var/lib/ah-hub-db/data/${pg.psqlSchema}";
        defaultText = lib.literalExpression ''"/var/lib/ah-hub-db/data/''${package.psqlSchema}"'';
        description = "The PostgreSQL data directory.";
      };
      walDir = lib.mkOption {
        type = lib.types.str;
        default = "/var/lib/ah-hub-db/wal/${pg.psqlSchema}";
        defaultText = lib.literalExpression ''"/var/lib/ah-hub-db/wal/''${package.psqlSchema}"'';
        description = "The WAL directory (`initdb --waldir`); `pg_wal` links here.";
      };
      stagingDir = lib.mkOption {
        type = lib.types.str;
        default = "/var/lib/ah-hub-db/staging";
        description = ''
          Backup staging: pgBackRest's asynchronous archive spool and the
          restore drill's scratch copy, which holds a full copy of the
          database while the drill runs.
        '';
      };
      requireMounts = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = ''
          Refuse to start Patroni unless each of the three directories is on a
          file system other than the root one. The deployment mounts the
          volumes; the units wait for them (`RequiresMountsFor=`).
        '';
      };
      requireEncrypted = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = ''
          Refuse to start Patroni unless each of the three directories is on an
          encrypted volume: dm-crypt (LUKS) under its block device, or an
          encrypted ZFS dataset (FHA-AREQ6). Turn it off only where the disks
          are protected another way, and record why.
        '';
      };
    };

    backup = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = ''
          Continuous WAL archiving and scheduled backups with pgBackRest
          (FHA-AREQ12). Without them there is no point-in-time recovery.
        '';
      };
      stanza = lib.mkOption {
        type = lib.types.str;
        default = "hub";
        description = "The pgBackRest stanza.";
      };
      repository = lib.mkOption {
        type = lib.types.attrsOf (
          lib.types.oneOf [
            lib.types.str
            lib.types.int
            lib.types.bool
          ]
        );
        example = {
          type = "sftp";
          path = "/backups/hub";
          sftp-host = "backup.example.internal";
          sftp-host-user = "pgbackrest";
          sftp-private-key-file = "/run/secrets/hub-db/backup-ssh-key";
          sftp-host-key-hash-type = "sha256";
          sftp-host-fingerprint = "<the host key's sha256 fingerprint>";
        };
        description = ''
          The off-host repository: pgBackRest's `repo1-*` options without the
          `repo1-` prefix (https://pgbackrest.org/configuration.html#section-repository).
          Every node of the cluster names the same repository. Credentials go
          in `environmentFile`, not here. The repository is always encrypted
          (`repo1-cipher-type=aes-256-cbc`).
        '';
      };
      cipherPassFile = lib.mkOption {
        type = lib.types.path;
        description = ''
          The repository encryption passphrase, readable by `postgres`. It is
          separate from the volume keys, so the backup host holds only
          ciphertext. Keep a copy off the database hosts: without it no backup
          restores.
        '';
      };
      environmentFile = lib.mkOption {
        type = lib.types.nullOr lib.types.path;
        default = null;
        example = "/run/secrets/hub-db/pgbackrest.env";
        description = ''
          `PGBACKREST_*` variables with the repository's credentials (for
          example `PGBACKREST_REPO1_S3_KEY` and `PGBACKREST_REPO1_S3_KEY_SECRET`),
          sourced by every pgBackRest call. Readable by `postgres`.
        '';
      };
      retentionFull = lib.mkOption {
        type = lib.types.ints.positive;
        default = 4;
        description = "Full backups kept; the WAL needed by the oldest is kept with it.";
      };
      retentionDiff = lib.mkOption {
        type = lib.types.ints.positive;
        default = 7;
        description = "Differential backups kept.";
      };
      processMax = lib.mkOption {
        type = lib.types.ints.positive;
        default = 2;
        description = "pgBackRest's parallel processes for backup, restore and asynchronous archiving.";
      };
      archiveTimeout = lib.mkOption {
        type = lib.types.str;
        default = "60s";
        description = ''
          PostgreSQL's `archive_timeout`: a quiet database still archives a
          segment this often, which bounds how much a point-in-time recovery
          can lose to this long.
        '';
      };
      schedule = {
        full = lib.mkOption {
          type = lib.types.str;
          default = "Sun 02:00";
          description = "When the full backup runs (systemd calendar).";
        };
        differential = lib.mkOption {
          type = lib.types.str;
          default = "Mon..Sat 02:00";
          description = "When the differential backup runs.";
        };
        incremental = lib.mkOption {
          type = lib.types.str;
          default = "*-*-* 08,14,20:00";
          description = "When the incremental backups run.";
        };
      };
    };

    restoreDrill = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = cfg.backup.enable;
        defaultText = lib.literalExpression "backup.enable";
        description = ''
          A scheduled restore of the latest backup into a scratch directory,
          to prove the backups restore. Its result is the
          `ah_hub_db_restore_drill_*` metrics, which the alert rules watch.
        '';
      };
      schedule = lib.mkOption {
        type = lib.types.str;
        default = "monthly";
        description = "When the drill runs (systemd calendar).";
      };
      runOn = lib.mkOption {
        type = lib.types.enum [
          "replica"
          "any"
        ];
        default = "replica";
        description = ''
          `replica` keeps the drill's I/O off the primary: the unit exits at
          once on the primary. `any` runs it wherever the timer fires (a
          single-node cluster).
        '';
      };
      checkSql = lib.mkOption {
        type = lib.types.str;
        default = "SELECT count(*) FROM pg_database WHERE datname = '${cfg.hub.database}'";
        defaultText = lib.literalExpression ''"SELECT count(*) FROM pg_database WHERE datname = '<hub.database>'"'';
        description = "The query the drill runs on the restored copy, as `postgres`.";
      };
      expectedResult = lib.mkOption {
        type = lib.types.str;
        default = "1";
        description = "The output the check query must print.";
      };
      timeoutSeconds = lib.mkOption {
        type = lib.types.ints.positive;
        default = 7200;
        description = "How long the restored copy may take to start and finish recovery.";
      };
    };

    restore.fromBackup = {
      enable = lib.mkEnableOption ''
        bootstrapping a new cluster from the pgBackRest repository instead of
        `initdb`. Enable it on one node of a cluster with a new `scope` (or an
        emptied etcd namespace); the other nodes then join as replicas. It is
        the restore procedure, not a setting to leave on: the option only acts
        when the scope has no cluster yet
      '';
      targetTime = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "2026-12-01 10:15:00+00";
        description = ''
          The point in time to recover to (`recovery_target_time`), or null for
          the end of the archive (unless `targetTimeFile` is set).
        '';
      };
      targetTimeFile = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "/run/ah-hub-db-restore/target-time";
        description = ''
          A file whose first line is the point in time to recover to, read
          when the restore runs; it takes precedence over `targetTime`. The
          restore refuses to start while the file is missing or empty, so a
          forgotten target never becomes "the end of the archive".
        '';
      };
      barrierCommand = lib.mkOption {
        type = lib.types.str;
        default = "ah server restore-barrier raise";
        description = ''
          The restore-barrier hook. It runs on the restored, promoted database
          before the node takes the leader key, so before any router sends a
          hub to it, and the node stays out of service unless it exits 0. It is
          called as
          `<barrierCommand> --restore-id <uuid> --horizon <targetTime|latest>`
          with `PGHOST`, `PGPORT`, `PGUSER=postgres`, `PGDATABASE` (the hub's
          database), `AH_HUB_POSTGRES_URL`, `AH_RESTORE_ID` and
          `AH_RESTORE_HORIZON` set.

          `AH_HUB_POSTGRES_URL` logs in as postgres but acts as the hub's role
          (`hub.user`, through `options=-c role=…`), so whatever the hook
          creates, such as the tables of the hub migrations the default
          command applies first, is owned by the hub. The `PG*` variables stay
          a plain superuser connection: a custom hook that creates objects
          with psql must `SET ROLE` to the hub's role itself, or they end up
          owned by postgres and the hub cannot use them.

          The default names the product command that writes the restore row
          of specs/Durable-Execution-State-and-HA.md § 3 (Durable-HA M20); put
          the `ah` package in `barrierPackages` for it. Without it the call
          fails, and so does the restore: the barrier fails closed.
        '';
      };
      barrierPackages = lib.mkOption {
        type = lib.types.listOf lib.types.package;
        default = [ ];
        example = lib.literalExpression "[ pkgs.ah ]";
        description = "Packages put on the hook's PATH (the `ah` package, for the default command).";
      };
    };

    monitoring = {
      textfileDir = lib.mkOption {
        type = lib.types.str;
        default = "/var/lib/ah-hub-db/metrics";
        description = ''
          Where the backup, WAL archive and restore drill units write their
          metrics, for node_exporter's textfile collector. When
          `services.prometheus.exporters.node` is enabled on the host, the
          module points its collector here.
        '';
      };
      volumeMountpoints = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ "/var/lib/ah-hub-db" ];
        description = "The mount points of the database volumes, for the volume-use alert.";
      };
      thresholds = lib.mkOption {
        type = lib.types.attrsOf lib.types.anything;
        default = { };
        example = {
          replicationLagBytes = 67108864;
          backupMaxAgeHours = 30;
        };
        description = ''
          Overrides for the alert thresholds; the defaults and their meaning
          are in `nix/nixos-modules/hub-database/alert-rules.nix`.
        '';
      };
      rulesFile = lib.mkOption {
        type = lib.types.path;
        readOnly = true;
        default = alertRules.rulesFile;
        defaultText = lib.literalMD "the generated Prometheus rule file";
        description = ''
          The Prometheus alerting rules for this cluster, for a deployment's
          Prometheus to import (`services.prometheus.ruleFiles`). They read
          Patroni's `/metrics` (scrape every node's REST API over TLS), the
          node exporter's file systems and textfile metrics.
        '';
      };
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = allMembers ? ${cfg.name};
        message = "services.agent-harbor.hub-database.name (${cfg.name}) is not a key of services.agent-harbor.hub-database.members.";
      }
      {
        assertion = cfg.timing.loopWait + 2 * cfg.timing.retryTimeout <= cfg.timing.ttl;
        message = "services.agent-harbor.hub-database.timing: Patroni requires loopWait + 2 * retryTimeout <= ttl.";
      }
      {
        assertion = cfg.hub.clientNetworks != [ ];
        message = "services.agent-harbor.hub-database.hub.clientNetworks is empty: no hub could connect.";
      }
      {
        assertion = !(cfg.backup.repository ? cipher-type) && !(cfg.backup.repository ? cipher-pass);
        message = "services.agent-harbor.hub-database.backup.repository must not set cipher-type or cipher-pass: the repository is always encrypted, with backup.cipherPassFile.";
      }
      {
        assertion = !cfg.restore.fromBackup.enable || cfg.backup.enable;
        message = "services.agent-harbor.hub-database.restore.fromBackup needs backup.enable (the repository to restore from).";
      }
      {
        assertion = lib.all (p: !(lib.elem p sharedSystemDirs)) ownedParents;
        message = "services.agent-harbor.hub-database.volumes: dataDir and walDir must each sit in a directory of their own (the module gives their parents to postgres, which Patroni needs to set a failed bootstrap aside), not directly in ${lib.concatStringsSep ", " sharedSystemDirs}.";
      }
      {
        assertion = !config.services.postgresql.enable;
        message = "services.agent-harbor.hub-database runs PostgreSQL under Patroni; services.postgresql (and services.agent-harbor.postgresql) must stay off on this host.";
      }
      {
        assertion = lib.all (
          net: !(lib.hasPrefix "0.0.0.0/0" net) && !(lib.hasPrefix "::/0" net)
        ) cfg.hub.clientNetworks;
        message = "services.agent-harbor.hub-database.hub.clientNetworks must name the hub hosts, not every address.";
      }
    ];

    # PostgreSQL's own account: Patroni runs as `postgres`, so the local
    # socket's peer authentication maps it to the superuser.
    users.users.postgres = {
      name = "postgres";
      uid = config.ids.uids.postgres;
      group = "postgres";
      description = "PostgreSQL server user";
      home = "/var/lib/ah-hub-db";
      useDefaultShell = true;
    };
    users.groups.postgres.gid = config.ids.gids.postgres;

    services.patroni = {
      enable = true;
      postgresqlPackage = pg;
      postgresqlDataDir = cfg.volumes.dataDir;
      postgresqlPort = cfg.port;
      inherit (cfg) scope name restApiPort;
      nodeIp = me.address;
      otherNodesIps = lib.mapAttrsToList (_: m: m.address) (removeAttrs allMembers [ cfg.name ]);
      user = "postgres";
      group = "postgres";
      # The pgpass file Patroni writes holds the replication password: keep it
      # on tmpfs.
      dataDir = "/run/patroni";
      settings = patroniSettings;
      environmentFiles = {
        PATRONI_REPLICATION_PASSWORD = cfg.secrets.replicationPasswordFile;
        PATRONI_REWIND_PASSWORD = cfg.secrets.rewindPasswordFile;
        PATRONI_RESTAPI_USERNAME = pkgs.writeText "patroni-restapi-username" "patroni";
        PATRONI_RESTAPI_PASSWORD = cfg.secrets.restApiPasswordFile;
      };
    };

    systemd.services.ah-hub-db-volumes = {
      description = "Hub database: check and prepare the data, WAL and staging volumes";
      before = [ "patroni.service" ];
      requiredBy = [ "patroni.service" ];
      unitConfig.RequiresMountsFor = volumeDirs;
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
      };
      script = ''
        set -eu
        ${lib.getExe checkVolumes} \
          ${lib.optionalString cfg.volumes.requireMounts "--require-mounts"} \
          ${lib.optionalString cfg.volumes.requireEncrypted "--require-encrypted"} \
          ${lib.escapeShellArgs volumeDirs}
        # Patroni renames the data and WAL directories aside after a failed
        # bootstrap (`<dir>.failed`), so it must own their parents.
        for d in ${lib.escapeShellArgs ownedParents} ${lib.escapeShellArgs volumeDirs} ${lib.escapeShellArg "${cfg.volumes.stagingDir}/pgbackrest-spool"}; do
          ${pkgs.coreutils}/bin/install -d -m 0700 -o postgres -g postgres "$d"
        done
        ${pkgs.coreutils}/bin/install -d -m 0755 -o postgres -g postgres ${lib.escapeShellArg metricsDir}
      '';
    };

    systemd.services.patroni = {
      after = [ "ah-hub-db-volumes.service" ] ++ lib.optional config.services.etcd.enable "etcd.service";
      unitConfig.RequiresMountsFor = volumeDirs;
      serviceConfig = {
        RuntimeDirectory = [
          "patroni"
          "postgresql"
          "ah-hub-pgbackrest"
        ];
        RuntimeDirectoryMode = "0755";
        # A failover must not wait for the restart rate limit.
        Restart = lib.mkForce "always";
        RestartSec = 2;
      };
      unitConfig.StartLimitIntervalSec = 0;
    };

    # Sets the hub role's password from `hub.passwordFile` on the primary at
    # every boot (the cluster's first bootstrap creates the role and the
    # database). A replica gets the change by replication.
    systemd.services.ah-hub-db-hub-role = {
      description = "Hub database: the hub's role and database (primary only)";
      after = [ "patroni.service" ];
      wants = [ "patroni.service" ];
      wantedBy = [ "multi-user.target" ];
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
        User = "postgres";
        Group = "postgres";
      };
      script = ''
        set -eu
        ${roleLib}
        for _ in $(seq 1 120); do
          role="$(node_role)"
          [ "$role" != down ] && break
          sleep 2
        done
        if [ "$role" != primary ]; then
          echo "ah-hub-db: this node is $role; the primary owns the hub's role"
          exit 0
        fi
        ${ensureHubRole}
      '';
      path = [ pkgs.coreutils ];
    };

    # The stanza must exist before the first WAL segment can be archived, so
    # it is created at boot on the primary instead of waiting for the first
    # scheduled backup (archive_command fails, and the WAL piles up, until
    # then). Idempotent; a replica leaves it to the primary.
    systemd.services.ah-hub-db-backup-stanza = lib.mkIf backupEnabled {
      description = "Hub database: create the pgBackRest stanza (primary only)";
      after = [ "patroni.service" ];
      wants = [ "patroni.service" ];
      wantedBy = [ "multi-user.target" ];
      path = [ pkgs.coreutils ];
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
        User = "postgres";
        Group = "postgres";
        Restart = "on-failure";
        RestartSec = 30;
      };
      script = ''
        set -eu
        ${roleLib}
        for _ in $(seq 1 120); do
          role="$(node_role)"
          [ "$role" != down ] && break
          sleep 2
        done
        if [ "$role" != primary ]; then
          echo "ah-hub-db: this node is $role; the primary creates the stanza"
          exit 0
        fi
        ${pgbackrestBin} stanza-create
      '';
    };

    systemd.services.ah-hub-db-backup-full = lib.mkIf backupEnabled (backupUnit "full");
    systemd.services.ah-hub-db-backup-diff = lib.mkIf backupEnabled (backupUnit "diff");
    systemd.services.ah-hub-db-backup-incr = lib.mkIf backupEnabled (backupUnit "incr");
    systemd.timers.ah-hub-db-backup-full = lib.mkIf backupEnabled (
      backupTimer cfg.backup.schedule.full
    );
    systemd.timers.ah-hub-db-backup-diff = lib.mkIf backupEnabled (
      backupTimer cfg.backup.schedule.differential
    );
    systemd.timers.ah-hub-db-backup-incr = lib.mkIf backupEnabled (
      backupTimer cfg.backup.schedule.incremental
    );

    systemd.services.ah-hub-db-archive-metrics = lib.mkIf backupEnabled {
      description = "Hub database: WAL archive metrics (primary only)";
      after = [ "patroni.service" ];
      path = [ pkgs.coreutils ];
      serviceConfig = {
        Type = "oneshot";
        User = "postgres";
        Group = "postgres";
        ExecStart = archiveMetrics;
      };
    };
    systemd.timers.ah-hub-db-archive-metrics = lib.mkIf backupEnabled {
      wantedBy = [ "timers.target" ];
      timerConfig = {
        OnBootSec = "2m";
        OnUnitActiveSec = "1m";
      };
    };

    systemd.services.ah-hub-db-restore-drill = lib.mkIf cfg.restoreDrill.enable {
      description = "Hub database: restore drill (restore the latest backup into a scratch copy and check it)";
      after = [ "patroni.service" ];
      unitConfig.RequiresMountsFor = [ cfg.volumes.stagingDir ];
      path = [ pkgs.coreutils ];
      serviceConfig = {
        Type = "oneshot";
        User = "postgres";
        Group = "postgres";
        ExecStart = restoreDrill;
        TimeoutStartSec = cfg.restoreDrill.timeoutSeconds * 2;
        RuntimeDirectory = "ah-hub-pgbackrest-drill";
        # The drill runs at low priority beside the replica's replay.
        Nice = 10;
        IOSchedulingClass = "idle";
      };
      # pgBackRest's lock path is shared with the archive and backup commands.
      environment.PGBACKREST_LOCK_PATH = "/run/ah-hub-pgbackrest-drill";
    };
    systemd.timers.ah-hub-db-restore-drill = lib.mkIf cfg.restoreDrill.enable {
      wantedBy = [ "timers.target" ];
      timerConfig = {
        OnCalendar = cfg.restoreDrill.schedule;
        Persistent = true;
        RandomizedDelaySec = "1h";
      };
    };

    systemd.tmpfiles.rules = lib.mkIf backupEnabled [
      "d /var/log/pgbackrest 0750 postgres postgres -"
    ];

    services.prometheus.exporters.node.extraFlags =
      lib.mkIf config.services.prometheus.exporters.node.enable
        [
          "--collector.textfile.directory=${metricsDir}"
        ];

    environment.systemPackages = [
      pg
      pkgs.patroni
      checkVolumes
    ]
    ++ lib.optional backupEnabled pgbackrestWrapper;
  };
}
