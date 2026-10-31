// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Starts the account limits server synchronization in a **device daemon**
//! (`specs/Account-Limits-Dashboard.md` § Multi-device synchronization;
//! milestone AL16). The worker itself is
//! [`ah_rest_server::account_limits::sync`]; this module injects:
//!
//! * the server, re-read before every round from
//!   `credentials.account-limits.sync-server` in the **user** configuration
//!   only, the file that also holds the `[servers.<name>]` catalog the value
//!   names. A repository's or project's configuration cannot set it: it
//!   chooses where the operator's account names and usage go. A URL is
//!   refused: only a catalog entry carries the server's credential;
//! * the credential, from [`crate::server_access::resolve_server_access`]:
//!   the stored `ah login` session (renewed when expired or refused), else
//!   the catalog entry's API key. The server takes this device's identity
//!   from it: a named per-client API key, or a session exchanged for one, to
//!   which the device id this daemon names in `X-AH-Device-Id` is bound;
//! * this host's device id (as the scheduler's), the daemon database and the
//!   system clock (in a `test-support` build, offset by
//!   `ah_account_limits::sync_test_support::CLOCK_OFFSET_ENV`).
//!
//! The worker runs in every device daemon and publishes `local` until a
//! `sync-server` is configured, so enabling sync needs no restart. A daemon
//! whose device id or database cannot be resolved runs no worker and serves
//! on; the reason is logged.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_rest_api_contract::{
    ACCOUNT_LIMIT_LOCAL_SEQ_CONFLICT, ACCOUNT_LIMIT_OBSERVATIONS_BATCH_PATH,
    ACCOUNT_LIMITS_DEVICE_ID_HEADER, ACCOUNT_LIMITS_SYNC_WINDOWS_PATH, AccountLimitObservationsAck,
    AccountLimitObservationsBatch, AccountLimitObservationsConflict, AccountLimitsSyncWindows,
};
use ah_rest_client::{RestClient, RestClientError};
use ah_rest_server::account_limits::sync::{
    DaemonMembers, SyncError, SyncStatusHandle, SyncTarget, SyncTransport, SyncWorker,
    SyncWorkerDeps, SyncWorkerHandle, TargetResolution, spawn_sync_worker,
};
use anyhow::{Context as _, Result};
use async_trait::async_trait;
use tracing::warn;

/// The user configuration key naming the sync server.
pub const SYNC_SERVER_KEY: &str = "credentials.account-limits.sync-server";

/// How long establishing a connection to the server may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// The longest one request may take; a server that accepted the connection
/// and never answers fails the round instead of holding it.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Start the worker against the daemon database at `database_path`,
/// publishing into `status`. `None` (logged) when it cannot be set up; the
/// daemon serves on.
pub async fn start(
    database_path: &Path,
    status: SyncStatusHandle,
    refresh: ah_rest_server::account_limits::manual::ManualRefresh,
) -> Option<SyncWorkerHandle> {
    match build(database_path, status, refresh).await {
        Ok(worker) => Some(spawn_sync_worker(worker)),
        Err(error) => {
            warn!(
                error = %format!("{error:#}"),
                "account limits: the server sync worker is not running"
            );
            None
        }
    }
}

async fn build(
    database_path: &Path,
    status: SyncStatusHandle,
    refresh: ah_rest_server::account_limits::manual::ManualRefresh,
) -> Result<SyncWorker> {
    let device_id = crate::daemon::account_limits_import::daemon_device_id()?;
    if let Some(parent) = database_path.parent() {
        std::fs::create_dir_all(parent).with_context(|| {
            format!("create the daemon database directory {}", parent.display())
        })?;
    }
    let database = Arc::new(
        ah_local_db::Database::open_sqlite_path(database_path, &Default::default())
            .await
            .with_context(|| format!("open the daemon database {}", database_path.display()))?,
    );
    let resolver = Arc::new(TargetResolver::default());
    Ok(SyncWorker::new(SyncWorkerDeps {
        database,
        org_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
        device_id,
        targets: Arc::new(move || resolver.resolve()),
        clock: Arc::new(|| {
            chrono::Utc::now()
                .timestamp_millis()
                .saturating_add(ah_account_limits::sync_test_support::clock_offset_ms())
        }),
        status,
        // Milestone AL39: the registry's accounts (names and agents only)
        // and the scheduler's refreshes, pushed beside the windows.
        members: Some(Arc::new(DaemonMembers {
            registry: crate::daemon::account_limits_import::daemon_credentials_config()
                .inspect_err(|err| {
                    warn!(
                        error = %format!("{err:#}"),
                        "account limits sync: no credential registry; no roster is pushed"
                    );
                })
                .ok(),
            refresh,
        })),
    }))
}

