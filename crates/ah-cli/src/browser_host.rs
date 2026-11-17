// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
#![allow(clippy::disallowed_methods)] // the host writes diagnostics nobody else reads

//! The durable Electron host behind an `ah browser` instance.
//!
//! `specs/Browser-Automation/Browser-Command.md` § Instance Lifecycle: an
//! instance is a long-lived Electron automation host bound to one profile,
//! and every per-page command that targets it acts on its one open page.
//! `ah browser instance new` (and `--new` on a per-page command) starts the
//! hidden `ah browser internal-host --durable`, which
//!
//! 1. waits for the instance's registration,
//! 2. launches the Electron automation host and opens one page
//!    (`sessionOpen` with `keepOpen`, visible when the instance is headed),
//! 3. listens on a loopback TCP port guarded by a random token and publishes
//!    both in the instance's host-state file `<registry-dir>/<id>.host`
//!    (mode 0600, beside the registration),
//! 4. runs the scripts the per-page commands send, one at a time, on that
//!    page, so a page the person signed in on is the page the agent drives
//!    next ([`HostRequestBody::Eval`]),
//! 5. shuts Electron down when the instance is killed (SIGTERM), reaped as
//!    idle, or removed from the registry, and exits when Electron does.
//!
//! The wire protocol is one JSON line each way per connection. A command
//! that cannot reach the host fails; it never falls back to a separate
//! Electron, which could not see the instance's page.
//!
//! **Handoffs through the host.** A script's `ah.requestHumanAttention`
//! (`specs/Browser-Automation/Browser-Command.md` § "Handing the page to a
//! person") makes the Electron host send a JSON-RPC 2.0 request back over its
//! stdio link (<https://www.jsonrpc.org/specification>). In a per-command run
//! the `ah` that spawned Electron answers it; here Electron is the durable
//! host's child, so the host forwards it to the `ah` that sent the script.
//! An `eval` request that sets [`EvalRequest::host_calls`] keeps its
//! connection open in both directions until the final [`HostResponse`] line:
//! the host writes each of Electron's requests and notifications as a
//! [`ForwardedLine::HostCall`] line, and the caller answers requests with
//! [`ForwardedLine::HostReply`] lines, which the host relays to Electron. The
//! caller's `HandoffBroker` (`browser_handoff`) does all the handoff work
//! (inbox request, reaper pause, measurements, withdrawal), exactly as in a
//! per-command run; the host only relays. A caller that disconnects while a
//! forwarded request is pending gets it rejected with `HANDOFF_CANCELLED`, so
//! the script's promise settles and its remote view closes.
//!
//! The extension is backward compatible without a schema bump: an older host
//! ignores the unknown `host_calls` field and never advertises the
//! capability to Electron, and an older caller never sets it; either way the
//! script's call fails at once with `HANDOFF_UNAVAILABLE`, never a hang.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ah_automation_sessions::{EntityKind, Registry, registry_dir};
use anyhow::{Context, Result, anyhow, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::cloud_coding::ElectronRpcClient;

/// Version of the host-state file and wire protocol below.
pub(crate) const HOST_STATE_SCHEMA: u32 = 1;
/// The `rpc_endpoint` scheme of an instance served by a durable host.
pub(crate) const DURABLE_ENDPOINT_SCHEME: &str = "ah-browser-host";
/// The `rpc_endpoint` scheme of a keepalive-only instance (per-command
/// Electron; the test script backends and implicit auto-creation).
pub(crate) const LIFECYCLE_ENDPOINT_SCHEME: &str = "local-lifecycle-host";
/// How long `instance new` waits for the host to report ready by default:
/// Electron start-up (bounded at 30 s by the client) plus `sessionOpen`.
const DEFAULT_HOST_READY_TIMEOUT_SECS: u64 = 90;
const HOST_READY_TIMEOUT_ENV: &str = "AH_BROWSER_HOST_READY_TIMEOUT_SECS";
/// `sessionOpen`'s navigation bound for the initial `about:blank` page.
const SESSION_OPEN_TIMEOUT: Duration = Duration::from_secs(60);
/// The Electron client's own bound on becoming ready.
const ELECTRON_READY_TIMEOUT: Duration = Duration::from_secs(30);
/// Extra time the host waits past a script's own deadline for Electron's
/// typed answer (matches the per-command path's grace).
const EVAL_RESPONSE_GRACE: Duration = Duration::from_secs(2);
/// A client must send its request line within this after connecting.
const REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(10);
/// How often the host checks for kill, idle reaping and Electron's exit.
const HOUSEKEEPING_INTERVAL: Duration = Duration::from_millis(100);
/// The bound on `instance info`'s current-URL query.
const STATUS_QUERY_TIMEOUT: Duration = Duration::from_secs(5);

/// Everything `internal-host --durable` needs to open the instance's page.
#[derive(Debug, Clone)]
pub(crate) struct DurableHostConfig {
    pub(crate) id: String,
    pub(crate) profile_root: PathBuf,
    pub(crate) headed: bool,
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// 0 disables idle reaping.
    pub(crate) idle_timeout: Duration,
    /// The profile's normalized site modes (`None`: unrestricted), sent with
    /// `sessionOpen` and compared with every command's own reading.
    pub(crate) site_modes: Option<Value>,
}

/// What the host published about itself, `<registry-dir>/<id>.host`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct HostStateFile {
    pub(crate) schema: u32,
    pub(crate) instance_id: String,
    pub(crate) state: HostState,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub(crate) enum HostState {
    /// The page is open and the host accepts commands.
    Ready(HostEndpoint),
    /// The Electron host did not confirm `keepOpen` (it predates durable
    /// instances): the instance stays a keepalive and every command starts
    /// its own Electron, as before.
    PerCommand { reason: String },
    /// Start-up failed; `instance new` reports `message` and cleans up.
    Failed { message: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct HostEndpoint {
    pub(crate) port: u16,
    pub(crate) token: String,
    pub(crate) host_pid: u32,
    pub(crate) electron_pid: u32,
    pub(crate) headed: bool,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct HostRequest {
    schema: u32,
    token: String,
    request: HostRequestBody,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "kebab-case")]
pub(crate) enum HostRequestBody {
    /// Run an AH Browser script on the instance's current page
    /// (`sessionEvalScript`).
    Eval(Box<EvalRequest>),
    /// The page's current URL, for `instance info`.
    Status,
}

/// A script for the instance's current page ([`HostRequestBody::Eval`]).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct EvalRequest {
    pub(crate) script: String,
    pub(crate) profile: Value,
    pub(crate) options: Value,
    /// The command's reading of the profile's site modes; a host opened
    /// under different modes refuses rather than enforce stale ones.
    pub(crate) site_modes: Option<Value>,
    pub(crate) timeout_ms: u64,
    /// The caller answers Electron's own requests during the run
    /// (`ah.requestHumanAttention`), forwarded over this connection (module
    /// docs, "Handoffs through the host"). Absent (an older caller) means
    /// it does not.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) host_calls: bool,
}

/// A line other than the request and the final [`HostResponse`] on an
/// `eval` connection with [`EvalRequest::host_calls`] set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ForwardedLine {
    /// Host to caller: one JSON-RPC request or notification Electron sent.
    HostCall(Value),
    /// Caller to host: the JSON-RPC response to a forwarded request.
    HostReply(Value),
}

/// What a connection's reader thread saw.
enum LinkEvent {
    Line(String),
    /// End of stream or a read error: the peer is gone.
    Closed,
}

/// Read `reader`'s lines on a thread of their own, so the side that owns the
/// connection can wait on them with a timeout without losing a partial line.
fn spawn_line_reader<R: BufRead + Send + 'static>(
    mut reader: R,
) -> std::sync::mpsc::Receiver<LinkEvent> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => {
                    let _ = tx.send(LinkEvent::Closed);
                    return;
                }
                Ok(_) => {
                    if tx.send(LinkEvent::Line(line)).is_err() {
                        return;
                    }
                }
            }
        }
    });
    rx
}

