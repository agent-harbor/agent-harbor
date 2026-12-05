# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# The hub database's alert rules (plan FHA-M6, "Alerts as rules a deployment
# imports"): `promtool check rules` on the generated file, and
# `promtool test rules` with synthetic series for every alert, firing and
# quiet (https://prometheus.io/docs/prometheus/latest/configuration/unit_testing_rules/).
#
# The series use the names and labels the sources really publish: Patroni's
# /metrics (t_hub_pg_failover asserts the names and the scope/name labels on a
# live cluster), node_exporter's file system metrics, and the module's
# `ah_hub_db_*` textfile metrics (t_hub_pg_backup_restore asserts those).
#
# The unit tests run against the rules with their annotations removed, so the
# expectations state labels only; `promtool check rules` validates the
# annotation templates on the real file.
#
#   nix build .#checks.x86_64-linux.ah-hub-database-alerts-test

{
  pkgs ? import <nixpkgs> { },
}:

let
  inherit (pkgs) lib;

  scope = "hub-test";
  generated = import ../hub-database/alert-rules.nix {
    inherit lib pkgs scope;
    members = 2;
    volumeMountpoints = [ "/var/lib/ah-hub-db" ];
  };

  bare = pkgs.writeText "hub-db-rules-bare.yml" (
    builtins.toJSON {
      groups = [
        {
          name = "bare";
          rules = map (r: removeAttrs r [ "annotations" ]) generated.rules;
        }
      ];
    }
  );

  alertNames = map (r: r.alert) generated.rules;

  s =
    labels: "{" + lib.concatStringsSep "," (lib.mapAttrsToList (k: v: ''${k}="${v}"'') labels) + "}";
  db1 = {
    inherit scope;
    name = "db1";
  };
  db2 = {
    inherit scope;
    name = "db2";
  };
  sc = { inherit scope; };
  fs = {
    mountpoint = "/var/lib/ah-hub-db";
    instance = "db1:9100";
  };

  series = name: labels: values: {
    series = "${name}${s labels}";
    inherit values;
  };

  # A healthy pair, one-minute samples for an hour. Timestamps are "now"
  # (the evaluation clock starts at 0 and the value climbs 60 a minute).
  healthy = [
    (series "patroni_primary" db1 "1x60")
    (series "patroni_primary" db2 "0x60")
    (series "patroni_replica" db1 "0x60")
    (series "patroni_replica" db2 "1x60")
    (series "patroni_sync_standby" db1 "0x60")
    (series "patroni_sync_standby" db2 "1x60")
    (series "patroni_postgres_running" db1 "1x60")
    (series "patroni_postgres_running" db2 "1x60")
    (series "patroni_postgres_timeline" db1 "1x60")
    (series "patroni_postgres_timeline" db2 "1x60")
    (series "patroni_xlog_location" db1 "1000000+1000000x60")
    (series "patroni_xlog_replayed_location" db1 "0x60")
    (series "patroni_xlog_replayed_location" db2 "1000000+1000000x60")
    (series "node_filesystem_avail_bytes" fs "50x60")
    (series "node_filesystem_size_bytes" fs "100x60")
    (series "ah_hub_db_backup_last_success_timestamp_seconds" (sc // { type = "incr"; }) "0+60x60")
    (series "ah_hub_db_wal_last_archived_timestamp_seconds" sc "0+60x60")
    (series "ah_hub_db_wal_last_failed_timestamp_seconds" sc "0x60")
    (series "ah_hub_db_restore_drill_last_run_ok" (sc // { instance = "db2:9100"; }) "1x60")
    (series "ah_hub_db_restore_drill_last_success_timestamp_seconds" sc "0+60x60")
  ];

  # Replace the healthy series with the same name and labels.
  override =
    changes:
    let
      key = x: x.series;
      changed = map key changes;
    in
    builtins.filter (x: !(lib.elem (key x) changed)) healthy ++ changes;

  without = names: builtins.filter (x: !(lib.any (n: lib.hasPrefix "${n}{" x.series) names)) healthy;

  expectNone =
    at:
    map (alertname: {
      eval_time = at;
      inherit alertname;
      exp_alerts = [ ];
    }) alertNames;

  fires = at: alertname: extraLabels: {
    eval_time = at;
    inherit alertname;
    exp_alerts = [
      {
        exp_labels = {
          inherit scope;
          severity = (lib.findFirst (r: r.alert == alertname) null generated.rules).labels.severity;
        }
        // extraLabels;
      }
    ];
  };
  quiet = at: alertname: {
    eval_time = at;
    inherit alertname;
    exp_alerts = [ ];
  };

  case = name: input: checks: {
    inherit name;
    interval = "1m";
    input_series = input;
    alert_rule_test = checks;
  };

  tests = [
    (case "a healthy pair raises nothing" healthy (expectNone "50m"))

    (case "no primary"
      (override [
        (series "patroni_primary" db1 "1x10 0x50")
        (series "patroni_sync_standby" db2 "1x10 0x50")
      ])
      [
        (quiet "10m" "AhHubDbNoPrimary")
        (fires "13m" "AhHubDbNoPrimary" { })
      ]
    )

    (case "a member down"
      (override [
        (series "patroni_postgres_running" db2 "1x10 _x50")
      ])
      [
        (quiet "10m" "AhHubDbMemberDown")
        (fires "30m" "AhHubDbMemberDown" { })
      ]
    )

    (case "every member down" (without [ "patroni_postgres_running" ]) [
      (fires "10m" "AhHubDbMemberDown" { })
    ])

    (case "a lagging replica"
      (override [
        (series "patroni_xlog_replayed_location" db2 "1000000+1000000x10 11000000x50")
      ])
      [
        (quiet "12m" "AhHubDbReplicationLag")
        (fires "40m" "AhHubDbReplicationLag" { name = "db2"; })
      ]
    )

    (case "the sync standby lost"
      (override [
        (series "patroni_sync_standby" db2 "1x10 0x50")
      ])
      [
        (quiet "11m" "AhHubDbSyncStandbyLost")
        (fires "15m" "AhHubDbSyncStandbyLost" { })
      ]
    )

    (case "a failover"
      (override [
        (series "patroni_postgres_timeline" db1 "1x20 2x40")
        (series "patroni_postgres_timeline" db2 "1x20 2x40")
      ])
      [
        (quiet "19m" "AhHubDbFailoverHappened")
        (fires "25m" "AhHubDbFailoverHappened" { })
        (quiet "40m" "AhHubDbFailoverHappened")
      ]
    )

    (case "a full volume"
      (override [
        (series "node_filesystem_avail_bytes" fs "50x10 10x50")
      ])
      [
        (quiet "15m" "AhHubDbVolumeFull")
        (fires "25m" "AhHubDbVolumeFull" fs)
      ]
    )

    (case "a filling volume that is not the database's" (
      healthy
      ++ [
        (series "node_filesystem_avail_bytes" (fs // { mountpoint = "/var/lib/ah-hub-db2"; }) "1x60")
        (series "node_filesystem_size_bytes" (fs // { mountpoint = "/var/lib/ah-hub-db2"; }) "100x60")
      ]
    ) [ (quiet "30m" "AhHubDbVolumeFull") ])

    (case "the WAL archive failing"
      (override [
        (series "ah_hub_db_wal_last_archived_timestamp_seconds" sc "0+60x20 1200x40")
        (series "ah_hub_db_wal_last_failed_timestamp_seconds" sc "0x20 1260+60x40")
      ])
      [
        (quiet "20m" "AhHubDbWalArchiveFailing")
        (fires "30m" "AhHubDbWalArchiveFailing" { })
      ]
    )

    (case "the WAL archive stale"
      (override [
        (series "ah_hub_db_wal_last_archived_timestamp_seconds" sc "0+60x10 600x50")
      ])
      [
        (quiet "20m" "AhHubDbWalArchiveStale")
        (fires "35m" "AhHubDbWalArchiveStale" { })
      ]
    )

    (case "a failed restore drill"
      (override [
        (series "ah_hub_db_restore_drill_last_run_ok" (sc // { instance = "db2:9100"; }) "1x10 0x50")
      ])
      [
        (quiet "10m" "AhHubDbRestoreDrillFailed")
        (fires "11m" "AhHubDbRestoreDrillFailed" { instance = "db2:9100"; })
      ]
    )

    {
      name = "old backups and an old restore drill";
      interval = "1h";
      input_series = [
        (series "ah_hub_db_backup_last_success_timestamp_seconds" (sc // { type = "full"; }) "0x1000")
        (series "ah_hub_db_restore_drill_last_success_timestamp_seconds" sc "0x1000")
      ];
      alert_rule_test = [
        (quiet "29h" "AhHubDbBackupTooOld")
        (fires "31h" "AhHubDbBackupTooOld" { })
        (quiet "34d" "AhHubDbRestoreDrillStale")
        (fires "36d" "AhHubDbRestoreDrillStale" { })
      ];
    }

    {
      name = "no backup ever";
      interval = "1h";
      input_series = [ (series "patroni_primary" db1 "1x100") ];
      alert_rule_test = [
        (quiet "11h" "AhHubDbBackupMissing")
        (fires "13h" "AhHubDbBackupMissing" { })
      ];
    }
  ];

  testFile = pkgs.writeText "hub-db-rules-test.yml" (
    builtins.toJSON {
      rule_files = [ "${bare}" ];
      evaluation_interval = "1m";
      inherit tests;
    }
  );

  # Every alert must have at least one firing case above.
  untested = lib.subtractLists (lib.concatMap (
    t: map (c: c.alertname) (builtins.filter (c: c.exp_alerts != [ ]) t.alert_rule_test)
  ) tests) alertNames;
in
assert lib.assertMsg (untested == [ ]) "alerts with no firing test case: ${toString untested}";
pkgs.runCommand "ah-hub-database-alerts-test" { nativeBuildInputs = [ pkgs.prometheus.cli ]; } ''
  promtool check rules ${generated.rulesFile}
  promtool test rules ${testFile}
  touch $out
''
