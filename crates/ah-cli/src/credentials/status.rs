// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah credentials status`: every account's usage-limit windows, reset times,
//! availability and credential expiry (milestone AL4 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`;
//! `specs/Account-Limits-Dashboard.md` § CLI; `specs/CLI/credentials.md`).
//!
//! **Transport.** The command reads the local daemon's account limits REST API
//! (`GET /api/v1/account-limits`, and `/events` for `--watch`). It finds the
//! daemon, or starts it, through the same auto-daemonization path as every
//! other on-demand client ([`crate::rest_cli::observer_local_daemon_ensure_options`];
//! a running daemon of another version is used, never replaced), and
//! authenticates with a GUI token minted over the control socket
//! (`MintUiCredential`, `specs/Sensitive-Data-Sources.md` § SDS5). The token
//! is connection-bound: the command keeps the control connection it was
//! minted on open while it runs, and the daemon revokes the token when that
//! connection closes, so no run leaves a live token behind. It is held only
//! in memory and is never printed or logged.
//!
//! **Offline fallback.** When no daemon can be reached at all, the command
//! opens the daemon database read-only, says "daemon not running; showing
//! stored observations" on stderr, and renders the stored rows through the
//! REST server's own list builder
//! ([`ah_rest_server::handlers::account_limits::read_account_limits_list`]),
//! so the table and the JSON are the ones the daemon would have served. A
//! daemon that answers but refuses (a sandboxed caller, an HTTP error) is an
//! error, not a fallback: showing stored state as if no daemon ran would
//! misreport what happened.
//!
//! **Output.** The default table has one row per account (columns ACCOUNT,
//! PLAN, 5H, WEEKLY, OTHER, AVAILABLE, CREDENTIAL, SESSION · 2FA, AGE; PLAN and
//! SESSION · 2FA only when some account has a value, and the limit provider only
//! inside ACCOUNT when the agent does not imply it: milestone AL4b). An
//! ACCOUNT argument prints the single-account view instead: the full
//! credential breakdown (agent credential, soft browser session, hard
//! factors, plan and its source) and every window. `--json` prints the REST
//! list shape ([`AccountLimitsList`]), whose optional `credential_summary`
//! is what the CREDENTIAL and SESSION · 2FA badges render. `--watch` keeps the view
//! live over SSE: it redraws the table on every event (and re-reads the list
//! every 30 s so countdowns, presumed resets and staleness stay true), or with
//! `--json` prints one `{"event": …, "data": …}` object per line (NDJSON),
//! starting with the `snapshot`. Ctrl-C ends a watch with exit status 0.
//!
//! **No secret on any surface.** Everything printed comes from the REST
//! contract types, which have no field that can carry a token, cookie or seed.

#![allow(clippy::disallowed_methods)] // CLI is allowed to print to stdout/stderr

use std::collections::{BTreeMap, BTreeSet};
use std::io::{IsTerminal as _, Write as _};
use std::time::Duration;

use ah_account_limits_hub::dense;
use ah_core::control_plane_wire::UI_CREDENTIAL_CONNECTION_GUI_TOKEN;
use ah_credentials::CredentialsConfig;
use ah_credentials::account_health::{
    AccountHealthRecord, HealthState, RecoveryCause, UnhealthyCause,
};
use ah_rest_api_contract::{
    ACCOUNT_LIMITS_CREDENTIALS_UPDATED_EVENT, ACCOUNT_LIMITS_REFRESH_FINISHED_EVENT,
    ACCOUNT_LIMITS_REFRESH_PUSHED_EVENT, ACCOUNT_LIMITS_SNAPSHOT_EVENT, ACCOUNT_LIMITS_VIEW_EVENT,
    ACCOUNT_LIMITS_WINDOW_UPDATED_EVENT, AccountCredentialFactor, AccountCredentialFacts,
    AccountCredentialSummary, AccountCredentialsUpdated, AccountLimitWindow,
    AccountLimitWindowUpdated, AccountLimits, AccountLimitsList, AccountLimitsQuery,
    AccountLimitsRefreshAccepted, AccountLimitsRefreshFinished, AccountLimitsRefreshPushed,
    AccountLimitsRefreshRefused, AccountLimitsSort, AccountResetCredits,
};
use anyhow::{Context as _, Result, anyhow, bail};
use clap::ValueEnum;

use crate::table_utils::GridTable;

/// The note printed (on stderr) when the stored state is shown instead of the
/// daemon's (spec § CLI, "Transport").
pub const OFFLINE_NOTE: &str = "daemon not running; showing stored observations";

/// How often a watched table is re-read from the daemon, so that countdowns,
/// presumed resets and staleness move even when nothing is observed.
const WATCH_REFRESH_INTERVAL: Duration = Duration::from_secs(30);
/// How often an offline watch re-reads the database.
const OFFLINE_POLL_INTERVAL: Duration = Duration::from_secs(2);
/// The longest wait between attempts to reconnect a watch to the daemon.
const MAX_RECONNECT_BACKOFF: Duration = Duration::from_secs(30);
/// Timeout of one non-streaming REST request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a running daemon's control socket may take to accept a
/// connection before the local copy is read from the database instead.
const RUNNING_DAEMON_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// `--sort`: the order of the accounts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum StatusSort {
    /// Soonest availability first (spec § Availability).
    Availability,
    /// By limit provider; within one, weekly-depleted accounts by the weekly
    /// reset, then 5-hour-depleted by the 5-hour reset, then the most weekly
    /// remaining first (the default).
    #[default]
    Provider,
}

impl From<StatusSort> for LimitsSort {
    fn from(sort: StatusSort) -> Self {
        match sort {
            StatusSort::Availability => LimitsSort::Availability,
            StatusSort::Provider => LimitsSort::Provider,
        }
    }
}

/// `ah account-limits --sort`: the WebUI dashboard's orders (milestone AL42;
/// `specs/Account-Limits-Dashboard.md` § "Pacing and the underutilization
/// score", "The other orders"). `availability` and `provider` are asked of
/// the server (AL5, the `sort` query); every order but `availability` is
/// evaluated here, at the command's clock, as the WebUI evaluates it at its
/// render time ([`super::dense_table::sort_accounts`]; `provider` since AL45).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum LimitsSort {
    /// The 5-hour underutilization score: the most slowly used first, then
    /// accounts with no 5-hour reading, then depleted ones (the default).
    #[default]
    Underutilization,
    /// The nearest reset of any window first; none ahead last.
    NearestReset,
    /// By account id.
    Alphabetical,
    /// The oldest registry account first; unknown age last.
    Age,
    /// Soonest availability first (spec § Availability).
    Availability,
    /// By limit provider; within one, weekly-depleted accounts by the weekly
    /// reset, then 5-hour-depleted by the 5-hour reset, then the most weekly
    /// remaining first.
    Provider,
}

impl LimitsSort {
    /// The server's order for this sort, when the server sorts it; `None`
    /// for an order evaluated here.
    fn server_sort(self) -> Option<AccountLimitsSort> {
        match self {
            LimitsSort::Availability => Some(AccountLimitsSort::Availability),
            LimitsSort::Provider => Some(AccountLimitsSort::Provider),
            _ => None,
        }
    }
}

/// What `ah credentials status` (and `ah account-limits`) was asked for.
#[derive(Debug, Clone)]
pub struct StatusOptions {
    /// One account: `<agent>:<name>`, a registry name or an alias.
    pub account: Option<String>,
    /// Only accounts of this limit provider.
    pub provider: Option<String>,
    /// Only accounts of this agent.
    pub agent: Option<String>,
    /// The order.
    pub sort: LimitsSort,
    /// The hub and the local copy (milestone AL42): `--hub`, `--local`,
    /// `--no-fallback`, `--hub-timeout`.
    pub hub: super::hub_view::HubArgs,
    /// `ah account-limits`'s form (milestone AL42): the WebUI dense table's
    /// columns and the view line above it, and the row detail's pace for
    /// an ACCOUNT. `ah credentials status` keeps its own table (Open
    /// Question 22).
    pub dense: bool,
    /// Print JSON (with `watch`, NDJSON).
    pub json: bool,
    /// Keep the view live.
    pub watch: bool,
    /// Ask the daemon for a manual refresh of the listed accounts first, and
    /// wait for it (milestone AL11).
    pub refresh: bool,
    /// The longest wait for a `refresh`.
    pub refresh_timeout: Duration,
    /// `--history`: print one window's stored history of the one account
    /// `account` names instead of the view (milestone AL18).
    pub history: Option<HistoryRequest>,
}

/// `--history <WINDOW>` with `--since`, `--scope` and `--limit` (milestone
/// AL18): which rows of which window to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryRequest {
    /// The window kind's stored spelling (`rolling_5h`, `weekly`, …).
    pub window_kind: String,
    /// The window's scope; the account-wide window when `None`.
    pub scope: Option<String>,
    /// Only rows observed at or after this time (Unix milliseconds).
    pub since_ms: Option<i64>,
    /// At most this many rows (the newest), 1-5000.
    pub limit: i64,
}

impl HistoryRequest {
    /// Parse the flags at `now_ms`. `window` is a window kind, or `5h` for
    /// `rolling_5h` (the table's column name); `since` a duration back from
    /// now (`90m`, `36h`, `7d`, `2w`, `30s`) or an RFC 3339 time.
    pub fn parse(
        window: &str,
        scope: Option<String>,
        since: Option<&str>,
        limit: i64,
        now_ms: i64,
    ) -> Result<Self> {
        let spelling = match window.trim().to_ascii_lowercase().as_str() {
            "5h" => "rolling_5h".to_string(),
            other => other.to_string(),
        };
        let kind = ah_account_limits::WindowKind::parse(&spelling).map_err(|_| {
            anyhow!(
                "--history takes a window kind: 5h, {}",
                ah_account_limits::WindowKind::ALL
                    .iter()
                    .map(|kind| kind.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?;
        let since_ms = since.map(|since| parse_since(since, now_ms)).transpose()?;
        Ok(Self {
            window_kind: kind.as_str().to_string(),
            scope,
            since_ms,
            limit,
        })
    }

    fn query(&self) -> ah_rest_api_contract::AccountLimitHistoryQuery {
        ah_rest_api_contract::AccountLimitHistoryQuery {
            window_kind: Some(self.window_kind.clone()),
            scope: self.scope.clone(),
            since_ms: self.since_ms,
            until_ms: None,
            before_observation_id: None,
            limit: Some(self.limit),
        }
    }
}

/// `--since`: a duration back from `now_ms` (a positive whole number and one
/// of `s`, `m`, `h`, `d`, `w`) or an RFC 3339 time
/// (<https://www.rfc-editor.org/rfc/rfc3339>).
fn parse_since(since: &str, now_ms: i64) -> Result<i64> {
    let since = since.trim();
    let invalid =
        || anyhow!("--since takes a duration back from now (90m, 36h, 7d, 2w) or an RFC 3339 time");
    if let Ok(at) = chrono::DateTime::parse_from_rfc3339(since) {
        return Ok(at.timestamp_millis());
    }
    let split = since.find(|c: char| !c.is_ascii_digit()).ok_or_else(invalid)?;
    let (count, unit) = since.split_at(split);
    let count: i64 = count.parse().map_err(|_| invalid())?;
    let unit_ms: i64 = match unit {
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        "d" => 86_400_000,
        "w" => 7 * 86_400_000,
        _ => return Err(invalid()),
    };
    if count <= 0 {
        return Err(invalid());
    }
    let back = count.checked_mul(unit_ms).ok_or_else(invalid)?;
    Ok(now_ms.saturating_sub(back))
}

impl StatusOptions {
    fn query(&self) -> AccountLimitsQuery {
        AccountLimitsQuery {
            provider: self.provider.clone(),
            agent: self.agent.clone(),
            sort: self.sort.server_sort(),
            changed_since: None,
        }
    }
}

/// Run `ah credentials status` (and `ah account-limits`, which maps its
/// arguments onto the same options).
///
/// Milestone AL42 (spec § CLI, "Transport from AL42"): with a hub (the
/// `sync-server`, or `--hub`) every read goes through the hub-view reader
/// ([`super::hub_view`]), directly, with this process's own catalog
/// credential, and falls back to the device's local copy, marked; without
/// one the local daemon is the source, as before AL42 (it is found or
/// started, and the database is read when none can be).
///
/// An outcome other than success is a [`LimitsExit`] error carrying the exit
/// status: 2 for a hub the catalog does not name, 3 after printing the local
/// copy in the hub's place, 4 when nothing could be printed.
pub async fn run_status(credentials: &CredentialsConfig, options: StatusOptions) -> Result<()> {
    let selection = match options.account.as_deref() {
        Some(account) => Some(AccountSelection::resolve(credentials, account).await?),
        None => None,
    };
    match super::hub_view::HubPlan::resolve(credentials, &options.hub)? {
        super::hub_view::HubPlan::NotConfigured => {
            if options.hub.no_fallback {
                // The local copy is all there is, and it was refused.
                eprintln!("{NO_HUB_NO_FALLBACK}");
                return Err(LimitsExit::new(EXIT_NOTHING_PRINTED).into());
            }
            run_daemon_view(credentials, options, selection).await
        }
        super::hub_view::HubPlan::Reader(hub) => {
            run_hub_view(credentials, options, selection, *hub).await
        }
    }
}

/// The view from the local daemon, as before AL42: no hub is configured, so
/// the daemon's store is the whole view (`view.origin` `local_only`).
async fn run_daemon_view(
    credentials: &CredentialsConfig,
    options: StatusOptions,
    selection: Option<AccountSelection>,
) -> Result<()> {
    if let Some(history) = &options.history {
        return run_history(credentials, &options, history).await;
    }
    let query = options.query();
    // Held logins (`specs/Remote-LLM-Proxy-Held-Logins.md` § Failure behaviour of held
    // logins): their state comes from this host's registry, not the daemon.
    let held = HeldCells::load(credentials).await;
    if let Some(note) = held.registry_note() {
        eprintln!("{note}");
    }
    let printer = Printer::new(&options, held, selection.is_some(), None);
    let mut interrupt = Interrupt::install()?;
    let mut out = std::io::stdout();

    let connection = tokio::select! {
        connection = DaemonConnection::connect() => connection,
        () = interrupt.recv() => return Ok(()),
    };
    match connection {
        Ok(connection) => {
            if options.refresh {
                // This device's accounts: the daemon's scheduler refreshes
                // its own registry, and the hub's view (milestone AL40) also
                // lists other devices' accounts, which it cannot refresh.
                let list =
                    select_accounts(connection.list_local(&query).await?, selection.as_ref())?;
                let outcomes = tokio::select! {
                    outcomes = refresh_accounts(&connection, &list, options.refresh_timeout) => outcomes?,
                    () = interrupt.recv() => return Ok(()),
                };
                // On stderr, so that `--json` output stays the list alone.
                eprint!(
                    "{}",
                    render_refresh_report(&list, &outcomes, chrono::Utc::now().timestamp_millis())
                );
            }
            if options.watch {
                watch_daemon(
                    connection,
                    &query,
                    selection.as_ref(),
                    printer,
                    &mut interrupt,
                )
                .await
            } else {
                let list = connection.list(&query).await?;
                let list = select_accounts(list, selection.as_ref())?;
                let mut printer = printer;
                printer
                    .show_last_windows(&list, |id, query| {
                        let connection = &connection;
                        async move { connection.history(&id, &query, false).await }
                    })
                    .await;
                printer.print(&mut out, list)
            }
        }
        Err(ConnectError::Unreachable(reason)) => {
            tracing::debug!(error = %format!("{reason:#}"), "account limits: no daemon reachable");
            eprintln!("{OFFLINE_NOTE}");
            let store = OfflineStore::open(credentials).await.map_err(no_local_copy)?;
            if options.refresh {
                // A refresh is the daemon's scheduler's: show what is stored,
                // and fail, so a script does not take it for a refresh.
                let list = select_accounts(store.list(&query).await?, selection.as_ref())?;
                printer.print(&mut out, list)?;
                bail!("{NO_REFRESH_OFFLINE}");
            }
            if options.watch {
                watch_offline(&store, &query, selection.as_ref(), printer, &mut interrupt).await
            } else {
                let list = select_accounts(store.list(&query).await?, selection.as_ref())?;
                let mut printer = printer;
                printer
                    .show_last_windows(&list, |id, query| {
                        let store = &store;
                        async move { store.history(&id, &query).await }
                    })
                    .await;
                printer.print(&mut out, list)
            }
        }
        Err(ConnectError::Refused(error)) => Err(error),
    }
}

/// The view through the hub-view reader (milestone AL42): the hub's, or the
/// local copy, marked, when the hub cannot be read; `--local` reads the copy
/// on purpose. A plain read never starts the daemon; `--refresh` asks it
/// (starting it), waits for each refresh to reach the hub, then reads.
async fn run_hub_view(
    credentials: &CredentialsConfig,
    options: StatusOptions,
    selection: Option<AccountSelection>,
    hub: super::hub_view::CliHub,
) -> Result<()> {
    if let Some(history) = &options.history {
        return run_hub_history(credentials, &options, history, &hub).await;
    }
    let query = options.query();
    let held = HeldCells::load(credentials).await;
    if let Some(note) = held.registry_note() {
        eprintln!("{note}");
    }
    let printer = Printer::new(
        &options,
        held,
        selection.is_some(),
        Some(hub.settings.fallback_max_age),
    );
    let mut interrupt = Interrupt::install()?;
    let mut refresh_failed = false;
    if options.refresh {
        let connection = tokio::select! {
            connection = DaemonConnection::connect() => connection,
            () = interrupt.recv() => return Ok(()),
        };
        match connection {
            Ok(connection) => {
                // This device's accounts, which its scheduler refreshes; the
                // command waits for each one's `refresh_pushed` (the daemon
                // relays the hub), so the hub read below holds the reading.
                let list =
                    select_accounts(connection.list_local(&query).await?, selection.as_ref())?;
                let outcomes = tokio::select! {
                    outcomes = refresh_accounts(&connection, &list, options.refresh_timeout) => outcomes?,
                    () = interrupt.recv() => return Ok(()),
                };
                eprint!(
                    "{}",
                    render_refresh_report(&list, &outcomes, chrono::Utc::now().timestamp_millis())
                );
            }
            Err(ConnectError::Unreachable(reason)) => {
                tracing::debug!(error = %format!("{reason:#}"), "account limits: no daemon reachable");
                refresh_failed = true;
            }
            Err(ConnectError::Refused(error)) => return Err(error),
        }
    }
    if options.watch {
        return watch_hub(&hub, &query, selection.as_ref(), printer, &mut interrupt).await;
    }
    let list = tokio::select! {
        list = hub.reader.list(&query, hub.mode) => list,
        () = interrupt.recv() => return Ok(()),
    };
    let list = match list {
        Ok(list) => list.into_inner(),
        Err(error) => return Err(hub.read_failure(error)),
    };
    let list = select_accounts(list, selection.as_ref())?;
    let status = exit_status_of(list.view.as_ref());
    let mut printer = printer;
    printer
        .show_last_windows(&list, |id, query| {
            let hub = &hub;
            async move {
                match hub.reader.history(&id, &query, hub.mode).await {
                    Ok(answer) => Ok(answer.into_inner()),
                    Err(error) => Err(hub.read_failure(error)),
                }
            }
        })
        .await;
    printer.print(&mut std::io::stdout(), list)?;
    if refresh_failed {
        // The view was printed; the refresh the command was asked for was
        // not made, which a script must not take for success.
        bail!("{NO_REFRESH_OFFLINE}");
    }
    finish(status)
}

/// `Ok` for exit status 0, else the [`LimitsExit`] that carries it.
fn finish(status: i32) -> Result<()> {
    // `main` ends the process with the status at once: what was printed
    // must be out first.
    let _ = std::io::stdout().flush();
    if status == 0 {
        Ok(())
    } else {
        Err(LimitsExit::new(status).into())
    }
}

/// The exit status of printing an answer with `view` (spec
/// `CLI/account-limits.md` § Exit status): 3 for the local copy printed in
/// the hub's place, else 0.
fn exit_status_of(view: Option<&ah_rest_api_contract::AccountLimitsView>) -> i32 {
    match view {
        Some(view) if view.origin == ah_rest_api_contract::view_origin::LOCAL_FALLBACK => {
            EXIT_FALLBACK
        }
        _ => 0,
    }
}

/// Exit status 2: a usage error (a URL or an unknown catalog name for
/// `--hub`).
pub const EXIT_USAGE: i32 = 2;
/// Exit status 3: the hub could not be read and the local copy was printed
/// in its place, marked.
pub const EXIT_FALLBACK: i32 = 3;
/// Exit status 4: nothing could be printed (the hub could not be read and
/// `--no-fallback` was given, or no local copy exists).
pub const EXIT_NOTHING_PRINTED: i32 = 4;

/// The line of `--no-fallback` when no hub is configured: the local copy is
/// all there is, and the option refuses it.
pub const NO_HUB_NO_FALLBACK: &str = "No hub is configured (credentials.account-limits.sync-server, or --hub), and \
     --no-fallback refuses this device's local copy: nothing printed";

/// An exit status other than 0 or 1 (spec `CLI/account-limits.md` § Exit
/// status). `main` exits with `code` and prints nothing more: the command
/// has said why on stderr already.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LimitsExit {
    /// The exit status.
    pub code: i32,
}

impl LimitsExit {
    /// An exit with `code`.
    pub fn new(code: i32) -> Self {
        Self { code }
    }
}

impl std::fmt::Display for LimitsExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "account limits: exit status {}", self.code)
    }
}

impl std::error::Error for LimitsExit {}

// ---------------------------------------------------------------------------
// Account selection
// ---------------------------------------------------------------------------

/// The accounts `ACCOUNT` names: an `<agent>:<name>` id, or a registry name or
/// alias (a name several agents share selects each of them).
#[derive(Debug, Clone)]
struct AccountSelection {
    argument: String,
    ids: BTreeSet<String>,
}

impl AccountSelection {
    async fn resolve(credentials: &CredentialsConfig, argument: &str) -> Result<Self> {
        let mut ids = BTreeSet::new();
        if argument.contains(':') {
            ids.insert(argument.to_string());
        }
        // Never echo the load error: a TOML diagnostic can quote a line of
        // `accounts.toml`, which can hold a secret.
        let registry = ah_credentials::storage::load_registry(credentials)
            .await
            .map_err(|_| anyhow!("the credential account registry could not be loaded"))?;
        for account in &registry.accounts {
            if account.name == argument || account.has_alias(argument) {
                ids.insert(format!("{}:{}", account.agent.cli_arg(), account.name));
            }
        }
        Ok(Self {
            argument: argument.to_string(),
            ids,
        })
    }

    fn selects(&self, account: &AccountLimits) -> bool {
        self.ids.contains(&account.account_id) || account.name == self.argument
    }

    fn selects_id(&self, account_id: &str) -> bool {
        self.ids.contains(account_id)
            || account_id.split_once(':').is_some_and(|(_, name)| name == self.argument)
    }
}

/// `list` narrowed to `selection`; an error when it selects nothing.
fn select_accounts(
    mut list: AccountLimitsList,
    selection: Option<&AccountSelection>,
) -> Result<AccountLimitsList> {
    let Some(selection) = selection else {
        return Ok(list);
    };
    list.accounts.retain(|account| selection.selects(account));
    if list.accounts.is_empty() {
        bail!(
            "no account matches {:?} (name it as <agent>:<name>, a registry name or an alias)",
            selection.argument
        );
    }
    Ok(list)
}

// ---------------------------------------------------------------------------
// The daemon
// ---------------------------------------------------------------------------

/// The GUI token. Never printed: `Debug` shows nothing of it.
struct UiToken(String);

impl std::fmt::Debug for UiToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("UiToken(<redacted>)")
    }
}

/// Why no connection to the daemon was made.
pub(super) enum ConnectError {
    /// No daemon could be reached or started: the offline fallback applies.
    Unreachable(anyhow::Error),
    /// A daemon answered and refused, or could not be used: an error.
    Refused(anyhow::Error),
}

/// An authenticated connection to the local daemon's REST API.
pub(super) struct DaemonConnection {
    http: reqwest::Client,
    /// `http://host:port`, without a trailing slash.
    base_url: String,
    token: UiToken,
    /// The control-socket connection the token was minted on. The token is
    /// connection-bound: the daemon revokes it when this closes, which
    /// happens however the command ends (drop, error, Ctrl-C, a kill), so no
    /// run leaves a live token behind. Held, never used again: the `Mutex`
    /// only makes the connection `Sync` (the stream is `Send` alone), so the
    /// hub-view reader's local copy can share it across tasks. It is never
    /// locked, so it cannot block an async task or deadlock.
    _control: std::sync::Mutex<ah_ipc::BoxedIpcStream>,
}

impl std::fmt::Debug for DaemonConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonConnection")
            .field("base_url", &self.base_url)
            .field("token", &self.token)
            .finish_non_exhaustive()
    }
}

impl DaemonConnection {
    /// Find or start the daemon and mint a GUI token on its control socket.
    pub(super) async fn connect() -> std::result::Result<Self, ConnectError> {
        let options = crate::rest_cli::observer_local_daemon_ensure_options()
            .map_err(ConnectError::Unreachable)?;
        let stream = crate::daemon::launchd_start::ensure_daemon_running(options)
            .await
            .context("finding or starting the local daemon")
            .map_err(ConnectError::Unreachable)?;
        Self::on_control_stream(stream).await
    }

    /// The daemon if it runs, never starting one (milestone AL42: a read of
    /// the local copy needs no daemon, and must not start one): its control
    /// socket answers within [`RUNNING_DAEMON_CONNECT_TIMEOUT`], or it is
    /// [`ConnectError::Unreachable`].
    pub(super) async fn connect_running() -> std::result::Result<Self, ConnectError> {
        let options = crate::rest_cli::observer_local_daemon_ensure_options()
            .map_err(ConnectError::Unreachable)?;
        let stream = tokio::time::timeout(
            RUNNING_DAEMON_CONNECT_TIMEOUT,
            ah_ipc::connect_trusted(&options.control_sock_path),
        )
        .await
        .map_err(|_| ConnectError::Unreachable(anyhow!("the daemon's control socket is silent")))?
        .context("connecting to a running local daemon")
        .map_err(ConnectError::Unreachable)?;
        Self::on_control_stream(stream).await
    }

    /// Mint the GUI token on the daemon's control `stream` and address its
    /// REST API.
    async fn on_control_stream(
        mut stream: ah_ipc::BoxedIpcStream,
    ) -> std::result::Result<Self, ConnectError> {
        // The spawned daemon writes `server.pid`; resolve again now that it
        // runs (as `ah webui` does).
        let pid_file = crate::daemon::resolve_active_pid_file_path();
        let base_url = crate::rest_cli::local_daemon_rest_base_url_from_pid_file(&pid_file)
            .map_err(ConnectError::Refused)?
            .trim_end_matches('/')
            .to_string();
        // A connection-bound token, so that nothing outlives this process
        // (`UI_CREDENTIAL_CONNECTION_GUI_TOKEN`): a 12-hour GUI token per run
        // would let a polling script exhaust the daemon's UI credentials. A
        // daemon that predates the kind refuses it as unknown; it also
        // predates the account limits API, so there is nothing to fall back to.
        let token = ah_server::rpc::client::request_ui_credential_on_stream(
            &mut stream,
            UI_CREDENTIAL_CONNECTION_GUI_TOKEN,
        )
        .await
        .map_err(|reason| {
            ConnectError::Refused(anyhow!(
                "the daemon refused a read credential for account limits: {reason}"
            ))
        })?;
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("building the HTTP client")
            .map_err(ConnectError::Refused)?;
        Ok(Self {
            http,
            base_url,
            token: UiToken(token),
            _control: std::sync::Mutex::new(stream),
        })
    }

    fn url(&self, path: &str, query: &AccountLimitsQuery) -> Result<reqwest::Url> {
        let mut url =
            reqwest::Url::parse(&format!("{}/api/v1/account-limits{path}", self.base_url))
                .context("the daemon's REST address is not a URL")?;
        {
            let mut pairs = url.query_pairs_mut();
            if let Some(provider) = &query.provider {
                pairs.append_pair("provider", provider);
            }
            if let Some(agent) = &query.agent {
                pairs.append_pair("agent", agent);
            }
            if let Some(sort) = query.sort {
                pairs.append_pair(
                    "sort",
                    match sort {
                        AccountLimitsSort::Availability => "availability",
                        AccountLimitsSort::Provider => "provider",
                    },
                );
            }
        }
        if url.query() == Some("") {
            url.set_query(None);
        }
        Ok(url)
    }

    fn authorization(&self) -> String {
        format!(
            "{} {}",
            ah_rest_server::data_auth::UI_TOKEN_SCHEME,
            self.token.0
        )
    }

    /// `GET /api/v1/account-limits`.
    pub(super) async fn list(&self, query: &AccountLimitsQuery) -> Result<AccountLimitsList> {
        self.list_from(self.url("", query)?).await
    }

    /// `GET /api/v1/account-limits?view=local` (milestone AL40): the daemon's
    /// own copy rather than the hub's view it relays, so the accounts are this
    /// device's, the ones its scheduler can refresh. A daemon older than AL40
    /// ignores the parameter and answers its own store, which is the same.
    pub(super) async fn list_local(&self, query: &AccountLimitsQuery) -> Result<AccountLimitsList> {
        let mut url = self.url("", query)?;
        url.query_pairs_mut()
            .append_pair("view", ah_rest_api_contract::ACCOUNT_LIMITS_VIEW_LOCAL);
        self.list_from(url).await
    }