fn write_line(writer: &mut impl Write, value: &impl Serialize) -> Result<()> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    writer.write_all(&line)?;
    writer.flush()?;
    Ok(())
}

/// The host's end of a forwarding connection: the [`HostCallHandler`] the
/// Electron client's `sessionEvalScript` loop drives. Electron's requests go
/// to the caller; the caller's replies come back through
/// [`HostCallHandler::take_responses`], which the loop polls every
/// `HOST_CALL_POLL`.
///
/// [`HostCallHandler`]: crate::cloud_coding::HostCallHandler
pub(crate) struct CallerLink<W: Write> {
    writer: std::sync::Mutex<W>,
    events: std::sync::Mutex<std::sync::mpsc::Receiver<LinkEvent>>,
    /// Ids (as JSON text) of forwarded requests the caller has not answered.
    pending: std::sync::Mutex<Vec<(String, Value)>>,
    closed: AtomicBool,
}

impl<W: Write> CallerLink<W> {
    fn new(writer: W, events: std::sync::mpsc::Receiver<LinkEvent>) -> Self {
        Self {
            writer: std::sync::Mutex::new(writer),
            events: std::sync::Mutex::new(events),
            pending: std::sync::Mutex::new(Vec::new()),
            closed: AtomicBool::new(false),
        }
    }

    fn send(&self, line: &ForwardedLine) -> bool {
        if self.closed.load(Ordering::SeqCst) {
            return false;
        }
        let mut writer = self.writer.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if write_line(&mut *writer, line).is_err() {
            self.closed.store(true, Ordering::SeqCst);
            return false;
        }
        true
    }

    /// The rejection of a request the caller can no longer answer.
    fn cancelled(id: Value) -> Value {
        crate::browser_handoff::rpc_error(
            id,
            crate::browser_handoff::HANDOFF_RPC_ERROR,
            "the `ah` that sent this script disconnected from the browser instance host",
            Some("HANDOFF_CANCELLED"),
        )
    }
}

