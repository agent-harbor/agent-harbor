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
//! PROVIDER, PLAN, 5H, WEEKLY, OTHER, AVAILABLE, CREDENTIAL, AGE). `--json`
//! prints the REST list shape ([`AccountLimitsList`]). `--watch` keeps the view
//! live over SSE: it redraws the table on every event (and re-reads the list
//! every 30 s so countdowns, presumed resets and staleness stay true), or with
//! `--json` prints one `{"event": …, "data": …}` object per line (NDJSON),
//! starting with the `snapshot`. Ctrl-C ends a watch with exit status 0.
//!
//! **No secret on any surface.** Everything printed comes from the REST
//! contract types, which have no field that can carry a token, cookie or seed.

#![allow(clippy::disallowed_methods)] // CLI is allowed to print to stdout/stderr

use std::collections::BTreeSet;
use std::io::{IsTerminal as _, Write as _};
use std::time::Duration;

use ah_core::control_plane_wire::UI_CREDENTIAL_CONNECTION_GUI_TOKEN;
use ah_credentials::CredentialsConfig;
use ah_rest_api_contract::{
    ACCOUNT_LIMITS_CREDENTIALS_UPDATED_EVENT, ACCOUNT_LIMITS_SNAPSHOT_EVENT,
    ACCOUNT_LIMITS_WINDOW_UPDATED_EVENT, AccountCredentialFacts, AccountCredentialsUpdated,
    AccountLimitWindow, AccountLimitWindowUpdated, AccountLimits, AccountLimitsList,
    AccountLimitsQuery, AccountLimitsSort,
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

/// `--sort`: the order of the accounts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum StatusSort {
    /// Soonest availability first (spec § Availability).
    Availability,
    /// By limit provider, then account id (the default).
    #[default]
    Provider,
}

impl From<StatusSort> for AccountLimitsSort {
    fn from(sort: StatusSort) -> Self {
        match sort {
            StatusSort::Availability => AccountLimitsSort::Availability,
            StatusSort::Provider => AccountLimitsSort::Provider,
        }
    }
}

/// What `ah credentials status` was asked for.
#[derive(Debug, Clone)]
pub struct StatusOptions {
    /// One account: `<agent>:<name>`, a registry name or an alias.
    pub account: Option<String>,
    /// Only accounts of this limit provider.
    pub provider: Option<String>,
    /// Only accounts of this agent.
    pub agent: Option<String>,
    /// The order.
    pub sort: StatusSort,
    /// Print JSON (with `watch`, NDJSON).
    pub json: bool,
    /// Keep the view live.
    pub watch: bool,
}

impl StatusOptions {
    fn query(&self) -> AccountLimitsQuery {
        AccountLimitsQuery {
            provider: self.provider.clone(),
            agent: self.agent.clone(),
            sort: Some(self.sort.into()),
            changed_since: None,
        }
    }
}

/// Run `ah credentials status`.
pub async fn run_status(credentials: &CredentialsConfig, options: StatusOptions) -> Result<()> {
    let selection = match options.account.as_deref() {
        Some(account) => Some(AccountSelection::resolve(credentials, account).await?),
        None => None,
    };
    let query = options.query();
    // Held logins (`specs/Remote-LLM-Proxy.md` § Failure behaviour of held
    // logins): their state comes from this host's registry, not the daemon.
    let held = HeldCells::load(credentials).await;
    let mut interrupt = Interrupt::install()?;
    let mut out = std::io::stdout();

    let connection = tokio::select! {
        connection = DaemonConnection::connect() => connection,
        () = interrupt.recv() => return Ok(()),
    };
    match connection {
        Ok(connection) => {
            if options.watch {
                watch_daemon(
                    connection,
                    &query,
                    selection.as_ref(),
                    &held,
                    options.json,
                    &mut interrupt,
                )
                .await
            } else {
                let list = connection.list(&query).await?;
                let list = select_accounts(list, selection.as_ref())?;
                print_list(&mut out, &list, &held, options.json)
            }
        }
        Err(ConnectError::Unreachable(reason)) => {
            tracing::debug!(error = %format!("{reason:#}"), "account limits: no daemon reachable");
            eprintln!("{OFFLINE_NOTE}");
            let store = OfflineStore::open(credentials).await?;
            if options.watch {
                watch_offline(
                    &store,
                    &query,
                    selection.as_ref(),
                    &held,
                    options.json,
                    &mut interrupt,
                )
                .await
            } else {
                let list = select_accounts(store.list(&query).await?, selection.as_ref())?;
                print_list(&mut out, &list, &held, options.json)
            }
        }
        Err(ConnectError::Refused(error)) => Err(error),
    }
}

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
enum ConnectError {
    /// No daemon could be reached or started: the offline fallback applies.
    Unreachable(anyhow::Error),
    /// A daemon answered and refused, or could not be used: an error.
    Refused(anyhow::Error),
}

