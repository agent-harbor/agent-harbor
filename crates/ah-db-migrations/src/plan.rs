// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The pure core of the runner: validate a recorded history against an
//! embedded migration set and compute the work left.

use crate::config::TransitionPolicy;
use crate::error::{Error, Result};
use crate::normalize::{CHECKSUM_LEN, checksum};
use sqlx::migrate::{Migration, Migrator};

/// One row of the tracking table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedMigration {
    pub version: i64,
    pub description: String,
    pub success: bool,
    pub checksum: Vec<u8>,
}

/// A tracking row still carrying the raw-byte checksum a retired runner
/// recorded, to be rewritten to the normalized checksum before use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChecksumUpgrade {
    pub version: i64,
    /// The recorded (raw-byte) checksum; the rewrite is conditioned on it so a
    /// row another process already upgraded is left alone.
    pub from: Vec<u8>,
    /// [`checksum`] of the embedded file.
    pub to: [u8; CHECKSUM_LEN],
}

/// What a runner has to do to bring a database's history up to date.
#[derive(Debug, Default)]
pub struct MigrationPlan<'m> {
    /// Rows to rewrite first (the one-time raw-byte → normalized transition).
    pub checksum_upgrades: Vec<ChecksumUpgrade>,
    /// Up migrations still to apply, in version order.
    pub pending: Vec<&'m Migration>,
    /// Recorded versions above every migration this build embeds, in version
    /// order: the database was migrated by a newer build of the same lineage
    /// (class `ahead`, `specs/Local-State-Classes.md`). Nothing is applied for
    /// them; the runner reports them.
    pub newer: Vec<i64>,
}

/// Whether a recorded checksum is a raw-byte SHA-384 a retired runner wrote
/// for `migration` — either of the file as embedded right now (its bytes
/// unchanged since) or of the file as committed while that runner was live
/// (the pinned list, which survives later comment edits). Only versions the
/// policy lists are eligible.
fn is_transitional_raw_byte_checksum(
    transition: &TransitionPolicy<'_>,
    migration: &Migration,
    recorded: &[u8],
) -> bool {
    let Some(eligible) = transition.for_version(migration.version) else {
        return false;
    };
    if recorded == migration.checksum.as_ref() {
        return true;
    }
    let recorded_hex = hex::encode(recorded);
    eligible
        .raw_checksums_hex
        .iter()
        .any(|pinned| pinned.eq_ignore_ascii_case(&recorded_hex))
}