impl<W: Write> crate::cloud_coding::HostCallHandler for CallerLink<W> {
    fn on_host_request(&self, id: Value, method: &str, params: Value) -> Option<Value> {
        let call = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let key = id.to_string();
        // Recorded before the write: a reply can only come after it.
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push((key.clone(), id.clone()));
        if self.send(&ForwardedLine::HostCall(call)) {
            return None;
        }
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|(pending, _)| *pending != key);
        Some(Self::cancelled(id))
    }

    fn on_host_notification(&self, method: &str, params: &Value) {
        let call = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        let _ = self.send(&ForwardedLine::HostCall(call));
    }

    fn take_responses(&self) -> Vec<Value> {
        let mut replies = Vec::new();
        {
            let events = self.events.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            loop {
                match events.try_recv() {
                    Ok(LinkEvent::Line(line)) => {
                        let Ok(ForwardedLine::HostReply(reply)) =
                            serde_json::from_str::<ForwardedLine>(line.trim())
                        else {
                            tracing::debug!(
                                "ignoring a malformed line from the browser host's caller"
                            );
                            continue;
                        };
                        // Only answers to requests Electron actually made go
                        // through; anything else is dropped.
                        let key = reply.get("id").map(Value::to_string).unwrap_or_default();
                        let mut pending =
                            self.pending.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                        if let Some(index) = pending.iter().position(|(id, _)| *id == key) {
                            pending.remove(index);
                            replies.push(reply);
                        }
                    }
                    Ok(LinkEvent::Closed) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        self.closed.store(true, Ordering::SeqCst);
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                }
            }
        }
        if self.closed.load(Ordering::SeqCst) {
            let pending = std::mem::take(
                &mut *self.pending.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
            );
            replies.extend(pending.into_iter().map(|(_, id)| Self::cancelled(id)));
        }
        replies
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct HostResponse {
    pub(crate) ok: bool,
    /// For `eval`: the `sessionEvalScript` result
    /// (`{ result, artifacts, events, error }`). For `status`:
    /// `{ current_url, headed }`.
    #[serde(default)]
    pub(crate) value: Option<Value>,
    #[serde(default)]
    pub(crate) warnings: Vec<String>,
    #[serde(default)]
    pub(crate) error: Option<HostError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct HostError {
    pub(crate) code: String,
    pub(crate) message: String,
}

impl HostResponse {
    fn failure(code: &str, message: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: Some(HostError {
                code: code.to_string(),
                message: message.into(),
            }),
            ..Self::default()
        }
    }
}

/// Parse an instance's `rpc_endpoint`: whether a durable host serves it and
/// whether its window is shown. Unknown or missing endpoints are
/// keepalive-only and headless.
pub(crate) fn endpoint_mode(rpc_endpoint: Option<&str>) -> (bool, bool) {
    let Some(endpoint) = rpc_endpoint else {
        return (false, false);
    };
    let durable = endpoint.starts_with(&format!("{DURABLE_ENDPOINT_SCHEME}://"));
    let headed = endpoint
        .split_once('?')
        .map(|(_, query)| query.split('&').any(|pair| pair == "headed=true"))
        .unwrap_or(false);
    (durable, headed)
}

/// The `rpc_endpoint` recorded for a new instance.
pub(crate) fn endpoint_for(durable: bool, profile_root: &Path, headed: bool) -> String {
    let scheme = if durable {
        DURABLE_ENDPOINT_SCHEME
    } else {
        LIFECYCLE_ENDPOINT_SCHEME
    };
    format!("{scheme}://{}?headed={headed}", profile_root.display())
}

pub(crate) fn host_state_path(id: &str) -> Result<PathBuf> {
    Ok(registry_dir(EntityKind::Browser)?.join(format!("{id}.host")))
}

pub(crate) fn read_host_state(id: &str) -> Result<Option<HostStateFile>> {
    let path = host_state_path(id)?;
    let body = match fs::read(&path) {
        Ok(body) => body,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
    };
    let file: HostStateFile = serde_json::from_slice(&body)
        .with_context(|| format!("parsing browser host state {}", path.display()))?;
    if file.schema != HOST_STATE_SCHEMA || file.instance_id != id {
        bail!(
            "browser host state {} is for another instance or schema",
            path.display()
        );
    }
    Ok(Some(file))
}

pub(crate) fn remove_host_state(id: &str) {
    if let Ok(path) = host_state_path(id) {
        let _ = fs::remove_file(path);
    }
}

/// Write the host-state file atomically, readable only by its owner: it
/// carries the token that lets a process drive the signed-in page.
fn write_host_state(id: &str, state: HostState) -> Result<()> {
    let path = host_state_path(id)?;
    let tmp = path.with_extension("host.tmp");
    let body = serde_json::to_vec_pretty(&HostStateFile {
        schema: HOST_STATE_SCHEMA,
        instance_id: id.to_string(),
        state,
    })?;
    // O_EXCL: never write through a file or symlink planted at the temp path
    // (Automation-Session-Lifecycle.md, discovery-file hardening).
    let _ = fs::remove_file(&tmp);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
    file.write_all(&body)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, &path).with_context(|| format!("publishing {}", path.display()))?;
    Ok(())
}

/// Publish a start-up failure for `instance new` to report.
pub(crate) fn publish_failure(id: &str, err: &anyhow::Error) {
    let _ = write_host_state(
        id,
        HostState::Failed {
            message: format!("{err:#}"),
        },
    );
}

fn host_ready_timeout() -> Result<Duration> {
    let seconds = match std::env::var(HOST_READY_TIMEOUT_ENV) {
        Ok(raw) if !raw.trim().is_empty() => raw
            .trim()
            .parse::<u64>()
            .with_context(|| format!("{HOST_READY_TIMEOUT_ENV} must be a positive integer"))?,
        _ => DEFAULT_HOST_READY_TIMEOUT_SECS,
    };
    if seconds == 0 {
        bail!("{HOST_READY_TIMEOUT_ENV} must be greater than zero");
    }
    Ok(Duration::from_secs(seconds))
}

