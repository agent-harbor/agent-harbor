// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A session's browser, run by the daemon outside the session's sandbox
//! (`specs/Browser-Automation/Browser-Command.md` § "From inside a sandbox").
//!
//! Inside an agent session `ah browser` does not start Electron: Chromium's
//! own sandbox cannot start inside a Seatbelt-confined process, and a host
//! inside the session's sandbox would serve a remote view the session
//! controls. It sends its script here instead, over the token-only session
//! listener with the session's capability token, and the daemon runs it in a
//! browser host it starts itself, an unsandboxed `ah browser` that owns the
//! profile, enforces its site modes and the script sandbox, and raises the
//! script's handoffs with the real remote view.
//!
//! | Route                                   | What                                                      |
//! | --------------------------------------- | --------------------------------------------------------- |
//! | `POST /browser-runs`                    | Run a script on the session's instance of a profile (NDJSON stream) |
//! | `POST /browser-instances`               | Start the session's durable instance of a profile         |
//! | `GET /browser-instances`                | The session's instances                                   |
//! | `DELETE /browser-instances/{profile}`   | Stop the session's instance of a profile                  |
//!
//! **Which profiles a session may drive.** A browser profile is a data
//! source, `browser-profile:<name>`
//! (`ah_config_types::data_sources::BROWSER_PROFILE_KIND`), governed exactly
//! as the other sources of `specs/Sensitive-Data-Sources.md` § "Session
//! availability": the user's or organization's configuration must offer it
//! to agents (`[data-sources."browser-profile:<name>"] agent-access =
//! "granted"`) and the session's launch must grant it (its `data-sources`,
//! `--data-source browser-profile:<name>`), which puts it in the session's
//! capability token. Every route that names a profile checks both, at the
//! time of the call ([`may_drive`]); a refusal is `403` and audited
//! (`browser_profile_refused`). Nothing is offered or granted by default.
//!
//! **What network the session's browser has.** No wider than the session's
//! own sandbox: a session whose sandbox has no network (`--allow-network
//! false`, the default) drives no browser at all; every route that names a
//! profile refuses it (`403`, audited as `browser_network_refused`), so a
//! session without the network never gains the web through the daemon. A
//! session with the network (or without a sandbox) gets the public network
//! only ([`SessionBrowserNetwork`]): its helper's browser refuses loopback,
//! private, link-local and this host's own addresses, by the address it
//! actually connects to, unless the profile's own site modes name the site
//! (`electron-app/src/main/browser-automation/egress-proxy.ts`). The
//! session's network is read from its record at each call (narrowed by its
//! launch when that launch narrowed its sandbox below the stored request,
//! `crate::browser_network`): a stored
//! session's `sandbox` configuration, or a direct launch's
//! `--allow-network` (`crate::direct_sessions`).
//!
//! **The session's end.** A run is stopped as soon as its session ends,
//! whether or not its connection stays open: the route watches the session
//! for the run's whole length ([`SESSION_WATCH_INTERVAL`]), not only when the
//! call starts. The instances a session keeps are stopped when it ends
//! ([`spawn_session_reaper`]).
//!
//! **A narrowed network.** A run or a kept instance keeps the network it
//! started with (its Electron host reads it once), so when a session's
//! browser network becomes none (its launch narrowed it,
//! `crate::browser_network`, or its record no longer allows the network,
//! as for a resumed session), its running runs are stopped by the same
//! watch, its kept instances are stopped before the narrowing is answered
//! ([`stop_kept_instances`]), and the reaper stops any it finds later. No
//! instance of a session ever has more network than the session has now.
//!
//! The implementation lives in the embedding daemon
//! ([`SessionBrowserHosts`], installed as `AppState::browser_hosts`); these
//! handlers authenticate, authorize and stream.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::{
    Json,
    body::Body,
    extract::{Path, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::browser_handoffs::session_of;
use crate::data_auth::DataPrincipal;
use crate::error::ServerError;
use crate::state::AppState;
use ah_config_types::data_sources::{BROWSER_PROFILE_KIND, DataSourceName};
use ah_local_db::TenantContext;

/// The largest run request (the script and its options) the route accepts.
pub const MAX_RUN_REQUEST_BYTES: usize = 4 * 1024 * 1024;
/// The longest run a session may ask for: the person's turn of a handoff is
/// inside it, so it is long, but bounded.
pub const MAX_RUN_TIMEOUT_MS: u64 = 24 * 60 * 60 * 1000;
/// How often a run's stream says it is still running, so neither side's
/// idle timeouts end a run that waits for a person.
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(10);
/// How often a running call checks that its session is still live.
pub const SESSION_WATCH_INTERVAL: Duration = Duration::from_millis(500);
/// How often the reaper checks the sessions that keep instances.
pub const SESSION_REAP_INTERVAL: Duration = Duration::from_secs(2);

/// The network a session's browser may reach (module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionBrowserNetwork {
    /// The public network only: no loopback, private, link-local or host
    /// address unless the profile's site modes name the site.
    Public,
    /// No network: the session's sandbox has none.
    None,
}

