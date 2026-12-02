# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Prometheus alerting rules for one hub database cluster (plan FHA-M6:
# replication lag, sync standby lost, failover happened, volume use, backup
# age), plus the WAL archive and the restore drill, which a backup-age alert
# alone does not cover.
#
# Inputs the rules read:
# - Patroni's `/metrics` on every node's REST API (labels `scope`, `name`):
#   https://patroni.readthedocs.io/en/latest/rest_api.html#monitoring-endpoint
# - node_exporter's file system metrics for the volumes' mount points.
# - The `ah_hub_db_*` textfile metrics the module's backup, archive and drill
#   units write (ah-hub-database.nix), labelled with `scope`.
#
# The result is `rulesFile`, a rule file in Prometheus' format
# (https://prometheus.io/docs/prometheus/latest/configuration/alerting_rules/)
# that a deployment imports, and `rules`, the same as a Nix value. The
# promtool unit tests in tests/ah-hub-database-alerts-test.nix exercise every
# rule.

{
  lib,
  pkgs,
  scope,
  members,
  volumeMountpoints,
  thresholds ? { },
}:

let
  t = {
    # A standby this far behind the primary's WAL position, for `lagFor`.
    replicationLagBytes = 16 * 1024 * 1024;
    lagFor = "5m";
    # Replication asynchronous (no synchronous standby) for this long.
    syncStandbyLostFor = "2m";
    # How long the failover alert stays up after the timeline changed.
    failoverWindow = "15m";
    # Fraction of a database volume in use.
    volumeUsedFraction = 0.85;
    # The newest backup of any type is older than this. Incremental backups
    # run every six hours and the first one is a full backup, so a healthy
    # cluster never goes past it.
    backupMaxAgeHours = 30;
    # The last archived WAL segment is older than this, although
    # archive_timeout forces one a minute.
    walArchiveMaxAgeMinutes = 15;
    # The last successful restore drill is older than this (they run monthly).
    restoreDrillMaxAgeDays = 35;
  }
  // thresholds;

  sel = ''scope="${scope}"'';

  # A regular expression matching exactly the given mount points.
  mountRegex = lib.concatMapStringsSep "|" lib.escapeRegex volumeMountpoints;

  rule = alert: expr: for: severity: summary: description: {
    inherit alert expr;
    "for" = for;
    labels = {
      inherit severity;
      inherit scope;
    };
    annotations = { inherit summary description; };
  };

  rules = [
    (rule "AhHubDbNoPrimary" "max by (scope) (patroni_primary{${sel}}) < 1" "1m" "critical"
      "Hub database ${scope} has no primary"
      "No Patroni member of ${scope} reports itself the primary: the hubs cannot write. Check etcd quorum and `patronictl list`."
    )
    (rule "AhHubDbMemberDown"
      "count by (scope) (patroni_postgres_running{${sel}} == 1) < ${toString members} or absent(patroni_postgres_running{${sel}} == 1)"
      "2m"
      "warning"
      "A hub database member of ${scope} is down"
      "Fewer than ${toString members} members of ${scope} run PostgreSQL. The cluster runs without a standby: another failure is an outage."
    )
    (rule "AhHubDbReplicationLag"
      ''
        max by (scope) (patroni_xlog_location{${sel}})
          - on (scope) group_right ()
            (patroni_xlog_replayed_location{${sel}} and on (scope, name) (patroni_replica{${sel}} == 1))
          > ${toString t.replicationLagBytes}''
      t.lagFor
      "warning"
      "Hub database replica {{ $labels.name }} lags its primary"
      "{{ $labels.name }} has replayed {{ $value | humanize1024 }}B less WAL than the primary of ${scope}."
    )
    (rule "AhHubDbSyncStandbyLost"
      "max by (scope) (patroni_sync_standby{${sel}}) < 1 and on (scope) max by (scope) (patroni_primary{${sel}}) == 1"
      t.syncStandbyLostFor
      "critical"
      "Hub database ${scope} has no synchronous standby"
      "Replication of ${scope} is asynchronous: a failover now can lose committed transactions. Bring the standby back."
    )
    (rule "AhHubDbFailoverHappened"
      "max by (scope) (patroni_postgres_timeline{${sel}}) > max by (scope) (patroni_postgres_timeline{${sel}} offset ${t.failoverWindow})"
      "0m"
      "warning"
      "Hub database ${scope} failed over"
      "The timeline of ${scope} advanced in the last ${t.failoverWindow}: a standby was promoted. Find out why the primary was lost, and check the former primary rejoined."
    )
    (rule "AhHubDbVolumeFull"
      ''
        1 - node_filesystem_avail_bytes{mountpoint=~"${mountRegex}"}
          / node_filesystem_size_bytes{mountpoint=~"${mountRegex}"}
          > ${toString t.volumeUsedFraction}''
      "10m"
      "warning"
      "Hub database volume {{ $labels.mountpoint }} is filling up"
      "{{ $labels.mountpoint }} on {{ $labels.instance }} is {{ $value | humanizePercentage }} full."
    )
    (rule "AhHubDbBackupTooOld"
      "time() - max by (scope) (ah_hub_db_backup_last_success_timestamp_seconds{${sel}}) > ${
        toString (t.backupMaxAgeHours * 3600)
      }"
      "0m"
      "critical"
      "Hub database ${scope} has no recent backup"
      "The newest backup of ${scope} is older than ${toString t.backupMaxAgeHours} h. Check the ah-hub-db-backup-* units on the primary."
    )
    (rule "AhHubDbBackupMissing" "absent(ah_hub_db_backup_last_success_timestamp_seconds{${sel}})" "12h"
      "critical"
      "Hub database ${scope} has never been backed up"
      "No backup of ${scope} has completed since the metrics began. Check the ah-hub-db-backup-* units on the primary."
    )
    (rule "AhHubDbWalArchiveFailing"
      "max by (scope) (ah_hub_db_wal_last_failed_timestamp_seconds{${sel}}) > max by (scope) (ah_hub_db_wal_last_archived_timestamp_seconds{${sel}})"
      "5m"
      "critical"
      "Hub database ${scope} cannot archive WAL"
      "The last WAL archive attempt of ${scope} failed. Point-in-time recovery stops at the last archived segment, and the WAL accumulates on the primary."
    )
    (rule "AhHubDbWalArchiveStale"
      "time() - max by (scope) (ah_hub_db_wal_last_archived_timestamp_seconds{${sel}}) > ${
        toString (t.walArchiveMaxAgeMinutes * 60)
      }"
      "5m"
      "critical"
      "Hub database ${scope} has archived no WAL recently"
      "No WAL segment of ${scope} was archived in ${toString t.walArchiveMaxAgeMinutes} min, although archive_timeout forces one a minute."
    )
    (rule "AhHubDbRestoreDrillFailed" "ah_hub_db_restore_drill_last_run_ok{${sel}} == 0" "0m" "critical"
      "The restore drill of hub database ${scope} failed"
      "The last restore drill on {{ $labels.instance }} failed: the backups of ${scope} may not restore. Read `journalctl -u ah-hub-db-restore-drill`."
    )
    (rule "AhHubDbRestoreDrillStale"
      "time() - max by (scope) (ah_hub_db_restore_drill_last_success_timestamp_seconds{${sel}}) > ${
        toString (t.restoreDrillMaxAgeDays * 86400)
      }"
      "0m"
      "warning"
      "No recent successful restore drill for hub database ${scope}"
      "No restore drill of ${scope} succeeded in ${toString t.restoreDrillMaxAgeDays} days."
    )
  ];

  ruleFile = {
    groups = [
      {
        name = "agent-harbor-hub-database-${scope}";
        rules = rules;
      }
    ];
  };
in
{
  inherit rules;
  # JSON is YAML, which is what Prometheus reads.
  rulesFile = pkgs.writeText "ah-hub-database-${scope}.rules.yml" (builtins.toJSON ruleFile);
}