    async fn list_from(&self, url: reqwest::Url) -> Result<AccountLimitsList> {
        let response = self
            .http
            .get(url)
            .header(reqwest::header::AUTHORIZATION, self.authorization())
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .context("reading account limits from the daemon")?;
        let response = ensure_success(response).await?;
        response.json().await.context("decoding the account limits list")
    }

    /// `GET /api/v1/account-limits/{account_id}/history` (milestone AL18);
    /// with `local`, `?view=local`: the daemon's own copy (milestone AL42).
    pub(super) async fn history(
        &self,
        account_id: &str,
        query: &ah_rest_api_contract::AccountLimitHistoryQuery,
        local: bool,
    ) -> Result<ah_rest_api_contract::AccountLimitHistory> {
        let mut url = self.url(
            &format!("/{}/history", percent_encode_segment(account_id)),
            &AccountLimitsQuery::default(),
        )?;
        {
            let mut pairs = url.query_pairs_mut();
            if let Some(kind) = &query.window_kind {
                pairs.append_pair("window_kind", kind);
            }
            if let Some(scope) = &query.scope {
                pairs.append_pair("scope", scope);
            }
            if let Some(since) = query.since_ms {
                pairs.append_pair("since_ms", &since.to_string());
            }
            if let Some(until) = query.until_ms {
                pairs.append_pair("until_ms", &until.to_string());
            }
            if let Some(before) = &query.before_observation_id {
                pairs.append_pair("before_observation_id", before);
            }
            if let Some(limit) = query.limit {
                pairs.append_pair("limit", &limit.to_string());
            }
            if local {
                pairs.append_pair("view", ah_rest_api_contract::ACCOUNT_LIMITS_VIEW_LOCAL);
            }
        }
        let response = self
            .http
            .get(url)
            .header(reqwest::header::AUTHORIZATION, self.authorization())
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .context("reading account limit history from the daemon")?;
        let response = ensure_success(response).await?;
        response.json().await.context("decoding the account limit history")
    }

    /// `GET /api/v1/account-limits/events`, as an open response.
    async fn events(&self, query: &AccountLimitsQuery) -> Result<reqwest::Response> {
        let response = self
            .http
            .get(self.url("/events", query)?)
            .header(reqwest::header::AUTHORIZATION, self.authorization())
            .header(reqwest::header::ACCEPT, "text/event-stream")
            .send()
            .await
            .context("subscribing to account limit events")?;
        ensure_success(response).await
    }
}

/// `response`, or an error naming its status and (bounded) body. The body is
/// the server's problem document, which by construction carries no secret.
async fn ensure_success(response: reqwest::Response) -> Result<reqwest::Response> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let body = response.text().await.unwrap_or_default();
    let body: String = body.chars().take(500).collect();
    bail!("the daemon answered {status}: {}", body.trim())
}

// ---------------------------------------------------------------------------
// The offline store
// ---------------------------------------------------------------------------

/// The daemon database, opened read-only.
struct OfflineStore<'a> {
    pool: ah_local_db::AnyPool,
    credentials: &'a CredentialsConfig,
}

impl<'a> OfflineStore<'a> {
    async fn open(credentials: &'a CredentialsConfig) -> Result<Self> {
        let pool = open_daemon_database_read_only().await?;
        Ok(Self { pool, credentials })
    }

    async fn list(&self, query: &AccountLimitsQuery) -> Result<AccountLimitsList> {
        let mut list = ah_rest_server::handlers::account_limits::read_account_limits_list(
            &self.pool,
            Some(self.credentials),
            ah_local_db::DEFAULT_TENANT_ID,
            query,
            chrono::Utc::now().timestamp_millis(),
        )
        .await
        .map_err(|error| anyhow!("reading the stored account limits: {error}"))?;
        // The daemon's store with no hub configured (milestone AL42): marked
        // as the daemon marks it, so `--json` always carries `view`.
        list.view = Some(super::hub_view::local_only_view());
        Ok(list)
    }
}

/// No hub is configured, no daemon answers, and the daemon database cannot
/// be read (none, unreadable, or one without the account limits store): the
/// local copy, all there is, does not exist, so nothing is printed (spec
/// `CLI/account-limits.md` § Exit status, 4). The reason goes to stderr
/// first, since `main` adds nothing to a [`LimitsExit`].
fn no_local_copy(error: anyhow::Error) -> anyhow::Error {
    eprintln!("{error:#}");
    LimitsExit::new(EXIT_NOTHING_PRINTED).into()
}

/// The daemon database, opened read-only, once it is known to hold the
/// account limits store. It is never migrated or written.
pub(super) async fn open_daemon_database_read_only() -> Result<ah_local_db::AnyPool> {
    if let Some(refusal) = crate::daemon::direct_db_open::direct_daemon_db_open_refusal(
        "reading the account limits from the daemon database",
        crate::daemon::direct_db_open::DirectDbOpen::Fallback,
    ) {
        anyhow::bail!(refusal);
    }
    let path = ah_server::recorder::default_daemon_db_path();
    let pool = ah_local_db::connection::open_sqlite_read_only(&path).await.with_context(|| {
        format!(
            "no daemon is running and its database {} could not be read",
            path.display()
        )
    })?;
    // The reader never migrates: a database the daemon last opened before
    // the account limits store existed has none of its tables, and a raw
    // "no such table" from the first query would not say why.
    let (tables,) = sqlx::query_as::<_, (i64,)>(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN \
             ('account_limit_windows', 'account_credential_facts', \
             'account_limit_collector_state')",
    )
    .fetch_one(&pool)
    .await
    .with_context(|| format!("reading the schema of {}", path.display()))?;
    if tables < 3 {
        bail!(
            "no daemon is running, and its database {} has no account limits store yet \
                 (a daemon of this version creates it when it starts)",
            path.display()
        );
    }
    Ok(pool)
}

impl OfflineStore<'_> {
    async fn history(
        &self,
        account_id: &str,
        query: &ah_rest_api_contract::AccountLimitHistoryQuery,
    ) -> Result<ah_rest_api_contract::AccountLimitHistory> {
        ah_rest_server::handlers::account_limits::read_account_limit_history(
            &self.pool,
            Some(self.credentials),
            ah_local_db::DEFAULT_TENANT_ID,
            account_id,
            query,
            chrono::Utc::now().timestamp_millis(),
        )
        .await
        .map_err(|error| anyhow!("reading the stored account limit history: {error}"))
    }
}