impl SessionBrowserNetwork {
    /// The value of the helper's `AH_BROWSER_SESSION_NETWORK`.
    pub fn as_env(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::None => "none",
        }
    }
}

/// The session a call is made for, from its capability token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserHostCaller {
    pub session_id: String,
    pub org_id: String,
    /// What the session's own sandbox lets it reach.
    pub network: SessionBrowserNetwork,
}

/// A viewport, `WxH` in CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserViewportSize {
    pub width: u32,
    pub height: u32,
}

/// Body of `POST /api/v1/browser-runs`: what the session's `ah browser`
/// would have run on its own instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserRunRequest {
    /// The profile to drive; the session must be granted it.
    pub profile: String,
    /// The prepared script (the convenience commands' scripts are built by
    /// the caller, as outside a session).
    pub script: String,
    /// The run's bound, the person's turn included.
    pub timeout_ms: u64,
    /// `--new`: start a durable instance for this run and keep it.
    #[serde(default)]
    pub keep: bool,
    /// Show the window on the daemon's desktop (decided at creation).
    #[serde(default)]
    pub headed: bool,
    #[serde(default)]
    pub viewport: Option<BrowserViewportSize>,
    /// `network --include-body`.
    #[serde(default)]
    pub include_body: bool,
    /// The command has no `--url`: it acts on the kept page, which only a
    /// durable instance has.
    #[serde(default)]
    pub acts_on_current_page: bool,
    /// `run-script --pack`: run this site pack's script instead of `script`
    /// (which must then be empty). The daemon's browser host loads the pack
    /// from its own store, checks that it is signed or that a person approved
    /// its exact version, and confines the run to the pack's declared
    /// domains (`specs/Extensions.md` § "Site packs", SITE-AREQ3). Absent
    /// from every other request, so a daemon that predates it refuses a pack
    /// run (unknown field) instead of running it unconfined.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_pack: Option<BrowserRunSitePack>,
}

/// The site pack and script a session's `run-script --pack` names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserRunSitePack {
    /// `<pack>` or `<extension>/<pack>`.
    pub pack: String,
    /// The name of one of the pack's scripts.
    pub script: String,
}

/// Body of `POST /api/v1/browser-instances`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserInstanceRequest {
    pub profile: String,
    #[serde(default)]
    pub headed: bool,
    #[serde(default)]
    pub viewport: Option<BrowserViewportSize>,
    /// `0` disables idle reaping; absent: the default.
    #[serde(default)]
    pub idle_timeout_secs: Option<u64>,
}