/// Validate the recorded history against the embedded migration set and return
/// the work left: checksum rows to upgrade and the up migrations that still
/// have to be applied, in version order.
///
/// This mirrors SQLx's own checks so the failure modes stay familiar:
///
/// * a row with `success = false` means a migration was interrupted midway
///   (SQLite and PostgreSQL both roll the DDL back, so this only happens when
///   the tracking row itself was written outside the runner) — refused;
/// * a recorded version the binary does not know — refused ("missing"),
///   unless every one it does not know is above every migration it embeds and
///   every migration it embeds is recorded: a newer build of the same lineage
///   migrated the database, which is class `ahead`
///   (`specs/Local-State-Classes.md`). Those versions are listed in
///   [`MigrationPlan::newer`] and nothing is applied. Migrations are backward
///   compatible within a lineage (`docs/Database-Migrations.md`), so the
///   older build may read and write it; that is what lets a daemon hand-over
///   roll back to the previous fleet pin (`specs/Live-Upgrades.md` LU-AREQ7);
/// * a recorded checksum that differs from [`checksum`] of the embedded file —
///   refused ("modified"), with one exception: a row of a version listed in
///   `transition` that carries the raw-byte checksum of a retired runner is
///   scheduled for rewrite instead (see [`RawChecksumTransition`]). Such a
///   database is provably on the committed file, and the alternative —
///   treating it as legacy and recreating it — would destroy a database for a
///   change in bookkeeping;
/// * a pending migration numbered below an applied one — refused, because the
///   migration policy is forward-only and a back-dated file would otherwise run
///   against a schema newer than the one it was written for. The exception is a
///   version listed in `back_dated_allowance` (see
///   [`MigrationConfig::back_dated_allowance`]): that one is applied out of
///   order, because it already reached released databases in that order.
///
/// [`RawChecksumTransition`]: crate::RawChecksumTransition
/// [`MigrationConfig::back_dated_allowance`]: crate::MigrationConfig::back_dated_allowance
pub fn plan_migrations<'m>(
    migrator: &'m Migrator,
    applied: &[AppliedMigration],
    transition: &TransitionPolicy<'_>,
    back_dated_allowance: &[i64],
) -> Result<MigrationPlan<'m>> {
    if let Some(dirty) = applied.iter().find(|record| !record.success) {
        return Err(Error::History(format!(
            "migration {} is partially applied (recorded as failed); the database needs manual \
             repair before it can be migrated",
            dirty.version
        )));
    }

    let known_up = |version: i64| {
        migrator.iter().find(|migration| {
            migration.version == version && migration.migration_type.is_up_migration()
        })
    };

    let newest_embedded = migrator
        .iter()
        .filter(|migration| migration.migration_type.is_up_migration())
        .map(|migration| migration.version)
        .max();
    let every_embedded_recorded = migrator
        .iter()
        .filter(|migration| migration.migration_type.is_up_migration())
        .all(|migration| applied.iter().any(|record| record.version == migration.version));

    let mut plan = MigrationPlan::default();
    for record in applied {
        let Some(migration) = known_up(record.version) else {
            if every_embedded_recorded
                && newest_embedded.is_some_and(|newest| record.version > newest)
            {
                plan.newer.push(record.version);
                continue;
            }
            return Err(Error::History(format!(
                "migration {} was previously applied but is missing in the resolved migrations",
                record.version
            )));
        };
        let expected = checksum(&migration.sql);
        if record.checksum.as_slice() == expected {
            continue;
        }
        if is_transitional_raw_byte_checksum(transition, migration, &record.checksum) {
            plan.checksum_upgrades.push(ChecksumUpgrade {
                version: record.version,
                from: record.checksum.clone(),
                to: expected,
            });
            continue;
        }
        return Err(Error::History(format!(
            "migration {} was previously applied but has been modified (its normalized SQL no \
             longer hashes like the recorded checksum; comments may change, the schema \
             statements may not — see docs/Database-Migrations.md)",
            record.version
        )));
    }

    let max_applied = applied.iter().map(|record| record.version).max();
    for migration in migrator.iter() {
        if !migration.migration_type.is_up_migration()
            || applied.iter().any(|record| record.version == migration.version)
        {
            continue;
        }
        if let Some(max_applied) = max_applied {
            if migration.version < max_applied && !back_dated_allowance.contains(&migration.version)
            {
                return Err(Error::History(format!(
                    "migration {} is back-dated: version {} is already applied, and migrations \
                     are forward-only (see docs/Database-Migrations.md)",
                    migration.version, max_applied
                )));
            }
        }
        plan.pending.push(migration);
    }
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::RawChecksumTransition;
    use sqlx::migrate::MigrationType;
    use std::borrow::Cow;

    fn migration(version: i64, sql: &'static str) -> Migration {
        Migration::new(
            version,
            Cow::Borrowed("test"),
            MigrationType::Simple,
            Cow::Borrowed(sql),
            false,
        )
    }

    fn migrator(migrations: Vec<Migration>) -> Migrator {
        Migrator {
            migrations: Cow::Owned(migrations),
            ..Migrator::DEFAULT
        }
    }

    fn applied(migration: &Migration, success: bool) -> AppliedMigration {
        AppliedMigration {
            version: migration.version,
            description: migration.description.to_string(),
            success,
            checksum: checksum(&migration.sql).to_vec(),
        }
    }

    /// A tracking row as a raw-byte runner wrote it: SQLx's raw-byte hash.
    fn applied_with_raw_byte_checksum(migration: &Migration) -> AppliedMigration {
        AppliedMigration {
            checksum: migration.checksum.to_vec(),
            ..applied(migration, true)
        }
    }

    fn pending_versions(plan: &MigrationPlan<'_>) -> Vec<i64> {
        plan.pending.iter().map(|m| m.version).collect()
    }

    const NONE: TransitionPolicy<'static> = TransitionPolicy::NONE;

    #[test]
    fn plan_applies_only_pending_in_order() {
        let first = migration(1, "SELECT 1");
        let second = migration(2, "SELECT 2");
        let set = migrator(vec![first.clone(), second.clone()]);
        let plan = plan_migrations(&set, &[applied(&first, true)], &NONE, &[]).unwrap();
        assert_eq!(pending_versions(&plan), vec![2]);
        assert!(plan.checksum_upgrades.is_empty());
        let none = plan_migrations(
            &set,
            &[applied(&first, true), applied(&second, true)],
            &NONE,
            &[],
        )
        .unwrap();
        assert!(none.pending.is_empty());
        assert!(none.checksum_upgrades.is_empty());
        let fresh = plan_migrations(&set, &[], &NONE, &[]).unwrap();
        assert_eq!(pending_versions(&fresh), vec![1, 2]);
    }

    #[test]
    fn plan_refuses_modified_missing_dirty_and_back_dated_history() {
        let first = migration(1, "SELECT 1");
        let second = migration(2, "SELECT 2");
        let set = migrator(vec![first.clone(), second.clone()]);

        let mut modified = applied(&first, true);
        modified.checksum[0] ^= 0xff;
        let error = plan_migrations(&set, &[modified], &NONE, &[]).unwrap_err();
        assert!(matches!(error, Error::History(_)), "{error}");
        assert!(error.to_string().contains("has been modified"), "{error}");

        let unknown = AppliedMigration {
            version: 3,
            description: "unknown".into(),
            success: true,
            checksum: vec![],
        };
        let error = plan_migrations(&set, &[unknown], &NONE, &[]).unwrap_err().to_string();
        assert!(
            error.contains("missing in the resolved migrations"),
            "{error}"
        );

        let error = plan_migrations(&set, &[applied(&first, false)], &NONE, &[])
            .unwrap_err()
            .to_string();
        assert!(error.contains("partially applied"), "{error}");

        // Version 1 pending while version 2 is applied: back-dated, refused.
        let error = plan_migrations(&set, &[applied(&second, true)], &NONE, &[])
            .unwrap_err()
            .to_string();
        assert!(error.contains("back-dated"), "{error}");
    }

    /// The allowance applies exactly the listed back-dated versions; any other
    /// pending version below an applied one is still refused.
    #[test]
    fn back_dated_allowance_admits_only_the_listed_versions() {
        let first = migration(1, "SELECT 1");
        let second = migration(2, "SELECT 2");
        let third = migration(3, "SELECT 3");
        let set = migrator(vec![first.clone(), second.clone(), third.clone()]);
        let history = [applied(&third, true)];

        let plan = plan_migrations(&set, &history, &NONE, &[1, 2]).unwrap();
        assert_eq!(pending_versions(&plan), vec![1, 2]);

        let error = plan_migrations(&set, &history, &NONE, &[1]).unwrap_err().to_string();
        assert!(error.contains("migration 2 is back-dated"), "{error}");

        let error = plan_migrations(&set, &history, &NONE, &[2]).unwrap_err().to_string();
        assert!(error.contains("migration 1 is back-dated"), "{error}");
    }

    fn unknown(version: i64) -> AppliedMigration {
        AppliedMigration {
            version,
            description: "from a newer build".into(),
            success: true,
            checksum: vec![0xab; CHECKSUM_LEN],
        }
    }

    /// Class `ahead` (`specs/Local-State-Classes.md`): the previous fleet
    /// pin's build opens the database the next pin's build migrated, so a
    /// daemon hand-over can roll back (`specs/Live-Upgrades.md` LU-AREQ7).
    #[test]
    fn a_history_a_newer_build_extended_plans_nothing_and_names_the_newer_versions() {
        let first = migration(1, "SELECT 1");
        let second = migration(2, "SELECT 2");
        let set = migrator(vec![first.clone(), second.clone()]);
        let plan = plan_migrations(
            &set,
            &[
                applied(&first, true),
                applied(&second, true),
                unknown(3),
                unknown(4),
            ],
            &NONE,
            &[],
        )
        .expect("a newer build's history is ahead, not refused");
        assert!(plan.pending.is_empty());
        assert!(plan.checksum_upgrades.is_empty());
        assert_eq!(plan.newer, vec![3, 4]);
    }

    #[test]
    fn a_newer_build_row_is_ahead_only_above_every_embedded_migration() {
        let first = migration(1, "SELECT 1");
        let third = migration(3, "SELECT 3");
        let set = migrator(vec![first.clone(), third.clone()]);
        // Version 2 is not this build's and is below its newest: the history
        // diverged, whatever wrote it.
        let error = plan_migrations(
            &set,
            &[applied(&first, true), unknown(2), applied(&third, true)],
            &NONE,
            &[],
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("missing in the resolved migrations"),
            "{error}"
        );
    }

    #[test]
    fn a_newer_build_history_must_hold_every_embedded_migration() {
        let first = migration(1, "SELECT 1");
        let second = migration(2, "SELECT 2");
        let set = migrator(vec![first.clone(), second]);
        // A row above this build's newest, but this build's version 2 was
        // never applied: not a newer build of this lineage (another consumer's
        // history in this table, say).
        let error = plan_migrations(&set, &[applied(&first, true), unknown(9)], &NONE, &[])
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("missing in the resolved migrations"),
            "{error}"
        );
        // A newer build's failed row is refused like any failed row.
        let mut failed = unknown(3);
        failed.success = false;
        let error = plan_migrations(&set, &[applied(&first, true), failed], &NONE, &[])
            .unwrap_err()
            .to_string();
        assert!(error.contains("partially applied"), "{error}");
    }

    #[test]
    fn plan_compares_normalized_sql_so_comment_edits_are_not_modifications() {
        // The row was recorded from the file before its comments were reworded.
        let issued = migration(1, "-- original wording\nCREATE TABLE a (id TEXT);\n");
        let reworded = migration(
            1,
            "/* new wording */\nCREATE   TABLE a\n  (id TEXT); -- trailing note\n",
        );
        assert_ne!(issued.checksum, reworded.checksum, "raw bytes differ");
        let set = migrator(vec![reworded]);
        let plan = plan_migrations(&set, &[applied(&issued, true)], &NONE, &[]).unwrap();
        assert!(plan.pending.is_empty());
        assert!(plan.checksum_upgrades.is_empty());

        // Changing the meat is still refused.
        let meat = migration(1, "-- original wording\nCREATE TABLE a (id INTEGER);\n");
        let error = plan_migrations(&migrator(vec![meat]), &[applied(&issued, true)], &NONE, &[])
            .unwrap_err()
            .to_string();
        assert!(error.contains("has been modified"), "{error}");
        assert!(error.contains("comments may change"), "{error}");
    }

    #[test]
    fn plan_upgrades_raw_byte_checksums_only_for_versions_the_policy_lists() {
        const GENESIS: i64 = 20260921000001;
        // Raw-byte checksums "recorded from the files as committed back then":
        // arbitrary here, since the point is that the pinned list is accepted
        // regardless of what the file looks like now.
        const PINNED: [&str; 2] = [
            "0ccf36d4e64963195e0e7dbc47794f4354276a6d74465de14d7be260a140ff49a3a4367bdf2da8db0c4bf9f35cacdc9e",
            "9801D5E95123763554538EC792D6B29527A5EA47A503DED45DFAB7D33CFF0535D16A09BC2913EF8D5928C2DAF7A8F3A9",
        ];
        const POLICY: TransitionPolicy<'static> = TransitionPolicy::new(&[RawChecksumTransition {
            version: GENESIS,
            raw_checksums_hex: &PINNED,
        }]);

        let genesis = migration(GENESIS, "CREATE TABLE a (id TEXT); -- genesis\n");
        let set = migrator(vec![genesis.clone()]);

        // Raw-byte checksum of the current file bytes: accepted and rewritten.
        let plan = plan_migrations(
            &set,
            &[applied_with_raw_byte_checksum(&genesis)],
            &POLICY,
            &[],
        )
        .unwrap();
        assert!(plan.pending.is_empty());
        assert_eq!(
            plan.checksum_upgrades,
            vec![ChecksumUpgrade {
                version: GENESIS,
                from: genesis.checksum.to_vec(),
                to: checksum(&genesis.sql),
            }]
        );

        // The pinned raw-byte checksums are accepted even though the file
        // does not resemble them at all (and regardless of hex case).
        for pinned in PINNED {
            let recorded = AppliedMigration {
                checksum: hex::decode(pinned).expect("pinned raw checksum is hex"),
                ..applied(&genesis, true)
            };
            assert_eq!(recorded.checksum.len(), CHECKSUM_LEN);
            let plan =
                plan_migrations(&set, std::slice::from_ref(&recorded), &POLICY, &[]).unwrap();
            assert_eq!(plan.checksum_upgrades.len(), 1);
            assert_eq!(plan.checksum_upgrades[0].from, recorded.checksum);
            assert_eq!(plan.checksum_upgrades[0].to, checksum(&genesis.sql));
        }

        // Any other checksum is a modification, transition or not.
        let mut other = applied_with_raw_byte_checksum(&genesis);
        other.checksum[47] ^= 0x01;
        let error = plan_migrations(&set, &[other], &POLICY, &[]).unwrap_err().to_string();
        assert!(error.contains("has been modified"), "{error}");

        // Only listed versions are eligible: a later migration recorded with a
        // raw-byte checksum can only come from a tampered tracking table.
        let later = migration(GENESIS + 1, "CREATE TABLE b (id TEXT); -- later\n");
        let set = migrator(vec![genesis.clone(), later.clone()]);
        let error = plan_migrations(
            &set,
            &[
                applied(&genesis, true),
                applied_with_raw_byte_checksum(&later),
            ],
            &POLICY,
            &[],
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("has been modified"), "{error}");

        // Without a policy, even the genesis raw-byte checksum is refused.
        let error = plan_migrations(
            &set,
            &[applied_with_raw_byte_checksum(&genesis)],
            &NONE,
            &[],
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("has been modified"), "{error}");
    }
}
