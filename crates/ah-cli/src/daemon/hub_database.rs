// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which database holds the hub's own state: the daemon's SQLite file, or, when
//! the hub's configuration explicitly selects it, one PostgreSQL database in the
//! **single-owner PostgreSQL** deployment mode.
//!
//! The specification is `specs/One-Click-Cloud-Launchers.md` § Database Profile
//! Selection ("Single-owner PostgreSQL mode") and `specs/CLI/server.md`
//! (`ah server start`, environment).
//!
//! The selector is the environment variable [`HUB_POSTGRES_URL_ENV`]
//! (`AH_HUB_POSTGRES_URL`). It is the only selector: the daemon's database path
//! (`AH_DAEMON_DB_PATH`, `--db-path`) names a file and is never reinterpreted as
//! a URL, and a PostgreSQL URL anywhere else keeps its existing meaning (the
//! hosted multi-tenant path, or the shared fleet-gateway database). That is what
//! keeps the mode from changing any deployment that does not ask for it.
//!
//! Every store the daemon opens on "its own database" goes through
//! [`HubDatabase::open`], so the REST server, the executor lease and presence
//! stores, the shard coordinator, the command worker and the reconcilers all
//! read and write the same database as the REST server does.

use std::path::PathBuf;

use ah_local_db::{Database, PoolConfig};

/// The environment variable that selects single-owner PostgreSQL mode: the
/// PostgreSQL URL of the hub's own database, for example
/// `postgresql:///ah?host=/run/postgresql&user=ah` (the local socket with peer
/// authentication, which the NixOS appliance uses).
pub use ah_domain_types::hub_mode::HUB_POSTGRES_URL_ENV;

/// A refusal to resolve the hub's database. Always fatal at startup: a hub that
/// was asked for PostgreSQL must never come up on SQLite instead.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HubDatabaseError {
    /// The selector is set but empty.
    #[error(
        "{HUB_POSTGRES_URL_ENV} is set but empty. Set it to the hub's PostgreSQL URL, or unset it \
         to keep the hub's state in its SQLite database"
    )]
    Empty,
    /// The selector is not a PostgreSQL URL.
    #[error(
        "{HUB_POSTGRES_URL_ENV} must be a postgres:// or postgresql:// URL, got `{0}`. The hub \
         does not fall back to SQLite when PostgreSQL was selected"
    )]
    NotPostgres(String),
}

/// The database the hub keeps its own state in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HubDatabase {
    /// The daemon's SQLite file (the default).
    Sqlite { path: PathBuf },
    /// One PostgreSQL database, opened in single-owner mode
    /// ([`Database::open_single_owner_postgres`]).
    SingleOwnerPostgres { url: String },
}

impl HubDatabase {
    /// Resolve from an environment lookup (injectable, so tests need not touch
    /// the process environment) and the SQLite path used when PostgreSQL is not
    /// selected.
    pub fn from_lookup(
        lookup: impl Fn(&str) -> Option<String>,
        sqlite_path: PathBuf,
    ) -> Result<Self, HubDatabaseError> {
        // The one predicate a writer with no daemon asks too
        // (`ah_domain_types::hub_mode`), so the two cannot disagree.
        if !ah_domain_types::hub_mode::selects_single_owner_postgres(&lookup) {
            return Ok(Self::Sqlite { path: sqlite_path });
        }
        match lookup(HUB_POSTGRES_URL_ENV) {
            None => unreachable!("selects_single_owner_postgres found {HUB_POSTGRES_URL_ENV} set"),
            Some(raw) => {
                let url = raw.trim();
                if url.is_empty() {
                    return Err(HubDatabaseError::Empty);
                }
                if !ah_rest_server::config::is_postgres(url) {
                    return Err(HubDatabaseError::NotPostgres(
                        ah_rest_server::config::redact_url_credentials(url),
                    ));
                }
                Ok(Self::SingleOwnerPostgres {
                    url: url.to_string(),
                })
            }
        }
    }

    /// [`Self::from_lookup`] over the process environment.
    pub fn from_process_env(sqlite_path: PathBuf) -> Result<Self, HubDatabaseError> {
        // Through `server_secrets::var`: the database URLs are secrets the
        // daemon took out of its environment at start-up.
        Self::from_lookup(
            |name| ah_proc_contain::server_secrets::var(name).ok(),
            sqlite_path,
        )
    }