/// Why the daemon's browser host refused or failed a call.
#[derive(Debug, Clone, thiserror::Error)]
pub enum BrowserHostError {
    /// The request is malformed (`400`).
    #[error("{0}")]
    Invalid(String),
    /// Nothing of this session matches (`404`).
    #[error("{0}")]
    NotFound(String),
    /// The profile is in use by another instance (`409`).
    #[error("{0}")]
    Conflict(String),
    /// The session already has as many browser calls running as the daemon
    /// allows it (`429`).
    #[error("{0}")]
    Busy(String),
    /// The host could not be started (`503`).
    #[error("{0}")]
    Unavailable(String),
    /// Anything else (`500`).
    #[error("{0}")]
    Failed(String),
}

impl From<BrowserHostError> for ServerError {
    fn from(error: BrowserHostError) -> Self {
        match error {
            BrowserHostError::Invalid(message) => ServerError::BadRequest(message),
            BrowserHostError::NotFound(message) => ServerError::NotFound(message),
            BrowserHostError::Conflict(message) => ServerError::Conflict(message),
            BrowserHostError::Busy(message) => ServerError::TooManyRequests(message),
            BrowserHostError::Unavailable(message) => ServerError::ServiceUnavailable(message),
            BrowserHostError::Failed(message) => ServerError::Internal(message),
        }
    }
}

impl BrowserHostError {
    /// The code a run's stream reports it under.
    fn code(&self) -> &'static str {
        match self {
            Self::Invalid(_) => "INVALID_ARGUMENT",
            Self::NotFound(_) => "PROFILE_NOT_READY",
            Self::Conflict(_) => "PROFILE_BUSY",
            Self::Busy(_) => "TOO_MANY_RUNS",
            Self::Unavailable(_) => "HOST_UNAVAILABLE",
            Self::Failed(_) => "INTERNAL",
        }
    }
}

/// The daemon's browser hosts for agent sessions. Every call is already
/// authenticated and authorized for `caller` and the profile it names; the
/// implementation keeps one session's instances apart from every other's.
#[async_trait]
pub trait SessionBrowserHosts: Send + Sync {
    /// Run `request.script` on the session's instance of `request.profile`,
    /// creating it when needed, and answer what `ah browser`'s own run
    /// produced (`{ instance_id, instance_created, warnings, execution }`).
    /// `cancel` fires when the session's connection goes away: the run is
    /// then stopped, and an open handoff withdrawn.
    async fn run(
        &self,
        caller: &BrowserHostCaller,
        request: BrowserRunRequest,
        cancel: CancellationToken,
    ) -> Result<Value, BrowserHostError>;

    /// Start the session's durable instance of `request.profile` and answer
    /// its record.
    async fn create_instance(
        &self,
        caller: &BrowserHostCaller,
        request: BrowserInstanceRequest,
    ) -> Result<Value, BrowserHostError>;

    /// The session's instances.
    async fn list_instances(&self, caller: &BrowserHostCaller) -> Result<Value, BrowserHostError>;

    /// Stop the session's instance of `profile`.
    async fn kill_instance(
        &self,
        caller: &BrowserHostCaller,
        profile: &str,
    ) -> Result<Value, BrowserHostError>;

    /// The sessions that may still have instances (`instance new`, a run,
    /// recorded before its helper starts), which [`spawn_session_reaper`]
    /// watches.
    fn sessions_with_instances(&self) -> Vec<BrowserHostCaller>;

    /// `caller`'s session has ended: stop every instance it has, and forget
    /// it. [`BrowserHostError::Busy`] while one of its helpers still runs
    /// (it may yet leave an instance): the session is not forgotten, and the
    /// reaper tries again.
    async fn end_session(&self, caller: &BrowserHostCaller) -> Result<(), BrowserHostError>;
}

