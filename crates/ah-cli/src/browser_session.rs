// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
#![allow(clippy::disallowed_methods)] // the instance commands print user-facing output

//! `ah browser` inside an agent session: the daemon runs the browser
//! (`specs/Browser-Automation/Browser-Command.md` § "From inside a sandbox").
//!
//! An agent session's `ah browser` never starts Electron. Chromium's own
//! sandbox does not start inside a Seatbelt-confined process, the agent's
//! sandbox hides the notification store a handoff is raised in, and a host
//! inside the sandbox would serve a remote view the agent controls, so the
//! person could be shown a page the agent chose
//! (`issues/2026-11-14-ah-browser-cannot-run-inside-the-macos-agent-sandbox.org`,
//! `issues/2026-11-14-a-session-can-raise-a-handoff-whose-view-is-its-own-loopback-server.org`).
//! Three parts:
//!
//! - **The session's side** ([`SessionBrowserClient`], [`execute_in_daemon`],
//!   [`run_instance_command`]): every per-page command builds its script as
//!   outside a session and sends it, with the profile's name, to the daemon's
//!   `/api/v1/browser-runs` on the token-only session listener
//!   (`AH_DAEMON_SESSION_URL`, the session's `AH_SESSION_TOKEN`). The answer
//!   streams back as NDJSON (keepalives while a person works, then the run's
//!   outcome); artifacts come back as bytes and are written by this process,
//!   inside the sandbox, where it may write. `instance new|list|kill` manage
//!   the session's instances through `/api/v1/browser-instances`.
//! - **The daemon's side** ([`DaemonBrowserHosts`], installed by `ah daemon`
//!   as `ah_rest_server::state::AppState::browser_hosts`): for each call it
//!   starts an `ah browser` helper outside every sandbox, with
//!   [`crate::browser::DAEMON_HOSTED_ENV`] set, the session's id and
//!   organization, and the daemon's database. The helper is an ordinary
//!   local `ah browser`: the profile, its site modes, the script sandbox
//!   (Chromium's sandbox on), the durable host, the remote view and the
//!   handoff broker all work exactly as for a person at the terminal.
//! - **The helper** (`ah browser internal-run`, [`InternalRunRequest`],
//!   [`internal_run_outcome`]).
//!
//! **Keeping sessions apart.** A session's instance of profile `P` is the
//! registry entry named [`session_instance_name`]: a digest of the
//! organization and the session, and the profile. The helper finds the
//! instance by that exact name or creates it with it, never by the default
//! resolution, so no call of one session reaches another's instance; one
//! alive instance per profile still holds, so a second session asking for a
//! profile in use gets `409`.
//!
//! **Which profiles.** The daemon's routes admit a profile only when the
//! configuration offers `browser-profile:<P>` to agents and the session's
//! launch granted it (`ah_rest_server::browser_hosts`).
//!
//! **What the daemon-hosted run cannot do.** `browser.setInputFiles` is
//! refused (`FILE_INPUT_REFUSED`): the helper reads with the daemon's
//! rights, outside the session's sandbox, so a path the script named would
//! be a way out of it. A profile the daemon's host does not have is never
//! created.
//!
//! **What network it has.** The session's own ([`SESSION_NETWORK_ENV`]): a
//! session without the network drives no browser (the routes refuse it), and
//! one with it gets the public network only, which the helper's Electron host
//! enforces by the address it connects to
//! (`electron-app/src/main/browser-automation/egress-proxy.ts`).
//!
//! **When it ends.** A run stops as soon as its session ends (the route
//! watches the session), and the instances a session kept are stopped when
//! it ends ([`SessionBrowserHosts::end_session`], called by the daemon's
//! reaper). The sessions that keep instances are remembered in a ledger
//! beside the daemon's database, so a restarted daemon still stops them.
//!
//! **Which handoffs the person is shown through the daemon.** Each helper is
//! registered with the daemon's `ah_rest_server::handoff_hosts` and given a
//! key of its own; the requests it raises carry its attestation, and the
//! daemon's proxy of a view serves only an attested one.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use ah_rest_server::browser_hosts::{
    BrowserHostCaller, BrowserHostError, BrowserInstanceRequest, BrowserRunRequest,
    BrowserViewportSize, SessionBrowserHosts, SessionBrowserNetwork,
};
use anyhow::{Context as _, Result, anyhow, bail};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use crate::browser::{
    BrowserCommandRun, BrowserRpcArtifact, BrowserScriptError, BrowserScriptExecution,
    BrowserScriptOptions, BrowserViewport, DAEMON_HOSTED_ENV, InstanceCommands,
};

/// The largest request `internal-run` reads from stdin (the route admits a
/// script of at most `ah_rest_server::browser_hosts::MAX_RUN_REQUEST_BYTES`).
pub(crate) const MAX_INTERNAL_RUN_REQUEST_BYTES: u64 = 8 * 1024 * 1024;
/// Bound on the instance calls (`instance new` waits for the page to open).
const INSTANCE_CALL_TIMEOUT: Duration = Duration::from_secs(180);
/// Bound on the listing calls.
const LIST_CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// How long past its own timeout a run may take to answer (the helper's
/// Electron start-up and shutdown, the daemon's relay).
const RUN_ANSWER_MARGIN: Duration = Duration::from_secs(120);
/// How long a helper asked to stop has before it is killed (after `SIGTERM`,
/// Unix only).
#[cfg(unix)]
const HELPER_STOP_GRACE: Duration = Duration::from_secs(10);
/// The exit status of `ah browser` when the profile already has an alive
/// instance (`EX_TEMPFAIL`).
const EXIT_TEMPFAIL: i32 = 75;
/// How many helpers one session may have running at once (runs, instance
/// calls and listings together). A session reaches the routes as often as it
/// likes; each call starts an `ah` process outside its sandbox, and a run an
/// Electron, so the daemon bounds them per session.
pub const MAX_HELPERS_PER_SESSION: usize = 4;
/// The most a helper may print before the daemon stops reading it: the
/// run's outcome, its artifacts (at most 5 MiB, as base64) and its result
/// included. A helper that prints more is a failed call, not a daemon that
/// buffers without bound.
const MAX_HELPER_OUTPUT_BYTES: u64 = 64 * 1024 * 1024;
/// The variable naming the daemon's listener ports to the helpers' Electron
/// host, which refuses every request to them on a local address
/// (`electron-app/src/main/browser-automation/daemon-ports.ts`).
pub const DAEMON_PORTS_ENV: &str = "AH_BROWSER_DAEMON_PORTS";
/// The variable naming the session's network to the helpers' Electron host
/// (`public` or `none`; `ah_rest_server::browser_hosts::SessionBrowserNetwork`),
/// which routes every request of the profile through its filtering egress
/// proxy and, absent or malformed in a daemon-hosted run, allows none
/// (`electron-app/src/main/browser-automation/egress-proxy.ts`).
pub const SESSION_NETWORK_ENV: &str = "AH_BROWSER_SESSION_NETWORK";
/// Variables of the daemon's own environment a helper must not see: a
/// session's credentials (a helper is not a session), a test or debugging
/// switch that turns Chromium's sandbox off, and the targeting and backend
/// overrides of a person's shell.
const HELPER_REMOVED_ENV: &[&str] = &[
    "AH_SESSION_TOKEN",
    "AH_DAEMON_SESSION_URL",
    "ELECTRON_DISABLE_SANDBOX",
    "ELECTRON_NO_SANDBOX",
    "AH_BROWSER_INSTANCE",
    "AH_BROWSER_SCRIPT_BACKEND",
    DAEMON_PORTS_ENV,
    SESSION_NETWORK_ENV,
    ah_rest_server::handoff_hosts::HELPER_ID_ENV,
    ah_rest_server::handoff_hosts::HELPER_KEY_ENV,
];