    /// Whether single-owner PostgreSQL mode is selected.
    pub fn is_single_owner_postgres(&self) -> bool {
        matches!(self, Self::SingleOwnerPostgres { .. })
    }

    /// The database URL `Database` opens.
    pub fn url(&self) -> String {
        match self {
            Self::Sqlite { path } => format!("sqlite:{}", path.display()),
            Self::SingleOwnerPostgres { url } => url.clone(),
        }
    }

    /// The same URL with any password removed, for logs.
    pub fn redacted_url(&self) -> String {
        ah_rest_server::config::redact_url_credentials(&self.url())
    }

    /// The pool every daemon-side open of the hub's database uses.
    ///
    /// The daemon opens its database about ten times, each with its own pool.
    /// SQLite bounds each at four connections to limit descriptors on one file.
    /// PostgreSQL bounds each at three, so the opens together stay well inside
    /// a server's default `max_connections` of 100 alongside the REST server's
    /// own pool and PgBouncer.
    pub fn pool_config(&self) -> PoolConfig {
        PoolConfig {
            max_connections: if self.is_single_owner_postgres() {
                3
            } else {
                4
            },
            ..Default::default()
        }
    }

    /// Open the hub's database: migrated, and in single-owner mode with the
    /// single-owner org-context provider attached.
    pub async fn open(&self) -> ah_local_db::Result<Database> {
        match self {
            Self::Sqlite { .. } => Database::open(&self.url(), &self.pool_config()).await,
            Self::SingleOwnerPostgres { url } => {
                Database::open_single_owner_postgres(url, &self.pool_config()).await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup(value: Option<&'static str>) -> impl Fn(&str) -> Option<String> {
        move |name| {
            assert_eq!(
                name, HUB_POSTGRES_URL_ENV,
                "only the explicit selector is read"
            );
            value.map(str::to_string)
        }
    }

    #[test]
    fn unset_selector_keeps_the_sqlite_file() {
        let db =
            HubDatabase::from_lookup(lookup(None), "/var/lib/ah/db/daemon.sqlite".into()).unwrap();
        assert_eq!(db.url(), "sqlite:/var/lib/ah/db/daemon.sqlite");
        assert!(!db.is_single_owner_postgres());
        assert_eq!(db.pool_config().max_connections, 4);
    }

    #[test]
    fn a_postgres_url_selects_single_owner_mode() {
        let db = HubDatabase::from_lookup(
            lookup(Some("  postgresql:///ah?host=/run/postgresql&user=ah ")),
            "/unused.sqlite".into(),
        )
        .unwrap();
        assert!(db.is_single_owner_postgres());
        assert_eq!(db.url(), "postgresql:///ah?host=/run/postgresql&user=ah");
        assert_eq!(db.pool_config().max_connections, 3);
    }

    #[test]
    fn an_empty_or_non_postgres_selector_is_refused_not_ignored() {
        let sqlite = || PathBuf::from("/unused.sqlite");
        assert_eq!(
            HubDatabase::from_lookup(lookup(Some("  ")), sqlite()),
            Err(HubDatabaseError::Empty)
        );
        let refused = HubDatabase::from_lookup(lookup(Some("sqlite:/x/y.sqlite")), sqlite())
            .expect_err("a SQLite URL is not a PostgreSQL selection");
        assert!(matches!(refused, HubDatabaseError::NotPostgres(_)));
        // A password never reaches the message.
        let refused = HubDatabase::from_lookup(lookup(Some("mysql://u:hunter2@h/db")), sqlite())
            .expect_err("not PostgreSQL");
        assert!(!refused.to_string().contains("hunter2"), "{refused}");
    }

    #[test]
    fn the_database_path_is_never_read_as_a_url() {
        // `AH_DAEMON_DB_PATH` naming a postgres URL must not select the mode:
        // the lookup is asked for nothing but the explicit selector (asserted in
        // `lookup`), and the SQLite path is carried through untouched.
        let db = HubDatabase::from_lookup(lookup(None), "postgres://x/y".into()).unwrap();
        assert!(!db.is_single_owner_postgres());
    }
}
