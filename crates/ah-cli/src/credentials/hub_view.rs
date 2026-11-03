// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The CLI's reader of the account limits **hub view** (milestone AL42 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`;
//! `specs/Account-Limits-Dashboard.md` § "Pull: every display surface from the
//! hub", § CLI "Transport from AL42"; `specs/CLI/account-limits.md` § "Hub
//! selection and the local copy").
//!
//! `ah account-limits` and `ah credentials status` are display surfaces, so
//! they read the fleet view **from the hub**, directly, with this process's
//! own catalog credential (`server_access::resolve_server_access`: the stored
//! `ah login` session, else the entry's API key), through
//! [`ah_account_limits_hub::HubViewReader`]. This module is the CLI's side of
//! that reader, the hub implementation of the seam AL34 kept
//! (`credentials::status`'s daemon connection), so both verbs move together:
//!
//! * [`HubArgs`]: `--hub <NAME>` (a catalog name; a URL is a usage error),
//!   `--local`, `--no-fallback`, `--hub-timeout`;
//! * [`HubPlan::resolve`]: which hub, from `--hub` or else
//!   `credentials.account-limits.sync-server` of the user configuration, with
//!   `hub-timeout` and `fallback-max-age` from the whole configuration. No hub
//!   at all is [`HubPlan::NotConfigured`]: the local daemon is then the
//!   source, as before AL42;
//! * [`CliLocalCopy`]: the reader's fallback, the device's local copy. A
//!   running daemon's routes with `?view=local` (its store with its
//!   in-flight refreshes), else the daemon database read-only through the
//!   REST server's own readers ([`ah_rest_server::account_limits::relay::StoreLocalCopy`]).
//!   It never starts a daemon: a read needs none;
//! * [`view_lines`]: the line every surface shows for an origin other than
//!   the hub's, "Hub hub-a unreachable since 13:02; showing this device's
//!   local copy as of 12:58", worded from the `view` object alone (its
//!   `reason` is a fixed vocabulary, never response text).
//!
//! **No secret.** The hub's credential stays inside the reader's transport;
//! nothing here formats it, and the lines name the catalog entry, never its
//! URL or key.

#![allow(clippy::disallowed_methods)] // CLI is allowed to print to stderr

use std::sync::Arc;
use std::time::Duration;

use ah_account_limits_hub::{
    CopyScope, HubChoice, HubResolution, HubTarget, HubViewReader, LocalCopy, LocalError,
    ReadError, ReadMode, ReaderSettings,
};
use ah_credentials::CredentialsConfig;
use ah_rest_api_contract::{
    AccountLimitHistory, AccountLimitHistoryQuery, AccountLimits, AccountLimitsList,
    AccountLimitsQuery, AccountLimitsView, view_origin, view_reason, view_scope,
};
use anyhow::Result;
use async_trait::async_trait;
use futures_util::stream::BoxStream;

use super::status::{
    DaemonConnection, EXIT_NOTHING_PRINTED, EXIT_USAGE, LimitsExit, local_clock,
    open_daemon_database_read_only,
};

/// `--hub`, `--local`, `--no-fallback`, `--hub-timeout`: where the view is
/// read (`specs/CLI/account-limits.md` § "Hub selection and the local copy").
/// Both `ah account-limits` and `ah credentials status` take them.
#[derive(Debug, Clone, Default, PartialEq, Eq, clap::Args)]
pub struct HubArgs {
    /// The hub, as a name of the user configuration's [servers.<name>]
    /// catalog (default: credentials.account-limits.sync-server). A URL is
    /// refused (exit status 2): only a catalog entry carries the hub's
    /// credential.
    #[arg(long, value_name = "NAME", value_parser = parse_hub_name)]
    pub hub: Option<String>,
    /// Read this device's local copy instead of the hub: the device daemon's
    /// store (its own readings merged with the rows it last pulled from the
    /// hub).
    #[arg(long, conflicts_with = "no_fallback")]
    pub local: bool,
    /// Never read the local copy: when the hub cannot be read, print nothing
    /// and exit 4.
    #[arg(long)]
    pub no_fallback: bool,
    /// How long to wait for the hub before the fallback (default:
    /// credentials.account-limits.hub-timeout, 3s).
    #[arg(long, value_name = "DURATION", value_parser = parse_hub_timeout)]
    pub hub_timeout: Option<Duration>,
}