// ---------------------------------------------------------------------------
// Instance names
// ---------------------------------------------------------------------------

/// The prefix of every instance name of `session` in organization `org`.
fn session_prefix(org: &str, session: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"ah-browser-session-instance-v1\0");
    // Each field is length-prefixed, so no (organization, session) pair
    // can be spelled as another by moving bytes across the boundary.
    for field in [org, session] {
        hasher.update((field.len() as u64).to_be_bytes());
        hasher.update(field.as_bytes());
    }
    let digest = hex::encode(hasher.finalize());
    format!("ahs-{}-", &digest[..16])
}

/// The registry name of the session's instance of `profile`.
pub fn session_instance_name(org: &str, session: &str, profile: &str) -> String {
    format!("{}{profile}", session_prefix(org, session))
}

// ---------------------------------------------------------------------------
// The helper's wire format
// ---------------------------------------------------------------------------

/// What the daemon sends `ah browser internal-run` on stdin.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InternalRunRequest {
    /// The session's instance of the profile ([`session_instance_name`]).
    pub instance_name: String,
    pub run: BrowserRunRequest,
}

/// The helper's outcome line: `{ instance_id, instance_created, kept,
/// warnings, execution: { result, artifacts (with their bytes), events,
/// error } }`.
pub(crate) fn internal_run_outcome(
    run: &BrowserCommandRun,
    keep: bool,
    execution: &BrowserScriptExecution,
) -> Value {
    json!({
        "instance_id": run.instance_id,
        "instance_created": run.instance_created,
        "kept": keep || !run.instance_created,
        "warnings": run.warnings,
        "execution": execution_json(execution),
    })
}

fn execution_json(execution: &BrowserScriptExecution) -> Value {
    let artifacts: Vec<Value> = execution
        .artifacts
        .iter()
        .map(|artifact| {
            json!({
                "name": artifact.name,
                "path": artifact.path,
                "mime": artifact.mime,
                "bytes": artifact.bytes,
                "body_base64": artifact.body_base64,
            })
        })
        .collect();
    json!({
        "result": execution.result,
        "artifacts": artifacts,
        "events": execution.events,
        "error": execution.error,
    })
}

fn execution_from_json(value: &Value) -> Result<BrowserScriptExecution> {
    Ok(BrowserScriptExecution {
        result: value.get("result").cloned().filter(|result| !result.is_null()),
        artifacts: serde_json::from_value::<Vec<BrowserRpcArtifact>>(
            value.get("artifacts").cloned().unwrap_or(Value::Array(Vec::new())),
        )
        .context("parsing the run's artifacts")?,
        events: value.get("events").and_then(Value::as_array).cloned().unwrap_or_default(),
        error: value
            .get("error")
            .cloned()
            .filter(|error| !error.is_null())
            .map(serde_json::from_value::<BrowserScriptError>)
            .transpose()
            .context("parsing the run's error")?,
    })
}

// ---------------------------------------------------------------------------
// The session's side
// ---------------------------------------------------------------------------

/// A client of the daemon's session browser routes for one session.
#[derive(Clone)]
pub struct SessionBrowserClient {
    /// The session listener's root, ending with `/`.
    root: String,
    token: Arc<Zeroizing<String>>,
    http: reqwest::Client,
}

impl std::fmt::Debug for SessionBrowserClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionBrowserClient")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

/// The root of the daemon listener `base` names
/// ([`ah_rest_server::data_auth::session_listener_root`]).
fn listener_root(base: &str) -> Result<String> {
    ah_rest_server::data_auth::session_listener_root(base)
        .context("the daemon session listener URL")
}

/// A refused or failed call, with the code a command reports it under.
#[derive(Debug, Clone)]
pub(crate) struct CallFailure {
    pub(crate) code: String,
    pub(crate) message: String,
}

impl std::fmt::Display for CallFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for CallFailure {}

fn status_code(status: reqwest::StatusCode) -> &'static str {
    match status.as_u16() {
        400 => "INVALID_ARGUMENT",
        401 => "UNAUTHENTICATED",
        403 => "PROFILE_NOT_GRANTED",
        404 => "PROFILE_NOT_READY",
        409 => "PROFILE_BUSY",
        429 => "TOO_MANY_RUNS",
        503 => "HOST_UNAVAILABLE",
        _ => "INTERNAL",
    }
}

impl SessionBrowserClient {
    /// The client of this process's session (`AH_SESSION_TOKEN` with
    /// `AH_DAEMON_SESSION_URL`), or `None` outside a session. A token
    /// without a listener is an error: a session never falls back to
    /// running the browser itself.
    pub fn from_env() -> Result<Option<Self>> {
        match crate::history_cmd::client::session_credentials_from_env()? {
            Some((base, token)) => Ok(Some(Self::new(&base, token)?)),
            None => Ok(None),
        }
    }

    /// The client a launch reports its session's narrowed browser network
    /// on (`POST /api/v1/browser-network`), or `None` when there is nothing
    /// to narrow: outside a session, and in a session given its token but no
    /// listener (a server that binds none). Such a session reaches no daemon
    /// route and can drive no browser of the daemon: the sandbox passes the
    /// token alone and opens no listener port
    /// (`agent::start::sandbox_daemon_session_access`), so there is no
    /// browser network to narrow
    /// (`specs/Browser-Automation/Browser-Command.md`, the session's browser
    /// network). With a listener this is [`Self::from_env`].
    pub(crate) fn for_narrowing() -> Result<Option<Self>> {
        let listener = std::env::var(ah_rest_server::data_auth::SESSION_URL_ENV)
            .is_ok_and(|url| !url.trim().is_empty());
        if !listener {
            return Ok(None);
        }
        Self::from_env()
    }

    /// A client presenting `token` to the session listener at `base`.
    pub fn new(base: &str, token: Zeroizing<String>) -> Result<Self> {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            // The listener is on loopback (or the slirp host address); a
            // proxy configured for the agent's own traffic must not see the
            // token.
            .no_proxy()
            .build()
            .context("building the HTTP client")?;
        Ok(Self {
            root: listener_root(base)?,
            token: Arc::new(token),
            http,
        })
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http.request(method, format!("{}{path}", self.root)).header(
            reqwest::header::AUTHORIZATION,
            format!("AhSessionToken {}", self.token.as_str()),
        )
    }

