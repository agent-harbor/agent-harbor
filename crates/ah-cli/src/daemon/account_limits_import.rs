// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The one-time import of the `accounts.toml` usage snapshot into the
//! daemon database's account limits store, run at daemon start
//! (`specs/Account-Limits-Dashboard.md` § What happens to the `accounts.toml`
//! snapshot; milestone AL1).
//!
//! `ah_credentials::account_limits::legacy_import` reads the registry and
//! produces the observations; this module records them with
//! `ah_local_db::AccountLimitStore::record_import`. The observation ids are
//! derived from `(account_id, observed_at)`, so every later start records
//! nothing new; running on every start is what makes the import happen "on
//! the first daemon start after the migration" without a marker of its own.
//!
//! Once the store holds a snapshot, it is removed from `accounts.toml`
//! (`ah_credentials::account_limits::clear_imported_snapshots`, milestone
//! AL9): nothing writes the snapshot any more, so a saved registry then has no
//! `rate-limits` table, and every other field is kept. A snapshot that changed
//! after the import read it is kept for the next start.
//!
//! The import never fails the daemon: a missing or unreadable registry, an
//! unresolvable device identity or a database error is logged and the daemon
//! serves on, and `accounts.toml` is only changed after the store recorded
//! the snapshots.

use anyhow::{Context as _, Result};
use tracing::{debug, info, warn};

/// Run the import in the background against the hub's own database, as
/// `database` resolves it: the daemon's SQLite file, or on a hub in the
/// single-owner PostgreSQL mode the hub's PostgreSQL database, which holds the
/// account limits store there (FHA-M4; `specs/Auto-Daemonization.md` § "Work
/// that runs once per host"), so the per-host file is never opened for it.
/// The import is idempotent, so every replica of a hub may run it. The
/// returned task never fails.
pub fn spawn_legacy_import(
    database: crate::daemon::hub_database::HubDatabase,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        match run_legacy_import(&database).await {
            Ok(Some(report)) => info!(
                windows_recorded = report.windows_recorded,
                windows_already_recorded = report.windows_already_recorded,
                facts_written = report.facts_written,
                snapshots_cleared = report.snapshots_cleared,
                "account limits: imported the accounts.toml usage snapshot"
            ),
            Ok(None) => debug!("account limits: no accounts.toml usage snapshot to import"),
            Err(err) => warn!(
                error = %format!("{err:#}"),
                "account limits: could not import the accounts.toml usage snapshot"
            ),
        }
    })
}

/// The credentials configuration of the registry this daemon's configuration
/// names: the registry the import reads, and the one the account limits REST
/// API lists (milestone AL3). The host's configuration
/// ([`crate::config::load_host_config`]), never the directory the daemon was
/// started in.
pub fn daemon_credentials_config() -> Result<ah_credentials::CredentialsConfig> {
    let config = crate::config::load_host_config()
        .context("load configuration for the account limits registry")?;
    credentials_config_of(&config)
}

/// This host's device id, under which the daemon's server derives the
/// account limits credential facts of its registry (milestone AL6,
/// `ah_rest_server::account_limits_facts`).
pub fn daemon_device_id() -> Result<String> {
    // Milestone AL16: a test that runs two daemons on one host gives each its
    // own device id; only a `test-support` build reads the override
    // (`ah_account_limits::sync_test_support`).
    if let Some(device_id) = ah_account_limits::sync_test_support::device_id_override() {
        return Ok(device_id);
    }
    let config = crate::config::load_host_config()
        .context("load configuration for the account limits device id")?;
    crate::servers_proxy::this_device_id(&config).context("resolve this device's identity")
}

fn credentials_config_of(
    config: &crate::config::ConfigResult,
) -> Result<ah_credentials::CredentialsConfig> {
    let mut credentials = ah_credentials::CredentialsConfig::from_resolved_config(
        &config.resolved_json,
        &config.provenance,
        crate::config::base_config_dir(&config.paths),
    )
    .context("resolve the credentials configuration")?;
    if credentials.base_config_dir.is_none() {
        credentials.base_config_dir = Some(crate::config::base_config_dir(&config.paths));
    }
    Ok(credentials)
}

/// What one import did.
struct LegacyImportReport {
    windows_recorded: usize,
    windows_already_recorded: usize,
    facts_written: usize,
    /// Accounts whose recorded snapshot was removed from `accounts.toml`.
    snapshots_cleared: usize,
}

/// Read the registry this daemon's configuration names, record its snapshot
/// as observations of this device, then remove the recorded snapshots from
/// `accounts.toml`. `None` when there is nothing to import.
async fn run_legacy_import(
    hub_database: &crate::daemon::hub_database::HubDatabase,
) -> Result<Option<LegacyImportReport>> {
    let config = crate::config::load_host_config()
        .context("load configuration for the account limits import")?;
    let credentials = credentials_config_of(&config)?;
    let registry = ah_credentials::storage::load_registry(&credentials)
        .await
        .context("load the account registry")?;
    let device_id =
        crate::servers_proxy::this_device_id(&config).context("resolve this device's identity")?;
    let import = ah_credentials::account_limits::legacy_import(&registry, &device_id);
    if import.windows.is_empty() && import.facts.is_empty() {
        return Ok(None);
    }

    let database = hub_database
        .open()
        .await
        .with_context(|| format!("open the hub database ({})", hub_database.redacted_url()))?;
    let store = ah_local_db::AccountLimitStore::for_database(&database);
    let report = store
        .record_import(
            ah_local_db::DEFAULT_TENANT_ID,
            &import.windows,
            &import.facts,
            chrono::Utc::now().timestamp_millis(),
        )
        .await
        .context("record the imported observations")?;
    database.close().await;
    let snapshots_cleared =
        ah_credentials::account_limits::clear_imported_snapshots(&credentials, &import)
            .await
            .context("remove the imported usage snapshots from accounts.toml")?;
    Ok(Some(LegacyImportReport {
        windows_recorded: report.windows_recorded,
        windows_already_recorded: report.windows_already_recorded,
        facts_written: report.facts_written,
        snapshots_cleared,
    }))
}