/// `--hub`: a catalog name. Anything containing `://` is a URL, refused here
/// so that clap exits with the usage status (2).
fn parse_hub_name(value: &str) -> std::result::Result<String, String> {
    let name = value.trim();
    if name.contains("://") {
        return Err(
            "--hub takes a [servers.<name>] catalog name, not a URL: only a catalog entry \
             carries the hub's credential (register it with `ah servers add`)"
                .to_string(),
        );
    }
    if name.is_empty() {
        return Err("--hub takes a [servers.<name>] catalog name".to_string());
    }
    Ok(name.to_string())
}

/// `--hub-timeout`: the configuration's duration syntax (`3s`, `1500ms` is
/// not one; `2s`, `1m`), within the bounds of `hub-timeout` (1 s to 60 s).
fn parse_hub_timeout(value: &str) -> std::result::Result<Duration, String> {
    let duration = ah_config_types::duration::parse_config_duration(value)
        .map_err(|error| format!("--hub-timeout: {error}"))?;
    if duration < MIN_HUB_TIMEOUT || duration > ah_config_types::account_limits::MAX_HUB_TIMEOUT {
        return Err(format!(
            "--hub-timeout must be from {}s to {}s",
            MIN_HUB_TIMEOUT.as_secs(),
            ah_config_types::account_limits::MAX_HUB_TIMEOUT.as_secs()
        ));
    }
    Ok(duration)
}

/// The shortest `hub-timeout` (spec § "As implemented (AL40)", "Settings").
const MIN_HUB_TIMEOUT: Duration = Duration::from_secs(1);

/// Where a command reads the view.
pub(crate) enum HubPlan {
    /// No hub configured and none named: the local daemon is the source, as
    /// before AL42 (`view.origin` `local_only`).
    NotConfigured,
    /// Through the hub-view reader.
    Reader(Box<CliHub>),
}

/// The hub-view reader of one command, with how it reads.
pub(crate) struct CliHub {
    /// The reader, falling back to [`CliLocalCopy`] (or to nothing, with
    /// `--no-fallback`).
    pub(crate) reader: HubViewReader,
    /// The hub's catalog name.
    pub(crate) name: String,
    /// `hub-timeout` (after `--hub-timeout`) and `fallback-max-age`.
    pub(crate) settings: ReaderSettings,
    /// [`ReadMode::Local`] for `--local`.
    pub(crate) mode: ReadMode,
    /// `--no-fallback`.
    pub(crate) no_fallback: bool,
}

