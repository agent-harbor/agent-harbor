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

use std::path::{Path, PathBuf};

use ah_config_types::key_scopes::LayerClass;
use anyhow::{Context as _, Result};
use config_core::LayerLoadErrorKind;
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

/// The credentials configuration of the registry this host's configuration
/// names: the registry the import reads, the one the account limits REST API
/// lists (milestone AL3), and the one a local sandbox hides
/// (`crate::credentials::sandbox_hiding`). The host's configuration
/// ([`crate::config::load_host_config`]), never the directory the process was
/// started in.
///
/// # Errors
///
/// When the configuration does not say which registry it is: the caller then
/// has no registry, not the default one.
pub fn daemon_credentials_config() -> Result<ah_credentials::CredentialsConfig> {
    credentials_config_of(&registry_host_config()?)
}

/// The host's configuration, for finding the credential registry. The load
/// error may quote a configuration value, so it goes to the debug log only.
fn registry_host_config() -> Result<crate::config::ConfigResult> {
    crate::config::load_host_config().map_err(|error| {
        debug!(error = %format!("{error:#}"), "cannot load the configuration");
        anyhow::anyhow!(
            "the credential registry is not known: the configuration that may name it \
             (credentials.storage-path) does not load"
        )
    })
}

/// Refuse a configuration that does not say where the registry is.
///
/// `config-core` drops a file it cannot load and goes on, so a `storage-path`
/// written there would read as unset. It also ignores a value of another kind
/// at or above a protected key (`storage-path` is one) and applies the rest of
/// the file, so such a value reads as unset exactly like a dropped file's.
/// Refused, therefore: a host file that is invalid or has a value ignored that
/// way, when it mentions the key (a plain substring test, deliberately loose,
/// as for `[llm-proxy]`) or can no longer be read, and a managed or user file
/// that cannot be read. Such a file that does not mention the key names no
/// registry, and an administrator's unreadable system file stops nobody's
/// launch, as for every other key. A `[credentials]` table with the key that
/// cannot be read, and a relative path, which would name another directory in
/// every process, are refused too.
fn refuse_unknown_registry(config: &crate::config::ConfigResult) -> Result<()> {
    for error in &config.layer_errors {
        let may_name_it = match error.kind {
            LayerLoadErrorKind::Invalid | LayerLoadErrorKind::ValueIgnored => {
                match std::fs::read_to_string(&error.path) {
                    Ok(text) => text.contains("storage-path") || text.contains("storage_path"),
                    Err(_) => true,
                }
            }
            LayerLoadErrorKind::Unreadable => error.scope != config_core::Scope::System,
        };
        if error.scope.layer_class() == LayerClass::Host && may_name_it {
            // `LayerLoadError`'s `Display` names the file and the fault's key
            // or position, never a value from it.
            anyhow::bail!(
                "the credential registry is not known: {error}; the file may set \
                 credentials.storage-path"
            );
        }
    }
    let Some(section) = config.resolved_json.get("credentials").filter(|s| !s.is_null()) else {
        return Ok(());
    };
    let path = section.get("storage-path").filter(|path| !path.is_null());
    if (path.is_some() || !section.is_object())
        && serde_json::from_value::<ah_credentials::CredentialsConfig>(section.clone()).is_err()
    {
        anyhow::bail!(
            "the credential registry is not known: the [credentials] configuration that names \
             it cannot be read"
        );
    }
    if let Some(path) = path.and_then(serde_json::Value::as_str) {
        anyhow::ensure!(
            Path::new(path).is_absolute(),
            "credentials.storage-path must be an absolute path, got {path:?}"
        );
    }
    Ok(())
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
    refuse_unknown_registry(config)?;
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
async fn run_legacy_import(database_path: &Path) -> Result<Option<LegacyImportReport>> {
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