/// The network of session `session_id`'s browser, or `None` when the
/// session does not exist or has ended (module docs).
pub async fn session_browser_network(
    state: &AppState,
    session_id: &str,
) -> Result<Option<SessionBrowserNetwork>, ServerError> {
    let stored = state
        .session_store
        .get_session(session_id)
        .await
        .map_err(|error| ServerError::Internal(format!("look up the session: {error:#}")))?;
    let narrowed = state.direct_sessions.narrowed_networks().is_narrowed(session_id);
    let allow_network = match stored {
        Some(session) if session.session.status.is_terminal() => return Ok(None),
        // The launch narrowed the network below the stored request (an
        // Extras clamp, a Linux egress allowlist): `crate::browser_network`.
        Some(_) if narrowed => false,
        // An unsandboxed session reaches the network itself; its browser
        // still gets only the public one.
        Some(session) => session
            .session
            .sandbox
            .as_ref()
            .is_none_or(|sandbox| sandbox.effective_allow_network()),
        None => match state.direct_sessions.allow_network(session_id) {
            Some(allow_network) => allow_network && !narrowed,
            None => return Ok(None),
        },
    };
    Ok(Some(if allow_network {
        SessionBrowserNetwork::Public
    } else {
        SessionBrowserNetwork::None
    }))
}

/// Whether session `session_id` has ended (or never existed). A failed
/// lookup is not an end: the watchers try again.
async fn session_has_ended(state: &AppState, session_id: &str) -> Option<bool> {
    session_browser_network(state, session_id)
        .await
        .ok()
        .map(|network| network.is_none())
}

/// Why a session's browser must stop now, if it must: the session ended, or
/// its browser network is now none (its launch narrowed it, or its record
/// no longer allows the network). `None` while it may go on browsing, and
/// on a failed lookup (the watchers try again).
async fn browser_must_stop(state: &AppState, session_id: &str) -> Option<BrowserStop> {
    match session_browser_network(state, session_id).await {
        Ok(None) => Some(BrowserStop::Ended),
        Ok(Some(SessionBrowserNetwork::None)) => Some(BrowserStop::NoNetwork),
        Ok(Some(SessionBrowserNetwork::Public)) | Err(_) => None,
    }
}

/// Why [`browser_must_stop`] stops a session's browser.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BrowserStop {
    /// The session ended.
    Ended,
    /// The session's browser network is now none. A run or an instance
    /// started while it had the public network would otherwise keep it:
    /// an instance's Electron host takes its network when it starts and
    /// keeps it for its life.
    NoNetwork,
}

impl BrowserStop {
    fn reason(self) -> &'static str {
        match self {
            Self::Ended => "session_ended",
            Self::NoNetwork => "network_narrowed",
        }
    }
}

/// How long [`stop_kept_instances`] waits for a session's running helpers
/// to be stopped (each has [`SESSION_WATCH_INTERVAL`] to notice and ten
/// seconds' grace to exit) before it gives up.
pub const KEPT_INSTANCE_STOP_DEADLINE: Duration = Duration::from_secs(60);

/// Stop every instance session `session_id` keeps, now, in every
/// organization it has some in, waiting for its running helpers
/// ([`BrowserHostError::Busy`]) up to [`KEPT_INSTANCE_STOP_DEADLINE`].
/// Called when the session's browser network is narrowed to none
/// (`crate::browser_network::narrow`): an instance kept from an earlier turn
/// was started with the public network and would keep it, so it is stopped
/// before the narrowing is answered. Without browser hosts there is nothing
/// to stop.
pub async fn stop_kept_instances(state: &AppState, session_id: &str) -> Result<(), ServerError> {
    let Some(hosts) = state.browser_hosts.clone() else {
        return Ok(());
    };
    let deadline = tokio::time::Instant::now() + KEPT_INSTANCE_STOP_DEADLINE;
    loop {
        let callers: Vec<BrowserHostCaller> = hosts
            .sessions_with_instances()
            .into_iter()
            .filter(|caller| caller.session_id == session_id)
            .collect();
        let mut busy = None;
        for caller in &callers {
            match hosts.end_session(caller).await {
                Ok(()) => {}
                Err(BrowserHostError::Busy(reason)) => busy = Some(reason),
                Err(error) => {
                    return Err(ServerError::ServiceUnavailable(format!(
                        "could not stop the session's kept browser instances: {error}"
                    )));
                }
            }
        }
        let Some(reason) = busy else {
            if !callers.is_empty() {
                tracing::info!(
                    target: "ah_audit",
                    event = "browser_session_instances_stopped",
                    session_id = %session_id,
                    reason = BrowserStop::NoNetwork.reason(),
                    "stopped a session's kept browser instances: its browser network is now none"
                );
            }
            return Ok(());
        };
        if tokio::time::Instant::now() >= deadline {
            return Err(ServerError::ServiceUnavailable(format!(
                "the session's browser helpers did not stop in time: {reason}"
            )));
        }
        tokio::time::sleep(SESSION_WATCH_INTERVAL).await;
    }
}