impl HubPlan {
    /// Resolve the hub of `args` against the current configuration. A
    /// `--hub` name the catalog does not have is a usage error (exit status
    /// 2); a configured `sync-server` that names no usable entry is a hub
    /// that cannot be read (`refused`), as the daemon treats it.
    pub(crate) fn resolve(credentials: &CredentialsConfig, args: &HubArgs) -> Result<Self> {
        let config = crate::config::load_config(None, None, None).ok();
        let context = config.as_ref().map_or_else(
            crate::server_access::ServerAccessContext::discover,
            crate::server_access::ServerAccessContext::from_config_result,
        );
        let mut settings = config
            .as_ref()
            .and_then(|config| {
                ah_rest_server::account_limits::settings::settings_from_resolved_json(
                    &config.resolved_json,
                )
                .inspect_err(|error| {
                    // The error names a key, never a value.
                    tracing::warn!(%error, "account limits: the hub view settings are invalid; using the defaults");
                })
                .ok()
            })
            .map(|settings| ReaderSettings {
                hub_timeout: settings.hub_timeout,
                fallback_max_age: settings.fallback_max_age,
            })
            .unwrap_or_default();
        if let Some(timeout) = args.hub_timeout {
            settings.hub_timeout = timeout;
        }
        let configured = || {
            crate::daemon::account_limits_sync::configured_sync_server(&context.user_config_path)
        };
        let (name, named) = match &args.hub {
            Some(name) => (name.clone(), true),
            None => match configured() {
                Ok(Some(name)) => (name, false),
                Ok(None) => return Ok(HubPlan::NotConfigured),
                Err(error) => {
                    // A URL or an unparseable file: the hub cannot be read,
                    // as the daemon's relay treats it.
                    tracing::warn!(error = %format!("{error:#}"), "account limits: the sync-server");
                    ("(invalid)".to_string(), false)
                }
            },
        };
        let choice = match crate::server_access::resolve_server_access(&name, &context) {
            Ok(access) => {
                let transport = access
                    .rest_client(ah_rest_client::AuthConfig::default())
                    .and_then(|client| Ok(ah_account_limits_hub::RestHubTransport::new(client)?));
                match transport {
                    Ok(transport) => HubChoice::Hub(HubTarget {
                        name: name.clone(),
                        // Every address: an edited entry starts afresh.
                        identity: access.identity(&name),
                        transport: Arc::new(transport),
                    }),
                    Err(error) => {
                        // The error can name an address: debug only.
                        tracing::debug!(error = %format!("{error:#}"), hub = %name, "account limits");
                        tracing::warn!(hub = %name, "account limits: no client for the hub");
                        HubChoice::Unusable { name: name.clone() }
                    }
                }
            }
            Err(_) if named => {
                eprintln!(
                    "--hub {name}: the user configuration has no [servers.{name}] entry \
                     (register the hub with `ah servers add`)"
                );
                return Err(LimitsExit::new(EXIT_USAGE).into());
            }
            Err(error) => {
                // The error can name an address: debug only.
                tracing::debug!(error = %format!("{error:#}"), hub = %name, "account limits");
                tracing::warn!(hub = %name, "account limits: the sync-server is not in the catalog, or its entry is invalid");
                HubChoice::Unusable { name: name.clone() }
            }
        };
        let local: Arc<dyn LocalCopy> = if args.no_fallback {
            Arc::new(NoCopy)
        } else {
            Arc::new(CliLocalCopy::new(credentials.clone(), Some(name.clone())))
        };
        let resolution = HubResolution { choice, settings };
        let reader = HubViewReader::new(
            Arc::new(move || resolution.clone()),
            local,
            Arc::new(|| chrono::Utc::now().timestamp_millis()),
        );
        Ok(HubPlan::Reader(Box::new(CliHub {
            reader,
            name,
            settings,
            mode: if args.local {
                ReadMode::Local
            } else {
                ReadMode::Hub
            },
            no_fallback: args.no_fallback,
        })))
    }
}

/// The reader of the `ah tui` limits page (milestone AL43;
/// `specs/Account-Limits-Dashboard.md` § "TUI limits page", "Data"): the one
/// `ah account-limits` reads through with no hub option, so the two surfaces
/// read the same view. The hub `credentials.account-limits.sync-server`
/// names, with this process's own catalog credential, falling back to the
/// device's local copy ([`CliLocalCopy`]) marked `local_fallback`; with no hub
/// configured, the local copy marked `local_only`. Neither starts a daemon.
pub(crate) fn display_reader(credentials: &CredentialsConfig) -> Result<HubViewReader> {
    match HubPlan::resolve(credentials, &HubArgs::default())? {
        HubPlan::Reader(hub) => Ok(hub.reader),
        HubPlan::NotConfigured => {
            let resolution = HubResolution {
                choice: HubChoice::NotConfigured,
                settings: ReaderSettings::default(),
            };
            Ok(HubViewReader::new(
                Arc::new(move || resolution.clone()),
                Arc::new(CliLocalCopy::new(credentials.clone(), None)),
                Arc::new(|| chrono::Utc::now().timestamp_millis()),
            ))
        }
    }
}