    async fn failure_of(response: reqwest::Response) -> CallFailure {
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        let detail = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|body| {
                body.get("detail")
                    .or_else(|| body.get("message"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or(text);
        CallFailure {
            code: status_code(status).to_string(),
            message: format!("the daemon refused the browser call ({status}): {detail}"),
        }
    }

    async fn json_call(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
        timeout: Duration,
    ) -> std::result::Result<Value, CallFailure> {
        let mut request = self.request(method, path).timeout(timeout);
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request.send().await.map_err(|error| CallFailure {
            code: "HOST_UNAVAILABLE".to_string(),
            message: format!("calling the daemon's session listener: {error}"),
        })?;
        if !response.status().is_success() {
            return Err(Self::failure_of(response).await);
        }
        response.json().await.map_err(|error| CallFailure {
            code: "INTERNAL".to_string(),
            message: format!("the daemon's answer is not JSON: {error}"),
        })
    }

    /// Run a script in the daemon's browser host and wait for its outcome.
    pub(crate) async fn run(
        &self,
        request: &BrowserRunRequest,
    ) -> std::result::Result<Value, CallFailure> {
        let timeout = Duration::from_millis(request.timeout_ms) + RUN_ANSWER_MARGIN;
        let mut response = self
            .request(reqwest::Method::POST, "api/v1/browser-runs")
            .timeout(timeout)
            .json(request)
            .send()
            .await
            .map_err(|error| CallFailure {
                code: "HOST_UNAVAILABLE".to_string(),
                message: format!("calling the daemon's session listener: {error}"),
            })?;
        if !response.status().is_success() {
            return Err(Self::failure_of(response).await);
        }
        let mut pending: Vec<u8> = Vec::new();
        loop {
            let chunk = response.chunk().await.map_err(|error| CallFailure {
                code: "INTERNAL".to_string(),
                message: format!("reading the daemon's run stream: {error}"),
            })?;
            let Some(chunk) = chunk else {
                return Err(CallFailure {
                    code: "INTERNAL".to_string(),
                    message: "the daemon's run stream ended without an outcome".to_string(),
                });
            };
            pending.extend_from_slice(&chunk);
            while let Some(end) = pending.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = pending.drain(..=end).collect();
                let Ok(value) = serde_json::from_slice::<Value>(&line) else {
                    continue;
                };
                if let Some(result) = value.get("result") {
                    return Ok(result.clone());
                }
                if let Some(error) = value.get("error") {
                    return Err(CallFailure {
                        code: error["code"].as_str().unwrap_or("INTERNAL").to_string(),
                        message: error["message"].as_str().unwrap_or_default().to_string(),
                    });
                }
            }
        }
    }

    /// Start the session's durable instance of a profile.
    pub(crate) async fn create_instance(
        &self,
        request: &BrowserInstanceRequest,
    ) -> std::result::Result<Value, CallFailure> {
        let body = serde_json::to_value(request).map_err(|error| CallFailure {
            code: "INTERNAL".to_string(),
            message: error.to_string(),
        })?;
        self.json_call(
            reqwest::Method::POST,
            "api/v1/browser-instances",
            Some(&body),
            INSTANCE_CALL_TIMEOUT,
        )
        .await
    }

    /// The session's instances.
    pub(crate) async fn list_instances(&self) -> std::result::Result<Value, CallFailure> {
        self.json_call(
            reqwest::Method::GET,
            "api/v1/browser-instances",
            None,
            LIST_CALL_TIMEOUT,
        )
        .await
    }

    /// Stop the session's instance of `profile`.
    pub(crate) async fn kill_instance(
        &self,
        profile: &str,
    ) -> std::result::Result<Value, CallFailure> {
        let profile = url::form_urlencoded::byte_serialize(profile.as_bytes()).collect::<String>();
        self.json_call(
            reqwest::Method::DELETE,
            &format!("api/v1/browser-instances/{profile}"),
            None,
            INSTANCE_CALL_TIMEOUT,
        )
        .await
    }

    /// Tell the daemon this session's launch narrowed its sandbox's network
    /// below the stored request, so the session's browser gets none
    /// (`ah_rest_server::browser_network`). Only narrows: the daemon refuses
    /// anything but `none`.
    pub(crate) async fn narrow_network(&self) -> std::result::Result<Value, CallFailure> {
        self.json_call(
            reqwest::Method::POST,
            "api/v1/browser-network",
            Some(&json!({ "network": "none" })),
            INSTANCE_CALL_TIMEOUT,
        )
        .await
    }

    /// The measurements of this session's handoffs, newest first.
    pub(crate) async fn list_handoffs(
        &self,
        since: Option<chrono::DateTime<chrono::Utc>>,
        limit: u32,
    ) -> Result<Vec<Value>> {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        query.append_pair("limit", &limit.to_string());
        if let Some(since) = since {
            query.append_pair("since", &since.to_rfc3339());
        }
        let listed = self
            .json_call(
                reqwest::Method::GET,
                &format!("api/v1/browser-handoffs?{}", query.finish()),
                None,
                LIST_CALL_TIMEOUT,
            )
            .await
            .map_err(|failure| anyhow!("{failure}"))?;
        Ok(listed.get("handoffs").and_then(Value::as_array).cloned().unwrap_or_default())
    }
}

/// A command's run in the daemon's browser host.
#[derive(Debug, Clone)]
pub(crate) struct DaemonTarget {
    pub(crate) client: SessionBrowserClient,
    pub(crate) profile: String,
    pub(crate) keep: bool,
    pub(crate) headed: bool,
    pub(crate) viewport: Option<BrowserViewport>,
    pub(crate) acts_on_current_page: bool,
}

fn viewport_size(viewport: Option<BrowserViewport>) -> Option<BrowserViewportSize> {
    viewport.map(|viewport| BrowserViewportSize {
        width: viewport.width,
        height: viewport.height,
    })
}

/// Run `script` for `run` in the daemon's browser host (module docs). The
/// daemon's refusals (a profile the session is not granted, one in use)
/// are the run's error, as a local run's failures are.
pub(crate) async fn execute_in_daemon(
    run: &mut BrowserCommandRun,
    target: &DaemonTarget,
    script: &str,
    options: &BrowserScriptOptions,
) -> Result<BrowserScriptExecution> {
    let request = BrowserRunRequest {
        profile: target.profile.clone(),
        script: script.to_string(),
        timeout_ms: u64::try_from(run.timeout.as_millis()).unwrap_or(u64::MAX),
        keep: target.keep,
        headed: target.headed,
        viewport: viewport_size(target.viewport),
        include_body: options.include_body,
        acts_on_current_page: target.acts_on_current_page,
        site_pack: options.session_site_pack.clone(),
    };
    match target.client.run(&request).await {
        Ok(outcome) => {
            if let Some(id) = outcome.get("instance_id").and_then(Value::as_str) {
                run.instance_id = id.to_string();
            }
            run.instance_created =
                outcome.get("instance_created").and_then(Value::as_bool).unwrap_or(false);
            run.warnings.extend(
                outcome
                    .get("warnings")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_string),
            );
            execution_from_json(outcome.get("execution").unwrap_or(&Value::Null))
        }
        Err(failure) => Ok(BrowserScriptExecution {
            result: None,
            artifacts: Vec::new(),
            events: Vec::new(),
            error: Some(BrowserScriptError {
                code: failure.code,
                message: failure.message,
                refusal: None,
            }),
        }),
    }
}

/// `ah browser instance …` inside an agent session: the session's instances
/// in the daemon's browser host, one per profile, named by the profile.
pub(crate) async fn run_instance_command(
    client: SessionBrowserClient,
    command: InstanceCommands,
    global_json: bool,
) -> Result<()> {
    let print = |value: &Value| -> Result<()> {
        println!("{}", serde_json::to_string_pretty(value)?);
        Ok(())
    };
    match command {
        InstanceCommands::New(args) => {
            if args.start_shell || args.name.is_some() {
                bail!(
                    "inside an agent session an instance is named by its profile; --name and \
                     --start-shell do not apply"
                );
            }
            let created = client
                .create_instance(&BrowserInstanceRequest {
                    profile: agent_browser_profiles::resolve_profile_name(Some(&args.profile))?,
                    headed: args.headed,
                    viewport: viewport_size(args.viewport_size),
                    idle_timeout_secs: Some(args.idle_timeout),
                })
                .await
                .map_err(|failure| anyhow!("{failure}"))?;
            if args.json || global_json {
                print(&created)
            } else {
                println!("{}", created["id"].as_str().unwrap_or_default());
                Ok(())
            }
        }
        InstanceCommands::List(args) => {
            let mut listed =
                client.list_instances().await.map_err(|failure| anyhow!("{failure}"))?;
            if let (Some(profile), Some(rows)) = (
                args.profile.as_deref(),
                listed.get_mut("instances").and_then(Value::as_array_mut),
            ) {
                rows.retain(|row| row["profile"] == profile);
            }
            if args.json || global_json {
                return print(&listed);
            }
            let rows = listed["instances"].as_array().cloned().unwrap_or_default();
            if rows.is_empty() {
                println!("No browser instances found.");
                return Ok(());
            }
            println!("{:<18} {:<24} MODE", "ID", "PROFILE");
            for row in rows {
                println!(
                    "{:<18} {:<24} {}",
                    row["id"].as_str().unwrap_or("-"),
                    row["profile"].as_str().unwrap_or("-"),
                    row["mode"].as_str().unwrap_or("-")
                );
            }
            Ok(())
        }
        InstanceCommands::Kill(args) => {
            let profiles: Vec<String> = if args.all {
                client.list_instances().await.map_err(|failure| anyhow!("{failure}"))?["instances"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|row| row["profile"].as_str().map(str::to_string))
                    .collect()
            } else if args.targets.is_empty() {
                bail!("pass at least one profile name, or use --all");
            } else {
                args.targets
            };
            let mut killed = Vec::new();
            let mut missing = Vec::new();
            for profile in profiles {
                match client.kill_instance(&profile).await {
                    Ok(_) => killed.push(profile),
                    Err(failure) if failure.code == "PROFILE_NOT_READY" => missing.push(profile),
                    Err(failure) => return Err(anyhow!("{failure}")),
                }
            }
            if global_json {
                print(&json!({ "killed": killed, "missing": missing }))?;
            } else {
                for profile in &missing {
                    eprintln!("Warning: no browser instance of profile {profile} in this session");
                }
            }
            Ok(())
        }
        InstanceCommands::Info(_) | InstanceCommands::Attach(_) | InstanceCommands::Shell(_) => {
            bail!(
                "inside an agent session the daemon runs the session's browser instances; use \
                 `ah browser instance list` and name an instance by its profile (--profile)"
            )
        }
    }
}

// ---------------------------------------------------------------------------
// The daemon's side
// ---------------------------------------------------------------------------

/// The browser hosts `ah daemon` runs for its agent sessions (module docs).
pub struct DaemonBrowserHosts {
    /// The `ah` executable the helpers run.
    ah_binary: PathBuf,
    /// The daemon's database, where the helpers raise handoffs.
    database: PathBuf,
    /// Variables set for every helper (the daemon's profiles directory, its
    /// runtime directory, …), on top of the daemon's own environment.
    env: Vec<(String, String)>,
    /// The helpers' working directory (the daemon's own when `None`).
    current_dir: Option<PathBuf>,
    /// The daemon's notification store, to withdraw a handoff a cancelled
    /// run left open.
    store: Option<Arc<ah_notification_routing::NotificationStore>>,
    /// The daemon's listener ports ([`DAEMON_PORTS_ENV`]).
    daemon_ports: Vec<u16>,
    /// The helpers each session has running ([`MAX_HELPERS_PER_SESSION`]),
    /// by organization and session.
    running: Arc<std::sync::Mutex<std::collections::HashMap<(String, String), usize>>>,
    /// The daemon's registry of the helpers it runs, which the proxy of a
    /// handoff's view checks (`ah_rest_server::handoff_hosts`).
    handoff_hosts: Option<Arc<ah_rest_server::handoff_hosts::HandoffHosts>>,
    /// The sessions that may have kept instances, by organization and
    /// session ([`SessionBrowserHosts::sessions_with_instances`]), mirrored
    /// in [`Self::ledger`] so a restarted daemon still stops them.
    kept: Arc<std::sync::Mutex<std::collections::BTreeMap<(String, String), KeptSession>>>,
    /// Where [`Self::kept`] is saved (beside the daemon's database).
    ledger: Option<PathBuf>,
}

/// A session that may still have instances it kept.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeptSession {
    org_id: String,
    session_id: String,
}