/// Stop the kept instances of every session that has ended, every
/// [`SESSION_REAP_INTERVAL`], for as long as the daemon runs (module docs).
/// The daemon starts it once its browser hosts are installed; without them
/// it returns at once.
pub fn spawn_session_reaper(state: AppState) -> Option<tokio::task::JoinHandle<()>> {
    let hosts = state.browser_hosts.clone()?;
    Some(tokio::spawn(async move {
        let mut tick = tokio::time::interval(SESSION_REAP_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            for caller in hosts.sessions_with_instances() {
                // An ended session's instances, and those of a session whose
                // browser network is now none: an instance keeps the network
                // it started with ([`BrowserStop::NoNetwork`]).
                let Some(stop) = browser_must_stop(&state, &caller.session_id).await else {
                    continue;
                };
                match hosts.end_session(&caller).await {
                    Ok(()) => tracing::info!(
                        target: "ah_audit",
                        event = "browser_session_instances_stopped",
                        session_id = %caller.session_id,
                        reason = stop.reason(),
                        "stopped a session's browser instances"
                    ),
                    // A helper of the session is still being stopped; the
                    // next look finishes the job.
                    Err(BrowserHostError::Busy(reason)) => tracing::debug!(
                        session_id = %caller.session_id,
                        %reason,
                        "an ended session's browser helpers are still stopping; trying again"
                    ),
                    Err(error) => tracing::warn!(
                        session_id = %caller.session_id,
                        %error,
                        "could not stop an ended session's browser instances; trying again"
                    ),
                }
            }
            // An ended session's narrowed network is of no more use
            // (`crate::browser_network`); drop it from the ledger.
            let narrowed = state.direct_sessions.narrowed_networks();
            let mut ended = std::collections::BTreeSet::new();
            for session in narrowed.sessions() {
                if session_has_ended(&state, &session).await == Some(true) {
                    ended.insert(session);
                }
            }
            if !ended.is_empty() {
                narrowed.forget(|session| ended.contains(session));
            }
        }
    }))
}

/// The data source that grants driving `profile`.
pub fn profile_source(profile: &str) -> String {
    format!("{BROWSER_PROFILE_KIND}:{profile}")
}

/// Whether a session whose token lists `sources` may drive `profile` now:
/// the name is a profile name, the configuration offers the profile to
/// agents, and the session's launch granted it (module docs).
pub fn may_drive(state: &AppState, sources: &[String], profile: &str) -> bool {
    let source = profile_source(profile);
    DataSourceName::parse(&source).is_ok_and(|name| name.is_browser_profile())
        && sources.contains(&source)
        && state.data_access.policy().offers_to_agents(&source)
}