/// `segment` percent-encoded as one URL path segment (`claude:work-a` as
/// `claude%3Awork-a`, the spelling the routes document).
fn percent_encode_segment(segment: &str) -> String {
    let mut encoded = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

// ---------------------------------------------------------------------------
// History (milestone AL18)
// ---------------------------------------------------------------------------

/// `ah credentials status ACCOUNT --history WINDOW`: the stored history of
/// one window of the one account ACCOUNT names, from the daemon, or from the
/// database read-only when no daemon can be reached (with the same note as
/// the view).
async fn run_history(
    credentials: &CredentialsConfig,
    options: &StatusOptions,
    history: &HistoryRequest,
) -> Result<()> {
    let account_id = history_account(credentials, options).await?;
    let query = history.query();
    let mut interrupt = Interrupt::install()?;
    let connection = tokio::select! {
        connection = DaemonConnection::connect() => connection,
        () = interrupt.recv() => return Ok(()),
    };
    let answer = match connection {
        Ok(connection) => connection.history(&account_id, &query, false).await?,
        Err(ConnectError::Unreachable(reason)) => {
            tracing::debug!(error = %format!("{reason:#}"), "account limits: no daemon reachable");
            eprintln!("{OFFLINE_NOTE}");
            let mut answer = OfflineStore::open(credentials)
                .await
                .map_err(no_local_copy)?
                .history(&account_id, &query)
                .await?;
            answer.view = Some(super::hub_view::local_only_view());
            answer
        }
        Err(ConnectError::Refused(error)) => return Err(error),
    };
    print_history(&answer, options.json, None)
}

/// `--history` through the hub-view reader (milestone AL42): the hub's
/// history route, which holds every device's readings, or the local copy's,
/// marked, when the hub cannot be read.
async fn run_hub_history(
    credentials: &CredentialsConfig,
    options: &StatusOptions,
    history: &HistoryRequest,
    hub: &super::hub_view::CliHub,
) -> Result<()> {
    let account_id = history_account(credentials, options).await?;
    let query = history.query();
    let mut interrupt = Interrupt::install()?;
    let answer = tokio::select! {
        answer = hub.reader.history(&account_id, &query, hub.mode) => answer,
        () = interrupt.recv() => return Ok(()),
    };
    let answer = match answer {
        Ok(answer) => answer.into_inner(),
        Err(error) => return Err(hub.read_failure(error)),
    };
    let status = exit_status_of(answer.view.as_ref());
    print_history(&answer, options.json, Some(hub.settings.fallback_max_age))?;
    finish(status)
}

/// The one account `--history` reads: ACCOUNT must name exactly one.
async fn history_account(
    credentials: &CredentialsConfig,
    options: &StatusOptions,
) -> Result<String> {
    let argument = options
        .account
        .as_deref()
        .ok_or_else(|| anyhow!("--history needs an ACCOUNT"))?;
    let selection = AccountSelection::resolve(credentials, argument).await?;
    Ok(match selection.ids.iter().collect::<Vec<_>>().as_slice() {
        [one] => (*one).clone(),
        [] => bail!(
            "no account matches {argument:?} (name it as <agent>:<name>, a registry name or an \
             alias)"
        ),
        several => bail!(
            "{argument:?} names {} accounts ({}); name one as <agent>:<name> for --history",
            several.len(),
            several.iter().map(|id| id.as_str()).collect::<Vec<_>>().join(", ")
        ),
    })
}

/// Print a history answer: its view line on stderr (unless it is the hub's
/// own), then the JSON or the table on stdout. `fallback_max_age` is the
/// bound the own-device fallback line names.
fn print_history(
    answer: &ah_rest_api_contract::AccountLimitHistory,
    json: bool,
    fallback_max_age: Option<Duration>,
) -> Result<()> {
    if let Some(view) = &answer.view {
        if view.origin != ah_rest_api_contract::view_origin::HUB {
            for line in super::hub_view::view_lines(
                Some(view),
                answer.now_ms,
                fallback_max_age,
                super::hub_view::Subject::History,
            ) {
                eprintln!("{line}");
            }
        }
    }
    let mut out = std::io::stdout();
    if json {
        let text = serde_json::to_string_pretty(answer).context("encoding the history")?;
        writeln!(out, "{text}").context("writing to stdout")?;
    } else {
        write!(
            out,
            "{}",
            render_history(answer, std::io::stdout().is_terminal())
        )
        .context("writing to stdout")?;
    }
    Ok(())
}

/// The history as a table, oldest first: when each reading was observed (local
/// time), the share (or the amount, for a count or a balance), the status, the
/// reset, the source and the device. Only stored values: a row is a reading
/// at its time, so no presumed reset is applied.
pub fn render_history(
    history: &ah_rest_api_contract::AccountLimitHistory,
    terminal: bool,
) -> String {
    let window = if history.scope.is_empty() {
        history.window_kind.clone()
    } else {
        format!("{} {}", history.window_kind, history.scope)
    };
    let mut text = String::new();
    if history.rows.is_empty() {
        text.push_str(&format!(
            "no stored history of {window} for {} in this range\n",
            history.account_id
        ));
        return text;
    }
    text.push_str(&format!(
        "{} · {window} · {} rows\n",
        history.account_id,
        history.rows.len()
    ));
    let mut table = GridTable::new()
        .compact(true)
        .fit_to_terminal(terminal)
        .headers(["OBSERVED", "USED", "STATUS", "RESET", "SOURCE", "DEVICE"]);
    if !terminal {
        table = table.header_style(ratatui::style::Style::default());
    }
    for row in &history.rows {
        table = table.row(vec![
            history_clock(row.observed_at_ms),
            history_amount(row),
            if row.future_skew {
                format!("{} (future)", row.status)
            } else {
                row.status.clone()
            },
            row.reset_at_ms.map_or_else(|| "-".to_string(), history_clock),
            source_name(&row.source).to_string(),
            row.device_id.clone(),
        ]);
    }
    // As in the view: no trailing blanks.
    text.extend(table.render().lines().map(|line| format!("{}\n", line.trim_end())));
    if history.truncated {
        text.push_str(&format!(
            "— older rows left out (at most {} rows; raise --limit or narrow --since)\n",
            history.limit
        ));
    }
    text
}

/// `at_ms` as local `2026-10-22 18:00`.
fn history_clock(at_ms: i64) -> String {
    use chrono::TimeZone as _;
    chrono::Local.timestamp_millis_opt(at_ms).single().map_or_else(
        || "?".to_string(),
        |at| at.format("%Y-%m-%d %H:%M").to_string(),
    )
}

/// `41%`, `12/50 messages`, `12.50 usd`, or `-`.
fn history_amount(row: &ah_rest_api_contract::AccountLimitHistoryRow) -> String {
    let unit = row.unit.as_deref().map(|unit| format!(" {unit}")).unwrap_or_default();
    match (row.used_percent, row.used, row.limit_value) {
        (Some(percent), _, _) => format!("{percent:.0}%"),
        (None, Some(used), Some(limit)) => format!("{used}/{limit}{unit}"),
        (None, Some(used), None) => format!("{used}{unit}"),
        (None, None, Some(limit)) => format!("{limit}{unit} left"),
        (None, None, None) => "-".to_string(),
    }
}

// ---------------------------------------------------------------------------
// Watching
// ---------------------------------------------------------------------------

/// SIGINT (Ctrl-C), registered before the first wait so an early Ctrl-C is
/// not the default "terminate" action.
struct Interrupt {
    #[cfg(unix)]
    signal: tokio::signal::unix::Signal,
    #[cfg(windows)]
    signal: tokio::signal::windows::CtrlC,
}

impl Interrupt {
    fn install() -> Result<Self> {
        #[cfg(unix)]
        let signal = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
            .context("installing the Ctrl-C handler")?;
        #[cfg(windows)]
        let signal = tokio::signal::windows::ctrl_c().context("installing the Ctrl-C handler")?;
        Ok(Self { signal })
    }

    async fn recv(&mut self) {
        self.signal.recv().await;
    }
}

/// Where a watch writes: NDJSON lines, or a redrawn table.
struct WatchOutput {
    /// The verb's form, its order and this host's cells.
    printer: Printer,
    /// Clear the screen before each redraw (stdout is a terminal).
    terminal: bool,
    selection: Option<AccountSelection>,
}

impl WatchOutput {
    fn new(printer: Printer, selection: Option<&AccountSelection>) -> Self {
        Self {
            printer,
            terminal: std::io::stdout().is_terminal(),
            selection: selection.cloned(),
        }
    }

    fn json(&self) -> bool {
        self.printer.json
    }

    fn selects_id(&self, account_id: &str) -> bool {
        self.selection.as_ref().is_none_or(|selection| selection.selects_id(account_id))
    }

    /// `list` narrowed to the selection, in the chosen order.
    fn narrow(&self, mut list: AccountLimitsList) -> AccountLimitsList {
        if let Some(selection) = &self.selection {
            list.accounts.retain(|account| selection.selects(account));
        }
        self.printer.order(&mut list, chrono::Utc::now().timestamp_millis());
        list
    }

    /// One NDJSON line: `{"event": <name>, "data": <payload>}`.
    fn emit(&self, event: &str, data: &impl serde::Serialize) -> Result<()> {
        let line = serde_json::json!({ "event": event, "data": data });
        let mut out = std::io::stdout().lock();
        writeln!(out, "{line}").context("writing to stdout")?;
        out.flush().context("writing to stdout")
    }

    fn redraw(&self, list: &AccountLimitsList, note: Option<&str>) -> Result<()> {
        let mut out = std::io::stdout().lock();
        if self.terminal {
            // Home the cursor and clear the screen (ECMA-48 CUP and ED).
            write!(out, "\x1b[H\x1b[2J").context("writing to stdout")?;
        } else {
            writeln!(out).context("writing to stdout")?;
        }
        if let Some(note) = note {
            writeln!(out, "{note}").context("writing to stdout")?;
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        // Where the view comes from, every origin's line, on the screen: a
        // watch's stderr lines would scroll away under the redraws.
        for line in self.printer.view_lines(list, now_ms) {
            writeln!(out, "{line}").context("writing to stdout")?;
        }
        write!(out, "{}", self.printer.render(list, self.terminal, now_ms))
            .context("writing to stdout")?;
        let updated = chrono::Local::now().format("%H:%M:%S");
        writeln!(out, "updated {updated}; Ctrl-C to quit").context("writing to stdout")?;
        out.flush().context("writing to stdout")
    }
}

/// `--watch` against the daemon: SSE, reconnecting when the stream ends.
async fn watch_daemon(
    mut connection: DaemonConnection,
    query: &AccountLimitsQuery,
    selection: Option<&AccountSelection>,
    printer: Printer,
    interrupt: &mut Interrupt,
) -> Result<()> {
    let output = WatchOutput::new(printer, selection);
    let mut backoff = Duration::from_secs(1);
    loop {
        let ended = tokio::select! {
            ended = stream_events(&connection, query, &output) => ended,
            () = interrupt.recv() => return Ok(()),
        };
        match ended {
            // A refusal at subscription time (no event was shown) is the
            // daemon's answer, not a dropped connection.
            Err(StreamEnd::Refused(error)) => return Err(error),
            Err(StreamEnd::Dropped(reason)) => {
                eprintln!("account limits: the event stream ended ({reason:#}); reconnecting");
            }
            Ok(()) => {
                eprintln!("account limits: the daemon closed the event stream; reconnecting");
            }
        }
        // Reconnect, with a growing pause, until a connection is made or the
        // operator interrupts. A new connection mints a new token (the old one
        // may have expired with a daemon restart) and starts with a snapshot.
        loop {
            tokio::select! {
                () = tokio::time::sleep(backoff) => {}
                () = interrupt.recv() => return Ok(()),
            }
            backoff = (backoff * 2).min(MAX_RECONNECT_BACKOFF);
            let attempt = tokio::select! {
                attempt = DaemonConnection::connect() => attempt,
                () = interrupt.recv() => return Ok(()),
            };
            match attempt {
                Ok(next) => {
                    connection = next;
                    backoff = Duration::from_secs(1);
                    break;
                }
                Err(ConnectError::Unreachable(error) | ConnectError::Refused(error)) => {
                    eprintln!("account limits: reconnecting failed ({error:#}); retrying");
                }
            }
        }
    }
}

/// How one event stream ended, other than by the server closing it.
enum StreamEnd {
    /// The subscription itself was refused.
    Refused(anyhow::Error),
    /// The connection broke after it was established.
    Dropped(anyhow::Error),
}

/// Print one SSE connection's events until it ends.
async fn stream_events(
    connection: &DaemonConnection,
    query: &AccountLimitsQuery,
    output: &WatchOutput,
) -> std::result::Result<(), StreamEnd> {
    let mut response = match connection.events(query).await {
        Ok(response) => response,
        // A connection error is a daemon that went away: reconnect. An HTTP
        // refusal is its answer.
        Err(error) if is_connection_error(&error) => return Err(StreamEnd::Dropped(error)),
        Err(error) => return Err(StreamEnd::Refused(error)),
    };
    let mut parser = SseParser::default();
    let mut state: Option<AccountLimitsList> = None;
    let mut refresh = tokio::time::interval_at(
        tokio::time::Instant::now() + WATCH_REFRESH_INTERVAL,
        WATCH_REFRESH_INTERVAL,
    );
    loop {
        let chunk = tokio::select! {
            chunk = response.chunk() => chunk,
            _ = refresh.tick(), if !output.json() => {
                // Re-read so countdowns and staleness move; the stream keeps
                // the order of events.
                match connection.list(query).await {
                    Ok(list) => {
                        let list = output.narrow(list);
                        output.redraw(&list, None).map_err(StreamEnd::Refused)?;
                        state = Some(list);
                    }
                    Err(error) => return Err(StreamEnd::Dropped(error)),
                }
                continue;
            }
        };
        let chunk = match chunk {
            Ok(Some(chunk)) => chunk,
            Ok(None) => return Ok(()),
            Err(error) => {
                return Err(StreamEnd::Dropped(
                    anyhow::Error::new(error).context("reading the event stream"),
                ));
            }
        };
        for frame in parser.push(&chunk) {
            handle_frame(connection, query, output, &mut state, &frame)
                .await
                .map_err(StreamEnd::Dropped)?;
        }
    }
}

/// Whether `error` is a failure to reach the daemon at all.
fn is_connection_error(error: &anyhow::Error) -> bool {
    error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<reqwest::Error>())
        .any(|error| error.is_connect() || error.is_timeout())
}

/// Apply or print one SSE frame.
async fn handle_frame(
    connection: &DaemonConnection,
    query: &AccountLimitsQuery,
    output: &WatchOutput,
    state: &mut Option<AccountLimitsList>,
    frame: &SseFrame,
) -> Result<()> {
    match frame.event.as_str() {
        ACCOUNT_LIMITS_SNAPSHOT_EVENT => {
            let list: AccountLimitsList =
                serde_json::from_str(&frame.data).context("decoding the snapshot event")?;
            let list = output.narrow(list);
            if output.json() {
                output.emit(ACCOUNT_LIMITS_SNAPSHOT_EVENT, &list)?;
            } else {
                output.redraw(&list, None)?;
            }
            *state = Some(list);
        }
        ACCOUNT_LIMITS_WINDOW_UPDATED_EVENT => {
            let update: AccountLimitWindowUpdated =
                serde_json::from_str(&frame.data).context("decoding a window_updated event")?;
            if !output.selects_id(&update.account_id) {
                return Ok(());
            }
            if output.json() {
                return output.emit(ACCOUNT_LIMITS_WINDOW_UPDATED_EVENT, &update);
            }
            let known = state.as_mut().is_some_and(|list| apply_window_update(list, &update));
            redraw_after_update(connection, query, output, state, known).await?;
        }
        ACCOUNT_LIMITS_CREDENTIALS_UPDATED_EVENT => {
            let update: AccountCredentialsUpdated = serde_json::from_str(&frame.data)
                .context("decoding a credentials_updated event")?;
            if !output.selects_id(&update.account_id) {
                return Ok(());
            }
            if output.json() {
                return output.emit(ACCOUNT_LIMITS_CREDENTIALS_UPDATED_EVENT, &update);
            }
            let known = state.as_mut().is_some_and(|list| apply_credentials_update(list, &update));
            redraw_after_update(connection, query, output, state, known).await?;
        }
        ah_rest_api_contract::ACCOUNT_LIMITS_SYNC_STATUS_EVENT => {
            let status: ah_rest_api_contract::AccountLimitsSyncStatus =
                serde_json::from_str(&frame.data).context("decoding a sync_status event")?;
            if output.json() {
                return output.emit(
                    ah_rest_api_contract::ACCOUNT_LIMITS_SYNC_STATUS_EVENT,
                    &status,
                );
            }
            // The note above the table (AL16) follows the state.
            if let Some(list) = state.as_mut() {
                list.sync_status = Some(status);
                output.redraw(list, None)?;
            }
        }
        // Events later milestones add (refresh_started, …):
        // passed through as they are in JSON, and ignored by the table.
        other => {
            if output.json() && !other.is_empty() {
                let data: serde_json::Value = serde_json::from_str(&frame.data)
                    .unwrap_or_else(|_| serde_json::Value::String(frame.data.clone()));
                output.emit(other, &data)?;
            }
        }
    }
    Ok(())
}

/// Redraw after an update; an account the table did not have is read anew.
async fn redraw_after_update(
    connection: &DaemonConnection,
    query: &AccountLimitsQuery,
    output: &WatchOutput,
    state: &mut Option<AccountLimitsList>,
    known: bool,
) -> Result<()> {
    if !known {
        *state = Some(output.narrow(connection.list(query).await?));
    }
    match state.as_ref() {
        Some(list) => output.redraw(list, None),
        None => Ok(()),
    }
}

/// Apply `update` to its account in `list`; false when the account is absent.
fn apply_window_update(list: &mut AccountLimitsList, update: &AccountLimitWindowUpdated) -> bool {
    let Some(account) =
        list.accounts.iter_mut().find(|account| account.account_id == update.account_id)
    else {
        return false;
    };
    account.availability = update.availability.clone();
    // Milestone AL48: the account's 5-hour limit after the change; a server
    // that predates it sends none, and the account keeps what it had.
    if let Some(limit) = &update.five_hour_limit {
        account.five_hour_limit = Some(limit.clone());
    }
    match account.windows.iter_mut().find(|window| {
        window.window_kind == update.window.window_kind && window.scope == update.window.scope
    }) {
        Some(window) => *window = update.window.clone(),
        None => account.windows.push(update.window.clone()),
    }
    // The banked resets follow their row (milestone AL27).
    account.reset_credits = AccountResetCredits::of(&account.limit_provider, &account.windows);
    list.now_ms = update.now_ms;
    true
}

/// Apply `update` to its account in `list`; false when the account is absent.
fn apply_credentials_update(
    list: &mut AccountLimitsList,
    update: &AccountCredentialsUpdated,
) -> bool {
    let Some(account) =
        list.accounts.iter_mut().find(|account| account.account_id == update.account_id)
    else {
        return false;
    };
    account.signed_in = update.signed_in.clone();
    account.plan_tier = update.plan_tier.clone();
    // Milestone AL48: the renamed plan tier, replaced with the event's like
    // `plan_tier` beside it (and as the WebUI's `applyCredentialsUpdated`
    // replaces it), so a label never outlives the plan tier it was read
    // from; an event without one (another provider, or a server that
    // predates AL48) drops it.
    account.plan = update.plan.clone();
    account.availability = update.availability.clone();
    account.credentials = update.credentials.clone();
    // A server that predates AL4b sends no summary: the renderer then
    // recomputes it from the facts, rather than keeping a stale one.
    account.credential_summary = update.credential_summary.clone();
    list.now_ms = update.now_ms;
    true
}

/// `--watch` with no daemon: re-read the database and show what changed.
async fn watch_offline(
    store: &OfflineStore<'_>,
    query: &AccountLimitsQuery,
    selection: Option<&AccountSelection>,
    printer: Printer,
    interrupt: &mut Interrupt,
) -> Result<()> {
    let output = WatchOutput::new(printer, selection);
    let mut shown: Option<Vec<AccountLimits>> = None;
    let mut last_redraw = tokio::time::Instant::now();
    loop {
        let list = output.narrow(store.list(query).await?);
        let changed = shown.as_ref() != Some(&list.accounts);
        if output.json() {
            if changed {
                output.emit(ACCOUNT_LIMITS_SNAPSHOT_EVENT, &list)?;
            }
        } else if changed || last_redraw.elapsed() >= WATCH_REFRESH_INTERVAL {
            output.redraw(&list, Some(OFFLINE_NOTE))?;
            last_redraw = tokio::time::Instant::now();
        }
        shown = Some(list.accounts);
        tokio::select! {
            () = tokio::time::sleep(OFFLINE_POLL_INTERVAL) => {}
            () = interrupt.recv() => return Ok(()),
        }
    }
}

/// How often a watch of the hub is redrawn without an event, so that
/// countdowns, the pacing order and the ideal-burn words move with the clock
/// (spec `CLI/account-limits.md`: "redrawn on every event and every second").
const HUB_WATCH_REDRAW_INTERVAL: Duration = Duration::from_secs(1);

/// `--watch` through the hub-view reader (milestone AL42): the reader's
/// stream, which follows the hub and turns to the marked local copy during
/// an outage (a `view` event, then a `snapshot`), and back. With `--json`
/// every frame is one NDJSON line, starting with the `snapshot`; the table
/// is redrawn on every frame and every second. Ctrl-C ends it with status 0,
/// whatever the origin was meanwhile.
async fn watch_hub(
    hub: &super::hub_view::CliHub,
    query: &AccountLimitsQuery,
    selection: Option<&AccountSelection>,
    printer: Printer,
    interrupt: &mut Interrupt,
) -> Result<()> {
    use futures_util::StreamExt as _;
    let output = WatchOutput::new(printer, selection);
    let mut frames = hub.reader.events(query.clone(), hub.mode);
    let mut state: Option<AccountLimitsList> = None;
    let mut tick = tokio::time::interval(HUB_WATCH_REDRAW_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // `--no-fallback` serves no copy: an outage is said once, on stderr.
    let mut outage_said = false;
    loop {
        let frame = tokio::select! {
            frame = frames.next() => frame,
            _ = tick.tick() => {
                if hub.no_fallback {
                    let outage = hub.reader.outage();
                    if outage.is_some() && !outage_said {
                        eprintln!("{}", hub.no_fallback_line());
                    }
                    outage_said = outage.is_some();
                }
                if !output.json() {
                    if let Some(list) = state.as_mut() {
                        output.printer.order(list, chrono::Utc::now().timestamp_millis());
                        output.redraw(list, None)?;
                    }
                }
                continue;
            }
            () = interrupt.recv() => return Ok(()),
        };
        // The reader's stream never ends by itself.
        let Some(frame) = frame else { return Ok(()) };
        match frame {
            ah_account_limits_hub::StreamFrame::View(view) => {
                if output.json() {
                    output.emit(ACCOUNT_LIMITS_VIEW_EVENT, &view)?;
                }
                // A `snapshot` follows, which the table is redrawn from.
            }
            ah_account_limits_hub::StreamFrame::Snapshot(list) => {
                let list = output.narrow(list.into_inner());
                if output.json() {
                    output.emit(ACCOUNT_LIMITS_SNAPSHOT_EVENT, &list)?;
                } else {
                    output.redraw(&list, None)?;
                }
                state = Some(list);
            }
            ah_account_limits_hub::StreamFrame::WindowUpdated(update) => {
                if !output.selects_id(&update.account_id) {
                    continue;
                }
                if output.json() {
                    output.emit(ACCOUNT_LIMITS_WINDOW_UPDATED_EVENT, &update)?;
                    continue;
                }
                let known = state.as_mut().is_some_and(|list| apply_window_update(list, &update));
                redraw_from_hub(hub, query, &output, &mut state, known).await?;
            }
            ah_account_limits_hub::StreamFrame::CredentialsUpdated(update) => {
                if !output.selects_id(&update.account_id) {
                    continue;
                }
                if output.json() {
                    output.emit(ACCOUNT_LIMITS_CREDENTIALS_UPDATED_EVENT, &update)?;
                    continue;
                }
                let known =
                    state.as_mut().is_some_and(|list| apply_credentials_update(list, &update));
                redraw_from_hub(hub, query, &output, &mut state, known).await?;
            }
            ah_account_limits_hub::StreamFrame::DeviceStatusUpdated(update) => {
                if output.json() {
                    output.emit(
                        ah_rest_api_contract::ACCOUNT_LIMITS_DEVICE_STATUS_UPDATED_EVENT,
                        &update,
                    )?;
                    continue;
                }
                // A device's collector state or refreshes changed: the event
                // names the accounts only, so the table is read again.
                redraw_from_hub(hub, query, &output, &mut state, false).await?;
            }
        }
    }
}

/// Redraw a watched table after an update; an account it did not have (or a
/// change only a re-read shows) is read from the reader again. A failed
/// re-read keeps the table as it is: the stream's next frame says why.
async fn redraw_from_hub(
    hub: &super::hub_view::CliHub,
    query: &AccountLimitsQuery,
    output: &WatchOutput,
    state: &mut Option<AccountLimitsList>,
    known: bool,
) -> Result<()> {
    if !known {
        if let Ok(list) = hub.reader.list(query, hub.mode).await {
            *state = Some(output.narrow(list.into_inner()));
        }
    }
    match state.as_mut() {
        Some(list) => {
            output.printer.order(list, chrono::Utc::now().timestamp_millis());
            output.redraw(list, None)
        }
        None => Ok(()),
    }
}

// ---------------------------------------------------------------------------
// Manual refresh (milestone AL11)
// ---------------------------------------------------------------------------

/// The error of `--refresh` when no daemon can be reached.
pub const NO_REFRESH_OFFLINE: &str =
    "no refresh was made: a manual refresh runs in the daemon, and no daemon could be reached";

/// How long `--refresh` keeps asking a daemon whose refresh scheduler is not
/// installed yet (`503`): a daemon the command has just started binds its
/// REST listener before its scheduler runs. One grace for the whole command,
/// never longer than `--timeout-seconds`, so a daemon that never installs a
/// scheduler costs it once, not once per account.
const SCHEDULER_STARTUP_GRACE: Duration = Duration::from_secs(20);

/// How long `--refresh` waits, after an account's `refresh_finished`, for its
/// `refresh_pushed` while the daemon relays the hub's view (milestone AL40):
/// a push to a hub that answers takes well under a second, and one that does
/// not answer is reported (`acked: false`) as soon as it fails. The bound
/// covers a daemon that sends no `refresh_pushed` at all (one whose sync
/// worker could not start); the command then reads the hub as it is. Never
/// longer than `--timeout-seconds`.
const REFRESH_PUSH_WAIT: Duration = Duration::from_secs(15);

/// How one account's manual refresh ended, as the command saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RefreshResult {
    /// The daemon's `refresh_finished` event, or its `409` refusal (the
    /// reason as `outcome`).
    Ended {
        outcome: String,
        until_ms: Option<i64>,
        detail: Option<String>,
        windows: u32,
        /// The collector that ran, when one did.
        collector: Option<String>,
    },
    /// Accepted, but no `refresh_finished` arrived within the timeout.
    StillRunning,
    /// The request failed (an HTTP error other than a refusal).
    Failed(String),
}

impl RefreshResult {
    fn refused(refused: AccountLimitsRefreshRefused) -> Self {
        RefreshResult::Ended {
            outcome: refused.reason,
            until_ms: refused.until_ms,
            detail: refused.detail,
            windows: 0,
            collector: None,
        }
    }
}

/// What a refresh POST answered.
enum PostAnswer {
    Accepted(String),
    Ended(RefreshResult),
}

impl DaemonConnection {
    /// `POST /api/v1/account-limits/{account_id}/refresh`, repeated on a
    /// `503` until `startup_grace_until`.
    async fn post_refresh(
        &self,
        account_id: &str,
        startup_grace_until: tokio::time::Instant,
    ) -> Result<PostAnswer> {
        let mut url = self.url("", &AccountLimitsQuery::default())?;
        url.path_segments_mut()
            .map_err(|()| anyhow!("the daemon's REST address cannot take a path"))?
            .push(account_id)
            .push("refresh");
        loop {
            let response = self
                .http
                .post(url.clone())
                .header(reqwest::header::AUTHORIZATION, self.authorization())
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body("{}")
                .timeout(REQUEST_TIMEOUT)
                .send()
                .await
                .context("asking the daemon for a refresh")?;
            match response.status() {
                reqwest::StatusCode::ACCEPTED => {
                    let accepted: AccountLimitsRefreshAccepted =
                        response.json().await.context("decoding the refresh answer")?;
                    return Ok(PostAnswer::Accepted(accepted.refresh_id));
                }
                reqwest::StatusCode::CONFLICT => {
                    let refused: AccountLimitsRefreshRefused =
                        response.json().await.context("decoding the refresh refusal")?;
                    return Ok(PostAnswer::Ended(RefreshResult::refused(refused)));
                }
                reqwest::StatusCode::SERVICE_UNAVAILABLE
                    if tokio::time::Instant::now() < startup_grace_until =>
                {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
                _ => {
                    let error = ensure_success(response).await.err();
                    let message = error
                        .map(|error| format!("{error:#}"))
                        .unwrap_or_else(|| "unexpected answer".to_string());
                    return Ok(PostAnswer::Ended(RefreshResult::Failed(message)));
                }
            }
        }
    }
}

/// Refresh, through the running local daemon, the accounts `account_ids`
/// (`<agent>:<name>`) before a launch chooses among them
/// (`specs/Credentials-Management.md` § Accounts known to be at a limit,
/// "Stale readings are refreshed first"). Everything ends by `timeout`; no
/// daemon is started for it. Returns, per account the daemon lists, a short
/// outcome (`refreshed`, `still running`, or why not) for the launch's
/// account notice and log. An unreachable daemon refreshes nothing and is
/// an empty answer: the launch then chooses on the readings it has.
pub async fn refresh_before_selection(
    account_ids: &[String],
    timeout: Duration,
) -> Vec<(String, String)> {
    if account_ids.is_empty() {
        return Vec::new();
    }
    // Everything, the connection and the listing included, ends by
    // `deadline`; the refreshes get what is left, less a moment for their
    // outcomes to be reported.
    let deadline = tokio::time::Instant::now() + timeout;
    let attempt = async {
        let connection =
            DaemonConnection::connect_running().await.map_err(|error| match error {
                ConnectError::Unreachable(error) | ConnectError::Refused(error) => error,
            })?;
        let mut list = connection.list_local(&AccountLimitsQuery::default()).await?;
        list.accounts.retain(|account| account_ids.contains(&account.account_id));
        if list.accounts.is_empty() {
            return Ok::<_, anyhow::Error>(Vec::new());
        }
        let left = deadline
            .saturating_duration_since(tokio::time::Instant::now())
            .saturating_sub(Duration::from_millis(250));
        let outcomes = refresh_accounts(&connection, &list, left).await?;
        Ok(outcomes
            .into_iter()
            .map(|(id, result)| {
                let outcome = match result {
                    RefreshResult::Ended { outcome, .. } => outcome,
                    RefreshResult::StillRunning => "still running".to_string(),
                    RefreshResult::Failed(error) => format!("failed: {error}"),
                };
                (id, outcome)
            })
            .collect())
    };
    match tokio::time::timeout_at(deadline, attempt).await {
        Ok(Ok(outcomes)) => outcomes,
        Ok(Err(error)) => {
            tracing::debug!(error = %format!("{error:#}"), "no refresh before account selection");
            Vec::new()
        }
        Err(_) => {
            tracing::debug!("the refresh before account selection ran out of time");
            Vec::new()
        }
    }
}

/// Refresh every account of `list` through the daemon and wait (at most
/// `timeout`) for each one's `refresh_finished`. The event stream is opened
/// before the first POST, so no event can be missed. Everything, the POSTs
/// and their `503` retries included, ends by `timeout`: an account whose POST
/// could not be made in time is reported as failed.
async fn refresh_accounts(
    connection: &DaemonConnection,
    list: &AccountLimitsList,
    timeout: Duration,
) -> Result<Vec<(String, RefreshResult)>> {
    let started = tokio::time::Instant::now();
    let deadline = started + timeout;
    let startup_grace_until = (started + SCHEDULER_STARTUP_GRACE).min(deadline);
    let mut events =
        tokio::time::timeout_at(deadline, connection.events(&AccountLimitsQuery::default()))
            .await
            .map_err(|_| anyhow!("the daemon's event stream did not open within the timeout"))??;
    let mut results: Vec<(String, RefreshResult)> = Vec::new();
    // `(refresh_id, account_id)` still awaiting their `refresh_finished`.
    let mut waiting: BTreeSet<(String, String)> = BTreeSet::new();
    for account in &list.accounts {
        let posted = tokio::time::timeout_at(
            deadline,
            connection.post_refresh(&account.account_id, startup_grace_until),
        )
        .await;
        match posted {
            Ok(answer) => match answer? {
                PostAnswer::Accepted(refresh_id) => {
                    waiting.insert((refresh_id, account.account_id.clone()));
                }
                PostAnswer::Ended(result) => results.push((account.account_id.clone(), result)),
            },
            Err(_elapsed) => results.push((
                account.account_id.clone(),
                RefreshResult::Failed(
                    "the timeout passed before the daemon took the request".to_string(),
                ),
            )),
        }
    }
    let mut parser = SseParser::default();
    // Milestone AL40: while the daemon relays the hub's view, the list printed
    // next is the hub's, which holds a refresh's reading only once the
    // daemon's push reached it. So after its `refresh_finished` each refresh
    // also waits for its `refresh_pushed` (by refresh id, until when), at
    // most [`REFRESH_PUSH_WAIT`]; not when the stream serves a local copy,
    // which holds the reading already.
    let mut relays_hub = false;
    let mut awaiting_push: BTreeMap<String, tokio::time::Instant> = BTreeMap::new();
    let mut pushed: BTreeSet<String> = BTreeSet::new();
    while !waiting.is_empty() || !awaiting_push.is_empty() {
        let wake_at = awaiting_push.values().min().map_or(deadline, |at| (*at).min(deadline));
        let chunk = match tokio::time::timeout_at(wake_at, events.chunk()).await {
            Err(_elapsed) if wake_at < deadline => {
                // A push wait ran out: read the hub as it is.
                let now = tokio::time::Instant::now();
                awaiting_push.retain(|_, until| *until > now);
                continue;
            }
            Err(_elapsed) => break,
            Ok(Ok(Some(chunk))) => chunk,
            Ok(Ok(None)) => break,
            Ok(Err(error)) => {
                tracing::debug!(%error, "account limits: the event stream broke during a refresh");
                break;
            }
        };
        for frame in parser.push(&chunk) {
            match frame.event.as_str() {
                ACCOUNT_LIMITS_SNAPSHOT_EVENT | ACCOUNT_LIMITS_VIEW_EVENT => {
                    // The snapshot carries the view; a `view` event is one.
                    let value =
                        serde_json::from_str::<serde_json::Value>(&frame.data).unwrap_or_default();
                    let view = if frame.event == ACCOUNT_LIMITS_VIEW_EVENT {
                        &value
                    } else {
                        &value["view"]
                    };
                    relays_hub = view["origin"] == ah_rest_api_contract::view_origin::HUB;
                    if !relays_hub {
                        awaiting_push.clear();
                    }
                    continue;
                }
                ACCOUNT_LIMITS_REFRESH_PUSHED_EVENT => {
                    if let Ok(event) =
                        serde_json::from_str::<AccountLimitsRefreshPushed>(&frame.data)
                    {
                        awaiting_push.remove(&event.refresh_id);
                        pushed.insert(event.refresh_id);
                    }
                    continue;
                }
                ACCOUNT_LIMITS_REFRESH_FINISHED_EVENT => {}
                _ => continue,
            }
            let Ok(finished) = serde_json::from_str::<AccountLimitsRefreshFinished>(&frame.data)
            else {
                continue;
            };
            let key = (finished.refresh_id.clone(), finished.account_id.clone());
            if waiting.remove(&key) {
                if relays_hub && !pushed.contains(&finished.refresh_id) {
                    awaiting_push.insert(
                        finished.refresh_id.clone(),
                        tokio::time::Instant::now() + REFRESH_PUSH_WAIT,
                    );
                }
                results.push((
                    finished.account_id,
                    RefreshResult::Ended {
                        outcome: finished.outcome,
                        until_ms: finished.until_ms,
                        detail: finished.detail,
                        windows: finished.windows,
                        collector: finished.collector,
                    },
                ));
            }
        }
    }
    results.extend(
        waiting
            .into_iter()
            .map(|(_, account_id)| (account_id, RefreshResult::StillRunning)),
    );
    // In the list's order.
    results.sort_by_key(|(account_id, _)| {
        list.accounts
            .iter()
            .position(|account| &account.account_id == account_id)
            .unwrap_or(usize::MAX)
    });
    Ok(results)
}

/// One line per account saying how its refresh went, in plain words.
fn render_refresh_report(
    list: &AccountLimitsList,
    results: &[(String, RefreshResult)],
    now_ms: i64,
) -> String {
    let mut text = String::new();
    for (account_id, result) in results {
        let account = list.accounts.iter().find(|account| &account.account_id == account_id);
        text.push_str(&format!(
            "refresh {account_id}: {}\n",
            refresh_phrase(account, result, now_ms)
        ));
    }
    text
}

/// Whether the account's agent credential is a Claude setup token.
fn is_setup_token(account: Option<&AccountLimits>) -> bool {
    account.is_some_and(|account| {
        credential_summary(account).agent_credential.kind.as_deref()
            == Some(ah_rest_api_contract::agent_credential_kind::SETUP_TOKEN)
    })
}

/// Why no collector could refresh `account` (`no_collector`), in plain
/// words: what the account's credential is and where its limits come from
/// instead (`specs/Account-Limits-Dashboard.md` § Provider sources; the
/// collectors' conditions are in `ah_account_limits::api_collectors`).
fn no_refresh_source(account: Option<&AccountLimits>) -> &'static str {
    if is_setup_token(account) {
        // Milestone AL25: a setup-token account is refreshed by the bounded
        // probe, so a daemon that answers `no_collector` for one has none.
        return "no refresh source: a Claude setup token has no usage API (Claude Code itself \
                never calls it with one) and this daemon runs no setup-token probe (update Agent \
                Harbor); its limits appear when the proxy carries the account's traffic, and a \
                Claude Code /login (OAuth) credential is refreshed for free";
    }
    let Some(account) = account else {
        return "no refresh source yet for this account";
    };
    match (account.limit_provider.as_str(), account.agent.as_str()) {
        ("anthropic-api" | "openai-api", _) => {
            "no refresh source: an API key has no usage API; its rate limits appear when the \
             proxy carries the account's traffic"
        }
        ("google-api", _) => "no refresh source: a Gemini API key reports no usage limits",
        ("anthropic", _) => {
            "no refresh source: this Claude login may not read the usage API (it lacks the \
             user:profile scope, or the provider refused it); its limits appear when the proxy \
             carries the account's traffic"
        }
        ("openai-chatgpt", _) => {
            "no refresh source: the usage API needs the ChatGPT account id, which this stored \
             login does not name, or the provider refused it the usage API; its limits appear \
             when the proxy carries the account's traffic"
        }
        ("google-code-assist", "gemini") => {
            "no refresh source: Code Assist names no tier or project for this login (Gemini \
             CLI sets the account up on its first run), or the provider refused it the quota \
             API"
        }
        ("google-code-assist", _) => {
            "no refresh source yet: this agent's quota API is not confirmed"
        }
        // Milestone AL14: the Copilot and OpenRouter collectors serve every
        // account of their provider whose stored credential presents a
        // bearer, so a refusal means it presents none.
        ("github-copilot", _) => {
            "no refresh source: this Copilot account's stored credential presents no GitHub \
             token (the collector uses the stored token only, and never exchanges it for a \
             Copilot token)"
        }
        ("openrouter", _) => {
            "no refresh source: this account's stored credential presents no OpenRouter key"
        }
        // Milestone AL20: the same for the DeepSeek, Kimi and Z.ai
        // collectors (OpenCode's provider keys).
        ("deepseek", _) => {
            "no refresh source: this account's stored credential presents no DeepSeek key"
        }
        ("moonshot", _) => {
            "no refresh source: this account's stored credential presents no Kimi API Platform \
             key"
        }
        // Milestone AL32: the Kimi Code membership's key check, by the same
        // rule. A different key from the platform's, above.
        ("kimi-code", _) => {
            "no refresh source: this account's stored credential presents no Kimi Code \
             membership key"
        }
        ("zai", _) => "no refresh source: this account's stored credential presents no Z.ai key",
        // Milestone AL29: the MiniMax collector, by the same rule.
        ("minimax", _) => {
            "no refresh source: this account's stored credential presents no MiniMax key"
        }
        _ => "no refresh source yet for this account",
    }
}

/// The windows a successful refresh recorded, in words: "3 windows", or "no
/// subscription windows" for a read that recorded none (milestone AL50: an
/// Anthropic usage body with an empty `limits[]` is a successful read that
/// writes no row, and the account's earlier rows stay).
fn window_count(windows: u32) -> String {
    if windows == 0 {
        "no subscription windows".to_string()
    } else {
        format!("{windows} windows")
    }
}

/// How one account's refresh went.
fn refresh_phrase(account: Option<&AccountLimits>, result: &RefreshResult, now_ms: i64) -> String {
    use ah_rest_api_contract::refresh_reason as reason;
    let (outcome, until_ms, detail, windows, collector) = match result {
        RefreshResult::StillRunning => {
            return "still running when the timeout passed; the table shows what is stored so \
                    far (raise --timeout-seconds to wait longer)"
                .to_string();
        }
        RefreshResult::Failed(message) => return format!("failed: {message}"),
        RefreshResult::Ended {
            outcome,
            until_ms,
            detail,
            windows,
            collector,
        } => (
            outcome.as_str(),
            *until_ms,
            detail.as_deref(),
            *windows,
            collector.as_deref(),
        ),
    };
    let until = || {
        until_ms.map_or_else(String::new, |at| {
            format!(" until {}", local_clock(at, now_ms))
        })
    };
    match outcome {
        // Milestone AL19: the rank-3 fallback read the agent's own screen.
        reason::OK if collector == Some("agent_screen") => {
            format!(
                "refreshed from the agent's own usage screen ({})",
                window_count(windows)
            )
        }
        // Milestone AL13: the rank-4 fallback read the provider's page in the
        // account's Agent Harbor browser profile.
        reason::OK if collector == Some("browser_page") => {
            format!(
                "refreshed from the provider's usage page in the account's browser profile ({})",
                window_count(windows)
            )
        }
        // Milestone AL25: the setup-token probe, one minimal inference
        // request whose limit headers were recorded.
        reason::OK if collector == Some("anthropic.unified_probe") => {
            format!(
                "refreshed by a one-token probe of the Messages API ({})",
                window_count(windows)
            )
        }
        reason::OK => format!(
            "refreshed from the provider API ({})",
            window_count(windows)
        ),
        reason::NO_COLLECTOR if detail == Some("probe_excluded") => "not refreshed: probes are \
             turned off for this account (credentials.account-limits.probe.exclude-accounts)"
            .to_string(),
        reason::BACKOFF if detail == Some("probe_min_interval") => format!(
            "not refreshed: probed recently; next probe allowed{}",
            until_ms.map_or_else(String::new, |at| format!(" at {}", local_clock(at, now_ms)))
        ),
        // A collector would serve the account, but this device's
        // configuration leaves its class out: the credential is not why.
        reason::NO_COLLECTOR if detail == Some("collectors_disabled") => "not refreshed: this \
             device's configuration does not allow the collector that reads this account (add \
             it to credentials.account-limits.collectors)"
            .to_string(),
        reason::NO_COLLECTOR => no_refresh_source(account).to_string(),
        reason::AWAITING_AGENT_REFRESH => "the access token has expired; it is renewed the next \
             time the agent runs with this account (a refresh never renews a credential)"
            .to_string(),
        reason::CREDENTIAL_UNAVAILABLE => match detail {
            Some("credential_encrypted") => "the stored credential is encrypted and the daemon \
                 cannot open it"
                .to_string(),
            Some("credential_missing") => "no credential is stored for this account".to_string(),
            // Milestone AL25: a probe is never sent for a credential the
            // registry reports in trouble.
            Some("credential_unhealthy") => "not probed: the registry reports this account's \
                 credential unhealthy (its status is not active, or verification is backing off); \
                 run `ah credentials verify`"
                .to_string(),
            _ => "the stored credential cannot be used for a refresh".to_string(),
        },
        reason::BACKOFF => format!("not refreshed: backing off{}", until()),
        reason::HOST_CAP => format!(
            "not refreshed: this device made its calls to the provider this minute; retry{}",
            until()
        ),
        reason::THROTTLED => format!("the provider asked to wait{}", until()),
        reason::SIGNED_OUT => "the provider says the account is signed out; refresh stops until \
             its credential changes"
            .to_string(),
        reason::INVALID => {
            "the provider refused the credential; refresh stops until it changes".to_string()
        }
        reason::DRIFT => {
            "the provider's answer changed shape; the collector needs an update".to_string()
        }
        reason::ERROR => "the call failed (see the daemon log); try again later".to_string(),
        reason::SETTINGS_INVALID => "the configuration could not be read".to_string(),
        reason::IN_PROGRESS => "a refresh of it is already running".to_string(),
        other => format!("not refreshed ({other})"),
    }
}

// ---------------------------------------------------------------------------
// Server-Sent Events
// ---------------------------------------------------------------------------

/// One dispatched SSE event.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SseFrame {
    /// The `event:` field; empty for an unnamed (`message`) event.
    event: String,
    /// The `data:` lines, joined with `\n`.
    data: String,
}

/// An incremental parser of the `text/event-stream` format
/// (<https://html.spec.whatwg.org/multipage/server-sent-events.html#event-stream-interpretation>).
/// Only `event` and `data` matter here; `id` and `retry` are ignored, as are
/// comments (the server's keep-alive).
#[derive(Debug, Default)]
struct SseParser {
    /// Bytes of an unfinished line (a chunk can end inside a UTF-8 sequence).
    pending: Vec<u8>,
    /// The last line ended with CR: an LF that follows completes that line
    /// ending (CR LF) rather than ending an empty line.
    after_cr: bool,
    event: String,
    data: Vec<String>,
}

impl SseParser {
    /// Feed `chunk`; returns every event it completed.
    fn push(&mut self, chunk: &[u8]) -> Vec<SseFrame> {
        let mut frames = Vec::new();
        for &byte in chunk {
            if std::mem::take(&mut self.after_cr) && byte == b'\n' {
                continue;
            }
            if byte != b'\n' && byte != b'\r' {
                self.pending.push(byte);
                continue;
            }
            self.after_cr = byte == b'\r';
            let line = std::mem::take(&mut self.pending);
            if let Some(frame) = self.line(&String::from_utf8_lossy(&line)) {
                frames.push(frame);
            }
        }
        frames
    }

    fn line(&mut self, line: &str) -> Option<SseFrame> {
        if line.is_empty() {
            let event = std::mem::take(&mut self.event);
            if self.data.is_empty() {
                return None;
            }
            let data = std::mem::take(&mut self.data).join("\n");
            return Some(SseFrame { event, data });
        }
        if line.starts_with(':') {
            return None;
        }
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line, ""),
        };
        match field {
            "event" => self.event = value.to_string(),
            "data" => self.data.push(value.to_string()),
            _ => {}
        }
        None
    }
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

/// How a list is printed: the verb's form (`ah credentials status`'s table,
/// or `ah account-limits`'s dense table), the order, and this host's cells.
#[derive(Debug, Clone)]
pub(super) struct Printer {
    /// The CREDENTIAL cells and health records of this host's registry.
    held: HeldCells,
    /// Print JSON (with a watch, NDJSON).
    json: bool,
    /// An ACCOUNT was named: the single-account view instead of the table.
    single_account: bool,
    /// `ah account-limits`'s form (milestone AL42).
    dense: bool,
    /// The order, applied here for the orders the server does not sort.
    sort: LimitsSort,
    /// `fallback-max-age`, which the own-device fallback line names; `None`
    /// without a hub.
    fallback_max_age: Option<Duration>,
}

impl Printer {
    fn new(
        options: &StatusOptions,
        held: HeldCells,
        single_account: bool,
        fallback_max_age: Option<Duration>,
    ) -> Self {
        Self {
            held,
            json: options.json,
            single_account,
            dense: options.dense,
            sort: options.sort,
            fallback_max_age,
        }
    }

    /// Fill the last-window cells of a one-shot human view
    /// (`specs/Loss-Metrics.md` LOSS-AREQ1): not for `--json`, which stays the
    /// REST list shape, and not for a watch, which redraws on every event.
    async fn show_last_windows<F, Fut>(&mut self, list: &AccountLimitsList, fetch: F)
    where
        F: Fn(String, ah_rest_api_contract::AccountLimitHistoryQuery) -> Fut,
        Fut: std::future::Future<Output = Result<ah_rest_api_contract::AccountLimitHistory>>,
    {
        if self.json || self.dense {
            return;
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        let cells = last_window_cells(list, &self.held, now_ms, fetch).await;
        self.held.set_last_windows(cells);
    }

    /// Put `list` in the chosen order at `now_ms` (the server's order is
    /// kept for the orders it sorts).
    fn order(&self, list: &mut AccountLimitsList, now_ms: i64) {
        super::dense_table::sort_accounts(list, self.sort, now_ms);
    }

    /// The lines that say where `list` comes from (spec § "The local
    /// fallback copy", "How it is marked"): the view line, or before AL40 the
    /// AL16 sync line.
    fn view_lines(&self, list: &AccountLimitsList, now_ms: i64) -> Vec<String> {
        match &list.view {
            Some(view) => {
                let mut lines = super::hub_view::view_lines(
                    Some(view),
                    now_ms,
                    self.fallback_max_age,
                    super::hub_view::Subject::Copy,
                );
                if self.dense && !self.single_account {
                    // The dense table's title counts the accounts.
                    if let Some(first) = lines.first_mut() {
                        first.push_str(&format!(" · {}", accounts_count(list.accounts.len())));
                    }
                }
                lines
            }
            None => sync_note(list).into_iter().collect(),
        }
    }

    /// The table or the single-account view, at `now_ms`.
    fn render(&self, list: &AccountLimitsList, terminal: bool, now_ms: i64) -> String {
        if self.single_account && !list.accounts.is_empty() {
            render_details(list, &self.held, self.dense)
        } else if self.dense {
            let width = terminal.then(|| usize::from(crate::table_utils::get_terminal_width()));
            super::dense_table::render(list, now_ms, width)
        } else {
            render_table_with(list, terminal, &self.held)
        }
    }

    /// Print `list` once: JSON, or the view line and the table. The line goes
    /// to stderr so the table and the JSON on stdout stay what they are,
    /// except the dense table's title for the hub's own view, which is part
    /// of the table (spec `CLI/account-limits.md` § The table).
    fn print(&self, out: &mut impl std::io::Write, mut list: AccountLimitsList) -> Result<()> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.order(&mut list, now_ms);
        let lines = self.view_lines(&list, now_ms);
        let hub = list
            .view
            .as_ref()
            .is_some_and(|view| view.origin == ah_rest_api_contract::view_origin::HUB);
        if self.json {
            if !hub {
                for line in &lines {
                    eprintln!("{line}");
                }
            }
            // The REST list shape, each account with the proxy's health record
            // when this host's store has one (decision Q95).
            let mut value = serde_json::to_value(&list).context("encoding the list")?;
            self.held.add_health_json(&mut value, list.now_ms);
            let text = serde_json::to_string_pretty(&value).context("encoding the list")?;
            writeln!(out, "{text}").context("writing to stdout")?;
            return Ok(());
        }
        let terminal = std::io::stdout().is_terminal();
        if hub && self.dense && !self.single_account {
            for line in &lines {
                writeln!(out, "{line}").context("writing to stdout")?;
            }
        } else {
            for line in &lines {
                eprintln!("{line}");
            }
        }
        // `ah credentials status`'s relative times are the list's own.
        let now_ms = if self.dense { now_ms } else { list.now_ms };
        write!(out, "{}", self.render(&list, terminal, now_ms)).context("writing to stdout")?;
        Ok(())
    }
}