/// One running helper of a session, counted in
/// [`DaemonBrowserHosts::running`] until it is dropped.
struct HelperSlot {
    running: Arc<std::sync::Mutex<std::collections::HashMap<(String, String), usize>>>,
    key: (String, String),
}

impl Drop for HelperSlot {
    fn drop(&mut self) {
        let mut running = self.running.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(count) = running.get_mut(&self.key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                running.remove(&self.key);
            }
        }
    }
}

impl DaemonBrowserHosts {
    /// Hosts that run `ah_binary`'s helpers against the database `database`.
    pub fn new(ah_binary: PathBuf, database: PathBuf) -> Self {
        Self {
            ah_binary,
            database,
            env: Vec::new(),
            current_dir: None,
            store: None,
            daemon_ports: Vec::new(),
            running: Arc::default(),
            handoff_hosts: None,
            kept: Arc::default(),
            ledger: None,
        }
    }

    /// Register every helper in `hosts`, the registry the daemon's proxy of a
    /// handoff's view checks: a handoff a helper raises carries its
    /// attestation (`ah_rest_server::handoff_hosts`).
    pub fn with_handoff_hosts(
        mut self,
        hosts: Arc<ah_rest_server::handoff_hosts::HandoffHosts>,
    ) -> Self {
        self.handoff_hosts = Some(hosts);
        self
    }

    /// Keep the sessions that may have kept instances in `path`, and load
    /// the ones a previous daemon left there: their instances are stopped
    /// once their sessions are found ended.
    pub fn with_ledger(mut self, path: PathBuf) -> Self {
        let loaded: Vec<KeptSession> = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        {
            let mut kept = self.kept.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            for session in loaded {
                kept.insert(
                    (session.org_id.clone(), session.session_id.clone()),
                    session,
                );
            }
        }
        self.ledger = Some(path);
        self
    }

    /// Record that `caller`'s session may keep instances. Called while the
    /// caller holds one of the session's [`HelperSlot`]s, before the helper
    /// that may create an instance starts: [`SessionBrowserHosts::end_session`]
    /// forgets a session only while none of its helpers runs, so an instance
    /// created after the reaper looked is still stopped at its next look, and
    /// one a daemon that dies mid-run leaves behind is in the ledger.
    fn note_kept(&self, caller: &BrowserHostCaller) {
        let mut kept = self.kept.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = (caller.org_id.clone(), caller.session_id.clone());
        if kept.contains_key(&key) {
            return;
        }
        kept.insert(
            key,
            KeptSession {
                org_id: caller.org_id.clone(),
                session_id: caller.session_id.clone(),
            },
        );
        self.save_ledger(&kept);
    }