/// The caller of a session browser route, after checking that it may drive
/// `profile` (when one is named): granted the profile, and, when the call
/// `browses` (a run, a new instance), with a network. A refusal is audited.
async fn authorize(
    state: &AppState,
    tenant: &TenantContext,
    principal: Option<axum::Extension<DataPrincipal>>,
    profile: Option<&str>,
    browses: bool,
) -> Result<(BrowserHostCaller, Arc<dyn SessionBrowserHosts>), ServerError> {
    let (session_id, sources) = session_of(principal)?;
    let network = session_browser_network(state, &session_id)
        .await?
        .ok_or_else(|| ServerError::DataAuthRequired("the session has ended".to_string()))?;
    if let Some(profile) = profile {
        if !may_drive(state, &sources, profile) {
            tracing::warn!(
                target: "ah_audit",
                event = "browser_profile_refused",
                session_id = %session_id,
                profile = %profile,
                "refused a session a browser profile it is not granted"
            );
            return Err(ServerError::Forbidden(format!(
                "this session may not drive browser profile {profile:?}: the configuration must \
                 offer `{source}` to agents and the session's launch must grant it \
                 (--data-source {source})",
                source = profile_source(profile)
            )));
        }
        if browses && network == SessionBrowserNetwork::None {
            tracing::warn!(
                target: "ah_audit",
                event = "browser_network_refused",
                session_id = %session_id,
                profile = %profile,
                "refused a browser to a session whose sandbox has no network"
            );
            return Err(ServerError::Forbidden(
                "this session's sandbox has no network (--allow-network false), so its browser \
                 has none either; launch the session with --allow-network true to browse"
                    .to_string(),
            ));
        }
    }
    let hosts = state.browser_hosts.clone().ok_or_else(|| {
        ServerError::ServiceUnavailable(
            "this daemon runs no browser hosts for sessions".to_string(),
        )
    })?;
    Ok((
        BrowserHostCaller {
            session_id,
            org_id: tenant.org_id().as_str().to_string(),
            network,
        },
        hosts,
    ))
}

/// Cancels the run when the response stream is dropped (the session's
/// connection closed), and lets the run end the stream when it is done.
struct RunStream {
    lines: tokio::sync::mpsc::Receiver<Vec<u8>>,
    _cancel_on_drop: tokio_util::sync::DropGuard,
}

impl futures::Stream for RunStream {
    type Item = Result<Vec<u8>, std::io::Error>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        self.lines.poll_recv(cx).map(|line| line.map(Ok))
    }
}

fn ndjson_line(value: &Value) -> Vec<u8> {
    let mut line = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    line.push(b'\n');
    line
}

/// `POST /api/v1/browser-runs`: an NDJSON stream of `{"keepalive":true}`
/// lines while the run lasts, then one `{"result": …}` or
/// `{"error": {"code", "message"}}` line.
pub async fn run(
    State(state): State<AppState>,
    axum::Extension(tenant): axum::Extension<TenantContext>,
    principal: Option<axum::Extension<DataPrincipal>>,
    Json(request): Json<BrowserRunRequest>,
) -> Result<Response, ServerError> {
    let (caller, hosts) =
        authorize(&state, &tenant, principal, Some(&request.profile), true).await?;
    if request.timeout_ms == 0 || request.timeout_ms > MAX_RUN_TIMEOUT_MS {
        return Err(ServerError::BadRequest(format!(
            "timeout_ms must be from 1 to {MAX_RUN_TIMEOUT_MS}"
        )));
    }
    let cancel = CancellationToken::new();
    let (tx, rx) = tokio::sync::mpsc::channel::<Vec<u8>>(4);
    let run_cancel = cancel.clone();
    // The run stops when its session ends, even while its connection stays
    // open (module docs).
    let watch_cancel = cancel.clone();
    let watch_state = state.clone();
    let watch_session = caller.session_id.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(SESSION_WATCH_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = watch_cancel.cancelled() => return,
                _ = tick.tick() => {}
            }
            // The run stops when its session ends, and when its browser
            // network becomes none: it started with the public one.
            match browser_must_stop(&watch_state, &watch_session).await {
                Some(BrowserStop::Ended) => {
                    tracing::info!(
                        target: "ah_audit",
                        event = "browser_run_session_ended",
                        session_id = %watch_session,
                        "stopped a browser run whose session ended"
                    );
                }
                Some(BrowserStop::NoNetwork) => {
                    tracing::info!(
                        target: "ah_audit",
                        event = "browser_run_network_narrowed",
                        session_id = %watch_session,
                        "stopped a browser run whose session's browser network is now none"
                    );
                }
                None => continue,
            }
            watch_cancel.cancel();
            return;
        }
    });
    let finished = cancel.clone();
    tokio::spawn(async move {
        // Ends the watcher once the run is over.
        let _finished = finished.drop_guard();
        let mut work = Box::pin(hosts.run(&caller, request, run_cancel.clone()));
        let mut keepalive = tokio::time::interval(KEEPALIVE_INTERVAL);
        keepalive.tick().await;
        let outcome = loop {
            tokio::select! {
                outcome = &mut work => break outcome,
                _ = keepalive.tick() => {
                    if tx.send(ndjson_line(&json!({ "keepalive": true }))).await.is_err() {
                        // The session went away; `run_cancel` already fired
                        // through the dropped stream. Let the run wind down.
                        break work.await;
                    }
                }
            }
        };
        let line = match outcome {
            Ok(result) => json!({ "result": result }),
            Err(error) => {
                json!({ "error": { "code": error.code(), "message": error.to_string() } })
            }
        };
        let _ = tx.send(ndjson_line(&line)).await;
    });
    let stream = RunStream {
        lines: rx,
        _cancel_on_drop: cancel.drop_guard(),
    };
    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/x-ndjson"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        Body::from_stream(stream),
    )
        .into_response())
}

