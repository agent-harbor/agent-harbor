// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a consumer tells the runner about its database: the tracking table
//! it owns, how a legacy database of its product is recognized, and which
//! raw-byte checksums a past runner of its own may have recorded.

use crate::error::{Error, Result};
use std::fmt;

/// Tracking table used when a consumer does not choose its own.
///
/// A consumer that owns its database outright (`ah-local-db`, or `ah-billing`
/// behind `BILLING_DATABASE_URL`) keeps the default. Consumers that share one
/// database (or one SQLite file) **must** each choose a distinct name with
/// [`MigrationConfig::with_tracking_table`]: the runner refuses a history
/// that mentions versions it does not embed ("previously applied but is
/// missing"), so two migration sets recorded in the same table would refuse
/// each other on every open. See `docs/Database-Migrations.md`.
pub const DEFAULT_TRACKING_TABLE: &str = "ah_schema_migrations";

/// The tracking table SQLx's own `Migrator::run` creates. Its presence marks
/// a database migrated by a retired SQLx-driven chain, which is why it is the
/// default entry of [`MigrationConfig::legacy_tracking_tables`].
pub const SQLX_MIGRATIONS_TABLE: &str = "_sqlx_migrations";

/// Default [`MigrationConfig::legacy_tracking_tables`].
pub const DEFAULT_LEGACY_TRACKING_TABLES: &[&str] = &[SQLX_MIGRATIONS_TABLE];

/// One migration version a retired runner recorded with SQLx's raw-byte
/// checksum instead of the normalized one, with the raw-byte SHA-384s (hex)
/// of the file as committed while that runner was live.
///
/// A recorded checksum for `version` is accepted for the one-time rewrite to
/// the normalized checksum when it equals the raw-byte checksum of the file as
/// embedded right now (its bytes unchanged since) or any entry of
/// `raw_checksums_hex` (which survives later comment edits). Any other
/// checksum is refused as modified, exactly as for every other version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawChecksumTransition<'a> {
    pub version: i64,
    /// Lowercase or uppercase hex, 96 characters each.
    pub raw_checksums_hex: &'a [&'a str],
}

/// The raw-byte → normalized checksum transition data of a consumer: which
/// versions are eligible and what a past runner may have recorded for them.
/// [`TransitionPolicy::NONE`] for a consumer that never recorded raw-byte
/// checksums (any consumer adopting this crate today).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TransitionPolicy<'a> {
    pub transitions: &'a [RawChecksumTransition<'a>],
}

impl<'a> TransitionPolicy<'a> {
    /// No version is eligible: every recorded checksum must be the normalized
    /// one.
    pub const NONE: Self = Self { transitions: &[] };

    pub const fn new(transitions: &'a [RawChecksumTransition<'a>]) -> Self {
        Self { transitions }
    }

    /// The transition entry for `version`, if that version is eligible.
    pub fn for_version(&self, version: i64) -> Option<&'a RawChecksumTransition<'a>> {
        self.transitions.iter().find(|transition| transition.version == version)
    }
}

/// What the runner needs to know about the consumer's database.
///
/// Constructible in `const` context so a consumer can keep one
/// `static`/`const` next to its embedded migrators:
///
/// ```
/// use ah_db_migrations::MigrationConfig;
/// const CONFIG: MigrationConfig<'static> =
///     MigrationConfig::new(&["customers", "subscriptions"])
///         .with_tracking_table("billing_schema_migrations");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MigrationConfig<'a> {
    /// The table this consumer records its applied migrations in. Must be a
    /// plain identifier (`[A-Za-z_][A-Za-z0-9_]*`): it is interpolated into
    /// DDL and DML, and [`MigrationConfig::validate`] refuses anything else.
    /// Default [`DEFAULT_TRACKING_TABLE`]; see there for when to change it.
    pub tracking_table: &'a str,
    /// Product tables every legacy database of this consumer had from its
    /// very first migration. A database that has **all** of them but no
    /// tracking table at all is a legacy database whose metadata was lost
    /// ([`LegacyEvidence::UntrackedProductTables`]). An empty list disables
    /// that evidence: a database is then legacy only by a legacy tracking
    /// table.
    pub product_marker_tables: &'a [&'a str],
    /// Tracking tables of retired runners. The presence of any of them marks
    /// a legacy database ([`LegacyEvidence::LegacyTrackingTable`]). Default
    /// [`DEFAULT_LEGACY_TRACKING_TABLES`].
    pub legacy_tracking_tables: &'a [&'a str],
    /// Raw-byte checksum transition data; [`TransitionPolicy::NONE`] by
    /// default.
    pub transition: TransitionPolicy<'a>,
    /// Versions a consumer may apply out of order: a pending migration whose
    /// version is listed here is applied even when a higher version is already
    /// recorded, instead of being refused as back-dated. Empty by default, so
    /// every pending migration below an applied one is refused. A consumer
    /// sets this only for a migration that already reached a released
    /// database in that order and can no longer be renumbered; each entry is
    /// an explicit, operator-approved exception (`docs/Database-Migrations.md`
    /// rule 2).
    pub back_dated_allowance: &'a [i64],
}