    /// Write `kept` to the ledger, atomically (a temporary file renamed over
    /// it). A failure is logged: the in-memory record still serves this
    /// daemon.
    fn save_ledger(&self, kept: &std::collections::BTreeMap<(String, String), KeptSession>) {
        let Some(path) = &self.ledger else {
            return;
        };
        let rows: Vec<&KeptSession> = kept.values().collect();
        let written = serde_json::to_vec(&rows).map_err(std::io::Error::other).and_then(|bytes| {
            let partial = path.with_extension("json.partial");
            std::fs::write(&partial, bytes)?;
            std::fs::rename(&partial, path)
        });
        if let Err(error) = written {
            tracing::warn!(path = %path.display(), %error, "could not save the browser session ledger");
        }
    }

    /// The daemon's listener ports (its REST port and its session
    /// listener): the helpers' browsers refuse every request to them on a
    /// local address, so a page a session's script loads outside the
    /// session's sandbox never reaches the daemon ([`DAEMON_PORTS_ENV`]).
    pub fn with_daemon_ports(mut self, ports: impl IntoIterator<Item = u16>) -> Self {
        self.daemon_ports.extend(ports.into_iter().filter(|port| *port != 0));
        self
    }

    /// Count one more helper of `caller`'s session, or refuse it when the
    /// session already has [`MAX_HELPERS_PER_SESSION`] running.
    fn take_slot(
        &self,
        caller: &BrowserHostCaller,
    ) -> std::result::Result<HelperSlot, BrowserHostError> {
        let key = (caller.org_id.clone(), caller.session_id.clone());
        let mut running = self.running.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let count = running.entry(key.clone()).or_insert(0);
        if *count >= MAX_HELPERS_PER_SESSION {
            return Err(BrowserHostError::Busy(format!(
                "this session already has {MAX_HELPERS_PER_SESSION} browser calls running; \
                 wait for one to finish"
            )));
        }
        *count += 1;
        Ok(HelperSlot {
            running: Arc::clone(&self.running),
            key,
        })
    }

    /// Run the helpers in `dir` (embedders and tests; the Electron host is
    /// found relative to it in a source checkout).
    pub fn with_current_dir(mut self, dir: PathBuf) -> Self {
        self.current_dir = Some(dir);
        self
    }

    /// Set `key` for every helper (embedders and tests).
    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    /// The store to withdraw a cancelled run's open handoffs from.
    pub fn with_store(mut self, store: Arc<ah_notification_routing::NotificationStore>) -> Self {
        self.store = Some(store);
        self
    }

    /// [`Self::command`], handed the daemon key of [`Self::database`] when
    /// this process holds it (SDS3 decision 3c,
    /// `ah_local_db::daemon_db_key`): the helper opens that database. Keep
    /// the returned handoff until the child is spawned, then drop it.
    fn keyed_command(
        &self,
        caller: &BrowserHostCaller,
    ) -> std::result::Result<(tokio::process::Command, HelperKeyHandoff), BrowserHostError> {
        // `mut` only for the Unix handoff below; a `cfg` would duplicate the binding.
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut command = self.command(caller);
        #[cfg(unix)]
        let handoff = ah_core::daemon_db_key_handoff::hand_daemon_database_key_to_child(
            command.as_std_mut(),
            &self.database,
        )
        .map_err(|error| {
            BrowserHostError::Unavailable(format!("handing ah browser the database key: {error}"))
        })?;
        #[cfg(not(unix))]
        let handoff = ();
        Ok((command, handoff))
    }

    fn command(&self, caller: &BrowserHostCaller) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(&self.ah_binary);
        for key in HELPER_REMOVED_ENV {
            command.env_remove(key);
        }
        command
            .envs(self.env.iter().map(|(key, value)| (key, value)))
            .env(DAEMON_HOSTED_ENV, "1")
            .env(crate::session_progress::ENV_SESSION_ID, &caller.session_id)
            .env(crate::session_progress::ENV_TENANT_ID, &caller.org_id)
            .env("AH_DAEMON_DB_PATH", &self.database)
            .env(
                DAEMON_PORTS_ENV,
                self.daemon_ports.iter().map(u16::to_string).collect::<Vec<_>>().join(","),
            )
            .env(SESSION_NETWORK_ENV, caller.network.as_env())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(dir) = &self.current_dir {
            command.current_dir(dir);
        }
        command
    }

    /// Run a helper to completion (no stdin), mapping its failures.
    async fn helper(
        &self,
        caller: &BrowserHostCaller,
        args: &[String],
    ) -> std::result::Result<Value, BrowserHostError> {
        let slot = self.take_slot(caller)?;
        self.helper_in_slot(caller, args, slot).await
    }

    /// [`Self::helper`] in a slot the caller already took (and gives up
    /// here): [`SessionBrowserHosts::create_instance`] takes it before it
    /// records the session in [`Self::kept`], so the reaper never forgets a
    /// session while one of its helpers may still create an instance.
    async fn helper_in_slot(
        &self,
        caller: &BrowserHostCaller,
        args: &[String],
        _slot: HelperSlot,
    ) -> std::result::Result<Value, BrowserHostError> {
        let (mut command, key_handoff) = self.keyed_command(caller)?;
        let mut child = command.args(args).spawn().map_err(|error| {
            BrowserHostError::Unavailable(format!("starting ah browser: {error}"))
        })?;
        // Off Unix the handoff is `()` (`HelperKeyHandoff`); on Unix this drop closes our read end.
        #[cfg_attr(not(unix), allow(dropping_copy_types))]
        drop(key_handoff);
        let (read_out, read_err) = read_helper_output(&mut child);
        let status = child.wait().await.map_err(|error| {
            BrowserHostError::Failed(format!("waiting for ah browser: {error}"))
        })?;
        Self::answer(
            &status,
            &helper_output(read_out).await?,
            &helper_output(read_err).await?,
        )
    }

    /// The JSON answer of a helper that exited with `status`.
    fn answer(
        status: &std::process::ExitStatus,
        stdout: &[u8],
        stderr: &[u8],
    ) -> std::result::Result<Value, BrowserHostError> {
        let stderr = crate::browser_handoff::redact_view_tokens(&String::from_utf8_lossy(stderr))
            .into_owned();
        let tail: String = stderr
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("ah browser failed")
            .chars()
            .take(2000)
            .collect();
        if status.code() == Some(EXIT_TEMPFAIL) {
            return Err(BrowserHostError::Conflict(format!(
                "the browser profile is in use by another instance: {tail}"
            )));
        }
        if !status.success() {
            if tail.contains("does not exist") || tail.contains("not found") {
                return Err(BrowserHostError::NotFound(tail));
            }
            if tail.contains("already in use") {
                return Err(BrowserHostError::Conflict(tail));
            }
            return Err(BrowserHostError::Failed(tail));
        }
        let text = String::from_utf8_lossy(stdout);
        let line = text.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or("null");
        let text = if line.trim_start().starts_with('{') && !text.trim_start().starts_with('{') {
            line.to_string()
        } else {
            text.to_string()
        };
        serde_json::from_str(&text)
            .map_err(|error| BrowserHostError::Failed(format!("ah browser's answer: {error}")))
    }

    /// Every alive instance of `caller`'s session, by profile.
    async fn session_instances(
        &self,
        caller: &BrowserHostCaller,
    ) -> std::result::Result<Vec<Value>, BrowserHostError> {
        let listed = self
            .helper(
                caller,
                &["browser", "instance", "list", "--json"].map(str::to_string),
            )
            .await?;
        let prefix = session_prefix(&caller.org_id, &caller.session_id);
        Ok(listed["instances"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| row["name"].as_str().is_some_and(|name| name.starts_with(&prefix)))
            .map(|row| {
                json!({
                    "id": row["id"],
                    "profile": row["profile"],
                    "mode": row["mode"],
                    "headed": row["headed"],
                    "idle_timeout_seconds": row["idle_timeout_seconds"],
                    "last_active_at": row["last_active_at"],
                })
            })
            .collect())
    }

    async fn kill_named(
        &self,
        caller: &BrowserHostCaller,
        name: &str,
    ) -> std::result::Result<Value, BrowserHostError> {
        self.helper(
            caller,
            &[
                "--json".to_string(),
                "browser".to_string(),
                "instance".to_string(),
                "kill".to_string(),
                name.to_string(),
            ],
        )
        .await
    }

    /// Withdraw the handoffs a cancelled run of `caller`'s session on
    /// `profile` left open: the helper that would have withdrawn them was
    /// stopped.
    async fn withdraw_open_handoffs(&self, caller: &BrowserHostCaller, profile: &str) {
        self.withdraw_handoffs(caller, Some(profile)).await;
    }

    /// Withdraw every handoff an ended session left open (its durable
    /// instance's host was stopped under it).
    async fn withdraw_open_handoffs_of_session(&self, caller: &BrowserHostCaller) {
        self.withdraw_handoffs(caller, None).await;
    }

    async fn withdraw_handoffs(&self, caller: &BrowserHostCaller, profile: Option<&str>) {
        let Some(store) = self.store.clone() else {
            return;
        };
        let rows = match ah_notification_routing::session_handoff::open_session_handoffs(
            &store,
            &caller.org_id,
            &caller.session_id,
        )
        .await
        {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(%error, "listing a cancelled run's open handoffs");
                return;
            }
        };
        let registry = ah_notification_routing::SinkRegistry::new();
        registry.register(Arc::new(ah_notification_routing::WebUiInboxSink::new(
            store.clone(),
        )));
        for row in rows.into_iter().filter(|row| {
            profile.is_none_or(|profile| {
                row.payload.extras["handoff"]["profile"].as_str() == Some(profile)
            })
        }) {
            let withdrawn = ah_notification_routing::retract_open_notification(
                &store,
                &registry,
                &caller.org_id,
                row.id,
            )
            .await;
            let scrubbed =
                ah_notification_routing::scrub_person_answer_secret(&store, &caller.org_id, row.id)
                    .await;
            if withdrawn.is_err() || scrubbed.is_err() {
                tracing::warn!(id = %row.id, "could not withdraw a cancelled run's handoff");
            }
        }
    }
}