/// `1 account`, `6 accounts`.
fn accounts_count(count: usize) -> String {
    if count == 1 {
        "1 account".to_string()
    } else {
        format!("{count} accounts")
    }
}

/// How far back the last ended weekly window is looked for: a week for the
/// window, and the week it may have been announced before.
const LAST_WINDOW_LOOKBACK_MS: i64 = 15 * 24 * 60 * 60 * 1000;

/// The last ended weekly window of every account of `list`, as the cell and
/// the single-account line show it (`specs/Loss-Metrics.md` LOSS-AREQ1,
/// milestone LSM2). `fetch` reads one account's weekly history from whichever
/// store this run reads (the daemon, the hub or the offline database), so the
/// share is computed by the same detector as the exporter's counters. An
/// account whose history cannot be read, or that has no ended window, has no
/// cell: nothing is invented.
async fn last_window_cells<F, Fut>(
    list: &AccountLimitsList,
    held: &HeldCells,
    now_ms: i64,
    fetch: F,
) -> std::collections::BTreeMap<String, String>
where
    F: Fn(String, ah_rest_api_contract::AccountLimitHistoryQuery) -> Fut,
    Fut: std::future::Future<Output = Result<ah_rest_api_contract::AccountLimitHistory>>,
{
    use ah_credentials::unspent_loss::{FixedClock, Outcome, WindowHistory, last_ended_window};
    use futures_util::StreamExt as _;
    let query = ah_rest_api_contract::AccountLimitHistoryQuery {
        window_kind: Some("weekly".to_string()),
        since_ms: Some(now_ms - LAST_WINDOW_LOOKBACK_MS),
        limit: Some(ah_rest_api_contract::ACCOUNT_LIMIT_HISTORY_MAX_LIMIT),
        ..Default::default()
    };
    let clock = FixedClock::new(now_ms);
    let standings = held.recorded_standings();
    let answers: Vec<_> =
        futures_util::stream::iter(list.accounts.iter().map(|a| a.account_id.clone()))
            .map(|id| {
                let answer = fetch(id.clone(), query.clone());
                async move { (id, answer.await) }
            })
            .buffer_unordered(8)
            .collect()
            .await;
    let mut cells = std::collections::BTreeMap::new();
    for (id, answer) in answers {
        let history = match answer {
            Ok(history) => history,
            Err(error) => {
                tracing::debug!(account = %id, error = %format!("{error:#}"), "no weekly history for the last-window cell");
                continue;
            }
        };
        let Ok(mut window) = WindowHistory::from_hub_history(&history) else {
            continue;
        };
        window.faults = held.fault_spans(&id, now_ms);
        if let Ok(Some(ended)) = last_ended_window(&window, &standings, &clock) {
            let cell = match (ended.outcome, ended.unspent) {
                // Without the registry nobody can say that the quota was
                // reachable, so the window is not called lost.
                (Outcome::Loss, Some(unspent)) if held.registry_error.is_some() => {
                    format!("{:.0}% unspent, standing unknown", unspent * 100.0)
                }
                _ => ended.describe(),
            };
            cells.insert(id, cell);
        }
    }
    cells
}

/// The CREDENTIAL cells of the logins this host holds for the remote LLM
/// proxy, by account id (`<agent>:<name>`): `held, access ok 52m`, or the
/// held login's failure state, `held: needs login (reuse detected)`
/// (`specs/Remote-LLM-Proxy-Held-Logins.md` § Failure behaviour of held logins, "Where it
/// surfaces"). Read from this host's registry, which the daemon's account
/// limits list does not carry.
///
/// It also carries the remote LLM proxy's account health records of this
/// host's store (`account-health.json`; decision Q95 of
/// `specs/Remote-LLM-Proxy-Account-Selection.md` § Account health), which
/// AVAILABLE, the single-account view's "Health" block and `--json` show.
#[derive(Debug, Clone, Default)]
pub struct HeldCells {
    cells: std::collections::BTreeMap<String, HeldCell>,
    health: std::collections::BTreeMap<String, AccountHealthRecord>,
    /// The operator's notes (`ah credentials note`; RLP-AREQ7) of this host's
    /// registry, by account id: the text and when it was written (Unix ms).
    notes: std::collections::BTreeMap<String, (String, i64)>,
    /// The last ended weekly window's unspent share per account id, as text
    /// (`LOSS-AREQ1`, milestone LSM2); empty until [`Self::set_last_windows`].
    last_windows: std::collections::BTreeMap<String, String>,
    /// The proxy host's record of each account's latest binding
    /// (`account-bindings.json`, `MAS-AREQ7`), by account id.
    bindings: std::collections::BTreeMap<String, ah_account_limits::LatestBinding>,
    /// The proxy host's record of each account's latest admission decision
    /// (`account-admissions.json`, `MAS-AREQ9`), by account id.
    admissions:
        std::collections::BTreeMap<String, ah_credentials::account_admissions::LatestAdmission>,
    /// The standing record of every account of this host's registry, by
    /// account id (`specs/Account-Onboarding.md` § Shown; `MAS-AREQ8`): the
    /// default (`active`) for an account that has none.
    standings: std::collections::BTreeMap<String, ah_credentials::standing::AccountStanding>,
    /// Why this host's registry could not be read, when it could not: the
    /// standings are then unknown, not `active`.
    registry_error: Option<String>,
}

#[derive(Debug, Clone)]
enum HeldCell {
    /// A failure state (or retirement), shown as is.
    Label(String),
    /// A healthy held login and its access-token expiry, if recorded.
    Access(Option<i64>),
}

impl HeldCells {
    /// The cells of every held or retired account of the registry. A
    /// registry that cannot be read yields no cells: the column then shows
    /// what the daemon reports.
    pub async fn load(credentials: &CredentialsConfig) -> Self {
        // The proxy's health file, when this host runs `serve-remote` on
        // this store: never a secret, and unreadable is simply absent.
        // Records the retention no longer keeps (a day for an ended episode,
        // 30 days for an ended organization refusal) are not shown, though the
        // proxy has not rewritten the file since.
        let now_ms = chrono::Utc::now().timestamp_millis();
        let health = credentials
            .storage_dir()
            .ok()
            .and_then(|dir| ah_credentials::account_health::read_account_health(&dir))
            .map(|file| {
                file.accounts
                    .into_iter()
                    .filter(|record| record.is_kept_at(now_ms))
                    .map(|record| (record.account_id.clone(), record))
                    .collect()
            })
            .unwrap_or_default();
        // The proxy's record of each account's latest binding: no wire payload
        // carries it; unreadable is simply absent.
        let bindings = credentials
            .storage_dir()
            .ok()
            .and_then(|dir| ah_credentials::account_bindings::read_account_bindings(&dir))
            .map(|file| file.accounts)
            .unwrap_or_default();
        // The proxy's record of each account's latest admission decision
        // (`MAS-AREQ9` Observation), shown as the gate made it; unreadable is
        // simply absent.
        let admissions = credentials
            .storage_dir()
            .ok()
            .and_then(|dir| ah_credentials::account_admissions::read_account_admissions(&dir))
            .map(|file| file.accounts)
            .unwrap_or_default();
        let registry = match ah_credentials::storage::load_registry(credentials).await {
            Ok(registry) => registry,
            Err(error) => {
                return Self {
                    health,
                    bindings,
                    admissions,
                    registry_error: Some(format!("{error:#}")),
                    ..Self::default()
                };
            }
        };
        let mut cells = std::collections::BTreeMap::new();
        let mut notes = std::collections::BTreeMap::new();
        let mut standings = std::collections::BTreeMap::new();
        let this_device = ah_credentials::held::this_host_device_id(credentials);
        for account in &registry.accounts {
            standings.insert(
                format!("{}:{}", account.agent.cli_arg(), account.name),
                ah_credentials::standing::standing_of(account),
            );
            if let (Some(note), Some(at_ms)) = (&account.note, account.note_at_ms) {
                notes.insert(
                    format!("{}:{}", account.agent.cli_arg(), account.name),
                    (note.clone(), at_ms),
                );
            }
            // An account listed from the vault, or one with several
            // credentials, is summarized over its credentials (decision Q90).
            if account.is_metadata_entry() || account.credentials.len() > 1 {
                let entries = ah_credentials::vault_account::credential_list_entries(
                    account,
                    this_device.as_deref(),
                    false,
                );
                if let Some(summary) = credentials_summary(&entries) {
                    cells.insert(
                        format!("{}:{}", account.agent.cli_arg(), account.name),
                        HeldCell::Label(summary),
                    );
                    continue;
                }
            }
            let Some(label) = ah_credentials::held::custody_label(account) else {
                continue;
            };
            let cell = if label == "held" {
                let expiry =
                    ah_credentials::storage::read_account_credentials(credentials, account, None)
                        .await
                        .ok()
                        .and_then(|payload| {
                            ah_credentials::held::access_expires_at(account.agent, &payload)
                        })
                        .map(|at| at.timestamp_millis());
                HeldCell::Access(expiry)
            } else {
                HeldCell::Label(label)
            };
            cells.insert(
                format!("{}:{}", account.agent.cli_arg(), account.name),
                cell,
            );
        }
        Self {
            cells,
            health,
            notes,
            bindings,
            admissions,
            standings,
            last_windows: Default::default(),
            registry_error: None,
        }
    }

    /// The note printed (on stderr, as [`OFFLINE_NOTE`] is) when this host's
    /// registry could not be read, so that what is missing is not taken for
    /// "every account is active".
    fn registry_note(&self) -> Option<String> {
        self.registry_error.as_ref().map(|error| {
            format!(
                "this host's account registry cannot be read, so standings, notes and held logins \
                 are not shown: {error}"
            )
        })
    }

    /// The standing record of `account_id`, when this host's registry lists
    /// the account.
    fn standing(&self, account_id: &str) -> Option<&ah_credentials::standing::AccountStanding> {
        self.standings.get(account_id)
    }

    /// This host's standing records as the loss detector's standing source
    /// (`specs/Loss-Metrics.md` § Design, "Standing").
    fn recorded_standings(&self) -> ah_credentials::unspent_loss::RecordedStandings {
        ah_credentials::unspent_loss::RecordedStandings::new(self.standings.iter().filter_map(
            |(id, record)| {
                let (agent, account) = id.split_once(':')?;
                Some((agent.to_string(), account.to_string(), record.clone()))
            },
        ))
    }

    /// The AVAILABLE cell of `account_id` (the table's and the single view's):
    /// a standing other than `active` replaces it, whatever the windows and
    /// the health say, so the account never reads as available and has no
    /// "available in" time (`MAS-AREQ8` measure c; `MAS-INV30`: a standing is
    /// an exclusion, not a limit with a reset). Otherwise `available` with
    /// the proxy's health ([`available_with_health`]).
    fn available(&self, account_id: &str, available: String, now_ms: i64) -> String {
        match self.standing(account_id).filter(|standing| !standing.is_active()) {
            Some(standing) => format!(
                "no: {}",
                ah_credentials::standing::describe_standing(standing, now_ms)
            ),
            None => available_with_health(available, self.health(account_id), now_ms),
        }
    }

    /// Show each account's last ended weekly window's unspent share
    /// ([`last_window_cells`]).
    fn set_last_windows(&mut self, cells: std::collections::BTreeMap<String, String>) {
        self.last_windows = cells;
    }

    /// The last ended weekly window of `account_id`, as text.
    fn last_window(&self, account_id: &str) -> Option<&str> {
        self.last_windows.get(account_id).map(String::as_str)
    }

    /// The proxy's observed account-fault spans of `account_id`, which stand
    /// in for the account standing until that source exists (LOSS-AREQ1).
    fn fault_spans(
        &self,
        account_id: &str,
        now_ms: i64,
    ) -> Vec<ah_credentials::unspent_loss::FaultSpan> {
        self.health(account_id)
            .map(|record| ah_credentials::unspent_loss::fault_spans(record, now_ms))
            .unwrap_or_default()
    }

    /// The proxy host's record of `account_id`'s latest binding, if this
    /// host's store has one.
    fn binding(&self, account_id: &str) -> Option<&ah_account_limits::LatestBinding> {
        self.bindings.get(account_id)
    }

    /// The proxy host's record of `account_id`'s latest admission decision,
    /// if this host's store has one.
    fn admission(
        &self,
        account_id: &str,
    ) -> Option<&ah_credentials::account_admissions::LatestAdmission> {
        self.admissions.get(account_id)
    }

    /// The proxy's health record of `account_id`, if this host's store has
    /// one (decision Q95).
    fn health(&self, account_id: &str) -> Option<&AccountHealthRecord> {
        self.health.get(account_id)
    }

    /// The operator's note on `account_id` and when it was written (Unix
    /// ms), if it has one.
    fn note(&self, account_id: &str) -> Option<(&str, i64)> {
        self.notes.get(account_id).map(|(text, at_ms)| (text.as_str(), *at_ms))
    }

    /// Add to each account of the `--json` list `value` the `health` object
    /// of its record: the record as the proxy stored it, with `state` as it
    /// is at `now_ms` (a lapsed suspect episode reads `healthy`) and `why`,
    /// the one-line explanation the human view prints.
    fn add_health_json(&self, value: &mut serde_json::Value, now_ms: i64) {
        let Some(accounts) = value.get_mut("accounts").and_then(serde_json::Value::as_array_mut)
        else {
            return;
        };
        for account in accounts {
            let account_id = account
                .get("account_id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string);
            // The operator's note belongs to the account, not to the proxy's
            // record of an episode, so it is shown with or without one.
            if let Some((text, at_ms)) = account_id.as_deref().and_then(|id| self.note(id)) {
                account["note"] = serde_json::Value::from(text);
                account["note_at_ms"] = serde_json::Value::from(at_ms);
            }
            // The standing (`specs/Account-Onboarding.md` § Shown), and for a
            // standing other than `active` an availability that is not one:
            // no `now`, no `at` time (`MAS-AREQ8` measure c).
            // The gate's latest decision on the account, as the proxy stored
            // it (`MAS-AREQ9` Observation): the gating window, the headroom
            // the gate used and, for a refusal, the reason.
            if let Some(record) = account_id.as_deref().and_then(|id| self.admission(id)) {
                if let Ok(admission) = serde_json::to_value(record) {
                    account["admission"] = admission;
                }
            }
            if let Some(standing) = account_id.as_deref().and_then(|id| self.standing(id)) {
                account["standing"] = ah_credentials::standing::standing_json(standing);
                if !standing.is_active() {
                    account["availability"] = serde_json::json!({
                        "state": "unavailable",
                        "available_at_ms": null,
                        "reason": standing.state.as_str(),
                        "stale": false,
                    });
                }
            }
            let Some(record) = account_id.as_deref().and_then(|id| self.health(id)) else {
                continue;
            };
            let Ok(mut health) = serde_json::to_value(record) else {
                continue;
            };
            health["state"] = serde_json::Value::from(record.state_at(now_ms).as_str());
            health["why"] = serde_json::Value::from(record.explanation(now_ms));
            account["health"] = health;
        }
    }

    /// The cell of `account_id` at `now_ms`, if it is held or retired.
    fn cell(&self, account_id: &str, now_ms: i64) -> Option<String> {
        Some(match self.cells.get(account_id)? {
            HeldCell::Label(label) => label.clone(),
            HeldCell::Access(Some(at)) if *at > now_ms => {
                format!("held, access ok {}", short_duration(at - now_ms))
            }
            HeldCell::Access(Some(_)) => "held, access expired".to_string(),
            HeldCell::Access(None) => "held".to_string(),
        })
    }
}

/// The CREDENTIAL cell of an account summarized over its credentials
/// (`specs/Vault-Account-Credentials-Operations.md` § CLI presentation): the
/// worst state first (`desk: needs login`), else `2 credentials · 1 here ·
/// ok`. `None` for an account with no credential listed.
pub fn credentials_summary(
    entries: &[ah_credentials::vault_account::CredentialListEntry],
) -> Option<String> {
    use ah_credentials::vault_account::EntryState;
    let active: Vec<_> = entries.iter().filter(|entry| entry.state == EntryState::Active).collect();
    if active.is_empty() {
        return entries.first().map(|entry| entry.state.as_str().to_string());
    }
    let failing = active.iter().find(|entry| {
        entry.holder_state.as_ref().is_some_and(|state| {
            matches!(
                state.state.as_str(),
                "needs_login"
                    | "reuse_detected"
                    | "refresh_unavailable"
                    | "secret_missing"
                    | "expired"
                    | "error"
            )
        })
    });
    if let Some(entry) = failing {
        let state = entry
            .holder_state
            .as_ref()
            .map(|state| state.state.replace('_', " "))
            .unwrap_or_default();
        let label = if entry.label.is_empty() {
            "-"
        } else {
            entry.label.as_str()
        };
        return Some(format!("{label}: {state}"));
    }
    let here = active.iter().filter(|entry| entry.secret_here).count();
    let noun = if active.len() == 1 {
        "credential"
    } else {
        "credentials"
    };
    Some(format!("{} {noun} · {here} here · ok", active.len()))
}

/// The placeholder of a cell of an account with a readable limit source and
/// no observation yet (AL4b), and the AVAILABLE cell of such an account: the
/// dense table rules every terminal surface shares (milestone AL43).
pub use ah_account_limits_hub::dense::{NO_DATA_AVAILABLE, NO_DATA_CELL};

/// The footer printed under a table that has an account with no observation
/// yet, so that empty cells do not read as a bug (AL4b; operator note 1).
/// It names `--refresh` (AL11), which reads the provider when a collector can.
pub const NO_DATA_FOOTER: &str = "— no data yet: run a prompt with the account to populate it, \
                                  or `ah credentials status --refresh`";

/// The table, or with `single_account` (an ACCOUNT argument) the
/// single-account view of every selected account (spec § CLI, AL4b).
pub fn render_view(
    list: &AccountLimitsList,
    terminal: bool,
    held: &HeldCells,
    single_account: bool,
) -> String {
    if single_account && !list.accounts.is_empty() {
        render_details(list, held, false)
    } else {
        render_table_with(list, terminal, held)
    }
}

/// The line above the view that says where the merged state comes from
/// (spec § CLI and § WebUI dashboard, "Sync status"; milestone AL16): "Merged
/// from server hub, last sync 12s ago", "Server hub unreachable since 13:02 —
/// showing this device's data", or "This device's data only (no sync
/// server)". `None` when the list carries no `sync_status` (a server, the
/// offline reading, a daemon that predates AL16).
pub fn sync_note(list: &AccountLimitsList) -> Option<String> {
    let status = list.sync_status.as_ref()?;
    let server = status.server.as_deref().unwrap_or("?");
    let ago = |at_ms: i64| {
        let elapsed = list.now_ms.saturating_sub(at_ms).max(0);
        if elapsed < 60_000 {
            format!("{}s ago", elapsed / 1000)
        } else {
            format!("{} ago", short_duration(elapsed))
        }
    };
    Some(match status.state.as_str() {
        "local" => "This device's data only (no sync server)".to_string(),
        "connected" => match status.last_sync_at_ms {
            Some(at) => format!("Merged from server {server}, last sync {}", ago(at)),
            None => format!("Merged from server {server}"),
        },
        "unreachable" => {
            let since = status
                .unreachable_since_ms
                .map(|at| format!(" since {}", local_clock(at, list.now_ms)))
                .unwrap_or_default();
            let reason = match status.reason.as_deref() {
                Some("device_identity_required") => " (it refused this device's credential)",
                Some("not_configured") => " (not in the [servers] catalog)",
                _ => "",
            };
            format!(
                "Server {server} unreachable{since}{reason} \u{2014} showing this device's data"
            )
        }
        _ => format!("Connecting to server {server} \u{2014} showing this device's data"),
    })
}

/// The table of spec § CLI. `terminal` fits it to the terminal and bolds the
/// header; otherwise every cell is printed whole and unstyled.
pub fn render_table(list: &AccountLimitsList, terminal: bool) -> String {
    render_table_with(list, terminal, &HeldCells::default())
}

/// [`render_table`] with the CREDENTIAL cell of held logins taken from
/// `held`.
///
/// The columns are ACCOUNT, PLAN, 5H, WEEKLY, OTHER, AVAILABLE, CREDENTIAL,
/// SESSION · 2FA and AGE. PLAN is left out when no listed account has a plan
/// tier, and SESSION · 2FA when none has a browser session or an enrolled
/// factor, so the table stays within 120 columns in the common case.
pub fn render_table_with(list: &AccountLimitsList, terminal: bool, held: &HeldCells) -> String {
    if list.accounts.is_empty() {
        return "No accounts.\n".to_string();
    }
    let rows: Vec<AccountCells> = list
        .accounts
        .iter()
        .map(|account| {
            let mut cells = AccountCells::of(account, list.now_ms);
            if let Some(cell) = held.cell(&account.account_id, list.now_ms) {
                cells.credential = cell;
            }
            cells.available = held.available(&account.account_id, cells.available, list.now_ms);
            cells
        })
        .collect();
    let layout = TableLayout {
        plan: list.accounts.iter().any(|account| plan_cell(account).is_some()),
        soft_hard: rows.iter().any(|cells| cells.soft_hard.is_some()),
    };
    // LOSS-AREQ1: the last weekly window's unspent share, in a column of its
    // own before AGE, only once some account has one to show.
    let last_window_column = !held.last_windows.is_empty();
    let mut headers = layout.headers();
    if last_window_column {
        headers.insert(headers.len() - 1, LAST_WINDOW_HEADER);
    }
    let mut table = GridTable::new().compact(true).fit_to_terminal(terminal).headers(headers);
    if !terminal {
        table = table.header_style(ratatui::style::Style::default());
    }
    for (account, cells) in list.accounts.iter().zip(rows) {
        let mut row = layout.row(cells);
        if last_window_column {
            let cell = held.last_window(&account.account_id).unwrap_or("-").to_string();
            row.insert(row.len() - 1, cell);
        }
        table = table.row(row);
    }
    // The grid pads every cell, the last one too; trailing blanks are noise
    // in a pipe and in a terminal alike.
    let mut text: String =
        table.render().lines().map(|line| format!("{}\n", line.trim_end())).collect();
    if list.accounts.iter().any(awaits_first_observation) {
        text.push_str(NO_DATA_FOOTER);
        text.push('\n');
    }
    text
}

/// The header of the column that shows the last ended weekly window's unspent
/// share (`specs/Loss-Metrics.md` LOSS-AREQ1).
pub const LAST_WINDOW_HEADER: &str = "LAST WEEK";

/// The header of the soft/hard column, in plain words: the soft credential
/// is the browser session, the hard credentials are the enrolled second
/// factors (`specs/Credential-Automation.md` § "The Soft and Hard Credential
/// Model"). Each cell has the same two halves (`9d · TOTP+passkey`), so the
/// header names what each half is; the nouns are not repeated per row,
/// which keeps a typical table within 120 columns.
pub const SOFT_HARD_HEADER: &str = "SESSION · 2FA";

/// How far ahead a credential expiry is still counted down: 365 days. A
/// Claude setup token, the longest-lived credential the badges name, lasts
/// one year; a browser cookie at most 400 days (RFC 6265bis § 5.6.1, the
/// cap Chromium applies). Beyond it a badge says `>1y` rather than a precise
/// count of days, and an access-token expiry is called implausible: OAuth
/// access tokens live hours to days, so one more than a year ahead is a
/// placeholder or a timestamp in the wrong unit (spec § CLI, AL4b).
const COUNTDOWN_HORIZON_MS: i64 = 365 * 24 * 60 * 60 * 1000;

/// Which optional columns a table has.
#[derive(Debug, Clone, Copy)]
struct TableLayout {
    plan: bool,
    soft_hard: bool,
}

impl TableLayout {
    fn headers(self) -> Vec<&'static str> {
        let mut headers = vec!["ACCOUNT"];
        if self.plan {
            headers.push("PLAN");
        }
        headers.extend(["5H", "WEEKLY", "OTHER", "AVAILABLE", "CREDENTIAL"]);
        if self.soft_hard {
            headers.push(SOFT_HARD_HEADER);
        }
        headers.push("AGE");
        headers
    }

    fn row(self, cells: AccountCells) -> Vec<String> {
        let mut row = vec![cells.account];
        if self.plan {
            row.push(cells.plan);
        }
        row.extend([
            cells.five_hour,
            cells.weekly,
            cells.other,
            cells.available,
            cells.credential,
        ]);
        if self.soft_hard {
            row.push(cells.soft_hard.unwrap_or_else(|| "-".to_string()));
        }
        row.push(cells.age);
        row
    }
}

/// The cells of one account's row, by column.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AccountCells {
    account: String,
    plan: String,
    five_hour: String,
    weekly: String,
    other: String,
    available: String,
    credential: String,
    /// `None` when the account has neither a browser session nor a factor.
    soft_hard: Option<String>,
    age: String,
}

impl AccountCells {
    /// The cells of `account` at `now_ms`, clock times in the local zone.
    fn of(account: &AccountLimits, now_ms: i64) -> Self {
        Self::of_in(account, now_ms, &friendly_local_clock)
    }

    /// The cells of `account` at `now_ms`, the 5H and WEEKLY cells' clock
    /// times (a rolled-over window's reset, milestone AL51) formatted by
    /// `clock` (`(at_ms, now_ms)`), so a test can fix the time zone.
    fn of_in(account: &AccountLimits, now_ms: i64, clock: &dyn Fn(i64, i64) -> String) -> Self {
        let summary = credential_summary(account);
        let common = |kind: &str| {
            if awaits_first_observation(account) {
                return NO_DATA_CELL.to_string();
            }
            dense::account_wide(account, kind).map_or_else(
                || "-".to_string(),
                |window| window_cell_in(window, now_ms, clock),
            )
        };
        // Milestone AL48: an account with no 5-hour limit reads `no 5h cap`
        // in 5H, never its superseded window's share or reset.
        let five_hour = if dense::has_no_five_hour_limit(account) {
            dense::NO_FIVE_HOUR_CAP.to_string()
        } else {
            common("rolling_5h")
        };
        Self {
            account: account_cell(account),
            plan: plan_cell(account).unwrap_or_else(|| "-".to_string()),
            five_hour,
            weekly: common("weekly"),
            other: other_cell(account, now_ms),
            available: availability_cell(account, now_ms),
            credential: credential_cell(&summary, newest_facts(account), now_ms),
            soft_hard: soft_hard_cell(&summary, now_ms),
            age: age_cell(account, now_ms),
        }
    }
}

/// The PLAN cell: a Claude plan's renamed tier label (`Pro`, `Max`, `Ultra`,
/// `Max or Ultra`; milestone AL48) when the server serves one, else the
/// stored plan tier as before. Unlike [`dense::plan_label`] it leaves the
/// subscription's `family · tier` out, which this table never showed.
fn plan_cell(account: &AccountLimits) -> Option<String> {
    account
        .plan
        .as_ref()
        .and_then(|plan| plan.label.clone())
        .or_else(|| account.plan_tier.clone())
}

/// The account's credential summary: the server's, or (from a server that
/// predates AL4b) the same rule applied here.
fn credential_summary(account: &AccountLimits) -> AccountCredentialSummary {
    account
        .credential_summary
        .clone()
        .unwrap_or_else(|| AccountCredentialSummary::of(&account.agent, &account.credentials))
}

/// The newest device's facts: the ones the CREDENTIAL badge describes.
fn newest_facts(account: &AccountLimits) -> Option<&AccountCredentialFacts> {
    account.credentials.iter().max_by_key(|facts| facts.observed_at_ms)
}

/// Whether the account has a readable limit source but no observation yet:
/// "no data yet", which is not "unknown". `no_limit_source` is the server's
/// `!LimitProvider::has_limit_source()`, the one rule every surface uses.
pub(super) use ah_account_limits_hub::dense::awaits_first_observation;

/// `<agent>:<name>`, with the limit provider appended in parentheses when it
/// is not the one the agent implies (an API key of a subscription agent,
/// say): `claude:ci-key (anthropic-api)`. The common case needs no PROVIDER
/// column, because the agent prefix names the provider (operator note 1).
fn account_cell(account: &AccountLimits) -> String {
    let implied = account
        .agent
        .parse::<ah_domain_types::AgentSoftware>()
        .ok()
        .map_or(ah_account_limits::LimitProvider::Unknown, |agent| {
            ah_account_limits::limit_provider_for(agent, None)
        });
    if account.limit_provider == implied.as_str() {
        account.account_id.clone()
    } else {
        format!("{} ({})", account.account_id, account.limit_provider)
    }
}

/// A window as `72% ↺1h12m`, or `reset at 14:05` when it rolled over
/// ([`window_cell_in`]), clock times in the local zone.
fn window_cell(window: &AccountLimitWindow, now_ms: i64) -> String {
    window_cell_in(window, now_ms, &friendly_local_clock)
}

