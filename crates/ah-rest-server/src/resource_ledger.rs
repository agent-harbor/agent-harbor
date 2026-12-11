// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The host's resource-intent ledger, for the REST server's intent writers
//! (`POST /branches`, `DELETE /branches/{id}`, the session snapshot intents).
//!
//! The intents name this host's ZFS datasets, AgentHarborFS branches and
//! workspaces: they are the host's own (row 6 of FHA-M4's `daemon.sqlite`
//! table), and the daemon's local reconciler reads them from its file. On a
//! hub whose state is in PostgreSQL the REST server's `state.db` is the
//! hub's database, so the writers use this ledger instead, and a hub's server
//! given no host ledger refuses rather than write the hub's database
//! (`issues/2026-12-09-on-a-postgresql-hub-the-resource-intent-writers-use-the-local-file-and-the-reconciler-reads-postgresql.org`).

use std::sync::Arc;

use ah_local_db::Database;
use anyhow::Context as _;

use crate::config::ServerConfig;
use crate::error::ServerError;
use crate::state::AppState;

/// The ledger `config` names: the host file when given, else the state
/// database where it is SQLite (a SQLite host, a standalone server, tests),
/// else none (a single-owner PostgreSQL server given no host ledger).
///
/// # Errors
///
/// The host file could not be opened.
pub async fn open(
    config: &ServerConfig,
    state_db: &Arc<Database>,
) -> anyhow::Result<Option<Arc<Database>>> {
    if let Some(path) = &config.host_resource_ledger {
        let ledger = Database::open_sqlite_path(path, &ah_local_db::PoolConfig::default())
            .await
            .with_context(|| format!("open the host resource ledger {}", path.display()))?;
        return Ok(Some(Arc::new(ledger)));
    }
    Ok((!config.single_owner_postgres).then(|| Arc::clone(state_db)))
}

/// The ledger the intent writers use, or the refusal of a single-owner
/// PostgreSQL server that was given none.
///
/// # Errors
///
/// [`ServerError::Internal`] when there is no host ledger.
pub fn require(state: &AppState) -> Result<&Database, ServerError> {
    state.resource_ledger.as_deref().ok_or_else(|| {
        ServerError::Internal(
            "configuration error of this hub: its REST server runs in single-owner PostgreSQL \
             mode but was given no host resource ledger (the daemon's daemon.sqlite, \
             ServerConfig::host_resource_ledger), and a resource intent is never recorded in \
             the hub's PostgreSQL database"
                .to_string(),
        )
    })
}