/// Wait until the durable host behind instance `id` (process `host`)
/// publishes its state; an exit or silence past the timeout is a failure.
pub(crate) fn wait_for_host_state(id: &str, host: &mut Child) -> Result<HostState> {
    let timeout = host_ready_timeout()?;
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(file) = read_host_state(id)? {
            return Ok(file.state);
        }
        if let Some(status) = host.try_wait().context("checking browser host")? {
            bail!("browser instance host exited before its page was ready ({status})");
        }
        if Instant::now() >= deadline {
            bail!(
                "browser instance host did not open its page within {}s \
                 (raise {HOST_READY_TIMEOUT_ENV} on a slow machine)",
                timeout.as_secs()
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn random_token() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// `sessionOpen` options for the instance's page.
pub(crate) fn durable_session_options(config: &DurableHostConfig) -> Value {
    let mut options = json!({
        "headless": !config.headed,
        "startUrl": "about:blank",
        "timeout": SESSION_OPEN_TIMEOUT.as_millis() as u64,
        "width": config.width,
        "height": config.height,
        "keepOpen": true,
    });
    if let Some(site_modes) = config.site_modes.as_ref() {
        options["siteModes"] = site_modes.clone();
    }
    options
}

/// The running host: the Electron client, its display session and the page.
struct LiveHost {
    config: DurableHostConfig,
    client: ElectronRpcClient,
    // Kept alive for Electron's lifetime: on Linux it owns the nested
    // compositor a headless machine renders into.
    _display: crate::display_session::DisplaySession,
    page_id: String,
}

impl LiveHost {
    fn start(config: DurableHostConfig) -> Result<std::result::Result<Self, String>> {
        let electron = ah_core::nodejs_interpreter::find_electron_for_automation()
            .context("finding Electron automation host")?;
        let display = crate::display_session::DisplaySession::ensure()
            .context("ensuring display session for Electron")?;
        let mut client = ElectronRpcClient::spawn(&electron, &config.profile_root, &display)?;
        client.wait_for_ready(ELECTRON_READY_TIMEOUT)?;
        let opened = client.call_session_open(
            &config.profile_root,
            durable_session_options(&config),
            Instant::now() + SESSION_OPEN_TIMEOUT + EVAL_RESPONSE_GRACE,
        )?;
        if !opened.keep_open {
            let _ = client.shutdown();
            return Ok(Err(format!(
                "the Electron automation host at {} predates durable browser instances \
                 (it would close the page after its session timeout); each command starts \
                 its own Electron instead. Update the Agent Harbor app (or rebuild \
                 electron-app) to keep one page open across commands",
                electron.binary_path.display()
            )));
        }
        Ok(Ok(Self {
            config,
            client,
            _display: display,
            page_id: opened.instance_id,
        }))
    }

    fn reopen_page(&mut self) -> Result<()> {
        let opened = self.client.call_session_open(
            &self.config.profile_root,
            durable_session_options(&self.config),
            Instant::now() + SESSION_OPEN_TIMEOUT + EVAL_RESPONSE_GRACE,
        )?;
        self.page_id = opened.instance_id;
        Ok(())
    }

    /// Run `script` on the page. `host_calls` relays Electron's own requests
    /// to the caller ([`CallerLink`]); `None` makes `ah.requestHumanAttention`
    /// fail at once (`HANDOFF_UNAVAILABLE`), as for a caller that cannot
    /// answer.
    fn eval(
        &mut self,
        script: &str,
        profile: &Value,
        options: &Value,
        timeout: Duration,
        host_calls: Option<&dyn crate::cloud_coding::HostCallHandler>,
    ) -> Result<Value> {
        let request = json!({ "script": script, "profile": profile, "options": options });
        self.client.call_session_eval(
            &self.page_id,
            &request,
            Instant::now() + timeout + EVAL_RESPONSE_GRACE,
            host_calls,
        )
    }

    fn handle(
        &mut self,
        body: HostRequestBody,
        registry: &Registry,
        host_calls: Option<&dyn crate::cloud_coding::HostCallHandler>,
    ) -> HostResponse {
        match body {
            HostRequestBody::Eval(request) => {
                let EvalRequest {
                    script,
                    profile,
                    options,
                    site_modes,
                    timeout_ms,
                    host_calls: _,
                } = *request;
                if let Some(refusal) = eval_options_refusal(&options) {
                    return refusal;
                }
                if site_modes != self.config.site_modes {
                    return HostResponse::failure(
                        "PROFILE_NOT_READY",
                        format!(
                            "the site modes of this instance's profile changed after instance {} \
                             started; kill it and create a new one to apply them",
                            self.config.id
                        ),
                    );
                }
                let _ = registry.touch(&self.config.id);
                let timeout = Duration::from_millis(timeout_ms);
                let mut warnings = Vec::new();
                let mut result = self.eval(&script, &profile, &options, timeout, host_calls);
                if result.as_ref().is_ok_and(page_was_closed) {
                    // The person closed the window. Open a fresh one so the
                    // instance keeps serving commands; its page starts blank.
                    match self.reopen_page() {
                        Ok(()) => {
                            warnings.push(
                                "the instance's window had been closed; a new one was opened on \
                                 about:blank"
                                    .to_string(),
                            );
                            result = self.eval(&script, &profile, &options, timeout, host_calls);
                        }
                        Err(err) => {
                            return HostResponse::failure(
                                "PROFILE_NOT_READY",
                                format!(
                                    "the instance's window was closed and reopening it failed: {err:#}"
                                ),
                            );
                        }
                    }
                }
                let _ = registry.touch(&self.config.id);
                match result {
                    Ok(value) => HostResponse {
                        ok: true,
                        value: Some(value),
                        warnings,
                        error: None,
                    },
                    Err(err) if is_deadline(&err) => HostResponse::failure(
                        "TIMEOUT",
                        format!("browser script exceeded {}ms timeout", timeout.as_millis()),
                    ),
                    Err(err) => HostResponse::failure("INTERNAL", format!("{err:#}")),
                }
            }
            HostRequestBody::Status => {
                let script = r#"return await browser.evaluate("location.href");"#;
                let options = json!({ "timeoutMs": STATUS_QUERY_TIMEOUT.as_millis() as u64 });
                let current_url = self
                    .eval(script, &json!({}), &options, STATUS_QUERY_TIMEOUT, None)
                    .ok()
                    .filter(|value| value.get("error").is_none_or(Value::is_null))
                    .and_then(|value| value.get("result").cloned());
                HostResponse {
                    ok: true,
                    value: Some(json!({
                        "current_url": current_url,
                        "headed": self.config.headed,
                    })),
                    ..HostResponse::default()
                }
            }
        }
    }
}

/// Refuse an eval whose options name the sign-in widening
/// (`crate::browser::PERSON_SIGN_IN_OPTION`). Only `ah browser real-sites
/// sign-in` sends it, and only to the Electron host it launched itself over
/// that host's stdio link (`crate::browser::run_person_sign_in`). This host
/// takes evals from any command that reads the instance's token, so it never
/// passes the option on: a durable instance's page is never widened.
fn eval_options_refusal(options: &Value) -> Option<HostResponse> {
    options.get(crate::browser::PERSON_SIGN_IN_OPTION).map(|_| {
        HostResponse::failure(
            "INVALID_ARGUMENT",
            format!(
                "{} is accepted only from `ah browser real-sites sign-in` on the browser it \
                 starts itself, never through an instance's host",
                crate::browser::PERSON_SIGN_IN_OPTION
            ),
        )
    })
}

fn page_was_closed(value: &Value) -> bool {
    let error = value.get("error");
    error.and_then(|error| error.get("code")).and_then(Value::as_str) == Some("PROFILE_NOT_READY")
        && error
            .and_then(|error| error.get("message"))
            .and_then(Value::as_str)
            .is_some_and(|message| message.starts_with("Browser instance not ready"))
}

fn is_deadline(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        let text = cause.to_string();
        text.contains("Timeout waiting for sessionEvalScript response")
            || text.contains(crate::cloud_coding::ELECTRON_READY_TIMEOUT_MESSAGE)
    })
}

/// Why the host loop stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopReason {
    Terminated,
    Removed,
    Idle,
    ElectronExited,
}

