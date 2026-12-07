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
//!
//! Milestone AL40: the same server is **the hub** the daemon's account
//! limits reads relay to ([`hub_relay_setup`]; spec § "Pull: every display
//! surface from the hub"). The relay resolves it with this module's resolver,
//! so it presents the credential the worker presents, and never one a caller
//! of the daemon's REST API brought.
//!
//! Milestone AL49: the catalog entry may name the hub by several addresses
//! (`fallback_urls`, Self-Hosted-Fleet.md §3.10). The worker's pushes and
//! pulls and the relay's reads walk them, each resolver ([`TargetResolver`];
//! the worker and the relay have one each) with one
//! [`ah_account_limits_hub::HubAddresses`] per resolved entry: each request
//! is bounded by its own deadline (the worker's
//! [`REQUEST_TIMEOUT`], the relay's `hub-timeout`), a transport failure or a
//! `421` moves on, and an answer from any address is the hub's. The worker's
//! failures keep their AL16 vocabulary: no address answering is
//! `unreachable`.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_rest_api_contract::{
    ACCOUNT_LIMIT_LOCAL_SEQ_CONFLICT, ACCOUNT_LIMIT_OBSERVATIONS_BATCH_PATH,
    ACCOUNT_LIMITS_DEVICE_ID_HEADER, ACCOUNT_LIMITS_SYNC_WINDOWS_PATH, AccountLimitObservationsAck,
    AccountLimitObservationsBatch, AccountLimitObservationsConflict, AccountLimitsSyncWindows,
};
use ah_rest_client::RestClientError;
use ah_rest_server::account_limits::sync::{
    DaemonMembers, SyncError, SyncStatusHandle, SyncTarget, SyncTransport, SyncWorker,
    SyncWorkerDeps, SyncWorkerHandle, TargetResolution, spawn_sync_worker,
};
use anyhow::{Context as _, Result};
use async_trait::async_trait;
use tracing::warn;

/// The user configuration key naming the sync server.
pub const SYNC_SERVER_KEY: &str = "credentials.account-limits.sync-server";