impl<'a> MigrationConfig<'a> {
    /// A configuration with the default tracking table, the default legacy
    /// tracking tables and no transition.
    pub const fn new(product_marker_tables: &'a [&'a str]) -> Self {
        Self {
            tracking_table: DEFAULT_TRACKING_TABLE,
            product_marker_tables,
            legacy_tracking_tables: DEFAULT_LEGACY_TRACKING_TABLES,
            transition: TransitionPolicy::NONE,
            back_dated_allowance: &[],
        }
    }

    pub const fn with_tracking_table(mut self, tracking_table: &'a str) -> Self {
        self.tracking_table = tracking_table;
        self
    }

    pub const fn with_legacy_tracking_tables(mut self, tables: &'a [&'a str]) -> Self {
        self.legacy_tracking_tables = tables;
        self
    }

    pub const fn with_transition(mut self, transition: TransitionPolicy<'a>) -> Self {
        self.transition = transition;
        self
    }

    pub const fn with_back_dated_allowance(mut self, versions: &'a [i64]) -> Self {
        self.back_dated_allowance = versions;
        self
    }

    /// Refuse a configuration the runner could not act on safely: a tracking
    /// table name that is not a plain identifier (it is interpolated into
    /// SQL), or one that is also listed as a legacy tracking table or a
    /// product marker table (the classification would then contradict
    /// itself on every database). Every entry point calls this first.
    pub fn validate(&self) -> Result<()> {
        if !is_plain_identifier(self.tracking_table) {
            return Err(Error::Config(format!(
                "tracking table `{}` is not a plain SQL identifier ([A-Za-z_][A-Za-z0-9_]*)",
                self.tracking_table
            )));
        }
        if self.legacy_tracking_tables.contains(&self.tracking_table) {
            return Err(Error::Config(format!(
                "tracking table `{}` is also listed as a legacy tracking table",
                self.tracking_table
            )));
        }
        if self.product_marker_tables.contains(&self.tracking_table) {
            return Err(Error::Config(format!(
                "tracking table `{}` is also listed as a product marker table",
                self.tracking_table
            )));
        }
        for transition in self.transition.transitions {
            for pinned in transition.raw_checksums_hex {
                let well_formed = pinned.len() == crate::CHECKSUM_LEN * 2
                    && pinned.bytes().all(|byte| byte.is_ascii_hexdigit());
                if !well_formed {
                    return Err(Error::Config(format!(
                        "raw checksum `{pinned}` for the transition of migration {} is not a \
                         {}-character hex SHA-384",
                        transition.version,
                        crate::CHECKSUM_LEN * 2
                    )));
                }
            }
        }
        Ok(())
    }

    /// Every table name the classification looks for, in a stable order:
    /// the tracking table, the legacy tracking tables, the marker tables.
    pub(crate) fn catalog_names(&self) -> Vec<String> {
        std::iter::once(self.tracking_table)
            .chain(self.legacy_tracking_tables.iter().copied())
            .chain(self.product_marker_tables.iter().copied())
            .map(str::to_owned)
            .collect()
    }

    /// Derive the markers from the subset of [`catalog_names`] that exists.
    ///
    /// [`catalog_names`]: MigrationConfig::catalog_names
    pub(crate) fn markers_from_present(&self, present: &[String]) -> SchemaMarkers {
        let has = |table: &str| present.iter().any(|name| name == table);
        SchemaMarkers {
            has_tracking_table: has(self.tracking_table),
            legacy_tracking_tables_present: self
                .legacy_tracking_tables
                .iter()
                .filter(|table| has(table))
                .map(|table| table.to_string())
                .collect(),
            // An empty marker list must not make every untracked database
            // legacy: `all` over nothing is vacuously true.
            has_product_marker_tables: !self.product_marker_tables.is_empty()
                && self.product_marker_tables.iter().all(|table| has(table)),
        }
    }
}