/// A window as `72% ↺1h12m`; a window whose reset passed since it was last
/// read (the server said so, or the reset passed at `now_ms`) as its reset
/// time only, `reset at 14:05` in `clock`'s words ([`dense::rolled_over_cell`];
/// milestone AL51, Open Question 23 Option B): no share, not the presumed
/// `0%`. `--json` still serves the window's presumed 0 and `unknown`.
fn window_cell_in(
    window: &AccountLimitWindow,
    now_ms: i64,
    clock: &dyn Fn(i64, i64) -> String,
) -> String {
    if is_reset_credits_row(window) {
        return banked_count_cell(window);
    }
    if dense::rolled_over(window, now_ms) {
        return dense::rolled_over_cell(window.reset_at_ms, now_ms, clock);
    }
    if window.window_kind == "credits" {
        return credits_cell(window);
    }
    if extra_usage_unavailable(window) {
        return EXTRA_USAGE_UNAVAILABLE.to_string();
    }
    let mut cell = match window.used_percent {
        Some(percent) => format!("{percent:.0}%"),
        None if window.status == "limited" => "limited".to_string(),
        None => "?".to_string(),
    };
    if let Some(reset) = window.reset_at_ms.filter(|reset| *reset > now_ms) {
        cell.push_str(&format!(" ↺{}", short_duration(reset - now_ms)));
    }
    cell
}

/// The windows other than the account-wide 5-hour and weekly ones, then the
/// banked resets (`resets: 3 banked`, milestone AL27) when the provider
/// reported any.
fn other_cell(account: &AccountLimits, now_ms: i64) -> String {
    if account.no_limit_source {
        return "no limit source".to_string();
    }
    if awaits_first_observation(account) {
        return NO_DATA_CELL.to_string();
    }
    // AL48: a 5-hour-limit marker a pre-AL48 hub serves is not a window.
    let others: Vec<&AccountLimitWindow> = dense::shown_windows(account)
        .filter(|window| !is_common_window(window) && !is_reset_credits_row(window))
        .collect();
    let base = match others.as_slice() {
        [] => "-".to_string(),
        [window] => {
            if window.window_kind == "credits" || extra_usage_unavailable(window) {
                window_cell(window, now_ms)
            } else {
                format!("{} {}", window_name(window), window_cell(window, now_ms))
            }
        }
        several => {
            let peak = several
                .iter()
                // A credits balance is not a share of a limit (`credits_cell`).
                .filter(|window| {
                    !dense::rolled_over(window, now_ms) && window.window_kind != "credits"
                })
                .filter_map(|window| window.used_percent)
                .fold(None, |peak: Option<f64>, percent| {
                    Some(peak.map_or(percent, |peak| peak.max(percent)))
                });
            match peak {
                Some(peak) => format!("{} windows ≤{peak:.0}%", several.len()),
                None => format!("{} windows", several.len()),
            }
        }
    };
    // Milestone AL27: the banked resets beside the other windows.
    match (banked_resets_cell(account, now_ms), base.as_str()) {
        (Some(banked), "-") => banked,
        (Some(banked), _) => format!("{base} · {banked}"),
        (None, _) => base,
    }
}

/// The account-wide 5-hour and weekly windows, which have columns of their
/// own.
fn is_common_window(window: &AccountLimitWindow) -> bool {
    window.scope.is_empty()
        && (window.window_kind == "rolling_5h" || window.window_kind == "weekly")
}

/// What an `overage` window that is `limited` (the provider's `rejected`)
/// reads as: extra usage is not available. It is never a limit the account
/// waits for (`ah_account_limits::is_plan_limit`; AL-INVALID-FIX).
const EXTRA_USAGE_UNAVAILABLE: &str = "extra usage: not available";

/// Whether `window` is an `overage` that says extra usage is not available
/// (`ah_account_limits::is_extra_usage_unavailable`, read from the served
/// row). A rolled-over one is served `unknown`, so it reads as rolled over.
fn extra_usage_unavailable(window: &AccountLimitWindow) -> bool {
    window.window_kind == "overage" && window.status == "limited"
}

/// A window's name: its scope, else the provider's label, else its kind; an
/// account-wide `overage` window is "extra usage", the provider's own words.
fn window_name(window: &AccountLimitWindow) -> &str {
    if window.window_kind == "overage" && window.scope.is_empty() {
        return "extra usage";
    }
    if !window.scope.is_empty() {
        window.scope.as_str()
    } else {
        window.label.as_deref().unwrap_or(window.window_kind.as_str())
    }
}

/// A credits window as its balance, never as a percent meter: the remaining
/// balance is stored in `limit_value` with status `ok` (AL2; running out of
/// credits does not by itself refuse requests). `credits 50.00`, with the unit
/// when it is a currency (`credits 12.50 usd`); `credits unlimited` for an
/// unlimited balance (stored as no value with the label `unlimited`).
fn credits_cell(window: &AccountLimitWindow) -> String {
    match window.limit_value {
        Some(balance) => match window.unit.as_deref() {
            Some(unit) if unit != "credits" => format!("credits {balance:.2} {unit}"),
            _ => format!("credits {balance:.2}"),
        },
        None if window.label.as_deref() == Some("unlimited") => "credits unlimited".to_string(),
        None => "credits ?".to_string(),
    }
}

/// Whether `window` is the account's banked-reset row (milestone AL27,
/// `ah_rest_api_contract::RESET_CREDITS_SCOPE`): a count of resets, shown as
/// such and never as a credits balance or among the OTHER windows.
fn is_reset_credits_row(window: &AccountLimitWindow) -> bool {
    window.window_kind == "credits" && window.scope == ah_rest_api_contract::RESET_CREDITS_SCOPE
}

/// The banked-reset row alone, when no account is at hand: `3 resets`.
fn banked_count_cell(window: &AccountLimitWindow) -> String {
    match AccountResetCredits::of("", std::slice::from_ref(window)) {
        Some(banked) => format!("{} resets", banked.available_count),
        None => "? resets".to_string(),
    }
}

/// The account's bankable resets (milestone AL27): the server's, or (from a
/// server that predates the field, and after a `window_updated` event) the
/// same rule applied to the windows here.
pub(super) use ah_account_limits_hub::dense::banked_resets;

/// The bankable resets in words, by the provider's model (spec § "Banked
/// resets"): Codex banks a count (`3 banked`, `0 banked`); Claude has a
/// reset usable now (`1 available`) or the time the next one becomes
/// available (`next: 18:00`, or `next: 18:00 (passed; not observed since)`
/// once that time has gone by unobserved); `0 available` when it names none.
/// In this command's local clock times ([`ah_account_limits_hub::dense::reset_phrase`]).
pub(super) fn reset_phrase(
    banked: &AccountResetCredits,
    limit_provider: &str,
    now_ms: i64,
) -> String {
    ah_account_limits_hub::dense::reset_phrase(banked, limit_provider, now_ms, &local_clock)
}

/// The OTHER column's note of the bankable resets: `resets: 3 banked`,
/// `resets: 1 available`, `resets: next: 18:00`, with `(stale)` when it was
/// not read within its freshness budget; `None` for an account without the
/// feature (no banked-reset row), so the note appears only for accounts whose
/// provider reported one. 0 is shown.
fn banked_resets_cell(account: &AccountLimits, now_ms: i64) -> Option<String> {
    banked_resets(account).map(|banked| {
        let stale = if banked.freshness == "stale" {
            " (stale)"
        } else {
            ""
        };
        format!(
            "resets: {}{stale}",
            reset_phrase(&banked, &account.limit_provider, now_ms)
        )
    })
}

fn availability_cell(account: &AccountLimits, now_ms: i64) -> String {
    let availability = &account.availability;
    match availability.state.as_str() {
        "now" => "now".to_string(),
        "at" => match availability.available_at_ms {
            Some(at) => format!("in {}", short_duration(at.saturating_sub(now_ms))),
            None => "later".to_string(),
        },
        _ => match availability.reason.as_deref() {
            Some("signed_out") => "signed out".to_string(),
            Some("invalid") => "invalid".to_string(),
            Some("limited_reset_unknown") => "limited".to_string(),
            _ if awaits_first_observation(account) => NO_DATA_AVAILABLE.to_string(),
            _ => "unknown".to_string(),
        },
    }
}

/// The expiry a credential badge shows: which one, and when.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HeadlineExpiry {
    /// The word the badge uses for it after the kind (`access`, `refresh`)
    /// or, with no kind, alone (`access`, `token`, `session`, `refresh`).
    role: &'static str,
    at_ms: i64,
}

/// The expiry that decides whether the agent credential still works, by
/// kind (spec § CLI, AL4b):
///
/// - OAuth: the access token while it is valid; after that the refresh
///   token's stated expiry (the agent renews the access token with it), or
///   none ("refresh not stated").
/// - A setup token or another issued token: the issued token's.
/// - A browser session: the session's.
/// - An API key: an expiry only if the registry states one.
/// - No kind: the first stated of access, issued token, session, refresh.
fn headline_expiry(
    kind: Option<&str>,
    facts: &AccountCredentialFacts,
    now_ms: i64,
) -> Option<HeadlineExpiry> {
    use ah_rest_api_contract::agent_credential_kind as k;
    let expiry =
        |role: &'static str, at: Option<i64>| at.map(|at_ms| HeadlineExpiry { role, at_ms });
    match kind {
        Some(k::OAUTH | k::OAUTH_REUSABLE) => expiry("access", facts.access_expires_at_ms)
            .filter(|access| access.at_ms > now_ms)
            .or_else(|| expiry("refresh", facts.refresh_expires_at_ms)),
        Some(k::SETUP_TOKEN | k::ISSUED_TOKEN) => expiry("token", facts.issued_token_expires_at_ms)
            .or_else(|| expiry("access", facts.access_expires_at_ms)),
        Some(k::BROWSER_SESSION) => expiry("session", facts.session_expires_at_ms),
        Some(k::API_KEY) => expiry("token", facts.issued_token_expires_at_ms),
        _ => expiry("access", facts.access_expires_at_ms)
            .or_else(|| expiry("token", facts.issued_token_expires_at_ms))
            .or_else(|| expiry("session", facts.session_expires_at_ms))
            .or_else(|| expiry("refresh", facts.refresh_expires_at_ms)),
    }
}

/// The CREDENTIAL badge: the agent credential's kind and its headline expiry
/// rounded down to one unit (operator note 1): `setup token · 355d left`,
/// `OAuth access · 6h left`, `OAuth refresh · 30d left`,
/// `OAuth · refresh not stated`, `session · 9d left`, `API key · no expiry`,
/// `setup token · expired`; `issued token · >1y left` past the countdown
/// horizon and `OAuth access · expiry implausible` for an access token
/// expiring beyond it ([`COUNTDOWN_HORIZON_MS`]); `-` with no facts.
///
/// The signed-in state never replaces the badge (AL-INVALID-FIX): it is shown
/// on its own, under AVAILABLE (`signed out`, `invalid`) and on the single
/// account view's "Signed in" line, so a credential the provider refused
/// still says what it is and when it expires.
fn credential_cell(
    summary: &AccountCredentialSummary,
    facts: Option<&AccountCredentialFacts>,
    now_ms: i64,
) -> String {
    use ah_rest_api_contract::agent_credential_kind as k;
    let Some(facts) = facts else {
        return "-".to_string();
    };
    let kind = summary.agent_credential.kind.as_deref();
    // The badge's short name of the kind; a browser session is "session"
    // so that the cell stays short.
    let name = match kind {
        Some(k::BROWSER_SESSION) => Some("session"),
        Some(kind) => Some(ah_rest_api_contract::agent_credential_label(kind)),
        None => None,
    };
    let headline = headline_expiry(kind, facts, now_ms);
    let named = |role: &str| match (name, kind) {
        (Some(name), Some(k::OAUTH | k::OAUTH_REUSABLE)) => format!("{name} {role}"),
        (Some(name), _) => name.to_string(),
        (None, _) => role.to_string(),
    };
    if let Some(expiry) = headline.filter(|expiry| expiry.at_ms <= now_ms) {
        return format!("{} · expired", named(expiry.role));
    }
    if let Some(expiry) =
        headline.filter(|expiry| implausible_expiry(expiry.role, expiry.at_ms, now_ms))
    {
        return format!("{} · expiry implausible", named(expiry.role));
    }
    match (headline, kind) {
        (Some(expiry), _) => format!(
            "{} · {} left",
            named(expiry.role),
            badge_duration(expiry.at_ms - now_ms)
        ),
        (None, Some(k::OAUTH | k::OAUTH_REUSABLE)) => "OAuth · refresh not stated".to_string(),
        (None, Some(k::API_KEY)) => "API key · no expiry".to_string(),
        (None, _) => name.map_or_else(|| "-".to_string(), str::to_string),
    }
}

/// The SESSION · 2FA badge (operator note 2; `specs/Credential-Automation.md`
/// § "The Soft and Hard Credential Model"), under [`SOFT_HARD_HEADER`]: the
/// soft browser session's time left (`9d`, `>1y`, `expired`, `no expiry`
/// when held without a stated expiry, `none`), a middle dot, and the enrolled
/// hard factors (`TOTP+passkey`, `none`): `9d · TOTP+passkey`,
/// `none · TOTP`, `9d · none`. `None` when the account has neither.
fn soft_hard_cell(summary: &AccountCredentialSummary, now_ms: i64) -> Option<String> {
    if !summary.soft.present && summary.hard.factor_kinds.is_empty() {
        return None;
    }
    let soft = match (summary.soft.present, summary.soft.expires_at_ms) {
        (false, _) => "none".to_string(),
        (true, Some(at)) if at > now_ms => badge_duration(at - now_ms),
        (true, Some(_)) => "expired".to_string(),
        (true, None) => "no expiry".to_string(),
    };
    Some(format!(
        "{soft} · {}",
        hard_factors_badge(&summary.hard.factor_kinds)
    ))
}

/// `TOTP+passkey+email`, or `none`.
fn hard_factors_badge(kinds: &[String]) -> String {
    if kinds.is_empty() {
        return "none".to_string();
    }
    kinds.iter().map(|kind| factor_kind_name(kind)).collect::<Vec<_>>().join("+")
}

/// A factor kind as people say it.
fn factor_kind_name(kind: &str) -> &str {
    match kind {
        "totp" => "TOTP",
        other => other,
    }
}

/// The age and source of the newest observation, `3m proxy`, with `(stale)`
/// when it is older than its freshness budget, and ` · refreshing…` while a
/// refresh of the account is in flight (milestone AL25): the table never
/// waits for it.
fn age_cell(account: &AccountLimits, now_ms: i64) -> String {
    let stored = stored_age_cell(account, now_ms);
    match &account.refreshing {
        Some(_) => format!("{stored} · {REFRESHING}"),
        None => stored,
    }
}

/// The mark of an account whose refresh is in flight.
pub(super) use ah_account_limits_hub::dense::REFRESHING;

/// The single-account view's `Refreshing` line (milestone AL25): how long
/// the refresh has run, its trigger and its collector.
fn refreshing_line(refreshing: &ah_rest_api_contract::AccountRefreshing, now_ms: i64) -> String {
    // A refresh lasts seconds, so seconds are shown under a minute.
    let elapsed_ms = now_ms.saturating_sub(refreshing.started_at_ms).max(0);
    let since = if elapsed_ms < 60_000 {
        format!("{}s", elapsed_ms / 1000)
    } else {
        short_duration(elapsed_ms)
    };
    match refreshing.collector.as_deref() {
        Some(collector) => format!("since {since} ({}, {collector})", refreshing.trigger),
        None => format!("since {since} ({})", refreshing.trigger),
    }
}

/// [`age_cell`] without the in-flight mark.
fn stored_age_cell(account: &AccountLimits, now_ms: i64) -> String {
    let Some(newest) = account.windows.iter().max_by_key(|window| window.observed_at_ms) else {
        return if awaits_first_observation(account) {
            NO_DATA_CELL.to_string()
        } else {
            "-".to_string()
        };
    };
    let mut cell = format!(
        "{} {}",
        short_duration(now_ms.saturating_sub(newest.observed_at_ms)),
        source_name(&newest.source)
    );
    if newest.freshness == "stale" {
        cell.push_str(" (stale)");
    }
    cell
}

/// A window source's short name.
pub(super) use ah_account_limits_hub::dense::source_name;

// ---------------------------------------------------------------------------
// The single-account view
// ---------------------------------------------------------------------------

/// Where a plan tier came from, by the `source` of the facts that state it.
fn plan_source_name(source: &str) -> &str {
    match source {
        "credential_metadata" => "the stored credential or registry telemetry",
        "legacy_accounts_toml" => "the accounts.toml snapshot",
        "provider_api" => "the provider API",
        "browser_page" => "a provider page",
        "proxy_header" | "proxy_body" => "the proxy",
        "agent_output" => "agent output",
        other => other,
    }
}

/// `signed_in` as words.
fn signed_in_name(signed_in: &str) -> &str {
    match signed_in {
        "signed_in" => "signed in",
        "signed_out" => "signed out",
        "invalid" => "invalid (the provider refused the credential)",
        "unknown" => "unknown",
        other => other,
    }
}

/// `in 6h (2026-10-22 18:00 UTC)` or `expired (2026-10-22 18:00 UTC)`;
/// past the countdown horizon `in >1y (2100-01-01 00:00 UTC)`, or for an
/// access token `implausible: 2100-01-01 00:00 UTC (over a year ahead)`
/// ([`COUNTDOWN_HORIZON_MS`]). `role` is the [`HeadlineExpiry`] role.
fn expiry_phrase(role: &str, at_ms: i64, now_ms: i64) -> String {
    let when = utc_clock(at_ms);
    if implausible_expiry(role, at_ms, now_ms) {
        format!("implausible: {when} (over a year ahead)")
    } else if at_ms - now_ms > COUNTDOWN_HORIZON_MS {
        format!("in >1y ({when})")
    } else if at_ms > now_ms {
        format!("in {} ({when})", short_duration(at_ms - now_ms))
    } else {
        format!("expired ({when})")
    }
}

/// The AVAILABLE cell with the proxy's account health (decision Q95): an
/// unhealthy account is not selected whatever its windows say, so
/// `unhealthy (401)` replaces the cell, or `refused by its organization since
/// <time>` for the organization's refusal (RLP-AREQ7); a suspect one is still
/// selected, so the cell keeps its value and adds `· 401 suspect`.
fn available_with_health(
    available: String,
    record: Option<&AccountHealthRecord>,
    now_ms: i64,
) -> String {
    match record.map(|record| (record, record.state_at(now_ms))) {
        Some((record, HealthState::Unhealthy)) if record.needs_operator() => {
            format!(
                "refused by its organization since {}",
                utc_clock(record.refused_since())
            )
        }
        Some((_, HealthState::Unhealthy)) => "unhealthy (401)".to_string(),
        Some((_, HealthState::Suspect)) => format!("{available} · 401 suspect"),
        Some((_, HealthState::Healthy)) | None => available,
    }
}

/// The single-account view's "Health" block (decision Q95): the state and
/// since when, why (the rule and the evidence), the episode's first and last
/// `401`, and the second channel's result. For an organization refusal
/// (RLP-AREQ7) it adds the re-checks and, once the episode has ended, how it
/// was resolved. Times are UTC, like the rest of the view. No secret: the
/// record holds none.
fn render_health(text: &mut String, record: &AccountHealthRecord, now_ms: i64) {
    let state = record.state_at(now_ms);
    let refusal = record.cause == Some(UnhealthyCause::OrganizationRefused);
    let since = match state {
        HealthState::Unhealthy if refusal => record.refused_since(),
        HealthState::Unhealthy => record.unhealthy_at_ms.unwrap_or(record.last_failure_at_ms),
        HealthState::Suspect => record.first_failure_at_ms,
        HealthState::Healthy => {
            record.recovered.map_or(record.last_failure_at_ms, |recovery| recovery.at_ms)
        }
    };
    detail_line(
        text,
        2,
        "Health",
        &format!("{} since {}", state.as_str(), utc_clock(since)),
    );
    detail_line(text, 4, "why", &record.explanation(now_ms));
    if refusal {
        // The provider's answer is the organization's refusal, a `401` or a
        // `403`: the window of the `401` rule does not apply.
        detail_line(
            text,
            4,
            "refusals",
            &format!(
                "{} from {} to {}",
                record.failures,
                utc_clock(record.refused_since()),
                utc_clock(record.last_failure_at_ms)
            ),
        );
        detail_line(text, 4, "re-checks", &recheck_summary(record, state));
        if let Some(resolved) = record.resolved_refusal() {
            let by = match resolved.cause {
                RecoveryCause::Recheck => "recheck",
                RecoveryCause::Verified => "verification",
                RecoveryCause::Success => "success",
                RecoveryCause::Unrecognised => "a cause a newer build recorded",
            };
            detail_line(
                text,
                4,
                "resolution",
                &format!(
                    "refusal resolved {} by {by} after {}",
                    utc_clock(resolved.at_ms),
                    ah_credentials::account_health::short_duration(
                        resolved.at_ms.saturating_sub(record.refused_since())
                    )
                ),
            );
        }
    } else {
        detail_line(
            text,
            4,
            "401s",
            &format!(
                "{} from {} to {} (window {}, at least {})",
                record.failures,
                utc_clock(record.first_failure_at_ms),
                utc_clock(record.last_failure_at_ms),
                ah_credentials::account_health::short_duration(record.window_ms),
                record.min_failures
            ),
        );
    }
    let second = match &record.second_channel {
        Some(check) => format!(
            "{} via {} at {}{}",
            check.outcome.as_str(),
            check.method,
            utc_clock(check.at_ms),
            check.detail.as_deref().map_or_else(String::new, |detail| format!(": {detail}"))
        ),
        None => "not checked yet".to_string(),
    };
    detail_line(text, 4, "second channel", &second);
}

/// The re-checks of an organization refusal's episode on one line: how many,
/// the last one's time, outcome and detail, and, while the account is still
/// refused, when the next is due.
fn recheck_summary(record: &AccountHealthRecord, state: HealthState) -> String {
    let mut summary = match (record.rechecks, record.last_recheck_at_ms) {
        (0, _) | (_, None) => "none yet".to_string(),
        (count, Some(at_ms)) => {
            let outcome = record.last_recheck_outcome.map_or("?", |outcome| outcome.as_str());
            let detail = record
                .last_recheck_detail
                .as_deref()
                .map_or_else(String::new, |detail| format!(" ({detail})"));
            format!("{count}, last {} {outcome}{detail}", utc_clock(at_ms))
        }
    };
    if let (HealthState::Unhealthy, Some(next)) = (state, record.next_recheck_at_ms) {
        summary.push_str(&format!(", next {}", utc_clock(next)));
    }
    summary
}

/// `at_ms` as `2026-10-22 18:00 UTC`: absolute and the same on every host.
fn utc_clock(at_ms: i64) -> String {
    use chrono::TimeZone as _;
    chrono::Utc.timestamp_millis_opt(at_ms).single().map_or_else(
        || "?".to_string(),
        |at| at.format("%Y-%m-%d %H:%M UTC").to_string(),
    )
}

/// One `key  value` line of the single-account view, at `indent`.
fn detail_line(text: &mut String, indent: usize, key: &str, value: &str) {
    const KEY_WIDTH: usize = 20;
    let width = KEY_WIDTH.saturating_sub(indent);
    let line = format!("{:indent$}{key:<width$} {value}", "");
    text.push_str(line.trim_end());
    text.push('\n');
}

/// The single-account view (spec § CLI, AL4b): for each selected account,
/// the limit state and the full credential breakdown the table's badges
/// summarize.
///
/// With `pace` (`ah account-limits`, milestone AL42) each account also
/// shows its 5-hour pace, as the WebUI's row detail does.
fn render_details(list: &AccountLimitsList, held: &HeldCells, pace: bool) -> String {
    let mut text = String::new();
    for (index, account) in list.accounts.iter().enumerate() {
        if index > 0 {
            text.push('\n');
        }
        render_account_details(&mut text, account, list.now_ms, held, pace);
    }
    text
}