impl CliHub {
    /// The error of a read that produced no answer: an unknown account or a
    /// refused request is an error (exit status 1); neither the hub nor a
    /// local copy is exit status 4, after a line that says which.
    pub(crate) fn read_failure(&self, error: ReadError) -> anyhow::Error {
        match error {
            ReadError::NotFound => anyhow::anyhow!(
                "no such account in {} (name it as <agent>:<name>, a registry name or an alias)",
                if self.mode == ReadMode::Local {
                    "this device's local copy".to_string()
                } else {
                    format!("hub {}'s view", self.name)
                }
            ),
            ReadError::BadRequest(message) => anyhow::anyhow!("{message}"),
            ReadError::Unavailable => {
                eprintln!(
                    "{}",
                    unavailable_line(
                        &self.name,
                        self.mode,
                        self.no_fallback,
                        &self.outage_words()
                    )
                );
                LimitsExit::new(EXIT_NOTHING_PRINTED).into()
            }
        }
    }

    /// The line of `--no-fallback` when the hub cannot be read.
    pub(crate) fn no_fallback_line(&self) -> String {
        unavailable_line(&self.name, ReadMode::Hub, true, &self.outage_words())
    }

    /// ` (unreachable)`: why the hub cannot be read, in the view's words.
    fn outage_words(&self) -> String {
        match self.reader.outage() {
            Some((_, failure)) => format!(" ({})", failure_words(failure.reason())),
            None => String::new(),
        }
    }
}

/// The line of a read that printed nothing (exit status 4) because neither
/// the hub nor a local copy could be read. `--local` never asked the hub, so
/// its line names only the missing copy; `--no-fallback` refused the copy;
/// otherwise both failed. `outage` is [`CliHub::outage_words`]'s.
fn unavailable_line(hub: &str, mode: ReadMode, no_fallback: bool, outage: &str) -> String {
    const NO_COPY: &str =
        "this device has no local copy to show (no daemon answers and its database cannot be read)";
    if mode == ReadMode::Local {
        format!("Nothing printed: {NO_COPY}")
    } else if no_fallback {
        format!("Hub {hub} could not be read{outage}; nothing printed (--no-fallback)")
    } else {
        format!("Hub {hub} could not be read{outage}, and {NO_COPY}")
    }
}

// ---------------------------------------------------------------------------
// The local copy
// ---------------------------------------------------------------------------

/// The device's local copy for a CLI read: a running daemon's routes with
/// `?view=local`, else its database read-only (module docs). Neither is
/// started or written.
pub(crate) struct CliLocalCopy {
    credentials: CredentialsConfig,
    /// The hub's catalog name: the database's sync cursor for it says when
    /// the copy last merged the hub's rows.
    hub: Option<String>,
    /// The running daemon, once one answered; dropped when it stops
    /// answering, so the database is read instead.
    daemon: tokio::sync::Mutex<Option<DaemonConnection>>,
    /// The database copy, opened on first use.
    store: tokio::sync::OnceCell<Option<ah_rest_server::account_limits::relay::StoreLocalCopy>>,
}

impl CliLocalCopy {
    fn new(credentials: CredentialsConfig, hub: Option<String>) -> Self {
        Self {
            credentials,
            hub,
            daemon: tokio::sync::Mutex::new(None),
            store: tokio::sync::OnceCell::new(),
        }
    }