fn is_plain_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(first) if first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Why a database was classified as legacy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LegacyEvidence {
    /// The database carries the named tracking table of a retired runner
    /// (by default SQLx's `_sqlx_migrations`).
    LegacyTrackingTable(String),
    /// The database has the product's marker tables but no tracking table at
    /// all: a database whose migration metadata was lost.
    UntrackedProductTables {
        marker_tables: Vec<String>,
        /// The tracking table that was looked for and not found.
        tracking_table: String,
    },
}

impl fmt::Display for LegacyEvidence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LegacyTrackingTable(table) => {
                write!(f, "it has the retired `{table}` tracking table")
            }
            Self::UntrackedProductTables {
                marker_tables,
                tracking_table,
            } => write!(
                f,
                "it has product tables ({}) but no `{tracking_table}` tracking table",
                marker_tables.join(", ")
            ),
        }
    }
}

/// Which generation of the schema a database carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchemaGeneration {
    /// No product schema and no tracking table: a fresh database, or one
    /// holding only foreign (for example another consumer's) objects.
    Empty,
    /// Tracked by the consumer's tracking table. Never recreated automatically.
    Current,
    /// Migrated by a retired runner. Recreated before use.
    Legacy(LegacyEvidence),
}

/// Raw catalog facts the classification is derived from, as read by
/// [`sqlite_schema_markers`](crate::sqlite_schema_markers) /
/// [`postgres_schema_markers`](crate::postgres_schema_markers).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SchemaMarkers {
    /// The consumer's tracking table exists.
    pub has_tracking_table: bool,
    /// The legacy tracking tables that exist, in configuration order.
    pub legacy_tracking_tables_present: Vec<String>,
    /// Every product marker table exists (always `false` when none is
    /// configured).
    pub has_product_marker_tables: bool,
}