/// A helper's output stream, read to its end in a task of its own, or an
/// error once it passes [`MAX_HELPER_OUTPUT_BYTES`].
type HelperOutput = tokio::task::JoinHandle<std::result::Result<Vec<u8>, BrowserHostError>>;

/// Read `child`'s stdout and stderr ([`HelperOutput`]). Both are read at
/// once, so a helper never blocks on a full pipe the daemon is not reading.
fn read_helper_output(child: &mut tokio::process::Child) -> (HelperOutput, HelperOutput) {
    fn read(
        stream: Option<impl tokio::io::AsyncRead + Unpin + Send + 'static>,
        what: &'static str,
    ) -> HelperOutput {
        tokio::spawn(async move {
            let mut buffer = Vec::new();
            if let Some(stream) = stream {
                let mut bounded =
                    tokio::io::AsyncReadExt::take(stream, MAX_HELPER_OUTPUT_BYTES + 1);
                tokio::io::AsyncReadExt::read_to_end(&mut bounded, &mut buffer).await.map_err(
                    |error| {
                        BrowserHostError::Failed(format!("reading ah browser's {what}: {error}"))
                    },
                )?;
            }
            if buffer.len() as u64 > MAX_HELPER_OUTPUT_BYTES {
                return Err(BrowserHostError::Failed(format!(
                    "ah browser's {what} passed {MAX_HELPER_OUTPUT_BYTES} bytes"
                )));
            }
            Ok(buffer)
        })
    }
    (
        read(child.stdout.take(), "output"),
        read(child.stderr.take(), "error output"),
    )
}

/// The bytes a [`HelperOutput`] task read.
async fn helper_output(task: HelperOutput) -> std::result::Result<Vec<u8>, BrowserHostError> {
    task.await.map_err(|error| {
        BrowserHostError::Failed(format!("reading ah browser's output: {error}"))
    })?
}

/// Stop helper `child`: SIGTERM, then kill after [`HELPER_STOP_GRACE`].
async fn stop_helper(child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id().and_then(|pid| i32::try_from(pid).ok()) {
        // SAFETY: `kill(2)` on our own child's pid, which `child` still owns
        // (it has not been waited for), so it cannot have been reused.
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
        if tokio::time::timeout(HELPER_STOP_GRACE, child.wait()).await.is_ok() {
            return;
        }
    }
    let _ = child.kill().await;
}