/// Run the durable host until the instance ends. Returns `Ok` after a clean
/// teardown; start-up failures are published as [`HostState::Failed`].
pub(crate) fn run_durable_host(config: DurableHostConfig, stop: Arc<AtomicBool>) -> Result<()> {
    let registry = Registry::open(EntityKind::Browser)?;
    let id = config.id.clone();
    let mut host = match LiveHost::start(config) {
        Ok(Ok(host)) => host,
        Ok(Err(reason)) => {
            write_host_state(&id, HostState::PerCommand { reason })?;
            return Ok(());
        }
        Err(err) => {
            let message = format!("{err:#}");
            write_host_state(
                &id,
                HostState::Failed {
                    message: message.clone(),
                },
            )?;
            return Err(anyhow!(message));
        }
    };

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .context("binding the browser host's loopback port")?;
    listener.set_nonblocking(true)?;
    let token = random_token();
    write_host_state(
        &id,
        HostState::Ready(HostEndpoint {
            port: listener.local_addr()?.port(),
            token: token.clone(),
            host_pid: std::process::id(),
            electron_pid: host.client.process_id(),
            headed: host.config.headed,
            width: host.config.width,
            height: host.config.height,
        }),
    )?;

    let reason = loop {
        if stop.load(Ordering::SeqCst) {
            break StopReason::Terminated;
        }
        match listener.accept() {
            Ok((stream, _)) => serve_connection(stream, &token, &mut host, &registry),
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(HOUSEKEEPING_INTERVAL);
            }
            Err(err) => tracing::debug!(error = %err, "browser host accept failed"),
        }
        if !host.client.is_running() {
            break StopReason::ElectronExited;
        }
        let entity = match registry.get(&id) {
            Ok(Some(entity)) => entity,
            Ok(None) => break StopReason::Removed,
            Err(err) => {
                tracing::debug!(error = %err, "browser host registry read failed");
                continue;
            }
        };
        // A command waiting on a person (`ah.requestHumanAttention`) holds a
        // pause marker for as long as it waits; its `ah` is the holder
        // (Automation-Session-Lifecycle.md § "Pausing the reaper").
        if !host.config.idle_timeout.is_zero() && !registry.idle_paused(&id).unwrap_or(false) {
            let idle_for = Utc::now()
                .signed_duration_since(entity.last_active_at)
                .to_std()
                .unwrap_or_default();
            if idle_for >= host.config.idle_timeout {
                break StopReason::Idle;
            }
        }
    };

    tracing::debug!(?reason, instance = %id, "browser host stopping");
    remove_host_state(&id);
    if reason != StopReason::Removed {
        let _ = registry.remove(&id);
    }
    let LiveHost { client, .. } = host;
    let _ = client.shutdown();
    Ok(())
}