/// The longest one request may take; a server that accepted the connection
/// and never answers fails the round instead of holding it.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Start the worker against the daemon database at `database_path`,
/// publishing into `status`, with the refresh hand-over of milestone AL40
/// (`refresh_pushed` after each manual refresh of `refresh`). `None`
/// (logged) when it cannot be set up; the daemon serves on.
pub async fn start(
    database_path: &Path,
    status: SyncStatusHandle,
    refresh: ah_rest_server::account_limits::manual::ManualRefresh,
    hub_relay: Option<ah_rest_server::account_limits::relay::HubRelaySetup>,
) -> Option<SyncWorkerHandle> {
    // Subscribed before the worker is set up: a manual refresh that ends
    // meanwhile (one the command that started this daemon asked for) is
    // still handed over.
    let hand_over = ah_rest_server::account_limits::sync::RefreshHandOver::subscribe(&refresh);
    let local_status = status.clone();
    let local_refresh = refresh.clone();
    match build(database_path, status, refresh).await {
        Ok(worker) => {
            // The hub's event stream wakes the pull (OBS-M16 (g)): the
            // relay's own shared stream, so the daemon holds one connection
            // to the hub for the worker and for every reader. A daemon with
            // no relay (a hub's own, which serves its store) keeps the
            // rounds.
            let handle = match hub_relay {
                Some(relay) => {
                    let local = ah_rest_server::account_limits::relay::DaemonLocalCopy::new(
                        Arc::clone(worker.database()),
                        crate::daemon::account_limits_import::daemon_credentials_config().ok(),
                        crate::daemon::account_limits_import::daemon_device_id().ok(),
                        local_refresh,
                        local_status,
                    );
                    ah_rest_server::account_limits::sync::spawn_sync_worker_with_hub_events(
                        worker,
                        relay.wake_source(local),
                    )
                }
                None => spawn_sync_worker(worker),
            };
            Some(handle.with_refresh_hand_over(hand_over, Arc::new(device_clock)))
        }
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
        clock: Arc::new(device_clock),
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
/// the same. The sync worker and the hub relay (milestone AL40) share it, so
/// both present the one credential the catalog entry resolves to.
#[derive(Default)]
struct TargetResolver {
    cached: Mutex<Option<CachedTarget>>,
}

/// One resolved server: its name, its addresses (`identity`, never shown),
/// and its two transports over the same client and address resolver.
struct CachedTarget {
    name: String,
    identity: String,
    sync: SyncTarget,
    hub: Arc<dyn ah_account_limits_hub::HubTransport>,
}

/// What the configured `sync-server` resolves to.
enum Resolved {
    Off,
    Invalid {
        server_id: String,
    },
    Target {
        sync: SyncTarget,
        hub: ah_account_limits_hub::HubTarget,
    },
}

impl TargetResolver {
    fn resolve(&self) -> TargetResolution {
        let context = crate::server_access::ServerAccessContext::discover().read_only();
        match self.resolve_in(&context) {
            Resolved::Off => TargetResolution::Off,
            Resolved::Invalid { server_id } => TargetResolution::Invalid {
                server_id,
                error: SyncError::NotConfigured,
            },
            Resolved::Target { sync, .. } => TargetResolution::Target(sync),
        }
    }

    /// The hub the daemon's relay reads (milestone AL40), and the settings,
    /// from one configuration resolution.
    fn resolve_hub(&self) -> ah_account_limits_hub::HubResolution {
        use ah_account_limits_hub::{HubChoice, HubResolution};
        let (context, settings) = hub_reader_inputs();
        let choice = match self.resolve_in(&context) {
            Resolved::Off => HubChoice::NotConfigured,
            Resolved::Invalid { server_id } => HubChoice::Unusable { name: server_id },
            Resolved::Target { hub, .. } => HubChoice::Hub(hub),
        };
        HubResolution { choice, settings }
    }

    fn resolve_in(&self, context: &crate::server_access::ServerAccessContext) -> Resolved {
        let name = match configured_sync_server(&context.user_config_path) {
            Ok(Some(name)) => name,
            Ok(None) => {
                *self.cached.lock().unwrap_or_else(|poison| poison.into_inner()) = None;
                return Resolved::Off;
            }
            Err(error) => {
                warn!(error = %format!("{error:#}"), "account limits sync: {SYNC_SERVER_KEY}");
                return Resolved::Invalid {
                    server_id: "(invalid)".to_string(),
                };
            }
        };
        let access = match crate::server_access::resolve_server_access(&name, context) {
            Ok(access) => access,
            Err(error) => {
                // The error can name the entry's addresses: debug only
                // (Self-Hosted-Fleet.md §3.10, "Identity").
                tracing::debug!(error = %format!("{error:#}"), server = %name, "account limits sync");
                warn!(
                    server = %name,
                    "account limits sync: the sync server is not in the catalog, or its entry is invalid"
                );
                return Resolved::Invalid { server_id: name };
            }
        };
        let identity = access.identity(&name);
        let mut cached = self.cached.lock().unwrap_or_else(|poison| poison.into_inner());
        if let Some(target) = cached.as_ref() {
            if target.name == name && target.identity == identity {
                return Resolved::Target {
                    sync: target.sync.clone(),
                    hub: hub_target(target),
                };
            }
        }
        // One client and one address selector for both transports of this
        // resolution (module docs).
        let addresses = access
            .rest_client(ah_rest_client::AuthConfig::default())
            .and_then(|client| Ok(ah_account_limits_hub::RestHubTransport::prepare(client)?))
            .and_then(|client| Ok(Arc::new(ah_account_limits_hub::HubAddresses::new(client)?)));
        let addresses = match addresses {
            Ok(addresses) => addresses,
            Err(error) => {
                tracing::debug!(error = %format!("{error:#}"), server = %name, "account limits sync");
                warn!(
                    server = %name,
                    "account limits sync: no client for the sync server"
                );
                return Resolved::Invalid { server_id: name };
            }
        };
        let target = CachedTarget {
            name: name.clone(),
            identity,
            sync: SyncTarget {
                server_id: name,
                transport: Arc::new(RestSyncTransport {
                    addresses: Arc::clone(&addresses),
                }),
            },
            hub: Arc::new(ah_account_limits_hub::RestHubTransport::with_addresses(
                addresses,
            )),
        };
        let resolved = Resolved::Target {
            sync: target.sync.clone(),
            hub: hub_target(&target),
        };
        *cached = Some(target);
        resolved
    }
}

/// The reader's target of a resolved server: its catalog name (shown) and,
/// for the outage state only, its name and addresses (never shown).
fn hub_target(target: &CachedTarget) -> ah_account_limits_hub::HubTarget {
    ah_account_limits_hub::HubTarget {
        name: target.name.clone(),
        identity: target.identity.clone(),
        transport: Arc::clone(&target.hub),
    }
}

/// How long one resolution of the hub serves the relay's reads: a list, its
/// stream and a WebUI's reloads arrive together, and each resolution reads
/// the whole configuration.
const HUB_RESOLUTION_REUSE: Duration = Duration::from_secs(1);

/// The device daemon's clock, as the sync worker reads it.
fn device_clock() -> i64 {
    chrono::Utc::now()
        .timestamp_millis()
        .saturating_add(ah_account_limits::sync_test_support::clock_offset_ms())
}

/// The device daemon's hub relay (milestone AL40;
/// `ah_rest_server::account_limits::relay`): the hub the user
/// configuration's `sync-server` names, with the credential its catalog entry
/// resolves to (the same as the sync worker's), and `hub-timeout` and
/// `fallback-max-age` from the whole configuration (they choose no
/// destination, so any scope may set them). Re-resolved at most every
/// [`HUB_RESOLUTION_REUSE`].
pub fn hub_relay_setup() -> ah_rest_server::account_limits::relay::HubRelaySetup {
    let resolver = TargetResolver::default();
    let reused: Mutex<Option<(Instant, ah_account_limits_hub::HubResolution)>> = Mutex::new(None);
    ah_rest_server::account_limits::relay::HubRelaySetup::new(
        Arc::new(move || {
            let mut reused = reused.lock().unwrap_or_else(|poison| poison.into_inner());
            if let Some((at, resolution)) = reused.as_ref() {
                if at.elapsed() < HUB_RESOLUTION_REUSE {
                    return resolution.clone();
                }
            }
            let resolution = resolver.resolve_hub();
            *reused = Some((Instant::now(), resolution.clone()));
            resolution
        }),
        Arc::new(device_clock),
    )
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

/// The worker's transport over the REST client, at every address of the
/// catalog entry (module docs).
struct RestSyncTransport {
    addresses: Arc<ah_account_limits_hub::HubAddresses>,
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

/// One request of the worker, at the first address of the entry that
/// answers within [`REQUEST_TIMEOUT`] (module docs). Connecting to an
/// address is bounded by the resolver's per-address cap; an address that
/// accepted the connection has the rest of the bound to answer, as the
/// reader's do (a batch the hub stores before it acknowledges may take
/// longer than the cap), and the answer is read and decoded within what is
/// left of it. A transport
/// failure, or a `421`, moves a multi-address entry on to its next address;
/// any other answer is the hub's, a refusal included. No address answering
/// is `unreachable`, as one unreachable address was before AL49.
async fn walk<T, SendFn, Fut>(
    addresses: &ah_account_limits_hub::HubAddresses,
    send: SendFn,
) -> Result<T, SyncError>
where
    T: serde::de::DeserializeOwned,
    SendFn: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<reqwest::Response, RestClientError>>,
{
    use ah_account_limits_hub::{Attempt, WalkError};
    let multi = addresses.is_multi();
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    let walked = addresses
        .walk(deadline, |address| {
            let request = send(address);
            async move {
                match request.await {
                    Err(RestClientError::Http(_) | RestClientError::Timeout) if multi => {
                        Attempt::Refused
                    }
                    Ok(response)
                        if multi
                            && response.status() == reqwest::StatusCode::MISDIRECTED_REQUEST =>
                    {
                        Attempt::Refused
                    }
                    Err(error) => Attempt::Stopped(sync_error(error)),
                    Ok(response) => Attempt::Answered(response),
                }
            }
        })
        .await;
    let response = match walked {
        Ok((_, response)) => response,
        Err(WalkError::Stopped(error)) => return Err(error),
        Err(WalkError::Exhausted(_)) => return Err(SyncError::Unreachable),
    };
    match tokio::time::timeout_at(
        tokio::time::Instant::from_std(deadline),
        addresses.client().json_from_response(response),
    )
    .await
    {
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
        let path = format!("/api/v1{ACCOUNT_LIMIT_OBSERVATIONS_BATCH_PATH}");
        let client = self.addresses.client();
        walk(&self.addresses, |address| {
            let headers = headers.clone();
            let path = &path;
            async move {
                client
                    .send_with_headers_via(
                        &address,
                        reqwest::Method::POST,
                        path,
                        headers,
                        Some(batch),
                    )
                    .await
            }
        })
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
        let client = self.addresses.client();
        walk(&self.addresses, |address| {
            let path = &path;
            async move {
                client
                    .send_with_headers_via::<()>(
                        &address,
                        reqwest::Method::GET,
                        path,
                        reqwest::header::HeaderMap::new(),
                        None,
                    )
                    .await
            }
        })
        .await
    }
}

/// The server access context and the hub view settings the daemon's relay
/// reads (milestone AL40), from one resolution of the host's configuration
/// ([`crate::config::load_host_config`]), never the directory the daemon was
/// started in.
pub(crate) fn hub_reader_inputs() -> (
    crate::server_access::ServerAccessContext,
    ah_account_limits_hub::ReaderSettings,
) {
    use ah_account_limits_hub::ReaderSettings;
    match crate::config::load_host_config() {
        Ok(config) => (
            crate::server_access::ServerAccessContext::from_config_result(&config).read_only(),
            ah_rest_server::account_limits::settings::settings_from_resolved_json(
                &config.resolved_json,
            )
            .map(|settings| ReaderSettings {
                hub_timeout: settings.hub_timeout,
                fallback_max_age: settings.fallback_max_age,
            })
            .unwrap_or_else(|error| {
                // The error names a key, never a value.
                warn!(%error, "account limits: the hub view settings are invalid; using the defaults");
                ReaderSettings::default()
            }),
        ),
        Err(error) => {
            tracing::debug!("account limits: the configuration cannot be resolved: {error:#}");
            (
                crate::server_access::ServerAccessContext::discover().read_only(),
                ReaderSettings::default(),
            )
        }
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

    const AL49_KEY: &str = "al49-invented-sync-key-8d2b";
    const AL49_DEVICE: &str = "a49f0000000000000000000000000003";

    /// A real hub (`RestHarness`, named per-client keys) for the AL49 tests.
    async fn al49_hub() -> ah_rest_server::test_harness::rest_harness::RestHarness {
        use ah_rest_server::test_harness::rest_harness::RestHarness;
        use ah_rest_server::test_harness::test_controller::TestTaskController;
        let config = ah_rest_server::ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("bind address"),
            named_api_keys: Some(
                ah_rest_server::auth::NamedApiKeys::new([(
                    "workstation-a".to_string(),
                    AL49_KEY.to_string(),
                )])
                .expect("named keys"),
            ),
            acp: ah_rest_server::config::AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse().expect("ACP bind address"),
                ..Default::default()
            },
            ..Default::default()
        };
        RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await
    }

    /// The worker's transport over an entry of `url` and `fallbacks`.
    fn al49_transport(url: &str, fallbacks: &[String]) -> RestSyncTransport {
        let client = ah_rest_client::RestClient::from_url(
            url,
            ah_rest_client::AuthConfig::with_api_key(AL49_KEY),
        )
        .expect("client")
        .with_alternate_bases(fallbacks)
        .expect("the fallbacks share the url's scheme, port and path");
        RestSyncTransport {
            addresses: Arc::new(
                ah_account_limits_hub::HubAddresses::new(
                    ah_account_limits_hub::RestHubTransport::prepare(client).expect("client"),
                )
                .expect("addresses"),
            ),
        }
    }

    /// One invented reading of `account`, as the worker pushes it.
    fn al49_batch(account: &str) -> AccountLimitObservationsBatch {
        let now = chrono::Utc::now().timestamp_millis();
        AccountLimitObservationsBatch {
            sent_at_ms: now,
            observations: vec![ah_rest_api_contract::AccountLimitObservationUpload {
                observation_id: ah_account_limits::ObservationId::generate(now)
                    .as_str()
                    .to_string(),
                local_seq: 1,
                account_id: account.to_string(),
                agent: "claude".to_string(),
                limit_provider: "anthropic".to_string(),
                window_kind: "rolling_5h".to_string(),
                scope: String::new(),
                label: None,
                used_percent: Some(41.0),
                used: None,
                limit_value: None,
                unit: None,
                status: "ok".to_string(),
                reset_at_ms: Some(now + 3_600_000),
                window_seconds: Some(18_000),
                observed_at_raw_ms: now,
                reset_basis: "absolute".to_string(),
                source: "proxy_header".to_string(),
                source_detail: Some("anthropic-ratelimit-unified".to_string()),
            }],
            refreshed: Vec::new(),
            facts: Vec::new(),
            roster: None,
            device_status: None,
            bindings: Vec::new(),
        }
    }

    /// Push `account`'s reading through `transport` and pull it back.
    async fn al49_push_and_pull(transport: &RestSyncTransport, account: &str) {
        let ack = transport
            .post_batch(AL49_DEVICE, &al49_batch(account))
            .await
            .unwrap_or_else(|error| panic!("pushed: {error:?}"));
        assert_eq!(ack.acked_through_seq, 1, "{ack:?}");
        let pulled = transport.pull(None).await.unwrap_or_else(|error| panic!("pulled: {error:?}"));
        assert!(
            pulled
                .windows
                .iter()
                .any(|window| window.account_id == account && window.device_id == AL49_DEVICE),
            "{pulled:?}"
        );
    }

    /// Milestone AL49: the worker's pushes and pulls walk the catalog entry's
    /// addresses. Against a real hub reachable only through the entry's
    /// fallback (its `url`, a loopback address on the hub's port, refuses the
    /// connection), a batch is acknowledged and the pull returns the pushed
    /// window. No mock: the refused primary is a loopback address nothing
    /// listens on.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn al49_the_sync_worker_pushes_and_pulls_through_the_fallback_address() {
        let hub = al49_hub().await;
        let port = hub.rest_url.rsplit(':').next().expect("a port").trim_end_matches('/');
        let transport = al49_transport(
            &format!("http://127.0.0.2:{port}"),
            std::slice::from_ref(&hub.rest_url),
        );
        al49_push_and_pull(&transport, "claude:al49-pushed").await;
        hub.shutdown();
    }

    /// Milestone AL49: a hub that takes longer than the per-address cap
    /// (1 s) to answer a push or a pull, here 1.5 s, on a multi-address
    /// entry. The address accepted the connection, so it owns the rest of
    /// the worker's 30 s bound: the batch is acknowledged and the pull
    /// answers, from `url`, though the entry's fallback is down (moving on
    /// would have been `unreachable`).
    ///
    /// Mock: `url` is a loopback relay in front of the real hub that holds
    /// the hub's answer back 1.5 s after accepting each connection; a real
    /// hub cannot be made slow on demand (external determinism).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn al49_a_hub_slower_than_the_cap_is_not_unreachable_for_the_sync_worker() {
        let hub = al49_hub().await;
        let hub_at: std::net::SocketAddr = hub
            .rest_url
            .trim_start_matches("http://")
            .trim_end_matches('/')
            .parse()
            .expect("the hub's socket address");
        // One port free on both loopback addresses: the relay listens on
        // `127.0.0.2`, nothing on `127.0.0.3`.
        //
        // Those two addresses exist on Linux, which puts the whole of
        // 127.0.0.0/8 on the loopback interface, and not on macOS, which
        // configures 127.0.0.1 alone and needs `ifconfig lo0 alias 127.0.0.2`
        // for the rest. This test needs two origins differing only by host at
        // one port, so unlike the rest-client test it cannot be rewritten onto
        // one address with two ports. Where the aliases are absent it records
        // a skip rather than failing: a missing loopback alias is the host's
        // state, not a defect in the sync worker.
        let aliases_present = std::net::TcpListener::bind(("127.0.0.2", 0)).is_ok();
        let relay = (0..50).find_map(|_| {
            let relay = std::net::TcpListener::bind(("127.0.0.2", 0)).ok()?;
            let port = relay.local_addr().ok()?.port();
            std::net::TcpListener::bind(("127.0.0.3", port)).ok()?;
            Some(relay)
        });
        let Some(relay) = relay else {
            let reason = if aliases_present {
                "no port was free on both 127.0.0.2 and 127.0.0.3 in 50 tries".to_string()
            } else {
                "127.0.0.2 is not bindable on this host: macOS configures only                  127.0.0.1 on lo0, so this test's two same-port origins need                  `ifconfig lo0 alias 127.0.0.2` (and .3) to exist"
                    .to_string()
            };
            ci_skip_tracker::record_skipped_test(
                "al49_a_hub_slower_than_the_cap_is_not_unreachable_for_the_sync_worker",
                &reason,
            );
            #[allow(clippy::disallowed_methods)] // test-only skip diagnostic
            {
                eprintln!("[skip al49_a_hub_slower_than_the_cap...] {reason}");
            }
            return;
        };
        let port = relay.local_addr().expect("its address").port();
        relay.set_nonblocking(true).expect("non-blocking");
        let relay = tokio::net::TcpListener::from_std(relay).expect("the relay");
        let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&accepted);
        let relaying = tokio::spawn(async move {
            while let Ok((socket, _)) = relay.accept().await {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::spawn(async move {
                    let Ok(upstream) = tokio::net::TcpStream::connect(hub_at).await else {
                        return;
                    };
                    let (mut from_client, mut to_client) = socket.into_split();
                    let (mut from_hub, mut to_hub) = upstream.into_split();
                    let request = tokio::spawn(async move {
                        let _ = tokio::io::copy(&mut from_client, &mut to_hub).await;
                    });
                    tokio::time::sleep(Duration::from_millis(1500)).await;
                    let _ = tokio::io::copy(&mut from_hub, &mut to_client).await;
                    request.abort();
                });
            }
        });
        let transport = al49_transport(
            &format!("http://127.0.0.2:{port}"),
            &[format!("http://127.0.0.3:{port}")],
        );
        let started = Instant::now();
        al49_push_and_pull(&transport, "claude:al49-slow").await;
        assert!(
            started.elapsed() >= Duration::from_millis(1500),
            "{:?}",
            started.elapsed()
        );
        assert!(accepted.load(std::sync::atomic::Ordering::SeqCst) >= 1);
        relaying.abort();
        hub.shutdown();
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