#[async_trait]
impl SessionBrowserHosts for DaemonBrowserHosts {
    async fn run(
        &self,
        caller: &BrowserHostCaller,
        request: BrowserRunRequest,
        cancel: CancellationToken,
    ) -> std::result::Result<Value, BrowserHostError> {
        let _slot = self.take_slot(caller)?;
        // Any run may leave an instance behind (a `--new` run keeps it; a
        // run cancelled when its session ends or a daemon that dies mid-run
        // may leave the one it was creating), so the session is recorded
        // before the helper starts, not after it answers.
        self.note_kept(caller);
        let name = session_instance_name(&caller.org_id, &caller.session_id, &request.profile);
        let profile = request.profile.clone();
        let keep = request.keep;
        // Whether the instance outlives this run anyway: a cancelled run
        // removes only an instance it created for itself.
        let existed = self
            .session_instances(caller)
            .await?
            .iter()
            .any(|row| row["profile"].as_str() == Some(profile.as_str()));
        let body = serde_json::to_vec(&InternalRunRequest {
            instance_name: name.clone(),
            run: request,
        })
        .map_err(|error| BrowserHostError::Invalid(error.to_string()))?;
        // The helper's registration lives as long as this call: a handoff it
        // raises is proxied only while it runs.
        let registration = self
            .handoff_hosts
            .as_ref()
            .map(|hosts| hosts.register_helper(&caller.org_id, &caller.session_id));
        let (mut command, key_handoff) = self.keyed_command(caller)?;
        if let Some(registration) = &registration {
            command.envs(registration.env());
        }
        let mut child = command
            .args(["browser", "internal-run"])
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|error| {
                BrowserHostError::Unavailable(format!("starting ah browser: {error}"))
            })?;
        // Off Unix the handoff is `()` (`HelperKeyHandoff`); on Unix this drop closes our read end.
        #[cfg_attr(not(unix), allow(dropping_copy_types))]
        drop(key_handoff);
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(&body)
                .await
                .map_err(|error| BrowserHostError::Failed(format!("sending the run: {error}")))?;
        }
        let (read_out, read_err) = read_helper_output(&mut child);
        let status = tokio::select! {
            status = child.wait() => status,
            _ = cancel.cancelled() => {
                stop_helper(&mut child).await;
                self.withdraw_open_handoffs(caller, &profile).await;
                if !keep && !existed {
                    let _ = self.kill_named(caller, &name).await;
                }
                return Err(BrowserHostError::Failed(
                    "the session went away (it ended, or its connection closed); the run was \
                     stopped"
                        .to_string(),
                ));
            }
        }
        .map_err(|error| BrowserHostError::Failed(format!("waiting for ah browser: {error}")))?;
        let stdout = helper_output(read_out).await?;
        let stderr = helper_output(read_err).await?;
        let outcome = Self::answer(&status, &stdout, &stderr)?;
        drop(registration);
        if let Some(error) = outcome.get("error").filter(|error| !error.is_null()) {
            let message = error["message"].as_str().unwrap_or_default().to_string();
            return Err(match error["code"].as_str() {
                Some("PROFILE_NOT_READY") => BrowserHostError::NotFound(message),
                Some("INVALID_ARGUMENT") => BrowserHostError::Invalid(message),
                _ => BrowserHostError::Failed(message),
            });
        }
        Ok(outcome)
    }

    async fn create_instance(
        &self,
        caller: &BrowserHostCaller,
        request: BrowserInstanceRequest,
    ) -> std::result::Result<Value, BrowserHostError> {
        let name = session_instance_name(&caller.org_id, &caller.session_id, &request.profile);
        let mut args: Vec<String> = ["browser", "instance", "new", "--json", "--profile"]
            .map(str::to_string)
            .to_vec();
        args.push(request.profile.clone());
        args.push("--name".to_string());
        args.push(name);
        if let Some(idle) = request.idle_timeout_secs {
            args.push("--idle-timeout".to_string());
            args.push(idle.to_string());
        }
        if request.headed {
            args.push("--headed".to_string());
        }
        if let Some(viewport) = request.viewport {
            args.push("--viewport-size".to_string());
            args.push(format!("{}x{}", viewport.width, viewport.height));
        }
        let slot = self.take_slot(caller)?;
        self.note_kept(caller);
        let created = self.helper_in_slot(caller, &args, slot).await?;
        Ok(json!({
            "id": created["id"],
            "profile": created["profile"],
            "mode": created["mode"],
            "headed": created["headed"],
            "idle_timeout_seconds": created["idle_timeout_seconds"],
        }))
    }

    async fn list_instances(
        &self,
        caller: &BrowserHostCaller,
    ) -> std::result::Result<Value, BrowserHostError> {
        Ok(json!({ "instances": self.session_instances(caller).await? }))
    }

    async fn kill_instance(
        &self,
        caller: &BrowserHostCaller,
        profile: &str,
    ) -> std::result::Result<Value, BrowserHostError> {
        let name = session_instance_name(&caller.org_id, &caller.session_id, profile);
        let killed = self.kill_named(caller, &name).await?;
        if killed["killed"].as_array().is_some_and(Vec::is_empty) {
            return Err(BrowserHostError::NotFound(format!(
                "this session has no instance of browser profile {profile}"
            )));
        }
        Ok(json!({ "killed": [profile] }))
    }

    fn sessions_with_instances(&self) -> Vec<BrowserHostCaller> {
        let kept = self.kept.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        kept.values()
            .map(|session| BrowserHostCaller {
                session_id: session.session_id.clone(),
                org_id: session.org_id.clone(),
                // Only listed and stopped, never browsed.
                network: SessionBrowserNetwork::None,
            })
            .collect()
    }

    async fn end_session(
        &self,
        caller: &BrowserHostCaller,
    ) -> std::result::Result<(), BrowserHostError> {
        let prefix = session_prefix(&caller.org_id, &caller.session_id);
        let listed = self
            .helper(
                caller,
                &["browser", "instance", "list", "--json"].map(str::to_string),
            )
            .await?;
        for name in listed["instances"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| row["name"].as_str())
            .filter(|name| name.starts_with(&prefix))
        {
            self.kill_named(caller, name).await?;
        }
        self.withdraw_open_handoffs_of_session(caller).await;
        let key = (caller.org_id.clone(), caller.session_id.clone());
        let mut kept = self.kept.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // A helper of the session still running (a run being stopped, an
        // `instance new` that passed its check just before the end) may yet
        // leave an instance: the session stays remembered, and the next look
        // stops it. Checked under the `kept` lock, which `note_kept` takes
        // only after its caller holds a slot, so no helper slips between.
        if self
            .running
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
            .is_some_and(|count| *count > 0)
        {
            return Err(BrowserHostError::Busy(
                "the ended session still has a browser helper running".to_string(),
            ));
        }
        kept.remove(&key);
        self.save_ledger(&kept);
        Ok(())
    }
}