fn serve_connection(stream: TcpStream, token: &str, host: &mut LiveHost, registry: &Registry) {
    let mut reader = match stream.try_clone() {
        Ok(clone) => BufReader::new(clone),
        Err(err) => {
            tracing::debug!(error = %err, "browser host could not clone a connection");
            return;
        }
    };
    let mut link = None;
    let response = match read_request(&stream, &mut reader) {
        Ok(request) if request.schema != HOST_STATE_SCHEMA => HostResponse::failure(
            "INTERNAL",
            format!(
                "browser host speaks schema {HOST_STATE_SCHEMA}, not {}",
                request.schema
            ),
        ),
        Ok(request) if !constant_time_eq(request.token.as_bytes(), token.as_bytes()) => {
            HostResponse::failure("INTERNAL", "browser host token mismatch")
        }
        Ok(request) => {
            let forwards =
                matches!(&request.request, HostRequestBody::Eval(eval) if eval.host_calls);
            if forwards {
                // The caller's replies arrive while the script runs, however
                // long the person takes: no read timeout on this side.
                let _ = stream.set_read_timeout(None);
                let _ = stream.set_write_timeout(Some(REQUEST_READ_TIMEOUT));
                match stream.try_clone() {
                    Ok(writer) => {
                        link = Some(CallerLink::new(writer, spawn_line_reader(reader)));
                    }
                    Err(err) => {
                        tracing::debug!(error = %err, "browser host could not forward host calls");
                    }
                }
            }
            host.handle(
                request.request,
                registry,
                link.as_ref().map(|link| link as &dyn crate::cloud_coding::HostCallHandler),
            )
        }
        Err(err) => HostResponse::failure("INTERNAL", format!("bad browser host request: {err:#}")),
    };
    let mut stream = stream;
    let _ = stream.set_write_timeout(Some(REQUEST_READ_TIMEOUT));
    // The client may have given up (its own timeout); nothing to do then.
    let _ = write_line(&mut stream, &response);
    // Ends the forwarding reader thread, if any.
    let _ = stream.shutdown(std::net::Shutdown::Both);
}

fn read_request(stream: &TcpStream, reader: &mut impl BufRead) -> Result<HostRequest> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(REQUEST_READ_TIMEOUT))?;
    let mut line = String::new();
    reader.read_line(&mut line)?;
    Ok(serde_json::from_str(line.trim())?)
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len() && left.iter().zip(right).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}

/// Send one request to the durable host behind `endpoint` and wait up to
/// `timeout` for its answer. `Ok(None)` means the wait timed out.
pub(crate) fn call_host(
    endpoint: &HostEndpoint,
    body: HostRequestBody,
    timeout: Duration,
) -> Result<Option<HostResponse>> {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, endpoint.port));
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(5))
        .with_context(|| format!("connecting to the browser instance host on {address}"))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut line = serde_json::to_vec(&HostRequest {
        schema: HOST_STATE_SCHEMA,
        token: endpoint.token.clone(),
        request: body,
    })?;
    line.push(b'\n');
    stream.write_all(&line)?;
    stream.flush()?;
    stream.set_read_timeout(Some(timeout))?;
    let mut reply = String::new();
    match BufReader::new(&stream).read_line(&mut reply) {
        Ok(0) => bail!("the browser instance host closed the connection without answering"),
        Ok(_) => Ok(Some(
            serde_json::from_str(reply.trim()).context("parsing the browser host's answer")?,
        )),
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            Ok(None)
        }
        Err(err) => Err(err).context("reading the browser host's answer"),
    }
}

/// Send a script to the durable host and answer Electron's own requests
/// (`ah.requestHumanAttention`) with `handler` while it runs (module docs,
/// "Handoffs through the host"). `body` must be an `eval` with
/// [`EvalRequest::host_calls`] set. `Ok(None)` means `timeout` passed
/// without the final answer; the connection is then dropped, which makes the
/// host reject whatever forwarded request is still pending.
pub(crate) fn call_host_forwarding(
    endpoint: &HostEndpoint,
    body: HostRequestBody,
    timeout: Duration,
    handler: &dyn crate::cloud_coding::HostCallHandler,
) -> Result<Option<HostResponse>> {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, endpoint.port));
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(5))
        .with_context(|| format!("connecting to the browser instance host on {address}"))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    write_line(
        &mut stream,
        &HostRequest {
            schema: HOST_STATE_SCHEMA,
            token: endpoint.token.clone(),
            request: body,
        },
    )?;
    let lines = spawn_line_reader(BufReader::new(
        stream.try_clone().context("cloning the browser host connection")?,
    ));
    let answer = forward_host_calls(&lines, &mut stream, Instant::now() + timeout, handler);
    let _ = stream.shutdown(std::net::Shutdown::Both);
    answer
}