    /// The running daemon's connection, connecting when there is none yet;
    /// `None` when no daemon runs.
    async fn daemon(&self) -> tokio::sync::MutexGuard<'_, Option<DaemonConnection>> {
        let mut daemon = self.daemon.lock().await;
        if daemon.is_none() {
            *daemon = DaemonConnection::connect_running().await.ok();
        }
        daemon
    }

    /// `answer` of the daemon in `daemon`, or `None` (the connection is then
    /// dropped, so the next read connects anew or reads the database).
    fn kept<T>(daemon: &mut Option<DaemonConnection>, answer: Result<T>) -> Option<T> {
        match answer {
            Ok(value) => Some(value),
            Err(error) => {
                tracing::debug!(error = %format!("{error:#}"), "account limits: the daemon's local copy cannot be read");
                *daemon = None;
                None
            }
        }
    }

    /// The running daemon's `?view=local` list, if a daemon answers.
    async fn daemon_list(&self, query: &AccountLimitsQuery) -> Option<AccountLimitsList> {
        let mut daemon = self.daemon().await;
        let answer = daemon.as_ref()?.list_local(query).await;
        Self::kept(&mut daemon, answer)
    }

    /// The running daemon's `?view=local` history, if a daemon answers.
    async fn daemon_history(
        &self,
        account_id: &str,
        query: &AccountLimitHistoryQuery,
    ) -> Option<AccountLimitHistory> {
        let mut daemon = self.daemon().await;
        let answer = daemon.as_ref()?.history(account_id, query, true).await;
        Self::kept(&mut daemon, answer)
    }

    /// The database copy, or [`LocalError::Unavailable`] when there is none.
    async fn store(
        &self,
    ) -> Result<&ah_rest_server::account_limits::relay::StoreLocalCopy, LocalError> {
        self.store
            .get_or_init(|| async {
                let pool = match open_daemon_database_read_only().await {
                    Ok(pool) => pool,
                    Err(error) => {
                        tracing::debug!(error = %format!("{error:#}"), "account limits: no local copy in the database");
                        return None;
                    }
                };
                let device_id = crate::daemon::account_limits_import::daemon_device_id().ok();
                Some(ah_rest_server::account_limits::relay::StoreLocalCopy::new(
                    pool,
                    Some(self.credentials.clone()),
                    device_id,
                    self.hub.clone(),
                ))
            })
            .await
            .as_ref()
            .ok_or(LocalError::Unavailable)
    }
}

#[async_trait]
impl LocalCopy for CliLocalCopy {
    async fn list(
        &self,
        query: &AccountLimitsQuery,
        scope: CopyScope,
    ) -> Result<AccountLimitsList, LocalError> {
        // The daemon serves its fleet copy; this device's own rows are read
        // from the database, which the daemon's routes do not filter.
        if scope == CopyScope::Fleet {
            if let Some(list) = self.daemon_list(query).await {
                return Ok(list);
            }
        }
        self.store().await?.list(query, scope).await
    }

    async fn account(
        &self,
        account_id: &str,
        scope: CopyScope,
    ) -> Result<AccountLimits, LocalError> {
        if scope == CopyScope::Fleet {
            let listed = self.daemon_list(&AccountLimitsQuery::default()).await;
            if let Some(list) = listed {
                return list
                    .accounts
                    .into_iter()
                    .find(|account| account.account_id == account_id)
                    .ok_or(LocalError::NotFound);
            }
        }
        self.store().await?.account(account_id, scope).await
    }

    async fn history(
        &self,
        account_id: &str,
        query: &AccountLimitHistoryQuery,
        scope: CopyScope,
    ) -> Result<AccountLimitHistory, LocalError> {
        if scope == CopyScope::Fleet {
            if let Some(history) = self.daemon_history(account_id, query).await {
                return Ok(history);
            }
        }
        self.store().await?.history(account_id, query, scope).await
    }

    /// The daemon's own word for it (its `?view=local` answer's `as_of_ms`,
    /// the sync worker's last exchange), else the database's sync cursor.
    async fn last_merged_at_ms(&self) -> Option<i64> {
        let local = self.daemon_list(&AccountLimitsQuery::default()).await;
        if let Some(list) = local {
            return list.view.and_then(|view| view.as_of_ms);
        }
        self.store().await.ok()?.last_merged_at_ms().await
    }

    /// A tick every [`LOCAL_COPY_POLL_INTERVAL`]: the copy is another
    /// process's, so a stream serving it re-reads it, and sends a snapshot
    /// only when what it lists changed.
    fn changes(&self) -> Option<BoxStream<'static, ()>> {
        let ticks = tokio_stream::wrappers::IntervalStream::new(tokio::time::interval_at(
            tokio::time::Instant::now() + LOCAL_COPY_POLL_INTERVAL,
            LOCAL_COPY_POLL_INTERVAL,
        ));
        Some(Box::pin(futures_util::StreamExt::map(ticks, |_| ())))
    }
}