/// The parent's side of a helper's daemon key handoff
/// ([`DaemonBrowserHosts::keyed_command`]).
#[cfg(unix)]
type HelperKeyHandoff = Option<ah_core::daemon_db_key_handoff::ChildKeyHandoff>;
#[cfg(not(unix))]
type HelperKeyHandoff = ();

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_names_keep_sessions_and_organizations_apart() {
        let a = session_instance_name("org", "session-a", "acme");
        assert!(a.starts_with("ahs-") && a.ends_with("-acme"));
        assert_eq!(a, session_instance_name("org", "session-a", "acme"));
        assert_ne!(a, session_instance_name("org", "session-b", "acme"));
        assert_ne!(a, session_instance_name("other", "session-a", "acme"));
        // A session id cannot be crafted to share another's prefix by
        // moving bytes across the organization/session boundary.
        assert_ne!(session_prefix("org", "a\0b"), session_prefix("org\0a", "b"));
        assert!(
            !session_instance_name("org", "s", "acme").starts_with(&session_prefix("org", "t"))
        );
    }

    #[test]
    fn the_listener_root_is_found_from_either_spelling() {
        for (base, root) in [
            ("http://127.0.0.1:4100/api/v1", "http://127.0.0.1:4100/"),
            ("http://127.0.0.1:4100/api/v1/", "http://127.0.0.1:4100/"),
            ("http://127.0.0.1:4100", "http://127.0.0.1:4100/"),
            ("http://10.0.2.2:4100/api/v1", "http://10.0.2.2:4100/"),
        ] {
            assert_eq!(listener_root(base).unwrap(), root, "{base}");
        }
        assert!(listener_root("not a url").is_err());
    }

    #[test]
    fn the_token_is_not_in_the_debug_form() {
        let client =
            SessionBrowserClient::new("http://127.0.0.1:1/api/v1", Zeroizing::new("s3cr3t".into()))
                .unwrap();
        assert!(!format!("{client:?}").contains("s3cr3t"));
    }

    #[test]
    fn an_execution_round_trips_with_its_artifact_bytes() {
        let execution = BrowserScriptExecution {
            result: Some(json!({ "ok": true })),
            artifacts: vec![BrowserRpcArtifact {
                name: "shot".into(),
                path: "shot.png".into(),
                mime: "image/png".into(),
                bytes: 3,
                body_base64: Some("AAEC".into()),
            }],
            events: vec![json!({ "type": "handoff", "outcome": "done" })],
            error: None,
        };
        let back = execution_from_json(&execution_json(&execution)).unwrap();
        assert_eq!(back.result, execution.result);
        assert_eq!(back.artifacts[0].body_base64.as_deref(), Some("AAEC"));
        assert_eq!(back.events, execution.events);
        assert!(back.error.is_none());
    }

    #[test]
    fn a_session_runs_a_bounded_number_of_helpers() {
        let hosts = DaemonBrowserHosts::new(PathBuf::from("ah"), PathBuf::from("db"));
        let caller = |session: &str| BrowserHostCaller {
            session_id: session.to_string(),
            org_id: "org".to_string(),
            network: SessionBrowserNetwork::Public,
        };
        let mut held: Vec<HelperSlot> = (0..MAX_HELPERS_PER_SESSION)
            .map(|_| hosts.take_slot(&caller("a")).expect("within the bound"))
            .collect();
        assert!(matches!(
            hosts.take_slot(&caller("a")),
            Err(BrowserHostError::Busy(_))
        ));
        // Another session has its own bound.
        let other = hosts.take_slot(&caller("b")).expect("another session");
        // A finished helper frees its slot.
        held.pop();
        held.push(hosts.take_slot(&caller("a")).expect("a freed slot"));
        drop(held);
        drop(other);
        assert!(
            hosts.running.lock().unwrap().is_empty(),
            "every slot is returned"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_helper_that_prints_without_bound_is_a_failure() {
        let mut child = tokio::process::Command::new("/bin/sh")
            .args([
                "-c",
                &format!("head -c {} /dev/zero", MAX_HELPER_OUTPUT_BYTES + 10),
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("sh");
        let (out, err) = read_helper_output(&mut child);
        let _ = child.wait().await;
        assert!(matches!(
            out.await.expect("join"),
            Err(BrowserHostError::Failed(_))
        ));
        assert!(err.await.expect("join").expect("stderr").is_empty());
    }

    #[test]
    fn the_helpers_are_told_the_daemons_ports() {
        let hosts = DaemonBrowserHosts::new(PathBuf::from("ah"), PathBuf::from("db"))
            .with_daemon_ports([4100, 0, 4101]);
        let caller = BrowserHostCaller {
            session_id: "s".to_string(),
            org_id: "o".to_string(),
            network: SessionBrowserNetwork::Public,
        };
        let env_of = |caller: &BrowserHostCaller, name: &str| {
            hosts
                .command(caller)
                .as_std()
                .get_envs()
                .find(|(key, _)| *key == name)
                .and_then(|(_, value)| value)
                .map(|value| value.to_string_lossy().into_owned())
        };
        assert_eq!(
            env_of(&caller, DAEMON_PORTS_ENV).as_deref(),
            Some("4100,4101")
        );
        // The session's network goes with every helper.
        assert_eq!(
            env_of(&caller, SESSION_NETWORK_ENV).as_deref(),
            Some("public")
        );
        let offline = BrowserHostCaller {
            network: SessionBrowserNetwork::None,
            ..caller.clone()
        };
        assert_eq!(
            env_of(&offline, SESSION_NETWORK_ENV).as_deref(),
            Some("none")
        );
    }

    /// A session that kept an instance is remembered across a restart of
    /// the daemon (the ledger), so its instances are still stopped when it is
    /// found ended; a malformed ledger is no ledger.
    #[test]
    fn the_sessions_with_instances_survive_a_daemon_restart() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ledger = dir.path().join("browser-session-instances.json");
        let hosts = DaemonBrowserHosts::new(PathBuf::from("ah"), PathBuf::from("db"))
            .with_ledger(ledger.clone());
        let caller = BrowserHostCaller {
            session_id: "s".to_string(),
            org_id: "o".to_string(),
            network: SessionBrowserNetwork::Public,
        };
        hosts.note_kept(&caller);
        hosts.note_kept(&caller);
        let restarted = DaemonBrowserHosts::new(PathBuf::from("ah"), PathBuf::from("db"))
            .with_ledger(ledger.clone());
        let listed = restarted.sessions_with_instances();
        assert_eq!(listed.len(), 1);
        assert_eq!(
            (listed[0].org_id.as_str(), listed[0].session_id.as_str()),
            ("o", "s")
        );
        std::fs::write(&ledger, b"not json").unwrap();
        let broken =
            DaemonBrowserHosts::new(PathBuf::from("ah"), PathBuf::from("db")).with_ledger(ledger);
        assert!(broken.sessions_with_instances().is_empty());
    }

    /// A stand-in `ah` whose every helper call answers an empty instance
    /// listing (`browser instance list --json`), which is also a run's
    /// answer without an error.
    #[cfg(unix)]
    fn stand_in_ah(dir: &std::path::Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let path = dir.join("ah");
        std::fs::write(
            &path,
            "#!/bin/sh\ncat > /dev/null\nprintf '{\"instances\":[]}\\n'\n",
        )
        .expect("stand-in ah");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        path
    }

    /// Review of AQ6 (instances outlive the session): a run records its
    /// session before its helper starts, whatever it answers, so a `--new`
    /// run stopped when its session ends (its answer never read) still has
    /// its instance reaped; and an ended session is forgotten only once none
    /// of its helpers runs, so an instance a helper is still creating is
    /// stopped at the reaper's next look.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_ended_session_is_forgotten_only_once_its_helpers_are_gone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let hosts = DaemonBrowserHosts::new(stand_in_ah(dir.path()), PathBuf::from("db"))
            .with_ledger(dir.path().join("browser-session-instances.json"));
        let caller = BrowserHostCaller {
            session_id: "s".to_string(),
            org_id: "o".to_string(),
            network: SessionBrowserNetwork::Public,
        };
        let request: BrowserRunRequest = serde_json::from_value(json!({
            "profile": "acme",
            "script": "return 1;",
            "timeout_ms": 1000,
        }))
        .expect("run request");
        hosts
            .run(&caller, request, CancellationToken::new())
            .await
            .expect("the stand-in run");
        let listed = |hosts: &DaemonBrowserHosts| {
            hosts
                .sessions_with_instances()
                .into_iter()
                .map(|caller| caller.session_id)
                .collect::<Vec<_>>()
        };
        assert_eq!(listed(&hosts), ["s"], "a run records its session");

        let creating = hosts.take_slot(&caller).expect("a slot");
        assert!(matches!(
            hosts.end_session(&caller).await,
            Err(BrowserHostError::Busy(_))
        ));
        assert_eq!(
            listed(&hosts),
            ["s"],
            "a session with a helper running is not forgotten"
        );
        drop(creating);
        hosts.end_session(&caller).await.expect("end the session");
        assert!(listed(&hosts).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_helper_that_finds_the_profile_busy_is_a_conflict() {
        use std::os::unix::process::ExitStatusExt;
        let busy = std::process::ExitStatus::from_raw(EXIT_TEMPFAIL << 8);
        assert!(matches!(
            DaemonBrowserHosts::answer(
                &busy,
                b"",
                b"Browser profile 'acme' already has an alive instance: b-1"
            ),
            Err(BrowserHostError::Conflict(_))
        ));
        let missing = std::process::ExitStatus::from_raw(1 << 8);
        assert!(matches!(
            DaemonBrowserHosts::answer(
                &missing,
                b"",
                b"Error: browser profile 'x' does not exist on the daemon's host"
            ),
            Err(BrowserHostError::NotFound(_))
        ));
        let ok = std::process::ExitStatus::from_raw(0);
        assert_eq!(
            DaemonBrowserHosts::answer(
                &ok,
                b"Created browser instance: b-1\n{\"id\":\"b-1\"}\n",
                b""
            )
            .unwrap()["id"],
            "b-1"
        );
    }
}