/// An authenticated connection to the local daemon's REST API.
struct DaemonConnection {
    http: reqwest::Client,
    /// `http://host:port`, without a trailing slash.
    base_url: String,
    token: UiToken,
    /// The control-socket connection the token was minted on. The token is
    /// connection-bound: the daemon revokes it when this closes, which
    /// happens however the command ends (drop, error, Ctrl-C, a kill), so no
    /// run leaves a live token behind. Held, never used again.
    _control: ah_ipc::BoxedIpcStream,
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
    async fn connect() -> std::result::Result<Self, ConnectError> {
        let options = crate::rest_cli::observer_local_daemon_ensure_options()
            .map_err(ConnectError::Unreachable)?;
        let mut stream = ah_server::ensure_daemon_running(options)
            .await
            .context("finding or starting the local daemon")
            .map_err(ConnectError::Unreachable)?;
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
            _control: stream,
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
    async fn list(&self, query: &AccountLimitsQuery) -> Result<AccountLimitsList> {
        let response = self
            .http
            .get(self.url("", query)?)
            .header(reqwest::header::AUTHORIZATION, self.authorization())
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .context("reading account limits from the daemon")?;
        let response = ensure_success(response).await?;
        response.json().await.context("decoding the account limits list")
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
        let path = ah_server::recorder::default_daemon_db_path();
        let pool =
            ah_local_db::connection::open_sqlite_read_only(&path).await.with_context(|| {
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
        Ok(Self { pool, credentials })
    }

    async fn list(&self, query: &AccountLimitsQuery) -> Result<AccountLimitsList> {
        ah_rest_server::handlers::account_limits::read_account_limits_list(
            &self.pool,
            Some(self.credentials),
            ah_local_db::DEFAULT_TENANT_ID,
            query,
            chrono::Utc::now().timestamp_millis(),
        )
        .await
        .map_err(|error| anyhow!("reading the stored account limits: {error}"))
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
    json: bool,
    /// The CREDENTIAL cells of held logins.
    held: HeldCells,
    /// Clear the screen before each redraw (stdout is a terminal).
    terminal: bool,
    selection: Option<AccountSelection>,
}

impl WatchOutput {
    fn new(json: bool, selection: Option<&AccountSelection>, held: &HeldCells) -> Self {
        Self {
            json,
            held: held.clone(),
            terminal: std::io::stdout().is_terminal(),
            selection: selection.cloned(),
        }
    }

    fn selects_id(&self, account_id: &str) -> bool {
        self.selection.as_ref().is_none_or(|selection| selection.selects_id(account_id))
    }

    fn narrow(&self, mut list: AccountLimitsList) -> AccountLimitsList {
        if let Some(selection) = &self.selection {
            list.accounts.retain(|account| selection.selects(account));
        }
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
        write!(
            out,
            "{}",
            render_table_with(list, self.terminal, &self.held)
        )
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
    held: &HeldCells,
    json: bool,
    interrupt: &mut Interrupt,
) -> Result<()> {
    let output = WatchOutput::new(json, selection, held);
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
            _ = refresh.tick(), if !output.json => {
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
            if output.json {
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
            if output.json {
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
            if output.json {
                return output.emit(ACCOUNT_LIMITS_CREDENTIALS_UPDATED_EVENT, &update);
            }
            let known = state.as_mut().is_some_and(|list| apply_credentials_update(list, &update));
            redraw_after_update(connection, query, output, state, known).await?;
        }
        // Events later milestones add (refresh_started, sync_status, …):
        // passed through as they are in JSON, and ignored by the table.
        other => {
            if output.json && !other.is_empty() {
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
    match account.windows.iter_mut().find(|window| {
        window.window_kind == update.window.window_kind && window.scope == update.window.scope
    }) {
        Some(window) => *window = update.window.clone(),
        None => account.windows.push(update.window.clone()),
    }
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
    account.availability = update.availability.clone();
    account.credentials = update.credentials.clone();
    list.now_ms = update.now_ms;
    true
}

/// `--watch` with no daemon: re-read the database and show what changed.
async fn watch_offline(
    store: &OfflineStore<'_>,
    query: &AccountLimitsQuery,
    selection: Option<&AccountSelection>,
    held: &HeldCells,
    json: bool,
    interrupt: &mut Interrupt,
) -> Result<()> {
    let output = WatchOutput::new(json, selection, held);
    let mut shown: Option<Vec<AccountLimits>> = None;
    let mut last_redraw = tokio::time::Instant::now();
    loop {
        let list = output.narrow(store.list(query).await?);
        let changed = shown.as_ref() != Some(&list.accounts);
        if json {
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

fn print_list(
    out: &mut impl std::io::Write,
    list: &AccountLimitsList,
    held: &HeldCells,
    json: bool,
) -> Result<()> {
    if json {
        let text = serde_json::to_string_pretty(list).context("encoding the list")?;
        writeln!(out, "{text}").context("writing to stdout")?;
    } else {
        write!(
            out,
            "{}",
            render_table_with(list, std::io::stdout().is_terminal(), held)
        )
        .context("writing to stdout")?;
    }
    Ok(())
}

/// The CREDENTIAL cells of the logins this host holds for the remote LLM
/// proxy, by account id (`<agent>:<name>`): `held, access ok 52m`, or the
/// held login's failure state, `held: needs login (reuse detected)`
/// (`specs/Remote-LLM-Proxy.md` § Failure behaviour of held logins, "Where it
/// surfaces"). Read from this host's registry, which the daemon's account
/// limits list does not carry.
#[derive(Debug, Clone, Default)]
pub struct HeldCells {
    cells: std::collections::BTreeMap<String, HeldCell>,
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
        let Ok(registry) = ah_credentials::storage::load_registry(credentials).await else {
            return Self::default();
        };
        let mut cells = std::collections::BTreeMap::new();
        for account in &registry.accounts {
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
        Self { cells }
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

/// The table of spec § CLI. `terminal` fits it to the terminal and bolds the
/// header; otherwise every cell is printed whole and unstyled.
pub fn render_table(list: &AccountLimitsList, terminal: bool) -> String {
    render_table_with(list, terminal, &HeldCells::default())
}

/// [`render_table`] with the CREDENTIAL cell of held logins taken from
/// `held`.
pub fn render_table_with(list: &AccountLimitsList, terminal: bool, held: &HeldCells) -> String {
    if list.accounts.is_empty() {
        return "No accounts.\n".to_string();
    }
    let mut table = GridTable::new().compact(true).fit_to_terminal(terminal).headers([
        "ACCOUNT",
        "PROVIDER",
        "PLAN",
        "5H",
        "WEEKLY",
        "OTHER",
        "AVAILABLE",
        "CREDENTIAL",
        "AGE",
    ]);
    if !terminal {
        table = table.header_style(ratatui::style::Style::default());
    }
    for account in &list.accounts {
        let mut row = account_row(account, list.now_ms);
        if let Some(cell) = held.cell(&account.account_id, list.now_ms) {
            // Index 7 is the CREDENTIAL column of the headers above.
            row[7] = cell;
        }
        table = table.row(row);
    }
    table.render()
}

/// The cells of one account's row at `now_ms`.
fn account_row(account: &AccountLimits, now_ms: i64) -> Vec<String> {
    let common = |kind: &str| {
        account
            .windows
            .iter()
            .find(|window| window.window_kind == kind && window.scope.is_empty())
            .map_or_else(|| "-".to_string(), |window| window_cell(window, now_ms))
    };
    vec![
        account.account_id.clone(),
        account.limit_provider.clone(),
        account.plan_tier.clone().unwrap_or_else(|| "-".to_string()),
        common("rolling_5h"),
        common("weekly"),
        other_cell(account, now_ms),
        availability_cell(account, now_ms),
        credential_cell(
            account.credentials.iter().max_by_key(|facts| facts.observed_at_ms),
            now_ms,
        ),
        age_cell(account, now_ms),
    ]
}

/// A window as `72% ↺1h12m`, or `reset 14:05 (not observed since)` when it
/// rolled over.
fn window_cell(window: &AccountLimitWindow, now_ms: i64) -> String {
    if window.freshness == "rolled_over" {
        return match window.reset_at_ms {
            Some(reset) => format!("reset {} (not observed since)", local_clock(reset, now_ms)),
            None => "reset (not observed since)".to_string(),
        };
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

/// The windows other than the account-wide 5-hour and weekly ones.
fn other_cell(account: &AccountLimits, now_ms: i64) -> String {
    if account.no_limit_source {
        return "no limit source".to_string();
    }
    let others: Vec<&AccountLimitWindow> = account
        .windows
        .iter()
        .filter(|window| {
            !(window.scope.is_empty()
                && (window.window_kind == "rolling_5h" || window.window_kind == "weekly"))
        })
        .collect();
    match others.as_slice() {
        [] => "-".to_string(),
        [window] => {
            if window.window_kind == "credits" {
                credits_cell(window)
            } else {
                let name = if !window.scope.is_empty() {
                    window.scope.as_str()
                } else {
                    window.label.as_deref().unwrap_or(window.window_kind.as_str())
                };
                format!("{name} {}", window_cell(window, now_ms))
            }
        }
        several => {
            let peak = several
                .iter()
                // A credits balance is not a share of a limit (`credits_cell`).
                .filter(|window| {
                    window.freshness != "rolled_over" && window.window_kind != "credits"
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
            _ => "unknown".to_string(),
        },
    }
}

/// The newest device's credential expiry, as `access ok, 6h`.
fn credential_cell(facts: Option<&AccountCredentialFacts>, now_ms: i64) -> String {
    let Some(facts) = facts else {
        return "-".to_string();
    };
    match facts.signed_in.as_str() {
        "signed_out" => return "signed out".to_string(),
        "invalid" => return "invalid".to_string(),
        _ => {}
    }
    let expiry = |what: &str, at: i64| {
        if at > now_ms {
            format!("{what} ok, {}", short_duration(at - now_ms))
        } else {
            format!("{what} expired")
        }
    };
    if let Some(at) = facts.access_expires_at_ms {
        return expiry("access", at);
    }
    if let Some(at) = facts.issued_token_expires_at_ms {
        return expiry("token", at);
    }
    if let Some(at) = facts.session_expires_at_ms {
        return if at > now_ms {
            format!("session {}", short_duration(at - now_ms))
        } else {
            "session expired".to_string()
        };
    }
    if let Some(at) = facts.refresh_expires_at_ms {
        return expiry("refresh", at);
    }
    match facts.credential_kind.as_deref() {
        Some("rotating-token") => "refresh: not stated".to_string(),
        Some(kind) => kind.to_string(),
        None => "-".to_string(),
    }
}

/// The age and source of the newest observation, `3m proxy`, with `(stale)`
/// when it is older than its freshness budget.
fn age_cell(account: &AccountLimits, now_ms: i64) -> String {
    let Some(newest) = account.windows.iter().max_by_key(|window| window.observed_at_ms) else {
        return "-".to_string();
    };
    let source = match newest.source.as_str() {
        "proxy_header" | "proxy_body" => "proxy",
        "provider_api" => "api",
        "browser_page" => "browser",
        "agent_output" => "agent",
        "legacy_accounts_toml" => "legacy",
        other => other,
    };
    let mut cell = format!(
        "{} {source}",
        short_duration(now_ms.saturating_sub(newest.observed_at_ms))
    );
    if newest.freshness == "stale" {
        cell.push_str(" (stale)");
    }
    cell
}

/// A duration as its two largest units, truncated: `3d4h`, `1h12m`, `22m`;
/// `<1m` under a minute.
fn short_duration(ms: i64) -> String {
    const MINUTE: i64 = 60_000;
    if ms < MINUTE {
        return "<1m".to_string();
    }
    let minutes = ms / MINUTE;
    let (days, hours, minutes) = (minutes / (24 * 60), (minutes / 60) % 24, minutes % 60);
    match (days, hours, minutes) {
        (0, 0, minutes) => format!("{minutes}m"),
        (0, hours, 0) => format!("{hours}h"),
        (0, hours, minutes) => format!("{hours}h{minutes}m"),
        (days, 0, _) => format!("{days}d"),
        (days, hours, _) => format!("{days}d{hours}h"),
    }
}

/// `at` as a local wall-clock time: `14:05` on the day of `now_ms`, else
/// `Oct 19 14:05`.
fn local_clock(at_ms: i64, now_ms: i64) -> String {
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

    const NOW: i64 = 1_800_000_000_000;
    const MINUTE: i64 = 60_000;
    const HOUR: i64 = 60 * MINUTE;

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
        }
    }

    #[test]
    fn durations_use_their_two_largest_units() {
        assert_eq!(short_duration(0), "<1m");
        assert_eq!(short_duration(59_999), "<1m");
        assert_eq!(short_duration(22 * MINUTE), "22m");
        assert_eq!(short_duration(HOUR + 12 * MINUTE), "1h12m");
        assert_eq!(short_duration(2 * HOUR), "2h");
        assert_eq!(
            short_duration(3 * 24 * HOUR + 4 * HOUR + 5 * MINUTE),
            "3d4h"
        );
        assert_eq!(short_duration(9 * 24 * HOUR), "9d");
    }

    #[test]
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
        let row = account_row(&account, NOW);
        assert_eq!(
            row,
            vec![
                "claude:work-a",
                "anthropic",
                "max",
                "72% ↺1h12m",
                "100% ↺22m",
                "-",
                "in 22m",
                "-",
                "3m proxy",
            ]
        );
    }

    #[test]
    fn a_rolled_over_window_says_it_was_not_observed_since() {
        let mut rolled = window("rolling_5h", "", "rolled_over");
        rolled.reset_at_ms = Some(NOW - 10 * MINUTE);
        rolled.used_percent = Some(0.0);
        rolled.status = "unknown".into();
        let cell = window_cell(&rolled, NOW);
        assert!(cell.starts_with("reset "), "{cell}");
        assert!(cell.ends_with(" (not observed since)"), "{cell}");
    }

    #[test]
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

    #[test]
    fn credential_cell_prefers_access_then_token_then_session() {
        let mut facts = AccountCredentialFacts {
            device_id: "dev-invented".into(),
            signed_in: "signed_in".into(),
            credential_kind: Some("rotating-token".into()),
            access_expires_at_ms: Some(NOW + 6 * HOUR),
            refresh_expires_at_ms: None,
            issued_token_expires_at_ms: None,
            session_expires_at_ms: None,
            plan_tier: None,
            last_verified_at_ms: None,
            last_verify_result: None,
            refresh_urgency: None,
            factors: Vec::new(),
            observed_at_ms: NOW,
            source: "provider_api".into(),
        };
        assert_eq!(credential_cell(Some(&facts), NOW), "access ok, 6h");
        facts.access_expires_at_ms = Some(NOW - 1);
        assert_eq!(credential_cell(Some(&facts), NOW), "access expired");
        facts.access_expires_at_ms = None;
        assert_eq!(credential_cell(Some(&facts), NOW), "refresh: not stated");
        facts.session_expires_at_ms = Some(NOW + 9 * 24 * HOUR);
        assert_eq!(credential_cell(Some(&facts), NOW), "session 9d");
        facts.signed_in = "signed_out".into();
        assert_eq!(credential_cell(Some(&facts), NOW), "signed out");
        assert_eq!(credential_cell(None, NOW), "-");
    }

    #[test]
    fn a_stale_observation_is_marked_in_the_age_column() {
        let mut stale = window("rolling_5h", "", "stale");
        stale.observed_at_ms = NOW - 2 * HOUR;
        stale.source = "provider_api".into();
        assert_eq!(age_cell(&account(vec![stale]), NOW), "2h api (stale)");
        assert_eq!(age_cell(&account(Vec::new()), NOW), "-");
    }

    #[test]
    fn the_table_prints_every_cell_whole_when_not_on_a_terminal() {
        let list = AccountLimitsList {
            now_ms: NOW,
            accounts: vec![account(vec![window("rolling_5h", "", "fresh")])],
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
            "PROVIDER",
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
        assert_eq!(
            render_table(
                &AccountLimitsList {
                    now_ms: NOW,
                    accounts: Vec::new()
                },
                false
            ),
            "No accounts.\n"
        );
    }

    /// A held login's CREDENTIAL cell comes from the proxy host's registry
    /// (`specs/Remote-LLM-Proxy.md` § Failure behaviour of held logins):
    /// `held, access ok …` while it is healthy, its failure state otherwise.
    #[test]
    fn held_logins_show_their_custody_state_in_the_credential_column() {
        let list = AccountLimitsList {
            now_ms: NOW,
            accounts: vec![account(vec![window("rolling_5h", "", "fresh")])],
        };
        let id = list.accounts[0].account_id.clone();
        let mut held = HeldCells::default();
        held.cells.insert(id.clone(), HeldCell::Access(Some(NOW + HOUR)));
        let table = render_table_with(&list, false, &held);
        assert!(table.contains("held, access ok 1h"), "{table}");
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

    /// The parser follows the WHATWG event-stream rules: CR, LF and CR LF end
    /// lines, chunks split anywhere (inside a UTF-8 sequence too), comments
    /// and unknown fields are ignored, multi-line data joins with LF, and an
    /// event with no data is not dispatched.
    #[test]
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
    fn updates_replace_the_window_and_availability_of_a_known_account() {
        let mut list = AccountLimitsList {
            now_ms: NOW,
            accounts: vec![account(vec![window("rolling_5h", "", "fresh")])],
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
}