/// Resolves the configured server each round, keeping the client (and its
/// renewed credential) while the configured name and the catalog's URL stay
/// the same.
#[derive(Default)]
struct TargetResolver {
    cached: Mutex<Option<(String, String, SyncTarget)>>,
}

impl TargetResolver {
    fn resolve(&self) -> TargetResolution {
        let context = crate::server_access::ServerAccessContext::discover();
        let name = match configured_sync_server(&context.user_config_path) {
            Ok(Some(name)) => name,
            Ok(None) => {
                *self.cached.lock().unwrap_or_else(|poison| poison.into_inner()) = None;
                return TargetResolution::Off;
            }
            Err(error) => {
                warn!(error = %format!("{error:#}"), "account limits sync: {SYNC_SERVER_KEY}");
                return TargetResolution::Invalid {
                    server_id: "(invalid)".to_string(),
                    error: SyncError::NotConfigured,
                };
            }
        };
        let access = match crate::server_access::resolve_server_access(&name, &context) {
            Ok(access) => access,
            Err(error) => {
                warn!(
                    error = %format!("{error:#}"),
                    server = %name,
                    "account limits sync: the sync server is not in the catalog"
                );
                return TargetResolution::Invalid {
                    server_id: name,
                    error: SyncError::NotConfigured,
                };
            }
        };
        let mut cached = self.cached.lock().unwrap_or_else(|poison| poison.into_inner());
        if let Some((cached_name, cached_url, target)) = cached.as_ref() {
            if *cached_name == name && *cached_url == access.url {
                return TargetResolution::Target(target.clone());
            }
        }
        let client = access
            .rest_client(ah_rest_client::AuthConfig::default())
            .and_then(|client| Ok(client.with_connect_timeout(CONNECT_TIMEOUT)?));
        let client = match client {
            Ok(client) => client,
            Err(error) => {
                warn!(
                    error = %format!("{error:#}"),
                    server = %name,
                    "account limits sync: no client for the sync server"
                );
                return TargetResolution::Invalid {
                    server_id: name,
                    error: SyncError::NotConfigured,
                };
            }
        };
        let target = SyncTarget {
            server_id: name.clone(),
            transport: Arc::new(RestSyncTransport { client }),
        };
        *cached = Some((name, access.url, target.clone()));
        TargetResolution::Target(target)
    }
}

/// `credentials.account-limits.sync-server` of the user configuration at
/// `user_config_path` (module docs): `None` when unset or empty. A URL is an
/// error: the value names a `[servers.<name>]` entry.
pub fn configured_sync_server(user_config_path: &Path) -> Result<Option<String>> {
    let text = match std::fs::read_to_string(user_config_path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("read {}", user_config_path.display()));
        }
    };
    let document: toml::Value = toml::from_str(&text)
        // The parser's error can quote a configuration line.
        .map_err(|_| anyhow::anyhow!("{} does not parse", user_config_path.display()))?;
    let value = document
        .get("credentials")
        .and_then(|section| section.get("account-limits"))
        .and_then(|section| section.get("sync-server"));
    let Some(value) = value else {
        return Ok(None);
    };
    let name = value
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("{SYNC_SERVER_KEY} must be a server name"))?
        .trim();
    if name.is_empty() {
        return Ok(None);
    }
    if name.contains("://") {
        anyhow::bail!(
            "{SYNC_SERVER_KEY} names a [servers.<name>] entry, not a URL; register the server \
             with `ah servers add`"
        );
    }
    Ok(Some(name.to_string()))
}

/// The worker's transport over the REST client.
struct RestSyncTransport {
    client: RestClient,
}

/// A failed call in the worker's vocabulary. Response text is dropped: the
/// status and whether the server refused the device's identity are all that
/// is kept (spec § Secrets).
fn sync_error(error: RestClientError) -> SyncError {
    match error {
        RestClientError::Http(_) | RestClientError::Timeout => SyncError::Unreachable,
        // The batch's numbers are taken (`AccountLimitObservationsConflict`).
        // Its body is no problem document, so the client keeps it whole as
        // the detail.
        RestClientError::ServerError { status, details } => {
            match sequence_conflict(status, &details.detail) {
                Some(resume_after_seq) => SyncError::SequenceTaken { resume_after_seq },
                None => SyncError::Refused {
                    status: status.as_u16(),
                    device_identity: details.detail.contains("device_identity_required")
                        || details.detail.contains("device_bound_elsewhere")
                        || details.detail.contains("client_bound_to_another_device"),
                },
            }
        }
        RestClientError::Auth(_) => SyncError::Refused {
            status: 401,
            device_identity: false,
        },
        _ => SyncError::Refused {
            status: 0,
            device_identity: false,
        },
    }
}