/// How often a watch serving the local copy re-reads it.
const LOCAL_COPY_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// `--no-fallback`: no local copy to read.
struct NoCopy;

#[async_trait]
impl LocalCopy for NoCopy {
    async fn list(
        &self,
        _: &AccountLimitsQuery,
        _: CopyScope,
    ) -> Result<AccountLimitsList, LocalError> {
        Err(LocalError::Unavailable)
    }

    async fn account(&self, _: &str, _: CopyScope) -> Result<AccountLimits, LocalError> {
        Err(LocalError::Unavailable)
    }

    async fn history(
        &self,
        _: &str,
        _: &AccountLimitHistoryQuery,
        _: CopyScope,
    ) -> Result<AccountLimitHistory, LocalError> {
        Err(LocalError::Unavailable)
    }

    async fn last_merged_at_ms(&self) -> Option<i64> {
        None
    }

    fn changes(&self) -> Option<BoxStream<'static, ()>> {
        None
    }
}

// ---------------------------------------------------------------------------
// The view line
// ---------------------------------------------------------------------------

/// The view of the local daemon's store when no hub is configured, as the
/// daemon marks its own answers (spec § "As implemented (AL40)", "The view of
/// each origin"): for the database read without a daemon.
pub(crate) fn local_only_view() -> AccountLimitsView {
    AccountLimitsView {
        origin: view_origin::LOCAL_ONLY.to_string(),
        hub: None,
        as_of_ms: None,
        hub_unreachable_since_ms: None,
        reason: Some(view_reason::NOT_CONFIGURED.to_string()),
        scope: None,
    }
}

/// What a view line is about: the view, or one window's history (whose
/// fallback holds the readings the copy pulled, not necessarily all).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Subject {
    /// The list or one account.
    Copy,
    /// `--history`.
    History,
}

/// The lines that say where an answer with `view` comes from, at `now_ms`
/// (spec § "The local fallback copy", "How it is marked";
/// `CLI/account-limits.md` § "Hub selection and the local copy"):
///
/// * `hub`: "Fleet view from hub hub-a";
/// * `local_fallback`: "Hub hub-a unreachable since 13:02; showing this
///   device's local copy as of 12:58", or for `scope: own_device` "…
///   showing this device's own readings only (the fleet copy is older than
///   24 h)", with "check its [servers.hub-a] entry, or run ah login --server
///   hub-a" for a refused credential;
/// * `local`: "Showing this device's local copy as of 12:58, as asked; not
///   hub hub-a's fleet view";
/// * `local_only`: "This device's data only (no hub configured)".
///
/// Every word comes from the view's fixed vocabularies; an origin this
/// version does not know says only that it is not the hub's view.
pub(crate) fn view_lines(
    view: Option<&AccountLimitsView>,
    now_ms: i64,
    fallback_max_age: Option<Duration>,
    subject: Subject,
) -> Vec<String> {
    let Some(view) = view else {
        return Vec::new();
    };
    let hub = view.hub.as_deref().unwrap_or("?");
    let copy = match subject {
        Subject::Copy => "local copy",
        Subject::History => "local history",
    };
    let as_of = |what: &str| match view.as_of_ms {
        Some(at) => format!("{what} as of {}", local_clock(at, now_ms)),
        None => format!("{what} (it has not merged the hub's rows yet)"),
    };
    let line = match view.origin.as_str() {
        view_origin::HUB => match &view.hub {
            Some(hub) => format!("Fleet view from hub {hub}"),
            None => "Fleet view from this hub".to_string(),
        },
        view_origin::LOCAL_ONLY => "This device's data only (no hub configured)".to_string(),
        view_origin::LOCAL => match &view.hub {
            Some(hub) => format!(
                "Showing {}, as asked; not hub {hub}'s fleet view",
                as_of(&format!("this device's {copy}"))
            ),
            None => format!(
                "Showing {}, as asked",
                as_of(&format!("this device's {copy}"))
            ),
        },
        view_origin::LOCAL_FALLBACK => {
            let since = view
                .hub_unreachable_since_ms
                .map(|at| format!(" since {}", local_clock(at, now_ms)))
                .unwrap_or_default();
            let failure = failure_words(view.reason.as_deref().unwrap_or_default());
            let showing = if view.scope.as_deref() == Some(view_scope::OWN_DEVICE) {
                let why = match (view.as_of_ms, fallback_max_age) {
                    (None, _) => "this device has no fleet copy".to_string(),
                    (Some(_), Some(bound)) => {
                        format!("the fleet copy is older than {}", bound_words(bound))
                    }
                    (Some(at), None) => {
                        format!(
                            "the fleet copy, as of {}, is too old to show",
                            local_clock(at, now_ms)
                        )
                    }
                };
                format!("this device's own readings only ({why})")
            } else {
                as_of(&format!("this device's {copy}"))
            };
            let mut line = format!("Hub {hub} {failure}{since}; showing {showing}");
            if view.reason.as_deref() == Some(view_reason::REFUSED) {
                line.push_str(&format!(
                    "; check its [servers.{hub}] entry, or run ah login --server {hub}"
                ));
            }
            line
        }
        _ => "Not the hub's fleet view (an origin this version does not know)".to_string(),
    };
    vec![line]
}