impl SchemaMarkers {
    /// Classify a database from its catalog markers.
    ///
    /// A database that has the current tracking table is never legacy, even if
    /// a stray legacy tracking table is also present; that combination is
    /// refused instead of guessed at, because it means two different migrators
    /// wrote to the same database and neither history can be trusted.
    pub fn classify(&self, config: &MigrationConfig<'_>) -> Result<SchemaGeneration> {
        if self.has_tracking_table {
            if let Some(legacy) = self.legacy_tracking_tables_present.first() {
                return Err(Error::Legacy(format!(
                    "database has both `{}` and the retired `{legacy}` tracking table; refusing \
                     to guess which history is authoritative. Drop the `{legacy}` table manually \
                     if the current schema is known to be intact",
                    config.tracking_table
                )));
            }
            return Ok(SchemaGeneration::Current);
        }
        if let Some(legacy) = self.legacy_tracking_tables_present.first() {
            return Ok(SchemaGeneration::Legacy(
                LegacyEvidence::LegacyTrackingTable(legacy.clone()),
            ));
        }
        if self.has_product_marker_tables {
            return Ok(SchemaGeneration::Legacy(
                LegacyEvidence::UntrackedProductTables {
                    marker_tables: config
                        .product_marker_tables
                        .iter()
                        .map(|t| t.to_string())
                        .collect(),
                    tracking_table: config.tracking_table.to_string(),
                },
            ));
        }
        Ok(SchemaGeneration::Empty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: MigrationConfig<'static> = MigrationConfig::new(&["sessions", "tasks"]);

    fn markers(tracking: bool, legacy: &[&str], product: bool) -> SchemaMarkers {
        SchemaMarkers {
            has_tracking_table: tracking,
            legacy_tracking_tables_present: legacy.iter().map(|t| t.to_string()).collect(),
            has_product_marker_tables: product,
        }
    }

    #[test]
    fn classification_prefers_current_tracking_table() {
        assert_eq!(
            markers(true, &[], true).classify(&CONFIG).unwrap(),
            SchemaGeneration::Current
        );
        assert_eq!(
            markers(false, &["_sqlx_migrations"], true).classify(&CONFIG).unwrap(),
            SchemaGeneration::Legacy(LegacyEvidence::LegacyTrackingTable(
                "_sqlx_migrations".into()
            ))
        );
        let untracked = markers(false, &[], true).classify(&CONFIG).unwrap();
        assert_eq!(
            untracked,
            SchemaGeneration::Legacy(LegacyEvidence::UntrackedProductTables {
                marker_tables: vec!["sessions".into(), "tasks".into()],
                tracking_table: DEFAULT_TRACKING_TABLE.into(),
            })
        );
        let SchemaGeneration::Legacy(evidence) = untracked else {
            unreachable!()
        };
        assert_eq!(
            evidence.to_string(),
            "it has product tables (sessions, tasks) but no `ah_schema_migrations` tracking table"
        );
        assert_eq!(
            markers(false, &[], false).classify(&CONFIG).unwrap(),
            SchemaGeneration::Empty
        );
        let both = markers(true, &["_sqlx_migrations"], true)
            .classify(&CONFIG)
            .unwrap_err()
            .to_string();
        assert!(both.contains("both"), "{both}");
        assert!(both.contains("`ah_schema_migrations`"), "{both}");
        assert!(both.contains("`_sqlx_migrations`"), "{both}");
    }

    #[test]
    fn markers_are_derived_from_the_configured_names() {
        let config = MigrationConfig::new(&["customers", "subscriptions"])
            .with_tracking_table("billing_schema_migrations")
            .with_legacy_tracking_tables(&["_sqlx_migrations", "old_billing_migrations"]);
        assert_eq!(
            config.catalog_names(),
            vec![
                "billing_schema_migrations",
                "_sqlx_migrations",
                "old_billing_migrations",
                "customers",
                "subscriptions",
            ]
        );
        let present =
            |names: &[&str]| -> Vec<String> { names.iter().map(|name| name.to_string()).collect() };
        assert_eq!(
            config.markers_from_present(&present(&["customers", "old_billing_migrations"])),
            markers(false, &["old_billing_migrations"], false)
        );
        assert_eq!(
            config.markers_from_present(&present(&["customers", "subscriptions"])),
            markers(false, &[], true)
        );
        assert_eq!(
            config.markers_from_present(&present(&["billing_schema_migrations", "customers"])),
            markers(true, &[], false)
        );
        // Both legacy tables present: reported in configuration order.
        assert_eq!(
            config.markers_from_present(&present(&["old_billing_migrations", "_sqlx_migrations"])),
            markers(
                false,
                &["_sqlx_migrations", "old_billing_migrations"],
                false
            )
        );
    }

    #[test]
    fn empty_marker_list_never_yields_untracked_evidence() {
        let config = MigrationConfig::new(&[]);
        let markers = config.markers_from_present(&["anything".to_string()]);
        assert!(!markers.has_product_marker_tables);
        assert_eq!(markers.classify(&config).unwrap(), SchemaGeneration::Empty);
    }

    #[test]
    fn validation_refuses_unsafe_or_contradictory_configurations() {
        assert!(CONFIG.validate().is_ok());
        for bad in ["", "1abc", "a-b", "a b", "x; DROP TABLE y", "a\"b", "é"] {
            let error = CONFIG.with_tracking_table(bad).validate().unwrap_err();
            assert!(matches!(error, Error::Config(_)), "{bad}: {error}");
            assert!(
                error.to_string().contains("plain SQL identifier"),
                "{error}"
            );
        }
        let error = CONFIG.with_tracking_table("_sqlx_migrations").validate().unwrap_err();
        assert!(
            error.to_string().contains("legacy tracking table"),
            "{error}"
        );
        let error = CONFIG.with_tracking_table("tasks").validate().unwrap_err();
        assert!(
            error.to_string().contains("product marker table"),
            "{error}"
        );
        let error = CONFIG
            .with_transition(TransitionPolicy::new(&[RawChecksumTransition {
                version: 1,
                raw_checksums_hex: &["not-hex"],
            }]))
            .validate()
            .unwrap_err();
        assert!(error.to_string().contains("hex SHA-384"), "{error}");
        // A well-formed transition passes.
        let pinned = "ab".repeat(48);
        let accepted = [pinned.as_str()];
        let transitions = [RawChecksumTransition {
            version: 1,
            raw_checksums_hex: &accepted,
        }];
        let ok = CONFIG.with_transition(TransitionPolicy::new(&transitions));
        assert!(ok.validate().is_ok());
        assert_eq!(ok.transition.for_version(1).map(|t| t.version), Some(1));
        assert!(ok.transition.for_version(2).is_none());
    }
}