/// The caller's side of a forwarding connection: dispatch each forwarded
/// call to `handler`, write its replies back, and return the final answer.
fn forward_host_calls(
    lines: &std::sync::mpsc::Receiver<LinkEvent>,
    writer: &mut impl Write,
    deadline: Instant,
    handler: &dyn crate::cloud_coding::HostCallHandler,
) -> Result<Option<HostResponse>> {
    use crate::cloud_coding::HostLine;
    loop {
        for reply in handler.take_responses() {
            write_line(writer, &ForwardedLine::HostReply(reply))
                .context("answering the browser instance host")?;
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return Ok(None);
        };
        let line = match lines.recv_timeout(remaining.min(crate::cloud_coding::HOST_CALL_POLL)) {
            Ok(LinkEvent::Line(line)) => line,
            Ok(LinkEvent::Closed) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                bail!("the browser instance host closed the connection without answering")
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
        };
        let value: Value =
            serde_json::from_str(line.trim()).context("parsing the browser host's answer")?;
        if value.get("host_call").is_none() {
            return Ok(Some(
                serde_json::from_value(value).context("parsing the browser host's answer")?,
            ));
        }
        let Ok(ForwardedLine::HostCall(call)) = serde_json::from_value::<ForwardedLine>(value)
        else {
            continue;
        };
        match crate::cloud_coding::classify_host_line(&call.to_string()) {
            HostLine::Request { id, method, params } => {
                if let Some(reply) = handler.on_host_request(id, &method, params) {
                    write_line(writer, &ForwardedLine::HostReply(reply))
                        .context("answering the browser instance host")?;
                }
            }
            HostLine::Notification { method, params } => {
                handler.on_host_notification(&method, &params);
            }
            HostLine::Other => {}
        }
    }
}

/// How long a client waits for an `eval` answer: the script's deadline, the
/// host's grace for Electron's typed answer, and slack for the hop.
pub(crate) fn eval_wait(timeout: Duration) -> Duration {
    timeout + EVAL_RESPONSE_GRACE + Duration::from_secs(3)
}