fn render_account_details(
    text: &mut String,
    account: &AccountLimits,
    now_ms: i64,
    held: &HeldCells,
    pace: bool,
) {
    let summary = credential_summary(account);
    let newest = newest_facts(account);
    text.push_str(&account.account_id);
    text.push('\n');
    detail_line(text, 2, "Limit provider", &account.limit_provider);
    // The renamed tier label (AL48) names the stored plan tier it was read
    // from when the two differ: `Ultra (max_20x, from credentials)`.
    let label = account.plan.as_ref().and_then(|plan| plan.label.clone());
    let plan = match (label, &account.plan_tier) {
        (Some(label), Some(raw)) if label != *raw => {
            let mut notes = vec![raw.clone()];
            if let Some(source) = &summary.plan_tier_source {
                notes.push(format!("from {}", plan_source_name(source)));
            }
            format!("{label} ({})", notes.join(", "))
        }
        (Some(label), None) => label,
        _ => match (&account.plan_tier, &summary.plan_tier_source) {
            (Some(plan), Some(source)) => format!("{plan} (from {})", plan_source_name(source)),
            (Some(plan), None) => plan.clone(),
            (None, _) => "not reported yet".to_string(),
        },
    };
    detail_line(text, 2, "Plan", &plan);
    detail_line(text, 2, "Signed in", signed_in_name(&account.signed_in));
    detail_line(
        text,
        2,
        "Available",
        &held.available(
            &account.account_id,
            availability_cell(account, now_ms),
            now_ms,
        ),
    );
    // The standing record, when one was ever written (an enabled account
    // keeps who enabled it and when).
    if let Some(standing) =
        held.standing(&account.account_id).filter(|standing| !standing.is_default())
    {
        detail_line(
            text,
            2,
            "Standing",
            &ah_credentials::standing::describe_standing(standing, now_ms),
        );
    }
    if let Some(record) = held.health(&account.account_id) {
        render_health(text, record, now_ms);
    }
    if let Some(last) = held.last_window(&account.account_id) {
        detail_line(text, 2, "Last weekly window", last);
    }
    // The operator's note (`ah credentials note`, RLP-AREQ7), under the
    // health block, or where the block would be.
    if let Some((note, noted_at_ms)) = held.note(&account.account_id) {
        detail_line(
            text,
            2,
            "Note",
            &format!("{note} (noted {})", utc_clock(noted_at_ms)),
        );
    }
    // Milestone AL48: an absent 5-hour limit with its evidence, or signals
    // that disagree; nothing for an account read as before.
    if let Some((key, value)) = dense::five_hour_limit_detail(account, now_ms) {
        detail_line(text, 2, key, &value);
    }
    // `MAS-AREQ7`: the weekly reset, the unspent share and whether the weekly
    // reset ordering decided the account's latest binding, from the one
    // derivation the WebUI and the proxy's binding metric share.
    for (key, value) in dense::expiry_lines(
        account,
        held.binding(&account.account_id),
        now_ms,
        &friendly_local_clock,
    ) {
        detail_line(text, 2, key, &value);
    }
    // `MAS-AREQ9`: the window that gated the account at the proxy's latest
    // decision on it, the headroom the gate used and, for a refusal, why.
    if let Some(record) = held.admission(&account.account_id) {
        for (indent, key, value) in admission_lines(record, now_ms) {
            detail_line(text, indent, key, &value);
        }
    }
    if pace {
        if let Some(phrase) = super::dense_table::pace_phrase(account, now_ms) {
            // An account with no 5-hour limit is paced on its weekly window.
            detail_line(text, 2, dense::pace_key(account, now_ms), &phrase);
        }
    }
    if let Some(refreshing) = &account.refreshing {
        detail_line(text, 2, "Refreshing", &refreshing_line(refreshing, now_ms));
    }

    // The coding agent's credential.
    let badge = held
        .cell(&account.account_id, now_ms)
        .unwrap_or_else(|| credential_cell(&summary, newest, now_ms));
    detail_line(text, 2, "Agent credential", &badge);
    if let Some(facts) = newest {
        let kind = match (&summary.agent_credential.label, &facts.credential_kind) {
            (Some(label), Some(stored)) => format!("{label} ({stored})"),
            (None, Some(stored)) => stored.clone(),
            (_, None) => "not recorded".to_string(),
        };
        detail_line(text, 4, "kind", &kind);
        detail_line(text, 4, "device", &facts.device_id);
        let optional = |role: &str, at: Option<i64>| {
            at.map_or_else(|| "-".to_string(), |at| expiry_phrase(role, at, now_ms))
        };
        detail_line(
            text,
            4,
            "access token",
            &optional("access", facts.access_expires_at_ms),
        );
        let refresh = match facts.refresh_expires_at_ms {
            Some(at) => expiry_phrase("refresh", at, now_ms),
            None if matches!(
                summary.agent_credential.kind.as_deref(),
                Some(ah_rest_api_contract::agent_credential_kind::OAUTH)
                    | Some(ah_rest_api_contract::agent_credential_kind::OAUTH_REUSABLE)
            ) =>
            {
                "not stated".to_string()
            }
            None => "-".to_string(),
        };
        detail_line(text, 4, "refresh token", &refresh);
        detail_line(
            text,
            4,
            "issued token",
            &optional("token", facts.issued_token_expires_at_ms),
        );
        let verified = match (facts.last_verified_at_ms, &facts.last_verify_result) {
            (Some(at), result) => format!(
                "{} ago{}",
                short_duration(now_ms.saturating_sub(at)),
                result.as_ref().map_or_else(String::new, |result| format!(" ({result})"))
            ),
            (None, _) => "never".to_string(),
        };
        detail_line(text, 4, "last verified", &verified);
        detail_line(
            text,
            4,
            "refresh urgency",
            facts.refresh_urgency.as_deref().unwrap_or("-"),
        );
    }

    // The soft browser session.
    let soft = if summary.soft.present {
        let expiry = summary.soft.expires_at_ms.map_or_else(
            || "expiry not stated".to_string(),
            |at| format!("expires {}", expiry_phrase("session", at, now_ms)),
        );
        match &summary.soft.device_id {
            Some(device) => format!("browser session, {expiry}, device {device}"),
            None => format!("browser session, {expiry}"),
        }
    } else {
        "no browser session".to_string()
    };
    detail_line(text, 2, "Soft credential", &soft);

    // The hard credentials: every enrolled factor, with its label.
    let mut factors: Vec<&AccountCredentialFactor> =
        account.credentials.iter().flat_map(|facts| facts.factors.iter()).collect();
    factors.sort_by(|a, b| {
        (a.kind.as_str(), a.label.as_str()).cmp(&(b.kind.as_str(), b.label.as_str()))
    });
    factors.dedup_by(|a, b| a.kind == b.kind && a.label == b.label);
    if factors.is_empty() {
        detail_line(text, 2, "Hard credentials", "none enrolled");
    } else {
        detail_line(
            text,
            2,
            "Hard credentials",
            &format!(
                "{} enrolled",
                hard_factors_badge(&summary.hard.factor_kinds)
            ),
        );
        for factor in factors {
            detail_line(
                text,
                4,
                factor_kind_name(&factor.kind),
                &format!(
                    "{:?}, enrolled {}",
                    factor.label,
                    utc_clock(factor.enrolled_at).split(' ').next().unwrap_or("?")
                ),
            );
        }
    }

    // The windows.
    if account.no_limit_source {
        detail_line(
            text,
            2,
            "Windows",
            "no limit source (the provider exposes no usage limits)",
        );
    } else if account.windows.is_empty() {
        detail_line(text, 2, "Windows", NO_DATA_AVAILABLE);
        text.push_str(&format!("    {NO_DATA_FOOTER}\n"));
    } else {
        detail_line(text, 2, "Windows", "");
        // A superseded 5-hour window (AL48) is not listed.
        let mut windows: Vec<&AccountLimitWindow> = dense::shown_windows(account).collect();
        windows.sort_by_key(|window| {
            (
                !is_common_window(window),
                window.window_kind != "rolling_5h",
            )
        });
        for window in windows {
            // The table's column names for the common windows.
            let kind = match window.window_kind.as_str() {
                "rolling_5h" => "5h",
                other => other,
            };
            // The bankable resets in the provider's words (AL27), noting an
            // unconfirmed (U) field mapping.
            let banked = is_reset_credits_row(window).then(|| banked_resets(account)).flatten();
            let cell = match &banked {
                Some(banked) => reset_phrase(banked, &account.limit_provider, now_ms),
                // Milestone AL51: the reset with no share, in the WebUI
                // detail's words.
                None if !is_reset_credits_row(window) && dense::rolled_over(window, now_ms) => {
                    dense::rolled_over_detail(window.reset_at_ms, now_ms, &friendly_local_clock)
                }
                None => window_cell(window, now_ms),
            };
            let name = if is_reset_credits_row(window) {
                "banked resets".to_string()
            } else if window.scope.is_empty() {
                window.label.clone().unwrap_or_else(|| kind.to_string())
            } else {
                format!("{kind} {}", window.scope)
            };
            let mut value = format!(
                "{}  ({}, {} ago",
                cell,
                source_name(&window.source),
                short_duration(now_ms.saturating_sub(window.observed_at_ms))
            );
            if window.freshness == "stale" {
                value.push_str(", stale");
            }
            if banked.as_ref().is_some_and(|banked| !banked.confirmed) {
                value.push_str(", unconfirmed");
            }
            value.push(')');
            detail_line(text, 4, &name, &value);
        }
    }
    // The collectors this device ran for the account, the variant each
    // last read (milestone AL24: the id, or `unknown`), and what the
    // agent-screen collector's collection mode refused (milestone AL19).
    for collector in &account.collectors {
        let outcome = collector.last_outcome.as_deref().unwrap_or("not run yet");
        let value = match collector.last_variant.as_deref() {
            Some(variant) => format!("{outcome} (variant {variant})"),
            None => outcome.to_string(),
        };
        detail_line(
            text,
            2,
            &format!("Collector {}", collector.collector),
            &value,
        );
        // The fallback exercise (milestone AL23): the last outcome, and the
        // primary collector after three disagreements in a row.
        if let Some(outcome) = collector.last_exercise_outcome.as_deref() {
            let value = match collector.last_exercise_at_ms {
                Some(at_ms) => format!(
                    "{outcome} ({} ago)",
                    short_duration(now_ms.saturating_sub(at_ms))
                ),
                None => outcome.to_string(),
            };
            detail_line(text, 4, "last exercise", &value);
        }
        if let Some(primary) = collector.disagrees_with.as_deref() {
            detail_line(text, 4, "disagrees with", primary);
        }
        if !collector.refused_requests.is_empty() {
            detail_line(text, 4, "refused requests", "");
            for refused in &collector.refused_requests {
                detail_line(
                    text,
                    6,
                    &format!("{}{}", refused.host, refused.path),
                    &format!("x{}", refused.count),
                );
            }
        }
    }
    if account.credentials.len() > 1 {
        detail_line(
            text,
            2,
            "Devices",
            &format!(
                "{} (newest: {})",
                account.credentials.len(),
                newest.map_or("?", |facts| facts.device_id.as_str())
            ),
        );
    }
}

// ---------------------------------------------------------------------------
// Durations and clocks
// ---------------------------------------------------------------------------

/// A duration as its two largest units, truncated: `3d4h`, `1h12m`, `22m`;
/// `<1m` under a minute.
pub(super) use ah_account_limits_hub::dense::short_duration;

/// A duration as its largest unit only, rounded down: `355d`, `6h`, `45m`;
/// `<1m` under a minute. The credential badges use it (operator note 1: one
/// short cell, "355d" rather than "355d15h").
/// The detail lines of an account's latest admission decision
/// (`MAS-AREQ9` Observation), as (indent, key, value): the gating window,
/// the outcome with its reason, and the headroom and projected consumption
/// the gate tested. Every number is the record's own, which the proxy copied
/// from the gate's decision (`ah_credentials::account_admissions`): nothing
/// here evaluates the rule again.
fn admission_lines(
    record: &ah_credentials::account_admissions::LatestAdmission,
    now_ms: i64,
) -> Vec<(usize, &'static str, String)> {
    let window = match record.window.as_str() {
        "five_hour" => "5-hour",
        "weekly" => "weekly",
        other => other,
    };
    let ago = one_unit_duration(now_ms.saturating_sub(record.at_ms));
    let verb = match record.outcome.as_str() {
        "denied" => "refused",
        other => other,
    };
    let reason = record.reason.as_deref().map_or(String::new(), |reason| format!(" ({reason})"));
    let sessions = match record.live_sessions {
        1 => "1 live session".to_string(),
        n => format!("{n} live sessions"),
    };
    let mut lines = vec![
        (2, "Gating window", window.to_string()),
        (
            2,
            "Admission",
            format!("{verb}{reason} {ago} ago by the {window} gate, {sessions}"),
        ),
    ];
    if let Some(budget) = record.budget {
        let headroom = match &record.weekly {
            Some(weekly) => format!(
                "{} (remaining {} less reserve {})",
                amount(budget),
                amount(weekly.remaining),
                amount(weekly.reserve)
            ),
            None => amount(budget),
        };
        lines.push((4, "headroom", headroom));
    }
    if let Some(projected) = record.projected {
        let mut text = amount(projected);
        if let Some(weekly) = &record.weekly {
            text.push_str(&format!(
                " up to the weekly reset in {}",
                one_unit_duration(weekly.time_left_ms)
            ));
        }
        if let Some(load) = record.load {
            text.push_str(&format!(" (load {load:.3})"));
        }
        lines.push((4, "projected", text));
    }
    lines
}

/// A quantity of an admission decision: one decimal, as the gate's units
/// (points of 100 for a percent-only window) are read.
fn amount(value: f64) -> String {
    format!("{value:.1}")
}

fn one_unit_duration(ms: i64) -> String {
    const MINUTE: i64 = 60_000;
    const HOUR: i64 = 60 * MINUTE;
    const DAY: i64 = 24 * HOUR;
    match ms {
        ms if ms >= DAY => format!("{}d", ms / DAY),
        ms if ms >= HOUR => format!("{}h", ms / HOUR),
        ms if ms >= MINUTE => format!("{}m", ms / MINUTE),
        _ => "<1m".to_string(),
    }
}

/// A badge's time left: [`one_unit_duration`] up to the countdown horizon,
/// `>1y` beyond it ([`COUNTDOWN_HORIZON_MS`]).
fn badge_duration(ms: i64) -> String {
    if ms > COUNTDOWN_HORIZON_MS {
        ">1y".to_string()
    } else {
        one_unit_duration(ms)
    }
}

/// Whether an expiry of `role` at `at_ms` is too far ahead to be real: an
/// access token (hours to days in practice) expiring beyond the countdown
/// horizon ([`COUNTDOWN_HORIZON_MS`]).
fn implausible_expiry(role: &str, at_ms: i64, now_ms: i64) -> bool {
    role == "access" && at_ms.saturating_sub(now_ms) > COUNTDOWN_HORIZON_MS
}

/// `at` as a local wall-clock time: `14:05` on the day of `now_ms`, else
/// `Oct 19 14:05`.
/// `at_ms` as a friendly local clock time (AL44's forms,
/// [`dense::friendly_clock`]): `14:05`, `Thu 15:00`, `Oct 31, 09:30`. The
/// form every surface gives a rolled-over window's reset (milestone AL51).
pub(super) fn friendly_local_clock(at_ms: i64, now_ms: i64) -> String {
    dense::friendly_clock(at_ms, now_ms, &chrono::Local)
}

