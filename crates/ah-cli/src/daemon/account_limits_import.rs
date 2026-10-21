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
//! Until milestone AL9 the existing writers still replace the snapshot, and a
//! replaced snapshot (a new `observed_at`) derives a new id, so it is
//! imported once as well and merged at the lowest source rank.
//!
//! The import never fails the daemon and never writes `accounts.toml`: a
//! missing or unreadable registry, an unresolvable device identity or a
//! database error is logged and the daemon serves on.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use tracing::{debug, info, warn};

/// Run the import in the background against the daemon database at
/// `database_path`. The returned task never fails.
pub fn spawn_legacy_import(database_path: PathBuf) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        match run_legacy_import(&database_path).await {
            Ok(Some(report)) => info!(
                windows_recorded = report.windows_recorded,
                windows_already_recorded = report.windows_already_recorded,
                facts_written = report.facts_written,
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
/// API lists (milestone AL3).
pub fn daemon_credentials_config() -> Result<ah_credentials::CredentialsConfig> {
    let config = crate::config::load_config(None, None, None)
        .context("load configuration for the account limits registry")?;
    credentials_config_of(&config)
}

/// This host's device id, under which the daemon's server derives the
/// account limits credential facts of its registry (milestone AL6,
/// `ah_rest_server::account_limits_facts`).
pub fn daemon_device_id() -> Result<String> {
    let config = crate::config::load_config(None, None, None)
        .context("load configuration for the account limits device id")?;
    crate::servers_proxy::this_device_id(&config).context("resolve this device's identity")
}

fn credentials_config_of(
    config: &crate::config::ConfigResult,
) -> Result<ah_credentials::CredentialsConfig> {
    let mut credentials = ah_credentials::CredentialsConfig::from_resolved_config(
        &config.resolved_json,
        crate::config::base_config_dir(&config.paths),
    )
    .context("resolve the credentials configuration")?;
    if credentials.base_config_dir.is_none() {
        credentials.base_config_dir = Some(crate::config::base_config_dir(&config.paths));
    }
    Ok(credentials)
}

/// Read the registry this daemon's configuration names, and record its
/// snapshot as observations of this device. `None` when there is nothing to
/// import.
async fn run_legacy_import(database_path: &Path) -> Result<Option<ah_local_db::ImportReport>> {
    let config = crate::config::load_config(None, None, None)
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

    let database = ah_local_db::Database::open_sqlite_path(database_path, &Default::default())
        .await
        .with_context(|| format!("open the daemon database at {}", database_path.display()))?;
    let store = ah_local_db::AccountLimitStore::new(database.pool());
    let report = store
        .record_import(
            ah_local_db::DEFAULT_TENANT_ID,
            &import.windows,
            &import.facts,
            chrono::Utc::now().timestamp_millis(),
        )
        .await
        .context("record the imported observations")?;
    Ok(Some(report))
}