/// `POST /api/v1/browser-instances`.
pub async fn create_instance(
    State(state): State<AppState>,
    axum::Extension(tenant): axum::Extension<TenantContext>,
    principal: Option<axum::Extension<DataPrincipal>>,
    Json(request): Json<BrowserInstanceRequest>,
) -> Result<Response, ServerError> {
    let (caller, hosts) =
        authorize(&state, &tenant, principal, Some(&request.profile), true).await?;
    let created = hosts.create_instance(&caller, request).await?;
    Ok((StatusCode::CREATED, Json(created)).into_response())
}

/// `GET /api/v1/browser-instances`.
pub async fn list_instances(
    State(state): State<AppState>,
    axum::Extension(tenant): axum::Extension<TenantContext>,
    principal: Option<axum::Extension<DataPrincipal>>,
) -> Result<Json<Value>, ServerError> {
    let (caller, hosts) = authorize(&state, &tenant, principal, None, false).await?;
    Ok(Json(hosts.list_instances(&caller).await?))
}

/// `DELETE /api/v1/browser-instances/{profile}`.
pub async fn kill_instance(
    State(state): State<AppState>,
    axum::Extension(tenant): axum::Extension<TenantContext>,
    principal: Option<axum::Extension<DataPrincipal>>,
    Path(profile): Path<String>,
) -> Result<Json<Value>, ServerError> {
    let (caller, hosts) = authorize(&state, &tenant, principal, Some(&profile), false).await?;
    Ok(Json(hosts.kill_instance(&caller, &profile).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_profile_source_is_a_browser_profile_data_source() {
        assert_eq!(profile_source("acme"), "browser-profile:acme");
        assert!(
            DataSourceName::parse(&profile_source("acme")).is_ok_and(|n| n.is_browser_profile())
        );
        assert!(DataSourceName::parse(&profile_source("../etc")).is_err());
    }

    #[test]
    fn run_requests_refuse_unknown_fields() {
        let parsed: Result<BrowserRunRequest, _> = serde_json::from_value(json!({
            "profile": "acme", "script": "return 1", "timeout_ms": 1000,
            "visual_handoff_url": "http://127.0.0.1:1/handoff/x"
        }));
        assert!(parsed.is_err(), "a run names no view URL of its own");
    }
}