pub(super) fn local_clock(at_ms: i64, now_ms: i64) -> String {
    use chrono::TimeZone as _;
    let (Some(at), Some(now)) = (
        chrono::Local.timestamp_millis_opt(at_ms).single(),
        chrono::Local.timestamp_millis_opt(now_ms).single(),
    ) else {
        return "?".to_string();
    };
    if at.date_naive() == now.date_naive() {
        at.format("%H:%M").to_string()
    } else {
        at.format("%b %d %H:%M").to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::AccountAvailability;

    /// 2027-01-15 08:00 UTC.
    const NOW: i64 = 1_800_000_000_000;
    const MINUTE: i64 = 60_000;
    const HOUR: i64 = 60 * MINUTE;
    const DAY: i64 = 24 * HOUR;

    fn window(kind: &str, scope: &str, freshness: &str) -> AccountLimitWindow {
        AccountLimitWindow {
            window_kind: kind.into(),
            scope: scope.into(),
            label: None,
            used_percent: Some(72.0),
            used: None,
            limit_value: None,
            unit: None,
            status: "ok".into(),
            reset_at_ms: Some(NOW + HOUR + 12 * MINUTE),
            window_seconds: None,
            observed_at_ms: NOW - 3 * MINUTE,
            freshness: freshness.into(),
            source: "proxy_header".into(),
            source_detail: None,
            device_id: "dev-invented".into(),
        }
    }

    fn account(windows: Vec<AccountLimitWindow>) -> AccountLimits {
        AccountLimits {
            account_id: "claude:work-a".into(),
            agent: "claude".into(),
            name: "work-a".into(),
            limit_provider: "anthropic".into(),
            plan_tier: Some("max".into()),
            subscription: None,
            signed_in: "signed_in".into(),
            availability: AccountAvailability {
                state: "now".into(),
                available_at_ms: None,
                reason: None,
                stale: false,
            },
            windows,
            credentials: Vec::new(),
            collectors: Vec::new(),
            no_limit_source: false,
            credential_summary: None,
            refreshing: None,
            last_refresh: None,
            last_fallback: None,
            reset_credits: None,
            pacing: None,
            limit_eta: None,
            runway: None,
            five_hour_limit: None,
            plan: None,
            created_at_ms: None,
            vault_credentials: Vec::new(),
            view: None,
            latest_binding: None,
        }
    }

    /// An account of `agent` named `name`, with no window, no plan and an
    /// availability that is unknown for want of a source, as the server
    /// serves an account nothing observed yet.
    fn bare(agent: &str, name: &str, provider: &str) -> AccountLimits {
        AccountLimits {
            account_id: format!("{agent}:{name}"),
            agent: agent.into(),
            name: name.into(),
            limit_provider: provider.into(),
            plan_tier: None,
            availability: AccountAvailability {
                state: "unknown".into(),
                available_at_ms: None,
                reason: Some("no_source".into()),
                stale: false,
            },
            ..account(Vec::new())
        }
    }

    /// Milestone AL12b: an account no collector can refresh is told why in
    /// terms of its credential: API keys have no usage API, a Gemini key no
    /// limits at all, a ChatGPT login needs its account id, a Gemini login
    /// needs a Code Assist setup; only an agent with no collector at all is
    /// "no refresh source yet".
    #[test]
    #[serial_test::parallel(env)]
    fn no_refresh_source_names_the_reason_for_each_kind_of_account() {
        let phrase = |agent: &str, provider: &str| {
            let account = bare(agent, "work-a", provider);
            no_refresh_source(Some(&account))
        };
        assert!(phrase("codex", "openai-api").contains("an API key has no usage API"));
        assert!(phrase("claude", "anthropic-api").contains("an API key has no usage API"));
        assert!(
            phrase("gemini", "google-api").contains("a Gemini API key reports no usage limits")
        );
        assert!(phrase("codex", "openai-chatgpt").contains("ChatGPT account id"));
        assert!(phrase("gemini", "google-code-assist").contains("Code Assist names no tier"));
        assert!(phrase("agy", "google-code-assist").contains("not confirmed"));
        assert!(phrase("claude", "anthropic").contains("user:profile"));
        assert!(phrase("copilot", "github-copilot").contains("presents no GitHub token"));
        assert!(phrase("opencode", "openrouter").contains("presents no OpenRouter key"));
        assert!(phrase("opencode", "deepseek").contains("presents no DeepSeek key"));
        assert!(phrase("opencode", "moonshot").contains("presents no Kimi API Platform key"));
        assert!(
            phrase("opencode", "kimi-code").contains("presents no Kimi Code membership key"),
            "the membership and the platform are different keys"
        );
        assert!(phrase("opencode", "zai").contains("presents no Z.ai key"));
        assert!(phrase("opencode", "minimax").contains("presents no MiniMax key"));
        assert_eq!(
            phrase("cursor", "cursor"),
            "no refresh source yet for this account"
        );
        assert_eq!(
            no_refresh_source(None),
            "no refresh source yet for this account"
        );
    }

    /// Review of milestone AL12b: a `no_collector` refusal whose detail is
    /// `collectors_disabled` (a collector would serve the account, but
    /// `credentials.account-limits.collectors` leaves its class out) names
    /// the configuration, not the credential; without the detail the
    /// credential's own reason stays.
    #[test]
    #[serial_test::parallel(env)]
    fn a_refresh_refused_by_configuration_names_the_configuration() {
        let account = bare("gemini", "work-a", "google-code-assist");
        let ended = |detail: Option<&str>| RefreshResult::Ended {
            outcome: "no_collector".into(),
            until_ms: None,
            detail: detail.map(str::to_string),
            windows: 0,
            collector: None,
        };
        let disabled = refresh_phrase(Some(&account), &ended(Some("collectors_disabled")), 0);
        assert!(
            disabled.contains("configuration does not allow the collector")
                && disabled.contains("credentials.account-limits.collectors"),
            "{disabled}"
        );
        assert!(!disabled.contains("Code Assist"), "{disabled}");
        assert_eq!(
            refresh_phrase(Some(&account), &ended(None), 0),
            no_refresh_source(Some(&account))
        );
    }

    /// Milestone AL13: a refresh the browser collector made says so.
    #[test]
    #[serial_test::parallel(env)]
    fn a_browser_refresh_names_the_browser_page() {
        let account = bare("claude", "work-a", "anthropic");
        let phrase = refresh_phrase(
            Some(&account),
            &RefreshResult::Ended {
                outcome: "ok".into(),
                until_ms: None,
                detail: None,
                windows: 3,
                collector: Some("browser_page".into()),
            },
            0,
        );
        assert_eq!(
            phrase,
            "refreshed from the provider's usage page in the account's browser profile (3 windows)"
        );
    }

    /// Milestone AL50: a successful refresh that recorded no window (an
    /// Anthropic usage body with an empty `limits[]`) says "no subscription
    /// windows", never "0 windows"; a refresh with windows counts them.
    #[test]
    #[serial_test::parallel(env)]
    fn test_al50_a_refresh_with_no_window_says_no_subscription_windows() {
        let account = bare("claude", "work-a", "anthropic");
        let ok = |windows, collector: Option<&str>| RefreshResult::Ended {
            outcome: "ok".into(),
            until_ms: None,
            detail: None,
            windows,
            collector: collector.map(str::to_string),
        };
        assert_eq!(
            refresh_phrase(Some(&account), &ok(0, None), 0),
            "refreshed from the provider API (no subscription windows)"
        );
        assert_eq!(
            refresh_phrase(Some(&account), &ok(0, Some("browser_page")), 0),
            "refreshed from the provider's usage page in the account's browser profile \
             (no subscription windows)"
        );
        assert_eq!(
            refresh_phrase(Some(&account), &ok(4, None), 0),
            "refreshed from the provider API (4 windows)"
        );
    }

    /// Milestone AL25: a probe's refresh, and each of its refusals, in plain
    /// words; a setup token answered `no_collector` names the missing probe
    /// and the OAuth alternative.
    #[test]
    #[serial_test::parallel(env)]
    fn test_a_probe_refresh_and_its_refusals_are_named() {
        let account = bare("claude", "setup-a", "anthropic");
        let ended = |outcome: &str, detail: Option<&str>, until_ms, collector: Option<&str>| {
            RefreshResult::Ended {
                outcome: outcome.into(),
                until_ms,
                detail: detail.map(str::to_string),
                windows: 2,
                collector: collector.map(str::to_string),
            }
        };
        assert_eq!(
            refresh_phrase(
                Some(&account),
                &ended("ok", None, None, Some("anthropic.unified_probe")),
                0
            ),
            "refreshed by a one-token probe of the Messages API (2 windows)"
        );
        let excluded = refresh_phrase(
            Some(&account),
            &ended("no_collector", Some("probe_excluded"), None, None),
            0,
        );
        assert!(
            excluded.contains("probes are turned off for this account")
                && excluded.contains("probe.exclude-accounts"),
            "{excluded}"
        );
        let throttled = refresh_phrase(
            Some(&account),
            &ended(
                "backoff",
                Some("probe_min_interval"),
                Some(NOW + 60_000),
                None,
            ),
            NOW,
        );
        assert!(
            throttled.starts_with("not refreshed: probed recently; next probe allowed at "),
            "{throttled}"
        );
        let unhealthy = refresh_phrase(
            Some(&account),
            &ended(
                "credential_unavailable",
                Some("credential_unhealthy"),
                None,
                None,
            ),
            0,
        );
        assert!(unhealthy.contains("ah credentials verify"), "{unhealthy}");
    }

    /// Milestone AL25: an account whose refresh is in flight shows its stored
    /// age and `· refreshing…` (also before its first reading), and the
    /// single-account view a `Refreshing` line with the start, the trigger
    /// and the collector; without a refresh nothing is added.
    #[test]
    #[serial_test::parallel(env)]
    fn test_a_refresh_in_flight_is_marked_after_the_age() {
        let refreshing = ah_rest_api_contract::AccountRefreshing {
            started_at_ms: NOW - 12_000,
            collector: Some("anthropic.oauth_usage".into()),
            trigger: "stale".into(),
            device_id: None,
        };
        let mut stale = account(vec![window("rolling_5h", "", "stale")]);
        let plain = age_cell(&stale, NOW);
        assert!(!plain.contains("refreshing"), "{plain}");
        stale.refreshing = Some(refreshing.clone());
        let marked = age_cell(&stale, NOW);
        assert_eq!(marked, format!("{plain} · refreshing…"));
        assert!(marked.contains("(stale)"), "{marked}");
        let mut empty = bare("claude", "fresh-b", "anthropic");
        empty.no_limit_source = false;
        empty.refreshing = Some(refreshing.clone());
        assert!(age_cell(&empty, NOW).ends_with(" · refreshing…"));
        let list = AccountLimitsList {
            now_ms: NOW,
            accounts: vec![stale],
            sync_status: None,
            view: None,
        };
        let view = render_details(&list, &HeldCells::default(), false);
        assert!(
            view.contains("Refreshing")
                && view.contains("since 12s (stale, anthropic.oauth_usage)"),
            "{view}"
        );
    }

    fn facts(kind: Option<&str>) -> AccountCredentialFacts {
        AccountCredentialFacts {
            device_id: "dev-invented".into(),
            signed_in: "signed_in".into(),
            credential_kind: kind.map(str::to_string),
            access_expires_at_ms: None,
            refresh_expires_at_ms: None,
            issued_token_expires_at_ms: None,
            session_expires_at_ms: None,
            plan_tier: None,
            last_verified_at_ms: None,
            last_verify_result: None,
            refresh_urgency: None,
            factors: Vec::new(),
            observed_at_ms: NOW,
            source: "credential_metadata".into(),
        }
    }

    fn factor(kind: &str, label: &str) -> AccountCredentialFactor {
        AccountCredentialFactor {
            kind: kind.into(),
            label: label.into(),
            // 2026-09-01 00:00 UTC.
            enrolled_at: 1_788_220_800_000,
        }
    }

    /// The CREDENTIAL badge of an account of `agent` holding `facts`.
    fn badge(agent: &str, facts: &AccountCredentialFacts) -> String {
        let summary = AccountCredentialSummary::of(agent, std::slice::from_ref(facts));
        credential_cell(&summary, Some(facts), NOW)
    }

    #[test]
    #[serial_test::parallel(env)]
    fn durations_use_their_two_largest_units() {
        assert_eq!(short_duration(0), "<1m");
        assert_eq!(short_duration(59_999), "<1m");
        assert_eq!(short_duration(22 * MINUTE), "22m");
        assert_eq!(short_duration(HOUR + 12 * MINUTE), "1h12m");
        assert_eq!(short_duration(2 * HOUR), "2h");
        assert_eq!(short_duration(3 * DAY + 4 * HOUR + 5 * MINUTE), "3d4h");
        assert_eq!(short_duration(9 * DAY), "9d");
    }

    /// The credential badges round down to their largest unit (operator note
    /// 1: "355d", not "355d15h").
    #[test]
    #[serial_test::parallel(env)]
    fn credential_durations_round_down_to_one_unit() {
        assert_eq!(one_unit_duration(-5), "<1m");
        assert_eq!(one_unit_duration(0), "<1m");
        assert_eq!(one_unit_duration(59_999), "<1m");
        assert_eq!(one_unit_duration(MINUTE), "1m");
        assert_eq!(one_unit_duration(59 * MINUTE + 59_999), "59m");
        assert_eq!(one_unit_duration(HOUR), "1h");
        assert_eq!(one_unit_duration(6 * HOUR + 59 * MINUTE), "6h");
        assert_eq!(one_unit_duration(23 * HOUR + 59 * MINUTE), "23h");
        assert_eq!(one_unit_duration(DAY), "1d");
        assert_eq!(one_unit_duration(355 * DAY + 15 * HOUR), "355d");
    }

    /// An expiry more than a year ahead is not counted down: `>1y`, and an
    /// OAuth access token (which lives hours) that far ahead is called
    /// implausible rather than shown as "26733d left" (a placeholder or a
    /// timestamp in the wrong unit). The single-account view still prints
    /// the stored time, so the odd value can be inspected.
    #[test]
    #[serial_test::parallel(env)]
    fn expiries_beyond_a_year_are_not_counted_down() {
        assert_eq!(badge_duration(365 * DAY), "365d");
        assert_eq!(badge_duration(365 * DAY + 1), ">1y");

        // 2100-01-01 00:00 UTC, the far-future expiry of a fixture.
        const YEAR_2100_MS: i64 = 4_102_444_800_000;
        let mut oauth = facts(Some("rotating-token"));
        oauth.access_expires_at_ms = Some(YEAR_2100_MS);
        assert_eq!(badge("claude", &oauth), "OAuth access · expiry implausible");
        oauth.access_expires_at_ms = Some(NOW + 365 * DAY);
        assert_eq!(badge("claude", &oauth), "OAuth access · 365d left");
        // An epoch-milliseconds expiry read as seconds lands ~50,000 years
        // ahead: implausible, never a countdown.
        oauth.access_expires_at_ms = Some((NOW + 6 * HOUR).saturating_mul(1000));
        assert_eq!(badge("claude", &oauth), "OAuth access · expiry implausible");

        // Long-lived kinds may legitimately last longer: `>1y left`.
        let mut issued = facts(Some("long-lived-issued-token"));
        issued.issued_token_expires_at_ms = Some(NOW + 2 * 365 * DAY);
        assert_eq!(badge("copilot", &issued), "issued token · >1y left");
        let mut session = facts(Some("browser-session"));
        session.session_expires_at_ms = Some(NOW + 399 * DAY);
        assert_eq!(badge("grok", &session), "session · >1y left");

        // The single-account view prints the stored time either way.
        assert_eq!(
            expiry_phrase("access", YEAR_2100_MS, NOW),
            "implausible: 2100-01-01 00:00 UTC (over a year ahead)"
        );
        assert_eq!(
            expiry_phrase("token", YEAR_2100_MS, NOW),
            "in >1y (2100-01-01 00:00 UTC)"
        );
        assert_eq!(
            expiry_phrase("access", NOW + 6 * HOUR, NOW),
            "in 6h (2027-01-15 14:00 UTC)"
        );
    }

    /// A Claude Code OAuth login as `~/.claude/.credentials.json` stores it
    /// (`claudeAiOauth.expiresAt` in epoch milliseconds, a few hours ahead),
    /// through AL6's real fact derivation: "OAuth access · 6h left".
    #[test]
    #[serial_test::parallel(env)]
    fn a_realistic_claude_oauth_login_shows_hours_left() {
        use ah_credentials::account_limits::facts::StoredCredentialMetadata;
        let expires_at_ms = NOW + 6 * HOUR + 30 * MINUTE;
        let payload = serde_json::json!({ "claudeAiOauth": {
            "accessToken": "invented-access",
            "refreshToken": "invented-refresh",
            "expiresAt": expires_at_ms,
            "scopes": ["user:inference"],
            "subscriptionType": "max"
        }});
        let stored = StoredCredentialMetadata::from_payload(
            ah_domain_types::AgentSoftware::Claude,
            &payload,
        );
        let mut oauth = facts(Some("rotating-token"));
        oauth.access_expires_at_ms = stored.access_expires_at.map(|at| at.timestamp_millis());
        assert_eq!(
            oauth.access_expires_at_ms,
            Some(expires_at_ms),
            "milliseconds"
        );
        assert_eq!(badge("claude", &oauth), "OAuth access · 6h left");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_row_shows_windows_availability_and_age_as_the_spec_draws_them() {
        let mut held = window("weekly", "", "held");
        held.used_percent = Some(100.0);
        held.status = "limited".into();
        held.reset_at_ms = Some(NOW + 22 * MINUTE);
        let mut account = account(vec![window("rolling_5h", "", "fresh"), held]);
        account.availability = AccountAvailability {
            state: "at".into(),
            available_at_ms: Some(NOW + 22 * MINUTE),
            reason: None,
            stale: false,
        };
        assert_eq!(
            AccountCells::of(&account, NOW),
            AccountCells {
                account: "claude:work-a".into(),
                plan: "max".into(),
                five_hour: "72% ↺1h12m".into(),
                weekly: "100% ↺22m".into(),
                other: "-".into(),
                available: "in 22m".into(),
                credential: "-".into(),
                soft_hard: None,
                age: "3m proxy".into(),
            }
        );
    }

    /// AL51 (Open Question 23, Option B): a rolled-over 5-hour window's cell
    /// is its reset time only, `reset at 14:05` (here in UTC+7: the reset
    /// at 07:05 UTC), with no `0%`; the account is still available now; the
    /// detail names the reset with no share; and `--json` still serves the
    /// window's presumed 0 and `unknown`.
    #[test]
    #[serial_test::parallel(env)]
    fn test_al51_credentials_status_prints_a_rolled_over_window_as_its_reset_time() {
        // NOW is 2027-01-15T08:00Z; the window reset at 07:05Z, read at 06:00Z.
        let mut rolled = window("rolling_5h", "", "rolled_over");
        rolled.reset_at_ms = Some(NOW - 55 * MINUTE);
        rolled.observed_at_ms = NOW - 2 * HOUR;
        rolled.used_percent = Some(0.0);
        rolled.status = "unknown".into();
        let mut weekly = window("weekly", "", "fresh");
        weekly.used_percent = Some(41.0);
        weekly.reset_at_ms = Some(NOW + 3 * DAY);
        let account = account(vec![rolled.clone(), weekly]);
        let zone = chrono::FixedOffset::east_opt(7 * 3600).expect("UTC+7");
        let clock = |at: i64, now: i64| dense::friendly_clock(at, now, &zone);
        let cells = AccountCells::of_in(&account, NOW, &clock);
        assert_eq!(cells.five_hour, "reset at 14:05");
        assert!(!cells.five_hour.contains('%'), "{}", cells.five_hour);
        assert_eq!(cells.weekly, "41% ↺3d");
        assert_eq!(
            cells.available, "now",
            "the presumed reset is still available"
        );
        // The same window served fresh before its reset rolls over here.
        let mut served_fresh = rolled.clone();
        served_fresh.freshness = "fresh".into();
        served_fresh.used_percent = Some(85.0);
        served_fresh.status = "warning".into();
        assert_eq!(window_cell_in(&served_fresh, NOW, &clock), "reset at 14:05");
        assert_eq!(window_cell_in(&served_fresh, NOW - HOUR, &clock), "85% ↺5m");
        // The table and the detail in the local zone: no share, no `0%`.
        let list = AccountLimitsList {
            now_ms: NOW,
            accounts: vec![account.clone()],
            sync_status: None,
            view: None,
        };
        let table = render_table(&list, false);
        let row = table.lines().find(|line| line.contains("claude:work-a")).expect("the row");
        assert!(row.contains("reset at "), "{row}");
        assert!(!row.contains("0%"), "{row}");
        let detail = render_details(&list, &HeldCells::default(), false);
        let line = detail
            .lines()
            .find(|line| line.trim_start().starts_with("5h"))
            .expect("the 5h line");
        assert!(line.contains(" — not observed since"), "{line}");
        assert!(!line.contains('%'), "{line}");
        // --json: the REST list shape, unchanged.
        let json = serde_json::to_value(&list).expect("json");
        let served = &json["accounts"][0]["windows"][0];
        assert_eq!(served["used_percent"], serde_json::json!(0.0));
        assert_eq!(served["status"], "unknown");
        assert_eq!(served["freshness"], "rolled_over");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn other_windows_credits_and_no_limit_source() {
        let mut opus = window("weekly", "opus", "fresh");
        opus.used_percent = Some(88.0);
        assert_eq!(
            other_cell(&account(vec![opus.clone()]), NOW),
            "opus 88% ↺1h12m"
        );

        let mut credits = window("credits", "", "fresh");
        credits.limit_value = Some(50.0);
        credits.reset_at_ms = None;
        credits.used_percent = None;
        credits.unit = Some("credits".into());
        assert_eq!(
            other_cell(&account(vec![credits.clone()]), NOW),
            "credits 50.00"
        );
        // A stray percentage on a credits window is not drawn as a meter.
        credits.used_percent = Some(72.0);
        assert_eq!(
            other_cell(&account(vec![credits.clone()]), NOW),
            "credits 50.00"
        );
        assert_eq!(window_cell(&credits, NOW), "credits 50.00");
        credits.unit = Some("usd".into());
        credits.limit_value = Some(12.5);
        assert_eq!(credits_cell(&credits), "credits 12.50 usd");
        credits.limit_value = None;
        credits.label = Some("unlimited".into());
        assert_eq!(credits_cell(&credits), "credits unlimited");
        credits.label = None;
        assert_eq!(credits_cell(&credits), "credits ?");

        let mut second = window("daily", "flash", "fresh");
        second.used_percent = Some(35.0);
        assert_eq!(
            other_cell(&account(vec![opus, second]), NOW),
            "2 windows ≤88%"
        );

        let mut none = account(Vec::new());
        none.no_limit_source = true;
        assert_eq!(other_cell(&none, NOW), "no limit source");
    }

    /// AL27: a Codex account's banked resets read `resets: 3 banked` in the
    /// OTHER column, beside its credits balance and never counted as one of
    /// its windows; 0 is shown, a stale count says so, and an account with
    /// no banked-reset row has no note. The details name the row "banked
    /// resets", the served `reset_credits` is kept in `--json`, and a
    /// `window_updated` of the row moves the field with it.
    #[test]
    #[serial_test::parallel(env)]
    fn test_al27_banked_resets_show_in_other_and_the_details() {
        let banked = |count: f64, freshness: &str| {
            let mut row = window(
                "credits",
                ah_rest_api_contract::RESET_CREDITS_SCOPE,
                freshness,
            );
            row.used_percent = None;
            row.reset_at_ms = None;
            row.limit_value = Some(count);
            row.unit = Some("resets".into());
            row.source = "proxy_body".into();
            row
        };
        let mut credits = window("credits", "", "fresh");
        credits.used_percent = None;
        credits.reset_at_ms = None;
        credits.limit_value = Some(12.5);
        credits.unit = Some("credits".into());
        let codex = |windows: Vec<AccountLimitWindow>| {
            let mut account = account(windows);
            account.account_id = "codex:work-b".into();
            account.agent = "codex".into();
            account.limit_provider = "openai-chatgpt".into();
            account.reset_credits =
                AccountResetCredits::of(&account.limit_provider, &account.windows);
            account
        };

        let both = codex(vec![
            window("rolling_5h", "", "fresh"),
            credits.clone(),
            banked(3.0, "fresh"),
        ]);
        assert_eq!(other_cell(&both, NOW), "credits 12.50 · resets: 3 banked");
        assert_eq!(
            other_cell(&codex(vec![banked(0.0, "fresh")]), NOW),
            "resets: 0 banked"
        );
        assert_eq!(
            other_cell(&codex(vec![banked(2.0, "stale")]), NOW),
            "resets: 2 banked (stale)"
        );
        // From a server that predates the field, the rule runs here.
        let mut old_server = codex(vec![banked(1.0, "fresh")]);
        old_server.reset_credits = None;
        assert_eq!(other_cell(&old_server, NOW), "resets: 1 banked");
        // Claude, the same field in its own words (U: unconfirmed mapping).
        let claude = |row: AccountLimitWindow| {
            let mut account = account(vec![window("rolling_5h", "", "fresh"), row]);
            account.reset_credits =
                AccountResetCredits::of(&account.limit_provider, &account.windows);
            account
        };
        let mut usable = banked(1.0, "fresh");
        usable.label = Some("five_hour".into());
        assert_eq!(
            other_cell(&claude(usable.clone()), NOW),
            "resets: 1 available"
        );
        let mut later = banked(0.0, "fresh");
        later.reset_at_ms = Some(NOW + 2 * HOUR);
        let later_cell = other_cell(&claude(later.clone()), NOW);
        assert!(later_cell.starts_with("resets: next: "), "{later_cell}");
        assert!(!later_cell.contains("passed"), "{later_cell}");
        later.reset_at_ms = Some(NOW - MINUTE);
        later.freshness = "rolled_over".into();
        assert!(
            other_cell(&claude(later), NOW).ends_with("(passed; not observed since)"),
            "a passed next-available time is presumed, not shown as ahead"
        );
        let details = render_details(
            &AccountLimitsList {
                now_ms: NOW,
                accounts: vec![claude(usable)],
                sync_status: None,
                view: None,
            },
            &HeldCells::default(),
            false,
        );
        assert!(
            details.contains("1 available  (proxy") && details.contains(", unconfirmed)"),
            "{details}"
        );

        // Negative control: no banked-reset row, no note.
        let plain = codex(vec![credits.clone()]);
        assert_eq!(other_cell(&plain, NOW), "credits 12.50");
        assert!(
            !render_table(
                &AccountLimitsList {
                    now_ms: NOW,
                    accounts: vec![plain],
                    sync_status: None,
                    view: None,
                },
                false
            )
            .contains("resets:")
        );

        let list = AccountLimitsList {
            now_ms: NOW,
            accounts: vec![both.clone()],
            sync_status: None,
            view: None,
        };
        assert!(render_table(&list, false).contains("resets: 3 banked"));
        let details = render_details(&list, &HeldCells::default(), false);
        assert!(
            details.contains("banked resets") && details.contains("3 banked  (proxy"),
            "{details}"
        );
        let json = serde_json::to_value(&list).expect("json");
        assert_eq!(json["accounts"][0]["reset_credits"]["available_count"], 3);

        let mut watched = list;
        let update = AccountLimitWindowUpdated {
            account_id: "codex:work-b".into(),
            window: banked(2.0, "fresh"),
            availability: both.availability.clone(),
            five_hour_limit: None,
            now_ms: NOW + MINUTE,
        };
        assert!(apply_window_update(&mut watched, &update));
        assert_eq!(
            watched.accounts[0].reset_credits.as_ref().map(|banked| banked.available_count),
            Some(2)
        );
        assert_eq!(
            other_cell(&watched.accounts[0], NOW),
            "credits 12.50 · resets: 2 banked"
        );
    }

    /// The badge names the agent credential's kind and phrases its expiry
    /// plainly (operator notes 1 and 2), for every kind the registry knows.
    #[test]
    #[serial_test::parallel(env)]
    fn the_credential_badge_names_the_kind_and_its_expiry() {
        // A Claude setup token: the issued token's expiry, one unit.
        let mut setup = facts(Some("long-lived-issued-token"));
        setup.issued_token_expires_at_ms = Some(NOW + 355 * DAY + 15 * HOUR);
        assert_eq!(badge("claude", &setup), "setup token · 355d left");
        // Another agent's long-lived token.
        assert_eq!(badge("cursor", &setup), "issued token · 355d left");
        // Expired: the kind, then "expired", ahead of the signed-out state
        // the expiry also causes.
        setup.issued_token_expires_at_ms = Some(NOW - MINUTE);
        setup.signed_in = "signed_out".into();
        assert_eq!(badge("claude", &setup), "setup token · expired");

        // OAuth: the access token while it is valid, whether or not the
        // refresh token's expiry is stated.
        let mut oauth = facts(Some("rotating-token"));
        oauth.access_expires_at_ms = Some(NOW + 6 * HOUR + 12 * MINUTE);
        assert_eq!(badge("codex", &oauth), "OAuth access · 6h left");
        oauth.refresh_expires_at_ms = Some(NOW + 30 * DAY + HOUR);
        assert_eq!(badge("codex", &oauth), "OAuth access · 6h left");
        // The access token expired: the agent renews it with the refresh
        // token, whose stated expiry is what matters now.
        oauth.access_expires_at_ms = Some(NOW - HOUR);
        assert_eq!(badge("codex", &oauth), "OAuth refresh · 30d left");
        oauth.refresh_expires_at_ms = Some(NOW - MINUTE);
        assert_eq!(badge("codex", &oauth), "OAuth refresh · expired");
        // No refresh expiry stated.
        oauth.refresh_expires_at_ms = None;
        assert_eq!(badge("codex", &oauth), "OAuth · refresh not stated");
        oauth.access_expires_at_ms = None;
        assert_eq!(badge("codex", &oauth), "OAuth · refresh not stated");

        // A Google OAuth login (reusable refresh token).
        let mut google = facts(Some("long-lived-issued-token"));
        google.access_expires_at_ms = Some(NOW + 45 * MINUTE);
        assert_eq!(badge("agy", &google), "OAuth access · 45m left");
        google.access_expires_at_ms = Some(NOW - MINUTE);
        assert_eq!(badge("agy", &google), "OAuth · refresh not stated");

        // A browser session.
        let mut session = facts(Some("browser-session"));
        session.session_expires_at_ms = Some(NOW + 9 * DAY + 23 * HOUR);
        assert_eq!(badge("grok", &session), "session · 9d left");
        session.session_expires_at_ms = Some(NOW);
        assert_eq!(badge("grok", &session), "session · expired");
        session.session_expires_at_ms = None;
        assert_eq!(badge("grok", &session), "session");

        // An API key states no expiry, unless the registry records one.
        let mut key = facts(Some("static-key"));
        assert_eq!(badge("claude", &key), "API key · no expiry");
        key.issued_token_expires_at_ms = Some(NOW + 80 * DAY);
        assert_eq!(badge("claude", &key), "API key · 80d left");

        // The signed-in state never replaces the badge (AL-INVALID-FIX):
        // AVAILABLE and the single-account view show it.
        let mut refused = facts(Some("long-lived-issued-token"));
        refused.issued_token_expires_at_ms = Some(NOW + 352 * DAY + HOUR);
        refused.signed_in = "invalid".into();
        assert_eq!(badge("claude", &refused), "setup token · 352d left");
        refused.signed_in = "signed_out".into();
        assert_eq!(badge("claude", &refused), "setup token · 352d left");
        let mut key_refused = facts(Some("static-key"));
        key_refused.signed_in = "invalid".into();
        assert_eq!(badge("claude", &key_refused), "API key · no expiry");

        // No kind: the expiry's own name.
        let mut unknown = facts(None);
        unknown.access_expires_at_ms = Some(NOW + 2 * HOUR);
        assert_eq!(badge("claude", &unknown), "access · 2h left");
        unknown.access_expires_at_ms = None;
        assert_eq!(badge("claude", &unknown), "-");
        assert_eq!(
            credential_cell(&AccountCredentialSummary::of("claude", &[]), None, NOW),
            "-"
        );
    }

    /// The SESSION · 2FA badge: the browser session's expiry and the enrolled
    /// factor kinds; nothing when the account has neither.
    #[test]
    #[serial_test::parallel(env)]
    fn the_soft_hard_badge_summarizes_the_session_and_the_factors() {
        let cell = |facts: &AccountCredentialFacts| {
            soft_hard_cell(
                &AccountCredentialSummary::of("claude", std::slice::from_ref(facts)),
                NOW,
            )
        };
        let mut both = facts(Some("long-lived-issued-token"));
        both.session_expires_at_ms = Some(NOW + 9 * DAY + 4 * HOUR);
        both.factors = vec![factor("passkey", "desk"), factor("totp", "phone")];
        assert_eq!(cell(&both).as_deref(), Some("9d · TOTP+passkey"));
        both.factors.push(factor("imap-app-password", "imap-app-password"));
        assert_eq!(cell(&both).as_deref(), Some("9d · TOTP+passkey+email"));
        both.session_expires_at_ms = Some(NOW - 1);
        assert_eq!(cell(&both).as_deref(), Some("expired · TOTP+passkey+email"));
        // A cookie past the countdown horizon is not counted in days.
        both.session_expires_at_ms = Some(NOW + 2 * 365 * DAY);
        assert_eq!(cell(&both).as_deref(), Some(">1y · TOTP+passkey+email"));

        let mut hard_only = facts(Some("rotating-token"));
        hard_only.factors = vec![factor("totp", "phone")];
        assert_eq!(cell(&hard_only).as_deref(), Some("none · TOTP"));

        let mut soft_only = facts(Some("browser-session"));
        assert_eq!(cell(&soft_only).as_deref(), Some("no expiry · none"));
        soft_only.session_expires_at_ms = Some(NOW + 3 * HOUR);
        assert_eq!(cell(&soft_only).as_deref(), Some("3h · none"));

        assert_eq!(cell(&facts(Some("rotating-token"))), None);
    }

    /// "No data yet" (a readable source, nothing observed) is not
    /// "unknown"/"no limit source" (no readable source), and only the first
    /// gets the footer (operator note 3).
    #[test]
    #[serial_test::parallel(env)]
    fn no_data_yet_is_distinct_from_no_limit_source() {
        let waiting = bare("claude", "fresh", "anthropic");
        let cells = AccountCells::of(&waiting, NOW);
        assert_eq!(
            (
                cells.five_hour.as_str(),
                cells.weekly.as_str(),
                cells.other.as_str(),
                cells.available.as_str(),
                cells.age.as_str()
            ),
            ("—", "—", "—", "no data yet", "—")
        );
        let table = render_table(
            &AccountLimitsList {
                now_ms: NOW,
                accounts: vec![waiting.clone()],
                sync_status: None,
                view: None,
            },
            false,
        );
        assert!(table.ends_with(&format!("{NO_DATA_FOOTER}\n")), "{table}");
        assert!(!table.contains("unknown"), "{table}");

        let mut sourceless = bare("gemini", "key", "google-api");
        sourceless.no_limit_source = true;
        let cells = AccountCells::of(&sourceless, NOW);
        assert_eq!(
            (
                cells.five_hour.as_str(),
                cells.weekly.as_str(),
                cells.other.as_str(),
                cells.available.as_str(),
                cells.age.as_str()
            ),
            ("-", "-", "no limit source", "unknown", "-")
        );
        let table = render_table(
            &AccountLimitsList {
                now_ms: NOW,
                accounts: vec![sourceless],
                sync_status: None,
                view: None,
            },
            false,
        );
        assert!(!table.contains(NO_DATA_FOOTER), "{table}");
        assert!(!table.contains('—'), "{table}");

        // A signed-out account with nothing observed says signed out.
        let mut signed_out = waiting;
        signed_out.availability.reason = Some("signed_out".into());
        assert_eq!(AccountCells::of(&signed_out, NOW).available, "signed out");
    }

    /// The limit provider is shown only when the agent does not imply it.
    #[test]
    #[serial_test::parallel(env)]
    fn the_account_cell_names_a_provider_only_when_it_differs_from_the_agents() {
        assert_eq!(
            account_cell(&bare("claude", "work-a", "anthropic")),
            "claude:work-a"
        );
        assert_eq!(
            account_cell(&bare("codex", "team-1", "openai-chatgpt")),
            "codex:team-1"
        );
        assert_eq!(
            account_cell(&bare("agy", "alt", "google-code-assist")),
            "agy:alt"
        );
        assert_eq!(
            account_cell(&bare("claude", "ci-key", "anthropic-api")),
            "claude:ci-key (anthropic-api)"
        );
        assert_eq!(
            account_cell(&bare("gemini", "key", "google-api")),
            "gemini:key (google-api)"
        );
        // An agent with no known provider, or one this version cannot parse.
        assert_eq!(account_cell(&bare("amp", "main", "unknown")), "amp:main");
        assert_eq!(
            account_cell(&bare("future-agent", "x", "unknown")),
            "future-agent:x"
        );
    }

    /// PLAN is printed only when some account has a plan tier, and SESSION · 2FA
    /// only when some account has a session or a factor (operator notes 2
    /// and 4); PROVIDER is never a column (note 1).
    #[test]
    #[serial_test::parallel(env)]
    fn optional_columns_appear_only_when_some_row_has_a_value() {
        let header = |accounts: Vec<AccountLimits>| {
            let table = render_table(
                &AccountLimitsList {
                    now_ms: NOW,
                    accounts,
                    sync_status: None,
                    view: None,
                },
                false,
            );
            table
                .lines()
                .next()
                .expect("header")
                .split_whitespace()
                .map(str::to_string)
                .collect::<Vec<_>>()
        };
        let without = header(vec![
            bare("claude", "a", "anthropic"),
            bare("codex", "b", "openai-chatgpt"),
        ]);
        assert_eq!(
            without,
            [
                "ACCOUNT",
                "5H",
                "WEEKLY",
                "OTHER",
                "AVAILABLE",
                "CREDENTIAL",
                "AGE"
            ]
        );
        let mut planned = bare("codex", "b", "openai-chatgpt");
        planned.plan_tier = Some("plus".into());
        let mut factored = bare("claude", "a", "anthropic");
        let mut with_factor = facts(Some("rotating-token"));
        with_factor.factors = vec![factor("totp", "phone")];
        factored.credentials = vec![with_factor];
        assert_eq!(
            header(vec![factored, planned]),
            [
                "ACCOUNT",
                "PLAN",
                "5H",
                "WEEKLY",
                "OTHER",
                "AVAILABLE",
                "CREDENTIAL",
                "SESSION",
                "·",
                "2FA",
                "AGE"
            ]
        );
    }

    /// The fixture of the table golden and the spec's sample: one account of
    /// each credential kind, invented.
    fn sample_list() -> AccountLimitsList {
        let mut work_a = account(vec![
            window("rolling_5h", "", "fresh"),
            AccountLimitWindow {
                used_percent: Some(41.0),
                reset_at_ms: Some(NOW + 3 * DAY + 4 * HOUR),
                ..window("weekly", "", "fresh")
            },
        ]);
        let mut setup = facts(Some("long-lived-issued-token"));
        setup.device_id = "dev-laptop".into();
        setup.issued_token_expires_at_ms = Some(NOW + 355 * DAY + 15 * HOUR);
        setup.session_expires_at_ms = Some(NOW + 9 * DAY + 2 * HOUR);
        setup.plan_tier = Some("max".into());
        setup.last_verified_at_ms = Some(NOW - 2 * HOUR);
        setup.last_verify_result = Some("success".into());
        setup.refresh_urgency = Some("none".into());
        setup.factors = vec![factor("passkey", "desk-key"), factor("totp", "phone")];
        work_a.credentials = vec![setup];

        let mut team = account(vec![
            AccountLimitWindow {
                used_percent: Some(12.0),
                reset_at_ms: Some(NOW + 4 * HOUR + 40 * MINUTE),
                source: "provider_api".into(),
                observed_at_ms: NOW - 28 * MINUTE,
                ..window("rolling_5h", "", "fresh")
            },
            AccountLimitWindow {
                used_percent: Some(97.0),
                reset_at_ms: Some(NOW + 18 * HOUR),
                source: "provider_api".into(),
                observed_at_ms: NOW - 28 * MINUTE,
                ..window("weekly", "", "fresh")
            },
        ]);
        team.account_id = "codex:team-1".into();
        team.agent = "codex".into();
        team.name = "team-1".into();
        team.limit_provider = "openai-chatgpt".into();
        team.plan_tier = None;
        let mut oauth = facts(Some("rotating-token"));
        oauth.access_expires_at_ms = Some(NOW + 6 * HOUR + 20 * MINUTE);
        team.credentials = vec![oauth];

        let mut fresh = bare("claude", "fresh-b", "anthropic");
        let mut fresh_setup = facts(Some("long-lived-issued-token"));
        fresh_setup.issued_token_expires_at_ms = Some(NOW + 364 * DAY);
        fresh_setup.factors = vec![factor("totp", "phone")];
        fresh.credentials = vec![fresh_setup];

        let mut ci = bare("claude", "ci-key", "anthropic-api");
        ci.credentials = vec![facts(Some("static-key"))];

        let mut grok = bare("grok", "web", "xai");
        let mut session = facts(Some("browser-session"));
        session.session_expires_at_ms = Some(NOW + 9 * DAY + 5 * HOUR);
        grok.credentials = vec![session];

        // An agent no source can read.
        let mut amp = bare("amp", "main", "unknown");
        amp.no_limit_source = true;

        AccountLimitsList {
            now_ms: NOW,
            accounts: vec![work_a, fresh, ci, team, grok, amp],
            sync_status: None,
            view: None,
        }
    }

    /// The whole table, as printed off a terminal: the AL4b columns, badges
    /// and footer, within 120 columns.
    #[test]
    #[serial_test::parallel(env)]
    fn the_table_matches_its_golden() {
        let table = render_table(&sample_list(), false);
        let expected = "\
ACCOUNT                        PLAN  5H          WEEKLY     OTHER            AVAILABLE    CREDENTIAL               SESSION · 2FA      AGE
claude:work-a                  max   72% ↺1h12m  41% ↺3d4h  -                now          setup token · 355d left  9d · TOTP+passkey  3m proxy
claude:fresh-b                 -     —           —          —                no data yet  setup token · 364d left  none · TOTP        —
claude:ci-key (anthropic-api)  -     —           —          —                no data yet  API key · no expiry      -                  —
codex:team-1                   -     12% ↺4h40m  97% ↺18h   -                now          OAuth access · 6h left   -                  28m api
grok:web                       -     —           —          —                no data yet  session · 9d left        9d · none          —
amp:main                       -     -           -          no limit source  unknown      -                        -                  -
— no data yet: run a prompt with the account to populate it, or `ah credentials status --refresh`
";
        assert_eq!(table, expected, "\n{table}");
    }

    /// The operator's common case fits 120 columns (operator note 2: "keep
    /// the table scannable at 100–120 cols"): setup tokens with no plan tier
    /// (so no PLAN column), OAuth logins, a session and factors, an "other"
    /// window, an account with no data yet, no inline provider and no stale
    /// reading. Each of those adds width; a terminal fits the table anyway.
    #[test]
    #[serial_test::parallel(env)]
    fn a_typical_table_fits_within_120_columns() {
        let mut list = sample_list();
        // Without the API-key account (inline provider) and the plan.
        list.accounts.retain(|account| account.account_id != "claude:ci-key");
        list.accounts.retain(|account| account.account_id != "amp:main");
        for account in &mut list.accounts {
            account.plan_tier = None;
        }
        let mut opus = window("weekly", "opus", "fresh");
        opus.used_percent = Some(88.0);
        opus.reset_at_ms = Some(NOW + 3 * DAY + 4 * HOUR);
        list.accounts[0].windows.push(opus);
        let table = render_table(&list, false);
        let header = table.lines().next().unwrap_or_default();
        assert!(
            header.contains(SOFT_HARD_HEADER) && !header.contains("PLAN"),
            "{header}"
        );
        for line in table.lines().filter(|line| !line.starts_with('—')) {
            let width = line.trim_end().chars().count();
            assert!(width <= 120, "{width} columns: {line}\n{table}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_table_prints_every_cell_whole_when_not_on_a_terminal() {
        let list = AccountLimitsList {
            now_ms: NOW,
            accounts: vec![account(vec![window("rolling_5h", "", "fresh")])],
            sync_status: None,
            view: None,
        };
        let table = render_table(&list, false);
        assert!(
            !table.contains('\x1b'),
            "no styling off a terminal: {table:?}"
        );
        assert!(!table.contains('…'), "nothing truncated: {table}");
        let header = table.lines().next().expect("header");
        for column in [
            "ACCOUNT",
            "PLAN",
            "5H",
            "WEEKLY",
            "OTHER",
            "AVAILABLE",
            "CREDENTIAL",
            "AGE",
        ] {
            assert!(header.contains(column), "{header}");
        }
        assert!(!header.contains("PROVIDER"), "{header}");
        assert_eq!(
            render_table(
                &AccountLimitsList {
                    now_ms: NOW,
                    accounts: Vec::new(),
                    sync_status: None,
                    view: None,
                },
                false
            ),
            "No accounts.\n"
        );
    }

    /// Milestone AL24 (spec § Collector health, "Variant recognition", rule
    /// 6): the single-account view prints each collector's last variant
    /// beside its outcome, `unknown` included; a collector that never parsed
    /// an answer shows its outcome alone.
    #[test]
    #[serial_test::parallel(env)]
    fn the_single_account_view_prints_each_collector_s_variant() {
        let collector = |name: &str, outcome: Option<&str>, variant: Option<&str>| {
            ah_rest_api_contract::AccountLimitCollector {
                collector: name.into(),
                last_outcome: outcome.map(str::to_string),
                last_success_at_ms: None,
                next_due_at_ms: None,
                backoff_until_ms: None,
                refused_requests: Vec::new(),
                last_variant: variant.map(str::to_string),
                last_exercise_outcome: None,
                last_exercise_at_ms: None,
                disagrees_with: None,
                device_id: None,
            }
        };
        let mut one = account(Vec::new());
        one.collectors = vec![
            collector("anthropic.oauth_usage", Some("ok"), Some("v1")),
            collector("browser_page", Some("drift"), Some("unknown")),
            collector("agent_screen", None, None),
        ];
        let list = AccountLimitsList {
            now_ms: NOW,
            accounts: vec![one],
            sync_status: None,
            view: None,
        };
        let view = render_view(&list, false, &HeldCells::default(), true);
        for line in [
            "  Collector anthropic.oauth_usage ok (variant v1)\n",
            "  Collector browser_page drift (variant unknown)\n",
            "  Collector agent_screen not run yet\n",
        ] {
            assert!(view.contains(line), "{line:?} in:\n{view}");
        }
    }

    /// The single-account view: the full breakdown of the agent credential,
    /// the soft session, the hard factors, the plan and its source, and the
    /// windows (operator note 2).
    #[test]
    #[serial_test::parallel(env)]
    fn the_single_account_view_breaks_the_credentials_down() {
        let list = sample_list();
        let one = AccountLimitsList {
            now_ms: NOW,
            accounts: vec![list.accounts[0].clone()],
            sync_status: None,
            view: None,
        };
        let view = render_view(&one, false, &HeldCells::default(), true);
        let expected = "\
claude:work-a
  Limit provider     anthropic
  Plan               max (from the stored credential or registry telemetry)
  Signed in          signed in
  Available          now
  Weekly reset       Mon 14:00 (in 3d4h)
  Unspent            59% of the weekly quota
  Agent credential   setup token · 355d left
    kind             setup token (long-lived-issued-token)
    device           dev-laptop
    access token     -
    refresh token    -
    issued token     in 355d15h (2028-01-05 23:00 UTC)
    last verified    2h ago (success)
    refresh urgency  none
  Soft credential    browser session, expires in 9d2h (2027-01-24 10:00 UTC), device dev-laptop
  Hard credentials   TOTP+passkey enrolled
    passkey          \"desk-key\", enrolled 2026-09-01
    TOTP             \"phone\", enrolled 2026-09-01
  Windows
    5h               72% ↺1h12m  (proxy, 3m ago)
    weekly           41% ↺3d4h  (proxy, 3m ago)
";
        assert_eq!(view, expected, "\n{view}");

        // An OAuth account without a stated refresh expiry, nothing observed.
        let mut fresh = bare("codex", "new", "openai-chatgpt");
        let mut oauth = facts(Some("rotating-token"));
        oauth.access_expires_at_ms = Some(NOW + 6 * HOUR);
        fresh.credentials = vec![oauth];
        let view = render_view(
            &AccountLimitsList {
                now_ms: NOW,
                accounts: vec![fresh],
                sync_status: None,
                view: None,
            },
            false,
            &HeldCells::default(),
            true,
        );
        assert!(
            view.contains("Plan               not reported yet\n"),
            "{view}"
        );
        assert!(
            view.contains("Agent credential   OAuth access · 6h left\n"),
            "{view}"
        );
        assert!(view.contains("refresh token    not stated\n"), "{view}");
        assert!(
            view.contains("Soft credential    no browser session\n"),
            "{view}"
        );
        assert!(
            view.contains("Hard credentials   none enrolled\n"),
            "{view}"
        );
        assert!(view.contains("Windows            no data yet\n"), "{view}");
        assert!(view.contains(NO_DATA_FOOTER), "{view}");

        // Several selected accounts (a shared name) each get a block; no
        // ACCOUNT argument keeps the table.
        let both = render_view(&list, false, &HeldCells::default(), true);
        assert!(both.contains("\nclaude:ci-key\n"), "{both}");
        assert!(both.contains("no limit source (the provider exposes no usage limits)"));
        assert_eq!(
            render_view(&list, false, &HeldCells::default(), false),
            render_table(&list, false)
        );
    }

    /// A held login's CREDENTIAL cell comes from the proxy host's registry
    /// (`specs/Remote-LLM-Proxy-Held-Logins.md` § Failure behaviour of held logins):
    /// `held, access ok …` while it is healthy, its failure state otherwise.
    #[test]
    #[serial_test::parallel(env)]
    fn held_logins_show_their_custody_state_in_the_credential_column() {
        let list = AccountLimitsList {
            now_ms: NOW,
            accounts: vec![account(vec![window("rolling_5h", "", "fresh")])],
            sync_status: None,
            view: None,
        };
        let id = list.accounts[0].account_id.clone();
        let mut held = HeldCells::default();
        held.cells.insert(id.clone(), HeldCell::Access(Some(NOW + HOUR)));
        let table = render_table_with(&list, false, &held);
        assert!(table.contains("held, access ok 1h"), "{table}");
        let view = render_view(&list, false, &held, true);
        assert!(
            view.contains("Agent credential   held, access ok 1h\n"),
            "{view}"
        );
        held.cells.insert(
            id.clone(),
            HeldCell::Label("held: needs login (reuse detected)".into()),
        );
        let table = render_table_with(&list, false, &held);
        assert!(
            table.contains("held: needs login (reuse detected)"),
            "{table}"
        );
        held.cells.insert(id, HeldCell::Access(Some(NOW - HOUR)));
        assert!(render_table_with(&list, false, &held).contains("held, access expired"));
        // Accounts this host does not hold keep the daemon's cell.
        assert_eq!(
            render_table_with(&list, false, &HeldCells::default()),
            render_table(&list, false)
        );
    }

    /// A `credentials_updated` event carries the server's summary; the
    /// table follows it, and an event without one (an older server) makes
    /// the renderer recompute it from the facts rather than keep a stale one.
    #[test]
    #[serial_test::parallel(env)]
    fn a_credentials_update_replaces_the_summary() {
        let mut list = AccountLimitsList {
            now_ms: NOW,
            accounts: vec![account(vec![window("rolling_5h", "", "fresh")])],
            sync_status: None,
            view: None,
        };
        let mut session = facts(Some("browser-session"));
        session.session_expires_at_ms = Some(NOW + 2 * DAY);
        list.accounts[0].credential_summary =
            Some(AccountCredentialSummary::of("claude", &[session]));
        let mut key = facts(Some("static-key"));
        key.factors = vec![factor("totp", "phone")];
        let update = AccountCredentialsUpdated {
            account_id: "claude:work-a".into(),
            signed_in: "signed_in".into(),
            plan_tier: None,
            subscription: None,
            availability: list.accounts[0].availability.clone(),
            credentials: vec![key.clone()],
            credential_summary: None,
            plan: None,
            now_ms: NOW,
        };
        assert!(apply_credentials_update(&mut list, &update));
        assert_eq!(list.accounts[0].credential_summary, None);
        let cells = AccountCells::of(&list.accounts[0], NOW);
        assert_eq!(cells.credential, "API key · no expiry");
        assert_eq!(cells.soft_hard.as_deref(), Some("none · TOTP"));
        let update = AccountCredentialsUpdated {
            credential_summary: Some(AccountCredentialSummary::of("claude", &[key])),
            ..update
        };
        assert!(apply_credentials_update(&mut list, &update));
        assert!(list.accounts[0].credential_summary.is_some());
    }

    /// A verified Ultra account with no 5-hour limit (milestone AL48), as a
    /// server serves it: its stale 5-hour row (93 %) still in `windows`, as a
    /// hub that predates AL48 would leave it, a weekly window, the usage
    /// API's evidence observed 12 minutes ago and the renamed plan.
    fn verified_ultra() -> AccountLimits {
        let mut stale = window("rolling_5h", "", "stale");
        stale.used_percent = Some(93.0);
        stale.observed_at_ms = NOW - 2 * MINUTE;
        let weekly = AccountLimitWindow {
            used_percent: Some(10.0),
            reset_at_ms: Some(NOW + 5 * DAY),
            window_seconds: Some(604_800),
            observed_at_ms: NOW - 12 * MINUTE,
            source: "provider_api".into(),
            ..window("weekly", "", "fresh")
        };
        let mut ultra = account(vec![stale, weekly]);
        ultra.plan_tier = Some("max_20x".into());
        ultra.five_hour_limit = Some(ah_rest_api_contract::AccountFiveHourLimit {
            state: "absent".into(),
            reason: None,
            verified: Some(true),
            evidence: Some(ah_rest_api_contract::AccountFiveHourEvidence {
                signal: "usage_api".into(),
                verdict: "absent".into(),
                source: "provider_api".into(),
                source_detail: Some("/api/oauth/usage".into()),
                observed_at_ms: NOW - 12 * MINUTE,
                device_id: "dev-invented".into(),
            }),
        });
        ultra.plan = Some(ah_rest_api_contract::AccountPlan {
            tier: "ultra".into(),
            label: Some("Ultra".into()),
            raw_tier: Some("max_20x".into()),
        });
        ultra
    }

    /// AL48: `ah credentials status` reads `no 5h cap` in 5H for an account
    /// with no 5-hour limit, never its superseded window's share, and the
    /// renamed plan in PLAN; the same rows served without `five_hour_limit`
    /// and `plan` (a server that predates AL48), or with signals that
    /// disagree, read exactly as before.
    #[test]
    #[serial_test::parallel(env)]
    fn test_al48_the_status_row_reads_no_5h_cap_and_the_renamed_plan() {
        let ultra = verified_ultra();
        let cells = AccountCells::of(&ultra, NOW);
        assert_eq!(cells.five_hour, "no 5h cap");
        assert_eq!(cells.plan, "Ultra");
        assert_eq!(cells.weekly, "10% ↺5d");

        let mut older = ultra.clone();
        older.five_hour_limit = None;
        older.plan = None;
        let cells = AccountCells::of(&older, NOW);
        assert_eq!(cells.five_hour, "93% ↺1h12m");
        assert_eq!(cells.plan, "max_20x");

        let mut disagree = ultra.clone();
        disagree.five_hour_limit = Some(ah_rest_api_contract::AccountFiveHourLimit {
            state: "unknown".into(),
            reason: Some("signals_disagree".into()),
            verified: None,
            evidence: None,
        });
        assert_eq!(AccountCells::of(&disagree, NOW).five_hour, "93% ↺1h12m");

        // A plan label without a stored plan tier still shows the column.
        let mut bare_ultra = bare("claude", "ultra-b", "anthropic");
        bare_ultra.plan = ultra.plan.clone();
        let list = AccountLimitsList {
            now_ms: NOW,
            accounts: vec![bare_ultra],
            sync_status: None,
            view: None,
        };
        let table = render_table(&list, false);
        let words: Vec<Vec<&str>> =
            table.lines().map(|line| line.split_whitespace().collect()).collect();
        assert_eq!(words[0][..2], ["ACCOUNT", "PLAN"], "\n{table}");
        assert_eq!(words[1][..2], ["claude:ultra-b", "Ultra"], "\n{table}");
    }

    /// AL48: the one-account detail (both `ah credentials status ACCOUNT`
    /// and `ah account-limits ACCOUNT`) says the 5-hour limit is absent with
    /// its evidence, lists no superseded window, paces on the weekly window,
    /// and says so when the signals disagree; an account read as before has
    /// no such line.
    #[test]
    #[serial_test::parallel(env)]
    fn test_al48_the_detail_names_the_absent_five_hour_limit_and_its_evidence() {
        let list = |account: AccountLimits| AccountLimitsList {
            now_ms: NOW,
            accounts: vec![account],
            sync_status: None,
            view: None,
        };
        let details = render_details(&list(verified_ultra()), &HeldCells::default(), true);
        assert!(
            details.contains("\n  Verified           no 5-hour limit (usage API, 12m ago)\n"),
            "{details}"
        );
        assert!(
            details.contains("\n  Plan               Ultra (max_20x)\n"),
            "{details}"
        );
        assert!(
            details.contains("\n  Pace               0.35× ideal pace (weekly)\n"),
            "{details}"
        );
        assert!(
            !details.contains("93%"),
            "the superseded window is listed:\n{details}"
        );
        assert!(
            details.contains("    weekly           10% ↺5d  (api, 12m ago)"),
            "{details}"
        );

        let mut disagree = verified_ultra();
        disagree.five_hour_limit = Some(ah_rest_api_contract::AccountFiveHourLimit {
            state: "unknown".into(),
            reason: Some("signals_disagree".into()),
            verified: None,
            evidence: None,
        });
        let details = render_details(&list(disagree), &HeldCells::default(), false);
        assert!(
            details.contains("\n  5-hour limit       signals disagree\n"),
            "{details}"
        );
        assert!(details.contains("93% ↺1h12m"), "{details}");

        let mut older = verified_ultra();
        older.five_hour_limit = None;
        older.plan = None;
        let details = render_details(&list(older), &HeldCells::default(), true);
        assert!(
            !details.contains("5-hour limit") && !details.contains("Verified"),
            "{details}"
        );
        assert!(
            details.contains("\n  Plan               max_20x\n"),
            "{details}"
        );
        assert!(details.contains("\n  5h pace "), "{details}");
    }

    /// AL48: a `window_updated` event carries the account's 5-hour limit
    /// and a `credentials_updated` event its plan. A `window_updated` from a
    /// server that predates AL48 keeps the 5-hour limit the account had; a
    /// `credentials_updated` replaces the plan with the event's, as it does
    /// `plan_tier`.
    #[test]
    #[serial_test::parallel(env)]
    fn test_al48_events_carry_the_five_hour_limit_and_the_plan() {
        let ultra = verified_ultra();
        let mut older = ultra.clone();
        older.five_hour_limit = None;
        older.plan = None;
        let mut list = AccountLimitsList {
            now_ms: NOW,
            accounts: vec![older],
            sync_status: None,
            view: None,
        };
        let mut update = AccountLimitWindowUpdated {
            account_id: "claude:work-a".into(),
            availability: ultra.availability.clone(),
            window: ultra.windows[1].clone(),
            five_hour_limit: ultra.five_hour_limit.clone(),
            now_ms: NOW + 1,
        };
        assert!(apply_window_update(&mut list, &update));
        assert_eq!(list.accounts[0].five_hour_limit, ultra.five_hour_limit);
        assert_eq!(
            AccountCells::of(&list.accounts[0], NOW).five_hour,
            "no 5h cap"
        );
        update.five_hour_limit = None;
        assert!(apply_window_update(&mut list, &update));
        assert_eq!(list.accounts[0].five_hour_limit, ultra.five_hour_limit);

        let mut credentials = AccountCredentialsUpdated {
            account_id: "claude:work-a".into(),
            signed_in: "signed_in".into(),
            plan_tier: Some("max_20x".into()),
            subscription: None,
            availability: ultra.availability.clone(),
            credentials: Vec::new(),
            credential_summary: None,
            plan: ultra.plan.clone(),
            now_ms: NOW + 2,
        };
        assert!(apply_credentials_update(&mut list, &credentials));
        assert_eq!(list.accounts[0].plan, ultra.plan);
        assert_eq!(AccountCells::of(&list.accounts[0], NOW).plan, "Ultra");
        // An event without a plan (a server that predates AL48) drops it,
        // as the WebUI does: a label never outlives its plan tier.
        credentials.plan = None;
        credentials.plan_tier = Some("max_5x".into());
        assert!(apply_credentials_update(&mut list, &credentials));
        assert_eq!(list.accounts[0].plan, None);
        assert_eq!(AccountCells::of(&list.accounts[0], NOW).plan, "max_5x");
    }

    /// The parser follows the WHATWG event-stream rules: CR, LF and CR LF end
    /// lines, chunks split anywhere (inside a UTF-8 sequence too), comments
    /// and unknown fields are ignored, multi-line data joins with LF, and an
    /// event with no data is not dispatched.
    #[test]
    #[serial_test::parallel(env)]
    fn the_sse_parser_reassembles_events_split_across_chunks() {
        let stream = ": keep-alive\r\n\r\nevent: snapshot\r\ndata: {\"a\":\r\ndata:\"é\"}\r\nid: 7\r\n\r\nevent: empty\n\nevent: window_updated\rdata: 1\r\r";
        let bytes = stream.as_bytes();
        for split in 0..bytes.len() {
            let mut parser = SseParser::default();
            let mut frames = parser.push(&bytes[..split]);
            frames.extend(parser.push(&bytes[split..]));
            assert_eq!(
                frames,
                vec![
                    SseFrame {
                        event: "snapshot".into(),
                        data: "{\"a\":\n\"é\"}".into(),
                    },
                    SseFrame {
                        event: "window_updated".into(),
                        data: "1".into(),
                    },
                ],
                "split at {split}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn updates_replace_the_window_and_availability_of_a_known_account() {
        let mut list = AccountLimitsList {
            now_ms: NOW,
            accounts: vec![account(vec![window("rolling_5h", "", "fresh")])],
            sync_status: None,
            view: None,
        };
        let mut changed = window("rolling_5h", "", "fresh");
        changed.used_percent = Some(90.0);
        let update = AccountLimitWindowUpdated {
            account_id: "claude:work-a".into(),
            availability: AccountAvailability {
                state: "now".into(),
                available_at_ms: None,
                reason: None,
                stale: false,
            },
            window: changed,
            five_hour_limit: None,
            now_ms: NOW + 1,
        };
        assert!(apply_window_update(&mut list, &update));
        assert_eq!(list.accounts[0].windows.len(), 1);
        assert_eq!(list.accounts[0].windows[0].used_percent, Some(90.0));
        assert_eq!(list.now_ms, NOW + 1);

        let unknown = AccountLimitWindowUpdated {
            account_id: "codex:other".into(),
            ..update
        };
        assert!(
            !apply_window_update(&mut list, &unknown),
            "an unknown account is re-read"
        );
    }

    /// `--refresh` against a daemon whose scheduler never installs (every
    /// refresh POST answers `503`) ends within `--timeout-seconds`, however
    /// many accounts it lists: the startup grace is shared and bounded by the
    /// timeout, not granted again per account.
    ///
    /// Mock justification: an axum listener stands in for the daemon because
    /// the case is a daemon that keeps answering `503`, which a real device
    /// daemon does only for the seconds before its scheduler starts; the
    /// client code under test (`refresh_accounts`, `post_refresh`, the SSE
    /// subscription) is the production code.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn refresh_against_a_daemon_without_a_scheduler_ends_by_the_timeout() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let posts = Arc::new(AtomicUsize::new(0));
        let counted = posts.clone();
        let app = axum::Router::new()
            .route(
                "/api/v1/account-limits/events",
                axum::routing::get(|| async {
                    axum::response::sse::Sse::new(futures::stream::pending::<
                        Result<axum::response::sse::Event, std::convert::Infallible>,
                    >())
                }),
            )
            .route(
                "/api/v1/account-limits/:account_id/refresh",
                axum::routing::post(move || {
                    let counted = counted.clone();
                    async move {
                        counted.fetch_add(1, Ordering::SeqCst);
                        axum::http::StatusCode::SERVICE_UNAVAILABLE
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
        let address = listener.local_addr().expect("address");
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let (control, _peer) = tokio::io::duplex(64);
        let connection = DaemonConnection {
            http: reqwest::Client::new(),
            base_url: format!("http://{address}"),
            token: UiToken("invented-ui-token".to_string()),
            _control: std::sync::Mutex::new(Box::new(control)),
        };
        let list = AccountLimitsList {
            accounts: ["work-a", "work-b", "work-c"]
                .into_iter()
                .map(|name| bare("claude", name, "anthropic"))
                .collect(),
            ..sample_list()
        };

        let timeout = Duration::from_secs(2);
        let started = std::time::Instant::now();
        let results = tokio::time::timeout(
            Duration::from_secs(15),
            refresh_accounts(&connection, &list, timeout),
        )
        .await
        .expect("the refresh ends by its timeout, not after a grace per account")
        .expect("a report");
        let elapsed = started.elapsed();
        assert!(elapsed < Duration::from_secs(5), "took {elapsed:?}");
        assert_eq!(results.len(), 3, "{results:?}");
        assert!(
            results.iter().all(|(_, result)| matches!(result, RefreshResult::Failed(_))),
            "{results:?}"
        );
        assert!(
            posts.load(Ordering::SeqCst) >= 1,
            "the POST was retried on 503"
        );
        server.abort();
    }

    /// A daemon for the `refresh_pushed` wait (milestone AL40): its stream's
    /// snapshot carries a view of `origin`; a refresh POST answers `202`, and
    /// the stream then sends `refresh_finished`, and, 1.5 s later, after
    /// marking `pushed`, `refresh_pushed` (when `sends_pushed`).
    ///
    /// Mock justification: an axum listener stands in for the daemon because
    /// the property is the order of two events and a read: the hub holds the
    /// reading only after `refresh_pushed`, and a real daemon's push races the
    /// command's read too closely to show a read made too early
    /// deterministically. The real daemon's events are covered by
    /// `ah-cli/tests/account_limits_hub_view.rs`
    /// (`e2e_al40_refresh_pushed_follows_the_hubs_acknowledgement`); the
    /// client code under test (`refresh_accounts`) is the production code.
    async fn push_waiting_daemon(
        origin: &'static str,
        sends_pushed: bool,
    ) -> (
        DaemonConnection,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
        tokio::task::JoinHandle<()>,
    ) {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let posted = Arc::new(tokio::sync::Notify::new());
        let pushed = Arc::new(AtomicBool::new(false));
        let (stream_posted, stream_pushed) = (posted.clone(), pushed.clone());
        let app =
            axum::Router::new()
                .route(
                    "/api/v1/account-limits/events",
                    axum::routing::get(move || {
                        let (posted, pushed) = (stream_posted.clone(), stream_pushed.clone());
                        async move {
                            let event = |name: &str, data: serde_json::Value| {
                                Ok::<_, std::convert::Infallible>(
                                    axum::response::sse::Event::default()
                                        .event(name)
                                        .data(data.to_string()),
                                )
                            };
                            let (frames, received) = tokio::sync::mpsc::unbounded_channel();
                            tokio::spawn(async move {
                                let _ = frames.send(event(
                                    "snapshot",
                                    serde_json::json!({
                                        "now_ms": NOW, "accounts": [],
                                        "view": {"origin": origin, "as_of_ms": NOW}
                                    }),
                                ));
                                posted.notified().await;
                                let _ = frames.send(event("refresh_finished", serde_json::json!({
                                "refresh_id": "al40-refresh-1", "account_id": "claude:work-a",
                                "outcome": "ok", "windows": 2, "now_ms": NOW
                            })));
                                if sends_pushed {
                                    tokio::time::sleep(Duration::from_millis(1_500)).await;
                                    pushed.store(true, Ordering::SeqCst);
                                    let _ = frames.send(event("refresh_pushed", serde_json::json!({
                                    "refresh_id": "al40-refresh-1", "account_id": "claude:work-a",
                                    "acked": true, "now_ms": NOW
                                })));
                                }
                                // The stream stays open, as a daemon's does.
                                std::future::pending::<()>().await;
                            });
                            axum::response::sse::Sse::new(
                                tokio_stream::wrappers::UnboundedReceiverStream::new(received),
                            )
                        }
                    }),
                )
                .route(
                    "/api/v1/account-limits/:account_id/refresh",
                    axum::routing::post(move || {
                        let posted = posted.clone();
                        async move {
                            posted.notify_one();
                            (
                                axum::http::StatusCode::ACCEPTED,
                                axum::Json(serde_json::json!({
                                    "refresh_id": "al40-refresh-1",
                                    "accounts": ["claude:work-a"]
                                })),
                            )
                        }
                    }),
                );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
        let address = listener.local_addr().expect("address");
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let (control, _peer) = tokio::io::duplex(64);
        let connection = DaemonConnection {
            http: reqwest::Client::new(),
            base_url: format!("http://{address}"),
            token: UiToken("invented-ui-token".to_string()),
            _control: std::sync::Mutex::new(Box::new(control)),
        };
        (connection, pushed, server)
    }

    /// Milestone AL40: while the daemon relays the hub's view, `--refresh`
    /// returns (and the command reads the hub) only after the refresh's
    /// `refresh_pushed`, so the printed view holds the refreshed reading;
    /// while it serves a local copy it does not wait for one.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn refresh_waits_for_the_push_while_the_daemon_relays_the_hub() {
        use std::sync::atomic::Ordering;
        let list = AccountLimitsList {
            accounts: vec![bare("claude", "work-a", "anthropic")],
            ..sample_list()
        };

        let (connection, pushed, server) = push_waiting_daemon("hub", true).await;
        let results = tokio::time::timeout(
            Duration::from_secs(20),
            refresh_accounts(&connection, &list, Duration::from_secs(30)),
        )
        .await
        .expect("the refresh ends")
        .expect("a report");
        assert!(
            pushed.load(Ordering::SeqCst),
            "the refresh returned before refresh_pushed: the hub would be read without the reading"
        );
        assert!(
            matches!(&results[..], [(_, RefreshResult::Ended { outcome, .. })] if outcome == "ok"),
            "{results:?}"
        );
        server.abort();

        let (connection, pushed, server) = push_waiting_daemon("local_fallback", false).await;
        let started = std::time::Instant::now();
        let results = refresh_accounts(&connection, &list, Duration::from_secs(30))
            .await
            .expect("a report");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "a local copy holds the reading: no wait ({:?})",
            started.elapsed()
        );
        assert!(!pushed.load(Ordering::SeqCst));
        assert_eq!(results.len(), 1, "{results:?}");
        server.abort();
    }

    // ----- The last weekly window's unspent share (LOSS-AREQ1, milestone LSM2) -----

    /// A weekly history of `claude:work-a` whose window reset `reset_ago_ms`
    /// before `NOW`, read up to `used` percent shortly before the reset, with
    /// the first reading of the next window after it.
    fn weekly_history(reset_ago_ms: i64, used: f64) -> ah_rest_api_contract::AccountLimitHistory {
        let reset = NOW - reset_ago_ms;
        let row = |at: i64, used: f64, reset: i64| ah_rest_api_contract::AccountLimitHistoryRow {
            observed_at_ms: at,
            label: None,
            used_percent: Some(used),
            used: None,
            limit_value: None,
            unit: None,
            status: "ok".into(),
            reset_at_ms: Some(reset),
            window_seconds: None,
            source: "proxy_header".into(),
            source_detail: None,
            device_id: "dev-invented".into(),
            observation_id: format!("01OBS{at}"),
            future_skew: false,
        };
        ah_rest_api_contract::AccountLimitHistory {
            now_ms: NOW,
            account_id: "claude:work-a".into(),
            window_kind: "weekly".into(),
            scope: String::new(),
            limit: 5000,
            truncated: false,
            rows: vec![
                row(reset - 2 * DAY, used / 2.0, reset),
                row(reset - 10 * MINUTE, used, reset),
                row(reset + 5 * MINUTE, 1.0, reset + 7 * DAY),
            ],
            view: None,
        }
    }

    #[tokio::test]
    async fn the_last_ended_weekly_window_shows_its_unspent_share() {
        let list = AccountLimitsList {
            now_ms: NOW,
            accounts: vec![account(vec![window("weekly", "", "fresh")])],
            sync_status: None,
            view: None,
        };
        let id = list.accounts[0].account_id.clone();
        let mut held = HeldCells::default();

        // A window that reset 3 h ago with 62% used was a loss of 38%.
        let cells = last_window_cells(&list, &held, NOW, |_, query| async move {
            assert_eq!(query.window_kind.as_deref(), Some("weekly"));
            Ok(weekly_history(3 * HOUR, 62.0))
        })
        .await;
        assert_eq!(
            cells.get(&id).map(String::as_str),
            Some("38% unspent, lost")
        );
        held.set_last_windows(cells);

        // The table gains a column only now, before AGE; the single-account
        // view gains a line.
        let table = render_table_with(&list, false, &held);
        let header = table.lines().next().expect("header");
        assert!(header.contains("LAST WEEK"), "{table}");
        assert!(header.find("LAST WEEK") < header.find("AGE"), "{table}");
        assert!(table.contains("38% unspent, lost"), "{table}");
        assert!(render_view(&list, false, &held, true).contains("Last weekly window"));
        // Without the cells the table is the one every other test pins.
        assert!(!render_table(&list, false).contains("LAST WEEK"));

        // A window that is still open has none, and neither has an account
        // whose history cannot be read: nothing is invented.
        let open = last_window_cells(&list, &held, NOW, |_, _| async {
            Ok(weekly_history(-3 * DAY, 62.0))
        })
        .await;
        assert!(open.is_empty(), "{open:?}");
        let unreadable = last_window_cells(&list, &held, NOW, |_, _| async {
            Err(anyhow!("the hub is down"))
        })
        .await;
        assert!(unreadable.is_empty());
    }

    /// LOSS-AREQ1 (rule D): the last weekly window of an account that was
    /// disabled before it ended reads as unreachable, not as lost; a record
    /// that began after the end says nothing about it.
    #[tokio::test]
    async fn the_last_weekly_window_of_a_disabled_account_is_unreachable() {
        use ah_credentials::standing::{AccountStanding, StandingState};
        let list = AccountLimitsList {
            now_ms: NOW,
            accounts: vec![account(vec![window("weekly", "", "fresh")])],
            sync_status: None,
            view: None,
        };
        let id = list.accounts[0].account_id.clone();
        let cell = |standing: Option<AccountStanding>| {
            let (list, id) = (&list, &id);
            async move {
                let mut held = HeldCells::default();
                held.standings.extend(standing.map(|record| (id.clone(), record)));
                last_window_cells(list, &held, NOW, |_, _| async {
                    Ok(weekly_history(3 * HOUR, 62.0))
                })
                .await
                .remove(id)
            }
        };
        let disabled_since = |since_ms: i64| {
            Some(AccountStanding {
                state: StandingState::Disabled,
                since_ms,
                ..AccountStanding::default()
            })
        };
        // Vacuity guard: the same window without a record is a loss.
        assert_eq!(cell(None).await.as_deref(), Some("38% unspent, lost"));
        assert_eq!(
            cell(disabled_since(NOW - DAY)).await.as_deref(),
            Some("unreachable (disabled)")
        );
        assert_eq!(
            cell(disabled_since(NOW - HOUR)).await.as_deref(),
            Some("38% unspent, lost")
        );
    }

    /// LOSS-AREQ1 (rule D): a registry that cannot be read is said so, and its
    /// accounts' windows are not called lost.
    #[tokio::test]
    async fn an_unreadable_registry_is_shown_and_no_last_window_is_called_lost() {
        let dir = tempfile::tempdir().expect("a scratch store");
        let credentials = CredentialsConfig {
            storage_path: Some(dir.path().to_path_buf()),
            ..CredentialsConfig::default()
        };
        let list = AccountLimitsList {
            now_ms: NOW,
            accounts: vec![account(vec![window("weekly", "", "fresh")])],
            sync_status: None,
            view: None,
        };
        let cell = |held: HeldCells| {
            let list = &list;
            async move {
                last_window_cells(list, &held, NOW, |_, _| async {
                    Ok(weekly_history(3 * HOUR, 62.0))
                })
                .await
                .remove(&list.accounts[0].account_id)
            }
        };
        // Vacuity guard: a store without a registry is readable and empty.
        let held = HeldCells::load(&credentials).await;
        assert_eq!(held.registry_note(), None);
        assert_eq!(cell(held).await.as_deref(), Some("38% unspent, lost"));

        let registry = credentials.accounts_file().expect("the registry's path");
        std::fs::create_dir_all(registry.parent().expect("its folder")).expect("create it");
        std::fs::write(&registry, "not a registry [").expect("write a broken registry");
        let held = HeldCells::load(&credentials).await;
        let note = held.registry_note().expect("the note");
        assert!(note.contains("registry cannot be read"), "{note}");
        assert_eq!(
            cell(held).await.as_deref(),
            Some("38% unspent, standing unknown")
        );
    }
}