/// The server's highest `local_seq` of this device, when `status` and
/// `body` are a `409 local_seq_conflict` (`AccountLimitObservationsConflict`).
fn sequence_conflict(status: reqwest::StatusCode, body: &str) -> Option<i64> {
    if status != reqwest::StatusCode::CONFLICT {
        return None;
    }
    serde_json::from_str::<AccountLimitObservationsConflict>(body)
        .ok()
        .filter(|conflict| conflict.reason == ACCOUNT_LIMIT_LOCAL_SEQ_CONFLICT)
        .map(|conflict| conflict.resume_after_seq)
}

async fn bounded<T>(
    call: impl std::future::Future<Output = Result<T, RestClientError>>,
) -> Result<T, SyncError> {
    match tokio::time::timeout(REQUEST_TIMEOUT, call).await {
        Ok(result) => result.map_err(sync_error),
        Err(_) => Err(SyncError::Unreachable),
    }
}

#[async_trait]
impl SyncTransport for RestSyncTransport {
    async fn post_batch(
        &self,
        device_id: &str,
        batch: &AccountLimitObservationsBatch,
    ) -> Result<AccountLimitObservationsAck, SyncError> {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            ACCOUNT_LIMITS_DEVICE_ID_HEADER,
            reqwest::header::HeaderValue::from_str(device_id).map_err(|_| SyncError::Refused {
                status: 0,
                device_identity: true,
            })?,
        );
        bounded(self.client.request_json_with_headers(
            reqwest::Method::POST,
            &format!("/api/v1{ACCOUNT_LIMIT_OBSERVATIONS_BATCH_PATH}"),
            headers,
            Some(batch),
        ))
        .await
    }

    async fn pull(
        &self,
        changed_since: Option<i64>,
    ) -> Result<AccountLimitsSyncWindows, SyncError> {
        let path = match changed_since {
            Some(since) => {
                format!("/api/v1{ACCOUNT_LIMITS_SYNC_WINDOWS_PATH}?changed_since={since}")
            }
            None => format!("/api/v1{ACCOUNT_LIMITS_SYNC_WINDOWS_PATH}"),
        };
        bounded(self.client.request_json_with_headers::<_, ()>(
            reqwest::Method::GET,
            &path,
            reqwest::header::HeaderMap::new(),
            None,
        ))
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(text: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, text).expect("write");
        (dir, path)
    }

    /// Only a `409` whose body is a `local_seq_conflict` asks for renumbering;
    /// any other refusal stays a refusal.
    #[test]
    #[serial_test::parallel(env)]
    fn only_a_local_seq_conflict_asks_for_renumbering() {
        let conflict = r#"{"reason":"local_seq_conflict","resume_after_seq":41}"#;
        assert_eq!(
            sequence_conflict(reqwest::StatusCode::CONFLICT, conflict),
            Some(41)
        );
        assert_eq!(
            sequence_conflict(reqwest::StatusCode::BAD_REQUEST, conflict),
            None
        );
        assert_eq!(
            sequence_conflict(
                reqwest::StatusCode::CONFLICT,
                r#"{"reason":"backoff","resume_after_seq":41}"#
            ),
            None
        );
        assert_eq!(
            sequence_conflict(reqwest::StatusCode::CONFLICT, "conflict"),
            None
        );
    }

    /// The sync server is a catalog name from the user configuration: unset,
    /// empty and blank mean no sync; a URL is refused.
    #[test]
    #[serial_test::parallel(env)]
    fn the_sync_server_is_a_catalog_name_of_the_user_configuration() {
        let (_dir, path) = config("[credentials.account-limits]\nsync-server = \"hub\"\n");
        assert_eq!(
            configured_sync_server(&path).unwrap().as_deref(),
            Some("hub")
        );
        let (_dir, path) = config("[credentials.account-limits]\nsync-server = \"  \"\n");
        assert_eq!(configured_sync_server(&path).unwrap(), None);
        let (_dir, path) = config("[credentials.account-limits]\nrefresh-enabled = \"true\"\n");
        assert_eq!(configured_sync_server(&path).unwrap(), None);
        let missing = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            configured_sync_server(&missing.path().join("absent.toml")).unwrap(),
            None
        );
        let (_dir, path) =
            config("[credentials.account-limits]\nsync-server = \"https://hub.invalid\"\n");
        let error = configured_sync_server(&path).expect_err("a URL is refused");
        assert!(format!("{error:#}").contains("not a URL"), "{error:#}");
    }
}