pub(crate) fn status_wait() -> Duration {
    STATUS_QUERY_TIMEOUT + EVAL_RESPONSE_GRACE + Duration::from_secs(3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_round_trips_mode_and_headed() {
        let root = Path::new("/profiles/p");
        assert_eq!(
            endpoint_mode(Some(&endpoint_for(true, root, true))),
            (true, true)
        );
        assert_eq!(
            endpoint_mode(Some(&endpoint_for(false, root, false))),
            (false, false)
        );
        // Instances registered before durable hosts existed.
        assert_eq!(
            endpoint_mode(Some("local-lifecycle-host:///p?headed=true")),
            (false, true)
        );
        assert_eq!(endpoint_mode(None), (false, false));
    }

    #[test]
    fn durable_session_options_carry_headed_keep_open_and_site_modes() {
        let mut config = DurableHostConfig {
            id: "b-1".to_string(),
            profile_root: PathBuf::from("/p"),
            headed: true,
            width: 800,
            height: 600,
            idle_timeout: Duration::ZERO,
            site_modes: None,
        };
        let options = durable_session_options(&config);
        assert_eq!(options["headless"], false);
        assert_eq!(options["keepOpen"], true);
        assert_eq!(options["width"], 800);
        assert!(options.get("siteModes").is_none());

        config.headed = false;
        config.site_modes = Some(json!({ "default": "agent", "sites": [] }));
        let options = durable_session_options(&config);
        assert_eq!(options["headless"], true);
        assert_eq!(options["siteModes"]["default"], "agent");
    }

    /// The sign-in widening never passes through a durable instance's host:
    /// any command that reads the instance's token reaches it, so an eval
    /// naming the option is refused before anything runs, whatever its
    /// value; every other eval is not.
    #[test]
    fn an_eval_asking_for_the_sign_in_widening_is_refused() {
        for value in [
            json!({ "site": "console.localhost" }),
            json!(null),
            json!("x"),
        ] {
            let options = json!({ "timeoutMs": 5, "personSignIn": value });
            let refusal = eval_options_refusal(&options).expect("refused");
            assert!(!refusal.ok);
            let error = refusal.error.expect("an error");
            assert_eq!(error.code, "INVALID_ARGUMENT");
            assert!(error.message.contains("personSignIn"), "{}", error.message);
        }
        let plain = json!({ "timeoutMs": 5, "fileInputs": "refused", "includeBody": true });
        assert!(eval_options_refusal(&plain).is_none());
    }

    #[test]
    fn page_closed_is_recognised_only_for_the_missing_instance_error() {
        let closed = json!({ "error": { "code": "PROFILE_NOT_READY", "message": "Browser instance not ready: x" } });
        assert!(page_was_closed(&closed));
        let other =
            json!({ "error": { "code": "PROFILE_NOT_READY", "message": "something else" } });
        assert!(!page_was_closed(&other));
        assert!(!page_was_closed(&json!({ "result": 1 })));
    }

    use crate::cloud_coding::HostCallHandler;
    use std::sync::Mutex;

    /// A caller-side handler that records what it was given and answers
    /// requests later, as the handoff broker does.
    #[derive(Default)]
    struct RecordingHandler {
        requests: Mutex<Vec<(Value, String, Value)>>,
        notifications: Mutex<Vec<(String, Value)>>,
        ready: Mutex<Vec<Value>>,
    }

    impl HostCallHandler for RecordingHandler {
        fn on_host_request(&self, id: Value, method: &str, params: Value) -> Option<Value> {
            self.requests.lock().unwrap().push((id.clone(), method.to_string(), params));
            self.ready
                .lock()
                .unwrap()
                .push(json!({ "jsonrpc": "2.0", "id": id, "result": { "outcome": "done" } }));
            None
        }
        fn on_host_notification(&self, method: &str, params: &Value) {
            self.notifications.lock().unwrap().push((method.to_string(), params.clone()));
        }
        fn take_responses(&self) -> Vec<Value> {
            std::mem::take(&mut *self.ready.lock().unwrap())
        }
    }

    /// A loopback pair: (host side, caller side).
    fn socket_pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let caller = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (host, _) = listener.accept().unwrap();
        (host, caller)
    }

    fn host_link(host: &TcpStream) -> CallerLink<TcpStream> {
        CallerLink::new(
            host.try_clone().unwrap(),
            spawn_line_reader(BufReader::new(host.try_clone().unwrap())),
        )
    }

    /// Poll `link` until it yields responses (the Electron loop polls it
    /// every `HOST_CALL_POLL`).
    fn wait_responses(link: &CallerLink<TcpStream>) -> Vec<Value> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let responses = link.take_responses();
            if !responses.is_empty() || Instant::now() > deadline {
                return responses;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn eval_request_host_calls_is_optional_on_the_wire() {
        // An older caller's request (no field) parses as "does not answer".
        let old = json!({ "method": "eval", "script": "1", "profile": {}, "options": {},
                          "site_modes": null, "timeout_ms": 5 });
        let HostRequestBody::Eval(eval) = serde_json::from_value(old).unwrap() else {
            panic!("not an eval");
        };
        assert!(!eval.host_calls);
        // And a request that does not forward leaves the field out, so an
        // older host sees exactly what it always did.
        let sent = serde_json::to_value(HostRequestBody::Eval(eval)).unwrap();
        assert!(sent.get("host_calls").is_none());
    }

    #[test]
    fn forwarded_calls_reach_the_caller_and_its_replies_come_back() {
        let (host, caller) = socket_pair();
        let link = host_link(&host);
        let handler = RecordingHandler::default();
        let caller_thread = std::thread::spawn(move || {
            let mut writer = caller.try_clone().unwrap();
            let lines = spawn_line_reader(BufReader::new(caller));
            let answer = forward_host_calls(
                &lines,
                &mut writer,
                Instant::now() + Duration::from_secs(20),
                &handler,
            );
            (answer.unwrap(), handler)
        });

        // Electron asks; the link forwards and owes an answer.
        assert!(
            link.on_host_request(
                json!("host-1"),
                "requestHumanAttention",
                json!({ "title": "t" })
            )
            .is_none()
        );
        link.on_host_notification(
            "handoffEvent",
            &json!({ "handoffId": "h", "event": "attached" }),
        );
        let replies = wait_responses(&link);
        assert_eq!(replies.len(), 1, "{replies:?}");
        assert_eq!(replies[0]["id"], "host-1");
        assert_eq!(replies[0]["result"]["outcome"], "done");

        // The final answer ends the caller's loop.
        let mut writer = host.try_clone().unwrap();
        write_line(
            &mut writer,
            &HostResponse {
                ok: true,
                value: Some(json!({ "result": 7 })),
                ..HostResponse::default()
            },
        )
        .unwrap();
        let (answer, handler) = caller_thread.join().unwrap();
        let answer = answer.expect("an answer before the deadline");
        assert!(answer.ok);
        assert_eq!(answer.value.unwrap()["result"], 7);
        let requests = handler.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].1, "requestHumanAttention");
        assert_eq!(requests[0].2["title"], "t");
        let notifications = handler.notifications.lock().unwrap();
        assert_eq!(notifications.len(), 1);
        assert_eq!(notifications[0].0, "handoffEvent");
    }

    #[test]
    fn a_reply_to_a_request_never_forwarded_is_dropped() {
        let (host, mut caller) = socket_pair();
        let link = host_link(&host);
        write_line(
            &mut caller,
            &ForwardedLine::HostReply(json!({ "jsonrpc": "2.0", "id": "host-9", "result": {} })),
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert!(link.take_responses().is_empty());
    }

    #[test]
    fn a_caller_that_disconnects_mid_handoff_gets_its_request_cancelled() {
        let (host, caller) = socket_pair();
        let link = host_link(&host);
        assert!(
            link.on_host_request(json!("host-1"), "requestHumanAttention", json!({}))
                .is_none()
        );
        // The caller goes away (killed, or gave up at its own timeout).
        drop(caller);
        let replies = wait_responses(&link);
        assert_eq!(replies.len(), 1, "{replies:?}");
        assert_eq!(replies[0]["id"], "host-1");
        assert_eq!(replies[0]["error"]["data"]["code"], "HANDOFF_CANCELLED");
        // A later handoff in the same script is refused at once.
        let refused = link
            .on_host_request(json!("host-2"), "requestHumanAttention", json!({}))
            .expect("refused without a caller");
        assert_eq!(refused["error"]["data"]["code"], "HANDOFF_CANCELLED");
        assert!(link.take_responses().is_empty());
    }

    #[test]
    fn the_caller_gives_up_at_its_deadline() {
        let (_host, caller) = socket_pair();
        let mut writer = caller.try_clone().unwrap();
        let lines = spawn_line_reader(BufReader::new(caller));
        let handler = RecordingHandler::default();
        let answer = forward_host_calls(
            &lines,
            &mut writer,
            Instant::now() + Duration::from_millis(300),
            &handler,
        )
        .unwrap();
        assert!(answer.is_none());
    }

    #[test]
    fn constant_time_eq_compares_whole_tokens() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
    }
}