/// A failure reason in words (the WebUI's, spec § "As implemented (AL41)").
fn failure_words(reason: &str) -> &'static str {
    match reason {
        view_reason::UNREACHABLE => "unreachable",
        view_reason::TIMEOUT => "not answering",
        view_reason::REFUSED => "refused this device's credential",
        view_reason::UNAVAILABLE => "unavailable (server error)",
        view_reason::UNSUPPORTED => "does not serve account limits",
        view_reason::ALL_ADDRESSES_UNREACHABLE => "unreachable at every address",
        view_reason::ALL_ADDRESSES_TIMEOUT => "not answering at any address",
        _ => "could not be read",
    }
}

/// `fallback-max-age` in words: `24 h`, `90 min`, `45 s`.
fn bound_words(bound: Duration) -> String {
    let seconds = bound.as_secs();
    if seconds >= 3600 && seconds.is_multiple_of(3600) {
        format!("{} h", seconds / 3600)
    } else if seconds >= 60 && seconds.is_multiple_of(60) {
        format!("{} min", seconds / 60)
    } else {
        format!("{seconds} s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000_000;

    fn view(origin: &str) -> AccountLimitsView {
        AccountLimitsView {
            origin: origin.to_string(),
            hub: Some("hub-a".to_string()),
            as_of_ms: Some(NOW - 4 * 60_000),
            hub_unreachable_since_ms: Some(NOW - 60_000),
            reason: Some(view_reason::UNREACHABLE.to_string()),
            scope: Some(view_scope::FLEET.to_string()),
        }
    }

    /// Every origin but the hub's has a line that cannot be mistaken for the
    /// hub's view: it names the hub and says what is shown instead.
    #[test]
    #[serial_test::parallel(env)]
    fn each_origin_is_worded_and_no_fallback_reads_like_the_hub() {
        let day = Some(Duration::from_secs(24 * 3600));
        let hub = view_lines(Some(&view(view_origin::HUB)), NOW, day, Subject::Copy);
        assert_eq!(hub, ["Fleet view from hub hub-a"]);
        let fallback = view_lines(
            Some(&view(view_origin::LOCAL_FALLBACK)),
            NOW,
            day,
            Subject::Copy,
        );
        let [line] = fallback.as_slice() else {
            panic!("{fallback:?}")
        };
        assert!(line.starts_with("Hub hub-a unreachable since "), "{line}");
        assert!(
            line.contains("; showing this device's local copy as of "),
            "{line}"
        );
        assert!(!line.contains("Fleet view"), "{line}");

        // AL49: a hub named by several addresses has two reasons of its own.
        for (reason, words) in [
            (
                view_reason::ALL_ADDRESSES_UNREACHABLE,
                "Hub hub-a unreachable at every address since ",
            ),
            (
                view_reason::ALL_ADDRESSES_TIMEOUT,
                "Hub hub-a not answering at any address since ",
            ),
        ] {
            let mut multi = view(view_origin::LOCAL_FALLBACK);
            multi.reason = Some(reason.to_string());
            let [line] =
                view_lines(Some(&multi), NOW, day, Subject::Copy).try_into().expect("a line");
            assert!(line.starts_with(words), "{line}");
        }

        let mut own = view(view_origin::LOCAL_FALLBACK);
        own.scope = Some(view_scope::OWN_DEVICE.to_string());
        own.reason = Some(view_reason::REFUSED.to_string());
        let [line] = view_lines(Some(&own), NOW, day, Subject::Copy).try_into().expect("a line");
        assert!(
            line.contains(
                "showing this device's own readings only (the fleet copy is older than 24 h)"
            ),
            "{line}"
        );
        assert!(line.contains("refused this device's credential"), "{line}");
        assert!(line.contains("ah login --server hub-a"), "{line}");

        let [line] = view_lines(
            Some(&view(view_origin::LOCAL_FALLBACK)),
            NOW,
            day,
            Subject::History,
        )
        .try_into()
        .expect("a line");
        assert!(line.contains("this device's local history as of"), "{line}");

        let [line] = view_lines(Some(&view(view_origin::LOCAL)), NOW, day, Subject::Copy)
            .try_into()
            .expect("a line");
        assert!(
            line.starts_with("Showing this device's local copy as of "),
            "{line}"
        );
        assert!(
            line.ends_with("as asked; not hub hub-a's fleet view"),
            "{line}"
        );

        assert_eq!(
            view_lines(Some(&local_only_view()), NOW, day, Subject::Copy),
            ["This device's data only (no hub configured)"]
        );
        assert!(view_lines(None, NOW, day, Subject::Copy).is_empty());
    }

    /// Exit status 4's line says what failed: `--local` never asked the hub,
    /// so it does not blame the hub; `--no-fallback` names the option; a
    /// plain read names both the hub and the missing copy.
    #[test]
    #[serial_test::parallel(env)]
    fn the_nothing_printed_line_blames_only_what_was_read() {
        let local = unavailable_line("hub-a", ReadMode::Local, false, "");
        assert!(!local.contains("Hub"), "{local}");
        assert!(local.contains("no local copy"), "{local}");
        let refused = unavailable_line("hub-a", ReadMode::Hub, true, " (unreachable)");
        assert_eq!(
            refused,
            "Hub hub-a could not be read (unreachable); nothing printed (--no-fallback)"
        );
        let both = unavailable_line("hub-a", ReadMode::Hub, false, " (unreachable)");
        assert!(
            both.starts_with(
                "Hub hub-a could not be read (unreachable), and this device has no \
                              local copy"
            ),
            "{both}"
        );
    }

    /// `--hub` takes a catalog name: a URL is refused by clap (exit status
    /// 2), and `--hub-timeout` keeps the setting's bounds.
    #[test]
    #[serial_test::parallel(env)]
    fn the_hub_options_refuse_a_url_and_an_out_of_range_timeout() {
        assert!(parse_hub_name("https://example.com").is_err());
        assert!(parse_hub_name("hub://x").is_err());
        assert!(parse_hub_name("  ").is_err());
        assert_eq!(parse_hub_name("hub-a").as_deref(), Ok("hub-a"));
        assert_eq!(parse_hub_timeout("2s"), Ok(Duration::from_secs(2)));
        assert!(parse_hub_timeout("0s").is_err());
        assert!(parse_hub_timeout("61s").is_err());
        assert!(parse_hub_timeout("soon").is_err());
    }
}
